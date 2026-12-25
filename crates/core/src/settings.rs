//! アプリ設定の保存と読み込み。
//!
//! 保存形式はJSON。理由は、項目名がそのまま読めて人間が確認・修正でき、
//! 項目が増えても古いファイルを読める（欠けた項目は既定値になる）ため。
//! 壊れたファイルや大きすぎるファイルでは落ちず、既定値へ戻して警告を返す。
//! Cookieやトークンのような秘密情報は、そもそも保存項目に持たない。
//! 知らない項目は読み込み時に捨てられ、保存し直すと消える。

use crate::{CoreError, DownloadKind, DownloadRequest, ExternalDownloader, Quality};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};

/// 現在の設定形式の版。
pub const SETTINGS_SCHEMA_VERSION: u32 = 5;
/// すずめ便で取得する1ファイルの既定の上限（バイト）。
/// 異常に大きい全体サイズでディスクやメモリを圧迫しないための上限で、
/// 設定 `max_download_bytes` で変えられる。
pub const DEFAULT_MAX_DOWNLOAD_BYTES: u64 = 16 * 1024 * 1024 * 1024;
/// 設定で指定できるダウンロード量上限の最大値（バイト）。
pub const MAX_DOWNLOAD_BYTES_LIMIT: u64 = 256 * 1024 * 1024 * 1024;
/// 設定ファイルとして読み込む上限（バイト）。これを超えたら壊れているとみなす。
pub const MAX_SETTINGS_BYTES: u64 = 256 * 1024;
/// 同時ダウンロード数の上限。
pub const MAX_CONCURRENT_DOWNLOADS: usize = 4;
/// 無出力タイムアウトの既定（秒）。応答しない取得先で何分も
/// 止まらないよう有限にし、設定で変更できる（0で無制限）。
pub const DEFAULT_DOWNLOAD_IDLE_TIMEOUT_SECONDS: u64 = 180;
/// 接続数の合計上限。同時ダウンロード数 × 1件あたりの接続数（aria2cや
/// すずめ便の分割取得）がこれを超えないよう、設定の正規化で調整する。
/// 相手サーバーへ過剰な接続を張らないための上限である。
pub const MAX_TOTAL_CONNECTIONS: usize = 16;

/// 1件あたりの接続数を、同時ダウンロード数との掛け算でも
/// 合計上限を超えない値へ調整する。
#[must_use]
pub fn effective_connections(requested: usize, concurrent_downloads: usize) -> usize {
    let concurrent = concurrent_downloads.clamp(1, MAX_CONCURRENT_DOWNLOADS);
    let per_download_cap = (MAX_TOTAL_CONNECTIONS / concurrent).max(1);
    requested.clamp(1, 16).min(per_download_cap)
}

