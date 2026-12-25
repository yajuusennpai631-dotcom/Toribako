//! yt-dlpの `--dump-single-json` 出力を受ける型。
//!
//! サイトごとに欠ける項目や、数値と文字列の揺れがあるため、
//! ほとんどの項目は任意にし、型の揺れも吸収する。
//! 形式ごとの直接URLは署名付きのことがあるため、そもそも保持しない。

use crate::suzumebin::MediaCandidate;
use crate::CoreError;
use serde::{Deserialize, Deserializer, Serialize};

/// 動画情報JSONとして受け付ける上限（バイト）。
/// プレイリストや形式が多いサイトでも、通常はこれに収まる。
pub const MAX_MEDIA_INFO_BYTES: usize = 16 * 1024 * 1024;
/// 保持する形式一覧の上限件数。
pub const MAX_FORMATS: usize = 512;
/// 保持するプレイリスト項目の上限件数。
pub const MAX_PLAYLIST_ENTRIES: usize = 1000;

/// 動画、またはプレイリスト全体の情報。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaInfo {
    #[serde(deserialize_with = "flexible_string")]
    pub id: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub title: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub uploader: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub channel: Option<String>,
    /// 投稿者の別名。サイトによっては `uploader` / `channel` が無く、
    /// 音楽系では `artist`、その他では `creator` 等だけが入る。
    /// 配列で来る場合もあるため、文字列・配列の両方を受ける。
    #[serde(deserialize_with = "flexible_string_or_list")]
    pub artist: Option<String>,
    #[serde(deserialize_with = "flexible_string_or_list")]
    pub artists: Option<String>,
    #[serde(deserialize_with = "flexible_string_or_list")]
    pub creator: Option<String>,
    #[serde(deserialize_with = "flexible_string_or_list")]
    pub creators: Option<String>,
    #[serde(deserialize_with = "flexible_string_or_list")]
    pub album_artist: Option<String>,
    #[serde(deserialize_with = "flexible_string_or_list")]
    pub composer: Option<String>,
    /// 長さ（秒）。yt-dlpの `duration` に対応する。
    #[serde(rename = "duration", deserialize_with = "flexible_f64")]
    pub duration_seconds: Option<f64>,
    #[serde(deserialize_with = "flexible_string")]
    pub thumbnail: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub webpage_url: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub extractor: Option<String>,
    #[serde(rename = "_type", deserialize_with = "flexible_string")]
    pub media_type: Option<String>,
    #[serde(deserialize_with = "formats_or_empty")]
    pub formats: Vec<MediaFormat>,
    #[serde(deserialize_with = "entries_or_empty")]
    pub entries: Vec<PlaylistEntry>,
    /// ライブ配信か。
    #[serde(deserialize_with = "flexible_bool")]
    pub is_live: Option<bool>,
    /// 形式一覧が無い単体ファイルの場合の拡張子・プロトコル。
    #[serde(deserialize_with = "flexible_string")]
    pub ext: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub protocol: Option<String>,
    /// 単体ファイルの直接URL。署名付きのことがあるため、画面へは返さず
    /// （シリアライズ対象外）、履歴・設定・状態ファイルへも残さない。
    /// すずめ便経路の判定にメモリ上だけで使う。
    #[serde(rename = "url", skip_serializing, deserialize_with = "flexible_string")]
    pub direct_url: Option<String>,
    /// HLS/DASHマニフェストURL。直接URLと同じく画面へ返さない。
    #[serde(skip_serializing, deserialize_with = "flexible_string")]
    pub manifest_url: Option<String>,
    /// 取得に要る追加ヘッダー。認証情報を含みうるため画面へ返さない。
    #[serde(skip_serializing, deserialize_with = "headers_or_empty", default)]
    pub http_headers: Vec<(String, String)>,
    /// フラグメント分割形式かどうか（中身は保持しない）。
    #[serde(
        rename = "fragments",
        skip_serializing,
        deserialize_with = "non_empty_array",
        default
    )]
    pub has_fragments: bool,
    /// すずめ便のページ探索で見つけた候補（表示用情報だけ。URLは含めない）。
    /// yt-dlpの情報には無い項目で、エンジンが足す。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<MediaCandidate>,
    /// 形式一覧が上限を超えて切り捨てられたか。
    #[serde(skip)]
    pub formats_truncated: bool,
    /// プレイリスト項目が上限を超えて切り捨てられたか。
    #[serde(skip)]
    pub entries_truncated: bool,
}

