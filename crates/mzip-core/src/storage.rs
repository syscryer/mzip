//! 多文件产物发布：先保留旧文件，失败时回滚，回滚失败时保留恢复目录。
//!
//! 文件集无法跨多个路径原子切换；进程崩溃或外部占用阻止回滚时，
//! 原文件仍保存在同目录的 `.mzip-backup-*` 中。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::MzipError;

/// 发布已写完的新文件，并移除不再需要的旧产物。
///
/// 调用方须保证目标路径互不重复且位于同一目录，并在返回后清理暂存文件。
/// 备份保留到所有新文件就位后；失败时尝试恢复全部旧路径。
///
/// # Errors
/// 备份、就位、回滚或备份清理失败。回滚失败会在错误中给出恢复目录。
pub fn publish_file_set(
    replacements: &[(PathBuf, PathBuf)],
    obsolete: &[PathBuf],
) -> Result<(), MzipError> {
    let Some((_, target)) = replacements.first() else {
        return Err(MzipError::InvalidInput {
            path: PathBuf::new(),
            message: "没有待发布文件".to_owned(),
        });
    };
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let backup = tempfile::Builder::new()
        .prefix(".mzip-backup-")
        .tempdir_in(parent)
        .map_err(|e| MzipError::io("创建产物备份目录失败", e))?;
    let mut saved = Vec::new();
    let mut published = Vec::new();
    let result = (|| {
        let mut manifest = fs::File::create(backup.path().join("recovery-map.txt"))?;
        for target in replacements.iter().map(|(_, to)| to).chain(obsolete) {
            match target.symlink_metadata() {
                Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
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
            let recovery = backup.keep();
            return Err(MzipError::io(
                format!(
                    "产物发布失败；回滚未完成，原文件备份保留于 {}；{}",
                    recovery.display(),
                    failures.join("；")
                ),
                error,
            ));
        }
        return Err(MzipError::io("产物发布失败，原文件已恢复", error));
    }
    backup
        .close()
        .map_err(|e| MzipError::io("新产物已就位，但旧文件备份清理失败", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_after_first_publish_restores_all_old_files() {
        let dir = tempfile::tempdir().unwrap();
        let old1 = dir.path().join("archive.001");
        let old2 = dir.path().join("archive.002");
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
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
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
