//! Android版のyt-dlp実行。Kotlinグルー（ToribakoEngine）へJNIで委ねる。
//!
//! Androidでは書き込み可能な場所から実行ファイルを起動できないため、
//! Python + yt-dlp + FFmpegの同梱と実行はyoutubedl-android（Kotlin側）が担い、
//! Rust側は引数生成・進捗解析・キュー・履歴を今まで通り担当する。
//! 引数はJSON配列として渡し、シェルは経由しない。進捗はKotlin側が
//! 蓄えた出力行を定期的に受け取る形（ポーリング）にし、コールバック用の
//! JavaクラスをRust側に作らずに済ませている。

use super::{
    is_info_request, poll_chunks_to_deliver, sanitize_message, ExitInfo, ProcessEnd, ProcessLimits,
    ProcessResult,
};
use jni::objects::{JClass, JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Kotlinグルーのクラス名。gen/android側のToribakoEngineと合わせる。
const ENGINE_CLASS: &str = "dev.toribako.provisional.ToribakoEngine";
const MAX_STDERR_LINES: usize = 20;

static PROCESS_COUNTER: AtomicU64 = AtomicU64::new(1);

fn java_vm() -> Result<JavaVM, String> {
    let vm = ndk_context::android_context().vm();
    // SAFETY: Tauri（wry）が初期化したJavaVMへのポインタで、アプリ生存中は有効。
    unsafe { JavaVM::from_raw(vm.cast()) }
        .map_err(|error| format!("Androidの実行環境へ接続できませんでした: {error}"))
}

/// アプリのクラスローダー経由でKotlinグルーのクラスを引く。
/// ネイティブスレッドから`FindClass`するとアプリのクラスが見えないため。
fn engine_class<'local>(env: &mut JNIEnv<'local>) -> Result<JClass<'local>, String> {
    let context_ptr = ndk_context::android_context().context();
    // SAFETY: Tauri（wry）が保持するApplication Contextへの参照。
    let context = unsafe { JObject::from_raw(context_ptr.cast()) };
    let loader = env
        .call_method(&context, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])
        .and_then(jni::objects::JValueOwned::l)
        .map_err(|error| jni_error(env, "クラスローダーを取得できませんでした", &error))?;
    let name = env
        .new_string(ENGINE_CLASS)
        .map_err(|error| jni_error(env, "クラス名を作れませんでした", &error))?;
    let class = env
        .call_method(
            &loader,
            "loadClass",
            "(Ljava/lang/String;)Ljava/lang/Class;",
            &[JValue::Object(&name)],
        )
        .and_then(jni::objects::JValueOwned::l)
        .map_err(|error| jni_error(env, "エンジンの部品が見つかりませんでした", &error))?;
    Ok(JClass::from(class))
}

fn jni_error(env: &mut JNIEnv<'_>, message: &str, error: &jni::errors::Error) -> String {
    // 例外が残っていると次のJNI呼び出しが失敗するため、必ず消す。
    // 例外文にはURL等が混ざる可能性があるため、そのまま表示しない。
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    format!("{message}（{error}）")
}

/// Kotlinグルーの静的メソッドを呼び、文字列の結果を受け取る。
fn call_engine_string(method: &str, args: &[&str]) -> Result<String, String> {
    let vm = java_vm()?;
    let mut env = vm
        .attach_current_thread()
        .map_err(|error| format!("Androidの実行環境へ接続できませんでした: {error}"))?;
    let class = engine_class(&mut env)?;
    let mut values: Vec<JString<'_>> = Vec::with_capacity(args.len());
    for arg in args {
        values.push(
            env.new_string(arg)
                .map_err(|error| jni_error(&mut env, "引数を作れませんでした", &error))?,
        );
    }
    let signature = format!(
        "({})Ljava/lang/String;",
        "Ljava/lang/String;".repeat(args.len())
    );
    let jvalues: Vec<JValue<'_, '_>> = values.iter().map(|value| JValue::Object(value)).collect();
    let result = env
        .call_static_method(&class, method, &signature, &jvalues)
        .and_then(jni::objects::JValueOwned::l)
        .map_err(|error| jni_error(&mut env, "エンジンの呼び出しに失敗しました", &error))?;
    if result.is_null() {
        return Ok(String::new());
    }
    let text: String = env
        .get_string(&JString::from(result))
        .map_err(|error| jni_error(&mut env, "エンジンの結果を読めませんでした", &error))?
        .into();
    Ok(text)
}

fn call_engine_void(method: &str, arg: &str) {
    let _ = call_engine_string(method, &[arg]);
}

/// 完了ファイルをDownloadsへ公開する。公開先の表示名を返す。
pub fn publish_to_downloads(path: &Path) -> Result<String, String> {
    let result = call_engine_string("publishToDownloads", &[&path.to_string_lossy()])?;
    if let Some(error) = result.strip_prefix("ERROR:") {
        return Err(sanitize_message(error));
    }
    Ok(result)
}

