//! 画面が持つジョブ行モデル。
//!
//! ダウンロード開始ボタンを押した瞬間に、選択項目から全行を作る。
//! エンジンの進捗イベントは該当行だけを更新し、全体表示は行の
//! 集計から計算する。開始応答（ジョブID一覧）が返る前に届いた
//! イベントは捨てずに一時保持し、ID登録後に順番どおり再生する。
//!
//! 時刻は呼び出し側がミリ秒で渡す。OSや画面に依存しないため、
//! 停滞判定や再試行単位を単体テストで固定できる。

/// 一時保持する未知ジョブイベントの上限。
/// 古いバッチの遅延イベントで無制限に溜まらないようにする。
pub const MAX_PENDING_JOB_EVENTS: usize = 512;
/// 変化がない状態が続いたら注記を出すまでの秒数。
pub const STALL_NOTE_SECONDS: u64 = 30;
/// 変化がない状態が続いたら注意パネルを出すまでの秒数。
pub const STALL_PANEL_SECONDS: u64 = 60;
/// 実行中0件なのに待機が残る状態で注意パネルを出すまでの秒数。
pub const QUEUED_WITHOUT_RUNNING_PANEL_SECONDS: u64 = 15;
/// 開始応答が無い状態で注意を出すまでの秒数。
pub const START_RESPONSE_PANEL_SECONDS: u64 = 10;
/// キャンセル応答が無い状態で注意を出すまでの秒数。
pub const CANCEL_RESPONSE_PANEL_SECONDS: u64 = 15;

/// ジョブ行の状態。表示文言は名詞で統一する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobRowStatus {
    Queued,
    Preparing,
    FetchingInfo,
    Downloading,
    Processing,
    Completed,
    Failed,
    Cancelled,
}

impl JobRowStatus {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "待機中",
            Self::Preparing => "準備中",
            Self::FetchingInfo => "情報取得中",
            Self::Downloading => "ダウンロード中",
            Self::Processing => "仕上げ中",
            Self::Completed => "完了",
            Self::Failed => "失敗",
            Self::Cancelled => "キャンセル済み",
        }
    }

    #[must_use]
    pub fn is_running(self) -> bool {
        matches!(
            self,
            Self::Preparing | Self::FetchingInfo | Self::Downloading | Self::Processing
        )
    }

    #[must_use]
    pub fn is_finished(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    fn from_event_status(status: &str) -> Option<Self> {
        match status {
            "queued" => Some(Self::Queued),
            "preparing" => Some(Self::Preparing),
            "fetching_info" => Some(Self::FetchingInfo),
            "downloading" => Some(Self::Downloading),
            "processing" => Some(Self::Processing),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// 行を最初に作るときの項目情報。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JobRowSeed {
    pub title: String,
    pub uploader: Option<String>,
    pub duration_seconds: Option<f64>,
}

/// ジョブ1件分の表示行。
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // pausedは表示状態そのもの
pub struct JobRow {
    /// 元の順序（0始まり）。並び替えはしない。
    pub index: usize,
    pub job_id: Option<u64>,
    pub title: String,
    pub uploader: Option<String>,
    pub duration_seconds: Option<f64>,
    pub status: JobRowStatus,
    pub percent: Option<f64>,
    pub total: Option<String>,
    pub speed: Option<String>,
    pub eta: Option<String>,
    pub output_path: Option<String>,
    /// 失敗理由の詳しい文（畳んで出す）。要約は `failure_summary`。
    pub message: Option<String>,
    pub downloader: String,
    pub connections: Option<u32>,
    pub paused: bool,
    /// 標準へ戻した等の知らせ。
    pub notice: Option<String>,
    /// 直近の作業内容の要約（URLや署名は伏せたもの）。
    pub activity: Option<String>,
    /// 現在の段階（explore / info / fallback / download / process等）。
    pub stage: Option<String>,
    /// 現在の段階の期限（秒）。期限を過ぎると自動で次へ進む。
    pub stage_deadline_seconds: Option<u64>,
    /// 待機の理由（同時実行数の枠待ち等）。
    pub wait_reason: Option<String>,
    /// ジョブ開始からの経過秒数（エンジン申告）。
    pub elapsed_seconds: Option<u64>,
    /// この行の実行が始まった時刻（ミリ秒）。
    pub started_at_ms: Option<u64>,
    /// 最後にイベントが届いた時刻（ミリ秒）。
    pub last_update_ms: Option<u64>,
    /// 状態・進捗・作業内容に意味のある変化があった時刻（ミリ秒）。
    pub last_change_ms: Option<u64>,
}

impl JobRow {
    fn new(index: usize, seed: JobRowSeed, downloader: &str) -> Self {
        Self {
            index,
            job_id: None,
            title: seed.title,
            uploader: seed.uploader,
            duration_seconds: seed.duration_seconds,
            status: JobRowStatus::Queued,
            percent: None,
            total: None,
            speed: None,
            eta: None,
            output_path: None,
            message: None,
            downloader: downloader.to_owned(),
            connections: None,
            paused: false,
            notice: None,
            activity: None,
            stage: None,
            stage_deadline_seconds: None,
            wait_reason: None,
            elapsed_seconds: None,
            started_at_ms: None,
            last_update_ms: None,
            last_change_ms: None,
        }
    }

    fn reset_for_retry(&mut self, downloader: &str) {
        self.job_id = None;
        self.status = JobRowStatus::Queued;
        self.percent = None;
        self.total = None;
        self.speed = None;
        self.eta = None;
        self.output_path = None;
        self.message = None;
        downloader.clone_into(&mut self.downloader);
        self.connections = None;
        self.paused = false;
        self.notice = None;
        self.activity = None;
        self.stage = None;
        self.stage_deadline_seconds = None;
        self.wait_reason = None;
        self.elapsed_seconds = None;
        self.started_at_ms = None;
        self.last_update_ms = None;
        self.last_change_ms = None;
    }

    /// 失敗理由の要約。詳しい理由は `message` を畳んで出す。
    #[must_use]
    pub fn failure_summary(&self) -> Option<String> {
        self.message.as_deref().map(summarize_failure)
    }

    /// 変化がないまま経過した秒数（実行中だけ）。
    #[must_use]
    pub fn unchanged_seconds(&self, now_ms: u64) -> Option<u64> {
        if !self.status.is_running() || self.paused {
            return None;
        }
        self.last_change_ms
            .map(|changed| now_ms.saturating_sub(changed) / 1000)
    }

    /// 30秒変化なしの注記。次に何が起きるかまで書く。
    #[must_use]
    pub fn stall_note(&self, now_ms: u64) -> Option<String> {
        let seconds = self.unchanged_seconds(now_ms)?;
        if seconds < STALL_NOTE_SECONDS {
            return None;
        }
        let activity = self
            .activity
            .as_deref()
            .unwrap_or("取得先の応答を待っています");
        Some(match self.stage_deadline_seconds {
            Some(deadline) => format!(
                "{seconds}秒ほど変化がありません。{activity}。この段階は最大{deadline}秒で、過ぎると自動で次へ進みます（失敗した曲は理由を残して飛ばします）"
            ),
            None => format!(
                "{seconds}秒ほど変化がありません。{activity}。進みがない状態が続くと自動で止めて次へ進みます"
            ),
        })
    }

    /// 一時停止ボタンを出してよいか。すずめ便で実際に
    /// ダウンロードしている間だけ（情報取得中は出さない）。
    #[must_use]
    pub fn can_pause(&self) -> bool {
        self.status == JobRowStatus::Downloading && self.downloader == "suzumebin" && !self.paused
    }

    /// 再開ボタンを出してよいか。
    #[must_use]
    pub fn can_resume(&self) -> bool {
        self.status == JobRowStatus::Downloading && self.downloader == "suzumebin" && self.paused
    }
}

/// エンジンから届く進捗イベントの、行モデルが使う部分。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JobEventInput {
    pub job_id: u64,
    pub status: String,
    pub percent: Option<f64>,
    pub total: Option<String>,
    pub speed: Option<String>,
    pub eta: Option<String>,
    pub output_path: Option<String>,
    pub message: Option<String>,
    pub title: Option<String>,
    pub downloader: Option<String>,
    pub connections: Option<u32>,
    pub paused: Option<bool>,
    pub notice: Option<String>,
    /// 何件中何件目か（1始まり）。
    pub index: Option<usize>,
    pub total_jobs: Option<usize>,
    /// 直近の作業内容の要約。
    pub activity: Option<String>,
    /// 現在の段階。
    pub stage: Option<String>,
    /// 現在の段階の期限（秒）。
    pub stage_deadline_seconds: Option<u64>,
    /// 待機の理由。
    pub wait_reason: Option<String>,
    /// ジョブ開始からの経過秒数。
    pub elapsed_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
struct PendingEvent {
    received_at_ms: u64,
    event: JobEventInput,
}

/// 行の集計。全体表示はここから計算する。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JobSummary {
    pub total: usize,
    pub completed: usize,
    pub running: usize,
    pub queued: usize,
    pub failed: usize,
    pub cancelled: usize,
}

impl JobSummary {
    #[must_use]
    pub fn finished(&self) -> usize {
        self.completed + self.failed + self.cancelled
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.running > 0 || self.queued > 0
    }
}

/// 停滞の注意表示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StallPanel {
    /// 実行中の行が60秒変化なし。
    RowUnchanged { row_index: usize, seconds: u64 },
    /// 実行中0件なのに待機が15秒残っている。
    QueuedWithoutRunning { seconds: u64 },
    /// 開始応答が10秒無い。
    StartNoResponse { seconds: u64 },
    /// キャンセル応答が15秒無い。
    CancelNoResponse { seconds: u64 },
}

