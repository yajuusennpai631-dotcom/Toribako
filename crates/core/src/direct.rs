//! すずめ便（Suzumebin）: Toribako専用の高速ダウンロードエンジン。
//!
//! 開発者とClaudeの試作rdl（直接リンクの複数接続分割ダウンロード）を土台に、
//! Toribakoのコアへ合わせて書き直し、再開・リトライ・一時停止・速度制限・
//! SHA-256確認を足した。表示名は「すずめ便（Suzumebin）」で、
//! アイコンの雀が再生マークを運ぶイメージに由来する。
//! コード内のモジュール名は中立な `direct` のままにしている。
//!
//! yt-dlpの置き換えではない。抽出・形式選択・字幕・結合はyt-dlp側の仕事で、
//! ここは「直接URLが分かっているファイル」を速く安全に取得する部品である。
//! 将来はHLS/DASHのフラグメント並列取得や、yt-dlpが返した直接URLの取得経路、
//! 接続数の自動調整を足す候補がある（PLAN.md参照）。
//!
//! ## 安全確認
//!
//! - http / https のみ。URL内の認証情報（user:pass@）は受け付けない
//! - プライベート・ループバック・リンクローカル等の接続先は既定で拒否する。
//!   ホスト名は名前解決した全アドレスを確認し、リダイレクト先も同じ確認を通す。
//!   テスト用の明示的な許可スイッチ（`allow_private_addresses`）がある。
//!   なお名前解決と実際の接続の間にDNSが書き換わる攻撃（DNSリバインディング）は、
//!   解決済みアドレスへ直接つなぐ方式にしない限り完全には防げない。残件として記録する
//! - エラー文にはURLの認証情報や署名らしいクエリを出さない
//! - 保存先は指定フォルダの中に閉じ、既存ファイルは上書きしない
//!
//! ## `.part` と状態ファイルの扱い
//!
//! ダウンロード中は `<名前>.part` へ書き、完了後に本来の名前へ変える。
//! あわせて `<名前>.part.json` へ再開用の状態を保存する。状態ファイルには
//! 署名付きURLや認証情報を平文で残さない。残すのは、クエリと認証情報を除いた
//! 接続先（スキーム・ホスト・ポート・パス）のSHA-256指紋、全体サイズ、
//! セグメントの大きさと完了状況、ETag / Last-Modifiedだけである。
//! 再開時は呼び出し側がURLをもう一度渡す（署名が新しくなっていてもよい）。
//! 指紋・サイズ・ETagが合わない場合は、混ぜて壊さないため再開を拒否する。
//!
//! - 成功: `.part` を本来の名前へ変え、状態ファイルを消す
//! - キャンセル（利用者の操作）: `.part` と状態ファイルを消す
//! - 時間切れ・失敗（切断など）: `.part` と状態ファイルを残し、
//!   次回同じ保存先で再開できる。時間切れはキャンセルと区別する
//! - SHA-256不一致: 壊れた再開を避けるため `.part` と状態ファイルを消す
//! - Range非対応サーバーでは単一取得になり、失敗時の再開は最初からやり直す

use crate::page::{find_media, find_title};
use crate::settings::{effective_connections, DEFAULT_MAX_DOWNLOAD_BYTES};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use url::Url;

/// 状態ファイルの形式の版。
const STATE_VERSION: u32 = 1;
/// ページ探索で読むHTMLの上限（バイト）。
const MAX_PAGE_BYTES: u64 = 2 * 1024 * 1024;
const COPY_BUFFER_BYTES: usize = 64 * 1024;
/// 分割取得のセグメント数の上限。異常な全体サイズや壊れた状態ファイルで
/// 無制限に確保しないための上限である。
const MAX_SEGMENTS: usize = 65_536;
/// 再開状態ファイルとして読み込む上限（バイト）。
const MAX_STATE_BYTES: u64 = 4 * 1024 * 1024;

/// ダウンロードの操作ハンドル。キャンセルと一時停止を外から指示する。
#[derive(Debug, Default)]
pub struct DirectControl {
    cancelled: AtomicBool,
    paused: AtomicBool,
    /// 時間切れで止めたかどうか。利用者のキャンセルと区別し、
    /// `.part` を残して再試行・再開できるようにするため。
    timed_out: AtomicBool,
}

impl DirectControl {
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// キャンセルする。`.part` と状態ファイルは消える。
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// 時間切れで止める。キャンセルとは区別され、
    /// `.part` と状態ファイルは再開用に残る。
    pub fn cancel_for_timeout(&self) {
        self.timed_out.store(true, Ordering::SeqCst);
        self.cancelled.store(true, Ordering::SeqCst);
    }

    #[must_use]
    pub fn is_timed_out(&self) -> bool {
        self.timed_out.load(Ordering::SeqCst)
    }

    /// 一時停止する。読み取りを止めて待つ。状態ファイルは残るため、
    /// アプリが終了しても次回同じ保存先で再開できる。
    pub fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
    }

    /// 一時停止を解く。
    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    fn wait_while_paused(&self) -> Result<(), DirectError> {
        while self.paused.load(Ordering::SeqCst) {
            if self.is_cancelled() {
                return Err(self.cancel_error());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if self.is_cancelled() {
            return Err(self.cancel_error());
        }
        Ok(())
    }

    /// キャンセル理由を、利用者の操作か時間切れかで分けて返す。
    fn cancel_error(&self) -> DirectError {
        if self.is_timed_out() {
            DirectError::TimedOut
        } else {
            DirectError::Cancelled
        }
    }

    fn sleep_interruptible(&self, duration: Duration) -> Result<(), DirectError> {
        let deadline = Instant::now() + duration;
        loop {
            self.wait_while_paused()?;
            let now = Instant::now();
            if now >= deadline {
                return Ok(());
            }
            std::thread::sleep((deadline - now).min(Duration::from_millis(50)));
        }
    }
}

/// 直接取得の設定。
#[derive(Debug, Clone)]
pub struct DirectDownloadOptions {
    /// 接続数（1〜16）。同時ダウンロード数との掛け算で合計16接続までに調整される。
    pub connections: usize,
    /// 同時に走っているダウンロード数。接続数の合計上限の計算に使う。
    pub concurrent_downloads: usize,
    /// プライベート・ループバック等の接続先を許可するか。テスト用。
    pub allow_private_addresses: bool,
    /// セグメントごとの再試行回数（最初の試行を除く）。
    pub max_retries: u32,
    /// 再試行の最初の待ち時間。試行ごとに2倍になり、最大5秒。
    pub retry_backoff: Duration,
    /// 速度制限（バイト/秒）。Noneなら無制限。
    pub max_bytes_per_second: Option<u64>,
    /// 完了時に確認するSHA-256（16進64文字）。Noneなら確認しない。
    pub expected_sha256: Option<String>,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    /// 操作全体の期限。Noneなら全体期限なし（ダウンロード本体の既定）。
    /// ページ探索・候補確認・小さい応答の取得では、呼び出し側が
    /// 指定しなくても短い期限が入る。期限を過ぎるとTimedOutになる。
    pub overall_timeout: Option<Duration>,
    /// 送ってよい追加ヘッダー（User-Agent等）。認証情報系は拒否する。
    /// メモリ上だけに置き、保存・ログ出力はしない。
    pub extra_headers: Vec<(String, String)>,
    /// 接続先ホストの許可リスト。指定時はこのホスト以外へ接続しない
    /// （リダイレクト先も含む）。アプリ更新のGitHub限定取得で使う。
    /// 指定時はあわせて、httpsのみ・ポート指定なし・認証情報なしを
    /// 厳格に確認する（httpへの降格やポート付きリダイレクトを拒否する）。
    pub allowed_hosts: Option<Vec<String>>,
    /// 取得する1ファイルの大きさ上限（バイト）。
    /// 全体サイズがこれを超える場合は、確保や書き込みの前に失敗する。
    /// 既定は `DEFAULT_MAX_DOWNLOAD_BYTES`。Noneは上限なし（呼び出し側が
    /// 明示した場合だけ。アプリ更新では更新APK用の上限を渡す）。
    pub max_total_bytes: Option<u64>,
}

impl Default for DirectDownloadOptions {
    fn default() -> Self {
        Self {
            connections: 4,
            concurrent_downloads: 1,
            allow_private_addresses: false,
            max_retries: 3,
            retry_backoff: Duration::from_millis(200),
            max_bytes_per_second: None,
            expected_sha256: None,
            connect_timeout: Duration::from_secs(20),
            read_timeout: Duration::from_secs(60),
            overall_timeout: None,
            extra_headers: Vec::new(),
            allowed_hosts: None,
            max_total_bytes: Some(DEFAULT_MAX_DOWNLOAD_BYTES),
        }
    }
}

impl DirectDownloadOptions {
    fn validated(&self) -> Result<Self, DirectError> {
        if !(1..=16).contains(&self.connections) {
            return Err(DirectError::message(format!(
                "接続数は1〜16にしてください: {}",
                self.connections
            )));
        }
        if let Some(expected) = &self.expected_sha256 {
            let valid = expected.len() == 64 && expected.chars().all(|c| c.is_ascii_hexdigit());
            if !valid {
                return Err(DirectError::message(
                    "SHA-256は16進64文字で指定してください",
                ));
            }
        }
        for (name, value) in &self.extra_headers {
            let name_ok = !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            let forbidden = matches!(
                name.to_ascii_lowercase().as_str(),
                "authorization" | "cookie" | "proxy-authorization" | "host"
            );
            if !name_ok || forbidden || value.chars().any(char::is_control) {
                return Err(DirectError::message(
                    "追加ヘッダーが正しくないため取得できません",
                ));
            }
        }
        if self.max_total_bytes == Some(0) {
            return Err(DirectError::message(
                "ダウンロード量の上限は1バイト以上にしてください",
            ));
        }
        let mut options = self.clone();
        options.connections = effective_connections(self.connections, self.concurrent_downloads);
        if options.max_bytes_per_second == Some(0) {
            options.max_bytes_per_second = None;
        }
        Ok(options)
    }
}

/// 進捗の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectProgressStatus {
    Running,
    Paused,
}

/// 進捗通知。速度と残り時間は直近の取得量からの推定。
#[derive(Debug, Clone, PartialEq)]
pub struct DirectProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bytes_per_second: Option<u64>,
    pub eta_seconds: Option<u64>,
    pub status: DirectProgressStatus,
    /// 実際に使っている接続数（単一取得では1）。
    pub connections: usize,
}

/// 完了結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectDownloadResult {
    pub path: PathBuf,
    pub bytes: u64,
    /// 取得したファイルのSHA-256（16進小文字）。
    pub sha256: String,
}

/// 直接取得のエラー。文面にURLの認証情報や署名らしいクエリは含めない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectError {
    Cancelled,
    /// 時間切れで止めた。利用者のキャンセルとは区別し、
    /// 失敗として再試行できる扱いにする。
    TimedOut,
    Message(String),
}

