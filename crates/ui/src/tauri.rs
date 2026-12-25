//! Tauriコマンド呼び出しの橋渡し。
//!
//! Tauriアプリ内では `window.__TAURI__`（withGlobalTauri）が注入される。
//! ブラウザ単体（trunk serve）では存在しないため、その場合はモック表示に
//! 切り替える判定にも使う。npmパッケージは使わず、wasm-bindgen経由で
//! 直接呼ぶ。

use seal_rust_core::DownloadHistoryEntry;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

/// 進捗イベント名。アプリ側（crates/app）と合わせる。
pub const PROGRESS_EVENT: &str = "download-progress";

/// エンジンから届く進捗イベント（crates/engineのProgressEventと同じ形）。
///
/// `downloader` / `connections` / `paused` / `notice` はすずめ便
/// （Suzumebin）対応で足された任意項目。古いエンジンから届かない
/// 場合もあるため、すべて既定値で受ける。`downloader` は
/// "standard" / "aria2c" / "suzumebin" のいずれかで、扱えない
/// 形式で標準へ戻したときは "standard" と `notice`（または
/// `message`）で分かる形にする。
#[derive(Debug, Clone, Deserialize)]
pub struct ProgressEvent {
    pub job_id: u64,
    pub status: String,
    pub percent: Option<f64>,
    pub total: Option<String>,
    pub speed: Option<String>,
    pub eta: Option<String>,
    pub output_path: Option<String>,
    pub message: Option<String>,
    pub title: Option<String>,
    #[serde(default)]
    pub downloader: Option<String>,
    #[serde(default)]
    pub connections: Option<u32>,
    #[serde(default)]
    pub paused: Option<bool>,
    #[serde(default)]
    pub notice: Option<String>,
    /// 何件中何件目か（1始まり）。
    #[serde(default)]
    pub index: Option<usize>,
    /// この開始で作ったジョブの総数。
    #[serde(default)]
    pub total_jobs: Option<usize>,
    /// 直近の作業内容の要約（URLや署名は伏せたもの）。
    #[serde(default)]
    pub activity: Option<String>,
    /// ジョブが動き始めてからの経過秒数。
    #[serde(default)]
    pub elapsed_seconds: Option<u64>,
    /// 現在の段階（explore / info / fallback / download / process等）。
    #[serde(default)]
    pub stage: Option<String>,
    /// 現在の段階の期限（秒）。過ぎると自動で次へ進む。
    #[serde(default)]
    pub stage_deadline_seconds: Option<u64>,
    /// 待機の理由（同時実行数の枠待ち等）。
    #[serde(default)]
    pub wait_reason: Option<String>,
}

/// yt-dlp更新の状態（コアのYtDlpUpdateStateと同じ形）。
#[derive(Debug, Clone, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // 画面表示用の状態そのもの
pub struct YtDlpUpdateState {
    #[serde(default)]
    pub current_version: Option<String>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub bundled_version: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub latest_version: Option<String>,
    #[serde(default)]
    pub last_checked_at_unix_seconds: Option<u64>,
    #[serde(default)]
    pub update_available: bool,
    #[serde(default)]
    pub previous_version: Option<String>,
    #[serde(default)]
    pub has_previous: bool,
    #[serde(default)]
    pub supported: bool,
    #[serde(default)]
    pub signature_verification: bool,
    #[serde(default)]
    pub message: Option<String>,
}

/// yt-dlp更新の進捗（イベント `ytdlp-update-progress`）。
#[derive(Debug, Clone, Deserialize)]
pub struct YtDlpUpdateProgress {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub percent: Option<f64>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

/// ページや直接リンクから見つかった保存候補1件。
///
/// 画面へ渡すのは表示用のタイトル・形式・大きさ推定と候補IDだけ。
/// 署名付きURLそのものは受け取らず、選択は候補IDで返す
/// （開始オプションの `candidate_id`）。項目名の揺れに備え、
/// よくある別名も受ける。
#[derive(Debug, Clone, Deserialize)]
pub struct DownloadCandidate {
    #[serde(alias = "candidate_id")]
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, alias = "ext", alias = "kind")]
    pub format: Option<String>,
    #[serde(default, alias = "estimated_size_bytes", alias = "filesize")]
    pub size_bytes: Option<u64>,
    #[serde(default, alias = "size_label")]
    pub size_estimate: Option<String>,
}

/// 更新確認の結果（想定コマンド `check_update` の戻り値）。
///
/// 実装側の名前・項目が違う場合は、統合時にここだけ合わせる。
/// ダウンロード先URLや署名情報は画面へ渡さない。
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateInfo {
    #[serde(default)]
    pub current_version: Option<String>,
    #[serde(default)]
    pub latest_version: Option<String>,
    #[serde(default)]
    pub update_available: bool,
    #[serde(default, alias = "notes")]
    pub release_notes: Option<String>,
    /// 確認に失敗した理由など。起動時の自動確認では画面に出さない。
    #[serde(default)]
    pub message: Option<String>,
}