impl MediaInfo {
    /// 表示用のタイトル。無ければ代替文を返す。
    #[must_use]
    pub fn display_title(&self) -> &str {
        self.title.as_deref().unwrap_or("タイトル不明")
    }

    /// 投稿者名。`uploader`、`channel`、`artist`、`creator` 等の
    /// 別名を順に見る。どれも無ければNone（画面では省略する）。
    #[must_use]
    pub fn uploader_or_channel(&self) -> Option<&str> {
        self.uploader
            .as_deref()
            .or(self.channel.as_deref())
            .or(self.artist.as_deref())
            .or(self.artists.as_deref())
            .or(self.creator.as_deref())
            .or(self.creators.as_deref())
            .or(self.album_artist.as_deref())
            .or(self.composer.as_deref())
    }

    /// プレイリストかどうか。
    #[must_use]
    pub fn is_playlist(&self) -> bool {
        !self.entries.is_empty()
            || matches!(self.media_type.as_deref(), Some("playlist" | "multi_video"))
    }
}

/// ダウンロード形式1件の概要。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaFormat {
    #[serde(deserialize_with = "flexible_string")]
    pub format_id: Option<String>,
    /// yt-dlpが作る表示用ラベル（例: `137 - 1920x1080 (1080p)`）。
    #[serde(rename = "format", deserialize_with = "flexible_string")]
    pub label: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub format_note: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub ext: Option<String>,
    #[serde(deserialize_with = "flexible_u32")]
    pub width: Option<u32>,
    #[serde(deserialize_with = "flexible_u32")]
    pub height: Option<u32>,
    #[serde(deserialize_with = "flexible_f64")]
    pub fps: Option<f64>,
    #[serde(deserialize_with = "flexible_string")]
    pub vcodec: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub acodec: Option<String>,
    /// 音声ビットレート（kbps）。
    #[serde(deserialize_with = "flexible_f64")]
    pub abr: Option<f64>,
    /// 映像ビットレート（kbps）。
    #[serde(deserialize_with = "flexible_f64")]
    pub vbr: Option<f64>,
    /// 合計ビットレート（kbps）。
    #[serde(deserialize_with = "flexible_f64")]
    pub tbr: Option<f64>,
    #[serde(deserialize_with = "flexible_u64")]
    pub filesize: Option<u64>,
    #[serde(deserialize_with = "flexible_u64")]
    pub filesize_approx: Option<u64>,
    #[serde(deserialize_with = "flexible_string")]
    pub video_ext: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub audio_ext: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub protocol: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub language: Option<String>,
    /// 形式の直接URL。署名付きのことがあるため、画面へは返さず
    /// （シリアライズ対象外）、履歴・設定・状態ファイルへも残さない。
    /// すずめ便経路の判定にメモリ上だけで使う。
    #[serde(rename = "url", skip_serializing, deserialize_with = "flexible_string")]
    pub direct_url: Option<String>,
    /// HLS/DASHマニフェストURL。直接URLと同じく画面へ返さない。
    #[serde(skip_serializing, deserialize_with = "flexible_string")]
    pub manifest_url: Option<String>,
    /// 取得に要る追加ヘッダー。認証情報を含みうるため画面へ返さない。
    #[serde(skip_serializing, deserialize_with = "headers_or_empty", default)]
    pub http_headers: Vec<(String, String)>,
    /// フラグメント分割形式かどうか（中身は保持しない）。
    #[serde(
        rename = "fragments",
        skip_serializing,
        deserialize_with = "non_empty_array",
        default
    )]
    pub has_fragments: bool,
    /// DRM付きかどうか。
    #[serde(deserialize_with = "flexible_bool")]
    pub has_drm: Option<bool>,
}

