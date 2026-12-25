//! 解压路径安全：条目名规范化、越界防护与冲突重命名。
//!
//! 所有格式后端在把条目写入磁盘前必须调用 [`sanitize_entry_path`]；
//! 目录穿越（`..`）、绝对路径、盘符、Windows 保留设备名等一律拒绝。

use std::path::{Component, Path, PathBuf};

use crate::error::MzipError;

/// 恢复归档条目记录的文件或目录修改时间。
///
/// # Errors
/// 目标不存在，或当前文件系统拒绝修改时间时返回 IO 错误。
pub fn restore_modified_time(path: &Path, unix_seconds: Option<u64>) -> Result<(), MzipError> {
    let Some(seconds) = unix_seconds else {
        return Ok(());
    };
    let seconds = i64::try_from(seconds).unwrap_or(i64::MAX);
    filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(seconds, 0))
        .map_err(|e| MzipError::io(format!("恢复修改时间失败：{}", path.display()), e))
}

/// Windows 保留设备名（不含扩展名，大小写不敏感）。
const DEVICE_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn is_device_name(component: &str) -> bool {
    let upper = component.to_ascii_uppercase();
    DEVICE_NAMES.contains(&upper.as_str())
}

fn unsafe_path(entry: &str, reason: &str) -> MzipError {
    MzipError::UnsafePath {
        entry: entry.to_string(),
        reason: reason.to_string(),
    }
}

/// 把压缩包内的原始条目名规范化为安全的相对路径。
///
/// 规则：
/// - `/` 与 `\` 都视为分隔符（不少实现用 `\`）；
/// - 拒绝绝对路径、盘符（任何 `:`）、`..`、NUL 字符、Windows 保留设备名；
/// - 空组件与 `.` 被忽略；目录条目的结尾 `/` 自然丢弃；
/// - 结果保证是只含 `Normal` 组件的相对路径，不会逃出目标目录。
///
/// 注意：带扩展名的保留名（如 `aux.js`）在 Unix 上合法，此处允许；
/// 若目标平台创建失败，后端会按无效文件名跳过并记录。
///
/// # Errors
/// 路径不安全或规范化后为空时返回 [`MzipError::UnsafePath`]。
pub fn sanitize_entry_path(raw: &str) -> Result<PathBuf, MzipError> {
    if raw.contains('\0') {
        return Err(unsafe_path(raw, "包含 NUL 字符"));
    }
    if raw.is_empty() {
        return Err(unsafe_path(raw, "空路径"));
    }
    let normalized: String = raw.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(unsafe_path(raw, "绝对路径"));
    }
    let mut path = PathBuf::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(unsafe_path(raw, "包含父目录跳转“..”")),
            _ => {
                if part.contains(':') {
                    return Err(unsafe_path(raw, "包含盘符或非法字符“:”"));
                }
                if is_device_name(part) {
                    return Err(unsafe_path(raw, "Windows 保留设备名"));
                }
                path.push(part);
            }
        }
    }
    if path.as_os_str().is_empty() {
        return Err(unsafe_path(raw, "规范化后为空"));
    }
    Ok(path)
}

/// 校验从 `base`（解压根目录，须已存在）出发的 `rel` 路径上，
/// 任何已存在的中间组件都不是符号链接 / 目录联接，
/// 防止归档借预先植入的链接逃逸出目标目录。
///
/// # Errors
/// `base` 无法规范化时返回 IO 错误；路径经过符号链接时返回 [`MzipError::UnsafePath`]。
pub fn ensure_no_symlink_ancestor(base: &Path, rel: &Path) -> Result<(), MzipError> {
    let mut cur = base
        .canonicalize()
        .map_err(|e| MzipError::io("解析解压根目录失败", e))?;
    for comp in rel.components() {
        let Component::Normal(part) = comp else {
            continue;
        };
        cur.push(part);
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                return Err(MzipError::UnsafePath {
                    entry: rel.display().to_string(),
                    reason: "路径经过符号链接或目录联接".to_string(),
                });
            }
        }
    }
    Ok(())
}

/// 归档同名目录，去除组合后缀及首卷后缀，拒绝空名和保留名称。
#[must_use]
pub fn output_dir(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let lower = name.to_ascii_lowercase();
    let stem = [
        ".tar.gz",
        ".tar.xz",
        ".tar.bz2",
        ".tar.zst",
        ".tar.zstd",
        ".tar.lz4",
        ".zip.001",
        ".7z.001",
    ]
    .iter()
    .find_map(|suffix| lower.strip_suffix(suffix).map(|s| &name[..s.len()]))
    .or_else(|| name.rsplit_once('.').map(|(s, _)| s))
    .unwrap_or(&name);
    let stem = stem.trim_end_matches([' ', '.']);
    let safe =
        if stem.is_empty() || sanitize_entry_path(stem).is_err() || stem.contains(['/', '\\']) {
            "解压文件"
        } else {
            stem
        };
    path.with_file_name(safe)
}

