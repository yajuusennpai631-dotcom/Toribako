//! yt-dlp本体の検証付き更新（公式GitHub Releasesから）。
//!
//! youtubedl-android同梱の更新機能は検証なしで差し替えるため使わない。
//! ここでは取得先と検証の規則だけを持ち、実際の取得はエンジンが
//! `direct`（許可ホスト付き）で行う。
//!
//! 検証は3重にする:
//! 1. `SHA2-256SUMS` と `SHA2-256SUMS.sig` を、アプリへ固定した
//!    yt-dlp公式公開鍵でOpenPGP検証する（指紋も照合する）
//! 2. SUMSに書かれた `yt-dlp` 資産のSHA-256と、GitHub APIが返す
//!    資産digest（`sha256:...`）が一致すること
//! 3. 実際に取得したファイルのSHA-256が上記と一致すること
//!    （取得側が `expected_sha256` で確認する）
//!
//! 資産URLは完全一致形だけを受け付ける:
//! `https://github.com/<repo>/releases/download/<tag>/<asset>`
//! リダイレクト先は `GitHub` 公式ドメインだけに限る（`UPDATE_ALLOWED_HOSTS`）。

use crate::update::is_newer_version;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// youtubedl-android 0.18.1に同梱されているyt-dlpの版。
/// 初回起動で版記録が空でも、この版を表示できるようにする。
pub const BUNDLED_YT_DLP_VERSION: &str = "2025.11.12";
/// yt-dlp公式公開鍵の指紋（`public.key` の主キー）。
pub const YT_DLP_SIGNING_KEY_FINGERPRINT: &str = "AC0CBBE6848D6A873464AF4E57CF65933B5A7581";
/// yt-dlp資産として受け付ける大きさの上限（バイト）。
/// zipimport単体は数MBで、異常に大きい資産は取得前に止める。
pub const MAX_YT_DLP_ASSET_BYTES: u64 = 64 * 1024 * 1024;
/// `SHA2-256SUMS` として受け付ける大きさの上限（バイト）。
pub const MAX_YT_DLP_SUMS_BYTES: u64 = 64 * 1024;
/// 署名ファイルとして受け付ける大きさの上限（バイト）。
pub const MAX_YT_DLP_SIGNATURE_BYTES: u64 = 64 * 1024;
/// yt-dlp更新確認の間隔（秒）。自動確認は知らせるだけで、
/// 自動インストールはしない。
pub const YT_DLP_CHECK_INTERVAL_SECONDS: u64 = 12 * 60 * 60;

/// yt-dlp公式公開鍵（yt-dlp/yt-dlpリポジトリの `public.key`）。
/// 差し替え攻撃を防ぐため、取得先から鍵を持ってこずアプリへ固定する。
pub const YT_DLP_PUBLIC_KEY: &str = "-----BEGIN PGP PUBLIC KEY BLOCK-----