impl MediaFormat {
    /// 映像を含むか。コーデック不明の場合は含むものとして扱う。
    #[must_use]
    pub fn has_video(&self) -> bool {
        self.vcodec.as_deref() != Some("none") && self.video_ext.as_deref() != Some("none")
    }

    /// 音声を含むか。コーデック不明の場合は含むものとして扱う。
    #[must_use]
    pub fn has_audio(&self) -> bool {
        self.acodec.as_deref() != Some("none") && self.audio_ext.as_deref() != Some("none")
    }

    /// 音声のみの形式か。
    #[must_use]
    pub fn is_audio_only(&self) -> bool {
        (self.vcodec.as_deref() == Some("none") || self.video_ext.as_deref() == Some("none"))
            && self.has_audio()
    }

    /// ファイルサイズ。確定値が無ければ概算値を返す。
    #[must_use]
    pub fn size_bytes(&self) -> Option<u64> {
        self.filesize.or(self.filesize_approx)
    }
}

/// プレイリスト内の1件の概要。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaylistEntry {
    #[serde(deserialize_with = "flexible_string")]
    pub id: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub title: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub uploader: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub channel: Option<String>,
    /// 投稿者の別名。サイトによっては `uploader` / `channel` が無く、
    /// 音楽系では `artist`、その他では `creator` 等だけが入る。
    /// 配列で来る場合もあるため、文字列・配列の両方を受ける。
    #[serde(deserialize_with = "flexible_string_or_list")]
    pub artist: Option<String>,
    #[serde(deserialize_with = "flexible_string_or_list")]
    pub artists: Option<String>,
    #[serde(deserialize_with = "flexible_string_or_list")]
    pub creator: Option<String>,
    #[serde(deserialize_with = "flexible_string_or_list")]
    pub creators: Option<String>,
    #[serde(deserialize_with = "flexible_string_or_list")]
    pub album_artist: Option<String>,
    #[serde(deserialize_with = "flexible_string_or_list")]
    pub composer: Option<String>,
    #[serde(rename = "duration", deserialize_with = "flexible_f64")]
    pub duration_seconds: Option<f64>,
    #[serde(deserialize_with = "flexible_string")]
    pub thumbnail: Option<String>,
    #[serde(deserialize_with = "flexible_string")]
    pub webpage_url: Option<String>,
    /// flat形式（`--flat-playlist`）では動画URLがここに入る。
    #[serde(deserialize_with = "flexible_string")]
    pub url: Option<String>,
    #[serde(deserialize_with = "thumbnails_or_empty")]
    pub thumbnails: Vec<PlaylistThumbnail>,
}

/// プレイリスト項目のサムネイル候補。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaylistThumbnail {
    #[serde(deserialize_with = "flexible_string")]
    pub url: Option<String>,
    #[serde(deserialize_with = "flexible_u32")]
    pub width: Option<u32>,
    #[serde(deserialize_with = "flexible_u32")]
    pub height: Option<u32>,
}

impl PlaylistEntry {
    #[must_use]
    pub fn display_title(&self) -> &str {
        self.title.as_deref().unwrap_or("タイトル不明")
    }

    /// 投稿者名。別名（artist / creator等）も含めて順に見る。
    #[must_use]
    pub fn uploader_or_channel(&self) -> Option<&str> {
        self.uploader
            .as_deref()
            .or(self.channel.as_deref())
            .or(self.artist.as_deref())
            .or(self.artists.as_deref())
            .or(self.creator.as_deref())
            .or(self.creators.as_deref())
            .or(self.album_artist.as_deref())
            .or(self.composer.as_deref())
    }

