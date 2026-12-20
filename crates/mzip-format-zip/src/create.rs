//! ZIP 创建：输入规划、临时文件写入与原子替换。

use std::collections::HashSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use mzip_core::error::MzipError;
use mzip_core::options::{CompressionLevel, CreateOptions, OverwritePolicy};
use mzip_core::path::{archive_output_exists, unique_archive_output};
use mzip_core::progress::{Progress, ProgressPhase, TaskContext};
use zip::CompressionMethod;
use zip::write::FullFileOptions;

use crate::datetime::unix_to_zip;
use crate::util::{OutputCaps, cleanup_temp, copy_counting, create_temp_file};

/// ZIP 归档注释长度上限（中央目录末尾注释字段为 u16）。
pub(crate) const MAX_COMMENT_LEN: usize = u16::MAX as usize;

/// 一个待写入条目。
pub(crate) struct PlannedEntry {
    /// 压缩包内名称（`/` 分隔，目录以 `/` 结尾）。
    pub(crate) name: String,
    /// 磁盘来源路径。
    pub(crate) source: PathBuf,
    pub(crate) kind: PlannedKind,
    pub(crate) size: u64,
    /// 修改时间（Unix 秒）。
    pub(crate) modified: Option<u64>,
}

pub(crate) enum PlannedKind {
    File,
    Directory,
    #[cfg(unix)]
    Symlink,
}