/// アプリ設定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)] // 利用者が選ぶ独立したオン・オフ設定のため
pub struct AppSettings {
    pub version: u32,
    /// 既定の保存先フォルダ。
    pub output_dir: PathBuf,
    /// 既定のダウンロード種類（動画 / 音声のみ）。
    pub default_kind: DownloadKind,
    /// 既定の画質上限（高さピクセル）。Noneなら最高画質。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_height: Option<u32>,
    pub playlist: bool,
    pub embed_subtitles: bool,
    pub subtitle_languages: Vec<String>,
    /// メタデータを埋め込むか。既定はfalse。
    /// trueだとすずめ便では埋め込みができないため、経路によらず
    /// 標準経路へ戻して知らせる（字幕・サムネイルも同じ）。
    /// 既定でtrueだと、すずめ便を選んでも常に標準へ戻ってしまうため、
    /// 既定はfalseにして、埋め込みが欲しい場合だけ有効化する形にした。
    pub embed_metadata: bool,
    pub embed_thumbnail: bool,
    /// 同時に実行するダウンロード数（1〜4）。
    pub max_concurrent_downloads: usize,
    /// ダウンローダー（standard / aria2c / suzumebin）。既定は標準。
    pub downloader: ExternalDownloader,
    /// aria2cの接続数・分割数（1〜16、合計上限で調整される）。
    pub aria2c_connections: usize,
    /// aria2cの最小分割サイズ（MiB、1〜64）。
    pub aria2c_min_split_size_mb: u32,
    /// すずめ便（Suzumebin、直接取得エンジン）の接続数（1〜16、合計上限で調整される）。
    pub direct_connections: usize,
    /// すずめ便の速度制限（バイト/秒）。Noneなら無制限。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct_max_bytes_per_second: Option<u64>,
    /// すずめ便で取得する1ファイルの大きさ上限（バイト）。
    /// Noneなら既定上限（`DEFAULT_MAX_DOWNLOAD_BYTES`）を使う。
    /// 上限を超える全体サイズが分かった時点で、取得前に失敗する。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_download_bytes: Option<u64>,
    /// 動画情報取得のタイムアウト（秒）。
    pub info_timeout_seconds: u64,
    /// ダウンロード全体のタイムアウト（秒）。0なら無制限。
    pub download_timeout_seconds: u64,
    /// ダウンロード中に何も出力がない状態が続いた場合のタイムアウト（秒）。
    /// 既定は180秒。0なら無制限（設定で変更できる）。
    pub download_idle_timeout_seconds: u64,
    /// テーマ選択（system / dark / light）。画面の見た目だけに効く。
    pub theme: String,
    /// 起動時のアプリ更新確認（GitHub Releases）。既定は有効。
    /// 切ると自動確認はせず、画面からの手動確認だけになる。
    pub update_check_enabled: bool,
    /// yt-dlp更新の取得先チャンネル（stable / nightly）。既定は安定版。
    /// 自動確認はアプリ更新確認と同じスイッチで、12時間間隔で
    /// 知らせるだけ。自動インストールはしない。
    pub ytdlp_channel: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_SCHEMA_VERSION,
            output_dir: PathBuf::from("downloads"),
            default_kind: DownloadKind::Video,
            max_height: None,
            playlist: false,
            embed_subtitles: false,
            subtitle_languages: Vec::new(),
            embed_metadata: false,
            embed_thumbnail: false,
            max_concurrent_downloads: 2,
            downloader: ExternalDownloader::Standard,
            aria2c_connections: 4,
            aria2c_min_split_size_mb: 1,
            direct_connections: 4,
            direct_max_bytes_per_second: None,
            max_download_bytes: None,
            info_timeout_seconds: 120,
            download_timeout_seconds: 0,
            download_idle_timeout_seconds: DEFAULT_DOWNLOAD_IDLE_TIMEOUT_SECONDS,
            theme: "system".to_owned(),
            update_check_enabled: true,
            ytdlp_channel: "stable".to_owned(),
        }
    }
}

