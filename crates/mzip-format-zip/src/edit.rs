//! ZIP 编辑使用原始压缩数据。复制只提交目标包，移动在两端都准备好后一起发布。
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use mzip_core::storage::{publish_file_set, sync_output, temporary_output};
use mzip_core::{MzipError, Progress, ProgressPhase, TaskContext, transfer};

use crate::backend::scan_entries;
use crate::create::{sync_and_replace, zip_write_err};
use crate::util::{open_archive_file, zip_error};

type ZipReader = zip::ZipArchive<BufReader<File>>;

fn open_and_scan(archive: &Path) -> Result<(ZipReader, Vec<(String, u64)>), MzipError> {
    let file = open_archive_file(archive)?;
    let mut src = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| zip_error(archive, e))?;
    let infos = scan_entries(archive, &mut src)?;
    Ok((src, infos))
}

// zip 的原始复制保留 AES 元数据，传统 ZipCrypto 的加密标记无法随选项写回。
pub(crate) fn raw_entry<'a>(
    reader: &'a mut ZipReader,
    index: usize,
    path: &Path,
) -> Result<zip::read::ZipFile<'a, BufReader<File>>, MzipError> {
    let file = reader.by_index_raw(index).map_err(|e| zip_error(path, e))?;
    if file.encrypted() && !file.options().has_encryption() {
        return Err(MzipError::UnsupportedFeature(
            "编辑含传统 ZipCrypto 加密条目的 ZIP".into(),
        ));
    }
    Ok(file)
}

pub(crate) fn preserve_comment(
    reader: &ZipReader,
    writer: &mut zip::ZipWriter<File>,
) -> Result<(), MzipError> {
    writer
        .set_raw_comment(reader.comment().into())
        .map_err(zip_write_err)
}

pub(crate) fn rename_entry(
    archive: &Path,
    from: &str,
    to: &str,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let (mut src, infos) = open_and_scan(archive)?;
    let names = || infos.iter().map(|(name, _)| name.as_str());
    let plan = transfer::plan(archive, names(), &[from.to_owned()], Some(to), ctx)?;
    let target = to.trim_end_matches('/');
    if names().any(|n| n == target || n.strip_prefix(target).is_some_and(|s| s.starts_with('/'))) {
        return Err(MzipError::InvalidInput {
            path: archive.to_owned(),
            message: format!("“{to}”已存在于压缩包内"),
        });
    }
    transfer::check_conflicts(archive, names(), plan.iter().map(|(_, n)| n.as_str()))?;
    let mut renamed = plan.into_iter().peekable();
    let tmp = temporary_output(archive)?;
    let mut writer = zip::ZipWriter::new(File::create(&tmp)?);
    preserve_comment(&src, &mut writer)?;
    let mut progress = Progress::new(ProgressPhase::Creating);
    progress.entries_total = Some(infos.len() as u64);
    progress.bytes_total = Some(
        infos
            .iter()
            .fold(0u64, |n, (_, size)| n.saturating_add(*size)),
    );
    for (i, (name, size)) in infos.iter().enumerate() {
        ctx.check_cancel()?;
        progress.current = Some(name.clone());
        ctx.emit(&progress);
        let file = raw_entry(&mut src, i, archive)?;
        if let Some((_, new)) = renamed.next_if(|(index, _)| *index == i) {
            writer
                .raw_copy_file_rename(file, new)
                .map_err(zip_write_err)?;
        } else {
            writer.raw_copy_file(file).map_err(zip_write_err)?;
        }
        progress.entries_done += 1;
        progress.bytes_done = progress.bytes_done.saturating_add(*size);
    }
    writer.finish().map_err(zip_write_err)?;
    drop(src);
    ctx.check_cancel()?;
    sync_and_replace(&tmp, archive)
}

fn prepare_copy(
    src_archive: &Path,
    dest_archive: &Path,
    names: &[String],
    new_name: Option<&str>,
    ctx: &TaskContext,
) -> Result<tempfile::TempPath, MzipError> {
    ctx.check_cancel()?;
    let (mut src, src_infos) = open_and_scan(src_archive)?;
    let (mut dest, dest_infos) = open_and_scan(dest_archive)?;
    let plan = transfer::plan(
        src_archive,
        src_infos.iter().map(|(s, _)| s.as_str()),
        names,
        new_name,
        ctx,
    )?;
    transfer::check_conflicts(
        dest_archive,
        dest_infos.iter().map(|(s, _)| s.as_str()),
        plan.iter().map(|(_, s)| s.as_str()),
    )?;
    let tmp = temporary_output(dest_archive)?;
    let mut writer = zip::ZipWriter::new(File::create(&tmp)?);
    preserve_comment(&dest, &mut writer)?;
    for i in 0..dest_infos.len() {
        ctx.check_cancel()?;
        let file = raw_entry(&mut dest, i, dest_archive)?;
        writer.raw_copy_file(file).map_err(zip_write_err)?;
    }
    for (i, target) in plan {
        ctx.check_cancel()?;
        let file = raw_entry(&mut src, i, src_archive)?;
        writer
            .raw_copy_file_rename(file, target)
            .map_err(zip_write_err)?;
    }
    writer.finish().map_err(zip_write_err)?;
    ctx.check_cancel()?;
    Ok(tmp)
}

pub(crate) fn copy_entries_from(
    src: &Path,
    dest: &Path,
    names: &[String],
    new_name: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let tmp = prepare_copy(src, dest, names, new_name, ctx)?;
    sync_and_replace(&tmp, dest)
}

pub(crate) fn move_entries_from(
    src: &Path,
    dest: &Path,
    names: &[String],
    new_name: Option<&str>,
    _password: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    if src.canonicalize()? == dest.canonicalize()? {
        let (from, to) = transfer::same_archive_move(src, names, new_name)?;
        return rename_entry(src, from, to, ctx);
    }
    let copied = prepare_copy(src, dest, names, new_name, ctx)?;
    let remaining = crate::remove::prepare_remove(src, names, ctx)?;
    sync_output(&copied)?;
    sync_output(&remaining)?;
    ctx.check_cancel()?;
    publish_file_set(
        &[
            (copied.to_path_buf(), dest.to_owned()),
            (remaining.to_path_buf(), src.to_owned()),
        ],
        &[],
    )
}
