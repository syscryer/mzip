//! [`ArchiveBackend`] 的 GZ/BZ2/XZ 单流实现：一个压缩文件 = 一个条目
//! （条目名为去压缩扩展名的 stem，解压产出 `target/stem`）。

use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};

use bzip2::read::MultiBzDecoder;
use bzip2::write::BzEncoder;
use flate2::GzBuilder;
use flate2::read::MultiGzDecoder;
use mzip_core::backend::{ArchiveBackend, ExtractSummary};
use mzip_core::entry::{ArchiveEntry, EntryKind};
use mzip_core::error::MzipError;
use mzip_core::format::ArchiveFormat;
use mzip_core::options::{CreateOptions, ExtractOptions, OverwritePolicy};
use mzip_core::path::{restore_modified_time, sanitize_entry_path};
use mzip_core::progress::{Progress, ProgressPhase, TaskContext};

use crate::codec::{bz2_level, gz_level, xz_compress_file};
use crate::util::{
    AbortableWriter, Collision, OutputCaps, cleanup_temp, copy_counting, create_temp_file,
    open_archive_file, remap_read_error, rename_into_place, resolve_collision, sync_and_replace,
};

/// GZ 单流后端（`.gz` 文件即单条目归档）。
#[derive(Debug, Default)]
pub struct GzBackend;

/// BZ2 单流后端。
#[derive(Debug, Default)]
pub struct Bz2Backend;

/// XZ 单流后端。
#[derive(Debug, Default)]
pub struct XzBackend;

/// 具体单流格式的编解码分派。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamKind {
    /// gzip。
    Gz,
    /// bzip2。
    Bz2,
    /// xz。
    Xz,
}

/// gzip 最小合法长度：头 10 字节 + 尾 8 字节（CRC32 + ISIZE）。
const GZ_MIN_LEN: u64 = 18;
/// gzip ISIZE 的“未知”标记值。
const GZ_ISIZE_UNKNOWN: u32 = u32::MAX;