/// 更新ダウンロードの進捗（想定イベント `update-progress`）。
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateProgress {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub percent: Option<f64>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
}

/// 版情報（アプリ側のAppInfoと同じ形）。
#[derive(Debug, Clone, Deserialize)]
pub struct AppInfo {
    pub app_version: String,
    pub yt_dlp_version: Option<String>,
}

/// 設定読み込みの結果（アプリ側のSettingsResponseと同じ形）。
///
/// 設定本体はJSONのまま持つ。ダウンローダーの値
/// （"standard" / "aria2c" / "suzumebin"）を文字列として扱い、
/// 知らない項目も保存時に落とさないためである。
#[derive(Debug, Clone, Deserialize)]
pub struct SettingsResponse {
    pub settings: serde_json::Value,
    pub warnings: Vec<String>,
}

/// 履歴読み込みの結果（エンジンのHistoryPageと同じ形）。
#[derive(Debug, Clone, Deserialize)]
pub struct HistoryPage {
    pub entries: Vec<DownloadHistoryEntry>,
    pub skipped_lines: usize,
    pub truncated: bool,
}

fn tauri_global() -> Option<JsValue> {
    let global = js_sys::global();
    let value = js_sys::Reflect::get(&global, &JsValue::from_str("__TAURI__")).ok()?;
    if value.is_undefined() || value.is_null() {
        None
    } else {
        Some(value)
    }
}

/// Tauriアプリ内で動いているか。ブラウザ単体ではfalseで、モック表示になる。
#[must_use]
pub fn is_tauri() -> bool {
    tauri_global().is_some()
}

fn js_error_to_string(error: &JsValue) -> String {
    if let Some(text) = error.as_string() {
        return text;
    }
    if let Ok(text) = js_sys::JSON::stringify(error) {
        if let Some(text) = text.as_string() {
            return text;
        }
    }
    "不明なエラー".to_owned()
}

/// Tauriコマンドを呼ぶ。引数はコマンドの引数名をキーにしたJSONオブジェクト。
pub async fn invoke<T: DeserializeOwned>(
    command: &str,
    args: serde_json::Value,
) -> Result<T, String> {
    let tauri = tauri_global().ok_or("Tauriアプリ内ではありません")?;
    let core = js_sys::Reflect::get(&tauri, &JsValue::from_str("core"))
        .map_err(|error| js_error_to_string(&error))?;
    let invoke_fn = js_sys::Reflect::get(&core, &JsValue::from_str("invoke"))
        .map_err(|error| js_error_to_string(&error))?
        .dyn_into::<js_sys::Function>()
        .map_err(|_| "Tauriのinvokeが見つかりません".to_owned())?;
    let args_value = serde_wasm_bindgen::to_value(&args).map_err(|error| error.to_string())?;
    let promise = invoke_fn
        .call2(&core, &JsValue::from_str(command), &args_value)
        .map_err(|error| js_error_to_string(&error))?;
    let result = JsFuture::from(js_sys::Promise::from(promise))
        .await
        .map_err(|error| js_error_to_string(&error))?;
    serde_wasm_bindgen::from_value(result).map_err(|error| error.to_string())
}

/// クリップボードのテキストを読む。
///
/// Tauriアプリ内ではまずネイティブ側（AndroidのClipboardManager）へ
/// 問い合わせる。WebViewのnavigator.clipboardはAndroidで権限により
/// 読めないことがあるため。読めなければWeb側も試し、それでも駄目なら
/// Errを返して呼び出し側で手動貼り付けを案内する。
/// 読んだ内容は保存も送信もしない。
pub async fn read_clipboard_text() -> Result<String, String> {
    if is_tauri() {
        if let Ok(Some(text)) =
            invoke::<Option<String>>("read_clipboard", serde_json::json!({})).await
        {
            if !text.trim().is_empty() {
                return Ok(text);
            }
        }
    }
    let global = js_sys::global();
    let navigator = js_sys::Reflect::get(&global, &JsValue::from_str("navigator"))
        .map_err(|error| js_error_to_string(&error))?;
    let clipboard = js_sys::Reflect::get(&navigator, &JsValue::from_str("clipboard"))
        .map_err(|error| js_error_to_string(&error))?;
    if clipboard.is_undefined() || clipboard.is_null() {
        return Err("クリップボードを使えません".to_owned());
    }
    let read_text = js_sys::Reflect::get(&clipboard, &JsValue::from_str("readText"))
        .and_then(JsCast::dyn_into::<js_sys::Function>)
        .map_err(|_| "クリップボードを使えません".to_owned())?;
    let promise = read_text
        .call0(&clipboard)
        .map_err(|error| js_error_to_string(&error))?;
    let result = JsFuture::from(js_sys::Promise::from(promise))
        .await
        .map_err(|error| js_error_to_string(&error))?;
    result
        .as_string()
        .ok_or_else(|| "クリップボードにテキストがありません".to_owned())
}

