//! ISO/UDF、RAR 的只读后端。解压与测试共用有界流式输出。
//! ISO 测试验证目录与文件数据可读性，镜像本身一般没有逐文件校验和。

mod reader;

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use mzip_core::path::{
    ensure_no_symlink_ancestor, restore_modified_time, sanitize_entry_path, unique_sibling,
};
use mzip_core::{
    ArchiveBackend, ArchiveEntry, ArchiveFormat, CreateOptions, EntryKind, ExtractOptions,
    ExtractSummary, MzipError, OverwritePolicy, Progress, ProgressPhase, TaskContext,
};
use reader::Reader;
use tempfile::NamedTempFile;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadOnlyBackend {
    Iso,
    Rar,
}

impl ArchiveBackend for ReadOnlyBackend {
    fn format(&self) -> ArchiveFormat {
        match self {
            Self::Iso => ArchiveFormat::Iso,
            Self::Rar => ArchiveFormat::Rar,
        }
    }

    fn list(&self, archive: &Path) -> Result<Vec<ArchiveEntry>, MzipError> {
        Ok(Reader::open(*self, archive, None)?.entries())
    }

    fn list_with_password(
        &self,
        archive: &Path,
        password: &str,
    ) -> Result<Vec<ArchiveEntry>, MzipError> {
        Ok(Reader::open(*self, archive, Some(password))?.entries())
    }

    fn create(
        &self,
        _: &Path,
        _: &[PathBuf],
        _: &CreateOptions,
        _: &TaskContext,
    ) -> Result<(), MzipError> {
        Err(MzipError::UnsupportedFeature(format!(
            "创建 {}（仅支持读取）",
            self.format()
        )))
    }

    fn test(&self, archive: &Path, ctx: &TaskContext) -> Result<(), MzipError> {
        self.test_with_password(archive, None, ctx)
    }

    fn test_with_password(
        &self,
        archive: &Path,
        password: Option<&str>,
        ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        self.run(
            archive,
            None,
            &ExtractOptions {
                password: password.map(str::to_owned),
                ..Default::default()
            },
            ctx,
        )
        .map(|_| ())
    }

    fn extract(
        &self,
        archive: &Path,
        target: &Path,
        options: &ExtractOptions,
        ctx: &TaskContext,
    ) -> Result<ExtractSummary, MzipError> {
        self.run(archive, Some(target), options, ctx)
    }
}

fn limit(message: &str) -> MzipError {
    MzipError::LimitExceeded {
        message: message.to_owned(),
    }
}

fn select(
    archive: &Path,
    reader: &Reader,
    options: &ExtractOptions,
    ctx: &TaskContext,
) -> Result<(Vec<(usize, ArchiveEntry)>, u64), MzipError> {
    let matches = options.entry_matcher();
    let mut selected = Vec::new();
    let mut total = 0_u64;
    let limits = options.limits;
    for (index, entry) in reader.entries().into_iter().enumerate() {
        ctx.check_cancel()?;
        if !matches(&entry.name) {
            continue;
        }
        if entry.is_encrypted && options.password.as_deref().is_none_or(str::is_empty) {
            return Err(MzipError::PasswordRequired {
                path: archive.into(),
            });
        }
        total = total
            .checked_add(entry.size)
            .ok_or_else(|| limit("展开大小溢出"))?;
        selected.push((index, entry));
    }
    if limits
        .max_entries
        .is_some_and(|max| selected.len() as u64 > max)
        || limits.max_total_size.is_some_and(|max| total > max)
    {
        return Err(limit("条目数或展开总大小超过限制"));
    }
    Ok((selected, total))
}

