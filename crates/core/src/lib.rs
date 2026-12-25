//! UIやOSに依存しない中核ロジック。
//!
//! yt-dlpへ渡す引数の生成、URLの検証、yt-dlp出力の解析、
//! ダウンロード状態の遷移を担当する。実際のプロセス起動は
//! 呼び出し側（CLI / Tauriアプリ）が行う。

#[cfg(feature = "direct-download")]
pub mod direct;
pub mod history;
pub mod info;
pub mod jobs;
#[cfg(feature = "direct-download")]
pub mod page;
pub mod queue;
pub mod settings;
pub mod suzumebin;
pub mod update;
pub mod ytdlp_update;

pub use history::{
    append_history_entry, decode_history_entry, encode_history_entry, format_unix_seconds_utc,
    load_history, sanitize_url_for_history, DownloadHistoryEntry, HistoryLoad, HistoryStatus,
    HISTORY_SCHEMA_VERSION, MAX_HISTORY_ENTRIES, MAX_HISTORY_LINE_BYTES,
};
pub use info::{
    duplicate_playlist_positions, format_duration, parse_media_info, playlist_entry_key,
    preserve_playlist_selection, MediaFormat, MediaInfo, PlaylistEntry, PlaylistThumbnail,
    MAX_FORMATS, MAX_MEDIA_INFO_BYTES, MAX_PLAYLIST_ENTRIES,
};
pub use jobs::{
    mask_sensitive_text, summarize_activity_line, summarize_failure, JobEventInput, JobRow,
    JobRowSeed, JobRowStatus, JobRows, JobSummary, StallPanel, CANCEL_RESPONSE_PANEL_SECONDS,
    MAX_PENDING_JOB_EVENTS, QUEUED_WITHOUT_RUNNING_PANEL_SECONDS, STALL_NOTE_SECONDS,
    STALL_PANEL_SECONDS, START_RESPONSE_PANEL_SECONDS,
};
pub use queue::{CancelOutcome, DownloadQueue, QueueJob, QueueSummary};
pub use settings::{
    effective_connections, load_settings, parse_settings, save_settings, AppSettings, SettingsLoad,
    DEFAULT_DOWNLOAD_IDLE_TIMEOUT_SECONDS, DEFAULT_MAX_DOWNLOAD_BYTES, MAX_CONCURRENT_DOWNLOADS,
    MAX_DOWNLOAD_BYTES_LIMIT, MAX_SETTINGS_BYTES, MAX_TOTAL_CONNECTIONS, SETTINGS_SCHEMA_VERSION,
};
pub use suzumebin::{
    embed_fallback_notice, is_direct_media_url, select_direct_format, EmbedRequests,
    MediaCandidate, SelectedDirectFormat, SuzumebinFallback, DIRECT_MEDIA_EXTENSIONS,
};
pub use update::{
    format_install_update_error, is_allowed_update_asset_url, is_allowed_update_url,
    is_newer_version, parse_release_json, parse_version, ReleaseInfo, UpdateAsset,
    MAX_UPDATE_APK_BYTES, UPDATE_ALLOWED_HOSTS, UPDATE_API_URL, UPDATE_ASSET_HOSTS,
    UPDATE_REPOSITORY,
};
pub use ytdlp_update::{
    is_allowed_ytdlp_asset_url, parse_sha256sums, parse_ytdlp_release_json,
    verify_sums_against_digest, verify_ytdlp_sums_signature,
    ytdlp_signature_verification_available, ytdlp_update_available, YtDlpAsset, YtDlpChannel,
    YtDlpRelease, YtDlpUpdateState, BUNDLED_YT_DLP_VERSION, MAX_YT_DLP_ASSET_BYTES,
    MAX_YT_DLP_SIGNATURE_BYTES, MAX_YT_DLP_SUMS_BYTES, YT_DLP_CHECK_INTERVAL_SECONDS,
    YT_DLP_PUBLIC_KEY, YT_DLP_SIGNING_KEY_FINGERPRINT,
};

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

/// ダウンロードの種類。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadKind {
    #[default]
    #[serde(alias = "Video")]
    Video,
    #[serde(alias = "Audio")]
    Audio,
}