mQINBGP78C4BEAD0rF9zjGPAt0thlt5C1ebzccAVX7Nb1v+eqQjk+WEZdTETVCg3
WAM5ngArlHdm/fZqzUgO+pAYrB60GKeg7ffUDf+S0XFKEZdeRLYeAaqqKhSibVal
DjvOBOztu3W607HLETQAqA7wTPuIt2WqmpL60NIcyr27LxqmgdN3mNvZ2iLO+bP0
nKR/C+PgE9H4ytywDa12zMx6PmZCnVOOOu6XZEFmdUxxdQ9fFDqd9LcBKY2LDOcS
Yo1saY0YWiZWHtzVoZu1kOzjnS5Fjq/yBHJLImDH7pNxHm7s/PnaurpmQFtDFruk
t+2lhDnpKUmGr/I/3IHqH/X+9nPoS4uiqQ5HpblB8BK+4WfpaiEg75LnvuOPfZIP
KYyXa/0A7QojMwgOrD88ozT+VCkKkkJ+ijXZ7gHNjmcBaUdKK7fDIEOYI63Lyc6Q
WkGQTigFffSUXWHDCO9aXNhP3ejqFWgGMtCUsrbkcJkWuWY7q5ARy/05HbSM3K4D
U9eqtnxmiV1WQ8nXuI9JgJQRvh5PTkny5LtxqzcmqvWO9TjHBbrs14BPEO9fcXxK
L/CFBbzXDSvvAgArdqqlMoncQ/yicTlfL6qzJ8EKFiqW14QMTdAn6SuuZTodXCTi
InwoT7WjjuFPKKdvfH1GP4bnqdzTnzLxCSDIEtfyfPsIX+9GI7Jkk/zZjQARAQAB
tDdTaW1vbiBTYXdpY2tpICh5dC1kbHAgc2lnbmluZyBrZXkpIDxjb250YWN0QGdy
dWI0ay54eXo+iQJOBBMBCgA4FiEErAy75oSNaoc0ZK9OV89lkztadYEFAmP78C4C
GwMFCwkIBwIGFQoJCAsCBBYCAwECHgECF4AACgkQV89lkztadYEVqQ//cW7TxhXg
7Xbh2EZQzXml0egn6j8QaV9KzGragMiShrlvTO2zXfLXqyizrFP4AspgjSn/4NrI
8mluom+Yi+qr7DXT4BjQqIM9y3AjwZPdywe912Lxcw52NNoPZCm24I9T7ySc8lmR
FQvZC0w4H/VTNj/2lgJ1dwMflpwvNRiWa5YzcFGlCUeDIPskLx9++AJE+xwU3LYm
jQQsPBqpHHiTBEJzMLl+rfd9Fg4N+QNzpFkTDW3EPerLuvJniSBBwZthqxeAtw4M
UiAXh6JvCc2hJkKCoygRfM281MeolvmsGNyQm+axlB0vyldiPP6BnaRgZlx+l6MU
cPqgHblb7RW5j9lfr6OYL7SceBIHNv0CFrt1OnkGo/tVMwcs8LH3Ae4a7UJlIceL
V54aRxSsZU7w4iX+PB79BWkEsQzwKrUuJVOeL4UDwWajp75OFaUqbS/slDDVXvK5
OIeuth3mA/adjdvgjPxhRQjA3l69rRWIJDrqBSHldmRsnX6cvXTDy8wSXZgy51lP
m4IVLHnCy9m4SaGGoAsfTZS0cC9FgjUIyTyrq9M67wOMpUxnuB0aRZgJE1DsI23E
qdvcSNVlO+39xM/KPWUEh6b83wMn88QeW+DCVGWACQq5N3YdPnAJa50617fGbY6I
gXIoRHXkDqe23PZ/jURYCv0sjVtjPoVC+bg=
=bJkn
-----END PGP PUBLIC KEY BLOCK-----
";

/// yt-dlp更新の取得先チャンネル。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum YtDlpChannel {
    /// 安定版（yt-dlp/yt-dlp）。
    Stable,
    /// 夜間版（yt-dlp/yt-dlp-nightly-builds）。
    Nightly,
}

impl YtDlpChannel {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Nightly => "nightly",
        }
    }

    #[must_use]
    pub fn from_setting(text: &str) -> Self {
        if text == "nightly" {
            Self::Nightly
        } else {
            Self::Stable
        }
    }

    /// 取得先リポジトリ（所有者/名前）。
    #[must_use]
    pub fn repository(self) -> &'static str {
        match self {
            Self::Stable => "yt-dlp/yt-dlp",
            Self::Nightly => "yt-dlp/yt-dlp-nightly-builds",
        }
    }

    /// 最新リリース確認API。
    #[must_use]
    pub fn api_url(self) -> String {
        format!(
            "https://api.github.com/repos/{}/releases/latest",
            self.repository()
        )
    }

    /// 資産URLの完全一致形。
    #[must_use]
    pub fn asset_url(self, tag: &str, asset_name: &str) -> String {
        format!(
            "https://github.com/{}/releases/download/{tag}/{asset_name}",
            self.repository()
        )
    }

    /// タグがこのチャンネルの日付版形式かどうか。
    /// 安定版は `YYYY.MM.DD`、夜間版は `YYYY.MM.DD.HHMMSS`。
    #[must_use]
    pub fn is_valid_tag(self, tag: &str) -> bool {
        let parts: Vec<&str> = tag.split('.').collect();
        let expected = match self {
            Self::Stable => 3,
            Self::Nightly => 4,
        };
        if parts.len() != expected {
            return false;
        }
        let widths = [4_usize, 2, 2, 6];
        parts.iter().enumerate().all(|(index, part)| {
            part.len() == widths[index] && part.chars().all(|c| c.is_ascii_digit())
        })
    }
}

