//! 使用有界目录索引和按需读取的数据区。双文件系统光盘优先读取 UDF，
//! 避免只列出 ISO 兼容区中的 README.TXT。

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use libmkiso::{IsoNamespace, IsoReadOptions, IsoReader, ReadAt, UdfEntryKind, UdfReader};
use mzip_core::{ArchiveEntry, EntryKind, MzipError};

use super::ReadOnlyBackend;

struct Disc {
    file: File,
    len: u64,
}

impl ReadAt for Disc {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        // 一个镜像仅在当前任务线程内访问。
        let mut file = &self.file;
        file.seek(SeekFrom::Start(offset))?;
        file.read(buf)
    }
}

pub(super) enum Reader {
    Iso(Box<IsoReader<BufReader<File>>>),
    Udf(Box<UdfReader<'static>>),
    Protected(Box<rar_rs::ArchiveReader>, Vec<rar_rs::EntryId>),
    Rar(Box<rar_reader::Archive<BufReader<File>>>),
}

fn invalid(path: &Path, message: impl Into<String>) -> MzipError {
    MzipError::InvalidArchive {
        path: path.to_owned(),
        message: message.into(),
        source: None,
    }
}

fn is_apple_iso(file: &mut File) -> io::Result<bool> {
    // 与 libmkiso 的卷描述符扫描范围一致。主卷前可能有启动记录。
    file.seek(SeekFrom::Start(16 * 2048))?;
    let mut descriptor = [0; 2048];
    for _ in 16..80 {
        file.read_exact(&mut descriptor)?;
        if &descriptor[1..7] != b"CD001\x01" || descriptor[0] == 255 {
            break;
        }
        if descriptor[0] == 1 {
            return Ok(descriptor[8..40].starts_with(b"APPLE INC., TYPE: 0002"));
        }
    }
    Ok(false)
}

fn open_iso(mut file: File) -> Result<IsoReader<BufReader<File>>, libmkiso::IsoError> {
    let open = |file, namespace| {
        IsoReader::open_with_options(
            BufReader::new(file),
            IsoReadOptions {
                namespace,
                ..Default::default()
            },
        )
    };
    // hdiutil 的 AA 字段使用版本 2，libmkiso 0.1.5 的 SUSP 解析器只接受版本 1。
    // 仅在该错误下改读 Joliet 或主目录，保留原有的目录校验和资源限制。
    match open(file.try_clone()?, IsoNamespace::PreferRockRidge) {
        Err(libmkiso::IsoError::Malformed(reason))
            if reason == "invalid SUSP length or version" && is_apple_iso(&mut file)? =>
        {
            open(file, IsoNamespace::PreferJoliet)
        }
        result => result,
    }
}

fn rar_error(path: &Path, error: rar_reader::Error) -> MzipError {
    use rar_reader::{Error, Unsupported};
    match error {
        Error::Unsupported(Unsupported::EncryptedHeaders | Unsupported::EncryptedData) => {
            MzipError::PasswordRequired { path: path.into() }
        }
        Error::Unsupported(_) => MzipError::UnsupportedFeature(format!("RAR：{error}")),
        Error::Limit(_) => MzipError::LimitExceeded {
            message: error.to_string(),
        },
        Error::Io(e) | Error::Output(e) => MzipError::io("RAR 读写失败", e),
        Error::MissingVolume(n) => invalid(path, format!("缺少第 {} 卷", u64::from(n) + 1)),
        Error::NotFirstVolume => invalid(path, "请打开 RAR 首卷"),
        _ => invalid(path, error.to_string()),
    }
}

fn protected_error(path: &Path, error: &rar_rs::RarError) -> MzipError {
    use rar_rs::ErrorCode;
    match error.code() {
        ErrorCode::WrongPassword | ErrorCode::Encrypted => MzipError::WrongPassword,
        ErrorCode::LimitExceeded => MzipError::LimitExceeded {
            message: error.to_string(),
        },
        ErrorCode::Unsupported => MzipError::UnsupportedFeature(format!("RAR：{error}")),
        _ => invalid(path, error.to_string()),
    }
}

impl Reader {
    pub(super) fn open(
        backend: ReadOnlyBackend,
        path: &Path,
        password: Option<&str>,
    ) -> Result<Self, MzipError> {
        if !path.is_file() {
            return Err(MzipError::not_found(path));
        }
        if backend == ReadOnlyBackend::Rar {
            if let Some(password) = password.filter(|p| !p.is_empty()) {
                let rar = rar_rs::ArchiveReader::open_with_password(path, password)
                    .map_err(|e| protected_error(path, &e))?;
                let ids = rar.entries().map(rar_rs::Entry::id).collect();
                return Ok(Self::Protected(Box::new(rar), ids));
            }
            return rar_reader::Archive::open_path(path, rar_reader::Limits::default())
                .map(|rar| Self::Rar(Box::new(rar)))
                .map_err(|e| rar_error(path, e));
        }

        let file = File::open(path).map_err(|e| MzipError::io("打开光盘镜像失败", e))?;
        let disc = Disc {
            len: file.metadata()?.len(),
            file: file.try_clone()?,
        };
        let limits = libmkiso::UdfLimits {
            // Windows 安装镜像的单个 WIM 文件可能超过 8 GiB。
            max_entry_bytes: 32 << 30,
            ..Default::default()
        };
        let udf_error = match UdfReader::open_source(disc, limits) {
            Ok(udf) => return Ok(Self::Udf(Box::new(udf))),
            Err(e) => e,
        };
        open_iso(file)
            .map(|iso| Self::Iso(Box::new(iso)))
            .map_err(|e| match e {
                libmkiso::IsoError::ResourceLimit(reason) => MzipError::LimitExceeded {
                    message: reason.into(),
                },
                _ if matches!(udf_error, libmkiso::UdfError::ResourceLimit(_)) => {
                    MzipError::LimitExceeded {
                        message: udf_error.to_string(),
                    }
                }
                _ => invalid(
                    path,
                    format!("无法读取 ISO 9660 或 UDF 镜像（{e} / {udf_error}）"),
                ),
            })
    }