/// テーマ指定を `<html data-theme>` へ反映する。"system" では属性を外す。
pub fn set_theme_attribute(theme: &str) {
    let global = js_sys::global();
    let Ok(document) = js_sys::Reflect::get(&global, &JsValue::from_str("document")) else {
        return;
    };
    let Ok(root) = js_sys::Reflect::get(&document, &JsValue::from_str("documentElement")) else {
        return;
    };
    if theme == "system" {
        if let Ok(remove) = js_sys::Reflect::get(&root, &JsValue::from_str("removeAttribute"))
            .and_then(JsCast::dyn_into::<js_sys::Function>)
        {
            let _ = remove.call1(&root, &JsValue::from_str("data-theme"));
        }
    } else if let Ok(set) = js_sys::Reflect::get(&root, &JsValue::from_str("setAttribute"))
        .and_then(JsCast::dyn_into::<js_sys::Function>)
    {
        let _ = set.call2(
            &root,
            &JsValue::from_str("data-theme"),
            &JsValue::from_str(theme),
        );
    }
}

/// Escapeキーが押されたら呼ぶ。シートを閉じるために使う。
/// アプリの寿命の間ずっと有効。
pub fn on_escape_key(on_escape: impl FnMut() + 'static) {
    let global = js_sys::global();
    let Ok(document) = js_sys::Reflect::get(&global, &JsValue::from_str("document")) else {
        return;
    };
    let Ok(add) = js_sys::Reflect::get(&document, &JsValue::from_str("addEventListener"))
        .and_then(JsCast::dyn_into::<js_sys::Function>)
    else {
        return;
    };
    let mut on_escape = on_escape;
    let closure = Closure::wrap(Box::new(move |event: JsValue| {
        let key = js_sys::Reflect::get(&event, &JsValue::from_str("key"))
            .ok()
            .and_then(|value| value.as_string());
        if key.as_deref() == Some("Escape") {
            on_escape();
        }
    }) as Box<dyn FnMut(JsValue)>);
    let _ = add.call2(
        &document,
        &JsValue::from_str("keydown"),
        closure.as_ref().unchecked_ref(),
    );
    // アプリ終了まで受け続けるため、クロージャは意図的に保持し続ける。
    closure.forget();
}

/// セレクタに合う最初の要素へフォーカスを移す。シートを開いた直後に使う。
pub fn focus_selector(selector: &str) {
    let global = js_sys::global();
    let Ok(document) = js_sys::Reflect::get(&global, &JsValue::from_str("document")) else {
        return;
    };
    let Ok(query) = js_sys::Reflect::get(&document, &JsValue::from_str("querySelector"))
        .and_then(JsCast::dyn_into::<js_sys::Function>)
    else {
        return;
    };
    let Ok(element) = query.call1(&document, &JsValue::from_str(selector)) else {
        return;
    };
    if element.is_null() || element.is_undefined() {
        return;
    }
    if let Ok(focus) = js_sys::Reflect::get(&element, &JsValue::from_str("focus"))
        .and_then(JsCast::dyn_into::<js_sys::Function>)
    {
        let _ = focus.call0(&element);
    }
}

/// ダウンロード進捗イベントを受け取る。アプリの寿命の間ずっと有効。
pub fn listen_progress(on_event: impl FnMut(ProgressEvent) + 'static) {
    let Some(tauri) = tauri_global() else {
        return;
    };
    let Ok(event_api) = js_sys::Reflect::get(&tauri, &JsValue::from_str("event")) else {
        return;
    };
    let Ok(listen_fn) = js_sys::Reflect::get(&event_api, &JsValue::from_str("listen"))
        .and_then(wasm_bindgen::JsCast::dyn_into::<js_sys::Function>)
    else {
        return;
    };
    let mut on_event = on_event;
    let closure = Closure::wrap(Box::new(move |event: JsValue| {
        if let Ok(payload) = js_sys::Reflect::get(&event, &JsValue::from_str("payload")) {
            if let Ok(progress) = serde_wasm_bindgen::from_value::<ProgressEvent>(payload) {
                on_event(progress);
            }
        }
    }) as Box<dyn FnMut(JsValue)>);
    let _ = listen_fn.call2(
        &event_api,
        &JsValue::from_str(PROGRESS_EVENT),
        closure.as_ref().unchecked_ref(),
    );
    // アプリ終了まで受け続けるため、クロージャは意図的に保持し続ける。
    closure.forget();
}

