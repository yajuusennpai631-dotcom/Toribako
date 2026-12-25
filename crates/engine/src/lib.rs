//! Toribakoの実エンジン。yt-dlpプロセスの実行を担当する。
//!
//! `seal-rust-core` が「何をどう頼むか」（URL検証、引数生成、進捗解析、
//! 設定、履歴、キューの規則）を決め、ここは「実際にプロセスを動かす」
//! 部分だけを持つ。Tauriアプリから使う想定で、CLI試作品とは別に置く。
//! 将来CLIもここへ寄せて、プロセス管理を1か所にまとめたい。
//!
//! 安全境界:
//! - yt-dlpへはシェルを経由せず引数配列で渡し、コアの安全固定引数
//!   （`--ignore-config` 等）を常に含める
//! - URL検証と画質・字幕言語の検証はコアを通す
//! - 履歴へは秘密情報を保存しない（コアの履歴型が取り除く）
//! - 標準エラーは失敗理由の表示にだけ使い、ログファイルへは残さない
//! - すずめ便の候補URL・形式の直接URL・追加ヘッダーはメモリ上だけに置き、
//!   画面・履歴・設定・状態ファイルへ残さない。画面へは候補IDだけを渡す
//! - アプリ更新の取得先は`GitHub`公式ドメインだけに限定する

mod process;
mod ytdlp;

#[cfg(not(target_os = "android"))]
use process::capture_yt_dlp;
use process::{
    capture_yt_dlp_activity, failure_message, run_yt_dlp, sanitize_message, ProcessEnd,
    ProcessLimits, EXTRACTION_IDLE_TIMEOUT_SECONDS, MAX_OUTPUT_LINE_BYTES,
};
use seal_rust_core::direct::{
    download_direct, explore_page, fetch_text_limited, probe_media, suggested_file_name,
    DirectControl, DirectDownloadOptions, DirectError, DirectProgressStatus,
    EXPLORE_PAGE_TIMEOUT_SECONDS,
};
#[cfg(not(target_os = "android"))]
use seal_rust_core::external_downloader_available;
#[cfg(target_os = "android")]
use seal_rust_core::extract_first_url;
use seal_rust_core::{
    append_history_entry, build_download_args, build_info_args, effective_connections,
    embed_fallback_notice, is_allowed_update_asset_url, is_direct_media_url, is_newer_version,
    load_history, load_settings, mask_sensitive_text, parse_media_info, parse_output_line,
    parse_release_json, sanitize_url_for_history, save_settings, select_direct_format,
    summarize_activity_line, validate_url, AppSettings, CancelOutcome, DownloadEvent,
    DownloadHistoryEntry, DownloadKind, DownloadQueue, DownloadRequest, DownloadState,
    EmbedRequests, ExternalDownloader, HistoryStatus, MediaCandidate, MediaFormat, MediaInfo,
    Quality, ReleaseInfo, SettingsLoad, MAX_MEDIA_INFO_BYTES, MAX_UPDATE_APK_BYTES,
    UPDATE_ALLOWED_HOSTS, UPDATE_API_URL,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 画面から受け取るダウンロード開始の指定。
/// 未指定の項目は保存済み設定を使う。画質だけは、画面が常に明示するため
/// `max_height` が無い場合は最高画質として扱う。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct StartDownloadOptions {
    pub url: String,
    pub kind: Option<DownloadKind>,
    pub max_height: Option<u32>,
    pub playlist: Option<bool>,
    /// 選んだプレイリスト項目の番号（1始まり）。項目URLが無い場合の予備経路。
    pub playlist_items: Option<Vec<usize>>,
    /// 選んだプレイリスト項目（URL付き）。あれば項目ごとに別ジョブへ展開する。
    pub playlist_entries: Option<Vec<PlaylistEntryOption>>,
    pub embed_subtitles: Option<bool>,
    pub embed_metadata: Option<bool>,
    pub embed_thumbnail: Option<bool>,
    pub output_dir: Option<String>,
    /// 画面が先に取得した動画情報の概要。履歴へ残すために使う。
    /// 無ければエンジンがダウンロード前に取得を試みる。
    pub media: Option<MediaIdentity>,
    /// すずめ便のページ候補ID（情報取得結果の `candidates[].id`）。
    /// 候補URL自体は画面へ渡さず、エンジンがメモリ上で解決する。
    pub candidate_id: Option<String>,
    /// ダウンローダーの上書き（standard / aria2c / suzumebin）。
    /// 無ければ保存済み設定を使う。
    pub downloader: Option<ExternalDownloader>,
    /// プレイリスト項目から展開された1件かどうか（内部用）。
    /// すずめ便ではページ探索を飛ばすために使う。
    pub playlist_item: Option<bool>,
}

/// プレイリスト項目1件の指定（画面が取得済み一覧から渡す）。
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct PlaylistEntryOption {
    /// プレイリスト内の番号（1始まり）。URLが無い項目を番号指定で拾うために使う。
    pub index: Option<usize>,
    pub url: Option<String>,
    pub media_id: Option<String>,
    pub title: Option<String>,
    pub uploader: Option<String>,
    pub duration_seconds: Option<f64>,
}

/// 履歴へ残す動画情報の概要。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct MediaIdentity {
    pub media_id: Option<String>,
    pub title: Option<String>,
    pub uploader: Option<String>,
    pub duration_seconds: Option<f64>,
    pub extractor: Option<String>,
}

impl From<&MediaInfo> for MediaIdentity {
    fn from(info: &MediaInfo) -> Self {
        Self {
            media_id: info.id.clone(),
            title: info.title.clone(),
            uploader: info.uploader_or_channel().map(str::to_owned),
            duration_seconds: info.duration_seconds,
            extractor: info.extractor.clone(),
        }
    }
}

/// プレイリスト項目1件の取得方法。
#[derive(Debug, Clone, PartialEq)]
enum PlaylistEntryPlan {
    /// 項目URLで単体として取得する。
    Url(PlaylistEntryOption),
    /// URLが無いため、プレイリストの番号指定で取得する。
    /// 項目ごとに別ジョブにすることで、画面の行とジョブが1対1に
    /// 対応し、失敗の切り分けも項目単位になる。
    ByIndex(PlaylistEntryOption),
}

/// プレイリスト項目の振り分け結果。
#[derive(Debug, Clone, PartialEq)]
enum PlaylistPlan {
    /// 項目指定が無い、または番号でも拾えない項目があるため、
    /// 元の指定（番号指定または全件）の1ジョブで受ける。
    Single,
    /// 選択項目の元の順序どおりに、項目ごとに別ジョブへ展開する。
    /// 開始応答のジョブID一覧もこの順序で返る。
    Expand { entries: Vec<PlaylistEntryPlan> },
}

fn plan_playlist(entries: Vec<PlaylistEntryOption>) -> PlaylistPlan {
    if entries.is_empty() {
        return PlaylistPlan::Single;
    }
    let mut planned = Vec::new();
    for entry in entries {
        if entry
            .url
            .as_deref()
            .is_some_and(|url| validate_url(url).is_ok())
        {
            planned.push(PlaylistEntryPlan::Url(entry));
        } else if entry.index.is_some_and(|index| index > 0) {
            planned.push(PlaylistEntryPlan::ByIndex(entry));
        } else {
            // 番号でも拾えない項目がある。落とさないよう全体を1ジョブへ戻す。
            return PlaylistPlan::Single;
        }
    }
    PlaylistPlan::Expand { entries: planned }
}

/// 画面へ送る進捗イベント。
#[derive(Debug, Clone, Serialize)]
pub struct ProgressEvent {
    pub job_id: u64,
    /// `queued` / `fetching_info` / `downloading` / `processing` /
    /// `completed` / `failed` / `cancelled`
    pub status: String,
    pub percent: Option<f64>,
    pub total: Option<String>,
    pub speed: Option<String>,
    pub eta: Option<String>,
    pub output_path: Option<String>,
    pub message: Option<String>,
    pub title: Option<String>,
    /// 使っているダウンローダー（standard / aria2c / suzumebin）。
    /// すずめ便で扱えず標準へ戻した場合はstandardになる。
    pub downloader: String,
    /// 接続数（aria2c / すずめ便のときだけ。標準はnull）。
    pub connections: Option<usize>,
    /// 一時停止中かどうか（すずめ便のときだけtrueになりうる）。
    pub paused: bool,
    /// 標準へ戻した等の知らせ（画面に残す用）。通常はnull。
    pub notice: Option<String>,
    /// 何件中何件目か（1始まり）。単体では1。
    pub index: Option<usize>,
    /// この開始で作ったジョブの総数。
    pub total_jobs: Option<usize>,
    /// 直近の作業内容の要約（抽出中・再試行中等。URLや署名は伏せる）。
    pub activity: Option<String>,
    /// 現在の段階（explore / info / fallback / download / process）。
    pub stage: Option<String>,
    /// 現在の段階の期限（秒）。過ぎると自動で次へ進む。
    pub stage_deadline_seconds: Option<u64>,
    /// 待機の理由（同時実行数の枠待ち等）。
    pub wait_reason: Option<String>,
    /// ジョブが動き始めてからの経過秒数。
    pub elapsed_seconds: Option<u64>,
}

impl ProgressEvent {
    fn new(job_id: u64, status: &str) -> Self {
        Self {
            job_id,
            status: status.to_owned(),
            percent: None,
            total: None,
            speed: None,
            eta: None,
            output_path: None,
            message: None,
            title: None,
            downloader: ExternalDownloader::Standard.as_str().to_owned(),
            connections: None,
            paused: false,
            notice: None,
            index: None,
            total_jobs: None,
            activity: None,
            stage: None,
            stage_deadline_seconds: None,
            wait_reason: None,
            elapsed_seconds: None,
        }
    }

    fn for_request(job_id: u64, status: &str, request: &DownloadRequest) -> Self {
        let mut event = Self::new(job_id, status);
        request
            .external_downloader
            .as_str()
            .clone_into(&mut event.downloader);
        // 接続数は実際にダウンロードが始まってからだけ入れる。
        // 抽出中は未使用であり、表示すると進んでいるように見えてしまう。
        event.connections = None;
        event
    }
}

/// 更新確認の結果（画面表示用）。確認に失敗してもエラーにはせず、
/// `update_available` がfalseのまま静かに返す（手動確認時はmessageに理由）。
#[derive(Debug, Clone, Serialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub update_available: bool,
    /// 実際に確認したか（自動確認オフ・間隔内の再利用ではfalse）。
    pub checked: bool,
    /// リリースノート要約（画面表示用に上位へも出す）。
    pub release_notes: Option<String>,
    pub release: Option<ReleaseInfo>,
    pub message: Option<String>,
}

/// 更新ダウンロードの進捗イベント（`update-progress`）。
#[derive(Debug, Clone, Serialize)]
pub struct UpdateProgressEvent {
    /// `downloading` / `completed` / `failed`
    pub status: String,
    pub percent: Option<f64>,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed: Option<String>,
    pub eta: Option<String>,
    pub message: Option<String>,
    pub path: Option<String>,
}

/// 更新ダウンロードの完了結果。
#[derive(Debug, Clone, Serialize)]
pub struct UpdateDownloadResult {
    pub version: String,
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
    /// 署名が違うとインストールできない旨の案内。
    pub message: String,
}

/// yt-dlp更新の進捗イベント（`ytdlp-update-progress`）。
#[derive(Debug, Clone, Serialize)]
pub struct YtDlpUpdateProgressEvent {
    /// `checking` / `downloading` / `verifying` / `installing` /
    /// `completed` / `failed`
    pub status: String,
    pub percent: Option<f64>,
    pub message: Option<String>,
    pub version: Option<String>,
}

/// 署名不一致の案内文。
pub const UPDATE_SIGNATURE_NOTE: &str =
    "署名が今のアプリと違う場合はインストールできません。その場合は古いアプリを削除してから入れてください（アプリ内のデータは消えます）";

/// 履歴読み込みの結果（画面表示用）。
#[derive(Debug, Clone, Serialize)]
pub struct HistoryPage {
    /// 新しい順。
    pub entries: Vec<DownloadHistoryEntry>,
    pub skipped_lines: usize,
    pub truncated: bool,
}

type ProgressCallback = Arc<dyn Fn(ProgressEvent) + Send + Sync>;

/// ジョブ1件の操作ハンドル。
struct JobControl {
    cancel: Arc<AtomicBool>,
    /// すずめ便の一時停止・再開・キャンセル。
    direct: Arc<DirectControl>,
    /// すずめ便で実際に取得中か。
    direct_active: AtomicBool,
    /// すずめ便で扱えず標準へ戻すことが決まったか（一時停止を受け付けない）。
    fallback_decided: AtomicBool,
    /// ハートビートが送る現在の段階。キャンセル・一時停止でも合わせる。
    shared_stage: Mutex<Option<SharedStage>>,
}

impl JobControl {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            cancel: Arc::new(AtomicBool::new(false)),
            direct: DirectControl::new(),
            direct_active: AtomicBool::new(false),
            fallback_decided: AtomicBool::new(false),
            shared_stage: Mutex::new(None),
        })
    }
}

impl JobControl {
    fn update_shared_stage(&self, stage: &str, activity: &str, deadline: Option<u64>) {
        let shared = self
            .shared_stage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(shared) = shared {
            let mut shared_state = shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            stage.clone_into(&mut shared_state.stage);
            activity.clone_into(&mut shared_state.activity);
            shared_state.deadline_seconds = deadline;
        }
    }
}

/// ジョブの現在の段階。ハートビートが5秒ごとに同じ内容を送り、
/// 画面が「止まっている」のか「待っている」のか分かるようにする。
#[derive(Debug, Clone)]
struct StageState {
    status: String,
    stage: String,
    activity: String,
    deadline_seconds: Option<u64>,
    downloader: String,
    notice: Option<String>,
}

type SharedStage = Arc<Mutex<StageState>>;

