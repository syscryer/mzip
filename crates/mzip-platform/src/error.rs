//! 平台系统集成错误；`Display` 输出面向用户的中文说明。

use std::env::consts::OS;
use std::error::Error;
use std::fmt;
use std::io;

/// 系统集成操作错误。
#[derive(Debug)]
pub enum PlatformError {
    /// 当前平台不支持该能力（macOS / Linux 集成尚未接入）。
    UnsupportedPlatform {
        /// 能力名称。
        feature: String,
        /// 平台标识。
        platform: String,
    },
    /// 接口已定义但第一阶段未实现（如注册表实际写入）。
    NotImplemented {
        /// 能力名称。
        feature: String,
        /// 原因与后续计划。
        reason: String,
    },
    /// 调用方传入的参数无效。
    InvalidInput {
        /// 面向用户的说明。
        message: String,
    },
    /// 底层系统调用失败。
    Io {
        /// 上下文说明。
        context: String,
        /// 底层错误。
        source: io::Error,
    },
}

impl PlatformError {
    /// 当前平台不支持 `feature`。
    #[must_use]
    pub fn unsupported_platform(feature: impl Into<String>) -> Self {
        Self::UnsupportedPlatform {
            feature: feature.into(),
            platform: OS.to_string(),
        }
    }

    /// 构造“第一阶段未实现”错误。
    #[must_use]
    pub fn not_implemented(feature: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::NotImplemented {
            feature: feature.into(),
            reason: reason.into(),
        }
    }

    /// 构造参数无效错误。
    #[must_use]
    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::InvalidInput {
            message: message.into(),
        }
    }
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform { feature, platform } => {
                write!(f, "当前平台（{platform}）暂不支持：{feature}")
            }
            Self::NotImplemented { feature, reason } => {
                write!(f, "该能力暂未实现：{feature}（{reason}）")
            }
            Self::InvalidInput { message } => f.write_str(message),
            Self::Io { context, .. } => f.write_str(context),
        }
    }
}

impl Error for PlatformError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<io::Error> for PlatformError {
    fn from(source: io::Error) -> Self {
        Self::Io {
            context: "系统调用失败".to_string(),
            source,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_is_user_facing() {
        let e = PlatformError::not_implemented("注册表写入", "由安装器落地");
        assert_eq!(e.to_string(), "该能力暂未实现：注册表写入（由安装器落地）");

        let e = PlatformError::unsupported_platform("右键菜单注册");
        assert!(e.to_string().contains("暂不支持"));
        assert!(e.to_string().contains("右键菜单注册"));

        let e = PlatformError::invalid_input("无效的扩展名");
        assert_eq!(e.to_string(), "无效的扩展名");
    }

    #[test]
    fn io_source_is_preserved() {
        let io_err = io::Error::new(io::ErrorKind::PermissionDenied, "denied");
        let e = PlatformError::Io {
            context: "无法定位可执行文件".to_string(),
            source: io_err,
        };
        assert_eq!(e.to_string(), "无法定位可执行文件");
        assert_eq!(e.source().expect("source preserved").to_string(), "denied");
    }
}
