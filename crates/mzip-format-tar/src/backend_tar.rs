//! [`ArchiveBackend`] 的 TAR 实现：明文与 gzip/bzip2/xz/Zstandard/LZ4 组合流的
//! 创建、列举、解压与完整性测试。

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use mzip_core::backend::{ArchiveBackend, ExtractSummary};
use mzip_core::entry::{ArchiveEntry, EntryKind};
use mzip_core::error::MzipError;
use mzip_core::format::ArchiveFormat;
use mzip_core::options::{CreateOptions, ExtractOptions, OverwritePolicy};
use mzip_core::path::{ensure_no_symlink_ancestor, restore_modified_time, sanitize_entry_path};
use mzip_core::progress::{Progress, ProgressPhase, TaskContext};

use crate::codec::{self, Codec};
use crate::util::{
    Collision, OutputCaps, cleanup_temp, copy_counting, create_temp_file, open_archive_file,
    remap_read_error, rename_into_place, resolve_collision, sync_and_replace,
};

/// TAR 后端：`.tar` 及 `.tar.gz/.tgz`、`.tar.bz2/.tbz/.tbz2`、`.tar.xz/.txz/.tar.zst/.tar.zstd/.tzst/.tar.lz4`
/// 组合流（按扩展名选择解码/编码器）。
#[derive(Debug, Default)]
pub struct TarBackend;

impl ArchiveBackend for TarBackend {
    fn format(&self) -> ArchiveFormat {
        ArchiveFormat::Tar
    }

    fn list(&self, archive: &Path) -> Result<Vec<ArchiveEntry>, MzipError> {
        let file = open_archive_file(archive)?;
        let codec = codec::tar_codec(archive)?;
        codec::with_decoded(
            file,
            codec,
            None,
            None,
            |reader| {
                let mut tar = tar::Archive::new(reader);
                let mut entries = Vec::new();
                for entry in tar.entries().map_err(|e| invalid_tar(archive, e))? {
                    let entry = entry.map_err(|e| invalid_tar(archive, e))?;
                    if entry.header().entry_type().is_pax_global_extensions() {
                        continue;
                    }
                    entries.push(to_core_entry(&entry));
                }
                Ok(entries)
            },
            |e| invalid_tar(archive, e),
        )
    }

    fn extract(
        &self,
        archive: &Path,
        target: &Path,
        options: &ExtractOptions,
        ctx: &TaskContext,
    ) -> Result<ExtractSummary, MzipError> {
        let file = open_archive_file(archive)?;
        let codec = codec::tar_codec(archive)?;
        let caps = OutputCaps::from_limits(options);
        let mut pending = Vec::new();
        fs::create_dir_all(target)
            .map_err(|e| MzipError::io(format!("创建解压目录失败：{}", target.display()), e))?;

        let mut summary = ExtractSummary::default();
        let mut created_dirs: Vec<(PathBuf, Option<u64>)> = Vec::new();
        let mut bytes_done: u64 = 0;
        let mut entries_seen: u64 = 0;
        let mut declared_total: u64 = 0;
        // 流式格式无法预知条目总数与总大小，进度只有当前条目与累计字节。
        let progress = Progress::new(ProgressPhase::Extracting);
        ctx.emit(&progress);
        let matches = options.entry_matcher();
        codec::with_decoded(
            file,
            codec,
            Some(ctx),
            options.limits.max_total_output,
            |reader| {
                let mut tar = tar::Archive::new(reader);

                for entry in tar.entries().map_err(|e| invalid_tar(archive, e))? {
                    ctx.check_cancel()?;
                    let mut entry = entry.map_err(|e| invalid_tar(archive, e))?;
                    if entry.header().entry_type().is_pax_global_extensions() {
                        continue;
                    }
                    let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
                    // 条目选择：未命中的条目不解压；数据由迭代器读空跳过。
                    if !matches(&name) {
                        continue;
                    }

                    // 声明值增量预检（流式格式无头部总表，逐条累计）。
                    entries_seen += 1;
                    if let Some(max) = options.limits.max_entries {
                        if entries_seen > max {
                            return Err(MzipError::LimitExceeded {
                                message: format!("条目数 {entries_seen} 超过上限 {max}"),
                            });
                        }
                    }
                    declared_total = declared_total.checked_add(entry.size()).ok_or_else(|| {
                        MzipError::LimitExceeded {
                            message: "展开大小溢出".into(),
                        }
                    })?;
                    if let Some(max) = options.limits.max_total_size {
                        if declared_total > max {
                            return Err(MzipError::LimitExceeded {
                                message: format!(
                                    "展开总大小 {declared_total} 字节超过上限 {max} 字节"
                                ),
                            });
                        }
                    }

                    let mut base = progress.clone().with_current(name.clone());
                    base.bytes_done = bytes_done;
                    ctx.emit(&base);
                    extract_one(
                        &mut entry,
                        &name,
                        archive,
                        target,
                        options,
                        ctx,
                        &base,
                        caps,
                        &mut summary,
                        &mut created_dirs,
                        &mut bytes_done,
                        codec.verify_before_publish().then_some(&mut pending),
                    )?;
                }
                Ok(())
            },
            |e| invalid_tar(archive, e),
        )?;
        for item in pending {
            ctx.check_cancel()?;
            item.publish(target, options, &mut summary)?;
        }

        for (rel, modified) in created_dirs.iter().rev() {
            let dest = target.join(rel);
            if !options.keep_empty_dirs && fs::remove_dir(&dest).is_ok() {
                continue;
            }
            restore_modified_time(&dest, *modified)?;
        }

        ctx.emit(&Progress {
            phase: ProgressPhase::Finalizing,
            bytes_done,
            bytes_written: 0,
            ..progress
        });
        Ok(summary)
    }

