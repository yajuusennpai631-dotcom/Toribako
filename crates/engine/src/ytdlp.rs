//! yt-dlp本体の検証付き更新（公式GitHub Releasesから）。
//!
//! youtubedl-androidの更新機能は検証なしのため使わない。取得は
//! GitHub公式ドメインだけに限定し、資産URLは完全一致形だけを受け付け、
//! `SHA2-256SUMS` のOpenPGP署名（固定した公式公開鍵）、SUMSの
//! ハッシュ、GitHub APIの資産digest、実ファイルのSHA-256の
//! 三者一致を確認してから、Kotlin側で入れ替える。
//! 入れ替え・1世代保持・動作確認・失敗時の復旧はKotlinグルーが担う。
//!
//! 自動確認は12時間間隔で知らせるだけ。自動インストールはしない。
//! ダウングレードもしない（夜間版から安定版へ戻す場合は
//! 「前の版に戻す」か「同梱版に戻す」を使う）。

#[cfg(target_os = "android")]
use crate::process;
use crate::{now_unix_seconds, Engine, YtDlpUpdateProgressEvent};
#[cfg(target_os = "android")]
use seal_rust_core::direct::{download_direct, fetch_bytes_limited};
use seal_rust_core::direct::{fetch_text_limited, DirectControl, DirectDownloadOptions};
#[cfg(target_os = "android")]
use seal_rust_core::{
    parse_sha256sums, verify_sums_against_digest, verify_ytdlp_sums_signature,
    BUNDLED_YT_DLP_VERSION, MAX_YT_DLP_ASSET_BYTES, MAX_YT_DLP_SIGNATURE_BYTES,
    MAX_YT_DLP_SUMS_BYTES,
};
use seal_rust_core::{
    parse_ytdlp_release_json, ytdlp_update_available, YtDlpChannel, YtDlpRelease, YtDlpUpdateState,
    UPDATE_ALLOWED_HOSTS, YT_DLP_CHECK_INTERVAL_SECONDS,
};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// 版記録ファイル（prefsと二重に持つ）。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct YtDlpRecord {
    channel: String,
    current_version: Option<String>,
    source: Option<String>,
    previous_version: Option<String>,
    latest_version: Option<String>,
    latest_channel: Option<String>,
    last_checked_at_unix_seconds: Option<u64>,
    updated_at_unix_seconds: Option<u64>,
}

impl Engine {
    fn ytdlp_record_path(&self) -> PathBuf {
        self.settings_path.parent().map_or_else(
            || PathBuf::from("toribako-ytdlp.json"),
            |parent| parent.join("toribako-ytdlp.json"),
        )
    }

    #[cfg(target_os = "android")]
    fn ytdlp_download_dir(&self) -> PathBuf {
        self.history_path.parent().map_or_else(
            || PathBuf::from("ytdlp-update"),
            |parent| parent.join("ytdlp-update"),
        )
    }

