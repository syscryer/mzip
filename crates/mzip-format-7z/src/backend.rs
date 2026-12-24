//! [`ArchiveBackend`] 的 7z 实现：创建（固实/分卷/AES）、列举、解压、
//! 完整性测试（含 AES 解密与分卷读取）。

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use mzip_core::backend::{ArchiveBackend, ExtractSummary};
use mzip_core::entry::{ArchiveEntry, EntryKind};
use mzip_core::error::MzipError;
use mzip_core::format::ArchiveFormat;
use mzip_core::options::{CreateOptions, ExtractOptions, OverwritePolicy};
use mzip_core::path::{restore_modified_time, sanitize_entry_path};
use mzip_core::progress::{Progress, ProgressPhase, TaskContext};
use mzip_core::storage::{sync_output, temporary_output};
use sevenz_rust2::Error as SzError;
use sevenz_rust2::SourceReader;
use sevenz_rust2::{ArchiveEntry as SzEntry, ArchiveReader, ArchiveWriter, Password};
use sevenz_rust2::{EncoderMethod, encoder_options::AesEncoderOptions};

use crate::edit;
use crate::volume;

/// 拷贝缓冲区大小，与 mzip-format-zip 保持一致。
const CHUNK: usize = 256 * 1024;

/// 探测归档头是否加密：头加密的包用空密码解析头会报 `PasswordRequired`；
/// 头明文的包（即使内容加密）头可正常解析。编辑类整包重写用它保持
/// 原包的「加密文件名」属性。
fn header_encrypted(path: &Path, ctx: &TaskContext) -> Result<bool, MzipError> {
    Ok(matches!(
        ArchiveReader::new(volume::source(path, ctx)?, Password::empty()),
        Err(SzError::PasswordRequired)
    ))
}

/// 7z 后端。
#[derive(Debug, Default)]
pub struct SevenZBackend;

/// 回调内的控制流：`Stop` 携带的错误通过槽位传出 sevenz 的回调签名。
enum Control {
    Continue,
    Stop(MzipError),
}

impl ArchiveBackend for SevenZBackend {
    fn format(&self) -> ArchiveFormat {
        ArchiveFormat::SevenZ
    }

    fn list(&self, archive: &Path) -> Result<Vec<ArchiveEntry>, MzipError> {
        list_entries(archive, None)
    }

    fn list_with_password(
        &self,
        archive: &Path,
        password: &str,
    ) -> Result<Vec<ArchiveEntry>, MzipError> {
        list_entries(archive, Some(password))
    }

    fn extract(
        &self,
        archive: &Path,
        target: &Path,
        options: &ExtractOptions,
        ctx: &TaskContext,
    ) -> Result<ExtractSummary, MzipError> {
        extract_entries(archive, target, options, ctx)
    }

    fn create(
        &self,
        output: &Path,
        inputs: &[PathBuf],
        options: &CreateOptions,
        ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        if inputs.is_empty() {
            return Err(MzipError::InvalidInput {
                path: output.to_path_buf(),
                message: "至少需要一个输入路径".to_owned(),
            });
        }
        if let Some(size) = options.volume.filter(|&s| s < volume::MIN_VOLUME_SIZE) {
            return Err(MzipError::InvalidInput {
                path: output.to_path_buf(),
                message: format!("分卷大小 {size} 字节低于下限 1024 字节"),
            });
        }
        let final_output = resolve_output(output, options.overwrite, options.volume.is_some())?;
        let parent = final_output.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)
            .map_err(|e| MzipError::io(format!("创建输出目录失败：{}", parent.display()), e))?;
        let files = collect_inputs(inputs, ctx)?;
        let tmp = temporary_output(&final_output)?;
        write_single_archive(&tmp, &files, options, ctx).and_then(|()| {
            ctx.check_cancel()?;
            if let Some(volume_size) = options.volume {
                volume::split_into_volumes(&tmp, &final_output, volume_size, true, ctx)
            } else {
                sync_output(&tmp)?;
                fs::rename(&tmp, &final_output).map_err(|e| MzipError::io("移动 7z 压缩包失败", e))
            }
        })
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
        test_entries(archive, password, ctx)
    }

    fn remove_entries(
        &self,
        archive: &Path,
        names: &[String],
        password: Option<&str>,
        ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        if !archive.is_file() {
            return Err(MzipError::not_found(archive));
        }
        // 判定口径与解压条目选择一致：目录选择器（带/不带尾部 `/`）删除
        // 整棵子树，空字符串选择器删除整包，未命中静默忽略（幂等）。
        let selector = delete_selector(names);
        let tmp = temporary_output(archive)?;
        // sevenz-rust2 没有原始数据复制：重写 = 保留条目全部解压后重新
        // 压缩（性能限制见 lib.rs）。reader 的文件句柄在 rewrite 内释放，
        // 成功后才替换原压缩包，失败/取消原包保持不变。
        let rewrite = rewrite_archive(archive, &tmp, &selector, None, password, ctx);
        rewrite.and_then(|()| publish_rewrite(&tmp, archive, ctx))
    }

    fn rename_entry(
        &self,
        archive: &Path,
        from: &str,
        to: &str,
        password: Option<&str>,
        ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        edit::rename_entry(archive, from, to, password, ctx)
    }

    fn copy_entries(
        &self,
        archive: &Path,
        dest_archive: &Path,
        names: &[String],
        new_name: Option<&str>,
        password: Option<&str>,
        ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        edit::copy_impl(archive, dest_archive, names, new_name, password, ctx)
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
        inputs: &[PathBuf],
        options: &CreateOptions,
        ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        if inputs.is_empty() {
            return Err(MzipError::InvalidInput {
                path: archive.to_path_buf(),
                message: "至少需要一个输入路径".to_owned(),
            });
        }
        if !archive.is_file() {
            return Err(MzipError::not_found(archive));
        }
        if options.volume.is_some() && !volume::is_first_volume(archive) {
            return Err(MzipError::UnsupportedFeature(
                "7z 追加条目不支持输出分卷（仅分卷包按原分卷大小重切）".to_owned(),
            ));
        }
        let files = collect_inputs(inputs, ctx)?;
        let tmp = temporary_output(archive)?;
        let rewrite = rewrite_add_entries(archive, &tmp, &files, options, ctx);
        rewrite.and_then(|()| publish_rewrite(&tmp, archive, ctx))
    }
}

