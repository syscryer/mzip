//! 用户可理解的错误模型；底层错误保留在 `source` 链中。

use std::error::Error;
use std::fmt;
use std::io;
use std::path::PathBuf;

type BoxError = Box<dyn Error + Send + Sync>;

/// mzip 统一错误分类。
///
/// `Display` 输出面向用户的中文文案；诊断信息通过 [`Error::source`] 保留。
#[derive(Debug)]
pub enum MzipError {
    /// 输入路径不存在或无法访问。
    NotFound {
        /// 路径。
        path: PathBuf,
        /// 底层错误。
        source: Option<BoxError>,
    },
    /// 调用方传入的参数无效（如无法确定名称的输入路径）。
    InvalidInput {
        /// 路径。
        path: PathBuf,
        /// 说明。
        message: String,
    },
    /// 不是有效压缩包或数据损坏。
    InvalidArchive {
        /// 路径。
        path: PathBuf,
        /// 面向用户的说明。
        message: String,
        /// 底层错误。
        source: Option<BoxError>,
    },
    /// 无法识别或不支持的格式。
    UnsupportedFormat(String),
    /// 格式后端尚未实现的能力（如第一阶段 ZIP 密码）。
    UnsupportedFeature(String),
    /// 压缩包已加密，需要密码。
    PasswordRequired {
        /// 路径。
        path: PathBuf,
    },
    /// 提供的密码不正确。
    WrongPassword,
    /// 条目路径不安全（绝对路径、`..` 跳转、保留设备名等）。
    UnsafePath {
        /// 原始条目名。
        entry: String,
        /// 拒绝原因。
        reason: String,
    },
    /// 超出安全限制（条目数、展开总大小、路径长度）。
    LimitExceeded {
        /// 说明。
        message: String,
    },
    /// 任务被用户取消。
    Cancelled,
    /// 目标已存在且覆盖策略为 `Ask`，需要上层先决策。
    OverwriteUnresolved {
        /// 冲突路径。
        path: PathBuf,
    },
    /// 其他 IO 错误（带上下文）。
    Io {
        /// 上下文说明。
        context: String,
        /// 底层错误。
        source: Option<BoxError>,
    },
}

impl MzipError {
    /// 包装 IO 错误并附加上下文。
    pub fn io(context: impl Into<String>, source: io::Error) -> Self {
        let context = context.into();
        let context = if source.kind() == io::ErrorKind::StorageFull {
            format!("{context}，磁盘空间不足")
        } else {
            context
        };
        MzipError::Io {
            context,
            source: Some(Box::new(source)),
        }
    }

    /// 底层写入错误是否由磁盘空间不足导致。
    #[must_use]
    pub fn is_storage_full(&self) -> bool {
        self.source()
            .and_then(|source| source.downcast_ref::<io::Error>())
            .is_some_and(|error| error.kind() == io::ErrorKind::StorageFull)
    }

    /// 构造“路径不存在”错误。
    #[must_use]
    pub fn not_found(path: impl Into<PathBuf>) -> Self {
        MzipError::NotFound {
            path: path.into(),
            source: None,
        }
    }
}

impl fmt::Display for MzipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MzipError::NotFound { path, .. } => {
                write!(f, "路径不存在或无法访问：{}", path.display())
            }
            MzipError::InvalidInput { path, message } => {
                write!(f, "无效的输入 {}：{}", path.display(), message)
            }
            MzipError::InvalidArchive { path, message, .. } => {
                write!(f, "压缩包无效或已损坏：{}（{}）", path.display(), message)
            }
            MzipError::UnsupportedFormat(name) => write!(f, "不支持的格式：{name}"),
            MzipError::UnsupportedFeature(name) => write!(f, "该能力暂未实现：{name}"),
            MzipError::PasswordRequired { path } => {
                write!(f, "压缩包已加密，需要密码：{}", path.display())
            }
            MzipError::WrongPassword => write!(f, "密码错误"),
            MzipError::UnsafePath { entry, reason } => {
                write!(f, "条目路径不安全，已拒绝：{entry}（{reason}）")
            }
            MzipError::LimitExceeded { message } => write!(f, "超出安全限制：{message}"),
            MzipError::Cancelled => write!(f, "任务已取消"),
            MzipError::OverwriteUnresolved { path } => write!(
                f,
                "目标已存在且覆盖策略为“询问”，需要先由用户决策：{}",
                path.display()
            ),
            MzipError::Io { context, .. } => f.write_str(context),
        }
    }
}

impl Error for MzipError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            MzipError::NotFound { source, .. }
            | MzipError::InvalidArchive { source, .. }
            | MzipError::Io { source, .. } => {
                source.as_ref().map(|b| &**b as &(dyn Error + 'static))
            }
            _ => None,
        }
    }
}

impl From<io::Error> for MzipError {
    fn from(source: io::Error) -> Self {
        Self::io("IO 错误", source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_is_user_facing() {
        let e = MzipError::not_found(PathBuf::from("/tmp/a.zip"));
        assert_eq!(e.to_string(), "路径不存在或无法访问：/tmp/a.zip");
        assert!(MzipError::Cancelled.to_string().contains("取消"));
    }

    #[test]
    fn io_source_is_preserved() {
        let io_err = io::Error::new(io::ErrorKind::PermissionDenied, "denied");
        let e = MzipError::io("写入数据失败", io_err);
        assert_eq!(e.to_string(), "写入数据失败");
        let src = e.source().expect("source preserved");
        assert_eq!(src.to_string(), "denied");
    }

    #[test]
    fn from_io_error_maps_to_io_variant() {
        let e: MzipError = io::Error::other("x").into();
        assert!(matches!(e, MzipError::Io { .. }));
    }
}
