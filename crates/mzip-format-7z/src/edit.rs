//! 7z 编辑。复制按源包条目逐个规划，移动在两端都写完后统一发布。
use std::path::Path;

use mzip_core::backend::ArchiveBackend as _;
use mzip_core::path::sanitize_entry_path;
use mzip_core::storage::{publish_file_set, sync_output, temporary_output};
use mzip_core::{ArchiveEntry, CreateOptions, ExtractOptions, MzipError, TaskContext, transfer};

use crate::backend::{
    SevenZBackend, delete_selector, name_matches, publish_rewrite, rewrite_add_entries,
    rewrite_archive, stage_split,
};

fn list(archive: &Path, password: Option<&str>) -> Result<Vec<ArchiveEntry>, MzipError> {
    match password {
        Some(p) => SevenZBackend.list_with_password(archive, p),
        None => SevenZBackend.list(archive),
    }
}

pub(crate) fn rename_entry(
    archive: &Path,
    from: &str,
    to: &str,
    password: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let existing = list(archive, password)?;
    let names = || existing.iter().map(|e| e.name.as_str());
    let plan = transfer::plan(archive, names(), &[from.to_owned()], Some(to), ctx)?;
    if names().any(|name| name_matches(name, to)) {
        return Err(MzipError::InvalidInput {
            path: archive.to_owned(),
            message: format!("“{to}”已存在于压缩包内"),
        });
    }
    transfer::check_conflicts(archive, names(), plan.iter().map(|(_, name)| name.as_str()))?;
    let tmp = temporary_output(archive)?;
    rewrite_archive(
        archive,
        &tmp,
        &delete_selector(&[]),
        Some((from, to)),
        password,
        ctx,
    )?;
    publish_rewrite(&tmp, archive, ctx)
}

fn prepare_copy(
    src: &Path,
    dest: &Path,
    names: &[String],
    new_name: Option<&str>,
    password: Option<&str>,
    ctx: &TaskContext,
) -> Result<tempfile::TempPath, MzipError> {
    ctx.check_cancel()?;
    if !dest.is_file() {
        return Err(MzipError::not_found(dest));
    }
    let entries = list(src, password)?;
    let plan = transfer::plan(
        src,
        entries.iter().map(|e| e.name.as_str()),
        names,
        new_name,
        ctx,
    )?;
    let staging = tempfile::tempdir().map_err(|e| MzipError::io("创建解压暂存目录失败", e))?;
    // 保留每个文件自己的归档路径，不递归追加其顶层目录。新名称仅用于写入归档。
    let mut files = Vec::with_capacity(plan.len());
    for (index, name) in plan {
        let rel = sanitize_entry_path(&entries[index].name)?;
        files.push((staging.path().join(rel), name));
    }
    let options = ExtractOptions {
        entries: Some(names.to_vec()),
        password: password.map(ToOwned::to_owned),
        ..ExtractOptions::default()
    };
    let summary = SevenZBackend.extract(src, staging.path(), &options, ctx)?;
    if let Some(skip) = summary.skipped.first() {
        return Err(MzipError::InvalidInput {
            path: src.to_owned(),
            message: format!("无法完整复制 {}，{}", skip.name, skip.reason),
        });
    }
    if summary.files_written + summary.dirs_created != files.len() as u64 {
        return Err(MzipError::InvalidInput {
            path: src.to_owned(),
            message: "复制的条目数量与选择不一致".into(),
        });
    }
    let tmp = temporary_output(dest)?;
    let create = CreateOptions {
        password: options.password,
        ..CreateOptions::default()
    };
    rewrite_add_entries(dest, &tmp, &files, &create, ctx)?;
    Ok(tmp)
}

pub(crate) fn copy_impl(
    src: &Path,
    dest: &Path,
    names: &[String],
    new_name: Option<&str>,
    password: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let tmp = prepare_copy(src, dest, names, new_name, password, ctx)?;
    publish_rewrite(&tmp, dest, ctx)
}

pub(crate) fn move_entries_from(
    src: &Path,
    dest: &Path,
    names: &[String],
    new_name: Option<&str>,
    password: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    if src.canonicalize()? == dest.canonicalize()? {
        let (from, to) = transfer::same_archive_move(src, names, new_name)?;
        return rename_entry(src, from, to, password, ctx);
    }
    let copied = prepare_copy(src, dest, names, new_name, password, ctx)?;
    let remaining = temporary_output(src)?;
    rewrite_archive(
        src,
        &remaining,
        &delete_selector(names),
        None,
        password,
        ctx,
    )?;

    let mut replacements = Vec::new();
    let mut obsolete = Vec::new();
    let mut volumes = Vec::new();
    for (temp, path) in [(&copied, dest), (&remaining, src)] {
        if let Some(mut staged) = stage_split(temp, path, ctx)? {
            replacements.append(&mut staged.replacements);
            obsolete.append(&mut staged.obsolete);
            volumes.push(staged);
        } else {
            sync_output(temp)?;
            replacements.push((temp.to_path_buf(), path.to_owned()));
        }
    }
    ctx.check_cancel()?;
    publish_file_set(&replacements, &obsolete)
}