/// 删除集合 → 条目选择器（口径与解压条目选择一致）。
pub(crate) fn delete_selector(names: &[String]) -> ExtractOptions {
    ExtractOptions {
        entries: Some(names.to_vec()),
        ..ExtractOptions::default()
    }
}

/// 条目名是否命中 from（目录含整棵子树，与 zip 口径一致）。
pub(crate) fn name_matches(name: &str, from: &str) -> bool {
    let n = name.trim_end_matches('/');
    let f = from.trim_end_matches('/');
    n == f || n.strip_prefix(f).is_some_and(|rest| rest.starts_with('/'))
}

/// from 前缀替换为 to（目录子树整体换前缀）。
pub(crate) fn replace_entry_prefix(name: &str, from: &str, to: &str) -> String {
    let f = from.trim_end_matches('/');
    let t = to.trim_end_matches('/');
    if name.trim_end_matches('/') == f {
        return t.to_owned();
    }
    if let Some(rest) = name.strip_prefix(&format!("{f}/")) {
        return if rest.is_empty() {
            t.to_owned()
        } else {
            format!("{t}/{rest}")
        };
    }
    name.to_owned()
}

/// 写临时单包：AES 密码与固实选项在此生效。
fn write_single_archive(
    tmp: &Path,
    files: &[(PathBuf, String)],
    options: &CreateOptions,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let mut writer = ArchiveWriter::create(tmp).map_err(|e| {
        MzipError::io(
            format!("创建 7z 临时文件失败：{}", tmp.display()),
            std::io::Error::other(e.to_string()),
        )
    })?;
    if let Some(password) = &options.password {
        writer.set_content_methods(vec![
            AesEncoderOptions::new(Password::new(password)).into(),
            EncoderMethod::LZMA2.into(),
        ]);
    }
    // 归档头加密跟随 encrypt_names（库默认是加密，这里显式落定两种状态）：
    // 头加密时文件名/大小均不可见，浏览也需要密码；头明文时仅内容加密
    writer.set_encrypt_header(options.encrypt_names && options.password.is_some());

    let entries_total = u64::try_from(files.len()).unwrap_or(u64::MAX);
    let bytes_total: u64 = files
        .iter()
        .filter_map(|(path, _)| fs::metadata(path).ok().map(|m| m.len()))
        .sum();

    if options.solid {
        // 固实块一次性压缩，库内无逐条目回调：先报总量，块内不更新
        //（已知限制，见 lib.rs）
        ctx.emit(&Progress {
            phase: ProgressPhase::Preparing,
            entries_total: Some(entries_total),
            entries_done: 0,
            bytes_total: Some(bytes_total),
            bytes_done: 0,
            bytes_written: 0,
            current: files.first().map(|(_, name)| name.clone()),
        });
        push_solid(&mut writer, files, ctx)?;
        ctx.emit(&Progress {
            phase: ProgressPhase::Finalizing,
            entries_total: Some(entries_total),
            entries_done: entries_total,
            bytes_total: Some(bytes_total),
            bytes_done: bytes_total,
            bytes_written: fs::metadata(tmp).map_or(0, |m| m.len()),
            current: None,
        });
    } else {
        // 非固实：逐条目立即压缩写盘（push_archive_entry），
        // 每条目上报进度 + 临时包实际大小（「压缩后」动态口径）
        let mut bytes_done: u64 = 0;
        for (idx, (path, name)) in files.iter().enumerate() {
            ctx.check_cancel()?;
            let size = fs::metadata(path).map_or(0, |m| m.len());
            ctx.emit(&Progress {
                phase: ProgressPhase::Creating,
                entries_total: Some(entries_total),
                entries_done: idx as u64,
                bytes_total: Some(bytes_total),
                bytes_done,
                bytes_written: fs::metadata(tmp).map_or(0, |m| m.len()),
                current: Some(name.clone()),
            });
            push_input(&mut writer, path, name)?;
            bytes_done += size;
        }
        ctx.emit(&Progress {
            phase: ProgressPhase::Finalizing,
            entries_total: Some(entries_total),
            entries_done: entries_total,
            bytes_total: Some(bytes_total),
            bytes_done: bytes_total,
            bytes_written: fs::metadata(tmp).map_or(0, |m| m.len()),
            current: None,
        });
    }
    ctx.check_cancel()?;
    writer
        .finish()
        .map(|_| ())
        .map_err(|e| MzipError::io("完成 7z 压缩包失败", std::io::Error::other(e.to_string())))
}