    fn read_ytdlp_record(&self) -> YtDlpRecord {
        std::fs::read_to_string(self.ytdlp_record_path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn write_ytdlp_record(&self, record: &YtDlpRecord) {
        if let Some(parent) = self.ytdlp_record_path().parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(record) {
            let _ = std::fs::write(self.ytdlp_record_path(), text);
        }
    }

    fn ytdlp_channel(&self) -> YtDlpChannel {
        let settings = self.settings().unwrap_or_default();
        YtDlpChannel::from_setting(&settings.ytdlp_channel)
    }

    fn github_options() -> DirectDownloadOptions {
        DirectDownloadOptions {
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
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(20),
            overall_timeout: Some(Duration::from_secs(30)),
            ..DirectDownloadOptions::default()
        }
    }

    /// 現在のyt-dlp状態。AndroidではKotlin側が実ファイルの
    /// version.py・prefs・同梱版を照合した結果を返す。
    /// 初回でも同梱版を表示できる。
    #[must_use]
    pub fn yt_dlp_state(&self) -> YtDlpUpdateState {
        let channel = self.ytdlp_channel();
        let record = self.read_ytdlp_record();
        let mut state = YtDlpUpdateState::new(channel);
        #[cfg(target_os = "android")]
        {
            state.supported = true;
            match process::yt_dlp_info() {
                Ok(text) => {
                    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                        state.current_version = value["currentVersion"]
                            .as_str()
                            .map(str::to_owned)
                            .filter(|version| !version.is_empty());
                        value["source"]
                            .as_str()
                            .unwrap_or("unknown")
                            .clone_into(&mut state.source);
                        if let Some(bundled) = value["bundledVersion"].as_str() {
                            if !bundled.is_empty() {
                                bundled.clone_into(&mut state.bundled_version);
                            }
                        }
                        state.previous_version = value["previousVersion"]
                            .as_str()
                            .map(str::to_owned)
                            .filter(|version| !version.is_empty());
                        state.has_previous = value["hasPrevious"].as_bool().unwrap_or(false);
                    }
                }
                Err(message) => {
                    state.message = Some(message);
                }
            }
            if state.current_version.is_none() {
                // 初回で版記録が空でも、同梱版を表示する。
                state.current_version = Some(state.bundled_version.clone());
                "bundled".clone_into(&mut state.source);
            }
        }
        #[cfg(not(target_os = "android"))]
        {
            state.supported = false;
            state.current_version = self.yt_dlp_version();
            "unknown".clone_into(&mut state.source);
            state.message = Some(
                "この端末ではyt-dlpの入れ替えはできません（Android版で更新できます）".to_owned(),
            );
        }
        if record.latest_channel.as_deref() == Some(channel.as_str()) {
            state.latest_version.clone_from(&record.latest_version);
            state.last_checked_at_unix_seconds = record.last_checked_at_unix_seconds;
        }
        if state.previous_version.is_none() {
            state.previous_version.clone_from(&record.previous_version);
        }
        state.update_available = match (&state.latest_version, &state.current_version) {
            (Some(latest), Some(current)) => ytdlp_update_available(latest, current),
            _ => false,
        };
        state
    }

    fn fetch_ytdlp_release(channel: YtDlpChannel) -> Result<YtDlpRelease, String> {
        let options = Self::github_options();
        let control = DirectControl::new();
        let json = fetch_text_limited(&channel.api_url(), 1024 * 1024, &options, &control)
            .map_err(|error| error.to_string())?;
        parse_ytdlp_release_json(&json, channel)
    }

    /// yt-dlpの最新版を確認する。自動確認（forceでない）は
    /// 設定が切れている場合と12時間以内の再確認を避ける。
    /// 知らせるだけで、自動インストールはしない。
    pub fn check_ytdlp_update(&self, force: bool) -> YtDlpUpdateState {
        let settings = self.settings().unwrap_or_default();
        let channel = YtDlpChannel::from_setting(&settings.ytdlp_channel);
        if !force && !settings.update_check_enabled {
            let mut state = self.yt_dlp_state();
            state.message = Some("自動確認は設定で切れています".to_owned());
            return state;
        }
        if !force {
            let record = self.read_ytdlp_record();
            if record.latest_channel.as_deref() == Some(channel.as_str())
                && record
                    .last_checked_at_unix_seconds
                    .is_some_and(|checked_at| {
                        now_unix_seconds().saturating_sub(checked_at)
                            < YT_DLP_CHECK_INTERVAL_SECONDS
                    })
            {
                return self.yt_dlp_state();
            }
        }
        match Self::fetch_ytdlp_release(channel) {
            Ok(release) => {
                let mut record = self.read_ytdlp_record();
                channel.as_str().clone_into(&mut record.channel);
                record.latest_version = Some(release.version.clone());
                record.latest_channel = Some(channel.as_str().to_owned());
                record.last_checked_at_unix_seconds = Some(now_unix_seconds());
                self.write_ytdlp_record(&record);
                let mut state = self.yt_dlp_state();
                if state.update_available {
                    state.message = Some(format!(
                        "yt-dlpの新しい版{}があります。設定から更新できます",
                        release.version
                    ));
                }
                state
            }
            Err(message) => {
                let mut state = self.yt_dlp_state();
                if force {
                    state.message = Some(format!("yt-dlp更新を確認できませんでした: {message}"));
                }
                state
            }
        }
    }

    /// yt-dlp更新の取得先チャンネルを変える（設定へ保存する）。
    pub fn set_ytdlp_channel(&self, channel: &str) -> Result<YtDlpUpdateState, String> {
        let channel = YtDlpChannel::from_setting(channel);
        let mut settings = self.settings()?;
        channel.as_str().clone_into(&mut settings.ytdlp_channel);
        seal_rust_core::save_settings(&self.settings_path, &settings)
            .map_err(|error| error.to_string())?;
        Ok(self.yt_dlp_state())
    }

    #[cfg(target_os = "android")]
    fn ensure_no_running_downloads(&self) -> Result<(), String> {
        let summary = self.lock_inner().queue.summary();
        if summary.running > 0 || summary.queued > 0 {
            return Err(
                "ダウンロード中はyt-dlpを更新できません。終わってから試してください".to_owned(),
            );
        }
        Ok(())
    }

    /// yt-dlpを最新版へ更新する。署名・チェックサム・digest・
    /// 実ファイルの三者一致を確認してから入れ替え、入れ替え後に
    /// Kotlin側で `--version` の動作確認を行う。失敗時は前の版へ戻る。
    pub fn update_ytdlp(
        &self,
        on_progress: impl Fn(YtDlpUpdateProgressEvent) + Send + Sync,
    ) -> Result<YtDlpUpdateState, String> {
        if self
            .ytdlp_updating
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("yt-dlp更新がすでに実行中です".to_owned());
        }
        let result = self.update_ytdlp_inner(&on_progress);
        self.ytdlp_updating.store(false, Ordering::SeqCst);
        match &result {
            Ok(state) => on_progress(YtDlpUpdateProgressEvent {
                status: "completed".to_owned(),
                percent: Some(100.0),
                message: state.message.clone(),
                version: state.current_version.clone(),
            }),
            Err(message) => on_progress(YtDlpUpdateProgressEvent {
                status: "failed".to_owned(),
                percent: None,
                message: Some(message.clone()),
                version: None,
            }),
        }
        result
    }

