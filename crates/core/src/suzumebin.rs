//! すずめ便（Suzumebin）経路の判定。
//!
//! 「どのURL・どの形式なら、yt-dlpを介さず直接取得エンジン
//! （`direct` モジュール）で取れるか」と「扱えない場合はなぜ標準経路へ
//! 戻すか」を決める。実際のHTTP取得は `direct` モジュール、
//! 実行の配線はengineクレートが担当する。
//!
//! 安全境界:
//! - 形式の直接URLと追加ヘッダーはメモリ上だけに置く。画面へは返さず
//!   （`MediaFormat` 側でシリアライズ対象外）、履歴・設定・状態ファイルへも
//!   残さない
//! - 認証情報（Authorization / Cookie等）を含むヘッダーが要る形式は
//!   扱わず、標準経路へ戻す
//! - HLS / DASH（フラグメント並列取得）は未実装のため、
//!   マニフェスト形式は標準経路へ戻す。理由はPLAN.md / README.mdにも書く
//! - 字幕・サムネイル・メタデータの埋め込みはすずめ便では行わない。
//!   経路（直接リンク・ページ候補・yt-dlp形式）によらず、埋め込み要求が
//!   あれば標準経路へ戻して通知する。黙って無視しない。
//!   そのため設定の `embed_metadata` 既定はfalseにし、既定のままでは
//!   すずめ便が効くようにしている（settingsモジュール参照）

use crate::info::{MediaFormat, MediaInfo};
use crate::{DownloadKind, Quality};
use serde::{Deserialize, Serialize};

/// 直接メディアリンクとして扱う拡張子。
pub const DIRECT_MEDIA_EXTENSIONS: [&str; 12] = [
    "mp4", "webm", "m4v", "mov", "mkv", "mp3", "m4a", "aac", "ogg", "opus", "wav", "flac",
];

/// URLのパス末尾が直接メディアファイルらしいか。
/// クエリ（署名等）は見ない。http/https以外は対象外。
#[must_use]
pub fn is_direct_media_url(url: &str) -> bool {
    let url = url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return false;
    }
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let Some(file_name) = path.rsplit('/').next() else {
        return false;
    };
    let Some((_, extension)) = file_name.rsplit_once('.') else {
        return false;
    };
    DIRECT_MEDIA_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
}

/// ページ探索で見つけた候補の、画面へ返してよい表示用情報。
/// 候補URL自体は含めない。選択は `id` で受け、URLはエンジンが
/// メモリ上にだけ保持する（履歴・設定・状態ファイルへ残さない）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaCandidate {
    /// 候補ID。エンジンが発行し、一定時間で失効する。
    pub id: String,
    /// 表示用タイトル（ファイル名やページタイトルから作る）。
    pub title: String,
    /// 形式（拡張子。小文字。例: `mp4`）。
    pub format: String,
    /// 大きさの推定（バイト）。分からなければNone。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

/// すずめ便で扱えず、標準経路へ戻す理由。
/// 画面へは `notice()` の文で知らせる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuzumebinFallback {
    /// HLS / DASH等のマニフェスト・フラグメント形式。
    ManifestProtocol,
    /// 映像と音声が分かれていて結合が要る。
    NeedsMerge,
    /// 字幕・サムネイル・メタデータの埋め込みが要求されている。
    EmbedRequested,
    /// プレイリスト全体の取得。
    Playlist,
    /// 直接URLが無い、またはhttp/httpsでない、認証情報付き。
    NoDirectUrl,
    /// 認証ヘッダー等、すずめ便で送れないヘッダーが要る。
    UnsupportedHeaders,
    /// DRM付き、またはライブ配信。
    ProtectedOrLive,
    /// 希望に合う単一ファイル形式が無い。
    NoSuitableFormat,
}

