//! ZIP 分卷：单包按固定字节大小切分为 `名称.zip.001/.002…`（与 7z 分卷
//! 相同的命名与切分口径）。ZIP 格式本身无分卷元数据，解压侧按同目录同
//! 基名的有序分卷按逻辑偏移直接读取。

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use mzip_core::error::MzipError;
use mzip_core::progress::{Progress, ProgressPhase, TaskContext};

/// 分卷最小尺寸（与 7z 口径一致）。
pub(crate) const MIN_VOLUME_SIZE: u64 = 1024;

/// 分卷文件名后缀起始序号。
const FIRST_INDEX: u64 = 1;

/// 读取块大小。
const CHUNK: usize = 512 * 1024;

/// 第 N 个分卷的路径（`base` 为单包路径）。
pub(crate) fn volume_path(base: &Path, index: u64) -> PathBuf {
    let mut name = base.as_os_str().to_os_string();
    name.push(format!(".{index:03}"));
    PathBuf::from(name)
}

/// 把单包 `single` 切分为 `base` 基名的分卷序列。
pub(crate) fn split_into_volumes(
    single: &Path,
    base: &Path,
    volume_size: u64,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    debug_assert!(volume_size >= MIN_VOLUME_SIZE);
    let parent = base
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let staging = tempfile::Builder::new()
        .prefix(".mzip-volumes-")
        .tempdir_in(parent)
        .map_err(|e| MzipError::io("创建分卷暂存目录失败", e))?;
    let staged_base = staging.path().join("archive.zip");

    let mut src = File::open(single)
        .map_err(|e| MzipError::io(format!("打开单包失败：{}", single.display()), e))?;
    let total = src
        .metadata()
        .map_err(|e| MzipError::io("读取单包大小失败", e))?
        .len();

    let mut written: Vec<PathBuf> = Vec::new();
    split_loop(
        &mut src,
        total,
        &staged_base,
        volume_size,
        ctx,
        &mut written,
    )?;
    drop(src);
    ctx.check_cancel()?;
    let replacements: Vec<_> = written
        .into_iter()
        .enumerate()
        .map(|(index, from)| (from, volume_path(base, index as u64 + 1)))
        .collect();
    let mut obsolete: Vec<_> = probe_volumes(base)
        .into_iter()
        .skip(replacements.len())
        .collect();
    if base.exists() {
        obsolete.push(base.to_path_buf());
    }
    mzip_core::storage::publish_file_set(&replacements, &obsolete)
}

/// 切分主循环：每卷写满 `volume_size`（末卷为余量）。
fn split_loop(
    src: &mut File,
    total: u64,
    base: &Path,
    volume_size: u64,
    ctx: &TaskContext,
    written: &mut Vec<PathBuf>,
) -> Result<(), MzipError> {
    let mut buf = vec![0u8; CHUNK];
    let mut remaining = total;
    let mut index: u64 = FIRST_INDEX;
    let mut done: u64 = 0;
    while remaining > 0 {
        ctx.check_cancel()?;
        let volume_bytes = remaining.min(volume_size);
        let path = volume_path(base, index);
        let mut out = File::create(&path)
            .map_err(|e| MzipError::io(format!("创建分卷失败：{}", path.display()), e))?;
        let mut left = volume_bytes;
        let volume_write: Result<(), MzipError> = loop {
            let want = usize::try_from(left.min(CHUNK as u64)).unwrap_or(CHUNK);
            let read = src
                .read(&mut buf[..want])
                .map_err(|e| MzipError::io("读取单包数据失败", e))?;
            if read == 0 {
                break Err(MzipError::io(
                    "读取单包数据失败",
                    std::io::Error::from(std::io::ErrorKind::UnexpectedEof),
                ));
            }
            out.write_all(&buf[..read])
                .map_err(|e| MzipError::io(format!("写入分卷失败：{}", path.display()), e))?;
            left -= read as u64;
            done += read as u64;
            if left == 0 {
                break Ok(());
            }
        };
        out.sync_all()
            .map_err(|e| MzipError::io(format!("刷新分卷失败：{}", path.display()), e))?;
        drop(out);
        volume_write?;
        written.push(path);
        remaining -= volume_bytes;
        index += 1;
        ctx.emit(&Progress {
            phase: ProgressPhase::Creating,
            entries_total: Some(total),
            entries_done: done,
            bytes_total: Some(total),
            bytes_done: done,
            bytes_written: done,
            current: Some(format!("分卷 {index}")),
        });
    }
    ctx.emit(&Progress {
        phase: ProgressPhase::Finalizing,
        entries_total: Some(total),
        entries_done: done,
        bytes_total: Some(total),
        bytes_done: done,
        bytes_written: 0,
        current: None,
    });
    Ok(())
}

/// 按基名探测已存在的分卷序列（`.001` 起连续编号，遇缺口停止）。
pub(crate) fn probe_volumes(base: &Path) -> Vec<PathBuf> {
    let mut volumes = Vec::new();
    let mut index = FIRST_INDEX;
    loop {
        let path = volume_path(base, index);
        if path.is_file() {
            volumes.push(path);
            index += 1;
        } else {
            break;
        }
    }
    volumes
}
