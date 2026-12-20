//! Windows 集成：按计划读写注册表，不启动外部命令。

use std::env::consts::OS;
use std::path::PathBuf;

use crate::error::PlatformError;
use crate::integration::{
    ContextMenuOptions, FileAssociation, SystemIntegration, UninstallRegistration,
};
use crate::plan::{ChangePlan, PlannedChange, RegistryData, RegistryHive};
use crate::windows::plan;
use winreg::enums::{HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RegType};
use winreg::{RegKey, RegValue};

/// Windows 系统集成实现。
#[derive(Debug)]
pub struct WindowsIntegration {
    registry: RegistryTarget,
}

#[derive(Debug)]
enum RegistryTarget {
    System,
    #[cfg(test)]
    Sandbox(String),
}

impl Default for WindowsIntegration {
    fn default() -> Self {
        Self::system()
    }
}

impl WindowsIntegration {
    const fn system() -> Self {
        Self {
            registry: RegistryTarget::System,
        }
    }

    #[cfg(test)]
    fn sandbox(base: String) -> Self {
        Self {
            registry: RegistryTarget::Sandbox(base),
        }
    }
}

/// 全局单例，供 [`crate::current`] 使用。
pub(super) static INSTANCE: WindowsIntegration = WindowsIntegration::system();

fn current_exe() -> Result<PathBuf, PlatformError> {
    std::env::current_exe().map_err(|source| PlatformError::Io {
        context: "无法定位当前可执行文件".to_string(),
        source,
    })
}

/// 菜单与文件关联的命令目标：同目录 GUI 程序 `mzip-ui.exe`
/// （进度在界面内显示，任何情况下不会出现 cmd 窗口）。
/// 不检查存在性：沙箱测试的测试二进制同目录没有 UI 程序。
fn sibling_ui_exe() -> Result<PathBuf, PlatformError> {
    let exe = current_exe()?;
    let ui = exe
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("mzip-ui.exe");
    Ok(ui)
}

fn registry_root(hive: RegistryHive) -> RegKey {
    match hive {
        RegistryHive::ClassesRoot => RegKey::predef(HKEY_CLASSES_ROOT),
        RegistryHive::CurrentUser => RegKey::predef(HKEY_CURRENT_USER),
        RegistryHive::LocalMachine => RegKey::predef(HKEY_LOCAL_MACHINE),
    }
}

impl RegistryTarget {
    fn scoped_key(&self, hive: RegistryHive, key: &str) -> Result<(RegKey, String), PlatformError> {
        if key.is_empty()
            || key.starts_with('\\')
            || key.starts_with('/')
            || key.split(['\\', '/']).any(|segment| segment == "..")
        {
            return Err(PlatformError::invalid_input("注册表键必须是安全的相对路径"));
        }
        match self {
            Self::System => Ok((registry_root(hive), key.to_owned())),
            #[cfg(test)]
            Self::Sandbox(base) => Ok((
                RegKey::predef(HKEY_CURRENT_USER),
                format!(r"{base}\{}\{key}", hive.short_name()),
            )),
        }
    }
}

fn utf16_value(value: &str, reg_type: RegType) -> RegValue {
    let bytes = value
        .encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect();
    RegValue {
        vtype: reg_type,
        bytes,
    }
}

fn apply_plan(plan: &ChangePlan, target: &RegistryTarget) -> Result<(), PlatformError> {
    for change in &plan.changes {
        match change {
            PlannedChange::SetValue {
                hive,
                key,
                value,
                data,
            } => {
                let (root, path) = target.scoped_key(*hive, key)?;
                let (key, _) = root.create_subkey(path)?;
                let raw = match data {
                    RegistryData::Sz(text) => utf16_value(text, RegType::REG_SZ),
                    RegistryData::ExpandSz(text) => utf16_value(text, RegType::REG_EXPAND_SZ),
                    RegistryData::Dword(number) => RegValue {
                        vtype: RegType::REG_DWORD,
                        bytes: number.to_le_bytes().to_vec(),
                    },
                };
                key.set_raw_value(value.as_deref().unwrap_or(""), &raw)?;
            }
            PlannedChange::RemoveValue { hive, key, value } => {
                let (root, path) = target.scoped_key(*hive, key)?;
                if let Ok(key) = root.open_subkey_with_flags(path, winreg::enums::KEY_WRITE) {
                    let _ = key.delete_value(value.as_deref().unwrap_or(""));
                }
            }
            PlannedChange::RemoveKey { hive, key } => {
                let (root, path) = target.scoped_key(*hive, key)?;
                let _ = root.delete_subkey_all(path);
            }
            PlannedChange::Note(_) => {}
        }
    }
    Ok(())
}

