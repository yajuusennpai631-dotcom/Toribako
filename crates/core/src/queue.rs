//! ダウンロードキューの状態管理。
//!
//! 実際にプロセスを起動するのは呼び出し側で、ここは「どのジョブを
//! 次に始めてよいか」「キャンセルしたらどうなるか」だけを決める。
//! TauriアプリでもCLIでも同じ規則を使えるよう、OSやスレッドには依存しない。

use crate::settings::MAX_CONCURRENT_DOWNLOADS;
use crate::{DownloadEvent, DownloadRequest, DownloadState};
use std::path::PathBuf;

/// キュー内の1件。
#[derive(Debug, Clone, PartialEq)]
pub struct QueueJob {
    pub id: u64,
    pub request: DownloadRequest,
    pub state: DownloadState,
    /// ダウンロード前に取得したタイトル（履歴用）。
    pub title: Option<String>,
    /// ダウンロード前に取得した動画ID（履歴用）。
    pub media_id: Option<String>,
}

/// キャンセル要求の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    /// そのIDのジョブがない。
    NotFound,
    /// 待ち行列にいたので、その場で取り消した。プロセスは動いていない。
    CancelledWhileQueued,
    /// 実行中だった。呼び出し側がプロセスを止める必要がある。
    CancelRunning,
    /// 既に完了・失敗・取消済みだった。
    AlreadyFinished,
}

/// キューの件数まとめ。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueueSummary {
    pub queued: usize,
    pub running: usize,
    pub completed: usize,
    pub failed: usize,
    pub cancelled: usize,
}

impl QueueSummary {
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.queued == 0 && self.running == 0
    }
}

/// 同時実行数を守るダウンロードキュー。
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadQueue {
    max_concurrent: usize,
    next_id: u64,
    jobs: Vec<QueueJob>,
}