/// ダウンローダーの選択。設定JSONでは `standard` / `aria2c` /
/// `suzumebin` と書く。既定は標準で、aria2cとすずめ便は
/// 利用者が選んだときだけ使う。
/// すずめ便はyt-dlpの外部ダウンローダーではなく、Toribako内の
/// 直接取得エンジン。扱えない形式では標準経路へ戻す。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExternalDownloader {
    #[default]
    #[serde(alias = "Standard")]
    Standard,
    #[serde(alias = "Aria2c")]
    Aria2c,
    #[serde(alias = "Suzumebin")]
    Suzumebin,
}

impl ExternalDownloader {
    /// 実行ファイル名。標準とすずめ便（アプリ内エンジン）の場合はNone。
    #[must_use]
    pub fn program_name(self) -> Option<&'static str> {
        match self {
            Self::Standard | Self::Suzumebin => None,
            Self::Aria2c => Some("aria2c"),
        }
    }

    /// 設定JSON・進捗イベントで使う名前。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Aria2c => "aria2c",
            Self::Suzumebin => "suzumebin",
        }
    }
}

/// 外部ダウンローダーがPATH上で見つかるか。
/// 見つからない場合は勝手に取得・導入せず、呼び出し側が案内を出す。
#[must_use]
pub fn external_downloader_available(downloader: ExternalDownloader) -> bool {
    let Some(program) = downloader.program_name() else {
        return true;
    };
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    program_available_in_path(program, &path_var)
}

/// 指定したPATH文字列の中で実行ファイルが見つかるか（テスト用に分離）。
#[must_use]
pub fn program_available_in_path(program: &str, path_var: &std::ffi::OsStr) -> bool {
    std::env::split_paths(path_var).any(|dir| {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return true;
        }
        // Windowsでは拡張子付きで置かれることがある。
        cfg!(windows) && dir.join(format!("{program}.exe")).is_file()
    })
}

/// 画質・音質の選び方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    /// 取得できる中で一番良いもの。
    Best,
    /// 指定した高さ（ピクセル）以下で一番良い動画。
    MaxHeight(u32),
}

/// 1回のダウンロード要求。
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // 利用者が選ぶ独立したオン・オフ設定のため
pub struct DownloadRequest {
    pub url: String,
    pub output_dir: PathBuf,
    pub kind: DownloadKind,
    pub quality: Quality,
    pub playlist: bool,
    /// プレイリストのうち保存する項目番号（1始まり）。Noneなら全件。
    /// 項目ごとに別ジョブへ展開できない場合の予備経路で使う。
    pub playlist_items: Option<Vec<usize>>,
    /// プレイリスト項目から展開された1件かどうか。
    /// すずめ便ではページ探索を飛ばし、情報取得へ直行するために使う
    /// （項目URLは動画ページであり、HTML探索は無駄で停滞の原因になる）。
    pub playlist_item: bool,
    pub embed_subtitles: bool,
    pub subtitle_languages: Vec<String>,
    pub embed_metadata: bool,
    pub embed_thumbnail: bool,
    pub external_downloader: ExternalDownloader,
    /// aria2cの接続数・分割数（1〜16）。
    pub aria2c_connections: usize,
    /// aria2cの最小分割サイズ（MiB、1〜64）。
    pub aria2c_min_split_size_mb: u32,
    /// すずめ便の接続数（1〜16、合計上限で調整される）。
    pub direct_connections: usize,
    /// すずめ便の速度制限（バイト/秒）。Noneなら無制限。
    pub direct_max_bytes_per_second: Option<u64>,
}

impl DownloadRequest {
    #[must_use]
    pub fn new(url: impl Into<String>, output_dir: impl Into<PathBuf>) -> Self {
        Self {
            url: url.into(),
            output_dir: output_dir.into(),
            kind: DownloadKind::Video,
            quality: Quality::Best,
            playlist: false,
            playlist_items: None,
            playlist_item: false,
            embed_subtitles: false,
            subtitle_languages: Vec::new(),
            // 既定では埋め込まない。すずめ便が既定で効くようにするため
            // （埋め込み要求時は標準経路へ戻して知らせる）。
            embed_metadata: false,
            embed_thumbnail: false,
            external_downloader: ExternalDownloader::Standard,
            aria2c_connections: 4,
            aria2c_min_split_size_mb: 1,
            direct_connections: 4,
            direct_max_bytes_per_second: None,
        }
    }
}