/// ハートビートスレッドの見張り。落とすとスレッドが終わる。
struct HeartbeatGuard {
    done: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for HeartbeatGuard {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// ページ候補1件。候補URLはメモリ上だけに置き、保存しない。
struct CandidateRecord {
    url: String,
    title: String,
    format: String,
    size_bytes: Option<u64>,
    source_url: String,
    created: Instant,
}

/// 候補の有効期限。
const CANDIDATE_TTL: Duration = Duration::from_secs(30 * 60);
/// 保持する候補の上限。
const MAX_CANDIDATES: usize = 64;
/// 更新確認の間隔。これより短い間隔では前回の結果を使う。
const UPDATE_CHECK_INTERVAL_SECONDS: u64 = 12 * 60 * 60;

/// ジョブの表示用メタ情報（何件中何件目か、題名、開始時刻）。
#[derive(Debug, Clone)]
struct JobMeta {
    index: usize,
    total_jobs: usize,
    title: Option<String>,
    started_at: Option<Instant>,
}

struct Inner {
    queue: DownloadQueue,
    /// 画面からの情報取得を止めるためのフラグ（取得中だけ入る）。
    fetch_cancel: Option<Arc<AtomicBool>>,
    controls: HashMap<u64, Arc<JobControl>>,
    callbacks: HashMap<u64, ProgressCallback>,
    identities: HashMap<u64, MediaIdentity>,
    job_candidates: HashMap<u64, String>,
    candidates: HashMap<String, CandidateRecord>,
    candidate_counter: u64,
    last_progress: HashMap<u64, ProgressEvent>,
    job_meta: HashMap<u64, JobMeta>,
    last_update_apk: Option<PathBuf>,
    cached_release: Option<ReleaseInfo>,
}

/// 実エンジン本体。Tauriの状態として `Arc<Engine>` で持つ。
pub struct Engine {
    settings_path: PathBuf,
    history_path: PathBuf,
    app_version: String,
    /// ローカル確認用。プライベート接続先へのすずめ便取得を許可する。
    /// 既定はfalseで、アプリ側が環境変数で明示したときだけ立てる。
    allow_private_direct: AtomicBool,
    /// yt-dlp更新の実行中かどうか（二重実行を防ぐ）。
    ytdlp_updating: AtomicBool,
    /// ワーカーのpanic回復を確認するためのテスト用フック。
    #[cfg(test)]
    panic_next_job: AtomicBool,
    inner: Mutex<Inner>,
}

impl Engine {
    #[must_use]
    pub fn new(settings_path: PathBuf, history_path: PathBuf) -> Arc<Self> {
        Self::new_with_version(settings_path, history_path, env!("CARGO_PKG_VERSION"))
    }

    #[must_use]
    pub fn new_with_version(
        settings_path: PathBuf,
        history_path: PathBuf,
        app_version: &str,
    ) -> Arc<Self> {
        let max_concurrent =
            load_settings(&settings_path).map_or(2, |load| load.settings.max_concurrent_downloads);
        Arc::new(Self {
            settings_path,
            history_path,
            app_version: app_version.to_owned(),
            allow_private_direct: AtomicBool::new(false),
            ytdlp_updating: AtomicBool::new(false),
            #[cfg(test)]
            panic_next_job: AtomicBool::new(false),
            inner: Mutex::new(Inner {
                queue: DownloadQueue::new(max_concurrent),
                fetch_cancel: None,
                controls: HashMap::new(),
                callbacks: HashMap::new(),
                identities: HashMap::new(),
                job_candidates: HashMap::new(),
                candidates: HashMap::new(),
                candidate_counter: 0,
                last_progress: HashMap::new(),
                job_meta: HashMap::new(),
                last_update_apk: None,
                cached_release: None,
            }),
        })
    }

    /// 内部状態のロック。ワーカーがpanicして毒入りになっても、
    /// 後片付け（cleanupとpump）を続けられるよう回復する。
    fn lock_inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// ローカル確認用に、プライベート接続先へのすずめ便取得を許可する。
    /// 通常のアプリ起動では立てないこと。
    pub fn set_allow_private_direct(&self, allow: bool) {
        self.allow_private_direct.store(allow, Ordering::SeqCst);
    }

    fn direct_options(
        &self,
        settings: &AppSettings,
        request: Option<&DownloadRequest>,
    ) -> DirectDownloadOptions {
        DirectDownloadOptions {
            connections: request.map_or(settings.direct_connections, |request| {
                request.direct_connections
            }),
            concurrent_downloads: settings.max_concurrent_downloads,
            allow_private_addresses: self.allow_private_direct.load(Ordering::SeqCst),
            max_bytes_per_second: request.map_or(settings.direct_max_bytes_per_second, |request| {
                request.direct_max_bytes_per_second
            }),
            max_total_bytes: Some(settings.effective_max_download_bytes()),
            // キャンセルの遅れを縮めるため、読み取り待ちを短くする。
            connect_timeout: Duration::from_secs(15),
            read_timeout: Duration::from_secs(15),
            ..DirectDownloadOptions::default()
        }
    }

    fn settings(&self) -> Result<AppSettings, String> {
        load_settings(&self.settings_path)
            .map(|load| load.settings)
            .map_err(|error| error.to_string())
    }

    /// 保存済み設定を読む。壊れている場合は既定値と警告が返る。
    pub fn load_settings(&self) -> Result<SettingsLoad, String> {
        load_settings(&self.settings_path).map_err(|error| error.to_string())
    }

    /// 設定を保存する。範囲外の値は調整され、警告が返る。
    /// 同時実行数を増やした場合は、待機中のジョブもすぐ始める。
    pub fn save_settings(self: &Arc<Self>, settings: &AppSettings) -> Result<Vec<String>, String> {
        let warnings =
            save_settings(&self.settings_path, settings).map_err(|error| error.to_string())?;
        let (normalized, _) = settings.clone().normalized();
        self.lock_inner()
            .queue
            .set_max_concurrent(normalized.max_concurrent_downloads);
        self.pump();
        Ok(warnings)
    }

    /// 共有メニューから受け取ったURLを取り出す（Androidのみ。1回だけ）。
    #[must_use]
    pub fn take_shared_url(&self) -> Option<String> {
        #[cfg(target_os = "android")]
        {
            process::take_shared_text().and_then(|text| extract_first_url(&text).or(Some(text)))
        }
        #[cfg(not(target_os = "android"))]
        {
            None
        }
    }

    /// yt-dlpの版。設定画面の表示用。分からなければNone。
    /// 更新は検証付き更新（ytdlp.rs）で行う。
    #[must_use]
    pub fn yt_dlp_version(&self) -> Option<String> {
        #[cfg(target_os = "android")]
        {
            process::yt_dlp_version()
        }
        #[cfg(not(target_os = "android"))]
        {
            let cancel = AtomicBool::new(false);
            capture_yt_dlp(
                &["--version".to_owned()],
                Duration::from_secs(10),
                &cancel,
                4096,
            )
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
        }
    }

    /// クリップボードのテキストを読む（Androidのみ）。
    /// PC版では画面側のWebクリップボードを使うため、ここではNone。
    #[must_use]
    pub fn read_clipboard_text(&self) -> Option<String> {
        #[cfg(target_os = "android")]
        {
            process::read_clipboard_text()
        }
        #[cfg(not(target_os = "android"))]
        {
            None
        }
    }

    /// 履歴を新しい順に最大 `limit` 件読む。
    pub fn list_history(&self, limit: usize) -> Result<HistoryPage, String> {
        let load = load_history(&self.history_path).map_err(|error| error.to_string())?;
        let mut entries = load.entries;
        entries.reverse();
        entries.truncate(limit.clamp(1, 1000));
        Ok(HistoryPage {
            entries,
            skipped_lines: load.skipped_lines,
            truncated: load.truncated,
        })
    }

    /// 動画情報を取得する。ブロッキングするため、呼び出し側で
    /// 別スレッド（Tauriの`spawn_blocking`等）から呼ぶこと。
    pub fn fetch_info(&self, url: &str, playlist: bool) -> Result<MediaInfo, String> {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut inner = self.lock_inner();
            inner.fetch_cancel = Some(Arc::clone(&cancel));
        }
        let result = self.fetch_info_with_cancel(url, playlist, &cancel, true, &mut |_| {});
        {
            let mut inner = self.lock_inner();
            if inner
                .fetch_cancel
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &cancel))
            {
                inner.fetch_cancel = None;
            }
        }
        result
    }

    /// 画面からの情報取得をエンジン側まで止める。取得中でなければfalse。
    /// キャンセルはタイムアウトと区別され、エラー文は「キャンセルしました」になる。
    pub fn cancel_fetch_info(&self) -> bool {
        let inner = self.lock_inner();
        match &inner.fetch_cancel {
            Some(flag) => {
                flag.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    fn fetch_info_with_cancel(
        &self,
        url: &str,
        playlist: bool,
        cancel: &Arc<AtomicBool>,
        allow_suzumebin_info: bool,
        on_activity: &mut dyn FnMut(&str),
    ) -> Result<MediaInfo, String> {
        let settings = self.settings()?;
        validate_url(url).map_err(|error| error.to_string())?;
        // すずめ便選択時は、直接メディアリンクとページ探索を先に試す。
        // 候補が見つかればyt-dlpを介さず、候補一覧（ID・表示情報だけ）を返す。
        if allow_suzumebin_info && settings.downloader == ExternalDownloader::Suzumebin && !playlist
        {
            if let Some(info) = self.suzumebin_info(url, &settings, cancel)? {
                return Ok(info);
            }
        }
        let args = build_info_args(url, playlist).map_err(|error| error.to_string())?;
        // 全体期限に加え、抽出中の無出力期限（60秒）を効かせる。
        // 抽出中の行は作業内容として届け、止まって見えないようにする。
        let output = capture_yt_dlp_activity(
            &args,
            Duration::from_secs(settings.info_timeout_seconds),
            Duration::from_secs(EXTRACTION_IDLE_TIMEOUT_SECONDS),
            cancel,
            MAX_MEDIA_INFO_BYTES,
            &mut |line| {
                if let Some(activity) = summarize_activity_line(line) {
                    on_activity(&activity);
                }
            },
        )?;
        parse_media_info(&output).map_err(|error| error.to_string())
    }

    /// キャンセルフラグと連動するすずめ便の操作ハンドルを作る。
    /// 戻り値の完了フラグを立てると見張りスレッドが終わる。
    fn linked_direct_control(cancel: &Arc<AtomicBool>) -> (Arc<DirectControl>, Arc<AtomicBool>) {
        let control = DirectControl::new();
        let done = Arc::new(AtomicBool::new(false));
        if cancel.load(Ordering::SeqCst) {
            control.cancel();
            return (control, done);
        }
        let watcher_control = Arc::clone(&control);
        let watcher_cancel = Arc::clone(cancel);
        let watcher_done = Arc::clone(&done);
        std::thread::spawn(move || {
            while !watcher_done.load(Ordering::SeqCst) {
                if watcher_cancel.load(Ordering::SeqCst) {
                    watcher_control.cancel();
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        (control, done)
    }

    /// すずめ便向けの情報取得。直接リンク・ページ候補があれば合成した
    /// 情報を返し、無ければNone（yt-dlp情報取得へ進む）。
    /// プライベート接続先や認証情報付きURLは、標準経路へ回さずエラーにする
    /// （yt-dlp経由でプライベート先へ接続させないため）。
    fn suzumebin_info(
        &self,
        url: &str,
        settings: &AppSettings,
        cancel: &Arc<AtomicBool>,
    ) -> Result<Option<MediaInfo>, String> {
        let options = self.direct_options(settings, None);
        let (control, done) = Self::linked_direct_control(cancel);
        let result = self.suzumebin_info_inner(url, settings, &options, &control);
        done.store(true, Ordering::SeqCst);
        result
    }

    fn suzumebin_info_inner(
        &self,
        url: &str,
        settings: &AppSettings,
        options: &DirectDownloadOptions,
        control: &Arc<DirectControl>,
    ) -> Result<Option<MediaInfo>, String> {
        if is_direct_media_url(url) {
            let size = match probe_media(url, options, control) {
                Ok(probe) => probe.size_bytes,
                Err(error) => {
                    if is_safety_rejection(&error) {
                        return Err(error.to_string());
                    }
                    None
                }
            };
            let file_name = suggested_file_name(url).unwrap_or_else(|| "download".to_owned());
            let ext = file_name
                .rsplit_once('.')
                .map(|(_, ext)| ext.to_ascii_lowercase());
            return Ok(Some(MediaInfo {
                title: Some(file_name),
                webpage_url: Some(sanitize_url_for_history(url)),
                extractor: Some("suzumebin".to_owned()),
                formats: vec![MediaFormat {
                    ext,
                    protocol: Some(
                        if url.starts_with("https://") {
                            "https"
                        } else {
                            "http"
                        }
                        .to_owned(),
                    ),
                    filesize: size,
                    ..MediaFormat::default()
                }],
                ..MediaInfo::default()
            }));
        }
        match explore_page(url, options, control) {
            Ok(Some(page)) if !page.candidates.is_empty() => {
                let candidates = self.register_candidates(
                    url,
                    page.title.as_deref(),
                    &page.candidates,
                    settings,
                    control,
                );
                Ok(Some(MediaInfo {
                    title: page
                        .title
                        .or_else(|| candidates.first().map(|candidate| candidate.title.clone())),
                    webpage_url: Some(sanitize_url_for_history(url)),
                    extractor: Some("suzumebin".to_owned()),
                    candidates,
                    ..MediaInfo::default()
                }))
            }
            Ok(_) => Ok(None),
            Err(error) => {
                if is_safety_rejection(&error) {
                    Err(error.to_string())
                } else {
                    // ページ取得に失敗しても、yt-dlpで取れる場合がある。
                    Ok(None)
                }
            }
        }
    }

    /// ページ候補を登録し、画面へ返してよい表示情報だけを返す。
    /// 候補URLはメモリ上だけに置き、一定時間で失効する。
    fn register_candidates(
        &self,
        source_url: &str,
        page_title: Option<&str>,
        urls: &[String],
        settings: &AppSettings,
        control: &Arc<DirectControl>,
    ) -> Vec<MediaCandidate> {
        let options = self.direct_options(settings, None);
        // 大きさ確認は先頭8件を並行に行う。直列だと遅い候補1件で
        // 全体が止まるため。各probeにも全体期限（15秒）がある。
        let probe_urls: Vec<String> = urls.iter().take(8).cloned().collect();
        let sizes: Vec<Option<u64>> = std::thread::scope(|scope| {
            let handles: Vec<_> = probe_urls
                .iter()
                .map(|url| {
                    let options = &options;
                    scope.spawn(move || {
                        probe_media(url, options, control)
                            .ok()
                            .and_then(|probe| probe.size_bytes)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap_or_default())
                .collect()
        });
        let mut display = Vec::new();
        let mut records = Vec::new();
        for (index, url) in urls.iter().take(MAX_CANDIDATES).enumerate() {
            let file_name = suggested_file_name(url);
            let format = file_name
                .as_deref()
                .and_then(|name| {
                    name.rsplit_once('.')
                        .map(|(_, ext)| ext.to_ascii_lowercase())
                })
                .unwrap_or_default();
            let title = match (page_title, &file_name) {
                (Some(title), Some(name)) if urls.len() > 1 => format!("{title} - {name}"),
                (Some(title), _) => title.to_owned(),
                (None, Some(name)) => name.clone(),
                (None, None) => format!("候補{}", index + 1),
            };
            // 大きさは先頭の数件だけ確認する（候補が多いページで待たせない）。
            let size_bytes = sizes.get(index).copied().flatten();
            records.push((url.clone(), title, format, size_bytes));
        }
        let mut inner = self.lock_inner();
        inner
            .candidates
            .retain(|_, record| record.created.elapsed() < CANDIDATE_TTL);
        for (url, title, format, size_bytes) in records {
            inner.candidate_counter += 1;
            let counter = inner.candidate_counter;
            let id = candidate_id(counter, &url);
            inner.candidates.insert(
                id.clone(),
                CandidateRecord {
                    url,
                    title: title.clone(),
                    format: format.clone(),
                    size_bytes,
                    source_url: source_url.to_owned(),
                    created: Instant::now(),
                },
            );
            display.push(MediaCandidate {
                id,
                title,
                format,
                size_bytes,
            });
        }
        // 上限を超えたら古い候補から捨てる。
        while inner.candidates.len() > MAX_CANDIDATES {
            let oldest = inner
                .candidates
                .iter()
                .min_by_key(|(_, record)| record.created)
                .map(|(id, _)| id.clone());
            match oldest {
                Some(id) => {
                    inner.candidates.remove(&id);
                }
                None => break,
            }
        }
        display
    }

    /// ページ内のメディア候補一覧を返す（専用コマンド用）。
    /// 直接メディアリンクの場合は候補1件、HTMLでなければ空。
    /// 候補URLは返さず、選択は候補IDで受ける。
    pub fn list_page_candidates(&self, url: &str) -> Result<Vec<MediaCandidate>, String> {
        let settings = self.settings()?;
        validate_url(url).map_err(|error| error.to_string())?;
        let options = self.direct_options(&settings, None);
        let control = DirectControl::new();
        if is_direct_media_url(url) {
            return Ok(self.register_candidates(url, None, &[url.to_owned()], &settings, &control));
        }
        match explore_page(url, &options, &control) {
            Ok(Some(page)) => Ok(self.register_candidates(
                url,
                page.title.as_deref(),
                &page.candidates,
                &settings,
                &control,
            )),
            Ok(None) => Ok(Vec::new()),
            Err(error) => Err(error.to_string()),
        }
    }

    fn take_candidate(&self, candidate_id: &str) -> Option<CandidateRecord> {
        let mut inner = self.lock_inner();
        inner
            .candidates
            .retain(|_, record| record.created.elapsed() < CANDIDATE_TTL);
        inner
            .candidates
            .get(candidate_id)
            .map(|record| CandidateRecord {
                url: record.url.clone(),
                title: record.title.clone(),
                format: record.format.clone(),
                size_bytes: record.size_bytes,
                source_url: record.source_url.clone(),
                created: record.created,
            })
    }

    /// 設定と画面の指定からダウンロード要求を作る。
    fn build_request(
        settings: &AppSettings,
        options: &StartDownloadOptions,
    ) -> Result<DownloadRequest, String> {
        let mut request = settings.request_for(options.url.trim().to_owned());
        if let Some(kind) = options.kind {
            request.kind = kind;
        }
        // 画面は画質を常に明示する。未指定は最高画質。
        request.quality = options.max_height.map_or(Quality::Best, Quality::MaxHeight);
        if let Some(value) = options.playlist {
            request.playlist = value;
        }
        if options.playlist_items.is_some() {
            request.playlist_items.clone_from(&options.playlist_items);
            request.playlist = true;
        }
        if let Some(value) = options.playlist_item {
            request.playlist_item = value;
        }
        if let Some(value) = options.embed_subtitles {
            request.embed_subtitles = value;
        }
        if let Some(value) = options.embed_metadata {
            request.embed_metadata = value;
        }
        if let Some(value) = options.embed_thumbnail {
            request.embed_thumbnail = value;
        }
        if let Some(output_dir) = options
            .output_dir
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
        {
            request.output_dir = PathBuf::from(output_dir);
        }
        if let Some(downloader) = options.downloader {
            request.external_downloader = downloader;
        }
        // 接続数は同時ダウンロード数との掛け算で合計上限に収める。
        request.aria2c_connections = effective_connections(
            request.aria2c_connections,
            settings.max_concurrent_downloads,
        );
        request.direct_connections = effective_connections(
            request.direct_connections,
            settings.max_concurrent_downloads,
        );
        // Androidではaria2cをアプリへ同梱するため、PATH確認はしない。
        #[cfg(not(target_os = "android"))]
        if request.external_downloader == ExternalDownloader::Aria2c
            && !external_downloader_available(ExternalDownloader::Aria2c)
        {
            return Err(
                "aria2cが見つかりません。aria2cを導入してPATHへ入れるか、                 設定のダウンローダーを標準に戻してください。                 勝手にダウンロードやインストールはしません"
                    .to_owned(),
            );
        }
        // URLや画質の間違いは、キューへ入れる前に知らせる。
        build_download_args(&request).map_err(|error| error.to_string())?;
        Ok(request)
    }

    /// ダウンロードをキューへ入れ、ジョブIDの一覧を返す。
    ///
    /// プレイリスト項目が渡された場合は、選択項目の元の順序どおりに
    /// 項目ごとに別ジョブへ展開する。履歴・Downloads公開・失敗の
    /// 切り分けが項目単位になり、戻り値のジョブID一覧も選択項目と
    /// 1対1に対応する。項目URLが無い項目は、番号指定
    /// （--playlist-items）の項目単位ジョブで受ける。
    /// 進捗は `on_progress` へ随時送る。同時実行数を超えた分は待機する。
    /// 開始応答はキューへ入れた時点で即時に返し、情報取得や
    /// ダウンロードの完了は待たない。queuedイベントとワーカー起動は
    /// 応答より先に起きることがあるため、画面側は未知ジョブIDの
    /// イベントを一時保持してID登録後に再生すること。
    #[allow(clippy::needless_pass_by_value)] // 項目ごとに複製して使うため所有型で受ける
    #[allow(clippy::too_many_lines)]
    pub fn start_download(
        self: &Arc<Self>,
        options: StartDownloadOptions,
        on_progress: impl Fn(ProgressEvent) + Send + Sync + 'static,
    ) -> Result<Vec<u64>, String> {
        let settings = self.settings()?;
        let callback: ProgressCallback = Arc::new(on_progress);

        // 候補IDはキューへ入れる前に有効期限を確認する。
        if let Some(candidate_id) = &options.candidate_id {
            if self.take_candidate(candidate_id).is_none() {
                return Err(
                    "候補の有効期限が切れています。もう一度リンクを取得してください".to_owned(),
                );
            }
        }
        let plan = plan_playlist(options.playlist_entries.clone().unwrap_or_default());
        let mut plans: Vec<(DownloadRequest, Option<MediaIdentity>, Option<String>)> = Vec::new();
        match plan {
            PlaylistPlan::Single => {
                let request = Self::build_request(&settings, &options)?;
                plans.push((request, options.media.clone(), options.candidate_id.clone()));
            }
            PlaylistPlan::Expand { entries } => {
                for planned in &entries {
                    let (entry, by_index) = match planned {
                        PlaylistEntryPlan::Url(entry) => (entry, false),
                        PlaylistEntryPlan::ByIndex(entry) => (entry, true),
                    };
                    let mut item_options = options.clone();
                    if by_index {
                        // URLが無い項目は、元のプレイリストURLと番号で拾う。
                        item_options.playlist = Some(true);
                        item_options.playlist_items = entry.index.map(|index| vec![index]);
                    } else {
                        item_options
                            .url
                            .clone_from(entry.url.as_ref().expect("validated url"));
                        item_options.playlist = Some(false);
                        item_options.playlist_items = None;
                    }
                    item_options.playlist_entries = None;
                    item_options.candidate_id = None;
                    // プレイリスト項目は、すずめ便でページ探索を飛ばす。
                    item_options.playlist_item = Some(true);
                    item_options.media = Some(MediaIdentity {
                        media_id: entry.media_id.clone(),
                        title: entry.title.clone(),
                        uploader: entry.uploader.clone(),
                        duration_seconds: entry.duration_seconds,
                        extractor: options
                            .media
                            .as_ref()
                            .and_then(|media| media.extractor.clone()),
                    });
                    let request = Self::build_request(&settings, &item_options)?;
                    plans.push((request, item_options.media.clone(), None));
                }
            }
        }

        let total_jobs = plans.len();
        let mut queued_events = Vec::new();
        let mut job_ids = Vec::new();
        {
            let mut inner = self.lock_inner();
            inner
                .queue
                .set_max_concurrent(settings.max_concurrent_downloads);
            // 終了済みジョブの蓄積を整理してから入れる。
            inner.queue.prune_finished();
            let already_active = inner.queue.summary().running + inner.queue.summary().queued;
            for (position, (request, media, candidate_id)) in plans.into_iter().enumerate() {
                let mut event = ProgressEvent::for_request(0, "queued", &request);
                let title = media
                    .as_ref()
                    .and_then(|media| media.title.clone())
                    .or_else(|| options.media.as_ref().and_then(|media| media.title.clone()));
                let job_id = inner.queue.enqueue(request);
                event.job_id = job_id;
                event.index = Some(position + 1);
                event.total_jobs = Some(total_jobs);
                event.title.clone_from(&title);
                event.activity = Some("待機中".to_owned());
                event.stage = Some("queued".to_owned());
                event.wait_reason = Some(
                    if already_active + position < settings.max_concurrent_downloads {
                        "まもなく始まります".to_owned()
                    } else {
                        format!(
                        "同時に進める数（{}件）が実行中のため待っています。終わり次第、自動で始まります",
                        settings.max_concurrent_downloads
                    )
                    },
                );
                inner.controls.insert(job_id, JobControl::new());
                inner.callbacks.insert(job_id, callback.clone());
                inner.job_meta.insert(
                    job_id,
                    JobMeta {
                        index: position + 1,
                        total_jobs,
                        title,
                        started_at: None,
                    },
                );
                if let Some(media) = media {
                    inner.identities.insert(job_id, media);
                }
                if let Some(candidate_id) = candidate_id {
                    inner.job_candidates.insert(job_id, candidate_id);
                }
                inner.last_progress.insert(job_id, event.clone());
                queued_events.push(event);
                job_ids.push(job_id);
            }
        }
        for event in queued_events {
            self.emit(&callback, event);
        }
        self.pump();
        Ok(job_ids)
    }

    /// ダウンロードをキャンセルする。対象が無ければfalse。
    pub fn cancel_download(&self, job_id: u64) -> bool {
        let (outcome, callback, identity, request, last) = {
            let mut inner = self.lock_inner();
            let outcome = inner.queue.cancel(job_id);
            if outcome == CancelOutcome::CancelRunning {
                if let Some(control) = inner.controls.get(&job_id) {
                    control.cancel.store(true, Ordering::SeqCst);
                    control.direct.cancel();
                    control.update_shared_stage(
                        "cancel",
                        "キャンセルを頼みました。止まるまで少し待ってください",
                        None,
                    );
                }
            }
            let request = inner.queue.job(job_id).map(|job| job.request.clone());
            let callback = inner.callbacks.get(&job_id).cloned();
            let identity = inner.identities.get(&job_id).cloned();
            let last = inner.last_progress.get(&job_id).cloned();
            (outcome, callback, identity, request, last)
        };
        match outcome {
            CancelOutcome::NotFound | CancelOutcome::AlreadyFinished => false,
            CancelOutcome::CancelRunning => {
                // 止まるまでの間も、頼んだことが分かるように知らせる。
                if let (Some(callback), Some(mut event)) = (callback, last) {
                    event.activity =
                        Some("キャンセルを頼みました。止まるまで少し待ってください".to_owned());
                    event.stage = Some("cancel".to_owned());
                    event.stage_deadline_seconds = None;
                    self.emit(&callback, event);
                }
                true
            }
            CancelOutcome::CancelledWhileQueued => {
                // プロセスは動いていないので、ここで履歴と通知まで済ませる。
                if let Some(request) = &request {
                    self.record_history(
                        request,
                        identity.as_ref(),
                        HistoryStatus::Cancelled,
                        None,
                        request.external_downloader,
                    );
                }
                if let Some(callback) = callback {
                    let mut event = match &request {
                        Some(request) => ProgressEvent::for_request(job_id, "cancelled", request),
                        None => ProgressEvent::new(job_id, "cancelled"),
                    };
                    event.message = Some("キャンセルしました".to_owned());
                    event.title = identity.as_ref().and_then(|media| media.title.clone());
                    event.activity = Some("キャンセル済み".to_owned());
                    self.emit(&callback, event);
                }
                self.cleanup_job(job_id);
                true
            }
        }
    }

    /// すずめ便のダウンロードを一時停止する。
    /// すずめ便以外・標準へ戻した後・終了済みではfalse。
    pub fn pause_download(&self, job_id: u64) -> bool {
        self.set_paused(job_id, true)
    }

    /// すずめ便のダウンロードを再開する。条件は一時停止と同じ。
    pub fn resume_download(&self, job_id: u64) -> bool {
        self.set_paused(job_id, false)
    }

    fn set_paused(&self, job_id: u64, paused: bool) -> bool {
        let (control, request, callback, last) = {
            let inner = self.lock_inner();
            let Some(job) = inner.queue.job(job_id) else {
                return false;
            };
            if job.state.is_finished()
                || job.request.external_downloader != ExternalDownloader::Suzumebin
            {
                return false;
            }
            let Some(control) = inner.controls.get(&job_id).cloned() else {
                return false;
            };
            if control.fallback_decided.load(Ordering::SeqCst) {
                return false;
            }
            // 一時停止は、すずめ便で実際にダウンロードしている間だけ。
            // 情報取得・探索中に押せると、再開まで無期限に止まってしまう。
            if !control.direct_active.load(Ordering::SeqCst) {
                return false;
            }
            if !paused && !control.direct.is_paused() {
                return false;
            }
            (
                control,
                job.request.clone(),
                inner.callbacks.get(&job_id).cloned(),
                inner.last_progress.get(&job_id).cloned(),
            )
        };
        if paused {
            control.direct.pause();
            control.update_shared_stage("download", "一時停止中", None);
        } else {
            control.direct.resume();
            control.update_shared_stage("download", "ダウンロード中", None);
        }
        if let Some(callback) = callback {
            let mut event =
                last.unwrap_or_else(|| ProgressEvent::for_request(job_id, "downloading", &request));
            "downloading".clone_into(&mut event.status);
            ExternalDownloader::Suzumebin
                .as_str()
                .clone_into(&mut event.downloader);
            event.connections = Some(request.direct_connections);
            event.stage = Some("download".to_owned());
            event.stage_deadline_seconds = None;
            event.activity = Some(
                if paused {
                    "一時停止中"
                } else {
                    "ダウンロード中"
                }
                .to_owned(),
            );
            event.paused = paused;
            event.message = Some(
                if paused {
                    "一時停止しました"
                } else {
                    "再開しました"
                }
                .to_owned(),
            );
            self.emit(&callback, event);
        }
        true
    }

    /// 進捗イベントへ、何件中何件目か・題名・経過秒数を補う。
    fn decorate_event(&self, event: &mut ProgressEvent) {
        let mut inner = self.lock_inner();
        if let Some(meta) = inner.job_meta.get_mut(&event.job_id) {
            if event.index.is_none() {
                event.index = Some(meta.index);
            }
            if event.total_jobs.is_none() {
                event.total_jobs = Some(meta.total_jobs);
            }
            if event.title.is_none() {
                event.title.clone_from(&meta.title);
            } else if meta.title.is_none() {
                meta.title.clone_from(&event.title);
            }
            if matches!(
                event.status.as_str(),
                "fetching_info" | "downloading" | "processing"
            ) && meta.started_at.is_none()
            {
                meta.started_at = Some(Instant::now());
            }
            if event.elapsed_seconds.is_none() {
                event.elapsed_seconds = meta.started_at.map(|started| started.elapsed().as_secs());
            }
        }
        if let Some(activity) = &event.activity {
            event.activity = Some(mask_sensitive_text(activity));
        }
        if let Some(message) = &event.message {
            event.message = Some(mask_sensitive_text(message));
        }
        if let Some(notice) = &event.notice {
            event.notice = Some(mask_sensitive_text(notice));
        }
    }

    /// 進捗イベントを送り、一時停止・再開時の表示用に控える。
    fn emit(&self, callback: &ProgressCallback, mut event: ProgressEvent) {
        self.decorate_event(&mut event);
        {
            let mut inner = self.lock_inner();
            inner.last_progress.insert(event.job_id, event.clone());
        }
        callback(event);
    }

    /// 段階を更新して、すぐ画面へ送る。
    #[allow(clippy::too_many_arguments)]
    fn emit_stage(
        &self,
        job_id: u64,
        request: &DownloadRequest,
        callback: &ProgressCallback,
        shared: &SharedStage,
        status: &str,
        stage: &str,
        activity: &str,
        deadline_seconds: Option<u64>,
    ) {
        {
            let mut shared_state = shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            status.clone_into(&mut shared_state.status);
            stage.clone_into(&mut shared_state.stage);
            activity.clone_into(&mut shared_state.activity);
            shared_state.deadline_seconds = deadline_seconds;
            request
                .external_downloader
                .as_str()
                .clone_into(&mut shared_state.downloader);
        }
        let mut event = ProgressEvent::for_request(job_id, status, request);
        event.activity = Some(activity.to_owned());
        event.stage = Some(stage.to_owned());
        event.stage_deadline_seconds = deadline_seconds;
        self.emit(callback, event);
    }

    /// 5秒ごとに現在の段階を送り直す。同じ内容の再送は行モデルの
    /// 停滞判定をリセットしないため、止まっている場合は注記が出る。
    fn spawn_heartbeat(
        self: &Arc<Self>,
        job_id: u64,
        callback: &ProgressCallback,
        shared: &SharedStage,
    ) -> HeartbeatGuard {
        let done = Arc::new(AtomicBool::new(false));
        let engine = Arc::clone(self);
        let callback = callback.clone();
        let shared = Arc::clone(shared);
        let thread_done = Arc::clone(&done);
        let handle = std::thread::Builder::new()
            .name(format!("toribako-heartbeat-{job_id}"))
            .spawn(move || {
                let mut waited = Duration::ZERO;
                while !thread_done.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(100));
                    waited += Duration::from_millis(100);
                    if waited < Duration::from_secs(5) {
                        continue;
                    }
                    waited = Duration::ZERO;
                    if thread_done.load(Ordering::SeqCst) {
                        break;
                    }
                    let state = shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    let mut event = ProgressEvent::new(job_id, &state.status);
                    event.downloader = state.downloader;
                    event.activity = Some(state.activity);
                    event.stage = Some(state.stage);
                    event.stage_deadline_seconds = state.deadline_seconds;
                    event.notice = state.notice;
                    engine.emit(&callback, event);
                }
            })
            .ok();
        HeartbeatGuard { done, handle }
    }

    fn cleanup_job(&self, job_id: u64) {
        let mut inner = self.lock_inner();
        inner.controls.remove(&job_id);
        inner.callbacks.remove(&job_id);
        inner.identities.remove(&job_id);
        inner.job_candidates.remove(&job_id);
        inner.last_progress.remove(&job_id);
        inner.job_meta.remove(&job_id);
        // 終了済みジョブをキューへ溜め続けない。
        inner.queue.remove_finished(job_id);
        inner.queue.prune_finished();
    }

    /// ワーカーがpanicしたときの後片付け。失敗イベントを出し、
    /// 実行枠を空けて次のジョブへ進める。
    fn handle_worker_panic(
        &self,
        job_id: u64,
        request: &DownloadRequest,
        control: &Arc<JobControl>,
        callback: &ProgressCallback,
    ) {
        control.cancel.store(true, Ordering::SeqCst);
        control.direct.cancel();
        let identity = self.lock_inner().identities.get(&job_id).cloned();
        let already_finished = self
            .lock_inner()
            .queue
            .job(job_id)
            .is_some_and(|job| job.state.is_finished());
        if already_finished {
            return;
        }
        // finish_job自体が失敗しても、キューと通知だけは進める。
        let finished = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.finish_job(
                job_id,
                request,
                identity.as_ref(),
                HistoryStatus::Failed,
                Vec::new(),
                Some("内部エラーでダウンロードを止めました。もう一度試してください".to_owned()),
                request.external_downloader,
                callback,
            );
        }));
        if finished.is_err() {
            {
                let mut inner = self.lock_inner();
                inner
                    .queue
                    .fail(job_id, "内部エラーでダウンロードを止めました".to_owned());
            }
            let mut event = ProgressEvent::for_request(job_id, "failed", request);
            event.message =
                Some("内部エラーでダウンロードを止めました。もう一度試してください".to_owned());
            event.activity = Some("失敗".to_owned());
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.emit(callback, event);
            }));
        }
    }

    /// 開始できるジョブをワーカースレッドで始める。
    #[allow(clippy::type_complexity)]
    fn pump(self: &Arc<Self>) {
        let (started, queued_events): (
            Vec<(u64, DownloadRequest, Arc<JobControl>, ProgressCallback)>,
            Vec<(ProgressCallback, ProgressEvent)>,
        ) = {
            let mut inner = self.lock_inner();
            inner.queue.prune_finished();
            let mut started = Vec::new();
            for job_id in inner.queue.start_next() {
                let request = inner.queue.job(job_id).map(|job| job.request.clone());
                let control = inner.controls.get(&job_id).cloned();
                let callback = inner.callbacks.get(&job_id).cloned();
                match (request, control, callback) {
                    (Some(request), Some(control), Some(callback)) => {
                        started.push((job_id, request, control, callback));
                    }
                    _ => {
                        // 操作ハンドルが無いジョブを実行枠に残さない。
                        inner.queue.fail(
                            job_id,
                            "内部エラーでダウンロードを始められませんでした".to_owned(),
                        );
                    }
                }
            }
            // 待機中の行へ、待っている理由を送り直す。
            let max_concurrent = inner.queue.max_concurrent();
            let mut queued_events = Vec::new();
            let queued_ids: Vec<u64> = inner
                .queue
                .jobs()
                .iter()
                .filter(|job| matches!(job.state, DownloadState::Queued))
                .map(|job| job.id)
                .collect();
            for job_id in queued_ids {
                if let (Some(callback), Some(request)) = (
                    inner.callbacks.get(&job_id).cloned(),
                    inner.queue.job(job_id).map(|job| job.request.clone()),
                ) {
                    let mut event = ProgressEvent::for_request(job_id, "queued", &request);
                    event.activity = Some("待機中".to_owned());
                    event.stage = Some("queued".to_owned());
                    event.wait_reason = Some(format!(
                        "同時に進める数（{max_concurrent}件）が実行中のため待っています。終わり次第、自動で始まります"
                    ));
                    queued_events.push((callback, event));
                }
            }
            (started, queued_events)
        };
        for (callback, event) in queued_events {
            self.emit(&callback, event);
        }
        for (job_id, request, control, callback) in started {
            let engine = Arc::clone(self);
            let spawn_request = request.clone();
            let spawn_control = Arc::clone(&control);
            let spawn_callback = callback.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("toribako-job-{job_id}"))
                .spawn(move || {
                    // panicしてもcleanupとpumpを必ず実行し、実行枠を
                    // 永久に占有しない。
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        engine.run_job(job_id, &spawn_request, &spawn_control, &spawn_callback);
                    }));
                    if result.is_err() {
                        engine.handle_worker_panic(
                            job_id,
                            &spawn_request,
                            &spawn_control,
                            &spawn_callback,
                        );
                    }
                    engine.cleanup_job(job_id);
                    engine.pump();
                });
            if spawned.is_err() {
                self.handle_worker_panic(job_id, &request, &control, &callback);
                self.cleanup_job(job_id);
                self.pump();
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn run_job(
        self: &Arc<Self>,
        job_id: u64,
        request: &DownloadRequest,
        control: &Arc<JobControl>,
        callback: &ProgressCallback,
    ) {
        // 段階とハートビート。探索・情報取得・切り替え・ダウンロードの
        // どこで待っているかと期限を、5秒ごとに送り直す。
        let shared_stage: SharedStage = Arc::new(Mutex::new(StageState {
            status: "fetching_info".to_owned(),
            stage: "info".to_owned(),
            activity: "情報を取得中".to_owned(),
            deadline_seconds: Some(EXTRACTION_IDLE_TIMEOUT_SECONDS),
            downloader: request.external_downloader.as_str().to_owned(),
            notice: None,
        }));
        *control
            .shared_stage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&shared_stage));
        let _heartbeat = self.spawn_heartbeat(job_id, callback, &shared_stage);
        self.run_job_inner(job_id, request, control, callback, &shared_stage);
    }

    #[allow(clippy::too_many_lines)]
    fn run_job_inner(
        self: &Arc<Self>,
        job_id: u64,
        request: &DownloadRequest,
        control: &Arc<JobControl>,
        callback: &ProgressCallback,
        shared_stage: &SharedStage,
    ) {
        #[cfg(test)]
        assert!(
            !self.panic_next_job.swap(false, Ordering::SeqCst),
            "テスト用のワーカーpanic"
        );
        // identityの有無によらず、冒頭で開始イベントを送る。
        // 項目ジョブでも抽出に何分もかかることがあり、ここで知らせないと
        // 画面は初期値の「待機中」のまま止まって見える。
        // 何件中何件目かと題名はemit側で補う。
        {
            let identity_title = self
                .lock_inner()
                .identities
                .get(&job_id)
                .and_then(|identity| identity.title.clone());
            let mut event = ProgressEvent::for_request(job_id, "fetching_info", request);
            event.title = identity_title;
            let suzumebin = request.external_downloader == ExternalDownloader::Suzumebin;
            event.activity = Some(
                if suzumebin {
                    "準備中"
                } else {
                    "情報を取得中"
                }
                .to_owned(),
            );
            event.stage = Some(if suzumebin { "prepare" } else { "info" }.to_owned());
            event.stage_deadline_seconds = Some(EXTRACTION_IDLE_TIMEOUT_SECONDS);
            event.elapsed_seconds = Some(0);
            self.emit(callback, event);
        }
        let settings = match self.settings() {
            Ok(settings) => settings,
            Err(message) => {
                self.finish_job(
                    job_id,
                    request,
                    None,
                    HistoryStatus::Failed,
                    Vec::new(),
                    Some(message),
                    request.external_downloader,
                    callback,
                );
                return;
            }
        };
        let cancel = &control.cancel;
        let mut identity = self.lock_inner().identities.get(&job_id).cloned();

        // すずめ便は直接リンク・ページ候補・形式の直接URLを自分で解決するため、
        // ここでのyt-dlp情報取得は標準/aria2cのときだけ行う。
        if identity.is_none()
            && request.external_downloader != ExternalDownloader::Suzumebin
            && !cancel.load(Ordering::SeqCst)
        {
            let stage_engine = Arc::clone(self);
            let stage_callback = callback.clone();
            let stage_shared = Arc::clone(shared_stage);
            let stage_request = request.clone();
            if let Ok(info) = self.fetch_info_with_cancel(
                &request.url,
                request.playlist,
                &control.cancel,
                true,
                &mut |activity| {
                    stage_engine.emit_stage(
                        job_id,
                        &stage_request,
                        &stage_callback,
                        &stage_shared,
                        "fetching_info",
                        "info",
                        activity,
                        Some(EXTRACTION_IDLE_TIMEOUT_SECONDS),
                    );
                },
            ) {
                identity = Some(MediaIdentity::from(&info));
                let mut inner = self.lock_inner();
                inner
                    .queue
                    .set_media_identity(job_id, info.title.clone(), info.id.clone());
                if let Some(identity) = &identity {
                    inner.identities.insert(job_id, identity.clone());
                }
            }
        }

        if cancel.load(Ordering::SeqCst) {
            self.finish_job(
                job_id,
                request,
                identity.as_ref(),
                HistoryStatus::Cancelled,
                Vec::new(),
                Some("キャンセルしました".to_owned()),
                request.external_downloader,
                callback,
            );
            return;
        }

        let mut fallback_notice: Option<String> = None;
        // 標準経路で実際に取得する要求。候補・直接リンクから戻す場合は
        // URLだけ差し替える（履歴には元の要求を使う）。
        let mut standard_request = request.clone();
        if request.external_downloader == ExternalDownloader::Suzumebin {
            match self.run_suzumebin(
                job_id,
                request,
                &settings,
                control,
                callback,
                &mut identity,
                shared_stage,
            ) {
                SuzumebinOutcome::Done {
                    status,
                    outputs,
                    message,
                } => {
                    self.finish_job(
                        job_id,
                        request,
                        identity.as_ref(),
                        status,
                        outputs,
                        message,
                        ExternalDownloader::Suzumebin,
                        callback,
                    );
                    return;
                }
                SuzumebinOutcome::Fallback {
                    notice,
                    fallback_url,
                } => {
                    control.fallback_decided.store(true, Ordering::SeqCst);
                    control.direct.resume();
                    if let Some(url) = fallback_url {
                        standard_request.url = url;
                    }
                    standard_request.external_downloader = ExternalDownloader::Standard;
                    // 標準へ戻したことを画面へ知らせる。次に情報取得が始まる。
                    {
                        let mut state = shared_stage
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.notice = Some(notice.clone());
                        "standard".clone_into(&mut state.downloader);
                    }
                    let mut event = ProgressEvent::new(job_id, "fetching_info");
                    ExternalDownloader::Standard
                        .as_str()
                        .clone_into(&mut event.downloader);
                    event.connections = None;
                    event.paused = false;
                    event.notice = Some(notice.clone());
                    event.message = Some(notice.clone());
                    event.activity =
                        Some("すずめ便で扱えないため標準の方法へ切り替え中".to_owned());
                    event.stage = Some("fallback".to_owned());
                    event.stage_deadline_seconds = Some(EXTRACTION_IDLE_TIMEOUT_SECONDS);
                    event.title = identity.as_ref().and_then(|media| media.title.clone());
                    self.emit(callback, event);
                    fallback_notice = Some(notice);
                }
            }
        }

        let (status, outputs, message) = self.run_standard(
            job_id,
            &standard_request,
            &settings,
            control,
            callback,
            identity.as_ref(),
            shared_stage,
        );
        let message = match (fallback_notice, message) {
            (Some(notice), Some(message)) => Some(format!("{notice}（{message}）")),
            (Some(notice), None) => Some(notice),
            (None, message) => message,
        };
        let actual_downloader = if request.external_downloader == ExternalDownloader::Suzumebin {
            ExternalDownloader::Standard
        } else {
            request.external_downloader
        };
        self.finish_job(
            job_id,
            request,
            identity.as_ref(),
            status,
            outputs,
            message,
            actual_downloader,
            callback,
        );
    }

    /// すずめ便経路。扱えない場合は失敗させずFallbackを返し、
    /// 呼び出し側が標準経路で続ける。
    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    fn run_suzumebin(
        self: &Arc<Self>,
        job_id: u64,
        request: &DownloadRequest,
        settings: &AppSettings,
        control: &Arc<JobControl>,
        callback: &ProgressCallback,
        identity: &mut Option<MediaIdentity>,
        shared_stage: &SharedStage,
    ) -> SuzumebinOutcome {
        let candidate_id = self.lock_inner().job_candidates.get(&job_id).cloned();
        let mut extra_headers: Vec<(String, String)> = Vec::new();
        let (target_url, mut file_name) = if let Some(candidate_id) = candidate_id {
            let Some(record) = self.take_candidate(&candidate_id) else {
                return SuzumebinOutcome::Done {
                    status: HistoryStatus::Failed,
                    outputs: Vec::new(),
                    message: Some(
                        "候補の有効期限が切れています。もう一度リンクを取得してください".to_owned(),
                    ),
                };
            };
            if identity.is_none() {
                *identity = Some(MediaIdentity {
                    title: Some(record.title.clone()),
                    extractor: Some("suzumebin".to_owned()),
                    ..MediaIdentity::default()
                });
            }
            let name = suggested_file_name(&record.url).unwrap_or_else(|| {
                format!("{}.{}", sanitize_file_stem(&record.title), record.format)
            });
            (record.url, name)
        } else if is_direct_media_url(&request.url) {
            let name =
                suggested_file_name(&request.url).unwrap_or_else(|| "download.bin".to_owned());
            (request.url.clone(), name)
        } else if request.playlist_item || (request.playlist && request.playlist_items.is_some()) {
            // プレイリスト項目は動画ページであり、HTML探索は無駄で
            // 停滞の原因になる。情報取得へ直行する。
            self.emit_stage(
                job_id,
                request,
                callback,
                shared_stage,
                "fetching_info",
                "info",
                "情報を取得中（プレイリスト項目のためページ探索は省略）",
                Some(EXTRACTION_IDLE_TIMEOUT_SECONDS),
            );
            match self.suzumebin_from_info(
                job_id,
                request,
                control,
                identity,
                callback,
                shared_stage,
            ) {
                Ok((target, name, headers)) => {
                    extra_headers = headers;
                    (target, name)
                }
                Err(outcome) => return outcome,
            }
        } else {
            // ページ探索。候補1つならそのまま、複数なら候補選択が必要。
            self.emit_stage(
                job_id,
                request,
                callback,
                shared_stage,
                "fetching_info",
                "explore",
                "ページを探索中",
                Some(EXPLORE_PAGE_TIMEOUT_SECONDS),
            );
            let options = self.direct_options(settings, Some(request));
            match explore_page(&request.url, &options, &control.direct) {
                Ok(Some(page)) if page.candidates.len() == 1 => {
                    let target = page.candidates[0].clone();
                    if identity.is_none() {
                        *identity = Some(MediaIdentity {
                            title: page.title.clone(),
                            extractor: Some("suzumebin".to_owned()),
                            ..MediaIdentity::default()
                        });
                    }
                    let name =
                        suggested_file_name(&target).unwrap_or_else(|| "download.bin".to_owned());
                    (target, name)
                }
                Ok(Some(page)) if page.candidates.len() > 1 => {
                    // 候補一覧を登録し直して、画面で選んでもらう。
                    let _ = self.register_candidates(
                        &request.url,
                        page.title.as_deref(),
                        &page.candidates,
                        settings,
                        &control.direct,
                    );
                    return SuzumebinOutcome::Done {
                        status: HistoryStatus::Failed,
                        outputs: Vec::new(),
                        message: Some(format!(
                            "ページ内に候補が{}件あります。候補を選んでからダウンロードしてください",
                            page.candidates.len()
                        )),
                    };
                }
                Ok(_) => {
                    // HTMLでない、または候補なし。yt-dlp情報から形式を選ぶ。
                    match self.suzumebin_from_info(
                        job_id,
                        request,
                        control,
                        identity,
                        callback,
                        shared_stage,
                    ) {
                        Ok((target, name, headers)) => {
                            extra_headers = headers;
                            (target, name)
                        }
                        Err(outcome) => return outcome,
                    }
                }
                Err(error) => {
                    if is_safety_rejection(&error) {
                        return SuzumebinOutcome::Done {
                            status: if matches!(error, DirectError::Cancelled) {
                                HistoryStatus::Cancelled
                            } else {
                                HistoryStatus::Failed
                            },
                            outputs: Vec::new(),
                            message: Some(error.to_string()),
                        };
                    }
                    match self.suzumebin_from_info(
                        job_id,
                        request,
                        control,
                        identity,
                        callback,
                        shared_stage,
                    ) {
                        Ok((target, name, headers)) => {
                            extra_headers = headers;
                            (target, name)
                        }
                        Err(outcome) => return outcome,
                    }
                }
            }
        };

        // 埋め込み要求は経路によらず標準へ戻して知らせる。
        // 直接リンク・ページ候補でも黙って無視しない。標準経路では
        // 解決済みの対象URL（候補URL等）を取得する。
        let embed = EmbedRequests {
            subtitles: request.embed_subtitles,
            metadata: request.embed_metadata,
            thumbnail: request.embed_thumbnail,
        };
        if let Some(notice) = embed_fallback_notice(embed) {
            return SuzumebinOutcome::Fallback {
                notice: notice.to_owned(),
                fallback_url: Some(target_url),
            };
        }
        if control.cancel.load(Ordering::SeqCst) {
            return SuzumebinOutcome::Done {
                status: HistoryStatus::Cancelled,
                outputs: Vec::new(),
                message: Some("キャンセルしました".to_owned()),
            };
        }
        if let Err(error) = std::fs::create_dir_all(&request.output_dir) {
            return SuzumebinOutcome::Done {
                status: HistoryStatus::Failed,
                outputs: Vec::new(),
                message: Some(format!("保存先を作れませんでした: {error}")),
            };
        }
        file_name = unique_file_name(&request.output_dir, &file_name);
        self.emit_stage(
            job_id,
            request,
            callback,
            shared_stage,
            "downloading",
            "download",
            "ダウンロードを開始します",
            seconds_to_duration(settings.download_idle_timeout_seconds)
                .map(|duration| duration.as_secs()),
        );
        let title = identity.as_ref().and_then(|media| media.title.clone());
        let mut options = self.direct_options(settings, Some(request));
        options.extra_headers = extra_headers;
        control.direct_active.store(true, Ordering::SeqCst);
        #[cfg(target_os = "android")]
        let notification_key = format!("suzumebin-{job_id}");
        #[cfg(target_os = "android")]
        process::direct_notification_start(&notification_key);

        let started = Instant::now();
        let overall_timeout = seconds_to_duration(settings.download_timeout_seconds);
        let idle_timeout = seconds_to_duration(settings.download_idle_timeout_seconds);
        let mut last_bytes = 0_u64;
        let mut last_progress_at = Instant::now();
        let mut timeout_message: Option<String> = None;
        #[cfg(target_os = "android")]
        let mut last_notification_at = Instant::now()
            .checked_sub(Duration::from_secs(2))
            .unwrap_or_else(Instant::now);
        let result = download_direct(
            &target_url,
            &request.output_dir,
            &file_name,
            &options,
            &control.direct,
            &mut |progress| {
                let paused = progress.status == DirectProgressStatus::Paused;
                if progress.downloaded_bytes != last_bytes {
                    last_bytes = progress.downloaded_bytes;
                    last_progress_at = Instant::now();
                }
                // 時間切れは利用者のキャンセルと区別する。先に
                // キャンセルが頼まれていたら、そちらを優先する。
                if timeout_message.is_none() && !control.cancel.load(Ordering::SeqCst) {
                    if overall_timeout.is_some_and(|timeout| started.elapsed() >= timeout) {
                        timeout_message =
                            Some("タイムアウトしたため、ダウンロードを止めました".to_owned());
                        control.direct.cancel_for_timeout();
                    } else if !paused
                        && idle_timeout.is_some_and(|timeout| last_progress_at.elapsed() >= timeout)
                    {
                        timeout_message =
                            Some("進みがない状態が続いたため、ダウンロードを止めました".to_owned());
                        control.direct.cancel_for_timeout();
                    }
                }
                #[cfg(target_os = "android")]
                {
                    if process::direct_notification_cancelled(&notification_key) {
                        control.cancel.store(true, Ordering::SeqCst);
                        control.direct.cancel();
                    }
                    if last_notification_at.elapsed() >= Duration::from_secs(1) {
                        last_notification_at = Instant::now();
                        #[allow(
                            clippy::cast_possible_truncation,
                            clippy::cast_sign_loss,
                            clippy::cast_possible_wrap
                        )]
                        let percent = progress
                            .total_bytes
                            .filter(|total| *total > 0)
                            .map_or(-1, |total| (progress.downloaded_bytes * 100 / total) as i64);
                        process::direct_notification_update(&notification_key, percent, paused);
                    }
                }
                let mut event = ProgressEvent::for_request(job_id, "downloading", request);
                event.percent = progress
                    .total_bytes
                    .filter(|total| *total > 0)
                    .map(|total| {
                        #[allow(clippy::cast_precision_loss)]
                        {
                            progress.downloaded_bytes as f64 * 100.0 / total as f64
                        }
                    });
                event.total = progress.total_bytes.map(format_bytes);
                event.speed = if paused {
                    Some("0 B/s".to_owned())
                } else {
                    progress
                        .speed_bytes_per_second
                        .map(|speed| format!("{}/s", format_bytes(speed)))
                };
                event.eta = if paused {
                    None
                } else {
                    progress.eta_seconds.map(format_eta)
                };
                event.connections = Some(progress.connections);
                event.stage = Some("download".to_owned());
                event.stage_deadline_seconds = idle_timeout.map(|duration| duration.as_secs());
                event.paused = paused;
                event.activity = Some(
                    if paused {
                        "一時停止中"
                    } else {
                        "ダウンロード中"
                    }
                    .to_owned(),
                );
                event.elapsed_seconds = Some(started.elapsed().as_secs());
                event.title.clone_from(&title);
                self.emit(callback, event);
            },
        );
        control.direct_active.store(false, Ordering::SeqCst);
        #[cfg(target_os = "android")]
        process::direct_notification_stop(&notification_key);

        match result {
            Ok(result) => SuzumebinOutcome::Done {
                status: HistoryStatus::Completed,
                outputs: vec![result.path],
                message: None,
            },
            Err(DirectError::Cancelled) => SuzumebinOutcome::Done {
                status: HistoryStatus::Cancelled,
                outputs: Vec::new(),
                message: Some("キャンセルしました".to_owned()),
            },
            Err(DirectError::TimedOut) => {
                // 時間切れは失敗として扱い、再試行できるようにする。
                // 途中ファイルは残っているため、続きから取得できる。
                let base = timeout_message
                    .unwrap_or_else(|| "タイムアウトしたため、ダウンロードを止めました".to_owned());
                let part_exists = request
                    .output_dir
                    .join(format!("{file_name}.part"))
                    .exists();
                let message = if part_exists {
                    format!(
                        "{base}（途中ファイルは残してあります。再試行すると続きから取得できます）"
                    )
                } else {
                    base
                };
                SuzumebinOutcome::Done {
                    status: HistoryStatus::Failed,
                    outputs: Vec::new(),
                    message: Some(message),
                }
            }
            Err(error) => {
                let part_exists = request
                    .output_dir
                    .join(format!("{file_name}.part"))
                    .exists();
                let message = if part_exists {
                    format!(
                        "{error}（途中ファイルは残してあります。もう一度開始すると続きから取得できます）"
                    )
                } else {
                    error.to_string()
                };
                SuzumebinOutcome::Done {
                    status: HistoryStatus::Failed,
                    outputs: Vec::new(),
                    message: Some(message),
                }
            }
        }
    }

    /// yt-dlp情報から単一ファイル形式を選ぶ。
    /// 形式の直接URLとヘッダーは戻り値のメモリ上だけに置く。
    #[allow(clippy::too_many_arguments)]
    fn suzumebin_from_info(
        self: &Arc<Self>,
        job_id: u64,
        request: &DownloadRequest,
        control: &Arc<JobControl>,
        identity: &mut Option<MediaIdentity>,
        callback: &ProgressCallback,
        shared_stage: &SharedStage,
    ) -> Result<DirectTarget, SuzumebinOutcome> {
        self.emit_stage(
            job_id,
            request,
            callback,
            shared_stage,
            "fetching_info",
            "info",
            "情報を取得中",
            Some(EXTRACTION_IDLE_TIMEOUT_SECONDS),
        );
        let stage_engine = Arc::clone(self);
        let stage_callback = callback.clone();
        let stage_shared = Arc::clone(shared_stage);
        let stage_request = request.clone();
        let info = match self.fetch_info_with_cancel(
            &request.url,
            false,
            &control.cancel,
            false,
            &mut |activity| {
                stage_engine.emit_stage(
                    job_id,
                    &stage_request,
                    &stage_callback,
                    &stage_shared,
                    "fetching_info",
                    "info",
                    activity,
                    Some(EXTRACTION_IDLE_TIMEOUT_SECONDS),
                );
            },
        ) {
            Ok(info) => info,
            Err(message) => {
                if control.cancel.load(Ordering::SeqCst) {
                    return Err(SuzumebinOutcome::Done {
                        status: HistoryStatus::Cancelled,
                        outputs: Vec::new(),
                        message: Some("キャンセルしました".to_owned()),
                    });
                }
                // 情報取得が時間切れの場合は、標準経路で抽出をやり直しても
                // 同じく止まる可能性が高い。この曲は理由を残して失敗にし、
                // 次の曲へ進む（全体を1件で止めない）。
                if message.contains("止めました") || message.contains("タイムアウト") {
                    return Err(SuzumebinOutcome::Done {
                        status: HistoryStatus::Failed,
                        outputs: Vec::new(),
                        message: Some(format!("{message}（この曲は飛ばしました。再試行できます）")),
                    });
                }
                return Err(SuzumebinOutcome::Fallback {
                    notice:
                        "すずめ便で取得できる形式を確認できないため、標準の方法でダウンロードします"
                            .to_owned(),
                    fallback_url: None,
                });
            }
        };
        if identity.is_none() {
            *identity = Some(MediaIdentity::from(&info));
        }
        let embed = EmbedRequests {
            subtitles: request.embed_subtitles,
            metadata: request.embed_metadata,
            thumbnail: request.embed_thumbnail,
        };
        match select_direct_format(
            &info,
            request.kind,
            request.quality,
            embed,
            request.playlist,
        ) {
            Ok(selected) => {
                let stem = info
                    .title
                    .as_deref()
                    .map_or_else(|| "download".to_owned(), sanitize_file_stem);
                let file_name = format!("{stem}.{}", selected.ext);
                Ok((selected.url, file_name, selected.headers))
            }
            Err(fallback) => Err(SuzumebinOutcome::Fallback {
                notice: fallback.notice().to_owned(),
                fallback_url: None,
            }),
        }
    }

    /// 標準 / aria2c経路（yt-dlp実行）。すずめ便のフォールバック先でもある。
    #[allow(clippy::too_many_lines)]
    #[allow(clippy::too_many_arguments)]
    fn run_standard(
        self: &Arc<Self>,
        job_id: u64,
        request: &DownloadRequest,
        settings: &AppSettings,
        control: &Arc<JobControl>,
        callback: &ProgressCallback,
        identity: Option<&MediaIdentity>,
        shared_stage: &SharedStage,
    ) -> (HistoryStatus, Vec<PathBuf>, Option<String>) {
        let cancel = &control.cancel;
        let title = identity.as_ref().and_then(|media| media.title.clone());
        let args = match build_download_args(request) {
            Ok(args) => args,
            Err(error) => return (HistoryStatus::Failed, Vec::new(), Some(error.to_string())),
        };
        if let Err(error) = std::fs::create_dir_all(&request.output_dir) {
            return (
                HistoryStatus::Failed,
                Vec::new(),
                Some(format!("保存先を作れませんでした: {error}")),
            );
        }
        let limits = ProcessLimits {
            overall_timeout: seconds_to_duration(settings.download_timeout_seconds),
            idle_timeout: seconds_to_duration(settings.download_idle_timeout_seconds),
            // 抽出段階（最初の出力まで）は無出力60秒で止めて次へ進む。
            extraction_idle_timeout: Some(Duration::from_secs(EXTRACTION_IDLE_TIMEOUT_SECONDS)),
            max_line_bytes: MAX_OUTPUT_LINE_BYTES,
            max_total_bytes: None,
        };
        self.emit_stage(
            job_id,
            request,
            callback,
            shared_stage,
            "fetching_info",
            "info",
            "情報を取得中",
            Some(EXTRACTION_IDLE_TIMEOUT_SECONDS),
        );
        if request.external_downloader == ExternalDownloader::Suzumebin {
            // すずめ便から戻した場合は、方法表示を標準に保つ。
            let mut state = shared_stage
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            "standard".clone_into(&mut state.downloader);
        }
        let mut download_state = DownloadState::FetchingInfo;
        let mut outputs: Vec<PathBuf> = Vec::new();
        let mut error_message: Option<String> = None;
        let started_at = Instant::now();
        let mut last_activity: Option<String> = None;
        let mut last_activity_at: Option<Instant> = None;
        // すずめ便から標準へ戻した場合は、方法表示も標準にする。
        // 接続数はダウンロード開始後（aria2cのときだけ）見せる。
        let idle_deadline = seconds_to_duration(settings.download_idle_timeout_seconds)
            .map(|duration| duration.as_secs());
        let make_event =
            |status: &str, stage: &str, activity: Option<String>, deadline: Option<u64>| {
                let mut progress = ProgressEvent::for_request(job_id, status, request);
                if request.external_downloader == ExternalDownloader::Suzumebin {
                    ExternalDownloader::Standard
                        .as_str()
                        .clone_into(&mut progress.downloader);
                }
                progress.connections = if status == "downloading"
                    && request.external_downloader == ExternalDownloader::Aria2c
                {
                    Some(request.aria2c_connections)
                } else {
                    None
                };
                progress.title.clone_from(&title);
                progress.activity = activity;
                progress.stage = Some(stage.to_owned());
                progress.stage_deadline_seconds = deadline;
                progress.elapsed_seconds = Some(started_at.elapsed().as_secs());
                progress
            };
        let update_shared = |status: &str, stage: &str, activity: &str, deadline: Option<u64>| {
            let mut state = shared_stage
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            status.clone_into(&mut state.status);
            stage.clone_into(&mut state.stage);
            activity.clone_into(&mut state.activity);
            state.deadline_seconds = deadline;
        };
        let result = run_yt_dlp(
            &args,
            &limits,
            cancel,
            &mut |line| {
                let event = parse_output_line(line);
                download_state.apply(&event);
                match &event {
                    DownloadEvent::Progress {
                        percent,
                        total,
                        speed,
                        eta,
                    } => {
                        update_shared("downloading", "download", "ダウンロード中", idle_deadline);
                        let mut progress = make_event(
                            "downloading",
                            "download",
                            Some("ダウンロード中".to_owned()),
                            idle_deadline,
                        );
                        progress.percent = Some(*percent);
                        progress.total.clone_from(total);
                        progress.speed.clone_from(speed);
                        progress.eta.clone_from(eta);
                        last_activity.clone_from(&progress.activity);
                        last_activity_at = Some(Instant::now());
                        self.emit(callback, progress);
                    }
                    DownloadEvent::Destination(path) | DownloadEvent::Merging(path) => {
                        if !outputs.contains(path) {
                            outputs.push(path.clone());
                        }
                        let merging = matches!(event, DownloadEvent::Merging(_));
                        let (status, stage, activity, deadline) = if merging {
                            ("processing", "process", "映像と音声を結合中", None)
                        } else {
                            ("downloading", "download", "ダウンロード中", idle_deadline)
                        };
                        update_shared(status, stage, activity, deadline);
                        let mut progress =
                            make_event(status, stage, Some(activity.to_owned()), deadline);
                        progress.output_path = Some(path.to_string_lossy().into_owned());
                        last_activity.clone_from(&progress.activity);
                        last_activity_at = Some(Instant::now());
                        self.emit(callback, progress);
                    }
                    DownloadEvent::Processing(line) => {
                        let activity =
                            summarize_activity_line(line).unwrap_or_else(|| "仕上げ中".to_owned());
                        update_shared("processing", "process", &activity, None);
                        let progress = make_event("processing", "process", Some(activity), None);
                        last_activity.clone_from(&progress.activity);
                        last_activity_at = Some(Instant::now());
                        self.emit(callback, progress);
                    }
                    DownloadEvent::Error(message) => {
                        error_message = Some(mask_sensitive_text(&sanitize_message(message)));
                        let status = match download_state {
                            DownloadState::Downloading { .. } => "downloading",
                            DownloadState::Processing => "processing",
                            _ => "fetching_info",
                        };
                        let (stage, deadline) = match status {
                            "downloading" => ("download", idle_deadline),
                            "processing" => ("process", None),
                            _ => ("info", Some(EXTRACTION_IDLE_TIMEOUT_SECONDS)),
                        };
                        update_shared(status, stage, "取得先からエラーが出ています", deadline);
                        let progress = make_event(
                            status,
                            stage,
                            Some("取得先からエラーが出ています".to_owned()),
                            deadline,
                        );
                        self.emit(callback, progress);
                    }
                    DownloadEvent::Other(line) => {
                        // 抽出中の行・警告・リトライ表示を捨てない。
                        // 直近行の要約（URLや署名は伏せる）と経過を渡し、
                        // 何を待っているかが画面で分かるようにする。
                        let Some(activity) = summarize_activity_line(line) else {
                            return;
                        };
                        let now = Instant::now();
                        let same_recently = last_activity.as_deref() == Some(activity.as_str())
                            && last_activity_at
                                .is_some_and(|at| now.duration_since(at) < Duration::from_secs(10));
                        if same_recently {
                            return;
                        }
                        let status = match download_state {
                            DownloadState::Downloading { .. } => "downloading",
                            DownloadState::Processing => "processing",
                            _ => "fetching_info",
                        };
                        let (stage, deadline) = match status {
                            "downloading" => ("download", idle_deadline),
                            "processing" => ("process", None),
                            _ => ("info", Some(EXTRACTION_IDLE_TIMEOUT_SECONDS)),
                        };
                        update_shared(status, stage, &activity, deadline);
                        let progress = make_event(status, stage, Some(activity), deadline);
                        last_activity.clone_from(&progress.activity);
                        last_activity_at = Some(now);
                        self.emit(callback, progress);
                    }
                }
            },
            &mut |line| {
                // 抽出中の行（標準エラー側）を作業内容として届ける。
                // ダウンロード開始後は進捗表示を優先し、ここでは出さない。
                let status = shared_stage
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .status
                    .clone();
                if status != "fetching_info" {
                    return;
                }
                let Some(activity) = summarize_activity_line(line) else {
                    return;
                };
                self.emit_stage(
                    job_id,
                    request,
                    callback,
                    shared_stage,
                    "fetching_info",
                    "info",
                    &activity,
                    Some(EXTRACTION_IDLE_TIMEOUT_SECONDS),
                );
                if request.external_downloader == ExternalDownloader::Suzumebin {
                    let mut state = shared_stage
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    "standard".clone_into(&mut state.downloader);
                }
            },
        );

        let (status, message) = match result {
            Ok(result) => standard_outcome(result.end, error_message, &result.stderr_tail),
            Err(message) => (HistoryStatus::Failed, Some(message)),
        };
        (status, outputs, message)
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_job(
        &self,
        job_id: u64,
        request: &DownloadRequest,
        identity: Option<&MediaIdentity>,
        status: HistoryStatus,
        outputs: Vec<PathBuf>,
        message: Option<String>,
        actual_downloader: ExternalDownloader,
        callback: &ProgressCallback,
    ) {
        let existing: Vec<PathBuf> = outputs.into_iter().filter(|path| path.is_file()).collect();
        #[cfg(target_os = "android")]
        let (existing, message) = if status == HistoryStatus::Completed && !existing.is_empty() {
            let mut published = Vec::new();
            let mut failures = Vec::new();
            for path in &existing {
                match process::publish_to_downloads(path) {
                    Ok(name) => published.push(PathBuf::from(name)),
                    Err(error) => {
                        failures.push(error);
                        published.push(path.clone());
                    }
                }
            }
            let message = if failures.is_empty() {
                message
            } else {
                Some(format!(
                    "Downloadsへ公開できないファイルがありました（{}）。ファイルはアプリ内に保存されています",
                    failures.join(" / ")
                ))
            };
            (published, message)
        } else {
            (existing, message)
        };
        let output = existing.last().cloned();
        {
            let mut inner = self.lock_inner();
            match status {
                HistoryStatus::Completed => inner.queue.finish(job_id, true, output.clone()),
                HistoryStatus::Cancelled => {
                    inner.queue.cancel(job_id);
                }
                _ => inner.queue.fail(
                    job_id,
                    message.clone().unwrap_or_else(|| "失敗しました".to_owned()),
                ),
            }
        }
        self.record_history(
            request,
            identity,
            status,
            output.as_deref(),
            actual_downloader,
        );
        let status_name = match status {
            HistoryStatus::Completed => "completed",
            HistoryStatus::Cancelled => "cancelled",
            _ => "failed",
        };
        let mut event = ProgressEvent::new(job_id, status_name);
        actual_downloader.as_str().clone_into(&mut event.downloader);
        event.connections = None;
        event.stage = Some(
            match status {
                HistoryStatus::Completed => "completed",
                HistoryStatus::Cancelled => "cancelled",
                _ => "failed",
            }
            .to_owned(),
        );
        event.paused = false;
        event.percent = (status == HistoryStatus::Completed).then_some(100.0);
        event.output_path = output.map(|path| path.to_string_lossy().into_owned());
        event.message = message;
        event.title = identity.and_then(|media| media.title.clone());
        event.activity = Some(
            match status {
                HistoryStatus::Completed => "完了",
                HistoryStatus::Cancelled => "キャンセル済み",
                _ => "失敗",
            }
            .to_owned(),
        );
        self.emit(callback, event);
    }

    fn record_history(
        &self,
        request: &DownloadRequest,
        identity: Option<&MediaIdentity>,
        status: HistoryStatus,
        output: Option<&std::path::Path>,
        actual_downloader: ExternalDownloader,
    ) {
        let mut entry =
            DownloadHistoryEntry::new(now_unix_seconds(), &request.url, request.kind, status);
        if let Some(identity) = identity {
            entry.media_id.clone_from(&identity.media_id);
            entry.title.clone_from(&identity.title);
            entry.uploader.clone_from(&identity.uploader);
            entry.duration_seconds = identity.duration_seconds;
            entry.extractor.clone_from(&identity.extractor);
        }
        entry.downloader = Some(actual_downloader);
        entry.output_path = output.map(std::path::Path::to_path_buf);
        entry.file_size_bytes = output
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|metadata| metadata.len());
        let _ = append_history_entry(&self.history_path, &entry);
    }

    // -----------------------------------------------------------------------
    // アプリ更新（GitHub Releases）
    // -----------------------------------------------------------------------

    fn update_cache_path(&self) -> PathBuf {
        self.settings_path.parent().map_or_else(
            || PathBuf::from("update-check.json"),
            |parent| parent.join("update-check.json"),
        )
    }

    fn update_dir(&self) -> PathBuf {
        self.history_path
            .parent()
            .map_or_else(|| PathBuf::from("updates"), |parent| parent.join("updates"))
    }

    fn read_update_cache(&self) -> Option<(u64, ReleaseInfo)> {
        let text = std::fs::read_to_string(self.update_cache_path()).ok()?;
        let value: serde_json::Value = serde_json::from_str(&text).ok()?;
        let checked_at = value["checked_at_unix_seconds"].as_u64()?;
        let release: ReleaseInfo = serde_json::from_value(value["release"].clone()).ok()?;
        Some((checked_at, release))
    }

    fn write_update_cache(&self, release: &ReleaseInfo) {
        let value = serde_json::json!({
            "checked_at_unix_seconds": now_unix_seconds(),
            "release": release,
        });
        if let Some(parent) = self.update_cache_path().parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(self.update_cache_path(), value.to_string());
    }

    fn update_result(&self, release: Option<ReleaseInfo>, checked: bool) -> UpdateCheckResult {
        let latest_version = release.as_ref().map(|release| release.version.clone());
        let update_available = release.as_ref().is_some_and(|release| {
            release.apk.is_some() && is_newer_version(&release.version, &self.app_version)
        });
        // 新しい版はあるがarm64向けAPKが無い場合は、別ABIを選ばず
        // 更新できないことを知らせる。
        let message = release.as_ref().and_then(|release| {
            (release.apk.is_none() && is_newer_version(&release.version, &self.app_version)).then(
                || {
                    format!(
                        "新しい版{}がありますが、arm64向けAPKが無いためこの端末では更新できません",
                        release.version
                    )
                },
            )
        });
        let release_notes = release
            .as_ref()
            .and_then(|release| release.notes_summary.clone());
        UpdateCheckResult {
            current_version: self.app_version.clone(),
            latest_version,
            update_available,
            checked,
            release_notes,
            release,
            message,
        }
    }

    /// GitHub Releasesの最新版を確認する。
    /// 自動確認が切れている場合（forceでない）と、前回確認から
    /// 一定時間以内の場合は取得せず前回の結果を使う。
    /// 失敗時は静かに無視し、更新なしとして返す
    /// （forceの手動確認では理由をmessageへ入れる）。
    /// 取得先はGitHub公式ドメインだけ。個人情報・端末情報は送らない。
    pub fn check_update(&self, force: bool) -> UpdateCheckResult {
        self.check_update_with(force, || {
            let options = DirectDownloadOptions {
                allowed_hosts: Some(
                    UPDATE_ALLOWED_HOSTS
                        .iter()
                        .map(|host| (*host).to_owned())
                        .collect(),
                ),
                extra_headers: vec![(
                    "Accept".to_owned(),
                    "application/vnd.github+json".to_owned(),
                )],
                connect_timeout: Duration::from_secs(10),
                read_timeout: Duration::from_secs(20),
                ..DirectDownloadOptions::default()
            };
            let control = DirectControl::new();
            fetch_text_limited(UPDATE_API_URL, 1024 * 1024, &options, &control)
                .map_err(|error| error.to_string())
                .and_then(|json| parse_release_json(&json))
        })
    }

    /// 更新確認の本体。取得処理を差し替えられる形にして、
    /// 「forceでなければ失敗時に静か」「forceはキャッシュを迂回する」
    /// ことをテストで固定する。
    fn check_update_with(
        &self,
        force: bool,
        fetch: impl FnOnce() -> Result<ReleaseInfo, String>,
    ) -> UpdateCheckResult {
        let settings = self.settings().unwrap_or_default();
        if !force && !settings.update_check_enabled {
            let mut result = self.update_result(None, false);
            result.message = Some("自動確認は設定で切れています".to_owned());
            return result;
        }
        if !force {
            if let Some((checked_at, release)) = self.read_update_cache() {
                if now_unix_seconds().saturating_sub(checked_at) < UPDATE_CHECK_INTERVAL_SECONDS {
                    return self.update_result(Some(release), false);
                }
            }
        }
        match fetch() {
            Ok(release) => {
                self.write_update_cache(&release);
                self.lock_inner().cached_release = Some(release.clone());
                self.update_result(Some(release), true)
            }
            Err(message) => {
                let mut result =
                    self.update_result(self.lock_inner().cached_release.clone(), false);
                // 自動確認（forceでない）の失敗は静かに無視する。
                // 手動確認（force）では理由を知らせる。
                if force {
                    result.message = Some(format!("更新を確認できませんでした: {message}"));
                }
                result
            }
        }
    }

    /// 最新版APKをアプリ専用フォルダへダウンロードする。
    /// 大きさと、リリース資産にdigestがあればSHA-256を確認してから返す。
    /// チェックサム不一致時は途中ファイルも消して止まる。
    #[allow(clippy::too_many_lines)] // 確認・取得・検証・通知を1つの流れで見通すため
    pub fn download_update(
        &self,
        on_progress: impl Fn(UpdateProgressEvent) + Send + Sync,
    ) -> Result<UpdateDownloadResult, String> {
        let check = self.check_update(true);
        let release = check
            .release
            .ok_or_else(|| "更新情報を取得できませんでした".to_owned())?;
        if !is_newer_version(&release.version, &self.app_version) {
            return Err("新しい版はありません".to_owned());
        }
        let apk = release.apk.clone().ok_or_else(|| {
            "このリリースにはarm64向けAPKが無いため、この端末では更新できません".to_owned()
        })?;
        if !is_allowed_update_asset_url(&apk.download_url) {
            return Err("許可されていない取得先のため更新できません".to_owned());
        }
        // 取得前に大きさ上限を確認する（異常な資産でディスクを埋めない）。
        if apk.size_bytes > MAX_UPDATE_APK_BYTES {
            return Err(format!(
                "更新ファイルが大きすぎるため取得しません（{}バイト、上限{}バイト）",
                apk.size_bytes, MAX_UPDATE_APK_BYTES
            ));
        }
        let file_name = suggested_file_name(&apk.name)
            .filter(|name| name.to_ascii_lowercase().ends_with(".apk"))
            .unwrap_or_else(|| format!("toribako-{}-arm64.apk", release.version));
        let dir = self.update_dir();
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("保存先を作れませんでした: {error}"))?;
        // 前回の完了ファイルが残っていると上書き拒否になるため消す。
        // .partは再開用に残す。
        let _ = std::fs::remove_file(dir.join(&file_name));
        let options = DirectDownloadOptions {
            connections: 4,
            allowed_hosts: Some(
                UPDATE_ALLOWED_HOSTS
                    .iter()
                    .map(|host| (*host).to_owned())
                    .collect(),
            ),
            expected_sha256: apk.sha256.clone(),
            max_total_bytes: Some(MAX_UPDATE_APK_BYTES),
            ..DirectDownloadOptions::default()
        };
        let control = DirectControl::new();
        let result = download_direct(
            &apk.download_url,
            &dir,
            &file_name,
            &options,
            &control,
            &mut |progress| {
                on_progress(UpdateProgressEvent {
                    status: "downloading".to_owned(),
                    percent: progress
                        .total_bytes
                        .filter(|total| *total > 0)
                        .map(|total| {
                            #[allow(clippy::cast_precision_loss)]
                            {
                                progress.downloaded_bytes as f64 * 100.0 / total as f64
                            }
                        }),
                    downloaded_bytes: progress.downloaded_bytes,
                    total_bytes: progress.total_bytes.or(Some(apk.size_bytes)),
                    speed: progress
                        .speed_bytes_per_second
                        .map(|speed| format!("{}/s", format_bytes(speed))),
                    eta: progress.eta_seconds.map(format_eta),
                    message: None,
                    path: None,
                });
            },
        )
        .map_err(|error| {
            on_progress(UpdateProgressEvent {
                status: "failed".to_owned(),
                percent: None,
                downloaded_bytes: 0,
                total_bytes: Some(apk.size_bytes),
                speed: None,
                eta: None,
                message: Some(error.to_string()),
                path: None,
            });
            error.to_string()
        })?;
        if apk.size_bytes > 0 && result.bytes != apk.size_bytes {
            let _ = std::fs::remove_file(&result.path);
            return Err(format!(
                "更新ファイルの大きさが一致しません（{} / {}バイト）。インストールしません",
                result.bytes, apk.size_bytes
            ));
        }
        self.lock_inner().last_update_apk = Some(result.path.clone());
        on_progress(UpdateProgressEvent {
            status: "completed".to_owned(),
            percent: Some(100.0),
            downloaded_bytes: result.bytes,
            total_bytes: Some(result.bytes),
            speed: None,
            eta: None,
            message: Some(UPDATE_SIGNATURE_NOTE.to_owned()),
            path: Some(result.path.to_string_lossy().into_owned()),
        });
        Ok(UpdateDownloadResult {
            version: release.version,
            path: result.path.to_string_lossy().into_owned(),
            size_bytes: result.bytes,
            sha256: result.sha256,
            message: UPDATE_SIGNATURE_NOTE.to_owned(),
        })
    }

    /// ダウンロード済み更新APKのインストール画面を開く（Android）。
    /// 許可が無い場合は設定画面へ案内し、その旨をエラーで返す。
    /// 対象はアプリ専用フォルダ内のAPKだけに限る。
    pub fn install_update(&self, path: Option<&str>) -> Result<String, String> {
        let path = match path {
            Some(path) => PathBuf::from(path),
            None => self
                .lock_inner()
                .last_update_apk
                .clone()
                .ok_or_else(|| "更新ファイルがまだダウンロードされていません".to_owned())?,
        };
        let canonical =
            std::fs::canonicalize(&path).map_err(|_| "更新ファイルが見つかりません".to_owned())?;
        let update_dir = std::fs::canonicalize(self.update_dir())
            .map_err(|_| "更新ファイルが見つかりません".to_owned())?;
        if !canonical.starts_with(&update_dir)
            || canonical
                .extension()
                .is_none_or(|ext| !ext.eq_ignore_ascii_case("apk"))
        {
            return Err("更新ファイルの場所が正しくありません".to_owned());
        }
        #[cfg(target_os = "android")]
        {
            process::install_apk(&canonical)
        }
        #[cfg(not(target_os = "android"))]
        {
            Err(format!(
                "この環境ではインストール画面を開けません。ファイルはこちらです: {}（{UPDATE_SIGNATURE_NOTE}）",
                canonical.display()
            ))
        }
    }
}