    fn create(
        &self,
        output: &Path,
        inputs: &[PathBuf],
        options: &CreateOptions,
        ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        if options.password.is_some() {
            return Err(MzipError::UnsupportedFeature(
                "TAR 格式不支持密码加密".to_owned(),
            ));
        }
        if inputs.is_empty() {
            return Err(MzipError::InvalidInput {
                path: output.to_path_buf(),
                message: "至少需要一个输入路径".to_owned(),
            });
        }
        let codec = codec::tar_codec(output)?;
        ctx.emit(&Progress::new(ProgressPhase::Preparing));
        let plan = plan_entries(inputs, options.overwrite)?;

        let entries_total = u64::try_from(plan.len()).unwrap_or(u64::MAX);
        let bytes_total: u64 = plan.iter().map(|e| e.size).sum();

        let Some(final_output) = resolve_output(output, options.overwrite)? else {
            return Ok(()); // Skip：保留现有压缩包，任务成功
        };
        let parent = final_output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), ToOwned::to_owned);
        fs::create_dir_all(&parent)
            .map_err(|e| MzipError::io(format!("创建输出目录失败：{}", parent.display()), e))?;

        let (tmp_file, tmp_path) = create_temp_file(&parent, ".tar")?;
        let write = write_tar(
            tmp_file,
            codec,
            &plan,
            options,
            ctx,
            entries_total,
            bytes_total,
        );
        match write {
            Ok(()) => {
                if let Err(e) = sync_and_replace(&tmp_path, &final_output) {
                    cleanup_temp(&tmp_path);
                    return Err(e);
                }
                ctx.emit(&Progress {
                    phase: ProgressPhase::Finalizing,
                    entries_total: Some(entries_total),
                    entries_done: entries_total,
                    bytes_total: Some(bytes_total),
                    bytes_done: bytes_total,
                    bytes_written: 0,
                    current: None,
                });
                Ok(())
            }
            Err(e) => {
                cleanup_temp(&tmp_path);
                Err(e)
            }
        }
    }

    fn test(&self, archive: &Path, ctx: &TaskContext) -> Result<(), MzipError> {
        let file = open_archive_file(archive)?;
        let codec = codec::tar_codec(archive)?;
        codec::with_decoded(
            file,
            codec,
            Some(ctx),
            None,
            |reader| {
                let mut tar = tar::Archive::new(reader);
                let mut sink = std::io::sink();
                let progress = Progress::new(ProgressPhase::Testing);
                ctx.emit(&progress);
                for entry in tar.entries().map_err(|e| invalid_tar(archive, e))? {
                    ctx.check_cancel()?;
                    let mut entry = entry.map_err(|e| invalid_tar(archive, e))?;
                    if entry.header().entry_type().is_pax_global_extensions() {
                        continue;
                    }
                    let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
                    // TAR 头部无 CRC：完整性 = 全量数据可完整解出；
                    // 组合流的 CRC 由 gzip/bzip2/xz 解码器在校验尾部自动完成。
                    let base = progress.clone().with_current(name);
                    copy_counting(&mut entry, &mut sink, ctx, &base, OutputCaps::default())
                        .map_err(|e| remap_read_error(archive, e))?;
                }
                Ok(())
            },
            |e| invalid_tar(archive, e),
        )
    }
}