/// 中核ロジックで起きるエラー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    EmptyUrl,
    InvalidUrl(String),
    InvalidHeight(u32),
    InvalidSubtitleLanguage(String),
    InvalidDownloaderOption(String),
    InvalidMediaInfo(String),
    HistoryIo(String),
    HistorySerialize(String),
    SettingsIo(String),
    SettingsSerialize(String),
    /// 読み込み量の上限を超えた（info出力など）。
    InputTooLarge(String),
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyUrl => write!(f, "URLが空です"),
            Self::InvalidUrl(reason) => write!(f, "URLが正しくありません: {reason}"),
            Self::InvalidHeight(height) => {
                write!(f, "画質の高さが正しくありません: {height}")
            }
            Self::InvalidSubtitleLanguage(language) => {
                write!(f, "字幕の言語指定が正しくありません: {language}")
            }
            Self::InvalidDownloaderOption(reason) => {
                write!(f, "ダウンローダーの指定が正しくありません: {reason}")
            }
            Self::InvalidMediaInfo(reason) => {
                write!(f, "動画情報を読み取れませんでした: {reason}")
            }
            Self::HistoryIo(reason) | Self::HistorySerialize(reason) => {
                write!(f, "履歴の処理に失敗しました: {reason}")
            }
            Self::SettingsIo(reason) | Self::SettingsSerialize(reason) => {
                write!(f, "設定の処理に失敗しました: {reason}")
            }
            Self::InputTooLarge(reason) => {
                write!(f, "読み込み量が上限を超えました: {reason}")
            }
        }
    }
}

impl std::error::Error for CoreError {}

/// URLとして受け付けてよいか確認する。
///
/// yt-dlpへは引数配列で渡し、さらに `--` の後ろへ置くため、
/// URLに見せかけたオプション注入はここでも二重に防ぐ。
pub fn validate_url(url: &str) -> Result<(), CoreError> {
    let url = url.trim();
    if url.is_empty() {
        return Err(CoreError::EmptyUrl);
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(CoreError::InvalidUrl(
            "空白や制御文字を含んでいます".to_owned(),
        ));
    }

    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or_else(|| {
            CoreError::InvalidUrl("http:// または https:// で始めてください".to_owned())
        })?;

    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .rsplit('@')
        .next()
        .unwrap_or_default()
        .split(':')
        .next()
        .unwrap_or_default();

    if host.is_empty() || !host.contains('.') && host != "localhost" {
        return Err(CoreError::InvalidUrl("ホスト名がありません".to_owned()));
    }
    Ok(())
}

/// 貼り付け・共有テキストから最初のURLらしい部分を取り出す。
/// タイトル付きの共有文でもリンクだけを拾う。
/// 末尾の括弧や句読点はURLの一部ではないことが多いため外す。
#[must_use]
pub fn extract_first_url(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let Some(start) = token.find("https://").or_else(|| token.find("http://")) else {
            continue;
        };
        let candidate =
            token[start..].trim_end_matches([')', ']', '}', '>', '"', '\'', '。', '、', ',', '，']);
        if validate_url(candidate).is_ok() {
            return Some(candidate.to_owned());
        }
    }
    None
}

fn format_selector(request: &DownloadRequest) -> Result<String, CoreError> {
    match (request.kind, request.quality) {
        (DownloadKind::Audio, _) => Ok("ba/b".to_owned()),
        (DownloadKind::Video, Quality::Best) => Ok("bv*+ba/b".to_owned()),
        (DownloadKind::Video, Quality::MaxHeight(height)) => {
            if !(144..=4320).contains(&height) {
                return Err(CoreError::InvalidHeight(height));
            }
            Ok(format!("bv*[height<={height}]+ba/b[height<={height}]/b"))
        }
    }
}

/// yt-dlpの設定ファイル、プラグイン、リモート部品を読み込ませないための固定引数。
///
/// 設定ファイルにはコマンド実行系のオプションも書けるため、利用者が選んだ
/// URLや保存先とは関係なく、常に先頭へ入れる。
const SAFE_ENGINE_ARGS: [&str; 3] = [
    "--ignore-config",
    "--no-plugin-dirs",
    "--no-remote-components",
];

fn safe_engine_args() -> Vec<String> {
    SAFE_ENGINE_ARGS
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect()
}