fn collect_inputs(
    inputs: &[PathBuf],
    ctx: &TaskContext,
) -> Result<Vec<(PathBuf, String)>, MzipError> {
    let mut files = Vec::new();
    for input in inputs {
        ctx.check_cancel()?;
        let name = file_entry_name(input)?;
        if input.metadata()?.is_dir() {
            collect_children(input, &format!("{name}/"), &mut files, ctx)?;
        } else {
            files.push((input.clone(), name));
        }
    }
    Ok(files)
}

fn push_input(
    writer: &mut ArchiveWriter<fs::File>,
    path: &Path,
    name: &str,
) -> Result<(), MzipError> {
    let entry = SzEntry::from_path(path, name.to_owned());
    if name.ends_with('/') {
        push_entry(writer, &entry, None)
    } else {
        let mut file = fs::File::open(path)
            .map_err(|e| MzipError::io(format!("打开输入文件失败：{}", path.display()), e))?;
        push_entry(writer, &entry, Some(&mut file))
    }
}

// 固实块依次消费各文件，避免一次性打开所有输入文件。
struct SolidInput<'a> {
    path: &'a Path,
    file: Option<fs::File>,
    ctx: &'a TaskContext,
}
impl Read for SolidInput<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.ctx.check_cancel().map_err(std::io::Error::other)?;
        if buf.is_empty() {
            return Ok(0);
        }
        if self.file.is_none() {
            self.file = Some(fs::File::open(self.path)?);
        }
        let n = self.file.as_mut().unwrap().read(buf)?;
        if n == 0 {
            self.file = None;
        }
        Ok(n)
    }
}

fn push_solid(
    writer: &mut ArchiveWriter<fs::File>,
    files: &[(PathBuf, String)],
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let mut entries = Vec::new();
    let mut readers = Vec::new();
    for (path, name) in files {
        ctx.check_cancel()?;
        if !name.ends_with('/') {
            entries.push(SzEntry::from_path(path, name.clone()));
            readers.push(SourceReader::new(SolidInput {
                path,
                file: None,
                ctx,
            }));
        }
    }
    if !entries.is_empty() {
        let result = writer.push_archive_entries(entries, readers);
        ctx.check_cancel()?;
        result
            .map_err(|e| MzipError::io("固实压缩写入失败", std::io::Error::other(e.to_string())))?;
    }
    for (path, name) in files {
        if name.ends_with('/') {
            ctx.check_cancel()?;
            push_input(writer, path, name)?;
        }
    }
    Ok(())
}

/// 单文件输入的条目名（`file_name`）。
fn file_entry_name(path: &Path) -> Result<String, MzipError> {
    path.file_name().map_or_else(
        || {
            Err(MzipError::InvalidInput {
                path: path.to_path_buf(),
                message: "无法确定输入条目名称".to_owned(),
            })
        },
        |n| Ok(n.to_string_lossy().into_owned()),
    )
}

/// 递归收集目录下的文件条目（排序子项保证稳定顺序）。
///
/// 语义与 sevenz-rust2 的非固实辅助一致：顶层输入跟随符号链接
///（链接到目录则整棵收录），目录内的符号链接条目跳过。
fn collect_children(
    dir: &Path,
    prefix: &str,
    files: &mut Vec<(PathBuf, String)>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let mut children = Vec::new();
    for child in fs::read_dir(dir)? {
        ctx.check_cancel()?;
        let child = child?;
        let kind = child.file_type()?;
        if kind.is_file() || kind.is_dir() {
            children.push((child.path(), kind.is_dir()));
        }
    }
    if children.is_empty() {
        files.push((dir.to_owned(), prefix.to_owned()));
    }
    children.sort_unstable();
    for (path, is_dir) in children {
        ctx.check_cancel()?;
        let name = format!("{prefix}{}", file_entry_name(&path)?);
        if is_dir {
            collect_children(&path, &format!("{name}/"), files, ctx)?;
        } else {
            files.push((path, name));
        }
    }
    Ok(())
}

fn open_reader(
    archive: &Path,
    password: Password,
    ctx: &TaskContext,
) -> Result<ArchiveReader<mzip_core::volume::VolumeReader>, MzipError> {
    ArchiveReader::new(volume::source(archive, ctx)?, password).map_err(|e| map_error(e, archive))
}

fn encrypted_stream(archive: &sevenz_rust2::Archive, index: usize) -> bool {
    archive
        .stream_map
        .file_block_index
        .get(index)
        .copied()
        .flatten()
        .and_then(|i| archive.blocks.get(i))
        .is_some_and(|block| {
            block
                .coders
                .iter()
                .any(|coder| coder.encoder_method_id() == EncoderMethod::ID_AES256_SHA256)
        })
}