impl AppSettings {
    /// 値の範囲を整え、直した箇所を警告として返す。
    #[must_use]
    #[allow(clippy::too_many_lines)] // 項目ごとの調整と移行を1か所で見通すため
    pub fn normalized(mut self) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        if self.version > SETTINGS_SCHEMA_VERSION {
            warnings.push(format!(
                "設定形式の版{}は未対応のため、既定値で読み込みました",
                self.version
            ));
            return (Self::default(), warnings);
        }
        // 旧既定の情報取得タイムアウト60秒は、プレイリストで足りなかったため
        // 新既定120秒へ移行する。移行後は利用者が60秒へ戻すこともできる。
        if self.version < 2 && self.info_timeout_seconds == 60 {
            self.info_timeout_seconds = 120;
            warnings.push("情報取得タイムアウトを旧既定の60秒から120秒へ移行しました".to_owned());
        }
        // 旧既定ではembed_metadataがtrueで、すずめ便を選んでも
        // yt-dlp経由では常に標準へ戻り、直接リンク経路では黙って
        // 無視されていた。旧既定と利用者の明示指定を区別できないため、
        // 一度だけfalseへ移行する。埋め込みが欲しい場合は設定で戻せる
        // （その場合は経路によらず標準経路へ戻して知らせる）。
        if self.version < 3 && self.embed_metadata {
            self.embed_metadata = false;
            warnings.push(
                "メタデータ埋め込みの既定をオフへ移行しました（すずめ便が既定で効くようにするため。設定で戻せます）"
                    .to_owned(),
            );
        }
        // 旧既定では無出力タイムアウトが無制限（0）で、応答しない
        // 取得先では何分も止まったままになっていた。旧既定と明示指定を
        // 区別できないため、一度だけ有限の既定へ移行する。
        // 移行後は設定で0（無制限）へ戻すこともできる。
        if self.version < 4 && self.download_idle_timeout_seconds == 0 {
            self.download_idle_timeout_seconds = DEFAULT_DOWNLOAD_IDLE_TIMEOUT_SECONDS;
            warnings.push(format!(
                "進みがないときに止めるまでの時間を、無制限から{DEFAULT_DOWNLOAD_IDLE_TIMEOUT_SECONDS}秒へ移行しました（設定で戻せます）"
            ));
        }
        // 旧既定では同時実行数が1で、プレイリストの抽出と保存が
        // 同じ枠を占有し、1件の抽出待ちで全体が止まって見えた。
        // 旧既定と明示指定を区別できないため、1の場合だけ一度
        // 2へ移行する（抽出と保存を並行できる）。設定で1へ戻せる。
        if self.version < 5 && self.max_concurrent_downloads == 1 {
            self.max_concurrent_downloads = 2;
            warnings.push(
                "同時ダウンロード数を旧既定の1から2へ移行しました（抽出と保存を並行するため。設定で戻せます）"
                    .to_owned(),
            );
        }
        self.version = SETTINGS_SCHEMA_VERSION;
        if !matches!(self.ytdlp_channel.as_str(), "stable" | "nightly") {
            warnings.push("yt-dlpの取得先指定が正しくなかったため、安定版に戻しました".to_owned());
            "stable".clone_into(&mut self.ytdlp_channel);
        }
        if !matches!(self.theme.as_str(), "system" | "dark" | "light") {
            warnings
                .push("テーマ指定が正しくなかったため、端末に合わせる表示に戻しました".to_owned());
            "system".clone_into(&mut self.theme);
        }
        if self.output_dir.as_os_str().is_empty() {
            warnings.push("保存先が空だったため、既定の保存先に戻しました".to_owned());
            self.output_dir = Self::default().output_dir;
        }
        if let Some(height) = self.max_height {
            if !(144..=4320).contains(&height) {
                warnings.push(format!(
                    "画質上限{height}は範囲外のため、最高画質に戻しました"
                ));
                self.max_height = None;
            }
        }
        let before = self.subtitle_languages.len();
        self.subtitle_languages.retain(|language| {
            !language.is_empty()
                && language
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        });
        if self.subtitle_languages.len() != before {
            warnings.push("不正な字幕言語指定を取り除きました".to_owned());
        }
        let clamped = self
            .max_concurrent_downloads
            .clamp(1, MAX_CONCURRENT_DOWNLOADS);
        if clamped != self.max_concurrent_downloads {
            warnings.push(format!(
                "同時ダウンロード数を{clamped}に調整しました（1〜{MAX_CONCURRENT_DOWNLOADS}）"
            ));
            self.max_concurrent_downloads = clamped;
        }
        for (value, label) in [
            (&mut self.aria2c_connections, "aria2cの接続数"),
            (&mut self.direct_connections, "すずめ便の接続数"),
        ] {
            let adjusted = effective_connections(*value, self.max_concurrent_downloads);
            if adjusted != *value {
                warnings.push(format!(
                    "{label}を{adjusted}に調整しました（同時{}件との合計上限{MAX_TOTAL_CONNECTIONS}接続）",
                    self.max_concurrent_downloads
                ));
                *value = adjusted;
            }
        }
        let clamped = self.aria2c_min_split_size_mb.clamp(1, 64);
        if clamped != self.aria2c_min_split_size_mb {
            warnings.push(format!(
                "aria2cの最小分割サイズを{clamped}MiBに調整しました（1〜64MiB）"
            ));
            self.aria2c_min_split_size_mb = clamped;
        }
        if let Some(limit) = self.direct_max_bytes_per_second {
            if limit == 0 {
                warnings.push("すずめ便の速度制限を無制限に戻しました".to_owned());
                self.direct_max_bytes_per_second = None;
            } else if limit < 16 * 1024 {
                warnings.push("すずめ便の速度制限を16KiB/秒に調整しました".to_owned());
                self.direct_max_bytes_per_second = Some(16 * 1024);
            }
        }
        if let Some(limit) = self.max_download_bytes {
            if limit == 0 {
                warnings.push("ダウンロード量の上限を既定値に戻しました".to_owned());
                self.max_download_bytes = None;
            } else if limit > MAX_DOWNLOAD_BYTES_LIMIT {
                warnings.push(format!(
                    "ダウンロード量の上限を{}GiBに調整しました",
                    MAX_DOWNLOAD_BYTES_LIMIT / (1024 * 1024 * 1024)
                ));
                self.max_download_bytes = Some(MAX_DOWNLOAD_BYTES_LIMIT);
            }
        }
        let clamped = self.info_timeout_seconds.clamp(5, 600);
        if clamped != self.info_timeout_seconds {
            warnings.push(format!(
                "情報取得タイムアウトを{clamped}秒に調整しました（5〜600秒）"
            ));
            self.info_timeout_seconds = clamped;
        }
        for (value, label) in [
            (&mut self.download_timeout_seconds, "ダウンロード全体"),
            (&mut self.download_idle_timeout_seconds, "無出力時"),
        ] {
            if *value > 86_400 {
                warnings.push(format!("{label}タイムアウトを86400秒に調整しました"));
                *value = 86_400;
            }
        }
        (self, warnings)
    }

    /// すずめ便の1ファイル上限（バイト）。設定が無ければ既定上限。
    #[must_use]
    pub fn effective_max_download_bytes(&self) -> u64 {
        self.max_download_bytes
            .filter(|limit| *limit > 0)
            .unwrap_or(DEFAULT_MAX_DOWNLOAD_BYTES)
            .min(MAX_DOWNLOAD_BYTES_LIMIT)
    }

    /// 設定を土台に、1件分のダウンロード要求を作る。
    #[must_use]
    pub fn request_for(&self, url: impl Into<String>) -> DownloadRequest {
        DownloadRequest {
            url: url.into(),
            output_dir: self.output_dir.clone(),
            kind: self.default_kind,
            quality: self.max_height.map_or(Quality::Best, Quality::MaxHeight),
            playlist: self.playlist,
            playlist_items: None,
            playlist_item: false,
            embed_subtitles: self.embed_subtitles,
            subtitle_languages: self.subtitle_languages.clone(),
            embed_metadata: self.embed_metadata,
            embed_thumbnail: self.embed_thumbnail,
            external_downloader: self.downloader,
            aria2c_connections: self.aria2c_connections,
            aria2c_min_split_size_mb: self.aria2c_min_split_size_mb,
            direct_connections: self.direct_connections,
            direct_max_bytes_per_second: self.direct_max_bytes_per_second,
        }
    }

    /// 人間が読みやすいJSON文字列にする。
    pub fn to_json(&self) -> Result<String, CoreError> {
        serde_json::to_string_pretty(self)
            .map_err(|error| CoreError::SettingsSerialize(error.to_string()))
    }
}

