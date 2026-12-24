//! 7z 分卷支持：创建侧字节流切分，读取侧分卷探测与拼接。
//!
//! 7z 分卷（`.7z.001/.002/...`）在格式上只是单一 7z 字节流的顺序切分，
//! 官方 7-Zip 按拼接读取。本模块：
//! - 创建：临时单包写好后按分卷大小切分为 `输出.001` 起，末卷为余量；
//! - 读取：入参为 `.001` 首卷时探测同目录连续分卷，校验签名头声明的
//!   逻辑总大小后按偏移直接访问对应卷。

use mzip_core::volume::VolumeReader;
#[cfg(test)]
use std::fs;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use mzip_core::error::MzipError;
use mzip_core::progress::TaskContext;

/// 拷贝缓冲大小（切分）。
const CHUNK: usize = 256 * 1024;

/// 分卷大小下限：过小的分卷会产出海量碎文件，视为非法输入。
pub(crate) const MIN_VOLUME_SIZE: u64 = 1024;

/// 7z 签名头长度。
const SIGNATURE_HEADER_LEN: u64 = 32;

/// 7z 签名（`7z\xBC\xAF\x27\x1C`）。
const SEVEN_Z_SIGNATURE: [u8; 6] = [b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C];

/// 判断路径是否是分卷首卷（扩展名 `.001`，大小写不敏感）。
pub(crate) fn is_first_volume(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("001"))
}

/// 去掉末尾 `.001` 得到分卷基名（`a.7z.001` → `a.7z`）。
pub(crate) fn volume_base(first: &Path) -> PathBuf {
    first.with_extension("")
}