impl SuzumebinFallback {
    /// 画面へ出す通知文。「標準へ戻した」ことが分かる文にする。
    #[must_use]
    pub fn notice(self) -> &'static str {
        match self {
            Self::ManifestProtocol => {
                "この形式はすずめ便で扱えないため、標準の方法でダウンロードします"
            }
            Self::NeedsMerge => {
                "映像と音声の結合が必要なため、すずめ便ではなく標準の方法でダウンロードします"
            }
            Self::EmbedRequested => {
                "字幕・サムネイル・メタデータの埋め込みはすずめ便でできないため、標準の方法でダウンロードします"
            }
            Self::Playlist => {
                "プレイリストはすずめ便で扱えないため、標準の方法でダウンロードします"
            }
            Self::NoDirectUrl => {
                "直接取得できるURLが見つからないため、標準の方法でダウンロードします"
            }
            Self::UnsupportedHeaders => {
                "この形式は認証情報などが必要なため、すずめ便ではなく標準の方法でダウンロードします"
            }
            Self::ProtectedOrLive => {
                "この配信はすずめ便で扱えないため、標準の方法でダウンロードします"
            }
            Self::NoSuitableFormat => {
                "すずめ便で取得できる形式が無いため、標準の方法でダウンロードします"
            }
        }
    }
}

/// yt-dlp情報から選んだ、すずめ便で取得できる単一ファイル形式。
/// `url` と `headers` は署名・認証情報を含みうるためメモリ上だけに置く。
#[derive(Debug, Clone, PartialEq)]
pub struct SelectedDirectFormat {
    pub url: String,
    /// 拡張子（小文字）。保存ファイル名に使う。
    pub ext: String,
    pub size_bytes: Option<u64>,
    pub height: Option<u32>,
    /// 送ってよい追加ヘッダーだけ（User-Agent等）。保存しない。
    pub headers: Vec<(String, String)>,
}

/// 埋め込み要求の有無。すずめ便は埋め込みができない。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // 利用者が選ぶ独立したオン・オフのため
pub struct EmbedRequests {
    pub subtitles: bool,
    pub metadata: bool,
    pub thumbnail: bool,
}

impl EmbedRequests {
    #[must_use]
    pub fn any(self) -> bool {
        self.subtitles || self.metadata || self.thumbnail
    }
}

/// 埋め込み要求がある場合に、標準経路へ戻す通知文を返す。
/// 直接リンク・ページ候補経路でも、埋め込み指定を黙って無視せず
/// この通知を出して標準経路へ戻すために使う。
#[must_use]
pub fn embed_fallback_notice(embed: EmbedRequests) -> Option<&'static str> {
    embed
        .any()
        .then(|| SuzumebinFallback::EmbedRequested.notice())
}

/// 送ってよいヘッダー名（小文字）。これ以外が要る形式は標準へ戻す。
const ALLOWED_HEADERS: [&str; 5] = [
    "user-agent",
    "accept",
    "accept-language",
    "referer",
    "origin",
];

fn filtered_headers(
    headers: &[(String, String)],
) -> Result<Vec<(String, String)>, SuzumebinFallback> {
    let mut kept = Vec::new();
    for (name, value) in headers {
        if !ALLOWED_HEADERS.contains(&name.to_ascii_lowercase().as_str())
            || value.chars().any(char::is_control)
        {
            return Err(SuzumebinFallback::UnsupportedHeaders);
        }
        kept.push((name.clone(), value.clone()));
    }
    Ok(kept)
}

/// 直接URLとして使えるか（http/https、認証情報なし）。
fn usable_direct_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.is_empty() && !authority.contains('@')
}

fn format_ext(format: &MediaFormat) -> Option<String> {
    if let Some(ext) = &format.ext {
        let ext = ext.trim().to_ascii_lowercase();
        if !ext.is_empty() {
            return Some(ext);
        }
    }
    let url = format.direct_url.as_deref()?;
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let file_name = path.rsplit('/').next()?;
    let (_, extension) = file_name.rsplit_once('.')?;
    let extension = extension.to_ascii_lowercase();
    (!extension.is_empty() && extension.len() <= 8).then_some(extension)
}

