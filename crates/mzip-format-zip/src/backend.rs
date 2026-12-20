//! ZIP 后端：[`ArchiveBackend`] 实现。

use std::io::BufReader;
use std::path::Path;

use mzip_core::backend::ArchiveBackend;
use mzip_core::entry::{ArchiveEntry, EntryKind};
use mzip_core::error::MzipError;
use mzip_core::format::ArchiveFormat;
use mzip_core::options::{CreateOptions, ExtractOptions};
use mzip_core::progress::TaskContext;

use crate::NameEncoding;
use crate::edit;
use crate::volume;

use crate::add;
use crate::create;
use crate::datetime::zip_to_unix;
use crate::extract;
use crate::remove;
use crate::util::{is_symlink_mode, zip_error};
use crate::verify;

/// ZIP 后端。无状态，可克隆、可在多线程共享。
#[derive(Debug, Default, Clone)]
pub struct ZipBackend;

impl ZipBackend {
    /// 新建后端实例。
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

pub(crate) type ZipReader = zip::ZipArchive<BufReader<mzip_core::volume::VolumeReader>>;

fn open_zip_with(archive: &Path, ctx: &TaskContext) -> Result<ZipReader, MzipError> {
    let paths = if archive.extension().is_some_and(|ext| ext == "001") {
        volume::probe_volumes(&archive.with_extension(""))
    } else if archive.is_file() {
        vec![archive.to_owned()]
    } else {
        volume::probe_volumes(archive)
    };
    if paths.is_empty() {
        return Err(MzipError::not_found(archive));
    }
    let reader = mzip_core::volume::VolumeReader::open(paths, ctx)?;
    zip::ZipArchive::new(BufReader::new(reader)).map_err(|e| zip_error(archive, e))
}

/// `ZipFile` 元数据 → 核心条目模型。
fn to_entry<R: std::io::Read>(
    file: &zip::read::ZipFile<'_, R>,
    encoding: NameEncoding,
) -> ArchiveEntry {
    ArchiveEntry {
        name: encoding.decode(file.name_raw(), file.name()),
        kind: if file.is_dir() {
            EntryKind::Directory
        } else if is_symlink_mode(file.unix_mode()) {
            EntryKind::Symlink
        } else {
            EntryKind::File
        },
        size: file.size(),
        compressed_size: file.compressed_size(),
        modified: file.last_modified().and_then(zip_to_unix),
        crc32: Some(file.crc32()),
        is_encrypted: file.encrypted(),
    }
}

/// 预扫描：所有条目的 (名称, 未压缩大小)，供限制预检与进度总量。
///
/// 走 `by_index_raw`（不解密、不校验 CRC）：加密条目的名称与大小
/// 在中央目录中明文可见，预扫描不需要密码（密码错误在解压读取
/// 条目数据时才报）。
pub(crate) fn scan_entries<R: std::io::Read + std::io::Seek>(
    archive: &Path,
    zip: &mut zip::ZipArchive<R>,
) -> Result<Vec<(String, u64)>, MzipError> {
    scan_encoded(archive, zip, NameEncoding::Auto, None)
}
fn scan_encoded<R: std::io::Read + std::io::Seek>(
    archive: &Path,
    zip: &mut zip::ZipArchive<R>,
    encoding: NameEncoding,
    extraction: Option<(&ExtractOptions, &TaskContext)>,
) -> Result<Vec<(String, u64)>, MzipError> {
    // 在写入明文项之前发现混合归档的密码需求，避免重试时重复解压。
    let needs_password = extraction.and_then(|(opts, _)| {
        opts.password
            .as_deref()
            .is_none_or(str::is_empty)
            .then(|| opts.entry_matcher())
    });
    let mut infos = Vec::with_capacity(zip.len());
    for i in 0..zip.len() {
        let file = zip.by_index_raw(i).map_err(|e| zip_error(archive, e))?;
        if let Some((_, ctx)) = extraction {
            ctx.check_cancel()?;
        }
        let name = encoding.decode(file.name_raw(), file.name());
        if file.encrypted()
            && needs_password
                .as_ref()
                .is_some_and(|selected| selected(&name))
        {
            return Err(MzipError::PasswordRequired {
                path: archive.to_owned(),
            });
        }
        infos.push((name, file.size()));
    }
    Ok(infos)
}

fn test_archive(
    archive: &Path,
    password: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let mut zip = open_zip_with(archive, ctx)?;
    let infos = scan_entries(archive, &mut zip)?;
    verify::verify(&mut zip, &infos, archive, password, ctx)
}

impl ArchiveBackend for ZipBackend {
    fn format(&self) -> ArchiveFormat {
        ArchiveFormat::Zip
    }