/// 基名下的第 `n` 卷路径（1 起；三位编号，超过 999 自然增长位数）。
pub(crate) fn volume_path(base: &Path, n: u64) -> PathBuf {
    let name = base.file_name().map_or_else(
        || "archive.7z".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    base.with_file_name(format!("{name}.{n:03}"))
}

/// 探测同目录连续分卷：`first`（`.001`）起向上探测 `.002...`，
/// 直到第一个缺失的编号。返回全部存在的连续卷（至少含首卷）。
pub(crate) fn probe_volumes(first: &Path) -> Vec<PathBuf> {
    let base = volume_base(first);
    let mut volumes = vec![first.to_path_buf()];
    for n in 2.. {
        let path = volume_path(&base, n);
        if !path.is_file() {
            break;
        }
        volumes.push(path);
    }
    volumes
}

/// 读取首卷签名头，返回归档声明的逻辑总大小
/// （32 + `NextHeaderOffset` + `NextHeaderSize`），并校验 7z 签名。
fn declared_total_size(first: &Path) -> Result<u64, MzipError> {
    let io = |e: std::io::Error| MzipError::io(format!("读取分卷头失败：{}", first.display()), e);
    let mut header = [0u8; 32];
    File::open(first)
        .map_err(io)?
        .read_exact(&mut header)
        .map_err(io)?;
    if header[..6] != SEVEN_Z_SIGNATURE {
        return Err(MzipError::InvalidArchive {
            path: first.to_path_buf(),
            message: "不是有效的 7z 分卷（签名不匹配）".to_owned(),
            source: None,
        });
    }
    let read_u64 = |range: std::ops::Range<usize>| {
        u64::from_le_bytes(header[range].try_into().expect("8 字节切片"))
    };
    let next_header_offset = read_u64(12..20);
    let next_header_size = read_u64(20..28);
    SIGNATURE_HEADER_LEN
        .checked_add(next_header_offset)
        .and_then(|n| n.checked_add(next_header_size))
        .ok_or_else(|| MzipError::InvalidArchive {
            path: first.to_owned(),
            message: "7z 头声明的长度溢出".into(),
            source: None,
        })
}

pub(crate) fn source(first: &Path, ctx: &TaskContext) -> Result<VolumeReader, MzipError> {
    if !first.is_file() {
        return Err(MzipError::not_found(first));
    }
    if !is_first_volume(first) {
        return VolumeReader::open(vec![first.to_owned()], ctx);
    }
    let expected = declared_total_size(first)?;
    let reader = VolumeReader::open(probe_volumes(first), ctx)?;
    let total = reader.total_size();
    if total < expected {
        return Err(MzipError::InvalidArchive {
            path: first.to_path_buf(),
            message: format!(
                "分卷不完整：各卷合计 {total} 字节，小于归档头声明的 {expected} 字节（可能缺失中间或末尾分卷）"
            ),
            source: None,
        });
    }

    Ok(reader)
}

/// 把 `single` 单包按 `volume_size` 字节切分为 `base.001、base.002...`
/// （末卷为余量）。先写完新卷再发布，发布失败时恢复旧卷。
pub(crate) fn split_into_volumes(
    single: &Path,
    base: &Path,
    volume_size: u64,
    replace_base: bool,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let staged = stage_volumes(single, base, volume_size, replace_base, ctx)?;
    mzip_core::storage::publish_file_set(&staged.replacements, &staged.obsolete)
}

pub(crate) struct StagedVolumes {
    _staging: tempfile::TempDir,
    pub replacements: Vec<(PathBuf, PathBuf)>,
    pub obsolete: Vec<PathBuf>,
}

pub(crate) fn stage_volumes(
    single: &Path,
    base: &Path,
    volume_size: u64,
    replace_base: bool,
    ctx: &TaskContext,
) -> Result<StagedVolumes, MzipError> {
    debug_assert!(volume_size >= MIN_VOLUME_SIZE);
    let parent = base
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let staging = tempfile::Builder::new()
        .prefix(".mzip-volumes-")
        .tempdir_in(parent)
        .map_err(|e| MzipError::io("创建分卷暂存目录失败", e))?;
    let staged_base = staging.path().join("archive.7z");

    let open = |path: &Path| {
        File::open(path).map_err(|e| MzipError::io(format!("打开单包失败：{}", path.display()), e))
    };
    let mut src = open(single)?;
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
    let mut obsolete = Vec::new();
    for index in replacements.len() as u64 + 1.. {
        let old = volume_path(base, index);
        if !old.exists() {
            break;
        }
        obsolete.push(old);
    }
    if replace_base && base.exists() {
        obsolete.push(base.to_path_buf());
    }
    Ok(StagedVolumes {
        _staging: staging,
        replacements,
        obsolete,
    })
}

/// 切分主循环：按卷逐个写出，每卷写满 `volume_size`（末卷为余量）。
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
    let mut index: u64 = 1;
    while remaining > 0 {
        ctx.check_cancel()?;
        let volume_bytes = remaining.min(volume_size);
        let path = volume_path(base, index);
        let mut out = File::create(&path)
            .map_err(|e| MzipError::io(format!("创建分卷失败：{}", path.display()), e))?;
        let mut left = volume_bytes;
        let volume_write = loop {
            if left == 0 {
                break Ok(());
            }
            let want = usize::try_from(left.min(buf.len() as u64)).unwrap_or(buf.len());
            let n = src
                .read(&mut buf[..want])
                .map_err(|e| MzipError::io("读取单包数据失败", e))?;
            if n == 0 {
                break Err(MzipError::io(
                    "读取单包数据失败",
                    std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "单包在切分途中提前结束",
                    ),
                ));
            }
            out.write_all(&buf[..n])
                .map_err(|e| MzipError::io("写入分卷失败", e))?;
            left -= n as u64;
        };
        out.sync_all()
            .map_err(|e| MzipError::io("刷新分卷失败", e))?;
        drop(out);
        volume_write?;
        written.push(path);
        remaining -= volume_bytes;
        index += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> TaskContext {
        TaskContext::new()
    }

    #[test]
    fn first_volume_detection() {
        assert!(is_first_volume(Path::new("a.7z.001")));
        assert!(is_first_volume(Path::new(
            "a.7z.001".to_uppercase().as_str()
        )));
        assert!(is_first_volume(Path::new("data.001")));
        assert!(!is_first_volume(Path::new("a.7z")));
        assert!(!is_first_volume(Path::new("a.7z.002")));
        assert!(!is_first_volume(Path::new("a.001.7z")));
    }

    #[test]
    fn volume_paths_follow_three_digit_numbering() {
        let base = Path::new("out/a.7z");
        assert_eq!(volume_path(base, 1), Path::new("out/a.7z.001"));
        assert_eq!(volume_path(base, 12), Path::new("out/a.7z.012"));
        assert_eq!(volume_path(base, 1000), Path::new("out/a.7z.1000"));
    }

    #[test]
    fn volume_base_strips_first_index() {
        assert_eq!(volume_base(Path::new("a.7z.001")), Path::new("a.7z"));
    }

    /// 切分 + 拼接往返：非整除大小，字节级一致，末卷为余量。
    #[test]
    fn split_then_join_round_trips_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let single = tmp.path().join("single.bin");
        let payload: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(&single, &payload).unwrap();

        let base = tmp.path().join("a.7z");
        // 非整除：10000 / 3072 → 4 卷，末卷 784 字节。
        split_into_volumes(&single, &base, 3072, true, &ctx()).unwrap();

        assert_eq!(
            fs::metadata(base.with_file_name("a.7z.001")).unwrap().len(),
            3072
        );
        assert_eq!(
            fs::metadata(base.with_file_name("a.7z.002")).unwrap().len(),
            3072
        );
        assert_eq!(
            fs::metadata(base.with_file_name("a.7z.003")).unwrap().len(),
            3072
        );
        assert_eq!(
            fs::metadata(base.with_file_name("a.7z.004")).unwrap().len(),
            784
        );
        assert!(!base.with_file_name("a.7z.005").exists());

        let first = base.with_file_name("a.7z.001");
        let volumes = probe_volumes(&first);
        assert_eq!(volumes.len(), 4);
        let mut data = Vec::new();
        VolumeReader::open(volumes, &ctx())
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, payload);
    }

    /// 分卷大小校验由调用方（create）负责；签名头校验拒绝非 7z 首卷。
    #[test]
    fn declared_size_rejects_non_7z_header() {
        let tmp = tempfile::tempdir().unwrap();
        let first = tmp.path().join("x.001");
        fs::write(&first, b"this is definitely not a 7z stream").unwrap();
        let err = declared_total_size(&first).unwrap_err();
        assert!(matches!(err, MzipError::InvalidArchive { .. }), "{err:?}");
    }
}
