//! 压缩包条目模型。

/// 条目类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryKind {
    /// 普通文件。
    File,
    /// 目录。
    Directory,
    /// 符号链接。
    Symlink,
    /// 其他特殊条目（设备、FIFO 等），第一阶段一律按不安全处理。
    Other,
}

/// 压缩包内一个条目的描述性快照（列举结果，不代表打开的句柄）。
///
/// 字段全部是基本类型，便于 UI 模型直接绑定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    /// 压缩包内原始名称，`/` 分隔，目录条目以 `/` 结尾。
    /// 保留原始写法用于展示；写入磁盘前的安全检查见 [`crate::path`]。
    pub name: String,
    /// 条目类型。
    pub kind: EntryKind,
    /// 未压缩大小（字节）。
    pub size: u64,
    /// 压缩后大小（字节）。
    pub compressed_size: u64,
    /// 修改时间（Unix 秒）；格式未提供时为 `None`。
    pub modified: Option<u64>,
    /// CRC32 校验值；格式未提供时为 `None`。
    pub crc32: Option<u32>,
    /// 条目是否加密。
    pub is_encrypted: bool,
}

impl ArchiveEntry {
    /// 展示用文件名（路径最后一个组件）。
    #[must_use]
    pub fn file_name(&self) -> &str {
        self.name
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(&self.name)
    }

    /// 是否为目录条目。
    #[must_use]
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, EntryKind::Directory)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_name_of_various_paths() {
        let entry = |name: &str| ArchiveEntry {
            name: name.to_string(),
            kind: EntryKind::File,
            size: 0,
            compressed_size: 0,
            modified: None,
            crc32: None,
            is_encrypted: false,
        };
        assert_eq!(entry("a.txt").file_name(), "a.txt");
        assert_eq!(entry("dir/子目录/文件.txt").file_name(), "文件.txt");
        assert_eq!(entry("dir/").file_name(), "dir");
    }
}