impl DirectError {
    fn message(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }
}

impl fmt::Display for DirectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => write!(f, "キャンセルしました"),
            Self::TimedOut => write!(f, "タイムアウトしたため、ダウンロードを止めました"),
            Self::Message(text) => write!(f, "{text}"),
        }
    }
}

impl std::error::Error for DirectError {}

type DirectResult<T> = Result<T, DirectError>;

/// 再開用の状態。署名付きURLや認証情報は含めない。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ResumeState {
    version: u32,
    /// クエリと認証情報を除いた接続先のSHA-256指紋。
    url_fingerprint: String,
    total_bytes: u64,
    segment_size: u64,
    completed_segments: Vec<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_modified: Option<String>,
}

fn url_fingerprint(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let port = url.port_or_known_default().unwrap_or_default();
    let identity = format!("{}://{}:{}{}", url.scheme(), host, port, url.path());
    hex_digest(&Sha256::digest(identity.as_bytes()))
}

fn hex_digest(bytes: &[u8]) -> String {
    use fmt::Write as _;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn sha256_file(path: &Path) -> DirectResult<String> {
    reject_symlink(path, "途中ファイル（.part）")?;
    let mut options = OpenOptions::new();
    options.read(true);
    let mut file = open_no_follow(path, &mut options)
        .map_err(|error| DirectError::message(format!("ファイルを開けません: {error}")))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| DirectError::message(format!("読み取りに失敗しました: {error}")))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_digest(&hasher.finalize()))
}

/// 公開アドレスとして接続してよいか。
fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_ipv4(ip),
        IpAddr::V6(ip) => is_public_ipv6(ip),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        // 100.64.0.0/10 共有アドレス空間
        || (octets[0] == 100 && (64..128).contains(&octets[1]))
        // 192.0.0.0/24、198.18.0.0/15（ベンチマーク）、240.0.0.0/4
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        || (octets[0] == 198 && (18..20).contains(&octets[1]))
        || octets[0] >= 240)
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(ipv4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(ipv4);
    }
    let segments = ip.segments();
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // fc00::/7 ユニークローカル
        || (segments[0] & 0xfe00) == 0xfc00
        // fe80::/10 リンクローカル
        || (segments[0] & 0xffc0) == 0xfe80
        // 2001:db8::/32 ドキュメント用
        || (segments[0] == 0x2001 && segments[1] == 0x0db8))
}

/// 接続先の安全確認。確認済みホストは1回のダウンロード内で覚えておく。
struct DestinationGuard {
    allow_private_addresses: bool,
    allowed_hosts: Option<HashSet<String>>,
    checked_hosts: Mutex<HashSet<String>>,
}

impl DestinationGuard {
    fn new(allow_private_addresses: bool, allowed_hosts: Option<&[String]>) -> Self {
        Self {
            allow_private_addresses,
            allowed_hosts: allowed_hosts
                .map(|hosts| hosts.iter().map(|host| host.to_ascii_lowercase()).collect()),
            checked_hosts: Mutex::new(HashSet::new()),
        }
    }

    fn validate(&self, url: &Url) -> DirectResult<()> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(DirectError::message("httpまたはhttpsのURLだけ取得できます"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(DirectError::message("認証情報を含むURLは取得できません"));
        }
        let Some(host) = url.host() else {
            return Err(DirectError::message("URLに接続先がありません"));
        };
        if let Some(allowed) = &self.allowed_hosts {
            // 許可リスト指定時（アプリ更新等）は厳格に確認する。
            // リダイレクト先もこの確認を通るため、httpへの降格、
            // ポート付き、認証情報付きの移動先はここで止まる。
            if url.scheme() != "https" {
                return Err(DirectError::message(
                    "許可されていない接続先のため取得できません（httpsのみ）",
                ));
            }
            if url.port().is_some() {
                return Err(DirectError::message(
                    "許可されていない接続先のため取得できません（ポート指定不可）",
                ));
            }
            if !url.username().is_empty() || url.password().is_some() {
                return Err(DirectError::message("認証情報を含むURLは取得できません"));
            }
            let host_name = url.host_str().unwrap_or_default().to_ascii_lowercase();
            if !allowed.contains(&host_name) {
                return Err(DirectError::message(
                    "許可されていない接続先のため取得できません",
                ));
            }
        }
        if self.allow_private_addresses {
            return Ok(());
        }
        match host {
            url::Host::Ipv4(ip) => {
                if is_public_ipv4(ip) {
                    Ok(())
                } else {
                    Err(private_destination_error())
                }
            }
            url::Host::Ipv6(ip) => {
                if is_public_ipv6(ip) {
                    Ok(())
                } else {
                    Err(private_destination_error())
                }
            }
            url::Host::Domain(domain) => {
                let domain = domain.to_ascii_lowercase();
                if domain == "localhost"
                    || [".localhost", ".local", ".internal", ".home.arpa"]
                        .iter()
                        .any(|suffix| domain.ends_with(suffix))
                {
                    return Err(private_destination_error());
                }
                let port = url.port_or_known_default().unwrap_or(80);
                let key = format!("{domain}:{port}");
                {
                    let checked = self
                        .checked_hosts
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if checked.contains(&key) {
                        return Ok(());
                    }
                }
                let addresses: Vec<IpAddr> = (domain.as_str(), port)
                    .to_socket_addrs()
                    .map_err(|_| DirectError::message("接続先の名前解決に失敗しました"))?
                    .map(|address| address.ip())
                    .collect();
                if addresses.is_empty() {
                    return Err(DirectError::message("接続先の名前解決に失敗しました"));
                }
                if addresses.iter().any(|ip| !is_public_ip(*ip)) {
                    return Err(private_destination_error());
                }
                self.checked_hosts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(key);
                Ok(())
            }
        }
    }
}

fn private_destination_error() -> DirectError {
    DirectError::message("プライベート・ループバック等の接続先への取得は既定で拒否しています")
}

/// 絶対URL文字列に明示的なポート指定があるか。
/// `Url` は既定ポート（httpsの443等）を正規化して消すため、
/// 許可リスト取得では元の文字列でも確認し、`:443` のような
/// 明示指定も受け付けない。
fn raw_url_has_explicit_port(text: &str) -> bool {
    let Some((_, rest)) = text.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if let Some(rest) = host_port.strip_prefix('[') {
        // IPv6リテラル: ] の後に :ポート があれば明示指定。
        return rest
            .split_once(']')
            .is_some_and(|(_, after)| after.starts_with(':'));
    }
    host_port.contains(':')
}

impl DestinationGuard {
    /// 許可リスト取得かどうか。
    fn strict(&self) -> bool {
        self.allowed_hosts.is_some()
    }

    /// 元のURL文字列に対する厳格確認（明示ポートの拒否）。
    fn validate_raw(&self, text: &str) -> DirectResult<()> {
        if self.strict() && raw_url_has_explicit_port(text) {
            return Err(DirectError::message(
                "許可されていない接続先のため取得できません（ポート指定不可）",
            ));
        }
        Ok(())
    }
}

/// URL文字列を解析し、接続先の安全確認を通す。
fn parse_and_validate(text: &str, guard: &DestinationGuard) -> DirectResult<Url> {
    guard.validate_raw(text)?;
    let url = Url::parse(text).map_err(|_| DirectError::message("URLの形式が正しくありません"))?;
    guard.validate(&url)?;
    Ok(url)
}

/// 速度制限。複数接続で共有する。
struct RateLimiter {
    limit_bytes_per_second: Option<u64>,
    next_available: Mutex<Instant>,
}

impl RateLimiter {
    fn new(limit_bytes_per_second: Option<u64>) -> Self {
        Self {
            limit_bytes_per_second,
            next_available: Mutex::new(Instant::now()),
        }
    }

    #[allow(clippy::cast_precision_loss)] // 速度制限の近似計算のため
    fn wait(&self, bytes: usize, control: &DirectControl) -> DirectResult<()> {
        let Some(limit) = self.limit_bytes_per_second else {
            return Ok(());
        };
        if limit == 0 || bytes == 0 {
            return Ok(());
        }
        let duration = Duration::from_secs_f64(bytes as f64 / limit as f64);
        let wait_until = {
            let mut next = self
                .next_available
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let start = (*next).max(Instant::now());
            *next = start + duration;
            start
        };
        let now = Instant::now();
        if wait_until > now {
            control.sleep_interruptible(wait_until - now)?;
        }
        Ok(())
    }
}

struct HttpClient {
    agent: ureq::Agent,
    guard: DestinationGuard,
    extra_headers: Vec<(String, String)>,
    /// 操作全体の期限。リダイレクトのたびと本文読み取りの合間に確認する。
    deadline: Option<Instant>,
}

struct FetchedResponse {
    response: ureq::Response,
    final_url: Url,
}

impl HttpClient {
    fn new(options: &DirectDownloadOptions) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(options.connect_timeout)
            .timeout_read(options.read_timeout)
            .redirects(0)
            .user_agent(concat!(
                "Toribako/",
                env!("CARGO_PKG_VERSION"),
                " (Suzumebin direct downloader)"
            ))
            .build();
        Self {
            agent,
            guard: DestinationGuard::new(
                options.allow_private_addresses,
                options.allowed_hosts.as_deref(),
            ),
            extra_headers: options.extra_headers.clone(),
            deadline: options
                .overall_timeout
                .map(|timeout| Instant::now() + timeout),
        }
    }

    /// キャンセル・一時停止・全体期限を確認する。
    /// 一時停止中でも全体期限は進む（探索や小さい取得で
    /// 一時停止のまま無期限に止まらないため）。
    fn check(&self, control: &DirectControl) -> DirectResult<()> {
        loop {
            if control.is_cancelled() {
                return Err(control.cancel_error());
            }
            if self
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                return Err(DirectError::TimedOut);
            }
            if !control.is_paused() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// リダイレクトを手でたどり、移動先ごとに安全確認を通す。
    fn get(
        &self,
        url: &Url,
        range: Option<(u64, u64)>,
        control: &DirectControl,
    ) -> DirectResult<FetchedResponse> {
        let mut current = url.clone();
        for _ in 0..=5 {
            self.check(control)?;
            self.guard.validate(&current)?;
            let mut request = self.agent.get(current.as_str());
            for (name, value) in &self.extra_headers {
                request = request.set(name, value);
            }
            if let Some((start, end)) = range {
                request = request.set("Range", &format!("bytes={start}-{end}"));
            }
            match request.call() {
                Ok(response) => {
                    self.check(control)?;
                    let status = response.status();
                    if matches!(status, 301 | 302 | 303 | 307 | 308) {
                        let Some(location) = response.header("Location") else {
                            return Err(DirectError::message("リダイレクト先が示されていません"));
                        };
                        // リダイレクト先も、元の文字列と解析後の両方で確認する。
                        self.guard.validate_raw(location)?;
                        let next = current.join(location).map_err(|_| {
                            DirectError::message("リダイレクト先のURLが正しくありません")
                        })?;
                        self.guard.validate(&next)?;
                        current = next;
                        continue;
                    }
                    return Ok(FetchedResponse {
                        response,
                        final_url: current,
                    });
                }
                Err(ureq::Error::Status(status, _)) => {
                    return Err(DirectError::message(format!(
                        "サーバーがエラー（HTTP {status}）を返しました"
                    )));
                }
                Err(ureq::Error::Transport(transport)) => {
                    return Err(DirectError::message(format!(
                        "接続に失敗しました（{:?}）",
                        transport.kind()
                    )));
                }
            }
        }
        Err(DirectError::message("リダイレクトが多すぎます"))
    }
}

