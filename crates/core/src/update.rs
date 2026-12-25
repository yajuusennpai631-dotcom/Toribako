//! アプリ更新（GitHub Releases）の判定。
//!
//! 取得先はGitHub公式ドメインだけに限定する。個人情報や端末情報は
//! 送らない（User-Agentはアプリ名と版程度）。実際の取得は
//! `direct` モジュール（許可ホスト付き）が担当し、ここは
//! 版比較とリリースJSONの解析だけを持つ。

use serde::{Deserialize, Serialize};

/// 更新確認先リポジトリ。
pub const UPDATE_REPOSITORY: &str = "yajuusennpai631-dotcom/Toribako";
/// 最新リリース確認API。
pub const UPDATE_API_URL: &str =
    "https://api.github.com/repos/yajuusennpai631-dotcom/Toribako/releases/latest";
/// 更新取得で接続してよいGitHub公式ドメイン（リダイレクト先も含む）。
pub const UPDATE_ALLOWED_HOSTS: [&str; 5] = [
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

/// リリース資産の配信ドメイン（github.comからのリダイレクト先）。
/// 資産URLそのものとして受け付けるのは、github.comの対象リポジトリの
/// リリース資産パスか、この公式配信ドメインだけである。
pub const UPDATE_ASSET_HOSTS: [&str; 3] = [
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

/// 更新APKとして受け付ける大きさの上限（バイト）。
/// 現在のAPKは約65MBで、異常に大きい資産は取得前に止める。
pub const MAX_UPDATE_APK_BYTES: u64 = 512 * 1024 * 1024;

/// インストール画面を開けなかった理由を、画面向けの文へ直す。
///
/// Android側は `PERMISSION:` / `PATH:` / `NOT_FOUND:` / `OTHER:` の
/// 接頭辞で理由を返す。英語の生エラーや保存先パスは画面へ出さず、
/// 権限不足と保存場所の設定問題を区別する。
#[must_use]
pub fn format_install_update_error(message: &str) -> String {
    if let Some(detail) = message.strip_prefix("PERMISSION:") {
        return format!("インストール画面を開けませんでした。{}", detail.trim());
    }
    if message.starts_with("PATH:") {
        return "インストール画面を開けませんでした。更新ファイルの保存場所に問題があります。もう一度更新をダウンロードしてから試してください。".to_owned();
    }
    if message.starts_with("NOT_FOUND:") {
        return "更新ファイルが見つかりません。もう一度更新をダウンロードしてください。".to_owned();
    }
    "インストール画面を開けませんでした。もう一度試してください。".to_owned()
}

/// URLが更新取得の許可ドメイン（httpsのみ）かどうか。
#[must_use]
pub fn is_allowed_update_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return false;
    }
    // ポート指定付きは公式配信では使わないため受け付けない。
    if authority.contains(':') {
        return false;
    }
    let host = authority.to_ascii_lowercase();
    UPDATE_ALLOWED_HOSTS.contains(&host.as_str())
}

/// URLが更新APK資産として受け付けてよい形かどうか。
///
/// httpsのみ、認証情報（userinfo）なし、ポート指定なしで、
/// github.comの場合は対象リポジトリ
/// （`yajuusennpai631-dotcom/Toribako`）の
/// `/releases/download/` 配下だけに限る。配信ドメインの場合は
/// GitHub公式のものだけを受け付ける。api.github.comは資産の
/// 取得先ではないため受け付けない。
#[must_use]
pub fn is_allowed_update_asset_url(url: &str) -> bool {
    if !is_allowed_update_url(url) {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (rest, String::new()),
    };
    let host = authority.to_ascii_lowercase();
    if UPDATE_ASSET_HOSTS.contains(&host.as_str()) {
        return path.len() > 1;
    }
    if host != "github.com" {
        return false;
    }
    let prefix = format!("/{UPDATE_REPOSITORY}/releases/download/");
    let Some(asset_path) = path.strip_prefix(&prefix) else {
        return false;
    };
    // タグとファイル名が入っていること。パスを遡る表記は受け付けない。
    let lower = asset_path.to_ascii_lowercase();
    !asset_path.is_empty()
        && asset_path.contains('/')
        && !asset_path
            .split('/')
            .any(|part| part == ".." || part.is_empty())
        && !lower.contains("%2f")
        && !lower.contains("%5c")
        && !asset_path.contains('\\')
}

/// 版文字列（`0.1.5` や `v0.1.5`）を数値の組にする。
/// 不正な形式はNone。プレリリース表記（`-beta`等）の数値部分だけを返す。
/// 新旧比較には `is_newer_version` を使うこと（プレリリースは
/// 同じ数値の正式版より古く扱う）。
#[must_use]
pub fn parse_version(text: &str) -> Option<Vec<u64>> {
    parse_version_full(text).map(|parsed| parsed.core)
}

