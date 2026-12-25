//! 画面を作る前に、Rustコアとyt-dlpの接続を確認するための試作品。
//!
//! 使い方:
//!   seal-rust info [--json] [--playlist] [--timeout-seconds N] <URL>
//!   seal-rust download <URL> [<URL> ...] [オプション]
//!   seal-rust direct <URL> [オプション]（すずめ便の直接取得）
//!   seal-rust history [--history-file PATH] [--limit N]
//!   seal-rust settings [--settings-file PATH] [set <項目> <値> | reset]

use seal_rust_core::direct::{
    download_direct, explore_page, find_page_media, suggested_file_name, DirectControl,
    DirectDownloadOptions,
};
use seal_rust_core::{
    append_history_entry, build_download_args, build_info_args, effective_connections,
    embed_fallback_notice, external_downloader_available, format_duration, format_unix_seconds_utc,
    is_direct_media_url, load_history, load_settings, mask_sensitive_text, parse_media_info,
    parse_output_line, sanitize_url_for_history, save_settings, select_direct_format, AppSettings,
    DownloadEvent, DownloadHistoryEntry, DownloadKind, DownloadQueue, DownloadRequest,
    DownloadState, EmbedRequests, ExternalDownloader, HistoryStatus, MediaFormat, MediaInfo,
    Quality, MAX_MEDIA_INFO_BYTES,
};
use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// ダウンロード出力の1行として受け付ける上限（バイト）。
const MAX_OUTPUT_LINE_BYTES: usize = 64 * 1024;

const USAGE: &str = "\
seal-rust（試作品）

使い方:
  seal-rust info [--json] [--playlist] [--timeout-seconds N]
                 [--settings-file PATH] <URL>
  seal-rust download <URL> [<URL> ...]
                     [--audio | --video] [--max-height 720 | --best]
                     [--output DIR] [--playlist | --no-playlist]
                     [--subtitles | --no-subtitles]
                     [--metadata | --no-metadata]
                     [--thumbnail | --no-thumbnail]
                     [--downloader standard|aria2c|suzumebin] [--allow-private]
                     [--aria2c-connections N]
                     [--max-concurrent N] [--timeout-seconds N]
                     [--idle-timeout-seconds N] [--no-info]
                     [--dry-run] [--settings-file PATH]
                     [--history-file PATH] [--no-history]
  seal-rust direct <URL> [--output DIR] [--name FILE]
                     [--connections N] [--speed-limit-kib N]
                     [--sha256 HEX] [--allow-private]
                     [--settings-file PATH]
  seal-rust history [--history-file PATH] [--limit N]
  seal-rust settings [--settings-file PATH]
  seal-rust settings [--settings-file PATH] set <項目> <値>
  seal-rust settings [--settings-file PATH] reset

downloadは複数URLをキューに入れ、設定の同時ダウンロード数まで並行実行します。
既定の保存先や画質などは設定から読み、オプションで上書きできます。
ダウンロード前に動画情報を取得し、タイトルと動画IDを履歴へ記録します
（--no-infoで止められます）。--timeout-seconds 0 は無制限です。
directはすずめ便（Suzumebin）で直接リンクを取得します。ページURLなら
HTML内のメディアURLを探します。プライベート接続先は既定で拒否し、
--allow-privateはローカル確認用です。失敗時は.partと状態を残して再開できます。
downloaderの既定はstandardで、aria2cとすずめ便は選んだときだけ使います。
すずめ便で扱えない形式は、知らせたうえで標準の方法へ戻します。
接続数は同時ダウンロード数との掛け算で合計16接続までに調整されます。
settings set の項目: output-dir, kind, max-height, playlist, subtitles,
  subtitle-languages, metadata, thumbnail, max-concurrent,
  downloader, aria2c-connections, aria2c-min-split-mb,
  direct-connections, direct-speed-limit-kib, max-download-gib,
  update-check,
  info-timeout-seconds, download-timeout-seconds,
  download-idle-timeout-seconds
infoは既定で読みやすい要約を表示し、--jsonでyt-dlpの生JSONを表示します。
yt-dlpがPATHに入っている必要があります。
--dry-run を付けると、実行せずにyt-dlpへ渡す引数だけ表示します。";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("info") => info(&args[1..]),
        Some("download") => download(&args[1..]),
        Some("direct") => direct(&args[1..]),
        Some("history") => history(&args[1..]),
        Some("settings") => settings_command(&args[1..]),
        _ => Err(USAGE.to_owned()),
    }
}

// ---------------------------------------------------------------------------
// 設定
// ---------------------------------------------------------------------------

fn settings_command(args: &[String]) -> Result<(), String> {
    let mut settings_file: Option<PathBuf> = None;
    let mut rest: Vec<&str> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--settings-file" => {
                index += 1;
                let value = args.get(index).ok_or("--settings-file の値がありません")?;
                settings_file = Some(PathBuf::from(value));
            }
            other => rest.push(other),
        }
        index += 1;
    }
    let path = settings_path(settings_file);

    match rest.as_slice() {
        [] => {
            let load = load_settings(&path).map_err(|error| error.to_string())?;
            print_warnings(&load.warnings);
            println!("設定ファイル: {}", path.display());
            println!(
                "{}",
                load.settings.to_json().map_err(|error| error.to_string())?
            );
            Ok(())
        }
        ["reset"] => {
            save_settings(&path, &AppSettings::default()).map_err(|error| error.to_string())?;
            println!("設定を既定値に戻しました（{}）", path.display());
            Ok(())
        }
        ["set", key, value] => {
            let load = load_settings(&path).map_err(|error| error.to_string())?;
            print_warnings(&load.warnings);
            let mut settings = load.settings;
            set_setting(&mut settings, key, value)?;
            let warnings = save_settings(&path, &settings).map_err(|error| error.to_string())?;
            print_warnings(&warnings);
            let saved = load_settings(&path).map_err(|error| error.to_string())?;
            println!("設定を保存しました（{}）", path.display());
            println!(
                "{}",
                saved
                    .settings
                    .to_json()
                    .map_err(|error| error.to_string())?
            );
            Ok(())
        }
        _ => Err(format!("settingsの使い方が違います\n\n{USAGE}")),
    }
}

