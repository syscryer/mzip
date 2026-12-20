//! Windows 资源管理器文件拖出。Shell 数据对象保留系统的 Unicode 路径与多选语义。
#![allow(unsafe_code)]

use std::path::PathBuf;
use windows::Win32::{
    Foundation::HWND,
    System::{
        Com::{CoTaskMemFree, IDataObject},
        Ole::DROPEFFECT_COPY,
    },
    UI::{
        Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, VK_LBUTTON},
        Shell::{
            BHID_DataObject, Common::ITEMIDLIST, SHCreateShellItemArrayFromIDLists, SHDoDragDrop,
            SHParseDisplayName,
        },
    },
};
use windows::core::{HSTRING, Result};

use crate::windows::Ole;

struct Pidl(*mut ITEMIDLIST);
impl Drop for Pidl {
    fn drop(&mut self) {
        // SAFETY: 仅由 SHParseDisplayName 成功后创建，拥有此任务分配器指针。
        unsafe { CoTaskMemFree(Some(self.0.cast())) }
    }
}

fn data_object(paths: &[PathBuf]) -> Result<IDataObject> {
    let mut ids = Vec::with_capacity(paths.len());
    for path in paths {
        let name = HSTRING::from(path.as_os_str());
        let mut id = std::ptr::null_mut();
        // SAFETY: 名称在调用期间有效，成功返回的 PIDL 由 ids 持有。
        unsafe { SHParseDisplayName(&name, None, &raw mut id, 0, None)? };
        ids.push(Pidl(id));
    }
    let raw: Vec<_> = ids.iter().map(|p| p.0.cast_const()).collect();
    // SAFETY: 所有 PIDL 在创建数组时有效，返回的 COM 对象独立持有引用。
    unsafe {
        let items = SHCreateShellItemArrayFromIDLists(&raw)?;
        items.BindToHandler(None, &BHID_DataObject)
    }
}

/// 鼠标松开时返回 None，在窗口内返回 Some(false)，移出后返回 Some(true)。
#[must_use]
pub fn outside(hwnd: isize) -> Option<bool> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect};
    let mut rect = windows_sys::Win32::Foundation::RECT::default();
    let mut point = windows_sys::Win32::Foundation::POINT::default();
    // SAFETY: 仅查询系统状态，输出结构在栈上有效。
    unsafe {
        if GetAsyncKeyState(i32::from(VK_LBUTTON.0)) >= 0
            || GetWindowRect(hwnd as *mut _, &raw mut rect) == 0
            || GetCursorPos(&raw mut point) == 0
        {
            return None;
        }
    }
    Some(!(rect.left..rect.right).contains(&point.x) || !(rect.top..rect.bottom).contains(&point.y))
}

/// 仅在窗口线程且鼠标仍按下时开始系统复制。取消返回 false。
///
/// # Errors
/// OLE 初始化、创建 Shell 数据对象或系统拖放调用失败时返回错误。
pub fn copy_files(hwnd: isize, paths: &[PathBuf]) -> Result<bool> {
    if paths.is_empty() || outside(hwnd) != Some(true) {
        return Ok(false);
    }
    let _ole = Ole::init()?;
    let object = data_object(paths)?;
    if outside(hwnd) != Some(true) {
        return Ok(false);
    }
    // SAFETY: 在源窗口所属 STA 内调用，Shell 提供默认 IDropSource。
    // 释放原窗口捕获，让 OLE 在拖拽期间接管指针。
    unsafe {
        let _ = ReleaseCapture();
        let effect = SHDoDragDrop(Some(HWND(hwnd as *mut _)), &object, None, DROPEFFECT_COPY)?;
        Ok(effect == DROPEFFECT_COPY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shell_accepts_unicode_multi_selection() {
        use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
        let root = tempfile::tempdir().unwrap();
        let paths = [root.path().join("文 件.txt"), root.path().join("目录")];
        std::fs::write(&paths[0], b"abc").unwrap();
        std::fs::create_dir(&paths[1]).unwrap();
        let _ole = Ole::init().unwrap();
        let nested = paths[1].join("子项.txt");
        std::fs::write(&nested, b"def").unwrap();
        let across_dirs = [paths[0].clone(), nested];
        for selection in [&paths, &across_dirs] {
            let object = data_object(selection).unwrap();
            let format = FORMATETC {
                cfFormat: 15,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            };
            // SAFETY: 只检查数据对象是否向文件接收端提供 CF_HDROP，不发起桌面交互。
            assert!(unsafe { object.QueryGetData(&raw const format) }.is_ok());
        }
    }
}