/// プレリリース識別子1つ分。数値だけの識別子は数値として比べる。
#[derive(Debug, Clone, PartialEq, Eq)]
enum PrereleasePart {
    Number(u64),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedVersion {
    core: Vec<u64>,
    /// 空なら正式版。プレリリースは同じcoreの正式版より古い。
    prerelease: Vec<PrereleasePart>,
}

/// 版文字列全体を解析する。ビルドメタデータ（`+...`）は比較に使わない。
fn parse_version_full(text: &str) -> Option<ParsedVersion> {
    let text = text.trim().trim_start_matches(['v', 'V']);
    let (text, _build) = match text.split_once('+') {
        Some((before, build)) => {
            if build.is_empty()
                || !build
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
            {
                return None;
            }
            (before, Some(build))
        }
        None => (text, None),
    };
    let (core_text, prerelease_text) = match text.split_once('-') {
        Some((core, prerelease)) => (core, Some(prerelease)),
        None => (text, None),
    };
    if core_text.is_empty() {
        return None;
    }
    let mut core = Vec::new();
    for part in core_text.split('.') {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        core.push(part.parse::<u64>().ok()?);
    }
    let mut prerelease = Vec::new();
    if let Some(prerelease_text) = prerelease_text {
        if prerelease_text.is_empty() {
            return None;
        }
        for part in prerelease_text.split('.') {
            if part.is_empty() || !part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                return None;
            }
            if part.chars().all(|c| c.is_ascii_digit()) {
                prerelease.push(PrereleasePart::Number(part.parse::<u64>().ok()?));
            } else {
                prerelease.push(PrereleasePart::Text(part.to_ascii_lowercase()));
            }
        }
    }
    (!core.is_empty()).then_some(ParsedVersion { core, prerelease })
}

/// `latest` が `current` より新しいか。どちらか不正ならfalse。
///
/// 規則（SemVerに準じる）:
/// - 数値部分を左から比べる（足りない桁は0として扱う）
/// - プレリリース（`-beta`等）は、同じ数値の正式版より古い。
///   例: `0.1.6-beta` は `0.1.6` より新しくなく、`0.1.5` よりは新しい
/// - プレリリース同士は識別子ごとに比べ、数値は数値として、
///   数値の識別子は文字列の識別子より古く、短い方が古い
/// - ビルドメタデータ（`+...`）は新旧に影響しない
#[must_use]
pub fn is_newer_version(latest: &str, current: &str) -> bool {
    let (Some(latest), Some(current)) = (parse_version_full(latest), parse_version_full(current))
    else {
        return false;
    };
    let len = latest.core.len().max(current.core.len());
    for index in 0..len {
        let left = latest.core.get(index).copied().unwrap_or_default();
        let right = current.core.get(index).copied().unwrap_or_default();
        if left != right {
            return left > right;
        }
    }
    match (latest.prerelease.is_empty(), current.prerelease.is_empty()) {
        // 同じ数値の正式版同士は新しくない。プレリリースを
        // 正式版より新しくも扱わない。
        (_, true) => false,
        // 正式版は同じ数値のプレリリースより新しい。
        (true, false) => true,
        (false, false) => {
            for index in 0..latest.prerelease.len().max(current.prerelease.len()) {
                match (latest.prerelease.get(index), current.prerelease.get(index)) {
                    (None, _) => return false,
                    (Some(_), None) => return true,
                    (Some(PrereleasePart::Number(left)), Some(PrereleasePart::Number(right))) => {
                        if left != right {
                            return left > right;
                        }
                    }
                    (Some(PrereleasePart::Number(_)), Some(PrereleasePart::Text(_))) => {
                        return false;
                    }
                    (Some(PrereleasePart::Text(_)), Some(PrereleasePart::Number(_))) => {
                        return true;
                    }
                    (Some(PrereleasePart::Text(left)), Some(PrereleasePart::Text(right))) => {
                        if left != right {
                            return left > right;
                        }
                    }
                }
            }
            false
        }
    }
}