fn set_setting(settings: &mut AppSettings, key: &str, value: &str) -> Result<(), String> {
    match key {
        "output-dir" => settings.output_dir = PathBuf::from(value),
        "kind" => {
            settings.default_kind = match value {
                "video" => DownloadKind::Video,
                "audio" => DownloadKind::Audio,
                _ => return Err("kindは video か audio で指定してください".to_owned()),
            };
        }
        "max-height" => {
            settings.max_height = match value {
                "best" | "none" | "0" => None,
                _ => Some(
                    value
                        .parse()
                        .map_err(|_| format!("max-heightの値が数値ではありません: {value}"))?,
                ),
            };
        }
        "playlist" => settings.playlist = parse_bool(value)?,
        "subtitles" => settings.embed_subtitles = parse_bool(value)?,
        "subtitle-languages" => {
            settings.subtitle_languages = if value.is_empty() || value == "none" {
                Vec::new()
            } else {
                value
                    .split(',')
                    .map(|part| part.trim().to_owned())
                    .collect()
            };
        }
        "metadata" => settings.embed_metadata = parse_bool(value)?,
        "thumbnail" => settings.embed_thumbnail = parse_bool(value)?,
        "max-concurrent" => {
            settings.max_concurrent_downloads = value
                .parse()
                .map_err(|_| format!("max-concurrentの値が数値ではありません: {value}"))?;
        }
        "downloader" => {
            settings.downloader = parse_downloader(value)?;
        }
        "aria2c-connections" => {
            settings.aria2c_connections = value
                .parse()
                .map_err(|_| format!("aria2c-connectionsの値が数値ではありません: {value}"))?;
        }
        "aria2c-min-split-mb" => {
            settings.aria2c_min_split_size_mb = value
                .parse()
                .map_err(|_| format!("aria2c-min-split-mbの値が数値ではありません: {value}"))?;
        }
        "direct-connections" => {
            settings.direct_connections = value
                .parse()
                .map_err(|_| format!("direct-connectionsの値が数値ではありません: {value}"))?;
        }
        "direct-speed-limit-kib" => {
            let kib: u64 = value
                .parse()
                .map_err(|_| format!("direct-speed-limit-kibの値が数値ではありません: {value}"))?;
            settings.direct_max_bytes_per_second = (kib > 0).then(|| kib.saturating_mul(1024));
        }
        "max-download-gib" => {
            let gib: u64 = value
                .parse()
                .map_err(|_| format!("max-download-gibの値が数値ではありません: {value}"))?;
            settings.max_download_bytes = (gib > 0).then(|| gib.saturating_mul(1024 * 1024 * 1024));
        }
        "update-check" => settings.update_check_enabled = parse_bool(value)?,
        "info-timeout-seconds" => {
            settings.info_timeout_seconds = parse_seconds(value, key)?;
        }
        "download-timeout-seconds" => {
            settings.download_timeout_seconds = parse_seconds(value, key)?;
        }
        "download-idle-timeout-seconds" => {
            settings.download_idle_timeout_seconds = parse_seconds(value, key)?;
        }
        other => {
            return Err(format!("知らない設定項目です: {other}\n\n{USAGE}"));
        }
    }
    Ok(())
}

fn parse_downloader(value: &str) -> Result<ExternalDownloader, String> {
    match value {
        "standard" => Ok(ExternalDownloader::Standard),
        "aria2c" => Ok(ExternalDownloader::Aria2c),
        "suzumebin" => Ok(ExternalDownloader::Suzumebin),
        _ => Err("downloaderは standard / aria2c / suzumebin で指定してください".to_owned()),
    }
}

fn parse_bool(value: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" | "1" => Ok(true),
        "false" | "off" | "no" | "0" => Ok(false),
        _ => Err(format!(
            "オン・オフの値は true/false で指定してください: {value}"
        )),
    }
}

fn parse_seconds(value: &str, key: &str) -> Result<u64, String> {
    value
        .parse()
        .map_err(|_| format!("{key}の値が数値ではありません: {value}"))
}

fn print_warnings(warnings: &[String]) {
    for warning in warnings {
        eprintln!("警告: {warning}");
    }
}

/// 設定を読み、警告を表示する。
fn load_app_settings(explicit: Option<PathBuf>) -> Result<AppSettings, String> {
    let path = settings_path(explicit);
    let load = load_settings(&path).map_err(|error| error.to_string())?;
    print_warnings(&load.warnings);
    Ok(load.settings)
}

// ---------------------------------------------------------------------------
// 動画情報
// ---------------------------------------------------------------------------

fn info(args: &[String]) -> Result<(), String> {
    let mut json = false;
    let mut playlist = false;
    let mut timeout_seconds: Option<u64> = None;
    let mut settings_file: Option<PathBuf> = None;
    let mut url: Option<&str> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => json = true,
            "--playlist" => playlist = true,
            "--timeout-seconds" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or("--timeout-seconds の値がありません")?;
                timeout_seconds = Some(parse_seconds(value, "--timeout-seconds")?);
            }
            "--settings-file" => {
                index += 1;
                let value = args.get(index).ok_or("--settings-file の値がありません")?;
                settings_file = Some(PathBuf::from(value));
            }
            other if other.starts_with("--") => {
                return Err(format!("知らないオプションです: {other}\n\n{USAGE}"));
            }
            other => {
                if url.is_some() {
                    return Err(format!("URLは1つだけ指定してください\n\n{USAGE}"));
                }
                url = Some(other);
            }
        }
        index += 1;
    }
    let url = url.ok_or_else(|| USAGE.to_owned())?;
    let settings = load_app_settings(settings_file)?;
    let timeout = timeout_seconds.unwrap_or(settings.info_timeout_seconds);
    if timeout == 0 {
        return Err("--timeout-seconds は1以上で指定してください".to_owned());
    }
    let yt_dlp_args = build_info_args(url, playlist).map_err(|error| error.to_string())?;
    let output = capture_yt_dlp(&yt_dlp_args, Duration::from_secs(timeout))?;

    if json {
        print!("{output}");
        if !output.ends_with('\n') {
            println!();
        }
        return Ok(());
    }

    let media = parse_media_info(&output).map_err(|error| error.to_string())?;
    print_info_summary(&media);
    Ok(())
}

fn print_info_summary(info: &MediaInfo) {
    println!("タイトル: {}", info.display_title());
    match (&info.uploader, &info.channel) {
        (Some(uploader), Some(channel)) if uploader != channel => {
            println!("投稿者: {uploader}");
            println!("チャンネル: {channel}");
        }
        _ => {
            if let Some(name) = info.uploader_or_channel() {
                println!("投稿者: {name}");
            }
        }
    }
    if let Some(duration) = info.duration_seconds.and_then(format_duration) {
        println!("長さ: {duration}");
    }
    if let Some(id) = &info.id {
        println!("ID: {id}");
    }
    if let Some(extractor) = &info.extractor {
        println!("取得元: {extractor}");
    }
    if let Some(url) = &info.webpage_url {
        println!("URL: {}", sanitize_url_for_history(url));
    }
    // サムネイルURLには署名が付くことがあるため、要約では有無だけ出す。
    println!(
        "サムネイル: {}",
        if info.thumbnail.is_some() {
            "あり（URLは --json で確認できます）"
        } else {
            "なし"
        }
    );

    if info.is_playlist() {
        println!("プレイリスト: {}件", info.entries.len());
        for (index, entry) in info.entries.iter().take(20).enumerate() {
            let duration = entry
                .duration_seconds
                .and_then(format_duration)
                .map(|value| format!("（{value}）"))
                .unwrap_or_default();
            let uploader = entry
                .uploader_or_channel()
                .map(|value| format!(" - {value}"))
                .unwrap_or_default();
            println!(
                " {:>2}. {}{duration}{uploader}",
                index + 1,
                entry.display_title()
            );
        }
        if info.entries.len() > 20 {
            println!(" …ほか{}件", info.entries.len() - 20);
        }
        if info.entries_truncated {
            println!("（件数が多いため、一部だけ保持しています）");
        }
        return;
    }

    println!("形式: {}件", info.formats.len());
    for format in representative_video_formats(&info.formats) {
        println!(" - {}", describe_format(format));
    }
    for format in representative_audio_formats(&info.formats) {
        println!(" - 音声 {}", describe_format(format));
    }
    if info.formats_truncated {
        println!("（形式が多いため、一部だけ保持しています）");
    }
}

