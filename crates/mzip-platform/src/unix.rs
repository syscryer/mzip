//! 非 Windows 平台的占位实现（macOS / Linux 集成后续按产品方案接入：
//! Launch Services、Finder 服务与 `.desktop` / MIME）。

use std::env::consts::OS;

use crate::error::PlatformError;
use crate::integration::{
    ContextMenuOptions, FileAssociation, SystemIntegration, UninstallRegistration,
};
use crate::plan::ChangePlan;

/// macOS / Linux 占位实现：所有集成能力返回 [`PlatformError::UnsupportedPlatform`]。
#[derive(Debug, Default)]
pub struct UnixIntegration;

static INSTANCE: UnixIntegration = UnixIntegration;

pub(crate) fn instance() -> &'static UnixIntegration {
    &INSTANCE
}

fn unsupported(feature: &str) -> PlatformError {
    PlatformError::unsupported_platform(feature)
}

impl SystemIntegration for UnixIntegration {
    fn platform_name(&self) -> &'static str {
        OS
    }

    fn register_context_menu(
        &self,
        _options: &ContextMenuOptions,
        _dry_run: bool,
    ) -> Result<ChangePlan, PlatformError> {
        Err(unsupported("右键菜单注册"))
    }

    fn unregister_context_menu(
        &self,
        _machine_wide: bool,
        _dry_run: bool,
    ) -> Result<ChangePlan, PlatformError> {
        Err(unsupported("右键菜单注销"))
    }

    fn register_file_associations(
        &self,
        _associations: &[FileAssociation],
        _machine_wide: bool,
        _dry_run: bool,
    ) -> Result<ChangePlan, PlatformError> {
        Err(unsupported("文件关联注册"))
    }

    fn unregister_file_associations(
        &self,
        _extensions: &[String],
        _machine_wide: bool,
        _dry_run: bool,
    ) -> Result<ChangePlan, PlatformError> {
        Err(unsupported("文件关联注销"))
    }

    fn register_uninstall_entry(
        &self,
        _registration: &UninstallRegistration,
        _dry_run: bool,
    ) -> Result<ChangePlan, PlatformError> {
        Err(unsupported("卸载项注册"))
    }

    fn unregister_uninstall_entry(
        &self,
        _machine_wide: bool,
        _dry_run: bool,
    ) -> Result<ChangePlan, PlatformError> {
        Err(unsupported("卸载项注销"))
    }

    fn context_menu_registered(&self) -> Result<bool, PlatformError> {
        Err(unsupported("集成状态查询"))
    }

    fn file_association_registered(&self, _extension: &str) -> Result<bool, PlatformError> {
        Err(unsupported("集成状态查询"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_operations_are_unsupported() {
        assert!(matches!(
            INSTANCE.register_context_menu(&ContextMenuOptions::default(), true),
            Err(PlatformError::UnsupportedPlatform { .. })
        ));
        assert!(matches!(
            INSTANCE.context_menu_registered(),
            Err(PlatformError::UnsupportedPlatform { .. })
        ));
    }
}