/// tar 条目 → core 条目。目录名补 `/` 结尾，与 ZIP/7z 后端口径一致。
fn to_core_entry<R: Read>(entry: &tar::Entry<'_, R>) -> ArchiveEntry {
    let mut name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
    let etype = entry.header().entry_type();
    let is_dir = etype.is_dir() || name.ends_with('/');
    if is_dir && !name.ends_with('/') {
        name.push('/');
    }
    let kind = if is_dir {
        EntryKind::Directory
    } else if etype.is_symlink() {
        EntryKind::Symlink
    } else if etype.is_file() || etype.is_contiguous() {
        EntryKind::File
    } else {
        // 硬链接、FIFO、设备节点与 GNU 稀疏等特殊条目，第一阶段不落地。
        EntryKind::Other
    };
    let mtime = entry.header().mtime().unwrap_or(0);
    ArchiveEntry {
        name,
        kind,
        size: entry.size(),
        compressed_size: 0, // 流式格式无法按条目给出压缩后大小
        modified: (mtime > 0).then_some(mtime),
        crc32: None,
        is_encrypted: false,
    }
}

/// 单个条目的解压：目录创建、符号链接处理、文件临时写入 + 原子替换。
#[allow(clippy::too_many_arguments)]
fn extract_one<R: Read>(
    entry: &mut tar::Entry<'_, R>,
    name: &str,
    archive: &Path,
    target: &Path,
    options: &ExtractOptions,
    ctx: &TaskContext,
    base: &Progress,
    caps: OutputCaps,
    summary: &mut ExtractSummary,
    created_dirs: &mut Vec<(PathBuf, Option<u64>)>,
    bytes_done: &mut u64,
    pending: Option<&mut Vec<Pending>>,
) -> Result<(), MzipError> {
    let etype = entry.header().entry_type();
    let modified = entry.header().mtime().ok();
    if etype.is_dir() || name.ends_with('/') {
        extract_dir_entry(name, target, summary, created_dirs, modified);
        return Ok(());
    }
    if !(etype.is_symlink() || etype.is_file() || etype.is_contiguous()) {
        summary.skip(name, "特殊条目（硬链接/设备等）第一阶段不支持解压");
        return Ok(());
    }

    let rel = match sanitize_entry_path(name) {
        Ok(rel) => rel,
        Err(e) => {
            summary.skip(name, e.to_string());
            return Ok(());
        }
    };
    if let Some(max_len) = options.limits.max_path_len {
        if rel.as_os_str().len() > max_len {
            summary.skip(name, "路径长度超过限制");
            return Ok(());
        }
    }

    if etype.is_symlink() {
        if let Some(link) = entry.link_name().map_err(|e| invalid_tar(archive, e))? {
            let text = link.to_string_lossy().into_owned();
            if let Some(items) = pending {
                items.push(Pending::Link {
                    name: name.into(),
                    rel,
                    text,
                });
            } else {
                extract_symlink_entry(&text, name, &rel, target, options, summary)?;
            }
        } else {
            summary.skip(name, "符号链接条目缺少链接目标");
        }
        return Ok(());
    }

    if let Err(e) = ensure_no_symlink_ancestor(target, &rel) {
        summary.skip(name, e.to_string());
        return Ok(());
    }
    let dest = target.join(&rel);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| MzipError::io(format!("创建目录失败：{}", parent.display()), e))?;
    }
    let dest = match resolve_collision(&dest, options.overwrite)? {
        Collision::Skip(reason) => {
            summary.skip(name, reason);
            return Ok(());
        }
        Collision::WriteTo(path) => path,
    };

    let mut file = tempfile::NamedTempFile::new_in(dest.parent().unwrap_or(target))?;
    let n = copy_counting(entry, &mut file, ctx, base, caps)
        .map_err(|e| remap_read_error(archive, e))?;
    *bytes_done += n;
    let path = file.into_temp_path();
    restore_modified_time(&path, modified)?;
    if let Some(items) = pending {
        items.push(Pending::File {
            name: name.into(),
            rel,
            path,
            n,
        });
    } else {
        rename_into_place(&path, &dest, options.overwrite)?;
        summary.bytes_written += n;
        summary.files_written += 1;
    }
    Ok(())
}