    #[allow(clippy::too_many_lines, clippy::needless_return)]
    #[cfg_attr(not(target_os = "android"), allow(clippy::unused_self))]
    fn update_ytdlp_inner(
        &self,
        on_progress: &(impl Fn(YtDlpUpdateProgressEvent) + Send + Sync),
    ) -> Result<YtDlpUpdateState, String> {
        #[cfg(not(target_os = "android"))]
        {
            let _ = on_progress;
            return Err(
                "この端末ではyt-dlpの入れ替えはできません（Android版で更新できます）".to_owned(),
            );
        }
        #[cfg(target_os = "android")]
        {
            self.ensure_no_running_downloads()?;
            let channel = self.ytdlp_channel();
            let emit = |status: &str, message: &str, version: Option<String>| {
                on_progress(YtDlpUpdateProgressEvent {
                    status: status.to_owned(),
                    percent: None,
                    message: Some(message.to_owned()),
                    version,
                });
            };
            emit("checking", "yt-dlpの最新版を確認中", None);
            let release = Self::fetch_ytdlp_release(channel)?;
            let before = self.yt_dlp_state();
            let current = before
                .current_version
                .clone()
                .unwrap_or_else(|| BUNDLED_YT_DLP_VERSION.to_owned());
            if !ytdlp_update_available(&release.version, &current) {
                let mut state = before;
                state.latest_version = Some(release.version.clone());
                state.message = Some(format!(
                    "yt-dlpは最新です（{current}）。ダウングレードはしません"
                ));
                return Ok(state);
            }
            // SUMSと署名を取得して、署名検証と三者一致の前半を確認する。
            emit(
                "verifying",
                "チェックサムと署名を検証中",
                Some(release.version.clone()),
            );
            let options = Self::github_options();
            let control = DirectControl::new();
            let sums_bytes = fetch_bytes_limited(
                &release.sums.download_url,
                MAX_YT_DLP_SUMS_BYTES,
                &options,
                &control,
            )
            .map_err(|error| error.to_string())?;
            let signature_bytes = fetch_bytes_limited(
                &release.signature.download_url,
                MAX_YT_DLP_SIGNATURE_BYTES,
                &options,
                &control,
            )
            .map_err(|error| error.to_string())?;
            verify_ytdlp_sums_signature(&sums_bytes, &signature_bytes)?;
            let sums_text = String::from_utf8(sums_bytes)
                .map_err(|_| "チェックサム一覧を読み取れませんでした".to_owned())?;
            let sums = parse_sha256sums(&sums_text)?;
            let expected_sha256 = verify_sums_against_digest(&sums, &release)?;

            // 本体を取得する。実ファイルのSHA-256が一致しない場合は
            // download_direct側で途中ファイルごと消して失敗する。
            emit(
                "downloading",
                "yt-dlp本体を取得中",
                Some(release.version.clone()),
            );
            let dir = self.ytdlp_download_dir();
            std::fs::create_dir_all(&dir)
                .map_err(|error| format!("保存先を作れませんでした: {error}"))?;
            let file_name = "yt-dlp.download";
            let _ = std::fs::remove_file(dir.join(file_name));
            let download_options = DirectDownloadOptions {
                connections: 4,
                allowed_hosts: Some(
                    UPDATE_ALLOWED_HOSTS
                        .iter()
                        .map(|host| (*host).to_owned())
                        .collect(),
                ),
                expected_sha256: Some(expected_sha256),
                max_total_bytes: Some(MAX_YT_DLP_ASSET_BYTES),
                connect_timeout: Duration::from_secs(15),
                read_timeout: Duration::from_secs(30),
                overall_timeout: Some(Duration::from_secs(600)),
                ..DirectDownloadOptions::default()
            };
            let download_control = DirectControl::new();
            let downloaded = download_direct(
                &release.binary.download_url,
                &dir,
                file_name,
                &download_options,
                &download_control,
                &mut |progress| {
                    on_progress(YtDlpUpdateProgressEvent {
                        status: "downloading".to_owned(),
                        percent: progress
                            .total_bytes
                            .filter(|total| *total > 0)
                            .map(|total| {
                                #[allow(clippy::cast_precision_loss)]
                                {
                                    progress.downloaded_bytes as f64 * 100.0 / total as f64
                                }
                            }),
                        message: Some("yt-dlp本体を取得中".to_owned()),
                        version: Some(release.version.clone()),
                    });
                },
            )
            .map_err(|error| error.to_string())?;
            if downloaded.bytes != release.binary.size_bytes {
                let _ = std::fs::remove_file(&downloaded.path);
                return Err("取得したyt-dlpの大きさが一致しないため、更新を止めました".to_owned());
            }

            // 入れ替え前に、ダウンロードが始まっていないか再確認する。
            if let Err(message) = self.ensure_no_running_downloads() {
                let _ = std::fs::remove_file(&downloaded.path);
                return Err(message);
            }
            emit(
                "installing",
                "yt-dlpを入れ替えて動作確認中",
                Some(release.version.clone()),
            );
            let name = release
                .name
                .clone()
                .unwrap_or_else(|| format!("yt-dlp {}", release.version));
            let install_result = process::yt_dlp_install(&downloaded.path, &release.version, &name);
            let _ = std::fs::remove_file(&downloaded.path);
            install_result?;

            let mut state = self.yt_dlp_state();
            let mut record = self.read_ytdlp_record();
            channel.as_str().clone_into(&mut record.channel);
            record.current_version.clone_from(&state.current_version);
            record.source = Some(state.source.clone());
            record.previous_version.clone_from(&state.previous_version);
            record.latest_version = Some(release.version.clone());
            record.latest_channel = Some(channel.as_str().to_owned());
            record.last_checked_at_unix_seconds = Some(now_unix_seconds());
            record.updated_at_unix_seconds = Some(now_unix_seconds());
            self.write_ytdlp_record(&record);
            state.message = Some(format!(
                "yt-dlpを{}へ更新しました（署名とチェックサムを検証済み）",
                release.version
            ));
            Ok(state)
        }
    }

