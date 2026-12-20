//! `IExplorerCommand` COM 实现（Windows 11 新版右键菜单，任务清单 P3-5）。
//!
//! 一个根命令「mzip ▸」+ 七个动作子命令；每次回调都会带上选中集
//! （`IShellItemArray`），子命令按 [`crate::menu`] 的纯逻辑动态决定
//! 可见性、标题与参数。点击后启动本 DLL 同目录的 `mzip-ui.exe`（GUI，
//! 进度在界面内显示，绝不出现 cmd 窗口）。
//!
//! 注册经稀疏 MSIX 包（`installer/explorer/mzip.appxmanifest`）：
//! `com:SurrogateServer` 声明本 DLL（宿主为 dllhost 代理进程），
//! `desktop4:FileExplorerContextMenus` 把 CLSID 挂到 `*` 与 `Directory`。

// COM 服务端边界：DllGetClassObject 出参与接口方法的指针参数必须用裸指针；
// implement 宏生成的桩代码含裸指针借用、内联与未文档化 unsafe，
// EXPCMDSTATE/EXPCMDFLAGS 按文档是非负位标志，统一豁免相关 lint。
#![allow(unsafe_code)]
#![allow(
    clippy::borrow_as_ptr,
    clippy::undocumented_unsafe_blocks,
    clippy::ref_as_ptr,
    clippy::inline_always,
    clippy::cast_sign_loss
)]

use std::ffi::c_void;
use std::path::PathBuf;
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Foundation::{
    E_FAIL, E_NOTIMPL, E_OUTOFMEMORY, E_POINTER, HMODULE, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{
    CoTaskMemAlloc, CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl,
};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows::Win32::UI::Shell::{
    ECF_DEFAULT, ECS_ENABLED, ECS_HIDDEN, IEnumExplorerCommand, IEnumExplorerCommand_Impl,
    IExplorerCommand, IExplorerCommand_Impl, IShellItemArray, SIGDN_DESKTOPABSOLUTEPARSING,
};
use windows::core::{BOOL, GUID, IUnknown, Interface, PCWSTR, PWSTR, Ref, Result, implement};

use crate::menu::{self, Action};

/// 调用跟踪（设置环境变量 `MZIP_EXPLORER_TRACE=1` 时写入临时目录），排查菜单构建问题用。
fn trace(note: &str) {
    use std::io::Write as _;
    if std::env::var_os("MZIP_EXPLORER_TRACE").is_none() {
        return;
    }
    let path = std::env::temp_dir().join("mzip-explorer-trace.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "[{:.3}s] {note}", trace_seconds());
    }
}

fn trace_seconds() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() % 100_000.0)
}

/// 稀疏包清单中 Verb 引用的 CLSID（installer/explorer/mzip.appxmanifest）。
pub const CLSID_MZIP_EXPLORER: GUID = GUID::from_u128(0x6d5a_4950_0001_4c6d_8da5_3f2e_7b9c_10a1);

/// 根命令（级联父项）的规范名。
const CANONICAL_ROOT: GUID = GUID::from_u128(0x6d5a_4950_1001_4c6d_8da5_3f2e_7b9c_10a1);
/// 各动作子命令的规范名（按 [`Action::ALL`] 顺序）。
const CANONICAL_ACTIONS: [GUID; 9] = [
    GUID::from_u128(0x6d5a_4950_1101_4c6d_8da5_3f2e_7b9c_10a1),
    GUID::from_u128(0x6d5a_4950_1102_4c6d_8da5_3f2e_7b9c_10a1),
    GUID::from_u128(0x6d5a_4950_1103_4c6d_8da5_3f2e_7b9c_10a1),
    GUID::from_u128(0x6d5a_4950_1104_4c6d_8da5_3f2e_7b9c_10a1),
    GUID::from_u128(0x6d5a_4950_1105_4c6d_8da5_3f2e_7b9c_10a1),
    GUID::from_u128(0x6d5a_4950_1106_4c6d_8da5_3f2e_7b9c_10a1),
    GUID::from_u128(0x6d5a_4950_1107_4c6d_8da5_3f2e_7b9c_10a1),
    GUID::from_u128(0x6d5a_4950_1108_4c6d_8da5_3f2e_7b9c_10a1),
    GUID::from_u128(0x6d5a_4950_1109_4c6d_8da5_3f2e_7b9c_10a1),
];

fn canonical_for(action: Action) -> GUID {
    // ALL 与 CANONICAL_ACTIONS 顺序一一对应。
    Action::ALL
        .iter()
        .position(|candidate| *candidate == action)
        .and_then(|index| CANONICAL_ACTIONS.get(index).copied())
        .unwrap_or(CANONICAL_ROOT)
}

/// 分配调用方以 `CoTaskMemFree` 释放的字符串。
fn alloc_pwstr(text: &str) -> Result<PWSTR> {
    let mut wide = text.encode_utf16().collect::<Vec<_>>();
    wide.push(0);
    unsafe {
        let buffer = CoTaskMemAlloc(wide.len() * std::mem::size_of::<u16>()).cast::<u16>();
        if buffer.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        ptr::copy_nonoverlapping(wide.as_ptr(), buffer, wide.len());
        Ok(PWSTR(buffer))
    }
}