/// 設定を読み込んだ結果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettingsLoad {
    pub settings: AppSettings,
    /// 既定値へ戻した、値を調整した等の警告。無ければ空。
    pub warnings: Vec<String>,
}

impl SettingsLoad {
    /// ファイルが無く、既定値のままかどうか。
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.warnings.is_empty() && self.settings == AppSettings::default()
    }
}

/// 設定JSON文字列を解析する。壊れていれば既定値と警告を返す。
#[must_use]
pub fn parse_settings(text: &str) -> SettingsLoad {
    match serde_json::from_str::<AppSettings>(text) {
        Ok(settings) => {
            let (settings, warnings) = settings.normalized();
            SettingsLoad { settings, warnings }
        }
        Err(error) => SettingsLoad {
            settings: AppSettings::default(),
            warnings: vec![format!(
                "設定ファイルが壊れているため、既定値で読み込みました: {error}"
            )],
        },
    }
}

/// 設定ファイルを読む。ファイルが無ければ既定値。
/// 壊れている、大きすぎる場合も落ちず、既定値と警告を返す。
pub fn load_settings(path: &Path) -> Result<SettingsLoad, CoreError> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SettingsLoad::default());
        }
        Err(error) => {
            return Err(CoreError::SettingsIo(format!(
                "設定ファイルを開けませんでした: {error}"
            )));
        }
    };
    let mut bytes = Vec::new();
    file.take(MAX_SETTINGS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            CoreError::SettingsIo(format!("設定ファイルを読めませんでした: {error}"))
        })?;
    if bytes.len() as u64 > MAX_SETTINGS_BYTES {
        return Ok(SettingsLoad {
            settings: AppSettings::default(),
            warnings: vec![format!(
                "設定ファイルが大きすぎる（上限{}KiB）ため、既定値で読み込みました",
                MAX_SETTINGS_BYTES / 1024
            )],
        });
    }
    let text = String::from_utf8_lossy(&bytes);
    Ok(parse_settings(&text))
}

