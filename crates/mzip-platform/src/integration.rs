//! 跨平台系统集成接口与选项类型。

use std::path::PathBuf;

use mzip_core::ArchiveFormat;

use crate::error::PlatformError;
use crate::plan::ChangePlan;

/// 资源管理器 / 文件管理器右键菜单动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShellAction {
    /// 压缩为 ZIP。
    CompressToZip,
    /// 压缩为 7z。
    CompressToSevenZ,
    /// 添加到压缩包（弹出压缩选项窗口）。
    CompressWithDialog,
    /// 解压到当前目录。
    ExtractHere,
    /// 解压到同名目录。
    ExtractToFolder,
    /// 解压到指定目录（弹出目录选择）。
    ExtractToPath,
    /// 打开压缩包。
    OpenArchive,
    ExtractSmart,
    Checksum,
}

impl ShellAction {
    /// 顺序对应资源管理器扩展的稳定命令 ID。新动作追加在末尾。
    pub const ALL: [Self; 9] = [
        Self::OpenArchive,
        Self::ExtractHere,
        Self::ExtractToFolder,
        Self::ExtractToPath,
        Self::CompressWithDialog,
        Self::CompressToZip,
        Self::CompressToSevenZ,
        Self::ExtractSmart,
        Self::Checksum,
    ];

    /// 配置文件和经典菜单共享的稳定键名。
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::CompressToZip => "mzip.compress.zip",
            Self::CompressToSevenZ => "mzip.compress.7z",
            Self::CompressWithDialog => "mzip.compress.dialog",
            Self::ExtractHere => "mzip.extract.here",
            Self::ExtractToFolder => "mzip.extract.folder",
            Self::ExtractToPath => "mzip.extract.path",
            Self::Checksum => "mzip.checksum",
            Self::ExtractSmart => "mzip.extract.smart",
            Self::OpenArchive => "mzip.open",
        }
    }

    /// 菜单显示名（含加速键）。
    #[must_use]
    pub fn display_name(self) -> &'static str {
        match self {
            Self::CompressToZip => "压缩为 ZIP(&Z)",
            Self::CompressToSevenZ => "压缩为 7z(&S)",
            Self::CompressWithDialog => "添加到压缩包(&A)...",
            Self::ExtractHere => "解压到当前目录(&H)",
            Self::ExtractToFolder => "解压到同名文件夹(&E)",
            Self::ExtractToPath => "解压到指定目录(&P)...",
            Self::ExtractSmart => "智能解压(&I)",
            Self::Checksum => "文件校验(&C)...",
            Self::OpenArchive => "用 mzip 打开(&O)",
        }
    }
}

/// 右键菜单注册选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenuOptions {
    /// 要注册的动作；默认 [`ShellAction::ALL`] 全集。
    pub actions: Vec<ShellAction>,
    /// 同步隐藏的动作时同时移除其旧注册。
    pub sync_visibility: bool,
    /// 解压 / 打开动作挂载的压缩包扩展名（小写、不含点）。
    pub archive_extensions: Vec<String>,
    /// `true` 写入全局位置（需要管理员权限），`false` 仅当前用户。
    pub machine_wide: bool,
}

impl Default for ContextMenuOptions {
    fn default() -> Self {
        Self {
            actions: ShellAction::ALL.to_vec(),
            sync_visibility: false,
            archive_extensions: default_archive_extensions(),
            machine_wide: false,
        }
    }
}

/// mzip 第一阶段已知压缩包扩展名（小写、不含点）。
#[must_use]
pub fn default_archive_extensions() -> Vec<String> {
    [
        "zip", "7z", "tar", "gz", "bz2", "xz", "tgz", "tbz", "tbz2", "txz", "iso", "udf", "rar",
    ]
    .map(str::to_string)
    .to_vec()
}

/// 文件关联注册描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAssociation {
    /// 扩展名（小写、不含点）。
    pub extension: String,
    /// 对应压缩格式。
    pub format: ArchiveFormat,
    /// 是否申请接管默认应用。
    ///
    /// `false` 只注册“打开方式”；`true` 也只是提交关联申请，
    /// Windows 10/11 的默认应用最终仍需用户在系统设置中确认，
    /// mzip 不强制接管。
    pub become_default: bool,
}

impl FileAssociation {
    /// 按扩展名构造关联描述；扩展名会被规范化（去空白、去点、转小写）。
    ///
    /// # Errors
    /// 扩展名为空、含字母数字以外的字符，或不是 mzip 已知格式。
    pub fn from_extension(extension: &str, become_default: bool) -> Result<Self, PlatformError> {
        let extension = normalize_extension(extension)?;
        let format = ArchiveFormat::from_extension(&extension).ok_or_else(|| {
            PlatformError::invalid_input(format!(
                "不支持的扩展名：.{extension}（仅支持 zip/7z/tar/gz/bz2/xz）"
            ))
        })?;
        Ok(Self {
            extension,
            format,
            become_default,
        })
    }
}