/// ジョブ行の集まりと、未知イベントの一時保持。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JobRows {
    rows: Vec<JobRow>,
    pending: Vec<PendingEvent>,
    batch_started_at_ms: Option<u64>,
    last_event_at_ms: Option<u64>,
    /// 開始応答待ちの行と、頼んだ時刻。
    pending_start: Option<(Vec<usize>, u64)>,
    /// キャンセル応答待ちの行と、頼んだ時刻。
    pending_cancel: Option<(Vec<usize>, u64)>,
    queued_without_running_since_ms: Option<u64>,
    stall_dismissed_until_ms: Option<u64>,
}

impl JobRows {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 開始ボタンを押した瞬間に、選択項目から全行を生成する。
    /// 以前のバッチの行は置き換える。開始前に届いていた未知イベントは、
    /// このバッチのものではありえないため捨てる。
    pub fn begin_batch(&mut self, seeds: Vec<JobRowSeed>, downloader: &str, now_ms: u64) {
        self.rows = seeds
            .into_iter()
            .enumerate()
            .map(|(index, seed)| JobRow::new(index, seed, downloader))
            .collect();
        self.pending.clear();
        self.batch_started_at_ms = Some(now_ms);
        self.last_event_at_ms = None;
        self.pending_start = Some(((0..self.rows.len()).collect(), now_ms));
        self.pending_cancel = None;
        self.queued_without_running_since_ms = None;
        self.stall_dismissed_until_ms = None;
    }

    /// モック・初期表示用に、行だけを置く（開始応答待ちにはしない）。
    pub fn set_rows(&mut self, seeds: Vec<JobRowSeed>, downloader: &str, now_ms: u64) {
        self.begin_batch(seeds, downloader, now_ms);
        self.pending_start = None;
    }

