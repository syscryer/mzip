//! 对按字节切分的归档提供随机访问。只打开当前卷，跨卷定位不复制数据。

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;

use crate::{MzipError, TaskContext};

pub struct VolumeReader {
    parts: Vec<(u64, PathBuf)>,
    current: Option<(usize, File)>,
    pos: u64,
}

impl VolumeReader {
    /// 按文件顺序索引分卷。
    ///
    /// # Errors
    /// 任务取消、元数据读取失败或累计长度溢出时返回错误。
    pub fn open(paths: Vec<PathBuf>, ctx: &TaskContext) -> Result<Self, MzipError> {
        let mut parts = Vec::with_capacity(paths.len());
        let mut end = 0u64;
        for path in paths {
            ctx.check_cancel()?;
            let size = path
                .metadata()
                .map_err(|e| MzipError::io(format!("读取分卷大小失败：{}", path.display()), e))?
                .len();
            end = end
                .checked_add(size)
                .ok_or_else(|| MzipError::LimitExceeded {
                    message: "分卷总长度溢出".into(),
                })?;
            parts.push((end, path));
        }
        Ok(Self {
            parts,
            current: None,
            pos: 0,
        })
    }

    #[must_use]
    pub fn total_size(&self) -> u64 {
        self.parts.last().map_or(0, |p| p.0)
    }
}

impl Read for VolumeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.total_size() {
            return Ok(0);
        }
        let index = self.parts.partition_point(|p| p.0 <= self.pos);
        let (end, path) = &self.parts[index];
        if self.current.as_ref().is_none_or(|c| c.0 != index) {
            let mut file = File::open(path)?;
            let start = if index == 0 {
                0
            } else {
                self.parts[index - 1].0
            };
            if self.pos != start {
                file.seek(SeekFrom::Start(self.pos - start))?;
            }
            self.current = Some((index, file));
        }
        let count = usize::try_from(*end - self.pos)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let n = self.current.as_mut().unwrap().1.read(&mut buf[..count])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "分卷长度在读取时发生变化",
            ));
        }
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for VolumeReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let next = match from {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.total_size().checked_add_signed(delta),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        if next == self.pos {
            return Ok(next);
        }
        if let Some((i, file)) = &mut self.current {
            let start = if *i == 0 { 0 } else { self.parts[*i - 1].0 };
            if (start..self.parts[*i].0).contains(&next) {
                file.seek(SeekFrom::Start(next - start))?;
            } else {
                self.current = None;
            }
        }
        self.pos = next;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seek_empty_parts_and_truncated_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let parts: Vec<_> = ["ab", "", "cde"]
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let p = tmp.path().join(i.to_string());
                std::fs::write(&p, s).unwrap();
                p
            })
            .collect();
        let mut r = VolumeReader::open(parts.clone(), &TaskContext::new()).unwrap();
        let mut data = [0; 3];
        r.seek(SeekFrom::End(-4)).unwrap();
        r.read_exact(&mut data).unwrap();
        assert_eq!(&data, b"bcd");
        assert!(r.seek(SeekFrom::Current(-5)).is_err());
        r.seek(SeekFrom::Current(-4)).unwrap();
        std::fs::write(&parts[2], "").unwrap();
        assert_eq!(
            r.read_exact(&mut data).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}
