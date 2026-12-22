//! 用户级文件管理器集成。以独立文件声明操作，不修改用户的默认应用。
use crate::{
    ChangePlan, ContextMenuOptions, FileAssociation, PlatformError, ShellAction, SystemIntegration,
    UninstallRegistration, default_archive_extensions,
};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

#[cfg(any(target_os = "macos", test))]
mod finder;
#[cfg(any(target_os = "linux", test))]
mod linux;

#[derive(Debug, Default)]
pub struct UnixIntegration;
pub(crate) fn instance() -> &'static UnixIntegration {
    &UnixIntegration
}

type Result<T> = std::result::Result<T, PlatformError>;
const MARKER: &str = "io.github.syscryer.mzip";

fn user_scope(machine: bool) -> Result<()> {
    if machine {
        return Err(PlatformError::unsupported_platform(
            "全系统注册，请使用系统安装包",
        ));
    }
    Ok(())
}

fn executable() -> Result<PathBuf> {
    let path = std::env::current_exe()?.with_file_name("mzip-ui");
    if path.to_str().is_none_or(|s| s.contains(['\n', '\r'])) {
        return Err(PlatformError::invalid_input(
            "程序路径必须是单行 UTF-8 文本",
        ));
    }
    Ok(path)
}

// Only files written by this integration are eligible for replacement or removal.
struct Entry {
    path: PathBuf,
    text: String,
    executable: bool,
}
impl Entry {
    fn owned(&self) -> Result<bool> {
        match self.path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
            Ok(m)
                if m.is_file()
                    && m.len() < 128 * 1024
                    && fs::read_to_string(&self.path)?.lines().any(|line| {
                        line == format!("# {MARKER}")
                            || line == format!("X-mzip-Owner={MARKER}")
                            || line == format!("<!-- {MARKER} -->")
                    }) =>
            {
                Ok(true)
            }
            _ => Err(PlatformError::invalid_input(format!(
                "保留非 mzip 文件：{}",
                self.path.display()
            ))),
        }
    }
    fn apply(&self, add: bool, dry: bool, plan: &mut ChangePlan) -> Result<()> {
        let exists = self.owned()?;
        if !add && !exists {
            return Ok(());
        }
        plan.note(format!(
            "{} {}",
            if add { "写入" } else { "移除" },
            self.path.display()
        ));
        if dry {
            return Ok(());
        }
        if !add {
            fs::remove_file(&self.path)?;
            return Ok(());
        }
        let parent = self
            .path
            .parent()
            .ok_or_else(|| PlatformError::invalid_input("缺少集成目录"))?;
        fs::create_dir_all(parent)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(self.text.as_bytes())?;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(if self.executable {
                0o755
            } else {
                0o644
            }))?;
        if exists {
            tmp.persist(&self.path)
        } else {
            tmp.persist_noclobber(&self.path)
        }
        .map_err(|e| e.error)?;
        Ok(())
    }
}

fn menu_root() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    let root = dirs::home_dir().map(|p| p.join("Library/Services"));
    #[cfg(not(target_os = "macos"))]
    let root = dirs::data_local_dir();
    root.ok_or_else(|| PlatformError::invalid_input("无法定位用户数据目录"))
}
fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\"'\"'"))
}
fn title(action: ShellAction) -> String {
    let label = action.display_name().split('(').next().unwrap_or_default();
    format!("mzip - {label}")
}
fn menu_entries(root: &Path, exe: &Path, action: ShellAction) -> Vec<Entry> {
    #[cfg(target_os = "macos")]
    return finder::entries(root, exe, action);
    #[cfg(target_os = "linux")]
    return linux::entries(root, exe, action);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    Vec::new()
}

