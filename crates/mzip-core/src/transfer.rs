//! 归档条目复制、移动和改名共用的预检。目录名以斜杠结尾。
use std::collections::HashSet;
use std::path::Path;

use crate::{MzipError, TaskContext, path::sanitize_entry_path};

fn invalid(path: &Path, message: impl Into<String>) -> MzipError {
    MzipError::InvalidInput {
        path: path.to_owned(),
        message: message.into(),
    }
}

fn parents(name: &str) -> impl Iterator<Item = &str> {
    name.match_indices('/').map(|(end, _)| &name[..end])
}

/// 每个源条目最多入选一次。缺少任意选择项时整批拒绝，不能只移动其中一部分。
///
/// # Errors
/// 选择为空、条目缺失、路径无效或任务取消。
pub fn plan<'a>(
    source: &Path,
    entries: impl Iterator<Item = &'a str>,
    names: &[String],
    new_name: Option<&str>,
    ctx: &TaskContext,
) -> Result<Vec<(usize, String)>, MzipError> {
    if names.is_empty() || names.iter().any(|s| s.trim_end_matches('/').is_empty()) {
        return Err(invalid(source, "请选择要操作的文件或目录"));
    }
    if let Some(to) = new_name {
        if names.len() != 1 {
            return Err(invalid(source, "重命名时只能选择一个文件或目录"));
        }
        sanitize_entry_path(to)?;
    }
    let selected: HashSet<_> = names.iter().map(|s| s.trim_end_matches('/')).collect();
    let mut missing = selected.clone();
    let mut result = Vec::new();
    for (index, entry) in entries.enumerate() {
        ctx.check_cancel()?;
        let key = entry.trim_end_matches('/');
        let mut matched = false;
        for part in std::iter::once(key).chain(parents(key)) {
            if selected.contains(part) {
                missing.remove(part);
                matched = true;
            }
        }
        if matched {
            sanitize_entry_path(entry)?;
            let target = if let Some(to) = new_name {
                let suffix = &entry[names[0].trim_end_matches('/').len()..];
                format!("{}{suffix}", to.trim_end_matches('/'))
            } else {
                entry.to_owned()
            };
            result.push((index, target));
        }
    }
    if let Some(name) = names
        .iter()
        .find(|s| missing.contains(s.trim_end_matches('/')))
    {
        return Err(invalid(source, format!("压缩包内找不到 {name}")));
    }
    Ok(result)
}

/// 检查重名、文件占用目录路径、文件覆盖隐式目录等冲突。
///
/// # Errors
/// 任何新路径与已有条目或本批其他条目冲突。
pub fn check_conflicts<'a>(
    destination: &Path,
    existing: impl Iterator<Item = &'a str>,
    additions: impl Iterator<Item = &'a str>,
) -> Result<(), MzipError> {
    let mut files = HashSet::new();
    let mut dirs = HashSet::new();
    let mut explicit = HashSet::new();
    for (name, check) in existing
        .map(|n| (n, false))
        .chain(additions.map(|n| (n, true)))
    {
        let key = name.trim_end_matches('/');
        let dir = name.ends_with('/');
        if check
            && (files.contains(key)
                || explicit.contains(key)
                || (!dir && dirs.contains(key))
                || parents(key).any(|p| files.contains(p)))
        {
            return Err(invalid(
                destination,
                format!("目标压缩包内存在同名文件或目录 “{key}”"),
            ));
        }
        dirs.extend(parents(key));
        if dir {
            explicit.insert(key);
            dirs.insert(key);
        } else {
            files.insert(key);
        }
    }
    Ok(())
}

/// 同包移动只允许单项改名，避免把多选误作只移动第一项。
///
/// # Errors
/// 未指定新名称或选择不止一项。
pub fn same_archive_move<'a>(
    path: &Path,
    names: &'a [String],
    new_name: Option<&'a str>,
) -> Result<(&'a str, &'a str), MzipError> {
    match (names, new_name) {
        ([from], Some(to)) => Ok((from, to)),
        _ => Err(invalid(path, "请选择另一个目标压缩包，或使用重命名")),
    }
}
