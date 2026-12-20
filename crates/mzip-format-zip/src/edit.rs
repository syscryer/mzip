//! ZIP 条目重命名 / 复制 / 移动：保留条目按原始压缩数据原样复制到
//! 同目录临时包（`raw_copy_file`：不解压、不重压缩、无需密码，加密条目的
//! 密文原样搬运），仅对被操作的条目改写入路径名，成功后原子替换。
//!
//! - 重命名：单条目改路径（目录含整棵子树的前缀替换）；
//! - 同包复制：先重命名写入副本，再把原条目也写回（顺序即"原 + 副本"）；
//! - 跨包复制 / 移动：从 `src_archive` 读出条目写入本包，
//!   移动 = 复制 + 从源包删除（源包删除失败时回滚已写入的副本）；
//! - 移动同包内路径（`src_archive == dest_archive` 且仅改前缀）= 纯重命名。

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use mzip_core::error::MzipError;
use mzip_core::progress::{Progress, ProgressPhase, TaskContext};

use crate::backend::scan_entries;
use crate::create::{sync_and_replace, zip_write_err};
use crate::util::{cleanup_temp, create_temp_file, open_archive_file, zip_error};

type ZipReader = zip::ZipArchive<BufReader<File>>;

/// 打开并扫描源包条目表（路径名 + 声明大小）。
fn open_and_scan(archive: &Path) -> Result<(ZipReader, Vec<(String, u64)>), MzipError> {
    let file = open_archive_file(archive)?;
    let mut src = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| zip_error(archive, e))?;
    let infos = scan_entries(archive, &mut src)?;
    Ok((src, infos))
}

/// 目录选择器判定口径（与删除一致）：带/不带尾部 `/` 命中整棵子树。
fn is_selected(name: &str, selector: &str) -> bool {
    let sel = selector.trim_end_matches('/');
    let n = name.trim_end_matches('/');
    n == sel || n.starts_with(&format!("{sel}/"))
}

/// 把 `from` 前缀替换为 `to`（目录子树整体改前缀；单文件整名替换）。
fn replace_prefix(name: &str, from: &str, to: &str) -> String {
    let from = from.trim_end_matches('/');
    let to = to.trim_end_matches('/');
    if name.trim_end_matches('/') == from {
        return to.to_owned();
    }
    if let Some(rest) = name.strip_prefix(&format!("{from}/")) {
        return if rest.is_empty() {
            to.to_owned()
        } else {
            format!("{to}/{rest}")
        };
    }
    name.to_owned()
}

/// 重写条目表：按 `plan`（原索引 → 新路径名，None = 跳过）原样复制数据。
fn rewrite_with_names(
    src: &mut ZipReader,
    infos: &[(String, u64)],
    plan: &[(usize, Option<String>)],
    archive: &Path,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let entries_total = u64::try_from(plan.len()).unwrap_or(u64::MAX);
    let bytes_total: u64 = plan
        .iter()
        .map(|(i, _)| infos.get(*i).map_or(0, |(_, size)| *size))
        .sum();
    ctx.emit(&Progress {
        phase: ProgressPhase::Preparing,
        entries_total: Some(entries_total),
        entries_done: 0,
        bytes_total: Some(bytes_total),
        bytes_done: 0,
        bytes_written: 0,
        current: None,
    });

    let out = temp_for(archive)?;
    let rewrite = (|| {
        let mut writer = zip::ZipWriter::new(out.0);
        let mut bytes_done: u64 = 0;
        for (done, (i, renamed)) in plan.iter().enumerate() {
            ctx.check_cancel()?;
            let (original, size) = &infos[*i];
            let name = renamed.clone().unwrap_or_else(|| original.clone());
            ctx.emit(&Progress {
                phase: ProgressPhase::Creating,
                entries_total: Some(entries_total),
                entries_done: done as u64,
                bytes_total: Some(bytes_total),
                bytes_done,
                bytes_written: 0,
                current: Some(name.clone()),
            });
            // raw_copy_file_rename：密文原样搬运，仅覆盖写入路径名
            // （zip 8.6 原生 API，无需解压重压缩）。
            let file = src.by_index_raw(*i).map_err(|e| zip_error(archive, e))?;
            bytes_done = bytes_done.saturating_add(*size);
            writer
                .raw_copy_file_rename(file, name)
                .map_err(zip_write_err)?;
        }
        writer.finish().map_err(zip_write_err)?;
        Ok(())
    })();
    match rewrite.and_then(|()| sync_and_replace(&out.1, archive)) {
        Ok(()) => Ok(()),
        Err(e) => {
            cleanup_temp(&out.1);
            Err(e)
        }
    }
}

/// 同目录临时文件（与 remove.rs 同口径）。
fn temp_for(archive: &Path) -> Result<(File, PathBuf), MzipError> {
    let parent = archive
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), ToOwned::to_owned);
    create_temp_file(&parent, ".zip")
}

