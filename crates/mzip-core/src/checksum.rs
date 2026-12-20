//! 文件校验码。用同一个文件句柄和缓冲区一次计算所有值。
use crate::{MzipError, Progress, ProgressPhase, TaskContext};
use md5::Md5;
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checksums {
    pub sha256: String,
    pub blake3: String,
    pub md5: String,
    pub crc32: String,
}
impl Checksums {
    #[must_use]
    pub fn values(&self) -> [(&'static str, &str); 4] {
        [
            ("SHA-256", &self.sha256),
            ("BLAKE3", &self.blake3),
            ("MD5", &self.md5),
            ("CRC32", &self.crc32),
        ]
    }

    #[must_use]
    pub fn matching_algorithm(&self, expected: &str) -> Option<&'static str> {
        self.values()
            .into_iter()
            .find(|(_, v)| v.eq_ignore_ascii_case(expected.trim()))
            .map(|(name, _)| name)
    }
}

/// 计算本地普通文件的校验值。支持暂停与取消。
///
/// # Errors
/// 输入非普通文件、读失败、检测到文件变动或用户取消时返回错误。
pub fn checksum_file(path: &Path, ctx: &TaskContext) -> Result<Checksums, MzipError> {
    ctx.check_cancel()?;
    if !path.is_file() {
        return Err(MzipError::InvalidInput {
            path: path.to_owned(),
            message: "请选择一个普通文件".into(),
        });
    }
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    let mut progress =
        Progress::new(ProgressPhase::Testing).with_current(path.display().to_string());
    progress.bytes_total = Some(meta.len());
    ctx.emit(&progress);
    let mut buf = vec![0; 256 * 1024];
    let mut sha = Sha256::new();
    let mut md = Md5::new();
    let mut blake = blake3::Hasher::new();
    let mut crc = crc32fast::Hasher::new();
    loop {
        ctx.check_cancel()?;
        let len = file.read(&mut buf)?;
        if len == 0 {
            break;
        }
        let bytes = &buf[..len];
        sha.update(bytes);
        md.update(bytes);
        blake.update(bytes);
        crc.update(bytes);
        progress.bytes_done += len as u64;
        ctx.emit(&progress);
    }
    if progress.bytes_done != meta.len() || file.metadata()?.modified().ok() != meta.modified().ok()
    {
        return Err(MzipError::InvalidInput {
            path: path.to_owned(),
            message: "校验期间文件已变化，请重试".into(),
        });
    }
    Ok(Checksums {
        sha256: format!("{:x}", sha.finalize()),
        md5: format!("{:x}", md.finalize()),
        blake3: blake.finalize().to_hex().to_string(),
        crc32: format!("{:08x}", crc.finalize()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn known_values_and_cancellation() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(temp.path(), b"abc").unwrap();
        let ctx = TaskContext::new();
        let hashes = checksum_file(temp.path(), &ctx).unwrap();
        assert_eq!(
            hashes.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hashes.blake3,
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
        );
        assert_eq!(hashes.md5, "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(hashes.matching_algorithm(" 352441C2 "), Some("CRC32"));
        assert_eq!(hashes.matching_algorithm("abc"), None);
        ctx.cancel_token().cancel();
        assert!(matches!(
            checksum_file(temp.path(), &ctx),
            Err(MzipError::Cancelled)
        ));
    }
}