/// 若 `path` 已被占用（含悬空符号链接），返回 `stem (2).ext`、`stem (3).ext` …
/// 中第一个未占用的路径；未被占用则原样返回。
#[must_use]
pub fn unique_sibling(path: &Path) -> PathBuf {
    unique_sibling_with(path, |candidate| candidate.symlink_metadata().is_ok())
}

/// 检查归档输出（分卷时包括首卷）是否已占用。
#[must_use]
pub fn archive_output_exists(path: &Path, split: bool) -> bool {
    let mut first = path.as_os_str().to_os_string();
    first.push(".001");
    path.symlink_metadata().is_ok() || (split && Path::new(&first).symlink_metadata().is_ok())
}

/// 对归档输出自动改名，分卷时同时避开已存在的首卷。
#[must_use]
pub fn unique_archive_output(path: &Path, split: bool) -> PathBuf {
    unique_sibling_with(path, |candidate| archive_output_exists(candidate, split))
}

fn unique_sibling_with(path: &Path, occupied: impl Fn(&Path) -> bool) -> PathBuf {
    if !occupied(path) {
        return path.to_path_buf();
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stem = path
        .file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let ext = path
        .extension()
        .map_or_else(String::new, |e| format!(".{}", e.to_string_lossy()));
    for n in 2..1000 {
        let candidate = parent.join(format!("{stem} ({n}){ext}"));
        if !occupied(&candidate) {
            return candidate;
        }
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(raw: &str) -> String {
        sanitize_entry_path(raw).unwrap_err().to_string()
    }

    #[test]
    fn accepts_normal_relative_paths() {
        assert_eq!(
            sanitize_entry_path("a/b/c.txt").unwrap(),
            PathBuf::from("a").join("b").join("c.txt")
        );
        assert_eq!(sanitize_entry_path("dir/").unwrap(), PathBuf::from("dir"));
        assert_eq!(
            sanitize_entry_path("./a//b/").unwrap(),
            PathBuf::from("a").join("b")
        );
        assert_eq!(
            sanitize_entry_path(r"win\path.txt").unwrap(),
            PathBuf::from("win").join("path.txt")
        );
        assert_eq!(
            sanitize_entry_path("中文目录/文件.txt").unwrap(),
            PathBuf::from("中文目录").join("文件.txt")
        );
    }

    #[test]
    fn rejects_traversal_and_absolute() {
        for raw in [
            "../evil",
            "a/../../b",
            "/abs",
            r"\abs",
            "C:/x",
            r"C:\x",
            "a/b:c.txt",
            "..",
            "a/..",
        ] {
            assert!(sanitize_entry_path(raw).is_err(), "应当拒绝：{raw}");
        }
        assert!(err("../evil").contains("父目录跳转"));
        assert!(err("/abs").contains("绝对路径"));
    }

    #[test]
    fn rejects_device_and_empty() {
        assert!(sanitize_entry_path("CON").is_err());
        assert!(sanitize_entry_path("logs/NUL").is_err());
        assert!(sanitize_entry_path("com1").is_err());
        assert!(sanitize_entry_path("").is_err());
        assert!(sanitize_entry_path("./").is_err());
        assert!(sanitize_entry_path("a\0b").is_err());
    }

    #[test]
    fn sanitized_path_has_only_normal_components() {
        let p = sanitize_entry_path("x/y/z.txt").unwrap();
        assert!(p.components().all(|c| matches!(c, Component::Normal(_))));
    }

    #[test]
    fn unique_sibling_appends_counter() {
        let tmp = std::env::temp_dir().join(format!("mzip-core-unique-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let a = tmp.join("a.txt");
        std::fs::write(&a, b"1").unwrap();
        let b = unique_sibling(&a);
        assert_eq!(b.file_name().unwrap().to_string_lossy(), "a (2).txt");
        std::fs::write(&b, b"2").unwrap();
        let c = unique_sibling(&a);
        assert_eq!(c.file_name().unwrap().to_string_lossy(), "a (3).txt");
        std::fs::remove_dir_all(&tmp).ok();
    }
}
