//! 任务生命周期事件（由后续的任务调度层产生并转发给 UI）。

use crate::error::MzipError;
use crate::format::ArchiveFormat;
use crate::progress::Progress;

/// 任务 ID，由任务调度层分配。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TaskId(pub u64);

/// 任务事件。调度层负责从后台线程转发到 UI 线程。
#[derive(Debug)]
pub enum TaskEvent {
    /// 任务开始。
    Started {
        /// 任务 ID。
        id: TaskId,
        /// 目标格式。
        format: ArchiveFormat,
    },
    /// 进度更新。
    Progress {
        /// 任务 ID。
        id: TaskId,
        /// 进度快照。
        progress: Progress,
    },
    /// 条目被跳过（不安全路径、冲突按策略跳过等）；不打断任务。
    EntrySkipped {
        /// 任务 ID。
        id: TaskId,
        /// 原始条目名。
        name: String,
        /// 跳过原因（用户可读）。
        reason: String,
    },
    /// 任务成功完成。
    Completed {
        /// 任务 ID。
        id: TaskId,
    },
    /// 任务被取消。
    Cancelled {
        /// 任务 ID。
        id: TaskId,
    },
    /// 任务失败。
    Failed {
        /// 任务 ID。
        id: TaskId,
        /// 错误。
        error: MzipError,
    },
}
