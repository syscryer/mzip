//! ZIP 解压：条目选择、安全预检、逐条目解包、冲突策略与临时文件原子替换。

use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use mzip_core::backend::ExtractSummary;
use mzip_core::error::MzipError;
use mzip_core::options::{ExtractOptions, OverwritePolicy, SafetyLimits};
use mzip_core::path::{
    ensure_no_symlink_ancestor, restore_modified_time, sanitize_entry_path, unique_sibling,
};
use mzip_core::progress::{Progress, ProgressPhase, TaskContext};

use crate::util::{
    OutputCaps, cleanup_temp, copy_counting, create_temp_file, is_symlink_mode, remap_read_error,
    zip_error,
};

use crate::backend::ZipReader;

pub(crate) fn extract(
    zip: &mut ZipReader,
    infos: &[(String, u64)],
    archive: &Path,
    target: &Path,
    options: &ExtractOptions,
    password: Option<&str>,
    ctx: &TaskContext,
) -> Result<ExtractSummary, MzipError> {
    // 条目选择：options.entries = Some(list) 时只解命中条目（目录选择器 =
    // 整棵子树，空选择集 = 0 条目，空字符串选择器 = 整包）；None 解全部。
    // 被过滤条目不计入预检、进度总量与解压结果。
    let matches = options.entry_matcher();
    let selected: Vec<usize> = (0..infos.len()).filter(|&i| matches(&infos[i].0)).collect();
    // 安全预检与进度总量均基于过滤后的命中集合。
    // 声明大小可以被伪造，实际输出在写入时按 OutputCaps 二次强制。
    let entries_total = u64::try_from(selected.len()).unwrap_or(u64::MAX);
    let bytes_total: u64 = selected.iter().map(|&i| infos[i].1).sum();
    precheck_limits(entries_total, bytes_total, &options.limits)?;
    let caps = OutputCaps {
        entry: options.limits.max_entry_output,
        total: options.limits.max_total_output,
    };

    fs::create_dir_all(target)
        .map_err(|e| MzipError::io(format!("创建解压目录失败：{}", target.display()), e))?;

    let mut summary = ExtractSummary::default();
    let mut created_dirs: Vec<(PathBuf, Option<u64>)> = Vec::new(); // 相对路径与修改时间
    let mut bytes_done: u64 = 0;
    let mut entries_done: u64 = 0;

    for &i in &selected {
        ctx.check_cancel()?;
        let base = Progress {
            phase: ProgressPhase::Extracting,
            entries_total: Some(entries_total),
            entries_done,
            bytes_total: Some(bytes_total),
            bytes_done,
            bytes_written: 0,
            current: None,
        };

        // 加密条目：有密码走解密读取（AES / 传统 ZipCrypto 均支持，
        // 密码错误映射 WrongPassword），无密码由 zip_error 映射
        // PasswordRequired；未加密条目传入密码会被 zip crate 静默忽略。
        let mut file = match password.filter(|p| !p.is_empty()) {
            Some(password) => zip
                .by_index_decrypt(i, password.as_bytes())
                .map_err(|e| zip_error(archive, e))?,
            None => zip.by_index(i).map_err(|e| zip_error(archive, e))?,
        };
        let raw_name = infos[i].0.clone();
        let modified = file.last_modified().and_then(crate::datetime::zip_to_unix);
        let base = base.with_current(raw_name.clone());
        ctx.emit(&base);

        let rel = match sanitize_entry_path(&raw_name) {
            Ok(rel) => rel,
            Err(e) => {
                summary.skip(raw_name.as_str(), e.to_string());
                entries_done += 1;
                continue;
            }
        };
        if let Some(max_len) = options.limits.max_path_len {
            if rel.as_os_str().len() > max_len {
                summary.skip(&raw_name, "路径长度超过限制");
                entries_done += 1;
                continue;
            }
        }

        if file.is_dir() {
            extract_dir(
                &rel,
                target,
                &mut summary,
                &mut created_dirs,
                &file,
                modified,
            );
        } else if is_symlink_mode(file.unix_mode()) {
            extract_symlink(
                &rel,
                target,
                options,
                &mut summary,
                &mut bytes_done,
                &mut file,
                &base,
                ctx,
                caps,
            )
            .map_err(|e| remap_read_error(archive, e))?;
        } else {
            extract_file(
                &rel,
                target,
                options,
                &mut summary,
                &mut bytes_done,
                &mut file,
                &base,
                ctx,
                &raw_name,
                caps,
                modified,
            )
            .map_err(|e| remap_read_error(archive, e))?;
        }
        entries_done += 1;
    }

    finalize_directories(target, options.keep_empty_dirs, &created_dirs)?;
    emit_final_progress(ctx, entries_total, entries_done, bytes_total, bytes_done);
    Ok(summary)
}

fn finalize_directories(
    target: &Path,
    keep_empty_dirs: bool,
    created_dirs: &[(PathBuf, Option<u64>)],
) -> Result<(), MzipError> {
    for (rel, modified) in created_dirs.iter().rev() {
        let dest = target.join(rel);
        if !keep_empty_dirs && fs::remove_dir(&dest).is_ok() {
            continue;
        }
        restore_modified_time(&dest, *modified)?;
    }
    Ok(())
}