/// yt-dlpリリース資産1件。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct YtDlpAsset {
    pub name: String,
    pub size_bytes: u64,
    /// ダウンロードURL（完全一致形だけ）。
    pub download_url: String,
    /// GitHub APIの資産digest（SHA-256、16進64文字）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// yt-dlp最新リリースの要約。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct YtDlpRelease {
    pub channel: String,
    /// タグ名（例: `2026.12.12`、夜間版は `2026.12.12.235104`）。
    pub tag_name: String,
    /// 版（タグと同じ。yt-dlpはタグがそのまま版になる）。
    pub version: String,
    pub name: Option<String>,
    pub published_at: Option<String>,
    /// zipimport単体の本体資産（名前は `yt-dlp`）。
    pub binary: YtDlpAsset,
    /// チェックサム一覧資産。
    pub sums: YtDlpAsset,
    /// チェックサム一覧の分離署名資産。
    pub signature: YtDlpAsset,
}

/// URLが、このチャンネル・タグ・資産名の完全一致形かどうか。
#[must_use]
pub fn is_allowed_ytdlp_asset_url(
    url: &str,
    channel: YtDlpChannel,
    tag: &str,
    asset_name: &str,
) -> bool {
    channel.is_valid_tag(tag)
        && matches!(asset_name, "yt-dlp" | "SHA2-256SUMS" | "SHA2-256SUMS.sig")
        && url == channel.asset_url(tag, asset_name)
}

fn parse_asset(
    value: &serde_json::Value,
    channel: YtDlpChannel,
    tag: &str,
    asset_name: &str,
    max_bytes: u64,
) -> Result<YtDlpAsset, String> {
    let assets = value["assets"]
        .as_array()
        .ok_or_else(|| "yt-dlp更新情報を読み取れませんでした".to_owned())?;
    let asset = assets
        .iter()
        .find(|asset| asset["name"].as_str() == Some(asset_name))
        .ok_or_else(|| format!("yt-dlpの資産{asset_name}が見つかりませんでした"))?;
    let size_bytes = asset["size"].as_u64().unwrap_or_default();
    if size_bytes == 0 || size_bytes > max_bytes {
        return Err(format!(
            "yt-dlpの資産{asset_name}の大きさが正しくありません"
        ));
    }
    let download_url = asset["browser_download_url"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    if !is_allowed_ytdlp_asset_url(&download_url, channel, tag, asset_name) {
        return Err("yt-dlpの取得先URLが公式の形ではありません".to_owned());
    }
    let sha256 = asset["digest"]
        .as_str()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .map(str::to_ascii_lowercase)
        .filter(|digest| digest.len() == 64 && digest.chars().all(|c| c.is_ascii_hexdigit()));
    Ok(YtDlpAsset {
        name: asset_name.to_owned(),
        size_bytes,
        download_url,
        sha256,
    })
}

/// GitHub Releases APIのJSONを、yt-dlp更新用に解析する。
///
/// 必要な資産（`yt-dlp` / `SHA2-256SUMS` / `SHA2-256SUMS.sig`）が
/// 揃い、URLが完全一致形で、大きさが上限以内の場合だけ受け付ける。
/// 本体資産には `GitHub API` のdigestも必須にする（三者一致の材料）。
pub fn parse_ytdlp_release_json(json: &str, channel: YtDlpChannel) -> Result<YtDlpRelease, String> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|_| "yt-dlp更新情報を読み取れませんでした".to_owned())?;
    let tag_name = value["tag_name"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_owned();
    if !channel.is_valid_tag(&tag_name) {
        return Err("yt-dlp更新情報の版が正しくありません".to_owned());
    }
    if value["draft"].as_bool() == Some(true) {
        return Err("yt-dlp更新情報が下書きのため使いません".to_owned());
    }
    let binary = parse_asset(&value, channel, &tag_name, "yt-dlp", MAX_YT_DLP_ASSET_BYTES)?;
    if binary.sha256.is_none() {
        return Err("yt-dlp資産のdigestが無いため、検証できない更新は行いません".to_owned());
    }
    let sums = parse_asset(
        &value,
        channel,
        &tag_name,
        "SHA2-256SUMS",
        MAX_YT_DLP_SUMS_BYTES,
    )?;
    let signature = parse_asset(
        &value,
        channel,
        &tag_name,
        "SHA2-256SUMS.sig",
        MAX_YT_DLP_SIGNATURE_BYTES,
    )?;
    Ok(YtDlpRelease {
        channel: channel.as_str().to_owned(),
        version: tag_name.clone(),
        tag_name,
        name: value["name"].as_str().map(|text| {
            text.chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect::<String>()
        }),
        published_at: value["published_at"].as_str().map(str::to_owned),
        binary,
        sums,
        signature,
    })
}