fn output_template(request: &DownloadRequest) -> String {
    // プレイリスト名が「..」でも親フォルダへ出ないよう、固定の接頭辞を付ける。
    let file_name = if request.playlist {
        "playlist - %(playlist_title)s/%(playlist_index)03d - %(title)s [%(id)s].%(ext)s"
    } else {
        "%(title)s [%(id)s].%(ext)s"
    };
    // 保存先フォルダ名に含まれる「%(...)」をテンプレートとして解釈させない。
    let output_dir = request.output_dir.to_string_lossy().replace('%', "%%");
    let output_dir = output_dir.trim_end_matches('/');
    if output_dir.is_empty() {
        file_name.to_owned()
    } else {
        format!("{output_dir}/{file_name}")
    }
}

/// 動画情報をJSONで取得するためのyt-dlp引数を作る。
pub fn build_info_args(url: &str, playlist: bool) -> Result<Vec<String>, CoreError> {
    validate_url(url)?;
    let mut args = safe_engine_args();
    args.push("--dump-single-json".to_owned());
    args.push("--no-warnings".to_owned());
    // プレイリストは一覧だけ軽く取る。全項目の詳細取得になると
    // 件数の多いプレイリストで情報取得が終わらないため常時付ける。
    // 単体動画では形式一覧に影響しない。
    args.push("--flat-playlist".to_owned());
    // 情報取得だけ、待ちと再試行を絞る。yt-dlp既定のリトライ10回等が
    // 効くと、画面のタイムアウトまで粘ってしまうため。
    args.push("--socket-timeout".to_owned());
    args.push("15".to_owned());
    args.push("-R".to_owned());
    args.push("1".to_owned());
    args.push("--extractor-retries".to_owned());
    args.push("1".to_owned());
    args.push(if playlist {
        "--yes-playlist".to_owned()
    } else {
        "--no-playlist".to_owned()
    });
    args.push("--".to_owned());
    args.push(url.trim().to_owned());
    Ok(args)
}

/// ダウンローダー指定の引数を足す。
/// すずめ便はアプリ内エンジンのため、標準経路では外部ダウンローダーを付けない。
fn append_downloader_args(
    args: &mut Vec<String>,
    request: &DownloadRequest,
) -> Result<(), CoreError> {
    if request.external_downloader == ExternalDownloader::Suzumebin
        && !(1..=16).contains(&request.direct_connections)
    {
        return Err(CoreError::InvalidDownloaderOption(format!(
            "すずめ便の接続数は1〜16にしてください: {}",
            request.direct_connections
        )));
    }
    // すずめ便で扱えない形式の標準経路では、外部ダウンローダーは付けない。
    if request.external_downloader == ExternalDownloader::Aria2c {
        if !(1..=16).contains(&request.aria2c_connections) {
            return Err(CoreError::InvalidDownloaderOption(format!(
                "aria2cの接続数は1〜16にしてください: {}",
                request.aria2c_connections
            )));
        }
        if !(1..=64).contains(&request.aria2c_min_split_size_mb) {
            return Err(CoreError::InvalidDownloaderOption(format!(
                "aria2cの最小分割サイズは1〜64MiBにしてください: {}",
                request.aria2c_min_split_size_mb
            )));
        }
        // 自由記述の引数は受け付けず、数値だけから組み立てる。
        // -x: 1サーバーへの接続数、-s: 分割数、-k: 最小分割サイズ、
        // -c: 再開、進捗は1秒ごとに要約を出す。
        // 接続・無通信・再試行にも上限を付け、応答しない取得先で
        // 何分も止まらないようにする。
        args.push("--external-downloader".to_owned());
        args.push("aria2c".to_owned());
        args.push("--external-downloader-args".to_owned());
        args.push(format!(
        "aria2c:-x{} -s{} -k{}M -c --file-allocation=none --summary-interval=1 --console-log-level=warn --auto-file-renaming=false --allow-overwrite=false --connect-timeout=15 --timeout=30 --max-tries=3 --retry-wait=3",
        request.aria2c_connections, request.aria2c_connections,
        request.aria2c_min_split_size_mb
    ));
    }
    Ok(())
}