/// リリース資産（APK）の表示・取得用情報。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateAsset {
    pub name: String,
    pub size_bytes: u64,
    /// ダウンロードURL（GitHub公式ドメインのみ）。
    pub download_url: String,
    /// SHA-256（16進64文字）。リリース資産のdigestがあれば入る。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// 最新リリースの要約（画面表示用）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReleaseInfo {
    /// タグ名（例: `v0.1.5`）。
    pub tag_name: String,
    /// 版（タグから `v` を除いたもの）。
    pub version: String,
    pub name: Option<String>,
    /// リリースノート要約（先頭だけ、制御文字除去済み）。
    pub notes_summary: Option<String>,
    pub html_url: Option<String>,
    pub published_at: Option<String>,
    /// arm64向けAPK資産。無ければNone。
    pub apk: Option<UpdateAsset>,
}

/// 長い16進文字列（SHA-256等）を画面表示向けに短くする。
fn shorten_long_hex(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut run = String::new();
    let flush = |run: &mut String, result: &mut String| {
        if run.len() >= 32 {
            result.push_str(&run[..8]);
            result.push('…');
        } else {
            result.push_str(run);
        }
        run.clear();
    };
    for c in text.chars() {
        if c.is_ascii_hexdigit() {
            run.push(c);
        } else {
            flush(&mut run, &mut result);
            result.push(c);
        }
    }
    flush(&mut run, &mut result);
    result
}

fn clean_summary(text: &str, max_chars: usize) -> Option<String> {
    let text = &shorten_long_hex(text);
    let cleaned: String = text
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let summary: String = trimmed.chars().take(max_chars).collect();
    Some(if trimmed.chars().count() > max_chars {
        format!("{summary}…")
    } else {
        summary
    })
}