/// 形式1件がすずめ便で取得できるか。できる場合は選択結果を返す。
fn check_format(format: &MediaFormat) -> Result<SelectedDirectFormat, SuzumebinFallback> {
    if format.has_drm == Some(true) {
        return Err(SuzumebinFallback::ProtectedOrLive);
    }
    if format.has_fragments || format.manifest_url.is_some() {
        return Err(SuzumebinFallback::ManifestProtocol);
    }
    if let Some(protocol) = &format.protocol {
        let protocol = protocol.to_ascii_lowercase();
        if protocol.contains("m3u8")
            || protocol.contains("dash")
            || protocol.contains("manifest")
            || protocol.contains("fragment")
        {
            return Err(SuzumebinFallback::ManifestProtocol);
        }
        if !matches!(protocol.as_str(), "http" | "https") {
            return Err(SuzumebinFallback::NoDirectUrl);
        }
    }
    let Some(url) = format
        .direct_url
        .as_deref()
        .filter(|url| usable_direct_url(url))
    else {
        return Err(SuzumebinFallback::NoDirectUrl);
    };
    let Some(ext) = format_ext(format) else {
        return Err(SuzumebinFallback::NoSuitableFormat);
    };
    if matches!(ext.as_str(), "m3u8" | "mpd" | "mhtml") {
        return Err(SuzumebinFallback::ManifestProtocol);
    }
    if !DIRECT_MEDIA_EXTENSIONS.contains(&ext.as_str()) && ext != "ts" {
        return Err(SuzumebinFallback::NoSuitableFormat);
    }
    let headers = filtered_headers(&format.http_headers)?;
    Ok(SelectedDirectFormat {
        url: url.to_owned(),
        ext,
        size_bytes: format.size_bytes(),
        height: format.height,
        headers,
    })
}

fn format_score(format: &MediaFormat) -> (u32, u64, u64) {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let tbr = format.tbr.unwrap_or_default().max(0.0) as u64;
    (
        format.height.unwrap_or_default(),
        tbr,
        format.size_bytes().unwrap_or_default(),
    )
}

