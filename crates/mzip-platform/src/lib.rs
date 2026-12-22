//! mzip-platform：mzip 的系统平台集成层。
//!
//! Windows 使用 Shell 注册表，Linux 使用桌面文件，macOS 使用应用包和 Finder 服务。
//! CLI 与桌面程序共享系统集成接口，归档读写始终由内置后端完成。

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
#[cfg(target_os = "linux")]
pub mod xdnd;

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
/// [`UnixIntegration`] 实现；UI 与 CLI 统一经由该入口调用，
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