// 压缩流尾部校验成功后才发布选中的文件，失败由 TempPath 自动清理。
enum Pending {
    File {
        name: String,
        rel: PathBuf,
        path: tempfile::TempPath,
        n: u64,
    },
    Link {
        name: String,
        rel: PathBuf,
        text: String,
    },
}
impl Pending {
    fn publish(
        self,
        target: &Path,
        options: &ExtractOptions,
        summary: &mut ExtractSummary,
    ) -> Result<(), MzipError> {
        match self {
            Self::Link { name, rel, text } => {
                extract_symlink_entry(&text, &name, &rel, target, options, summary)
            }
            Self::File { name, rel, path, n } => {
                ensure_no_symlink_ancestor(target, &rel)?;
                match resolve_collision(&target.join(rel), options.overwrite)? {
                    Collision::Skip(reason) => summary.skip(name, reason),
                    Collision::WriteTo(dest) => {
                        rename_into_place(&path, &dest, options.overwrite)?;
                        summary.bytes_written += n;
                        summary.files_written += 1;
                    }
                }
                Ok(())
            }
        }
    }
}

fn extract_dir_entry(
    name: &str,
    target: &Path,
    summary: &mut ExtractSummary,
    created_dirs: &mut Vec<(PathBuf, Option<u64>)>,
    modified: Option<u64>,
) {
    let rel = match sanitize_entry_path(name) {
        Ok(rel) => rel,
        Err(e) => {
            summary.skip(name, e.to_string());
            return;
        }
    };
    if let Err(e) = ensure_no_symlink_ancestor(target, &rel) {
        summary.skip(name, e.to_string());
        return;
    }
    let dest = target.join(&rel);
    if !dest.exists() {
        if let Err(e) = fs::create_dir_all(&dest) {
            summary.skip(name, format!("创建目录失败：{e}"));
            return;
        }
        summary.dirs_created += 1;
        created_dirs.push((rel, modified));
    }
}

