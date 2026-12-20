//! 磁盘剩余空间查询（P2-13：对话框「剩余空间」提示）。
//!
//! Windows 用 `GetDiskFreeSpaceExW` 的"调用方可写字节"口径（含配额）；
//! 其他平台第一阶段返回 `None`（UI 侧不显示提示），P4 跨平台时补
//! `statvfs` / `statfs` 实现。

use std::path::Path;

/// `path` 所在磁盘的用户可用剩余字节数；无法确定返回 `None`。
///
/// `path` 允许不存在：向上取最近存在的祖先目录再查询
/// （新建压缩包的目标目录常常尚未创建）。
#[must_use]
pub fn free_bytes(path: &Path) -> Option<u64> {
    let mut current = path.to_path_buf();
    while !current.exists() {
        if !current.pop() {
            return None;
        }
    }
    free_bytes_of_existing(&current)
}

#[cfg(windows)]
fn free_bytes_of_existing(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    // 调用方可写字节（含用户配额限制），与资源管理器"剩余空间"口径一致
    let wide: Vec<u16> = dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_available: u64 = 0;
    // SAFETY: wide 以 NUL 结尾的合法宽字符串指针；出参为对齐的 u64 指针。
    // windows-sys 的静态链接 API 不涉及句柄生命周期。
    #[allow(unsafe_code)] // windows-sys 绑定所需；workspace 对 unsafe 保持 warn 级
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            std::ptr::addr_of_mut!(free_available),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free_available)
}

#[cfg(not(windows))]
fn free_bytes_of_existing(_dir: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_bytes_of_existing_dir_is_some_on_windows() {
        let current = std::env::current_dir().expect("工作目录可用");
        let free = free_bytes(&current);
        if cfg!(windows) {
            assert!(free.is_some(), "Windows 上应能取到剩余空间");
        }
    }

    #[test]
    fn free_bytes_walks_up_for_missing_path() {
        // 不存在的深层路径：向上找到存在的祖先后查询（Windows 有值，其他平台 None）
        let deep = std::env::temp_dir().join("mzip-not-exist-a/b/c");
        let _ = free_bytes(&deep);
    }
}