impl GzBackend {
    /// 构造。
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl Bz2Backend {
    /// 构造。
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl XzBackend {
    /// 构造。
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

macro_rules! impl_stream_backend {
    ($ty:ty, $format:expr, $kind:expr) => {
        impl ArchiveBackend for $ty {
            fn format(&self) -> ArchiveFormat {
                $format
            }

            fn list(&self, archive: &Path) -> Result<Vec<ArchiveEntry>, MzipError> {
                list_stream(archive, $kind)
            }

            fn extract(
                &self,
                archive: &Path,
                target: &Path,
                options: &ExtractOptions,
                ctx: &TaskContext,
            ) -> Result<ExtractSummary, MzipError> {
                extract_stream(archive, target, options, ctx, $kind)
            }

            fn create(
                &self,
                output: &Path,
                inputs: &[PathBuf],
                options: &CreateOptions,
                ctx: &TaskContext,
            ) -> Result<(), MzipError> {
                create_stream(output, inputs, options, ctx, $kind)
            }

            fn test(&self, archive: &Path, ctx: &TaskContext) -> Result<(), MzipError> {
                test_stream(archive, ctx, $kind)
            }
        }
    };
}

impl_stream_backend!(GzBackend, ArchiveFormat::Gz, StreamKind::Gz);
impl_stream_backend!(Bz2Backend, ArchiveFormat::Bz2, StreamKind::Bz2);
impl_stream_backend!(XzBackend, ArchiveFormat::Xz, StreamKind::Xz);

/// 单条目 stem：去压缩扩展名后的文件基名（`数据.gz` → `数据`）。
fn stem_of(archive: &Path) -> String {
    archive
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            archive.file_name().map_or_else(
                || "单流条目".to_owned(),
                |n| n.to_string_lossy().into_owned(),
            )
        })
}

/// gzip 尾部 ISIZE 预读：末 4 字节小端 = 未压缩大小（mod 2³²；
/// 多成员文件为最后一个成员的大小，仅作展示与进度提示）。
fn gz_isize_hint(file: &mut File) -> u64 {
    use std::io::Seek as _;
    let len = file.metadata().map_or(0, |m| m.len());
    if len < GZ_MIN_LEN {
        return 0;
    }
    if file.seek(std::io::SeekFrom::End(-4)).is_err() {
        return 0;
    }
    let mut buf = [0u8; 4];
    if file.read_exact(&mut buf).is_err() {
        return 0;
    }
    let isize_word = u32::from_le_bytes(buf);
    if isize_word == GZ_ISIZE_UNKNOWN {
        0
    } else {
        u64::from(isize_word)
    }
}

/// gzip 头部 MTIME 预读（偏移 4..8，小端 Unix 秒；0 = 未记录）。
fn gz_mtime_hint(file: &mut File) -> Option<u64> {
    use std::io::Seek as _;
    if file.seek(std::io::SeekFrom::Start(4)).is_err() {
        return None;
    }
    let mut buf = [0u8; 4];
    if file.read_exact(&mut buf).is_err() {
        return None;
    }
    let mtime = u32::from_le_bytes(buf);
    (mtime > 0).then_some(u64::from(mtime))
}

/// 校验单流文件魔数（不符按“压缩包无效”报错）并回卷到开头。
fn check_magic(archive: &Path, kind: StreamKind) -> Result<File, MzipError> {
    let mut file = open_archive_file(archive)?;
    let mut head = [0u8; 6];
    let n = file
        .read(&mut head)
        .map_err(|e| MzipError::io("读取压缩包失败", e))?;
    let ok = match kind {
        StreamKind::Gz => n >= 2 && head[0] == 0x1f && head[1] == 0x8b,
        StreamKind::Bz2 => n >= 4 && &head[..3] == b"BZh" && head[3].is_ascii_digit(),
        StreamKind::Xz => n >= 6 && head[..6] == [0xfd, b'7', b'z', b'X', b'Z', 0x00],
    };
    if !ok {
        return Err(MzipError::InvalidArchive {
            path: archive.to_path_buf(),
            message: "文件头魔数不匹配，不是有效的压缩文件".to_owned(),
            source: None,
        });
    }
    file.rewind()
        .map_err(|e| MzipError::io("回读压缩包失败", e))?;
    Ok(file)
}

fn kind_label(kind: StreamKind) -> &'static str {
    match kind {
        StreamKind::Gz => "GZ",
        StreamKind::Bz2 => "BZ2",
        StreamKind::Xz => "XZ",
    }
}

/// 列举：单流文件恰好 1 个条目。
fn list_stream(archive: &Path, kind: StreamKind) -> Result<Vec<ArchiveEntry>, MzipError> {
    let meta = fs::metadata(archive).map_err(|_| MzipError::not_found(archive))?;
    if !meta.is_file() {
        return Err(MzipError::not_found(archive));
    }
    let mut file = check_magic(archive, kind)?;
    let (size, modified) = if kind == StreamKind::Gz {
        let mtime = gz_mtime_hint(&mut file);
        (gz_isize_hint(&mut file), mtime)
    } else {
        // bz2/xz 头部不含未压缩大小；列举保持轻量不解码，大小未知按 0。
        (0, None)
    };
    Ok(vec![ArchiveEntry {
        name: stem_of(archive),
        kind: EntryKind::File,
        size,
        compressed_size: meta.len(),
        modified,
        crc32: None,
        is_encrypted: false,
    }])
}