/// yt-dlpで取得した動画情報から、すずめ便で取得できる形式を選ぶ。
///
/// 選べるのは「単一ファイルで、映像と音声が入っている（動画の場合）」
/// 形式だけ。映像・音声分離、HLS/DASH、埋め込み要求、プレイリスト、
/// DRM・ライブ、認証ヘッダー必須の場合は理由付きでErrを返し、
/// 呼び出し側は失敗させず標準経路へ戻して通知すること。
pub fn select_direct_format(
    info: &MediaInfo,
    kind: DownloadKind,
    quality: Quality,
    embed: EmbedRequests,
    playlist: bool,
) -> Result<SelectedDirectFormat, SuzumebinFallback> {
    if playlist || info.is_playlist() {
        return Err(SuzumebinFallback::Playlist);
    }
    if embed.any() {
        return Err(SuzumebinFallback::EmbedRequested);
    }
    if info.is_live == Some(true) {
        return Err(SuzumebinFallback::ProtectedOrLive);
    }

    // 形式一覧が無いサイトでは、情報自体の直接URLを使う。
    if info.formats.is_empty() {
        let format = MediaFormat {
            ext: info.ext.clone(),
            protocol: info.protocol.clone(),
            direct_url: info.direct_url.clone(),
            manifest_url: info.manifest_url.clone(),
            http_headers: info.http_headers.clone(),
            has_fragments: info.has_fragments,
            ..MediaFormat::default()
        };
        return check_format(&format);
    }

    let max_height = match quality {
        Quality::Best => None,
        Quality::MaxHeight(height) => Some(height),
    };
    let mut candidates: Vec<(&MediaFormat, SelectedDirectFormat)> = Vec::new();
    let mut saw_manifest = false;
    let mut saw_separate = false;
    let mut saw_unsupported_headers = false;
    for format in &info.formats {
        let suitable = match kind {
            DownloadKind::Video => {
                if format.has_video() && !format.has_audio() {
                    saw_separate = true;
                }
                format.has_video()
                    && format.has_audio()
                    && max_height.is_none_or(|limit| format.height.is_none_or(|h| h <= limit))
            }
            DownloadKind::Audio => format.is_audio_only(),
        };
        if !suitable {
            continue;
        }
        match check_format(format) {
            Ok(selected) => candidates.push((format, selected)),
            Err(SuzumebinFallback::ManifestProtocol) => saw_manifest = true,
            Err(SuzumebinFallback::UnsupportedHeaders) => saw_unsupported_headers = true,
            Err(_) => {}
        }
    }
    candidates.sort_by_key(|(format, _)| format_score(format));
    if let Some((_, selected)) = candidates.pop() {
        return Ok(selected);
    }
    // 理由の優先順位: 結合が必要 > マニフェスト > ヘッダー > その他。
    if kind == DownloadKind::Video && saw_separate {
        return Err(SuzumebinFallback::NeedsMerge);
    }
    if saw_manifest {
        return Err(SuzumebinFallback::ManifestProtocol);
    }
    if saw_unsupported_headers {
        return Err(SuzumebinFallback::UnsupportedHeaders);
    }
    Err(SuzumebinFallback::NoSuitableFormat)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(json: serde_json::Value) -> MediaFormat {
        serde_json::from_value(json).expect("format json")
    }

    fn make_info(formats: Vec<MediaFormat>) -> MediaInfo {
        MediaInfo {
            title: Some("テスト".to_owned()),
            formats,
            ..MediaInfo::default()
        }
    }

    fn combined(height: u32) -> MediaFormat {
        format(serde_json::json!({
            "format_id": format!("c{height}"),
            "ext": "mp4",
            "height": height,
            "vcodec": "avc1",
            "acodec": "mp4a",
            "protocol": "https",
            "url": format!("https://cdn.example.com/v{height}.mp4?sig=secret"),
            "filesize": 1000 + height,
        }))
    }

    #[test]
    fn direct_media_url_detection() {
        assert!(is_direct_media_url(
            "https://example.com/a/movie.MP4?token=x"
        ));
        assert!(is_direct_media_url("http://example.com/song.m4a"));
        assert!(!is_direct_media_url("https://example.com/watch?v=abc"));
        assert!(!is_direct_media_url("https://example.com/movie.mp4.html"));
        assert!(!is_direct_media_url("ftp://example.com/movie.mp4"));
    }

    #[test]
    fn selects_best_combined_within_height() {
        let info = make_info(vec![combined(360), combined(720), combined(1080)]);
        let selected = select_direct_format(
            &info,
            DownloadKind::Video,
            Quality::MaxHeight(720),
            EmbedRequests::default(),
            false,
        )
        .expect("selected");
        assert_eq!(selected.height, Some(720));
        assert_eq!(selected.ext, "mp4");
        // 直接URLはメモリ上だけ。シリアライズした情報には出ない。
        let json = serde_json::to_string(&info).expect("serialize info");
        assert!(!json.contains("sig=secret"));
        assert!(!json.contains("cdn.example.com"));
    }

    #[test]
    fn separate_video_audio_falls_back_for_merge() {
        let info = make_info(vec![
            format(serde_json::json!({
                "ext": "mp4", "height": 1080, "vcodec": "avc1", "acodec": "none",
                "protocol": "https", "url": "https://cdn.example.com/v.mp4"
            })),
            format(serde_json::json!({
                "ext": "m4a", "vcodec": "none", "acodec": "mp4a",
                "protocol": "https", "url": "https://cdn.example.com/a.m4a"
            })),
        ]);
        assert_eq!(
            select_direct_format(
                &info,
                DownloadKind::Video,
                Quality::Best,
                EmbedRequests::default(),
                false
            ),
            Err(SuzumebinFallback::NeedsMerge)
        );
        // 音声のみなら音声形式を直接取得できる。
        let selected = select_direct_format(
            &info,
            DownloadKind::Audio,
            Quality::Best,
            EmbedRequests::default(),
            false,
        )
        .expect("audio selected");
        assert_eq!(selected.ext, "m4a");
    }

    #[test]
    fn hls_dash_and_fragments_fall_back() {
        for format_json in [
            serde_json::json!({
                "ext": "mp4", "height": 720, "vcodec": "avc1", "acodec": "mp4a",
                "protocol": "m3u8_native", "url": "https://cdn.example.com/v.m3u8"
            }),
            serde_json::json!({
                "ext": "mp4", "height": 720, "vcodec": "avc1", "acodec": "mp4a",
                "protocol": "http_dash_segments", "url": "https://cdn.example.com/v.mp4",
                "manifest_url": "https://cdn.example.com/v.mpd"
            }),
            serde_json::json!({
                "ext": "mp4", "height": 720, "vcodec": "avc1", "acodec": "mp4a",
                "protocol": "https", "url": "https://cdn.example.com/v.mp4",
                "fragments": [{"url": "https://cdn.example.com/f1.ts"}]
            }),
        ] {
            let info = make_info(vec![format(format_json)]);
            assert_eq!(
                select_direct_format(
                    &info,
                    DownloadKind::Video,
                    Quality::Best,
                    EmbedRequests::default(),
                    false
                ),
                Err(SuzumebinFallback::ManifestProtocol)
            );
        }
    }

    #[test]
    fn embed_playlist_live_and_auth_headers_fall_back() {
        let info = make_info(vec![combined(720)]);
        assert_eq!(
            select_direct_format(
                &info,
                DownloadKind::Video,
                Quality::Best,
                EmbedRequests {
                    metadata: true,
                    ..EmbedRequests::default()
                },
                false
            ),
            Err(SuzumebinFallback::EmbedRequested)
        );
        assert_eq!(
            select_direct_format(
                &info,
                DownloadKind::Video,
                Quality::Best,
                EmbedRequests::default(),
                true
            ),
            Err(SuzumebinFallback::Playlist)
        );

        let mut live = info.clone();
        live.is_live = Some(true);
        assert_eq!(
            select_direct_format(
                &live,
                DownloadKind::Video,
                Quality::Best,
                EmbedRequests::default(),
                false
            ),
            Err(SuzumebinFallback::ProtectedOrLive)
        );

        let auth = make_info(vec![format(serde_json::json!({
            "ext": "mp4", "height": 720, "vcodec": "avc1", "acodec": "mp4a",
            "protocol": "https", "url": "https://cdn.example.com/v.mp4",
            "http_headers": {"Authorization": "Bearer secret", "User-Agent": "UA"}
        }))]);
        assert_eq!(
            select_direct_format(
                &auth,
                DownloadKind::Video,
                Quality::Best,
                EmbedRequests::default(),
                false
            ),
            Err(SuzumebinFallback::UnsupportedHeaders)
        );
        // User-Agent等の無害なヘッダーは送ってよいものとして残す。
        let benign = make_info(vec![format(serde_json::json!({
            "ext": "mp4", "height": 720, "vcodec": "avc1", "acodec": "mp4a",
            "protocol": "https", "url": "https://cdn.example.com/v.mp4",
            "http_headers": {"User-Agent": "UA", "Accept": "*/*"}
        }))]);
        let selected = select_direct_format(
            &benign,
            DownloadKind::Video,
            Quality::Best,
            EmbedRequests::default(),
            false,
        )
        .expect("benign headers selected");
        assert_eq!(selected.headers.len(), 2);
    }

    #[test]
    fn credential_url_and_missing_url_fall_back() {
        let credential = make_info(vec![format(serde_json::json!({
            "ext": "mp4", "height": 720, "vcodec": "avc1", "acodec": "mp4a",
            "protocol": "https", "url": "https://user:pass@cdn.example.com/v.mp4"
        }))]);
        assert!(select_direct_format(
            &credential,
            DownloadKind::Video,
            Quality::Best,
            EmbedRequests::default(),
            false
        )
        .is_err());
        let missing = make_info(vec![format(serde_json::json!({
            "ext": "mp4", "height": 720, "vcodec": "avc1", "acodec": "mp4a"
        }))]);
        assert_eq!(
            select_direct_format(
                &missing,
                DownloadKind::Video,
                Quality::Best,
                EmbedRequests::default(),
                false
            ),
            Err(SuzumebinFallback::NoSuitableFormat)
        );
    }

    #[test]
    fn embed_notice_covers_every_embed_kind() {
        assert_eq!(embed_fallback_notice(EmbedRequests::default()), None);
        for embed in [
            EmbedRequests {
                subtitles: true,
                ..EmbedRequests::default()
            },
            EmbedRequests {
                metadata: true,
                ..EmbedRequests::default()
            },
            EmbedRequests {
                thumbnail: true,
                ..EmbedRequests::default()
            },
        ] {
            let notice = embed_fallback_notice(embed).expect("notice");
            assert!(notice.contains("標準"), "{notice}");
            assert!(notice.contains("埋め込み"), "{notice}");
        }
    }

    #[test]
    fn top_level_direct_url_is_used_without_formats() {
        let info: MediaInfo = serde_json::from_value(serde_json::json!({
            "title": "単体ファイル",
            "ext": "mp4",
            "protocol": "https",
            "url": "https://cdn.example.com/movie.mp4?sig=secret"
        }))
        .expect("info json");
        let selected = select_direct_format(
            &info,
            DownloadKind::Video,
            Quality::Best,
            EmbedRequests::default(),
            false,
        )
        .expect("selected");
        assert_eq!(selected.ext, "mp4");
        let json = serde_json::to_string(&info).expect("serialize info");
        assert!(!json.contains("sig=secret"));
    }
}
