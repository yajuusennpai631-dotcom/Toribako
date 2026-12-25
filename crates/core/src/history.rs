//! ダウンロード履歴の保存と読み込み。
//!
//! 保存形式はJSON Lines（1行に1件のJSON）を選んだ。理由は次のとおり。
//!
//! - 末尾へ1行足すだけで記録でき、途中で落ちても前の記録が残る
//! - 壊れた行があっても、その行だけ飛ばして残りを読める
//! - 人間がテキストエディタで確認・削除できる
//! - SQLiteのようなネイティブ依存を持ち込まず、Androidでも同じ形を使える
//!
//! 件数がとても増えたら検索が遅くなるため、その時点でSQLite等への
//! 移行を検討する。Cookie、認証ヘッダー、形式ごとの直接URLは保存しない。
//! 元URLも、認証情報や署名らしいクエリを取り除いてから保存する。

use crate::{CoreError, DownloadKind, ExternalDownloader};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

/// 現在の履歴レコード形式の版。
pub const HISTORY_SCHEMA_VERSION: u32 = 1;
/// 履歴1行として受け付ける上限（バイト）。超えた行は壊れた行として飛ばす。
pub const MAX_HISTORY_LINE_BYTES: usize = 64 * 1024;
/// 読み込み時に保持する履歴の上限件数（新しいものから数える）。
pub const MAX_HISTORY_ENTRIES: usize = 10_000;
/// 読み込み時に走査する行数の上限。
const MAX_HISTORY_LINES_SCANNED: usize = 100_000;

/// 履歴に残すダウンロードの結果。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryStatus {
    #[serde(alias = "Completed")]
    Completed,
    #[serde(alias = "Failed")]
    Failed,
    #[serde(alias = "Cancelled")]
    Cancelled,
    #[default]
    Unknown,
}

/// 履歴1件分。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadHistoryEntry {
    pub version: u32,
    /// 記録した時刻（Unix秒、UTC）。
    pub recorded_at_unix_seconds: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
    /// 認証情報と署名らしいクエリを取り除いた元URL。
    pub source_url: String,
    pub kind: DownloadKind,
    pub status: HistoryStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extractor: Option<String>,
    /// 使ったダウンローダー（standard / aria2c / suzumebin）。
    /// すずめ便で扱えず標準へ戻した場合はstandardになる。
    /// 旧履歴には無いため任意項目。URLの署名等はここにも残さない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloader: Option<ExternalDownloader>,
}

impl Default for DownloadHistoryEntry {
    fn default() -> Self {
        Self {
            version: HISTORY_SCHEMA_VERSION,
            recorded_at_unix_seconds: 0,
            media_id: None,
            title: None,
            uploader: None,
            source_url: String::new(),
            kind: DownloadKind::Video,
            status: HistoryStatus::Unknown,
            output_path: None,
            file_size_bytes: None,
            duration_seconds: None,
            extractor: None,
            downloader: None,
        }
    }
}

impl DownloadHistoryEntry {
    #[must_use]
    pub fn new(
        recorded_at_unix_seconds: u64,
        source_url: impl Into<String>,
        kind: DownloadKind,
        status: HistoryStatus,
    ) -> Self {
        Self {
            recorded_at_unix_seconds,
            source_url: source_url.into(),
            kind,
            status,
            ..Self::default()
        }
    }

    /// 保存前に、秘密情報を落として文字列を整える。
    fn sanitized(mut self) -> Self {
        self.version = HISTORY_SCHEMA_VERSION;
        self.source_url = sanitize_url_for_history(&self.source_url);
        self.media_id = clean_text(self.media_id);
        self.title = clean_text(self.title);
        self.uploader = clean_text(self.uploader);
        self.extractor = clean_text(self.extractor);
        if self
            .duration_seconds
            .is_some_and(|value| !value.is_finite() || value < 0.0)
        {
            self.duration_seconds = None;
        }
        self
    }
}

/// 履歴を読み込んだ結果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HistoryLoad {
    /// 古い順の履歴。
    pub entries: Vec<DownloadHistoryEntry>,
    /// 壊れていて読み飛ばした行数（空行は含めない）。
    pub skipped_lines: usize,
    /// 上限を超えたため、古い履歴や行の読み込みを切り捨てたか。
    pub truncated: bool,
}

