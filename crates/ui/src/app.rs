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
    focus_selector, invoke, is_tauri, listen_progress, listen_update_progress,
    listen_ytdlp_update_progress, mock_flag, on_escape_key, on_resume, read_clipboard_text,
    set_theme_attribute, AppInfo, DownloadCandidate, HistoryPage, SettingsResponse, UpdateInfo,
    YtDlpUpdateState,
};
use gloo_timers::future::TimeoutFuture;
use leptos::prelude::*;
use leptos::task::spawn_local;
use seal_rust_core::{
    build_download_args, duplicate_playlist_positions, extract_first_url, format_duration,
    format_unix_seconds_utc, parse_media_info, preserve_playlist_selection, validate_url,
    DownloadHistoryEntry, DownloadKind, DownloadRequest, HistoryStatus, JobEventInput, JobRow,
    JobRowSeed, JobRowStatus, JobRows, MediaFormat, MediaInfo, Quality, StallPanel,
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
  "artist": "モックアーティスト",
  "extractor": "mock",
  "webpage_url": "https://example.com/playlist?list=mock-playlist",
  "entries": [
    {"id": "mock-song-1", "title": "曲 1 — サンプルタイトル", "artist": "モックアーティスト", "duration": 197, "url": "https://example.com/watch?v=mock-song-1"},
    {"id": "mock-song-2", "title": "曲 2 — リンクが無い項目", "duration": 214},
    {"id": "mock-song-3", "title": "曲 3 — とても長いタイトルのサンプルで、折り返しても一覧が崩れないことを確かめるための曲", "creator": "作り手", "duration": 231, "url": "https://example.com/watch?v=mock-song-3"},
    {"id": "mock-song-4", "title": "曲 4 — サンプルタイトル", "url": "https://example.com/watch?v=mock-song-4"},
    {"id": "mock-song-5", "title": "曲 5 — サンプルタイトル", "artist": "モックアーティスト", "duration": 265, "url": "https://example.com/watch?v=mock-song-5"},
    {"id": "mock-song-6", "title": "曲 6 — サンプルタイトル", "artist": "モックアーティスト", "duration": 282, "url": "https://example.com/watch?v=mock-song-6"},
    {"id": "mock-song-7", "title": "曲 7 — サンプルタイトル", "duration": 299, "url": "https://example.com/watch?v=mock-song-7"},
    {"id": "mock-song-8", "title": "曲 8 — サンプルタイトル", "artist": "モックアーティスト", "duration": 316, "url": "https://example.com/watch?v=mock-song-8"},
    {"id": "mock-song-9", "title": "曲 9 — サンプルタイトル", "artist": "モックアーティスト", "duration": 203, "url": "https://example.com/watch?v=mock-song-9"},
    {"id": "mock-song-10", "title": "曲 10 — サンプルタイトル", "artist": "モックアーティスト", "duration": 220, "url": "https://example.com/watch?v=mock-song-10"},
    {"id": "mock-song-11", "title": "曲 11 — サンプルタイトル", "duration": 237, "url": "https://example.com/watch?v=mock-song-11"},
    {"id": "mock-song-12", "title": "曲 12 — サンプルタイトル", "artist": "モックアーティスト", "duration": 254, "url": "https://example.com/watch?v=mock-song-12"},
    {"id": "mock-song-13", "title": "曲 13 — サンプルタイトル", "artist": "モックアーティスト", "duration": 271, "url": "https://example.com/watch?v=mock-song-13"},
    {"id": "mock-song-14", "title": "曲 14 — サンプルタイトル", "artist": "モックアーティスト", "duration": 288, "url": "https://example.com/watch?v=mock-song-14"},
    {"id": "mock-song-15", "title": "曲 15 — サンプルタイトル", "artist": "モックアーティスト", "duration": 305, "url": "https://example.com/watch?v=mock-song-15"},
    {"id": "mock-song-1", "title": "曲 1 — サンプルタイトル", "artist": "モックアーティスト", "duration": 197, "url": "https://example.com/watch?v=mock-song-1"}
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

fn stage_label(stage: &str) -> &'static str {
    match stage {
        "explore" => "ページを調べています",
        "info" => "情報を取得しています",
        "fallback" => "標準の方法へ切り替えています",
        "download" => "ダウンロードしています",
        "process" => "仕上げています",
        "queued" => "待機しています",
        _ => "進めています",
    }
}

fn row_stage_text(row: &JobRow) -> Option<String> {
    meta_join(&[
        row.stage
            .as_deref()
            .map(|stage| stage_label(stage).to_owned()),
        row.stage_deadline_seconds
            .map(|seconds| format!("この段階は最大{seconds}秒で、過ぎると自動で次へ進みます")),
        row.elapsed_seconds
            .map(|seconds| format!("経過{}", format_elapsed(seconds))),
        row.wait_reason.clone(),
    ])
}

fn ytdlp_source_label(source: &str) -> &'static str {
    match source {
        "bundled" => "同梱版",
        "updated" => "更新済み",
        "previous" => "前の版",
        _ => "由来不明",
    }
}

fn mock_ytdlp_state() -> YtDlpUpdateState {
    YtDlpUpdateState {
        current_version: Some("2025.11.12".to_owned()),
        source: "bundled".to_owned(),
        bundled_version: "2025.11.12".to_owned(),
        channel: "stable".to_owned(),
        latest_version: Some("2026.12.12".to_owned()),
        last_checked_at_unix_seconds: Some(1_798_122_600),
        update_available: true,
        previous_version: None,
        has_previous: false,
        supported: true,
        signature_verification: true,
        message: None,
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

/// 候補の大きさ表示。分からなければNoneにして、項目自体を出さない。
fn candidate_size_text(candidate: &DownloadCandidate) -> Option<String> {
    if let Some(estimate) = &candidate.size_estimate {
        if !estimate.trim().is_empty() {
            return Some(estimate.clone());
        }
    }
    candidate.size_bytes.map(format_bytes)
}

/// あるものだけを「・」でつなぐ。全部無ければNone。
fn meta_join(parts: &[Option<String>]) -> Option<String> {
    let parts: Vec<&str> = parts
        .iter()
        .filter_map(|part| part.as_deref())
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join(" ・ "))
}

/// 現在時刻（ミリ秒）。停滞判定と経過表示に使う。
fn now_ms() -> u64 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        js_sys::Date::now() as u64
    }
}

/// 秒数を「3分20秒」「45秒」の形にする。
fn format_elapsed(seconds: u64) -> String {
    if seconds >= 3600 {
        format!("{}時間{}分", seconds / 3600, (seconds % 3600) / 60)
    } else if seconds >= 60 {
        format!("{}分{}秒", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}秒")
    }
}

