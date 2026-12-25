//! HTMLに直接書かれた動画・音声のURLを探す。
//!
//! 開発者とClaudeの試作rdl（`page.rs`）を土台に、Toribakoのコアへ合わせて書き直した。
//! yt-dlpが対応していない単純なページ向けの予備手段であり、
//! 抽出や形式選択の置き換えではない。
//! 候補URLには署名らしいクエリが含まれることがあるため、
//! 一覧表示やログへ出すときは呼び出し側で伏せること。

use url::Url;

const MEDIA_EXTENSIONS: [&str; 12] = [
    ".mp4", ".webm", ".m4v", ".mov", ".mkv", ".mp3", ".m4a", ".aac", ".ogg", ".opus", ".wav",
    ".flac",
];

/// HTML内の引用符で囲まれた文字列から、メディアファイルらしいURLを集める。
/// 相対URLは `base` からの相対として解決し、重複は取り除く。
#[must_use]
pub fn find_media(html: &str, base: &str) -> Vec<String> {
    let Ok(base) = Url::parse(base) else {
        return Vec::new();
    };
    let mut found: Vec<String> = Vec::new();
    // src=".."、content=".."、JSON内の値などを拾う。
    for quote in ['"', '\''] {
        for piece in html.split(quote) {
            let candidate = piece.replace("&amp;", "&").replace("\\/", "/");
            if candidate.is_empty()
                || candidate.contains(|c: char| c.is_whitespace() || c == '<' || c == '>')
            {
                continue;
            }
            let Ok(url) = base.join(&candidate) else {
                continue;
            };
            if !matches!(url.scheme(), "http" | "https") {
                continue;
            }
            let path = url.path().to_ascii_lowercase();
            if !MEDIA_EXTENSIONS.iter().any(|ext| path.ends_with(ext)) {
                continue;
            }
            let text = url.to_string();
            if !found.contains(&text) {
                found.push(text);
            }
        }
    }
    found
}

/// HTMLの `<title>` を表示用に取り出す。制御文字は除き、長さも制限する。
#[must_use]
pub fn find_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let open_end = lower[start..].find('>')? + start + 1;
    let close = lower[open_end..].find("</title>")? + open_end;
    let raw = &html[open_end..close];
    let decoded = raw
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");
    let title: String = decoded
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let title: String = title.chars().take(200).collect();
    (!title.is_empty()).then_some(title)
}

#[cfg(test)]
mod tests {
    use super::find_media;

    #[test]
    fn finds_relative_and_escaped() {
        let html = r#"<video src="/a.mp4?x=1&amp;y=2"></video>{"u":"https:\/\/c.test\/b.webm"}<a href="p.html">"#;
        assert_eq!(
            find_media(html, "https://s.test/v/1"),
            ["https://s.test/a.mp4?x=1&y=2", "https://c.test/b.webm"]
        );
    }

    #[test]
    fn deduplicates_and_skips_non_media() {
        let html = r#"<source src="movie.MP4"><source src="movie.MP4">
            <img src="poster.jpg"><a href="https://x.test/song.m4a">"#;
        assert_eq!(
            find_media(html, "https://s.test/watch/"),
            ["https://s.test/watch/movie.MP4", "https://x.test/song.m4a"]
        );
    }

    #[test]
    fn invalid_base_returns_empty() {
        assert_eq!(
            find_media(r#"<video src="/a.mp4">"#, "not a url"),
            Vec::<String>::new()
        );
    }
}
