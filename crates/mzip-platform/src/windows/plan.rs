//! Windows 静态 Shell Verb 与文件关联的注册表计划（纯数据，不访问注册表）。
//!
//! 键位布局（`Software\Classes` 位于 `HKCU`（每用户）或 `HKLM`（全局，
//! 需要管理员））：
//!
//! - 压缩类动作挂载到 `*`、`Directory`、`Directory\Background`
//!   （背景使用 `%V` 占位符，其余使用 `%1`）；
//! - 解压 / 打开动作挂载到每个压缩包扩展名的
//!   `SystemFileAssociations\.<ext>`；
//! - 文件关联使用 `ProgID` `mzip.<ext>` 与 `.<ext>\OpenWithProgids`，
//!   接管默认应用只写入 `.<ext>` 默认值，不触碰 `UserChoice`；
//! - 卸载项写入 `Software\Microsoft\Windows\CurrentVersion\Uninstall\mzip`。
//!
//! 本模块是注册表键位布局的**唯一事实来源**：安装器脚本与后续的真实
//! 注册表写入实现必须与这里保持一致。

use std::path::Path;

use mzip_core::ArchiveFormat;

use crate::error::PlatformError;
use crate::integration::{
    ContextMenuOptions, FileAssociation, ShellAction, UninstallRegistration,
    default_archive_extensions, normalize_extension,
};
use crate::plan::{ChangePlan, RegistryData, RegistryHive};

/// 卸载注册键（相对根键）。
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\mzip";
/// mzip 的 `ProgID` 前缀。
const PROGID_PREFIX: &str = "mzip";

/// 注册表计划的根键与 `Software\Classes` 路径。
fn classes_root(machine_wide: bool) -> (RegistryHive, &'static str) {
    if machine_wide {
        (RegistryHive::LocalMachine, r"Software\Classes")
    } else {
        (RegistryHive::CurrentUser, r"Software\Classes")
    }
}

/// 面向用户的注册范围描述。
fn scope_text(machine_wide: bool) -> &'static str {
    if machine_wide {
        "全局（需要管理员）"
    } else {
        "当前用户"
    }
}

/// 动作是否面向压缩包文件（解压 / 打开类）。
fn is_archive_action(action: ShellAction) -> bool {
    matches!(
        action,
        ShellAction::ExtractSmart
            | ShellAction::ExtractHere
            | ShellAction::ExtractToFolder
            | ShellAction::ExtractToPath
            | ShellAction::OpenArchive
    )
}

/// 动作挂载位置与路径占位符（`%1` 选中项 / `%V` 目录背景）。
fn verb_locations(
    action: ShellAction,
    archive_extensions: &[String],
) -> Vec<(String, &'static str)> {
    if action == ShellAction::Checksum {
        vec![("*".to_string(), "%1")]
    } else if is_archive_action(action) {
        archive_extensions
            .iter()
            .map(|ext| (format!(r"SystemFileAssociations\.{ext}"), "%1"))
            .collect()
    } else {
        vec![
            ("*".to_string(), "%1"),
            ("Directory".to_string(), "%1"),
            (r"Directory\Background".to_string(), "%V"),
        ]
    }
}

