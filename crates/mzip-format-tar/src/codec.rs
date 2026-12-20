//! 压缩流编解码：按扩展名选择 GZ/BZ2/XZ 解码器与编码器，包住 [`tar`] 的读写。

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

use bzip2::read::MultiBzDecoder;
use bzip2::write::BzEncoder;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use mzip_core::MzipError;
use mzip_core::options::CompressionLevel;
use mzip_core::progress::{Progress, TaskContext};

use crate::util::CancelReader;

/// TAR 组合流的压缩编码（`.tar` 本身为 `None`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Codec {
    /// 明文 TAR。
    None,
    /// gzip（.tar.gz / .tgz）。
    Gz,
    /// bzip2（.tar.bz2 / .tbz / .tbz2）。
    Bz2,
    /// xz（.tar.xz / .txz）。
    Xz,
}

/// 解析 TAR 路径（含组合流双扩展名）的压缩流类型。
///
/// # Errors
/// 扩展名不属于 TAR 家族时返回 [`MzipError::UnsupportedFeature`] 类错误
/// （统一错误模型下的 [`MzipError::UnsupportedFormat`]）。
pub(crate) fn tar_codec(path: &Path) -> Result<Codec, MzipError> {
    let ext = path
        .extension()
        .map_or_else(String::new, |e| e.to_string_lossy().to_ascii_lowercase());
    match ext.as_str() {
        "tar" => Ok(Codec::None),
        "gz" | "tgz" => Ok(Codec::Gz),
        "bz2" | "tbz" | "tbz2" => Ok(Codec::Bz2),
        "xz" | "txz" => Ok(Codec::Xz),
        other => Err(MzipError::UnsupportedFormat(format!(
            ".{other} 不是 TAR 支持的扩展名（tar/tgz/tbz/tbz2/txz/tar.gz/tar.bz2/tar.xz）"
        ))),
    }
}

// tar 迭代器可能为跳过条目而直接读取底层流，也可能在尾块之前停止。
// 把限制放在解码器外层，并在结束时读完压缩流以验证尾部。
struct Decoded<'a> {
    inner: Box<dyn Read>,
    ctx: Option<&'a TaskContext>,
    remaining: Option<u64>,
    abort: Option<MzipError>,
}

impl Read for Decoded<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.ctx.is_some_and(|ctx| ctx.check_cancel().is_err()) {
            self.abort = Some(MzipError::Cancelled);
            return Err(std::io::Error::other("任务已取消"));
        }
        let n = self.inner.read(buf)?;
        if let Some(left) = &mut self.remaining {
            if *left < n as u64 {
                self.abort = Some(MzipError::LimitExceeded {
                    message: "XZ 展开大小超过上限".into(),
                });
                return Err(std::io::Error::other("XZ 展开大小超过上限"));
            }
            *left -= n as u64;
        }
        Ok(n)
    }
}

pub(crate) fn with_decoded<T>(
    file: File,
    codec: Codec,
    ctx: Option<&TaskContext>,
    cap: Option<u64>,
    process: impl FnOnce(&mut dyn Read) -> Result<T, MzipError>,
    invalid: impl FnOnce(std::io::Error) -> MzipError,
) -> Result<T, MzipError> {
    let file = BufReader::new(file);
    let inner: Box<dyn Read> = match codec {
        Codec::None => Box::new(file),
        Codec::Gz => Box::new(MultiGzDecoder::new(file)),
        Codec::Bz2 => Box::new(MultiBzDecoder::new(file)),
        Codec::Xz => Box::new(lzma_rust2::XzReader::new_mem_limit(file, true, 256 * 1024)),
    };
    let mut reader = Decoded {
        inner,
        ctx,
        remaining: cap.filter(|_| codec == Codec::Xz),
        abort: None,
    };
    let result = process(&mut reader).and_then(|value| {
        if codec != Codec::None {
            std::io::copy(&mut reader, &mut std::io::sink()).map_err(invalid)?;
        }
        Ok(value)
    });
    reader.abort.map_or(result, Err)
}

/// 创建输出侧的 TAR 数据流包装（写明文 TAR，压缩由编码器承担）。
pub(crate) enum TarSink {
    /// 明文 `.tar`：直接写最终临时文件。
    Plain(BufWriter<File>),
    /// gzip 流式编码器（收尾时写 trailer）。
    Gz(GzEncoder<BufWriter<File>>),
    /// bzip2 流式编码器。
    Bz2(BzEncoder<BufWriter<File>>),
    Xz(Box<lzma_rust2::XzWriter<BufWriter<File>>>),
}

