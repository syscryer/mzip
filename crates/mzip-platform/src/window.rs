//! 桌面窗口材质和系统强调色。

/// Windows 版本和用户的透明效果开关决定是否允许系统背景。
#[must_use]
pub fn backdrop_support() -> (bool, bool) {
    #[cfg(windows)]
    {
        use winreg::{
            RegKey,
            enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
        };
        let build = RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
            .and_then(|key| key.get_value::<String, _>("CurrentBuildNumber"))
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or_default();
        let enabled = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
            .and_then(|key| key.get_value::<u32, _>("EnableTransparency"))
            .unwrap_or(1)
            != 0;
        (enabled && build >= 22621, enabled && build >= 17763)
    }
    #[cfg(not(windows))]
    (false, false)
}

#[must_use]
pub fn accent_rgb() -> u32 {
    #[cfg(windows)]
    if let Ok(color) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\DWM")
        .and_then(|key| key.get_value::<u32, _>("ColorizationColor"))
    {
        return color & 0x00ff_ffff;
    }
    0x0000_78d4
}

/// 切换材质前清除 DWM 原有的 Mica 图层，并同步明暗模式。
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn prepare_backdrop(hwnd: isize, dark: bool) {
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
    };
    for (attr, value) in [
        (DWMWA_SYSTEMBACKDROP_TYPE, 1_i32),
        (DWMWA_USE_IMMERSIVE_DARK_MODE, i32::from(dark)),
    ] {
        // SAFETY: DWM only reads the stack-local DWORD during this call. Invalid handles return HRESULT.
        unsafe {
            DwmSetWindowAttribute(
                hwnd as _,
                u32::try_from(attr).unwrap_or_default(),
                std::ptr::from_ref(&value).cast(),
                4,
            );
        }
    }
}