/// ダウンロード用のyt-dlp引数を作る。
///
/// シェルを経由しない前提で、1要素が1引数になる配列を返す。
pub fn build_download_args(request: &DownloadRequest) -> Result<Vec<String>, CoreError> {
    validate_url(&request.url)?;

    let mut args = safe_engine_args();
    args.extend([
        "--newline".to_owned(),
        "--progress".to_owned(),
        "--continue".to_owned(),
        "--no-overwrites".to_owned(),
        // 待ちと再試行に上限を付ける。yt-dlp既定（リトライ10回等）の
        // ままだと、応答しない取得先で画面が何分も「待機中」に見える。
        // 全体タイムアウトは長い動画を考慮して既定では付けない
        // （設定のdownload_timeout_secondsで変更できる）。
        "--socket-timeout".to_owned(),
        "15".to_owned(),
        "-R".to_owned(),
        "3".to_owned(),
        "--extractor-retries".to_owned(),
        "2".to_owned(),
        if request.playlist {
            "--yes-playlist".to_owned()
        } else {
            "--no-playlist".to_owned()
        },
        "-f".to_owned(),
        format_selector(request)?,
        "-o".to_owned(),
        output_template(request),
    ]);
    if let Some(items) = &request.playlist_items {
        if items.is_empty() || items.iter().any(|item| *item == 0 || *item > 100_000) {
            return Err(CoreError::InvalidDownloaderOption(
                "プレイリストの項目番号が正しくありません".to_owned(),
            ));
        }
        let mut sorted = items.clone();
        sorted.sort_unstable();
        sorted.dedup();
        args.push("--playlist-items".to_owned());
        args.push(
            sorted
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(","),
        );
    }

    if request.kind == DownloadKind::Audio {
        args.push("--extract-audio".to_owned());
        args.push("--audio-format".to_owned());
        args.push("best".to_owned());
        args.push("--audio-quality".to_owned());
        args.push("0".to_owned());
    }

    if request.embed_subtitles {
        let languages = if request.subtitle_languages.is_empty() {
            "ja,en".to_owned()
        } else {
            for language in &request.subtitle_languages {
                if language.is_empty()
                    || !language
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                {
                    return Err(CoreError::InvalidSubtitleLanguage(language.clone()));
                }
            }
            request.subtitle_languages.join(",")
        };
        args.push("--write-subs".to_owned());
        args.push("--write-auto-subs".to_owned());
        args.push("--embed-subs".to_owned());
        args.push("--sub-langs".to_owned());
        args.push(languages);
    }

    if request.embed_metadata {
        args.push("--embed-metadata".to_owned());
    }
    if request.embed_thumbnail {
        args.push("--embed-thumbnail".to_owned());
    }

    append_downloader_args(&mut args, request)?;

    args.push("--".to_owned());
    args.push(request.url.trim().to_owned());
    Ok(args)
}

/// yt-dlpの出力1行から読み取れた出来事。
#[derive(Debug, Clone, PartialEq)]
pub enum DownloadEvent {
    Progress {
        percent: f64,
        total: Option<String>,
        speed: Option<String>,
        eta: Option<String>,
    },
    Destination(PathBuf),
    Merging(PathBuf),
    Processing(String),
    Error(String),
    Other(String),
}

fn token_after(tokens: &[&str], marker: &str) -> Option<String> {
    tokens
        .iter()
        .position(|token| *token == marker)
        .and_then(|index| tokens.get(index + 1))
        .map(|value| (*value).to_owned())
}

/// yt-dlpの出力1行を解析する。
#[must_use]
pub fn parse_output_line(line: &str) -> DownloadEvent {
    let line = line.trim();
    if let Some(message) = line.strip_prefix("ERROR:") {
        return DownloadEvent::Error(message.trim().to_owned());
    }
    if let Some(path) = line.strip_prefix("[download] Destination: ") {
        return DownloadEvent::Destination(PathBuf::from(path.trim()));
    }
    if let Some(path) = line.strip_prefix("[ExtractAudio] Destination: ") {
        return DownloadEvent::Destination(PathBuf::from(path.trim()));
    }
    // 既存ファイル再取得時。Destination行が出ないため、ここで保存先を拾う。
    if let Some(rest) = line.strip_prefix("[download] ") {
        for suffix in [
            " has already been downloaded and merged",
            " has already been downloaded",
        ] {
            if let Some(path) = rest.strip_suffix(suffix) {
                let path = path.trim();
                if !path.is_empty() {
                    return DownloadEvent::Destination(PathBuf::from(path));
                }
            }
        }
    }
    if let Some(rest) = line.strip_prefix("[Merger] Merging formats into ") {
        return DownloadEvent::Merging(PathBuf::from(rest.trim().trim_matches('"').to_owned()));
    }
    if line.starts_with("[ExtractAudio]")
        || line.starts_with("[EmbedSubtitle]")
        || line.starts_with("[Metadata]")
        || line.starts_with("[ThumbnailsConvertor]")
    {
        return DownloadEvent::Processing(line.to_owned());
    }

    // aria2cの進捗行。例:
    // [#2089b0 512KiB/2.0MiB(25%) CN:4 DL:1.0MiB ETA:1s]
    if line.starts_with("[#") && line.contains("DL:") {
        if let Some(event) = parse_aria2c_progress(line) {
            return event;
        }
    }

    if let Some(rest) = line.strip_prefix("[download]") {
        let tokens: Vec<&str> = rest.split_whitespace().collect();
        if let Some(percent) = tokens
            .first()
            .and_then(|token| token.strip_suffix('%'))
            .and_then(|value| value.parse::<f64>().ok())
        {
            return DownloadEvent::Progress {
                percent: percent.clamp(0.0, 100.0),
                total: token_after(&tokens, "of")
                    .map(|value| value.trim_start_matches('~').to_owned()),
                speed: token_after(&tokens, "at"),
                eta: token_after(&tokens, "ETA"),
            };
        }
    }

    DownloadEvent::Other(line.to_owned())
}