pub(crate) fn create(
    output: &Path,
    inputs: &[PathBuf],
    options: &CreateOptions,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    if let Some(comment) = &options.comment {
        if comment.len() > MAX_COMMENT_LEN {
            return Err(MzipError::InvalidInput {
                path: output.to_path_buf(),
                message: format!(
                    "注释长度 {} 超过 ZIP 上限 {MAX_COMMENT_LEN} 字节",
                    comment.len()
                ),
            });
        }
    }
    ctx.emit(&Progress::new(ProgressPhase::Preparing));
    let plan = plan_entries(inputs, options.overwrite, HashSet::new())?;

    let entries_total = u64::try_from(plan.len()).unwrap_or(u64::MAX);
    let bytes_total: u64 = plan.iter().map(|e| e.size).sum();

    // 输出冲突策略；`Skip` 直接成功返回，保留现有压缩包。
    let Some(final_output) =
        resolve_output_path(output, options.overwrite, options.volume.is_some())?
    else {
        return Ok(());
    };

    let parent = final_output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), ToOwned::to_owned);
    fs::create_dir_all(&parent)
        .map_err(|e| MzipError::io(format!("创建输出目录失败：{}", parent.display()), e))?;

    let (tmp_file, tmp_path) = create_temp_file(&parent, ".zip")?;
    match write_archive(
        tmp_file,
        &tmp_path,
        &plan,
        options,
        ctx,
        entries_total,
        bytes_total,
    ) {
        Ok(()) => {
            // 新卷全部写入暂存目录后再发布，切分失败不触碰旧包和旧卷。
            if let Some(size) = options
                .volume
                .filter(|&s| s >= crate::volume::MIN_VOLUME_SIZE)
            {
                let result = crate::volume::split_into_volumes(&tmp_path, &final_output, size, ctx);
                cleanup_temp(&tmp_path);
                result?;
            } else {
                // 低于最小卷大小：明确拒绝而不是静默产出单包
                if options
                    .volume
                    .is_some_and(|e| e < crate::volume::MIN_VOLUME_SIZE)
                {
                    cleanup_temp(&tmp_path);
                    return Err(MzipError::InvalidInput {
                        path: final_output.clone(),
                        message: format!("分卷大小至少 {} 字节", crate::volume::MIN_VOLUME_SIZE),
                    });
                }
                // 落盘后再替换，保证断电/中断不留半成品。
                if let Err(e) = sync_and_replace(&tmp_path, &final_output) {
                    cleanup_temp(&tmp_path);
                    return Err(e);
                }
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

/// 计算最终输出路径；`Ok(None)` 表示按策略跳过。
fn resolve_output_path(
    output: &Path,
    policy: OverwritePolicy,
    split: bool,
) -> Result<Option<PathBuf>, MzipError> {
    if !archive_output_exists(output, split) {
        return Ok(Some(output.to_path_buf()));
    }
    match policy {
        OverwritePolicy::Ask => Err(MzipError::OverwriteUnresolved {
            path: output.to_path_buf(),
        }),
        OverwritePolicy::Skip => Ok(None),
        OverwritePolicy::Overwrite => Ok(Some(output.to_path_buf())),
        OverwritePolicy::AutoRename => Ok(Some(unique_archive_output(output, split))),
    }
}

/// 临时文件刷盘后直接替换输出；改名失败时保留原文件。
pub(crate) fn sync_and_replace(tmp_path: &Path, final_output: &Path) -> Result<(), MzipError> {
    let file = File::options()
        .write(true)
        .open(tmp_path)
        .map_err(|e| MzipError::io("打开临时文件失败", e))?;
    file.sync_all()
        .map_err(|e| MzipError::io("刷新临时文件到磁盘失败", e))?;
    drop(file);
    if final_output.is_dir() {
        return Err(MzipError::InvalidInput {
            path: final_output.to_path_buf(),
            message: "输出路径是目录".to_string(),
        });
    }
    fs::rename(tmp_path, final_output)
        .map_err(|e| MzipError::io(format!("写入压缩包失败：{}", final_output.display()), e))
}

/// 规划上下文：环防护、已用条目名与冲突策略。
struct PlanState {
    /// 目录符号链接/联接环防护：同一真实目录只收录一次。
    visited_dirs: HashSet<PathBuf>,
    /// 已分配的条目名（目录名含结尾 `/`）。
    used_names: HashSet<String>,
    policy: OverwritePolicy,
}

/// 遍历输入，展开为扁平条目计划。
///
/// `used_names` 为已占用的条目名种子（追加条目场景传入原包条目名，
/// 创建场景传空集）；多个输入产生同名条目时：`AutoRename` 自动改为
/// `name (2).ext`（目录重命名会同步到其子树前缀）；其余策略返回明确
/// 错误，由上层先决策。
pub(crate) fn plan_entries(
    inputs: &[PathBuf],
    policy: OverwritePolicy,
    used_names: HashSet<String>,
) -> Result<Vec<PlannedEntry>, MzipError> {
    let mut plan = Vec::new();
    let mut state = PlanState {
        visited_dirs: HashSet::new(),
        used_names,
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

/// 在归档命名空间里为 `candidate`（可能以 `/` 结尾的完整条目名）取一个不冲突的名字。
fn unique_archive_name(candidate: &str, used: &HashSet<String>) -> String {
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
            kind: PlannedKind::Symlink,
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
        let child_prefix = name.clone(); // name 已含结尾 '/'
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

/// 压缩等级 → zip 方法与等级。
fn level_method(level: CompressionLevel) -> (CompressionMethod, Option<i64>) {
    match level {
        CompressionLevel::Store => (CompressionMethod::Stored, None),
        CompressionLevel::Fast => (CompressionMethod::Deflated, Some(1_i64)),
        CompressionLevel::Normal => (CompressionMethod::Deflated, Some(6_i64)),
        CompressionLevel::Maximum => (CompressionMethod::Deflated, Some(9_i64)),
    }
}

/// Info-ZIP 扩展时间戳 extra 字段（UT）的 header ID。
const UT_EXTRA_ID: u16 = 0x5455;

/// 构造 UT extra 字段载荷：flags=0b01（仅 mtime）+ Unix 秒（LE）。
///
/// DOS 时间只有 2 秒粒度且值域 [1980, 2107]；UT 字段以 Unix 秒保存完整
/// 精度，7-Zip / Info-ZIP 等工具读取时优先使用。秒值超出 u32 的极端
/// 时间戳跳过（调用方保证）。
fn ut_extra_payload(secs: u64) -> [u8; 5] {
    let mut payload = [0u8; 5];
    payload[0] = 0b0000_0001;
    payload[1..].copy_from_slice(&u32::try_from(secs).unwrap_or(0).to_le_bytes());
    payload
}

fn write_archive(
    file: File,
    out_path: &Path,
    plan: &[PlannedEntry],
    options: &CreateOptions,
    ctx: &TaskContext,
    entries_total: u64,
    bytes_total: u64,
) -> Result<(), MzipError> {
    let mut writer = zip::ZipWriter::new(file);
    write_entries(
        &mut writer,
        out_path,
        plan,
        options,
        ctx,
        entries_total,
        0,
        0,
        bytes_total,
    )?;
    if let Some(comment) = options.comment.as_deref().filter(|c| !c.is_empty()) {
        writer.set_comment(comment).map_err(zip_write_err)?;
    }
    let _ = writer.finish().map_err(zip_write_err)?;
    Ok(())
}

/// 把条目计划写入已存在的 `writer`（创建与追加共用）。
///
/// 进度为任务级累计：条目计数从 `entries_done_start` 起、字节计数从
/// `bytes_done_start` 起（追加场景先 `raw_copy` 原有条目再调用，计数衔接）。
/// 返回新写入的字节数（不含起始偏移）。
#[allow(clippy::too_many_arguments)] // 写入参数与追加偏移一一对应，聚合反而难读
pub(crate) fn write_entries(
    writer: &mut zip::ZipWriter<File>,
    out_path: &Path,
    plan: &[PlannedEntry],
    options: &CreateOptions,
    ctx: &TaskContext,
    entries_total: u64,
    entries_done_start: u64,
    bytes_done_start: u64,
    bytes_total: u64,
) -> Result<u64, MzipError> {
    let (method, level) = level_method(options.level);
    let mut bytes_done = bytes_done_start;

    for (idx, entry) in plan.iter().enumerate() {
        ctx.check_cancel()?;
        let base = Progress {
            phase: ProgressPhase::Creating,
            entries_total: Some(entries_total),
            entries_done: entries_done_start + idx as u64,
            bytes_total: Some(bytes_total),
            bytes_done,
            // 临时归档当前大小 = 「压缩后」动态口径
            bytes_written: crate::util::stat_len(out_path),
            current: Some(entry.name.clone()),
        };
        ctx.emit(&base);

        let opts = entry_options(entry, method, level, options.password.as_deref())?;

        match &entry.kind {
            PlannedKind::Directory => {
                writer
                    .add_directory(entry.name.clone(), opts)
                    .map_err(zip_write_err)?;
            }
            PlannedKind::File => {
                let source = File::open(&entry.source).map_err(|e| {
                    MzipError::io(format!("打开输入文件失败：{}", entry.source.display()), e)
                })?;
                writer
                    .start_file(entry.name.clone(), opts)
                    .map_err(zip_write_err)?;
                bytes_done += copy_counting(
                    source,
                    &mut *writer,
                    ctx,
                    &base,
                    OutputCaps::default(),
                    Some(out_path),
                )?;
            }
            #[cfg(unix)]
            PlannedKind::Symlink => {
                // add_symlink 由 zip crate 写入 S_IFLNK 标志并以 Stored 保存目标文本
                let target = fs::read_link(&entry.source).map_err(|e| {
                    MzipError::io(format!("读取符号链接失败：{}", entry.source.display()), e)
                })?;
                let target_text = target.to_string_lossy().into_owned();
                writer
                    .add_symlink(entry.name.clone(), target_text.clone(), opts)
                    .map_err(zip_write_err)?;
                bytes_done += target_text.len() as u64;
            }
        }
    }
    Ok(bytes_done - bytes_done_start)
}

/// 单条目的写入选项：压缩方法/等级、DOS mtime、UT 扩展时间戳与 AES 加密。
///
/// - 密码非空时文件/符号链接条目以 AES-256（AE-2）加密，压缩在加密
///   之前进行（等级照常生效）；目录条目无数据，不参与加密。
/// - `zip` crate 写入端只落 DOS 时间（2 秒粒度），UT extra 由这里手工
///   附加，保存完整秒级 Unix 时间戳。
///
/// 返回值借用 `password`（加密选项持有密码引用）。
fn entry_options<'a>(
    entry: &PlannedEntry,
    method: CompressionMethod,
    level: Option<i64>,
    password: Option<&'a str>,
) -> Result<zip::write::FileOptions<'a, zip::write::ExtendedFileOptions>, MzipError> {
    let mut opts = FullFileOptions::default()
        .compression_method(method)
        .compression_level(level);
    if let Some(secs) = entry.modified {
        opts = opts.last_modified_time(unix_to_zip(secs));
        // u32 秒值域到 2106 年，覆盖 DOS 值域（2107）之前的全部可用时间。
        if u32::try_from(secs).is_ok() {
            opts.add_extra_data(UT_EXTRA_ID, ut_extra_payload(secs), false)
                .map_err(zip_write_err)?;
        }
    }
    // 超过 4GiB 边界的条目显式启用 ZIP64。
    if entry.size > u64::from(u32::MAX) - 65_536 {
        opts = opts.large_file(true);
    }

    // 目录无数据流不加密；文件与符号链接（载荷为目标文本）按密码加密。
    let has_data = match &entry.kind {
        PlannedKind::Directory => false,
        #[cfg(unix)]
        PlannedKind::Symlink | PlannedKind::File => true,
        #[cfg(not(unix))]
        PlannedKind::File => true,
    };
    if !has_data {
        return Ok(opts.unix_permissions(0o755));
    }
    let opts = opts.unix_permissions(0o644);
    Ok(match password.filter(|p| !p.is_empty()) {
        // AES-256 + AE-2：不提供也不退化为 ZipCrypto（较弱的传统加密
        // 仅在读取端兼容，写入端一律 AES）。
        Some(password) => opts.with_aes_encryption(zip::AesMode::Aes256, password),
        None => opts,
    })
}

pub(crate) fn zip_write_err(err: zip::result::ZipError) -> MzipError {
    MzipError::Io {
        context: "写入 ZIP 数据失败".to_string(),
        source: Some(Box::new(err)),
    }
}
