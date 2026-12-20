//! ZIP 完整性测试：逐条目读取并触发 CRC 校验，不落盘。

use std::io;
use std::path::Path;

use mzip_core::error::MzipError;
use mzip_core::progress::{Progress, ProgressPhase, TaskContext};

use crate::util::{OutputCaps, copy_counting, remap_read_error, zip_error};

use crate::backend::ZipReader;

pub(crate) fn verify(
    zip: &mut ZipReader,
    infos: &[(String, u64)],
    archive: &Path,
    password: Option<&str>,
    ctx: &TaskContext,
) -> Result<(), MzipError> {
    let entries_total = u64::try_from(infos.len()).unwrap_or(u64::MAX);
    let bytes_total: u64 = infos.iter().map(|(_, size)| size).sum();
    let mut bytes_done: u64 = 0;

    for (idx, (name, _size)) in infos.iter().enumerate() {
        ctx.check_cancel()?;
        let base = Progress {
            phase: ProgressPhase::Testing,
            entries_total: Some(entries_total),
            entries_done: idx as u64,
            bytes_total: Some(bytes_total),
            bytes_done,
            bytes_written: 0,
            current: Some(name.clone()),
        };
        ctx.emit(&base);

        // 读取全部内容：zip crate 在读完时校验 CRC，不匹配会在这里报错。
        // 校验不落盘，实际输出上限不适用。
        let mut file = match password.filter(|value| !value.is_empty()) {
            Some(password) => zip
                .by_index_decrypt(idx, password.as_bytes())
                .map_err(|e| zip_error(archive, e))?,
            None => zip.by_index(idx).map_err(|e| zip_error(archive, e))?,
        };
        let n = copy_counting(
            &mut file,
            &mut io::sink(),
            ctx,
            &base,
            OutputCaps::default(),
            None,
        )
        .map_err(|e| remap_read_error(archive, e))?;
        bytes_done += n;
    }
    Ok(())
}