/// モックの初期ジョブ行。`?mock=jobs` で15件の複数表示、
/// `?mock=stall` で停滞パネルを確認できる。
#[allow(clippy::too_many_lines)]
fn mock_job_rows() -> JobRows {
    let now = now_ms();
    let mut rows = JobRows::new();
    if mock_flag("jobs") || mock_flag("stall") {
        let seeds: Vec<JobRowSeed> = (1..=15)
            .map(|index| JobRowSeed {
                title: format!("曲 {index} — サンプルタイトル"),
                uploader: (index % 4 != 0).then(|| "モックアーティスト".to_owned()),
                duration_seconds: Some(180.0 + f64::from(index) * 17.0),
            })
            .collect();
        let started = now.saturating_sub(125_000);
        rows.begin_batch(seeds, "aria2c", started);
        rows.assign_job_ids(&(1..=15).collect::<Vec<_>>(), started + 100);
        for job_id in 1..=3 {
            rows.apply_event(
                JobEventInput {
                    job_id,
                    status: "completed".to_owned(),
                    ..JobEventInput::default()
                },
                started + 60_000,
            );
        }
        let active_at = if mock_flag("stall") {
            now.saturating_sub(61_000)
        } else {
            now.saturating_sub(2_000)
        };
        rows.apply_event(
            JobEventInput {
                job_id: 4,
                status: "fetching_info".to_owned(),
                downloader: Some("suzumebin".to_owned()),
                activity: Some("情報を取得中（抽出中）".to_owned()),
                stage: Some("info".to_owned()),
                stage_deadline_seconds: Some(60),
                elapsed_seconds: Some(if mock_flag("stall") { 61 } else { 12 }),
                ..JobEventInput::default()
            },
            active_at,
        );
        rows.apply_event(
            JobEventInput {
                job_id: 5,
                status: "downloading".to_owned(),
                percent: Some(42.0),
                total: Some("約8MB".to_owned()),
                speed: Some("1.2MB/s".to_owned()),
                eta: Some("00:04".to_owned()),
                downloader: Some("suzumebin".to_owned()),
                connections: Some(4),
                activity: Some("ダウンロード中".to_owned()),
                stage: Some("download".to_owned()),
                elapsed_seconds: Some(18),
                ..JobEventInput::default()
            },
            now.saturating_sub(1_000),
        );
        for job_id in 6..=15 {
            rows.apply_event(
                JobEventInput {
                    job_id,
                    status: "queued".to_owned(),
                    activity: Some("待機中".to_owned()),
                    stage: Some("queued".to_owned()),
                    wait_reason: Some(
                        "同時に進める数（2件）の枠が空くまで待っています。終わり次第、自動で始まります"
                            .to_owned(),
                    ),
                    ..JobEventInput::default()
                },
                now.saturating_sub(1_000),
            );
        }
        rows.observe(now);
        rows
    } else {
        rows.set_rows(
            vec![JobRowSeed {
                title: "冬休みの工作記録 — テスト動画".to_owned(),
                uploader: Some("モックチャンネル".to_owned()),
                duration_seconds: Some(754.0),
            }],
            "standard",
            now.saturating_sub(12_000),
        );
        rows.assign_job_ids(&[1], now.saturating_sub(11_900));
        rows.apply_event(
            JobEventInput {
                job_id: 1,
                status: "downloading".to_owned(),
                percent: Some(42.0),
                total: Some("約60MB".to_owned()),
                speed: Some("8.4MB/s".to_owned()),
                eta: Some("00:09".to_owned()),
                activity: Some("ダウンロード中".to_owned()),
                stage: Some("download".to_owned()),
                elapsed_seconds: Some(12),
                ..JobEventInput::default()
            },
            now.saturating_sub(1_000),
        );
        rows
    }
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

fn row_status_label(row: &JobRow) -> String {
    if row.paused && row.status.is_running() {
        "一時停止中".to_owned()
    } else {
        row.status.label().to_owned()
    }
}

fn status_label(status: HistoryStatus) -> Option<&'static str> {
    match status {
        HistoryStatus::Completed => Some("完了"),
        HistoryStatus::Failed => Some("失敗"),
        HistoryStatus::Cancelled => Some("キャンセル済み"),
        HistoryStatus::Unknown => None,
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
    let embed_thumbnail = RwSignal::new(false);
    let embed_metadata = RwSignal::new(false);
    let playlist = RwSignal::new(false);
    let output_dir = RwSignal::new("downloads".to_owned());
    let theme = RwSignal::new("system".to_owned());
    let downloader = RwSignal::new("standard".to_owned());
    let aria2c_connections = RwSignal::new("4".to_owned());
    let direct_connections = RwSignal::new("4".to_owned());
    let direct_speed_limit_kib = RwSignal::new(String::new());
    // 同時実行数（1〜4、既定2）と、進みがないときに止めるまでの秒数。
    let max_concurrent = RwSignal::new("2".to_owned());
    let starting_download = RwSignal::new(false);
    let idle_timeout_seconds = RwSignal::new("180".to_owned());

    // ジョブ行モデル。開始ボタンを押した瞬間に選択項目から全行を作り、
    // イベントは該当行だけを更新する。全体表示は行の集計から計算する。
    let job_rows = RwSignal::new(if tauri_mode {
        JobRows::new()
    } else {
        mock_job_rows()
    });
    // 行ごとの再試行用オプション（開始オプションのJSON）。
    let retry_options = RwSignal::new(Vec::<Option<serde_json::Value>>::new());
    let cancel_requested = RwSignal::new(false);
    let confirm_cancel_all = RwSignal::new(false);
    let expanded_failures = RwSignal::new(Vec::<usize>::new());
    // 停滞判定と経過表示のための現在時刻。1秒ごとに進める。
    let tick_ms = RwSignal::new(now_ms());
    let mock_next_job_id = RwSignal::new(1000_u64);
    let mock_generation = RwSignal::new(0_u64);
    let history = RwSignal::new(if tauri_mode {
        Vec::new()
    } else {
        mock_history()
    });
    let notice = RwSignal::new(Option::<String>::None);
    let app_version = RwSignal::new(if tauri_mode {
        String::new()
    } else {
        "0.1.9（モック）".to_owned()
    });
    let yt_dlp_version = RwSignal::new(String::new());
    // 設定はJSONのまま保持し、保存時に知らない項目を落とさない。
    let saved_settings = RwSignal::new(Option::<serde_json::Value>::None);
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
        Some("0.1.10".to_owned())
    });
    let update_notes = RwSignal::new(Option::<String>::None);
    let update_banner = RwSignal::new(!tauri_mode && !mock_no_update);
    let update_checking = RwSignal::new(false);
    let update_downloading = RwSignal::new(false);
    let update_percent = RwSignal::new(0.0_f64);
    let update_ready = RwSignal::new(false);
    let update_message = RwSignal::new(Option::<String>::None);
    let update_path = RwSignal::new(Option::<String>::None);
    // yt-dlp更新。自動確認は12時間間隔で知らせるだけにし、
    // 自動インストールはしない。
    let ytdlp_state = RwSignal::new(if tauri_mode {
        None
    } else {
        Some(mock_ytdlp_state())
    });
    let ytdlp_channel = RwSignal::new("stable".to_owned());
    let ytdlp_busy = RwSignal::new(false);
    let ytdlp_progress = RwSignal::new(Option::<String>::None);
    let ytdlp_percent = RwSignal::new(Option::<f64>::None);
    let ytdlp_message = RwSignal::new(Option::<String>::None);

    // 停滞判定と生存確認表示のため、1秒ごとに時刻を進める。
    spawn_local(async move {
        loop {
            TimeoutFuture::new(1_000).await;
            let now = now_ms();
            tick_ms.set(now);
            job_rows.update(|rows| rows.observe(now));
        }
    });

    if tauri_mode {
        // 実エンジンからの進捗イベントを受け取る。
        listen_progress(move |event| {
            // 未知のジョブIDでも捨てない。開始応答より先に届いた
            // イベントは行モデルが一時保持し、ID登録後に再生する。
            let is_terminal = matches!(event.status.as_str(), "completed" | "failed" | "cancelled");
            let notice_text = event.notice.clone();
            let status = event.status.clone();
            let message = event.message.clone();
            job_rows.update(|rows| {
                rows.apply_event(
                    JobEventInput {
                        job_id: event.job_id,
                        status: event.status,
                        percent: event.percent,
                        total: event.total,
                        speed: event.speed,
                        eta: event.eta,
                        output_path: event.output_path,
                        message: event.message,
                        title: event.title,
                        downloader: event.downloader,
                        connections: event.connections,
                        paused: event.paused,
                        notice: event.notice,
                        index: event.index,
                        total_jobs: event.total_jobs,
                        activity: event.activity,
                        elapsed_seconds: event.elapsed_seconds,
                        stage: event.stage,
                        stage_deadline_seconds: event.stage_deadline_seconds,
                        wait_reason: event.wait_reason,
                    },
                    now_ms(),
                );
            });
            if let Some(text) = notice_text {
                if status == "downloading" || status == "queued" || status == "fetching_info" {
                    notice.set(Some(text));
                }
            }
            if is_terminal {
                let summary = job_rows.get_untracked().summary();
                if !summary.is_active() && summary.total > 0 {
                    confirm_cancel_all.set(false);
                    if summary.failed > 0 {
                        notice.set(Some(format!(
                            "{}件完了、{}件失敗しました。失敗したものは再試行できます。",
                            summary.completed, summary.failed
                        )));
                    } else if summary.cancelled > 0 && summary.completed == 0 {
                        notice.set(Some("キャンセル済みです。".to_owned()));
                    } else {
                        notice.set(Some("ダウンロードが完了しました。".to_owned()));
                    }
                } else if status == "failed" {
                    if let Some(message) = message {
                        notice.set(Some(message));
                    }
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
                    embed_metadata.set(flag("embed_metadata", false));
                    embed_thumbnail.set(flag("embed_thumbnail", false));
                    downloader.set(match text("downloader").as_deref() {
                        Some("aria2c") => "aria2c".to_owned(),
                        Some("suzumebin") => "suzumebin".to_owned(),
                        _ => "standard".to_owned(),
                    });
                    if let Some(value) = number("max_concurrent_downloads") {
                        max_concurrent.set(value.to_string());
                    }
                    if let Some(value) = number("download_idle_timeout_seconds") {
                        idle_timeout_seconds.set(value.to_string());
                    }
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
                    ytdlp_channel.set(match text("ytdlp_channel").as_deref() {
                        Some("nightly") => "nightly".to_owned(),
                        _ => "stable".to_owned(),
                    });
                    if !response.warnings.is_empty() {
                        notice.set(Some(response.warnings.join(" / ")));
                    }
                    saved_settings.set(Some(settings));
                    // yt-dlpの現在版を読み、自動確認が有効なら
                    // 12時間間隔の確認を頼む。知らせるだけで入れ替えない。
                    spawn_local(async move {
                        if let Ok(state) =
                            invoke::<YtDlpUpdateState>("ytdlp_state", serde_json::json!({})).await
                        {
                            ytdlp_channel.set(state.channel.clone());
                            if let Some(version) = &state.current_version {
                                yt_dlp_version.set(version.clone());
                            }
                            ytdlp_state.set(Some(state));
                        }
                        if update_check_enabled.get_untracked() {
                            if let Ok(state) = invoke::<YtDlpUpdateState>(
                                "check_ytdlp_update",
                                serde_json::json!({"force": false}),
                            )
                            .await
                            {
                                let available = state.update_available;
                                let latest = state.latest_version.clone();
                                ytdlp_channel.set(state.channel.clone());
                                ytdlp_state.set(Some(state));
                                if available {
                                    notice.set(Some(format!(
                                        "yt-dlpの新しい版{}があります。設定から更新できます。",
                                        latest.as_deref().unwrap_or("")
                                    )));
                                }
                            }
                        }
                    });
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
                yt_dlp_version.set(info.yt_dlp_version.unwrap_or_default());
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
    if tauri_mode {
        listen_ytdlp_update_progress(move |progress| {
            let label = match progress.status.as_str() {
                "checking" => "yt-dlpの最新版を確認しています",
                "verifying" => "署名とチェックサムを確かめています",
                "downloading" => "yt-dlpを取得しています",
                "installing" => "yt-dlpを入れ替えて動作を確かめています",
                "completed" => "yt-dlpの更新が終わりました",
                "failed" => "yt-dlpの更新に失敗しました",
                _ => "yt-dlpを更新しています",
            };
            ytdlp_progress.set(Some(match (&progress.message, &progress.version) {
                (Some(message), Some(version)) => format!("{message}（{version}）"),
                (Some(message), None) => message.clone(),
                (None, Some(version)) => format!("{label}（{version}）"),
                (None, None) => label.to_owned(),
            }));
            ytdlp_percent.set(progress.percent.map(|value| value.clamp(0.0, 100.0)));
            if matches!(progress.status.as_str(), "completed" | "failed") {
                ytdlp_busy.set(false);
                if progress.status == "failed" {
                    ytdlp_message.set(progress.message);
                }
                spawn_local(async move {
                    if let Ok(state) =
                        invoke::<YtDlpUpdateState>("ytdlp_state", serde_json::json!({})).await
                    {
                        if let Some(version) = &state.current_version {
                            yt_dlp_version.set(version.clone());
                        }
                        ytdlp_channel.set(state.channel.clone());
                        ytdlp_state.set(Some(state));
                    }
                });
            } else {
                ytdlp_busy.set(true);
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
                latest_version.set(Some("0.1.9".to_owned()));
                update_available.set(false);
                update_message.set(Some("今の版が最新です（モック）。".to_owned()));
            } else {
                latest_version.set(Some("0.1.10".to_owned()));
                update_available.set(true);
                update_banner.set(true);
                update_message.set(Some("新しい版 0.1.10 があります（モック）。".to_owned()));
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

    // yt-dlp更新の操作。実行中・待機中ダウンロードがある間は
    // 入れ替え系を止める（エンジン側でも同じ確認をする）。
    let apply_ytdlp_state = move |state: YtDlpUpdateState| {
        ytdlp_channel.set(state.channel.clone());
        if let Some(version) = &state.current_version {
            yt_dlp_version.set(version.clone());
        }
        if let Some(message) = &state.message {
            ytdlp_message.set(Some(message.clone()));
        }
        ytdlp_state.set(Some(state));
    };
    let check_ytdlp_action = move |_| {
        if ytdlp_busy.get() {
            return;
        }
        ytdlp_busy.set(true);
        ytdlp_percent.set(None);
        ytdlp_progress.set(Some("yt-dlpの最新版を確認しています…".to_owned()));
        ytdlp_message.set(None);
        if tauri_mode {
            spawn_local(async move {
                match invoke::<YtDlpUpdateState>(
                    "check_ytdlp_update",
                    serde_json::json!({"force": true}),
                )
                .await
                {
                    Ok(state) => {
                        let message = if state.update_available {
                            format!(
                                "yt-dlpの新しい版{}があります。",
                                state.latest_version.as_deref().unwrap_or("")
                            )
                        } else {
                            "yt-dlpは最新です。".to_owned()
                        };
                        apply_ytdlp_state(state);
                        ytdlp_message.set(Some(message));
                    }
                    Err(message) => ytdlp_message.set(Some(format!(
                        "yt-dlpの更新を確認できませんでした。（{message}）"
                    ))),
                }
                ytdlp_busy.set(false);
                ytdlp_progress.set(None);
            });
            return;
        }
        spawn_local(async move {
            TimeoutFuture::new(500).await;
            if let Some(mut state) = ytdlp_state.get_untracked() {
                state.latest_version = Some(
                    if state.channel == "nightly" {
                        "2026.12.22.232701"
                    } else {
                        "2026.12.12"
                    }
                    .to_owned(),
                );
                state.update_available =
                    state.current_version.as_deref() != state.latest_version.as_deref();
                state.last_checked_at_unix_seconds = Some(now_ms() / 1000);
                let message = if state.update_available {
                    format!(
                        "yt-dlpの新しい版{}があります（モック）。",
                        state.latest_version.as_deref().unwrap_or("")
                    )
                } else {
                    "yt-dlpは最新です（モック）。".to_owned()
                };
                apply_ytdlp_state(state);
                ytdlp_message.set(Some(message));
            }
            ytdlp_busy.set(false);
            ytdlp_progress.set(None);
        });
    };
    let set_ytdlp_channel_action = move |channel: &'static str| {
        if ytdlp_busy.get() || ytdlp_channel.get_untracked() == channel {
            return;
        }
        ytdlp_channel.set(channel.to_owned());
        ytdlp_message.set(None);
        if tauri_mode {
            spawn_local(async move {
                match invoke::<YtDlpUpdateState>(
                    "set_ytdlp_channel",
                    serde_json::json!({"channel": channel}),
                )
                .await
                {
                    Ok(state) => {
                        // 設定保存で古いチャンネルへ戻らないよう控えも合わせる。
                        saved_settings.update(|settings| {
                            if let Some(object) =
                                settings.as_mut().and_then(serde_json::Value::as_object_mut)
                            {
                                object
                                    .insert("ytdlp_channel".to_owned(), serde_json::json!(channel));
                            }
                        });
                        apply_ytdlp_state(state);
                        ytdlp_message.set(Some(
                            "チャンネルを変更しました。「更新を確認」で最新版を確かめてください。"
                                .to_owned(),
                        ));
                    }
                    Err(message) => {
                        ytdlp_message.set(Some(format!(
                            "チャンネルを変更できませんでした。（{message}）"
                        )));
                    }
                }
            });
            return;
        }
        if let Some(mut state) = ytdlp_state.get_untracked() {
            channel.clone_into(&mut state.channel);
            state.latest_version = None;
            state.update_available = false;
            apply_ytdlp_state(state);
        }
        ytdlp_message.set(Some(
            "チャンネルを変更しました（モック）。「更新を確認」で最新版を確かめてください。"
                .to_owned(),
        ));
    };
    let update_ytdlp_action = move |_| {
        if ytdlp_busy.get() || job_rows.get_untracked().summary().is_active() {
            return;
        }
        ytdlp_busy.set(true);
        ytdlp_percent.set(None);
        ytdlp_progress.set(Some("yt-dlpの更新を始めています…".to_owned()));
        ytdlp_message.set(None);
        if tauri_mode {
            spawn_local(async move {
                match invoke::<YtDlpUpdateState>("update_ytdlp", serde_json::json!({})).await {
                    Ok(state) => {
                        apply_ytdlp_state(state);
                        ytdlp_message.set(Some("yt-dlpを更新しました。".to_owned()));
                    }
                    Err(message) => ytdlp_message.set(Some(format!(
                        "yt-dlpを更新できませんでした。元の版のまま使えます。（{message}）"
                    ))),
                }
                ytdlp_busy.set(false);
                ytdlp_progress.set(None);
                ytdlp_percent.set(None);
            });
            return;
        }
        spawn_local(async move {
            for (percent, text) in [
                (10.0, "yt-dlpの最新版を確認しています（モック）"),
                (35.0, "署名とチェックサムを確かめています（モック）"),
                (70.0, "yt-dlpを取得しています（モック）"),
                (90.0, "yt-dlpを入れ替えて動作を確かめています（モック）"),
            ] {
                ytdlp_percent.set(Some(percent));
                ytdlp_progress.set(Some(text.to_owned()));
                TimeoutFuture::new(350).await;
            }
            if let Some(mut state) = ytdlp_state.get_untracked() {
                if let Some(latest) = state.latest_version.clone() {
                    state.previous_version.clone_from(&state.current_version);
                    state.has_previous = state.previous_version.is_some();
                    state.current_version = Some(latest);
                    "updated".clone_into(&mut state.source);
                    state.update_available = false;
                }
                apply_ytdlp_state(state);
            }
            ytdlp_message.set(Some("yt-dlpを更新しました（モック）。".to_owned()));
            ytdlp_busy.set(false);
            ytdlp_progress.set(None);
            ytdlp_percent.set(None);
        });
    };
    let rollback_ytdlp_action = move |_| {
        if ytdlp_busy.get() || job_rows.get_untracked().summary().is_active() {
            return;
        }
        ytdlp_busy.set(true);
        ytdlp_progress.set(Some("yt-dlpを前の版へ戻しています…".to_owned()));
        ytdlp_message.set(None);
        if tauri_mode {
            spawn_local(async move {
                match invoke::<YtDlpUpdateState>("rollback_ytdlp", serde_json::json!({})).await {
                    Ok(state) => apply_ytdlp_state(state),
                    Err(message) => {
                        ytdlp_message.set(Some(format!("前の版へ戻せませんでした。（{message}）")));
                    }
                }
                ytdlp_busy.set(false);
                ytdlp_progress.set(None);
            });
            return;
        }
        spawn_local(async move {
            TimeoutFuture::new(400).await;
            if let Some(mut state) = ytdlp_state.get_untracked() {
                std::mem::swap(&mut state.current_version, &mut state.previous_version);
                state.has_previous = state.previous_version.is_some();
                "previous".clone_into(&mut state.source);
                state.update_available = true;
                apply_ytdlp_state(state);
            }
            ytdlp_message.set(Some("yt-dlpを前の版へ戻しました（モック）。".to_owned()));
            ytdlp_busy.set(false);
            ytdlp_progress.set(None);
        });
    };
    let restore_bundled_ytdlp_action = move |_| {
        if ytdlp_busy.get() || job_rows.get_untracked().summary().is_active() {
            return;
        }
        ytdlp_busy.set(true);
        ytdlp_progress.set(Some("yt-dlpを同梱版へ戻しています…".to_owned()));
        ytdlp_message.set(None);
        if tauri_mode {
            spawn_local(async move {
                match invoke::<YtDlpUpdateState>("restore_bundled_ytdlp", serde_json::json!({}))
                    .await
                {
                    Ok(state) => apply_ytdlp_state(state),
                    Err(message) => {
                        ytdlp_message.set(Some(format!("同梱版へ戻せませんでした。（{message}）")));
                    }
                }
                ytdlp_busy.set(false);
                ytdlp_progress.set(None);
            });
            return;
        }
        spawn_local(async move {
            TimeoutFuture::new(400).await;
            if let Some(mut state) = ytdlp_state.get_untracked() {
                state.previous_version.clone_from(&state.current_version);
                state.has_previous = state.previous_version.is_some();
                state.current_version = Some(state.bundled_version.clone());
                "bundled".clone_into(&mut state.source);
                state.update_available =
                    state.latest_version.as_deref() != Some(state.bundled_version.as_str());
                apply_ytdlp_state(state);
            }
            ytdlp_message.set(Some("yt-dlpを同梱版へ戻しました（モック）。".to_owned()));
            ytdlp_busy.set(false);
            ytdlp_progress.set(None);
        });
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
                                            let previous_entries = info
                                                .get_untracked()
                                                .map(|previous| previous.entries)
                                                .unwrap_or_default();
                                            playlist_selected.set(preserve_playlist_selection(
                                                &previous_entries,
                                                &playlist_selected.get_untracked(),
                                                &media.entries,
                                            ));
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
                        let previous_entries = info
                            .get_untracked()
                            .map(|previous| previous.entries)
                            .unwrap_or_default();
                        playlist_selected.set(preserve_playlist_selection(
                            &previous_entries,
                            &playlist_selected.get_untracked(),
                            &media.entries,
                        ));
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

    // モック実行。行ごとに順番に進め、実エンジンと同じ行モデルを更新する。
    let mock_simulate = move |targets: Vec<usize>| {
        let generation = mock_generation.get_untracked() + 1;
        mock_generation.set(generation);
        let mock_fallback =
            downloader.get_untracked() == "suzumebin" && url.get_untracked().contains("fallback");
        spawn_local(async move {
            for (position, row_index) in targets.iter().enumerate() {
                let Some(job_id) = job_rows
                    .get_untracked()
                    .rows()
                    .get(*row_index)
                    .and_then(|row| row.job_id)
                else {
                    continue;
                };
                job_rows.update(|rows| {
                    rows.apply_event(
                        JobEventInput {
                            job_id,
                            status: "fetching_info".to_owned(),
                            activity: Some("情報を取得中（抽出中）".to_owned()),
                            stage: Some("info".to_owned()),
                            stage_deadline_seconds: Some(60),
                            elapsed_seconds: Some(0),
                            ..JobEventInput::default()
                        },
                        now_ms(),
                    );
                });
                TimeoutFuture::new(300).await;
                let mut cancelled = false;
                for step in 1..=10_u32 {
                    // 一時停止中は進めない。再開かキャンセルを待つ。
                    loop {
                        let paused = job_rows
                            .get_untracked()
                            .rows()
                            .get(*row_index)
                            .is_some_and(|row| row.paused);
                        if !paused || cancel_requested.get_untracked() {
                            break;
                        }
                        TimeoutFuture::new(200).await;
                    }
                    TimeoutFuture::new(220).await;
                    if mock_generation.get_untracked() != generation {
                        return;
                    }
                    if cancel_requested.get_untracked() {
                        cancelled = true;
                        break;
                    }
                    if mock_fallback && position == 0 && step == 3 {
                        let message = "この形式はすずめ便で扱えないため、標準の方法で保存しています（モック）。"
                            .to_owned();
                        job_rows.update(|rows| {
                            rows.apply_event(
                                JobEventInput {
                                    job_id,
                                    status: "downloading".to_owned(),
                                    downloader: Some("standard".to_owned()),
                                    notice: Some(message.clone()),
                                    activity: Some("標準の方法へ切り替えています".to_owned()),
                                    stage: Some("fallback".to_owned()),
                                    stage_deadline_seconds: Some(60),
                                    ..JobEventInput::default()
                                },
                                now_ms(),
                            );
                        });
                        notice.set(Some(message));
                    }
                    #[allow(clippy::cast_precision_loss)]
                    let percent = f64::from(step) * 10.0;
                    job_rows.update(|rows| {
                        rows.apply_event(
                            JobEventInput {
                                job_id,
                                status: "downloading".to_owned(),
                                percent: Some(percent),
                                total: Some("約60MB".to_owned()),
                                speed: Some("8.4MB/s".to_owned()),
                                eta: Some(format!("00:{:02}", 10 - step)),
                                connections: (downloader.get_untracked() == "suzumebin"
                                    || downloader.get_untracked() == "aria2c")
                                    .then_some(4),
                                activity: Some("ダウンロード中".to_owned()),
                                stage: Some("download".to_owned()),
                                elapsed_seconds: Some(u64::from(step)),
                                ..JobEventInput::default()
                            },
                            now_ms(),
                        );
                    });
                }
                if cancelled {
                    job_rows.update(|rows| {
                        for index in &targets {
                            if let Some(row) = rows.rows().get(*index) {
                                if !row.status.is_finished() {
                                    if let Some(id) = row.job_id {
                                        rows.apply_event(
                                            JobEventInput {
                                                job_id: id,
                                                status: "cancelled".to_owned(),
                                                message: Some("キャンセルしました".to_owned()),
                                                ..JobEventInput::default()
                                            },
                                            now_ms(),
                                        );
                                    }
                                }
                            }
                        }
                    });
                    notice.set(Some("キャンセル済みです（モック）。".to_owned()));
                    return;
                }
                job_rows.update(|rows| {
                    rows.apply_event(
                        JobEventInput {
                            job_id,
                            status: "processing".to_owned(),
                            activity: Some("仕上げ中".to_owned()),
                            stage: Some("process".to_owned()),
                            ..JobEventInput::default()
                        },
                        now_ms(),
                    );
                });
                TimeoutFuture::new(300).await;
                if mock_generation.get_untracked() != generation {
                    return;
                }
                let title = job_rows
                    .get_untracked()
                    .rows()
                    .get(*row_index)
                    .map_or_else(|| "テスト動画".to_owned(), |row| row.title.clone());
                let output =
                    PathBuf::from(output_dir.get_untracked()).join(format!("{title} [mock].mp4"));
                job_rows.update(|rows| {
                    rows.apply_event(
                        JobEventInput {
                            job_id,
                            status: "completed".to_owned(),
                            output_path: Some(output.to_string_lossy().into_owned()),
                            activity: Some("完了".to_owned()),
                            ..JobEventInput::default()
                        },
                        now_ms(),
                    );
                });
                let mut entry = DownloadHistoryEntry::new(
                    1_798_122_600,
                    url.get_untracked(),
                    DownloadKind::Video,
                    HistoryStatus::Completed,
                );
                entry.title = Some(title);
                entry.uploader = Some("モックチャンネル".to_owned());
                entry.output_path = Some(output);
                entry.file_size_bytes = Some(62_914_560);
                history.update(|entries| entries.insert(0, entry));
            }
            if !cancel_requested.get_untracked() {
                notice.set(Some(
                    "モックのダウンロードが完了し、履歴へ追加しました。".to_owned(),
                ));
            }
        });
    };

    // 準備済みの行（開始直後・再試行）を実際に始める。
    // 実エンジンでは行ごとのオプションで開始し、戻ったIDをその行へ
    // 割り当てる。応答より先に届いたイベントは行モデルが再生する。
    let start_targets = move |targets: Vec<usize>| {
        cancel_requested.set(false);
        confirm_cancel_all.set(false);
        if tauri_mode {
            let options_list = retry_options.get_untracked();
            spawn_local(async move {
                for row_index in targets {
                    let Some(Some(options)) = options_list.get(row_index) else {
                        job_rows.update(|rows| {
                            rows.fail_start_row(
                                row_index,
                                "再試行の情報が残っていません。もう一度リンクを取得してください",
                                now_ms(),
                            );
                        });
                        continue;
                    };
                    match invoke::<Vec<u64>>(
                        "start_download",
                        serde_json::json!({"options": options}),
                    )
                    .await
                    {
                        Ok(job_ids) => {
                            if let Some(job_id) = job_ids.first() {
                                job_rows.update(|rows| {
                                    rows.assign_job_id(row_index, *job_id, now_ms());
                                });
                            } else {
                                job_rows.update(|rows| {
                                    rows.fail_start_row(
                                        row_index,
                                        "開始応答にジョブが含まれていませんでした",
                                        now_ms(),
                                    );
                                });
                            }
                        }
                        Err(message) => {
                            notice.set(Some(message.clone()));
                            job_rows.update(|rows| {
                                rows.fail_start_row(row_index, &message, now_ms());
                            });
                        }
                    }
                }
            });
            return;
        }
        // モックではIDを割り当ててから疑似実行する。
        for row_index in &targets {
            let job_id = mock_next_job_id.get_untracked();
            mock_next_job_id.set(job_id + 1);
            job_rows.update(|rows| rows.assign_job_id(*row_index, job_id, now_ms()));
        }
        mock_simulate(targets);
    };

    // 失敗した曲だけを再試行する。完了済みは含めない。
    let retry_row = move |row_index: usize| {
        let downloader_name = downloader.get_untracked();
        let prepared = {
            let mut prepared = false;
            job_rows.update(|rows| {
                prepared = rows.prepare_retry(row_index, &downloader_name, now_ms());
            });
            prepared
        };
        if prepared {
            page.set(Page::Downloads);
            start_targets(vec![row_index]);
        }
    };

    let retry_failed = move |_| {
        let downloader_name = downloader.get_untracked();
        let mut targets = Vec::new();
        job_rows.update(|rows| {
            targets = rows.prepare_retry_failed(&downloader_name, now_ms());
        });
        if !targets.is_empty() {
            page.set(Page::Downloads);
            start_targets(targets);
        }
    };

    // 指定した行をキャンセルする。
    let cancel_rows = move |indices: Vec<usize>| {
        if indices.is_empty() {
            return;
        }
        job_rows.update(|rows| rows.mark_cancel_requested(&indices, now_ms()));
        confirm_cancel_all.set(false);
        if tauri_mode {
            let job_ids: Vec<u64> = {
                let rows = job_rows.get_untracked();
                indices
                    .iter()
                    .filter_map(|index| rows.rows().get(*index).and_then(|row| row.job_id))
                    .collect()
            };
            if job_ids.is_empty() {
                notice.set(Some(
                    "開始応答を待っているため、まだキャンセルできません。".to_owned(),
                ));
                return;
            }
            spawn_local(async move {
                for job_id in job_ids {
                    let _ =
                        invoke::<bool>("cancel_download", serde_json::json!({"job_id": job_id}))
                            .await;
                }
            });
            return;
        }
        cancel_requested.set(true);
        mock_generation.update(|generation| *generation += 1);
        job_rows.update(|rows| {
            for index in &indices {
                if let Some(row) = rows.rows().get(*index) {
                    if !row.status.is_finished() {
                        if let Some(job_id) = row.job_id {
                            rows.apply_event(
                                JobEventInput {
                                    job_id,
                                    status: "cancelled".to_owned(),
                                    message: Some("キャンセルしました".to_owned()),
                                    ..JobEventInput::default()
                                },
                                now_ms(),
                            );
                        }
                    }
                }
            }
        });
        notice.set(Some("キャンセル済みです（モック）。".to_owned()));
    };

    let cancel_all = move |_| {
        let indices = job_rows.get_untracked().unfinished_row_indices();
        cancel_rows(indices);
    };

    // 停滞した行をキャンセルして、終わってから再試行する。
    let cancel_and_retry = move |row_index: usize| {
        job_rows.update(|rows| rows.dismiss_stall_panel(now_ms()));
        cancel_rows(vec![row_index]);
        spawn_local(async move {
            for _ in 0..75 {
                TimeoutFuture::new(200).await;
                let finished = job_rows
                    .get_untracked()
                    .rows()
                    .get(row_index)
                    .is_some_and(|row| row.status.is_finished());
                if finished {
                    retry_row(row_index);
                    return;
                }
            }
            notice.set(Some(
                "キャンセルの応答がありません。少し待ってから再試行してください。".to_owned(),
            ));
        });
    };

    let dismiss_stall = move |_| {
        job_rows.update(|rows| rows.dismiss_stall_panel(now_ms()));
    };

    let start_download = move |_| {
        if starting_download.get() {
            return;
        }
        starting_download.set(true);
        sheet_open.set(false);
        let (kind, quality) = choice.get().kind_and_quality();
        let entry_count = info.get().map_or(0, |media| media.entries.len());
        let selected_indices: Vec<usize> = playlist_selected
            .get()
            .iter()
            .enumerate()
            .filter(|(_, selected)| **selected)
            .map(|(index, _)| index)
            .collect();
        let selected_items: Vec<usize> = selected_indices.iter().map(|index| index + 1).collect();
        let playlist_items = if entry_count > 0 && selected_items.len() < entry_count {
            Some(selected_items.clone())
        } else {
            None
        };
        let playlist_entries: Vec<serde_json::Value> = info
            .get()
            .map(|media| {
                media
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| selected_indices.contains(index))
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
        let candidate_id = selected_candidate.get();
        let chosen_candidate = candidates
            .get()
            .into_iter()
            .find(|candidate| Some(&candidate.id) == candidate_id.as_ref());
        let effective_downloader = if chosen_candidate.is_some() {
            "suzumebin".to_owned()
        } else {
            downloader.get()
        };

        // 開始ボタンを押した瞬間に、選択項目から全行を生成して出す。
        let seeds: Vec<JobRowSeed> = if entry_count > 0 {
            let media = info.get().expect("playlist info");
            selected_indices
                .iter()
                .filter_map(|index| media.entries.get(*index))
                .map(|entry| JobRowSeed {
                    title: entry.display_title().to_owned(),
                    uploader: entry.uploader_or_channel().map(str::to_owned),
                    duration_seconds: entry.duration_seconds,
                })
                .collect()
        } else if let Some(candidate) = &chosen_candidate {
            vec![JobRowSeed {
                title: candidate
                    .title
                    .clone()
                    .unwrap_or_else(|| "ファイル".to_owned()),
                uploader: None,
                duration_seconds: None,
            }]
        } else if let Some(media) = info.get() {
            vec![JobRowSeed {
                title: media.display_title().to_owned(),
                uploader: media.uploader_or_channel().map(str::to_owned),
                duration_seconds: media.duration_seconds,
            }]
        } else {
            vec![JobRowSeed {
                title: "ダウンロード".to_owned(),
                uploader: None,
                duration_seconds: None,
            }]
        };
        if seeds.is_empty() {
            starting_download.set(false);
            notice.set(Some("保存するものを1件以上選んでください。".to_owned()));
            return;
        }

        if tauri_mode {
            if let Err(error) = validate_url(&url.get()) {
                starting_download.set(false);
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
            let base_options = serde_json::json!({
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
            // 行ごとの再試行オプション。プレイリストは項目ごとに分ける。
            let options_list: Vec<Option<serde_json::Value>> = if entry_count > 0 {
                playlist_entries
                    .iter()
                    .map(|entry| {
                        let mut options = base_options.clone();
                        if let Some(object) = options.as_object_mut() {
                            object
                                .insert("playlist_entries".to_owned(), serde_json::json!([entry]));
                            object.insert(
                                "playlist_items".to_owned(),
                                serde_json::json!([entry
                                    .get("index")
                                    .cloned()
                                    .unwrap_or(serde_json::Value::Null)]),
                            );
                            object.insert("candidate_id".to_owned(), serde_json::Value::Null);
                        }
                        Some(options)
                    })
                    .collect()
            } else {
                vec![Some(base_options.clone())]
            };
            let row_count = seeds.len();
            retry_options.set(options_list);
            job_rows.update(|rows| rows.begin_batch(seeds, &effective_downloader, now_ms()));
            page.set(Page::Downloads);
            notice.set(Some("ダウンロードを開始しています…".to_owned()));
            // 全体を1回で開始し、戻り値の順序で行へ割り当てる。
            // 応答より先に届いたイベントは行モデルが一時保持する。
            spawn_local(async move {
                match invoke::<Vec<u64>>(
                    "start_download",
                    serde_json::json!({"options": base_options}),
                )
                .await
                {
                    Ok(job_ids) => {
                        job_rows.update(|rows| rows.assign_job_ids(&job_ids, now_ms()));
                        if job_ids.len() == row_count {
                            notice.set(None);
                        } else {
                            notice.set(Some(format!(
                                "{}件中{}件の開始応答を受け取りました。",
                                row_count,
                                job_ids.len()
                            )));
                        }
                    }
                    Err(message) => {
                        notice.set(Some(message.clone()));
                        job_rows.update(|rows| rows.fail_pending_start(&message, now_ms()));
                    }
                }
                starting_download.set(false);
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
            starting_download.set(false);
            url_error.set(Some(error.to_string()));
            page.set(Page::Home);
            return;
        }
        url_error.set(None);
        let row_count = seeds.len();
        retry_options.set(vec![None; row_count]);
        job_rows.update(|rows| rows.begin_batch(seeds, &effective_downloader, now_ms()));
        page.set(Page::Downloads);
        notice.set(Some(
            "モック実行中です。実際のダウンロードは行われていません。".to_owned(),
        ));
        start_targets((0..row_count).collect());
        starting_download.set(false);
    };

    // 一時停止／再開は、すずめ便で実際にダウンロードしている間だけ。
    // 情報取得中は押せない（抽出が無期限に止まるため）。
    let toggle_pause = move |_| {
        let (job_ids, want_pause) = {
            let rows = job_rows.get_untracked();
            let pausable: Vec<&JobRow> = rows.rows().iter().filter(|row| row.can_pause()).collect();
            if pausable.is_empty() {
                let resumable: Vec<&JobRow> =
                    rows.rows().iter().filter(|row| row.can_resume()).collect();
                if resumable.is_empty() {
                    return;
                }
                (
                    resumable
                        .iter()
                        .filter_map(|row| row.job_id)
                        .collect::<Vec<_>>(),
                    false,
                )
            } else {
                (
                    pausable
                        .iter()
                        .filter_map(|row| row.job_id)
                        .collect::<Vec<_>>(),
                    true,
                )
            }
        };
        if tauri_mode {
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
        job_rows.update(|rows| {
            for job_id in &job_ids {
                rows.apply_event(
                    JobEventInput {
                        job_id: *job_id,
                        status: "downloading".to_owned(),
                        paused: Some(want_pause),
                        stage: Some("download".to_owned()),
                        activity: Some(
                            if want_pause {
                                "一時停止中"
                            } else {
                                "ダウンロード中"
                            }
                            .to_owned(),
                        ),
                        ..JobEventInput::default()
                    },
                    now_ms(),
                );
            }
        });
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
            object.insert(
                "ytdlp_channel".to_owned(),
                serde_json::json!(ytdlp_channel.get()),
            );
            if let Ok(value) = max_concurrent.get().trim().parse::<u64>() {
                object.insert(
                    "max_concurrent_downloads".to_owned(),
                    serde_json::json!(value.clamp(1, 4)),
                );
            }
            if let Ok(value) = idle_timeout_seconds.get().trim().parse::<u64>() {
                object.insert(
                    "download_idle_timeout_seconds".to_owned(),
                    serde_json::json!(value),
                );
            }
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
                    DownloadKind::Video => "video",
                    DownloadKind::Audio => "audio",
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
                                {move || {
                                    let rows = job_rows.get();
                                    let summary = rows.summary();
                                    let now = tick_ms.get();
                                    if rows.is_empty() {
                                        return view! {
                                            <div class="empty-state">
                                                <p>
                                                    "まだダウンロードしていません。リンクを貼ると、ここに進み具合が出ます。"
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
                                            .into_any();
                                    }
                                    // 標準へ戻した知らせは、消える通知とは別に残す。
                                    let fallback = rows
                                        .rows()
                                        .iter()
                                        .find_map(|row| row.notice.clone());
                                    let stall = rows.stall_panel(now);
                                    let stall_view = stall.map(|panel| {
                                        let (title, body, retry_index) = match panel {
                                            StallPanel::RowUnchanged {
                                                row_index,
                                                seconds,
                                            } => {
                                                let row = rows.rows().get(row_index);
                                                let activity = row
                                                    .and_then(|row| row.activity.clone())
                                                    .unwrap_or_else(|| {
                                                        "取得先の応答を待っています".to_owned()
                                                    });
                                                let next = row
                                                    .and_then(|row| row.stage_deadline_seconds)
                                                    .map_or_else(
                                                        || {
                                                            "進みがない状態が続くと自動で止めて次へ進みます。"
                                                                .to_owned()
                                                        },
                                                        |deadline| {
                                                            format!(
                                                                "この段階は最大{deadline}秒で、過ぎると自動で次へ進みます。失敗した曲は理由を残して飛ばします。"
                                                            )
                                                        },
                                                    );
                                                (
                                                    "進みが止まっている可能性があります".to_owned(),
                                                    format!(
                                                        "{seconds}秒ほど変化がありません。{activity}。{next}"
                                                    ),
                                                    Some(row_index),
                                                )
                                            }
                                            StallPanel::QueuedWithoutRunning {
                                                seconds,
                                            } => (
                                                "待機中のまま進んでいません".to_owned(),
                                                format!(
                                                    "実行中のものが無いのに、待機中が{seconds}秒残っています。少し待っても始まらない場合は、キャンセルして再試行してください。"
                                                ),
                                                None,
                                            ),
                                            StallPanel::StartNoResponse { seconds } => (
                                                "開始の応答を待っています".to_owned(),
                                                format!(
                                                    "開始を頼んでから{seconds}秒、応答がありません。"
                                                ),
                                                None,
                                            ),
                                            StallPanel::CancelNoResponse { seconds } => (
                                                "キャンセルの応答を待っています".to_owned(),
                                                format!(
                                                    "キャンセルを頼んでから{seconds}秒、応答がありません。"
                                                ),
                                                None,
                                            ),
                                        };
                                        view! {
                                            <div class="stall-panel" role="alert">
                                                <strong>{title}</strong>
                                                <p>{body}</p>
                                                <div class="button-row stall-actions">
                                                    {retry_index.map(|row_index| {
                                                        view! {
                                                            <button
                                                                type="button"
                                                                class="button primary"
                                                                on:click=move |_| {
                                                                    cancel_and_retry(row_index);
                                                                }
                                                            >
                                                                "キャンセルして再試行"
                                                            </button>
                                                        }
                                                    })}
                                                    <button
                                                        type="button"
                                                        class="button secondary"
                                                        on:click=dismiss_stall
                                                    >
                                                        "このまま待つ"
                                                    </button>
                                                </div>
                                            </div>
                                        }
                                    });
                                    let fallback_view = fallback.map(|message| {
                                        view! {
                                            <div class="fallback-panel" role="status">
                                                <strong>"標準の方法で保存しています"</strong>
                                                <p>{message}</p>
                                            </div>
                                        }
                                    });
                                    let survival = meta_join(&[
                                        rows.elapsed_seconds(now)
                                            .map(|seconds| {
                                                format!(
                                                    "開始してから{}",
                                                    format_elapsed(seconds)
                                                )
                                            }),
                                        rows.since_last_event_seconds(now)
                                            .map(|seconds| {
                                                if seconds == 0 {
                                                    "最後の更新は今".to_owned()
                                                } else {
                                                    format!(
                                                        "最後の更新は{}前",
                                                        format_elapsed(seconds)
                                                    )
                                                }
                                            }),
                                    ]);
                                    let active_suzumebin = rows
                                        .rows()
                                        .iter()
                                        .any(|row| row.can_pause() || row.can_resume());
                                    let any_paused =
                                        rows.rows().iter().any(JobRow::can_resume)
                                            && !rows.rows().iter().any(JobRow::can_pause);
                                    let has_pending_start = rows.has_pending_start();
                                    let action_buttons = view! {
                                        <div class="button-row">
                                            {active_suzumebin.then(|| {
                                                view! {
                                                    <button
                                                        type="button"
                                                        class="button secondary"
                                                        aria-pressed=any_paused.to_string()
                                                        on:click=toggle_pause
                                                    >
                                                        {if any_paused {
                                                            "再開"
                                                        } else {
                                                            "一時停止"
                                                        }}
                                                    </button>
                                                }
                                            })}
                                            {(summary.failed > 0).then(|| {
                                                view! {
                                                    <button
                                                        type="button"
                                                        class="button secondary"
                                                        disabled=has_pending_start
                                                        on:click=retry_failed
                                                    >
                                                        {format!(
                                                            "失敗した{}件を再試行",
                                                            summary.failed
                                                        )}
                                                    </button>
                                                }
                                            })}
                                            {summary.is_active().then(|| {
                                                if confirm_cancel_all.get() {
                                                    view! {
                                                        <span class="cancel-confirm">
                                                            <span>
                                                                {format!(
                                                                    "残り{}件をすべてキャンセルしますか",
                                                                    summary.running
                                                                        + summary.queued
                                                                )}
                                                            </span>
                                                            <button
                                                                type="button"
                                                                class="button danger"
                                                                on:click=cancel_all
                                                            >
                                                                "すべてキャンセルする"
                                                            </button>
                                                            <button
                                                                type="button"
                                                                class="button secondary"
                                                                on:click=move |_| {
                                                                    confirm_cancel_all.set(false);
                                                                }
                                                            >
                                                                "やめる"
                                                            </button>
                                                        </span>
                                                    }
                                                        .into_any()
                                                } else {
                                                    view! {
                                                        <button
                                                            type="button"
                                                            class="button danger"
                                                            disabled=has_pending_start
                                                            on:click=move |_| {
                                                                confirm_cancel_all.set(true);
                                                            }
                                                        >
                                                            <Icon paths=ICON_X />
                                                            {if summary.total > 1 {
                                                                "すべてキャンセル"
                                                            } else {
                                                                "キャンセル"
                                                            }}
                                                        </button>
                                                    }
                                                        .into_any()
                                                }
                                            })}
                                            {(!summary.is_active()
                                                && !url.get_untracked().trim().is_empty())
                                            .then(|| {
                                                view! {
                                                    <button
                                                        type="button"
                                                        class="button secondary"
                                                        on:click=start_download
                                                    >
                                                        {if tauri_mode {
                                                            "もう一度ダウンロード"
                                                        } else {
                                                            "もう一度モック実行"
                                                        }}
                                                    </button>
                                                }
                                            })}
                                        </div>
                                    };

                                    if summary.total == 1 {
                                        let row = rows.rows()[0].clone();
                                        let big = if row.paused && row.status.is_running() {
                                            "一時停止中".to_owned()
                                        } else {
                                            match row.status {
                                                JobRowStatus::Downloading => row
                                                    .percent
                                                    .map_or_else(
                                                        || "ダウンロード中".to_owned(),
                                                        |percent| format!("{percent:.0}%"),
                                                    ),
                                                JobRowStatus::Completed => {
                                                    "100%".to_owned()
                                                }
                                                JobRowStatus::Processing => {
                                                    "仕上げ中".to_owned()
                                                }
                                                JobRowStatus::Queued => "待機中".to_owned(),
                                                JobRowStatus::Preparing => {
                                                    "準備中".to_owned()
                                                }
                                                JobRowStatus::FetchingInfo => {
                                                    "情報取得中".to_owned()
                                                }
                                                JobRowStatus::Failed => "失敗".to_owned(),
                                                JobRowStatus::Cancelled => {
                                                    "キャンセル済み".to_owned()
                                                }
                                            }
                                        };
                                        let percent_value = match row.status {
                                            JobRowStatus::Completed
                                            | JobRowStatus::Processing => 100.0,
                                            JobRowStatus::Downloading => {
                                                row.percent.unwrap_or(0.0)
                                            }
                                            _ => 0.0,
                                        };
                                        let stats: Vec<(&str, String)> = {
                                            let mut stats = vec![
                                                ("状態", row_status_label(&row)),
                                                (
                                                    "方法",
                                                    downloader_label(&row.downloader)
                                                        .to_owned(),
                                                ),
                                            ];
                                            if let Some(value) = row.connections {
                                                stats.push((
                                                    "接続数",
                                                    format!("{value}接続"),
                                                ));
                                            }
                                            // 値が来るまで項目自体を出さない。
                                            if let Some(value) = &row.speed {
                                                stats.push(("速度", value.clone()));
                                            }
                                            if let Some(value) = &row.eta {
                                                stats.push(("残り時間", value.clone()));
                                            }
                                            if let Some(value) = &row.total {
                                                stats.push(("大きさ", value.clone()));
                                            }
                                            if let Some(value) = &row.activity {
                                                stats.push(("作業内容", value.clone()));
                                            }
                                            if let Some(value) = row_stage_text(&row) {
                                                stats.push(("段階", value));
                                            }
                                            stats
                                        };
                                        let failure = (row.status == JobRowStatus::Failed)
                                            .then(|| {
                                                let summary_text = row
                                                    .failure_summary()
                                                    .unwrap_or_else(|| "失敗".to_owned());
                                                let detail = row.message.clone();
                                                let expanded =
                                                    expanded_failures.get().contains(&0);
                                                view! {
                                                    <div class="failure-panel" role="alert">
                                                        <strong>
                                                            {format!("失敗: {summary_text}")}
                                                        </strong>
                                                        {detail.map(|detail| {
                                                            view! {
                                                                <div>
                                                                    <button
                                                                        type="button"
                                                                        class="text-button"
                                                                        aria-expanded=expanded
                                                                            .to_string()
                                                                        on:click=move |_| {
                                                                            expanded_failures
                                                                                .update(|list| {
                                                                                    if list
                                                                                        .contains(&0)
                                                                                    {
                                                                                        list.retain(
                                                                                            |index| {
                                                                                                *index
                                                                                                    != 0
                                                                                            },
                                                                                        );
                                                                                    } else {
                                                                                        list.push(0);
                                                                                    }
                                                                                });
                                                                        }
                                                                    >
                                                                        {if expanded {
                                                                            "詳しい理由を閉じる"
                                                                        } else {
                                                                            "詳しい理由"
                                                                        }}
                                                                    </button>
                                                                    {expanded.then(|| {
                                                                        view! {
                                                                            <p class="failure-detail">
                                                                                {detail}
                                                                            </p>
                                                                        }
                                                                    })}
                                                                </div>
                                                            }
                                                        })}
                                                        <button
                                                            type="button"
                                                            class="button primary"
                                                            disabled=has_pending_start
                                                            on:click=move |_| retry_row(0)
                                                        >
                                                            "再試行"
                                                        </button>
                                                    </div>
                                                }
                                            });
                                        view! {
                                            <div>
                                                <p class="job-title">{row.title.clone()}</p>
                                                {fallback_view}
                                                {stall_view}
                                                <p class="big-percent">{big}</p>
                                                <div
                                                    class="progress-track"
                                                    role="progressbar"
                                                    aria-label="ダウンロードの進み具合"
                                                    aria-valuemin="0"
                                                    aria-valuemax="100"
                                                    aria-valuenow=format!("{percent_value:.0}")
                                                >
                                                    <div
                                                        class="progress-bar"
                                                        style=format!(
                                                            "width: {percent_value:.0}%"
                                                        )
                                                    ></div>
                                                </div>
                                                {survival.map(|text| {
                                                    view! {
                                                        <p class="survival-line">{text}</p>
                                                    }
                                                })}
                                                {row.stall_note(now).map(|note| {
                                                    view! {
                                                        <p class="stall-note">{note}</p>
                                                    }
                                                })}
                                                <dl class="stat-list">
                                                    {stats
                                                        .into_iter()
                                                        .map(|(label, value)| {
                                                            view! {
                                                                <div>
                                                                    <dt>{label}</dt>
                                                                    <dd>{value}</dd>
                                                                </div>
                                                            }
                                                        })
                                                        .collect_view()}
                                                </dl>
                                                {failure}
                                                {action_buttons}
                                                <p class="hint">
                                                    {if tauri_mode {
                                                        "一時停止は、すずめ便で実際にダウンロードしている間だけできます。情報取得中は、期限を過ぎると自動で次へ進みます。"
                                                    } else {
                                                        "モック表示です。進捗はタイマーで進む疑似表示です。"
                                                    }}
                                                </p>
                                            </div>
                                        }
                                            .into_any()
                                    } else {
                                        let overall = rows.overall_percent();
                                        let active_rows: Vec<JobRow> = rows
                                            .rows()
                                            .iter()
                                            .filter(|row| row.status.is_running())
                                            .cloned()
                                            .collect();
                                        let all_rows = rows.rows().to_vec();
                                        view! {
                                            <div>
                                                <p class="job-summary">
                                                    <span>
                                                        {format!(
                                                            "{}件中{}件完了・{}件実行中・{}件待機中",
                                                            summary.total,
                                                            summary.completed,
                                                            summary.running,
                                                            summary.queued
                                                        )}
                                                    </span>
                                                    {(summary.failed > 0).then(|| {
                                                        view! {
                                                            <span class="summary-failed">
                                                                {format!(
                                                                    "・{}件失敗",
                                                                    summary.failed
                                                                )}
                                                            </span>
                                                        }
                                                    })}
                                                    {(summary.cancelled > 0).then(|| {
                                                        view! {
                                                            <span>
                                                                {format!(
                                                                    "・{}件キャンセル済み",
                                                                    summary.cancelled
                                                                )}
                                                            </span>
                                                        }
                                                    })}
                                                </p>
                                                {fallback_view}
                                                {stall_view}
                                                <p class="big-percent">
                                                    {format!(
                                                        "{} / {}件完了",
                                                        summary.completed,
                                                        summary.total
                                                    )}
                                                </p>
                                                <div
                                                    class="progress-track"
                                                    role="progressbar"
                                                    aria-label="全体の進み具合"
                                                    aria-valuemin="0"
                                                    aria-valuemax="100"
                                                    aria-valuenow=format!("{overall:.0}")
                                                >
                                                    <div
                                                        class="progress-bar"
                                                        style=format!("width: {overall:.0}%")
                                                    ></div>
                                                </div>
                                                {survival.map(|text| {
                                                    view! {
                                                        <p class="survival-line">{text}</p>
                                                    }
                                                })}
                                                {(!active_rows.is_empty()).then(|| {
                                                    view! {
                                                        <section
                                                            class="active-section"
                                                            aria-label="いま保存しているもの"
                                                        >
                                                            <h2 class="section-label">
                                                                "いま保存しているもの"
                                                            </h2>
                                                            <ul class="job-list">
                                                                {active_rows
                                                                    .into_iter()
                                                                    .map(|row| {
                                                                        let row_index = row.index;
                                                                        let meta = meta_join(&[
                                                                            row.percent.map(
                                                                                |percent| {
                                                                                    format!(
                                                                                        "{percent:.0}%"
                                                                                    )
                                                                                },
                                                                            ),
                                                                            row.speed.clone(),
                                                                            row.eta
                                                                                .as_ref()
                                                                                .map(|eta| {
                                                                                    format!(
                                                                                        "残り{eta}"
                                                                                    )
                                                                                }),
                                                                            row.total.clone(),
                                                                            Some(
                                                                                match row
                                                                                    .connections
                                                                                {
                                                                                    Some(
                                                                                        value,
                                                                                    ) => format!(
                                                                                        "{}・{}接続",
                                                                                        downloader_label(
                                                                                            &row.downloader,
                                                                                        ),
                                                                                        value
                                                                                    ),
                                                                                    None => {
                                                                                        downloader_label(
                                                                                            &row.downloader,
                                                                                        )
                                                                                        .to_owned()
                                                                                    }
                                                                                },
                                                                            ),
                                                                        ]);
                                                                        let percent_value =
                                                                            row.percent
                                                                                .unwrap_or(0.0);
                                                                        view! {
                                                                            <li class="job-row active">
                                                                                <div class="job-row-main">
                                                                                    <span class="job-index">
                                                                                        {row_index + 1}
                                                                                    </span>
                                                                                    <span class="job-text">
                                                                                        <span class="job-row-title">
                                                                                            {row.title.clone()}
                                                                                        </span>
                                                                                        {meta.map(|meta| {
                                                                                            view! {
                                                                                                <span class="job-meta">
                                                                                                    {meta}
                                                                                                </span>
                                                                                            }
                                                                                        })}
                                                                                        {row.activity.clone().map(
                                                                                            |activity| {
                                                                                                view! {
                                                                                                    <span class="job-activity">
                                                                                                        {activity}
                                                                                                    </span>
                                                                                                }
                                                                                            },
                                                                                        )}
                                                                                        {row_stage_text(&row).map(|text| {
                                                                                            view! {
                                                                                                <span class="job-stage">
                                                                                                    {text}
                                                                                                </span>
                                                                                            }
                                                                                        })}
                                                                                        {row.stall_note(now).map(
                                                                                            |note| {
                                                                                                view! {
                                                                                                    <span class="stall-note">
                                                                                                        {note}
                                                                                                    </span>
                                                                                                }
                                                                                            },
                                                                                        )}
                                                                                    </span>
                                                                                    <span class="job-status">
                                                                                        {row_status_label(&row)}
                                                                                    </span>
                                                                                </div>
                                                                                <div
                                                                                    class="progress-track job-progress"
                                                                                    role="progressbar"
                                                                                    aria-label="この曲の進み具合"
                                                                                    aria-valuemin="0"
                                                                                    aria-valuemax="100"
                                                                                    aria-valuenow=format!(
                                                                                        "{percent_value:.0}"
                                                                                    )
                                                                                >
                                                                                    <div
                                                                                        class="progress-bar"
                                                                                        style=format!(
                                                                                            "width: {percent_value:.0}%"
                                                                                        )
                                                                                    ></div>
                                                                                </div>
                                                                                <button
                                                                                    type="button"
                                                                                    class="text-button job-cancel"
                                                                                    on:click=move |_| {
                                                                                        cancel_rows(
                                                                                            vec![row_index],
                                                                                        );
                                                                                    }
                                                                                >
                                                                                    "この曲をキャンセル"
                                                                                </button>
                                                                            </li>
                                                                        }
                                                                    })
                                                                    .collect_view()}
                                                            </ul>
                                                        </section>
                                                    }
                                                })}
                                                <section
                                                    class="all-jobs-section"
                                                    aria-label="曲ごとの状態"
                                                >
                                                    <h2 class="section-label">"曲ごとの状態"</h2>
                                                    <ul class="job-list">
                                                        {all_rows
                                                            .into_iter()
                                                            .map(|row| {
                                                                let row_index = row.index;
                                                                let meta = meta_join(&[
                                                                    row.uploader.clone(),
                                                                    row.duration_seconds
                                                                        .and_then(format_duration),
                                                                ]);
                                                                let failed =
                                                                    row.status
                                                                        == JobRowStatus::Failed;
                                                                let failure_summary =
                                                                    row.failure_summary();
                                                                let detail = row.message.clone();
                                                                let expanded =
                                                                    expanded_failures
                                                                        .get()
                                                                        .contains(&row_index);
                                                                view! {
                                                                    <li
                                                                        class="job-row"
                                                                        class:failed=failed
                                                                    >
                                                                        <div class="job-row-main">
                                                                            <span class="job-index">
                                                                                {row_index + 1}
                                                                            </span>
                                                                            <span class="job-text">
                                                                                <span class="job-row-title">
                                                                                    {row.title.clone()}
                                                                                </span>
                                                                                {meta.map(|meta| {
                                                                                    view! {
                                                                                        <span class="job-meta">
                                                                                            {meta}
                                                                                        </span>
                                                                                    }
                                                                                })}
                                                                                {(row.status.is_running()
                                                                                    || row.status
                                                                                        == JobRowStatus::Queued)
                                                                                    .then(|| {
                                                                                        row_stage_text(&row).map(
                                                                                            |text| {
                                                                                                view! {
                                                                                                    <span class="job-stage">
                                                                                                        {text}
                                                                                                    </span>
                                                                                                }
                                                                                            },
                                                                                        )
                                                                                    })}
                                                                                {failed.then(|| {
                                                                                    view! {
                                                                                        <span class="job-failure">
                                                                                            {format!(
                                                                                                "失敗: {}",
                                                                                                failure_summary
                                                                                                    .clone()
                                                                                                    .unwrap_or_else(
                                                                                                        || {
                                                                                                            "失敗"
                                                                                                                .to_owned()
                                                                                                        },
                                                                                                    )
                                                                                            )}
                                                                                        </span>
                                                                                    }
                                                                                })}
                                                                            </span>
                                                                            <span
                                                                                class="job-status"
                                                                                class:failed=failed
                                                                            >
                                                                                {row_status_label(&row)}
                                                                            </span>
                                                                        </div>
                                                                        {failed.then(|| {
                                                                            view! {
                                                                                <div class="job-failure-actions">
                                                                                    {detail.clone().map(
                                                                                        |detail| {
                                                                                            view! {
                                                                                                <span>
                                                                                                    <button
                                                                                                        type="button"
                                                                                                        class="text-button"
                                                                                                        aria-expanded=expanded
                                                                                                            .to_string()
                                                                                                        on:click=move |_| {
                                                                                                            expanded_failures
                                                                                                                .update(
                                                                                                                    |list| {
                                                                                                                        if list.contains(
                                                                                                                            &row_index,
                                                                                                                        ) {
                                                                                                                            list.retain(
                                                                                                                                |index| {
                                                                                                                                    *index
                                                                                                                                        != row_index
                                                                                                                                },
                                                                                                                            );
                                                                                                                        } else {
                                                                                                                            list.push(
                                                                                                                                row_index,
                                                                                                                            );
                                                                                                                        }
                                                                                                                    },
                                                                                                                );
                                                                                                        }
                                                                                                    >
                                                                                                        {if expanded {
                                                                                                            "詳しい理由を閉じる"
                                                                                                        } else {
                                                                                                            "詳しい理由"
                                                                                                        }}
                                                                                                    </button>
                                                                                                    {expanded.then(
                                                                                                        || {
                                                                                                            view! {
                                                                                                                <p class="failure-detail">
                                                                                                                    {detail}
                                                                                                                </p>
                                                                                                            }
                                                                                                        },
                                                                                                    )}
                                                                                                </span>
                                                                                            }
                                                                                        },
                                                                                    )}
                                                                                    <button
                                                                                        type="button"
                                                                                        class="button secondary job-retry"
                                                                                        disabled=has_pending_start
                                                                                        on:click=move |_| {
                                                                                            retry_row(row_index);
                                                                                        }
                                                                                    >
                                                                                        "この曲を再試行"
                                                                                    </button>
                                                                                </div>
                                                                            }
                                                                        })}
                                                                    </li>
                                                                }
                                                            })
                                                            .collect_view()}
                                                    </ul>
                                                </section>
                                                {action_buttons}
                                                <p class="hint">
                                                    {if tauri_mode {
                                                        "曲ごとに状態を出しています。失敗した曲だけを再試行できます。"
                                                    } else {
                                                        "モック表示です。進捗はタイマーで進む疑似表示です。"
                                                    }}
                                                </p>
                                            </div>
                                        }
                                            .into_any()
                                    }
                                }}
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
                                                    .filter(|title| !title.trim().is_empty())
                                                    .or_else(|| {
                                                        entry
                                                            .output_path
                                                            .as_deref()
                                                            .and_then(|path| path.file_name())
                                                            .map(|name| {
                                                                name.to_string_lossy().into_owned()
                                                            })
                                                    })
                                                    .unwrap_or_else(|| {
                                                        "ダウンロード".to_owned()
                                                    });
                                                let date = format_history_date(
                                                    entry.recorded_at_unix_seconds,
                                                );
                                                let size = entry
                                                    .file_size_bytes
                                                    .map(format_bytes);
                                                let kind = match entry.kind {
                                                    DownloadKind::Video => "動画",
                                                    DownloadKind::Audio => "音声",
                                                };
                                                let status = status_label(entry.status);
                                                let failed = matches!(
                                                    entry.status,
                                                    HistoryStatus::Failed
                                                        | HistoryStatus::Cancelled
                                                );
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
                                                                {size.map(|size| view! {
                                                                    <span>{size}</span>
                                                                })}
                                                            </small>
                                                        </span>
                                                        {status.map(|status| view! {
                                                            <span
                                                                class="status-text"
                                                                class:failed=failed
                                                            >
                                                                {status}
                                                            </span>
                                                        })}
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
                                    <div class="setting-row">
                                        <label class="setting-label" for="max-concurrent">
                                            "同時に進める数"
                                            <small>"1〜4。既定は2"</small>
                                        </label>
                                        <input
                                            id="max-concurrent"
                                            class="number-input"
                                            type="number"
                                            min="1"
                                            max="4"
                                            inputmode="numeric"
                                            prop:value=move || max_concurrent.get()
                                            on:input=move |ev| {
                                                max_concurrent.set(event_target_value(&ev));
                                            }
                                        />
                                    </div>
                                    <div class="setting-row">
                                        <label class="setting-label" for="idle-timeout">
                                            "進みがないときに止めるまで"
                                            <small>"秒。0で無制限、既定は180"</small>
                                        </label>
                                        <input
                                            id="idle-timeout"
                                            class="number-input"
                                            type="number"
                                            min="0"
                                            max="86400"
                                            inputmode="numeric"
                                            prop:value=move || idle_timeout_seconds.get()
                                            on:input=move |ev| {
                                                idle_timeout_seconds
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
                                                String::new()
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

                                <h2 class="section-label">"yt-dlpの更新"</h2>
                                {move || {
                                    let state = ytdlp_state.get();
                                    let downloads_active =
                                        job_rows.get().summary().is_active();
                                    let busy = ytdlp_busy.get();
                                    let current = state.as_ref().map_or_else(
                                        || "確認中".to_owned(),
                                        |state| {
                                            format!(
                                                "{}（{}）",
                                                state
                                                    .current_version
                                                    .clone()
                                                    .unwrap_or_else(|| "不明".to_owned()),
                                                ytdlp_source_label(&state.source)
                                            )
                                        },
                                    );
                                    let bundled = state
                                        .as_ref()
                                        .map_or_else(
                                            || "2025.11.12".to_owned(),
                                            |state| state.bundled_version.clone(),
                                        );
                                    let latest = state
                                        .as_ref()
                                        .and_then(|state| state.latest_version.clone())
                                        .unwrap_or_else(|| "未確認".to_owned());
                                    let last_checked = state
                                        .as_ref()
                                        .and_then(|state| {
                                            state.last_checked_at_unix_seconds
                                        })
                                        .map_or_else(
                                            || "未確認".to_owned(),
                                            format_history_date,
                                        );
                                    let previous = state.as_ref().and_then(|state| {
                                        state
                                            .has_previous
                                            .then(|| state.previous_version.clone())
                                            .flatten()
                                    });
                                    let supported = state
                                        .as_ref()
                                        .is_some_and(|state| state.supported);
                                    let signature = state
                                        .as_ref()
                                        .is_none_or(|state| state.signature_verification);
                                    let update_available = state
                                        .as_ref()
                                        .is_some_and(|state| state.update_available);
                                    view! {
                                        <div>
                                            <div class="setting-rows">
                                                <div class="setting-row">
                                                    <span class="setting-label">
                                                        "現在の版"
                                                    </span>
                                                    <span>{current}</span>
                                                </div>
                                                <div class="setting-row">
                                                    <span class="setting-label">
                                                        "同梱版"
                                                    </span>
                                                    <span>{bundled}</span>
                                                </div>
                                                <div class="setting-row">
                                                    <span class="setting-label">
                                                        "最新版"
                                                    </span>
                                                    <span>{latest}</span>
                                                </div>
                                                <div class="setting-row">
                                                    <span class="setting-label">
                                                        "最終確認"
                                                    </span>
                                                    <span>{last_checked}</span>
                                                </div>
                                                {previous.clone().map(|version| {
                                                    view! {
                                                        <div class="setting-row">
                                                            <span class="setting-label">
                                                                "前の版"
                                                            </span>
                                                            <span>{version}</span>
                                                        </div>
                                                    }
                                                })}
                                            </div>
                                            <div
                                                class="setting-rows choice-group"
                                                role="radiogroup"
                                                aria-label="yt-dlpのチャンネル"
                                            >
                                                <button
                                                    type="button"
                                                    class="choice-row"
                                                    role="radio"
                                                    aria-checked=move || {
                                                        (ytdlp_channel.get() == "stable")
                                                            .to_string()
                                                    }
                                                    class:selected=move || {
                                                        ytdlp_channel.get() == "stable"
                                                    }
                                                    disabled=busy
                                                    on:click=move |_| {
                                                        set_ytdlp_channel_action("stable");
                                                    }
                                                >
                                                    <span class="choice-text">
                                                        <span class="choice-label">
                                                            "安定版"
                                                        </span>
                                                        <span class="choice-description">
                                                            "ふだんはこちら"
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
                                                        (ytdlp_channel.get() == "nightly")
                                                            .to_string()
                                                    }
                                                    class:selected=move || {
                                                        ytdlp_channel.get() == "nightly"
                                                    }
                                                    disabled=busy
                                                    on:click=move |_| {
                                                        set_ytdlp_channel_action("nightly");
                                                    }
                                                >
                                                    <span class="choice-text">
                                                        <span class="choice-label">
                                                            "夜間版"
                                                        </span>
                                                        <span class="choice-description">
                                                            "新しい修正を早く受け取る代わりに、不安定なことがある"
                                                        </span>
                                                    </span>
                                                    <span class="choice-check">
                                                        <Icon paths=ICON_CHECK />
                                                    </span>
                                                </button>
                                            </div>
                                            {ytdlp_progress.get().map(|text| {
                                                view! {
                                                    <div class="ytdlp-progress" role="status">
                                                        <p class="hint update-message">
                                                            {text}
                                                        </p>
                                                        {ytdlp_percent.get().map(|percent| {
                                                            view! {
                                                                <div
                                                                    class="progress-track update-progress"
                                                                    role="progressbar"
                                                                    aria-label="yt-dlp更新の進み具合"
                                                                    aria-valuemin="0"
                                                                    aria-valuemax="100"
                                                                    aria-valuenow=format!(
                                                                        "{percent:.0}"
                                                                    )
                                                                >
                                                                    <div
                                                                        class="progress-bar"
                                                                        style=format!(
                                                                            "width: {percent:.0}%"
                                                                        )
                                                                    ></div>
                                                                </div>
                                                            }
                                                        })}
                                                    </div>
                                                }
                                            })}
                                            <div class="update-settings-actions">
                                                <button
                                                    type="button"
                                                    class="button secondary"
                                                    disabled=busy
                                                    on:click=check_ytdlp_action
                                                >
                                                    "更新を確認"
                                                </button>
                                                <button
                                                    type="button"
                                                    class="button primary"
                                                    disabled=busy
                                                        || downloads_active
                                                        || !supported
                                                        || !update_available
                                                    on:click=update_ytdlp_action
                                                >
                                                    "今すぐ更新"
                                                </button>
                                                <button
                                                    type="button"
                                                    class="button secondary"
                                                    disabled=busy
                                                        || downloads_active
                                                        || !supported
                                                        || previous.is_none()
                                                    on:click=rollback_ytdlp_action
                                                >
                                                    "前の版に戻す"
                                                </button>
                                                <button
                                                    type="button"
                                                    class="button secondary"
                                                    disabled=busy
                                                        || downloads_active
                                                        || !supported
                                                    on:click=restore_bundled_ytdlp_action
                                                >
                                                    "同梱版に戻す"
                                                </button>
                                            </div>
                                            {downloads_active.then(|| {
                                                view! {
                                                    <p class="hint" role="status">
                                                        "ダウンロード中・待機中はyt-dlpを更新できません。終わってから試してください。"
                                                    </p>
                                                }
                                            })}
                                            {(!supported && tauri_mode).then(|| {
                                                view! {
                                                    <p class="hint" role="status">
                                                        "この端末ではyt-dlpの入れ替えはできません（Android版で更新できます）。"
                                                    </p>
                                                }
                                            })}
                                            {ytdlp_message.get().map(|message| {
                                                view! {
                                                    <p class="hint update-message" role="status">
                                                        {message}
                                                    </p>
                                                }
                                            })}
                                            <p class="hint">
                                                {if signature {
                                                    "更新は公式GitHub Releasesからだけ受け取ります。SHA2-256SUMSのOpenPGP署名をアプリに固定した公式公開鍵で確かめ、SUMSのハッシュ、GitHubの資産digest、取得したファイルのSHA-256が一致したときだけ入れ替えます。入れ替え後は動作確認し、失敗したら前の版へ戻します。自動確認は12時間間隔で知らせるだけで、自動では入れ替えません。ダウングレードもしません。"
                                                } else {
                                                    "このビルドでは署名検証を使えないため、チェックサムとGitHubの資産digestの二重確認で入れ替えます。自動確認は12時間間隔で知らせるだけで、自動では入れ替えません。"
                                                }}
                                            </p>
                                        </div>
                                    }
                                }}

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
                                                "ページの中に{}件見つかりました。保存するものを選んでください。",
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
                                            .unwrap_or_else(|| "ファイル".to_owned());
                                        let format = candidate.format.clone().map(|value| {
                                            if value.len() <= 5 {
                                                value.to_ascii_uppercase()
                                            } else {
                                                value
                                            }
                                        });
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
                                                    {format.map(|format| view! {
                                                        <span class="choice-description">
                                                            {format}
                                                        </span>
                                                    })}
                                                </span>
                                                {size.map(|size| view! {
                                                    <span class="choice-size">{size}</span>
                                                })}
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
                                        starting_download.get()
                                            || job_rows.get().summary().is_active()
                                            || selected_candidate.get().is_none()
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
                    let uploader = media.uploader_or_channel().map(str::to_owned);
                    let duration = media.duration_seconds.and_then(format_duration);
                    let thumbnail_url = media.thumbnail.clone();
                    let entries = media.entries.clone();
                    let entry_count = entries.len();
                    let is_playlist = entry_count > 0;
                    let sizes: Vec<Option<u64>> = FORMAT_CHOICES
                        .into_iter()
                        .map(|item| estimated_size(&media, item))
                        .collect();
                    let formats = media.formats.clone();
                    let entry_durations: Vec<Option<f64>> =
                        entries.iter().map(|entry| entry.duration_seconds).collect();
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
                                        {meta_join(&if is_playlist {
                                            vec![
                                                Some("プレイリスト".to_owned()),
                                                Some(format!("{entry_count}件")),
                                                uploader.clone(),
                                            ]
                                        } else {
                                            vec![uploader.clone(), duration.clone()]
                                        })
                                        .map(|meta| view! { <p>{meta}</p> })}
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
                                    let duplicates = duplicate_playlist_positions(&entries);
                                    let duplicate_count =
                                        duplicates.iter().filter(|flag| **flag).count();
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
                                                        format!(
                                                            "一覧{entry_count}件・選択{selected}件"
                                                        )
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
                                            {(duplicate_count > 0).then(|| {
                                                view! {
                                                    <p class="hint">
                                                        {format!(
                                                            "同じ曲が重複している項目が{duplicate_count}件あります。「重複」の印が付いたものを確認してください。勝手には除去しません。"
                                                        )}
                                                    </p>
                                                }
                                            })}
                                            <div class="playlist-list">
                                                {shown
                                                    .into_iter()
                                                    .enumerate()
                                                    .map(|(index, entry)| {
                                                        let entry_title = entry
                                                            .display_title()
                                                            .to_owned();
                                                        let entry_meta = meta_join(&[
                                                            entry
                                                                .uploader_or_channel()
                                                                .map(str::to_owned),
                                                            entry
                                                                .duration_seconds
                                                                .and_then(format_duration),
                                                        ]);
                                                        let is_duplicate = duplicates
                                                            .get(index)
                                                            .copied()
                                                            .unwrap_or(false);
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
                                                                    {is_duplicate.then(|| {
                                                                        view! {
                                                                            <span class="duplicate-chip">
                                                                                "重複"
                                                                            </span>
                                                                        }
                                                                    })}
                                                                    {entry_meta.map(|meta| view! {
                                                                        <span class="playlist-meta">
                                                                            {meta}
                                                                        </span>
                                                                    })}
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

                                <h3 class="sheet-section-label">"画質・音声"</h3>
                                {is_playlist.then(|| view! {
                                    <p class="hint sheet-section-note">
                                        "大きさは保存を始めるときに分かります。ここでは画質と音声の種類だけ選んでください。"
                                    </p>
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
                                            let size_text = if is_playlist {
                                                None
                                            } else {
                                                size.map(format_bytes)
                                            };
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
                                                    {size_text.map(|size_text| view! {
                                                        <span class="choice-size">
                                                            {size_text}
                                                        </span>
                                                    })}
                                                    <span class="choice-check">
                                                        <Icon paths=ICON_CHECK />
                                                    </span>
                                                </button>
                                            }
                                        })
                                        .collect_view()}
                                </div>

                                <h3 class="sheet-section-label">"埋め込み"</h3>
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
                                                let size =
                                                    format.size_bytes().map(format_bytes);
                                                let id = format.format_id.clone();
                                                view! {
                                                    <li>
                                                        <span>{label}</span>
                                                        {id.map(|id| view! {
                                                            <span class="format-id">{id}</span>
                                                        })}
                                                        {size.map(|size| view! {
                                                            <span class="format-size">
                                                                {size}
                                                            </span>
                                                        })}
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
                                            starting_download.get()
                                                || job_rows.get().summary().is_active()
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
                                                    let selected_flags = playlist_selected.get();
                                                    let selected = selected_flags
                                                        .iter()
                                                        .filter(|selected| **selected)
                                                        .count();
                                                    if selected == 0 {
                                                        "保存するものを1件以上選んでください。"
                                                            .to_owned()
                                                    } else {
                                                        let known: Vec<f64> = selected_flags
                                                            .iter()
                                                            .zip(entry_durations.iter())
                                                            .filter(|(flag, _)| **flag)
                                                            .filter_map(|(_, duration)| *duration)
                                                            .collect();
                                                        let total = known.iter().sum::<f64>();
                                                        match format_duration(total) {
                                                            Some(total_text)
                                                                if known.len() == selected =>
                                                            {
                                                                format!(
                                                                    "{selected}件・合計{total_text}。選んだものだけを保存します。"
                                                                )
                                                            }
                                                            Some(total_text) if !known.is_empty() => {
                                                                format!(
                                                                    "{selected}件・長さが分かる分の合計{total_text}。選んだものだけを保存します。"
                                                                )
                                                            }
                                                            _ => format!(
                                                                "{selected}件。選んだものだけを保存します。"
                                                            ),
                                                        }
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
