//! Windows 系统集成。
//!
//! [`plan`] 是纯函数的计划生成器：不访问注册表，可在任意平台编译、
//! 测试并被安装器复用；[`WindowsIntegration`]（真实接入骨架）只在
//! Windows 目标编译。系统集成只放在本模块，不污染跨平台核心。

pub mod plan;

#[cfg(windows)]
pub(crate) use ole::Ole;

/// Shell 操作需要在调用线程初始化 COM。守卫不能跨线程移动。
#[cfg(windows)]
#[allow(unsafe_code)]
mod ole {
    use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};

    pub(crate) struct Ole(std::marker::PhantomData<std::rc::Rc<()>>);
    impl Ole {
        pub(crate) fn init() -> windows::core::Result<Self> {
            // SAFETY: 成功时（含 S_FALSE）在同一线程通过 Drop 平衡调用。
            unsafe { OleInitialize(None)? };
            Ok(Self(std::marker::PhantomData))
        }
    }
    impl Drop for Ole {
        fn drop(&mut self) {
            unsafe { OleUninitialize() }
        }
    }
}

#[cfg(windows)]
mod integration;

#[cfg(windows)]
pub use integration::WindowsIntegration;

/// Windows 实现的单例入口，供 [`crate::current`] 使用。
#[cfg(windows)]
pub(crate) fn instance() -> &'static WindowsIntegration {
    &integration::INSTANCE
}
