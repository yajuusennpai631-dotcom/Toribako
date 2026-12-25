//! 画面本体。ホーム、ダウンロード中、履歴、設定の4画面を持つ。
//!
//! ホームは見出し、リンク入力欄、右下の貼り付け／ダウンロードボタンだけに
//! 絞り、画質選択は情報取得後に下から出るシートで行う。構成はSealの
//! 実機画面（要素の少なさと余白）を参考にしたが、色・文面・アイコンの
//! 形はToribakoのものを使っている。詳細はDESIGN.md。
//!
//! Tauriアプリ内では実エンジンとつながり、動画情報取得、ダウンロード、
//! キャンセル、履歴、設定をTauriコマンド経由で行う。
//! ブラウザ単体（trunk serve）ではモック表示になり、進捗はタイマーで
//! 進める疑似実行になる。どちらも状態遷移はコアの型を通す。

use crate::tauri::{
    focus_selector, invoke, is_tauri, listen_progress, listen_update_progress, mock_flag,
    on_escape_key, on_resume, read_clipboard_text, set_theme_attribute, AppInfo, DownloadCandidate,
    HistoryPage, SettingsResponse, UpdateInfo,
};
use gloo_timers::future::TimeoutFuture;
use leptos::prelude::*;
use leptos::task::spawn_local;
use seal_rust_core::{
    build_download_args, extract_first_url, format_duration, format_unix_seconds_utc,
    parse_media_info, validate_url, DownloadEvent, DownloadHistoryEntry, DownloadKind,
    DownloadRequest, DownloadState, HistoryStatus, MediaFormat, MediaInfo, Quality,
};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Downloads,
    History,
    Settings,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Home => "ホーム",
            Self::Downloads => "ダウンロード",
            Self::History => "履歴",
            Self::Settings => "設定",
        }
    }
}

/// 画質・音声のみの選択肢。コアの型へ変換して使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormatChoice {
    Best,
    Height1080,
    Height720,
    Height480,
    AudioOnly,
}

impl FormatChoice {
    fn label(self) -> &'static str {
        match self {
            Self::Best => "最高画質",
            Self::Height1080 => "1080p",
            Self::Height720 => "720p",
            Self::Height480 => "480p",
            Self::AudioOnly => "音声のみ",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Best => "元の動画のいちばん高い画質",
            Self::Height1080 => "フルHDまで",
            Self::Height720 => "HDまで",
            Self::Height480 => "容量を抑える",
            Self::AudioOnly => "音だけを保存",
        }
    }

    fn kind_and_quality(self) -> (DownloadKind, Quality) {
        match self {
            Self::Best => (DownloadKind::Video, Quality::Best),
            Self::Height1080 => (DownloadKind::Video, Quality::MaxHeight(1080)),
            Self::Height720 => (DownloadKind::Video, Quality::MaxHeight(720)),
            Self::Height480 => (DownloadKind::Video, Quality::MaxHeight(480)),
            Self::AudioOnly => (DownloadKind::Audio, Quality::Best),
        }
    }
}

const FORMAT_CHOICES: [FormatChoice; 5] = [
    FormatChoice::Best,
    FormatChoice::Height1080,
    FormatChoice::Height720,
    FormatChoice::Height480,
    FormatChoice::AudioOnly,
];

const MOCK_INFO_JSON: &str = r#"{
  "id": "mock-001",
  "title": "冬休みの工作記録 — テスト動画",
  "uploader": "モックチャンネル",
  "duration": 754,
  "extractor": "mock",
  "webpage_url": "https://example.com/watch?v=mock-001",
  "formats": [
    {"format_id": "137", "format": "137 - 1920x1080 (1080p)", "ext": "mp4", "width": 1920, "height": 1080, "vcodec": "avc1", "acodec": "none", "filesize_approx": 125829120},
    {"format_id": "136", "format": "136 - 1280x720 (720p)", "ext": "mp4", "width": 1280, "height": 720, "vcodec": "avc1", "acodec": "none", "filesize_approx": 62914560},
    {"format_id": "140", "format": "140 - audio only (m4a)", "ext": "m4a", "vcodec": "none", "acodec": "mp4a", "abr": 128, "filesize_approx": 12058624}
  ]
}"#;

/// モックのプレイリスト。URLに「playlist」が含まれるときだけ使う。
/// 実エンジンでは取得結果のentriesがそのまま一覧になる。
const MOCK_PLAYLIST_JSON: &str = r#"{
  "id": "mock-playlist",
  "title": "冬休みのプレイリスト",
  "uploader": "モックチャンネル",
  "extractor": "mock",
  "webpage_url": "https://example.com/playlist?list=mock-playlist",
  "entries": [
    {"id": "mock-song-1", "title": "曲 1 — サンプルタイトル", "uploader": "モックチャンネル", "duration": 197, "url": "https://example.com/watch?v=mock-song-1"},
    {"id": "mock-song-2", "title": "曲 2 — サンプルタイトル", "uploader": "モックチャンネル", "duration": 214},
    {"id": "mock-song-3", "title": "曲 3 — とても長いタイトルのサンプルで、折り返しても一覧が崩れないことを確かめるための曲", "uploader": "モックチャンネル", "duration": 231},
    {"id": "mock-song-4", "title": "曲 4 — サンプルタイトル", "uploader": "モックチャンネル", "duration": 248},
    {"id": "mock-song-5", "title": "曲 5 — サンプルタイトル", "uploader": "モックチャンネル", "duration": 265},
    {"id": "mock-song-6", "title": "曲 6 — サンプルタイトル", "uploader": "モックチャンネル", "duration": 282},
    {"id": "mock-song-7", "title": "曲 7 — サンプルタイトル", "uploader": "モックチャンネル", "duration": 299},
    {"id": "mock-song-8", "title": "曲 8 — サンプルタイトル", "uploader": "モックチャンネル", "duration": 316}
  ]
}"#;

fn mock_info(url: &str) -> Option<MediaInfo> {
    if url.contains("playlist") {
        parse_media_info(MOCK_PLAYLIST_JSON).ok()
    } else {
        parse_media_info(MOCK_INFO_JSON).ok()
    }
}

/// ダウンローダーの値を利用者の言葉にする。
/// 設定と進捗イベントの値は "standard" / "aria2c" / "suzumebin"。
fn downloader_label(value: &str) -> &'static str {
    match value {
        "aria2c" => "aria2c",
        "suzumebin" => "すずめ便",
        _ => "標準",
    }
}

/// 直接メディアリンクらしいURLか（拡張子で見る）。
fn is_direct_media_url(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let lower = path.to_ascii_lowercase();
    [
        ".mp4", ".webm", ".m4v", ".mov", ".mp3", ".m4a", ".wav", ".ogg",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

/// モックの保存候補。実エンジンでは取得結果の `candidates` がそのまま
/// 一覧になる。モックでは、URLに「candidates」を含むと複数候補、
/// 「candidate」を含むか、すずめ便選択で直接メディアリンクのときに
/// 1件の候補を出す。署名付きURLは候補に持たせない。
fn mock_candidates(url: &str, downloader: &str) -> Option<Vec<DownloadCandidate>> {
    if url.contains("candidates") {
        Some(vec![
            DownloadCandidate {
                id: "mock-candidate-1".to_owned(),
                title: Some("本編の動画".to_owned()),
                format: Some("MP4・1080p".to_owned()),
                size_bytes: Some(125_829_120),
                size_estimate: None,
            },
            DownloadCandidate {
                id: "mock-candidate-2".to_owned(),
                title: Some(
                    "軽い版の動画 — とても長いタイトルのサンプルで、折り返しても一覧が崩れないことを確かめるための候補"
                        .to_owned(),
                ),
                format: Some("MP4・720p".to_owned()),
                size_bytes: Some(62_914_560),
                size_estimate: None,
            },
            DownloadCandidate {
                id: "mock-candidate-3".to_owned(),
                title: Some("音声だけ".to_owned()),
                format: Some("M4A".to_owned()),
                size_bytes: None,
                size_estimate: Some("約12MB".to_owned()),
            },
        ])
    } else if url.contains("candidate") || (downloader == "suzumebin" && is_direct_media_url(url)) {
        Some(vec![DownloadCandidate {
            id: "mock-candidate-1".to_owned(),
            title: Some("直接リンクの動画".to_owned()),
            format: Some("MP4".to_owned()),
            size_bytes: Some(62_914_560),
            size_estimate: None,
        }])
    } else {
        None
    }
}

/// 候補の大きさ表示。推定文字列があればそれを、無ければ数値から作る。
fn candidate_size_text(candidate: &DownloadCandidate) -> String {
    if let Some(estimate) = &candidate.size_estimate {
        if !estimate.trim().is_empty() {
            return estimate.clone();
        }
    }
    candidate
        .size_bytes
        .map_or_else(|| "大きさ不明".to_owned(), format_bytes)
}

fn mock_history() -> Vec<DownloadHistoryEntry> {
    let mut completed = DownloadHistoryEntry::new(
        1_798_113_600,
        "https://example.com/watch?v=mock-000",
        DownloadKind::Video,
        HistoryStatus::Completed,
    );
    completed.title = Some("前回のテスト動画".to_owned());
    completed.uploader = Some("モックチャンネル".to_owned());
    completed.output_path = Some(PathBuf::from("downloads/前回のテスト動画 [mock-000].mp4"));
    completed.file_size_bytes = Some(29_532_000);
    completed.duration_seconds = Some(372.0);

    let mut audio = DownloadHistoryEntry::new(
        1_798_027_200,
        "https://example.com/watch?v=mock-audio",
        DownloadKind::Audio,
        HistoryStatus::Completed,
    );
    audio.title = Some("音声だけのサンプル".to_owned());
    audio.uploader = Some("モックチャンネル".to_owned());
    audio.output_path = Some(PathBuf::from(
        "downloads/音声だけのサンプル [mock-audio].m4a",
    ));
    audio.file_size_bytes = Some(5_242_880);
    audio.duration_seconds = Some(215.0);

    let mut failed = DownloadHistoryEntry::new(
        1_797_940_800,
        "https://example.com/watch?v=mock-failed",
        DownloadKind::Video,
        HistoryStatus::Failed,
    );
    failed.title = Some("失敗したサンプル".to_owned());
    failed.uploader = Some("モックチャンネル".to_owned());

    vec![completed, audio, failed]
}

/// 利用者の言葉で大きさを見せる（MB / KB、細かい単位は出さない）。
fn format_bytes(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let value = bytes as f64;
    if value >= 1_000_000_000.0 {
        format!("{:.1}GB", value / 1_000_000_000.0)
    } else if value >= 1_000_000.0 {
        format!("約{:.0}MB", value / 1_000_000.0)
    } else if value >= 1_000.0 {
        format!("約{:.0}KB", value / 1_000.0)
    } else {
        format!("{bytes}B")
    }
}

fn has_video(format: &MediaFormat) -> bool {
    format
        .vcodec
        .as_deref()
        .is_some_and(|codec| codec != "none")
        || format.height.is_some()
}

fn has_audio(format: &MediaFormat) -> bool {
    format
        .acodec
        .as_deref()
        .is_some_and(|codec| codec != "none")
}

/// 画質の選択肢ごとの、だいたいの大きさ。
///
/// 映像と音声が分かれている形式では両方を足す。分からなければNone。
fn estimated_size(media: &MediaInfo, choice: FormatChoice) -> Option<u64> {
    let best_audio = media
        .formats
        .iter()
        .filter(|format| !has_video(format) && has_audio(format))
        .filter_map(MediaFormat::size_bytes)
        .max();
    if choice == FormatChoice::AudioOnly {
        best_audio.or_else(|| {
            media
                .formats
                .iter()
                .filter(|format| has_audio(format))
                .filter_map(MediaFormat::size_bytes)
                .min()
        })
    } else {
        let cap = match choice {
            FormatChoice::Best => u32::MAX,
            FormatChoice::Height1080 => 1080,
            FormatChoice::Height720 => 720,
            FormatChoice::Height480 => 480,
            FormatChoice::AudioOnly => 0,
        };
        let video = media
            .formats
            .iter()
            .filter(|format| has_video(format))
            .filter(|format| format.height.is_some_and(|height| height <= cap))
            .max_by_key(|format| (format.height.unwrap_or(0), format.size_bytes()))?;
        let video_size = video.size_bytes()?;
        if has_audio(video) {
            Some(video_size)
        } else {
            Some(video_size + best_audio.unwrap_or(0))
        }
    }
}

/// 形式1件を利用者の言葉で表す。形式IDのような生の数字は前面に出さない。
fn human_format_label(format: &MediaFormat) -> String {
    let ext = format
        .ext
        .as_deref()
        .map(str::to_ascii_uppercase)
        .unwrap_or_default();
    if has_video(format) {
        let height = format
            .height
            .map_or_else(|| "動画".to_owned(), |height| format!("{height}p"));
        if ext.is_empty() {
            height
        } else {
            format!("{height}・{ext}")
        }
    } else if let Some(abr) = format.abr {
        format!("音声・{ext}・{abr:.0}kbps")
    } else {
        format!("音声・{ext}")
    }
}

fn state_label(state: &DownloadState) -> String {
    match state {
        DownloadState::Queued => "待機中".to_owned(),
        DownloadState::FetchingInfo => "情報を取得中".to_owned(),
        // パーセントは大きな数字で別に出すため、ここでは繰り返さない。
        DownloadState::Downloading { .. } => "ダウンロード中".to_owned(),
        DownloadState::Processing => "変換・埋め込み中".to_owned(),
        DownloadState::Completed { .. } => "完了".to_owned(),
        DownloadState::Failed { message } => format!("失敗: {message}"),
        DownloadState::Cancelled => "キャンセル済み".to_owned(),
    }
}

fn status_label(status: HistoryStatus) -> &'static str {
    match status {
        HistoryStatus::Completed => "完了",
        HistoryStatus::Failed => "失敗",
        HistoryStatus::Cancelled => "キャンセル",
        HistoryStatus::Unknown => "不明",
    }
}

/// 履歴の日時を端末の時刻で「2026/12/24 21:00」の形にする。
/// コアのUTC表記（秒とUTC付き）は利用者には分かりにくいため画面側で直す。
fn format_history_date(unix_seconds: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let millis = unix_seconds as f64 * 1000.0;
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(millis));
    if date.get_time().is_nan() {
        return format_unix_seconds_utc(unix_seconds);
    }
    format!(
        "{}/{:02}/{:02} {:02}:{:02}",
        date.get_full_year(),
        date.get_month() + 1,
        date.get_date(),
        date.get_hours(),
        date.get_minutes()
    )
}