/// 从选中集取出全部绝对路径（`SIGDN_DESKTOPABSOLUTEPARSING` 口径）。
fn selection_paths(items: Option<&IShellItemArray>) -> Vec<PathBuf> {
    let Some(items) = items else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    let Ok(count) = (unsafe { items.GetCount() }) else {
        return paths;
    };
    for index in 0..count {
        let Ok(item) = (unsafe { items.GetItemAt(index) }) else {
            continue;
        };
        let Ok(name) = (unsafe { item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) }) else {
            continue;
        };
        let text = unsafe { PCWSTR::from_raw(name.as_ptr()).to_string() }.unwrap_or_default();
        unsafe { CoTaskMemFree(Some(name.as_ptr().cast())) };
        paths.push(PathBuf::from(text));
    }
    paths
}

/// 回调参数里的选中集（可能为空引用）转成路径列表。
fn selection_of(items: &Ref<'_, IShellItemArray>) -> Vec<PathBuf> {
    items
        .ok()
        .map(|array| selection_paths(Some(array)))
        .unwrap_or_default()
}

/// 本 DLL 所在目录。
fn module_dir() -> Option<PathBuf> {
    extern "system" fn anchor() {}
    unsafe {
        let mut module = HMODULE::default();
        let flags =
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        let anchor: extern "system" fn() = anchor;
        let address = PCWSTR::from_raw((anchor as *const ()).cast());
        if GetModuleHandleExW(flags, address, std::ptr::addr_of_mut!(module)).is_err() {
            return None;
        }
        let mut buffer = [0u16; 1024];
        let len = GetModuleFileNameW(Some(module), &mut buffer) as usize;
        if len == 0 || len >= buffer.len() {
            return None;
        }
        let path = String::from_utf16_lossy(&buffer[..len]);
        PathBuf::from(path).parent().map(PathBuf::from)
    }
}

/// 本 DLL 同目录的 `mzip-ui.exe`（GUI 程序，进度在界面内显示，
/// 任何情况下不会出现 cmd 窗口）。
fn sibling_ui_exe() -> Option<PathBuf> {
    module_dir().map(|dir| dir.join("mzip-ui.exe"))
}

/// 启动 `mzip-ui.exe` 执行动作；失败时返回错误 HRESULT。
fn invoke_mzip(action: Action, items: &[PathBuf]) -> Result<()> {
    let Some(args) = menu::args_for(action, items) else {
        return Ok(());
    };
    let Some(exe) = sibling_ui_exe() else {
        return Err(E_FAIL.into());
    };
    Command::new(&exe)
        .args(&args)
        .spawn()
        .map(|_| ())
        .map_err(|source| {
            eprintln!("mzip-explorer: 启动界面失败 {}：{source}", exe.display());
            E_FAIL.into()
        })
}

/// 图标引用：本 DLL 内嵌品牌图标（`RT_GROUP_ICON` 资源，DLL 内唯一图标，
/// 正数索引起按枚举序取第一个）。产物名沿用 cargo 规范化的 `mzip_explorer.dll`。
fn icon_reference() -> String {
    module_dir().map_or_else(
        || "mzip_explorer.dll,0".to_owned(),
        |dir| format!("{},0", dir.join("mzip_explorer.dll").display()),
    )
}

#[implement(IExplorerCommand)]
struct MzipRootCommand;

impl IExplorerCommand_Impl for MzipRootCommand_Impl {
    fn GetTitle(&self, _items: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        trace("root GetTitle");
        alloc_pwstr("mzip")
    }

    fn GetIcon(&self, _items: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        trace(&format!("root GetIcon → {}", icon_reference()));
        alloc_pwstr(&icon_reference())
    }

    fn GetToolTip(&self, _items: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        alloc_pwstr("mzip 压缩工具")
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(CANONICAL_ROOT)
    }

    fn GetState(&self, items: Ref<'_, IShellItemArray>, _ok_to_be_slow: BOOL) -> Result<u32> {
        let selection = selection_of(&items);
        trace(&format!("root GetState items={selection:?}"));
        let visible = mzip_platform::config::load().visible_actions();
        Ok(if menu::applicable_actions(&selection)
            .iter()
            .any(|a| visible.contains(a))
        {
            ECS_ENABLED.0
        } else {
            ECS_HIDDEN.0
        } as u32)
    }

    fn Invoke(&self, _items: Ref<'_, IShellItemArray>, _ctx: Ref<'_, IBindCtx>) -> Result<()> {
        trace("root Invoke");
        Ok(())
    }