fn list_entries(archive: &Path, password: Option<&str>) -> Result<Vec<ArchiveEntry>, MzipError> {
    let reader = open_reader(
        archive,
        password.map_or_else(Password::empty, Password::new),
        &TaskContext::new(),
    )?;
    // 7z 的加密标记在数据块上。目录和空流可能没有对应的数据块。
    let archive = reader.archive();
    Ok(archive
        .files
        .iter()
        .enumerate()
        .map(|(index, file)| to_core_entry(file, encrypted_stream(archive, index)))
        .collect())
}

fn test_entries(
    archive: &Path,
    password: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let mut reader = open_reader(
        archive,
        password.map_or_else(Password::empty, Password::new),
        ctx,
    )?;
    let mut scratch = vec![0u8; CHUNK];
    let result = reader.for_each_entries(|entry, data| {
        if !entry.is_directory {
            drain_with_buffer(data, ctx, &mut scratch)
                .map_err(|e| SzError::Other(e.to_string().into()))?;
        }
        Ok(true)
    });
    ctx.check_cancel()?;
    result.map_err(|e| map_error(e, archive))
}

/// 追加、删除和重命名共用写回逻辑，避免把完整归档写入多卷集的首卷。
pub(crate) fn publish_rewrite(
    tmp: &Path,
    archive: &Path,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    ctx.check_cancel()?;
    if let Some(staged) = stage_split(tmp, archive, ctx)? {
        return mzip_core::storage::publish_file_set(&staged.replacements, &staged.obsolete);
    }
    sync_output(tmp)?;
    ctx.check_cancel()?;
    fs::rename(tmp, archive).map_err(|e| MzipError::io("移动 7z 压缩包失败", e))
}

pub(crate) fn stage_split(
    tmp: &Path,
    archive: &Path,
    ctx: &TaskContext,
) -> Result<Option<volume::StagedVolumes>, MzipError> {
    if volume::is_first_volume(archive) {
        let base = volume::volume_base(archive);
        if volume::volume_path(&base, 2).try_exists()? {
            let size = archive.metadata()?.len();
            if size < volume::MIN_VOLUME_SIZE {
                return Err(MzipError::UnsupportedFeature(
                    "无法按小于 1024 字节的卷大小重写 7z".into(),
                ));
            }
            return volume::stage_volumes(tmp, &base, size, false, ctx).map(Some);
        }
    }
    Ok(None)
}

fn extract_entries(
    archive: &Path,
    target: &Path,
    options: &ExtractOptions,
    ctx: &TaskContext,
) -> Result<ExtractSummary, MzipError> {
    let password = match &options.password {
        Some(p) => Password::new(p),
        None => Password::empty(),
    };
    let mut reader = open_reader(archive, password, ctx)?;

    // 条目选择：options.entries = Some(list) 时只解命中条目（目录选择器 =
    // 整棵子树，空选择集 = 0 条目，空字符串选择器 = 整包）；None 解全部。
    // 预检与进度总量均基于命中集合，被过滤条目不计入解压结果。
    let matches = options.entry_matcher();
    let entries = &reader.archive().files;
    let selected: Vec<&SzEntry> = entries.iter().filter(|e| matches(&e.name)).collect();

    // 声明值预检：条目数与展开总大小（诚实头部的快速失败）。
    let file_count = selected.iter().filter(|e| !e.is_directory).count() as u64;
    if let Some(max) = options.limits.max_entries {
        if selected.len() as u64 > max {
            return Err(MzipError::LimitExceeded {
                message: format!("条目数 {} 超过上限 {max}", selected.len()),
            });
        }
    }
    let declared_total = selected
        .iter()
        .try_fold(0_u64, |total, entry| total.checked_add(entry.size))
        .ok_or_else(|| MzipError::LimitExceeded {
            message: "归档声明的展开总大小溢出".into(),
        })?;
    if let Some(max) = options.limits.max_total_size {
        if declared_total > max {
            return Err(MzipError::LimitExceeded {
                message: format!("声明展开总大小 {declared_total} 字节超过上限 {max} 字节"),
            });
        }
    }

    fs::create_dir_all(target)
        .map_err(|e| MzipError::io(format!("创建目标目录失败：{}", target.display()), e))?;

    let mut summary = ExtractSummary::default();
    let mut progress = Progress::new(ProgressPhase::Extracting);
    progress.entries_total = Some(file_count);
    progress.bytes_total = Some(declared_total);
    ctx.emit(&progress);

    // 实际输出上限（写入前强制，不信任声明大小）。
    let cap_entry = options.limits.max_entry_output;
    let cap_total = options.limits.max_total_output;

    // for_each_entries 的回调签名是 sevenz 的 Result，错误经槽位传出。
    let mut abort: Option<MzipError> = None;
    let mut bytes_done: u64 = 0;
    let mut entries_done: u64 = 0;
    let mut created_dirs: Vec<(PathBuf, Option<u64>)> = Vec::new();

    let iter = reader.for_each_entries(|entry, data| {
        if abort.is_some() {
            return Ok(false);
        }
        // 条目选择集过滤：被过滤的条目不计入结果，但其数据流仍需
        // 读空以保持解码器状态推进（取消在 drain 内逐块检查）。
        if !matches(&entry.name) {
            if let Err(e) = drain(data, ctx) {
                abort = Some(e);
                return Ok(false);
            }
            return Ok(true);
        }
        let base = Progress {
            phase: ProgressPhase::Extracting,
            entries_total: Some(file_count),
            entries_done,
            bytes_total: Some(declared_total),
            bytes_done,
            bytes_written: 0,
            current: Some(entry.name.clone()),
        };
        match extract_entry(
            entry,
            data,
            target,
            options,
            ctx,
            &base,
            cap_entry,
            cap_total,
            &mut summary,
            &mut bytes_done,
            &mut created_dirs,
        ) {
            Control::Continue => {
                if !entry.is_directory {
                    entries_done += 1;
                }
                ctx.emit(&Progress {
                    entries_done,
                    bytes_done,
                    bytes_written: 0,
                    ..base.clone()
                });
                Ok(true)
            }
            Control::Stop(err) => {
                abort = Some(err);
                Ok(false)
            }
        }
    });

    if let Some(err) = abort {
        return Err(err);
    }
    iter.map_err(|e| map_error(e, archive))?;
    restore_directory_times(created_dirs)?;
    Ok(summary)
}

