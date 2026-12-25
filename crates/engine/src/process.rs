//! yt-dlpプロセスの起動・読み取り・停止。
//!
//! CLI試作品で検証した方式を、画面アプリでも使える形へ移したもの。
//! シェルは経由せず引数配列で起動し、標準出力と標準エラーは上限付きで読み、
//! キャンセル・タイムアウト・読み取りエラー・出力過大のいずれでも
//! プロセスグループごと止めて終了を待ってから戻る。

use std::sync::atomic::AtomicBool;
use std::time::Duration;

#[cfg(not(target_os = "android"))]
use std::io::{BufRead, BufReader};
#[cfg(not(target_os = "android"))]
use std::process::{Child, Command, Stdio};
#[cfg(not(target_os = "android"))]
use std::sync::atomic::Ordering;
#[cfg(not(target_os = "android"))]
use std::sync::mpsc;
#[cfg(not(target_os = "android"))]
use std::time::Instant;

/// Androidでは、yt-dlp実行をKotlinグルー（youtubedl-android）へ委ねる。
/// 画面とTauriコマンドの形はPC版と同じで、ここだけ差し替える。
#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
pub use android::{
    direct_notification_cancelled, direct_notification_start, direct_notification_stop,
    direct_notification_update, install_apk, publish_to_downloads, read_clipboard_text, run_yt_dlp,
    take_shared_text, yt_dlp_info, yt_dlp_install, yt_dlp_restore_bundled, yt_dlp_rollback,
    yt_dlp_version,
};

/// ダウンロード出力の1行として受け付ける上限（バイト）。
pub const MAX_OUTPUT_LINE_BYTES: usize = 64 * 1024;
/// 標準エラーとして保持する末尾の行数。エラー表示用で、ログには残さない。
#[cfg(not(target_os = "android"))]
const MAX_STDERR_LINES: usize = 20;

/// 抽出段階（最初の標準出力が来るまで）の無出力期限（秒）。
/// 応答しない取得先で1件が全体を止めないよう、ダウンロード中の
/// 無出力期限より短くする。過ぎたらその曲は失敗にして次へ進む。
pub const EXTRACTION_IDLE_TIMEOUT_SECONDS: u64 = 60;

pub struct ProcessLimits {
    pub overall_timeout: Option<Duration>,
    pub idle_timeout: Option<Duration>,
    /// 最初の標準出力が来るまでの無出力期限。抽出段階用で、
    /// `idle_timeout` より短い場合にこちらが効く。
    pub extraction_idle_timeout: Option<Duration>,
    pub max_line_bytes: usize,
    pub max_total_bytes: Option<usize>,
}

impl ProcessLimits {
    /// 今の段階で効く無出力期限。
    #[must_use]
    pub fn effective_idle_timeout(&self, saw_stdout: bool) -> Option<Duration> {
        if saw_stdout {
            return self.idle_timeout;
        }
        match (self.idle_timeout, self.extraction_idle_timeout) {
            (Some(idle), Some(extraction)) => Some(idle.min(extraction)),
            (Some(idle), None) => Some(idle),
            (None, extraction) => extraction,
        }
    }
}

/// プロセス終了の情報。Androidでは終了コードだけが得られるため、
/// OS固有の型ではなく成功可否と表示文で持つ。
pub struct ExitInfo {
    pub success: bool,
    pub description: String,
}

pub enum ProcessEnd {
    Exited(ExitInfo),
    Cancelled,
    TimedOut,
    IdleTimedOut,
    OutputTooLarge,
    ReadError(String),
}

pub struct ProcessResult {
    pub end: ProcessEnd,
    /// 標準エラーの末尾（制御文字を除去済み）。失敗理由の表示にだけ使う。
    pub stderr_tail: Vec<String>,
}

/// リモート由来の文字列から、端末エスケープ等の制御文字を取り除き、
/// URL・署名・認証情報らしい部分を伏せ、長すぎる場合は切り詰める
/// （security-review.mdのS4対策）。画面・履歴・ログへ署名付きURLを
/// そのまま残さないための守り。
#[must_use]
pub fn sanitize_message(text: &str) -> String {
    let text = &seal_rust_core::mask_sensitive_text(text);
    let cleaned: String = text
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() > 500 {
        let head: String = trimmed.chars().take(500).collect();
        format!("{head}…")
    } else {
        trimmed.to_owned()
    }
}