/// 画質の高い順に、重複の少ない代表的な映像形式を選ぶ。
fn representative_video_formats(formats: &[MediaFormat]) -> Vec<&MediaFormat> {
    let mut candidates: Vec<&MediaFormat> =
        formats.iter().filter(|format| format.has_video()).collect();
    candidates.sort_by(|a, b| {
        b.height
            .cmp(&a.height)
            .then_with(|| b.width.cmp(&a.width))
            .then_with(|| {
                b.tbr
                    .unwrap_or_default()
                    .partial_cmp(&a.tbr.unwrap_or_default())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|format| seen.insert((format.height, format.ext.clone(), format.has_audio())))
        .take(12)
        .collect()
}

/// 音質の高い順に、重複の少ない代表的な音声形式を選ぶ。
fn representative_audio_formats(formats: &[MediaFormat]) -> Vec<&MediaFormat> {
    let mut candidates: Vec<&MediaFormat> = formats
        .iter()
        .filter(|format| format.is_audio_only())
        .collect();
    candidates.sort_by(|a, b| {
        b.abr
            .unwrap_or_default()
            .partial_cmp(&a.abr.unwrap_or_default())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|format| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let abr = format.abr.map(|value| value.round() as i64);
            seen.insert((format.ext.clone(), abr))
        })
        .take(5)
        .collect()
}

fn describe_format(format: &MediaFormat) -> String {
    let mut parts = Vec::new();
    if let Some(height) = format.height {
        parts.push(format!("{height}p"));
    } else if let (Some(width), Some(height)) = (format.width, format.height) {
        parts.push(format!("{width}x{height}"));
    }
    if let Some(fps) = format.fps.filter(|fps| *fps > 0.0) {
        parts.push(format!("{fps:.0}fps"));
    }
    if let Some(ext) = &format.ext {
        parts.push(ext.clone());
    }
    if format.has_video() {
        parts.push(
            if format.has_audio() {
                "映像+音声"
            } else {
                "映像のみ"
            }
            .to_owned(),
        );
    }
    let codecs: Vec<&str> = [&format.vcodec, &format.acodec]
        .into_iter()
        .filter_map(|codec| codec.as_deref())
        .filter(|codec| *codec != "none")
        .collect();
    if !codecs.is_empty() {
        parts.push(codecs.join("/"));
    }
    if let Some(abr) = format.abr.filter(|abr| *abr > 0.0) {
        if format.is_audio_only() {
            parts.push(format!("{abr:.0}kbps"));
        }
    }
    if let Some(size) = format.size_bytes() {
        parts.push(format!("約{}", format_bytes(size)));
    }
    if let Some(format_id) = &format.format_id {
        parts.push(format!("[{format_id}]"));
    }
    if parts.is_empty() {
        format
            .label
            .clone()
            .unwrap_or_else(|| "形式不明".to_owned())
    } else {
        parts.join(" ")
    }
}

#[allow(clippy::cast_precision_loss)]
fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes}B")
    } else {
        format!("{value:.1}{}", UNITS[unit])
    }
}

// ---------------------------------------------------------------------------
// 履歴
// ---------------------------------------------------------------------------

fn history(args: &[String]) -> Result<(), String> {
    let mut history_file: Option<PathBuf> = None;
    let mut limit = 20_usize;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--history-file" => {
                index += 1;
                let value = args.get(index).ok_or("--history-file の値がありません")?;
                history_file = Some(PathBuf::from(value));
            }
            "--limit" => {
                index += 1;
                let value = args.get(index).ok_or("--limit の値がありません")?;
                limit = value
                    .parse()
                    .map_err(|_| format!("--limit の値が数値ではありません: {value}"))?;
            }
            other => return Err(format!("知らないオプションです: {other}\n\n{USAGE}")),
        }
        index += 1;
    }

    let path = history_path(history_file);
    let load = load_history(&path).map_err(|error| error.to_string())?;
    if load.skipped_lines > 0 {
        eprintln!(
            "警告: 壊れた履歴を{}行読み飛ばしました（{}）",
            load.skipped_lines,
            path.display()
        );
    }
    if load.truncated {
        eprintln!(
            "警告: 履歴が多いため、古い分や大きすぎる行を切り捨てて読み込みました（{}）",
            path.display()
        );
    }
    if load.entries.is_empty() {
        println!("履歴はありません（{}）", path.display());
        return Ok(());
    }
    for entry in load.entries.iter().rev().take(limit) {
        let label = entry
            .title
            .as_deref()
            .filter(|title| !title.is_empty())
            .unwrap_or(&entry.source_url);
        println!(
            "{} [{}] [{}] {}",
            format_unix_seconds_utc(entry.recorded_at_unix_seconds),
            status_label(entry.status),
            kind_label(entry.kind),
            label
        );
        if let Some(media_id) = &entry.media_id {
            println!("  ID: {media_id}");
        }
        if let Some(output) = &entry.output_path {
            println!("  保存先: {}", output.display());
        }
    }
    Ok(())
}

fn status_label(status: HistoryStatus) -> &'static str {
    match status {
        HistoryStatus::Completed => "完了",
        HistoryStatus::Failed => "失敗",
        HistoryStatus::Cancelled => "取消",
        HistoryStatus::Unknown => "不明",
    }
}

fn kind_label(kind: DownloadKind) -> &'static str {
    match kind {
        DownloadKind::Video => "動画",
        DownloadKind::Audio => "音声",
    }
}

// ---------------------------------------------------------------------------
// すずめ便（直接取得）
// ---------------------------------------------------------------------------

/// `direct` コマンドの取得先を決める。
/// 直接メディアURLならページ探索の要求を送らず、そのまま使う。
/// ページURLならHTML内のメディアURLを探し、候補1件ならそれを、
/// 複数なら伏せた一覧をエラーで知らせる。
fn resolve_direct_target(
    url: &str,
    options: &DirectDownloadOptions,
    control: &std::sync::Arc<DirectControl>,
) -> Result<String, String> {
    if is_direct_media_url(url) {
        return Ok(url.to_owned());
    }
    match find_page_media(url, options, control).map_err(|error| error.to_string())? {
        None => Ok(url.to_owned()),
        Some(mut candidates) => match candidates.len() {
            0 => Err("ページ内に動画・音声の直接URLが見つかりませんでした".to_owned()),
            1 => Ok(candidates.remove(0)),
            _ => {
                let list = candidates
                    .iter()
                    .map(|candidate| sanitize_url_for_history(candidate))
                    .collect::<Vec<_>>()
                    .join("\n");
                Err(format!(
                    "候補が複数あります。1つ選んで直接指定してください（署名らしい部分は伏せています）:\n{list}"
                ))
            }
        },
    }
}