    /// 項目単体のURL。flat形式の `url` を優先し、無ければ `webpage_url`。
    #[must_use]
    pub fn entry_url(&self) -> Option<&str> {
        self.url.as_deref().or(self.webpage_url.as_deref())
    }

    /// 表示用サムネイル。無ければ候補の最後（大きいことが多い）を使う。
    #[must_use]
    pub fn thumbnail_url(&self) -> Option<&str> {
        self.thumbnail.as_deref().or_else(|| {
            self.thumbnails
                .iter()
                .rev()
                .find_map(|thumb| thumb.url.as_deref())
        })
    }
}

/// プレイリスト項目の同一性キー。`media_id` を優先し、無ければ
/// 項目URLを使う。どちらも無ければNone（同一判定できない）。
#[must_use]
pub fn playlist_entry_key(entry: &PlaylistEntry) -> Option<String> {
    entry
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| format!("id:{id}"))
        .or_else(|| {
            entry
                .entry_url()
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .map(|url| format!("url:{url}"))
        })
}

/// 一覧の中で重複している項目の位置（0始まり）を返す。
/// 同じ曲が2回入っているプレイリストで、画面に印を付けるために使う。
/// 重複を勝手に除去はしない（意図して2回入れる場合があるため）。
#[must_use]
pub fn duplicate_playlist_positions(entries: &[PlaylistEntry]) -> Vec<bool> {
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for entry in entries {
        if let Some(key) = playlist_entry_key(entry) {
            *counts.entry(key).or_insert(0) += 1;
        }
    }
    entries
        .iter()
        .map(|entry| {
            playlist_entry_key(entry)
                .and_then(|key| counts.get(&key).copied())
                .is_some_and(|count| count > 1)
        })
        .collect()
}

/// 再取得した一覧へ、前回の選択を引き継ぐ。
/// `media_id`（無ければ項目URL）で照合し、見つからない新しい項目は
/// 選択済みにする。前回が空なら全件選択。
#[must_use]
pub fn preserve_playlist_selection(
    previous_entries: &[PlaylistEntry],
    previous_selected: &[bool],
    entries: &[PlaylistEntry],
) -> Vec<bool> {
    if previous_entries.is_empty() {
        return vec![true; entries.len()];
    }
    let mut previous: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    for (entry, selected) in previous_entries.iter().zip(previous_selected.iter()) {
        if let Some(key) = playlist_entry_key(entry) {
            // 重複項目は、どれか1つでも外れていれば外れた扱いにする。
            let slot = previous.entry(key).or_insert(*selected);
            *slot = *slot && *selected;
        }
    }
    entries
        .iter()
        .map(|entry| {
            playlist_entry_key(entry)
                .and_then(|key| previous.get(&key).copied())
                .unwrap_or(true)
        })
        .collect()
}

/// yt-dlpの動画情報JSONを解析する。
///
/// 先頭に警告などの行が混ざっていても、最初の `{` から読む。
/// 入力全体と、形式・プレイリスト項目の保持件数に上限を設ける。
pub fn parse_media_info(json: &str) -> Result<MediaInfo, CoreError> {
    if json.len() > MAX_MEDIA_INFO_BYTES {
        return Err(CoreError::InputTooLarge(format!(
            "動画情報が大きすぎます（上限{}MiB）。プレイリストの件数が多すぎる可能性があります",
            MAX_MEDIA_INFO_BYTES / (1024 * 1024)
        )));
    }
    let start = json
        .find('{')
        .ok_or_else(|| CoreError::InvalidMediaInfo("JSONオブジェクトがありません".to_owned()))?;
    let mut info: MediaInfo = serde_json::from_str(&json[start..])
        .map_err(|error| CoreError::InvalidMediaInfo(error.to_string()))?;
    if info.formats.len() > MAX_FORMATS {
        info.formats.truncate(MAX_FORMATS);
        info.formats_truncated = true;
    }
    if info.entries.len() > MAX_PLAYLIST_ENTRIES {
        info.entries.truncate(MAX_PLAYLIST_ENTRIES);
        info.entries_truncated = true;
    }
    Ok(info)
}