    #[must_use]
    pub fn rows(&self) -> &[JobRow] {
        &self.rows
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    #[must_use]
    pub fn batch_started_at_ms(&self) -> Option<u64> {
        self.batch_started_at_ms
    }

    #[must_use]
    pub fn last_event_at_ms(&self) -> Option<u64> {
        self.last_event_at_ms
    }

    #[must_use]
    pub fn has_pending_start(&self) -> bool {
        self.pending_start.is_some()
    }

    #[must_use]
    pub fn pending_event_count(&self) -> usize {
        self.pending.len()
    }

    /// 開始応答のジョブID一覧を、行の順序どおりに割り当て、
    /// 一時保持していたイベントを再生する。
    ///
    /// エンジンの戻り値は選択項目の順序と対応する（項目ごとに
    /// 別ジョブへ展開するため）。件数が合わない場合は、割り当て
    /// られた分だけ進め、残りは開始応答待ちのままにする。
    pub fn assign_job_ids(&mut self, job_ids: &[u64], now_ms: u64) {
        let targets: Vec<usize> = match &self.pending_start {
            Some((rows, _)) => rows.clone(),
            None => (0..self.rows.len()).collect(),
        };
        for (row_index, job_id) in targets.iter().zip(job_ids.iter()) {
            if let Some(row) = self.rows.get_mut(*row_index) {
                row.job_id = Some(*job_id);
            }
        }
        let requested_at = self.pending_start.as_ref().map(|(_, at)| *at);
        if job_ids.len() >= targets.len() {
            self.pending_start = None;
        }
        self.replay_pending(requested_at, now_ms);
        self.observe(now_ms);
    }

    /// 1行分だけジョブIDを割り当てる（再試行を1件ずつ始める場合）。
    /// 一時保持していたイベントも再生する。
    pub fn assign_job_id(&mut self, row_index: usize, job_id: u64, now_ms: u64) {
        if let Some(row) = self.rows.get_mut(row_index) {
            row.job_id = Some(job_id);
        }
        let requested_at = self.pending_start.as_ref().map(|(_, at)| *at);
        if let Some((targets, _)) = &mut self.pending_start {
            targets.retain(|index| *index != row_index);
            if targets.is_empty() {
                self.pending_start = None;
            }
        }
        self.replay_pending(requested_at, now_ms);
        self.observe(now_ms);
    }

    /// 1行分の開始に失敗したことを記録する。
    pub fn fail_start_row(&mut self, row_index: usize, message: &str, now_ms: u64) {
        if let Some((targets, _)) = &mut self.pending_start {
            targets.retain(|index| *index != row_index);
            if targets.is_empty() {
                self.pending_start = None;
            }
        }
        if let Some(row) = self.rows.get_mut(row_index) {
            if !row.status.is_finished() {
                row.status = JobRowStatus::Failed;
                row.message = Some(mask_sensitive_text(message));
                row.last_update_ms = Some(now_ms);
                row.last_change_ms = Some(now_ms);
            }
        }
        self.observe(now_ms);
    }

    /// 再試行する行を待機中へ戻し、開始応答待ちにする。
    /// 完了済みの行は再試行に含めない（falseを返す）。
    pub fn prepare_retry(&mut self, row_index: usize, downloader: &str, now_ms: u64) -> bool {
        let Some(row) = self.rows.get_mut(row_index) else {
            return false;
        };
        if !matches!(row.status, JobRowStatus::Failed | JobRowStatus::Cancelled) {
            return false;
        }
        row.reset_for_retry(downloader);
        self.pending_start = Some((vec![row_index], now_ms));
        self.stall_dismissed_until_ms = None;
        true
    }

    /// 失敗した行だけをまとめて再試行の対象にする。
    /// 戻り値は対象の行番号（元の順序）。
    pub fn prepare_retry_failed(&mut self, downloader: &str, now_ms: u64) -> Vec<usize> {
        let targets = self.failed_row_indices();
        for row_index in &targets {
            if let Some(row) = self.rows.get_mut(*row_index) {
                row.reset_for_retry(downloader);
            }
        }
        if !targets.is_empty() {
            self.pending_start = Some((targets.clone(), now_ms));
            self.stall_dismissed_until_ms = None;
        }
        targets
    }

    /// 開始に失敗した（応答がエラーだった）行を失敗として記録する。
    pub fn fail_pending_start(&mut self, message: &str, now_ms: u64) {
        let targets: Vec<usize> = match self.pending_start.take() {
            Some((rows, _)) => rows,
            None => Vec::new(),
        };
        for row_index in targets {
            if let Some(row) = self.rows.get_mut(row_index) {
                if !row.status.is_finished() {
                    row.status = JobRowStatus::Failed;
                    row.message = Some(mask_sensitive_text(message));
                    row.last_update_ms = Some(now_ms);
                    row.last_change_ms = Some(now_ms);
                }
            }
        }
        self.observe(now_ms);
    }

    /// キャンセルを頼んだことを記録する（応答待ち判定のため）。
    pub fn mark_cancel_requested(&mut self, row_indices: &[usize], now_ms: u64) {
        let active: Vec<usize> = row_indices
            .iter()
            .copied()
            .filter(|index| {
                self.rows
                    .get(*index)
                    .is_some_and(|row| !row.status.is_finished())
            })
            .collect();
        if !active.is_empty() {
            self.pending_cancel = Some((active, now_ms));
        }
    }

    /// イベントを該当行へ反映する。未知のジョブIDは捨てずに
    /// 一時保持し、ID登録後に再生する。反映したらtrue。
    pub fn apply_event(&mut self, event: JobEventInput, now_ms: u64) -> bool {
        let Some(row_index) = self
            .rows
            .iter()
            .position(|row| row.job_id == Some(event.job_id))
        else {
            self.pending.push(PendingEvent {
                received_at_ms: now_ms,
                event,
            });
            if self.pending.len() > MAX_PENDING_JOB_EVENTS {
                let excess = self.pending.len() - MAX_PENDING_JOB_EVENTS;
                self.pending.drain(..excess);
            }
            return false;
        };
        self.apply_to_row(row_index, &event, now_ms);
        self.last_event_at_ms = Some(now_ms);
        self.observe(now_ms);
        true
    }

    fn replay_pending(&mut self, requested_at: Option<u64>, now_ms: u64) {
        let pending = std::mem::take(&mut self.pending);
        for item in pending {
            // 開始を頼む前に届いたものは、前のバッチの遅延イベント。
            if let Some(requested_at) = requested_at {
                if item.received_at_ms < requested_at {
                    continue;
                }
            }
            if self
                .rows
                .iter()
                .any(|row| row.job_id == Some(item.event.job_id))
            {
                // 再生時の時刻は、実際に届いた時刻を使う。
                self.apply_event(item.event, item.received_at_ms);
            } else {
                // まだ割り当てられていないIDの分は保持し続ける。
                self.pending.push(item);
            }
        }
        let _ = now_ms;
    }

    #[allow(clippy::too_many_lines)]
    fn apply_to_row(&mut self, row_index: usize, event: &JobEventInput, now_ms: u64) {
        let Some(row) = self.rows.get_mut(row_index) else {
            return;
        };
        let mut changed = false;
        if let Some(status) = JobRowStatus::from_event_status(&event.status) {
            // 終了済みの行は、遅れて届いたイベントで上書きしない。
            if row.status.is_finished() && status != row.status {
                return;
            }
            if status != row.status {
                row.status = status;
                changed = true;
            }
            if status.is_running() && row.started_at_ms.is_none() {
                row.started_at_ms = Some(now_ms);
                changed = true;
            }
            if status.is_finished() {
                row.paused = false;
                row.speed = None;
                row.eta = None;
                if status == JobRowStatus::Completed {
                    row.percent = Some(100.0);
                }
            }
        }
        if let Some(title) = &event.title {
            if !title.trim().is_empty() && row.title != *title {
                row.title.clone_from(title);
            }
        }
        if let Some(percent) = event.percent {
            let percent = percent.clamp(0.0, 100.0);
            if row
                .percent
                .is_none_or(|current| (current - percent).abs() > 0.01)
            {
                changed = true;
            }
            row.percent = Some(percent);
        }
        for (slot, value) in [
            (&mut row.total, &event.total),
            (&mut row.speed, &event.speed),
            (&mut row.eta, &event.eta),
            (&mut row.output_path, &event.output_path),
        ] {
            if let Some(value) = value {
                if slot.as_deref() != Some(value.as_str()) {
                    changed = true;
                }
                *slot = Some(value.clone());
            }
        }
        if let Some(downloader) = &event.downloader {
            if row.downloader != *downloader {
                changed = true;
            }
            row.downloader.clone_from(downloader);
        }
        // 接続数は実際にダウンロードしている間だけ見せる。
        // 抽出中は未使用であり、表示すると進んでいるように見えてしまう。
        let connections = if row.status == JobRowStatus::Downloading {
            event.connections.or(row.connections)
        } else {
            None
        };
        if row.connections != connections {
            row.connections = connections;
            changed = true;
        }
        if let Some(stage) = &event.stage {
            if row.stage.as_deref() != Some(stage.as_str()) {
                changed = true;
            }
            row.stage = Some(stage.clone());
        }
        if event.stage.is_some() {
            // 段階が変わったら期限もその段階のものへ置き換える
            // （期限なしの段階では前の期限を残さない）。
            row.stage_deadline_seconds = event.stage_deadline_seconds;
        } else if event.stage_deadline_seconds.is_some() {
            row.stage_deadline_seconds = event.stage_deadline_seconds;
        }
        if let Some(wait_reason) = &event.wait_reason {
            let wait_reason = mask_sensitive_text(wait_reason);
            if row.wait_reason.as_deref() != Some(wait_reason.as_str()) {
                changed = true;
            }
            row.wait_reason = Some(wait_reason);
        }
        if row.status != JobRowStatus::Queued {
            row.wait_reason = None;
        }
        // 経過秒数はハートビートでも更新するが、変化としては数えない
        // （停滞判定を誤魔化さないため）。
        if event.elapsed_seconds.is_some() {
            row.elapsed_seconds = event.elapsed_seconds;
        }
        if let Some(paused) = event.paused {
            if row.paused != paused {
                changed = true;
            }
            row.paused = paused;
        }
        if let Some(notice) = &event.notice {
            row.notice = Some(mask_sensitive_text(notice));
        }
        if let Some(activity) = &event.activity {
            let activity = mask_sensitive_text(activity);
            if row.activity.as_deref() != Some(activity.as_str()) {
                changed = true;
            }
            row.activity = Some(activity);
        }
        if let Some(message) = &event.message {
            // 失敗・キャンセルの理由だけを残す。進行中の知らせは
            // activity / notice 側で見せる。
            if matches!(row.status, JobRowStatus::Failed | JobRowStatus::Cancelled) {
                row.message = Some(mask_sensitive_text(message));
                changed = true;
            } else if row.activity.is_none() {
                row.activity = Some(mask_sensitive_text(message));
            }
        }
        row.last_update_ms = Some(now_ms);
        if changed || row.last_change_ms.is_none() {
            row.last_change_ms = Some(now_ms);
        }
        // キャンセル応答が届いた行は、応答待ちから外す。
        if row.status.is_finished() {
            if let Some((targets, _)) = &mut self.pending_cancel {
                targets.retain(|index| *index != row_index);
                if targets.is_empty() {
                    self.pending_cancel = None;
                }
            }
        }
    }

    /// 時刻の経過を観測する。画面のタイマーから定期的に呼ぶ。
    /// 「実行中0件なのに待機が残る」状態の開始時刻を記録する。
    pub fn observe(&mut self, now_ms: u64) {
        let summary = self.summary();
        if summary.running == 0 && summary.queued > 0 && self.pending_start.is_none() {
            if self.queued_without_running_since_ms.is_none() {
                self.queued_without_running_since_ms = Some(now_ms);
            }
        } else {
            self.queued_without_running_since_ms = None;
        }
    }

    /// 注意パネルを出すべき停滞があるか。
    #[must_use]
    pub fn stall_panel(&self, now_ms: u64) -> Option<StallPanel> {
        if self
            .stall_dismissed_until_ms
            .is_some_and(|until| now_ms < until)
        {
            return None;
        }
        if let Some((_, requested_at)) = &self.pending_start {
            let seconds = now_ms.saturating_sub(*requested_at) / 1000;
            if seconds >= START_RESPONSE_PANEL_SECONDS {
                return Some(StallPanel::StartNoResponse { seconds });
            }
        }
        if let Some((targets, requested_at)) = &self.pending_cancel {
            let still_active = targets.iter().any(|index| {
                self.rows
                    .get(*index)
                    .is_some_and(|row| !row.status.is_finished())
            });
            let seconds = now_ms.saturating_sub(*requested_at) / 1000;
            if still_active && seconds >= CANCEL_RESPONSE_PANEL_SECONDS {
                return Some(StallPanel::CancelNoResponse { seconds });
            }
        }
        if let Some(since) = self.queued_without_running_since_ms {
            let seconds = now_ms.saturating_sub(since) / 1000;
            if seconds >= QUEUED_WITHOUT_RUNNING_PANEL_SECONDS {
                return Some(StallPanel::QueuedWithoutRunning { seconds });
            }
        }
        self.rows.iter().find_map(|row| {
            let seconds = row.unchanged_seconds(now_ms)?;
            (seconds >= STALL_PANEL_SECONDS).then_some(StallPanel::RowUnchanged {
                row_index: row.index,
                seconds,
            })
        })
    }

    /// 「このまま待つ」を選んだら、しばらくパネルを出さない。
    pub fn dismiss_stall_panel(&mut self, now_ms: u64) {
        self.stall_dismissed_until_ms = Some(now_ms + STALL_PANEL_SECONDS * 1000);
    }

    #[must_use]
    pub fn summary(&self) -> JobSummary {
        let mut summary = JobSummary {
            total: self.rows.len(),
            ..JobSummary::default()
        };
        for row in &self.rows {
            match row.status {
                JobRowStatus::Queued => summary.queued += 1,
                JobRowStatus::Preparing
                | JobRowStatus::FetchingInfo
                | JobRowStatus::Downloading
                | JobRowStatus::Processing => summary.running += 1,
                JobRowStatus::Completed => summary.completed += 1,
                JobRowStatus::Failed => summary.failed += 1,
                JobRowStatus::Cancelled => summary.cancelled += 1,
            }
        }
        summary
    }

    /// 全体の進み具合（0〜100）。完了件数と実行中の進捗から計算する。
    #[must_use]
    pub fn overall_percent(&self) -> f64 {
        if self.rows.is_empty() {
            return 0.0;
        }
        let mut sum = 0.0;
        for row in &self.rows {
            sum += match row.status {
                JobRowStatus::Completed => 100.0,
                JobRowStatus::Processing => row.percent.unwrap_or(95.0).max(95.0),
                JobRowStatus::Downloading => row.percent.unwrap_or(0.0),
                _ => 0.0,
            };
        }
        #[allow(clippy::cast_precision_loss)]
        {
            (sum / self.rows.len() as f64).clamp(0.0, 100.0)
        }
    }

    #[must_use]
    pub fn active_row_indices(&self) -> Vec<usize> {
        self.rows
            .iter()
            .filter(|row| row.status.is_running())
            .map(|row| row.index)
            .collect()
    }

    #[must_use]
    pub fn failed_row_indices(&self) -> Vec<usize> {
        self.rows
            .iter()
            .filter(|row| row.status == JobRowStatus::Failed)
            .map(|row| row.index)
            .collect()
    }

    #[must_use]
    pub fn unfinished_row_indices(&self) -> Vec<usize> {
        self.rows
            .iter()
            .filter(|row| !row.status.is_finished())
            .map(|row| row.index)
            .collect()
    }

    #[must_use]
    pub fn job_ids(&self) -> Vec<u64> {
        self.rows.iter().filter_map(|row| row.job_id).collect()
    }

    /// 開始してからの経過秒数。
    #[must_use]
    pub fn elapsed_seconds(&self, now_ms: u64) -> Option<u64> {
        self.batch_started_at_ms
            .map(|started| now_ms.saturating_sub(started) / 1000)
    }

    /// 最後の更新からの経過秒数。
    #[must_use]
    pub fn since_last_event_seconds(&self, now_ms: u64) -> Option<u64> {
        self.last_event_at_ms
            .map(|last| now_ms.saturating_sub(last) / 1000)
    }
}

/// 失敗理由を短く要約する。詳しい理由は畳んで別に出す。
#[must_use]
pub fn summarize_failure(message: &str) -> String {
    let masked = mask_sensitive_text(message);
    let lower = masked.to_ascii_lowercase();
    let summary = if lower.contains("timed out")
        || lower.contains("timeout")
        || masked.contains("タイムアウト")
        || masked.contains("出力がない状態")
        || masked.contains("進みがない状態")
    {
        "時間切れ"
    } else if lower.contains("private")
        || lower.contains("sign in")
        || lower.contains("login")
        || masked.contains("非公開")
        || masked.contains("ログイン")
    {
        "公開範囲・ログインの制限"
    } else if lower.contains("unavailable")
        || lower.contains("not found")
        || lower.contains("404")
        || masked.contains("見つかりません")
    {
        "取得先が見つからない"
    } else if lower.contains("403")
        || lower.contains("forbidden")
        || lower.contains("permission")
        || masked.contains("許可")
    {
        "取得先に拒否された"
    } else if lower.contains("connection")
        || lower.contains("network")
        || lower.contains("dns")
        || lower.contains("ssl")
        || lower.contains("certificate")
        || masked.contains("接続")
        || masked.contains("通信")
    {
        "接続の失敗"
    } else if lower.contains("format") || lower.contains("no video") || masked.contains("形式") {
        "形式が合わない"
    } else if masked.contains("キャンセル") {
        "キャンセル済み"
    } else {
        // 最初の文を短く切る。
        let first = masked
            .split(['。', '\n'])
            .next()
            .unwrap_or_default()
            .trim()
            .trim_start_matches("ERROR:")
            .trim();
        if first.is_empty() {
            return "失敗".to_owned();
        }
        let shortened: String = first.chars().take(48).collect();
        return if first.chars().count() > 48 {
            format!("{shortened}…")
        } else {
            shortened
        };
    };
    summary.to_owned()
}

/// URL、署名、認証情報らしい部分を伏せる。
/// 画面・履歴・ログへそのまま出さないための最後の守り。
///
/// `Cookie:` / `Set-Cookie:` / `Authorization:` 等のヘッダ形式は、
/// 値の形によらずコロン以降を丸ごと伏せる（Cookie値は名前が
/// 任意のため、名前の列挙だけでは漏れる）。ヘッダ形式でなくても、
/// `;` 区切りの「名前=値」の並びや、Cookie名らしい「名前=値」は
/// 広めに伏せる。
#[must_use]
pub fn mask_sensitive_text(text: &str) -> String {
    let mut masked = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            masked.push('\n');
        }
        masked.push_str(&mask_sensitive_line(line));
    }
    let cleaned: String = masked
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() > 500 {
        let head: String = trimmed.chars().take(500).collect();
        format!("{head}…")
    } else {
        trimmed.to_owned()
    }
}