#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
fn direct(args: &[String]) -> Result<(), String> {
    let mut url: Option<String> = None;
    let mut output_dir: Option<PathBuf> = None;
    let mut name: Option<String> = None;
    let mut connections: Option<usize> = None;
    let mut speed_limit_kib: Option<u64> = None;
    let mut sha256: Option<String> = None;
    let mut allow_private = false;
    let mut settings_file: Option<PathBuf> = None;

    let mut index = 0;
    while index < args.len() {
        let take_value = |index: &mut usize, option: &str| -> Result<String, String> {
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or_else(|| format!("{option} の値がありません"))
        };
        match args[index].as_str() {
            "--output" => output_dir = Some(PathBuf::from(take_value(&mut index, "--output")?)),
            "--name" => name = Some(take_value(&mut index, "--name")?),
            "--connections" => {
                let value = take_value(&mut index, "--connections")?;
                connections = Some(
                    value
                        .parse()
                        .map_err(|_| format!("--connectionsの値が数値ではありません: {value}"))?,
                );
            }
            "--speed-limit-kib" => {
                let value = take_value(&mut index, "--speed-limit-kib")?;
                speed_limit_kib =
                    Some(value.parse().map_err(|_| {
                        format!("--speed-limit-kibの値が数値ではありません: {value}")
                    })?);
            }
            "--sha256" => sha256 = Some(take_value(&mut index, "--sha256")?),
            "--allow-private" => allow_private = true,
            "--settings-file" => {
                settings_file = Some(PathBuf::from(take_value(&mut index, "--settings-file")?));
            }
            other if other.starts_with("--") => {
                return Err(format!("知らないオプションです: {other}\n\n{USAGE}"));
            }
            other => {
                if url.is_some() {
                    return Err(format!("URLは1つだけ指定してください\n\n{USAGE}"));
                }
                url = Some(other.to_owned());
            }
        }
        index += 1;
    }
    let url = url.ok_or_else(|| USAGE.to_owned())?;
    let settings = load_app_settings(settings_file)?;
    let output_dir = output_dir.unwrap_or_else(|| settings.output_dir.clone());
    let options = DirectDownloadOptions {
        connections: connections.unwrap_or(settings.direct_connections),
        concurrent_downloads: 1,
        allow_private_addresses: allow_private,
        max_bytes_per_second: match speed_limit_kib {
            Some(0) => None,
            Some(kib) => Some(kib.saturating_mul(1024)),
            None => settings.direct_max_bytes_per_second,
        },
        expected_sha256: sha256,
        max_total_bytes: Some(settings.effective_max_download_bytes()),
        ..DirectDownloadOptions::default()
    };
    let control = DirectControl::new();
    let target_url = resolve_direct_target(&url, &options, &control)?;
    let file_name = name
        .or_else(|| suggested_file_name(&target_url))
        .unwrap_or_else(|| "download.bin".to_owned());

    println!(
        "すずめ便で取得します: {}",
        sanitize_url_for_history(&target_url)
    );
    let result = download_direct(
        &target_url,
        &output_dir,
        &file_name,
        &options,
        &control,
        &mut |progress| {
            use std::io::Write as _;
            let percent = match progress.total_bytes {
                Some(total) if total > 0 => {
                    format!(
                        "{:5.1}%",
                        progress.downloaded_bytes as f64 * 100.0 / total as f64
                    )
                }
                _ => format!("{} バイト", progress.downloaded_bytes),
            };
            let speed = progress
                .speed_bytes_per_second
                .map_or_else(String::new, |value| format!(" {}/s", format_bytes(value)));
            let eta = progress
                .eta_seconds
                .map_or_else(String::new, |value| format!(" 残り約{value}秒"));
            print!("\r{percent}{speed}{eta}   ");
            let _ = std::io::stdout().flush();
        },
    )
    .map_err(|error| error.to_string())?;
    println!(
        "\n完了: {}（{}、SHA-256 {}）",
        result.path.display(),
        format_bytes(result.bytes),
        result.sha256
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// ダウンロード（キュー実行）
// ---------------------------------------------------------------------------

#[derive(Default)]
struct DownloadOverrides {
    kind: Option<DownloadKind>,
    quality: Option<Quality>,
    output_dir: Option<PathBuf>,
    playlist: Option<bool>,
    embed_subtitles: Option<bool>,
    embed_metadata: Option<bool>,
    embed_thumbnail: Option<bool>,
    downloader: Option<ExternalDownloader>,
    aria2c_connections: Option<usize>,
    max_concurrent: Option<usize>,
    timeout_seconds: Option<u64>,
    idle_timeout_seconds: Option<u64>,
}

#[allow(clippy::struct_excessive_bools)]
struct ParsedDownload {
    urls: Vec<String>,
    allow_private: bool,
    overrides: DownloadOverrides,
    dry_run: bool,
    fetch_info: bool,
    settings_file: Option<PathBuf>,
    history_file: Option<PathBuf>,
    record_history: bool,
}

#[allow(clippy::too_many_lines)]
fn parse_download_args(args: &[String]) -> Result<ParsedDownload, String> {
    let mut urls: Vec<String> = Vec::new();
    let mut overrides = DownloadOverrides::default();
    let mut dry_run = false;
    let mut fetch_info = true;
    let mut settings_file: Option<PathBuf> = None;
    let mut history_file: Option<PathBuf> = None;
    let mut record_history = true;
    let mut allow_private = false;

    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--allow-private" => allow_private = true,
            "--audio" => {
                overrides.kind = Some(DownloadKind::Audio);
                if overrides.embed_thumbnail.is_none() {
                    overrides.embed_thumbnail = Some(true);
                }
            }
            "--video" => overrides.kind = Some(DownloadKind::Video),
            "--best" => overrides.quality = Some(Quality::Best),
            "--playlist" => overrides.playlist = Some(true),
            "--no-playlist" => overrides.playlist = Some(false),
            "--subtitles" => overrides.embed_subtitles = Some(true),
            "--no-subtitles" => overrides.embed_subtitles = Some(false),
            "--metadata" => overrides.embed_metadata = Some(true),
            "--no-metadata" => overrides.embed_metadata = Some(false),
            "--thumbnail" => overrides.embed_thumbnail = Some(true),
            "--no-thumbnail" => overrides.embed_thumbnail = Some(false),
            "--dry-run" => dry_run = true,
            "--no-info" => fetch_info = false,
            "--no-history" => record_history = false,
            "--max-height" => {
                index += 1;
                let value = args.get(index).ok_or("--max-height の値がありません")?;
                let height: u32 = value
                    .parse()
                    .map_err(|_| format!("--max-height の値が数値ではありません: {value}"))?;
                overrides.quality = Some(Quality::MaxHeight(height));
            }
            "--output" => {
                index += 1;
                let value = args.get(index).ok_or("--output の値がありません")?;
                overrides.output_dir = Some(PathBuf::from(value));
            }
            "--downloader" => {
                index += 1;
                let value = args.get(index).ok_or("--downloader の値がありません")?;
                overrides.downloader = Some(parse_downloader(value)?);
            }
            "--aria2c-connections" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or("--aria2c-connections の値がありません")?;
                overrides.aria2c_connections = Some(value.parse().map_err(|_| {
                    format!("--aria2c-connectionsの値が数値ではありません: {value}")
                })?);
            }
            "--max-concurrent" => {
                index += 1;
                let value = args.get(index).ok_or("--max-concurrent の値がありません")?;
                overrides.max_concurrent =
                    Some(value.parse().map_err(|_| {
                        format!("--max-concurrentの値が数値ではありません: {value}")
                    })?);
            }
            "--timeout-seconds" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or("--timeout-seconds の値がありません")?;
                overrides.timeout_seconds = Some(parse_seconds(value, "--timeout-seconds")?);
            }
            "--idle-timeout-seconds" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or("--idle-timeout-seconds の値がありません")?;
                overrides.idle_timeout_seconds =
                    Some(parse_seconds(value, "--idle-timeout-seconds")?);
            }
            "--settings-file" => {
                index += 1;
                let value = args.get(index).ok_or("--settings-file の値がありません")?;
                settings_file = Some(PathBuf::from(value));
            }
            "--history-file" => {
                index += 1;
                let value = args.get(index).ok_or("--history-file の値がありません")?;
                history_file = Some(PathBuf::from(value));
            }
            other if other.starts_with("--") => {
                return Err(format!("知らないオプションです: {other}\n\n{USAGE}"));
            }
            other => urls.push(other.to_owned()),
        }
        index += 1;
    }
    if urls.is_empty() {
        return Err(USAGE.to_owned());
    }
    Ok(ParsedDownload {
        urls,
        allow_private,
        overrides,
        dry_run,
        fetch_info,
        settings_file,
        history_file,
        record_history,
    })
}