/// 统一入口 `mzip-ui.exe` 的完整命令行（与 mzip-ui 启动参数协议一致）。
/// 全部动作转交 GUI：进度在界面内显示，且任何情况下不会出现 cmd 窗口
/// （`mzip.exe` 是控制台程序，从资源管理器拉起会弹出控制台）。
fn command_line(action: ShellAction, ui_exe: &Path, placeholder: &str) -> String {
    let exe = format!("\"{}\"", ui_exe.display());
    match action {
        ShellAction::CompressToZip => {
            format!("{exe} --compress-direct \"{placeholder}.zip\" \"{placeholder}\"")
        }
        ShellAction::CompressToSevenZ => {
            format!("{exe} --compress-direct \"{placeholder}.7z\" \"{placeholder}\"")
        }
        ShellAction::CompressWithDialog => format!("{exe} --compress-dialog \"{placeholder}\""),
        ShellAction::ExtractHere => format!("{exe} --extract-here \"{placeholder}\""),
        ShellAction::ExtractToFolder => format!("{exe} --extract-direct \"{placeholder}\""),
        ShellAction::ExtractToPath => format!("{exe} --extract-pick-dest \"{placeholder}\""),
        ShellAction::Checksum => format!("{exe} --checksum \"{placeholder}\""),
        ShellAction::ExtractSmart => format!("{exe} --extract-smart \"{placeholder}\""),
        ShellAction::OpenArchive => format!("{exe} --open \"{placeholder}\""),
    }
}

/// 生成右键菜单注册计划。
///
/// # Errors
/// `options.archive_extensions` 含非法扩展名，或包含解压 / 打开动作
/// 但未提供任何压缩包扩展名。
pub fn context_menu_plan(
    options: &ContextMenuOptions,
    exe: &Path,
) -> Result<ChangePlan, PlatformError> {
    let mut extensions = Vec::with_capacity(options.archive_extensions.len());
    for ext in &options.archive_extensions {
        extensions.push(normalize_extension(ext)?);
    }
    if options.actions.iter().copied().any(is_archive_action) && extensions.is_empty() {
        return Err(PlatformError::invalid_input(
            "archive_extensions 不能为空：解压 / 打开动作需要至少一个压缩包扩展名",
        ));
    }

    let (hive, classes) = classes_root(options.machine_wide);
    let icon = format!("\"{}\",0", exe.display());
    let mut plan = ChangePlan::new(format!(
        "注册 mzip 右键菜单（{}）",
        scope_text(options.machine_wide)
    ));
    if options.sync_visibility {
        for action in ShellAction::ALL {
            if !options.actions.contains(&action) {
                for (location, _) in verb_locations(action, &extensions) {
                    plan.remove_key(
                        hive,
                        &format!("{classes}\\{location}\\shell\\{}", action.key()),
                    );
                }
            }
        }
    }
    for &action in &options.actions {
        for (location, placeholder) in verb_locations(action, &extensions) {
            let root = format!("{classes}\\{location}\\shell\\{}", action.key());
            plan.set(
                hive,
                &root,
                None,
                RegistryData::Sz(action.display_name().to_string()),
            );
            plan.set(hive, &root, Some("Icon"), RegistryData::Sz(icon.clone()));
            plan.set(
                hive,
                &format!("{root}\\command"),
                None,
                RegistryData::Sz(command_line(action, exe, placeholder)),
            );
        }
    }
    plan.note("Windows 11 新版菜单由稀疏包 + crates/mzip-explorer（IExplorerCommand）提供，与本静态计划双轨并存。");
    Ok(plan)
}

/// 生成右键菜单注销计划（删除所有已知动作在默认扩展名位置的键）。
#[must_use]
pub fn context_menu_removal_plan(machine_wide: bool) -> ChangePlan {
    let (hive, classes) = classes_root(machine_wide);
    let extensions = default_archive_extensions();
    let mut plan = ChangePlan::new(format!(
        "注销 mzip 右键菜单（{}）",
        scope_text(machine_wide)
    ));
    for action in ShellAction::ALL {
        for (location, _) in verb_locations(action, &extensions) {
            plan.remove_key(
                hive,
                &format!("{classes}\\{location}\\shell\\{}", action.key()),
            );
        }
    }
    plan.note("只删除 mzip 自己的 Verb 键，不影响其他软件的菜单项。");
    plan
}

