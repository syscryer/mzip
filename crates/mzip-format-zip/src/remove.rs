//! ZIP 删除条目：保留条目按原始压缩数据原样复制到同目录临时包，成功后原子替换。
//!
//! 复制走 `ZipWriter::raw_copy_file`：不解压、不重压缩、无需密码
//! （加密条目的密文原样搬运），删除前后其余条目的压缩数据逐字节不变。

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use mzip_core::error::MzipError;
use mzip_core::options::ExtractOptions;
use mzip_core::progress::{Progress, ProgressPhase, TaskContext};

use crate::backend::scan_entries;
use crate::create::{sync_and_replace, zip_write_err};
use crate::util::{cleanup_temp, create_temp_file, open_archive_file, zip_error};

type ZipReader = zip::ZipArchive<BufReader<File>>;

pub(crate) fn remove_entries(
    archive: &Path,
    names: &[String],
    _password: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    // 判定口径与解压条目选择一致：目录选择器（带/不带尾部 `/`）删除整棵
    // 子树，空字符串选择器删除整包，未命中静默忽略（幂等）。
    let selector = ExtractOptions {
        entries: Some(names.to_vec()),
        ..ExtractOptions::default()
    };

    let file = open_archive_file(archive)?;
    let mut src = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| zip_error(archive, e))?;
    let infos = scan_entries(archive, &mut src)?;
    let matches = selector.entry_matcher();
    let kept: Vec<usize> = (0..infos.len())
        .filter(|&i| !matches(&infos[i].0))
        .collect();

    ctx.emit(&Progress::new(ProgressPhase::Preparing));
    let parent = archive
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), ToOwned::to_owned);
    let (tmp_file, tmp_path) = create_temp_file(&parent, ".zip")?;
    let rewrite = rewrite_entries(&mut src, &infos, &kept, tmp_file, archive, ctx);
    // 先释放原包文件句柄再替换，避免 Windows 上删除被占用的目标失败。
    drop(src);
    match rewrite.and_then(|()| sync_and_replace(&tmp_path, archive)) {
        Ok(()) => Ok(()),
        Err(e) => {
            cleanup_temp(&tmp_path);
            Err(e)
        }
    }
}

/// 把保留条目按原始压缩数据复制到 `out`。
///
/// 进度按条目推进；字节数使用归档声明大小近似（原始复制不产生
/// 解压字节，总量仍单调到达 `bytes_total`）。
fn rewrite_entries(
    src: &mut ZipReader,
    infos: &[(String, u64)],
    kept: &[usize],
    out: File,
    archive: &Path,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let entries_total = u64::try_from(kept.len()).unwrap_or(u64::MAX);
    let bytes_total: u64 = kept.iter().map(|&i| infos[i].1).sum();
    let mut writer = zip::ZipWriter::new(out);
    let mut bytes_done: u64 = 0;

    for (done, &i) in kept.iter().enumerate() {
        ctx.check_cancel()?;
        ctx.emit(&Progress {
            phase: ProgressPhase::Creating,
            entries_total: Some(entries_total),
            entries_done: done as u64,
            bytes_total: Some(bytes_total),
            bytes_done,
            bytes_written: 0,
            current: Some(infos[i].0.clone()),
        });

        // by_index_raw：不解密也不校验 CRC，加密条目的密文原样搬运。
        let file = src.by_index_raw(i).map_err(|e| zip_error(archive, e))?;
        bytes_done = bytes_done.saturating_add(infos[i].1);
        writer.raw_copy_file(file).map_err(zip_write_err)?;
    }
    writer.finish().map_err(zip_write_err)?;
    Ok(())
}