/// `SHA2-256SUMS` を解析する。各行は `<SHA-256>  <ファイル名>` 形式。
/// 壊れた行・重複・パスを含む名前は受け付けない。
pub fn parse_sha256sums(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut sums = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        let Some((hash, name)) = line.split_once(char::is_whitespace) else {
            return Err("チェックサム一覧の形式が正しくありません".to_owned());
        };
        let hash = hash.trim().to_ascii_lowercase();
        let name = name.trim().trim_start_matches('*').trim();
        if hash.len() != 64
            || !hash.chars().all(|c| c.is_ascii_hexdigit())
            || name.is_empty()
            || name.contains('/')
            || name.contains('\\')
            || name.chars().any(char::is_control)
        {
            return Err("チェックサム一覧の形式が正しくありません".to_owned());
        }
        if sums.insert(name.to_owned(), hash).is_some() {
            return Err("チェックサム一覧に同じ名前が重複しています".to_owned());
        }
    }
    if sums.is_empty() {
        return Err("チェックサム一覧が空です".to_owned());
    }
    Ok(sums)
}

/// SUMSのハッシュと `GitHub API` のdigestが一致するか（三者一致の前半）。
/// 実ファイルのハッシュは取得側が `expected_sha256` で確認する。
pub fn verify_sums_against_digest(
    sums: &BTreeMap<String, String>,
    release: &YtDlpRelease,
) -> Result<String, String> {
    let sums_hash = sums
        .get("yt-dlp")
        .ok_or_else(|| "チェックサム一覧にyt-dlp本体がありません".to_owned())?;
    let digest = release
        .binary
        .sha256
        .as_ref()
        .ok_or_else(|| "yt-dlp資産のdigestがありません".to_owned())?;
    if !sums_hash.eq_ignore_ascii_case(digest) {
        return Err("チェックサムとGitHubのdigestが一致しないため、更新を止めました".to_owned());
    }
    Ok(sums_hash.clone())
}

/// 現在の版より新しいリリースかどうか。ダウングレードはしない。
#[must_use]
pub fn ytdlp_update_available(latest: &str, current: &str) -> bool {
    is_newer_version(latest, current)
}

/// 署名検証がこのビルドで使えるか（画面とREADMEの表示用）。
#[must_use]
pub const fn ytdlp_signature_verification_available() -> bool {
    cfg!(feature = "ytdlp-signature")
}

/// `SHA2-256SUMS` の分離署名を、固定した公式公開鍵で検証する。
///
/// 鍵の指紋が固定値と一致することも確認する。署名が壊れている、
/// 別の鍵で署名されている、本文が1バイトでも違う場合は失敗する。
pub fn verify_ytdlp_sums_signature(sums: &[u8], signature: &[u8]) -> Result<(), String> {
    #[cfg(feature = "ytdlp-signature")]
    {
        use pgp::composed::{Deserializable, DetachedSignature, SignedPublicKey};
        use pgp::types::KeyDetails;
        use std::io::Cursor;

        let (key, _headers) = SignedPublicKey::from_armor_single(Cursor::new(YT_DLP_PUBLIC_KEY))
            .map_err(|error| format!("yt-dlp公式公開鍵を読み取れませんでした: {error}"))?;
        let fingerprint = key.fingerprint().to_string().to_ascii_uppercase();
        if fingerprint != YT_DLP_SIGNING_KEY_FINGERPRINT {
            return Err("yt-dlp公式公開鍵の指紋が一致しません".to_owned());
        }
        let detached = if signature.starts_with(b"-----BEGIN") {
            DetachedSignature::from_armor_single(Cursor::new(signature))
                .map(|(signature, _headers)| signature)
                .map_err(|error| format!("yt-dlpの署名を読み取れませんでした: {error}"))?
        } else {
            DetachedSignature::from_bytes(Cursor::new(signature))
                .map_err(|error| format!("yt-dlpの署名を読み取れませんでした: {error}"))?
        };
        detached
            .verify(&key, sums)
            .map_err(|error| format!("yt-dlpの署名検証に失敗しました。更新を止めます: {error}"))
    }
    #[cfg(not(feature = "ytdlp-signature"))]
    {
        let _ = (sums, signature);
        Err("このビルドでは署名検証が有効ではありません".to_owned())
    }
}