/// 生成文件关联注册计划。
///
/// # Errors
/// `associations` 为空、扩展名非法或与声明的格式不一致。
pub fn file_association_plan(
    associations: &[FileAssociation],
    exe: &Path,
    machine_wide: bool,
) -> Result<ChangePlan, PlatformError> {
    if associations.is_empty() {
        return Err(PlatformError::invalid_input("文件关联至少需要一个扩展名"));
    }
    let (hive, classes) = classes_root(machine_wide);
    let icon = format!("\"{}\",0", exe.display());
    let open_command = format!("\"{}\" --open \"%1\"", exe.display());
    let mut plan = ChangePlan::new(format!(
        "注册 mzip 文件关联（{}）",
        scope_text(machine_wide)
    ));
    let capabilities = r"Software\mzip\Capabilities";
    plan.set(
        hive,
        r"Software\RegisteredApplications",
        Some("mzip"),
        RegistryData::Sz(capabilities.into()),
    );
    let metadata = [
        ("ApplicationName", "mzip"),
        ("ApplicationDescription", "mzip 压缩工具"),
        ("ApplicationIcon", icon.as_str()),
    ];
    for (key, text) in metadata {
        plan.set(hive, capabilities, Some(key), RegistryData::Sz(text.into()));
    }
    for association in associations {
        let ext = normalize_extension(&association.extension)?;
        if ArchiveFormat::from_extension(&ext) != Some(association.format) {
            return Err(PlatformError::invalid_input(format!(
                "扩展名 .{ext} 与声明的格式 {} 不一致",
                association.format.name()
            )));
        }
        let progid = format!("{PROGID_PREFIX}.{ext}");
        for (key, text) in metadata {
            plan.set(
                hive,
                &format!(r"{classes}\{progid}\Application"),
                Some(key),
                RegistryData::Sz(text.into()),
            );
        }
        plan.set(
            hive,
            &format!(r"{capabilities}\FileAssociations"),
            Some(&format!(".{ext}")),
            RegistryData::Sz(progid.clone()),
        );
        plan.set(
            hive,
            &format!("{classes}\\{progid}"),
            None,
            RegistryData::Sz(format!("mzip {} 压缩包", association.format.name())),
        );
        plan.set(
            hive,
            &format!("{classes}\\{progid}\\DefaultIcon"),
            None,
            RegistryData::Sz(icon.clone()),
        );
        plan.set(
            hive,
            &format!("{classes}\\{progid}\\shell\\open\\command"),
            None,
            RegistryData::Sz(open_command.clone()),
        );
        // OpenWithProgids：值名是 ProgID，数据留空，只追加不覆盖其他应用。
        plan.set(
            hive,
            &format!(r"{classes}\.{ext}\OpenWithProgids"),
            Some(&progid),
            RegistryData::Sz(String::new()),
        );
        if association.become_default {
            plan.set(
                hive,
                &format!(r"{classes}\.{ext}"),
                None,
                RegistryData::Sz(progid.clone()),
            );
            plan.note(
                "Windows 10/11 默认应用需用户在系统设置确认；mzip 只提交关联申请，不强制接管。",
            );
        } else {
            plan.note(format!(".{ext} 仅注册“打开方式”，不修改默认应用。"));
        }
    }
    Ok(plan)
}

/// 生成文件关联注销计划。
///
/// 只删除 mzip 自己写入的值与 `ProgID` 键，保留 `.<ext>` 键本身和
/// 其他应用的关联项；`.<ext>` 默认值是否清理由执行阶段在确认当前值
/// 仍指向 mzip `ProgID` 后决定。
///
/// # Errors
/// 任一扩展名非法。
pub fn file_association_removal_plan(
    extensions: &[String],
    machine_wide: bool,
) -> Result<ChangePlan, PlatformError> {
    let (hive, classes) = classes_root(machine_wide);
    let mut plan = ChangePlan::new(format!(
        "注销 mzip 文件关联（{}）",
        scope_text(machine_wide)
    ));
    for raw in extensions {
        let ext = normalize_extension(raw)?;
        let progid = format!("{PROGID_PREFIX}.{ext}");
        plan.remove_value(
            hive,
            r"Software\mzip\Capabilities\FileAssociations",
            Some(&format!(".{ext}")),
        );
        plan.remove_value(
            hive,
            &format!(r"{classes}\.{ext}\OpenWithProgids"),
            Some(&progid),
        );
        plan.remove_key(hive, &format!("{classes}\\{progid}"));
    }
    if crate::default_archive_extensions().iter().all(|ext| {
        extensions
            .iter()
            .any(|s| s.trim().trim_start_matches('.').eq_ignore_ascii_case(ext))
    }) {
        plan.remove_value(hive, r"Software\RegisteredApplications", Some("mzip"));
        plan.remove_key(hive, r"Software\mzip\Capabilities");
    }
    plan.note("保留 .<ext> 键、其默认值与其他应用写入的关联项；若默认值仍指向 mzip ProgID，执行阶段单独清理。");
    Ok(plan)
}