    pub(super) fn entries(&self) -> Vec<ArchiveEntry> {
        match self {
            Self::Iso(iso) => iso
                .entries()
                .iter()
                .map(|e| entry(&e.name, e.directory, e.link_target.is_some(), e.size))
                .collect(),
            Self::Udf(udf) => udf
                .entries()
                .iter()
                .map(|e| {
                    let mut item = entry(
                        &e.name,
                        e.directory,
                        e.kind == UdfEntryKind::SymbolicLink,
                        e.size,
                    );
                    if e.stream.is_some() {
                        item.kind = EntryKind::Other;
                    }
                    item
                })
                .collect(),
            Self::Protected(rar, _) => rar
                .entries()
                .map(|e| {
                    let mut item = entry(
                        &e.name().replace('\\', "/"),
                        e.is_dir(),
                        e.is_redirect(),
                        e.unpacked_size(),
                    );
                    item.compressed_size = e.packed_size();
                    item.is_encrypted = e.is_encrypted();
                    item.modified = e
                        .modified_time()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|t| t.as_secs());
                    item.crc32 = e.crc32();
                    item
                })
                .collect(),
            Self::Rar(rar) => rar
                .entries()
                .iter()
                .map(|e| {
                    let mut item = entry(&e.name, e.is_dir(), e.is_link(), e.size);
                    item.compressed_size = e.packed_size;
                    item.is_encrypted = e.encrypted;
                    item.modified = e
                        .modified
                        .filter(|t| t.utc)
                        .and_then(|t| u64::try_from(t.unix_seconds()).ok());
                    if let Some(rar_reader::Checksum::Crc32(crc)) = e.checksum {
                        item.crc32 = Some(crc);
                    }
                    item
                })
                .collect(),
        }
    }

    pub(super) fn copy(
        &mut self,
        path: &Path,
        index: usize,
        out: &mut impl Write,
    ) -> Result<u64, MzipError> {
        match self {
            Self::Iso(iso) => iso
                .extract(index, out)
                .map_err(|e| invalid(path, e.to_string())),
            Self::Udf(udf) => udf
                .extract(index, out)
                .map_err(|e| invalid(path, e.to_string())),
            Self::Protected(rar, ids) => rar
                .copy_entry_to(ids[index], out)
                .map_err(|e| protected_error(path, &e)),
            Self::Rar(rar) => rar.extract(index, out).map_err(|e| rar_error(path, e)),
        }
    }
}

fn entry(name: &str, dir: bool, link: bool, size: u64) -> ArchiveEntry {
    let mut name = name.to_owned();
    let kind = if link {
        EntryKind::Symlink
    } else if dir {
        if !name.ends_with('/') {
            name.push('/');
        }
        EntryKind::Directory
    } else {
        EntryKind::File
    };
    ArchiveEntry {
        name,
        kind,
        size,
        compressed_size: size,
        modified: None,
        crc32: None,
        is_encrypted: false,
    }
}
