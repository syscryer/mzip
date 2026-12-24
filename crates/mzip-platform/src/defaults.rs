//! 文件关联由 Win32 `RegisteredApplications` 注册，稀疏包只负责菜单。
/// 打开系统「默认应用」设置页（带 mzip 直达参数时直达本应用页）。
///
/// # Errors
/// Shell 启动设置页失败（shell 拒绝或系统不支持）。
pub fn open_default_apps_settings() -> Result<(), crate::PlatformError> {
    launch_settings_uri(settings_uri())
}

fn settings_uri() -> &'static str {
    #[cfg(windows)]
    {
        use winreg::{
            RegKey,
            enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
        };
        for (hive, uri) in [
            (
                HKEY_CURRENT_USER,
                "ms-settings:defaultapps?registeredAppUser=mzip",
            ),
            (
                HKEY_LOCAL_MACHINE,
                "ms-settings:defaultapps?registeredAppMachine=mzip",
            ),
        ] {
            if RegKey::predef(hive)
                .open_subkey(r"Software\RegisteredApplications")
                .and_then(|k| k.get_value::<String, _>("mzip"))
                .is_ok()
            {
                return uri;
            }
        }
    }
    "ms-settings:defaultapps"
}

/// 当前可用的应用 AUMID（包身份 → 注册表 PFN 兜底）。
#[must_use]
pub fn application_user_model_id() -> Option<String> {
    aumid()
}

fn aumid() -> Option<String> {
    #[cfg(windows)]
    {
        identity_aumid().or_else(registered_pfn_aumid)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// 当前进程的包身份 AUMID（`mzip.Explorer_xxx!mzip`）。
#[cfg(windows)]
fn identity_aumid() -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows_sys::Win32::Storage::Packaging::Appx::GetCurrentApplicationUserModelId;

    // SAFETY: 出参缓冲按 API 两段式协议提供（先探长度再取值）。
    #[allow(unsafe_code)] // windows-sys 绑定所需；workspace 对 unsafe 保持 warn 级
    let query = |capacity: u32, buffer: *mut u16| unsafe {
        let mut length = capacity;
        GetCurrentApplicationUserModelId(std::ptr::addr_of_mut!(length), buffer)
    };
    let length = 0_u32;
    let status = query(0, std::ptr::null_mut());
    if status != ERROR_INSUFFICIENT_BUFFER || length == 0 {
        return None;
    }
    let mut buffer = vec![0_u16; length as usize];
    let status = query(length, buffer.as_mut_ptr());
    if status != 0 {
        return None;
    }
    let text = String::from_utf16_lossy(
        &buffer[..buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len())],
    );
    (!text.is_empty()).then_some(text)
}

/// 注册脚本（installer/explorer/package.ps1）写入的 PFN 兜底：
/// `HKCU\Software\mzip\explorer\PFN` → `<PFN>!mzip`。
#[cfg(windows)]
fn registered_pfn_aumid() -> Option<String> {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};

    let root = RegKey::predef(HKEY_CURRENT_USER);
    let key = root
        .open_subkey_with_flags(r"Software\mzip\explorer", KEY_READ)
        .ok()?;
    let pfn: String = key.get_value("PFN").ok()?;
    (!pfn.is_empty()).then(|| format!("{pfn}!mzip"))
}

/// 用 shell 的「打开」动词启动 ms-settings 深链。
#[cfg(windows)]
fn launch_settings_uri(uri: &str) -> Result<(), crate::PlatformError> {
    use std::os::windows::ffi::OsStrExt as _;

    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide: Vec<u16> = std::ffi::OsStr::new(uri)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let verb: Vec<u16> = "open\0".encode_utf16().collect();
    // SAFETY: ShellExecuteW 只读取传入缓冲；两串均为 NUL 结尾宽串。
    #[allow(unsafe_code)] // windows-sys 绑定所需；边界收敛在本函数内
    let opened = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            wide.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW 返回值 > 32 表示成功。
    if opened as isize > 32 {
        Ok(())
    } else {
        Err(crate::PlatformError::invalid_input(format!(
            "无法打开系统设置页：{uri}"
        )))
    }
}

#[cfg(not(windows))]
fn launch_settings_uri(uri: &str) -> Result<(), crate::PlatformError> {
    Err(crate::PlatformError::invalid_input(format!(
        "当前平台不支持默认应用设置页：{uri}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_apps_settings_uri_is_wellformed() {
        // 无身份环境下也能给出合法深链（总页兜底）
        let uri = settings_uri();
        assert!(uri.starts_with("ms-settings:defaultapps"));
    }
}