#[component]
fn Icon(paths: &'static [&'static str]) -> impl IntoView {
    view! {
        <svg
            class="icon"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="1.8"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
        >
            {paths.iter().map(|d| view! { <path d=*d /> }).collect_view()}
        </svg>
    }
}

const ICON_DOWNLOAD: &[&str] = &["M12 4v11", "m7 11 5 5 5-5", "M5 20h14"];
const ICON_HISTORY: &[&str] = &["M4 12a8 8 0 1 1 2.3 5.6", "M4 20v-5h5", "M12 8v4l3 2"];
const ICON_SETTINGS: &[&str] = &[
    "M4 7h8M18 7h2M4 17h4M14 17h6",
    "M12 7a3 3 0 1 0 6 0a3 3 0 1 0-6 0",
    "M5 17a3 3 0 1 0 6 0a3 3 0 1 0-6 0",
];
const ICON_CLIPBOARD: &[&str] = &[
    "M9 5H7a2 2 0 0 0-2 2v12a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V7a2 2 0 0 0-2-2h-2",
    "M9 3h6v4H9z",
];
const ICON_BACK: &[&str] = &["M15 5l-7 7 7 7"];
const ICON_PLAY: &[&str] = &["M8 5v14l11-7Z"];
const ICON_X: &[&str] = &["M6 6l12 12M18 6 6 18"];
const ICON_CHECK: &[&str] = &["m5 12.5 4.5 4.5L19 7.5"];

/// 上部バーの小さなアイコン操作。名前はaria-labelとtitleで伝える。
#[component]
fn IconButton(page: RwSignal<Page>, target: Page, paths: &'static [&'static str]) -> impl IntoView {
    view! {
        <button
            type="button"
            class="icon-button"
            class:active=move || page.get() == target
            aria-label=target.title()
            title=target.title()
            aria-current=move || (page.get() == target).then_some("page")
            on:click=move |_| page.set(target)
        >
            <Icon paths=paths />
        </button>
    }
}

#[component]
fn Toggle(label: &'static str, description: &'static str, value: RwSignal<bool>) -> impl IntoView {
    view! {
        <label class="toggle-row">
            <span class="toggle-text">
                <span class="toggle-label">{label}</span>
                <span class="toggle-description">{description}</span>
            </span>
            <input
                type="checkbox"
                class="switch"
                prop:checked=move || value.get()
                on:change=move |ev| value.set(event_target_checked(&ev))
            />
        </label>
    }
}

