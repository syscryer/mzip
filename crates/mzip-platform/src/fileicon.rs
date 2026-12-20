//! 文件类型图标（Windows 系统注册的关联图标）。
//!
//! 压缩包内的文件不在磁盘上，无法对真实路径取图标；这里按**扩展名**向
//! shell 查询该文件类型注册的图标（`SHGetFileInfo` + `USEFILEATTRIBUTES`，
//! 传虚拟文件名 `x.<ext>`，不解压、不落盘），转成 RGBA8 位图供界面显示。
//!
//! 查询不到（非 Windows、shell 无响应）时返回 `None`，调用方回落到
//! `mzip-ui` 内置图标。

use std::path::Path;

/// 位图图标：RGBA8 像素（行优先，每像素 4 字节）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconBitmap {
    /// 宽（像素）。
    pub width: u32,
    /// 高（像素）。
    pub height: u32,
    /// RGBA8 数据，长度 = `width * height * 4`。
    pub pixels: Vec<u8>,
}

/// 取 `extension`（不带点，大小写不敏感）对应文件类型的系统图标位图。
///
/// 找不到返回 `None`（调用方回落内置图标）。
#[must_use]
pub fn file_type_icon(extension: &str) -> Option<IconBitmap> {
    #[cfg(windows)]
    {
        windows_impl::file_type_icon(extension)
    }
    #[cfg(not(windows))]
    {
        let _ = extension;
        None
    }
}

/// 按条目名取系统图标（取扩展名；目录或无扩展名返回 `None`）。
#[must_use]
pub fn entry_name_icon(name: &str) -> Option<IconBitmap> {
    let ext = Path::new(name).extension()?.to_str()?;
    if ext.is_empty() {
        return None;
    }
    file_type_icon(ext)
}