    /// yt-dlpを1世代前の版へ戻す。
    #[allow(clippy::needless_return)]
    pub fn rollback_ytdlp(&self) -> Result<YtDlpUpdateState, String> {
        #[cfg(not(target_os = "android"))]
        {
            return Err(
                "この端末ではyt-dlpの入れ替えはできません（Android版で更新できます）".to_owned(),
            );
        }
        #[cfg(target_os = "android")]
        {
            self.ensure_no_running_downloads()?;
            process::yt_dlp_rollback()?;
            let mut state = self.yt_dlp_state();
            let mut record = self.read_ytdlp_record();
            record.current_version.clone_from(&state.current_version);
            record.source = Some(state.source.clone());
            record.previous_version.clone_from(&state.previous_version);
            record.updated_at_unix_seconds = Some(now_unix_seconds());
            self.write_ytdlp_record(&record);
            state.message = Some("yt-dlpを前の版へ戻しました".to_owned());
            Ok(state)
        }
    }

    /// yt-dlpをアプリ同梱版へ戻す。
    #[allow(clippy::needless_return)]
    pub fn restore_bundled_ytdlp(&self) -> Result<YtDlpUpdateState, String> {
        #[cfg(not(target_os = "android"))]
        {
            return Err(
                "この端末ではyt-dlpの入れ替えはできません（Android版で更新できます）".to_owned(),
            );
        }
        #[cfg(target_os = "android")]
        {
            self.ensure_no_running_downloads()?;
            process::yt_dlp_restore_bundled()?;
            let mut state = self.yt_dlp_state();
            let mut record = self.read_ytdlp_record();
            record.current_version.clone_from(&state.current_version);
            record.source = Some(state.source.clone());
            record.previous_version.clone_from(&state.previous_version);
            record.updated_at_unix_seconds = Some(now_unix_seconds());
            self.write_ytdlp_record(&record);
            state.message = Some(format!(
                "yt-dlpを同梱版{}へ戻しました",
                state.bundled_version
            ));
            Ok(state)
        }
    }
}