fn restore_directory_times(directories: Vec<(PathBuf, Option<u64>)>) -> Result<(), MzipError> {
    for (path, modified) in directories.into_iter().rev() {
        restore_modified_time(&path, modified)?;
    }
    Ok(())
}

fn resolve_output(
    output: &Path,
    policy: OverwritePolicy,
    split: bool,
) -> Result<PathBuf, MzipError> {
    if !mzip_core::path::archive_output_exists(output, split) {
        return Ok(output.to_path_buf());
    }
    match policy {
        OverwritePolicy::Overwrite => Ok(output.to_path_buf()),
        OverwritePolicy::Skip => Err(MzipError::InvalidInput {
            path: output.to_path_buf(),
            message: "输出文件已存在，按跳过策略未创建".to_owned(),
        }),
        OverwritePolicy::AutoRename => Ok(mzip_core::path::unique_archive_output(output, split)),
        OverwritePolicy::Ask => Err(MzipError::OverwriteUnresolved {
            path: output.to_path_buf(),
        }),
    }
}

/// 把 `archive` 中未命中删除集合的条目全部解压并重新压缩到 `tmp`
///
/// 性能限制：sevenz-rust2 没有原始数据复制，重写等价于整包解压 +
/// 重新创建，大压缩包删除条目的耗时接近重新创建；条目的时间戳等
/// 属性随元数据保留。
pub(crate) fn rewrite_archive(
    archive: &Path,
    tmp: &Path,
    selector: &ExtractOptions,
    rename: Option<(&str, &str)>,
    password: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let mut reader = open_reader(
        archive,
        password.map_or_else(Password::empty, Password::new),
        ctx,
    )?;
    let writer = write_existing(archive, &mut reader, tmp, selector, rename, password, ctx)?;
    writer
        .finish()
        .map_err(|e| MzipError::io("完成 7z 压缩包失败", std::io::Error::other(e.to_string())))?;
    Ok(())
}

fn configure_writer(writer: &mut ArchiveWriter<fs::File>, password: Option<&str>) {
    let mut methods = Vec::with_capacity(2);
    if let Some(password) = password {
        methods.push(AesEncoderOptions::new(Password::new(password)).into());
    }
    methods.push(EncoderMethod::LZMA2.into());
    writer.set_content_methods(methods);
}

// 两端共用的密码可能只属于其中一端。保留原条目的加密状态，避免把另一个包的明文文件一并加密。
fn write_existing(
    archive: &Path,
    reader: &mut ArchiveReader<mzip_core::volume::VolumeReader>,
    tmp: &Path,
    selector: &ExtractOptions,
    rename: Option<(&str, &str)>,
    password: Option<&str>,
    ctx: &TaskContext,
) -> Result<ArchiveWriter<fs::File>, MzipError> {
    let metadata = reader.archive();
    let encrypted = metadata
        .files
        .iter()
        .enumerate()
        .filter(|(index, _)| encrypted_stream(metadata, *index))
        .map(|(_, entry)| entry.name.clone())
        .collect::<std::collections::HashSet<_>>();
    if !encrypted.is_empty() && password.is_none_or(str::is_empty) {
        return Err(MzipError::PasswordRequired {
            path: archive.to_owned(),
        });
    }
    let mut writer = ArchiveWriter::create(tmp).map_err(|e| {
        MzipError::io(
            format!("创建 7z 临时文件失败：{}", tmp.display()),
            std::io::Error::other(e.to_string()),
        )
    })?;
    let protected_header = password.is_some() && header_encrypted(archive, ctx)?;
    writer.set_encrypt_header(protected_header);
    let mut protected_stream = false;
    // for_each_entries 的回调签名是 sevenz 的 Result，错误经槽位传出。
    let mut abort: Option<MzipError> = None;
    let deleted = selector.entry_matcher();
    let iter = reader.for_each_entries(|entry, data| {
        if abort.is_some() {
            return Ok(false);
        }
        if let Err(e) = ctx.check_cancel() {
            abort = Some(e);
            return Ok(false);
        }
        // 命中删除集合：读空数据流保持解码器推进后跳过。
        if deleted(&entry.name) {
            if let Err(e) = drain(data, ctx) {
                abort = Some(e);
                return Ok(false);
            }
            return Ok(true);
        }
        let protect = encrypted.contains(&entry.name);
        if protect != protected_stream {
            configure_writer(&mut writer, if protect { password } else { None });
            protected_stream = protect;
        }
        let mut renamed;
        let entry = match rename {
            Some((from, to)) if name_matches(&entry.name, from) => {
                renamed = entry.clone();
                renamed.name = replace_entry_prefix(&entry.name, from, to);
                &renamed
            }
            _ => entry,
        };
        let push = if entry.is_directory || entry.is_anti_item {
            drain(data, ctx).and_then(|()| push_entry(&mut writer, entry, None))
        } else {
            push_entry(&mut writer, entry, Some(data))
        };
        match push {
            Ok(()) => Ok(true),
            Err(e) => {
                abort = Some(e);
                Ok(false)
            }
        }
    });
    if let Some(err) = abort {
        return Err(err);
    }
    iter.map_err(|e| map_error(e, archive))?;
    // 后续追加的内容和加密文件名均使用本次提供的密码。
    if password.is_some() && !protected_stream {
        configure_writer(&mut writer, password);
    }
    Ok(writer)
}

