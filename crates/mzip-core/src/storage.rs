//! 多文件产物发布：先保留旧文件，失败时回滚，回滚失败时保留恢复目录。
//!
//! 文件集无法跨多个路径原子切换；进程崩溃或外部占用阻止回滚时，
//! 原文件仍保存在同目录的 `.mzip-backup-*` 中。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::MzipError;

fn parent_dir(target: &Path) -> &Path {
    target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// 在目标旁独占创建临时文件，取消或失败时随返回值自动清理。
///
/// # Errors
/// 目标目录不可写。
pub fn temporary_output(target: &Path) -> Result<tempfile::TempPath, MzipError> {
    let parent = parent_dir(target);
    tempfile::Builder::new()
        .prefix(".mzip-")
        .suffix(".mzip-tmp")
        .tempfile_in(parent)
        .map(tempfile::NamedTempFile::into_temp_path)
        .map_err(|e| MzipError::io("无法创建同目录临时文件", e))
}

/// 刷新写入，尽量在替换旧文件之前暴露磁盘空间不足等延迟写入错误。
///
/// # Errors
/// 打开或同步文件失败。
pub fn sync_output(path: &Path) -> Result<(), MzipError> {
    fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.sync_all())
        .map_err(|e| MzipError::io("刷新临时文件到磁盘失败", e))
}

/// 发布已写完的新文件，并移除不再需要的旧产物。
///
/// 调用方须保证目标路径互不重复且各暂存文件与对应目标位于同一文件系统，并在返回后清理暂存文件。
/// 备份保留到所有新文件就位后；失败时尝试恢复全部旧路径。
///
/// # Errors
/// 备份、就位、回滚或备份清理失败。回滚失败会在错误中给出恢复目录。
pub fn publish_file_set(
    replacements: &[(PathBuf, PathBuf)],
    obsolete: &[PathBuf],
) -> Result<(), MzipError> {
    if replacements.is_empty() {
        return Err(MzipError::InvalidInput {
            path: PathBuf::new(),
            message: "没有待发布文件".to_owned(),
        });
    }
    // 跨盘移动时，各目标目录独立备份，所有替换成功后再一起清理。
    let mut backups = std::collections::HashMap::new();
    for target in replacements.iter().map(|(_, to)| to).chain(obsolete) {
        let parent = parent_dir(target);
        if let std::collections::hash_map::Entry::Vacant(slot) = backups.entry(parent) {
            let backup = tempfile::Builder::new()
                .prefix(".mzip-backup-")
                .tempdir_in(parent)
                .map_err(|e| MzipError::io("创建产物备份目录失败", e))?;
            let manifest = fs::File::create(backup.path().join("recovery-map.txt"))?;
            slot.insert((backup, manifest));
        }
    }
    let mut saved = Vec::new();
    let mut published = Vec::new();
    let result = (|| {
        for target in replacements.iter().map(|(_, to)| to).chain(obsolete) {
            match target.symlink_metadata() {
                Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
                    let parent = parent_dir(target);
                    let (backup, manifest) = backups
                        .get_mut(parent)
                        .ok_or_else(|| std::io::Error::other("目标目录缺少备份"))?;
                    let copy = backup.path().join(saved.len().to_string());
                    writeln!(
                        manifest,
                        "{}\t{}",
                        saved.len(),
                        target.canonicalize()?.display()
                    )?;
                    manifest.sync_all()?;
                    fs::rename(target, &copy)?;
                    saved.push((target.clone(), copy));
                }
                Ok(_) => {
                    return Err(std::io::Error::other(format!(
                        "产物目标不是普通文件：{}",
                        target.display()
                    )));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        for (from, to) in replacements {
            fs::rename(from, to)?;
            published.push((from, to));
        }
        Ok(())
    })();
    if let Err(error) = result {
        let mut failures = Vec::new();
        for (from, to) in published.into_iter().rev() {
            if let Err(e) = fs::rename(to, from) {
                failures.push(format!("撤回 {} 失败：{e}", to.display()));
            }
        }
        for (target, copy) in saved.iter().rev() {
            if let Err(e) = fs::rename(copy, target) {
                failures.push(format!("恢复 {} 失败：{e}", target.display()));
            }
        }
        if !failures.is_empty() {
            let recovery = backups
                .into_values()
                .map(|(backup, _)| backup.keep().display().to_string())
                .collect::<Vec<_>>()
                .join("、");
            return Err(MzipError::io(
                format!(
                    "产物发布失败；回滚未完成，原文件备份保留于 {}；{}",
                    recovery,
                    failures.join("；")
                ),
                error,
            ));
        }
        return Err(MzipError::io("产物发布失败，原文件已恢复", error));
    }
    for (backup, manifest) in backups.into_values() {
        drop(manifest);
        backup
            .close()
            .map_err(|e| MzipError::io("新产物已就位，但旧文件备份清理失败", e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_after_first_publish_restores_all_old_files() {
        let dir = tempfile::tempdir().unwrap();
        let old1 = dir.path().join("archive.001");
        let other = tempfile::tempdir().unwrap();
        let old2 = other.path().join("archive.002");
        let new1 = dir.path().join("new.001");
        fs::write(&old1, b"old1").unwrap();
        fs::write(&old2, b"old2").unwrap();
        fs::write(&new1, b"new1").unwrap();
        let result = publish_file_set(
            &[
                (new1.clone(), old1.clone()),
                (dir.path().join("missing"), old2.clone()),
            ],
            &[],
        );
        assert!(result.is_err());
        assert_eq!(fs::read(old1).unwrap(), b"old1");
        assert_eq!(fs::read(old2).unwrap(), b"old2");
        assert_eq!(fs::read(new1).unwrap(), b"new1");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        assert_eq!(fs::read_dir(other.path()).unwrap().count(), 1);
    }

    #[test]
    fn success_replaces_set_and_removes_obsolete_tail() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("archive.001");
        let tail = dir.path().join("archive.002");
        let new = dir.path().join("new.001");
        fs::write(&target, b"old").unwrap();
        fs::write(&tail, b"tail").unwrap();
        fs::write(&new, b"new").unwrap();
        publish_file_set(&[(new, target.clone())], std::slice::from_ref(&tail)).unwrap();
        assert_eq!(fs::read(target).unwrap(), b"new");
        assert!(!tail.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