/// 1行分の伏せ字。認証系ヘッダがあれば、その値以降を丸ごと伏せる。
fn mask_sensitive_line(line: &str) -> String {
    if let Some(colon) = sensitive_header_colon(line) {
        // ヘッダ名までは残し、値は形によらず伏せる。
        // 例: "Cookie: SID=...; HSID=..." -> "Cookie: [伏せ字]"
        return format!("{}: [伏せ字]", &line[..colon]);
    }
    let mut masked = String::with_capacity(line.len());
    // "Bearer <token>" / "Basic <token>" の次トークンを伏せるため。
    let mut mask_next_token = false;
    // "foo=...; baz=..." のように空白を挟むCookieの並びの続き。
    let mut in_pair_list = false;
    for token in line.split_inclusive(char::is_whitespace) {
        let leading_len = token.len() - token.trim_start().len();
        let (leading, rest) = token.split_at(leading_len);
        let core_len = rest.trim_end().len();
        let (core, trailing) = rest.split_at(core_len);
        masked.push_str(leading);
        if core.is_empty() {
            masked.push_str(core);
        } else if mask_next_token {
            masked.push_str("[伏せ字]");
            mask_next_token = false;
        } else {
            masked.push_str(&mask_sensitive_token(core, in_pair_list));
            in_pair_list =
                core.contains('=') && (core.trim_end_matches(',').ends_with(';') || in_pair_list);
            mask_next_token = matches!(
                core.trim_matches(|c: char| !c.is_ascii_alphabetic())
                    .to_ascii_lowercase()
                    .as_str(),
                "bearer" | "basic"
            );
        }
        masked.push_str(trailing);
    }
    masked
}

