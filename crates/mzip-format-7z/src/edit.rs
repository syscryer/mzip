//! 7z 条目编辑（重命名 / 复制 / 移动）：sevenz-rust2 没有原始数据复制，
//! 所有操作都是「读原包 → 重写整包」。
//!
//! - 重命名：`rewrite_archive` 的 rename 映射（保留条目换路径，无需解压落盘）；
//! - 复制：把选中条目解到临时目录，再按创建语义追加写入目标包；
//! - 移动：复制 + 从源包删除（跨包），同包内退化为纯重命名。
//!
//! 临时目录用 `tempfile`（系统临时区），失败即清理，不落用户数据区。

use std::fs;
use std::path::{Path, PathBuf};

use mzip_core::backend::ArchiveBackend as _;
use mzip_core::error::MzipError;
use mzip_core::options::ExtractOptions;
use mzip_core::progress::TaskContext;

use crate::backend::{name_matches, rewrite_archive, temp_sibling};

/// 重命名单个条目（文件或目录含子树）：纯元数据换名，重写整包。
pub(crate) fn rename_entry(
    archive: &Path,
    from: &str,
    to: &str,
    password: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    if !archive.is_file() {
        return Err(MzipError::not_found(archive));
    }
    // 目标已存在则拒绝（用 list() 口径：目录名带尾 `/`，与 UI 展示一致）
    let backend = crate::backend::SevenZBackend;
    let existing = match password {
        Some(p) => backend.list_with_password(archive, p)?,
        None => backend.list(archive)?,
    };
    if existing.iter().any(|entry| name_matches(&entry.name, to)) {
        return Err(MzipError::InvalidInput {
            path: archive.to_path_buf(),
            message: format!("“{to}”已存在于压缩包内"),
        });
    }
    let matched = existing.iter().any(|entry| name_matches(&entry.name, from));
    if !matched {
        return Err(MzipError::InvalidInput {
            path: archive.to_path_buf(),
            message: format!("压缩包内找不到 {from}"),
        });
    }

    let selector = ExtractOptions {
        entries: Some(Vec::new()),
        ..ExtractOptions::default()
    };
    let tmp = temp_sibling(archive);
    let rewrite = rewrite_archive(archive, &tmp, &selector, Some((from, to)), password, ctx);
    let result = rewrite.and_then(|()| crate::backend::publish_rewrite(&tmp, archive, ctx));
    let _ = fs::remove_file(&tmp);
    result
}

/// 跨包复制 / 移动的公共实现。
pub(crate) fn copy_impl(
    src_archive: &Path,
    dest_archive: &Path,
    names: &[String],
    new_name: Option<&str>,
    password: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    if !src_archive.is_file() {
        return Err(MzipError::not_found(src_archive));
    }
    if !dest_archive.is_file() {
        return Err(MzipError::not_found(dest_archive));
    }
    let staging = tempfile::tempdir().map_err(|e| MzipError::io("创建解压暂存目录失败", e))?;
    // 解出选中条目（目录子树整体解出，保留结构）
    extract_selected(src_archive, names, staging.path(), password, ctx)?;

    // 收集解出的顶层输入（以 new_name 或原名命名）
    let mut inputs: Vec<PathBuf> = Vec::new();
    for name in names {
        let clean = name.trim_end_matches('/');
        let top = clean.split('/').next().unwrap_or(clean);
        let staged = staging.path().join(top);
        if !staged.exists() {
            continue;
        }
        match new_name {
            Some(target) if names.len() == 1 && !target.is_empty() => {
                let renamed = staging.path().join(target);
                fs::rename(&staged, &renamed)
                    .map_err(|e| MzipError::io("重命名暂存条目失败", e))?;
                inputs.push(renamed);
            }
            _ => inputs.push(staged),
        }
    }
    if inputs.is_empty() {
        return Err(MzipError::InvalidInput {
            path: src_archive.to_path_buf(),
            message: format!("压缩包内找不到 {}", names.join("、")),
        });
    }

    // 追加进目标包：沿用 add_entries 的创建语义（加密包用同密码续写）
    let options = mzip_core::options::CreateOptions {
        password: password.map(ToOwned::to_owned),
        ..mzip_core::options::CreateOptions::default()
    };
    crate::backend::SevenZBackend.add_entries(dest_archive, &inputs, &options, ctx)
}

/// 跨包移动：复制成功后从源包删除。
pub(crate) fn move_entries_from(
    src_archive: &Path,
    dest_archive: &Path,
    names: &[String],
    new_name: Option<&str>,
    password: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    if src_archive == dest_archive {
        // 同包内移动：纯重命名
        let new_name = new_name.unwrap_or(names[0].as_str());
        return rename_entry(src_archive, &names[0], new_name, password, ctx);
    }
    copy_impl(src_archive, dest_archive, names, new_name, password, ctx)?;
    // 复制成功后再从源包删除；失败时目标包已写入，明确报错让用户处理
    crate::backend::SevenZBackend.remove_entries(src_archive, names, password, ctx)
}

/// 把选中条目解到 `target`（目录子树整体解出）。
fn extract_selected(
    archive: &Path,
    names: &[String],
    target: &Path,
    password: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let options = ExtractOptions {
        entries: Some(names.to_vec()),
        password: password.map(ToOwned::to_owned),
        ..ExtractOptions::default()
    };
    crate::backend::SevenZBackend.extract(archive, target, &options, ctx)?;
    Ok(())
}