/// 卸载注册项（Windows“应用与功能”）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallRegistration {
    /// 显示名称。
    pub display_name: String,
    /// 显示版本。
    pub display_version: String,
    /// 发布者。
    pub publisher: String,
    /// 安装目录。
    pub install_location: PathBuf,
    /// 完整卸载命令行。
    pub uninstall_command: String,
    /// `true` 注册到全局（需要管理员），`false` 注册到当前用户。
    pub machine_wide: bool,
}

/// 平台系统集成接口。
///
/// 所有注册 / 注销方法共用同一约定：
/// - `dry_run = true`：只返回将要执行的 [`ChangePlan`]，不改动系统；
/// - `dry_run = false`：执行并返回实际执行的计划。第一阶段 Windows
///   实现尚未接入真实注册表写入，返回 [`PlatformError::NotImplemented`]；
///   macOS / Linux 返回 [`PlatformError::UnsupportedPlatform`]。
///
/// 实现不得启动外部进程。UI 与 CLI 通过 [`crate::current()`] 获取实现。
pub trait SystemIntegration: Send + Sync {
    /// 平台标识（`std::env::consts::OS`）。
    fn platform_name(&self) -> &'static str;

    /// 注册右键菜单。
    ///
    /// # Errors
    /// 选项非法；平台不支持；或非 dry-run 时写入失败 / 尚未接入。
    fn register_context_menu(
        &self,
        options: &ContextMenuOptions,
        dry_run: bool,
    ) -> Result<ChangePlan, PlatformError>;

    /// 注销右键菜单。
    ///
    /// # Errors
    /// 平台不支持；或非 dry-run 时写入失败 / 尚未接入。
    fn unregister_context_menu(
        &self,
        machine_wide: bool,
        dry_run: bool,
    ) -> Result<ChangePlan, PlatformError>;

    /// 注册文件关联与“打开方式”。
    ///
    /// # Errors
    /// 关联描述非法；平台不支持；或非 dry-run 时写入失败 / 尚未接入。
    fn register_file_associations(
        &self,
        associations: &[FileAssociation],
        machine_wide: bool,
        dry_run: bool,
    ) -> Result<ChangePlan, PlatformError>;

    /// 注销文件关联。
    ///
    /// # Errors
    /// 扩展名非法；平台不支持；或非 dry-run 时写入失败 / 尚未接入。
    fn unregister_file_associations(
        &self,
        extensions: &[String],
        machine_wide: bool,
        dry_run: bool,
    ) -> Result<ChangePlan, PlatformError>;

    /// 注册卸载项。
    ///
    /// # Errors
    /// 注册描述非法；平台不支持；或非 dry-run 时写入失败 / 尚未接入。
    fn register_uninstall_entry(
        &self,
        registration: &UninstallRegistration,
        dry_run: bool,
    ) -> Result<ChangePlan, PlatformError>;

    /// 注销卸载项。
    ///
    /// # Errors
    /// 平台不支持；或非 dry-run 时写入失败 / 尚未接入。
    fn unregister_uninstall_entry(
        &self,
        machine_wide: bool,
        dry_run: bool,
    ) -> Result<ChangePlan, PlatformError>;

    /// 右键菜单是否已注册。
    ///
    /// # Errors
    /// 平台不支持或状态读取尚未接入。
    fn context_menu_registered(&self) -> Result<bool, PlatformError>;

    /// 指定扩展名是否已注册关联。
    ///
    /// # Errors
    /// 平台不支持或状态读取尚未接入。
    fn file_association_registered(&self, extension: &str) -> Result<bool, PlatformError>;
}

/// 规范化扩展名：去空白、去点前缀、转小写，并校验字符集。
pub(crate) fn normalize_extension(extension: &str) -> Result<String, PlatformError> {
    let normalized = extension
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if normalized.is_empty() || !normalized.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(PlatformError::invalid_input(format!(
            "无效的扩展名：“{extension}”（仅允许字母和数字）"
        )));
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_one_actions_are_unique() {
        let actions = ShellAction::ALL;
        let mut seen = std::collections::HashSet::new();
        for action in actions {
            assert!(seen.insert(action), "动作重复：{}", action.display_name());
            assert_ne!(action.display_name(), "");
        }
    }

    #[test]
    fn default_options_cover_all_actions_and_extensions() {
        let options = ContextMenuOptions::default();
        assert_eq!(options.actions, ShellAction::ALL.to_vec());
        assert_eq!(options.archive_extensions, default_archive_extensions());
        assert_eq!(options.archive_extensions.len(), 13);
        assert!(!options.machine_wide);
    }

    #[test]
    fn association_normalizes_and_validates() {
        let assoc = FileAssociation::from_extension(" .ZIP ", false).expect("规范化成功");
        assert_eq!(assoc.extension, "zip");
        assert_eq!(assoc.format, ArchiveFormat::Zip);

        assert!(FileAssociation::from_extension("unknown", false).is_err());
        assert!(FileAssociation::from_extension("z ip", false).is_err());
        assert!(FileAssociation::from_extension("", false).is_err());
    }

    #[test]
    fn normalize_handles_dot_prefix_and_case() {
        assert_eq!(normalize_extension(".7Z").expect("合法"), "7z");
        assert_eq!(normalize_extension(" tar ").expect("合法"), "tar");
        assert!(normalize_extension("a$b").is_err());
    }
}