fn parse_aria2c_progress(line: &str) -> Option<DownloadEvent> {
    let percent_start = line.find('(')?;
    let percent_end = line[percent_start..].find("%)")? + percent_start;
    let percent: f64 = line[percent_start + 1..percent_end].parse().ok()?;
    let before = &line[..percent_start];
    let total = before
        .rsplit('/')
        .next()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let token_value = |marker: &str| {
        line.split_whitespace()
            .find_map(|token| token.strip_prefix(marker))
            .map(|value| value.trim_end_matches(']').to_owned())
    };
    Some(DownloadEvent::Progress {
        percent: percent.clamp(0.0, 100.0),
        total,
        speed: token_value("DL:").map(|value| format!("{value}/s")),
        eta: token_value("ETA:"),
    })
}

/// ダウンロードの状態。
#[derive(Debug, Clone, PartialEq)]
pub enum DownloadState {
    Queued,
    FetchingInfo,
    Downloading { percent: f64 },
    Processing,
    Completed { output: Option<PathBuf> },
    Failed { message: String },
    Cancelled,
}

impl DownloadState {
    /// 実行中（情報取得・ダウンロード・後処理）かどうか。
    #[must_use]
    pub fn is_running(&self) -> bool {
        matches!(
            self,
            Self::FetchingInfo | Self::Downloading { .. } | Self::Processing
        )
    }

    /// 終了済み（完了・失敗・取消）かどうか。
    #[must_use]
    pub fn is_finished(&self) -> bool {
        matches!(
            self,
            Self::Completed { .. } | Self::Failed { .. } | Self::Cancelled
        )
    }

    /// yt-dlpの出来事を受けて状態を進める。
    /// 終了済みの状態は、遅れて届いた出来事で上書きしない。
    pub fn apply(&mut self, event: &DownloadEvent) {
        if self.is_finished() {
            return;
        }
        match event {
            DownloadEvent::Progress { percent, .. } => {
                *self = Self::Downloading { percent: *percent };
            }
            DownloadEvent::Destination(_) => {
                if matches!(self, Self::Queued | Self::FetchingInfo) {
                    *self = Self::Downloading { percent: 0.0 };
                }
            }
            DownloadEvent::Merging(_) | DownloadEvent::Processing(_) => {
                *self = Self::Processing;
            }
            DownloadEvent::Error(message) => {
                *self = Self::Failed {
                    message: message.clone(),
                };
            }
            DownloadEvent::Other(_) => {
                // 抽出中の行。捨てずに情報取得中として扱う。
                if matches!(self, Self::Queued) {
                    *self = Self::FetchingInfo;
                }
            }
        }
    }

    /// プロセス終了後に呼ぶ。成功していれば完了、失敗していれば失敗にする。
    pub fn finish(&mut self, success: bool, output: Option<PathBuf>) {
        if matches!(self, Self::Cancelled | Self::Failed { .. }) {
            return;
        }
        *self = if success {
            Self::Completed { output }
        } else {
            Self::Failed {
                message: "yt-dlpが失敗しました".to_owned(),
            }
        };
    }