#[component]
fn App() -> impl IntoView {
    // Tauriアプリ内なら実エンジン、ブラウザ単体ならモック表示。
    let tauri_mode = is_tauri();
    let page = RwSignal::new(Page::Home);
    let url = RwSignal::new(String::new());
    let url_error = RwSignal::new(Option::<String>::None);
    let info = RwSignal::new(Option::<MediaInfo>::None);
    // 取得済み情報がどのURLのものか。URLを変えたら取り直す。
    let info_url = RwSignal::new(Option::<String>::None);
    let fetching = RwSignal::new(false);
    // 取得の世代。キャンセルやURL変更のあとに遅れて届いた結果を捨てる。
    let fetch_generation = RwSignal::new(0_u64);
    let fetch_elapsed = RwSignal::new(0_u32);
    // プレイリストの各項目を選んでいるか。infoのentriesと対応する。
    let playlist_selected = RwSignal::new(Vec::<bool>::new());
    // ページ・直接リンクの保存候補。候補が1件なら選んだ状態でシートを
    // 開き、複数なら一覧から選んでもらう。選択は候補IDで返す。
    let candidates = RwSignal::new(Vec::<DownloadCandidate>::new());
    let candidate_url = RwSignal::new(Option::<String>::None);
    let selected_candidate = RwSignal::new(Option::<String>::None);
    let sheet_open = RwSignal::new(false);
    let choice = RwSignal::new(FormatChoice::Height720);
    let embed_subtitles = RwSignal::new(false);
    let embed_thumbnail = RwSignal::new(true);
    let embed_metadata = RwSignal::new(true);
    let playlist = RwSignal::new(false);
    let output_dir = RwSignal::new("downloads".to_owned());
    let theme = RwSignal::new("system".to_owned());
    let downloader = RwSignal::new("standard".to_owned());
    let aria2c_connections = RwSignal::new("4".to_owned());
    let direct_connections = RwSignal::new("4".to_owned());
    let direct_speed_limit_kib = RwSignal::new(String::new());

    let state = RwSignal::new(if tauri_mode {
        DownloadState::Queued
    } else {
        DownloadState::Downloading { percent: 42.0 }
    });
    let speed = RwSignal::new(if tauri_mode {
        "-".to_owned()
    } else {
        "8.4MB/s".to_owned()
    });
    let eta = RwSignal::new(if tauri_mode {
        "-".to_owned()
    } else {
        "00:09".to_owned()
    });
    let running = RwSignal::new(false);
    let cancel_requested = RwSignal::new(false);
    let history = RwSignal::new(if tauri_mode {
        Vec::new()
    } else {
        mock_history()
    });
    let notice = RwSignal::new(Option::<String>::None);
    let job_title = RwSignal::new(if tauri_mode {
        "まだダウンロードしていません".to_owned()
    } else {
        "冬休みの工作記録 — テスト動画".to_owned()
    });
    let total_size = RwSignal::new(if tauri_mode {
        "-".to_owned()
    } else {
        "約60MB".to_owned()
    });
    // 実行中ジョブの一覧。プレイリストは項目ごとに別ジョブになる。
    let current_job_ids = RwSignal::new(Vec::<u64>::new());
    let app_version = RwSignal::new(if tauri_mode {
        String::new()
    } else {
        "0.1.4（モック）".to_owned()
    });
    let yt_dlp_version = RwSignal::new(String::new());
    // 設定はJSONのまま保持し、保存時に知らない項目を落とさない。
    let saved_settings = RwSignal::new(Option::<serde_json::Value>::None);
    // 実行中ジョブの方法・接続数・一時停止。進捗イベントの任意項目で
    // 更新し、すずめ便のときだけ一時停止／再開を出す。
    let active_downloader = RwSignal::new("standard".to_owned());
    let connections = RwSignal::new(Option::<u32>::None);
    let paused = RwSignal::new(false);
    // 扱えない形式で標準へ戻したときの知らせ。スナックバーは消えるため、
    // ダウンロード画面にも残して分かるようにする。
    let fallback_notice = RwSignal::new(Option::<String>::None);
    // アプリ自動更新。想定コマンドは check_update / download_update /
    // install_update、進捗イベントは update-progress（tauri.rs参照）。
    // モックでは既定で更新ありの知らせを出し、?mock=no-update で
    // 更新なし、?mock=update-downloading で取得中の状態を確認できる。
    let mock_no_update = !tauri_mode && mock_flag("no-update");
    let mock_update_downloading = !tauri_mode && mock_flag("update-downloading");
    let update_check_enabled = RwSignal::new(true);
    let update_available = RwSignal::new(!tauri_mode && !mock_no_update);
    let latest_version = RwSignal::new(if tauri_mode || mock_no_update {
        Option::<String>::None
    } else {
        Some("0.1.5".to_owned())
    });
    let update_notes = RwSignal::new(Option::<String>::None);
    let update_banner = RwSignal::new(!tauri_mode && !mock_no_update);
    let update_checking = RwSignal::new(false);
    let update_downloading = RwSignal::new(false);
    let update_percent = RwSignal::new(0.0_f64);
    let update_ready = RwSignal::new(false);
    let update_message = RwSignal::new(Option::<String>::None);
    let update_path = RwSignal::new(Option::<String>::None);

    if tauri_mode {
        // 実エンジンからの進捗イベントを受け取る。
        listen_progress(move |event| {
            if !current_job_ids.get_untracked().contains(&event.job_id) {
                return;
            }
            let is_terminal = matches!(event.status.as_str(), "completed" | "failed" | "cancelled");
            if is_terminal {
                current_job_ids.update(|ids| ids.retain(|id| *id != event.job_id));
            }
            let all_done = current_job_ids.get_untracked().is_empty();
            if is_terminal && all_done {
                paused.set(false);
            }
            if let Some(title) = &event.title {
                job_title.set(title.clone());
            }
            if let Some(total) = &event.total {
                total_size.set(total.clone());
            }
            if let Some(value) = &event.downloader {
                // すずめ便を選んでいたのに標準で進んでいる場合は、
                // 扱えない形式で戻したことが分かるよう知らせを残す。
                if value == "standard"
                    && downloader.get_untracked() == "suzumebin"
                    && active_downloader.get_untracked() == "suzumebin"
                {
                    let message = event
                        .notice
                        .clone()
                        .or_else(|| event.message.clone())
                        .unwrap_or_else(|| {
                            "この形式はすずめ便で扱えないため、標準の方法で保存しています。"
                                .to_owned()
                        });
                    fallback_notice.set(Some(message.clone()));
                    notice.set(Some(message));
                }
                active_downloader.set(value.clone());
            }
            if event.connections.is_some() {
                connections.set(event.connections);
            }
            if let Some(value) = event.paused {
                paused.set(value);
            }
            if let Some(message) = &event.notice {
                if event.status == "downloading" || event.status == "queued" {
                    fallback_notice.set(Some(message.clone()));
                    notice.set(Some(message.clone()));
                }
            }
            match event.status.as_str() {
                "queued" => {
                    state.set(DownloadState::Queued);
                    if let Some(message) = &event.message {
                        notice.set(Some(message.clone()));
                    }
                }
                "fetching_info" => state.set(DownloadState::FetchingInfo),
                "downloading" => {
                    state.set(DownloadState::Downloading {
                        percent: event.percent.unwrap_or(0.0),
                    });
                    speed.set(event.speed.clone().unwrap_or_else(|| "-".to_owned()));
                    eta.set(event.eta.clone().unwrap_or_else(|| "-".to_owned()));
                }
                "processing" => state.set(DownloadState::Processing),
                "completed" => {
                    state.set(DownloadState::Completed {
                        output: event.output_path.clone().map(PathBuf::from),
                    });
                    speed.set("-".to_owned());
                    eta.set("-".to_owned());
                    running.set(!all_done);
                    if all_done {
                        notice.set(Some("ダウンロードが完了しました。".to_owned()));
                    }
                    spawn_local(async move {
                        if let Ok(page_data) =
                            invoke::<HistoryPage>("list_history", serde_json::json!({"limit": 100}))
                                .await
                        {
                            history.set(page_data.entries);
                        }
                    });
                }
                "failed" => {
                    state.set(DownloadState::Failed {
                        message: event
                            .message
                            .clone()
                            .unwrap_or_else(|| "失敗しました".to_owned()),
                    });
                    speed.set("-".to_owned());
                    eta.set("-".to_owned());
                    running.set(!all_done);
                    notice.set(event.message.clone());
                }
                "cancelled" => {
                    state.set(DownloadState::Cancelled);
                    speed.set("-".to_owned());
                    eta.set("-".to_owned());
                    running.set(!all_done);
                    notice.set(Some("キャンセルしました。".to_owned()));
                }
                _ => {}
            }
        });

        // 保存済み設定と履歴を読み込む。
        spawn_local(async move {
            match invoke::<SettingsResponse>("load_settings", serde_json::json!({})).await {
                Ok(response) => {
                    // 設定はJSONのまま読む。downloaderは
                    // "standard" / "aria2c" / "suzumebin" の文字列。
                    let settings = response.settings;
                    let text = |key: &str| {
                        settings
                            .get(key)
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    };
                    let flag = |key: &str, fallback: bool| {
                        settings
                            .get(key)
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(fallback)
                    };
                    let number = |key: &str| settings.get(key).and_then(serde_json::Value::as_u64);
                    if let Some(value) = text("output_dir") {
                        output_dir.set(value);
                    }
                    playlist.set(flag("playlist", false));
                    embed_subtitles.set(flag("embed_subtitles", false));
                    embed_metadata.set(flag("embed_metadata", true));
                    embed_thumbnail.set(flag("embed_thumbnail", false));
                    downloader.set(match text("downloader").as_deref() {
                        Some("aria2c") => "aria2c".to_owned(),
                        Some("suzumebin") => "suzumebin".to_owned(),
                        _ => "standard".to_owned(),
                    });
                    if let Some(value) = number("aria2c_connections") {
                        aria2c_connections.set(value.to_string());
                    }
                    if let Some(value) = number("direct_connections") {
                        direct_connections.set(value.to_string());
                    }
                    direct_speed_limit_kib.set(
                        number("direct_max_bytes_per_second")
                            .map(|bytes| (bytes / 1024).to_string())
                            .unwrap_or_default(),
                    );
                    let kind = text("default_kind").unwrap_or_default();
                    choice.set(if kind.eq_ignore_ascii_case("audio") {
                        FormatChoice::AudioOnly
                    } else {
                        match number("max_height") {
                            Some(1080) => FormatChoice::Height1080,
                            Some(720) => FormatChoice::Height720,
                            Some(480) => FormatChoice::Height480,
                            _ => FormatChoice::Best,
                        }
                    });
                    if let Some(value) = text("theme") {
                        theme.set(value);
                    }
                    update_check_enabled.set(flag("update_check_enabled", true));
                    if !response.warnings.is_empty() {
                        notice.set(Some(response.warnings.join(" / ")));
                    }
                    saved_settings.set(Some(settings));
                    // 起動時の自動確認。新しい版があるときだけ控えめに
                    // 知らせ、失敗したときは何も出さない。
                    if update_check_enabled.get_untracked() {
                        spawn_local(async move {
                            if let Ok(info) = invoke::<UpdateInfo>(
                                "check_update",
                                serde_json::json!({"force": false}),
                            )
                            .await
                            {
                                if let Some(current) = &info.current_version {
                                    app_version.set(current.clone());
                                }
                                if info.update_available {
                                    latest_version.set(info.latest_version);
                                    update_notes.set(info.release_notes);
                                    update_available.set(true);
                                    update_banner.set(true);
                                } else if info.latest_version.is_some() {
                                    latest_version.set(info.latest_version);
                                }
                            }
                        });
                    }
                }
                Err(message) => notice.set(Some(format!("設定を読めませんでした: {message}"))),
            }
            if let Ok(info) = invoke::<AppInfo>("app_info", serde_json::json!({})).await {
                app_version.set(info.app_version);
                yt_dlp_version.set(info.yt_dlp_version.unwrap_or_else(|| "不明".to_owned()));
            }
            // 共有メニューから開かれた場合は、受け取ったURLを入れておく。
            if let Ok(Some(shared)) =
                invoke::<Option<String>>("take_shared_url", serde_json::json!({})).await
            {
                if let Some(shared) = extract_first_url(&shared) {
                    url.set(shared);
                    url_error.set(None);
                    notice.set(Some(
                        "共有されたリンクを受け取りました。ダウンロードボタンを押してください。"
                            .to_owned(),
                    ));
                }
            }
            if let Ok(page_data) =
                invoke::<HistoryPage>("list_history", serde_json::json!({"limit": 100})).await
            {
                if page_data.truncated || page_data.skipped_lines > 0 {
                    notice.set(Some(
                        "履歴の一部を読み飛ばしました（上限超過または壊れた行）。".to_owned(),
                    ));
                }
                history.set(page_data.entries);
            }
        });
    }

    if tauri_mode {
        // 起動中に共有されたURLは、画面へ戻ったときに取り直す。
        on_resume(move || {
            spawn_local(async move {
                if let Ok(Some(shared)) =
                    invoke::<Option<String>>("take_shared_url", serde_json::json!({})).await
                {
                    if let Some(shared) = extract_first_url(&shared) {
                        if url.get_untracked() != shared {
                            url.set(shared);
                            url_error.set(None);
                            page.set(Page::Home);
                            notice.set(Some(
                                "共有されたリンクを受け取りました。ダウンロードボタンを押してください。"
                                    .to_owned(),
                            ));
                        }
                    }
                }
            });
        });
    }

    if tauri_mode {
        listen_update_progress(move |progress| {
            if let Some(percent) = progress.percent {
                update_percent.set(percent.clamp(0.0, 100.0));
            }
            if progress.path.is_some() {
                update_path.set(progress.path);
            }
            match progress.status.as_deref() {
                Some("completed") => {
                    update_percent.set(100.0);
                    update_downloading.set(false);
                    update_ready.set(true);
                }
                Some("failed") => {
                    update_downloading.set(false);
                    if let Some(message) = progress.message {
                        update_message.set(Some(message));
                    }
                }
                _ => {}
            }
        });
    }
    if mock_update_downloading {
        update_downloading.set(true);
        update_percent.set(42.0);
        spawn_local(async move {
            for step in 5..=10_u32 {
                TimeoutFuture::new(700).await;
                update_percent.set(f64::from(step) * 10.0);
            }
            update_downloading.set(false);
            update_ready.set(true);
        });
    }

    // 更新を確認する（設定画面のボタン）。手動確認では、最新だった
    // ことや失敗したことも設定画面へ出す。起動時の自動確認とは別。
    let check_update_action = move |_| {
        if update_checking.get() {
            return;
        }
        update_checking.set(true);
        update_message.set(Some("更新を確認しています…".to_owned()));
        if tauri_mode {
            spawn_local(async move {
                match invoke::<UpdateInfo>("check_update", serde_json::json!({"force": true})).await
                {
                    Ok(info) => {
                        if let Some(current) = &info.current_version {
                            app_version.set(current.clone());
                        }
                        latest_version.set(info.latest_version.clone());
                        update_notes.set(info.release_notes);
                        update_available.set(info.update_available);
                        if info.update_available {
                            update_banner.set(true);
                            update_message.set(Some(format!(
                                "新しい版 {} があります。",
                                info.latest_version.as_deref().unwrap_or("")
                            )));
                        } else if let Some(message) = info.message {
                            update_message.set(Some(message));
                        } else {
                            update_message.set(Some("今の版が最新です。".to_owned()));
                        }
                    }
                    Err(message) => {
                        update_message.set(Some(format!(
                            "更新を確認できませんでした。通信できるか確かめて、もう一度試してください。（{message}）"
                        )));
                    }
                }
                update_checking.set(false);
            });
            return;
        }
        spawn_local(async move {
            TimeoutFuture::new(600).await;
            if mock_no_update {
                latest_version.set(Some("0.1.4".to_owned()));
                update_available.set(false);
                update_message.set(Some("今の版が最新です（モック）。".to_owned()));
            } else {
                latest_version.set(Some("0.1.5".to_owned()));
                update_available.set(true);
                update_banner.set(true);
                update_message.set(Some("新しい版 0.1.5 があります（モック）。".to_owned()));
            }
            update_checking.set(false);
        });
    };

    // 更新をダウンロードする。終わったら、インストール画面を開く前の
    // 案内（許可と署名の話）を出してから開く形にする。
    let download_update_action = move |_| {
        if update_downloading.get() {
            return;
        }
        update_banner.set(true);
        update_downloading.set(true);
        update_ready.set(false);
        update_percent.set(0.0);
        update_message.set(None);
        if tauri_mode {
            let version = latest_version.get();
            spawn_local(async move {
                match invoke::<serde_json::Value>(
                    "download_update",
                    serde_json::json!({"version": version}),
                )
                .await
                {
                    Ok(result) => {
                        if let Some(path) = result.get("path").and_then(serde_json::Value::as_str) {
                            update_path.set(Some(path.to_owned()));
                        }
                        update_percent.set(100.0);
                        update_ready.set(true);
                    }
                    Err(message) => {
                        update_message.set(Some(format!(
                            "更新をダウンロードできませんでした。もう一度試してください。（{message}）"
                        )));
                    }
                }
                update_downloading.set(false);
            });
            return;
        }
        spawn_local(async move {
            for step in 1..=10_u32 {
                TimeoutFuture::new(300).await;
                update_percent.set(f64::from(step) * 10.0);
            }
            update_downloading.set(false);
            update_ready.set(true);
        });
    };

    // インストール画面を開く。許可が無い場合は案内文を出す。
    let install_update_action = move |_| {
        if tauri_mode {
            spawn_local(async move {
                if let Err(message) = invoke::<bool>(
                    "install_update",
                    serde_json::json!({"path": update_path.get_untracked()}),
                )
                .await
                {
                    update_message.set(Some(format!(
                        "インストール画面を開けませんでした。設定でToribakoに「不明なアプリのインストール」を許可してから、もう一度試してください。（{message}）"
                    )));
                }
            });
            return;
        }
        notice.set(Some(
            "モック表示のため、インストール画面は開きません。".to_owned(),
        ));
    };

    // ダウンロードボタンの動作。情報がまだなら取得してシートを開き、
    // 取得済みならシートをもう一度開く。やることは1つに見える形にする。
    // すずめ便では、取得結果に保存候補（candidates）があれば候補シートを
    // 開く。候補が1件なら選んだ状態で自然に進め、複数なら一覧から選ぶ。
    let primary_action = move || {
        if fetching.get() {
            return;
        }
        if info.get().is_some() && info_url.get().as_deref() == Some(url.get().trim()) {
            sheet_open.set(true);
            return;
        }
        if !candidates.get().is_empty() && candidate_url.get().as_deref() == Some(url.get().trim())
        {
            sheet_open.set(true);
            return;
        }
        match validate_url(&url.get()) {
            Ok(()) => {
                url_error.set(None);
                fetching.set(true);
                fetch_elapsed.set(0);
                let generation = fetch_generation.get() + 1;
                fetch_generation.set(generation);
                if tauri_mode {
                    let target_url = url.get();
                    let target_playlist = playlist.get();
                    // 取得中であることが分かるよう、経過秒数を数える。
                    spawn_local(async move {
                        loop {
                            TimeoutFuture::new(1_000).await;
                            if !fetching.get_untracked()
                                || fetch_generation.get_untracked() != generation
                            {
                                break;
                            }
                            fetch_elapsed.update(|elapsed| *elapsed += 1);
                        }
                    });
                    spawn_local(async move {
                        // 候補一覧が混ざる場合に備え、まずJSONで受ける。
                        // 候補には表示用タイトル・形式・大きさ推定・候補ID
                        // だけが入り、署名付きURLは画面へ来ない。
                        let result = invoke::<serde_json::Value>(
                            "fetch_media_info",
                            serde_json::json!({
                                "url": target_url,
                                "playlist": target_playlist,
                            }),
                        )
                        .await;
                        // キャンセルされた、またはURLが変わっていたら結果を捨てる。
                        if fetch_generation.get_untracked() != generation
                            || url.get_untracked().trim() != target_url.trim()
                        {
                            return;
                        }
                        match result {
                            Ok(value) => {
                                let found = value
                                    .get("candidates")
                                    .and_then(|list| {
                                        serde_json::from_value::<Vec<DownloadCandidate>>(
                                            list.clone(),
                                        )
                                        .ok()
                                    })
                                    .filter(|list| !list.is_empty());
                                if let Some(found) = found {
                                    selected_candidate.set(if found.len() == 1 {
                                        Some(found[0].id.clone())
                                    } else {
                                        None
                                    });
                                    candidate_url.set(Some(target_url.trim().to_owned()));
                                    candidates.set(found);
                                    info.set(None);
                                    info_url.set(None);
                                    sheet_open.set(true);
                                } else {
                                    match serde_json::from_value::<MediaInfo>(value) {
                                        Ok(media) => {
                                            playlist_selected.set(vec![true; media.entries.len()]);
                                            candidates.set(Vec::new());
                                            candidate_url.set(None);
                                            selected_candidate.set(None);
                                            info_url.set(Some(target_url.trim().to_owned()));
                                            info.set(Some(media));
                                            sheet_open.set(true);
                                        }
                                        Err(error) => {
                                            url_error.set(Some(format!(
                                                "動画情報を読み取れませんでした: {error}"
                                            )));
                                        }
                                    }
                                }
                            }
                            Err(message) => {
                                info.set(None);
                                info_url.set(None);
                                candidates.set(Vec::new());
                                candidate_url.set(None);
                                if message.contains("キャンセル") {
                                    // タイムアウト等の失敗とは分けて伝える。URL入力は残す。
                                    url_error.set(None);
                                    notice.set(Some("情報の取得をキャンセルしました。".to_owned()));
                                } else {
                                    url_error.set(Some(message));
                                }
                            }
                        }
                        fetching.set(false);
                    });
                } else if let Some(found) = mock_candidates(&url.get(), &downloader.get()) {
                    selected_candidate.set(if found.len() == 1 {
                        Some(found[0].id.clone())
                    } else {
                        None
                    });
                    candidate_url.set(Some(url.get().trim().to_owned()));
                    candidates.set(found);
                    info.set(None);
                    info_url.set(None);
                    fetching.set(false);
                    sheet_open.set(true);
                } else {
                    let media = mock_info(&url.get());
                    if let Some(media) = &media {
                        playlist_selected.set(vec![true; media.entries.len()]);
                    }
                    candidates.set(Vec::new());
                    candidate_url.set(None);
                    selected_candidate.set(None);
                    info_url.set(Some(url.get().trim().to_owned()));
                    info.set(media);
                    fetching.set(false);
                    sheet_open.set(true);
                }
            }
            Err(error) => {
                url_error.set(Some(error.to_string()));
                info.set(None);
                info_url.set(None);
                candidates.set(Vec::new());
                candidate_url.set(None);
            }
        }
    };

    // 情報取得のキャンセル。エンジン側のプロセスまで止め、画面を解放し、
    // 遅れて届く結果は捨てる。URL入力は保持する。
    let cancel_fetch = move || {
        fetch_generation.update(|generation| *generation += 1);
        fetching.set(false);
        url_error.set(None);
        notice.set(Some("情報の取得をキャンセルしました。".to_owned()));
        if tauri_mode {
            spawn_local(async move {
                let _ = invoke::<bool>("cancel_fetch_info", serde_json::json!({})).await;
            });
        }
    };

    let paste_action = move || {
        spawn_local(async move {
            match read_clipboard_text().await {
                Ok(text) => {
                    let text = extract_first_url(&text).unwrap_or_else(|| text.trim().to_owned());
                    if text.is_empty() {
                        notice.set(Some(
                            "クリップボードにリンクがありませんでした。".to_owned(),
                        ));
                    } else {
                        url.set(text);
                        url_error.set(None);
                        notice.set(None);
                    }
                }
                Err(_) => {
                    notice.set(Some(
                        "貼り付けできませんでした。入力欄を長押しして貼り付けてください。"
                            .to_owned(),
                    ));
                }
            }
        });
    };

    let start_download = move |_| {
        sheet_open.set(false);
        let (kind, quality) = choice.get().kind_and_quality();
        // プレイリストのときは、選んだ項目の番号（1始まり）を渡す。
        // 全件選択のときは省略し、従来どおり全件として扱う。
        let entry_count = info.get().map_or(0, |media| media.entries.len());
        let selected_items: Vec<usize> = playlist_selected
            .get()
            .iter()
            .enumerate()
            .filter(|(_, selected)| **selected)
            .map(|(index, _)| index + 1)
            .collect();
        let playlist_items = if entry_count > 0 && selected_items.len() < entry_count {
            Some(selected_items)
        } else {
            None
        };
        // 選んだ項目はURL付きでも渡し、エンジンが項目ごとに別ジョブへ展開する。
        let playlist_entries: Vec<serde_json::Value> = info
            .get()
            .map(|media| {
                media
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| {
                        playlist_selected.get().get(*index).copied().unwrap_or(true)
                    })
                    .map(|(index, entry)| {
                        serde_json::json!({
                            "index": index + 1,
                            "url": entry.entry_url(),
                            "media_id": entry.id,
                            "title": entry.title,
                            "uploader": entry.uploader_or_channel(),
                            "duration_seconds": entry.duration_seconds,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let want_playlist = playlist.get() || entry_count > 0;
        // 候補を選んだ場合は候補IDだけを返す。署名付きURLは画面に無い。
        let candidate_id = selected_candidate.get();
        let chosen_candidate = candidates
            .get()
            .into_iter()
            .find(|candidate| Some(&candidate.id) == candidate_id.as_ref());
        // 候補を選んだ取得はすずめ便の経路として扱う。
        let effective_downloader = if chosen_candidate.is_some() {
            "suzumebin".to_owned()
        } else {
            downloader.get()
        };
        active_downloader.set(effective_downloader.clone());
        paused.set(false);
        fallback_notice.set(None);
        connections.set(if effective_downloader == "suzumebin" {
            direct_connections.get().trim().parse().ok()
        } else if effective_downloader == "aria2c" {
            aria2c_connections.get().trim().parse().ok()
        } else {
            None
        });
        if tauri_mode {
            if let Err(error) = validate_url(&url.get()) {
                url_error.set(Some(error.to_string()));
                page.set(Page::Home);
                return;
            }
            url_error.set(None);
            let max_height = match quality {
                Quality::Best => None,
                Quality::MaxHeight(height) => Some(height),
            };
            let media = info.get().map(|media| {
                serde_json::json!({
                    "media_id": media.id,
                    "title": media.title,
                    "uploader": media.uploader_or_channel(),
                    "duration_seconds": media.duration_seconds,
                    "extractor": media.extractor,
                })
            });
            if let Some(media) = info.get() {
                job_title.set(media.display_title().to_owned());
            }
            if let Some(candidate) = &chosen_candidate {
                if let Some(title) = &candidate.title {
                    job_title.set(title.clone());
                }
                total_size.set(candidate_size_text(candidate));
            }
            let options = serde_json::json!({
                "url": url.get(),
                "kind": kind,
                "max_height": max_height,
                "playlist": want_playlist,
                "playlist_items": playlist_items,
                "playlist_entries": playlist_entries,
                "embed_subtitles": embed_subtitles.get(),
                "embed_metadata": embed_metadata.get(),
                "embed_thumbnail": embed_thumbnail.get(),
                "output_dir": output_dir.get(),
                "media": media,
                "downloader": effective_downloader,
                "candidate_id": candidate_id,
            });
            running.set(true);
            state.set(DownloadState::Queued);
            speed.set("-".to_owned());
            eta.set("-".to_owned());
            total_size.set("-".to_owned());
            page.set(Page::Downloads);
            notice.set(Some("ダウンロードを開始しています…".to_owned()));
            spawn_local(async move {
                match invoke::<Vec<u64>>("start_download", serde_json::json!({"options": options}))
                    .await
                {
                    Ok(job_ids) => {
                        current_job_ids.set(job_ids);
                        notice.set(None);
                    }
                    Err(message) => {
                        running.set(false);
                        state.set(DownloadState::Failed {
                            message: message.clone(),
                        });
                        notice.set(Some(message));
                    }
                }
            });
            return;
        }
        let mut request = DownloadRequest::new(url.get(), PathBuf::from(output_dir.get()));
        request.kind = kind;
        request.quality = quality;
        request.playlist = want_playlist;
        request.embed_subtitles = embed_subtitles.get();
        request.embed_metadata = embed_metadata.get();
        request.embed_thumbnail = embed_thumbnail.get();

        if let Err(error) = build_download_args(&request) {
            url_error.set(Some(error.to_string()));
            page.set(Page::Home);
            return;
        }
        url_error.set(None);
        cancel_requested.set(false);
        if let Some(candidate) = &chosen_candidate {
            if let Some(title) = &candidate.title {
                job_title.set(title.clone());
            }
            total_size.set(candidate_size_text(candidate));
        } else if let Some(media) = info.get() {
            job_title.set(media.display_title().to_owned());
        }
        // モックではURLに「fallback」を含むと、すずめ便で扱えない形式を
        // 標準へ戻した表示を確認できる。
        let mock_fallback = downloader.get() == "suzumebin" && url.get().contains("fallback");
        running.set(true);
        state.set(DownloadState::Queued);
        speed.set("-".to_owned());
        eta.set("-".to_owned());
        page.set(Page::Downloads);
        notice.set(Some(
            "モック実行中です。実際のダウンロードは行われていません。".to_owned(),
        ));

        spawn_local(async move {
            for step in 1..=20_u32 {
                // 一時停止中は進めない。再開かキャンセルを待つ。
                while paused.get() && !cancel_requested.get() {
                    TimeoutFuture::new(200).await;
                }
                TimeoutFuture::new(260).await;
                if mock_fallback && step == 3 {
                    active_downloader.set("standard".to_owned());
                    connections.set(None);
                    let message =
                        "この形式はすずめ便で扱えないため、標準の方法で保存しています（モック）。"
                            .to_owned();
                    fallback_notice.set(Some(message.clone()));
                    notice.set(Some(message));
                }
                if cancel_requested.get() {
                    state.update(DownloadState::cancel);
                    speed.set("-".to_owned());
                    eta.set("-".to_owned());
                    running.set(false);
                    paused.set(false);
                    notice.set(Some("キャンセルしました（モック）。".to_owned()));
                    return;
                }
                #[allow(clippy::cast_precision_loss)]
                let percent = f64::from(step) * 5.0;
                state.update(|current| {
                    current.apply(&DownloadEvent::Progress {
                        percent,
                        total: Some("約60MB".to_owned()),
                        speed: Some("8.4MB/s".to_owned()),
                        eta: Some(format!("00:{:02}", 20 - step)),
                    });
                });
                speed.set("8.4MB/s".to_owned());
                eta.set(format!("00:{:02}", 20 - step));
            }
            state.update(|current| {
                current.apply(&DownloadEvent::Processing(
                    "[Metadata] モック処理".to_owned(),
                ));
            });
            TimeoutFuture::new(600).await;
            let output = PathBuf::from(output_dir.get())
                .join("冬休みの工作記録 — テスト動画 [mock-001].mp4");
            state.update(|current| current.finish(true, Some(output.clone())));
            paused.set(false);
            speed.set("-".to_owned());
            eta.set("-".to_owned());
            running.set(false);
            let mut entry =
                DownloadHistoryEntry::new(1_798_122_600, url.get(), kind, HistoryStatus::Completed);
            entry.title = Some("冬休みの工作記録 — テスト動画".to_owned());
            entry.uploader = Some("モックチャンネル".to_owned());
            entry.output_path = Some(output);
            entry.file_size_bytes = Some(62_914_560);
            entry.duration_seconds = Some(754.0);
            history.update(|entries| entries.insert(0, entry));
            notice.set(Some(
                "モックのダウンロードが完了し、履歴へ追加しました。".to_owned(),
            ));
        });
    };

    let cancel_download = move |_| {
        if tauri_mode {
            let job_ids = current_job_ids.get();
            if !job_ids.is_empty() {
                spawn_local(async move {
                    for job_id in job_ids {
                        let _ = invoke::<bool>(
                            "cancel_download",
                            serde_json::json!({"job_id": job_id}),
                        )
                        .await;
                    }
                });
            }
            return;
        }
        cancel_requested.set(true);
        if !running.get() {
            state.update(DownloadState::cancel);
            speed.set("-".to_owned());
            eta.set("-".to_owned());
        }
    };

    // 一時停止／再開はすずめ便のジョブだけ。実エンジンでは
    // pause_download / resume_download がfalseを返したら、その旨を出す。
    let toggle_pause = move |_| {
        if !running.get() || active_downloader.get() != "suzumebin" {
            return;
        }
        let want_pause = !paused.get();
        if tauri_mode {
            let job_ids = current_job_ids.get();
            if job_ids.is_empty() {
                return;
            }
            spawn_local(async move {
                let command = if want_pause {
                    "pause_download"
                } else {
                    "resume_download"
                };
                let mut accepted = false;
                for job_id in job_ids {
                    if let Ok(true) =
                        invoke::<bool>(command, serde_json::json!({"job_id": job_id})).await
                    {
                        accepted = true;
                    }
                }
                if accepted {
                    paused.set(want_pause);
                    notice.set(Some(if want_pause {
                        "一時停止しました。".to_owned()
                    } else {
                        "再開しました。".to_owned()
                    }));
                } else {
                    notice.set(Some("このダウンロードは一時停止できません。".to_owned()));
                }
            });
            return;
        }
        paused.set(want_pause);
        notice.set(Some(if want_pause {
            "一時停止しました（モック）。".to_owned()
        } else {
            "再開しました（モック）。".to_owned()
        }));
    };

    let save_settings_action = move |_| {
        if !tauri_mode {
            notice.set(Some("モック表示のため、設定は保存されません。".to_owned()));
            return;
        }
        // 読み込んだ設定JSONへ画面の値を重ねる。知らない項目は落とさない。
        let mut settings = saved_settings
            .get()
            .filter(serde_json::Value::is_object)
            .unwrap_or_else(|| serde_json::json!({}));
        let (kind, quality) = choice.get().kind_and_quality();
        if let Some(object) = settings.as_object_mut() {
            object.insert("theme".to_owned(), serde_json::json!(theme.get()));
            object.insert("output_dir".to_owned(), serde_json::json!(output_dir.get()));
            object.insert("playlist".to_owned(), serde_json::json!(playlist.get()));
            object.insert(
                "update_check_enabled".to_owned(),
                serde_json::json!(update_check_enabled.get()),
            );
            object.insert(
                "embed_subtitles".to_owned(),
                serde_json::json!(embed_subtitles.get()),
            );
            object.insert(
                "embed_metadata".to_owned(),
                serde_json::json!(embed_metadata.get()),
            );
            object.insert(
                "embed_thumbnail".to_owned(),
                serde_json::json!(embed_thumbnail.get()),
            );
            // "standard" / "aria2c" / "suzumebin" をそのまま保存する。
            object.insert("downloader".to_owned(), serde_json::json!(downloader.get()));
            if let Ok(value) = aria2c_connections.get().trim().parse::<u64>() {
                object.insert("aria2c_connections".to_owned(), serde_json::json!(value));
            }
            if let Ok(value) = direct_connections.get().trim().parse::<u64>() {
                object.insert("direct_connections".to_owned(), serde_json::json!(value));
            }
            match direct_speed_limit_kib
                .get()
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|kib| *kib > 0)
            {
                Some(kib) => {
                    object.insert(
                        "direct_max_bytes_per_second".to_owned(),
                        serde_json::json!(kib.saturating_mul(1024)),
                    );
                }
                None => {
                    object.remove("direct_max_bytes_per_second");
                }
            }
            object.insert(
                "default_kind".to_owned(),
                serde_json::json!(match kind {
                    DownloadKind::Video => "Video",
                    DownloadKind::Audio => "Audio",
                }),
            );
            match quality {
                Quality::Best => {
                    object.remove("max_height");
                }
                Quality::MaxHeight(height) => {
                    object.insert("max_height".to_owned(), serde_json::json!(height));
                }
            }
        }
        let settings_to_save = settings.clone();
        spawn_local(async move {
            match invoke::<Vec<String>>(
                "save_settings",
                serde_json::json!({"settings": settings_to_save}),
            )
            .await
            {
                Ok(warnings) => {
                    saved_settings.set(Some(settings));
                    if warnings.is_empty() {
                        notice.set(Some("設定を保存しました。".to_owned()));
                    } else {
                        notice.set(Some(warnings.join(" / ")));
                    }
                }
                Err(message) => {
                    notice.set(Some(format!("設定を保存できませんでした: {message}")));
                }
            }
        });
    };

    Effect::new(move |_| {
        set_theme_attribute(&theme.get());
    });

    // 通知は出しっぱなしにせず、少ししたら自分で消える。
    // 下の内容を覆い続けないためで、閉じるボタンでも消せる。
    Effect::new(move |_| {
        if let Some(message) = notice.get() {
            spawn_local(async move {
                TimeoutFuture::new(5_000).await;
                if notice.get().as_deref() == Some(message.as_str()) {
                    notice.set(None);
                }
            });
        }
    });

    // シートはEscapeでも閉じ、開いたら閉じるボタンへフォーカスを移す。
    on_escape_key(move || {
        if sheet_open.get_untracked() {
            sheet_open.set(false);
        }
    });
    Effect::new(move |_| {
        if sheet_open.get() {
            spawn_local(async move {
                TimeoutFuture::new(60).await;
                if sheet_open.get_untracked() {
                    focus_selector(".sheet .icon-button");
                }
            });
        }
    });

    view! {
        <div class="app">
            <header class="appbar">
                <div class="appbar-left">
                    {move || {
                        if page.get() == Page::Home {
                            view! {
                                <IconButton page=page target=Page::Settings paths=ICON_SETTINGS />
                            }
                                .into_any()
                        } else {
                            view! {
                                <button
                                    type="button"
                                    class="icon-button"
                                    aria-label="ホームへ戻る"
                                    title="ホームへ戻る"
                                    on:click=move |_| page.set(Page::Home)
                                >
                                    <Icon paths=ICON_BACK />
                                </button>
                            }
                                .into_any()
                        }
                    }}
                </div>
                <div class="appbar-right">
                    <IconButton page=page target=Page::Downloads paths=ICON_DOWNLOAD />
                    <IconButton page=page target=Page::History paths=ICON_HISTORY />
                    {move || {
                        (page.get() != Page::Home)
                            .then(|| {
                                view! {
                                    <IconButton
                                        page=page
                                        target=Page::Settings
                                        paths=ICON_SETTINGS
                                    />
                                }
                            })
                    }}
                </div>
            </header>

            <main class="main">
                {move || {
                    (update_banner.get()
                        && (update_available.get()
                            || update_downloading.get()
                            || update_ready.get()))
                    .then(|| {
                        view! {
                            <section class="update-panel" role="status" aria-label="アプリの更新">
                                <div class="update-text">
                                    <strong>
                                        {move || {
                                            if update_ready.get() {
                                                "更新の準備ができました".to_owned()
                                            } else if update_downloading.get() {
                                                format!(
                                                    "更新をダウンロードしています… {:.0}%",
                                                    update_percent.get(),
                                                )
                                            } else {
                                                format!(
                                                    "新しい版 {} があります",
                                                    latest_version
                                                        .get()
                                                        .unwrap_or_default(),
                                                )
                                            }
                                        }}
                                    </strong>
                                    {move || {
                                        update_notes.get().map(|notes| {
                                            view! { <p class="update-notes">{notes}</p> }
                                        })
                                    }}
                                    {move || {
                                        update_downloading.get().then(|| {
                                            view! {
                                                <div
                                                    class="progress-track update-progress"
                                                    role="progressbar"
                                                    aria-label="更新ダウンロードの進み具合"
                                                    aria-valuemin="0"
                                                    aria-valuemax="100"
                                                    aria-valuenow=move || {
                                                        format!("{:.0}", update_percent.get())
                                                    }
                                                >
                                                    <div
                                                        class="progress-bar"
                                                        style=move || {
                                                            format!(
                                                                "width: {:.0}%",
                                                                update_percent.get(),
                                                            )
                                                        }
                                                    ></div>
                                                </div>
                                            }
                                        })
                                    }}
                                    {move || {
                                        update_ready.get().then(|| {
                                            view! {
                                                <p class="update-guidance">
                                                    "次にインストール画面が開きます。許可を求められたら、Toribakoに「不明なアプリのインストール」を許可してください。今のアプリと同じ署名でなければ、Androidが安全のためインストールを止めます。その場合は無理に入れず、配布元を確認してください。"
                                                </p>
                                            }
                                        })
                                    }}
                                    {move || {
                                        update_message.get().map(|message| {
                                            view! {
                                                <p class="update-guidance">{message}</p>
                                            }
                                        })
                                    }}
                                </div>
                                <div class="update-actions">
                                    {move || {
                                        if update_ready.get() {
                                            view! {
                                                <button
                                                    type="button"
                                                    class="button primary"
                                                    on:click=install_update_action
                                                >
                                                    "インストール画面を開く"
                                                </button>
                                            }
                                                .into_any()
                                        } else if update_downloading.get() {
                                            view! {
                                                <button
                                                    type="button"
                                                    class="button primary"
                                                    disabled
                                                >
                                                    "ダウンロード中"
                                                </button>
                                            }
                                                .into_any()
                                        } else {
                                            view! {
                                                <button
                                                    type="button"
                                                    class="button primary"
                                                    on:click=download_update_action
                                                >
                                                    "今すぐ更新"
                                                </button>
                                            }
                                                .into_any()
                                        }
                                    }}
                                    <button
                                        type="button"
                                        class="button secondary"
                                        disabled=move || update_downloading.get()
                                        on:click=move |_| update_banner.set(false)
                                    >
                                        "あとで"
                                    </button>
                                </div>
                            </section>
                        }
                    })
                }}
                {move || match page.get() {
                    Page::Home => {
                        view! {
                            <section class="home" aria-label="ホーム">
                                <h1 class="app-title">"Toribako"</h1>
                                <p class="app-subtitle">
                                    "動画と音声を保存する"
                                    {(!tauri_mode)
                                        .then(|| {
                                            view! {
                                                <span class="mock-chip">
                                                    "モック表示・実エンジン未接続"
                                                </span>
                                            }
                                        })}
                                </p>
                                <label class="sr-only" for="url-input">
                                    "動画リンク"
                                </label>
                                <input
                                    id="url-input"
                                    class="url-field"
                                    type="url"
                                    inputmode="url"
                                    autocomplete="off"
                                    autocapitalize="off"
                                    spellcheck="false"
                                    placeholder="動画リンクを貼る"
                                    aria-invalid=move || {
                                        url_error.get().is_some().to_string()
                                    }
                                    aria-describedby="url-message"
                                    prop:value=move || url.get()
                                    on:input=move |ev| {
                                        url.set(event_target_value(&ev));
                                        if fetching.get() {
                                            // 取得中にURLを変えたら、古い取得は止めて捨てる。
                                            cancel_fetch();
                                        }
                                    }
                                    on:keydown=move |ev| {
                                        if ev.key() == "Enter" && !ev.is_composing() {
                                            primary_action();
                                        }
                                    }
                                />
                                <div id="url-message">
                                    {move || {
                                        url_error.get().map(|message| {
                                            let guidance = if message.contains("タイムアウト") {
                                                "件数が多いプレイリストや、通信が遅いときに起こります。少し待ってから、もう一度試してください。"
                                            } else {
                                                "リンクが正しいか、通信できるかを確認して、もう一度試してください。"
                                            };
                                            view! {
                                                <div class="error-panel" role="alert">
                                                    <p class="error">{message}</p>
                                                    <p class="error-guidance">{guidance}</p>
                                                    <button
                                                        type="button"
                                                        class="button secondary"
                                                        on:click=move |_| primary_action()
                                                    >
                                                        "もう一度試す"
                                                    </button>
                                                </div>
                                            }
                                        })
                                    }}
                                    {move || {
                                        fetching.get().then(|| {
                                            view! {
                                                <div class="fetching-panel" role="status">
                                                    <span
                                                        class="spinner"
                                                        aria-hidden="true"
                                                    ></span>
                                                    <span class="fetching-text">
                                                        {move || {
                                                            let elapsed = fetch_elapsed.get();
                                                            if elapsed >= 8 {
                                                                format!(
                                                                    "動画情報を取得しています… {elapsed}秒。プレイリストは件数が多いと時間がかかります",
                                                                )
                                                            } else if elapsed > 0 {
                                                                format!(
                                                                    "動画情報を取得しています… {elapsed}秒",
                                                                )
                                                            } else {
                                                                "動画情報を取得しています…"
                                                                    .to_owned()
                                                            }
                                                        }}
                                                    </span>
                                                    <button
                                                        type="button"
                                                        class="button secondary"
                                                        on:click=move |_| cancel_fetch()
                                                    >
                                                        "キャンセル"
                                                    </button>
                                                </div>
                                            }
                                        })
                                    }}
                                    {move || {
                                        (!fetching.get() && url_error.get().is_none())
                                            .then(|| {
                                                view! {
                                                    <p class="home-hint">
                                                        "リンクを貼って、右下のダウンロードを押すと、画質や保存するものを選べます。プレイリストのリンクにも対応しています。"
                                                    </p>
                                                }
                                            })
                                    }}
                                </div>
                            </section>
                        }
                            .into_any()
                    }
                    Page::Downloads => {
                        view! {
                            <section class="page" aria-label="ダウンロード">
                                <h1 class="page-title">"ダウンロード"</h1>
                                <p class="job-title">{move || job_title.get()}</p>
                                {move || {
                                    fallback_notice.get().map(|message| {
                                        view! {
                                            <div class="fallback-panel" role="status">
                                                <strong>"標準の方法で保存しています"</strong>
                                                <p>{message}</p>
                                            </div>
                                        }
                                    })
                                }}
                                <p class="big-percent">
                                    {move || match state.get() {
                                        DownloadState::Downloading { percent } => {
                                            format!("{percent:.0}%")
                                        }
                                        DownloadState::Completed { .. } => "100%".to_owned(),
                                        DownloadState::Processing => "仕上げ中".to_owned(),
                                        DownloadState::Queued => "待機中".to_owned(),
                                        DownloadState::FetchingInfo => "取得中".to_owned(),
                                        DownloadState::Failed { .. } => "失敗".to_owned(),
                                        DownloadState::Cancelled => "中止".to_owned(),
                                    }}
                                </p>
                                <div
                                    class="progress-track"
                                    role="progressbar"
                                    aria-label="ダウンロードの進み具合"
                                    aria-valuemin="0"
                                    aria-valuemax="100"
                                    aria-valuenow=move || {
                                        match state.get() {
                                            DownloadState::Downloading { percent } => {
                                                format!("{percent:.0}")
                                            }
                                            DownloadState::Completed { .. } => {
                                                "100".to_owned()
                                            }
                                            _ => "0".to_owned(),
                                        }
                                    }
                                >
                                    <div
                                        class="progress-bar"
                                        style=move || {
                                            let percent = match state.get() {
                                                DownloadState::Downloading { percent } => percent,
                                                DownloadState::Completed { .. }
                                                | DownloadState::Processing => 100.0,
                                                _ => 0.0,
                                            };
                                            format!("width: {percent:.0}%")
                                        }
                                    ></div>
                                </div>
                                <dl class="stat-list">
                                    <div>
                                        <dt>"状態"</dt>
                                        <dd>{move || {
                                            if paused.get() && running.get() {
                                                "一時停止中".to_owned()
                                            } else {
                                                state_label(&state.get())
                                            }
                                        }}</dd>
                                    </div>
                                    <div>
                                        <dt>"方法"</dt>
                                        <dd>{move || {
                                            downloader_label(&active_downloader.get())
                                        }}</dd>
                                    </div>
                                    {move || {
                                        connections.get().map(|value| {
                                            view! {
                                                <div>
                                                    <dt>"接続数"</dt>
                                                    <dd>{format!("{value}接続")}</dd>
                                                </div>
                                            }
                                        })
                                    }}
                                    <div>
                                        <dt>"速度"</dt>
                                        <dd>{move || speed.get()}</dd>
                                    </div>
                                    <div>
                                        <dt>"残り時間"</dt>
                                        <dd>{move || eta.get()}</dd>
                                    </div>
                                    <div>
                                        <dt>"大きさ"</dt>
                                        <dd>{move || total_size.get()}</dd>
                                    </div>
                                </dl>
                                <div class="button-row">
                                    {move || {
                                        (active_downloader.get() == "suzumebin")
                                            .then(|| {
                                                view! {
                                                    <button
                                                        type="button"
                                                        class="button secondary"
                                                        disabled=move || !running.get()
                                                        aria-pressed=move || {
                                                            paused.get().to_string()
                                                        }
                                                        on:click=toggle_pause
                                                    >
                                                        {move || {
                                                            if paused.get() {
                                                                "再開"
                                                            } else {
                                                                "一時停止"
                                                            }
                                                        }}
                                                    </button>
                                                }
                                            })
                                    }}
                                    <button
                                        type="button"
                                        class="button danger"
                                        disabled=move || !running.get()
                                        on:click=cancel_download
                                    >
                                        <Icon paths=ICON_X />
                                        "キャンセル"
                                    </button>
                                    <button
                                        type="button"
                                        class="button secondary"
                                        disabled=move || {
                                            running.get() || url.get().trim().is_empty()
                                        }
                                        on:click=start_download
                                    >
                                        {if tauri_mode {
                                            "もう一度ダウンロード"
                                        } else {
                                            "もう一度モック実行"
                                        }}
                                    </button>
                                </div>
                                <p class="hint">
                                    {if tauri_mode {
                                        "すずめ便のときは一時停止と再開ができます。キャンセルすると、ダウンロードのプロセスごと止めます。"
                                    } else {
                                        "モック表示です。進捗はタイマーで進む疑似表示です。"
                                    }}
                                </p>
                            </section>
                        }
                            .into_any()
                    }
                    Page::History => {
                        view! {
                            <section class="page" aria-label="履歴">
                                <h1 class="page-title">"履歴"</h1>
                                {move || {
                                    history.get().is_empty().then(|| {
                                        view! {
                                            <div class="empty-state">
                                                <p>
                                                    "まだ履歴がありません。ダウンロードが終わると、ここに残ります。"
                                                </p>
                                                <button
                                                    type="button"
                                                    class="button secondary"
                                                    on:click=move |_| page.set(Page::Home)
                                                >
                                                    "リンクを貼る"
                                                </button>
                                            </div>
                                        }
                                    })
                                }}
                                <ul
                                    class="history-list"
                                    class:empty=move || history.get().is_empty()
                                >
                                    {move || {
                                        history
                                            .get()
                                            .into_iter()
                                            .map(|entry| {
                                                let title = entry
                                                    .title
                                                    .clone()
                                                    .unwrap_or_else(|| "タイトル不明".to_owned());
                                                let date = format_history_date(
                                                    entry.recorded_at_unix_seconds,
                                                );
                                                let size = entry.file_size_bytes.map_or_else(
                                                    || "-".to_owned(),
                                                    format_bytes,
                                                );
                                                let kind = match entry.kind {
                                                    DownloadKind::Video => "動画",
                                                    DownloadKind::Audio => "音声",
                                                };
                                                let status = status_label(entry.status);
                                                let failed = entry.status
                                                    != HistoryStatus::Completed;
                                                view! {
                                                    <li class="history-item">
                                                        <span
                                                            class="history-icon"
                                                            class:failed=failed
                                                        >
                                                            <Icon paths=if failed {
                                                                ICON_X
                                                            } else {
                                                                ICON_CHECK
                                                            } />
                                                        </span>
                                                        <span class="history-body">
                                                            <strong>{title}</strong>
                                                            <small class="history-meta">
                                                                <span>{date}</span>
                                                                <span>{kind}</span>
                                                                <span>{size}</span>
                                                            </small>
                                                        </span>
                                                        <span
                                                            class="status-text"
                                                            class:failed=failed
                                                        >
                                                            {status}
                                                        </span>
                                                    </li>
                                                }
                                            })
                                            .collect_view()
                                    }}
                                </ul>
                            </section>
                        }
                            .into_any()
                    }
                    Page::Settings => {
                        view! {
                            <section class="page settings-page" aria-label="設定">
                                <h1 class="page-title">"設定"</h1>

                                <h2 class="section-label">"保存"</h2>
                                <div class="setting-rows">
                                    <div class="setting-row column">
                                        <label class="setting-label" for="output-dir">
                                            "保存先フォルダ"
                                        </label>
                                        <input
                                            id="output-dir"
                                            class="text-input"
                                            type="text"
                                            autocomplete="off"
                                            prop:value=move || output_dir.get()
                                            on:input=move |ev| {
                                                output_dir.set(event_target_value(&ev));
                                            }
                                        />
                                    </div>
                                    <Toggle
                                        label="プレイリストをまとめて保存"
                                        description="プレイリストのURLでは全件を対象にする"
                                        value=playlist
                                    />
                                </div>

                                <h2 class="section-label">"ダウンロードの方法"</h2>
                                <div
                                    class="setting-rows choice-group"
                                    role="radiogroup"
                                    aria-label="ダウンローダーの選択"
                                >
                                    <button
                                        type="button"
                                        class="choice-row"
                                        role="radio"
                                        aria-checked=move || {
                                            (downloader.get() == "standard").to_string()
                                        }
                                        class:selected=move || downloader.get() == "standard"
                                        on:click=move |_| downloader.set("standard".to_owned())
                                    >
                                        <span class="choice-text">
                                            <span class="choice-label">"標準"</span>
                                            <span class="choice-description">
                                                "いつもの方法。ふだんはこれで大丈夫"
                                            </span>
                                        </span>
                                        <span class="choice-check">
                                            <Icon paths=ICON_CHECK />
                                        </span>
                                    </button>
                                    <button
                                        type="button"
                                        class="choice-row"
                                        role="radio"
                                        aria-checked=move || {
                                            (downloader.get() == "aria2c").to_string()
                                        }
                                        class:selected=move || downloader.get() == "aria2c"
                                        on:click=move |_| downloader.set("aria2c".to_owned())
                                    >
                                        <span class="choice-text">
                                            <span class="choice-label">"aria2c"</span>
                                            <span class="choice-description">
                                                "外部の高速取得。複数の接続で速くする"
                                            </span>
                                        </span>
                                        <span class="choice-check">
                                            <Icon paths=ICON_CHECK />
                                        </span>
                                    </button>
                                    <button
                                        type="button"
                                        class="choice-row"
                                        role="radio"
                                        aria-checked=move || {
                                            (downloader.get() == "suzumebin").to_string()
                                        }
                                        class:selected=move || {
                                            downloader.get() == "suzumebin"
                                        }
                                        on:click=move |_| {
                                            downloader.set("suzumebin".to_owned());
                                        }
                                    >
                                        <span class="choice-text">
                                            <span class="choice-label">"すずめ便"</span>
                                            <span class="choice-description">
                                                "Toribako専用の高速取得。直接リンク向きで、一時停止もできる"
                                            </span>
                                        </span>
                                        <span class="choice-check">
                                            <Icon paths=ICON_CHECK />
                                        </span>
                                    </button>
                                </div>
                                <p class="hint">
                                    "aria2cは選んだときだけ使います。見つからない場合は案内を出し、勝手に導入しません。すずめ便で扱えない形式のときは、標準の方法へ戻して画面で知らせます。"
                                </p>
                                <div class="setting-rows">
                                    <div class="setting-row">
                                        <label class="setting-label" for="aria2c-connections">
                                            "aria2cの接続数"
                                            <small>"1〜16"</small>
                                        </label>
                                        <input
                                            id="aria2c-connections"
                                            class="number-input"
                                            type="number"
                                            min="1"
                                            max="16"
                                            inputmode="numeric"
                                            disabled=move || downloader.get() != "aria2c"
                                            prop:value=move || aria2c_connections.get()
                                            on:input=move |ev| {
                                                aria2c_connections
                                                    .set(event_target_value(&ev));
                                            }
                                        />
                                    </div>
                                    <div class="setting-row">
                                        <label class="setting-label" for="direct-connections">
                                            "すずめ便の接続数"
                                            <small>"1〜16"</small>
                                        </label>
                                        <input
                                            id="direct-connections"
                                            class="number-input"
                                            type="number"
                                            min="1"
                                            max="16"
                                            inputmode="numeric"
                                            disabled=move || {
                                                downloader.get() != "suzumebin"
                                            }
                                            prop:value=move || direct_connections.get()
                                            on:input=move |ev| {
                                                direct_connections
                                                    .set(event_target_value(&ev));
                                            }
                                        />
                                    </div>
                                    <div class="setting-row">
                                        <label class="setting-label" for="direct-speed-limit">
                                            "すずめ便の速度制限"
                                            <small>"KiB/秒、空欄で無制限"</small>
                                        </label>
                                        <input
                                            id="direct-speed-limit"
                                            class="number-input"
                                            type="number"
                                            min="0"
                                            inputmode="numeric"
                                            disabled=move || {
                                                downloader.get() != "suzumebin"
                                            }
                                            prop:value=move || direct_speed_limit_kib.get()
                                            on:input=move |ev| {
                                                direct_speed_limit_kib
                                                    .set(event_target_value(&ev));
                                            }
                                        />
                                    </div>
                                </div>

                                <h2 class="section-label">"埋め込み"</h2>
                                <div class="setting-rows">
                                    <Toggle
                                        label="メタデータを埋め込む"
                                        description="タイトルや投稿者をファイルへ入れる"
                                        value=embed_metadata
                                    />
                                    <Toggle
                                        label="サムネイルを埋め込む"
                                        description="音声ファイルへ表紙画像を入れる"
                                        value=embed_thumbnail
                                    />
                                    <Toggle
                                        label="字幕を埋め込む"
                                        description="日本語と英語の字幕を動画へ入れる"
                                        value=embed_subtitles
                                    />
                                </div>

                                <h2 class="section-label">"アプリの更新"</h2>
                                <div class="setting-rows">
                                    <div class="setting-row">
                                        <span class="setting-label">"現在の版"</span>
                                        <span>{move || {
                                            let version = app_version.get();
                                            if version.is_empty() {
                                                "-".to_owned()
                                            } else {
                                                version
                                            }
                                        }}</span>
                                    </div>
                                    <div class="setting-row">
                                        <span class="setting-label">"最新版"</span>
                                        <span>{move || {
                                            match latest_version.get() {
                                                Some(version) => version,
                                                None => "未確認".to_owned(),
                                            }
                                        }}</span>
                                    </div>
                                    <Toggle
                                        label="起動時に更新を確認"
                                        description="新しい版があるときだけ、控えめに知らせる"
                                        value=update_check_enabled
                                    />
                                </div>
                                <div class="update-settings-actions">
                                    <button
                                        type="button"
                                        class="button secondary"
                                        disabled=move || update_checking.get()
                                        on:click=check_update_action
                                    >
                                        {move || {
                                            if update_checking.get() {
                                                "確認しています…"
                                            } else {
                                                "更新を確認"
                                            }
                                        }}
                                    </button>
                                    {move || {
                                        (update_available.get()
                                            && !update_downloading.get()
                                            && !update_ready.get())
                                        .then(|| {
                                            view! {
                                                <button
                                                    type="button"
                                                    class="button primary"
                                                    on:click=download_update_action
                                                >
                                                    "今すぐ更新"
                                                </button>
                                            }
                                        })
                                    }}
                                </div>
                                {move || {
                                    update_message.get().map(|message| {
                                        view! {
                                            <p class="hint update-message" role="status">
                                                {message}
                                            </p>
                                        }
                                    })
                                }}
                                <p class="hint">
                                    "更新はGitHubの公開リポジトリから受け取ります。インストールには許可が必要で、今のアプリと同じ署名でなければAndroidが止めます。"
                                </p>

                                <h2 class="section-label">"見た目と情報"</h2>
                                <div class="setting-rows">
                                    <div class="setting-row">
                                        <label class="setting-label" for="theme-select">
                                            "テーマ"
                                        </label>
                                        <select
                                            id="theme-select"
                                            class="select-input"
                                            prop:value=move || theme.get()
                                            on:change=move |ev| {
                                                theme.set(event_target_value(&ev));
                                            }
                                        >
                                            <option value="system">"端末に合わせる"</option>
                                            <option value="dark">"暗い"</option>
                                            <option value="light">"明るい"</option>
                                        </select>
                                    </div>
                                </div>
                                <div class="setting-rows">
                                    <div class="setting-row">
                                        <span class="setting-label">"yt-dlpの版"</span>
                                        <span>{move || {
                                            let version = yt_dlp_version.get();
                                            if version.is_empty() {
                                                "-".to_owned()
                                            } else {
                                                version
                                            }
                                        }}</span>
                                    </div>
                                </div>
                                <p class="hint">
                                    "Toribako（とりばこ） ・ ライセンスはGPL-3.0-onlyを予定しています。"
                                </p>
                                <button
                                    type="button"
                                    class="button primary wide settings-save"
                                    on:click=save_settings_action
                                >
                                    "設定を保存"
                                </button>
                            </section>
                        }
                            .into_any()
                    }
                }}
            </main>

            {move || {
                (page.get() == Page::Home)
                    .then(|| {
                        view! {
                            <div class="fab-stack">
                                <button
                                    type="button"
                                    class="fab secondary"
                                    aria-label="リンクを貼り付け"
                                    title="リンクを貼り付け"
                                    disabled=move || fetching.get()
                                    on:click=move |_| paste_action()
                                >
                                    <Icon paths=ICON_CLIPBOARD />
                                    "貼り付け"
                                </button>
                                <button
                                    type="button"
                                    class="fab primary"
                                    class:busy=move || fetching.get()
                                    aria-label="ダウンロード"
                                    title="ダウンロード"
                                    disabled=move || fetching.get()
                                    on:click=move |_| primary_action()
                                >
                                    <Icon paths=ICON_DOWNLOAD />
                                    "ダウンロード"
                                </button>
                            </div>
                        }
                    })
            }}

            {move || {
                notice
                    .get()
                    .map(|message| {
                        view! {
                            <div class="snackbar" role="status">
                                <span class="snackbar-text">{message}</span>
                                <button
                                    type="button"
                                    class="snackbar-close"
                                    aria-label="通知を閉じる"
                                    title="通知を閉じる"
                                    on:click=move |_| notice.set(None)
                                >
                                    <Icon paths=ICON_X />
                                </button>
                            </div>
                        }
                    })
            }}

            {move || {
                if !sheet_open.get() || candidates.get().is_empty() {
                    return None;
                }
                let found = candidates.get();
                let single = found.len() == 1;
                Some(view! {
                    <div
                        class="sheet-backdrop"
                        on:click=move |_| sheet_open.set(false)
                    >
                        <div
                            class="sheet"
                            role="dialog"
                            aria-modal="true"
                            aria-label="保存する候補"
                            on:click=move |ev| ev.stop_propagation()
                        >
                            <div class="sheet-handle" aria-hidden="true"></div>
                            <div class="sheet-media">
                                <div class="sheet-media-text">
                                    <h2>
                                        {if single {
                                            "このファイルを保存します"
                                        } else {
                                            "保存するものを選ぶ"
                                        }}
                                    </h2>
                                    <p>
                                        {if single {
                                            "すずめ便で高速に取得します。一時停止もできます。"
                                                .to_owned()
                                        } else {
                                            format!(
                                                "ページの中に{}件見つかりました。形式と大きさを見て選んでください。",
                                                found.len()
                                            )
                                        }}
                                    </p>
                                </div>
                                <button
                                    type="button"
                                    class="icon-button"
                                    aria-label="閉じる"
                                    title="閉じる"
                                    on:click=move |_| sheet_open.set(false)
                                >
                                    <Icon paths=ICON_X />
                                </button>
                            </div>
                            <div
                                class="quality-list candidate-list"
                                role="radiogroup"
                                aria-label="保存候補の選択"
                            >
                                {found
                                    .into_iter()
                                    .map(|candidate| {
                                        let candidate_id = candidate.id.clone();
                                        let check_id = candidate.id.clone();
                                        let click_id = candidate.id.clone();
                                        let title = candidate
                                            .title
                                            .clone()
                                            .unwrap_or_else(|| "名前不明のファイル".to_owned());
                                        let format = candidate
                                            .format
                                            .clone()
                                            .map_or_else(
                                                || "形式不明".to_owned(),
                                                |value| {
                                                    if value.len() <= 5 {
                                                        value.to_ascii_uppercase()
                                                    } else {
                                                        value
                                                    }
                                                },
                                            );
                                        let size = candidate_size_text(&candidate);
                                        view! {
                                            <button
                                                type="button"
                                                class="choice-row"
                                                role="radio"
                                                aria-checked=move || {
                                                    (selected_candidate.get().as_deref()
                                                        == Some(check_id.as_str()))
                                                    .to_string()
                                                }
                                                class:selected=move || {
                                                    selected_candidate.get().as_deref()
                                                        == Some(candidate_id.as_str())
                                                }
                                                on:click=move |_| {
                                                    selected_candidate
                                                        .set(Some(click_id.clone()));
                                                }
                                            >
                                                <span class="choice-text">
                                                    <span class="choice-label candidate-title">
                                                        {title}
                                                    </span>
                                                    <span class="choice-description">
                                                        {format}
                                                    </span>
                                                </span>
                                                <span class="choice-size">{size}</span>
                                                <span class="choice-check">
                                                    <Icon paths=ICON_CHECK />
                                                </span>
                                            </button>
                                        }
                                    })
                                    .collect_view()}
                            </div>
                            <div class="sheet-footer">
                                <button
                                    type="button"
                                    class="button primary wide sheet-download"
                                    disabled=move || {
                                        running.get() || selected_candidate.get().is_none()
                                    }
                                    on:click=start_download
                                >
                                    <Icon paths=ICON_DOWNLOAD />
                                    {if tauri_mode {
                                        "すずめ便でダウンロード"
                                    } else {
                                        "すずめ便でダウンロード（モック）"
                                    }}
                                </button>
                                <p class="sheet-footer-hint">
                                    {move || {
                                        if selected_candidate.get().is_some() {
                                            "扱えない形式のときは、標準の方法へ戻して知らせます。"
                                        } else {
                                            "保存するものを1件選んでください。"
                                        }
                                    }}
                                </p>
                            </div>
                        </div>
                    </div>
                })
            }}

            {move || {
                if !sheet_open.get() || !candidates.get().is_empty() {
                    return None;
                }
                info.get().map(|media| {
                    let title = media.display_title().to_owned();
                    let uploader = media
                        .uploader_or_channel()
                        .unwrap_or("投稿者不明")
                        .to_owned();
                    let duration = media
                        .duration_seconds
                        .and_then(format_duration)
                        .unwrap_or_else(|| "-".to_owned());
                    let thumbnail_url = media.thumbnail.clone();
                    let entries = media.entries.clone();
                    let entry_count = entries.len();
                    let is_playlist = entry_count > 0;
                    let sizes: Vec<Option<u64>> = FORMAT_CHOICES
                        .into_iter()
                        .map(|item| estimated_size(&media, item))
                        .collect();
                    let formats = media.formats.clone();
                    view! {
                        <div
                            class="sheet-backdrop"
                            on:click=move |_| sheet_open.set(false)
                        >
                            <div
                                class="sheet"
                                role="dialog"
                                aria-modal="true"
                                aria-label="保存のしかた"
                                on:click=move |ev| ev.stop_propagation()
                            >
                                <div class="sheet-handle" aria-hidden="true"></div>
                                <div class="sheet-media">
                                    <div class="sheet-thumb" aria-hidden="true">
                                        {match thumbnail_url {
                                            Some(src) => {
                                                view! {
                                                    <img
                                                        class="thumbnail-image"
                                                        src=src
                                                        alt=""
                                                    />
                                                }
                                                    .into_any()
                                            }
                                            // 画像が無いときだけ、再生できそうな
                                            // 見た目にならないよう控えめに出す。
                                            None => {
                                                view! {
                                                    <span class="sheet-play">
                                                        <Icon paths=ICON_PLAY />
                                                    </span>
                                                }
                                                    .into_any()
                                            }
                                        }}
                                    </div>
                                    <div class="sheet-media-text">
                                        <h2>{title}</h2>
                                        <p>
                                            {if is_playlist {
                                                format!("プレイリスト ・ {entry_count}件 ・ {uploader}")
                                            } else {
                                                format!("{uploader} ・ {duration}")
                                            }}
                                        </p>
                                    </div>
                                    <button
                                        type="button"
                                        class="icon-button"
                                        aria-label="閉じる"
                                        title="閉じる"
                                        on:click=move |_| sheet_open.set(false)
                                    >
                                        <Icon paths=ICON_X />
                                    </button>
                                </div>

                                {is_playlist.then(|| {
                                    // 一覧は先頭200件まで描く。選択状態は全件分持つ。
                                    let shown = entries.iter().take(200).cloned().collect::<Vec<_>>();
                                    let truncated = entry_count > shown.len();
                                    view! {
                                        <section
                                            class="playlist-section"
                                            aria-label="プレイリストの中身"
                                        >
                                            <div class="playlist-header">
                                                <h3>"保存するものを選ぶ"</h3>
                                                <span class="playlist-count">
                                                    {move || {
                                                        let selected = playlist_selected
                                                            .get()
                                                            .iter()
                                                            .filter(|selected| **selected)
                                                            .count();
                                                        format!("{selected} / {entry_count}件を選択中")
                                                    }}
                                                </span>
                                            </div>
                                            <div class="playlist-actions">
                                                <button
                                                    type="button"
                                                    class="text-button"
                                                    on:click=move |_| {
                                                        playlist_selected
                                                            .set(vec![true; entry_count]);
                                                    }
                                                >
                                                    "全て選ぶ"
                                                </button>
                                                <button
                                                    type="button"
                                                    class="text-button"
                                                    on:click=move |_| {
                                                        playlist_selected
                                                            .set(vec![false; entry_count]);
                                                    }
                                                >
                                                    "全て外す"
                                                </button>
                                            </div>
                                            <div class="playlist-list">
                                                {shown
                                                    .into_iter()
                                                    .enumerate()
                                                    .map(|(index, entry)| {
                                                        let entry_title = entry
                                                            .display_title()
                                                            .to_owned();
                                                        let entry_uploader = entry
                                                            .uploader_or_channel()
                                                            .unwrap_or("投稿者不明")
                                                            .to_owned();
                                                        let entry_duration = entry
                                                            .duration_seconds
                                                            .and_then(format_duration)
                                                            .unwrap_or_else(|| "-".to_owned());
                                                        view! {
                                                            <label class="playlist-row">
                                                                <input
                                                                    type="checkbox"
                                                                    class="playlist-check"
                                                                    aria-label=format!(
                                                                        "{}を保存する",
                                                                        entry_title,
                                                                    )
                                                                    prop:checked=move || {
                                                                        playlist_selected
                                                                            .get()
                                                                            .get(index)
                                                                            .copied()
                                                                            .unwrap_or(true)
                                                                    }
                                                                    on:change=move |ev| {
                                                                        let checked =
                                                                            event_target_checked(&ev);
                                                                        playlist_selected.update(
                                                                            |selected| {
                                                                                if let Some(slot) =
                                                                                    selected.get_mut(index)
                                                                                {
                                                                                    *slot = checked;
                                                                                }
                                                                            },
                                                                        );
                                                                    }
                                                                />
                                                                <span class="playlist-index">
                                                                    {index + 1}
                                                                </span>
                                                                <span class="playlist-text">
                                                                    <span class="playlist-title">
                                                                        {entry_title}
                                                                    </span>
                                                                    <span class="playlist-meta">
                                                                        {format!(
                                                                            "{entry_uploader} ・ {entry_duration}",
                                                                        )}
                                                                    </span>
                                                                </span>
                                                            </label>
                                                        }
                                                    })
                                                    .collect_view()}
                                            </div>
                                            {truncated.then(|| {
                                                view! {
                                                    <p class="hint">
                                                        {format!(
                                                            "先頭200件を表示しています（全{entry_count}件）。「全て選ぶ」「全て外す」は全件に効きます。",
                                                        )}
                                                    </p>
                                                }
                                            })}
                                        </section>
                                    }
                                })}

                                <div
                                    class="quality-list"
                                    role="radiogroup"
                                    aria-label="画質・音声の選択"
                                >
                                    {FORMAT_CHOICES
                                        .into_iter()
                                        .zip(sizes)
                                        .map(|(item, size)| {
                                            let size_text = size.map_or_else(
                                                || "不明".to_owned(),
                                                format_bytes,
                                            );
                                            view! {
                                                <button
                                                    type="button"
                                                    class="choice-row"
                                                    role="radio"
                                                    aria-checked=move || {
                                                        (choice.get() == item).to_string()
                                                    }
                                                    class:selected=move || choice.get() == item
                                                    on:click=move |_| choice.set(item)
                                                >
                                                    <span class="choice-text">
                                                        <span class="choice-label">
                                                            {item.label()}
                                                        </span>
                                                        <span class="choice-description">
                                                            {item.description()}
                                                        </span>
                                                    </span>
                                                    <span class="choice-size">{size_text}</span>
                                                    <span class="choice-check">
                                                        <Icon paths=ICON_CHECK />
                                                    </span>
                                                </button>
                                            }
                                        })
                                        .collect_view()}
                                </div>

                                <div class="sheet-toggles">
                                    <Toggle
                                        label="字幕を埋め込む"
                                        description="日本語と英語の字幕を動画へ入れる"
                                        value=embed_subtitles
                                    />
                                    <Toggle
                                        label="サムネイルを埋め込む"
                                        description="音声ファイルへ表紙画像を入れる"
                                        value=embed_thumbnail
                                    />
                                </div>

                                <details class="format-details">
                                    <summary>"形式の詳しい一覧"</summary>
                                    <ul>
                                        {formats
                                            .into_iter()
                                            .map(|format| {
                                                let label = human_format_label(&format);
                                                let size = format
                                                    .size_bytes().map_or_else(|| "-".to_owned(), format_bytes);
                                                let id = format
                                                    .format_id
                                                    .clone()
                                                    .unwrap_or_default();
                                                view! {
                                                    <li>
                                                        <span>{label}</span>
                                                        <span class="format-id">{id}</span>
                                                        <span class="format-size">{size}</span>
                                                    </li>
                                                }
                                            })
                                            .collect_view()}
                                    </ul>
                                </details>

                                <div class="sheet-footer">
                                    <button
                                        type="button"
                                        class="button primary wide sheet-download"
                                        disabled=move || {
                                            running.get()
                                                || (is_playlist
                                                    && !playlist_selected
                                                        .get()
                                                        .iter()
                                                        .any(|selected| *selected))
                                        }
                                        on:click=start_download
                                    >
                                        <Icon paths=ICON_DOWNLOAD />
                                        {move || {
                                            let base = if is_playlist {
                                                let selected = playlist_selected
                                                    .get()
                                                    .iter()
                                                    .filter(|selected| **selected)
                                                    .count();
                                                format!("{selected}件をダウンロード")
                                            } else {
                                                "ダウンロード".to_owned()
                                            };
                                            if tauri_mode {
                                                base
                                            } else {
                                                format!("{base}（モック）")
                                            }
                                        }}
                                    </button>
                                    {is_playlist.then(|| {
                                        view! {
                                            <p class="sheet-footer-hint">
                                                {move || {
                                                    if playlist_selected
                                                        .get()
                                                        .iter()
                                                        .any(|selected| *selected)
                                                    {
                                                        "選んだものだけを保存します。"
                                                    } else {
                                                        "保存するものを1件以上選んでください。"
                                                    }
                                                }}
                                            </p>
                                        }
                                    })}
                                </div>
                            </div>
                        </div>
                    }
                })
            }}
        </div>
    }
}

pub fn mount() {
    mount_to_body(App);
}