/// `ArchiveWriter::push_archive_entry` 的错误映射包装。
fn push_entry(
    writer: &mut ArchiveWriter<std::fs::File>,
    entry: &SzEntry,
    data: Option<&mut dyn Read>,
) -> Result<(), MzipError> {
    writer
        .push_archive_entry(entry.clone(), data)
        .map(|_| ())
        .map_err(|e| {
            MzipError::io(
                format!("写入 7z 条目失败：{}", entry.name),
                std::io::Error::other(e.to_string()),
            )
        })
}

/// 追加条目的整包重写：把 `archive` 的全部条目解压后重新压缩到 `tmp`，
/// 随后把 `inputs` 按创建语义写入（固实 / AES 沿用 `options`）。
///
/// - 加密压缩包用 `options.password` 打开，未提供密码或密码错误在打开
///   阶段即返回 `PasswordRequired` / `WrongPassword`；
/// - 性能限制与删除一致（无原始数据复制，整包解压 + 重新压缩）；重写后
///   原固实块的块结构不保留（条目改为独立压缩），条目顺序可能与原包不同；
/// - 写入前检查本批条目和原包内的重名冲突。
pub(crate) fn rewrite_add_entries(
    archive: &Path,
    tmp: &Path,
    files: &[(PathBuf, String)],
    options: &CreateOptions,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let password = match &options.password {
        Some(p) => Password::new(p),
        None => Password::empty(),
    };
    let mut reader = open_reader(archive, password, ctx)?;
    let existing = reader
        .archive()
        .files
        .iter()
        .map(|entry| {
            if entry.is_directory && !entry.name.ends_with('/') {
                std::borrow::Cow::Owned(format!("{}/", entry.name))
            } else {
                std::borrow::Cow::Borrowed(entry.name.as_str())
            }
        })
        .collect::<Vec<_>>();
    mzip_core::transfer::check_conflicts(
        archive,
        existing.iter().map(AsRef::as_ref),
        files.iter().map(|(_, name)| name.as_str()),
    )?;
    let mut writer = write_existing(
        archive,
        &mut reader,
        tmp,
        &delete_selector(&[]),
        None,
        options.password.as_deref(),
        ctx,
    )?;
    if options.solid {
        push_solid(&mut writer, files, ctx)?;
    } else {
        for (path, name) in files {
            ctx.check_cancel()?;
            push_input(&mut writer, path, name)?;
        }
    }
    writer
        .finish()
        .map_err(|e| MzipError::io("完成 7z 压缩包失败", std::io::Error::other(e.to_string())))?;
    Ok(())
}

