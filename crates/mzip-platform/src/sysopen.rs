//! 「系统打开」：把本地文件交给操作系统按文件关联打开。
//!
//! 用途是预览压缩包内条目（P0-2）：条目先由 mzip 自己的引擎解到本地
//! 临时目录，再经本模块交给系统 shell —— 与在资源管理器中双击该文件
//! 等价。这不违反“不启动外部压缩程序”的产品边界：解压始终由内建
//! 引擎完成，系统只是按关联挑选默认查看程序。

use std::path::Path;

/// 在系统文件管理器中定位 `path`（资源管理器中“打开所在文件夹”选中该
/// 文件的效果；目录则选中它本身）。
///
/// # Errors
/// - 路径不存在；
/// - 系统调用失败（Windows：`ShellExecuteW` 返回错误码；
///   macOS / Linux：`open` / `xdg-open` 启动失败）。
pub fn reveal_in_explorer(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("找不到 {}", path.display()));
    }
    platform_reveal(path)
}

/// 用系统默认关联程序打开 `path`（等价于资源管理器双击）。
///
/// 仅做“打开文件”一件事，不涉及任何压缩逻辑；路径不存在时直接返回
/// 可读错误，不去触系统调用。
///
/// # Errors
/// - 文件不存在或不是普通文件；
/// - 系统调用失败（Windows：`ShellExecuteW` 返回错误码；
///   macOS / Linux：`open` / `xdg-open` 启动失败）。
///
/// 错误统一映射为面向用户的中文说明。
pub fn open_path_with_system_app(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err(format!("文件不存在或已被移动：{}", path.display()));
    }
    platform_open(path)
}

/// 在系统文件管理器打开解压完成的目录。
///
/// # Errors
/// 目标非目录或无法启动文件管理器时返回错误。
pub fn open_directory(path: &Path) -> Result<(), String> {
    if !path.is_dir() {
        return Err(format!("目录不存在：{}", path.display()));
    }
    platform_open(path)
}

/// Windows：`ShellExecuteW` 走 shell 的「打开」动词（按文件关联选择程序）。
#[cfg(windows)]
#[allow(unsafe_code)] // windows-sys 绑定是 unsafe 外部函数，边界收敛在本函数内
fn platform_open(path: &Path) -> Result<(), String> {
    // 无属主窗口；动词「open」；无参数、无工作目录；正常显示。
    shell_execute("open", path, None)
}

/// Windows：`explorer.exe /select,<path>` 在资源管理器中定位并选中目标。
///
/// 参数经 `ShellExecuteW` 的 `lpParameters` 原样传递，不经过命令行分词，
/// 因此路径含空格 / 逗号也不会被切错。
#[cfg(windows)]
#[allow(unsafe_code)] // windows-sys 绑定是 unsafe 外部函数，边界收敛在本函数内
fn platform_reveal(path: &Path) -> Result<(), String> {
    use std::ffi::OsString;

    let mut params = OsString::from("/select,");
    params.push(path.as_os_str());
    // 文件位置「系统盘:\Windows\explorer.exe」固定，直接按名字启动即可。
    shell_execute("open", Path::new("explorer.exe"), Some(&params))
}

/// `ShellExecuteW` 薄封装：`params` 为 `None` 时传空参数。
/// 返回值 > 32 表示成功，≤ 32 是 `SE_ERR` 系列错误码。
#[cfg(windows)]
#[allow(unsafe_code)] // windows-sys 绑定是 unsafe 外部函数，边界收敛在本函数内
fn shell_execute(verb: &str, file: &Path, params: Option<&std::ffi::OsStr>) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain(std::iter::once(0)).collect()
    }
    let verb = wide(OsStr::new(verb));
    let file_wide = wide(file.as_os_str());
    let params = params.map_or_else(Vec::new, wide);
    let params_ptr = if params.is_empty() {
        std::ptr::null()
    } else {
        params.as_ptr()
    };
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file_wide.as_ptr(),
            params_ptr,
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // HINSTANCE 按约定当整数错误码比较（> 32 成功）。
    let code = result as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(format!("系统未能打开 {}（错误码 {code}）", file.display()))
    }
}

/// macOS：`open` 命令走 Launch Services。
#[cfg(target_os = "macos")]
fn platform_open(path: &Path) -> Result<(), String> {
    run_opener("open", path)
}

/// Linux / 其他 Unix：`xdg-open` 按桌面环境默认应用打开。
#[cfg(all(unix, not(target_os = "macos")))]
fn platform_open(path: &Path) -> Result<(), String> {
    run_opener("xdg-open", path)
}

/// macOS：`open -R` 在 Finder 中定位并选中目标。
#[cfg(target_os = "macos")]
fn platform_reveal(path: &Path) -> Result<(), String> {
    match std::process::Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn()
    {
        Ok(_) => Ok(()),
        Err(err) => Err(format!("打开 {} 失败：{err}", path.display())),
    }
}

/// Linux / 其他 Unix：没有「选中文件」的通用协议，退化为打开所在目录。
#[cfg(all(unix, not(target_os = "macos")))]
fn platform_reveal(path: &Path) -> Result<(), String> {
    let dir = path.parent().unwrap_or(path);
    run_opener("xdg-open", dir)
}

/// 启动系统打开命令；spawn 成功即视为已交给系统（不等待程序退出，
/// 避免预览程序长时间驻留阻塞 UI）。
#[cfg(unix)]
fn run_opener(program: &str, path: &Path) -> Result<(), String> {
    match std::process::Command::new(program).arg(path).spawn() {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "系统缺少 {program} 命令，无法打开 {}",
            path.display()
        )),
        Err(err) => Err(format!("打开 {} 失败：{err}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_is_rejected_before_touching_the_system() {
        let err = open_path_with_system_app(Path::new("Z:/mzip-不存在的预览文件.txt"))
            .expect_err("不存在的文件应直接报错");
        assert!(err.contains("不存在"), "错误应为可读中文说明：{err}");
    }

    #[test]
    fn missing_target_is_rejected_before_revealing() {
        let err = reveal_in_explorer(Path::new("Z:/mzip-不存在的预览文件.txt"))
            .expect_err("不存在的文件应直接报错");
        assert!(err.contains("找不到"), "错误应为可读中文说明：{err}");
    }
}