fn header_text(response: &ureq::Response, name: &str) -> Option<String> {
    response
        .header(name)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// 保存ファイル名の確認。フォルダの外へ出る名前を受け付けない。
#[allow(clippy::case_sensitive_file_extension_comparisons)] // 小文字化済みの名前で比較するため
fn validate_file_name(file_name: &str) -> DirectResult<()> {
    let lower = file_name.to_ascii_lowercase();
    let invalid = file_name.is_empty()
        || file_name == "."
        || file_name == ".."
        || file_name.len() > 200
        || lower.ends_with(".part")
        || lower.ends_with(".part.json")
        || file_name
            .chars()
            .any(|c| matches!(c, '/' | '\\') || c.is_control());
    if invalid {
        return Err(DirectError::message(format!(
            "保存ファイル名が正しくありません: {file_name}"
        )));
    }
    Ok(())
}

/// URLのパス末尾から保存ファイル名の候補を作る。
#[must_use]
pub fn suggested_file_name(url_text: &str) -> Option<String> {
    let url = Url::parse(url_text).ok()?;
    let segment = url.path_segments()?.next_back()?;
    if segment.is_empty() {
        return None;
    }
    let decoded = percent_decode(segment);
    let sanitized: String = decoded
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    if validate_file_name(&sanitized).is_ok() {
        Some(sanitized)
    } else {
        None
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let decoded_byte = if bytes[index] == b'%' && index + 2 < bytes.len() {
            u8::from_str_radix(&text[index + 1..index + 3], 16).ok()
        } else {
            None
        };
        if let Some(value) = decoded_byte {
            decoded.push(value);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

struct ProbeResult {
    final_url: Url,
    /// Range対応なら全体サイズ。非対応ならNone。
    ranged_total: Option<u64>,
    /// Content-Lengthが分かればその値。
    content_length: Option<u64>,
    etag: Option<String>,
    last_modified: Option<String>,
    content_type: Option<String>,
}

fn probe(client: &HttpClient, url: &Url, control: &DirectControl) -> DirectResult<ProbeResult> {
    match client.get(url, Some((0, 0)), control) {
        Ok(fetched) => {
            let response = fetched.response;
            let content_type = header_text(&response, "Content-Type");
            let etag = header_text(&response, "ETag");
            let last_modified = header_text(&response, "Last-Modified");
            let content_length = header_text(&response, "Content-Length")
                .and_then(|value| value.parse::<u64>().ok());
            if response.status() == 206 {
                let total = header_text(&response, "Content-Range")
                    .and_then(|value| parse_content_range_total(&value));
                return Ok(ProbeResult {
                    final_url: fetched.final_url,
                    ranged_total: total,
                    content_length,
                    etag,
                    last_modified,
                    content_type,
                });
            }
            Ok(ProbeResult {
                final_url: fetched.final_url,
                ranged_total: None,
                content_length,
                etag,
                last_modified,
                content_type,
            })
        }
        Err(DirectError::Message(text)) if text.contains("HTTP 416") => {
            // 空ファイルなど、範囲が取れない場合。単一取得へ回す。
            Ok(ProbeResult {
                final_url: url.clone(),
                ranged_total: None,
                content_length: None,
                etag: None,
                last_modified: None,
                content_type: None,
            })
        }
        Err(error) => Err(error),
    }
}

/// `bytes 0-0/12345` から全体サイズを取り出す。
fn parse_content_range_total(value: &str) -> Option<u64> {
    let total = value.rsplit('/').next()?.trim();
    if total == "*" {
        return None;
    }
    total.parse().ok()
}

/// `bytes 100-199/12345` が期待する範囲と一致するか。
fn content_range_matches(value: &str, start: u64, end: u64) -> bool {
    let Some(range) = value.strip_prefix("bytes ") else {
        return false;
    };
    let Some((bounds, _total)) = range.split_once('/') else {
        return false;
    };
    let Some((actual_start, actual_end)) = bounds.split_once('-') else {
        return false;
    };
    actual_start.trim().parse::<u64>().ok() == Some(start)
        && actual_end.trim().parse::<u64>().ok() == Some(end)
}

#[allow(clippy::struct_field_names)] // 保存先3種の区別を名前で明示するため
struct DownloadPaths {
    final_path: PathBuf,
    part_path: PathBuf,
    state_path: PathBuf,
}

/// パスがシンボリックリンクなら拒否する。
/// `.part` や状態ファイルがリンクだと、保存先フォルダの外へ
/// 書いてしまうため、開く前に必ず確認する。
fn reject_symlink(path: &Path, label: &str) -> DirectResult<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(DirectError::message(format!(
            "{label}がシンボリックリンクのため開始できません。手動で消してからやり直してください"
        ))),
        _ => Ok(()),
    }
}

/// リンクを辿らずにファイルを開く（Unixでは `O_NOFOLLOW`）。
/// 確認と開く操作の間にリンクへ差し替えられても、外へ書かない。
fn open_no_follow(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NOFOLLOWの値はOSごとに違う。
        #[cfg(any(target_os = "linux", target_os = "android"))]
        const O_NOFOLLOW: i32 = 0o400_000;
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        const O_NOFOLLOW: i32 = 0x0100;
        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios"
        )))]
        const O_NOFOLLOW: i32 = 0;
        options.custom_flags(O_NOFOLLOW);
    }
    options.open(path)
}

/// `.part` を新規作成または切り捨てて開く。リンクなら拒否する。
fn create_part_file(path: &Path) -> DirectResult<File> {
    reject_symlink(path, "途中ファイル（.part）")?;
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    open_no_follow(path, &mut options)
        .map_err(|error| DirectError::message(format!("一時ファイルを作れません: {error}")))
}

/// 既存の `.part` を書き込み用に開く（再開・セグメント書き込み用）。
fn open_part_file(path: &Path) -> DirectResult<File> {
    reject_symlink(path, "途中ファイル（.part）")?;
    let mut options = OpenOptions::new();
    options.write(true);
    open_no_follow(path, &mut options)
        .map_err(|error| DirectError::message(format!("一時ファイルを開けません: {error}")))
}

fn prepare_paths(output_dir: &Path, file_name: &str) -> DirectResult<DownloadPaths> {
    validate_file_name(file_name)?;
    fs::create_dir_all(output_dir)
        .map_err(|error| DirectError::message(format!("保存先フォルダを作れません: {error}")))?;
    let canonical_dir = fs::canonicalize(output_dir).map_err(|error| {
        DirectError::message(format!("保存先フォルダを確認できません: {error}"))
    })?;
    let final_path = canonical_dir.join(file_name);
    // ファイル名は単一要素に制限済みだが、念のため親が保存先と一致するか確かめる。
    if final_path.parent() != Some(canonical_dir.as_path()) {
        return Err(DirectError::message("保存先が指定フォルダの外です"));
    }
    // 壊れたシンボリックリンクは exists() がfalseになるため、
    // リンクそのものも含めて確認する。
    reject_symlink(&final_path, "保存先ファイル")?;
    if final_path.exists() {
        return Err(DirectError::message(format!(
            "{file_name} はすでに存在します。上書きしません"
        )));
    }
    let part_path = canonical_dir.join(format!("{file_name}.part"));
    let state_path = canonical_dir.join(format!("{file_name}.part.json"));
    reject_symlink(&part_path, "途中ファイル（.part）")?;
    reject_symlink(&state_path, "再開状態ファイル")?;
    Ok(DownloadPaths {
        final_path,
        part_path,
        state_path,
    })
}

fn write_state(path: &Path, state: &ResumeState) -> DirectResult<()> {
    let text = serde_json::to_string(state)
        .map_err(|error| DirectError::message(format!("再開状態を保存できません: {error}")))?;
    reject_symlink(path, "再開状態ファイル")?;
    let tmp_path = path.with_extension("json.tmp");
    // .tmpがリンクだと保存先の外へ書いてしまうため、辿らずに開く。
    reject_symlink(&tmp_path, "再開状態の一時ファイル")?;
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    let mut file = open_no_follow(&tmp_path, &mut options)
        .map_err(|error| DirectError::message(format!("再開状態を保存できません: {error}")))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_data())
        .map_err(|error| DirectError::message(format!("再開状態を保存できません: {error}")))?;
    drop(file);
    fs::rename(&tmp_path, path)
        .map_err(|error| DirectError::message(format!("再開状態を保存できません: {error}")))
}

