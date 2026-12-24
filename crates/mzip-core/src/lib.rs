//! mzip-core：与压缩格式无关的稳定模型层。
//!
//! 本 crate 使用跨平台文件工具，不依赖 UI、Windows API 或具体压缩库。
//! 职责划分：
//! - 格式后端（如 `mzip-format-zip`）实现 [`ArchiveBackend`]；
//! - UI / CLI 只消费这里暴露的条目、选项、进度、取消和错误类型；
//! - 后端接口保持同步，由任务调度层（后续阶段）放入后台线程执行。
//!
//! 解压安全由 [`path`] 模块统一保证：条目名规范化、拒绝越界路径，
//! 各格式后端必须复用，不得自行解析。

pub mod backend;
pub mod checksum;
pub mod entry;
pub mod error;
pub mod event;
pub mod format;
pub mod options;
pub mod path;
pub mod progress;
pub mod storage;
pub mod transfer;
pub mod volume;

pub use backend::{ArchiveBackend, ExtractSummary, SkippedEntry};
pub use entry::{ArchiveEntry, EntryKind};
pub use error::MzipError;
pub use event::{TaskEvent, TaskId};
pub use format::{ArchiveFormat, FormatCapabilities};
pub use options::{CompressionLevel, CreateOptions, ExtractOptions, OverwritePolicy, SafetyLimits};
pub use progress::{CancelToken, Progress, ProgressPhase, ProgressSink, TaskContext};