/// 履歴1件をJSON Linesの1行にする。
pub fn encode_history_entry(entry: &DownloadHistoryEntry) -> Result<String, CoreError> {
    serde_json::to_string(&entry.clone().sanitized())
        .map_err(|error| CoreError::HistorySerialize(error.to_string()))
}

/// JSON Linesの1行を履歴1件に戻す。
pub fn decode_history_entry(line: &str) -> Result<DownloadHistoryEntry, CoreError> {
    if line.len() > MAX_HISTORY_LINE_BYTES {
        return Err(CoreError::InputTooLarge(format!(
            "履歴の1行が大きすぎます（上限{}KiB）",
            MAX_HISTORY_LINE_BYTES / 1024
        )));
    }
    let entry: DownloadHistoryEntry = serde_json::from_str(line.trim())
        .map_err(|error| CoreError::HistorySerialize(error.to_string()))?;
    if entry.version > HISTORY_SCHEMA_VERSION {
        return Err(CoreError::HistorySerialize(format!(
            "未対応の履歴形式です: version {}",
            entry.version
        )));
    }
    Ok(entry.sanitized())
}

/// 履歴ファイルの末尾へ1件追加する。親フォルダが無ければ作る。
pub fn append_history_entry(path: &Path, entry: &DownloadHistoryEntry) -> Result<(), CoreError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|error| {
            CoreError::HistoryIo(format!("履歴フォルダを作れませんでした: {error}"))
        })?;
    }
    let line = encode_history_entry(entry)?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| CoreError::HistoryIo(format!("履歴を開けませんでした: {error}")))?;
    writeln!(file, "{line}")
        .and_then(|()| file.flush())
        .map_err(|error| CoreError::HistoryIo(format!("履歴を書けませんでした: {error}")))
}

/// 履歴ファイルを読む。ファイルが無ければ空として扱い、
/// 壊れた行は数えて読み飛ばす。
///
/// ファイル全体を一度に読まず、1行ずつ上限付きで読む。
/// 保持件数と走査行数にも上限があり、超えた分は `truncated` で知らせる。
pub fn load_history(path: &Path) -> Result<HistoryLoad, CoreError> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(HistoryLoad::default());
        }
        Err(error) => {
            return Err(CoreError::HistoryIo(format!(
                "履歴を読めませんでした: {error}"
            )));
        }
    };

    let mut reader = BufReader::new(file);
    let mut entries: VecDeque<DownloadHistoryEntry> = VecDeque::new();
    let mut load = HistoryLoad::default();
    let mut scanned = 0_usize;
    while let Some(line) = read_line_limited(&mut reader, MAX_HISTORY_LINE_BYTES)
        .map_err(|error| CoreError::HistoryIo(format!("履歴を読めませんでした: {error}")))?
    {
        scanned += 1;
        if scanned > MAX_HISTORY_LINES_SCANNED {
            load.truncated = true;
            break;
        }
        let Some(line) = line else {
            // 上限を超えた行は、壊れた行として読み飛ばす。
            load.skipped_lines += 1;
            load.truncated = true;
            continue;
        };
        if line.trim().is_empty() {
            continue;
        }
        match decode_history_entry(&line) {
            Ok(entry) => {
                entries.push_back(entry);
                if entries.len() > MAX_HISTORY_ENTRIES {
                    entries.pop_front();
                    load.truncated = true;
                }
            }
            Err(_) => load.skipped_lines += 1,
        }
    }
    load.entries = entries.into_iter().collect();
    Ok(load)
}

/// 改行までを最大 `limit` バイトだけ読む。
///
/// 戻り値は、ファイル終端なら `None`、上限を超えた行なら `Some(None)`、
/// 通常の行なら `Some(Some(行))`。上限を超えた行の残りは読み捨てるため、
/// 改行のない巨大ファイルでもメモリを圧迫しない。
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
            // ファイル終端。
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