/// 認証系ヘッダ（`Cookie:` 等）のコロンの位置を返す。
/// 行頭でなくても、文中・JSON風（`"Cookie": "..."`）でも拾う。
fn sensitive_header_colon(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_alphabetic() {
            index += 1;
            continue;
        }
        let start = index;
        while index < bytes.len() && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'-')
        {
            index += 1;
        }
        let name = &line[start..index];
        // ヘッダ名の直後の空白と引用符を読み飛ばしてコロンを探す。
        let mut cursor = index;
        while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t' | b'"' | b'\'') {
            cursor += 1;
        }
        if cursor < bytes.len() && bytes[cursor] == b':' && is_sensitive_header_name(name) {
            return Some(cursor);
        }
    }
    None
}

fn is_sensitive_header_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    // cookie / set-cookie / authorization / proxy-authorization /
    // x-api-key / x-auth-token / x-session-id 等を広く拾う。
    // "author:" のような通常の行を伏せないため、authは
    // ハイフン区切りの要素として現れた場合だけ拾う。
    if name.split('-').any(|part| part == "auth") {
        return true;
    }
    [
        "cookie",
        "authorization",
        "token",
        "secret",
        "password",
        "passwd",
        "credential",
        "session",
        "api-key",
        "apikey",
    ]
    .iter()
    .any(|part| name.contains(part))
}