    fn GetFlags(&self) -> Result<u32> {
        // Win11 新版菜单宿主按此标志决定是否构建级联并调用 EnumSubCommands。
        trace("root GetFlags");
        Ok(windows::Win32::UI::Shell::ECF_HASSUBCOMMANDS.0 as u32)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        trace("root EnumSubCommands");
        Ok(MzipActionEnumerator {
            actions: mzip_platform::config::load().visible_actions(),
            cursor: AtomicUsize::new(0),
        }
        .into())
    }
}

#[implement(IExplorerCommand)]
struct MzipActionCommand {
    action: Action,
}

impl IExplorerCommand_Impl for MzipActionCommand_Impl {
    fn GetTitle(&self, items: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        let text = menu::title_for(self.action, &selection_of(&items));
        alloc_pwstr(&text)
    }

    fn GetIcon(&self, _items: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        alloc_pwstr(&icon_reference())
    }

    fn GetToolTip(&self, _items: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        alloc_pwstr(menu::tooltip_for(self.action))
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(canonical_for(self.action))
    }

    fn GetState(&self, items: Ref<'_, IShellItemArray>, _ok_to_be_slow: BOOL) -> Result<u32> {
        let selection = selection_of(&items);
        trace(&format!(
            "child {:?} GetState items={selection:?}",
            self.action
        ));
        Ok(if menu::applies(self.action, &selection) {
            ECS_ENABLED.0
        } else {
            ECS_HIDDEN.0
        } as u32)
    }

    fn Invoke(&self, items: Ref<'_, IShellItemArray>, _ctx: Ref<'_, IBindCtx>) -> Result<()> {
        trace(&format!("child {:?} Invoke", self.action));
        invoke_mzip(self.action, &selection_of(&items))
    }

    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_DEFAULT.0 as u32)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        // 动作命令没有二级子菜单。
        Err(E_NOTIMPL.into())
    }
}

#[implement(IEnumExplorerCommand)]
struct MzipActionEnumerator {
    actions: Vec<Action>,
    cursor: AtomicUsize,
}

impl MzipActionEnumerator_Impl {
    fn take(&self) -> Option<Action> {
        let mut current = self.cursor.load(Ordering::Relaxed);
        loop {
            let action = self.actions.get(current).copied()?;
            match self.cursor.compare_exchange_weak(
                current,
                current + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(action),
                Err(actual) => current = actual,
            }
        }
    }
}

impl IEnumExplorerCommand_Impl for MzipActionEnumerator_Impl {
    fn Next(
        &self,
        celt: u32,
        commands: *mut Option<IExplorerCommand>,
        fetched: *mut u32,
    ) -> windows::core::HRESULT {
        trace(&format!("enum Next celt={celt}"));
        if commands.is_null() {
            return E_POINTER;
        }
        let mut count = 0u32;
        while count < celt {
            let Some(action) = self.take() else {
                break;
            };
            unsafe {
                *commands.add(count as usize) = Some(MzipActionCommand { action }.into());
            }
            count += 1;
        }
        if !fetched.is_null() {
            unsafe { *fetched = count };
        }
        if count < celt { S_FALSE } else { S_OK }
    }

    fn Skip(&self, celt: u32) -> Result<()> {
        for _ in 0..celt {
            if self.take().is_none() {
                break;
            }
        }
        Ok(())
    }

    fn Reset(&self) -> Result<()> {
        self.cursor.store(0, Ordering::Relaxed);
        Ok(())
    }

    fn Clone(&self) -> Result<IEnumExplorerCommand> {
        Ok(MzipActionEnumerator {
            actions: self.actions.clone(),
            cursor: AtomicUsize::new(self.cursor.load(Ordering::Relaxed)),
        }
        .into())
    }
}

#[implement(IClassFactory)]
struct MzipClassFactory;

impl IClassFactory_Impl for MzipClassFactory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<'_, IUnknown>,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> Result<()> {
        if ppv.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *ppv = ptr::null_mut() };
        if !outer.is_none() {
            return Err(windows::Win32::Foundation::CLASS_E_NOAGGREGATION.into());
        }
        let root: IExplorerCommand = MzipRootCommand.into();
        let unknown: IUnknown = root.into();
        unsafe { unknown.query(riid, ppv).ok() }
    }

    fn LockServer(&self, _lock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// COM 入口：只服务 [`CLSID_MZIP_EXPLORER`]，返回类工厂。
#[unsafe(no_mangle)]
extern "system" fn DllGetClassObject(
    class_id: *const GUID,
    interface_id: *const GUID,
    ppv: *mut *mut c_void,
) -> windows::core::HRESULT {
    unsafe {
        if ppv.is_null() || class_id.is_null() || interface_id.is_null() {
            return E_POINTER;
        }
        *ppv = ptr::null_mut();
        if *class_id != CLSID_MZIP_EXPLORER {
            return windows::Win32::Foundation::CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = MzipClassFactory.into();
        let unknown: IUnknown = factory.into();
        unknown.query(interface_id, ppv)
    }
}

/// Explorer 常驻加载本 DLL，不支持卸载。
#[unsafe(no_mangle)]
extern "system" fn DllCanUnloadNow() -> windows::core::HRESULT {
    S_FALSE
}