impl DownloadQueue {
    #[must_use]
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            max_concurrent: max_concurrent.clamp(1, MAX_CONCURRENT_DOWNLOADS),
            next_id: 1,
            jobs: Vec::new(),
        }
    }

    #[must_use]
    pub fn max_concurrent(&self) -> usize {
        self.max_concurrent
    }

    pub fn set_max_concurrent(&mut self, max_concurrent: usize) {
        self.max_concurrent = max_concurrent.clamp(1, MAX_CONCURRENT_DOWNLOADS);
    }

    /// 要求を待ち行列へ入れて、ジョブIDを返す。
    pub fn enqueue(&mut self, request: DownloadRequest) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.jobs.push(QueueJob {
            id,
            request,
            state: DownloadState::Queued,
            title: None,
            media_id: None,
        });
        id
    }

    #[must_use]
    pub fn jobs(&self) -> &[QueueJob] {
        &self.jobs
    }

    #[must_use]
    pub fn job(&self, id: u64) -> Option<&QueueJob> {
        self.jobs.iter().find(|job| job.id == id)
    }

    fn job_mut(&mut self, id: u64) -> Option<&mut QueueJob> {
        self.jobs.iter_mut().find(|job| job.id == id)
    }

    #[must_use]
    pub fn running_count(&self) -> usize {
        self.jobs
            .iter()
            .filter(|job| job.state.is_running())
            .count()
    }

    /// 同時実行数の範囲で、次に始めてよいジョブを開始状態にしてIDを返す。
    ///
    /// 開始状態は情報取得中（`FetchingInfo`）になる。呼び出し側は
    /// 返ったIDのジョブについて、情報取得とダウンロードを始めること。
    pub fn start_next(&mut self) -> Vec<u64> {
        let mut started = Vec::new();
        let slots = self.max_concurrent.saturating_sub(self.running_count());
        for job in &mut self.jobs {
            if started.len() >= slots {
                break;
            }
            if job.state == DownloadState::Queued {
                job.state = DownloadState::FetchingInfo;
                started.push(job.id);
            }
        }
        started
    }

    /// ダウンロード前に取得したタイトルと動画IDを記録する。
    pub fn set_media_identity(&mut self, id: u64, title: Option<String>, media_id: Option<String>) {
        if let Some(job) = self.job_mut(id) {
            job.title = title;
            job.media_id = media_id;
        }
    }

    /// yt-dlpの出来事をジョブへ反映する。
    pub fn apply_event(&mut self, id: u64, event: &DownloadEvent) {
        if let Some(job) = self.job_mut(id) {
            job.state.apply(event);
        }
    }

    /// プロセス終了をジョブへ反映する。取消済みのジョブは上書きしない。
    pub fn finish(&mut self, id: u64, success: bool, output: Option<PathBuf>) {
        if let Some(job) = self.job_mut(id) {
            job.state.finish(success, output);
        }
    }

    /// 失敗として記録する。取消済みのジョブは上書きしない。
    pub fn fail(&mut self, id: u64, message: impl Into<String>) {
        if let Some(job) = self.job_mut(id) {
            if !job.state.is_finished() {
                job.state = DownloadState::Failed {
                    message: message.into(),
                };
            }
        }
    }

    /// キャンセルを要求する。
    ///
    /// 実行中だった場合は状態を取消済みにし、`CancelRunning` を返す。
    /// 呼び出し側はそのジョブのプロセスを止めて終了を待つこと。
    pub fn cancel(&mut self, id: u64) -> CancelOutcome {
        let Some(job) = self.job_mut(id) else {
            return CancelOutcome::NotFound;
        };
        if job.state.is_finished() {
            return CancelOutcome::AlreadyFinished;
        }
        let was_queued = job.state == DownloadState::Queued;
        job.state.cancel();
        if was_queued {
            CancelOutcome::CancelledWhileQueued
        } else {
            CancelOutcome::CancelRunning
        }
    }

    /// 終了済みジョブをキューから取り除く。
    /// 履歴は別に残るため、終わったジョブを溜め続ける必要はない。
    /// 取り除いたらtrue。
    pub fn remove_finished(&mut self, id: u64) -> bool {
        let before = self.jobs.len();
        self.jobs
            .retain(|job| !(job.id == id && job.state.is_finished()));
        self.jobs.len() != before
    }

    /// 終了済みジョブをすべて取り除き、件数を返す。
    pub fn prune_finished(&mut self) -> usize {
        let before = self.jobs.len();
        self.jobs.retain(|job| !job.state.is_finished());
        before - self.jobs.len()
    }

    #[must_use]
    pub fn summary(&self) -> QueueSummary {
        let mut summary = QueueSummary::default();
        for job in &self.jobs {
            match &job.state {
                DownloadState::Queued => summary.queued += 1,
                DownloadState::FetchingInfo
                | DownloadState::Downloading { .. }
                | DownloadState::Processing => summary.running += 1,
                DownloadState::Completed { .. } => summary.completed += 1,
                DownloadState::Failed { .. } => summary.failed += 1,
                DownloadState::Cancelled => summary.cancelled += 1,
            }
        }
        summary
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(name: &str) -> DownloadRequest {
        DownloadRequest::new(
            format!("https://example.com/watch?v={name}"),
            "/tmp/downloads",
        )
    }

    #[test]
    fn respects_max_concurrent() {
        let mut queue = DownloadQueue::new(2);
        let ids: Vec<u64> = (0..4)
            .map(|index| queue.enqueue(request(&index.to_string())))
            .collect();
        assert_eq!(queue.start_next(), vec![ids[0], ids[1]]);
        // 実行中が上限に達している間は、次は始まらない。
        assert_eq!(queue.start_next().len(), 0);
        queue.finish(ids[0], true, None);
        assert_eq!(queue.start_next(), vec![ids[2]]);
        let summary = queue.summary();
        assert_eq!(summary.completed, 1);
        assert_eq!(summary.running, 2);
        assert_eq!(summary.queued, 1);
    }

    #[test]
    fn max_concurrent_is_clamped() {
        assert_eq!(DownloadQueue::new(0).max_concurrent(), 1);
        assert_eq!(
            DownloadQueue::new(99).max_concurrent(),
            MAX_CONCURRENT_DOWNLOADS
        );
    }

    #[test]
    fn cancel_queued_job_never_starts() {
        let mut queue = DownloadQueue::new(1);
        let first = queue.enqueue(request("a"));
        let second = queue.enqueue(request("b"));
        assert_eq!(queue.cancel(second), CancelOutcome::CancelledWhileQueued);
        assert_eq!(queue.start_next(), vec![first]);
        queue.finish(first, true, None);
        assert_eq!(queue.start_next().len(), 0);
        assert_eq!(queue.summary().cancelled, 1);
    }

    #[test]
    fn cancel_running_job_is_not_overwritten_by_finish() {
        let mut queue = DownloadQueue::new(1);
        let id = queue.enqueue(request("a"));
        assert_eq!(queue.start_next(), vec![id]);
        queue.apply_event(
            id,
            &DownloadEvent::Progress {
                percent: 50.0,
                total: None,
                speed: None,
                eta: None,
            },
        );
        assert_eq!(queue.cancel(id), CancelOutcome::CancelRunning);
        // プロセスが後から成功終了しても、取消済みは変わらない。
        queue.finish(id, true, Some(PathBuf::from("/tmp/a.mp4")));
        assert_eq!(
            queue.job(id).map(|job| &job.state),
            Some(&DownloadState::Cancelled)
        );
        assert_eq!(queue.cancel(id), CancelOutcome::AlreadyFinished);
        assert_eq!(queue.cancel(999), CancelOutcome::NotFound);
    }

    #[test]
    fn progress_after_cancel_does_not_resurrect() {
        let mut queue = DownloadQueue::new(1);
        let id = queue.enqueue(request("a"));
        queue.start_next();
        queue.cancel(id);
        queue.apply_event(
            id,
            &DownloadEvent::Progress {
                percent: 80.0,
                total: None,
                speed: None,
                eta: None,
            },
        );
        assert_eq!(
            queue.job(id).map(|job| &job.state),
            Some(&DownloadState::Cancelled)
        );
    }

    #[test]
    fn finished_jobs_are_pruned() {
        let mut queue = DownloadQueue::new(1);
        let first = queue.enqueue(request("a"));
        let second = queue.enqueue(request("b"));
        assert_eq!(queue.start_next(), vec![first]);
        // 実行中・待機中は取り除かない。
        assert!(!queue.remove_finished(first));
        assert!(!queue.remove_finished(second));
        queue.finish(first, true, None);
        assert!(queue.remove_finished(first));
        assert_eq!(queue.jobs().len(), 1);
        // 次のジョブは通常どおり始まる。
        assert_eq!(queue.start_next(), vec![second]);
        queue.fail(second, "失敗");
        assert_eq!(queue.prune_finished(), 1);
        assert_eq!(queue.jobs(), []);
        assert!(queue.summary().is_idle());
    }

    #[test]
    fn records_media_identity_and_failure() {
        let mut queue = DownloadQueue::new(1);
        let id = queue.enqueue(request("a"));
        queue.set_media_identity(id, Some("テスト動画".to_owned()), Some("abc".to_owned()));
        queue.start_next();
        queue.fail(id, "接続できませんでした");
        let job = queue.job(id).expect("job exists");
        assert_eq!(job.title.as_deref(), Some("テスト動画"));
        assert_eq!(job.media_id.as_deref(), Some("abc"));
        assert_eq!(queue.summary().failed, 1);
        assert!(queue.summary().is_idle());
    }
}