/// 秒数を `1:02:03` や `2:05` の形にする。
#[must_use]
pub fn format_duration(duration_seconds: f64) -> Option<String> {
    if !duration_seconds.is_finite() || duration_seconds < 0.0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let total = duration_seconds.round() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    Some(if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    })
}

fn flexible_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::String(text)) => {
            let text = text.trim().to_owned();
            (!text.is_empty()).then_some(text)
        }
        Some(serde_json::Value::Number(number)) => Some(number.to_string()),
        Some(serde_json::Value::Bool(flag)) => Some(flag.to_string()),
        _ => None,
    })
}

/// 文字列でも文字列の配列でも受ける。配列は「、」でつなぐ。
/// `artists` / `creators` のような複数形の項目用。
fn flexible_string_or_list<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::String(text)) => {
            let text = text.trim().to_owned();
            (!text.is_empty()).then_some(text)
        }
        Some(serde_json::Value::Array(items)) => {
            let names: Vec<String> = items
                .into_iter()
                .filter_map(|item| match item {
                    serde_json::Value::String(text) => {
                        let text = text.trim().to_owned();
                        (!text.is_empty()).then_some(text)
                    }
                    serde_json::Value::Object(map) => map
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .map(|text| text.trim().to_owned())
                        .filter(|text| !text.is_empty()),
                    _ => None,
                })
                .take(8)
                .collect();
            (!names.is_empty()).then(|| names.join("、"))
        }
        Some(serde_json::Value::Number(number)) => Some(number.to_string()),
        _ => None,
    })
}

fn flexible_f64<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::Number(number)) => number.as_f64().filter(|v| v.is_finite()),
        Some(serde_json::Value::String(text)) => {
            text.trim().parse::<f64>().ok().filter(|v| v.is_finite())
        }
        _ => None,
    })
}

fn flexible_u32<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(flexible_u64(deserializer)?.and_then(|value| u32::try_from(value).ok()))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn flexible_u64<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::Number(number)) => number.as_u64().or_else(|| {
            number
                .as_f64()
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|v| v.round() as u64)
        }),
        Some(serde_json::Value::String(text)) => text.trim().parse::<u64>().ok(),
        _ => None,
    })
}

fn flexible_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::Bool(flag)) => Some(flag),
        Some(serde_json::Value::String(text)) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" => Some(true),
            "false" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    })
}

/// `http_headers`（名前→値の対応）を、名前順の組の一覧にする。
/// 値は文字列のものだけ残す。表示・保存はせず、判定にだけ使う。
fn headers_or_empty<'de, D>(deserializer: D) -> Result<Vec<(String, String)>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Map<String, serde_json::Value>>::deserialize(deserializer)?;
    let mut headers: Vec<(String, String)> = value
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(name, value)| value.as_str().map(|text| (name, text.to_owned())))
        .take(32)
        .collect();
    headers.sort();
    Ok(headers)
}

/// 配列が空でないかどうかだけを見る（フラグメント一覧の中身は保持しない）。
fn non_empty_array<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Vec<serde_json::Value>>::deserialize(deserializer)?;
    Ok(value.is_some_and(|items| !items.is_empty()))
}

fn formats_or_empty<'de, D>(deserializer: D) -> Result<Vec<MediaFormat>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Vec<Option<MediaFormat>>>::deserialize(deserializer)?;
    Ok(value.unwrap_or_default().into_iter().flatten().collect())
}

