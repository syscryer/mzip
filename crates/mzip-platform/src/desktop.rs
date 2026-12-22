//! 桌面目录解析：无参数启动的初始视图与「关闭最后一个标签」的回落视图。
//!
//! Windows 走已知文件夹 API（`SHGetKnownFolderPath` + `FOLDERID_Desktop`），
//! 正确跟随 `OneDrive` 等桌面重定向；解析失败时回落主目录下存在的
//! `Desktop` 子目录，再回落主目录本身。非 Windows
//! 使用系统用户目录（Linux 读取 XDG 用户目录设置）。

use std::path::PathBuf;

/// 当前用户的桌面目录；无法确定时返回 `None`（调用方回落演示视图）。
#[must_use]
pub fn desktop_dir() -> Option<PathBuf> {
    known_desktop()
        .or_else(home_desktop_fallback)
        .or_else(home_dir)
}

/// 已知文件夹口径的桌面目录（仅 Windows 有实现）。
#[cfg(windows)]
fn known_desktop() -> Option<PathBuf> {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Desktop)
}

/// 在初始化时解析一次，避免渲染或点击侧边栏时重复查询 Shell。
#[must_use]
pub fn sidebar_dirs(home: &std::path::Path) -> [PathBuf; 3] {
    let fallback = ["Downloads", "Documents", "Pictures"].map(|name| home.join(name));
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::{
            FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures,
        };
        let folders = [FOLDERID_Downloads, FOLDERID_Documents, FOLDERID_Pictures];
        std::array::from_fn(|i| known_folder(&folders[i]).unwrap_or_else(|| fallback[i].clone()))
    }
    #[cfg(not(windows))]
    {
        let dirs = [
            dirs::download_dir(),
            dirs::document_dir(),
            dirs::picture_dir(),
        ];
        std::array::from_fn(|i| {
            dirs[i]
                .clone()
                .filter(|p| p.is_dir())
                .unwrap_or_else(|| fallback[i].clone())
        })
    }
}

#[cfg(windows)]
fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath};

    let mut path_ptr: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: FOLDERID_Desktop 为已知 GUID 常量；KF_FLAG_DEFAULT 无需令牌
    // （null 句柄表示当前用户）；path_ptr 为出参。返回的字符串用后必须
    // CoTaskMemFree 释放。KNOWN_FOLDER_FLAG 是 i32 别名，绑定签名收 u32。
    #[allow(unsafe_code)] // windows-sys 绑定所需；workspace 对 unsafe 保持 warn 级
    let hr = unsafe {
        SHGetKnownFolderPath(
            id,
            KF_FLAG_DONT_VERIFY as u32,
            std::ptr::null_mut(),
            std::ptr::addr_of_mut!(path_ptr),
        )
    };
    if hr < 0 {
        return None;
    }
    // SAFETY: 成功时 path_ptr 指向 COM 分配、NUL 结尾的宽字符串；先按 NUL
    // 定长拷贝出 PathBuf 再释放，避免悬垂。长度探测有 NUL 兜底，不会
    // 无限迭代。
    #[allow(unsafe_code)] // windows-sys 绑定所需；workspace 对 unsafe 保持 warn 级
    #[allow(clippy::maybe_infinite_iter)]
    let wide = unsafe {
        let len = (0..).take_while(|&i| *path_ptr.add(i) != 0).count();
        let slice = std::slice::from_raw_parts(path_ptr, len);
        let path = PathBuf::from(OsString::from_wide(slice));
        CoTaskMemFree(path_ptr.cast());
        path
    };
    Some(wide)
}

#[cfg(not(windows))]
fn known_desktop() -> Option<PathBuf> {
    dirs::desktop_dir().filter(|p| p.is_dir())
}

/// 主目录下的 `Desktop` 子目录（存在才采用；覆盖 `OneDrive` 未重定向的常见布局）。
fn home_desktop_fallback() -> Option<PathBuf> {
    home_dir()
        .map(|home| home.join("Desktop"))
        .filter(|p| p.is_dir())
}

/// 用户主目录（Windows：`USERPROFILE`；其他平台：`HOME`）。
#[cfg(windows)]
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[cfg(not(windows))]
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_dir_resolves_to_existing_dir() {
        // 常规桌面布局（本机 / CI 均满足）：要么已知文件夹命中，要么回落链兜底
        if let Some(dir) = desktop_dir() {
            assert!(dir.is_dir(), "桌面目录应存在：{}", dir.display());
        }
    }

    #[test]
    fn home_desktop_fallback_matches_home_layout() {
        if let Some(home) = home_dir() {
            let fallback = home_desktop_fallback();
            if home.join("Desktop").is_dir() {
                assert_eq!(fallback.as_deref(), Some(home.join("Desktop").as_path()));
            } else {
                assert_none(fallback.as_ref());
            }
        }
    }

    fn assert_none(value: Option<&PathBuf>) {
        assert!(value.is_none(), "应为 None：{value:?}");
    }
}