fn mask_sensitive_token(core: &str, force_pair: bool) -> String {
    if core.contains("://")
        || core.to_ascii_lowercase().starts_with("www.")
        || is_signed_query_token(core)
    {
        return "[リンク]".to_owned();
    }
    // `SID=...;HSID=...` のような `;` 区切りの「名前=値」の並びは、
    // Cookieの形として値だけを全部伏せる（属性 Path=/ 等も含む）。
    if core.contains(';') && core.contains('=') {
        return core
            .split(';')
            .map(|segment| match segment.split_once('=') {
                Some((key, _)) if !key.trim().is_empty() => format!("{key}=[伏せ字]"),
                _ => segment.to_owned(),
            })
            .collect::<Vec<_>>()
            .join(";");
    }
    if let Some((key, _)) = core.split_once('=') {
        if force_pair || is_sensitive_key(key) || is_cookie_like_key(key) {
            return format!("{key}=[伏せ字]");
        }
        return core.to_owned();
    }
    if is_long_token(core) {
        return "[伏せ字]".to_owned();
    }
    core.to_owned()
}

/// Cookie名らしいキーか。既知のCookie名と、大文字中心の名前を拾う。
fn is_cookie_like_key(key: &str) -> bool {
    let key =
        key.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-' && c != '.');
    if key.len() < 2 {
        return false;
    }
    let lower = key.to_ascii_lowercase();
    if lower.starts_with("__secure-") || lower.starts_with("__host-") {
        return true;
    }
    if [
        "sid",
        "hsid",
        "ssid",
        "apisid",
        "sapisid",
        "sessionid",
        "session_id",
        "login_info",
        "visitor_info1_live",
        "ysc",
        "pref",
        "nid",
        "consent",
        "csrf",
        "csrftoken",
        "xsrf-token",
    ]
    .contains(&lower.as_str())
    {
        return true;
    }
    // SID / HSID / LOGIN_INFO のような大文字・数字・_・-だけの名前。
    key.chars().any(|c| c.is_ascii_alphabetic())
        && key
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn is_sensitive_key(key: &str) -> bool {
    let key = key
        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .to_ascii_lowercase();
    if [
        "token",
        "signature",
        "sig",
        "key",
        "password",
        "passwd",
        "secret",
        "auth",
        "cookie",
        "session",
        "policy",
        "key-pair-id",
        "googleaccessid",
        "x-amz-signature",
        "x-goog-signature",
        "expire",
        "expires",
    ]
    .iter()
    .any(|name| key == *name || key.ends_with(&format!("_{name}")))
    {
        return true;
    }
    // sessionid / access_token / auth_token / api_key 等の複合名。
    [
        "token",
        "secret",
        "password",
        "passwd",
        "cookie",
        "session",
        "signature",
        "credential",
        "auth",
        "api-key",
        "apikey",
        "api_key",
    ]
    .iter()
    .any(|part| key.contains(part))
}

fn is_signed_query_token(token: &str) -> bool {
    token.contains('?')
        && token.split(['?', '&']).any(|part| {
            part.split_once('=')
                .is_some_and(|(key, _)| is_sensitive_key(key))
        })
}

fn is_long_token(token: &str) -> bool {
    // 署名やトークンらしい、長くて空白のない英数字の塊。
    token.len() >= 48
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '+' | '='))
        && token.chars().any(|c| c.is_ascii_digit())
        && token.chars().any(|c| c.is_ascii_alphabetic())
}