/// 单个条目的解压：目录创建、文件临时写入 + 原子替换、跳过记录。
#[allow(clippy::too_many_arguments)]
fn extract_entry(
    entry: &SzEntry,
    data: &mut dyn Read,
    target: &Path,
    options: &ExtractOptions,
    ctx: &TaskContext,
    base: &Progress,
    cap_entry: Option<u64>,
    cap_total: Option<u64>,
    summary: &mut ExtractSummary,
    bytes_done: &mut u64,
    created_dirs: &mut Vec<(PathBuf, Option<u64>)>,
) -> Control {
    if entry.is_anti_item {
        summary.skip(&entry.name, "反条目（删除标记），已跳过");
        return Control::Continue;
    }

    let rel = match sanitize_entry_path(&entry.name) {
        Ok(rel) => rel,
        Err(e) => {
            let reason = e.to_string();
            summary.skip(&entry.name, reason);
            return Control::Continue;
        }
    };
    if let Some(max_len) = options.limits.max_path_len {
        if rel.as_os_str().len() > max_len {
            summary.skip(&entry.name, "路径长度超过限制");
            return Control::Continue;
        }
    }

    if let Err(e) = mzip_core::path::ensure_no_symlink_ancestor(target, &rel) {
        summary.skip(&entry.name, e.to_string());
        return Control::Continue;
    }
    let dest = target.join(&rel);
    if entry.is_directory {
        if !options.keep_empty_dirs {
            return Control::Continue;
        }
        let created = !dest.exists();
        if let Err(e) = fs::create_dir_all(&dest) {
            summary.skip(&entry.name, format!("创建目录失败：{e}"));
            return Control::Continue;
        }
        summary.dirs_created += 1;
        if created {
            created_dirs.push((dest, entry_modified(entry)));
        }
        return Control::Continue;
    }

    let dest = match resolve_collision(&dest, options.overwrite) {
        Ok(Collision::WriteTo(path)) => path,
        Ok(Collision::Skip(reason)) => {
            // 冲突跳过的条目仍需读空数据流，保持解码器状态推进。
            if drain(data, ctx).is_err() {
                summary.skip(&entry.name, "读取数据失败（跳过条目时）");
            } else {
                summary.skip(&entry.name, reason);
                *bytes_done += entry.size;
            }
            return Control::Continue;
        }
        Err(err) => return Control::Stop(err),
    };

    // 先确保父目录存在（7z 的文件条目可能先于其目录条目出现），再写同目录临时文件。
    if let Some(parent) = dest.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            summary.skip(&entry.name, format!("创建父目录失败：{e}"));
            return Control::Continue;
        }
    }
    let tmp_path = match temporary_output(&dest) {
        Ok(path) => path,
        Err(err) => return Control::Stop(err),
    };
    let write = fs::File::create(&tmp_path)
        .map_err(|e| MzipError::io("创建解压临时文件失败", e))
        .and_then(|file| write_entry_data(entry, data, ctx, base, cap_entry, cap_total, file));

    match write {
        Ok(n) => {
            // std::fs::rename 在 Windows 上同样替换已存在的目标文件。
            match fs::rename(&tmp_path, &dest) {
                Ok(()) => {
                    if let Err(err) = restore_modified_time(&dest, entry_modified(entry)) {
                        return Control::Stop(err);
                    }
                    summary.files_written += 1;
                    summary.bytes_written += n;
                    *bytes_done += n;
                }
                Err(e) => {
                    summary.skip(&entry.name, format!("替换目标文件失败：{e}"));
                }
            }
        }
        Err(err @ MzipError::Cancelled) => return Control::Stop(err),
        Err(err @ MzipError::LimitExceeded { .. }) => {
            return Control::Stop(err);
        }
        Err(err) => {
            if err.is_storage_full() {
                return Control::Stop(err);
            }
            // 提供了密码却解码失败（InvalidData）：按错密码中止。7z 加密流
            // 的错误密码不报"密码错"，只会表现为解出乱码后解码器报
            // InvalidData；静默跳过会让错误密码"成功"产出空结果
            let with_password = options.password.as_deref().is_some_and(|p| !p.is_empty());
            // 带密码时解码流读取失败按错密码中止（错误密码解出的乱码在
            // 解码器里报 InvalidData/UnexpectedEof 等，形态不唯一，统一按
            // context 识别）；静默跳过会让错误密码"成功"产出空结果
            if with_password
                && matches!(&err, MzipError::Io { context, .. }
                    if context == DECODE_READ_FAILURE)
            {
                return Control::Stop(MzipError::WrongPassword);
            }
            summary.skip(&entry.name, err.to_string());
        }
    }
    Control::Continue
}

/// 解码流读取失败的 context 标识（错密码 / 数据损坏的统一入口，
/// 带密码场景下按错密码中止）。
const DECODE_READ_FAILURE: &str = "读取压缩数据失败";

/// 把一个条目的数据流写入临时文件：块级取消检查 + 实际输出上限（写入前强制）。
#[allow(clippy::too_many_arguments)]
fn write_entry_data(
    entry: &SzEntry,
    data: &mut dyn Read,
    ctx: &TaskContext,
    base: &Progress,
    cap_entry: Option<u64>,
    cap_total: Option<u64>,
    mut file: impl Write,
) -> Result<u64, MzipError> {
    let mut buf = vec![0u8; CHUNK];
    let mut done: u64 = 0;
    loop {
        ctx.check_cancel()?;
        let n = data
            .read(&mut buf)
            .map_err(|e| MzipError::io(DECODE_READ_FAILURE, e))?;
        if n == 0 {
            break;
        }
        let next = done.saturating_add(n as u64);
        if let Some(max) = cap_entry {
            if next > max {
                return Err(MzipError::LimitExceeded {
                    message: format!(
                        "条目 {} 实际解压输出 {next} 字节超过单条目上限 {max} 字节",
                        entry.name
                    ),
                });
            }
        }
        if let Some(max) = cap_total {
            let task_next = base.bytes_done.saturating_add(next);
            if task_next > max {
                return Err(MzipError::LimitExceeded {
                    message: format!(
                        "任务累计实际写入 {task_next} 字节超过上限 {max} 字节（条目 {}）",
                        entry.name
                    ),
                });
            }
        }
        file.write_all(&buf[..n])
            .map_err(|e| MzipError::io("写入数据失败", e))?;
        done = next;
        ctx.emit(&Progress {
            bytes_done: base.bytes_done.saturating_add(done),
            ..base.clone()
        });
    }
    if done != entry.size {
        return Err(MzipError::Io {
            context: "解压数据长度与条目声明不一致".into(),
            source: None,
        });
    }
    file.flush()
        .map_err(|e| MzipError::io("写入数据失败（flush）", e))?;
    Ok(done)
}