/// 設定を保存する。親フォルダが無ければ作り、一時ファイルへ書いてから
/// 置き換えることで、途中で落ちても元の設定が壊れないようにする。
pub fn save_settings(path: &Path, settings: &AppSettings) -> Result<Vec<String>, CoreError> {
    let (settings, warnings) = settings.clone().normalized();
    let text = settings.to_json()?;
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|error| {
            CoreError::SettingsIo(format!("設定フォルダを作れませんでした: {error}"))
        })?;
    }
    let temp_path = path.with_extension("json.tmp");
    std::fs::write(&temp_path, format!("{text}\n"))
        .map_err(|error| CoreError::SettingsIo(format!("設定を書けませんでした: {error}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temp_path, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&temp_path, path).map_err(|error| {
        let _ = std::fs::remove_file(&temp_path);
        CoreError::SettingsIo(format!("設定を置き換えられませんでした: {error}"))
    })?;
    Ok(warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_settings_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "seal-rust-settings-test-{}-{name}.json",
            std::process::id()
        ))
    }

    #[test]
    fn defaults_are_sane() {
        let settings = AppSettings::default();
        assert_eq!(settings.output_dir, PathBuf::from("downloads"));
        assert_eq!(settings.default_kind, DownloadKind::Video);
        assert_eq!(settings.max_height, None);
        // 既定では埋め込まない（すずめ便が既定で効くようにするため）。
        assert!(!settings.embed_metadata);
        assert_eq!(settings.max_concurrent_downloads, 2);
        assert_eq!(settings.info_timeout_seconds, 120);
        // 無出力タイムアウトの既定は有限。全体は長い動画のため無制限。
        assert_eq!(
            settings.download_idle_timeout_seconds,
            DEFAULT_DOWNLOAD_IDLE_TIMEOUT_SECONDS
        );
        assert_eq!(settings.download_timeout_seconds, 0);
    }

    #[test]
    fn round_trips_through_file() {
        let path = temp_settings_path("roundtrip");
        let _ = std::fs::remove_file(&path);
        let settings = AppSettings {
            output_dir: PathBuf::from("/tmp/my downloads"),
            default_kind: DownloadKind::Audio,
            max_height: Some(720),
            embed_subtitles: true,
            subtitle_languages: vec!["ja".to_owned(), "en".to_owned()],
            max_concurrent_downloads: 3,
            ..AppSettings::default()
        };
        let warnings = save_settings(&path, &settings).expect("save");
        assert_eq!(warnings.len(), 0);
        let load = load_settings(&path).expect("load");
        assert_eq!(load.warnings.len(), 0);
        assert_eq!(load.settings, settings);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn broken_file_falls_back_to_defaults_with_warning() {
        let path = temp_settings_path("broken");
        std::fs::write(&path, "{broken json").expect("write broken");
        let load = load_settings(&path).expect("broken file does not fail");
        assert_eq!(load.settings, AppSettings::default());
        assert_eq!(load.warnings.len(), 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missing_file_is_defaults_without_warning() {
        let path = temp_settings_path("missing");
        let _ = std::fs::remove_file(&path);
        let load = load_settings(&path).expect("missing file");
        assert!(load.is_default());
    }

    #[test]
    fn oversize_file_falls_back_to_defaults() {
        let path = temp_settings_path("oversize");
        let big = " ".repeat(usize::try_from(MAX_SETTINGS_BYTES + 1).expect("size fits"));
        std::fs::write(&path, big).expect("write big");
        let load = load_settings(&path).expect("oversize does not fail");
        assert_eq!(load.settings, AppSettings::default());
        assert!(load.warnings[0].contains("大きすぎる"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn invalid_values_are_normalized_with_warnings() {
        let load = parse_settings(
            r#"{
                "output_dir": "",
                "max_height": 10,
                "subtitle_languages": ["ja", "bad;rm"],
                "max_concurrent_downloads": 99,
                "info_timeout_seconds": 1,
                "download_timeout_seconds": 999999
            }"#,
        );
        assert_eq!(load.settings.output_dir, PathBuf::from("downloads"));
        assert_eq!(load.settings.max_height, None);
        assert_eq!(load.settings.subtitle_languages, vec!["ja".to_owned()]);
        assert_eq!(
            load.settings.max_concurrent_downloads,
            MAX_CONCURRENT_DOWNLOADS
        );
        assert_eq!(load.settings.info_timeout_seconds, 5);
        assert_eq!(load.settings.download_timeout_seconds, 86_400);
        assert!(load.warnings.len() >= 5);
    }

    #[test]
    fn unknown_fields_and_secrets_are_dropped() {
        let load =
            parse_settings(r#"{"max_height": 480, "cookie": "secret-value", "token": "abc"}"#);
        assert_eq!(load.settings.max_height, Some(480));
        let json = load.settings.to_json().expect("serialize");
        assert!(!json.contains("secret-value"));
        assert!(!json.contains("cookie"));
        assert!(!json.contains("token"));
    }

    #[test]
    fn connection_product_is_capped() {
        assert_eq!(effective_connections(16, 1), 16);
        assert_eq!(effective_connections(16, 4), 4);
        assert_eq!(effective_connections(8, 2), 8);
        assert_eq!(effective_connections(0, 1), 1);

        let load = parse_settings(
            r#"{"max_concurrent_downloads": 4, "aria2c_connections": 16, "direct_connections": 16, "downloader": "aria2c"}"#,
        );
        assert_eq!(load.settings.aria2c_connections, 4);
        assert_eq!(load.settings.direct_connections, 4);
        assert_eq!(load.settings.downloader, ExternalDownloader::Aria2c);
        assert_ne!(load.warnings, Vec::<String>::new());
        let request = load.settings.request_for("https://example.com/watch?v=abc");
        assert_eq!(request.external_downloader, ExternalDownloader::Aria2c);
        assert_eq!(request.aria2c_connections, 4);
    }

    #[test]
    fn old_default_info_timeout_migrates_to_120() {
        let load = parse_settings(r#"{"version": 1, "info_timeout_seconds": 60}"#);
        assert_eq!(load.settings.info_timeout_seconds, 120);
        assert_eq!(load.settings.version, SETTINGS_SCHEMA_VERSION);
        // 移行後の版では、利用者が選んだ60秒をそのまま守る。
        let load = parse_settings(r#"{"version": 3, "info_timeout_seconds": 60}"#);
        assert_eq!(load.settings.info_timeout_seconds, 60);
        // 旧版でも60以外は利用者の指定として守る。
        let load = parse_settings(r#"{"version": 1, "info_timeout_seconds": 30}"#);
        assert_eq!(load.settings.info_timeout_seconds, 30);
    }

    #[test]
    fn old_default_embed_metadata_migrates_to_false() {
        // 旧版（version 2以下）で保存されたtrueは旧既定として移行する。
        let load = parse_settings(r#"{"version": 2, "embed_metadata": true}"#);
        assert!(!load.settings.embed_metadata);
        assert_eq!(load.settings.version, SETTINGS_SCHEMA_VERSION);
        assert!(load.warnings.iter().any(|w| w.contains("メタデータ")));
        // 移行後の版では、利用者が選んだtrueをそのまま守る。
        let load = parse_settings(r#"{"version": 3, "embed_metadata": true}"#);
        assert!(load.settings.embed_metadata);
        // 既定設定のままでは、すずめ便を止める埋め込み要求にならない。
        let request = AppSettings::default().request_for("https://example.com/watch?v=abc");
        assert!(!request.embed_metadata);
        assert!(!request.embed_subtitles);
        assert!(!request.embed_thumbnail);
    }

    #[test]
    fn old_unlimited_idle_timeout_migrates_to_finite() {
        let load = parse_settings(r#"{"version": 3, "download_idle_timeout_seconds": 0}"#);
        assert_eq!(
            load.settings.download_idle_timeout_seconds,
            DEFAULT_DOWNLOAD_IDLE_TIMEOUT_SECONDS
        );
        assert_eq!(load.settings.version, SETTINGS_SCHEMA_VERSION);
        assert!(load.warnings.iter().any(|w| w.contains("進みがない")));
        // 移行後の版では、利用者が選んだ0（無制限）をそのまま守る。
        let load = parse_settings(r#"{"version": 4, "download_idle_timeout_seconds": 0}"#);
        assert_eq!(load.settings.download_idle_timeout_seconds, 0);
        // 旧版でも0以外は利用者の指定として守る。
        let load = parse_settings(r#"{"version": 3, "download_idle_timeout_seconds": 60}"#);
        assert_eq!(load.settings.download_idle_timeout_seconds, 60);
    }

    #[test]
    fn max_download_bytes_is_normalized() {
        let settings = AppSettings::default();
        assert_eq!(
            settings.effective_max_download_bytes(),
            DEFAULT_MAX_DOWNLOAD_BYTES
        );
        let load = parse_settings(r#"{"max_download_bytes": 1073741824}"#);
        assert_eq!(load.settings.effective_max_download_bytes(), 1_073_741_824);
        let load = parse_settings(r#"{"max_download_bytes": 0}"#);
        assert_eq!(load.settings.max_download_bytes, None);
        let load = parse_settings(&format!(
            r#"{{"max_download_bytes": {}}}"#,
            MAX_DOWNLOAD_BYTES_LIMIT + 1
        ));
        assert_eq!(
            load.settings.max_download_bytes,
            Some(MAX_DOWNLOAD_BYTES_LIMIT)
        );
    }

    #[test]
    fn theme_is_validated() {
        let load = parse_settings(r#"{"theme": "dark"}"#);
        assert_eq!(load.settings.theme, "dark");
        let load = parse_settings(r#"{"theme": "rainbow"}"#);
        assert_eq!(load.settings.theme, "system");
    }

    #[test]
    fn request_for_applies_settings() {
        let settings = AppSettings {
            default_kind: DownloadKind::Audio,
            max_height: Some(720),
            playlist: true,
            ..AppSettings::default()
        };
        let request = settings.request_for("https://example.com/watch?v=abc");
        assert_eq!(request.kind, DownloadKind::Audio);
        assert_eq!(request.quality, Quality::MaxHeight(720));
        assert!(request.playlist);
        assert_eq!(request.output_dir, PathBuf::from("downloads"));
    }
    #[test]
    fn kind_and_downloader_use_lowercase_and_accept_legacy_capitalized() {
        // 画面が送る表記は小文字。古い大文字表記も読み込める。
        for (text, kind) in [
            (r#"{"default_kind": "video"}"#, DownloadKind::Video),
            (r#"{"default_kind": "audio"}"#, DownloadKind::Audio),
            (r#"{"default_kind": "Video"}"#, DownloadKind::Video),
            (r#"{"default_kind": "Audio"}"#, DownloadKind::Audio),
        ] {
            let load = parse_settings(text);
            assert_eq!(load.settings.default_kind, kind, "{text}");
        }
        for (text, downloader) in [
            (
                r#"{"downloader": "standard"}"#,
                ExternalDownloader::Standard,
            ),
            (r#"{"downloader": "aria2c"}"#, ExternalDownloader::Aria2c),
            (
                r#"{"downloader": "suzumebin"}"#,
                ExternalDownloader::Suzumebin,
            ),
            (
                r#"{"downloader": "Standard"}"#,
                ExternalDownloader::Standard,
            ),
            (r#"{"downloader": "Aria2c"}"#, ExternalDownloader::Aria2c),
            (
                r#"{"downloader": "Suzumebin"}"#,
                ExternalDownloader::Suzumebin,
            ),
        ] {
            let load = parse_settings(text);
            assert_eq!(load.settings.downloader, downloader, "{text}");
        }
        // 保存形式は小文字で固定する。
        let text = serde_json::to_string(&AppSettings::default()).expect("serialize");
        assert!(text.contains(r#""default_kind":"video""#), "{text}");
        assert!(text.contains(r#""downloader":"standard""#), "{text}");
    }

    #[test]
    fn old_single_concurrency_migrates_to_two() {
        let load = parse_settings(r#"{"version": 4, "max_concurrent_downloads": 1}"#);
        assert_eq!(load.settings.max_concurrent_downloads, 2);
        assert!(load
            .warnings
            .iter()
            .any(|w| w.contains("同時ダウンロード数")));
        // 移行後の版では、利用者が選んだ1をそのまま守る。
        let load = parse_settings(r#"{"version": 5, "max_concurrent_downloads": 1}"#);
        assert_eq!(load.settings.max_concurrent_downloads, 1);
        // 旧版でも2以上は利用者の指定として守る。
        let load = parse_settings(r#"{"version": 4, "max_concurrent_downloads": 3}"#);
        assert_eq!(load.settings.max_concurrent_downloads, 3);
    }

    #[test]
    fn ytdlp_channel_is_validated() {
        assert_eq!(AppSettings::default().ytdlp_channel, "stable");
        let load = parse_settings(r#"{"ytdlp_channel": "nightly"}"#);
        assert_eq!(load.settings.ytdlp_channel, "nightly");
        let load = parse_settings(r#"{"ytdlp_channel": "beta"}"#);
        assert_eq!(load.settings.ytdlp_channel, "stable");
    }
}