/// dry-run 返回计划；真实执行按同一计划写入注册表。
fn finish(
    plan: ChangePlan,
    dry_run: bool,
    target: &RegistryTarget,
) -> Result<ChangePlan, PlatformError> {
    if dry_run {
        Ok(plan)
    } else {
        apply_plan(&plan, target)?;
        Ok(plan)
    }
}

impl SystemIntegration for WindowsIntegration {
    fn platform_name(&self) -> &'static str {
        OS
    }

    fn register_context_menu(
        &self,
        options: &ContextMenuOptions,
        dry_run: bool,
    ) -> Result<ChangePlan, PlatformError> {
        let ui = sibling_ui_exe()?;
        finish(
            plan::context_menu_plan(options, &ui)?,
            dry_run,
            &self.registry,
        )
    }

    fn unregister_context_menu(
        &self,
        machine_wide: bool,
        dry_run: bool,
    ) -> Result<ChangePlan, PlatformError> {
        finish(
            plan::context_menu_removal_plan(machine_wide),
            dry_run,
            &self.registry,
        )
    }

    fn register_file_associations(
        &self,
        associations: &[FileAssociation],
        machine_wide: bool,
        dry_run: bool,
    ) -> Result<ChangePlan, PlatformError> {
        let ui = sibling_ui_exe()?;
        finish(
            plan::file_association_plan(associations, &ui, machine_wide)?,
            dry_run,
            &self.registry,
        )
    }

    fn unregister_file_associations(
        &self,
        extensions: &[String],
        machine_wide: bool,
        dry_run: bool,
    ) -> Result<ChangePlan, PlatformError> {
        finish(
            plan::file_association_removal_plan(extensions, machine_wide)?,
            dry_run,
            &self.registry,
        )
    }

    fn register_uninstall_entry(
        &self,
        registration: &UninstallRegistration,
        dry_run: bool,
    ) -> Result<ChangePlan, PlatformError> {
        let exe = current_exe()?;
        finish(
            plan::uninstall_plan(registration, &exe)?,
            dry_run,
            &self.registry,
        )
    }

    fn unregister_uninstall_entry(
        &self,
        machine_wide: bool,
        dry_run: bool,
    ) -> Result<ChangePlan, PlatformError> {
        finish(
            plan::uninstall_removal_plan(machine_wide),
            dry_run,
            &self.registry,
        )
    }

    fn context_menu_registered(&self) -> Result<bool, PlatformError> {
        for action in crate::ShellAction::ALL {
            let location = match action {
                crate::ShellAction::CompressToZip
                | crate::ShellAction::CompressToSevenZ
                | crate::ShellAction::CompressWithDialog
                | crate::ShellAction::Checksum => "*",
                _ => r"SystemFileAssociations\.zip",
            };
            let key = format!(r"Software\Classes\{location}\shell\{}", action.key());
            for hive in [RegistryHive::CurrentUser, RegistryHive::LocalMachine] {
                if has_key(&self.registry, hive, &key)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn file_association_registered(&self, extension: &str) -> Result<bool, PlatformError> {
        let ext = extension
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        if ext.is_empty() {
            return Ok(false);
        }
        let key = format!(r"Software\Classes\mzip.{ext}");
        Ok(has_key(&self.registry, RegistryHive::CurrentUser, &key)?
            || has_key(&self.registry, RegistryHive::LocalMachine, &key)?)
    }
}

fn has_key(target: &RegistryTarget, hive: RegistryHive, path: &str) -> Result<bool, PlatformError> {
    let (root, path) = target.scoped_key(hive, path)?;
    Ok(root.open_subkey(path).is_ok())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    static NEXT_SANDBOX: AtomicU64 = AtomicU64::new(1);

    struct RegistrySandbox {
        base: String,
        integration: WindowsIntegration,
        cleaned: bool,
    }

    impl RegistrySandbox {
        fn new() -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("系统时间有效")
                .as_nanos();
            let sequence = NEXT_SANDBOX.fetch_add(1, Ordering::Relaxed);
            let base = format!(
                r"Software\mzip-tests\{}-{stamp}-{sequence}",
                std::process::id()
            );
            Self {
                integration: WindowsIntegration::sandbox(base.clone()),
                base,
                cleaned: false,
            }
        }

        fn path(&self, hive: RegistryHive, key: &str) -> String {
            self.integration
                .registry
                .scoped_key(hive, key)
                .expect("测试键合法")
                .1
        }

        fn open(&self, hive: RegistryHive, key: &str) -> RegKey {
            RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey(self.path(hive, key))
                .expect("测试键存在")
        }

        fn create(&self, hive: RegistryHive, key: &str) -> RegKey {
            RegKey::predef(HKEY_CURRENT_USER)
                .create_subkey(self.path(hive, key))
                .expect("创建测试键")
                .0
        }

        fn contains(&self, hive: RegistryHive, key: &str) -> bool {
            RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey(self.path(hive, key))
                .is_ok()
        }

        fn cleanup(mut self) {
            let root = RegKey::predef(HKEY_CURRENT_USER);
            if let Err(err) = root.delete_subkey_all(&self.base) {
                assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
            }
            self.cleaned = true;
            assert!(root.open_subkey(&self.base).is_err());
        }
    }

    impl Drop for RegistrySandbox {
        fn drop(&mut self) {
            if !self.cleaned {
                let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&self.base);
            }
        }
    }

    fn uninstall_registration() -> UninstallRegistration {
        UninstallRegistration {
            display_name: "mzip 测试".to_owned(),
            display_version: "0.0.0".to_owned(),
            publisher: "mzip 测试".to_owned(),
            install_location: PathBuf::from(r"C:\mzip-tests"),
            uninstall_command: r#""C:\mzip-tests\mzip.exe" platform unregister-all"#.to_owned(),
            machine_wide: false,
        }
    }

    #[test]
    fn dry_run_returns_plan() {
        let plan = INSTANCE
            .register_context_menu(&ContextMenuOptions::default(), true)
            .expect("dry-run 返回计划");
        assert!(plan.description.contains("右键菜单"));
        assert!(!plan.is_empty());
    }

    #[test]
    fn sandbox_writes_reads_and_removes_values() {
        let sandbox = RegistrySandbox::new();
        let plan = sandbox
            .integration
            .register_context_menu(&ContextMenuOptions::default(), false)
            .expect("测试沙箱可写");
        assert!(!plan.is_empty());

        let menu = sandbox.open(
            RegistryHive::CurrentUser,
            r"Software\Classes\*\shell\mzip.compress.zip",
        );
        let title: String = menu.get_value("").expect("读取菜单标题");
        let icon: String = menu.get_value("Icon").expect("读取菜单图标");
        assert_eq!(title, "压缩为 ZIP(&Z)");
        assert!(icon.contains("mzip-ui.exe"));
        drop(menu);

        sandbox
            .integration
            .unregister_context_menu(false, false)
            .expect("只清理当前测试沙箱");
        assert!(!sandbox.contains(
            RegistryHive::CurrentUser,
            r"Software\Classes\*\shell\mzip.compress.zip"
        ));
        sandbox.cleanup();
    }

    #[test]
    fn sandbox_unregistration_preserves_foreign_entries() {
        let sandbox = RegistrySandbox::new();
        let association = FileAssociation::from_extension("zip", false).expect("zip 关联合法");
        sandbox
            .integration
            .register_context_menu(&ContextMenuOptions::default(), false)
            .expect("注册测试菜单");
        sandbox
            .integration
            .register_file_associations(&[association], false, false)
            .expect("注册测试关联");
        sandbox
            .integration
            .register_uninstall_entry(&uninstall_registration(), false)
            .expect("注册测试卸载项");

        let foreign_menu = r"Software\Classes\*\shell\foreign.compress";
        sandbox
            .create(RegistryHive::CurrentUser, foreign_menu)
            .set_value("", &"foreign")
            .expect("写入外部菜单");
        let open_with = sandbox.create(
            RegistryHive::CurrentUser,
            r"Software\Classes\.zip\OpenWithProgids",
        );
        open_with
            .set_value("foreign.zip", &"")
            .expect("写入外部关联");
        let foreign_uninstall = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\foreign-app";
        sandbox
            .create(RegistryHive::CurrentUser, foreign_uninstall)
            .set_value("DisplayName", &"foreign")
            .expect("写入外部卸载项");

        sandbox
            .integration
            .unregister_context_menu(false, false)
            .expect("注销测试菜单");
        sandbox
            .integration
            .unregister_file_associations(&["zip".to_owned()], false, false)
            .expect("注销测试关联");
        sandbox
            .integration
            .unregister_uninstall_entry(false, false)
            .expect("注销测试卸载项");

        assert!(sandbox.contains(RegistryHive::CurrentUser, foreign_menu));
        assert!(sandbox.contains(RegistryHive::CurrentUser, foreign_uninstall));
        assert!(!sandbox.contains(RegistryHive::CurrentUser, r"Software\Classes\mzip.zip"));
        assert!(!sandbox.contains(
            RegistryHive::CurrentUser,
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\mzip"
        ));
        assert_eq!(
            open_with
                .get_raw_value("mzip.zip")
                .expect_err("mzip 关联值已删除")
                .kind(),
            std::io::ErrorKind::NotFound
        );
        let foreign: String = open_with.get_value("foreign.zip").expect("外部关联值保留");
        assert_eq!(foreign, "");
        drop(open_with);
        sandbox.cleanup();
    }

    #[test]
    fn parallel_sandboxes_do_not_interfere() {
        let registered = Arc::new(Barrier::new(2));
        let first_cleaned = Arc::new(Barrier::new(2));

        let first_registered = Arc::clone(&registered);
        let first_done = Arc::clone(&first_cleaned);
        let first = thread::spawn(move || {
            let sandbox = RegistrySandbox::new();
            sandbox
                .integration
                .register_context_menu(&ContextMenuOptions::default(), false)
                .expect("第一个沙箱注册成功");
            first_registered.wait();
            sandbox.cleanup();
            first_done.wait();
        });

        let second = thread::spawn(move || {
            let sandbox = RegistrySandbox::new();
            sandbox
                .integration
                .register_context_menu(&ContextMenuOptions::default(), false)
                .expect("第二个沙箱注册成功");
            registered.wait();
            first_cleaned.wait();
            assert!(sandbox.contains(
                RegistryHive::CurrentUser,
                r"Software\Classes\*\shell\mzip.compress.zip"
            ));
            sandbox.cleanup();
        });

        first.join().expect("第一个测试线程成功");
        second.join().expect("第二个测试线程成功");
    }

    #[test]
    fn sandbox_rejects_paths_outside_its_root() {
        let sandbox = RegistrySandbox::new();
        let mut plan = ChangePlan::new("越界测试");
        plan.remove_key(RegistryHive::CurrentUser, r"..\production");
        let err = apply_plan(&plan, &sandbox.integration.registry).expect_err("拒绝越界路径");
        assert!(matches!(err, PlatformError::InvalidInput { .. }));
        sandbox.cleanup();
    }

    #[test]
    fn sandbox_associations_cover_every_supported_extension() {
        let sandbox = RegistrySandbox::new();
        let extensions = crate::integration::default_archive_extensions();
        let associations = extensions
            .iter()
            .map(|extension| FileAssociation::from_extension(extension, false).expect("扩展名合法"))
            .collect::<Vec<_>>();
        sandbox
            .integration
            .register_file_associations(&associations, false, false)
            .expect("注册全部测试关联");
        for extension in &extensions {
            assert!(sandbox.contains(
                RegistryHive::CurrentUser,
                &format!(r"Software\Classes\mzip.{extension}")
            ));
        }
        sandbox
            .integration
            .unregister_file_associations(&extensions, false, false)
            .expect("注销全部测试关联");
        for extension in extensions {
            assert!(!sandbox.contains(
                RegistryHive::CurrentUser,
                &format!(r"Software\Classes\mzip.{extension}")
            ));
        }
        sandbox.cleanup();
    }

    #[test]
    fn status_queries_use_the_same_sandbox() {
        let sandbox = RegistrySandbox::new();
        assert!(
            !sandbox
                .integration
                .context_menu_registered()
                .expect("读取菜单状态")
        );
        assert!(
            !sandbox
                .integration
                .file_association_registered("zip")
                .expect("读取关联状态")
        );
        sandbox
            .integration
            .register_context_menu(&ContextMenuOptions::default(), false)
            .expect("注册测试菜单");
        let association = FileAssociation::from_extension("zip", false).expect("zip 关联合法");
        sandbox
            .integration
            .register_file_associations(&[association], false, false)
            .expect("注册测试关联");
        assert!(
            sandbox
                .integration
                .context_menu_registered()
                .expect("读取菜单状态")
        );
        assert!(
            sandbox
                .integration
                .file_association_registered("zip")
                .expect("读取关联状态")
        );
        sandbox.cleanup();
    }
}
