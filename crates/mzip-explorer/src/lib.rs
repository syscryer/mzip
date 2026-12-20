//! mzip 的 Windows 11 资源管理器右键菜单扩展（任务清单 P3-5）。
//!
//! 形态对齐 `NanaZip` / 360压缩：Windows 11 新版右键菜单出现顶层
//! 「mzip ▸」级联项，子命令按选中内容动态显示并命名（如
//! 添加到 "sample.zip"），点击后转交同目录 `mzip-ui.exe` 执行；
//! 本模块自身不做任何压缩工作，也不启动外部压缩程序。
//!
//! 注册方式为稀疏 MSIX 包（`Add-AppxPackage -ExternalLocation`），
//! 清单与打包脚本在 `installer/explorer/`。
//!
//! [`menu`] 是与 COM 无关的纯逻辑（跨平台可单测）；
//! [`command`] 是 Windows 专属的 `IExplorerCommand` 实现。

pub mod menu;

#[cfg(windows)]
pub mod command;
