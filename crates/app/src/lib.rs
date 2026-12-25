//! Toribako（とりばこ）デスクトップアプリ本体。
//!
//! 表示名Toribakoは候補から選んだ採用方向で、同名・商標・ストア等の
//! 確認は公開前に必要。identifierも暫定（`dev.toribako.provisional`）。
//!
//! 画面（Leptos）とはTauriコマンドと進捗イベントでつながる。
//! 実際のyt-dlp実行は `seal-rust-engine` が担当し、ここは
//! コマンドの受け口と、設定・履歴ファイルの置き場所の決定だけを持つ。
//! フロントエンドへはshellやファイルシステムの権限を渡さない
//! （capabilities/default.json参照）。

use seal_rust_core::{AppSettings, MediaCandidate, MediaInfo, YtDlpUpdateState};
use seal_rust_engine::{
    Engine, HistoryPage, ProgressEvent, StartDownloadOptions, UpdateCheckResult,
    UpdateDownloadResult, UpdateProgressEvent, YtDlpUpdateProgressEvent,
};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};

/// 進捗イベント名。画面側のlistenと合わせる。
const PROGRESS_EVENT: &str = "download-progress";
/// 更新ダウンロード進捗イベント名。
const UPDATE_PROGRESS_EVENT: &str = "update-progress";
/// yt-dlp更新進捗イベント名。
const YT_DLP_UPDATE_PROGRESS_EVENT: &str = "ytdlp-update-progress";

struct AppState {
    engine: Arc<Engine>,
}