/// 履歴へ保存してよい形にURLを整える。
///
/// ユーザー情報（`user:pass@`）、フラグメント、署名や認証らしい
/// クエリ項目を取り除く。`v=` のような通常の項目は残す。
#[must_use]
pub fn sanitize_url_for_history(url: &str) -> String {
    let url = url.trim();
    let without_fragment = url.split('#').next().unwrap_or_default();
    let (before_query, query) = match without_fragment.split_once('?') {
        Some((before, query)) => (before, Some(query)),
        None => (without_fragment, None),
    };

    let without_userinfo = match before_query.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = match rest.split_once('/') {
                Some((authority, path)) => (authority, Some(path)),
                None => (rest, None),
            };
            let host = authority.rsplit('@').next().unwrap_or(authority);
            match path {
                Some(path) => format!("{scheme}://{host}/{path}"),
                None => format!("{scheme}://{host}"),
            }
        }
        None => before_query.to_owned(),
    };

    let kept_query: Vec<&str> = query
        .map(|query| {
            query
                .split('&')
                .filter(|pair| !pair.is_empty())
                .filter(|pair| {
                    let key = pair.split('=').next().unwrap_or_default();
                    !is_sensitive_query_key(key)
                })
                .collect()
        })
        .unwrap_or_default();

    if kept_query.is_empty() {
        without_userinfo
    } else {
        format!("{without_userinfo}?{}", kept_query.join("&"))
    }
}

fn is_sensitive_query_key(key: &str) -> bool {
    const SENSITIVE: &[&str] = &[
        "token",
        "signature",
        "secret",
        "password",
        "passwd",
        "cookie",
        "session",
        "auth",
        "credential",
        "expires",
        "expiry",
        "api_key",
        "apikey",
        "access_key",
        "accesskey",
        "private_key",
        // CloudFront / Google等の署名付きURLで使われるキー。
        "policy",
        "key-pair-id",
        "keypairid",
        "googleaccessid",
        "awsaccesskeyid",
        "x-amz-",
        "x-goog-",
        "cloudfront",
    ];
    let key = key.to_ascii_lowercase();
    // 区切り文字の違い（Key-Pair-Id / Key_Pair_Id等）を吸収する。
    let normalized: String = key.chars().filter(|c| *c != '-' && *c != '_').collect();
    SENSITIVE
        .iter()
        .any(|word| key.contains(word) || normalized.contains(&word.replace(['-', '_'], "")))
        || matches!(key.as_str(), "sig" | "key" | "pwd" | "sid")
}

fn clean_text(value: Option<String>) -> Option<String> {
    let text: String = value?
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned();
    (!text.is_empty()).then_some(text)
}

/// Unix秒を `2026-12-24 23:05:00 UTC` の形にする。
#[must_use]
pub fn format_unix_seconds_utc(unix_seconds: u64) -> String {
    let days = i64::try_from(unix_seconds / 86_400).unwrap_or(i64::MAX);
    let day_seconds = unix_seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        day_seconds / 3600,
        (day_seconds % 3600) / 60,
        day_seconds % 60
    )
}