/// yt-dlpの出力行を、画面に出せる短い作業内容へ要約する。
/// URLや署名は伏せ、抽出中の行を捨てずに「何を待っているか」を残す。
#[must_use]
pub fn summarize_activity_line(line: &str) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let lower = line.to_ascii_lowercase();
    let known = if lower.contains("downloading webpage") {
        Some("動画ページを取得中")
    } else if lower.contains("downloading player api")
        || lower.contains("downloading android player")
        || lower.contains("downloading ios player")
        || lower.contains("downloading tv player")
        || lower.contains("downloading web player")
    {
        Some("再生情報を取得中")
    } else if lower.contains("downloading m3u8 information")
        || lower.contains("downloading mpd manifest")
        || lower.contains("downloading manifest")
    {
        Some("配信情報を取得中")
    } else if lower.contains("extracting url") {
        Some("リンクを解析中")
    } else if lower.contains("retrying") || lower.contains("retry") && lower.contains("sleep") {
        Some("接続を再試行中")
    } else if lower.contains("sleeping") && lower.contains("seconds") {
        Some("取得先の制限のため待機中")
    } else if lower.starts_with("warning:") {
        Some("取得先から警告が出ています")
    } else if lower.contains("downloading item") || lower.contains("downloading playlist") {
        Some("プレイリストを取得中")
    } else if lower.contains("downloading subtitles") || lower.contains("writing video subtitles") {
        Some("字幕を取得中")
    } else if lower.contains("downloading thumbnail") {
        Some("サムネイルを取得中")
    } else if lower.contains("downloading metadata") {
        Some("メタデータを取得中")
    } else if lower.contains("has already been downloaded") {
        Some("保存済みのファイルを確認中")
    } else if lower.contains("deleting original file") {
        Some("仕上げ中")
    } else {
        None
    };
    if let Some(summary) = known {
        return Some(summary.to_owned());
    }
    // 知らない行は、伏せ字を通して短く出す。ただし保存先パスや
    // 形式IDの羅列は画面の役に立たないため、接頭辞だけ残す。
    let masked = mask_sensitive_text(line);
    let shortened: String = masked.chars().take(120).collect();
    if shortened.trim().is_empty() {
        None
    } else if masked.chars().count() > 120 {
        Some(format!("{shortened}…"))
    } else {
        Some(shortened)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeds(count: usize) -> Vec<JobRowSeed> {
        (1..=count)
            .map(|index| JobRowSeed {
                title: format!("曲 {index}"),
                uploader: Some("投稿者".to_owned()),
                duration_seconds: Some(180.0),
            })
            .collect()
    }

    fn event(job_id: u64, status: &str) -> JobEventInput {
        JobEventInput {
            job_id,
            status: status.to_owned(),
            ..JobEventInput::default()
        }
    }

    #[test]
    fn events_before_job_ids_are_buffered_and_replayed() {
        // 開始応答より先にqueuedとfetching_infoが届く競合の再現。
        let mut rows = JobRows::new();
        rows.begin_batch(seeds(3), "aria2c", 1_000);
        assert!(!rows.apply_event(event(11, "queued"), 1_010));
        let mut fetching = event(11, "fetching_info");
        fetching.activity = Some("動画ページを取得中".to_owned());
        fetching.index = Some(1);
        fetching.total_jobs = Some(3);
        assert!(!rows.apply_event(fetching, 1_020));
        assert!(!rows.apply_event(event(12, "queued"), 1_030));
        assert_eq!(rows.pending_event_count(), 3);
        assert_eq!(rows.summary().queued, 3);

        rows.assign_job_ids(&[11, 12, 13], 1_100);
        assert_eq!(rows.pending_event_count(), 0);
        assert_eq!(rows.rows()[0].status, JobRowStatus::FetchingInfo);
        assert_eq!(
            rows.rows()[0].activity.as_deref(),
            Some("動画ページを取得中")
        );
        assert_eq!(rows.rows()[1].status, JobRowStatus::Queued);
        assert_eq!(rows.summary().running, 1);
        assert_eq!(rows.summary().queued, 2);
    }

    #[test]
    fn event_updates_only_its_row() {
        let mut rows = JobRows::new();
        rows.begin_batch(seeds(15), "aria2c", 0);
        rows.assign_job_ids(&(1..=15).collect::<Vec<_>>(), 10);
        let mut progress = event(4, "downloading");
        progress.percent = Some(42.0);
        progress.speed = Some("1.0MiB/s".to_owned());
        assert!(rows.apply_event(progress, 1_000));
        assert_eq!(rows.rows()[3].percent, Some(42.0));
        assert!(rows.rows()[0].percent.is_none());
        assert!(rows.rows()[14].percent.is_none());
        let summary = rows.summary();
        assert_eq!(summary.running, 1);
        assert_eq!(summary.queued, 14);
    }

    #[test]
    fn summary_and_overall_percent_come_from_rows() {
        let mut rows = JobRows::new();
        rows.begin_batch(seeds(15), "standard", 0);
        rows.assign_job_ids(&(1..=15).collect::<Vec<_>>(), 10);
        for job_id in 1..=3 {
            rows.apply_event(event(job_id, "completed"), 1_000);
        }
        let mut progress = event(4, "downloading");
        progress.percent = Some(50.0);
        rows.apply_event(progress, 1_100);
        rows.apply_event(
            JobEventInput {
                message: Some("ERROR: Video unavailable".to_owned()),
                ..event(5, "failed")
            },
            1_200,
        );
        let summary = rows.summary();
        assert_eq!(summary.completed, 3);
        assert_eq!(summary.running, 1);
        assert_eq!(summary.queued, 10);
        assert_eq!(summary.failed, 1);
        // (3件完了 + 実行中50%) / 15件
        assert!((rows.overall_percent() - 23.333).abs() < 0.01);
        assert_eq!(
            rows.rows()[4].failure_summary().as_deref(),
            Some("取得先が見つからない")
        );
    }

    #[test]
    fn stall_note_and_panel_thresholds() {
        let mut rows = JobRows::new();
        rows.begin_batch(seeds(2), "aria2c", 0);
        rows.assign_job_ids(&[1, 2], 10);
        let mut progress = event(1, "downloading");
        progress.percent = Some(10.0);
        rows.apply_event(progress, 1_000);
        assert!(rows.rows()[0].stall_note(30_999).is_none());
        assert!(rows.rows()[0].stall_note(31_000).is_some());
        assert!(rows.stall_panel(60_999).is_none());
        assert_eq!(
            rows.stall_panel(61_000),
            Some(StallPanel::RowUnchanged {
                row_index: 0,
                seconds: 60
            })
        );
        // 「このまま待つ」でしばらく出さない。
        rows.dismiss_stall_panel(61_000);
        assert!(rows.stall_panel(90_000).is_none());
        assert!(rows.stall_panel(121_000).is_some());
        // 進捗が動けば停滞は解ける。
        let mut progress = event(1, "downloading");
        progress.percent = Some(11.0);
        rows.apply_event(progress, 122_000);
        assert!(rows.stall_panel(130_000).is_none());
    }

    #[test]
    fn queued_without_running_and_no_response_panels() {
        // 開始応答が10秒無い。
        let mut rows = JobRows::new();
        rows.begin_batch(seeds(3), "standard", 0);
        assert!(rows.stall_panel(9_999).is_none());
        assert_eq!(
            rows.stall_panel(10_000),
            Some(StallPanel::StartNoResponse { seconds: 10 })
        );
        // 応答は来たが実行中0件で待機だけが残る。
        rows.assign_job_ids(&[1, 2, 3], 10_000);
        rows.observe(10_000);
        assert!(rows.stall_panel(24_999).is_none());
        assert_eq!(
            rows.stall_panel(25_000),
            Some(StallPanel::QueuedWithoutRunning { seconds: 15 })
        );
        // 1件動き出せば解ける。
        rows.apply_event(event(1, "fetching_info"), 26_000);
        assert!(rows.stall_panel(40_000).is_none());
        // キャンセル応答が15秒無い。
        rows.mark_cancel_requested(&[0, 1, 2], 40_000);
        assert!(rows.stall_panel(54_999).is_none());
        assert_eq!(
            rows.stall_panel(55_000),
            Some(StallPanel::CancelNoResponse { seconds: 15 })
        );
        rows.apply_event(event(1, "cancelled"), 56_000);
        rows.apply_event(event(2, "cancelled"), 56_000);
        rows.apply_event(event(3, "cancelled"), 56_000);
        assert!(rows.stall_panel(80_000).is_none());
        assert_eq!(rows.summary().cancelled, 3);
        assert_eq!(JobRowStatus::Cancelled.label(), "キャンセル済み");
    }

    #[test]
    fn retry_targets_failed_rows_only() {
        let mut rows = JobRows::new();
        rows.begin_batch(seeds(4), "standard", 0);
        rows.assign_job_ids(&[1, 2, 3, 4], 10);
        rows.apply_event(event(1, "completed"), 100);
        rows.apply_event(event(2, "failed"), 100);
        rows.apply_event(event(3, "cancelled"), 100);
        rows.apply_event(event(4, "failed"), 100);
        assert_eq!(rows.failed_row_indices(), vec![1, 3]);
        // 完了済みは単体再試行の対象にしない。キャンセル済みは
        // 「キャンセルして再試行」のため単体では対象になるが、
        // 失敗分まとめてには含めない。
        assert!(!rows.prepare_retry(0, "standard", 200));
        let targets = rows.prepare_retry_failed("standard", 200);
        assert_eq!(targets, vec![1, 3]);
        assert_eq!(rows.rows()[0].status, JobRowStatus::Completed);
        assert_eq!(rows.rows()[1].status, JobRowStatus::Queued);
        assert_eq!(rows.rows()[1].job_id, None);
        // 再試行の開始応答より先に届いたイベントも再生される。
        rows.apply_event(event(22, "fetching_info"), 210);
        rows.assign_job_ids(&[22, 24], 220);
        assert_eq!(rows.rows()[1].job_id, Some(22));
        assert_eq!(rows.rows()[1].status, JobRowStatus::FetchingInfo);
        assert_eq!(rows.rows()[3].job_id, Some(24));
        assert_eq!(rows.summary().completed, 1);
    }

    #[test]
    fn timed_out_row_is_failed_and_retryable() {
        // 時間切れはエンジンがfailedとして送る。失敗行として
        // 「この曲を再試行」「失敗したN件を再試行」の対象になり、
        // キャンセル済みには数えない。
        let mut rows = JobRows::new();
        rows.begin_batch(seeds(3), "standard", 0);
        rows.assign_job_ids(&[1, 2, 3], 10);
        rows.apply_event(event(1, "completed"), 100);
        rows.apply_event(
            JobEventInput {
                message: Some("出力がない状態が続いたため、ダウンロードを止めました".to_owned()),
                ..event(2, "failed")
            },
            100,
        );
        rows.apply_event(event(3, "cancelled"), 100);
        let summary = rows.summary();
        assert_eq!(summary.completed, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.cancelled, 1);
        assert_eq!(rows.rows()[1].status, JobRowStatus::Failed);
        assert_eq!(rows.rows()[1].status.label(), "失敗");
        assert_eq!(
            rows.rows()[1].failure_summary().as_deref(),
            Some("時間切れ")
        );
        assert_eq!(rows.failed_row_indices(), vec![1]);
        let targets = rows.prepare_retry_failed("standard", 200);
        assert_eq!(targets, vec![1]);
        assert_eq!(rows.rows()[1].status, JobRowStatus::Queued);
        assert_eq!(rows.rows()[0].status, JobRowStatus::Completed);
        assert_eq!(rows.rows()[2].status, JobRowStatus::Cancelled);
    }

    #[test]
    fn finished_row_is_not_overwritten_by_late_event() {
        let mut rows = JobRows::new();
        rows.begin_batch(seeds(1), "standard", 0);
        rows.assign_job_ids(&[1], 10);
        rows.apply_event(event(1, "completed"), 100);
        let mut late = event(1, "downloading");
        late.percent = Some(10.0);
        rows.apply_event(late, 200);
        assert_eq!(rows.rows()[0].status, JobRowStatus::Completed);
        assert_eq!(rows.rows()[0].percent, Some(100.0));
    }

    #[test]
    fn activity_summary_masks_urls_and_signatures() {
        assert_eq!(
            summarize_activity_line("[youtube] abc123: Downloading webpage").as_deref(),
            Some("動画ページを取得中")
        );
        assert_eq!(
            summarize_activity_line(
                "WARNING: [youtube] Unable to download webpage: HTTP Error 403. Retrying (1/3)..."
            )
            .as_deref(),
            Some("接続を再試行中")
        );
        let masked = summarize_activity_line(
            "[generic] Extracting URL: https://example.com/watch?v=abc&signature=secretvalue",
        )
        .expect("summary");
        assert!(!masked.contains("example.com"));
        assert!(!masked.contains("secretvalue"));
        let masked = mask_sensitive_text(
            "failed https://cdn.example.com/a.mp4?token=abc123&expire=999 token=xyz",
        );
        assert!(!masked.contains("cdn.example.com"));
        assert!(!masked.contains("abc123"));
        assert!(!masked.contains("xyz"));
        assert_eq!(summarize_activity_line("   "), None);
    }

    #[test]
    fn cookie_and_authorization_headers_are_masked() {
        // Cookieヘッダ形式は、値が短くても・名前が任意でも残さない。
        let masked = mask_sensitive_text("Cookie: SID=abc123; HSID=def456; theme=dark");
        assert_eq!(masked, "Cookie: [伏せ字]");
        let masked = mask_sensitive_text("Set-Cookie: sessionid=xyz789; Path=/; HttpOnly");
        assert_eq!(masked, "Set-Cookie: [伏せ字]");
        let masked = mask_sensitive_text("Authorization: Bearer short-token-value");
        assert_eq!(masked, "Authorization: [伏せ字]");
        // 文中・JSON風でもヘッダ以降は伏せる。
        let masked =
            mask_sensitive_text("ERROR: request failed headers={\"Cookie\": \"SID=abc123\"}");
        assert!(!masked.contains("abc123"), "{masked}");
        // ヘッダ形式でなくても、Cookieらしい「名前=値」は伏せる。
        for line in [
            "SID=abc123",
            "HSID=def456",
            "sessionid=xyz789",
            "__Secure-3PSID=ghi000",
            "SID=abc123;HSID=def456",
            "foo=bar123; baz=qux456",
            "Bearer short-token-value",
        ] {
            let masked = mask_sensitive_text(line);
            for secret in [
                "abc123",
                "def456",
                "xyz789",
                "ghi000",
                "bar123",
                "qux456",
                "short-token-value",
            ] {
                assert!(!masked.contains(secret), "{line} -> {masked}");
            }
        }
        // 抽出中の行の要約表示は壊さない。
        assert_eq!(
            summarize_activity_line("[youtube] abc123: Downloading webpage").as_deref(),
            Some("動画ページを取得中")
        );
        assert_eq!(
            summarize_activity_line("[download] Destination: movie.mp4").as_deref(),
            Some("[download] Destination: movie.mp4")
        );
        assert_eq!(
            mask_sensitive_text("author: Some Channel"),
            "author: Some Channel"
        );
        let masked = summarize_activity_line("Cookie: SID=abc123; HSID=def456").expect("summary");
        assert!(!masked.contains("abc123"), "{masked}");
        assert!(!masked.contains("def456"), "{masked}");
    }

    #[test]
    fn failure_summary_is_short() {
        assert_eq!(
            summarize_failure("ERROR: The read operation timed out"),
            "時間切れ"
        );
        assert_eq!(
            summarize_failure("動画情報の取得がタイムアウトしました（120秒）"),
            "時間切れ"
        );
        assert_eq!(
            summarize_failure("ERROR: Private video. Sign in if you have been granted access"),
            "公開範囲・ログインの制限"
        );
    }
    #[test]
    fn stage_connections_and_pause_rules() {
        let mut rows = JobRows::new();
        rows.begin_batch(seeds(2), "suzumebin", 0);
        rows.assign_job_ids(&[1, 2], 10);
        rows.apply_event(
            JobEventInput {
                job_id: 1,
                status: "fetching_info".to_owned(),
                connections: Some(4),
                activity: Some("情報を取得中".to_owned()),
                stage: Some("info".to_owned()),
                stage_deadline_seconds: Some(60),
                ..JobEventInput::default()
            },
            1_000,
        );
        // 情報取得中は接続数を出さず、一時停止もできない。
        assert_eq!(rows.rows()[0].connections, None);
        assert!(!rows.rows()[0].can_pause());
        let note = rows.rows()[0].stall_note(31_000).expect("stall note");
        assert!(note.contains("最大60秒"));
        assert!(note.contains("自動で次へ進みます"));
        rows.apply_event(
            JobEventInput {
                job_id: 1,
                status: "downloading".to_owned(),
                connections: Some(4),
                stage: Some("download".to_owned()),
                ..JobEventInput::default()
            },
            32_000,
        );
        assert_eq!(rows.rows()[0].connections, Some(4));
        assert!(rows.rows()[0].can_pause());
        assert_eq!(rows.rows()[0].stage_deadline_seconds, None);
        rows.apply_event(
            JobEventInput {
                job_id: 2,
                status: "queued".to_owned(),
                stage: Some("queued".to_owned()),
                wait_reason: Some("枠待ちです".to_owned()),
                ..JobEventInput::default()
            },
            32_000,
        );
        assert_eq!(rows.rows()[1].wait_reason.as_deref(), Some("枠待ちです"));
    }
}
