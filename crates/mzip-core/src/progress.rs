//! 任务进度与取消模型。

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::MzipError;

/// 任务阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressPhase {
    /// 准备（扫描输入、预检限制）。
    Preparing,
    /// 列举条目。
    Listing,
    /// 创建压缩包。
    Creating,
    /// 解压。
    Extracting,
    /// 完整性测试。
    Testing,
    /// 收尾（替换输出、清理）。
    Finalizing,
}

/// 进度快照：纯数据，UI 可直接绑定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    /// 当前阶段。
    pub phase: ProgressPhase,
    /// 条目总数；未知时为 `None`。
    pub entries_total: Option<u64>,
    /// 已完成条目数。
    pub entries_done: u64,
    /// 总字节数；未知时为 `None`。
    pub bytes_total: Option<u64>,
    /// 已完成字节数。
    pub bytes_done: u64,
    /// 已写入输出（临时归档/分卷）的字节数；不支持统计的场景为 0。
    /// 「压缩后 / 压缩率」类展示用它，而不是对最终路径 stat（写完才原子替换）。
    pub bytes_written: u64,
    /// 当前正在处理的条目名。
    pub current: Option<String>,
}

impl Progress {
    /// 指定阶段的初始进度。
    #[must_use]
    pub fn new(phase: ProgressPhase) -> Self {
        Self {
            phase,
            entries_total: None,
            entries_done: 0,
            bytes_total: None,
            bytes_done: 0,
            bytes_written: 0,
            current: None,
        }
    }

    /// 派生一份替换了当前条目名的快照。
    #[must_use]
    pub fn with_current(&self, current: impl Into<String>) -> Self {
        Progress {
            current: Some(current.into()),
            ..self.clone()
        }
    }
}

/// 进度回调。后端在每个条目与每个数据块后调用；
/// 实现必须快速返回，不得在其中执行阻塞操作。
pub type ProgressSink = Arc<dyn Fn(&Progress) + Send + Sync>;

/// 取消令牌；克隆共享同一取消状态。
#[derive(Debug, Default, Clone)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// 新建未取消的令牌。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 请求取消，返回之前的取消状态。
    #[allow(clippy::must_use_candidate)] // 与 AtomicBool::swap 一致，调用方通常忽略返回值
    pub fn cancel(&self) -> bool {
        self.0.swap(true, Ordering::Relaxed)
    }

    /// 是否已请求取消。
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// 暂停令牌：任务调度层置位，后端在 [`TaskContext::check_cancel`] 的
/// 检查点等待解除（条目 / 数据块边界粒度）；克隆共享同一状态。
#[derive(Debug, Default, Clone)]
pub struct PauseToken(Arc<AtomicBool>);

impl PauseToken {
    /// 新建未暂停的令牌。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 请求暂停（已在暂停中是空操作）。
    pub fn pause(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// 解除暂停。
    pub fn resume(&self) {
        self.0.store(false, Ordering::Relaxed);
    }

    /// 是否处于暂停状态。
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// 后端执行上下文：进度回调 + 取消令牌。
///
/// 由任务调度层在后台线程构造并传入；后端实现只读取，不拥有调度状态。
#[derive(Clone)]
pub struct TaskContext {
    progress: ProgressSink,
    cancel: CancelToken,
    paused: PauseToken,
}

impl Default for TaskContext {
    fn default() -> Self {
        Self {
            progress: Arc::new(|_| {}),
            cancel: CancelToken::new(),
            paused: PauseToken::new(),
        }
    }
}

impl TaskContext {
    /// 静默上下文：无进度上报、不可取消（测试与简单调用可用）。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 显式组装上下文。
    #[must_use]
    pub fn with(progress: ProgressSink, cancel: CancelToken) -> Self {
        Self {
            progress,
            cancel,
            paused: PauseToken::new(),
        }
    }

    /// 附加暂停令牌（builder；调度层在后台任务构造时传入）。
    #[must_use]
    pub fn with_pause_token(mut self, paused: PauseToken) -> Self {
        self.paused = paused;
        self
    }

    /// 取消令牌引用。
    #[must_use]
    pub fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }

    /// 暂停令牌引用。
    #[must_use]
    pub fn pause_token(&self) -> &PauseToken {
        &self.paused
    }

    /// 上报一次进度。
    pub fn emit(&self, progress: &Progress) {
        (self.progress)(progress);
    }

    /// 未取消返回 `Ok`，已取消返回 [`MzipError::Cancelled`]；
    /// 暂停中在此等待解除（50ms 步进，期间保持取消响应）。
    ///
    /// 后端在条目 / 数据块边界调用，暂停粒度与取消一致；固实块等
    /// 一次性写入的例外见各后端文档。
    ///
    /// # Errors
    /// 已请求取消时返回 [`MzipError::Cancelled`]。
    pub fn check_cancel(&self) -> Result<(), MzipError> {
        while self.paused.is_paused() && !self.cancel.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if self.cancel.is_cancelled() {
            Err(MzipError::Cancelled)
        } else {
            Ok(())
        }
    }
}

impl fmt::Debug for TaskContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskContext")
            .field("cancelled", &self.cancel.is_cancelled())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_token_shares_state_across_clones() {
        let token = CancelToken::new();
        let cloned = token.clone();
        assert!(!token.is_cancelled());
        cloned.cancel();
        assert!(token.is_cancelled());
        assert!(cloned.cancel());
    }

    #[test]
    fn context_check_cancel_maps_to_error() {
        let token = CancelToken::new();
        let ctx = TaskContext::with(Arc::new(|_| {}), token.clone());
        assert!(ctx.check_cancel().is_ok());
        token.cancel();
        assert!(matches!(ctx.check_cancel(), Err(MzipError::Cancelled)));
    }

    #[test]
    fn context_emits_progress_to_sink() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink_seen = seen.clone();
        let sink: ProgressSink =
            Arc::new(move |p: &Progress| sink_seen.lock().unwrap().push(p.clone()));
        let ctx = TaskContext::with(sink, CancelToken::new());
        ctx.emit(&Progress::new(ProgressPhase::Listing).with_current("a.txt"));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].current.as_deref(), Some("a.txt"));
        assert_eq!(seen[0].phase, ProgressPhase::Listing);
    }

    #[test]
    fn pause_token_blocks_check_until_resumed() {
        use std::time::{Duration, Instant};

        let token = PauseToken::new();
        assert!(!token.is_paused());
        let ctx =
            TaskContext::with(Arc::new(|_| {}), CancelToken::new()).with_pause_token(token.clone());
        token.pause();
        assert!(token.is_paused());

        // 120ms 后后台解除暂停：check_cancel 应阻塞等待而非立即返回
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            token.resume();
        });
        let start = Instant::now();
        ctx.check_cancel().unwrap();
        assert!(
            start.elapsed() >= Duration::from_millis(80),
            "暂停期间 check_cancel 应等待"
        );
        releaser.join().unwrap();
        // 解除后不再阻塞
        assert!(ctx.check_cancel().is_ok());
    }

    #[test]
    fn cancel_interrupts_pause_wait_immediately() {
        use std::time::Duration;

        let token = PauseToken::new();
        let ctx = TaskContext::with(Arc::new(|_| {}), CancelToken::new()).with_pause_token(token);
        ctx.pause_token().pause();

        // 暂停等待期间取消必须立即生效（不能等 resume 才发现取消）
        let cancel = ctx.cancel_token().clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            cancel.cancel();
        });
        let started = std::time::Instant::now();
        let err = ctx.check_cancel().unwrap_err();
        assert!(matches!(err, super::MzipError::Cancelled));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "取消应打断暂停等待"
        );
    }
}