/// 画面へ渡すyt-dlp更新の状態。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)] // 画面表示用の状態そのもの
pub struct YtDlpUpdateState {
    /// 現在使っている版。
    pub current_version: Option<String>,
    /// 現在の版の由来（bundled / updated / previous / unknown）。
    pub source: String,
    /// アプリ同梱版。
    pub bundled_version: String,
    /// チャンネル（stable / nightly）。
    pub channel: String,
    /// 確認できた最新版。
    pub latest_version: Option<String>,
    /// 最終確認時刻（Unix秒）。
    pub last_checked_at_unix_seconds: Option<u64>,
    /// 現在より新しい版があるか。
    pub update_available: bool,
    /// 1世代前の版（戻せる場合）。
    pub previous_version: Option<String>,
    pub has_previous: bool,
    /// この端末で入れ替えまでできるか（Androidのみ）。
    pub supported: bool,
    /// 署名検証が使えるか。
    pub signature_verification: bool,
    /// 画面へ出す案内（確認失敗の理由等）。
    pub message: Option<String>,
}

impl YtDlpUpdateState {
    #[must_use]
    pub fn new(channel: YtDlpChannel) -> Self {
        Self {
            current_version: None,
            source: "unknown".to_owned(),
            bundled_version: BUNDLED_YT_DLP_VERSION.to_owned(),
            channel: channel.as_str().to_owned(),
            latest_version: None,
            last_checked_at_unix_seconds: None,
            update_available: false,
            previous_version: None,
            has_previous: false,
            supported: false,
            signature_verification: ytdlp_signature_verification_available(),
            message: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release_json(channel: YtDlpChannel, tag: &str) -> String {
        let asset = |name: &str, size: u64, digest: Option<String>| {
            serde_json::json!({
                "name": name,
                "size": size,
                "digest": digest,
                "browser_download_url": channel.asset_url(tag, name),
            })
        };
        serde_json::json!({
            "tag_name": tag,
            "name": format!("yt-dlp {tag}"),
            "published_at": "2026-12-12T00:00:00Z",
            "assets": [
                asset("yt-dlp", 3_200_000, Some(format!("sha256:{}", "a".repeat(64)))),
                asset("SHA2-256SUMS", 1200, None),
                asset("SHA2-256SUMS.sig", 600, None),
                asset("yt-dlp.exe", 10, None),
            ]
        })
        .to_string()
    }

    #[test]
    fn parses_stable_and_nightly_releases() {
        let release = parse_ytdlp_release_json(
            &release_json(YtDlpChannel::Stable, "2026.12.12"),
            YtDlpChannel::Stable,
        )
        .expect("stable");
        assert_eq!(release.version, "2026.12.12");
        assert_eq!(release.binary.sha256, Some("a".repeat(64)));
        let nightly = parse_ytdlp_release_json(
            &release_json(YtDlpChannel::Nightly, "2026.12.12.235104"),
            YtDlpChannel::Nightly,
        )
        .expect("nightly");
        assert_eq!(nightly.version, "2026.12.12.235104");
        // チャンネル違いのタグ形式は受け付けない。
        assert!(parse_ytdlp_release_json(
            &release_json(YtDlpChannel::Stable, "2026.12.12.235104"),
            YtDlpChannel::Stable,
        )
        .is_err());
    }

    #[test]
    fn asset_url_must_match_exactly() {
        let channel = YtDlpChannel::Stable;
        assert!(is_allowed_ytdlp_asset_url(
            "https://github.com/yt-dlp/yt-dlp/releases/download/2026.12.12/yt-dlp",
            channel,
            "2026.12.12",
            "yt-dlp",
        ));
        for url in [
            "https://github.com/yt-dlp/yt-dlp/releases/download/2026.12.12/yt-dlp.exe",
            "https://github.com/other/yt-dlp/releases/download/2026.12.12/yt-dlp",
            "https://github.com/yt-dlp/yt-dlp/releases/download/2026.12.12/yt-dlp?x=1",
            "http://github.com/yt-dlp/yt-dlp/releases/download/2026.12.12/yt-dlp",
            "https://objects.githubusercontent.com/abc/yt-dlp",
        ] {
            assert!(
                !is_allowed_ytdlp_asset_url(url, channel, "2026.12.12", "yt-dlp"),
                "{url}"
            );
        }
    }

    #[test]
    fn missing_digest_or_asset_is_rejected() {
        let mut value: serde_json::Value =
            serde_json::from_str(&release_json(YtDlpChannel::Stable, "2026.12.12")).expect("json");
        value["assets"][0]["digest"] = serde_json::Value::Null;
        assert!(parse_ytdlp_release_json(&value.to_string(), YtDlpChannel::Stable).is_err());
        let mut value: serde_json::Value =
            serde_json::from_str(&release_json(YtDlpChannel::Stable, "2026.12.12")).expect("json");
        value["assets"] = serde_json::json!([value["assets"][0].clone()]);
        assert!(parse_ytdlp_release_json(&value.to_string(), YtDlpChannel::Stable).is_err());
    }

    #[test]
    fn sums_parsing_is_strict() {
        let text = format!(
            "{}  yt-dlp\n{} *yt-dlp.exe\n",
            "a".repeat(64),
            "b".repeat(64)
        );
        let sums = parse_sha256sums(&text).expect("sums");
        assert_eq!(sums["yt-dlp"], "a".repeat(64));
        assert!(parse_sha256sums("xyz  yt-dlp\n").is_err());
        assert!(parse_sha256sums(&format!("{}  ../yt-dlp\n", "a".repeat(64))).is_err());
        assert!(parse_sha256sums(&format!("{0}  yt-dlp\n{0}  yt-dlp\n", "a".repeat(64))).is_err());
        assert!(parse_sha256sums("").is_err());
    }

    #[test]
    fn sums_and_digest_must_agree() {
        let release = parse_ytdlp_release_json(
            &release_json(YtDlpChannel::Stable, "2026.12.12"),
            YtDlpChannel::Stable,
        )
        .expect("release");
        let sums = parse_sha256sums(&format!("{}  yt-dlp\n", "a".repeat(64))).expect("sums");
        assert_eq!(
            verify_sums_against_digest(&sums, &release).expect("agree"),
            "a".repeat(64)
        );
        let sums = parse_sha256sums(&format!("{}  yt-dlp\n", "c".repeat(64))).expect("sums");
        assert!(verify_sums_against_digest(&sums, &release).is_err());
    }

    #[test]
    fn no_downgrade() {
        assert!(ytdlp_update_available("2026.12.12", "2025.11.12"));
        assert!(ytdlp_update_available("2026.12.12.235104", "2026.12.12"));
        assert!(!ytdlp_update_available("2026.12.12", "2026.12.12"));
        assert!(!ytdlp_update_available("2026.12.12", "2026.12.12.235104"));
        assert!(!ytdlp_update_available("2025.11.12", "2026.12.12"));
    }

    /// 公式リリースのメタデータ・SUMS・署名だけを取得して検証する手動テスト。
    /// 動画はダウンロードしない。通常のテストでは実行しない。
    #[test]
    #[ignore = "公式GitHub Releasesへ接続する手動テスト"]
    #[cfg(feature = "direct-download")]
    fn fetch_real_release_and_verify_signature() {
        use crate::direct::{
            fetch_bytes_limited, fetch_text_limited, DirectControl, DirectDownloadOptions,
        };
        use crate::update::UPDATE_ALLOWED_HOSTS;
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
            // 作業環境のDNSがベンチマーク用アドレスを返す場合があるため、
            // この手動テストだけ許可する。製品コードでは許可しない。
            allow_private_addresses: true,
            ..DirectDownloadOptions::default()
        };
        let control = DirectControl::new();
        for channel in [YtDlpChannel::Stable, YtDlpChannel::Nightly] {
            let json = fetch_text_limited(&channel.api_url(), 1024 * 1024, &options, &control)
                .expect("release json");
            let release = parse_ytdlp_release_json(&json, channel).expect("parse release");
            let sums = fetch_bytes_limited(
                &release.sums.download_url,
                MAX_YT_DLP_SUMS_BYTES,
                &options,
                &control,
            )
            .expect("sums");
            let signature = fetch_bytes_limited(
                &release.signature.download_url,
                MAX_YT_DLP_SIGNATURE_BYTES,
                &options,
                &control,
            )
            .expect("signature");
            verify_ytdlp_sums_signature(&sums, &signature).expect("signature verifies");
            let sums_text = String::from_utf8(sums.clone()).expect("sums utf8");
            let parsed = parse_sha256sums(&sums_text).expect("parse sums");
            verify_sums_against_digest(&parsed, &release).expect("digest agrees");
            // 改ざん1バイトで失敗すること。
            let mut tampered = sums.clone();
            tampered[0] ^= 1;
            assert!(verify_ytdlp_sums_signature(&tampered, &signature).is_err());
            println!(
                "{} {} binary={} bytes digest={:?}",
                channel.as_str(),
                release.version,
                release.binary.size_bytes,
                release.binary.sha256
            );
            if channel == YtDlpChannel::Stable {
                let dir = std::path::Path::new("/tmp/ydl-fixture");
                std::fs::create_dir_all(dir).expect("fixture dir");
                std::fs::write(dir.join("SHA2-256SUMS"), &sums).expect("write sums");
                std::fs::write(dir.join("SHA2-256SUMS.sig"), &signature).expect("write sig");
                std::fs::write(dir.join("version.txt"), &release.version).expect("write version");
            }
        }
    }

    /// 実リリース（2026.12.12）のSUMSと署名フィクスチャで検証する。
    /// フィクスチャは公式 `GitHub Releases` から取得したもの。
    #[cfg(feature = "ytdlp-signature")]
    fn decode_base64(text: &str) -> Vec<u8> {
        let mut values = Vec::new();
        for byte in text.bytes().filter(|byte| !byte.is_ascii_whitespace()) {
            if byte == b'=' {
                break;
            }
            let value = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => panic!("invalid base64 fixture"),
            };
            values.push(value);
        }
        let mut out = Vec::new();
        for chunk in values.chunks(4) {
            let mut buffer = [0_u8; 4];
            buffer[..chunk.len()].copy_from_slice(chunk);
            out.push((buffer[0] << 2) | (buffer[1] >> 4));
            if chunk.len() > 2 {
                out.push((buffer[1] << 4) | (buffer[2] >> 2));
            }
            if chunk.len() > 3 {
                out.push((buffer[2] << 6) | buffer[3]);
            }
        }
        out
    }