/// すずめ便の取得先（URL・ファイル名・追加ヘッダー）。メモリ上のみ。
type DirectTarget = (String, String, Vec<(String, String)>);

/// すずめ便経路の結果。
enum SuzumebinOutcome {
    Done {
        status: HistoryStatus,
        outputs: Vec<PathBuf>,
        message: Option<String>,
    },
    /// 扱えないため標準経路へ戻す。文は画面への通知に使う。
    /// `fallback_url` がある場合は、そのURL（候補・直接リンク等）を
    /// 標準経路で取得する。履歴には元のURLを残す。
    Fallback {
        notice: String,
        fallback_url: Option<String>,
    },
}

/// 標準 / aria2c経路（yt-dlp）の終了を、履歴・画面の状態へ写す。
///
/// 時間切れ（全体・無出力）は利用者が押したキャンセルとは区別し、
/// 失敗として扱う。失敗行の「この曲を再試行」「失敗したN件を
/// 再試行」と、完了通知の失敗件数にそのまま乗る。
fn standard_outcome(
    end: ProcessEnd,
    error_message: Option<String>,
    stderr_tail: &[String],
) -> (HistoryStatus, Option<String>) {
    match end {
        ProcessEnd::Exited(exit) if exit.success => (HistoryStatus::Completed, None),
        ProcessEnd::Exited(exit) => (
            HistoryStatus::Failed,
            Some(error_message.unwrap_or_else(|| failure_message(stderr_tail, &exit.description))),
        ),
        ProcessEnd::Cancelled => (
            HistoryStatus::Cancelled,
            Some("キャンセルしました".to_owned()),
        ),
        ProcessEnd::TimedOut => (
            HistoryStatus::Failed,
            Some("タイムアウトしたため、ダウンロードを止めました".to_owned()),
        ),
        ProcessEnd::IdleTimedOut => (
            HistoryStatus::Failed,
            Some(
                "出力がない状態が続いたため止めました。この曲は飛ばして次へ進みます（再試行できます）"
                    .to_owned(),
            ),
        ),
        ProcessEnd::OutputTooLarge => (
            HistoryStatus::Failed,
            Some(format!(
                "yt-dlpの出力が大きすぎるため止めました（1行の上限{}KiB）",
                MAX_OUTPUT_LINE_BYTES / 1024
            )),
        ),
        ProcessEnd::ReadError(message) => (
            HistoryStatus::Failed,
            Some(format!("出力を読めなかったため止めました: {message}")),
        ),
    }
}