/// 符号链接条目：Unix 创建真实链接（目标须在解压根目录内）；
/// Windows 以普通文本文件保存链接目标（与 ZIP 后端口径一致）。
fn extract_symlink_entry(
    text: &str,
    name: &str,
    rel: &Path,
    target: &Path,
    options: &ExtractOptions,
    summary: &mut ExtractSummary,
) -> Result<(), MzipError> {
    if let Err(e) = ensure_no_symlink_ancestor(target, rel) {
        summary.skip(name, e.to_string());
        return Ok(());
    }
    let dest = target.join(rel);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| MzipError::io(format!("创建目录失败：{}", parent.display()), e))?;
    }
    let dest = match resolve_collision(&dest, options.overwrite)? {
        Collision::Skip(reason) => {
            summary.skip(name, reason);
            return Ok(());
        }
        Collision::WriteTo(path) => path,
    };

    #[cfg(unix)]
    {
        match sanitize_entry_path(text) {
            Ok(link_target) => {
                if dest.symlink_metadata().is_ok() {
                    // 仅 Overwrite 策略会走到已存在的路径
                    fs::remove_file(&dest).map_err(|e| MzipError::io("移除旧符号链接失败", e))?;
                }
                std::os::unix::fs::symlink(&link_target, &dest).map_err(|e| {
                    MzipError::io(format!("创建符号链接失败：{}", dest.display()), e)
                })?;
                summary.files_written += 1;
            }
            Err(e) => {
                summary.skip(name, format!("符号链接目标不安全：{e}"));
            }
        }
    }
    #[cfg(not(unix))]
    {
        use std::io::Write as _;
        let (tmp_file, tmp_path) = create_temp_file(dest.parent().unwrap_or(target), "")?;
        let write = (|| -> Result<(), MzipError> {
            let mut w = std::io::BufWriter::new(tmp_file);
            w.write_all(text.as_bytes())
                .map_err(|e| MzipError::io("写入符号链接文本失败", e))?;
            w.flush()
                .map_err(|e| MzipError::io("写入符号链接文本失败", e))?;
            Ok(())
        })();
        match write.and_then(|()| rename_into_place(&tmp_path, &dest, options.overwrite)) {
            Ok(()) => {
                summary.files_written += 1;
                summary.skip(name, "Windows 第一阶段：符号链接以文本文件保存");
            }
            Err(e) => {
                cleanup_temp(&tmp_path);
                return Err(e);
            }
        }
    }
    Ok(())
}

/// io 错误 → “压缩包无效或已损坏”。
fn invalid_tar(archive: &Path, err: std::io::Error) -> MzipError {
    MzipError::InvalidArchive {
        path: archive.to_path_buf(),
        message: "TAR 数据读取失败".to_owned(),
        source: Some(Box::new(err)),
    }
}

/// 输出冲突策略；`Ok(None)` 表示按 Skip 策略保留现有压缩包。
fn resolve_output(output: &Path, policy: OverwritePolicy) -> Result<Option<PathBuf>, MzipError> {
    if !output.exists() {
        return Ok(Some(output.to_path_buf()));
    }
    match policy {
        OverwritePolicy::Ask => Err(MzipError::OverwriteUnresolved {
            path: output.to_path_buf(),
        }),
        OverwritePolicy::Skip => Ok(None),
        OverwritePolicy::Overwrite => Ok(Some(output.to_path_buf())),
        OverwritePolicy::AutoRename => Ok(Some(mzip_core::path::unique_sibling(output))),
    }
}

/// 一个待写入条目（与 mzip-format-zip 的创建规划同构）。
struct PlannedEntry {
    /// 压缩包内名称（`/` 分隔，目录以 `/` 结尾）。
    name: String,
    /// 磁盘来源路径。
    source: PathBuf,
    kind: PlannedKind,
    size: u64,
    /// 修改时间（Unix 秒）。
    modified: Option<u64>,
}

enum PlannedKind {
    File,
    Directory,
}

/// 遍历输入，展开为扁平条目计划：目录递归、mtime 保留、
/// 多输入同名条目按策略处理（AutoRename 自动改名，其余报错）。
fn plan_entries(
    inputs: &[PathBuf],
    policy: OverwritePolicy,
) -> Result<Vec<PlannedEntry>, MzipError> {
    let mut plan = Vec::new();
    let mut state = PlanState {
        visited_dirs: std::collections::HashSet::new(),
        used_names: std::collections::HashSet::new(),
        policy,
    };
    for input in inputs {
        if !input.exists() {
            return Err(MzipError::not_found(input));
        }
        plan_input(input, "", &mut plan, &mut state)?;
    }
    Ok(plan)
}

struct PlanState {
    /// 目录符号链接/联接环防护：同一真实目录只收录一次。
    visited_dirs: std::collections::HashSet<PathBuf>,
    /// 已分配的条目名（目录名含结尾 `/`）。
    used_names: std::collections::HashSet<String>,
    policy: OverwritePolicy,
}