/// 目录始终合并；文件冲突按策略处理。
enum Collision {
    WriteTo(PathBuf),
    Skip(String),
}

fn resolve_collision(dest: &Path, policy: OverwritePolicy) -> Result<Collision, MzipError> {
    if !dest.exists() {
        return Ok(Collision::WriteTo(dest.to_path_buf()));
    }
    match policy {
        OverwritePolicy::Overwrite => Ok(Collision::WriteTo(dest.to_path_buf())),
        OverwritePolicy::Skip => Ok(Collision::Skip("目标已存在，按策略跳过".to_owned())),
        OverwritePolicy::AutoRename => Ok(Collision::WriteTo(unique_sibling(dest))),
        OverwritePolicy::Ask => Err(MzipError::OverwriteUnresolved {
            path: dest.to_path_buf(),
        }),
    }
}

/// `a.txt` → `a (2).txt`，直到不冲突。
fn unique_sibling(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned());
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    for n in 2..u32::MAX {
        let name = match &ext {
            Some(ext) => format!("{stem} ({n}).{ext}"),
            None => format!("{stem} ({n})"),
        };
        let candidate = dir.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    path.to_path_buf()
}

/// 读空数据流（跳过条目时推进解码器）。
fn drain(data: &mut dyn Read, ctx: &TaskContext) -> Result<(), MzipError> {
    drain_with_buffer(data, ctx, &mut [0; 8192])
}

fn drain_with_buffer(
    data: &mut dyn Read,
    ctx: &TaskContext,
    buf: &mut [u8],
) -> Result<(), MzipError> {
    loop {
        ctx.check_cancel()?;
        let n = data
            .read(buf)
            .map_err(|e| MzipError::io(DECODE_READ_FAILURE, e))?;
        if n == 0 {
            return Ok(());
        }
    }
}

/// sevenz 错误 → mzip 错误模型（按值匹配，错误移入 source 链）。
pub(crate) fn map_error(err: SzError, archive: &Path) -> MzipError {
    match err {
        SzError::PasswordRequired => MzipError::PasswordRequired {
            path: archive.to_path_buf(),
        },
        SzError::MaybeBadPassword(_) => MzipError::WrongPassword,
        SzError::Io(e, _) if e.kind() == ErrorKind::InvalidData => MzipError::InvalidArchive {
            path: archive.to_path_buf(),
            message: "数据解码失败".to_owned(),
            source: Some(Box::new(e)),
        },
        SzError::Io(e, _) if e.kind() == ErrorKind::NotFound => MzipError::not_found(archive),
        SzError::Io(e, msg) => MzipError::Io {
            context: format!("7z 归档读取失败：{msg}"),
            source: Some(Box::new(e)),
        },
        other => MzipError::InvalidArchive {
            path: archive.to_path_buf(),
            message: format!("7z 归档读取失败：{other}"),
            source: None,
        },
    }
}

fn entry_modified(entry: &SzEntry) -> Option<u64> {
    entry.has_last_modified_date.then(|| {
        SystemTime::from(entry.last_modified_date)
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|duration| duration.as_secs())
    })?
}

/// sevenz 条目 → core 条目。目录名补 `/` 结尾，与 ZIP 后端口径一致。
fn to_core_entry(e: &SzEntry, is_encrypted: bool) -> ArchiveEntry {
    let mut name = e.name.clone();
    if e.is_directory && !name.ends_with('/') {
        name.push('/');
    }
    let modified = entry_modified(e);
    ArchiveEntry {
        name,
        kind: if e.is_directory {
            EntryKind::Directory
        } else {
            EntryKind::File
        },
        size: e.size,
        compressed_size: e.compressed_size,
        modified,
        crc32: e.has_crc.then_some(u32::try_from(e.crc).unwrap_or(0)),
        is_encrypted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn output_progress_crosses_four_gib_without_allocating_the_file() {
        let size = (1_u64 << 32) + 17;
        let entry = SzEntry {
            size,
            ..SzEntry::default()
        };
        let base = Progress::new(ProgressPhase::Extracting);
        let mut data = io::repeat(0).take(size);
        let count = write_entry_data(
            &entry,
            &mut data,
            &TaskContext::new(),
            &base,
            Some(size),
            Some(size),
            io::sink(),
        )
        .unwrap();
        assert_eq!(count, size);
    }

    #[test]
    fn partial_write_then_disk_full_is_not_reported_as_complete() {
        struct LimitedDisk(usize);
        impl Write for LimitedDisk {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if self.0 == 0 {
                    return Err(ErrorKind::StorageFull.into());
                }
                let n = self.0.min(buf.len());
                self.0 -= n;
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let entry = SzEntry {
            size: 512,
            ..SzEntry::default()
        };
        let mut data = io::repeat(0).take(entry.size);
        let err = write_entry_data(
            &entry,
            &mut data,
            &TaskContext::new(),
            &Progress::new(ProgressPhase::Extracting),
            None,
            None,
            LimitedDisk(128),
        )
        .unwrap_err();
        assert!(err.is_storage_full());
        assert!(err.to_string().contains("磁盘空间不足"));
    }
}
