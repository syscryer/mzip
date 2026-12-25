//! 压缩格式标识与能力描述。

use std::fmt;
use std::path::Path;

/// mzip 支持的压缩格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArchiveFormat {
    /// ZIP（含 ZIP64）。
    Zip,
    /// 7z。
    SevenZ,
    /// TAR。
    Tar,
    /// GZIP。
    Gz,
    /// BZIP2。
    Bz2,
    /// XZ。
    Xz,
    /// Zstandard。
    Zstd,
    /// LZ4 帧。
    Lz4,
    /// 光盘镜像（ISO 9660 / UDF）。
    Iso,
    /// RAR 归档。
    Rar,
}

impl ArchiveFormat {
    /// 全部已知格式，供扩展名反查。
    const ALL: [ArchiveFormat; 10] = [
        ArchiveFormat::Zip,
        ArchiveFormat::SevenZ,
        ArchiveFormat::Tar,
        ArchiveFormat::Gz,
        ArchiveFormat::Bz2,
        ArchiveFormat::Xz,
        ArchiveFormat::Zstd,
        ArchiveFormat::Lz4,
        ArchiveFormat::Iso,
        ArchiveFormat::Rar,
    ];

    /// 面向用户的稳定展示名。
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            ArchiveFormat::Zip => "ZIP",
            ArchiveFormat::SevenZ => "7z",
            ArchiveFormat::Tar => "TAR",
            ArchiveFormat::Gz => "GZ",
            ArchiveFormat::Bz2 => "BZ2",
            ArchiveFormat::Xz => "XZ",
            ArchiveFormat::Zstd => "Zstandard",
            ArchiveFormat::Lz4 => "LZ4",
            ArchiveFormat::Iso => "ISO",
            ArchiveFormat::Rar => "RAR",
        }
    }

    /// 常用扩展名（小写、不含点）。组合扩展名（如 `.tar.gz`）与
    /// 分卷（`.7z.001/.zip.001`）由 [`ArchiveFormat::detect`] 特判。
    #[must_use]
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            ArchiveFormat::Zip => &["zip"],
            ArchiveFormat::SevenZ => &["7z"],
            ArchiveFormat::Tar => &["tar", "tgz", "tbz", "tbz2", "txz", "tzst"],
            ArchiveFormat::Gz => &["gz"],
            ArchiveFormat::Bz2 => &["bz2"],
            ArchiveFormat::Xz => &["xz"],
            ArchiveFormat::Zstd => &["zst", "zstd"],
            ArchiveFormat::Lz4 => &["lz4"],
            ArchiveFormat::Iso => &["iso", "udf"],
            ArchiveFormat::Rar => &["rar"],
        }
    }

    /// 按扩展名（大小写不敏感）识别格式。
    #[must_use]
    pub fn from_extension(ext: &str) -> Option<ArchiveFormat> {
        let ext = ext.to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|f| f.extensions().contains(&ext.as_str()))
    }

    /// 按文件名识别格式，含组合扩展名与分卷首卷：
    ///
    /// - `.tar.gz/.tgz/.tar.bz2/.tbz(.2)/.tar.xz/.txz/.tar.zst/.tar.zstd/.tzst/.tar.lz4` → TAR；
    /// - 单流 `.gz/.bz2/.xz/.zst/.zstd/.lz4` → 对应的压缩流；
    /// - `.7z.001/.zip.001`（分卷首卷）→ 7z/ZIP。
    #[must_use]
    pub fn detect(path: &Path) -> Option<ArchiveFormat> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        let stem_of = || {
            path.file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_ascii_lowercase)
        };
        match ext.as_str() {
            "gz" | "bz2" | "xz" | "zst" | "zstd" | "lz4" => {
                // a.tar.gz 的 file_stem 是 "a.tar" → 组合流按 TAR 处理
                let stem = stem_of()?;
                if stem.rsplit_once('.').is_some_and(|(_, last)| last == "tar") {
                    return Some(ArchiveFormat::Tar);
                }
                Self::from_extension(&ext)
            }
            // 分卷首卷：a.zip.001 的 file_stem 是 "a.zip"
            "001" => {
                let stem = stem_of()?;
                match stem.rsplit_once('.').map(|(_, last)| last) {
                    Some("7z") => Some(ArchiveFormat::SevenZ),
                    Some("zip") => Some(ArchiveFormat::Zip),
                    _ => None,
                }
            }
            _ => Self::from_extension(&ext),
        }
    }

    /// 当前编译进来的格式后端能力描述。
    #[must_use]
    pub fn capabilities(self) -> FormatCapabilities {
        match self {
            ArchiveFormat::Iso | ArchiveFormat::Rar => FormatCapabilities {
                can_create: false,
                can_extract: true,
                supports_password: self == ArchiveFormat::Rar,
                supports_volumes: self == ArchiveFormat::Rar,
            },
            ArchiveFormat::Zip | ArchiveFormat::SevenZ => FormatCapabilities {
                can_create: true,
                can_extract: true,
                supports_password: true,
                supports_volumes: true,
            },
            ArchiveFormat::Tar
            | ArchiveFormat::Gz
            | ArchiveFormat::Bz2
            | ArchiveFormat::Xz
            | ArchiveFormat::Zstd
            | ArchiveFormat::Lz4 => FormatCapabilities {
                can_create: true,
                can_extract: true,
                supports_password: false,
                supports_volumes: false,
            },
        }
    }
}