#[cfg(not(target_os = "android"))]
struct ChildGuard {
    child: Option<Child>,
}

#[cfg(not(target_os = "android"))]
impl ChildGuard {
    fn child_mut(&mut self) -> &mut Child {
        self.child.as_mut().expect("child is present")
    }

    fn terminate(&mut self) {
        if let Some(mut child) = self.child.take() {
            terminate_child(&mut child);
        }
    }
}

#[cfg(not(target_os = "android"))]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.terminate();
    }
}

#[cfg(not(target_os = "android"))]
fn spawn_yt_dlp(args: &[String]) -> Result<Child, String> {
    let mut command = Command::new("yt-dlp");
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Unixでは新しいプロセスグループで起動し、FFmpeg等の孫プロセスも
    // まとめて止められるようにする。
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "yt-dlpが見つかりません。yt-dlpを入れてPATHを通してください。".to_owned()
        } else {
            format!("yt-dlpを起動できませんでした: {error}")
        }
    })
}

#[cfg(not(target_os = "android"))]
fn signal_child(child: &mut Child, force: bool) {
    #[cfg(unix)]
    {
        let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
        if let Ok(pid) = i32::try_from(child.id()) {
            // SAFETY: pidは自分が起動した子プロセスのもので、
            // プロセスグループIDも同じ値になるよう起動時に設定している。
            let result = unsafe { libc::kill(-pid, signal) };
            if result == 0 {
                return;
            }
        }
    }
    let _ = child.kill();
}

#[cfg(not(target_os = "android"))]
fn terminate_child(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    signal_child(child, false);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => break,
        }
    }
    signal_child(child, true);
    let _ = child.wait();
}

#[cfg(not(target_os = "android"))]
enum ReaderMessage {
    Stdout(String),
    Stderr(String),
    Oversize,
    ReadError(String),
}

#[cfg(not(target_os = "android"))]
fn spawn_reader<T: std::io::Read + Send + 'static>(
    stream: T,
    max_line_bytes: usize,
    is_stderr: bool,
    sender: mpsc::Sender<ReaderMessage>,
) {
    // 読み取りスレッドは、子プロセスが止まれば出力が閉じて自然に終わる。
    // 孫プロセスが出力を握り続けた場合に備え、終了は待ち合わせない。
    let _reader = std::thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        loop {
            match read_line_limited(&mut reader, max_line_bytes) {
                Ok(Some(Some(line))) => {
                    let message = if is_stderr {
                        ReaderMessage::Stderr(line)
                    } else {
                        ReaderMessage::Stdout(line)
                    };
                    if sender.send(message).is_err() {
                        return;
                    }
                }
                Ok(Some(None)) => {
                    let _ = sender.send(ReaderMessage::Oversize);
                    return;
                }
                Ok(None) => return,
                Err(error) => {
                    let _ = sender.send(ReaderMessage::ReadError(error.to_string()));
                    return;
                }
            }
        }
    });
}