fn thumbnails_or_empty<'de, D>(deserializer: D) -> Result<Vec<PlaylistThumbnail>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Vec<Option<PlaylistThumbnail>>>::deserialize(deserializer)?;
    Ok(value
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .take(32)
        .collect())
}

fn entries_or_empty<'de, D>(deserializer: D) -> Result<Vec<PlaylistEntry>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Vec<Option<PlaylistEntry>>>::deserialize(deserializer)?;
    Ok(value.unwrap_or_default().into_iter().flatten().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_video_info() {
        let info = parse_media_info(
            r#"{
                "id": "abc123",
                "title": "テスト動画",
                "uploader": "投稿者",
                "channel": "チャンネル",
                "duration": 125.4,
                "thumbnail": "https://example.com/thumb.jpg",
                "webpage_url": "https://example.com/watch?v=abc123",
                "extractor": "example",
                "formats": [
                    {"format_id": "137", "ext": "mp4", "width": 1920, "height": 1080,
                     "vcodec": "avc1.640028", "acodec": "none", "filesize": 123456},
                    {"format_id": "140", "ext": "m4a", "vcodec": "none",
                     "acodec": "mp4a.40.2", "abr": 128.0}
                ]
            }"#,
        )
        .expect("valid json");
        assert_eq!(info.id.as_deref(), Some("abc123"));
        assert_eq!(info.display_title(), "テスト動画");
        assert_eq!(info.uploader_or_channel(), Some("投稿者"));
        assert_eq!(info.duration_seconds, Some(125.4));
        assert!(!info.is_playlist());
        assert_eq!(info.formats.len(), 2);
        assert!(info.formats[0].has_video());
        assert!(!info.formats[0].has_audio());
        assert!(info.formats[1].is_audio_only());
        assert_eq!(info.formats[0].size_bytes(), Some(123_456));
    }

    #[test]
    fn uploader_aliases_are_used() {
        // 音楽系ではartistだけ、その他ではcreatorだけが入ることがある。
        let info = parse_media_info(
            r#"{"title": "曲", "artist": "アーティスト名",
                "entries": [
                    {"id": "a", "title": "1曲目", "artists": ["甲", "乙"]},
                    {"id": "b", "title": "2曲目", "creator": "作り手"},
                    {"id": "c", "title": "3曲目", "album_artist": "アルバム名義"},
                    {"id": "d", "title": "4曲目"}
                ]}"#,
        )
        .expect("alias json");
        assert_eq!(info.uploader_or_channel(), Some("アーティスト名"));
        assert_eq!(info.entries[0].uploader_or_channel(), Some("甲、乙"));
        assert_eq!(info.entries[1].uploader_or_channel(), Some("作り手"));
        assert_eq!(info.entries[2].uploader_or_channel(), Some("アルバム名義"));
        assert_eq!(info.entries[3].uploader_or_channel(), None);
        // uploaderがあればそちらを優先する。
        let info =
            parse_media_info(r#"{"uploader": "投稿者", "artist": "歌手"}"#).expect("alias json");
        assert_eq!(info.uploader_or_channel(), Some("投稿者"));
    }

    #[test]
    fn missing_fields_do_not_fail() {
        let info = parse_media_info("{}").expect("empty object is accepted");
        assert_eq!(info.display_title(), "タイトル不明");
        assert_eq!(info.uploader_or_channel(), None);
        assert_eq!(info.formats.len(), 0);
        assert_eq!(info.entries.len(), 0);
    }

    #[test]
    fn tolerates_type_variation_and_leading_lines() {
        let info = parse_media_info(
            "WARNING: something\n{\"id\": 42, \"duration\": \"90\", \"formats\": null}",
        )
        .expect("flexible json");
        assert_eq!(info.id.as_deref(), Some("42"));
        assert_eq!(info.duration_seconds, Some(90.0));
        assert_eq!(info.formats.len(), 0);
    }

    #[test]
    fn parses_playlist_entries_skipping_nulls() {
        let info = parse_media_info(
            r#"{
                "_type": "playlist",
                "id": "list1",
                "title": "再生リスト",
                "entries": [
                    {"id": "a", "title": "1本目", "duration": 60},
                    null,
                    {"id": "b", "channel": "チャンネル"}
                ]
            }"#,
        )
        .expect("playlist json");
        assert!(info.is_playlist());
        assert_eq!(info.entries.len(), 2);
        assert_eq!(info.entries[0].display_title(), "1本目");
        assert_eq!(info.entries[1].uploader_or_channel(), Some("チャンネル"));
    }

    #[test]
    fn parses_flat_playlist_entry_url_and_thumbnails() {
        let info = parse_media_info(
            r#"{
                "_type": "playlist",
                "title": "再生リスト",
                "entries": [{
                    "id": "a", "title": "1本目",
                    "url": "https://example.com/watch?v=a",
                    "thumbnails": [
                        {"url": "https://example.com/small.jpg", "width": 120},
                        {"url": "https://example.com/large.jpg", "width": 640}
                    ]
                }]
            }"#,
        )
        .expect("flat playlist json");
        assert_eq!(
            info.entries[0].entry_url(),
            Some("https://example.com/watch?v=a")
        );
        assert_eq!(
            info.entries[0].thumbnail_url(),
            Some("https://example.com/large.jpg")
        );
        assert_eq!(info.entries[0].thumbnails.len(), 2);
    }

    #[test]
    fn rejects_oversize_input_with_clear_error() {
        let big = format!("{{\"title\": \"{}\"}}", "a".repeat(MAX_MEDIA_INFO_BYTES));
        let error = parse_media_info(&big).expect_err("oversize must fail");
        assert!(error.to_string().contains("上限"));
    }

    #[test]
    fn truncates_formats_and_entries_to_limits() {
        let formats: Vec<String> = (0..MAX_FORMATS + 10)
            .map(|index| format!("{{\"format_id\": \"{index}\"}}"))
            .collect();
        let entries: Vec<String> = (0..MAX_PLAYLIST_ENTRIES + 5)
            .map(|index| format!("{{\"id\": \"{index}\"}}"))
            .collect();
        let json = format!(
            "{{\"formats\": [{}], \"entries\": [{}]}}",
            formats.join(","),
            entries.join(",")
        );
        let info = parse_media_info(&json).expect("valid json");
        assert_eq!(info.formats.len(), MAX_FORMATS);
        assert!(info.formats_truncated);
        assert_eq!(info.entries.len(), MAX_PLAYLIST_ENTRIES);
        assert!(info.entries_truncated);
    }

    #[test]
    fn rejects_non_json() {
        assert!(parse_media_info("not json").is_err());
        assert!(parse_media_info("{broken").is_err());
    }

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration(5.0).as_deref(), Some("0:05"));
        assert_eq!(format_duration(125.4).as_deref(), Some("2:05"));
        assert_eq!(format_duration(3723.0).as_deref(), Some("1:02:03"));
        assert_eq!(format_duration(-1.0), None);
        assert_eq!(format_duration(f64::NAN), None);
    }
    #[test]
    fn duplicate_and_preserve_playlist_selection() {
        let entry = |id: &str| PlaylistEntry {
            id: Some(id.to_owned()),
            ..PlaylistEntry::default()
        };
        let previous = vec![entry("a"), entry("b"), entry("a")];
        assert_eq!(
            duplicate_playlist_positions(&previous),
            vec![true, false, true]
        );
        // 再取得で順序が変わってもmedia_idで選択を引き継ぎ、新規は選択済み。
        let entries = vec![entry("b"), entry("c"), entry("a")];
        assert_eq!(
            preserve_playlist_selection(&previous, &[true, false, false], &entries),
            vec![false, true, false]
        );
        assert_eq!(
            preserve_playlist_selection(&[], &[], &entries),
            vec![true, true, true]
        );
    }
}
