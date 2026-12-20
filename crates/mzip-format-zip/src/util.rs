//! 后端内部通用辅助：带进度/取消的拷贝、临时文件、错误映射。

use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use mzip_core::{MzipError, Progress, TaskContext};

/// 拷贝缓冲区大小。
pub(crate) const CHUNK: usize = 256 * 1024;

/// 解压写入时的实际输出上限（不信任归档声明大小）。
///
/// `total` 判定时把 `base.bytes_done`（条目开始前的任务累计值）计入，
/// 因此“累计已写入 + 本条目已解出”在每块写入前都不允许超过上限。
/// 两个上限均为 `None` 时表示不限制（创建/校验路径使用）。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct OutputCaps {
    /// 单条目实际解压输出上限（字节）。
    pub entry: Option<u64>,
    /// 任务累计实际写入上限（字节）。
    pub total: Option<u64>,
}

fn entry_label(base: &Progress) -> &str {
    base.current.as_deref().unwrap_or("当前条目")
}

/// 块拷贝：每块前后检查取消并上报进度，返回拷贝的字节数。
///
/// `base.bytes_done` 应为该条目开始前的任务级累计值；
/// 上报的进度为 `base.bytes_done + 本条目已拷贝字节`。
/// 传入 `caps` 时在每块**写入前**校验实际输出上限，超限返回
/// [`MzipError::LimitExceeded`](mzip_core::MzipError::LimitExceeded)，
/// 保证已写入磁盘的字节数始终不超过上限。
pub(crate) fn copy_counting<R: Read, W: Write>(
    reader: R,
    mut writer: W,
    ctx: &TaskContext,
    base: &Progress,
    caps: OutputCaps,
    out_probe: Option<&Path>,
) -> Result<u64, MzipError> {
    let mut reader = reader;
    let mut buf = vec![0u8; CHUNK];
    let mut done: u64 = 0;
    loop {
        ctx.check_cancel()?;
        let n = reader
            .read(&mut buf)
            .map_err(|e| MzipError::io("读取压缩数据失败", e))?;
        if n == 0 {
            break;
        }
        let next = done.saturating_add(n as u64);
        if let Some(max) = caps.entry {
            if next > max {
                return Err(MzipError::LimitExceeded {
                    message: format!(
                        "条目 {} 实际解压输出 {next} 字节超过单条目上限 {max} 字节",
                        entry_label(base),
                    ),
                });
            }
        }
        if let Some(max) = caps.total {
            let task_next = base.bytes_done.saturating_add(next);
            if task_next > max {
                return Err(MzipError::LimitExceeded {
                    message: format!(
                        "任务累计实际写入 {task_next} 字节超过上限 {max} 字节（条目 {}）",
                        entry_label(base),
                    ),
                });
            }
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| MzipError::io("写入数据失败", e))?;
        done = next;
        ctx.emit(&Progress {
            bytes_done: base.bytes_done + done,
            // 逐块刷新输出大小（创建路径传临时归档路径）
            bytes_written: out_probe.map_or(base.bytes_written, stat_len),
            ..base.clone()
        });
    }
    Ok(done)
}

/// 文件当前大小（读取失败按 0；进度展示用途，无需精确错误传播）。
pub(crate) fn stat_len(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 在 `dir` 中以 `create_new` 创建唯一临时文件，返回 (文件, 路径)。
/// 用于“先写临时、成功后原子替换”的输出策略。
pub(crate) fn create_temp_file(dir: &Path, ext: &str) -> Result<(File, PathBuf), MzipError> {
    let pid = std::process::id();
    let context = format!("在 {} 创建临时文件失败", dir.display());
    for _ in 0..64 {
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".mzip-tmp-{pid}-{n:06}{ext}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((file, path)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(MzipError::io(context, e)),
        }
    }
    Err(MzipError::io(
        context,
        std::io::Error::new(ErrorKind::AlreadyExists, "临时文件名冲突"),
    ))
}

/// 尽力清理临时文件（取消/失败路径）。
pub(crate) fn cleanup_temp(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// 打开压缩包文件，`NotFound` 分类返回。
pub(crate) fn open_archive_file(archive: &Path) -> Result<File, MzipError> {
    match File::open(archive) {
        Ok(f) => Ok(f),
        Err(e) if e.kind() == ErrorKind::NotFound => Err(MzipError::not_found(archive)),
        Err(e) => Err(MzipError::io(
            format!("打开压缩包失败：{}", archive.display()),
            e,
        )),
    }
}

/// `zip` crate 错误 → `MzipError` 映射。
pub(crate) fn zip_error(archive: &Path, err: zip::result::ZipError) -> MzipError {
    use zip::result::ZipError;
    match &err {
        ZipError::UnsupportedArchive(msg) if msg.contains("Password") => {
            MzipError::PasswordRequired {
                path: archive.to_path_buf(),
            }
        }
        ZipError::InvalidPassword => MzipError::WrongPassword,
        ZipError::FileNotFound => MzipError::InvalidArchive {
            path: archive.to_path_buf(),
            message: "条目不存在".to_string(),
            source: Some(Box::new(err)),
        },
        _ => MzipError::InvalidArchive {
            path: archive.to_path_buf(),
            message: err.to_string(),
            source: Some(Box::new(err)),
        },
    }
}

/// 判断条目的 Unix mode 是否为符号链接（`S_IFLNK`）。
pub(crate) fn is_symlink_mode(unix_mode: Option<u32>) -> bool {
    unix_mode.is_some_and(|m| m & 0o170_000 == 0o120_000)
}

/// 读取条目数据时的错误重映射：zip crate 把 CRC 校验失败以
/// `io::ErrorKind::InvalidData` 抛出，这里归类为“压缩包损坏”。
pub(crate) fn remap_read_error(archive: &Path, err: MzipError) -> MzipError {
    if let MzipError::Io {
        source: Some(src), ..
    } = &err
    {
        if let Some(io) = src.downcast_ref::<std::io::Error>() {
            if io.kind() == ErrorKind::InvalidData {
                return MzipError::InvalidArchive {
                    path: archive.to_path_buf(),
                    message: format!("数据校验失败（CRC 不匹配）：{io}"),
                    source: None,
                };
            }
        }
    }
    err
}