fn read_state(path: &Path) -> DirectResult<Option<ResumeState>> {
    reject_symlink(path, "再開状態ファイル")?;
    if let Ok(metadata) = fs::metadata(path) {
        if metadata.len() > MAX_STATE_BYTES {
            return Err(DirectError::message(
                "再開状態ファイルが大きすぎます。手動で消してからやり直してください",
            ));
        }
    }
    match fs::read_to_string(path) {
        Ok(text) => {
            let state: ResumeState = serde_json::from_str(&text).map_err(|_| {
                DirectError::message(
                    "再開状態ファイルが壊れています。手動で消してからやり直してください",
                )
            })?;
            if state.version != STATE_VERSION {
                return Err(DirectError::message(
                    "再開状態ファイルの版が未対応です。手動で消してからやり直してください",
                ));
            }
            Ok(Some(state))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(DirectError::message(format!(
            "再開状態を読めません: {error}"
        ))),
    }
}

fn remove_part_and_state(paths: &DownloadPaths) {
    let _ = fs::remove_file(&paths.part_path);
    let _ = fs::remove_file(&paths.state_path);
}

/// 進捗を一定間隔で通知しながら、作業スレッドの完了を待つ。
struct ProgressReporter {
    downloaded: Arc<AtomicU64>,
    total: Option<u64>,
    connections: usize,
    last_bytes: u64,
    last_time: Instant,
    speed: Option<f64>,
}

impl ProgressReporter {
    fn new(downloaded: Arc<AtomicU64>, total: Option<u64>, connections: usize) -> Self {
        Self {
            last_bytes: downloaded.load(Ordering::Relaxed),
            downloaded,
            total,
            connections,
            last_time: Instant::now(),
            speed: None,
        }
    }

    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )] // 速度と残り時間の推定表示のため
    fn report(&mut self, control: &DirectControl, on_progress: &mut dyn FnMut(DirectProgress)) {
        let bytes = self.downloaded.load(Ordering::Relaxed);
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_time).as_secs_f64();
        if elapsed >= 0.2 {
            let instant_speed = bytes.saturating_sub(self.last_bytes) as f64 / elapsed;
            self.speed = Some(match self.speed {
                Some(previous) => previous * 0.6 + instant_speed * 0.4,
                None => instant_speed,
            });
            self.last_bytes = bytes;
            self.last_time = now;
        }
        let speed = self.speed.filter(|value| *value > 0.0);
        let eta = match (self.total, speed) {
            (Some(total), Some(speed)) if total > bytes => {
                Some(((total - bytes) as f64 / speed).ceil() as u64)
            }
            (Some(total), _) if total <= bytes => Some(0),
            _ => None,
        };
        on_progress(DirectProgress {
            downloaded_bytes: bytes,
            total_bytes: self.total,
            speed_bytes_per_second: speed.map(|value| value as u64),
            eta_seconds: eta,
            status: if control.is_paused() {
                DirectProgressStatus::Paused
            } else {
                DirectProgressStatus::Running
            },
            connections: self.connections,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn download_segment_once(
    client: &HttpClient,
    url: &Url,
    part_path: &Path,
    start: u64,
    end: u64,
    partial_bytes: &AtomicU64,
    limiter: &RateLimiter,
    control: &DirectControl,
) -> DirectResult<()> {
    let fetched = client.get(url, Some((start, end)), control)?;
    let response = fetched.response;
    let range_ok = response.status() == 206
        && header_text(&response, "Content-Range")
            .is_some_and(|value| content_range_matches(&value, start, end));
    if !range_ok {
        return Err(DirectError::message(
            "サーバーが指定した範囲を返しませんでした",
        ));
    }
    let mut file = open_part_file(part_path)?;
    file.seek(SeekFrom::Start(start))
        .map_err(|error| DirectError::message(format!("一時ファイルへ移動できません: {error}")))?;
    let expected = end - start + 1;
    let mut reader = response.into_reader().take(expected);
    let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
    let mut written = 0_u64;
    partial_bytes.store(0, Ordering::Relaxed);
    loop {
        client.check(control)?;
        let read = reader
            .read(&mut buffer)
            .map_err(|_| DirectError::message("途中で切断されました"))?;
        if read == 0 {
            break;
        }
        limiter.wait(read, control)?;
        file.write_all(&buffer[..read])
            .map_err(|error| DirectError::message(format!("一時ファイルへ書けません: {error}")))?;
        written += read as u64;
        partial_bytes.store(written, Ordering::Relaxed);
    }
    if written != expected {
        return Err(DirectError::message("途中で切断されました"));
    }
    file.sync_data().ok();
    Ok(())
}

fn is_retryable(error: &DirectError) -> bool {
    let DirectError::Message(text) = error else {
        return false;
    };
    let permanent_client_error =
        text.contains("HTTP 4") && !text.contains("HTTP 408") && !text.contains("HTTP 429");
    !permanent_client_error
        && !text.contains("プライベート")
        && !text.contains("認証情報")
        && !text.contains("httpまたはhttps")
}

#[allow(clippy::too_many_arguments)]
fn download_segment_with_retry(
    client: &HttpClient,
    url: &Url,
    part_path: &Path,
    start: u64,
    end: u64,
    partial_bytes: &AtomicU64,
    limiter: &RateLimiter,
    control: &DirectControl,
    options: &DirectDownloadOptions,
) -> DirectResult<()> {
    let mut attempt = 0_u32;
    loop {
        match download_segment_once(
            client,
            url,
            part_path,
            start,
            end,
            partial_bytes,
            limiter,
            control,
        ) {
            Ok(()) => return Ok(()),
            Err(error) => {
                if attempt >= options.max_retries || !is_retryable(&error) {
                    return Err(error);
                }
                attempt += 1;
                partial_bytes.store(0, Ordering::Relaxed);
                let backoff = options
                    .retry_backoff
                    .saturating_mul(1_u32 << attempt.min(5))
                    .min(Duration::from_secs(5));
                control.sleep_interruptible(backoff)?;
            }
        }
    }
}

fn segment_bounds(total: u64, segment_size: u64, index: usize) -> (u64, u64) {
    let start = index as u64 * segment_size;
    let end = (start + segment_size).min(total) - 1;
    (start, end)
}

fn choose_segment_size(total: u64, connections: usize) -> u64 {
    let target = total.div_ceil((connections * 4) as u64);
    let size = target.clamp(64 * 1024, 8 * 1024 * 1024);
    // セグメント数が上限を超えないよう、必要なら大きくする。
    size.max(total.div_ceil(MAX_SEGMENTS as u64)).max(1)
}

/// 全体サイズが上限を超えていないか。確保や書き込みの前に呼ぶ。
fn check_total_within_limit(total: u64, options: &DirectDownloadOptions) -> DirectResult<()> {
    if let Some(limit) = options.max_total_bytes {
        if total > limit {
            return Err(DirectError::message(format!(
                "ファイルが大きすぎるため取得しません（全体{total}バイト、上限{limit}バイト）"
            )));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn download_segmented(
    client: &HttpClient,
    url: &Url,
    paths: &DownloadPaths,
    probe_result: &ProbeResult,
    total: u64,
    options: &DirectDownloadOptions,
    control: &Arc<DirectControl>,
    on_progress: &mut dyn FnMut(DirectProgress),
) -> DirectResult<()> {
    check_total_within_limit(total, options)?;
    let fingerprint = url_fingerprint(url);
    let existing_state = read_state(&paths.state_path)?;
    let (segment_size, completed) = if let Some(state) = existing_state {
        // ETagが両方ある場合だけ比較する。
        let etag_matches = if let (Some(saved), Some(current)) = (&state.etag, &probe_result.etag) {
            saved == current
        } else {
            true
        };
        if state.url_fingerprint != fingerprint
            || state.total_bytes != total
            || !etag_matches
            || state.segment_size == 0
        {
            return Err(DirectError::message(
                    "前回の途中ファイルと接続先やサイズが合わないため再開できません。.partと状態ファイルを消してからやり直してください",
                ));
        }
        if !paths.part_path.exists() {
            return Err(DirectError::message(
                    "途中ファイルが見つからないため再開できません。状態ファイルを消してからやり直してください",
                ));
        }
        (state.segment_size, state.completed_segments)
    } else {
        if paths.part_path.exists() {
            return Err(DirectError::message(
                    "由来の分からない.partファイルがあるため開始できません。手動で消してからやり直してください",
                ));
        }
        let segment_size = choose_segment_size(total, options.connections);
        let count = usize::try_from(total.div_ceil(segment_size)).unwrap_or(usize::MAX);
        (segment_size, vec![false; count])
    };
    let segment_count = usize::try_from(total.div_ceil(segment_size)).unwrap_or(usize::MAX);
    if segment_count > MAX_SEGMENTS || completed.len() > MAX_SEGMENTS {
        return Err(DirectError::message(
            "全体サイズが大きすぎるため開始できません。途中ファイルと状態ファイルを消してからやり直してください",
        ));
    }
    let mut completed = completed;
    completed.resize(segment_count, false);

    reject_symlink(&paths.part_path, "途中ファイル（.part）")?;
    let mut part_options = OpenOptions::new();
    part_options.write(true).create(true).truncate(false);
    let file = open_no_follow(&paths.part_path, &mut part_options)
        .map_err(|error| DirectError::message(format!("一時ファイルを作れません: {error}")))?;
    file.set_len(total).map_err(|error| {
        DirectError::message(format!("一時ファイルの大きさを確保できません: {error}"))
    })?;
    drop(file);

    let state = Arc::new(Mutex::new(ResumeState {
        version: STATE_VERSION,
        url_fingerprint: fingerprint,
        total_bytes: total,
        segment_size,
        completed_segments: completed.clone(),
        etag: probe_result.etag.clone(),
        last_modified: probe_result.last_modified.clone(),
    }));
    {
        let state_guard = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        write_state(&paths.state_path, &state_guard)?;
    }

    let partials: Vec<AtomicU64> = (0..segment_count).map(|_| AtomicU64::new(0)).collect();
    let completed_bytes: u64 = completed
        .iter()
        .enumerate()
        .filter(|(_, done)| **done)
        .map(|(index, _)| {
            let (start, end) = segment_bounds(total, segment_size, index);
            end - start + 1
        })
        .sum();
    let downloaded = Arc::new(AtomicU64::new(completed_bytes));
    let next_segment = AtomicUsize::new(0);
    let limiter = RateLimiter::new(options.max_bytes_per_second);
    let workers = options.connections.min(segment_count).max(1);

    let result = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..workers {
            let downloaded = Arc::clone(&downloaded);
            let state = Arc::clone(&state);
            let partials = &partials;
            let next_segment = &next_segment;
            let completed = &completed;
            let limiter = &limiter;
            handles.push(scope.spawn(move || -> DirectResult<()> {
                loop {
                    client.check(control)?;
                    let index = next_segment.fetch_add(1, Ordering::SeqCst);
                    if index >= segment_count {
                        return Ok(());
                    }
                    if completed[index] {
                        continue;
                    }
                    let (start, end) = segment_bounds(total, segment_size, index);
                    download_segment_with_retry(
                        client,
                        url,
                        &paths.part_path,
                        start,
                        end,
                        &partials[index],
                        limiter,
                        control,
                        options,
                    )?;
                    downloaded.fetch_add(end - start + 1, Ordering::Relaxed);
                    partials[index].store(0, Ordering::Relaxed);
                    let mut state_guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state_guard.completed_segments[index] = true;
                    write_state(&paths.state_path, &state_guard)?;
                }
            }));
        }
        // 進捗表示用に、完了分へ取得中の分を足した値を別カウンタで通知する。
        let display = Arc::new(AtomicU64::new(completed_bytes));
        let mut reporter = ProgressReporter::new(Arc::clone(&display), Some(total), workers);
        while !handles
            .iter()
            .all(std::thread::ScopedJoinHandle::is_finished)
        {
            let in_flight: u64 = partials
                .iter()
                .map(|partial| partial.load(Ordering::Relaxed))
                .sum();
            display.store(
                downloaded
                    .load(Ordering::Relaxed)
                    .saturating_add(in_flight)
                    .min(total),
                Ordering::Relaxed,
            );
            reporter.report(control, on_progress);
            std::thread::sleep(Duration::from_millis(100));
        }
        display.store(
            downloaded.load(Ordering::Relaxed).min(total),
            Ordering::Relaxed,
        );
        reporter.report(control, on_progress);
        let mut first_error = None;
        for handle in handles {
            match handle.join() {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
                Err(_) => {
                    if first_error.is_none() {
                        first_error = Some(DirectError::message("内部エラーが発生しました"));
                    }
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    });
    result
}

fn download_single(
    client: &HttpClient,
    url: &Url,
    paths: &DownloadPaths,
    probe_result: &ProbeResult,
    options: &DirectDownloadOptions,
    control: &Arc<DirectControl>,
    on_progress: &mut dyn FnMut(DirectProgress),
) -> DirectResult<u64> {
    // Range非対応では再開できないため、途中ファイルは作り直す。
    let _ = fs::remove_file(&paths.state_path);
    let mut file = create_part_file(&paths.part_path)?;
    let downloaded = Arc::new(AtomicU64::new(0));
    let limiter = RateLimiter::new(options.max_bytes_per_second);
    let total = probe_result.content_length;

    let result = std::thread::scope(|scope| {
        let downloaded_worker = Arc::clone(&downloaded);
        let handle = scope.spawn(move || -> DirectResult<u64> {
            let fetched = client.get(url, None, control)?;
            let response = fetched.response;
            if response.status() != 200 {
                return Err(DirectError::message(format!(
                    "サーバーがエラー（HTTP {}）を返しました",
                    response.status()
                )));
            }
            let expected = header_text(&response, "Content-Length")
                .and_then(|value| value.parse::<u64>().ok());
            if let Some(expected) = expected {
                check_total_within_limit(expected, options)?;
            }
            let max_total_bytes = options.max_total_bytes;
            let mut reader = response.into_reader();
            let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
            let mut written = 0_u64;
            loop {
                client.check(control)?;
                let read = reader
                    .read(&mut buffer)
                    .map_err(|_| DirectError::message("途中で切断されました"))?;
                if read == 0 {
                    break;
                }
                limiter.wait(read, control)?;
                // 大きさが事前に分からない場合も、上限を超えたら止める。
                if max_total_bytes.is_some_and(|limit| written + read as u64 > limit) {
                    return Err(DirectError::message(format!(
                        "ファイルが大きすぎるため取得を止めました（上限{}バイト）",
                        max_total_bytes.unwrap_or_default()
                    )));
                }
                file.write_all(&buffer[..read]).map_err(|error| {
                    DirectError::message(format!("一時ファイルへ書けません: {error}"))
                })?;
                written += read as u64;
                downloaded_worker.store(written, Ordering::Relaxed);
            }
            if expected.is_some_and(|expected| written != expected) {
                return Err(DirectError::message("途中で切断されました"));
            }
            file.sync_data().ok();
            Ok(written)
        });
        let mut reporter = ProgressReporter::new(Arc::clone(&downloaded), total, 1);
        while !handle.is_finished() {
            reporter.report(control, on_progress);
            std::thread::sleep(Duration::from_millis(100));
        }
        reporter.report(control, on_progress);
        handle
            .join()
            .unwrap_or_else(|_| Err(DirectError::message("内部エラーが発生しました")))
    });
    result
}

/// 直接URLのファイルを、指定フォルダへ `file_name` で取得する。
///
/// 進捗は `on_progress` へ約100msごとに通知する。
/// キャンセルと一時停止は `control` から指示する。
pub fn download_direct(
    url_text: &str,
    output_dir: &Path,
    file_name: &str,
    options: &DirectDownloadOptions,
    control: &Arc<DirectControl>,
    on_progress: &mut dyn FnMut(DirectProgress),
) -> DirectResult<DirectDownloadResult> {
    let options = options.validated()?;
    let paths = prepare_paths(output_dir, file_name)?;
    let client = HttpClient::new(&options);
    let url = parse_and_validate(url_text, &client.guard)?;

    let outcome = (|| -> DirectResult<u64> {
        let probe_result = probe(&client, &url, control)?;
        // 異常に大きい全体サイズでは、確保や書き込みの前に止める。
        if let Some(total) = probe_result.ranged_total.or(probe_result.content_length) {
            check_total_within_limit(total, &options)?;
        }
        // リダイレクト後の最終URLで取得する。指紋は最終URLから作る。
        let final_url = probe_result.final_url.clone();
        match probe_result.ranged_total {
            Some(total) if total > 0 => {
                download_segmented(
                    &client,
                    &final_url,
                    &paths,
                    &probe_result,
                    total,
                    &options,
                    control,
                    on_progress,
                )?;
                Ok(total)
            }
            Some(_) => {
                // 空ファイル。
                create_part_file(&paths.part_path)?;
                Ok(0)
            }
            None => download_single(
                &client,
                &final_url,
                &paths,
                &probe_result,
                &options,
                control,
                on_progress,
            ),
        }
    })();

    let bytes = match outcome {
        Ok(bytes) => bytes,
        Err(DirectError::Cancelled) if control.is_timed_out() => {
            // 時間切れは失敗として扱い、.partと状態を残して
            // 再試行で続きから取得できるようにする。
            return Err(DirectError::TimedOut);
        }
        Err(DirectError::Cancelled) => {
            remove_part_and_state(&paths);
            return Err(DirectError::Cancelled);
        }
        Err(error) => {
            // 失敗時は.partと状態を残して再開できるようにする。
            return Err(error);
        }
    };

    let actual_size = fs::metadata(&paths.part_path)
        .map(|metadata| metadata.len())
        .unwrap_or_default();
    if actual_size != bytes {
        return Err(DirectError::message(
            "取得したファイルの大きさが一致しません",
        ));
    }
    let sha256 = sha256_file(&paths.part_path)?;
    if options
        .expected_sha256
        .as_ref()
        .is_some_and(|expected| !sha256.eq_ignore_ascii_case(expected))
    {
        remove_part_and_state(&paths);
        return Err(DirectError::message(
            "SHA-256が一致しませんでした。途中ファイルは消しました",
        ));
    }
    reject_symlink(&paths.part_path, "途中ファイル（.part）")?;
    reject_symlink(&paths.final_path, "保存先ファイル")?;
    if paths.final_path.exists() {
        return Err(DirectError::message(format!(
            "{file_name} はすでに存在します。上書きしません"
        )));
    }
    finalize_part_file(&paths.part_path, &paths.final_path)?;
    let _ = fs::remove_file(&paths.state_path);
    Ok(DirectDownloadResult {
        path: paths.final_path,
        bytes,
        sha256,
    })
}

/// .partを保存先ファイルへ移す。
///
/// ハードリンクが使える環境では「存在したら失敗」を保証できるが、
/// Androidのアプリ専用フォルダではハードリンクが権限エラーになる
/// 場合がある。その場合は同じフォルダ内のrenameへ、さらに失敗
/// すればコピー（新規作成のみ）へ切り替える。呼び出し側で保存先が
/// 存在しないことを確認済みであり、コピーでも上書きはしない。
fn finalize_part_file(part_path: &Path, final_path: &Path) -> DirectResult<()> {
    if fs::hard_link(part_path, final_path).is_ok() {
        let _ = fs::remove_file(part_path);
        return Ok(());
    }
    if fs::rename(part_path, final_path).is_ok() {
        return Ok(());
    }
    let mut source = fs::File::open(part_path)
        .map_err(|error| DirectError::message(format!("保存先へ移せません: {error}")))?;
    let mut destination = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(final_path)
        .map_err(|error| DirectError::message(format!("保存先へ移せません: {error}")))?;
    std::io::copy(&mut source, &mut destination)
        .map_err(|error| DirectError::message(format!("保存先へ移せません: {error}")))?;
    drop(destination);
    let _ = fs::remove_file(part_path);
    Ok(())
}

/// ページ探索の結果。候補URLには署名らしいクエリが含まれることがあるため、
/// 画面・履歴・ログへは出さず、エンジンのメモリ上だけに置くこと。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageExploration {
    /// ページタイトル（表示用）。
    pub title: Option<String>,
    /// メディア候補URL（メモリ上のみ）。
    pub candidates: Vec<String>,
}

/// 探索・候補確認・小さい応答の取得用に、全体期限と接続・読み取り
/// タイムアウトを短くする。呼び出し側が明示した値は、それより
/// 長くしない範囲で尊重する。
fn short_operation_options(
    options: &DirectDownloadOptions,
    overall: Duration,
) -> DirectDownloadOptions {
    let mut options = options.clone();
    options.overall_timeout = Some(
        options
            .overall_timeout
            .map_or(overall, |existing| existing.min(overall)),
    );
    options.connect_timeout = options.connect_timeout.min(Duration::from_secs(10));
    options.read_timeout = options.read_timeout.min(Duration::from_secs(10));
    options
}

/// 本文を小分けに読み、合間にキャンセルと全体期限を確認する。
/// `read_to_end` では、遅いサーバー相手にキャンセルが
/// 読み取りタイムアウトまで遅れるため使わない。
fn read_body_limited(
    client: &HttpClient,
    response: ureq::Response,
    max_bytes: u64,
    control: &DirectControl,
) -> DirectResult<Vec<u8>> {
    let mut reader = response.into_reader().take(max_bytes.saturating_add(1));
    let mut body = Vec::new();
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        client.check(control)?;
        let read = reader
            .read(&mut buffer)
            .map_err(|_| DirectError::message("読み取りに失敗しました"))?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..read]);
        if body.len() as u64 > max_bytes {
            return Err(DirectError::message("応答が大きすぎます"));
        }
    }
    client.check(control)?;
    Ok(body)
}

/// ページ探索の全体期限。リダイレクトや遅い本文で
/// 1件が全体を止めないための上限。
pub const EXPLORE_PAGE_TIMEOUT_SECONDS: u64 = 25;
/// 候補の大きさ確認の全体期限。
pub const PROBE_MEDIA_TIMEOUT_SECONDS: u64 = 15;

/// ページURLならHTML内のメディアURL候補とタイトルを返す。
/// HTMLでなければ `None`。全体期限は25秒で、過ぎるとTimedOutになる。
pub fn explore_page(
    url_text: &str,
    options: &DirectDownloadOptions,
    control: &Arc<DirectControl>,
) -> DirectResult<Option<PageExploration>> {
    let options = short_operation_options(
        &options.validated()?,
        Duration::from_secs(EXPLORE_PAGE_TIMEOUT_SECONDS),
    );
    let client = HttpClient::new(&options);
    let url = parse_and_validate(url_text, &client.guard)?;
    let fetched = client.get(&url, Some((0, MAX_PAGE_BYTES - 1)), control)?;
    let response = fetched.response;
    let is_html = response
        .header("Content-Type")
        .is_some_and(|value| value.to_ascii_lowercase().contains("html"));
    if !is_html {
        return Ok(None);
    }
    // 上限まで読めた分で候補を探す（大きすぎるページは切り捨て）。
    let body = match read_body_limited(&client, response, MAX_PAGE_BYTES, control) {
        Ok(body) => body,
        Err(DirectError::Message(text)) if text == "応答が大きすぎます" => {
            return Err(DirectError::message("ページが大きすぎます"));
        }
        Err(error) => return Err(error),
    };
    let html = String::from_utf8_lossy(&body);
    Ok(Some(PageExploration {
        title: find_title(&html),
        candidates: find_media(&html, fetched.final_url.as_str()),
    }))
}

/// ページURLならHTML内のメディアURL候補を返す。
/// HTMLでなければ `None`。候補には署名らしいクエリが含まれることがあるため、
/// 表示するときは伏せること。
pub fn find_page_media(
    url_text: &str,
    options: &DirectDownloadOptions,
    control: &Arc<DirectControl>,
) -> DirectResult<Option<Vec<String>>> {
    Ok(explore_page(url_text, options, control)?.map(|page| page.candidates))
}

/// 直接URLの大きさ確認結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaProbe {
    pub size_bytes: Option<u64>,
    pub content_type: Option<String>,
}

/// 直接URLへ小さな範囲リクエストを送り、大きさだけ確認する。
/// 本体はダウンロードしない。接続先の安全確認は取得時と同じ。
pub fn probe_media(
    url_text: &str,
    options: &DirectDownloadOptions,
    control: &Arc<DirectControl>,
) -> DirectResult<MediaProbe> {
    let options = short_operation_options(
        &options.validated()?,
        Duration::from_secs(PROBE_MEDIA_TIMEOUT_SECONDS),
    );
    let client = HttpClient::new(&options);
    let url = parse_and_validate(url_text, &client.guard)?;
    let probe_result = probe(&client, &url, control)?;
    Ok(MediaProbe {
        size_bytes: probe_result.ranged_total.or(probe_result.content_length),
        content_type: probe_result.content_type,
    })
}

/// 上限付きでバイト列を取得する（更新確認の小さい応答用）。
/// 接続先の安全確認と許可ホスト確認は取得時と同じ経路を通る。
/// 全体期限は、呼び出し側の指定が無ければ30秒。
pub fn fetch_bytes_limited(
    url_text: &str,
    max_bytes: u64,
    options: &DirectDownloadOptions,
    control: &Arc<DirectControl>,
) -> DirectResult<Vec<u8>> {
    let options = short_operation_options(&options.validated()?, Duration::from_secs(30));
    let client = HttpClient::new(&options);
    let url = parse_and_validate(url_text, &client.guard)?;
    let fetched = client.get(&url, None, control)?;
    let response = fetched.response;
    if response.status() != 200 {
        return Err(DirectError::message(format!(
            "サーバーがエラー（HTTP {}）を返しました",
            response.status()
        )));
    }
    read_body_limited(&client, response, max_bytes, control)
}

/// 上限付きでテキストを取得する（アプリ更新のリリース情報確認用）。
pub fn fetch_text_limited(
    url_text: &str,
    max_bytes: u64,
    options: &DirectDownloadOptions,
    control: &Arc<DirectControl>,
) -> DirectResult<String> {
    let body = fetch_bytes_limited(url_text, max_bytes, options, control)?;
    String::from_utf8(body).map_err(|_| DirectError::message("応答を読み取れませんでした"))
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation)] // テストデータは小さいため
mod tests {
    use super::*;
    use std::fmt::Write as _;
    use std::io::BufRead;
    use std::net::TcpListener;