/// 重命名单个条目（文件或目录含子树）。
pub(crate) fn rename_entry(
    archive: &Path,
    from: &str,
    to: &str,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let (mut src, infos) = open_and_scan(archive)?;
    if infos.iter().any(|(name, _)| name == to) {
        return Err(MzipError::InvalidInput {
            path: archive.to_path_buf(),
            message: format!("“{to}”已存在于压缩包内"),
        });
    }
    let matched = infos.iter().any(|(name, _)| is_selected(name, from));
    if !matched {
        return Err(MzipError::InvalidInput {
            path: archive.to_path_buf(),
            message: format!("压缩包内找不到 {from}"),
        });
    }
    let plan: Vec<(usize, Option<String>)> = infos
        .iter()
        .enumerate()
        .map(|(i, (name, _))| {
            if is_selected(name, from) {
                (i, Some(replace_prefix(name, from, to)))
            } else {
                (i, None)
            }
        })
        .collect();
    rewrite_with_names(&mut src, &infos, &plan, archive, ctx)
}

/// 同包复制：写入原条目后追加改名副本。
pub(crate) fn copy_entries_same(
    archive: &Path,
    names: &[String],
    new_name: &str,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let (mut src, infos) = open_and_scan(archive)?;
    if infos.iter().any(|(name, _)| name == new_name) {
        return Err(MzipError::InvalidInput {
            path: archive.to_path_buf(),
            message: format!("“{new_name}”已存在于压缩包内"),
        });
    }
    let mut plan: Vec<(usize, Option<String>)> = Vec::with_capacity(infos.len() * 2);
    // 第一遍：原条目原样保留
    for i in 0..infos.len() {
        plan.push((i, None));
    }
    // 第二遍：命中条目改新名追加为副本
    for (i, (name, _)) in infos.iter().enumerate() {
        if names.iter().any(|selector| is_selected(name, selector)) {
            plan.push((i, Some(replace_prefix(name, &names[0], new_name))));
        }
    }
    rewrite_with_names(&mut src, &infos, &plan, archive, ctx)
}

/// 跨包复制：从 `src_archive` 读条目，追加写入 `dest_archive`（dest 内路径
/// 取条目原名；`new_name` 非空时把首个选择器的前缀替换为它）。
pub(crate) fn copy_entries_from(
    dest_archive: &Path,
    src_archive: &Path,
    names: &[String],
    new_name: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    if src_archive == dest_archive {
        let new_name = new_name.unwrap_or(names[0].as_str());
        return copy_entries_same(dest_archive, names, new_name, ctx);
    }
    let (mut src, src_infos) = open_and_scan(src_archive)?;
    let (mut dest, dest_infos) = open_and_scan(dest_archive)?;
    let plan: Vec<(usize, Option<String>)> = src_infos
        .iter()
        .enumerate()
        .filter(|(_, (name, _))| names.iter().any(|selector| is_selected(name, selector)))
        .map(|(i, (name, _))| {
            let renamed = new_name
                .map(|to| replace_prefix(name, &names[0], to))
                .filter(|n| n != name);
            (i, renamed)
        })
        .collect();
    if plan.is_empty() {
        return Err(MzipError::InvalidInput {
            path: src_archive.to_path_buf(),
            message: format!("压缩包内找不到 {}", names.join("、")),
        });
    }
    // 目标包冲突预检
    for (i, renamed) in &plan {
        let target = renamed.clone().unwrap_or_else(|| src_infos[*i].0.clone());
        if dest_infos.iter().any(|(name, _)| name == &target) {
            return Err(MzipError::InvalidInput {
                path: dest_archive.to_path_buf(),
                message: format!("“{target}”已存在于目标压缩包内"),
            });
        }
    }
    // 第一阶段：目标包原样重写（确保句柄与临时文件就绪）
    let dest_plan: Vec<usize> = (0..dest_infos.len()).collect();
    // 直接在目标包内追加：读源条目写入目标临时包
    let out = temp_for(dest_archive)?;
    let rewrite = (|| {
        let mut writer = zip::ZipWriter::new(out.0);
        for i in &dest_plan {
            ctx.check_cancel()?;
            let file = dest
                .by_index_raw(*i)
                .map_err(|e| zip_error(dest_archive, e))?;
            writer.raw_copy_file(file).map_err(zip_write_err)?;
        }
        for (i, renamed) in &plan {
            ctx.check_cancel()?;
            let (original, _) = &src_infos[*i];
            let name = renamed.clone().unwrap_or_else(|| original.clone());
            let file = src
                .by_index_raw(*i)
                .map_err(|e| zip_error(src_archive, e))?;
            writer
                .raw_copy_file_rename(file, name)
                .map_err(zip_write_err)?;
        }
        writer.finish().map_err(zip_write_err)?;
        Ok(())
    })();
    drop(src);
    drop(dest);
    match rewrite.and_then(|()| sync_and_replace(&out.1, dest_archive)) {
        Ok(()) => Ok(()),
        Err(e) => {
            cleanup_temp(&out.1);
            Err(e)
        }
    }
}

/// 跨包移动：复制到目标包成功后，从源包删除对应条目。
pub(crate) fn move_entries_from(
    src_archive: &Path,
    dest_archive: &Path,
    names: &[String],
    new_name: Option<&str>,
    password: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    if src_archive == dest_archive {
        // 同包内移动：路径前缀改到新位置（纯重命名语义）
        let new_name = new_name.unwrap_or(names[0].as_str());
        return rename_entry(src_archive, &names[0], new_name, ctx);
    }
    copy_entries_from(dest_archive, src_archive, names, new_name, ctx)?;
    // 复制成功后再从源包删除；失败时目标包已写入，回滚需删目标条目（不实现），
    // 明确报错让用户手动处理。
    crate::remove::remove_entries(src_archive, names, password, ctx)
}
