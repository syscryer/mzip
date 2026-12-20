//! mzip-platform：mzip 的系统平台集成层。
//!
//! 职责与边界（对应 docs/架构设计.md 的“UI 与平台适配”）：
//! - 定义跨平台的系统集成接口 [`SystemIntegration`]：资源管理器右键菜单、
//!   文件关联与“打开方式”、安装卸载注册；
//! - Windows 端生成静态 Shell Verb 的注册表变更计划（[`ChangePlan`]，
//!   纯数据），供 dry-run 展示、测试与后续安装器执行复用；
//! - 第一阶段不执行真实注册表读写：非 dry-run 的注册调用返回
//!   [`PlatformError::NotImplemented`]，实际写入由安装器阶段接入；
//! - macOS / Linux 返回 [`PlatformError::UnsupportedPlatform`]，
//!   后续按产品方案接入 Launch Services 与 `.desktop`。
//!
//! 本 crate 的注册表 / 关联集成不启动外部压缩程序，也不依赖具体压缩
//! 格式后端；[`windows::plan`] 的计划生成是纯函数，可在任意平台编译与
//! 测试。唯一例外是 [`sysopen`]：把已解到本地磁盘的文件交给系统 shell
//! 按文件关联打开（预览压缩包内条目用），这属于 shell 职责而非压缩引擎。

pub mod config;
pub mod defaults;
pub mod desktop;
pub mod disk;
#[cfg(windows)]
pub mod drag;
pub mod error;
pub mod fileicon;
pub mod integration;
pub mod logging;
pub mod plan;
pub mod sysopen;
pub mod time;
pub mod window;
pub mod windows;

#[cfg(not(windows))]
pub mod unix;

pub use config::AppConfig;
pub use defaults::{application_user_model_id, open_default_apps_settings};
pub use desktop::desktop_dir;
pub use error::PlatformError;
pub use fileicon::{IconBitmap, entry_name_icon, file_type_icon};
pub use integration::{
    ContextMenuOptions, FileAssociation, ShellAction, SystemIntegration, UninstallRegistration,
    default_archive_extensions,
};
pub use plan::{ChangePlan, PlannedChange, RegistryData, RegistryHive};
pub use sysopen::{open_path_with_system_app, reveal_in_explorer};

#[cfg(windows)]
pub use windows::WindowsIntegration;

#[cfg(not(windows))]
pub use unix::UnixIntegration;

/// 当前平台的系统集成实现。
///
/// Windows 目标返回 [`WindowsIntegration`]，其余目标返回
/// [`UnixIntegration`] 占位实现；UI 与 CLI 统一经由该入口调用，
/// 不直接依赖具体平台模块。
#[must_use]
pub fn current() -> &'static dyn SystemIntegration {
    #[cfg(windows)]
    {
        windows::instance()
    }
    #[cfg(not(windows))]
    {
        unix::instance()
    }
}
