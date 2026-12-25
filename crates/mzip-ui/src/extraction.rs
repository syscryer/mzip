//! 解压目标与批量任务状态。批量串行执行，重试密码时仅重试当前归档。
use super::*;
use mzip_core::{
    ArchiveFormat, ExtractOptions, ExtractSummary, MzipError, TaskContext, path::unique_sibling,
};
use mzip_format_zip::{NameEncoding, ZipBackend};
use std::fs;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Destination {
    #[default]
    Exact,
    Here,
    Named,
    Smart,
    Separate,
}

#[derive(Clone, Default)]
pub struct Batch {
    pub mode: Destination,
    pub started: Option<std::time::Instant>,
    pub paths: Arc<[PathBuf]>,
    pub index: usize,
    pub failures: usize,
    pub files: u64,
    pub skipped: usize,
    pub details: String,
}

pub fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub use mzip_core::path::output_dir;
pub fn extract(
    path: &Path,
    target: &Path,
    options: &ExtractOptions,
    ctx: &TaskContext,
    encoding: NameEncoding,
) -> Result<ExtractSummary, MzipError> {
    if ArchiveFormat::detect(path) == Some(ArchiveFormat::Zip) {
        ZipBackend.extract_encoded(path, target, options, ctx, encoding)
    } else {
        backend_for(path)
            .ok_or_else(|| MzipError::UnsupportedFormat(path.display().to_string()))?
            .extract(path, target, options, ctx)
    }
}

pub fn run(
    path: &Path,
    target: &Path,
    mode: Destination,
    options: &ExtractOptions,
    ctx: &TaskContext,
    encoding: NameEncoding,
) -> Result<(PathBuf, ExtractSummary), MzipError> {
    let dest = match mode {
        Destination::Exact => target.to_owned(),
        Destination::Here => parent(path).to_owned(),
        Destination::Named => output_dir(path),
        Destination::Separate | Destination::Smart => {
            // 在目标磁盘暂存后移动，避免流式 TAR 重复解码及密码重试留下半成品。
            let base = if mode == Destination::Separate {
                fs::create_dir_all(target)?;
                target
            } else {
                parent(path)
            };
            let stage = tempfile::Builder::new().prefix(".mzip-").tempdir_in(base)?;
            let result = extract(path, stage.path(), options, ctx, encoding)?;
            ctx.check_cancel()?;
            let mut items = fs::read_dir(stage.path())?;
            let first = items.next().transpose()?;
            let (source, dest) = match first {
                Some(dir)
                    if mode == Destination::Smart
                        && dir.file_type()?.is_dir()
                        && items.next().transpose()?.is_none() =>
                {
                    (dir.path(), base.join(dir.file_name()))
                }
                _ => (
                    stage.path().to_owned(),
                    output_dir(
                        &base.join(path.file_name().ok_or_else(|| MzipError::not_found(path))?),
                    ),
                ),
            };
            drop(items);
            let dest = unique_sibling(&dest);
            fs::rename(&source, &dest)
                .map_err(|e| MzipError::io(format!("无法移至 {}", dest.display()), e))?;
            return Ok((dest, result));
        }
    };
    if dest
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err(MzipError::UnsafePath {
            entry: dest.display().to_string(),
            reason: "解压目标是符号链接".into(),
        });
    }
    let summary = extract(path, &dest, options, ctx, encoding)?;
    Ok((dest, summary))
}

#[cfg(test)]
mod tests {
    use super::{
        Destination, ExtractOptions, NameEncoding, Path, TaskContext, ZipBackend, fs, output_dir,
        run,
    };
    use mzip_core::{ArchiveBackend, CreateOptions};
    #[test]
    fn destinations_strip_compound_extensions() {
        for file in [
            "项目.TAR.GZ",
            "项目.tar.bz2",
            "项目.tar.xz",
            "项目.TAR.ZST",
            "项目.tar.zstd",
            "项目.tar.lz4",
            "项目.zip.001",
            "项目.7Z.001",
            "项目.iso",
        ] {
            assert_eq!(output_dir(Path::new(file)), Path::new("项目"));
        }
        for file in ["...zip", "..zip", "CON.zip"] {
            assert_eq!(output_dir(Path::new(file)), Path::new("解压文件"));
        }
    }
    #[test]
    fn smart_single_root_and_collision() {
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("src").join("root");
        fs::create_dir_all(&input).unwrap();
        fs::write(input.join("test.txt"), b"data").unwrap();
        let zip = tmp.path().join("sample.zip");
        let ctx = TaskContext::new();
        ZipBackend
            .create(&zip, &[input], &CreateOptions::default(), &ctx)
            .unwrap();
        for dir in ["root", "root (2)"] {
            let (out, _) = run(
                &zip,
                tmp.path(),
                Destination::Smart,
                &ExtractOptions::default(),
                &ctx,
                NameEncoding::Auto,
            )
            .unwrap();
            assert_eq!(out, tmp.path().join(dir));
            assert_eq!(fs::read(out.join("test.txt")).unwrap(), b"data");
        }
        assert!(!tmp.path().join("sample").exists());
    }
    #[test]
    fn multi_root_and_batch_modes() {
        let tmp = tempfile::tempdir().unwrap();
        let zip = tmp.path().join("sample.zip");
        let ctx = TaskContext::new();
        let inputs = ["a", "b"].map(|f| tmp.path().join(f));
        for file in &inputs {
            fs::write(file, b"abc").unwrap();
        }
        ZipBackend
            .create(&zip, &inputs, &CreateOptions::default(), &ctx)
            .unwrap();
        let target = tmp.path().join("batch");
        for (mode, name) in [
            (Destination::Smart, "sample"),
            (Destination::Separate, "batch/sample"),
            (Destination::Separate, "batch/sample (2)"),
            (Destination::Exact, "batch"),
        ] {
            let (actual, report) = run(
                &zip,
                &target,
                mode,
                &ExtractOptions::default(),
                &ctx,
                NameEncoding::Auto,
            )
            .unwrap();
            assert_eq!(report.files_written, 2);
            assert_eq!(actual, tmp.path().join(name));
            assert_eq!(fs::read(actual.join("a")).unwrap(), b"abc");
        }
    }
    #[test]
    fn failed_smart_extraction_leaves_no_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("bad.zip");
        fs::write(&file, b"bad").unwrap();
        assert!(
            run(
                &file,
                tmp.path(),
                Destination::Smart,
                &ExtractOptions::default(),
                &TaskContext::new(),
                NameEncoding::Auto
            )
            .is_err()
        );
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }
}