/// 解压：产出 `target/stem`；支持条目选择、覆盖策略、取消、进度与输出上限。
fn extract_stream(
    archive: &Path,
    target: &Path,
    options: &ExtractOptions,
    ctx: &TaskContext,
    kind: StreamKind,
) -> Result<ExtractSummary, MzipError> {
    let stem = stem_of(archive);
    let mut summary = ExtractSummary::default();
    if !options.entry_selected(&stem) {
        return Ok(summary); // 条目未命中选择集：解出 0 个文件
    }
    let mut file = check_magic(archive, kind)?;
    let caps = OutputCaps::from_limits(options);
    let modified = if kind == StreamKind::Gz {
        let mut probe = open_archive_file(archive)?;
        gz_mtime_hint(&mut probe)
    } else {
        None
    };

    // gzip 可从 ISIZE 得到进度总量提示（可能因 mod 2³² 或多成员不准确）。
    let bytes_total = if kind == StreamKind::Gz {
        let mut probe = file
            .try_clone()
            .map_err(|e| MzipError::io("打开压缩包失败", e))?;
        let hint = gz_isize_hint(&mut probe);
        // try_clone 与原句柄共享文件游标，探测后回卷
        file.rewind()
            .map_err(|e| MzipError::io("回读压缩包失败", e))?;
        (hint > 0).then_some(hint)
    } else {
        None
    };
    let progress = Progress {
        bytes_total,
        ..Progress::new(ProgressPhase::Extracting).with_current(stem.clone())
    };
    ctx.emit(&progress);

    fs::create_dir_all(target)
        .map_err(|e| MzipError::io(format!("创建解压目录失败：{}", target.display()), e))?;
    // stem 来自归档自身文件名，仍走安全规范化（拒绝保留设备名等）。
    let rel = sanitize_entry_path(&stem).map_err(|e| MzipError::UnsafePath {
        entry: stem.clone(),
        reason: e.to_string(),
    })?;
    if let Some(max_len) = options.limits.max_path_len {
        if rel.as_os_str().len() > max_len {
            return Err(MzipError::LimitExceeded {
                message: format!("条目路径长度超过上限 {max_len}"),
            });
        }
    }
    let dest = target.join(&rel);
    let dest = match resolve_collision(&dest, options.overwrite)? {
        Collision::Skip(reason) => {
            summary.skip(&stem, reason);
            return Ok(summary);
        }
        Collision::WriteTo(path) => path,
    };
    let (tmp_file, tmp_path) = create_temp_file(target, "")?;
    let write = decode_single_stream(archive, kind, file, tmp_file, ctx, &progress, caps);

    match write {
        Ok(n) => {
            rename_into_place(&tmp_path, &dest, options.overwrite)?;
            restore_modified_time(&dest, modified)?;
            summary.files_written += 1;
            summary.bytes_written += n;
        }
        Err(e) => {
            cleanup_temp(&tmp_path);
            return Err(e);
        }
    }
    ctx.emit(&Progress {
        phase: ProgressPhase::Finalizing,
        entries_total: Some(1),
        entries_done: 1,
        bytes_done: summary.bytes_written,
        bytes_written: 0,
        ..progress
    });
    Ok(summary)
}

/// 把单流压缩文件解码进临时文件，返回写入字节数。
///
/// - GZ/BZ2 走流式解码器（增量拷贝，块级取消 + 双上限）；
/// - XZ 因 lzma-rs 无增量读取接口，一次性解码进带取消/上限的输出包装。
fn decode_single_stream(
    archive: &Path,
    kind: StreamKind,
    file: File,
    tmp_file: File,
    ctx: &TaskContext,
    progress: &Progress,
    caps: OutputCaps,
) -> Result<u64, MzipError> {
    match kind {
        StreamKind::Gz | StreamKind::Bz2 => {
            let mut reader: Box<dyn Read> = match kind {
                StreamKind::Gz => Box::new(MultiGzDecoder::new(BufReader::new(file))),
                StreamKind::Bz2 => Box::new(MultiBzDecoder::new(BufReader::new(file))),
                StreamKind::Xz => unreachable!(),
            };
            let mut writer = BufWriter::new(tmp_file);
            let n = copy_counting(&mut reader, &mut writer, ctx, progress, caps);
            n.and_then(|n| {
                writer
                    .flush()
                    .and_then(|()| writer.get_ref().sync_all())
                    .map_err(|e| MzipError::io("写入解压文件失败", e))
                    .map(|()| n)
            })
            .map_err(|e| remap_read_error(archive, e))
        }
        StreamKind::Xz => {
            let cap = match (caps.entry, caps.total) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            let mut writer =
                AbortableWriter::new(BufWriter::new(tmp_file), Some(ctx), cap, progress.clone());
            let result = lzma_rs::xz_decompress(&mut BufReader::new(file), &mut writer);
            if let Some(err) = writer.take_abort() {
                Err(err)
            } else {
                let mut inner = writer.into_inner();
                result
                    .map_err(|e| MzipError::InvalidArchive {
                        path: archive.to_path_buf(),
                        message: format!("xz 数据流解码失败：{e}"),
                        source: None,
                    })
                    .and_then(|()| {
                        inner
                            .flush()
                            .and_then(|()| inner.get_ref().sync_all())
                            .map_err(|e| MzipError::io("写入解压文件失败", e))
                    })
                    .map(|()| inner.get_ref().metadata().map_or(0, |m| m.len()))
            }
        }
    }
}