struct Poll {
    done: bool,
    exit_code: i64,
    lines: Vec<String>,
    /// 抽出中の作業行（情報JSONとは分けて届く）。
    activity_lines: Vec<String>,
    error: Option<String>,
    stage: String,
    cancelled: bool,
    info_output: Option<String>,
    info_too_large: bool,
}

fn poll(process_id: &str) -> Result<Poll, String> {
    let text = call_engine_string("poll", &[process_id])?;
    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|_| "エンジンの状態を読めませんでした".to_owned())?;
    let lines = value["lines"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let activity_lines = value["activityLines"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    Ok(Poll {
        done: value["done"].as_bool().unwrap_or(false),
        exit_code: value["exitCode"].as_i64().unwrap_or(-1),
        lines,
        activity_lines,
        error: value["error"].as_str().map(str::to_owned),
        stage: value["stage"].as_str().unwrap_or("running").to_owned(),
        cancelled: value["cancelled"].as_bool().unwrap_or(false),
        info_output: value["infoOutput"].as_str().map(str::to_owned),
        info_too_large: value["infoTooLarge"].as_bool().unwrap_or(false),
    })
}

/// yt-dlpをKotlinグルー経由で実行し、出力行をコールバックへ渡す。
/// PC版と同じく、キャンセルとタイムアウトでプロセスを止める。
/// エンジン初期化待ち（stage=initializing）はタイムアウトへ含めない。
/// 情報JSONは行ではなく全体で受け取り、切り捨てずにコールバックへ渡す。
#[allow(clippy::too_many_lines)]
pub fn run_yt_dlp(
    args: &[String],
    limits: &ProcessLimits,
    cancel: &AtomicBool,
    on_line: &mut dyn FnMut(&str),
    on_activity: &mut dyn FnMut(&str),
) -> Result<ProcessResult, String> {
    let process_id = format!(
        "toribako-{}-{}",
        std::process::id(),
        PROCESS_COUNTER.fetch_add(1, Ordering::SeqCst)
    );
    let is_info = is_info_request(args);
    let args_json =
        serde_json::to_string(args).map_err(|_| "エンジンへの引数を作れませんでした".to_owned())?;
    let start_result = call_engine_string("start", &[&process_id, &args_json])?;
    if let Some(error) = start_result.strip_prefix("ERROR:") {
        return Err(sanitize_message(error));
    }

    // 初期化が終わってから計測を始める。初期化待ち自体はKotlin側で
    // 上限（180秒）を持ち、失敗すればエラーとして返る。
    let mut running_since: Option<Instant> = None;
    let mut last_output = Instant::now();
    let mut total_bytes = 0_usize;
    let mut stderr_tail: Vec<String> = Vec::new();
    let mut saw_stdout = false;

    let end = loop {
        if cancel.load(Ordering::SeqCst) {
            break stop_and_wait(&process_id, ProcessEnd::Cancelled);
        }
        if let Some(started) = running_since {
            if limits
                .overall_timeout
                .is_some_and(|timeout| started.elapsed() >= timeout)
            {
                break stop_and_wait(&process_id, ProcessEnd::TimedOut);
            }
            if limits
                .effective_idle_timeout(saw_stdout)
                .is_some_and(|timeout| last_output.elapsed() >= timeout)
            {
                break stop_and_wait(&process_id, ProcessEnd::IdleTimedOut);
            }
        }
        match poll(&process_id) {
            Ok(state) => {
                if running_since.is_none() && state.stage != "initializing" {
                    running_since = Some(Instant::now());
                    last_output = Instant::now();
                }
                if !state.lines.is_empty() {
                    saw_stdout = true;
                }
                // 抽出中の作業行は、情報JSONとは分けて届ける。
                for line in &state.activity_lines {
                    last_output = Instant::now();
                    on_activity(line);
                }
                let mut oversize = state.info_too_large;
                // ERROR行は失敗理由として控える（情報取得でも同じ）。
                for line in &state.lines {
                    last_output = Instant::now();
                    if line.contains("ERROR:") {
                        let cleaned = sanitize_message(line);
                        if !cleaned.is_empty() {
                            stderr_tail.push(cleaned);
                            if stderr_tail.len() > MAX_STDERR_LINES {
                                stderr_tail.remove(0);
                            }
                        }
                    }
                }
                // 情報取得では行を捨て、完了後の全体だけを渡す。
                // 行と全体の二重配送でJSONが壊れるのを防ぐ（Kotlin側でも止めている）。
                for chunk in
                    poll_chunks_to_deliver(is_info, &state.lines, state.info_output.as_deref())
                {
                    if !is_info && chunk.len() > limits.max_line_bytes {
                        oversize = true;
                        break;
                    }
                    total_bytes += chunk.len() + 1;
                    if limits
                        .max_total_bytes
                        .is_some_and(|limit| total_bytes > limit)
                    {
                        oversize = true;
                        break;
                    }
                    on_line(chunk);
                }
                if oversize {
                    break stop_and_wait(&process_id, ProcessEnd::OutputTooLarge);
                }
                if state.done {
                    if let Some(error) = state.error {
                        let cleaned = sanitize_message(&error);
                        if !cleaned.is_empty() {
                            stderr_tail.push(cleaned);
                        }
                    }
                    if state.cancelled {
                        // 通知ボタン等、Rust側のフラグを通らないキャンセルも
                        // 「失敗」ではなくキャンセルとして扱う。
                        break ProcessEnd::Cancelled;
                    }
                    break ProcessEnd::Exited(ExitInfo {
                        success: state.exit_code == 0,
                        description: format!("exit code: {}", state.exit_code),
                    });
                }
            }
            Err(message) => {
                break stop_and_wait(&process_id, ProcessEnd::ReadError(message));
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    };

    Ok(ProcessResult { end, stderr_tail })
}

/// プロセス停止を頼み、終了（done）まで最大10秒待ってから戻る。
/// 待ち合わせないと、止まり切る前に次の処理が始まってしまう。
fn stop_and_wait(process_id: &str, end: ProcessEnd) -> ProcessEnd {
    call_engine_void("cancel", process_id);
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match poll(process_id) {
            Ok(state) if state.done => break,
            Ok(_) => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => break,
        }
    }
    end
}

/// 同梱yt-dlpの版（Kotlinグルーのversion()）。分からなければNone。
pub fn yt_dlp_version() -> Option<String> {
    let text = call_engine_string("version", &[]).ok()?;
    let text = text.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// 共有メニューから受け取ったURLを取り出す（1回だけ）。無ければNone。
pub fn take_shared_text() -> Option<String> {
    let text = call_engine_string("takeSharedText", &[]).ok()?;
    let text = text.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// クリップボードのテキストを読む（AndroidのClipboardManager経由）。
/// WebViewのnavigator.clipboardは権限で読めないことがあるため。
pub fn read_clipboard_text() -> Option<String> {
    let text = call_engine_string("readClipboard", &[]).ok()?;
    let trimmed = text.trim().to_owned();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// すずめ便ダウンロード中の通知・フォアグラウンドサービスを始める。
pub fn direct_notification_start(key: &str) {
    call_engine_void("startDirectNotification", key);
}

/// すずめ便の通知へ進捗を反映する。
pub fn direct_notification_update(key: &str, percent: i64, paused: bool) {
    let _ = call_engine_string(
        "updateDirectNotification",
        &[key, &percent.to_string(), if paused { "1" } else { "0" }],
    );
}

/// すずめ便の通知・フォアグラウンドサービスを止める。
pub fn direct_notification_stop(key: &str) {
    call_engine_void("stopDirectNotification", key);
}

/// 通知のキャンセルボタンが押されたか。
pub fn direct_notification_cancelled(key: &str) -> bool {
    call_engine_string("directNotificationCancelled", &[key]).is_ok_and(|text| text.trim() == "1")
}

/// 更新APKのインストール画面を開く。
/// 許可が無い場合は設定画面へ案内し、その旨をエラーとして返す。
pub fn install_apk(path: &Path) -> Result<String, String> {
    let result = call_engine_string("installApk", &[&path.to_string_lossy()])?;
    if let Some(error) = result.strip_prefix("ERROR:") {
        return Err(sanitize_message(error));
    }
    Ok(result)
}

/// yt-dlp入れ替えまわりの状態（JSON文字列）。Kotlin側が実ファイルの
/// version.py・prefs・同梱版を照合して返す。
pub fn yt_dlp_info() -> Result<String, String> {
    call_engine_string("ytDlpInfo", &[])
}

/// 検証済みyt-dlpファイルを入れ替える。失敗時はKotlin側で前の版へ戻す。
pub fn yt_dlp_install(path: &Path, version: &str, name: &str) -> Result<String, String> {
    let result = call_engine_string("ytDlpInstall", &[&path.to_string_lossy(), version, name])?;
    if let Some(error) = result.strip_prefix("ERROR:") {
        return Err(sanitize_message(error));
    }
    Ok(result)
}

/// yt-dlpを1世代前の版へ戻す。
pub fn yt_dlp_rollback() -> Result<String, String> {
    let result = call_engine_string("ytDlpRollback", &[])?;
    if let Some(error) = result.strip_prefix("ERROR:") {
        return Err(sanitize_message(error));
    }
    Ok(result)
}

/// yt-dlpをアプリ同梱版へ戻す。
pub fn yt_dlp_restore_bundled() -> Result<String, String> {
    let result = call_engine_string("ytDlpRestoreBundled", &[])?;
    if let Some(error) = result.strip_prefix("ERROR:") {
        return Err(sanitize_message(error));
    }
    Ok(result)
}