/// GitHub Releases APIのJSONを解析する。
///
/// APK資産はarm64向け（名前にarm64を含む）だけを使う。arm64資産が
/// 無い場合は別ABIのAPKを選ばず、`apk` をNoneにして更新不可として
/// 知らせる。資産URLが対象リポジトリのリリース資産パス（または
/// GitHub公式配信ドメイン）でないもの、未署名と分かるもの、
/// 大きさ上限を超えるものは捨てる。
pub fn parse_release_json(json: &str) -> Result<ReleaseInfo, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|_| "更新情報を読み取れませんでした".to_owned())?;
    let tag_name = value["tag_name"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_owned();
    if parse_version_full(&tag_name).is_none() {
        return Err("更新情報の版が正しくありません".to_owned());
    }
    let version = tag_name.trim_start_matches(['v', 'V']).to_owned();
    let mut apk_candidates: Vec<UpdateAsset> = Vec::new();
    if let Some(assets) = value["assets"].as_array() {
        for asset in assets {
            let name = asset["name"].as_str().unwrap_or_default().to_owned();
            let lower_name = name.to_ascii_lowercase();
            // arm64向けだけを使う。別ABIや未署名APKは選ばない。
            #[allow(clippy::case_sensitive_file_extension_comparisons)]
            // lower_nameは小文字化済みのため
            if !lower_name.ends_with(".apk")
                || !lower_name.contains("arm64")
                || lower_name.contains("unsigned")
            {
                continue;
            }
            let size_bytes = asset["size"].as_u64().unwrap_or_default();
            if size_bytes > MAX_UPDATE_APK_BYTES {
                continue;
            }
            let download_url = asset["browser_download_url"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if !is_allowed_update_asset_url(&download_url) {
                continue;
            }
            let sha256 = asset["digest"]
                .as_str()
                .and_then(|digest| digest.strip_prefix("sha256:"))
                .map(str::to_ascii_lowercase)
                .filter(|digest| {
                    digest.len() == 64 && digest.chars().all(|c| c.is_ascii_hexdigit())
                });
            apk_candidates.push(UpdateAsset {
                name,
                size_bytes,
                download_url,
                sha256,
            });
        }
    }
    // 候補はarm64向けだけに絞ってある。無ければ更新不可（None）。
    let apk = apk_candidates.into_iter().next();
    Ok(ReleaseInfo {
        tag_name,
        version,
        name: value["name"]
            .as_str()
            .and_then(|text| clean_summary(text, 200)),
        notes_summary: value["body"]
            .as_str()
            .and_then(|text| clean_summary(text, 1000)),
        html_url: value["html_url"]
            .as_str()
            .filter(|url| is_allowed_update_url(url))
            .map(str::to_owned),
        published_at: value["published_at"].as_str().map(str::to_owned),
        apk,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_error_distinguishes_permission_and_path_without_raw_detail() {
        let permission = format_install_update_error(
            "PERMISSION:インストールの許可が必要です。設定で許可してください",
        );
        assert!(permission.contains("許可が必要です"));
        let path = format_install_update_error(
            "PATH:Failed to find configured root that contains /data/user/0/example/updates/app.apk",
        );
        assert!(path.contains("保存場所に問題"));
        assert!(!path.contains("Failed to find"));
        assert!(!path.contains("/data/user"));
        assert!(!path.contains("不明なアプリ"));
        let missing = format_install_update_error("NOT_FOUND:missing");
        assert!(missing.contains("見つかりません"));
        let other = format_install_update_error("OTHER:ActivityNotFoundException");
        assert!(!other.contains("ActivityNotFound"));
    }

    #[test]
    fn version_comparison() {
        assert!(is_newer_version("v0.1.5", "0.1.4"));
        assert!(is_newer_version("0.2.0", "0.1.9"));
        assert!(is_newer_version("1.0", "0.9.9"));
        assert!(!is_newer_version("v0.1.4", "0.1.4"));
        assert!(!is_newer_version("0.1.3", "0.1.4"));
        assert!(!is_newer_version("0.1", "0.1.0"));
        // 不正なタグは新しいとみなさない。
        assert!(!is_newer_version("latest", "0.1.4"));
        assert!(!is_newer_version("", "0.1.4"));
        assert!(!is_newer_version("v0.1.x", "0.1.4"));
        assert_eq!(parse_version("v0.1.5"), Some(vec![0, 1, 5]));
        assert_eq!(parse_version("release-1"), None);
    }

    #[test]
    fn allowed_update_hosts_only() {
        assert!(is_allowed_update_url(
            "https://api.github.com/repos/yajuusennpai631-dotcom/Toribako/releases/latest"
        ));
        assert!(is_allowed_update_url(
            "https://github.com/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.5/toribako.apk"
        ));
        assert!(is_allowed_update_url(
            "https://objects.githubusercontent.com/github-production-release-asset/x"
        ));
        assert!(!is_allowed_update_url("https://example.com/toribako.apk"));
        assert!(!is_allowed_update_url(
            "https://github.com.evil.example/toribako.apk"
        ));
        assert!(!is_allowed_update_url("http://github.com/toribako.apk"));
        assert!(!is_allowed_update_url(
            "https://user@github.com/toribako.apk"
        ));
        assert!(!is_allowed_update_url("https://github.com:8443/x.apk"));
    }

    #[test]
    fn parses_release_and_picks_arm64_apk_with_digest() {
        let json = serde_json::json!({
            "tag_name": "v0.1.5",
            "name": "Toribako 0.1.5",
            "body": "すずめ便を追加しました。",
            "html_url": "https://github.com/yajuusennpai631-dotcom/Toribako/releases/tag/v0.1.5",
            "published_at": "2026-12-26T00:00:00Z",
            "assets": [
                {"name": "toribako-x86_64.apk", "size": 10,
                 "browser_download_url": "https://github.com/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.5/toribako-x86_64.apk"},
                {"name": "toribako-0.1.5-arm64.apk", "size": 12345,
                 "digest": format!("sha256:{}", "a".repeat(64)),
                 "browser_download_url": "https://github.com/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.5/toribako-0.1.5-arm64.apk"},
                {"name": "evil-arm64.apk", "size": 1,
                 "browser_download_url": "https://example.com/evil.apk"}
            ]
        })
        .to_string();
        let release = parse_release_json(&json).expect("release");
        assert_eq!(release.version, "0.1.5");
        let apk = release.apk.expect("apk asset");
        assert_eq!(apk.name, "toribako-0.1.5-arm64.apk");
        assert_eq!(apk.size_bytes, 12345);
        assert_eq!(apk.sha256, Some("a".repeat(64)));
        assert!(release.notes_summary.is_some());
    }

    #[test]
    fn prerelease_is_not_newer_than_release() {
        // プレリリースは同じ数値の正式版より新しく扱わない。
        assert!(!is_newer_version("v0.1.6-beta", "0.1.6"));
        assert!(!is_newer_version("v0.1.6-beta.1", "0.1.6"));
        assert!(!is_newer_version("v0.1.6-rc.1", "0.1.6"));
        // 数値が進んだプレリリースは、前の正式版よりは新しい。
        assert!(is_newer_version("v0.1.6-beta", "0.1.5"));
        // 正式版は同じ数値のプレリリースより新しい（更新として出す）。
        assert!(is_newer_version("v0.1.6", "0.1.6-beta"));
        // プレリリース同士の比較。
        assert!(is_newer_version("v0.1.6-beta.2", "0.1.6-beta.1"));
        assert!(is_newer_version("v0.1.6-beta", "0.1.6-alpha"));
        assert!(is_newer_version("v0.1.6-alpha.1", "0.1.6-alpha"));
        assert!(!is_newer_version("v0.1.6-alpha", "0.1.6-alpha.1"));
        assert!(!is_newer_version("v0.1.6-beta", "0.1.6-beta"));
        // ビルドメタデータは新旧に影響しない。
        assert!(!is_newer_version("v0.1.6+build.9", "0.1.6"));
        assert!(is_newer_version("v0.1.7+build.9", "0.1.6"));
        // 不正なプレリリース表記は新しいとみなさない。
        assert!(!is_newer_version("v0.1.9-", "0.1.6"));
        assert!(!is_newer_version("v0.1.9-beta!", "0.1.6"));
    }

    #[test]
    fn asset_url_is_limited_to_this_repository() {
        let base = "https://github.com/yajuusennpai631-dotcom/Toribako/releases/download";
        assert!(is_allowed_update_asset_url(&format!(
            "{base}/v0.1.6/toribako-0.1.6-arm64.apk"
        )));
        // 公式配信ドメインは資産として受け付ける（リダイレクト先）。
        assert!(is_allowed_update_asset_url(
            "https://objects.githubusercontent.com/github-production-release-asset/1/abc?jwt=x"
        ));
        assert!(is_allowed_update_asset_url(
            "https://release-assets.githubusercontent.com/github-production-release-asset/1/abc"
        ));
        // 他リポジトリ・他パス・http降格・ポート・userinfoは拒否する。
        for url in [
            "https://github.com/other/Toribako/releases/download/v0.1.6/a-arm64.apk",
            "https://github.com/yajuusennpai631-dotcom/Other/releases/download/v0.1.6/a-arm64.apk",
            "https://github.com/yajuusennpai631-dotcom/Toribako/releases/tag/v0.1.6",
            "https://github.com/yajuusennpai631-dotcom/Toribako/archive/refs/tags/v0.1.6.zip",
            "http://github.com/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.6/a-arm64.apk",
            "https://github.com:8443/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.6/a-arm64.apk",
            "https://user@github.com/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.6/a-arm64.apk",
            "https://api.github.com/repos/yajuusennpai631-dotcom/Toribako/releases/assets/1",
            "https://github.com.evil.example/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.6/a-arm64.apk",
            "https://objects.githubusercontent.com.evil.example/abc",
        ] {
            assert!(!is_allowed_update_asset_url(url), "拒否するはず: {url}");
        }
        let downgrade = format!("{base}/v0.1.6/a-arm64.apk").replacen("https://", "http://", 1);
        assert!(!is_allowed_update_asset_url(&downgrade));
    }

    #[test]
    fn no_arm64_asset_means_no_update_apk() {
        // 別ABIだけのリリースでは、別ABIのAPKを選ばない。
        let json = serde_json::json!({
            "tag_name": "v0.1.6",
            "assets": [
                {"name": "toribako-0.1.6-x86_64.apk", "size": 10,
                 "browser_download_url": "https://github.com/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.6/toribako-0.1.6-x86_64.apk"},
                {"name": "toribako-0.1.6.apk", "size": 10,
                 "browser_download_url": "https://github.com/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.6/toribako-0.1.6.apk"},
                {"name": "toribako-0.1.6-arm64-unsigned.apk", "size": 10,
                 "browser_download_url": "https://github.com/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.6/toribako-0.1.6-arm64-unsigned.apk"}
            ]
        })
        .to_string();
        let release = parse_release_json(&json).expect("release");
        assert_eq!(release.apk, None);
    }

    #[test]
    fn oversize_or_foreign_asset_is_dropped() {
        let json = serde_json::json!({
            "tag_name": "v0.1.6",
            "assets": [
                {"name": "toribako-0.1.6-arm64.apk", "size": MAX_UPDATE_APK_BYTES + 1,
                 "browser_download_url": "https://github.com/yajuusennpai631-dotcom/Toribako/releases/download/v0.1.6/toribako-0.1.6-arm64.apk"},
                {"name": "other-arm64.apk", "size": 10,
                 "browser_download_url": "https://github.com/other/Repo/releases/download/v0.1.6/other-arm64.apk"}
            ]
        })
        .to_string();
        let release = parse_release_json(&json).expect("release");
        assert_eq!(release.apk, None);
    }

    #[test]
    fn rejects_invalid_tag() {
        assert!(parse_release_json(r#"{"tag_name":"nightly"}"#).is_err());
        assert!(parse_release_json("not json").is_err());
    }
    #[test]
    fn notes_summary_shortens_sha256() {
        let body = format!("修正しました。SHA-256: {}", "a".repeat(64));
        let summary = clean_summary(&body, 1000).expect("summary");
        assert!(!summary.contains(&"a".repeat(64)), "{summary}");
        assert!(summary.contains("aaaaaaaa…"), "{summary}");
    }
}