    pub fn cancel(&mut self) {
        if !matches!(self, Self::Completed { .. } | Self::Failed { .. }) {
            *self = Self::Cancelled;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> DownloadRequest {
        DownloadRequest::new("https://example.com/watch?v=abc", "/tmp/downloads")
    }

    #[test]
    fn rejects_option_injection_as_url() {
        assert!(validate_url("--exec=calc").is_err());
        assert!(validate_url("https://example.com/a b").is_err());
        assert!(validate_url("ftp://example.com/file").is_err());
        assert!(validate_url("https://example.com/watch?v=abc").is_ok());
    }

    #[test]
    fn builds_best_video_args() {
        let args = build_download_args(&request()).expect("valid request");
        assert!(args.windows(2).any(|pair| pair == ["-f", "bv*+ba/b"]));
        assert!(args.contains(&"--no-playlist".to_owned()));
        assert_eq!(args[args.len() - 2], "--");
        assert_eq!(args[args.len() - 1], "https://example.com/watch?v=abc");
    }

    #[test]
    fn always_disables_config_plugins_and_remote_components() {
        let download_args = build_download_args(&request()).expect("valid request");
        let info_args =
            build_info_args("https://example.com/watch?v=abc", false).expect("valid url");
        for args in [&download_args, &info_args] {
            assert_eq!(
                &args[..3],
                [
                    "--ignore-config",
                    "--no-plugin-dirs",
                    "--no-remote-components"
                ]
            );
        }
    }

    #[test]
    fn output_template_escapes_output_dir_and_playlist_name() {
        let mut req = DownloadRequest::new(
            "https://example.com/watch?v=abc",
            "/tmp/%(title)s-downloads",
        );
        req.playlist = true;
        let args = build_download_args(&req).expect("valid request");
        let template = args
            .windows(2)
            .find(|pair| pair[0] == "-o")
            .map(|pair| pair[1].clone())
            .expect("output template");
        assert!(template.starts_with("/tmp/%%(title)s-downloads/playlist - %(playlist_title)s/"));
    }

    #[test]
    fn builds_height_limited_args() {
        let mut req = request();
        req.quality = Quality::MaxHeight(720);
        let args = build_download_args(&req).expect("valid request");
        assert!(args
            .windows(2)
            .any(|pair| pair == ["-f", "bv*[height<=720]+ba/b[height<=720]/b"]));
    }

    #[test]
    fn rejects_absurd_height() {
        let mut req = request();
        req.quality = Quality::MaxHeight(10);
        assert_eq!(build_download_args(&req), Err(CoreError::InvalidHeight(10)));
    }

    #[test]
    fn builds_audio_args_with_thumbnail() {
        let mut req = request();
        req.kind = DownloadKind::Audio;
        req.embed_thumbnail = true;
        let args = build_download_args(&req).expect("valid request");
        assert!(args.contains(&"--extract-audio".to_owned()));
        assert!(args.contains(&"--embed-thumbnail".to_owned()));
        assert!(args.windows(2).any(|pair| pair == ["-f", "ba/b"]));
    }

    #[test]
    fn builds_subtitle_args() {
        let mut req = request();
        req.embed_subtitles = true;
        req.subtitle_languages = vec!["ja".to_owned(), "en".to_owned()];
        let args = build_download_args(&req).expect("valid request");
        assert!(args.contains(&"--embed-subs".to_owned()));
        assert!(args.windows(2).any(|pair| pair == ["--sub-langs", "ja,en"]));
    }

    #[test]
    fn parses_progress_line() {
        let event = parse_output_line("[download]  42.3% of   10.00MiB at    1.23MiB/s ETA 00:05");
        assert_eq!(
            event,
            DownloadEvent::Progress {
                percent: 42.3,
                total: Some("10.00MiB".to_owned()),
                speed: Some("1.23MiB/s".to_owned()),
                eta: Some("00:05".to_owned()),
            }
        );
    }

    #[test]
    fn builds_aria2c_args_only_when_selected() {
        let standard = build_download_args(&request()).expect("valid request");
        assert!(!standard.contains(&"--external-downloader".to_owned()));

        let mut req = request();
        req.external_downloader = ExternalDownloader::Aria2c;
        req.aria2c_connections = 8;
        req.aria2c_min_split_size_mb = 2;
        let args = build_download_args(&req).expect("valid request");
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--external-downloader", "aria2c"]));
        let downloader_args = args
            .windows(2)
            .find(|pair| pair[0] == "--external-downloader-args")
            .map(|pair| pair[1].clone())
            .expect("downloader args");
        assert!(downloader_args.starts_with("aria2c:-x8 -s8 -k2M -c "));
        // aria2c側の待ちと再試行にも上限がある。
        for expected in [
            "--connect-timeout=15",
            "--timeout=30",
            "--max-tries=3",
            "--retry-wait=3",
        ] {
            assert!(downloader_args.contains(expected), "{expected}");
        }
        // 安全固定引数はaria2c使用時も外れない。
        assert_eq!(
            &args[..3],
            [
                "--ignore-config",
                "--no-plugin-dirs",
                "--no-remote-components"
            ]
        );

        req.aria2c_connections = 99;
        assert!(build_download_args(&req).is_err());
    }

    #[test]
    fn parses_aria2c_progress_line() {
        let event = parse_output_line("[#2089b0 512KiB/2.0MiB(25%) CN:4 DL:1.0MiB ETA:1s]");
        assert_eq!(
            event,
            DownloadEvent::Progress {
                percent: 25.0,
                total: Some("2.0MiB".to_owned()),
                speed: Some("1.0MiB/s".to_owned()),
                eta: Some("1s".to_owned()),
            }
        );
    }

    #[test]
    fn program_lookup_uses_given_path() {
        let dir = std::env::temp_dir().join(format!("seal-rust-path-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("aria2c"), b"dummy").expect("dummy program");
        assert!(program_available_in_path("aria2c", dir.as_os_str()));
        assert!(!program_available_in_path(
            "no-such-program-xyz",
            dir.as_os_str()
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn info_args_are_flat_and_bounded() {
        let args =
            build_info_args("https://example.com/playlist?list=abc", true).expect("valid url");
        assert!(args.contains(&"--flat-playlist".to_owned()));
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--socket-timeout", "15"]));
        assert!(args.windows(2).any(|pair| pair == ["-R", "1"]));
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--extractor-retries", "1"]));
        // ダウンロード側は一覧取得にはしないが、待ちと再試行には
        // 上限を付ける（応答しない取得先で止まり続けないため）。
        let download = build_download_args(&request()).expect("valid request");
        assert!(!download.contains(&"--flat-playlist".to_owned()));
        assert!(download
            .windows(2)
            .any(|pair| pair == ["--socket-timeout", "15"]));
        assert!(download.windows(2).any(|pair| pair == ["-R", "3"]));
        assert!(download
            .windows(2)
            .any(|pair| pair == ["--extractor-retries", "2"]));
    }

    #[test]
    fn playlist_items_become_argument() {
        let mut req = request();
        req.playlist = true;
        req.playlist_items = Some(vec![3, 1, 3]);
        let args = build_download_args(&req).expect("valid request");
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--playlist-items", "1,3"]));
        req.playlist_items = Some(vec![0]);
        assert!(build_download_args(&req).is_err());
    }

    #[test]
    fn extracts_url_from_shared_text() {
        assert_eq!(
            extract_first_url("曲名 https://example.com/watch?v=abc)。"),
            Some("https://example.com/watch?v=abc".to_owned())
        );
        assert_eq!(extract_first_url("リンクなし"), None);
    }

    #[test]
    fn parses_already_downloaded() {
        assert_eq!(
            parse_output_line("[download] /tmp/a b.mp4 has already been downloaded"),
            DownloadEvent::Destination(PathBuf::from("/tmp/a b.mp4"))
        );
        assert_eq!(
            parse_output_line("[download] /tmp/a.mp4 has already been downloaded and merged"),
            DownloadEvent::Destination(PathBuf::from("/tmp/a.mp4"))
        );
    }

    #[test]
    fn parses_destination_and_error() {
        assert_eq!(
            parse_output_line("[download] Destination: /tmp/a b.mp4"),
            DownloadEvent::Destination(PathBuf::from("/tmp/a b.mp4"))
        );
        assert_eq!(
            parse_output_line("ERROR: Video unavailable"),
            DownloadEvent::Error("Video unavailable".to_owned())
        );
    }

    #[test]
    fn state_moves_to_completed() {
        let mut state = DownloadState::Queued;
        state.apply(&parse_output_line("[download] 100% of 10.00MiB in 00:03"));
        assert_eq!(state, DownloadState::Downloading { percent: 100.0 });
        state.finish(true, Some(PathBuf::from("/tmp/a.mp4")));
        assert_eq!(
            state,
            DownloadState::Completed {
                output: Some(PathBuf::from("/tmp/a.mp4"))
            }
        );
    }
}