#[allow(clippy::too_many_lines)]
fn download(args: &[String]) -> Result<(), String> {
    let ParsedDownload {
        urls,
        allow_private,
        overrides,
        dry_run,
        fetch_info,
        settings_file,
        history_file,
        record_history,
    } = parse_download_args(args)?;

    let settings = load_app_settings(settings_file)?;
    let max_concurrent = overrides
        .max_concurrent
        .unwrap_or(settings.max_concurrent_downloads);
    let timeout_seconds = overrides
        .timeout_seconds
        .unwrap_or(settings.download_timeout_seconds);
    let idle_timeout_seconds = overrides
        .idle_timeout_seconds
        .unwrap_or(settings.download_idle_timeout_seconds);

    let mut queue = DownloadQueue::new(max_concurrent);
    for url in &urls {
        let mut request = settings.request_for(url.clone());
        apply_overrides(&mut request, &overrides);
        request.aria2c_connections =
            effective_connections(request.aria2c_connections, max_concurrent);
        request.direct_connections =
            effective_connections(request.direct_connections, max_concurrent);
        // 引数が作れるか先に確認し、URLや画質の間違いは実行前に知らせる。
        build_download_args(&request).map_err(|error| error.to_string())?;
        queue.enqueue(request);
    }

    let uses_aria2c = queue
        .jobs()
        .iter()
        .any(|job| job.request.external_downloader == ExternalDownloader::Aria2c);
    if uses_aria2c && !external_downloader_available(ExternalDownloader::Aria2c) {
        let message = "aria2cが見つかりません。aria2cを導入してPATHへ入れるか、                       ダウンローダーをstandardに戻してください。                       勝手にダウンロードやインストールはしません";
        if dry_run {
            eprintln!("警告: {message}");
        } else {
            return Err(message.to_owned());
        }
    }

    if dry_run {
        for job in queue.jobs() {
            let yt_dlp_args =
                build_download_args(&job.request).map_err(|error| error.to_string())?;
            println!("[{}] yt-dlp {}", job.id, display_args(&yt_dlp_args));
        }
        return Ok(());
    }

    println!(
        "キュー: {}件（同時{}件まで）",
        queue.jobs().len(),
        queue.max_concurrent()
    );
    let (sender, receiver) = mpsc::channel::<JobResult>();
    let mut running = 0_usize;
    let mut failures = 0_usize;

    loop {
        for id in queue.start_next() {
            let job = queue.job(id).expect("started job exists").clone();
            println!(
                "[{id}] 開始: {}",
                sanitize_url_for_history(&job.request.url)
            );
            let sender = sender.clone();
            let options = JobOptions {
                fetch_info,
                allow_private,
                max_concurrent,
                max_total_bytes: settings.effective_max_download_bytes(),
                info_timeout: Duration::from_secs(settings.info_timeout_seconds),
                download_timeout: seconds_to_duration(timeout_seconds),
                idle_timeout: seconds_to_duration(idle_timeout_seconds),
            };
            std::thread::spawn(move || {
                let result = run_job(id, &job.request, &options);
                let _ = sender.send(result);
            });
            running += 1;
        }
        if running == 0 {
            break;
        }
        let result = receiver
            .recv()
            .map_err(|_| "ダウンロード作業の結果を受け取れませんでした".to_owned())?;
        running -= 1;

        if handle_job_result(&mut queue, &result, record_history, history_file.as_ref()) {
            failures += 1;
        }
    }

    let summary = queue.summary();
    println!(
        "結果: 完了{}件、失敗{}件、取消{}件",
        summary.completed, summary.failed, summary.cancelled
    );
    if failures > 0 {
        Err(format!("{failures}件のダウンロードが完了しませんでした"))
    } else {
        Ok(())
    }
}

/// ジョブ結果をキューへ反映し、履歴へ記録する。失敗・取消ならtrueを返す。
fn handle_job_result(
    queue: &mut DownloadQueue,
    result: &JobResult,
    record_history: bool,
    history_file: Option<&PathBuf>,
) -> bool {
    let mut failed = false;
    if let Some(info) = &result.info {
        queue.set_media_identity(result.id, info.title.clone(), info.id.clone());
    }
    match result.outcome.status {
        HistoryStatus::Completed => {
            queue.finish(result.id, true, result.outcome.output.clone());
            match &result.outcome.output {
                Some(path) => println!("[{}] 完了: {}", result.id, path.display()),
                None => println!("[{}] 完了", result.id),
            }
        }
        HistoryStatus::Cancelled => {
            queue.cancel(result.id);
            failed = true;
            eprintln!(
                "[{}] 取消: {}",
                result.id,
                result
                    .outcome
                    .error
                    .as_deref()
                    .unwrap_or("キャンセルしました")
            );
        }
        _ => {
            queue.fail(
                result.id,
                result
                    .outcome
                    .error
                    .clone()
                    .unwrap_or_else(|| "yt-dlpが失敗しました".to_owned()),
            );
            failed = true;
            eprintln!(
                "[{}] 失敗: {}",
                result.id,
                result
                    .outcome
                    .error
                    .as_deref()
                    .unwrap_or("yt-dlpが失敗しました")
            );
        }
    }

    if record_history {
        record_job_history(queue, result, history_file.cloned());
    }
    failed
}

fn apply_overrides(request: &mut DownloadRequest, overrides: &DownloadOverrides) {
    if let Some(kind) = overrides.kind {
        request.kind = kind;
    }
    if let Some(quality) = overrides.quality {
        request.quality = quality;
    }
    if let Some(output_dir) = &overrides.output_dir {
        request.output_dir.clone_from(output_dir);
    }
    if let Some(value) = overrides.playlist {
        request.playlist = value;
    }
    if let Some(value) = overrides.embed_subtitles {
        request.embed_subtitles = value;
    }
    if let Some(value) = overrides.embed_metadata {
        request.embed_metadata = value;
    }
    if let Some(value) = overrides.embed_thumbnail {
        request.embed_thumbnail = value;
    }
    if let Some(value) = overrides.downloader {
        request.external_downloader = value;
    }
    if let Some(value) = overrides.aria2c_connections {
        request.aria2c_connections = value;
    }
}