fn emit_final_progress(
    ctx: &TaskContext,
    entries_total: u64,
    entries_done: u64,
    bytes_total: u64,
    bytes_done: u64,
) {
    ctx.emit(&Progress {
        phase: ProgressPhase::Finalizing,
        entries_total: Some(entries_total),
        entries_done,
        bytes_total: Some(bytes_total),
        bytes_done,
        bytes_written: 0,
        current: None,
    });
}

/// 声明值预检：命中条目数与展开总大小（诚实头部的快速失败）。
///
/// # Errors
/// 超出 [`SafetyLimits`] 声明上限时返回 [`MzipError::LimitExceeded`]。
fn precheck_limits(
    entries_total: u64,
    bytes_total: u64,
    limits: &SafetyLimits,
) -> Result<(), MzipError> {
    if let Some(max) = limits.max_entries {
        if entries_total > max {
            return Err(MzipError::LimitExceeded {
                message: format!("条目数 {entries_total} 超过上限 {max}"),
            });
        }
    }
    if let Some(max) = limits.max_total_size {
        if bytes_total > max {
            return Err(MzipError::LimitExceeded {
                message: format!("展开总大小 {bytes_total} 字节超过上限 {max} 字节"),
            });
        }
    }
    Ok(())
}

/// 目录条目：已存在则合并，新创建的目录登记供空目录清理。
fn extract_dir<R: std::io::Read>(
    rel: &Path,
    target: &Path,
    summary: &mut ExtractSummary,
    created_dirs: &mut Vec<(PathBuf, Option<u64>)>,
    file: &zip::read::ZipFile<'_, R>,
    modified: Option<u64>,
) {
    if let Err(e) = ensure_no_symlink_ancestor(target, rel) {
        summary.skip(file.name(), e.to_string());
        return;
    }
    let dest = target.join(rel);
    if !dest.exists() {
        if let Err(e) = fs::create_dir_all(&dest) {
            summary.skip(file.name(), format!("创建目录失败：{e}"));
            return;
        }
        summary.dirs_created += 1;
        created_dirs.push((rel.to_path_buf(), modified));
    }
}

/// 普通文件条目：临时文件写入（读取时 CRC 自动校验）→ 原子替换。
///
/// 写入过程受 `caps` 硬限制：超限返回
/// [`MzipError::LimitExceeded`](mzip_core::MzipError::LimitExceeded)，
/// 临时文件被清理，目标文件不会落盘。
#[allow(clippy::too_many_arguments)]
fn extract_file<R: std::io::Read>(
    rel: &Path,
    target: &Path,
    options: &ExtractOptions,
    summary: &mut ExtractSummary,
    bytes_done: &mut u64,
    file: &mut zip::read::ZipFile<'_, R>,
    base: &Progress,
    ctx: &TaskContext,
    raw_name: &str,
    caps: OutputCaps,
    modified: Option<u64>,
) -> Result<(), MzipError> {
    if let Err(e) = ensure_no_symlink_ancestor(target, rel) {
        summary.skip(raw_name, e.to_string());
        return Ok(());
    }
    let dest = target.join(rel);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| MzipError::io(format!("创建目录失败：{}", parent.display()), e))?;
    }

    let dest = match resolve_collision(&dest, options.overwrite)? {
        Collision::Skip(reason) => {
            summary.skip(raw_name, reason);
            return Ok(());
        }
        Collision::WriteTo(path) => path,
    };

    let (tmp_file, tmp_path) = create_temp_file(dest.parent().unwrap_or(target), "")?;
    let write = (|| -> Result<u64, MzipError> {
        let mut writer = BufWriter::new(tmp_file);
        let n = copy_counting(file, &mut writer, ctx, base, caps, None)?;
        writer
            .flush()
            .map_err(|e| MzipError::io("写入解压文件失败", e))?;
        writer
            .get_ref()
            .sync_all()
            .map_err(|e| MzipError::io("刷新解压文件失败", e))?;
        Ok(n)
    })();

    let result = match write {
        Ok(n) => rename_into_place(&tmp_path, &dest, options.overwrite)
            .map(|()| n)
            .map_err(|e| {
                if is_invalid_filename(&e) {
                    MzipError::InvalidInput {
                        path: dest.clone(),
                        message: "文件名在当前系统不可用".to_string(),
                    }
                } else {
                    e
                }
            }),
        Err(e) => Err(e),
    };

    match result {
        Ok(n) => {
            restore_modified_time(&dest, modified)?;
            *bytes_done += n;
            summary.bytes_written += n;
            summary.files_written += 1;
        }
        Err(e) => {
            cleanup_temp(&tmp_path);
            if let MzipError::InvalidInput { .. } = e {
                summary.skip(raw_name, "文件名在当前系统不可用");
            } else {
                return Err(e);
            }
        }
    }
    Ok(())
}