/// プライベート接続先・認証情報・スキーム等の安全拒否かどうか。
/// この場合は標準経路へ回さず、そのままエラーにする。
fn is_safety_rejection(error: &DirectError) -> bool {
    let text = error.to_string();
    text.contains("プライベート")
        || text.contains("認証情報")
        || text.contains("httpまたはhttps")
        || text.contains("許可されていない接続先")
        || matches!(error, DirectError::Cancelled)
}

/// 候補IDを作る。URLそのものは含めない。
fn candidate_id(counter: u64, url: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    counter.hash(&mut hasher);
    url.hash(&mut hasher);
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default()
        .hash(&mut hasher);
    format!("cand-{counter}-{:016x}", hasher.finish())
}

/// 保存ファイル名の幹として使える形にする。
fn sanitize_file_stem(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    let stem: String = trimmed.chars().take(120).collect();
    if stem.is_empty() {
        "download".to_owned()
    } else {
        stem
    }
}

/// 既存ファイルを上書きしない名前を選ぶ。
/// `.part` が残っている名前は再開のためそのまま使う。
fn unique_file_name(dir: &std::path::Path, file_name: &str) -> String {
    if !dir.join(file_name).exists() {
        return file_name.to_owned();
    }
    let (stem, ext) = match file_name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem.to_owned(), format!(".{ext}")),
        _ => (file_name.to_owned(), String::new()),
    };
    for number in 2..1000 {
        let candidate = format!("{stem} ({number}){ext}");
        if !dir.join(&candidate).exists() {
            return candidate;
        }
    }
    format!("{stem} ({}){ext}", now_unix_seconds())
}