/// 設定読み込みの結果（画面表示用）。
#[derive(Serialize)]
struct SettingsResponse {
    settings: AppSettings,
    warnings: Vec<String>,
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// 設定と履歴の置き場所を決める。
/// 環境変数（開発・確認用）があればそれを優先し、無ければ
/// OSのアプリ用フォルダを使う。
fn engine_paths(app: &AppHandle) -> (PathBuf, PathBuf) {
    let settings_path = env_path("SEAL_RUST_SETTINGS_FILE").unwrap_or_else(|| {
        app.path()
            .app_config_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("settings.json")
    });
    let history_path = env_path("SEAL_RUST_HISTORY_FILE").unwrap_or_else(|| {
        app.path()
            .app_data_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("history.jsonl")
    });
    (settings_path, history_path)
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauriコマンドの引数は所有型で受ける決まりのため
async fn fetch_media_info(
    state: State<'_, AppState>,
    url: String,
    playlist: bool,
) -> Result<MediaInfo, String> {
    let engine = Arc::clone(&state.engine);
    tauri::async_runtime::spawn_blocking(move || engine.fetch_info(&url, playlist))
        .await
        .map_err(|error| format!("情報取得の作業が失敗しました: {error}"))?
}

/// 情報取得のキャンセルをエンジン側まで届ける。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauriコマンドの引数は所有型で受ける決まりのため
fn cancel_fetch_info(state: State<'_, AppState>) -> bool {
    state.engine.cancel_fetch_info()
}

/// 設定画面へ出す版情報。
#[derive(Serialize)]
struct AppInfo {
    app_version: String,
    yt_dlp_version: Option<String>,
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauriコマンドの引数は所有型で受ける決まりのため
async fn app_info(state: State<'_, AppState>) -> Result<AppInfo, String> {
    let engine = Arc::clone(&state.engine);
    let yt_dlp_version = tauri::async_runtime::spawn_blocking(move || engine.yt_dlp_version())
        .await
        .map_err(|error| format!("版の確認に失敗しました: {error}"))?;
    Ok(AppInfo {
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        yt_dlp_version,
    })
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauriコマンドの引数は所有型で受ける決まりのため
fn start_download(
    app: AppHandle,
    state: State<'_, AppState>,
    options: StartDownloadOptions,
) -> Result<Vec<u64>, String> {
    state
        .engine
        .start_download(options, move |event: ProgressEvent| {
            // 画面が閉じている等で送れなくても、ダウンロード自体は続ける。
            let _ = app.emit(PROGRESS_EVENT, event);
        })
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauriコマンドの引数は所有型で受ける決まりのため
fn take_shared_url(state: State<'_, AppState>) -> Option<String> {
    state.engine.take_shared_url()
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauriコマンドの引数は所有型で受ける決まりのため
fn read_clipboard(state: State<'_, AppState>) -> Option<String> {
    state.engine.read_clipboard_text()
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauriコマンドの引数は所有型で受ける決まりのため
fn cancel_download(state: State<'_, AppState>, job_id: u64) -> bool {
    state.engine.cancel_download(job_id)
}

/// すずめ便のダウンロードを一時停止する。すずめ便以外ではfalse。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
fn pause_download(state: State<'_, AppState>, job_id: u64) -> bool {
    state.engine.pause_download(job_id)
}

/// すずめ便のダウンロードを再開する。すずめ便以外ではfalse。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
fn resume_download(state: State<'_, AppState>, job_id: u64) -> bool {
    state.engine.resume_download(job_id)
}

/// ページ内のメディア候補一覧（表示情報だけ。候補URLは含めない）。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
async fn list_page_candidates(
    state: State<'_, AppState>,
    url: String,
) -> Result<Vec<MediaCandidate>, String> {
    let engine = Arc::clone(&state.engine);
    tauri::async_runtime::spawn_blocking(move || engine.list_page_candidates(&url))
        .await
        .map_err(|error| format!("候補の取得に失敗しました: {error}"))?
}

/// アプリ更新の確認。force=falseでは自動確認設定と確認間隔を守り、
/// 失敗時は静かに更新なしとして返す。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
async fn check_update(
    state: State<'_, AppState>,
    force: Option<bool>,
) -> Result<UpdateCheckResult, String> {
    let engine = Arc::clone(&state.engine);
    tauri::async_runtime::spawn_blocking(move || engine.check_update(force.unwrap_or(false)))
        .await
        .map_err(|error| format!("更新確認に失敗しました: {error}"))
}

/// 最新版APKをダウンロードする。進捗は `update-progress` イベントで送る。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
async fn download_update(
    app: AppHandle,
    state: State<'_, AppState>,
    version: Option<String>,
) -> Result<UpdateDownloadResult, String> {
    // versionは画面が知っている最新版の控え。実際の取得先は
    // エンジンがGitHub Releasesで再確認して決める。
    let _ = version;
    let engine = Arc::clone(&state.engine);
    tauri::async_runtime::spawn_blocking(move || {
        engine.download_update(move |event: UpdateProgressEvent| {
            let _ = app.emit(UPDATE_PROGRESS_EVENT, event);
        })
    })
    .await
    .map_err(|error| format!("更新ダウンロードに失敗しました: {error}"))?
}

/// yt-dlpの現在の状態（同梱／更新済み、最新版、最終確認等）。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
async fn ytdlp_state(state: State<'_, AppState>) -> Result<YtDlpUpdateState, String> {
    let engine = Arc::clone(&state.engine);
    tauri::async_runtime::spawn_blocking(move || engine.yt_dlp_state())
        .await
        .map_err(|error| format!("yt-dlpの状態確認に失敗しました: {error}"))
}

/// yt-dlpの最新版を確認する。自動確認は知らせるだけ。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
async fn check_ytdlp_update(
    state: State<'_, AppState>,
    force: Option<bool>,
) -> Result<YtDlpUpdateState, String> {
    let engine = Arc::clone(&state.engine);
    tauri::async_runtime::spawn_blocking(move || engine.check_ytdlp_update(force.unwrap_or(false)))
        .await
        .map_err(|error| format!("yt-dlp更新確認に失敗しました: {error}"))
}

/// yt-dlp更新の取得先チャンネル（stable / nightly）を変える。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
fn set_ytdlp_channel(
    state: State<'_, AppState>,
    channel: String,
) -> Result<YtDlpUpdateState, String> {
    state.engine.set_ytdlp_channel(&channel)
}

/// yt-dlpを検証付きで最新版へ更新する。進捗は
/// `ytdlp-update-progress` イベントで送る。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
async fn update_ytdlp(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<YtDlpUpdateState, String> {
    let engine = Arc::clone(&state.engine);
    tauri::async_runtime::spawn_blocking(move || {
        engine.update_ytdlp(move |event: YtDlpUpdateProgressEvent| {
            let _ = app.emit(YT_DLP_UPDATE_PROGRESS_EVENT, event);
        })
    })
    .await
    .map_err(|error| format!("yt-dlp更新に失敗しました: {error}"))?
}

/// yt-dlpを1世代前の版へ戻す。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
async fn rollback_ytdlp(state: State<'_, AppState>) -> Result<YtDlpUpdateState, String> {
    let engine = Arc::clone(&state.engine);
    tauri::async_runtime::spawn_blocking(move || engine.rollback_ytdlp())
        .await
        .map_err(|error| format!("yt-dlpを戻す処理に失敗しました: {error}"))?
}

/// yt-dlpをアプリ同梱版へ戻す。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
async fn restore_bundled_ytdlp(state: State<'_, AppState>) -> Result<YtDlpUpdateState, String> {
    let engine = Arc::clone(&state.engine);
    tauri::async_runtime::spawn_blocking(move || engine.restore_bundled_ytdlp())
        .await
        .map_err(|error| format!("yt-dlpを戻す処理に失敗しました: {error}"))?
}

/// ダウンロード済み更新APKのインストール画面を開く。
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
fn install_update(state: State<'_, AppState>, path: Option<String>) -> Result<bool, String> {
    state.engine.install_update(path.as_deref()).map(|_| true)
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauriコマンドの引数は所有型で受ける決まりのため
fn list_history(state: State<'_, AppState>, limit: usize) -> Result<HistoryPage, String> {
    state.engine.list_history(limit)
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauriコマンドの引数は所有型で受ける決まりのため
fn load_settings(state: State<'_, AppState>) -> Result<SettingsResponse, String> {
    let load = state.engine.load_settings()?;
    Ok(SettingsResponse {
        settings: load.settings,
        warnings: load.warnings,
    })
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauriコマンドの引数は所有型で受ける決まりのため
fn save_settings(state: State<'_, AppState>, settings: AppSettings) -> Result<Vec<String>, String> {
    state.engine.save_settings(&settings)
}

/// アプリを起動する。
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let (settings_path, history_path) = engine_paths(app.handle());
            let engine =
                Engine::new_with_version(settings_path, history_path, env!("CARGO_PKG_VERSION"));
            // ローカル確認用。環境変数を明示したときだけプライベート接続先を許可する。
            if std::env::var_os("SEAL_RUST_ALLOW_PRIVATE_DIRECT").is_some_and(|v| v == "1") {
                engine.set_allow_private_direct(true);
            }
            // Androidでは相対パスの保存先が使えないため、既定のままなら
            // アプリ専用フォルダの下へ寄せる（完了後にDownloadsへ公開する）。
            #[cfg(target_os = "android")]
            if let Ok(load) = engine.load_settings() {
                if load.settings.output_dir.is_relative() {
                    if let Ok(data_dir) = app.path().app_data_dir() {
                        let mut settings = load.settings;
                        settings.output_dir = data_dir.join("downloads");
                        let _ = engine.save_settings(&settings);
                    }
                }
            }
            app.manage(AppState { engine });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            fetch_media_info,
            cancel_fetch_info,
            app_info,
            start_download,
            cancel_download,
            pause_download,
            resume_download,
            list_page_candidates,
            check_update,
            download_update,
            install_update,
            ytdlp_state,
            check_ytdlp_update,
            set_ytdlp_channel,
            update_ytdlp,
            rollback_ytdlp,
            restore_bundled_ytdlp,
            take_shared_url,
            read_clipboard,
            list_history,
            load_settings,
            save_settings
        ])
        .run(tauri::generate_context!())
        .expect("Toribakoの起動に失敗しました");
}