/// 符号链接条目。
///
/// - Unix：目标规范化后必须在解压根目录内，创建真实符号链接；
/// - Windows：以普通文本文件保存链接目标（第一阶段限制）。
///
/// 链接目标载荷同样受 `caps` 硬限制（内存与累计写入），超限返回
/// [`MzipError::LimitExceeded`](mzip_core::MzipError::LimitExceeded) 且不产生目标文件。
#[allow(clippy::too_many_arguments)]
fn extract_symlink<R: std::io::Read>(
    rel: &Path,
    target: &Path,
    options: &ExtractOptions,
    summary: &mut ExtractSummary,
    bytes_done: &mut u64,
    file: &mut zip::read::ZipFile<'_, R>,
    base: &Progress,
    ctx: &TaskContext,
    caps: OutputCaps,
) -> Result<(), MzipError> {
    let raw_name = base
        .current
        .clone()
        .unwrap_or_else(|| file.name().to_owned());
    let mut bytes = Vec::new();
    let n = copy_counting(file, &mut bytes, ctx, base, caps, None)?;
    *bytes_done += n;

    if let Err(e) = ensure_no_symlink_ancestor(target, rel) {
        summary.skip(raw_name.as_str(), e.to_string());
        return Ok(());
    }
    let dest = target.join(rel);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| MzipError::io(format!("创建目录失败：{}", parent.display()), e))?;
    }
    let dest = match resolve_collision(&dest, options.overwrite)? {
        Collision::Skip(reason) => {
            summary.skip(raw_name.as_str(), reason);
            return Ok(());
        }
        Collision::WriteTo(path) => path,
    };

    let text = String::from_utf8(bytes).map_err(|_| MzipError::UnsafePath {
        entry: raw_name.clone(),
        reason: "符号链接目标不是有效 UTF-8".to_string(),
    })?;

    #[cfg(unix)]
    {
        match sanitize_entry_path(&text) {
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
                summary.skip(raw_name.as_str(), format!("符号链接目标不安全：{e}"));
            }
        }
    }
    #[cfg(not(unix))]
    {
        let (tmp_file, tmp_path) = create_temp_file(dest.parent().unwrap_or(target), "")?;
        let write = (|| -> Result<(), MzipError> {
            let mut writer = BufWriter::new(tmp_file);
            writer
                .write_all(text.as_bytes())
                .map_err(|e| MzipError::io("写入符号链接文本失败", e))?;
            writer
                .flush()
                .map_err(|e| MzipError::io("写入符号链接文本失败", e))?;
            writer
                .get_ref()
                .sync_all()
                .map_err(|e| MzipError::io("刷新符号链接文本失败", e))?;
            Ok(())
        })();
        match write.and_then(|()| rename_into_place(&tmp_path, &dest, options.overwrite)) {
            Ok(()) => {
                summary.files_written += 1;
                summary.skip(
                    raw_name.as_str(),
                    "Windows 第一阶段：符号链接以文本文件保存",
                );
            }
            Err(e) => {
                cleanup_temp(&tmp_path);
                return Err(e);
            }
        }
    }
    Ok(())
}

enum Collision {
    /// 跳过并记录该原因。
    Skip(String),
    /// 写入该路径（可能是自动重命名后的新路径）。
    WriteTo(PathBuf),
}

/// 按覆盖策略解析目标路径冲突。
///
/// # Errors
/// 策略为 `Ask` 且目标已占用时返回 [`MzipError::OverwriteUnresolved`]。
fn resolve_collision(dest: &Path, policy: OverwritePolicy) -> Result<Collision, MzipError> {
    if dest.symlink_metadata().is_err() {
        return Ok(Collision::WriteTo(dest.to_path_buf()));
    }
    match policy {
        OverwritePolicy::Overwrite => {
            if dest.is_dir() {
                Ok(Collision::Skip(
                    "目标路径是目录，无法覆盖为文件".to_string(),
                ))
            } else {
                Ok(Collision::WriteTo(dest.to_path_buf()))
            }
        }
        OverwritePolicy::Skip => Ok(Collision::Skip("目标已存在，按策略跳过".to_string())),
        OverwritePolicy::AutoRename => Ok(Collision::WriteTo(unique_sibling(dest))),
        OverwritePolicy::Ask => Err(MzipError::OverwriteUnresolved {
            path: dest.to_path_buf(),
        }),
    }
}

/// 直接替换解压文件，失败时不删除旧目标。
fn rename_into_place(
    tmp_path: &Path,
    dest: &Path,
    _policy: OverwritePolicy,
) -> Result<(), MzipError> {
    let context = format!("写入解压文件失败：{}", dest.display());
    fs::rename(tmp_path, dest).map_err(|e| MzipError::io(context, e))
}

#[allow(clippy::incompatible_msrv)] // ErrorKind::InvalidFilename 于 1.87 稳定，workspace MSRV 为 1.85
fn is_invalid_filename(e: &MzipError) -> bool {
    match e {
        MzipError::Io {
            source: Some(src), ..
        } => src
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::InvalidFilename),
        _ => false,
    }
}