/// 画面へ戻ってきたとき（表示復帰・フォーカス）に呼ぶ。
/// 起動中に共有メニューから受け取ったURLを取り直すために使う。
pub fn on_resume(on_resume: impl FnMut() + 'static) {
    let global = js_sys::global();
    let Ok(document) = js_sys::Reflect::get(&global, &JsValue::from_str("document")) else {
        return;
    };
    let mut on_resume = on_resume;
    let document_for_check = document.clone();
    let closure = Closure::wrap(Box::new(move |_event: JsValue| {
        // 非表示への遷移では呼ばない。
        let hidden = js_sys::Reflect::get(&document_for_check, &JsValue::from_str("hidden"))
            .ok()
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if !hidden {
            on_resume();
        }
    }) as Box<dyn FnMut(JsValue)>);
    for target_name in ["document", "window"] {
        let target = if target_name == "document" {
            document.clone()
        } else {
            JsValue::from(global.clone())
        };
        if let Ok(add) = js_sys::Reflect::get(&target, &JsValue::from_str("addEventListener"))
            .and_then(JsCast::dyn_into::<js_sys::Function>)
        {
            let event_name = if target_name == "document" {
                "visibilitychange"
            } else {
                "focus"
            };
            let _ = add.call2(
                &target,
                &JsValue::from_str(event_name),
                closure.as_ref().unchecked_ref(),
            );
        }
    }
    // アプリ終了まで受け続けるため、クロージャは意図的に保持し続ける。
    closure.forget();
}

/// 更新ダウンロード進捗イベントを受け取る。アプリの寿命の間ずっと有効。
/// 想定イベント名は `update-progress`。実装側と違う場合はここを合わせる。
pub fn listen_update_progress(on_event: impl FnMut(UpdateProgress) + 'static) {
    let Some(tauri) = tauri_global() else {
        return;
    };
    let Ok(event_api) = js_sys::Reflect::get(&tauri, &JsValue::from_str("event")) else {
        return;
    };
    let Ok(listen_fn) = js_sys::Reflect::get(&event_api, &JsValue::from_str("listen"))
        .and_then(wasm_bindgen::JsCast::dyn_into::<js_sys::Function>)
    else {
        return;
    };
    let mut on_event = on_event;
    let closure = Closure::wrap(Box::new(move |event: JsValue| {
        if let Ok(payload) = js_sys::Reflect::get(&event, &JsValue::from_str("payload")) {
            if let Ok(progress) = serde_wasm_bindgen::from_value::<UpdateProgress>(payload) {
                on_event(progress);
            }
        }
    }) as Box<dyn FnMut(JsValue)>);
    let _ = listen_fn.call2(
        &event_api,
        &JsValue::from_str("update-progress"),
        closure.as_ref().unchecked_ref(),
    );
    closure.forget();
}

/// yt-dlp更新進捗イベントを受け取る。アプリの寿命の間ずっと有効。
pub fn listen_ytdlp_update_progress(on_event: impl FnMut(YtDlpUpdateProgress) + 'static) {
    let Some(tauri) = tauri_global() else {
        return;
    };
    let Ok(event_api) = js_sys::Reflect::get(&tauri, &JsValue::from_str("event")) else {
        return;
    };
    let Ok(listen_fn) = js_sys::Reflect::get(&event_api, &JsValue::from_str("listen"))
        .and_then(wasm_bindgen::JsCast::dyn_into::<js_sys::Function>)
    else {
        return;
    };
    let mut on_event = on_event;
    let closure = Closure::wrap(Box::new(move |event: JsValue| {
        if let Ok(payload) = js_sys::Reflect::get(&event, &JsValue::from_str("payload")) {
            if let Ok(progress) = serde_wasm_bindgen::from_value::<YtDlpUpdateProgress>(payload) {
                on_event(progress);
            }
        }
    }) as Box<dyn FnMut(JsValue)>);
    let _ = listen_fn.call2(
        &event_api,
        &JsValue::from_str("ytdlp-update-progress"),
        closure.as_ref().unchecked_ref(),
    );
    closure.forget();
}

/// ブラウザ単体（モック）のURLに含まれる確認用フラグを読む。
/// 例: `?mock=no-update`、`?mock=update-downloading`。
#[must_use]
pub fn mock_flag(flag: &str) -> bool {
    let global = js_sys::global();
    let Ok(location) = js_sys::Reflect::get(&global, &JsValue::from_str("location")) else {
        return false;
    };
    for key in ["search", "hash"] {
        if let Ok(value) = js_sys::Reflect::get(&location, &JsValue::from_str(key)) {
            if let Some(text) = value.as_string() {
                if text.contains(flag) {
                    return true;
                }
            }
        }
    }
    false
}