fn plan_input(
    path: &Path,
    prefix: &str,
    plan: &mut Vec<PlannedEntry>,
    state: &mut PlanState,
) -> Result<(), MzipError> {
    let base = path.file_name().map_or_else(
        || {
            Err(MzipError::InvalidInput {
                path: path.to_path_buf(),
                message: "无法确定输入条目名称".to_string(),
            })
        },
        |n| Ok(n.to_string_lossy().into_owned()),
    )?;

    let lstat = fs::symlink_metadata(path)
        .map_err(|e| MzipError::io(format!("读取输入失败：{}", path.display()), e))?;

    // Unix 符号链接保留为链接条目；Windows 链接/联接跟随目标处理。
    #[cfg(unix)]
    if lstat.file_type().is_symlink() {
        let name = claim_name(state, format!("{prefix}{base}"))?;
        plan.push(PlannedEntry {
            name,
            source: path.to_path_buf(),
            kind: PlannedKind::File, // TAR 符号链接按 header 类型写入，见 write_plan
            size: 0,
            modified: mtime_of(&lstat),
        });
        return Ok(());
    }

    let meta = if lstat.file_type().is_symlink() {
        fs::metadata(path)
            .map_err(|e| MzipError::io(format!("读取链接目标失败：{}", path.display()), e))?
    } else {
        lstat
    };

    if meta.is_dir() {
        let canonical = path
            .canonicalize()
            .map_err(|e| MzipError::io(format!("解析目录失败：{}", path.display()), e))?;
        if !state.visited_dirs.insert(canonical) {
            return Ok(()); // 符号链接环，跳过重复分支
        }
        let name = claim_name(state, format!("{prefix}{base}/"))?;
        plan.push(PlannedEntry {
            name: name.clone(),
            source: path.to_path_buf(),
            kind: PlannedKind::Directory,
            size: 0,
            modified: mtime_of(&meta),
        });
        let child_prefix = name; // name 已含结尾 '/'
        let mut children: Vec<PathBuf> = fs::read_dir(path)
            .map_err(|e| MzipError::io(format!("读取目录失败：{}", path.display()), e))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        children.sort(); // 稳定归档顺序
        for child in children {
            plan_input(&child, &child_prefix, plan, state)?;
        }
    } else {
        let name = claim_name(state, format!("{prefix}{base}"))?;
        plan.push(PlannedEntry {
            name,
            source: path.to_path_buf(),
            kind: PlannedKind::File,
            size: meta.len(),
            modified: mtime_of(&meta),
        });
    }
    Ok(())
}

fn mtime_of(meta: &fs::Metadata) -> Option<u64> {
    meta.modified().ok().and_then(|t| {
        t.duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs())
    })
}

fn claim_name(state: &mut PlanState, candidate: String) -> Result<String, MzipError> {
    if state.used_names.insert(candidate.clone()) {
        return Ok(candidate);
    }
    match state.policy {
        OverwritePolicy::AutoRename => {
            let renamed = unique_archive_name(&candidate, &state.used_names);
            state.used_names.insert(renamed.clone());
            Ok(renamed)
        }
        _ => Err(MzipError::InvalidInput {
            path: PathBuf::from(&candidate),
            message: "多个输入产生同名条目，请调整选择或使用自动重命名策略".to_string(),
        }),
    }
}

/// `a.txt` → `a (2).txt`，直到不冲突（归档命名空间内）。
fn unique_archive_name(candidate: &str, used: &std::collections::HashSet<String>) -> String {
    let (base, slash) = match candidate.strip_suffix('/') {
        Some(b) => (b, "/"),
        None => (candidate, ""),
    };
    let (stem, ext) = match base.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, format!(".{e}")),
        _ => (base, String::new()),
    };
    for n in 2..1000 {
        let renamed = format!("{stem} ({n}){ext}{slash}");
        if !used.contains(&renamed) {
            return renamed;
        }
    }
    candidate.to_string()
}

/// 读取输入文件时的进度包装：块级取消（Err 中止写入）+ 进度上报。
struct CountingSource {
    file: fs::File,
    ctx: TaskContext,
    base: Progress,
    done: u64,
}

