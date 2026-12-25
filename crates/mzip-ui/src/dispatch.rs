use mzip_core::{ArchiveBackend, ArchiveFormat};
use mzip_format_zip::NameEncoding;
use std::path::Path;
pub fn encoding(index: usize) -> NameEncoding {
    match index {
        1 => NameEncoding::Utf8,
        2 => NameEncoding::Gbk,
        3 => NameEncoding::ShiftJis,
        4 => NameEncoding::Cp437,
        _ => NameEncoding::Auto,
    }
}
pub fn backend_for(path: &Path) -> Option<&'static dyn ArchiveBackend> {
    match ArchiveFormat::detect(path) {
        Some(ArchiveFormat::Iso) => Some(&mzip_format_readonly::ReadOnlyBackend::Iso),
        Some(ArchiveFormat::Rar) => Some(&mzip_format_readonly::ReadOnlyBackend::Rar),
        Some(ArchiveFormat::Zip) => Some(&mzip_format_zip::ZipBackend),
        Some(ArchiveFormat::SevenZ) => Some(&mzip_format_7z::SevenZBackend),
        Some(ArchiveFormat::Tar) => Some(&mzip_format_tar::TarBackend),
        Some(ArchiveFormat::Gz) => Some(&mzip_format_tar::GzBackend),
        Some(ArchiveFormat::Bz2) => Some(&mzip_format_tar::Bz2Backend),
        Some(ArchiveFormat::Xz) => Some(&mzip_format_tar::XzBackend),
        Some(ArchiveFormat::Zstd) => Some(&mzip_format_tar::ZstdBackend),
        Some(ArchiveFormat::Lz4) => Some(&mzip_format_tar::Lz4Backend),
        None => None,
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut divisor = 1_u64;
    let mut unit = 0;
    while bytes / divisor >= 1024 && unit < UNITS.len() - 1 {
        divisor *= 1024;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        let whole = bytes / divisor;
        let decimal = (bytes % divisor) * 10 / divisor;
        format!("{whole}.{decimal} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_only_and_split_dispatch() {
        for name in ["光盘.ISO", "image.udf", "file.RAR"] {
            let caps = backend_for(Path::new(name))
                .unwrap()
                .format()
                .capabilities();
            assert!(caps.can_extract && !caps.can_create);
        }
        for name in [
            "a.zip.001",
            "b.7z.001",
            "x.tar.xz",
            "x.tgz",
            "a.zip",
            "x.bz2",
            "y.gz",
            "z.xz",
            "x.zst",
            "x.zstd",
            "x.lz4",
            "x.tar.zst",
            "x.tzst",
            "x.tar.lz4",
        ] {
            assert!(backend_for(Path::new(name)).is_some());
        }
        assert!(backend_for(Path::new("noformat")).is_none());
    }
}