#[cfg(windows)]
mod windows_impl {
    use std::mem::size_of;

    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDIBits, GetObjectW, RGBQUAD,
    };
    use windows_sys::Win32::UI::Shell::{SHFILEINFOW, SHGFI_FLAGS, SHGFI_ICON, SHGetFileInfoW};
    use windows_sys::Win32::UI::WindowsAndMessaging::HICON;
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};

    use super::IconBitmap;

    /// `SHGFI_USEFILEATTRIBUTES`：把文件名当属性用，不访问磁盘。
    const SHGFI_USEFILEATTRIBUTES: SHGFI_FLAGS = 0x10;
    /// `SHGFI_LARGEICON`（值为 0）：取大图标（系统 `SM_CXICON`，通常 32px），
    /// 高 DPI 下 UI 缩放到列表尺寸仍清晰。
    const SHGFI_LARGEICON: SHGFI_FLAGS = 0;

    pub(super) fn file_type_icon(extension: &str) -> Option<IconBitmap> {
        let _ole = crate::windows::Ole::init().ok()?;
        // 虚拟文件名：`x.<ext>`（扩展名统一小写；shell 查询不区分大小写）
        let mut file_name: Vec<u16> = "x.".encode_utf16().collect();
        file_name.extend(extension.to_ascii_lowercase().encode_utf16());
        file_name.push(0);

        let flags = SHGFI_ICON | SHGFI_USEFILEATTRIBUTES | SHGFI_LARGEICON;
        // shell 冷缓存或并发查询可能返回空图标：重试两次（中间隔 20ms）
        for attempt in 0..3 {
            let mut info = SHFILEINFOW {
                hIcon: std::ptr::null_mut(),
                iIcon: 0,
                dwAttributes: 0,
                szDisplayName: [0; 260],
                szTypeName: [0; 80],
            };
            // SAFETY: 出参结构按 SHFILEINFOW 布局提供；文件名为 NUL 结尾宽串。
            #[allow(unsafe_code)] // windows-sys 绑定所需；边界收敛在本函数内
            let result = unsafe {
                SHGetFileInfoW(
                    file_name.as_ptr(),
                    windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
                    std::ptr::addr_of_mut!(info),
                    u32::try_from(size_of::<SHFILEINFOW>()).unwrap_or(u32::MAX),
                    flags,
                )
            };
            if result == 0 || info.hIcon.is_null() {
                if attempt + 1 < 3 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                continue;
            }
            // 图标句柄在此函数内转换并释放，不交给调用方
            let bitmap = icon_to_bitmap(info.hIcon);
            // SAFETY: hIcon 由 SHGetFileInfo 分配，转换完成即销毁。
            #[allow(unsafe_code)]
            unsafe {
                DestroyIcon(info.hIcon);
            }
            return bitmap;
        }
        None
    }

    /// `HICON` → RGBA8 位图（GDI 取色位 + `GetDIBits`）。
    fn icon_to_bitmap(icon: HICON) -> Option<IconBitmap> {
        // SAFETY: ICONINFO 出参；icon 非空（调用方保证）。
        #[allow(unsafe_code)]
        let info = unsafe {
            let mut info = ICONINFO {
                fIcon: 0,
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: std::ptr::null_mut(),
                hbmColor: std::ptr::null_mut(),
            };
            if GetIconInfo(icon, std::ptr::addr_of_mut!(info)) == 0 {
                return None;
            }
            info
        };
        // 无色位（单色旧式图标）时退回掩码尺寸不可用，直接放弃
        if info.hbmColor.is_null() {
            // SAFETY: 掩码位仍由本函数分配，需释放。
            #[allow(unsafe_code)]
            unsafe {
                if !info.hbmMask.is_null() {
                    DeleteObject(info.hbmMask);
                }
            }
            return None;
        }

        let bitmap = color_bitmap(info.hbmColor);
        // SAFETY: 两个位图句柄均由 GetIconInfo 分配，用后必须释放。
        #[allow(unsafe_code)]
        unsafe {
            DeleteObject(info.hbmColor);
            if !info.hbmMask.is_null() {
                DeleteObject(info.hbmMask);
            }
        }
        bitmap
    }

    /// 从 32bpp 色位图取 RGBA8 像素（Windows 返回 BGRA，这里翻成 RGBA）。
    fn color_bitmap(color: windows_sys::Win32::Graphics::Gdi::HBITMAP) -> Option<IconBitmap> {
        // SAFETY: BITMAP 出参；color 非空（调用方保证）。
        #[allow(unsafe_code)]
        let metrics = unsafe {
            let mut bmp: BITMAP = std::mem::zeroed();
            if GetObjectW(
                color.cast(),
                i32::try_from(size_of::<BITMAP>()).unwrap_or(i32::MAX),
                std::ptr::addr_of_mut!(bmp).cast(),
            ) == 0
            {
                return None;
            }
            bmp
        };
        let width = u32::try_from(metrics.bmWidth).ok().filter(|w| *w > 0)?;
        let height = u32::try_from(metrics.bmHeight).ok().filter(|h| *h > 0)?;

        // SAFETY: 兼容 DC 仅用于 GetDIBits，用完释放；失败路径同样释放。
        #[allow(unsafe_code)]
        let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        if dc.is_null() {
            return None;
        }
        #[allow(unsafe_code)]
        let pixels = unsafe {
            let header = BITMAPINFOHEADER {
                biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap_or(u32::MAX),
                biWidth: metrics.bmWidth,
                biHeight: -metrics.bmHeight, // 负值 = 自上而下行序
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            };
            let mut info = BITMAPINFO {
                bmiHeader: header,
                bmiColors: [RGBQUAD {
                    rgbBlue: 0,
                    rgbGreen: 0,
                    rgbRed: 0,
                    rgbReserved: 0,
                }; 1],
            };
            let mut buffer = vec![0u8; (width * height * 4) as usize];
            let rows = GetDIBits(
                dc,
                color,
                0,
                height,
                buffer.as_mut_ptr().cast(),
                std::ptr::addr_of_mut!(info),
                DIB_RGB_COLORS,
            );
            if rows == 0 || rows == windows_sys::Win32::Graphics::Gdi::GDI_ERROR {
                let _ = GetLastError();
                DeleteDC(dc);
                return None;
            }
            DeleteDC(dc);
            bgra_to_rgba(&mut buffer);
            buffer
        };
        Some(IconBitmap {
            width,
            height,
            pixels,
        })
    }

    /// BGRA → RGBA；全零 alpha 的旧式图标按不透明处理。
    fn bgra_to_rgba(buffer: &mut [u8]) {
        for pixel in buffer.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        if buffer.chunks_exact(4).all(|p| p[3] == 0) {
            for pixel in buffer.chunks_exact_mut(4) {
                pixel[3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_name_icon_reads_extension() {
        // 无扩展名 / 目录名没有图标
        assert!(entry_name_icon("目录").is_none());
        assert!(entry_name_icon("").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_returns_bitmap_for_known_extension() {
        let icon = file_type_icon("txt").expect("txt 应有系统图标");
        assert!(icon.width > 0 && icon.height > 0, "尺寸应有效");
        assert_eq!(
            icon.pixels.len(),
            (icon.width * icon.height * 4) as usize,
            "RGBA8 数据长度应匹配"
        );
        // 至少应有不透明像素（纯全透明视为转换失败）
        assert!(
            icon.pixels.chunks_exact(4).any(|p| p[3] > 0),
            "应存在不透明像素"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_icons_differ_per_extension() {
        // txt / png / dll 的系统图标应两两不同（证明是按文件类型查询，
        // 而不是所有扩展名共用一张兜底图）
        let txt = file_type_icon("txt").expect("txt 图标");
        let png = file_type_icon("png").expect("png 图标");
        let dll = file_type_icon("dll").expect("dll 图标");
        assert_ne!(txt, png, "txt 与 png 图标应不同");
        assert_ne!(txt, dll, "txt 与 dll 图标应不同");
        assert_ne!(png, dll, "png 与 dll 图标应不同");
    }

    #[cfg(windows)]
    #[test]
    fn windows_unknown_extension_still_returns_generic_icon() {
        // shell 对未知扩展名回落通用图标：Some 或 None 都合法，
        // 但若 Some 则位图必须自洽
        if let Some(icon) = file_type_icon("mzzzunknown") {
            assert_eq!(icon.pixels.len(), (icon.width * icon.height * 4) as usize);
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_returns_none() {
        assert!(file_type_icon("txt").is_none());
    }
}