impl Read for CountingSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.ctx.check_cancel().is_err() {
            return Err(std::io::Error::other("任务已取消"));
        }
        let n = self.file.read(buf)?;
        self.done = self.done.saturating_add(n as u64);
        self.ctx.emit(&Progress {
            bytes_done: self.base.bytes_done + self.done,
            bytes_written: 0,
            ..self.base.clone()
        });
        Ok(n)
    }
}

/// 把条目计划写成 TAR（含组合流编码），写入 `tmp_path`。
#[allow(clippy::too_many_arguments)]
fn write_tar(
    tmp_file: std::fs::File,
    codec: Codec,
    plan: &[PlannedEntry],
    options: &CreateOptions,
    ctx: &TaskContext,
    entries_total: u64,
    bytes_total: u64,
) -> Result<(), MzipError> {
    let sink = codec::tar_sink(tmp_file, codec, options.level)?;
    let mut builder = tar::Builder::new(sink);
    let mut bytes_done: u64 = 0;
    for (idx, entry) in plan.iter().enumerate() {
        ctx.check_cancel()?;
        let base = Progress {
            phase: ProgressPhase::Creating,
            entries_total: Some(entries_total),
            entries_done: idx as u64,
            bytes_total: Some(bytes_total),
            bytes_done,
            bytes_written: 0,
            current: Some(entry.name.clone()),
        };
        ctx.emit(&base);
        bytes_done += append_plan_entry(&mut builder, entry, ctx, &base)?;
    }
    builder
        .finish()
        .map_err(|e| MzipError::io("完成 TAR 数据写入失败", e))?;
    let sink = builder
        .into_inner()
        .map_err(|e| MzipError::io("完成 TAR 数据写入失败", e))?;
    codec::finish_sink(sink)
}

/// 写入单个条目，返回该条目的字节数。
fn append_plan_entry<W: std::io::Write>(
    builder: &mut tar::Builder<W>,
    entry: &PlannedEntry,
    ctx: &TaskContext,
    base: &Progress,
) -> Result<u64, MzipError> {
    let mut header = tar::Header::new_gnu();
    header.set_mode(if matches!(entry.kind, PlannedKind::Directory) {
        0o755
    } else {
        0o644
    });
    if let Some(secs) = entry.modified {
        header.set_mtime(secs);
    }
    let map_err = |name: &str, e: std::io::Error| {
        if ctx.check_cancel().is_err() {
            MzipError::Cancelled
        } else {
            MzipError::io(format!("写入 TAR 条目失败：{name}"), e)
        }
    };

    // Unix 符号链接（source 是链接路径）：以 Symlink 头部写入目标。
    #[cfg(unix)]
    if entry
        .source
        .symlink_metadata()
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        let target = fs::read_link(&entry.source).map_err(|e| {
            MzipError::io(format!("读取符号链接失败：{}", entry.source.display()), e)
        })?;
        header.set_size(0);
        header.set_entry_type(tar::EntryType::Symlink);
        builder
            .append_link(&mut header, entry.name.trim_end_matches('/'), target)
            .map_err(|e| map_err(&entry.name, e))?;
        return Ok(0);
    }

    match entry.kind {
        PlannedKind::Directory => {
            header.set_size(0);
            header.set_entry_type(tar::EntryType::Directory);
            builder
                .append_data(
                    &mut header,
                    entry.name.trim_end_matches('/'),
                    std::io::empty(),
                )
                .map_err(|e| map_err(&entry.name, e))?;
            Ok(0)
        }
        PlannedKind::File => {
            let file = fs::File::open(&entry.source).map_err(|e| {
                MzipError::io(format!("打开输入文件失败：{}", entry.source.display()), e)
            })?;
            header.set_size(entry.size);
            header.set_entry_type(tar::EntryType::Regular);
            let source = CountingSource {
                file,
                ctx: ctx.clone(),
                base: base.clone(),
                done: 0,
            };
            builder
                .append_data(&mut header, entry.name.as_str(), source)
                .map_err(|e| map_err(&entry.name, e))?;
            Ok(entry.size)
        }
    }
}