/// 创建：单流格式仅支持“单个文件 → 单个压缩文件”。
fn create_stream(
    output: &Path,
    inputs: &[PathBuf],
    options: &CreateOptions,
    ctx: &TaskContext,
    kind: StreamKind,
) -> Result<(), MzipError> {
    if options.password.is_some() {
        return Err(MzipError::UnsupportedFeature(format!(
            "{} 单流格式不支持密码加密",
            kind_label(kind)
        )));
    }
    let [input] = inputs else {
        return Err(MzipError::UnsupportedFeature(format!(
            "{} 单流格式仅支持压缩单个文件（目录或多个文件请使用 ZIP/7z/TAR）",
            kind_label(kind)
        )));
    };
    let meta = fs::symlink_metadata(input).map_err(|_| MzipError::not_found(input))?;
    if meta.is_dir() {
        return Err(MzipError::UnsupportedFeature(format!(
            "{} 单流格式不能压缩目录",
            kind_label(kind)
        )));
    }

    let Some(final_output) = resolve_output(output, options.overwrite)? else {
        return Ok(()); // Skip：保留现有文件，任务成功
    };
    let parent = final_output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), ToOwned::to_owned);
    fs::create_dir_all(&parent)
        .map_err(|e| MzipError::io(format!("创建输出目录失败：{}", parent.display()), e))?;
    let (tmp_file, tmp_path) = create_temp_file(&parent, "")?;

    let progress = Progress {
        phase: ProgressPhase::Creating,
        entries_total: Some(1),
        entries_done: 0,
        bytes_total: Some(meta.len()),
        bytes_done: 0,
        bytes_written: 0,
        current: Some(input.to_string_lossy().into_owned()),
    };
    ctx.emit(&progress);

    let input_file = File::open(input)
        .map_err(|e| MzipError::io(format!("打开输入文件失败：{}", input.display()), e))?;
    let write = encode_single_stream(
        kind, input_file, tmp_file, &tmp_path, options, ctx, &progress,
    );

    match write {
        Ok(_) => {
            if let Err(e) = sync_and_replace(&tmp_path, &final_output) {
                cleanup_temp(&tmp_path);
                return Err(e);
            }
        }
        Err(e) => {
            cleanup_temp(&tmp_path);
            return Err(e);
        }
    }
    ctx.emit(&Progress {
        phase: ProgressPhase::Finalizing,
        entries_total: Some(1),
        entries_done: 1,
        bytes_total: Some(meta.len()),
        bytes_done: meta.len(),
        bytes_written: 0,
        current: None,
    });
    Ok(())
}