fn update_menu(
    root: &Path,
    exe: &Path,
    options: &ContextMenuOptions,
    dry: bool,
) -> Result<ChangePlan> {
    let mut plan = ChangePlan::new("文件管理器菜单");
    let mut changes = Vec::new();
    for action in ShellAction::ALL {
        let add = options.actions.contains(&action);
        if !add && !options.sync_visibility {
            continue;
        }
        for e in menu_entries(root, exe, action) {
            if e.owned()? || add {
                changes.push((e, add));
            }
        }
    }
    for (entry, add) in changes {
        entry.apply(add, dry, &mut plan)?;
        #[cfg(target_os = "macos")]
        if !add && !dry {
            finder::remove_empty_bundle(&entry.path);
        }
    }
    Ok(plan)
}

impl SystemIntegration for UnixIntegration {
    fn platform_name(&self) -> &'static str {
        std::env::consts::OS
    }

    fn register_context_menu(&self, options: &ContextMenuOptions, dry: bool) -> Result<ChangePlan> {
        user_scope(options.machine_wide)?;
        update_menu(&menu_root()?, &executable()?, options, dry)
    }
    fn unregister_context_menu(&self, machine: bool, dry: bool) -> Result<ChangePlan> {
        self.register_context_menu(
            &ContextMenuOptions {
                actions: Vec::new(),
                sync_visibility: true,
                machine_wide: machine,
                ..Default::default()
            },
            dry,
        )
    }
    fn context_menu_registered(&self) -> Result<bool> {
        let root = menu_root()?;
        let exe = executable()?;
        Ok(ShellAction::ALL.iter().any(|&a| {
            let entries = menu_entries(&root, &exe, a);
            !entries.is_empty() && entries.iter().all(|e| e.owned().unwrap_or(false))
        }))
    }
    fn register_file_associations(
        &self,
        assocs: &[FileAssociation],
        machine: bool,
        dry: bool,
    ) -> Result<ChangePlan> {
        user_scope(machine)?;
        if assocs.iter().any(|a| a.become_default) {
            return Err(PlatformError::invalid_input(
                "请在文件管理器的打开方式中选择默认应用",
            ));
        }
        let exts = assocs
            .iter()
            .map(|a| a.extension.clone())
            .collect::<Vec<_>>();
        associations(&exts, true, dry)
    }
    fn unregister_file_associations(
        &self,
        exts: &[String],
        machine: bool,
        dry: bool,
    ) -> Result<ChangePlan> {
        user_scope(machine)?;
        associations(exts, false, dry)
    }
    fn file_association_registered(&self, ext: &str) -> Result<bool> {
        let ext = FileAssociation::from_extension(ext, false)?.extension;
        Ok(registered_extensions()?.contains(&ext))
    }
    fn register_uninstall_entry(&self, _: &UninstallRegistration, _: bool) -> Result<ChangePlan> {
        Err(PlatformError::unsupported_platform(
            "请通过系统包管理器或应用程序目录管理安装",
        ))
    }
    fn unregister_uninstall_entry(&self, machine: bool, _: bool) -> Result<ChangePlan> {
        user_scope(machine)?;
        Ok(ChangePlan::new("无单独的卸载注册项"))
    }
}

pub fn registered_extensions() -> Result<Vec<String>> {
    #[cfg(target_os = "linux")]
    return linux::registered(&linux::launcher()?, linux::installed());
    #[cfg(not(target_os = "linux"))]
    Ok(if executable()?.ends_with("Contents/MacOS/mzip-ui") {
        default_archive_extensions()
    } else {
        Vec::new()
    })
}

fn associations(exts: &[String], add: bool, dry: bool) -> Result<ChangePlan> {
    let exts = exts
        .iter()
        .map(|s| FileAssociation::from_extension(s, false).map(|a| a.extension))
        .collect::<Result<Vec<_>>>()?;
    #[cfg(target_os = "linux")]
    return linux::associate(
        &linux::launcher()?,
        linux::installed(),
        &executable()?,
        &exts,
        add,
        dry,
    );
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (exts, add, dry);
        let mut plan = ChangePlan::new("Finder 文件关联");
        plan.note("文件类型由 mzip.app 声明。可在 Finder 的「显示简介 → 打开方式」中管理，移除应用后由系统取消注册。");
        Ok(plan)
    }
}