impl Write for TarSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            TarSink::Plain(w) => w.write(buf),
            TarSink::Gz(e) => e.write(buf),
            TarSink::Bz2(e) => e.write(buf),
            TarSink::Xz(e) => e.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            TarSink::Plain(w) => w.flush(),
            TarSink::Gz(e) => e.flush(),
            TarSink::Bz2(e) => e.flush(),
            TarSink::Xz(e) => e.flush(),
        }
    }
}

/// 按编码与压缩等级构造输出流包装。
pub(crate) fn tar_sink(
    file: File,
    codec: Codec,
    level: CompressionLevel,
) -> Result<TarSink, MzipError> {
    match codec {
        Codec::None => Ok(TarSink::Plain(BufWriter::new(file))),
        Codec::Gz => Ok(TarSink::Gz(GzEncoder::new(
            BufWriter::new(file),
            gz_level(level),
        ))),
        Codec::Bz2 => Ok(TarSink::Bz2(BzEncoder::new(
            BufWriter::new(file),
            bz2_level(level),
        ))),
        Codec::Xz => {
            let preset = match level {
                CompressionLevel::Store => 0,
                CompressionLevel::Fast => 1,
                CompressionLevel::Normal => 6,
                CompressionLevel::Maximum => 9,
            };
            let encoder = lzma_rust2::XzWriter::new(
                BufWriter::new(file),
                lzma_rust2::XzOptions::with_preset(preset),
            )?;
            Ok(TarSink::Xz(Box::new(encoder)))
        }
    }
}

pub(crate) fn finish_sink(sink: TarSink) -> Result<(), MzipError> {
    let file = match sink {
        TarSink::Plain(w) => w,
        TarSink::Gz(e) => e.finish()?,
        TarSink::Bz2(e) => e.finish()?,
        TarSink::Xz(e) => e.finish()?,
    };
    sync_buf_writer(file, "刷新 TAR 临时文件失败")
}

fn sync_buf_writer(w: BufWriter<File>, context: &str) -> Result<(), MzipError> {
    let file = w
        .into_inner()
        .map_err(|e| MzipError::io(context.to_owned(), e.into()))?;
    file.sync_all()
        .map_err(|e| MzipError::io(context.to_owned(), e))
}

/// 压缩等级 → gzip 强度（0 = 仅存储）。
pub(crate) fn gz_level(level: CompressionLevel) -> flate2::Compression {
    match level {
        CompressionLevel::Store => flate2::Compression::none(),
        CompressionLevel::Fast => flate2::Compression::fast(),
        CompressionLevel::Normal => flate2::Compression::default(),
        CompressionLevel::Maximum => flate2::Compression::best(),
    }
}

/// 压缩等级 → bzip2 块大小（1-9；bzip2 无“仅存储”档，Store 按最低档处理）。
pub(crate) fn bz2_level(level: CompressionLevel) -> bzip2::Compression {
    match level {
        CompressionLevel::Store | CompressionLevel::Fast => bzip2::Compression::new(1),
        CompressionLevel::Normal => bzip2::Compression::new(6),
        CompressionLevel::Maximum => bzip2::Compression::new(9),
    }
}

/// xz 二次压缩：明文数据（已回卷到开头的文件）→ 输出临时文件，带取消与进度。
///
/// [`lzma_rs::xz_compress`] 一次性消费输入且只认 `BufRead`；取消通过
/// [`crate::util::CancelReader`] 提前以 EOF 截断，完成后检查取消状态。
/// 返回读取（压缩）的明文字节数。
///
/// # Errors
/// 压缩 IO 失败或任务取消（取消时输出是半成品，调用方负责清理临时文件）。
pub(crate) fn xz_compress_file(
    plain: File,
    output: &Path,
    ctx: &TaskContext,
    base: &Progress,
) -> Result<u64, MzipError> {
    let mut out = File::create(output).map_err(|e| MzipError::io("创建 xz 临时文件失败", e))?;
    let mut reader = CancelReader::new(BufReader::new(plain), ctx.clone(), base.clone());
    lzma_rs::xz_compress(&mut reader, &mut out).map_err(|e| MzipError::io("xz 压缩失败", e))?;
    let done = reader.bytes_done();
    let cancelled = reader.was_cancelled();
    if cancelled || ctx.check_cancel().is_err() {
        return Err(MzipError::Cancelled);
    }
    out.sync_all()
        .map_err(|e| MzipError::io("刷新 xz 输出失败", e))?;
    Ok(done)
}