/// 生成卸载注册计划。
///
/// # Errors
/// `registration` 存在空字段。
pub fn uninstall_plan(
    registration: &UninstallRegistration,
    exe: &Path,
) -> Result<ChangePlan, PlatformError> {
    if registration.display_name.trim().is_empty()
        || registration.display_version.trim().is_empty()
        || registration.publisher.trim().is_empty()
        || registration.install_location.as_os_str().is_empty()
        || registration.uninstall_command.trim().is_empty()
    {
        return Err(PlatformError::invalid_input("卸载注册项的字段不能为空"));
    }
    let (hive, _) = classes_root(registration.machine_wide);
    let mut plan = ChangePlan::new(format!(
        "注册 mzip 卸载项（{}）",
        scope_text(registration.machine_wide)
    ));
    let icon = format!("\"{}\",0", exe.display());
    plan.set(
        hive,
        UNINSTALL_KEY,
        Some("DisplayName"),
        RegistryData::Sz(registration.display_name.clone()),
    );
    plan.set(
        hive,
        UNINSTALL_KEY,
        Some("DisplayVersion"),
        RegistryData::Sz(registration.display_version.clone()),
    );
    plan.set(
        hive,
        UNINSTALL_KEY,
        Some("Publisher"),
        RegistryData::Sz(registration.publisher.clone()),
    );
    plan.set(
        hive,
        UNINSTALL_KEY,
        Some("InstallLocation"),
        RegistryData::ExpandSz(registration.install_location.display().to_string()),
    );
    plan.set(
        hive,
        UNINSTALL_KEY,
        Some("UninstallString"),
        RegistryData::ExpandSz(registration.uninstall_command.clone()),
    );
    plan.set(
        hive,
        UNINSTALL_KEY,
        Some("DisplayIcon"),
        RegistryData::Sz(icon),
    );
    plan.set(
        hive,
        UNINSTALL_KEY,
        Some("NoModify"),
        RegistryData::Dword(1),
    );
    plan.set(
        hive,
        UNINSTALL_KEY,
        Some("NoRepair"),
        RegistryData::Dword(1),
    );
    plan.note(
        "卸载命令默认指向 mzip platform unregister-all，安装器打包时可覆盖为安装器卸载入口。",
    );
    Ok(plan)
}

