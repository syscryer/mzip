//! 后端内部通用辅助：带进度/取消/上限的拷贝、临时文件、冲突解析与错误映射。

use std::fs::{File, OpenOptions};
use std::io::{BufRead, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use mzip_core::MzipError;
use mzip_core::options::{ExtractOptions, OverwritePolicy};
use mzip_core::path::unique_sibling;
use mzip_core::progress::{Progress, TaskContext};

/// 拷贝缓冲区大小，与 mzip-format-zip 保持一致。
pub(crate) const CHUNK: usize = 256 * 1024;

/// 解压写入时的实际输出上限（不信任归档声明大小）。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct OutputCaps {
    /// 单条目实际解压输出上限（字节）。
    pub entry: Option<u64>,
    /// 任务累计实际写入上限（字节）。
    pub total: Option<u64>,
}

impl OutputCaps {
    /// 从解压选项构造。
    pub(crate) fn from_limits(options: &ExtractOptions) -> Self {
        Self {
            entry: options.limits.max_entry_output,
            total: options.limits.max_total_output,
        }
    }
}

fn entry_label(base: &Progress) -> &str {
    base.current.as_deref().unwrap_or("当前条目")
}

/// 块拷贝：每块前后检查取消并上报进度，写入前强制实际输出上限。
///
/// `base.bytes_done` 应为该条目开始前的任务级累计值。返回拷贝的字节数。
///
/// # Errors
/// 读取/写入失败、取消（[`MzipError::Cancelled`]）或超限
/// （[`MzipError::LimitExceeded`]）。
pub(crate) fn copy_counting<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    ctx: &TaskContext,
    base: &Progress,
    caps: OutputCaps,
) -> Result<u64, MzipError> {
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
            bytes_written: 0,
            ..base.clone()
        });
    }
    Ok(done)
}

/// 一次性解码器（lzma-rs）的输出包装：块级取消 + 总量上限 + 进度。
///
/// 取消/超限时返回 IO 错误中止解码循环，真实错误存入槽位，
/// 由调用方在解码调用返回后经 [`AbortableWriter::take_abort`] 取回。
pub(crate) struct AbortableWriter<W> {
    inner: W,
    ctx: Option<TaskContext>,
    cap_total: Option<u64>,
    base: Progress,
    written: u64,
    abort: Option<MzipError>,
}

impl<W> AbortableWriter<W> {
    /// 构造：`ctx` 为 `None` 时不做取消检查（列举等无上下文场景）。
    pub(crate) fn new(
        inner: W,
        ctx: Option<&TaskContext>,
        cap_total: Option<u64>,
        base: Progress,
    ) -> Self {
        Self {
            inner,
            ctx: ctx.cloned(),
            cap_total,
            base,
            written: 0,
            abort: None,
        }
    }

    /// 取出中止原因（取消或超限），无则 `None`。
    pub(crate) fn take_abort(&mut self) -> Option<MzipError> {
        self.abort.take()
    }