/// yt-dlpを起動し、標準出力を1行ずつ上限付きで読みながらコールバックへ渡す。
///
/// `cancel` が立ったら、タイムアウト等と同じくプロセスグループごと止める。
/// Android版は `android` モジュール側の同名関数が担う。
#[cfg(not(target_os = "android"))]
#[allow(clippy::too_many_lines)]
pub fn run_yt_dlp(
    args: &[String],
    limits: &ProcessLimits,
    cancel: &AtomicBool,
    on_line: &mut dyn FnMut(&str),
    on_activity: &mut dyn FnMut(&str),
) -> Result<ProcessResult, String> {
    let mut guard = ChildGuard {
        child: Some(spawn_yt_dlp(args)?),
    };
    let (Some(stdout), Some(stderr)) = (
        guard.child_mut().stdout.take(),
        guard.child_mut().stderr.take(),
    ) else {
        guard.terminate();
        return Ok(ProcessResult {
            end: ProcessEnd::ReadError("yt-dlpの出力を読めません".to_owned()),
            stderr_tail: Vec::new(),
        });
    };

    let (sender, receiver) = mpsc::channel::<ReaderMessage>();
    spawn_reader(stdout, limits.max_line_bytes, false, sender.clone());
    spawn_reader(stderr, MAX_OUTPUT_LINE_BYTES, true, sender);

    let started = Instant::now();
    let mut last_output = Instant::now();
    let mut total_bytes = 0_usize;
    let mut stderr_tail: Vec<String> = Vec::new();
    let mut stdout_closed = false;
    let mut saw_stdout = false;

    let end = loop {
        if cancel.load(Ordering::SeqCst) {
            break ProcessEnd::Cancelled;
        }
        if limits
            .overall_timeout
            .is_some_and(|timeout| started.elapsed() >= timeout)
        {
            break ProcessEnd::TimedOut;
        }
        if limits
            .effective_idle_timeout(saw_stdout)
            .is_some_and(|timeout| last_output.elapsed() >= timeout)
        {
            break ProcessEnd::IdleTimedOut;
        }
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(ReaderMessage::Stdout(line)) => {
                last_output = Instant::now();
                saw_stdout = true;
                total_bytes += line.len() + 1;
                if limits
                    .max_total_bytes
                    .is_some_and(|limit| total_bytes > limit)
                {
                    break ProcessEnd::OutputTooLarge;
                }
                on_line(&line);
            }
            Ok(ReaderMessage::Stderr(line)) => {
                last_output = Instant::now();
                // 抽出中の行を捨てず、作業内容として画面へ届ける。
                on_activity(&line);
                let cleaned = sanitize_message(&line);
                if !cleaned.is_empty() {
                    stderr_tail.push(cleaned);
                    if stderr_tail.len() > MAX_STDERR_LINES {
                        stderr_tail.remove(0);
                    }
                }
            }
            Ok(ReaderMessage::Oversize) => break ProcessEnd::OutputTooLarge,
            Ok(ReaderMessage::ReadError(message)) => break ProcessEnd::ReadError(message),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(Some(status)) = guard.child_mut().try_wait() {
                    // 残りの出力を最後まで受け取る。
                    while let Ok(message) = receiver.try_recv() {
                        match message {
                            ReaderMessage::Stdout(line) => on_line(&line),
                            ReaderMessage::Stderr(line) => {
                                let cleaned = sanitize_message(&line);
                                if !cleaned.is_empty() {
                                    stderr_tail.push(cleaned);
                                }
                            }
                            _ => {}
                        }
                    }
                    guard.child = None;
                    break ProcessEnd::Exited(ExitInfo {
                        success: status.success(),
                        description: status.to_string(),
                    });
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if stdout_closed {
                    // 両方の出力が閉じた。終了を、キャンセルとタイムアウトを見ながら待つ。
                    let end = loop {
                        if cancel.load(Ordering::SeqCst) {
                            break ProcessEnd::Cancelled;
                        }
                        match guard.child_mut().try_wait() {
                            Ok(Some(status)) => {
                                guard.child = None;
                                break ProcessEnd::Exited(ExitInfo {
                                    success: status.success(),
                                    description: status.to_string(),
                                });
                            }
                            Ok(None) => {
                                if limits
                                    .overall_timeout
                                    .is_some_and(|timeout| started.elapsed() >= timeout)
                                {
                                    break ProcessEnd::TimedOut;
                                }
                                std::thread::sleep(Duration::from_millis(20));
                            }
                            Err(error) => {
                                break ProcessEnd::ReadError(format!(
                                    "yt-dlpの終了を待てませんでした: {error}"
                                ));
                            }
                        }
                    };
                    break end;
                }
                stdout_closed = true;
            }
        }
    };

    if !matches!(end, ProcessEnd::Exited(_)) {
        guard.terminate();
    }
    Ok(ProcessResult { end, stderr_tail })
}

/// 情報取得（JSON全体を受け取る）の引数かどうか。
#[cfg(any(target_os = "android", test))]
#[must_use]
pub fn is_info_request(args: &[String]) -> bool {
    args.iter()
        .any(|arg| arg == "--dump-single-json" || arg == "--dump-json")
}