fn format_bytes(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let value = bytes as f64;
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2}GiB", value / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.2}MiB", value / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1}KiB", value / 1024.0)
    } else {
        format!("{bytes}B")
    }
}

fn format_eta(seconds: u64) -> String {
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            (seconds % 3600) / 60,
            seconds % 60
        )
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

fn seconds_to_duration(seconds: u64) -> Option<Duration> {
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

fn now_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_engine(name: &str) -> (Arc<Engine>, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "seal-rust-engine-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let engine = Engine::new(dir.join("settings.json"), dir.join("history.jsonl"));
        (engine, dir)
    }

    #[test]
    fn settings_and_history_roundtrip() {
        let (engine, dir) = temp_engine("roundtrip");
        let settings = AppSettings {
            max_height: Some(720),
            output_dir: dir.join("out"),
            ..AppSettings::default()
        };
        engine.save_settings(&settings).expect("save settings");
        let loaded = engine.load_settings().expect("load settings");
        assert_eq!(loaded.settings.max_height, Some(720));

        let page = engine.list_history(10).expect("empty history");
        assert_eq!(page.entries, Vec::new());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_invalid_url_before_queue() {
        let (engine, dir) = temp_engine("invalid-url");
        let options = StartDownloadOptions {
            url: "--exec=calc".to_owned(),
            ..StartDownloadOptions::default()
        };
        assert!(engine.start_download(options, |_| {}).is_err());
        assert!(!engine.cancel_download(9999));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn playlist_options_deserialize() {
        let options: StartDownloadOptions = serde_json::from_value(serde_json::json!({
            "url": "https://example.com/playlist?list=abc",
            "playlist": true,
            "playlist_items": [1, 3],
            "playlist_entries": [
                {"url": "https://example.com/watch?v=a", "title": "1本目"}
            ]
        }))
        .expect("options");
        assert_eq!(options.playlist_items, Some(vec![1, 3]));
        assert_eq!(
            options.playlist_entries.map(|entries| entries.len()),
            Some(1)
        );
    }

    #[test]
    fn playlist_plan_keeps_entries_without_url() {
        let entry = |index: usize, url: Option<&str>| PlaylistEntryOption {
            index: Some(index),
            url: url.map(str::to_owned),
            ..PlaylistEntryOption::default()
        };
        // 一部だけURLが無い場合も、元の順序のまま項目ごとに残る。
        // URLが無い項目は番号指定の項目単位ジョブになる。
        let plan = plan_playlist(vec![
            entry(1, Some("https://example.com/watch?v=a")),
            entry(2, None),
            entry(3, Some("not-a-url")),
        ]);
        match plan {
            PlaylistPlan::Expand { entries } => {
                assert_eq!(entries.len(), 3);
                assert!(matches!(entries[0], PlaylistEntryPlan::Url(_)));
                assert!(matches!(entries[1], PlaylistEntryPlan::ByIndex(_)));
                assert!(matches!(entries[2], PlaylistEntryPlan::ByIndex(_)));
            }
            PlaylistPlan::Single => panic!("展開できるはず"),
        }
        // 番号も無い項目がある場合は、落とさないよう1ジョブへ戻す。
        let plan = plan_playlist(vec![PlaylistEntryOption {
            url: None,
            ..PlaylistEntryOption::default()
        }]);
        assert_eq!(plan, PlaylistPlan::Single);
        assert_eq!(plan_playlist(Vec::new()), PlaylistPlan::Single);
    }

    #[test]
    fn start_event_is_emitted_for_playlist_entry_with_identity() {
        // identityがある項目ジョブでも、冒頭で開始イベントが出ること。
        // 以前はfetching_infoが出ず、画面が「待機中」のままだった。
        let data = Arc::new(local_data(60_000));
        let server = start_local_server(Arc::clone(&data));
        let (engine, dir) = suzumebin_engine("start-event");
        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let options = StartDownloadOptions {
            url: format!("{}/playlist", server.base_url),
            playlist: Some(true),
            playlist_entries: Some(vec![
                PlaylistEntryOption {
                    index: Some(1),
                    url: Some(format!("{}/movie.mp4", server.base_url)),
                    title: Some("1曲目".to_owned()),
                    uploader: Some("歌手".to_owned()),
                    ..PlaylistEntryOption::default()
                },
                PlaylistEntryOption {
                    index: Some(2),
                    url: Some(format!("{}/movie.mp4", server.base_url)),
                    title: Some("2曲目".to_owned()),
                    uploader: Some("歌手".to_owned()),
                    ..PlaylistEntryOption::default()
                },
            ]),
            embed_metadata: Some(false),
            ..StartDownloadOptions::default()
        };
        let job_ids = engine
            .start_download(options, move |event| {
                let _ = sender.send(event);
            })
            .expect("start");
        // 戻り値は選択項目の順序と対応する。
        assert_eq!(job_ids.len(), 2);
        let mut events = Vec::new();
        let mut finished = 0;
        while finished < 2 {
            let event = receiver
                .recv_timeout(Duration::from_secs(30))
                .expect("progress event");
            if matches!(event.status.as_str(), "completed" | "failed" | "cancelled") {
                finished += 1;
            }
            events.push(event);
        }
        for (position, job_id) in job_ids.iter().enumerate() {
            let mine: Vec<&ProgressEvent> = events
                .iter()
                .filter(|event| event.job_id == *job_id)
                .collect();
            assert_eq!(mine[0].status, "queued");
            assert_eq!(mine[0].index, Some(position + 1));
            assert_eq!(mine[0].total_jobs, Some(2));
            assert_eq!(
                mine[0].title.as_deref(),
                Some(if position == 0 { "1曲目" } else { "2曲目" })
            );
            let start = mine
                .iter()
                .find(|event| event.status == "fetching_info")
                .expect("開始イベント");
            assert_eq!(start.index, Some(position + 1));
            assert_eq!(start.total_jobs, Some(2));
            assert!(start.activity.is_some());
            assert_eq!(mine.last().expect("final").status, "completed");
        }
        // 終了済みジョブはキューに溜まらない（cleanupは最終イベントの直後）。
        for _ in 0..100 {
            if engine.lock_inner().queue.jobs().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(engine.lock_inner().queue.jobs(), []);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn worker_panic_fails_job_and_pumps_next() {
        // ワーカーがpanicしても失敗イベントが出て、実行枠が空き、
        // 次のジョブが始まること。
        let data = Arc::new(local_data(60_000));
        let server = start_local_server(Arc::clone(&data));
        let (engine, dir) = suzumebin_engine("worker-panic");
        engine.panic_next_job.store(true, Ordering::SeqCst);
        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let options = StartDownloadOptions {
            url: format!("{}/playlist", server.base_url),
            playlist: Some(true),
            playlist_entries: Some(vec![
                PlaylistEntryOption {
                    index: Some(1),
                    url: Some(format!("{}/movie.mp4", server.base_url)),
                    title: Some("落ちる曲".to_owned()),
                    ..PlaylistEntryOption::default()
                },
                PlaylistEntryOption {
                    index: Some(2),
                    url: Some(format!("{}/movie.mp4", server.base_url)),
                    title: Some("次の曲".to_owned()),
                    ..PlaylistEntryOption::default()
                },
            ]),
            embed_metadata: Some(false),
            ..StartDownloadOptions::default()
        };
        let job_ids = engine
            .start_download(options, move |event| {
                let _ = sender.send(event);
            })
            .expect("start");
        let mut finals: Vec<ProgressEvent> = Vec::new();
        while finals.len() < 2 {
            let event = receiver
                .recv_timeout(Duration::from_secs(30))
                .expect("progress event");
            if matches!(event.status.as_str(), "completed" | "failed" | "cancelled") {
                finals.push(event);
            }
        }
        let first = finals
            .iter()
            .find(|event| event.job_id == job_ids[0])
            .expect("first final");
        assert_eq!(first.status, "failed");
        assert!(first
            .message
            .as_deref()
            .is_some_and(|message| message.contains("内部エラー")));
        let second = finals
            .iter()
            .find(|event| event.job_id == job_ids[1])
            .expect("second final");
        assert_eq!(second.status, "completed", "{:?}", second.message);
        for _ in 0..100 {
            if engine.lock_inner().queue.jobs().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(engine.lock_inner().queue.jobs(), []);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn options_override_settings() {
        let settings = AppSettings {
            max_height: Some(480),
            embed_subtitles: true,
            ..AppSettings::default()
        };
        let options = StartDownloadOptions {
            url: "https://example.com/watch?v=abc".to_owned(),
            kind: Some(DownloadKind::Audio),
            max_height: None,
            embed_subtitles: Some(false),
            output_dir: Some("/tmp/toribako-out".to_owned()),
            ..StartDownloadOptions::default()
        };
        let request = Engine::build_request(&settings, &options).expect("request");
        assert_eq!(request.kind, DownloadKind::Audio);
        assert_eq!(request.quality, Quality::Best);
        assert!(!request.embed_subtitles);
        assert_eq!(request.output_dir, PathBuf::from("/tmp/toribako-out"));
    }

    /// 実エンジン確認用。ローカル配信した自作テスト動画のURLを
    /// 環境変数 `SEAL_RUST_TEST_URL` で渡して `--ignored` で実行する。
    #[test]
    #[ignore = "ローカル配信したテスト動画とyt-dlpが必要"]
    fn downloads_local_test_video() {
        let url = std::env::var("SEAL_RUST_TEST_URL").expect("SEAL_RUST_TEST_URL");
        let (engine, dir) = temp_engine("integration");
        let info = engine.fetch_info(&url, false).expect("fetch info");
        assert!(info.title.is_some());

        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let options = StartDownloadOptions {
            url: url.clone(),
            output_dir: Some(dir.join("out").to_string_lossy().into_owned()),
            media: Some(MediaIdentity::from(&info)),
            ..StartDownloadOptions::default()
        };
        let job_ids = engine
            .start_download(options, move |event| {
                let _ = sender.send(event);
            })
            .expect("start download");
        let job_id = job_ids[0];
        let mut final_event = None;
        while let Ok(event) = receiver.recv_timeout(Duration::from_secs(60)) {
            if event.job_id == job_id
                && matches!(event.status.as_str(), "completed" | "failed" | "cancelled")
            {
                final_event = Some(event);
                break;
            }
        }
        let final_event = final_event.expect("final event");
        assert_eq!(final_event.status, "completed", "{:?}", final_event.message);
        let output = final_event.output_path.expect("output path");
        assert!(PathBuf::from(&output).exists(), "output exists: {output}");

        let page = engine.list_history(10).expect("history");
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].status, HistoryStatus::Completed);
        assert!(page.entries[0].title.is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// プレイリスト項目展開の確認用。ローカル配信した自作テスト動画2本のURLを
    /// 環境変数 `SEAL_RUST_TEST_PLAYLIST_URLS`（カンマ区切り）で渡す。
    #[test]
    #[ignore = "ローカル配信したテスト動画とyt-dlpが必要"]
    fn downloads_playlist_entries_as_separate_jobs() {
        let urls: Vec<String> = std::env::var("SEAL_RUST_TEST_PLAYLIST_URLS")
            .expect("SEAL_RUST_TEST_PLAYLIST_URLS")
            .split(',')
            .map(str::to_owned)
            .collect();
        assert!(urls.len() >= 2);
        let (engine, dir) = temp_engine("playlist-integration");
        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let options = StartDownloadOptions {
            url: urls[0].clone(),
            playlist: Some(true),
            playlist_entries: Some(
                urls.iter()
                    .enumerate()
                    .map(|(index, url)| PlaylistEntryOption {
                        url: Some(url.clone()),
                        title: Some(format!("項目{}", index + 1)),
                        ..PlaylistEntryOption::default()
                    })
                    .collect(),
            ),
            output_dir: Some(dir.join("out").to_string_lossy().into_owned()),
            ..StartDownloadOptions::default()
        };
        let job_ids = engine
            .start_download(options, move |event| {
                let _ = sender.send(event);
            })
            .expect("start download");
        assert_eq!(job_ids.len(), urls.len());
        let mut completed = 0;
        while completed < urls.len() {
            let event = receiver
                .recv_timeout(Duration::from_secs(60))
                .expect("progress event");
            if event.status == "completed" {
                completed += 1;
                let output = event.output_path.expect("output path");
                assert!(PathBuf::from(&output).exists(), "output exists: {output}");
            } else {
                assert_ne!(event.status, "failed", "{:?}", event.message);
            }
        }
        let page = engine.list_history(10).expect("history");
        assert_eq!(page.entries.len(), urls.len());
        assert!(page
            .entries
            .iter()
            .all(|entry| entry.status == HistoryStatus::Completed));
        let _ = std::fs::remove_dir_all(dir);
    }
    // -------------------------------------------------------------------
    // すずめ便（ローカル配信の自作データだけを使う）
    // -------------------------------------------------------------------

    struct LocalServer {
        base_url: String,
    }

    fn local_data(size: usize) -> Vec<u8> {
        #[allow(clippy::cast_possible_truncation)]
        (0..size).map(|index| (index % 251) as u8).collect()
    }

    /// Range対応のローカルサーバー。`/page1` は候補1件、`/page2` は候補2件、
    /// `/plain` は候補なしHTML、`/slow.mp4` はゆっくり送る。
    #[allow(
        clippy::too_many_lines,
        clippy::format_push_string,
        clippy::cast_possible_truncation
    )]
    fn start_local_server(data: Arc<Vec<u8>>) -> LocalServer {
        use std::io::{BufRead, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let data = Arc::clone(&data);
                std::thread::spawn(move || {
                    let mut reader = std::io::BufReader::new(match stream.try_clone() {
                        Ok(clone) => clone,
                        Err(_) => return,
                    });
                    let mut path = String::new();
                    let mut range: Option<(u64, u64)> = None;
                    loop {
                        let mut line = String::new();
                        match reader.read_line(&mut line) {
                            Ok(0) | Err(_) => return,
                            Ok(_) => {}
                        }
                        let line = line.trim_end();
                        if line.is_empty() {
                            break;
                        }
                        if path.is_empty() {
                            path = line
                                .split_whitespace()
                                .nth(1)
                                .unwrap_or_default()
                                .to_owned();
                        } else if let Some(value) = line
                            .strip_prefix("Range: bytes=")
                            .or_else(|| line.strip_prefix("range: bytes="))
                        {
                            if let Some((start, end)) = value.split_once('-') {
                                range = start.parse().ok().zip(end.parse().ok());
                            }
                        }
                    }
                    let clean_path = path.split('?').next().unwrap_or_default().to_owned();
                    let write = |stream: &mut std::net::TcpStream,
                                 status: &str,
                                 headers: &[(&str, String)],
                                 body: &[u8]| {
                        let mut head = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
                        for (name, value) in headers {
                            head.push_str(&format!("{name}: {value}\r\n"));
                        }
                        head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(body);
                        let _ = stream.flush();
                    };
                    match clean_path.as_str() {
                        "/page1" => {
                            let html = b"<html><head><title>Test Page</title></head><body><video src=\"/movie.mp4?token=secret-page\"></video></body></html>";
                            write(
                                &mut stream,
                                "200 OK",
                                &[("Content-Type", "text/html".to_owned())],
                                html,
                            );
                        }
                        "/page2" => {
                            let html = b"<html><head><title>Two</title></head><body><video src=\"/movie.mp4\"></video><audio src=\"/song.mp3?token=secret-song\"></audio></body></html>";
                            write(
                                &mut stream,
                                "200 OK",
                                &[("Content-Type", "text/html".to_owned())],
                                html,
                            );
                        }
                        "/plain" => {
                            let html = b"<html><head><title>Plain</title></head><body>no media</body></html>";
                            write(
                                &mut stream,
                                "200 OK",
                                &[("Content-Type", "text/html".to_owned())],
                                html,
                            );
                        }
                        "/slow.mp4" => {
                            #[allow(clippy::cast_possible_truncation)]
                            let (start, end) = range.unwrap_or((0, data.len() as u64 - 1));
                            let end = end.min(data.len() as u64 - 1);
                            let head = format!(
                                "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                                data.len(),
                                end - start + 1
                            );
                            if stream.write_all(head.as_bytes()).is_err() {
                                return;
                            }
                            let mut offset = start as usize;
                            while offset <= end as usize {
                                let chunk_end = (offset + 4096).min(end as usize + 1);
                                if stream.write_all(&data[offset..chunk_end]).is_err() {
                                    return;
                                }
                                let _ = stream.flush();
                                offset = chunk_end;
                                std::thread::sleep(Duration::from_millis(15));
                            }
                        }
                        _ => match range {
                            Some((start, end)) => {
                                let end = end.min(data.len() as u64 - 1);
                                #[allow(clippy::cast_possible_truncation)]
                                let body = &data[start as usize..=end as usize];
                                write(
                                    &mut stream,
                                    "206 Partial Content",
                                    &[(
                                        "Content-Range",
                                        format!("bytes {start}-{end}/{}", data.len()),
                                    )],
                                    body,
                                );
                            }
                            None => write(&mut stream, "200 OK", &[], &data),
                        },
                    }
                });
            }
        });
        LocalServer {
            base_url: format!("http://{address}"),
        }
    }

    fn suzumebin_engine(name: &str) -> (Arc<Engine>, PathBuf) {
        let (engine, dir) = temp_engine(name);
        engine.set_allow_private_direct(true);
        let settings = AppSettings {
            downloader: ExternalDownloader::Suzumebin,
            direct_connections: 2,
            // テストでは順序を決定的にするため1件ずつ進める。
            max_concurrent_downloads: 1,
            output_dir: dir.join("out"),
            embed_metadata: false,
            ..AppSettings::default()
        };
        engine.save_settings(&settings).expect("save settings");
        (engine, dir)
    }

    fn wait_final(
        receiver: &std::sync::mpsc::Receiver<ProgressEvent>,
        job_id: u64,
    ) -> (ProgressEvent, Vec<ProgressEvent>) {
        let mut seen = Vec::new();
        loop {
            let event = receiver
                .recv_timeout(Duration::from_secs(30))
                .expect("progress event");
            if event.job_id != job_id {
                continue;
            }
            let done = matches!(event.status.as_str(), "completed" | "failed" | "cancelled");
            seen.push(event.clone());
            if done {
                return (event, seen);
            }
        }
    }

    #[test]
    fn suzumebin_direct_link_and_history() {
        let data = Arc::new(local_data(300_000));
        let server = start_local_server(Arc::clone(&data));
        let (engine, dir) = suzumebin_engine("suzumebin-direct");
        let url = format!("{}/movie.mp4?token=secret-value", server.base_url);
        let info = engine.fetch_info(&url, false).expect("direct info");
        assert_eq!(info.extractor.as_deref(), Some("suzumebin"));
        assert_eq!(info.formats[0].filesize, Some(300_000));

        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let options = StartDownloadOptions {
            url,
            embed_metadata: Some(false),
            ..StartDownloadOptions::default()
        };
        let job_ids = engine
            .start_download(options, move |event| {
                let _ = sender.send(event);
            })
            .expect("start");
        let (final_event, seen) = wait_final(&receiver, job_ids[0]);
        assert_eq!(final_event.status, "completed", "{:?}", final_event.message);
        assert_eq!(final_event.downloader, "suzumebin");
        assert!(seen.iter().any(|event| event
            .connections
            .is_some_and(|count| (1..=2).contains(&count))));
        let output = final_event.output_path.expect("output");
        assert_eq!(std::fs::read(&output).expect("file"), *data);

        let page = engine.list_history(10).expect("history");
        assert_eq!(page.entries.len(), 1);
        assert_eq!(
            page.entries[0].downloader,
            Some(ExternalDownloader::Suzumebin)
        );
        let history_text =
            std::fs::read_to_string(dir.join("history.jsonl")).expect("history file");
        assert!(!history_text.contains("secret-value"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn suzumebin_page_single_and_multiple_candidates() {
        let data = Arc::new(local_data(120_000));
        let server = start_local_server(Arc::clone(&data));
        let (engine, dir) = suzumebin_engine("suzumebin-page");

        // 候補1件: そのままダウンロードできる。
        let info = engine
            .fetch_info(&format!("{}/page1", server.base_url), false)
            .expect("page info");
        assert_eq!(info.candidates.len(), 1);
        assert_eq!(info.candidates[0].format, "mp4");
        assert_eq!(info.candidates[0].size_bytes, Some(120_000));
        let info_json = serde_json::to_string(&info).expect("serialize info");
        assert!(
            !info_json.contains("secret-page"),
            "候補URLを画面へ出さない"
        );

        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let options = StartDownloadOptions {
            url: format!("{}/page1", server.base_url),
            embed_metadata: Some(false),
            ..StartDownloadOptions::default()
        };
        let job_ids = engine
            .start_download(options, move |event| {
                let _ = sender.send(event);
            })
            .expect("start single");
        let (final_event, _) = wait_final(&receiver, job_ids[0]);
        assert_eq!(final_event.status, "completed", "{:?}", final_event.message);

        // 候補2件: 候補IDで選ぶ。URLは画面へ出ない。
        let info = engine
            .fetch_info(&format!("{}/page2", server.base_url), false)
            .expect("page2 info");
        assert_eq!(info.candidates.len(), 2);
        let info_json = serde_json::to_string(&info).expect("serialize info");
        assert!(!info_json.contains("secret-song"));
        let chosen = info
            .candidates
            .iter()
            .find(|candidate| candidate.format == "mp3")
            .expect("mp3 candidate")
            .clone();
        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let options = StartDownloadOptions {
            url: format!("{}/page2", server.base_url),
            candidate_id: Some(chosen.id),
            embed_metadata: Some(false),
            ..StartDownloadOptions::default()
        };
        let job_ids = engine
            .start_download(options, move |event| {
                let _ = sender.send(event);
            })
            .expect("start chosen");
        let (final_event, _) = wait_final(&receiver, job_ids[0]);
        assert_eq!(final_event.status, "completed", "{:?}", final_event.message);
        assert!(final_event
            .output_path
            .as_deref()
            .is_some_and(|path| path.to_ascii_lowercase().ends_with(".mp3")));

        // 候補IDなしで複数候補は失敗として知らせる。
        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let options = StartDownloadOptions {
            url: format!("{}/page2", server.base_url),
            embed_metadata: Some(false),
            ..StartDownloadOptions::default()
        };
        let job_ids = engine
            .start_download(options, move |event| {
                let _ = sender.send(event);
            })
            .expect("start unchosen");
        let (final_event, _) = wait_final(&receiver, job_ids[0]);
        assert_eq!(final_event.status, "failed");
        assert!(final_event
            .message
            .as_deref()
            .is_some_and(|message| message.contains("候補")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn standard_timeout_is_failed_not_cancelled() {
        // 全体・無出力の時間切れは失敗。利用者のキャンセルだけが
        // キャンセル済みになる。
        for end in [ProcessEnd::TimedOut, ProcessEnd::IdleTimedOut] {
            let (status, message) = standard_outcome(end, None, &[]);
            assert_eq!(status, HistoryStatus::Failed);
            assert!(
                message
                    .as_deref()
                    .is_some_and(|message| message.contains("止めました")),
                "{message:?}"
            );
        }
        let (status, _) = standard_outcome(ProcessEnd::Cancelled, None, &[]);
        assert_eq!(status, HistoryStatus::Cancelled);

        // 失敗として終わらせると、終了イベントも履歴も失敗になる
        // （画面の再試行と完了通知はこの状態で判定する）。
        let (engine, dir) = temp_engine("timeout-finish");
        let request = AppSettings {
            output_dir: dir.join("out"),
            ..AppSettings::default()
        }
        .request_for("https://example.com/watch?v=timeout");
        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let callback: ProgressCallback = Arc::new(move |event| {
            let _ = sender.send(event);
        });
        let (status, message) = standard_outcome(ProcessEnd::IdleTimedOut, None, &[]);
        engine.finish_job(
            42,
            &request,
            None,
            status,
            Vec::new(),
            message,
            ExternalDownloader::Standard,
            &callback,
        );
        let event = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("final event");
        assert_eq!(event.status, "failed");
        assert_eq!(event.activity.as_deref(), Some("失敗"));
        let page = engine.list_history(10).expect("history");
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].status, HistoryStatus::Failed);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn suzumebin_timeout_is_failed_and_retryable() {
        // 全体タイムアウト1秒で止まったすずめ便は、キャンセル済み
        // ではなく失敗になり、履歴も失敗。再試行で完了できる。
        let data = Arc::new(local_data(800_000));
        let server = start_local_server(Arc::clone(&data));
        let (engine, dir) = temp_engine("suzumebin-timeout");
        engine.set_allow_private_direct(true);
        let settings = AppSettings {
            downloader: ExternalDownloader::Suzumebin,
            direct_connections: 2,
            // テストでは順序を決定的にするため1件ずつ進める。
            max_concurrent_downloads: 1,
            output_dir: dir.join("out"),
            embed_metadata: false,
            download_timeout_seconds: 1,
            ..AppSettings::default()
        };
        engine.save_settings(&settings).expect("save settings");
        let url = format!("{}/slow.mp4", server.base_url);
        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let options = StartDownloadOptions {
            url: url.clone(),
            embed_metadata: Some(false),
            ..StartDownloadOptions::default()
        };
        let job_ids = engine
            .start_download(options, move |event| {
                let _ = sender.send(event);
            })
            .expect("start");
        let (final_event, _) = wait_final(&receiver, job_ids[0]);
        assert_eq!(
            final_event.status, "failed",
            "時間切れは失敗になる: {:?}",
            final_event.message
        );
        assert_eq!(final_event.activity.as_deref(), Some("失敗"));
        assert!(
            final_event
                .message
                .as_deref()
                .is_some_and(|message| message.contains("タイムアウト")),
            "{:?}",
            final_event.message
        );
        let page = engine.list_history(10).expect("history");
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].status, HistoryStatus::Failed);
        assert!(
            dir.join("out").join("slow.mp4.part").exists(),
            "途中ファイルが残る"
        );

        // 上限を外して再試行すると、続きから完了できる。
        let settings = AppSettings {
            download_timeout_seconds: 0,
            ..settings
        };
        engine.save_settings(&settings).expect("save settings");
        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let options = StartDownloadOptions {
            url,
            embed_metadata: Some(false),
            ..StartDownloadOptions::default()
        };
        let job_ids = engine
            .start_download(options, move |event| {
                let _ = sender.send(event);
            })
            .expect("retry start");
        let (final_event, _) = wait_final(&receiver, job_ids[0]);
        assert_eq!(
            final_event.status, "completed",
            "再試行で完了する: {:?}",
            final_event.message
        );
        let output = final_event.output_path.expect("output");
        assert_eq!(std::fs::read(&output).expect("file"), *data);
        let page = engine.list_history(10).expect("history");
        assert_eq!(page.entries[0].status, HistoryStatus::Completed);
        assert_eq!(page.entries[1].status, HistoryStatus::Failed);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn suzumebin_pause_resume_and_cancel() {
        let data = Arc::new(local_data(800_000));
        let server = start_local_server(Arc::clone(&data));
        let (engine, dir) = suzumebin_engine("suzumebin-pause");
        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let options = StartDownloadOptions {
            url: format!("{}/slow.mp4", server.base_url),
            embed_metadata: Some(false),
            ..StartDownloadOptions::default()
        };
        let job_ids = engine
            .start_download(options, move |event| {
                let _ = sender.send(event);
            })
            .expect("start");
        let job_id = job_ids[0];
        // 進捗が来るまで待ってから一時停止する。
        loop {
            let event = receiver
                .recv_timeout(Duration::from_secs(10))
                .expect("progress");
            if event.status == "downloading" && event.percent.is_some_and(|p| p > 0.0) {
                break;
            }
        }
        assert!(engine.pause_download(job_id));
        let mut saw_paused = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !saw_paused {
            if let Ok(event) = receiver.recv_timeout(Duration::from_millis(500)) {
                saw_paused = event.paused;
            }
        }
        assert!(saw_paused, "一時停止が進捗へ出る");
        assert!(engine.resume_download(job_id));
        let (final_event, _) = wait_final(&receiver, job_id);
        assert_eq!(final_event.status, "completed", "{:?}", final_event.message);
        assert!(!engine.pause_download(job_id), "終了後は一時停止できない");

        // キャンセル。
        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let options = StartDownloadOptions {
            url: format!("{}/slow.mp4", server.base_url),
            embed_metadata: Some(false),
            ..StartDownloadOptions::default()
        };
        let job_ids = engine
            .start_download(options, move |event| {
                let _ = sender.send(event);
            })
            .expect("start cancel");
        std::thread::sleep(Duration::from_millis(300));
        assert!(engine.cancel_download(job_ids[0]));
        let (final_event, _) = wait_final(&receiver, job_ids[0]);
        assert_eq!(final_event.status, "cancelled");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn suzumebin_private_rejected_without_allowance() {
        let data = Arc::new(local_data(10_000));
        let server = start_local_server(data);
        let (engine, dir) = temp_engine("suzumebin-private");
        let settings = AppSettings {
            downloader: ExternalDownloader::Suzumebin,
            output_dir: dir.join("out"),
            ..AppSettings::default()
        };
        engine.save_settings(&settings).expect("save");
        let error = engine
            .fetch_info(&format!("{}/movie.mp4", server.base_url), false)
            .expect_err("private rejected");
        assert!(error.contains("プライベート"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn suzumebin_fallback_notice_when_no_candidate() {
        // 候補なしページはyt-dlp情報へ進み、取れなければ標準へ戻す通知が出る。
        // ローカルHTMLをyt-dlpがどう扱うかで最終結果は変わるため、
        // 通知か完了のどちらかを確認する（失敗で終わらないこと自体は
        // 標準経路の結果に依存する）。
        let data = Arc::new(local_data(10_000));
        let server = start_local_server(data);
        let (engine, dir) = suzumebin_engine("suzumebin-fallback");
        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let options = StartDownloadOptions {
            url: format!("{}/plain", server.base_url),
            embed_metadata: Some(false),
            ..StartDownloadOptions::default()
        };
        let job_ids = engine
            .start_download(options, move |event| {
                let _ = sender.send(event);
            })
            .expect("start");
        let (final_event, seen) = wait_final(&receiver, job_ids[0]);
        let noticed = seen.iter().any(|event| {
            event.downloader == "standard"
                && event
                    .message
                    .as_deref()
                    .is_some_and(|message| message.contains("標準"))
        });
        assert!(
            noticed || final_event.downloader == "suzumebin",
            "標準へ戻した通知が出るか、すずめ便で完了する: {seen:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn suzumebin_works_with_default_embed_settings() {
        // 既定設定（embed_metadata既定false）のまま、直接リンクが
        // すずめ便で完了すること。以前は既定trueのためyt-dlp経由では
        // 常に標準へ戻っていた。
        let data = Arc::new(local_data(120_000));
        let server = start_local_server(Arc::clone(&data));
        let (engine, dir) = temp_engine("suzumebin-default-embed");
        engine.set_allow_private_direct(true);
        let settings = AppSettings {
            downloader: ExternalDownloader::Suzumebin,
            direct_connections: 2,
            // テストでは順序を決定的にするため1件ずつ進める。
            max_concurrent_downloads: 1,
            output_dir: dir.join("out"),
            ..AppSettings::default()
        };
        assert!(!settings.embed_metadata);
        engine.save_settings(&settings).expect("save settings");
        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let options = StartDownloadOptions {
            url: format!("{}/movie.mp4", server.base_url),
            // embed_*は指定しない（設定の既定を使う）。
            ..StartDownloadOptions::default()
        };
        let job_ids = engine
            .start_download(options, move |event| {
                let _ = sender.send(event);
            })
            .expect("start");
        let (final_event, seen) = wait_final(&receiver, job_ids[0]);
        assert_eq!(final_event.status, "completed", "{:?}", final_event.message);
        assert_eq!(final_event.downloader, "suzumebin");
        assert!(
            !seen.iter().any(|event| event.notice.is_some()),
            "既定では標準へ戻す通知が出ない: {seen:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn embed_request_on_direct_link_falls_back_with_notice() {
        // 直接リンクでも埋め込み指定を黙って無視せず、通知して標準へ戻す。
        let data = Arc::new(local_data(60_000));
        let server = start_local_server(data);
        let (engine, dir) = suzumebin_engine("suzumebin-embed-direct");
        let (sender, receiver) = std::sync::mpsc::channel::<ProgressEvent>();
        let options = StartDownloadOptions {
            url: format!("{}/movie.mp4", server.base_url),
            embed_metadata: Some(true),
            ..StartDownloadOptions::default()
        };
        let job_ids = engine
            .start_download(options, move |event| {
                let _ = sender.send(event);
            })
            .expect("start");
        let (_final_event, seen) = wait_final(&receiver, job_ids[0]);
        let noticed = seen.iter().any(|event| {
            event.downloader == "standard"
                && event
                    .notice
                    .as_deref()
                    .is_some_and(|notice| notice.contains("埋め込み") && notice.contains("標準"))
        });
        assert!(noticed, "埋め込みのため標準へ戻す通知が出る: {seen:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn update_failure_is_quiet_unless_forced_and_force_bypasses_cache() {
        let (_engine, dir) = temp_engine("update-force");
        let engine = Engine::new_with_version(
            dir.join("settings.json"),
            dir.join("history.jsonl"),
            "0.1.4",
        );
        // 自動確認（forceでない）の失敗は静か（messageなし）。
        let result = engine.check_update_with(false, || Err("接続できません".to_owned()));
        assert!(!result.checked);
        assert!(!result.update_available);
        assert_eq!(result.message, None);
        // 手動確認（force）の失敗は理由を知らせる。
        let result = engine.check_update_with(true, || Err("接続できません".to_owned()));
        assert!(!result.checked);
        assert!(
            result
                .message
                .as_deref()
                .is_some_and(|message| message.contains("更新を確認できませんでした")),
            "{:?}",
            result.message
        );

        // 新しいキャッシュがあっても、forceはキャッシュを迂回して取得する。
        let cached = parse_release_json(
            &serde_json::json!({
                "tag_name": "v0.1.5",
                "assets": [{
                    "name": "toribako-0.1.5-arm64.apk",
                    "size": 123,
                    "browser_download_url": "https://github.com/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.5/toribako-0.1.5-arm64.apk"
                }]
            })
            .to_string(),
        )
        .expect("cached release");
        engine.write_update_cache(&cached);
        let fetched = std::sync::atomic::AtomicBool::new(false);
        let result = engine.check_update_with(true, || {
            fetched.store(true, Ordering::SeqCst);
            parse_release_json(
                &serde_json::json!({
                    "tag_name": "v0.1.6",
                    "assets": [{
                        "name": "toribako-0.1.6-arm64.apk",
                        "size": 456,
                        "browser_download_url": "https://github.com/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.6/toribako-0.1.6-arm64.apk"
                    }]
                })
                .to_string(),
            )
        });
        assert!(fetched.load(Ordering::SeqCst), "forceでは取得し直す");
        assert!(result.checked);
        assert_eq!(result.latest_version.as_deref(), Some("0.1.6"));
        assert!(result.update_available);

        // arm64資産が無い新しい版は、更新不可として知らせる。
        let result = engine.check_update_with(true, || {
            parse_release_json(
                &serde_json::json!({
                    "tag_name": "v0.1.7",
                    "assets": [{
                        "name": "toribako-0.1.7-x86_64.apk",
                        "size": 123,
                        "browser_download_url": "https://github.com/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.7/toribako-0.1.7-x86_64.apk"
                    }]
                })
                .to_string(),
            )
        });
        assert!(!result.update_available);
        assert!(
            result
                .message
                .as_deref()
                .is_some_and(|message| message.contains("arm64")),
            "{:?}",
            result.message
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn update_check_disabled_and_cached() {
        let (_engine, dir) = temp_engine("update-cache");
        let engine = Engine::new_with_version(
            dir.join("settings.json"),
            dir.join("history.jsonl"),
            "0.1.4",
        );
        // 自動確認オフでは取得しない。
        let settings = AppSettings {
            update_check_enabled: false,
            ..AppSettings::default()
        };
        engine.save_settings(&settings).expect("save");
        let result = engine.check_update(false);
        assert!(!result.checked);
        assert!(!result.update_available);

        // 前回確認のキャッシュが新しい間は、それを使う。
        let settings = AppSettings {
            update_check_enabled: true,
            ..AppSettings::default()
        };
        engine.save_settings(&settings).expect("save");
        let release = parse_release_json(
            &serde_json::json!({
                "tag_name": "v0.1.5",
                "assets": [{
                    "name": "toribako-0.1.5-arm64.apk",
                    "size": 123,
                    "browser_download_url": "https://github.com/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.5/toribako-0.1.5-arm64.apk"
                }]
            })
            .to_string(),
        )
        .expect("release");
        engine.write_update_cache(&release);
        let result = engine.check_update(false);
        assert!(!result.checked, "間隔内は再取得しない");
        assert!(result.update_available);
        assert_eq!(result.latest_version.as_deref(), Some("0.1.5"));
        assert_eq!(result.current_version, "0.1.4");
        let _ = std::fs::remove_dir_all(dir);
    }
}