fn seconds_to_duration(seconds: u64) -> Option<Duration> {
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

fn record_job_history(queue: &DownloadQueue, result: &JobResult, history_file: Option<PathBuf>) {
    let Some(job) = queue.job(result.id) else {
        return;
    };
    let mut entry = DownloadHistoryEntry::new(
        now_unix_seconds(),
        job.request.url.clone(),
        job.request.kind,
        result.outcome.status,
    );
    entry.media_id.clone_from(&job.media_id);
    entry.title.clone_from(&job.title);
    if let Some(info) = &result.info {
        entry.uploader = info.uploader_or_channel().map(str::to_owned);
        entry.duration_seconds = info.duration_seconds;
        entry.extractor.clone_from(&info.extractor);
    }
    entry.downloader = Some(result.actual_downloader);
    entry.output_path.clone_from(&result.outcome.output);
    entry.file_size_bytes = result
        .outcome
        .output
        .as_ref()
        .and_then(|output| std::fs::metadata(output).ok())
        .map(|metadata| metadata.len());
    let path = history_path(history_file);
    if let Err(error) = append_history_entry(&path, &entry) {
        eprintln!("警告: 履歴へ記録できませんでした: {error}");
    }
}

#[derive(Clone, Copy)]
struct JobOptions {
    fetch_info: bool,
    allow_private: bool,
    max_concurrent: usize,
    max_total_bytes: u64,
    info_timeout: Duration,
    download_timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
}

struct JobResult {
    id: u64,
    outcome: DownloadOutcome,
    info: Option<MediaInfo>,
    actual_downloader: ExternalDownloader,
}

struct DownloadOutcome {
    status: HistoryStatus,
    output: Option<PathBuf>,
    error: Option<String>,
}

fn run_job(id: u64, request: &DownloadRequest, options: &JobOptions) -> JobResult {
    if request.external_downloader == ExternalDownloader::Suzumebin {
        return run_suzumebin_job(id, request, options);
    }
    let info = if options.fetch_info {
        match fetch_media_info(request, options.info_timeout) {
            Ok(info) => {
                println!("[{id}] 情報取得: {}", info.display_title());
                Some(info)
            }
            Err(message) => {
                eprintln!("[{id}] 警告: 動画情報を取得できませんでした: {message}");
                None
            }
        }
    } else {
        None
    };

    let outcome = run_download(id, request, options);
    JobResult {
        id,
        outcome,
        info,
        actual_downloader: request.external_downloader,
    }
}

/// CLIのすずめ便経路。直接リンク・ページ候補1件・形式の直接URLを
/// 直接取得し、扱えない場合は知らせて標準経路へ戻す。
#[allow(clippy::too_many_lines)]
fn run_suzumebin_job(id: u64, request: &DownloadRequest, options: &JobOptions) -> JobResult {
    let direct_options = DirectDownloadOptions {
        connections: request.direct_connections,
        concurrent_downloads: options.max_concurrent,
        allow_private_addresses: options.allow_private,
        max_bytes_per_second: request.direct_max_bytes_per_second,
        max_total_bytes: Some(options.max_total_bytes),
        ..DirectDownloadOptions::default()
    };
    let control = DirectControl::new();
    let mut info: Option<MediaInfo> = None;
    let mut extra_headers: Vec<(String, String)> = Vec::new();
    let target: Result<(String, String), String> = if is_direct_media_url(&request.url) {
        Ok((
            request.url.clone(),
            suggested_file_name(&request.url).unwrap_or_else(|| "download.bin".to_owned()),
        ))
    } else {
        match explore_page(&request.url, &direct_options, &control) {
            Ok(Some(page)) if page.candidates.len() == 1 => {
                let target = page.candidates[0].clone();
                let name =
                    suggested_file_name(&target).unwrap_or_else(|| "download.bin".to_owned());
                Ok((target, name))
            }
            Ok(Some(page)) if page.candidates.len() > 1 => Err(format!(
                "ページ内に候補が{}件あります。directコマンドで候補を確認してください",
                page.candidates.len()
            )),
            Ok(_) | Err(_) => {
                // yt-dlp情報から単一ファイル形式を選ぶ。
                match fetch_media_info(request, options.info_timeout) {
                    Ok(fetched) => {
                        let embed = EmbedRequests {
                            subtitles: request.embed_subtitles,
                            metadata: request.embed_metadata,
                            thumbnail: request.embed_thumbnail,
                        };
                        let selected = select_direct_format(
                            &fetched,
                            request.kind,
                            request.quality,
                            embed,
                            request.playlist,
                        );
                        info = Some(fetched);
                        match selected {
                            Ok(selected) => {
                                extra_headers = selected.headers;
                                let stem = info
                                    .as_ref()
                                    .and_then(|info| info.title.as_deref())
                                    .unwrap_or("download")
                                    .chars()
                                    .map(|c| {
                                        if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                                            || c.is_control()
                                        {
                                            '_'
                                        } else {
                                            c
                                        }
                                    })
                                    .take(120)
                                    .collect::<String>();
                                Ok((selected.url, format!("{stem}.{}", selected.ext)))
                            }
                            Err(fallback) => Err(fallback.notice().to_owned()),
                        }
                    }
                    Err(_) => Err(
                        "すずめ便で取得できる形式を確認できないため、標準の方法でダウンロードします"
                            .to_owned(),
                    ),
                }
            }
        }
    };
    // 埋め込み要求は経路によらず標準へ戻して知らせる。
    // 直接リンク・ページ候補でも黙って無視しない。
    let embed = EmbedRequests {
        subtitles: request.embed_subtitles,
        metadata: request.embed_metadata,
        thumbnail: request.embed_thumbnail,
    };
    let target = match (target, embed_fallback_notice(embed)) {
        (Ok((target_url, _)), Some(notice)) => {
            println!("[{id}] {notice}");
            let mut standard_request = request.clone();
            standard_request.url = target_url;
            let outcome = run_download(id, &standard_request, options);
            return JobResult {
                id,
                outcome,
                info,
                actual_downloader: ExternalDownloader::Standard,
            };
        }
        (target, _) => target,
    };
    let (target_url, file_name) = match target {
        Ok(target) => target,
        Err(notice) => {
            // 候補が複数ある場合だけは失敗として知らせる。
            if notice.contains("候補が") {
                return JobResult {
                    id,
                    outcome: DownloadOutcome {
                        status: HistoryStatus::Failed,
                        output: None,
                        error: Some(notice),
                    },
                    info,
                    actual_downloader: ExternalDownloader::Suzumebin,
                };
            }
            println!("[{id}] {notice}");
            let outcome = run_download(id, request, options);
            return JobResult {
                id,
                outcome,
                info,
                actual_downloader: ExternalDownloader::Standard,
            };
        }
    };
    println!(
        "[{id}] すずめ便で取得します: {}",
        sanitize_url_for_history(&target_url)
    );
    let mut direct_options = direct_options;
    direct_options.extra_headers = extra_headers;
    let outcome = match download_direct(
        &target_url,
        &request.output_dir,
        &file_name,
        &direct_options,
        &control,
        &mut |progress| {
            if let Some(total) = progress.total_bytes.filter(|total| *total > 0) {
                #[allow(clippy::cast_precision_loss)]
                let percent = progress.downloaded_bytes as f64 * 100.0 / total as f64;
                println!("[{id}] {percent:.1}%（接続{}）", progress.connections);
            }
        },
    ) {
        Ok(result) => DownloadOutcome {
            status: HistoryStatus::Completed,
            output: Some(result.path),
            error: None,
        },
        Err(error) => DownloadOutcome {
            status: if matches!(error, seal_rust_core::direct::DirectError::Cancelled) {
                HistoryStatus::Cancelled
            } else {
                HistoryStatus::Failed
            },
            output: None,
            error: Some(error.to_string()),
        },
    };
    JobResult {
        id,
        outcome,
        info,
        actual_downloader: ExternalDownloader::Suzumebin,
    }
}

fn fetch_media_info(request: &DownloadRequest, timeout: Duration) -> Result<MediaInfo, String> {
    let args =
        build_info_args(&request.url, request.playlist).map_err(|error| error.to_string())?;
    let output = capture_yt_dlp(&args, timeout)?;
    parse_media_info(&output).map_err(|error| error.to_string())
}

fn print_download_event(id: u64, event: &DownloadEvent, output: &mut Option<PathBuf>) {
    match &event {
        DownloadEvent::Progress {
            percent,
            total,
            speed,
            eta,
        } => {
            println!(
                "[{id}] {percent:.1}%{} {} {}",
                total
                    .as_ref()
                    .map(|value| format!(" / {value}"))
                    .unwrap_or_default(),
                speed.as_deref().unwrap_or(""),
                eta.as_ref()
                    .map(|value| format!("残り {value}"))
                    .unwrap_or_default()
            );
        }
        DownloadEvent::Destination(path) => {
            *output = Some(path.clone());
            println!("[{id}] 保存先: {}", path.display());
        }
        DownloadEvent::Merging(path) => {
            *output = Some(path.clone());
            println!("[{id}] 結合中: {}", path.display());
        }
        DownloadEvent::Processing(message) => {
            println!("[{id}] 処理中: {}", mask_sensitive_text(message));
        }
        DownloadEvent::Error(message) => {
            eprintln!("[{id}] エラー: {}", mask_sensitive_text(message));
        }
        DownloadEvent::Other(message) => {
            // 抽出中の行も出す。URLや署名は伏せる。
            if let Some(activity) = seal_rust_core::summarize_activity_line(message) {
                println!("[{id}] {activity}");
            }
        }
    }
}

fn run_download(id: u64, request: &DownloadRequest, options: &JobOptions) -> DownloadOutcome {
    let yt_dlp_args = match build_download_args(request) {
        Ok(args) => args,
        Err(error) => {
            return DownloadOutcome {
                status: HistoryStatus::Failed,
                output: None,
                error: Some(error.to_string()),
            };
        }
    };
    if let Err(error) = std::fs::create_dir_all(&request.output_dir) {
        return DownloadOutcome {
            status: HistoryStatus::Failed,
            output: None,
            error: Some(format!("保存先を作れませんでした: {error}")),
        };
    }

    let mut state = DownloadState::Queued;
    let mut output: Option<PathBuf> = None;
    let limits = ProcessLimits {
        overall_timeout: options.download_timeout,
        idle_timeout: options.idle_timeout,
        max_line_bytes: MAX_OUTPUT_LINE_BYTES,
        max_total_bytes: None,
    };
    let end = run_yt_dlp(&yt_dlp_args, &limits, &mut |line| {
        let event = parse_output_line(line);
        print_download_event(id, &event, &mut output);
        state.apply(&event);
    });

    outcome_for_process_end(end, state, output)
}

/// yt-dlpの終了を結果へ写す。時間切れ（全体・無出力）は
/// キャンセルではなく失敗として履歴へ残す。
fn outcome_for_process_end(
    end: Result<ProcessEnd, String>,
    mut state: DownloadState,
    output: Option<PathBuf>,
) -> DownloadOutcome {
    match end {
        Ok(ProcessEnd::Exited(status)) => {
            state.finish(status.success(), output.clone());
            match state {
                DownloadState::Completed { output } => DownloadOutcome {
                    status: HistoryStatus::Completed,
                    output,
                    error: None,
                },
                DownloadState::Failed { message } => DownloadOutcome {
                    status: HistoryStatus::Failed,
                    output,
                    error: Some(message),
                },
                other => DownloadOutcome {
                    status: HistoryStatus::Failed,
                    output,
                    error: Some(format!("想定外の状態で終わりました: {other:?}")),
                },
            }
        }
        Ok(ProcessEnd::TimedOut) => DownloadOutcome {
            status: HistoryStatus::Failed,
            output,
            error: Some("タイムアウトしたため、ダウンロードを止めました".to_owned()),
        },
        Ok(ProcessEnd::IdleTimedOut) => DownloadOutcome {
            status: HistoryStatus::Failed,
            output,
            error: Some("出力がない状態が続いたため、ダウンロードを止めました".to_owned()),
        },
        Ok(ProcessEnd::OutputTooLarge) => DownloadOutcome {
            status: HistoryStatus::Failed,
            output,
            error: Some(format!(
                "yt-dlpの出力が大きすぎるため止めました（1行の上限{}KiB）",
                MAX_OUTPUT_LINE_BYTES / 1024
            )),
        },
        Ok(ProcessEnd::ReadError(message)) => DownloadOutcome {
            status: HistoryStatus::Failed,
            output,
            error: Some(format!("出力を読めなかったため止めました: {message}")),
        },
        Err(message) => DownloadOutcome {
            status: HistoryStatus::Failed,
            output,
            error: Some(message),
        },
    }
}

/// 表示専用に引数を並べる。実際の実行ではシェルを経由しない。
fn display_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            // URL中の認証情報やトークンは、表示にも残さない。
            let arg = if arg.starts_with("http://") || arg.starts_with("https://") {
                sanitize_url_for_history(arg)
            } else {
                arg.clone()
            };
            let needs_quotes = arg.is_empty()
                || !arg.chars().all(|c| {
                    c.is_ascii_alphanumeric()
                        || matches!(c, '-' | '_' | '.' | '/' | ':' | '=' | '@' | '%' | '+' | ',')
                });
            if needs_quotes {
                format!("'{}'", arg.replace('\'', "'\\''"))
            } else {
                arg
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------
// ファイルの場所
// ---------------------------------------------------------------------------

/// 履歴ファイルの場所を決める。
///
/// 優先順位は、明示指定、環境変数 `SEAL_RUST_HISTORY_FILE`、
/// OSのデータフォルダ、カレントフォルダの順。
fn history_path(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(path) = explicit {
        return path;
    }
    if let Some(path) = std::env::var_os("SEAL_RUST_HISTORY_FILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(path);
    }
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("seal-rust").join("history.jsonl");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("seal-rust")
            .join("history.jsonl");
    }
    if let Some(dir) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("seal-rust").join("history.jsonl");
    }
    PathBuf::from("seal-rust-history.jsonl")
}