/// 1970-01-01からの日数を年月日に直す（Howard Hinnantの算法）。
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    let year = if month <= 2 { year + 1 } else { year };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> DownloadHistoryEntry {
        let mut entry = DownloadHistoryEntry::new(
            1_767_225_600,
            "https://example.com/watch?v=abc&token=secret-value#part",
            DownloadKind::Video,
            HistoryStatus::Completed,
        );
        entry.media_id = Some("abc".to_owned());
        entry.title = Some("テスト動画".to_owned());
        entry.output_path = Some(PathBuf::from("/tmp/downloads/test.mp4"));
        entry
    }

    fn temp_history_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "seal-rust-history-test-{}-{name}.jsonl",
            std::process::id()
        ))
    }

    #[test]
    fn round_trips_and_drops_secrets() {
        let line = encode_history_entry(&entry()).expect("encode");
        assert!(!line.contains("secret-value"));
        assert!(!line.to_ascii_lowercase().contains("cookie"));
        let decoded = decode_history_entry(&line).expect("decode");
        assert_eq!(decoded.source_url, "https://example.com/watch?v=abc");
        assert_eq!(decoded.title.as_deref(), Some("テスト動画"));
        assert_eq!(decoded.status, HistoryStatus::Completed);
    }

    #[test]
    fn appends_and_loads_skipping_broken_lines() {
        let path = temp_history_path("broken");
        let _ = std::fs::remove_file(&path);
        append_history_entry(&path, &entry()).expect("append first");
        // 壊れた行と空行を混ぜる。
        let mut file = OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open for corruption");
        writeln!(file, "{{broken json").expect("write broken line");
        writeln!(file).expect("write blank line");
        drop(file);
        append_history_entry(&path, &entry()).expect("append second");

        let load = load_history(&path).expect("load");
        assert_eq!(load.entries.len(), 2);
        assert_eq!(load.skipped_lines, 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn oversize_line_is_skipped_and_following_lines_survive() {
        let path = temp_history_path("oversize-line");
        let _ = std::fs::remove_file(&path);
        append_history_entry(&path, &entry()).expect("append first");
        let mut file = OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open for oversize line");
        writeln!(file, "{}", "a".repeat(MAX_HISTORY_LINE_BYTES + 1)).expect("write oversize line");
        drop(file);
        append_history_entry(&path, &entry()).expect("append second");

        let load = load_history(&path).expect("load");
        assert_eq!(load.entries.len(), 2);
        assert_eq!(load.skipped_lines, 1);
        assert!(load.truncated);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn keeps_only_newest_entries_over_limit() {
        let path = temp_history_path("many-entries");
        let _ = std::fs::remove_file(&path);
        let line = encode_history_entry(&entry()).expect("encode");
        let mut text = String::new();
        for _ in 0..MAX_HISTORY_ENTRIES + 3 {
            text.push_str(&line);
            text.push('\n');
        }
        std::fs::write(&path, text).expect("write many entries");
        let load = load_history(&path).expect("load");
        assert_eq!(load.entries.len(), MAX_HISTORY_ENTRIES);
        assert!(load.truncated);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missing_history_file_is_empty() {
        let path = temp_history_path("missing");
        let _ = std::fs::remove_file(&path);
        let load = load_history(&path).expect("missing file is empty history");
        assert_eq!(load.entries.len(), 0);
        assert_eq!(load.skipped_lines, 0);
    }

    #[test]
    fn append_creates_parent_directories() {
        let dir = temp_history_path("nested-dir");
        let path = dir.join("history.jsonl");
        let _ = std::fs::remove_dir_all(&dir);
        append_history_entry(&path, &entry()).expect("append with parent creation");
        assert_eq!(load_history(&path).expect("load").entries.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitizes_urls_for_history() {
        assert_eq!(
            sanitize_url_for_history(
                "https://user:pass@example.com/watch?v=abc&sig=xyz&list=PL1#t=10"
            ),
            "https://example.com/watch?v=abc&list=PL1"
        );
        assert_eq!(
            sanitize_url_for_history("https://example.com/video?expires=123&auth_token=abc"),
            "https://example.com/video"
        );
        assert_eq!(
            sanitize_url_for_history("https://example.com/plain"),
            "https://example.com/plain"
        );
        // CloudFront署名付きURLのPolicy / Signature / Key-Pair-Idを落とす。
        assert_eq!(
            sanitize_url_for_history(
                "https://cdn.example.com/movie.mp4?v=1&Policy=abc&Signature=def&Key-Pair-Id=GHI"
            ),
            "https://cdn.example.com/movie.mp4?v=1"
        );
        // Google署名付きURLのGoogleAccessId / Expires / Signatureを落とす。
        assert_eq!(
            sanitize_url_for_history(
                "https://storage.example.com/movie.mp4?GoogleAccessId=a@b&Expires=123&Signature=xyz&x=1"
            ),
            "https://storage.example.com/movie.mp4?x=1"
        );
        // AWS署名付きURLのX-Amz-*を落とす。
        assert_eq!(
            sanitize_url_for_history(
                "https://s3.example.com/movie.mp4?X-Amz-Credential=abc&X-Amz-Signature=def&X-Amz-Expires=60"
            ),
            "https://s3.example.com/movie.mp4"
        );
    }

    #[test]
    fn formats_unix_seconds() {
        assert_eq!(format_unix_seconds_utc(0), "1970-01-01 00:00:00 UTC");
        // 2026-12-24 00:00:00 UTC
        assert_eq!(
            format_unix_seconds_utc(1_798_070_400),
            "2026-12-24 00:00:00 UTC"
        );
    }
}
