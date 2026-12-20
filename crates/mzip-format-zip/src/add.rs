//! ZIP 追加条目（P2-6）：保留条目按原始压缩数据原样复制到同目录临时包，
//! 新输入复用创建路径的压缩写入，成功后原子替换。
//!
//! 与 [`remove`] 同模式：`raw_copy` 不解密、不重压缩、无需密码
//! （加密条目的密文原样搬运），因此加密 ZIP 也能追加（新条目按
//! `options.password` 决定是否 AES-256 加密，与创建语义一致）。
//!
//! 同名冲突：新条目以 `AutoRename` 口径自动改名（`name (2).ext`，目录
//! 改名同步子树前缀），保留条目不受影响——非破坏性追加。
//! 注释：`options.comment` 非空时写入新注释，否则保留原归档注释。

use std::collections::HashSet;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use mzip_core::error::MzipError;
use mzip_core::options::{CreateOptions, OverwritePolicy};
use mzip_core::progress::{Progress, ProgressPhase, TaskContext};

use crate::backend::scan_entries;
use crate::create::{
    MAX_COMMENT_LEN, plan_entries, sync_and_replace, write_entries, zip_write_err,
};
use crate::util::{cleanup_temp, create_temp_file, open_archive_file, zip_error};

type ZipReader = zip::ZipArchive<BufReader<File>>;

pub(crate) fn add_entries(
    archive: &Path,
    inputs: &[PathBuf],
    options: &CreateOptions,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    if inputs.is_empty() {
        return Err(MzipError::InvalidInput {
            path: archive.to_path_buf(),
            message: "至少需要一个输入路径".to_owned(),
        });
    }
    if let Some(comment) = &options.comment {
        if comment.len() > MAX_COMMENT_LEN {
            return Err(MzipError::InvalidInput {
                path: archive.to_path_buf(),
                message: format!(
                    "注释长度 {} 超过 ZIP 上限 {MAX_COMMENT_LEN} 字节",
                    comment.len()
                ),
            });
        }
    }
    if options.volume.is_some() {
        return Err(MzipError::UnsupportedFeature(
            "ZIP 追加条目不支持分卷".to_owned(),
        ));
    }

    ctx.emit(&Progress::new(ProgressPhase::Preparing));
    let file = open_archive_file(archive)?;
    let mut src = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| zip_error(archive, e))?;
    let infos = scan_entries(archive, &mut src)?;

    // 原有条目名作为已占用名：新条目同名时自动改名（不覆盖保留条目）。
    let used: HashSet<String> = infos.iter().map(|(name, _)| name.clone()).collect();
    let plan = plan_entries(inputs, OverwritePolicy::AutoRename, used)?;

    let entries_total = u64::try_from(infos.len() + plan.len()).unwrap_or(u64::MAX);
    let kept_bytes: u64 = infos.iter().map(|(_, size)| size).sum();
    let new_bytes: u64 = plan.iter().map(|entry| entry.size).sum();
    let bytes_total = kept_bytes.saturating_add(new_bytes);

    let parent = archive
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), ToOwned::to_owned);
    let (tmp_file, tmp_path) = create_temp_file(&parent, ".zip")?;
    let rewrite = rewrite_with_added(
        &mut src,
        &infos,
        &plan,
        tmp_file,
        &tmp_path,
        archive,
        options,
        ctx,
        entries_total,
        bytes_total,
    );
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

/// 把保留条目按原始压缩数据复制、新条目按创建语义压缩写入 `out`。
///
/// 进度按条目推进；保留条目的字节数用归档声明大小近似（原始复制不产生
/// 解压字节，与 [`remove`] 同口径），新条目按实际压缩写入累计，
/// 总量仍单调到达 `bytes_total`。
#[allow(clippy::too_many_arguments)]
fn rewrite_with_added(
    src: &mut ZipReader,
    infos: &[(String, u64)],
    plan: &[crate::create::PlannedEntry],
    out: File,
    out_path: &Path,
    archive: &Path,
    options: &CreateOptions,
    ctx: &TaskContext,
    entries_total: u64,
    bytes_total: u64,
) -> Result<(), MzipError> {
    let mut writer = zip::ZipWriter::new(out);
    let mut bytes_done: u64 = 0;

    // 1) 保留条目：raw_copy 原样搬运（同 remove，含加密条目的密文）。
    for (done, index) in (0..infos.len()).enumerate() {
        ctx.check_cancel()?;
        ctx.emit(&Progress {
            phase: ProgressPhase::Creating,
            entries_total: Some(entries_total),
            entries_done: done as u64,
            bytes_total: Some(bytes_total),
            bytes_done,
            bytes_written: 0,
            current: Some(infos[index].0.clone()),
        });
        // by_index_raw：不解密也不校验 CRC，加密条目的密文原样搬运。
        let file = src.by_index_raw(index).map_err(|e| zip_error(archive, e))?;
        bytes_done = bytes_done.saturating_add(infos[index].1);
        writer.raw_copy_file(file).map_err(zip_write_err)?;
    }

    // 2) 新条目：复用创建路径的写入循环（进度计数从保留条目之后衔接）。
    write_entries(
        &mut writer,
        out_path,
        plan,
        options,
        ctx,
        entries_total,
        infos.len() as u64,
        bytes_done,
        bytes_total,
    )?;

    // 3) 注释：options 提供新注释，否则保留原归档注释
    //    （ZIP 注释按 UTF-8 字节往返，长度上限在入口已校验）。
    let original_comment = String::from_utf8_lossy(src.comment()).into_owned();
    let comment = options
        .comment
        .clone()
        .filter(|c| !c.is_empty())
        .unwrap_or(original_comment);
    if !comment.is_empty() {
        writer.set_comment(comment).map_err(zip_write_err)?;
    }
    writer.finish().map_err(zip_write_err)?;
    Ok(())
}