impl ReadOnlyBackend {
    fn run(
        self,
        archive: &Path,
        target: Option<&Path>,
        options: &ExtractOptions,
        ctx: &TaskContext,
    ) -> Result<ExtractSummary, MzipError> {
        ctx.check_cancel()?;
        let mut reader = Reader::open(self, archive, options.password.as_deref())?;
        let (selected, total) = select(archive, &reader, options, ctx)?;
        let limits = options.limits;
        let mut progress = Progress::new(if target.is_some() {
            ProgressPhase::Extracting
        } else {
            ProgressPhase::Testing
        });
        progress.entries_total = Some(selected.len() as u64);
        progress.bytes_total = Some(total);
        let mut summary = ExtractSummary::default();
        if let Some(root) = target {
            fs::create_dir_all(root).map_err(|e| MzipError::io("创建解压目录失败", e))?;
        }
        for (index, entry) in selected {
            ctx.check_cancel()?;
            progress.current = Some(entry.name.clone());
            ctx.emit(&progress);
            progress.entries_done += 1;
            if !matches!(entry.kind, EntryKind::File | EntryKind::Directory) {
                summary.skip(entry.name, "不提取链接或特殊条目");
                continue;
            }
            let destination = if let Some(root) = target {
                let Some(path) = prepare_path(root, archive, &entry, options, &mut summary)? else {
                    continue;
                };
                Some(path)
            } else if entry.is_dir() {
                continue;
            } else {
                None
            };

            let remaining = limits
                .max_total_output
                .unwrap_or(u64::MAX)
                .saturating_sub(progress.bytes_done);
            if entry.size > remaining || limits.max_entry_output.is_some_and(|max| entry.size > max)
            {
                return Err(limit("单文件或累计输出超过限制"));
            }
            let mut temp = destination
                .as_deref()
                .and_then(Path::parent)
                .map(NamedTempFile::new_in)
                .transpose()
                .map_err(|e| MzipError::io("创建解压临时文件失败", e))?;
            let mut sink = io::sink();
            let output: &mut dyn Write = match &mut temp {
                Some(file) => file,
                None => &mut sink,
            };
            let mut out = CheckedOutput {
                output,
                ctx,
                progress: &mut progress,
                left: entry.size,
                error: None,
            };
            let result = reader.copy(archive, index, &mut out);
            if let Some(err) = out.error {
                return Err(err);
            }
            if result? != entry.size || out.left != 0 {
                return Err(MzipError::InvalidArchive {
                    path: archive.to_owned(),
                    message: format!("{} 文件长度不符", entry.name),
                    source: None,
                });
            }
            ctx.check_cancel()?;
            if let (Some(temp), Some(dest)) = (temp, destination) {
                restore_modified_time(temp.path(), entry.modified)?;
                if options.overwrite == OverwritePolicy::Overwrite {
                    temp.persist(&dest)
                } else {
                    temp.persist_noclobber(&dest)
                }
                .map_err(|e| MzipError::io(format!("保存文件失败：{}", dest.display()), e.error))?;
                summary.files_written += 1;
                summary.bytes_written += entry.size;
            }
        }
        progress.current = None;
        progress.phase = ProgressPhase::Finalizing;
        ctx.emit(&progress);
        Ok(summary)
    }
}

fn prepare_path(
    root: &Path,
    archive: &Path,
    entry: &ArchiveEntry,
    options: &ExtractOptions,
    summary: &mut ExtractSummary,
) -> Result<Option<PathBuf>, MzipError> {
    let name = &entry.name;
    let rel = match sanitize_entry_path(name) {
        Ok(rel) => rel,
        Err(err) => {
            summary.skip(name, err.to_string());
            return Ok(None);
        }
    };
    if options
        .limits
        .max_path_len
        .is_some_and(|max| rel.as_os_str().len() > max)
    {
        summary.skip(name, "路径长度超过限制");
        return Ok(None);
    }
    if let Err(err) = ensure_no_symlink_ancestor(root, &rel) {
        summary.skip(name, err.to_string());
        return Ok(None);
    }
    let mut dest = root.join(rel);
    if entry.is_dir() {
        if options.keep_empty_dirs && !dest.is_dir() {
            fs::create_dir_all(&dest).map_err(|e| MzipError::io("创建目录失败", e))?;
            summary.dirs_created += 1;
        }
        return Ok(None);
    }
    if dest.try_exists()? {
        match options.overwrite {
            OverwritePolicy::Ask => return Err(MzipError::OverwriteUnresolved { path: dest }),
            OverwritePolicy::Skip => {
                summary.skip(name, "文件已存在");
                return Ok(None);
            }
            OverwritePolicy::AutoRename => dest = unique_sibling(&dest),
            OverwritePolicy::Overwrite => {
                if same_file::is_same_file(&dest, archive)? {
                    summary.skip(name, "不能覆盖正在读取的归档");
                    return Ok(None);
                }
            }
        }
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| MzipError::io("创建文件所在目录失败", e))?;
    }
    Ok(Some(dest))
}

/// 解码器把写入错误包装为各自的错误类型，单独保存原始错误以区分取消和损坏。
struct CheckedOutput<'a> {
    output: &'a mut dyn Write,
    ctx: &'a TaskContext,
    progress: &'a mut Progress,
    left: u64,
    error: Option<MzipError>,
}

impl Write for CheckedOutput<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let size = buf.len() as u64;
        let result = self.ctx.check_cancel().and_then(|()| {
            if size > self.left {
                return Err(limit("输出超过条目声明大小"));
            }
            self.output
                .write_all(buf)
                .map_err(|e| MzipError::io("写入解压文件失败", e))
        });
        if let Err(e) = result {
            self.error = Some(e);
            return Err(io::Error::other("停止解压"));
        }
        self.left -= size;
        self.progress.bytes_done += size;
        self.ctx.emit(self.progress);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}