/// 設定ファイルの場所を決める。
///
/// 優先順位は、明示指定、環境変数 `SEAL_RUST_SETTINGS_FILE`、
/// OSの設定フォルダ、カレントフォルダの順。
fn settings_path(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(path) = explicit {
        return path;
    }
    if let Some(path) = std::env::var_os("SEAL_RUST_SETTINGS_FILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(path);
    }
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("seal-rust").join("settings.json");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home)
            .join(".config")
            .join("seal-rust")
            .join("settings.json");
    }
    if let Some(dir) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("seal-rust").join("settings.json");
    }
    PathBuf::from("seal-rust-settings.json")
}

fn now_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// yt-dlpプロセスの起動・読み取り・停止
// ---------------------------------------------------------------------------

struct ProcessLimits {
    overall_timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
    max_line_bytes: usize,
    max_total_bytes: Option<usize>,
}

enum ProcessEnd {
    Exited(ExitStatus),
    TimedOut,
    IdleTimedOut,
    OutputTooLarge,
    ReadError(String),
}

/// 子プロセスを、途中で戻っても必ず止めて終了を待つための見張り。
struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn child_mut(&mut self) -> &mut Child {
        self.child.as_mut().expect("child is present")
    }

    /// プロセスグループごと止めて、終了を待つ。
    fn terminate(&mut self) {
        if let Some(mut child) = self.child.take() {
            terminate_child(&mut child);
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn spawn_yt_dlp(args: &[String]) -> Result<Child, String> {
    let mut command = Command::new("yt-dlp");
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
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

/// 子プロセスへ終了シグナルを送る。Unixではプロセスグループ全体へ送る。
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

/// 子プロセスを止めて、終了を待つ。まず穏やかに止め、
/// 猶予時間内に終わらなければ強制終了する。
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

/// yt-dlpを起動し、標準出力を1行ずつ上限付きで読みながらコールバックへ渡す。
///
/// タイムアウト、無出力タイムアウト、読み取りエラー、出力過大の
/// いずれでも子プロセスを止めて終了を待ってから戻る。
/// 標準出力を1行ずつ上限付きで読み、チャンネルへ送るスレッドを始める。
fn spawn_output_reader(
    stdout: std::process::ChildStdout,
    max_line_bytes: usize,
) -> mpsc::Receiver<Result<String, String>> {
    // 読み取りは別スレッドで行い、こちらはタイムアウトを見ながら待つ。

    let (sender, receiver) = mpsc::channel::<Result<String, String>>();
    // 読み取りスレッドは、子プロセスが止まれば出力が閉じて自然に終わる。
    // 孫プロセスが出力を握り続けた場合に備え、終了は待ち合わせない。
    let _reader = std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            match read_line_limited(&mut reader, max_line_bytes) {
                Ok(Some(Some(line))) => {
                    if sender.send(Ok(line)).is_err() {
                        return;
                    }
                }
                Ok(Some(None)) => {
                    let _ = sender.send(Err("oversize".to_owned()));
                    return;
                }
                Ok(None) => return,
                Err(error) => {
                    let _ = sender.send(Err(error.to_string()));
                    return;
                }
            }
        }
    });
    receiver
}