    #[test]
    #[cfg(feature = "ytdlp-signature")]
    fn real_release_signature_verifies_and_tamper_fails() {
        let sums = include_bytes!("../tests/fixtures/yt-dlp-2026.12.12-SHA2-256SUMS");
        // 署名はバイナリのため、リポジトリへはbase64テキストで置く。
        let signature = decode_base64(include_str!(
            "../tests/fixtures/yt-dlp-2026.12.12-SHA2-256SUMS.sig.b64"
        ));
        verify_ytdlp_sums_signature(sums, &signature).expect("real signature verifies");
        let mut tampered = sums.to_vec();
        tampered[0] ^= 1;
        assert!(verify_ytdlp_sums_signature(&tampered, &signature).is_err());
        let mut tampered_sig = signature.clone();
        let last = tampered_sig.len() - 1;
        tampered_sig[last] ^= 1;
        assert!(verify_ytdlp_sums_signature(sums, &tampered_sig).is_err());
        // SUMS内の本体ハッシュも読めること。
        let parsed = parse_sha256sums(std::str::from_utf8(sums).expect("utf8")).expect("sums");
        assert_eq!(
            parsed["yt-dlp"],
            "64dc23fcd1838b1c085d20b4e60c63add7d8847f93348f58f28dc91ddf9a07cf"
        );
    }
}