/// Androidのpoll結果から、コールバックへ渡してよいものを選ぶ。
///
/// 情報取得では、行キュー経由の行（切り捨てられた巨大な1行JSON等）と
/// 完了後の全体（infoOutput）が二重に届くと、つないだ文字列が
/// 壊れたJSONになって解析に失敗する。そのため情報取得では行を捨て、
/// 全体だけを1回渡す。全体がまだ無い間も行は渡さない。
#[cfg(any(target_os = "android", test))]
#[must_use]
pub fn poll_chunks_to_deliver<'a>(
    is_info: bool,
    lines: &'a [String],
    info_output: Option<&'a str>,
) -> Vec<&'a str> {
    if let Some(info) = info_output {
        return vec![info];
    }
    if is_info {
        return Vec::new();
    }
    lines.iter().map(String::as_str).collect()
}

/// yt-dlpの出力を文字列として受け取る（動画情報取得用）。
/// 抽出中の無出力期限は既定で60秒。
#[cfg(not(target_os = "android"))]
pub fn capture_yt_dlp(
    args: &[String],
    timeout: Duration,
    cancel: &AtomicBool,
    max_total_bytes: usize,
) -> Result<String, String> {
    capture_yt_dlp_activity(
        args,
        timeout,
        Duration::from_secs(EXTRACTION_IDLE_TIMEOUT_SECONDS),
        cancel,
        max_total_bytes,
        &mut |_| {},
    )
}

/// 情報取得の本体。抽出中の行は `on_activity` へ渡し、
/// 無出力が `idle_timeout` 続いたら止める（全体期限とは別）。
pub fn capture_yt_dlp_activity(
    args: &[String],
    timeout: Duration,
    idle_timeout: Duration,
    cancel: &AtomicBool,
    max_total_bytes: usize,
    on_activity: &mut dyn FnMut(&str),
) -> Result<String, String> {
    let mut output = String::new();
    let limits = ProcessLimits {
        overall_timeout: Some(timeout),
        idle_timeout: Some(idle_timeout),
        extraction_idle_timeout: Some(idle_timeout),
        max_line_bytes: max_total_bytes,
        max_total_bytes: Some(max_total_bytes),
    };
    let result = run_yt_dlp(
        args,
        &limits,
        cancel,
        &mut |line| {
            output.push_str(line);
            output.push('\n');
        },
        on_activity,
    )?;
    match result.end {
        ProcessEnd::Exited(status) if status.success => Ok(output),
        ProcessEnd::Exited(status) => {
            Err(failure_message(&result.stderr_tail, &status.description))
        }
        ProcessEnd::Cancelled => Err("キャンセルしました".to_owned()),
        ProcessEnd::TimedOut => Err(format!(
            "動画情報の取得がタイムアウトしました（{}秒）",
            timeout.as_secs()
        )),
        ProcessEnd::IdleTimedOut => Err(format!(
            "抽出中に{}秒出力がなかったため止めました。次の曲へ進みます",
            idle_timeout.as_secs()
        )),
        ProcessEnd::OutputTooLarge => Err(format!(
            "動画情報が大きすぎます（上限{}MiB）。プレイリストの件数が多すぎる可能性があります",
            max_total_bytes / (1024 * 1024)
        )),
        ProcessEnd::ReadError(message) => Err(format!("yt-dlpの出力を読めませんでした: {message}")),
    }
}

/// 失敗理由の表示文を作る。標準エラーのERROR行を優先し、無ければ終了コードを示す。
#[must_use]
pub fn failure_message(stderr_tail: &[String], status: &str) -> String {
    if let Some(line) = stderr_tail
        .iter()
        .rev()
        .find(|line| line.contains("ERROR:"))
    {
        return sanitize_message(line);
    }
    if let Some(line) = stderr_tail.last() {
        return sanitize_message(line);
    }
    format!("yt-dlpが失敗しました（終了コード: {status}）")
}