    struct RequestInfo {
        path: String,
        range: Option<(u64, u64)>,
    }

    struct TestServer {
        base_url: String,
        request_count: Arc<AtomicUsize>,
        ranges: Arc<Mutex<Vec<(u64, u64)>>>,
    }

    fn test_data(size: usize) -> Vec<u8> {
        (0..size).map(|index| (index % 251) as u8).collect()
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "toribako-direct-test-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        ));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn read_request(stream: &mut std::net::TcpStream) -> Option<RequestInfo> {
        let mut reader = io::BufReader::new(stream.try_clone().ok()?);
        let mut path = String::new();
        let mut range = None;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).ok()? == 0 {
                return None;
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
            } else if let Some(value) = line.strip_prefix("Range: bytes=") {
                let (start, end) = value.split_once('-')?;
                range = Some((start.parse().ok()?, end.parse().ok()?));
            } else if let Some(value) = line.strip_prefix("range: bytes=") {
                let (start, end) = value.split_once('-')?;
                range = Some((start.parse().ok()?, end.parse().ok()?));
            }
        }
        Some(RequestInfo { path, range })
    }

    fn write_response(
        stream: &mut std::net::TcpStream,
        status: &str,
        headers: &[(&str, String)],
        body: &[u8],
    ) {
        let mut head = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
        for (name, value) in headers {
            let _ = write!(head, "{name}: {value}\r\n");
        }
        let _ = write!(head, "Content-Length: {}\r\n\r\n", body.len());
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
        let _ = stream.flush();
    }

    /// handlerはリクエストごとに呼ばれる。Range対応の通常応答は
    /// `serve_range` を使う。
    fn start_server<F>(handler: F) -> TestServer
    where
        F: Fn(&RequestInfo, &mut std::net::TcpStream) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let request_count = Arc::new(AtomicUsize::new(0));
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let handler = Arc::new(handler);
        let count_clone = Arc::clone(&request_count);
        let ranges_clone = Arc::clone(&ranges);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let handler = Arc::clone(&handler);
                let count_clone = Arc::clone(&count_clone);
                let ranges_clone = Arc::clone(&ranges_clone);
                std::thread::spawn(move || {
                    if let Some(request) = read_request(&mut stream) {
                        count_clone.fetch_add(1, Ordering::SeqCst);
                        if let Some(range) = request.range {
                            ranges_clone
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .push(range);
                        }
                        handler(&request, &mut stream);
                    }
                });
            }
        });
        TestServer {
            base_url: format!("http://{address}"),
            request_count,
            ranges,
        }
    }

    fn serve_range(data: &[u8], request: &RequestInfo, stream: &mut std::net::TcpStream) {
        match request.range {
            Some((start, end)) => {
                let end = end.min(data.len() as u64 - 1);
                let body = &data[start as usize..=end as usize];
                write_response(
                    stream,
                    "206 Partial Content",
                    &[
                        (
                            "Content-Range",
                            format!("bytes {start}-{end}/{}", data.len()),
                        ),
                        ("ETag", "\"test-etag\"".to_owned()),
                    ],
                    body,
                );
            }
            None => write_response(
                stream,
                "200 OK",
                &[("ETag", "\"test-etag\"".to_owned())],
                data,
            ),
        }
    }

    fn local_options() -> DirectDownloadOptions {
        DirectDownloadOptions {
            allow_private_addresses: true,
            retry_backoff: Duration::from_millis(10),
            ..DirectDownloadOptions::default()
        }
    }

    #[test]
    fn downloads_with_split_ranges() {
        let data = Arc::new(test_data(300_000));
        let server_data = Arc::clone(&data);
        let server = start_server(move |request, stream| {
            serve_range(&server_data, request, stream);
        });
        let dir = temp_dir("split");
        let control = DirectControl::new();
        let mut last_progress = None;
        let result = download_direct(
            &format!("{}/movie.mp4?token=secret-value", server.base_url),
            &dir,
            "movie.mp4",
            &local_options(),
            &control,
            &mut |progress| last_progress = Some(progress),
        )
        .expect("download");
        assert_eq!(result.bytes, 300_000);
        assert_eq!(fs::read(&result.path).expect("file"), *data);
        assert!(!dir.join("movie.mp4.part").exists());
        assert!(!dir.join("movie.mp4.part.json").exists());
        let progress = last_progress.expect("progress");
        assert_eq!(progress.downloaded_bytes, 300_000);
        assert_eq!(progress.total_bytes, Some(300_000));
        // 分割取得なので、複数範囲のリクエストが来ている。
        assert!(
            server
                .ranges
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
                > 2
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn downloads_single_stream_without_range_support() {
        let data = Arc::new(test_data(50_000));
        let server_data = Arc::clone(&data);
        let server = start_server(move |_request, stream| {
            write_response(stream, "200 OK", &[], &server_data);
        });
        let dir = temp_dir("single");
        let control = DirectControl::new();
        let result = download_direct(
            &format!("{}/song.mp3", server.base_url),
            &dir,
            "song.mp3",
            &local_options(),
            &control,
            &mut |_| {},
        )
        .expect("download");
        assert_eq!(fs::read(&result.path).expect("file"), *data);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn failure_keeps_part_and_resume_skips_completed_segments() {
        let data = Arc::new(test_data(300_000));
        let fail_mode = Arc::new(AtomicBool::new(true));
        let server_data = Arc::clone(&data);
        let fail_clone = Arc::clone(&fail_mode);
        let server = start_server(move |request, stream| {
            // 失敗モードでは、途中セグメントだけ半分で切る。
            if fail_clone.load(Ordering::SeqCst) {
                if let Some((start, end)) = request.range {
                    if start > 0 && end - start > 1 {
                        let body = &server_data[start as usize..start as usize + 100];
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Range: bytes {start}-{end}/{}\r\nETag: \"test-etag\"\r\nContent-Length: {}\r\n\r\n",
                            server_data.len(),
                            end - start + 1
                        );
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(body);
                        let _ = stream.flush();
                        return;
                    }
                }
            }
            serve_range(&server_data, request, stream);
        });
        let dir = temp_dir("resume");
        let control = DirectControl::new();
        let mut options = local_options();
        options.max_retries = 0;
        let url = format!("{}/movie.mp4?signature=do-not-store", server.base_url);
        let error = download_direct(&url, &dir, "movie.mp4", &options, &control, &mut |_| {})
            .expect_err("first attempt fails");
        assert!(matches!(error, DirectError::Message(_)));
        assert!(dir.join("movie.mp4.part").exists());
        let state_text = fs::read_to_string(dir.join("movie.mp4.part.json")).expect("state");
        assert!(!state_text.contains("do-not-store"));
        assert!(!state_text.contains("signature"));

        fail_mode.store(false, Ordering::SeqCst);
        server
            .ranges
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        let result = download_direct(&url, &dir, "movie.mp4", &options, &control, &mut |_| {})
            .expect("resume succeeds");
        assert_eq!(fs::read(&result.path).expect("file"), *data);
        // 完了済みだった先頭セグメント（0から）は再取得していない。
        // ただし情報確認の0-0リクエストは除く。
        let ranges = server
            .ranges
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(
            !ranges.iter().any(|(start, end)| *start == 0 && *end > 0),
            "completed segment was re-downloaded: {ranges:?}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cancel_removes_part_and_state() {
        let data = Arc::new(test_data(2_000_000));
        let server_data = Arc::clone(&data);
        let server = start_server(move |request, stream| {
            // ゆっくり送る。
            if let Some((start, end)) = request.range {
                let end = end.min(server_data.len() as u64 - 1);
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                    server_data.len(),
                    end - start + 1
                );
                if stream.write_all(head.as_bytes()).is_err() {
                    return;
                }
                let mut offset = start as usize;
                while offset <= end as usize {
                    let chunk_end = (offset + 4096).min(end as usize + 1);
                    if stream.write_all(&server_data[offset..chunk_end]).is_err() {
                        return;
                    }
                    let _ = stream.flush();
                    offset = chunk_end;
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        });
        let dir = temp_dir("cancel");
        let control = DirectControl::new();
        let cancel_control = Arc::clone(&control);
        let mut cancelled = false;
        let error = download_direct(
            &format!("{}/big.mp4", server.base_url),
            &dir,
            "big.mp4",
            &local_options(),
            &control,
            &mut |progress| {
                if !cancelled && progress.downloaded_bytes > 0 {
                    cancelled = true;
                    cancel_control.cancel();
                }
            },
        )
        .expect_err("cancelled");
        assert_eq!(error, DirectError::Cancelled);
        assert!(!dir.join("big.mp4.part").exists());
        assert!(!dir.join("big.mp4.part.json").exists());
        assert!(!dir.join("big.mp4").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn timeout_keeps_part_and_state_for_retry() {
        // 時間切れはキャンセルと区別し、途中ファイルを残す。
        // 再試行（新しい操作ハンドル）で続きから完了できる。
        let data = Arc::new(test_data(400_000));
        let server_data = Arc::clone(&data);
        let server = start_server(move |request, stream| {
            if let Some((start, end)) = request.range {
                let end = end.min(server_data.len() as u64 - 1);
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                    server_data.len(),
                    end - start + 1
                );
                if stream.write_all(head.as_bytes()).is_err() {
                    return;
                }
                let mut offset = start as usize;
                while offset <= end as usize {
                    let chunk_end = (offset + 4096).min(end as usize + 1);
                    if stream.write_all(&server_data[offset..chunk_end]).is_err() {
                        return;
                    }
                    let _ = stream.flush();
                    offset = chunk_end;
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        });
        let dir = temp_dir("timeout");
        let control = DirectControl::new();
        let timeout_control = Arc::clone(&control);
        let mut stopped = false;
        let error = download_direct(
            &format!("{}/big.mp4", server.base_url),
            &dir,
            "big.mp4",
            &local_options(),
            &control,
            &mut |progress| {
                if !stopped && progress.downloaded_bytes > 0 {
                    stopped = true;
                    timeout_control.cancel_for_timeout();
                }
            },
        )
        .expect_err("timed out");
        assert_eq!(error, DirectError::TimedOut);
        assert!(dir.join("big.mp4.part").exists(), "途中ファイルが残る");
        assert!(dir.join("big.mp4.part.json").exists(), "状態が残る");
        assert!(!dir.join("big.mp4").exists());

        // 再試行で完了できる。
        let retry_control = DirectControl::new();
        let result = download_direct(
            &format!("{}/big.mp4", server.base_url),
            &dir,
            "big.mp4",
            &local_options(),
            &retry_control,
            &mut |_| {},
        )
        .expect("retry succeeds");
        assert_eq!(fs::read(&result.path).expect("file"), *data);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn pause_and_resume() {
        let data = Arc::new(test_data(400_000));
        let server_data = Arc::clone(&data);
        let server = start_server(move |request, stream| {
            if let Some((start, end)) = request.range {
                let end = end.min(server_data.len() as u64 - 1);
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                    server_data.len(),
                    end - start + 1
                );
                if stream.write_all(head.as_bytes()).is_err() {
                    return;
                }
                let mut offset = start as usize;
                while offset <= end as usize {
                    let chunk_end = (offset + 8192).min(end as usize + 1);
                    if stream.write_all(&server_data[offset..chunk_end]).is_err() {
                        return;
                    }
                    let _ = stream.flush();
                    offset = chunk_end;
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        });
        let dir = temp_dir("pause");
        let control = DirectControl::new();
        let pause_control = Arc::clone(&control);
        let mut paused_once = false;
        let mut saw_paused_status = false;
        let result = download_direct(
            &format!("{}/movie.mp4", server.base_url),
            &dir,
            "movie.mp4",
            &local_options(),
            &control,
            &mut |progress| {
                if progress.status == DirectProgressStatus::Paused {
                    saw_paused_status = true;
                }
                if !paused_once && progress.downloaded_bytes > 0 {
                    paused_once = true;
                    pause_control.pause();
                    let resume_control = Arc::clone(&pause_control);
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(300));
                        resume_control.resume();
                    });
                }
            },
        )
        .expect("download after pause");
        assert!(saw_paused_status);
        assert_eq!(fs::read(&result.path).expect("file"), *data);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn private_destination_is_rejected_by_default() {
        let data = Arc::new(test_data(1000));
        let server_data = Arc::clone(&data);
        let server = start_server(move |request, stream| {
            serve_range(&server_data, request, stream);
        });
        let dir = temp_dir("private");
        let control = DirectControl::new();
        let error = download_direct(
            &format!("{}/movie.mp4", server.base_url),
            &dir,
            "movie.mp4",
            &DirectDownloadOptions::default(),
            &control,
            &mut |_| {},
        )
        .expect_err("private rejected");
        assert!(error.to_string().contains("プライベート"));
        assert_eq!(server.request_count.load(Ordering::SeqCst), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_credentials_scheme_and_traversal() {
        let dir = temp_dir("reject");
        let control = DirectControl::new();
        for url in [
            "ftp://example.com/movie.mp4",
            "https://user:pass@example.com/movie.mp4",
        ] {
            let error = download_direct(
                url,
                &dir,
                "movie.mp4",
                &local_options(),
                &control,
                &mut |_| {},
            )
            .expect_err("rejected");
            assert!(!error.to_string().contains("pass"));
        }
        let error = download_direct(
            "https://example.com/movie.mp4",
            &dir,
            "../movie.mp4",
            &local_options(),
            &control,
            &mut |_| {},
        )
        .expect_err("traversal rejected");
        assert!(error.to_string().contains("ファイル名"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn existing_file_is_not_overwritten() {
        let dir = temp_dir("exists");
        fs::write(dir.join("movie.mp4"), b"keep me").expect("existing");
        let control = DirectControl::new();
        let error = download_direct(
            "https://example.com/movie.mp4",
            &dir,
            "movie.mp4",
            &local_options(),
            &control,
            &mut |_| {},
        )
        .expect_err("exists");
        assert!(error.to_string().contains("すでに存在"));
        assert_eq!(fs::read(dir.join("movie.mp4")).expect("file"), b"keep me");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn sha256_verification() {
        let data = Arc::new(test_data(120_000));
        let expected = hex_digest(&Sha256::digest(&*data));
        let server_data = Arc::clone(&data);
        let server = start_server(move |request, stream| {
            serve_range(&server_data, request, stream);
        });
        let dir = temp_dir("sha");
        let control = DirectControl::new();
        let mut options = local_options();
        options.expected_sha256 = Some(expected.clone());
        let result = download_direct(
            &format!("{}/movie.mp4", server.base_url),
            &dir,
            "movie.mp4",
            &options,
            &control,
            &mut |_| {},
        )
        .expect("sha ok");
        assert_eq!(result.sha256, expected);

        options.expected_sha256 = Some("0".repeat(64));
        let error = download_direct(
            &format!("{}/movie.mp4", server.base_url),
            &dir,
            "other.mp4",
            &options,
            &control,
            &mut |_| {},
        )
        .expect_err("sha mismatch");
        assert!(error.to_string().contains("SHA-256"));
        assert!(!dir.join("other.mp4.part").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn finds_media_in_page() {
        let server = start_server(|request, stream| {
            if request.path.starts_with("/page") {
                let html = br#"<html><video src="/clips/movie.mp4?token=abc"></video></html>"#;
                write_response(
                    stream,
                    "200 OK",
                    &[("Content-Type", "text/html; charset=utf-8".to_owned())],
                    html,
                );
            } else {
                write_response(stream, "404 Not Found", &[], b"");
            }
        });
        let control = DirectControl::new();
        let found = find_page_media(
            &format!("{}/page", server.base_url),
            &local_options(),
            &control,
        )
        .expect("page")
        .expect("html");
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with("/clips/movie.mp4?token=abc"));
    }

    #[test]
    fn rate_limiter_waits() {
        let limiter = RateLimiter::new(Some(100 * 1024));
        let control = DirectControl::new();
        let started = Instant::now();
        limiter.wait(50 * 1024, &control).expect("wait");
        limiter.wait(50 * 1024, &control).expect("wait");
        assert!(started.elapsed() >= Duration::from_millis(400));
    }

    #[test]
    fn allowed_hosts_and_auth_headers_are_rejected() {
        let data = Arc::new(test_data(10_000));
        let server_data = Arc::clone(&data);
        let server = start_server(move |request, stream| {
            serve_range(&server_data, request, stream);
        });
        let dir = temp_dir("allowed-hosts");
        let control = DirectControl::new();
        // 許可リスト外（127.0.0.1は許可していない）へは接続しない。
        let mut options = local_options();
        options.allowed_hosts = Some(vec!["github.com".to_owned()]);
        let error = download_direct(
            &format!("{}/movie.mp4", server.base_url),
            &dir,
            "movie.mp4",
            &options,
            &control,
            &mut |_| {},
        )
        .expect_err("host not allowed");
        assert!(error.to_string().contains("許可されていない"));
        assert_eq!(server.request_count.load(Ordering::SeqCst), 0);

        // 認証ヘッダーは追加ヘッダーとして受け付けない。
        let mut options = local_options();
        options.extra_headers = vec![("Authorization".to_owned(), "Bearer x".to_owned())];
        let error = download_direct(
            &format!("{}/movie.mp4", server.base_url),
            &dir,
            "movie.mp4",
            &options,
            &control,
            &mut |_| {},
        )
        .expect_err("auth header rejected");
        assert!(error.to_string().contains("追加ヘッダー"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn speed_limit_applies_to_download() {
        let data = Arc::new(test_data(120_000));
        let server_data = Arc::clone(&data);
        let server = start_server(move |request, stream| {
            serve_range(&server_data, request, stream);
        });
        let dir = temp_dir("speed-limit");
        let control = DirectControl::new();
        let mut options = local_options();
        options.connections = 1;
        options.max_bytes_per_second = Some(60 * 1024);
        let started = Instant::now();
        let result = download_direct(
            &format!("{}/movie.mp4", server.base_url),
            &dir,
            "movie.mp4",
            &options,
            &control,
            &mut |_| {},
        )
        .expect("download with limit");
        assert_eq!(result.bytes, 120_000);
        assert!(
            started.elapsed() >= Duration::from_millis(1200),
            "速度制限が効いていない: {:?}",
            started.elapsed()
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn allowed_hosts_guard_is_strict() {
        // アプリ更新用: httpsのみ・許可ドメインのみ・ポートなし・userinfoなし。
        // 名前解決に依存しないようプライベート確認だけ緩める。
        // 許可リストの厳格確認（https・ポート・userinfo・ドメイン）は
        // その前に行われる。
        let guard = DestinationGuard::new(
            true,
            Some(&[
                "github.com".to_owned(),
                "objects.githubusercontent.com".to_owned(),
            ]),
        );
        for url in [
            "https://github.com/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.6/a-arm64.apk",
            "https://objects.githubusercontent.com/abc?jwt=x",
        ] {
            let parsed = Url::parse(url).expect("url");
            assert!(guard.validate(&parsed).is_ok(), "許可するはず: {url}");
            assert!(guard.validate_raw(url).is_ok(), "許可するはず: {url}");
        }
        for url in [
            // httpへの降格
            "http://github.com/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.6/a-arm64.apk",
            // ポート付き（既定ポートの明示も含む）
            "https://github.com:8443/a-arm64.apk",
            "https://github.com:443/a-arm64.apk",
            // userinfo付き
            "https://user@github.com/a-arm64.apk",
            "https://user:pass@github.com/a-arm64.apk",
            // 許可外ドメイン（紛らわしいサブドメイン含む）
            "https://example.com/a-arm64.apk",
            "https://github.com.evil.example/a-arm64.apk",
            "https://evilgithub.com/a-arm64.apk",
        ] {
            let parsed = Url::parse(url).expect("url");
            assert!(
                guard.validate(&parsed).is_err() || guard.validate_raw(url).is_err(),
                "拒否するはず: {url}"
            );
        }
        // 明示ポートは元の文字列で拒否する（Urlが正規化して消すため）。
        assert!(guard.validate_raw("https://github.com:443/a.apk").is_err());
        assert!(guard.validate_raw("https://github.com/a.apk").is_ok());
        assert!(raw_url_has_explicit_port("https://[::1]:8443/a"));
        assert!(!raw_url_has_explicit_port("https://[::1]/a"));
        assert!(!raw_url_has_explicit_port("/relative/path"));
    }

    #[test]
    fn redirect_to_unsafe_destination_is_rejected() {
        let data = Arc::new(test_data(10_000));
        let server_data = Arc::clone(&data);
        let server = start_server(move |request, stream| {
            if request.path.starts_with("/redir-userinfo") {
                write_response(
                    stream,
                    "302 Found",
                    &[(
                        "Location",
                        "http://user:pass@127.0.0.1/movie.mp4".to_owned(),
                    )],
                    b"",
                );
            } else if request.path.starts_with("/redir-scheme") {
                write_response(
                    stream,
                    "302 Found",
                    &[("Location", "ftp://127.0.0.1/movie.mp4".to_owned())],
                    b"",
                );
            } else {
                serve_range(&server_data, request, stream);
            }
        });
        let dir = temp_dir("redirect-reject");
        let control = DirectControl::new();
        for path in ["/redir-userinfo", "/redir-scheme"] {
            let before = server.request_count.load(Ordering::SeqCst);
            let error = download_direct(
                &format!("{}{path}", server.base_url),
                &dir,
                "movie.mp4",
                &local_options(),
                &control,
                &mut |_| {},
            )
            .expect_err("redirect rejected");
            assert!(
                error.to_string().contains("認証情報")
                    || error.to_string().contains("httpまたはhttps"),
                "{path}: {error}"
            );
            // リダイレクト先へは接続していない（最初の1回だけ）。
            assert_eq!(server.request_count.load(Ordering::SeqCst), before + 1);
            assert!(!dir.join("movie.mp4").exists());
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn huge_content_range_total_fails_before_allocating() {
        // 巨大な全体サイズを主張するサーバー。確保やset_lenの前に失敗する。
        let server = start_server(|request, stream| {
            let (start, end) = request.range.unwrap_or((0, 0));
            write_response(
                stream,
                "206 Partial Content",
                &[(
                    "Content-Range",
                    format!("bytes {start}-{end}/{}", u64::MAX / 2),
                )],
                &[0_u8; 1],
            );
        });
        let dir = temp_dir("huge-total");
        let control = DirectControl::new();
        let error = download_direct(
            &format!("{}/movie.mp4", server.base_url),
            &dir,
            "movie.mp4",
            &local_options(),
            &control,
            &mut |_| {},
        )
        .expect_err("huge total rejected");
        assert!(error.to_string().contains("大きすぎる"), "{error}");
        assert!(!dir.join("movie.mp4.part").exists());
        assert!(!dir.join("movie.mp4.part.json").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn total_limit_applies_to_single_stream() {
        let data = Arc::new(test_data(50_000));
        let server_data = Arc::clone(&data);
        let server = start_server(move |_request, stream| {
            write_response(stream, "200 OK", &[], &server_data);
        });
        let dir = temp_dir("single-limit");
        let control = DirectControl::new();
        let mut options = local_options();
        options.max_total_bytes = Some(10_000);
        let error = download_direct(
            &format!("{}/song.mp3", server.base_url),
            &dir,
            "song.mp3",
            &options,
            &control,
            &mut |_| {},
        )
        .expect_err("over limit");
        assert!(error.to_string().contains("大きすぎる"), "{error}");
        assert!(!dir.join("song.mp3").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_part_and_state_do_not_write_outside() {
        use std::os::unix::fs::symlink;
        let data = Arc::new(test_data(120_000));
        let server_data = Arc::clone(&data);
        let server = start_server(move |request, stream| {
            serve_range(&server_data, request, stream);
        });
        let dir = temp_dir("symlink-part");
        let outside = temp_dir("symlink-outside");
        let outside_file = outside.join("victim.bin");
        fs::write(&outside_file, b"keep me").expect("outside file");
        let control = DirectControl::new();
        let url = format!("{}/movie.mp4", server.base_url);

        // 1) .partがリンク（状態なし・分割経路）
        symlink(&outside_file, dir.join("movie.mp4.part")).expect("symlink part");
        let error = download_direct(
            &url,
            &dir,
            "movie.mp4",
            &local_options(),
            &control,
            &mut |_| {},
        )
        .expect_err("symlinked part rejected");
        assert!(error.to_string().contains("シンボリックリンク"), "{error}");
        assert_eq!(fs::read(&outside_file).expect("outside"), b"keep me");
        fs::remove_file(dir.join("movie.mp4.part")).expect("remove link");

        // 2) .partがリンク＋正しい状態ファイル（再開経路）
        let parsed = Url::parse(&url).expect("url");
        let state = ResumeState {
            version: STATE_VERSION,
            url_fingerprint: url_fingerprint(&parsed),
            total_bytes: data.len() as u64,
            segment_size: 64 * 1024,
            completed_segments: vec![false; 2],
            etag: Some("\"test-etag\"".to_owned()),
            last_modified: None,
        };
        write_state(&dir.join("movie.mp4.part.json"), &state).expect("write state");
        symlink(&outside_file, dir.join("movie.mp4.part")).expect("symlink part again");
        let error = download_direct(
            &url,
            &dir,
            "movie.mp4",
            &local_options(),
            &control,
            &mut |_| {},
        )
        .expect_err("symlinked part on resume rejected");
        assert!(error.to_string().contains("シンボリックリンク"), "{error}");
        assert_eq!(fs::read(&outside_file).expect("outside"), b"keep me");
        fs::remove_file(dir.join("movie.mp4.part")).expect("remove link");
        fs::remove_file(dir.join("movie.mp4.part.json")).expect("remove state");

        // 3) 状態ファイルの.tmpがリンク
        symlink(&outside_file, dir.join("movie.mp4.part.json.tmp")).expect("symlink tmp");
        let error = download_direct(
            &url,
            &dir,
            "movie.mp4",
            &local_options(),
            &control,
            &mut |_| {},
        )
        .expect_err("symlinked state tmp rejected");
        assert!(error.to_string().contains("シンボリックリンク"), "{error}");
        assert_eq!(fs::read(&outside_file).expect("outside"), b"keep me");
        fs::remove_file(dir.join("movie.mp4.part.json.tmp")).expect("remove tmp link");
        let _ = fs::remove_file(dir.join("movie.mp4.part"));
        let _ = fs::remove_file(dir.join("movie.mp4.part.json"));

        // 4) 保存先そのものが壊れたリンク
        symlink(outside.join("not-created.bin"), dir.join("movie.mp4")).expect("symlink final");
        let error = download_direct(
            &url,
            &dir,
            "movie.mp4",
            &local_options(),
            &control,
            &mut |_| {},
        )
        .expect_err("symlinked final rejected");
        assert!(error.to_string().contains("シンボリックリンク"), "{error}");
        assert!(!outside.join("not-created.bin").exists());
        let _ = fs::remove_dir_all(dir);
        let _ = fs::remove_dir_all(outside);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_part_single_stream_does_not_write_outside() {
        use std::os::unix::fs::symlink;
        // Range非対応（単一取得）でも.partリンクを辿らない。
        let data = Arc::new(test_data(50_000));
        let server_data = Arc::clone(&data);
        let server = start_server(move |_request, stream| {
            write_response(stream, "200 OK", &[], &server_data);
        });
        let dir = temp_dir("symlink-single");
        let outside = temp_dir("symlink-single-outside");
        let outside_file = outside.join("victim.bin");
        fs::write(&outside_file, b"keep me").expect("outside file");
        symlink(&outside_file, dir.join("song.mp3.part")).expect("symlink part");
        let control = DirectControl::new();
        let error = download_direct(
            &format!("{}/song.mp3", server.base_url),
            &dir,
            "song.mp3",
            &local_options(),
            &control,
            &mut |_| {},
        )
        .expect_err("symlinked part rejected");
        assert!(error.to_string().contains("シンボリックリンク"), "{error}");
        assert_eq!(fs::read(&outside_file).expect("outside"), b"keep me");
        let _ = fs::remove_dir_all(dir);
        let _ = fs::remove_dir_all(outside);
    }

    #[test]
    fn public_ip_classification() {
        assert!(is_public_ip("8.8.8.8".parse().expect("ip")));
        assert!(!is_public_ip("192.168.1.1".parse().expect("ip")));
        assert!(!is_public_ip("127.0.0.1".parse().expect("ip")));
        assert!(!is_public_ip("169.254.1.1".parse().expect("ip")));
        assert!(!is_public_ip("100.64.1.1".parse().expect("ip")));
        assert!(!is_public_ip("::1".parse().expect("ip")));
        assert!(!is_public_ip("fe80::1".parse().expect("ip")));
        assert!(!is_public_ip("fd00::1".parse().expect("ip")));
        assert!(is_public_ip("2606:4700:4700::1111".parse().expect("ip")));
    }

    #[test]
    fn suggested_name_from_url() {
        assert_eq!(
            suggested_file_name("https://example.com/a/my%20movie.mp4?token=x"),
            Some("my movie.mp4".to_owned())
        );
        assert_eq!(suggested_file_name("https://example.com/"), None);
    }
    #[test]
    fn finalize_moves_part_to_final() {
        let dir =
            std::env::temp_dir().join(format!("seal-rust-finalize-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let part = dir.join("file.apk.part");
        let fin = dir.join("file.apk");
        fs::write(&part, b"apk-bytes").expect("write part");
        finalize_part_file(&part, &fin).expect("finalize");
        assert!(!part.exists());
        assert_eq!(fs::read(&fin).expect("read final"), b"apk-bytes");
        let _ = fs::remove_dir_all(&dir);
    }
}