impl fmt::Display for ArchiveFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// 格式能力快照，UI 据此决定菜单项是否可用。
#[allow(clippy::struct_excessive_bools)] // 能力标志位语义明确
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatCapabilities {
    /// 是否支持创建压缩包。
    pub can_create: bool,
    /// 是否支持解压。
    pub can_extract: bool,
    /// 是否支持加密/密码。
    pub supports_password: bool,
    /// 是否支持分卷。
    pub supports_volumes: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_by_extension() {
        assert_eq!(
            ArchiveFormat::detect(Path::new("a.zip")),
            Some(ArchiveFormat::Zip)
        );
        assert_eq!(
            ArchiveFormat::detect(Path::new("A.ZIP")),
            Some(ArchiveFormat::Zip)
        );
        assert_eq!(
            ArchiveFormat::detect(Path::new("b.7z")),
            Some(ArchiveFormat::SevenZ)
        );
        for (name, format) in [
            ("c.RAR", ArchiveFormat::Rar),
            ("d.ISO", ArchiveFormat::Iso),
            ("e.udf", ArchiveFormat::Iso),
        ] {
            assert_eq!(ArchiveFormat::detect(Path::new(name)), Some(format));
            let cap = format.capabilities();
            assert!(cap.can_extract && !cap.can_create);
            assert_eq!(cap.supports_password, format == ArchiveFormat::Rar);
        }
        assert_eq!(ArchiveFormat::detect(Path::new("noext")), None);
    }

    #[test]
    fn detect_combos_and_volumes() {
        // 组合流 → TAR
        for name in [
            "a.tar.gz",
            "b.TGZ",
            "c.tar.bz2",
            "d.tbz2",
            "e.tar.xz",
            "f.txz",
            "a.TAR.ZST",
            "a.tar.zstd",
            "a.tzst",
            "a.tar.lz4",
        ] {
            assert_eq!(
                ArchiveFormat::detect(Path::new(name)),
                Some(ArchiveFormat::Tar),
                "{name} 应识别为 TAR"
            );
        }
        // 单流
        for (name, format) in [
            ("a.ZST", ArchiveFormat::Zstd),
            ("a.zstd", ArchiveFormat::Zstd),
            ("a.lz4", ArchiveFormat::Lz4),
        ] {
            assert_eq!(ArchiveFormat::detect(Path::new(name)), Some(format));
        }
        assert_eq!(
            ArchiveFormat::detect(Path::new("g.gz")),
            Some(ArchiveFormat::Gz)
        );
        assert_eq!(
            ArchiveFormat::detect(Path::new("h.bz2")),
            Some(ArchiveFormat::Bz2)
        );
        assert_eq!(
            ArchiveFormat::detect(Path::new("i.xz")),
            Some(ArchiveFormat::Xz)
        );
        // 7z 分卷首卷
        assert_eq!(
            ArchiveFormat::detect(Path::new("j.7z.001")),
            Some(ArchiveFormat::SevenZ)
        );
        // 非分卷的 .001 不误判
        assert_eq!(
            ArchiveFormat::detect(Path::new("中文.ZIP.001")),
            Some(ArchiveFormat::Zip)
        );
        assert_eq!(ArchiveFormat::detect(Path::new("k.001")), None);
    }

    #[test]
    fn capabilities_reflect_backends() {
        let zip = ArchiveFormat::Zip.capabilities();
        assert!(zip.can_create && zip.can_extract && zip.supports_password);
        assert!(zip.supports_volumes);
        let sevenz = ArchiveFormat::SevenZ.capabilities();
        assert!(sevenz.can_create && sevenz.can_extract);
        assert!(sevenz.supports_password && sevenz.supports_volumes);
        for f in [
            ArchiveFormat::Tar,
            ArchiveFormat::Gz,
            ArchiveFormat::Bz2,
            ArchiveFormat::Xz,
            ArchiveFormat::Zstd,
            ArchiveFormat::Lz4,
        ] {
            let cap = f.capabilities();
            assert!(
                cap.can_create && cap.can_extract,
                "{} 应可创建可解压",
                f.name()
            );
            assert!(!cap.supports_password && !cap.supports_volumes);
        }
    }

    #[test]
    fn display_uses_name() {
        assert_eq!(ArchiveFormat::SevenZ.to_string(), "7z");
    }
}