    /// 取回内层 writer。
    pub(crate) fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for AbortableWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Some(ctx) = &self.ctx {
            if let Err(e) = ctx.check_cancel() {
                self.abort.get_or_insert(e);
                return Err(std::io::Error::other("mzip-abort"));
            }
        }
        let next = self.written.saturating_add(buf.len() as u64);
        if let Some(max) = self.cap_total {
            if next > max {
                self.abort.get_or_insert(MzipError::LimitExceeded {
                    message: format!("实际解压输出 {next} 字节超过上限 {max} 字节"),
                });
                return Err(std::io::Error::other("mzip-abort"));
            }
        }
        self.inner.write_all(buf)?;
        self.written = next;
        if let Some(ctx) = &self.ctx {
            ctx.emit(&Progress {
                bytes_done: self.written,
                bytes_written: 0,
                ..self.base.clone()
            });
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// 一次性编码器（lzma-rs）的输入包装：块级取消 + 进度。
///
/// 取消后返回 `Ok(0)`（视为 EOF）让编码流程自然收尾，
/// 调用方随后经 [`CancelReader::was_cancelled`] 判定并丢弃半成品。
pub(crate) struct CancelReader<R> {
    inner: R,
    ctx: TaskContext,
    base: Progress,
    done: u64,
    cancelled: bool,
}

impl<R> CancelReader<R> {
    /// 构造；`base.bytes_total` 建议填入明文总大小以获得准确进度。
    pub(crate) fn new(inner: R, ctx: TaskContext, base: Progress) -> Self {
        Self {
            inner,
            ctx,
            base,
            done: 0,
            cancelled: false,
        }
    }

    /// 是否在读取过程中被取消。
    pub(crate) fn was_cancelled(&self) -> bool {
        self.cancelled
    }

    /// 已读取的明文字节数。
    pub(crate) fn bytes_done(&self) -> u64 {
        self.done
    }
}

impl<R: Read> Read for CancelReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.ctx.check_cancel().is_err() {
            self.cancelled = true;
            return Ok(0);
        }
        let n = self.inner.read(buf)?;
        self.done = self.done.saturating_add(n as u64);
        self.ctx.emit(&Progress {
            bytes_done: self.done,
            bytes_written: 0,
            ..self.base.clone()
        });
        Ok(n)
    }
}

impl<R: BufRead> BufRead for CancelReader<R> {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.ctx.check_cancel().is_err() {
            self.cancelled = true;
            return Ok(&[]);
        }
        self.inner.fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        self.done = self.done.saturating_add(amt as u64);
        self.ctx.emit(&Progress {
            bytes_done: self.done,
            bytes_written: 0,
            ..self.base.clone()
        });
        self.inner.consume(amt);
    }
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 在 `dir` 中以 `create_new` 创建唯一临时文件，返回 (文件, 路径)。
pub(crate) fn create_temp_file(dir: &Path, ext: &str) -> Result<(File, PathBuf), MzipError> {
    let pid = std::process::id();
    let context = format!("在 {} 创建临时文件失败", dir.display());
    for _ in 0..64 {
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".mzip-tmp-{pid}-{n:06}{ext}"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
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

/// 临时文件刷盘后直接替换输出；改名失败时保留原文件。
///
/// # Errors
/// 打开/刷新/替换失败。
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
    std::fs::rename(tmp_path, final_output)
        .map_err(|e| MzipError::io(format!("写入压缩包失败：{}", final_output.display()), e))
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

/// 冲突处理结果。
pub(crate) enum Collision {
    /// 跳过并记录该原因。
    Skip(String),
    /// 写入该路径（可能是自动重命名后的新路径）。
    WriteTo(PathBuf),
}

/// 按覆盖策略解析目标路径冲突。
///
/// # Errors
/// 策略为 `Ask` 且目标已占用时返回 [`MzipError::OverwriteUnresolved`]。
pub(crate) fn resolve_collision(
    dest: &Path,
    policy: OverwritePolicy,
) -> Result<Collision, MzipError> {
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
pub(crate) fn rename_into_place(
    tmp_path: &Path,
    dest: &Path,
    _policy: OverwritePolicy,
) -> Result<(), MzipError> {
    let context = format!("写入解压文件失败：{}", dest.display());
    std::fs::rename(tmp_path, dest).map_err(|e| MzipError::io(context, e))
}

/// 读取/解码数据时的错误重映射：解码器把 CRC 校验失败与流截断以
/// `InvalidData`（`miniz_oxide` 系）或 `InvalidInput` / `UnexpectedEof`
/// （zlib-rs 系）抛出，这里统一归类为“压缩包损坏”。
pub(crate) fn remap_read_error(archive: &Path, err: MzipError) -> MzipError {
    if let MzipError::Io {
        source: Some(src), ..
    } = &err
    {
        if let Some(io) = src.downcast_ref::<std::io::Error>() {
            if matches!(
                io.kind(),
                ErrorKind::InvalidData | ErrorKind::InvalidInput | ErrorKind::UnexpectedEof
            ) {
                return MzipError::InvalidArchive {
                    path: archive.to_path_buf(),
                    message: format!("数据解码或校验失败：{io}"),
                    source: None,
                };
            }
        }
    }
    err
}