/// 改行までを最大 `limit` バイトだけ読む（PC版のみ）。
///
/// 戻り値は、ファイル終端なら `None`、上限を超えた行なら `Some(None)`、
/// 通常の行なら `Some(Some(行))`。
#[cfg(not(target_os = "android"))]
#[allow(clippy::option_option)] // 終端・上限超過・通常行の3状態を表すため
fn read_line_limited(
    reader: &mut impl BufRead,
    limit: usize,
) -> std::io::Result<Option<Option<String>>> {
    let mut bytes: Vec<u8> = Vec::new();
    let mut oversize = false;
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            if bytes.is_empty() && !oversize {
                return Ok(None);
            }
            break;
        }
        let (chunk, consumed, found_newline) = match buffer.iter().position(|byte| *byte == b'\n') {
            Some(position) => (&buffer[..position], position + 1, true),
            None => (buffer, buffer.len(), false),
        };
        if !oversize {
            if bytes.len() + chunk.len() > limit {
                oversize = true;
                bytes.clear();
            } else {
                bytes.extend_from_slice(chunk);
            }
        }
        reader.consume(consumed);
        if found_newline {
            break;
        }
    }
    if oversize {
        return Ok(Some(None));
    }
    Ok(Some(Some(String::from_utf8_lossy(&bytes).into_owned())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_removes_escape_sequences() {
        assert_eq!(
            sanitize_message("\u{1b}[31mERROR: 失敗\u{1b}[0m"),
            "[31mERROR: 失敗[0m"
        );
        assert_eq!(sanitize_message("  通常の文  "), "通常の文");
    }

    #[test]
    fn sanitize_truncates_long_messages() {
        let long = "あ".repeat(600);
        let cleaned = sanitize_message(&long);
        assert_eq!(cleaned.chars().count(), 501);
        assert!(cleaned.ends_with('…'));
    }

    #[test]
    fn info_lines_and_info_output_are_not_delivered_twice() {
        // Androidで起きていた二重配送の再現:
        // 行キューには切り捨てられたJSON行、完了後に完全なJSON全体。
        let full = r#"{"id":"abc","title":"テスト動画","entries":[]}"#;
        let truncated = &full[..20];
        let lines = vec![truncated.to_owned()];
        let chunks = poll_chunks_to_deliver(true, &lines, Some(full));
        let assembled = chunks.join("\n");
        let info =
            seal_rust_core::parse_media_info(&assembled).expect("二重配送されなければ解析できる");
        assert_eq!(info.title.as_deref(), Some("テスト動画"));

        // 64K未満で切り捨てが無くても、重複すれば壊れる。
        let lines = vec![full.to_owned()];
        let chunks = poll_chunks_to_deliver(true, &lines, Some(full));
        assert_eq!(chunks, vec![full]);

        // 全体が届く前のpollでは、情報取得の行を渡さない。
        assert_eq!(poll_chunks_to_deliver(true, &lines, None), [] as [&str; 0]);

        // 通常ダウンロードでは行をそのまま渡す。
        let lines = vec!["[download] Destination: /tmp/a.mp4".to_owned()];
        assert_eq!(
            poll_chunks_to_deliver(false, &lines, None),
            vec!["[download] Destination: /tmp/a.mp4"]
        );
        assert!(is_info_request(&["--dump-single-json".to_owned()]));
        assert!(!is_info_request(&["--newline".to_owned()]));
    }

    #[test]
    fn sanitize_masks_signed_urls() {
        let cleaned = sanitize_message(
            "ERROR: unable to download https://cdn.example.com/a.mp4?token=secret123&expire=999",
        );
        assert!(!cleaned.contains("cdn.example.com"), "{cleaned}");
        assert!(!cleaned.contains("secret123"), "{cleaned}");
    }

    #[test]
    fn failure_message_prefers_error_line() {
        let tail = vec![
            "WARNING: something".to_owned(),
            "ERROR: Video unavailable".to_owned(),
        ];
        assert_eq!(
            failure_message(&tail, "exit status: 1"),
            "ERROR: Video unavailable"
        );
        assert_eq!(
            failure_message(&[], "exit status: 1"),
            "yt-dlpが失敗しました（終了コード: exit status: 1）"
        );
    }
}