fn run_yt_dlp(
    args: &[String],
    limits: &ProcessLimits,
    on_line: &mut dyn FnMut(&str),
) -> Result<ProcessEnd, String> {
    let mut guard = ChildGuard {
        child: Some(spawn_yt_dlp(args)?),
    };
    let Some(stdout) = guard.child_mut().stdout.take() else {
        guard.terminate();
        return Ok(ProcessEnd::ReadError("yt-dlpの出力を読めません".to_owned()));
    };

    let receiver = spawn_output_reader(stdout, limits.max_line_bytes);

    let started = Instant::now();
    let mut last_output = Instant::now();
    let mut total_bytes = 0_usize;
    let end = loop {
        if let Some(timeout) = limits.overall_timeout {
            if started.elapsed() >= timeout {
                break ProcessEnd::TimedOut;
            }
        }
        if let Some(timeout) = limits.idle_timeout {
            if last_output.elapsed() >= timeout {
                break ProcessEnd::IdleTimedOut;
            }
        }
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(Ok(line)) => {
                last_output = Instant::now();
                total_bytes += line.len() + 1;
                if limits
                    .max_total_bytes
                    .is_some_and(|limit| total_bytes > limit)
                {
                    break ProcessEnd::OutputTooLarge;
                }
                on_line(&line);
            }
            Ok(Err(message)) if message == "oversize" => {
                break ProcessEnd::OutputTooLarge;
            }
            Ok(Err(message)) => {
                break ProcessEnd::ReadError(message);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // 出力が閉じていなくても、プロセス自体が終わっていれば抜ける。
                if let Ok(Some(status)) = guard.child_mut().try_wait() {
                    // 残りの出力を最後まで受け取る。
                    while let Ok(Ok(line)) = receiver.try_recv() {
                        on_line(&line);
                    }
                    guard.child = None;
                    break ProcessEnd::Exited(status);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                // 出力が閉じた。プロセスの終了を、タイムアウトを見ながら待つ。
                let end = loop {
                    match guard.child_mut().try_wait() {
                        Ok(Some(status)) => {
                            guard.child = None;
                            break ProcessEnd::Exited(status);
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
        }
    };

    if !matches!(end, ProcessEnd::Exited(_)) {
        guard.terminate();
    }
    Ok(end)
}

/// yt-dlpの出力を文字列として受け取る（動画情報取得用）。
/// 出力全体に上限を付け、タイムアウトも守る。
fn capture_yt_dlp(args: &[String], timeout: Duration) -> Result<String, String> {
    let mut output = String::new();
    let limits = ProcessLimits {
        overall_timeout: Some(timeout),
        idle_timeout: None,
        max_line_bytes: MAX_MEDIA_INFO_BYTES,
        max_total_bytes: Some(MAX_MEDIA_INFO_BYTES),
    };
    let end = run_yt_dlp(args, &limits, &mut |line| {
        output.push_str(line);
        output.push('\n');
    })?;
    match end {
        ProcessEnd::Exited(status) if status.success() => Ok(output),
        ProcessEnd::Exited(status) => Err(format!("yt-dlpが失敗しました（終了コード: {status}）")),
        ProcessEnd::TimedOut => Err(format!(
            "動画情報の取得がタイムアウトしました（{}秒）",
            timeout.as_secs()
        )),
        ProcessEnd::IdleTimedOut => Err("動画情報の取得で出力が止まりました".to_owned()),
        ProcessEnd::OutputTooLarge => Err(format!(
            "動画情報が大きすぎます（上限{}MiB）。プレイリストの件数が多すぎる可能性があります",
            MAX_MEDIA_INFO_BYTES / (1024 * 1024)
        )),
        ProcessEnd::ReadError(message) => Err(format!("yt-dlpの出力を読めませんでした: {message}")),
    }
}

/// 改行までを最大 `limit` バイトだけ読む。
///
/// 戻り値は、ファイル終端なら `None`、上限を超えた行なら `Some(None)`、
/// 通常の行なら `Some(Some(行))`。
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
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// 要求回数を数えるローカルサーバー。`/page` は候補1件のHTMLを返す。
    fn start_counting_server() -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let count = Arc::new(AtomicUsize::new(0));
        let count_clone = Arc::clone(&count);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let count_clone = Arc::clone(&count_clone);
                std::thread::spawn(move || {
                    let mut buffer = [0_u8; 4096];
                    let read = stream.read(&mut buffer).unwrap_or_default();
                    let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
                    count_clone.fetch_add(1, Ordering::SeqCst);
                    let (content_type, body): (&str, &[u8]) = if request.contains("/page") {
                        (
                            "text/html",
                            b"<html><video src=\"/movie.mp4\"></video></html>",
                        )
                    } else {
                        ("video/mp4", b"0123456789")
                    };
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body);
                    let _ = stream.flush();
                });
            }
        });
        (format!("http://{address}"), count)
    }

    #[test]
    fn timeout_is_failed_not_cancelled() {
        for end in [ProcessEnd::TimedOut, ProcessEnd::IdleTimedOut] {
            let outcome = outcome_for_process_end(Ok(end), DownloadState::Queued, None);
            assert_eq!(outcome.status, HistoryStatus::Failed);
        }
    }

    #[test]
    fn direct_media_url_skips_page_exploration() {
        let (base_url, count) = start_counting_server();
        let options = DirectDownloadOptions {
            allow_private_addresses: true,
            ..DirectDownloadOptions::default()
        };
        let control = DirectControl::new();
        // 直接メディアURLでは、ページ探索の余分な要求を送らない。
        let url = format!("{base_url}/movie.mp4?token=secret");
        let target = resolve_direct_target(&url, &options, &control).expect("direct target");
        assert_eq!(target, url);
        assert_eq!(count.load(Ordering::SeqCst), 0);
        // ページURLでは探索して候補を返す。
        let target = resolve_direct_target(&format!("{base_url}/page"), &options, &control)
            .expect("page target");
        assert!(target.ends_with("/movie.mp4"), "{target}");
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}