/// 生成卸载项注销计划。
#[must_use]
pub fn uninstall_removal_plan(machine_wide: bool) -> ChangePlan {
    let (hive, _) = classes_root(machine_wide);
    let mut plan = ChangePlan::new(format!("注销 mzip 卸载项（{}）", scope_text(machine_wide)));
    plan.remove_key(hive, UNINSTALL_KEY);
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::PlannedChange;

    /// 带空格的路径，验证命令行引号包裹。
    fn exe() -> std::path::PathBuf {
        // 菜单 / 关联命令的目标是 GUI 的 mzip-ui.exe（无 cmd 窗口）
        std::path::PathBuf::from(r"C:\Program Files\mzip\mzip-ui.exe")
    }

    fn set_values(plan: &ChangePlan) -> Vec<(RegistryHive, String, Option<String>, String)> {
        plan.changes
            .iter()
            .filter_map(|change| match change {
                PlannedChange::SetValue {
                    hive,
                    key,
                    value,
                    data,
                } => Some((
                    *hive,
                    key.clone(),
                    value.clone(),
                    match data {
                        RegistryData::Sz(s) | RegistryData::ExpandSz(s) => s.clone(),
                        RegistryData::Dword(n) => n.to_string(),
                    },
                )),
                _ => None,
            })
            .collect()
    }

    fn remove_keys(plan: &ChangePlan) -> Vec<(RegistryHive, String)> {
        plan.changes
            .iter()
            .filter_map(|change| match change {
                PlannedChange::RemoveKey { hive, key } => Some((*hive, key.clone())),
                _ => None,
            })
            .collect()
    }

    fn remove_values(plan: &ChangePlan) -> Vec<(String, Option<String>)> {
        plan.changes
            .iter()
            .filter_map(|change| match change {
                PlannedChange::RemoveValue { key, value, .. } => Some((key.clone(), value.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn menu_plan_covers_files_dirs_background_and_associations() {
        let plan = context_menu_plan(&ContextMenuOptions::default(), &exe()).expect("默认选项合法");
        let sets = set_values(&plan);

        let compress_root = r"Software\Classes\*\shell\mzip.compress.zip";
        let command_key = format!("{compress_root}\\command");
        assert!(sets.iter().any(|(h, k, v, d)| {
            *h == RegistryHive::CurrentUser
                && k == compress_root
                && v.is_none()
                && d == "压缩为 ZIP(&Z)"
        }));
        assert!(sets.iter().any(|(_, k, v, d)| {
            k == &command_key
                && v.is_none()
                && d == "\"C:\\Program Files\\mzip\\mzip-ui.exe\" --compress-direct \"%1.zip\" \"%1\""
        }));
        // Icon 是 Verb 根键下的值，不是单独的键
        assert!(sets.iter().any(|(_, k, v, d)| {
            k == compress_root && v.as_deref() == Some("Icon") && d.ends_with("mzip-ui.exe\",0")
        }));

        // 目录背景使用 %V 占位符
        assert!(sets.iter().any(|(_, k, v, d)| {
            k == r"Software\Classes\Directory\Background\shell\mzip.compress.dialog\command"
                && v.is_none()
                && d.contains("--compress-dialog \"%V\"")
        }));

        // 解压 / 打开动作挂 SystemFileAssociations
        assert!(sets.iter().any(|(_, k, v, d)| {
            k == r"Software\Classes\SystemFileAssociations\.zip\shell\mzip.extract.here\command"
                && v.is_none()
                && d.contains("--extract-here \"%1\"")
        }));
        assert!(sets.iter().any(|(_, k, v, d)| {
            k == r"Software\Classes\SystemFileAssociations\.7z\shell\mzip.open\command"
                && v.is_none()
                && d.ends_with("--open \"%1\"")
        }));
    }

    #[test]
    fn menu_plan_covers_every_action_and_supported_extension() {
        let options = ContextMenuOptions::default();
        assert_eq!(
            options.archive_extensions,
            [
                "zip", "7z", "tar", "gz", "bz2", "xz", "zst", "zstd", "lz4", "tgz", "tbz", "tbz2",
                "txz", "tzst", "iso", "udf", "rar",
            ]
            .map(str::to_owned)
        );
        let plan = context_menu_plan(&options, &exe()).expect("默认选项合法");
        let sets = set_values(&plan);
        for action in ShellAction::ALL {
            for (location, placeholder) in verb_locations(action, &options.archive_extensions) {
                let root = format!(r"Software\Classes\{location}\shell\{}", action.key());
                assert!(sets.iter().any(|(_, key, value, data)| {
                    key == &root && value.is_none() && data == action.display_name()
                }));
                let expected = command_line(action, &exe(), placeholder);
                assert!(sets.iter().any(|(_, key, value, data)| {
                    key == &format!(r"{root}\command") && value.is_none() && data == &expected
                }));
            }
        }
    }

    #[test]
    fn menu_plan_machine_wide_uses_hklm() {
        let options = ContextMenuOptions {
            machine_wide: true,
            ..ContextMenuOptions::default()
        };
        let plan = context_menu_plan(&options, &exe()).expect("合法选项");
        assert!(
            set_values(&plan)
                .iter()
                .all(|(h, _, _, _)| *h == RegistryHive::LocalMachine)
        );
    }

    #[test]
    fn menu_plan_respects_action_subset() {
        let options = ContextMenuOptions {
            actions: vec![ShellAction::ExtractHere],
            archive_extensions: vec!["zip".to_string()],
            machine_wide: false,
            sync_visibility: false,
        };
        let plan = context_menu_plan(&options, &exe()).expect("合法选项");
        let sets = set_values(&plan);
        assert!(sets.iter().all(|(_, k, _, _)| {
            k.starts_with(r"Software\Classes\SystemFileAssociations\.zip\shell\mzip.extract.here")
        }));
        assert_eq!(sets.len(), 3); // 标题、Icon、command
    }

    #[test]
    fn sync_menu_removes_hidden_verbs_only() {
        let options = ContextMenuOptions {
            actions: vec![ShellAction::Checksum, ShellAction::ExtractSmart],
            sync_visibility: true,
            ..ContextMenuOptions::default()
        };
        let plan = context_menu_plan(&options, &exe()).unwrap();
        let removed = remove_keys(&plan);
        assert!(
            removed
                .iter()
                .any(|(_, k)| k.ends_with(r"\shell\mzip.open"))
        );
        assert!(
            removed
                .iter()
                .all(|(_, k)| !k.ends_with("mzip.checksum") && !k.ends_with("mzip.extract.smart"))
        );
        let entries = set_values(&plan);
        assert!(entries.iter().any(
            |(_, k, _, v)| k.ends_with(r"\*\shell\mzip.checksum\command")
                && v.contains("--checksum")
        ));
        assert!(entries.iter().any(|(_, k, _, v)| {
            k.ends_with(r"\.zip\shell\mzip.extract.smart\command") && v.contains("--extract-smart")
        }));
    }
    #[test]
    fn menu_plan_rejects_bad_or_missing_extensions() {
        let options = ContextMenuOptions {
            archive_extensions: vec!["z@ip".to_string()],
            ..ContextMenuOptions::default()
        };
        assert!(context_menu_plan(&options, &exe()).is_err());

        let options = ContextMenuOptions {
            actions: vec![ShellAction::OpenArchive],
            archive_extensions: Vec::new(),
            machine_wide: false,
            sync_visibility: false,
        };
        assert!(context_menu_plan(&options, &exe()).is_err());
    }

    #[test]
    fn association_plan_openwith_only_vs_default() {
        let openwith_only = FileAssociation::from_extension("zip", false).expect("zip 是已知格式");
        let plan = file_association_plan(&[openwith_only], &exe(), false).expect("合法关联");
        let sets = set_values(&plan);
        assert!(sets.iter().any(|(_, k, v, d)| {
            k == r"Software\Classes\.zip\OpenWithProgids"
                && v.as_deref() == Some("mzip.zip")
                && d.is_empty()
        }));
        // 不接管默认应用时，不写 .zip 键的默认值
        assert!(
            !sets
                .iter()
                .any(|(_, k, v, _)| k == r"Software\Classes\.zip" && v.is_none())
        );

        let as_default = FileAssociation::from_extension("zip", true).expect("zip 是已知格式");
        let plan = file_association_plan(&[as_default], &exe(), false).expect("合法关联");
        let sets = set_values(&plan);
        assert!(sets.iter().any(|(_, k, v, d)| {
            k == r"Software\Classes\.zip" && v.is_none() && d == "mzip.zip"
        }));
        assert!(sets.iter().any(|(_, k, v, d)| {
            k == r"Software\Classes\mzip.zip\shell\open\command"
                && v.is_none()
                && d == "\"C:\\Program Files\\mzip\\mzip-ui.exe\" --open \"%1\""
        }));
    }

    #[test]
    fn open_with_has_one_desktop_identity() {
        let appx = include_str!("../../../../installer/explorer/mzip.appxmanifest");
        assert!(!appx.contains("windows.fileTypeAssociation"));
        assert!(appx.contains("windows.fileExplorerContextMenus"));
        let zip = FileAssociation::from_extension("zip", false).unwrap();
        let plan = file_association_plan(&[zip], &exe(), false).unwrap();
        let values = set_values(&plan);
        for path in [
            r"Software\Classes\mzip.zip\Application",
            r"Software\mzip\Capabilities",
        ] {
            assert!(values.iter().any(|(_, k, n, v)| k == path
                && n.as_deref() == Some("ApplicationName")
                && v == "mzip"));
            assert!(values.iter().any(|(_, k, n, v)| k == path
                && n.as_deref() == Some("ApplicationIcon")
                && v.ends_with("mzip-ui.exe\",0")));
        }
        assert!(!plan.render().contains("UserChoice"));
    }

    #[test]
    fn association_plan_covers_every_supported_extension() {
        let associations = default_archive_extensions()
            .iter()
            .map(|extension| FileAssociation::from_extension(extension, false).expect("扩展名合法"))
            .collect::<Vec<_>>();
        let plan = file_association_plan(&associations, &exe(), false).expect("关联计划合法");
        let sets = set_values(&plan);
        for association in associations {
            let ext = association.extension;
            let progid = format!("mzip.{ext}");
            assert!(sets.iter().any(|(_, key, value, _)| {
                key == &format!(r"Software\Classes\{progid}") && value.is_none()
            }));
            assert!(sets.iter().any(|(_, key, value, _)| {
                key == &format!(r"Software\Classes\{progid}\DefaultIcon") && value.is_none()
            }));
            assert!(sets.iter().any(|(_, key, value, data)| {
                key == &format!(r"Software\Classes\{progid}\shell\open\command")
                    && value.is_none()
                    && data.ends_with(r#"mzip-ui.exe" --open "%1""#)
            }));
            assert!(sets.iter().any(|(_, key, value, data)| {
                key == &format!(r"Software\Classes\.{ext}\OpenWithProgids")
                    && value.as_deref() == Some(progid.as_str())
                    && data.is_empty()
            }));
        }
    }

    #[test]
    fn association_plan_validates_format_consistency() {
        let mismatched = crate::integration::FileAssociation {
            extension: "zip".to_string(),
            format: ArchiveFormat::SevenZ,
            become_default: false,
        };
        assert!(file_association_plan(&[mismatched], &exe(), false).is_err());
        assert!(file_association_plan(&[], &exe(), false).is_err());
    }

    #[test]
    fn association_removal_never_touches_foreign_entries() {
        let extensions = vec!["zip".to_string()];
        let plan = file_association_removal_plan(&extensions, false).expect("扩展名合法");
        let removals = remove_keys(&plan);
        assert!(
            removals
                .iter()
                .any(|(_, k)| k == r"Software\Classes\mzip.zip")
        );
        assert!(
            remove_values(&plan)
                .iter()
                .any(|(k, v)| k == r"Software\Classes\.zip\OpenWithProgids"
                    && v.as_deref() == Some("mzip.zip"))
        );
        // 不删除 .zip 键、.zip\OpenWithProgids 键，也不盲删 .zip 默认值
        assert!(
            !removals
                .iter()
                .any(|(_, k)| k.starts_with(r"Software\Classes\.zip"))
        );
        assert!(
            !remove_values(&plan)
                .iter()
                .any(|(k, v)| k == r"Software\Classes\.zip" && v.is_none())
        );
    }

    #[test]
    fn uninstall_plan_values_and_hive() {
        let registration = UninstallRegistration {
            display_name: "mzip".to_string(),
            display_version: "0.1.0".to_string(),
            publisher: "mzip 项目".to_string(),
            install_location: std::path::PathBuf::from(r"C:\Program Files\mzip"),
            uninstall_command: "\"C:\\Program Files\\mzip\\mzip.exe\" platform unregister-all"
                .to_string(),
            machine_wide: false,
        };
        let plan = uninstall_plan(&registration, &exe()).expect("字段完整");
        let sets = set_values(&plan);
        assert!(
            sets.iter()
                .all(|(h, _, _, _)| *h == RegistryHive::CurrentUser)
        );
        assert!(sets.iter().any(|(_, k, v, d)| k == UNINSTALL_KEY
            && v.as_deref() == Some("DisplayName")
            && d == "mzip"));
        assert!(sets.iter().any(|(_, k, v, d)| {
            k == UNINSTALL_KEY
                && v.as_deref() == Some("UninstallString")
                && d.contains("unregister-all")
        }));

        let mut global = registration.clone();
        global.machine_wide = true;
        let plan = uninstall_plan(&global, &exe()).expect("字段完整");
        assert!(
            set_values(&plan)
                .iter()
                .all(|(h, _, _, _)| *h == RegistryHive::LocalMachine)
        );

        let mut empty = registration;
        empty.publisher = "  ".to_string();
        assert!(uninstall_plan(&empty, &exe()).is_err());
    }

    #[test]
    fn installer_delegates_registry_layout_to_cli_plan() {
        let installer = include_str!("../../../../installer/mzip.iss");
        assert!(installer.contains(r#"#define AppExeName "mzip-ui.exe""#));
        assert!(installer.contains(r#"#define CliExeName "mzip.exe""#));
        assert!(installer.contains(
            r#"#define ArchiveExtensions "zip 7z tar gz bz2 xz zst zstd lz4 tgz tbz tbz2 txz tzst iso udf rar""#
        ));
        assert!(installer.contains(r#"Filename: "{app}\{#AppExeName}""#));
        assert!(
            installer.contains(
                r#"Filename: "{app}\{#CliExeName}"; Parameters: "platform register-menu{code:ScopeFlag}""#
            )
        );
        assert!(installer.contains(
            r#"Filename: "{app}\{#CliExeName}"; Parameters: "platform register-associate{code:ScopeFlag} {#ArchiveExtensions}""#
        ));
        assert!(
            installer.contains(
                r#"Filename: "{app}\{#CliExeName}"; Parameters: "platform unregister-all{code:ScopeFlag}""#
            )
        );
        assert!(!installer.contains("[Registry]"));
    }

    #[test]
    fn menu_removal_only_removes_keys() {
        let plan = context_menu_removal_plan(false);
        assert!(
            plan.changes
                .iter()
                .all(|c| { matches!(c, PlannedChange::RemoveKey { .. } | PlannedChange::Note(_)) })
        );
        assert!(
            remove_keys(&plan)
                .iter()
                .any(|(_, k)| k == r"Software\Classes\*\shell\mzip.compress.zip")
        );
        assert!(
            remove_keys(&plan)
                .iter()
                .any(|(_, k)| k == r"Software\Classes\SystemFileAssociations\.xz\shell\mzip.open")
        );
        let removals = remove_keys(&plan);
        let extensions = default_archive_extensions();
        for action in ShellAction::ALL {
            for (location, _) in verb_locations(action, &extensions) {
                let expected = format!(r"Software\Classes\{location}\shell\{}", action.key());
                assert!(removals.iter().any(|(_, key)| key == &expected));
            }
        }
    }
}