    fn list(&self, archive: &Path) -> Result<Vec<ArchiveEntry>, MzipError> {
        self.list_encoded(archive, NameEncoding::Auto)
    }

    fn extract(
        &self,
        archive: &Path,
        target: &Path,
        options: &ExtractOptions,
        ctx: &TaskContext,
    ) -> Result<mzip_core::backend::ExtractSummary, MzipError> {
        self.extract_encoded(archive, target, options, ctx, NameEncoding::Auto)
    }

    fn create(
        &self,
        output: &Path,
        inputs: &[std::path::PathBuf],
        options: &CreateOptions,
        ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        create::create(output, inputs, options, ctx)
    }

    fn test(&self, archive: &Path, ctx: &TaskContext) -> Result<(), MzipError> {
        test_archive(archive, None, ctx)
    }

    fn test_with_password(
        &self,
        archive: &Path,
        password: Option<&str>,
        ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        test_archive(archive, password, ctx)
    }

    fn remove_entries(
        &self,
        archive: &Path,
        names: &[String],
        password: Option<&str>,
        ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        remove::remove_entries(archive, names, password, ctx)
    }

    fn rename_entry(
        &self,
        archive: &Path,
        from: &str,
        to: &str,
        _password: Option<&str>,
        ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        edit::rename_entry(archive, from, to, ctx)
    }

    fn copy_entries(
        &self,
        archive: &Path,
        dest_archive: &Path,
        names: &[String],
        new_name: Option<&str>,
        _password: Option<&str>,
        ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        edit::copy_entries_from(archive, dest_archive, names, new_name, ctx)
    }

    fn move_entries(
        &self,
        archive: &Path,
        dest_archive: &Path,
        names: &[String],
        new_name: Option<&str>,
        password: Option<&str>,
        ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        edit::move_entries_from(archive, dest_archive, names, new_name, password, ctx)
    }

    fn add_entries(
        &self,
        archive: &Path,
        inputs: &[std::path::PathBuf],
        options: &CreateOptions,
        ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        add::add_entries(archive, inputs, options, ctx)
    }
}

impl ZipBackend {
    /// 按指定编码列出 ZIP 条目。
    ///
    /// # Errors
    /// 无法打开或读取中央目录时返回错误。
    pub fn list_encoded(
        &self,
        archive: &Path,
        encoding: NameEncoding,
    ) -> Result<Vec<ArchiveEntry>, MzipError> {
        let mut zip = open_zip_with(archive, &TaskContext::new())?;
        let mut entries = Vec::with_capacity(zip.len());
        for i in 0..zip.len() {
            // by_index_raw：加密条目也能列出名称/大小与加密标志
            // （ZIP 的加密不覆盖中央目录元数据）。
            let file = zip.by_index_raw(i).map_err(|e| zip_error(archive, e))?;
            entries.push(to_entry(&file, encoding));
        }
        Ok(entries)
    }

    /// 和列举使用同一编码处理路径、安全检查和条目选择。
    ///
    /// # Errors
    /// 包损坏、密码错误、写入失败或任务取消时返回错误。
    pub fn extract_encoded(
        &self,
        archive: &Path,
        target: &Path,
        options: &ExtractOptions,
        ctx: &TaskContext,
        encoding: NameEncoding,
    ) -> Result<mzip_core::backend::ExtractSummary, MzipError> {
        let mut zip = open_zip_with(archive, ctx)?;
        let infos = scan_encoded(archive, &mut zip, encoding, Some((options, ctx)))?;
        extract::extract(
            &mut zip,
            &infos,
            archive,
            target,
            options,
            options.password.as_deref(),
            ctx,
        )
    }
}