/// 把单个输入文件编码进临时文件（gzip/bzip2 显式 finish 写 trailer；
/// xz 由 [`xz_compress_file`] 一次性压缩），返回压缩的明文字节数。
fn encode_single_stream(
    kind: StreamKind,
    input_file: File,
    tmp_file: File,
    tmp_path: &Path,
    options: &CreateOptions,
    ctx: &TaskContext,
    progress: &Progress,
) -> Result<u64, MzipError> {
    /// 收尾编码器：finish 写出 trailer 后刷盘。
    fn finish_encoder(
        result: std::io::Result<BufWriter<File>>,
        context: &str,
    ) -> Result<(), MzipError> {
        let writer = result.map_err(|e| MzipError::io(context, e))?;
        writer
            .into_inner()
            .map_err(|e| MzipError::io("写入压缩数据失败", e.into()))
            .and_then(|f| {
                f.sync_all()
                    .map_err(|e| MzipError::io("刷新压缩数据失败", e))
            })
    }

    match kind {
        StreamKind::Gz => {
            let mtime = input_file
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |duration| {
                    u32::try_from(duration.as_secs()).unwrap_or(u32::MAX)
                });
            let mut writer = GzBuilder::new()
                .mtime(mtime)
                .write(BufWriter::new(tmp_file), gz_level(options.level));
            let mut reader = BufReader::new(input_file);
            copy_counting(
                &mut reader,
                &mut writer,
                ctx,
                progress,
                OutputCaps::default(),
            )
            .and_then(|n| finish_encoder(writer.finish(), "完成 gzip 编码失败").map(|()| n))
        }
        StreamKind::Bz2 => {
            let mut writer = BzEncoder::new(BufWriter::new(tmp_file), bz2_level(options.level));
            let mut reader = BufReader::new(input_file);
            copy_counting(
                &mut reader,
                &mut writer,
                ctx,
                progress,
                OutputCaps::default(),
            )
            .and_then(|n| finish_encoder(writer.finish(), "完成 bzip2 编码失败").map(|()| n))
        }
        StreamKind::Xz => xz_compress_file(input_file, tmp_path, ctx, progress),
    }
}

/// 输出冲突策略；`Ok(None)` 表示按 Skip 策略保留现有文件。
fn resolve_output(output: &Path, policy: OverwritePolicy) -> Result<Option<PathBuf>, MzipError> {
    if !output.exists() {
        return Ok(Some(output.to_path_buf()));
    }
    match policy {
        OverwritePolicy::Ask => Err(MzipError::OverwriteUnresolved {
            path: output.to_path_buf(),
        }),
        OverwritePolicy::Skip => Ok(None),
        OverwritePolicy::Overwrite => Ok(Some(output.to_path_buf())),
        OverwritePolicy::AutoRename => Ok(Some(mzip_core::path::unique_sibling(output))),
    }
}

/// 完整性测试：全量解码（gzip CRC32/ISIZE、bzip2 综合 CRC、xz 块 CRC/索引
/// 由解码器在流尾自动校验）。
fn test_stream(archive: &Path, ctx: &TaskContext, kind: StreamKind) -> Result<(), MzipError> {
    let file = check_magic(archive, kind)?;
    let progress = Progress::new(ProgressPhase::Testing).with_current(stem_of(archive));
    ctx.emit(&progress);
    match kind {
        StreamKind::Gz | StreamKind::Bz2 => {
            let mut reader: Box<dyn Read> = match kind {
                StreamKind::Gz => Box::new(MultiGzDecoder::new(BufReader::new(file))),
                StreamKind::Bz2 => Box::new(MultiBzDecoder::new(BufReader::new(file))),
                StreamKind::Xz => unreachable!(),
            };
            let mut sink = std::io::sink();
            copy_counting(
                &mut reader,
                &mut sink,
                ctx,
                &progress,
                OutputCaps::default(),
            )
            .map_err(|e| remap_read_error(archive, e))?;
        }
        StreamKind::Xz => {
            // lzma-rs 一次性解码到 sink 包装（块级取消）。
            let mut writer = AbortableWriter::new(std::io::sink(), Some(ctx), None, progress);
            let result = lzma_rs::xz_decompress(&mut BufReader::new(file), &mut writer);
            if let Some(err) = writer.take_abort() {
                return Err(err);
            }
            result.map_err(|e| MzipError::InvalidArchive {
                path: archive.to_path_buf(),
                message: format!("xz 数据流解码失败：{e}"),
                source: None,
            })?;
        }
    }
    Ok(())
}
