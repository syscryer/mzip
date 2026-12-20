//! 格式后端接口。

use std::path::{Path, PathBuf};

use crate::entry::ArchiveEntry;
use crate::error::MzipError;
use crate::format::ArchiveFormat;
use crate::options::{CreateOptions, ExtractOptions};
use crate::progress::TaskContext;

/// 解压时被跳过的条目及原因（用户可读）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedEntry {
    /// 压缩包内原始条目名。
    pub name: String,
    /// 跳过原因。
    pub reason: String,
}

/// 解压结果摘要。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractSummary {
    /// 成功写入的文件数（含以文本形式保存的符号链接）。
    pub files_written: u64,
    /// 新创建的目录数（已存在的目录合并计入 0）。
    pub dirs_created: u64,
    /// 写入的总字节数。
    pub bytes_written: u64,
    /// 被跳过的条目。
    pub skipped: Vec<SkippedEntry>,
}

impl ExtractSummary {
    /// 记录一个跳过的条目。
    pub fn skip(&mut self, name: impl Into<String>, reason: impl Into<String>) {
        self.skipped.push(SkippedEntry {
            name: name.into(),
            reason: reason.into(),
        });
    }
}

/// 格式后端接口。
///
/// - 实现必须是同步的、`Send + Sync` 且无共享可变状态；
///   由任务调度层放入后台线程调用，后端不得操作 UI 或启动外部进程。
/// - 传入的 [`TaskContext`] 用于进度上报与取消检查；
///   长耗时循环应在每个条目与每个数据块边界调用
///   [`TaskContext::check_cancel`]。
/// - 解压写入必须复用 [`crate::path::sanitize_entry_path`] 做路径安全检查，
///   不安全条目跳过并记入摘要，不得中断整个任务。
pub trait ArchiveBackend: Send + Sync {
    /// 该后端负责的格式。
    fn format(&self) -> ArchiveFormat;

    /// 列举压缩包条目（只读，不落盘）。
    ///
    /// # Errors
    /// 路径不存在、压缩包无效或读取失败。
    fn list(&self, archive: &Path) -> Result<Vec<ArchiveEntry>, MzipError>;

    /// 带密码列举压缩包条目：加密头的归档（如 7z「加密文件名」）解析
    /// 头部即需要密码。默认实现忽略密码回落到 [`ArchiveBackend::list`]
    /// （文件名明文的格式密码只在解压时生效）。
    ///
    /// # Errors
    /// 同 [`ArchiveBackend::list`]；密码错误返回
    /// [`MzipError::WrongPassword`]。
    fn list_with_password(
        &self,
        archive: &Path,
        password: &str,
    ) -> Result<Vec<ArchiveEntry>, MzipError> {
        let _ = password;
        self.list(archive)
    }

    /// 解压整个压缩包到 `target` 目录（不存在则创建）。
    ///
    /// 目录条目与已有目录合并；同名文件按 `options.overwrite` 处理。
    ///
    /// # Errors
    /// 压缩包无效、超出安全限制、覆盖策略未解析或 IO 失败；
    /// 取消返回 [`MzipError::Cancelled`]。
    fn extract(
        &self,
        archive: &Path,
        target: &Path,
        options: &ExtractOptions,
        ctx: &TaskContext,
    ) -> Result<ExtractSummary, MzipError>;

    /// 创建压缩包：`inputs` 中的文件直接入包，目录递归入包
    /// （条目名以各输入的文件名为根，行为与常见压缩软件一致）。
    ///
    /// 输出先写同目录临时文件，全部条目写入成功后原子替换。
    ///
    /// # Errors
    /// 输入不存在、输出冲突策略未解析、压缩包写入失败或取消。
    fn create(
        &self,
        output: &Path,
        inputs: &[PathBuf],
        options: &CreateOptions,
        ctx: &TaskContext,
    ) -> Result<(), MzipError>;

    /// 完整性测试：逐条目解压并校验（CRC 等），不落盘。
    ///
    /// # Errors
    /// 压缩包无效、任何条目校验失败或取消。
    fn test(&self, archive: &Path, ctx: &TaskContext) -> Result<(), MzipError>;

    /// 使用可选密码执行完整性测试。默认忽略密码并回落到 [`ArchiveBackend::test`]；
    /// 支持加密内容的后端应覆盖此方法。
    ///
    /// # Errors
    /// 同 [`ArchiveBackend::test`]；密码缺失或错误时返回对应密码错误。
    fn test_with_password(
        &self,
        archive: &Path,
        password: Option<&str>,
        ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        let _ = password;
        self.test(archive, ctx)
    }

    /// 删除压缩包内的条目并重写归档。
    ///
    /// - `names` 为压缩包内完整路径；目录条目（带或不带尾部 `/`）
    ///   表示删除其整棵子树；
    /// - `password` 为加密压缩包的密码（None 表示调用方未提供）；
    /// - 重写走"同目录临时文件 + 成功后原子替换"，失败/取消不得破坏原压缩包；
    /// - 实现应复用 [`TaskContext`] 的取消检查，长循环按条目边界检查。
    ///
    /// 默认返回 [`MzipError::UnsupportedFeature`]，由各格式后端按能力实现。
    ///
    /// # Errors
    /// 压缩包无效、条目不存在（建议返回明确错误）、加密压缩包缺少密码
    /// （[`MzipError::PasswordRequired`]）、IO 失败或取消。
    fn remove_entries(
        &self,
        _archive: &Path,
        _names: &[String],
        _password: Option<&str>,
        _ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        Err(MzipError::UnsupportedFeature(format!(
            "{} 删除条目",
            self.format().name()
        )))
    }

    /// 向已有压缩包追加条目并重写归档。
    ///
    /// - `inputs` 语义与 [`ArchiveBackend::create`] 一致：文件直接入包、
    ///   目录递归入包，条目名以各输入的文件名为根；
    /// - 重写走"同目录临时文件 + 成功后原子替换"，失败/取消不得破坏原压缩包；
    /// - 密码/固实/分卷/注释沿用 `options` 的创建语义（与 [`ArchiveBackend::create`]
    ///   同一口径）；加密压缩包无法读取保留条目时应返回明确错误
    ///   （如 [`MzipError::PasswordRequired`]）；
    /// - 实现应复用 [`TaskContext`] 的取消检查，长循环按条目边界检查。
    ///
    /// 默认返回 [`MzipError::UnsupportedFeature`]，由各格式后端按能力实现。
    ///
    /// # Errors
    /// 输入不存在、压缩包无效、加密压缩包缺少密码、IO 失败或取消。
    fn add_entries(
        &self,
        _archive: &Path,
        _inputs: &[PathBuf],
        _options: &CreateOptions,
        _ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        Err(MzipError::UnsupportedFeature(format!(
            "{} 添加条目",
            self.format().name()
        )))
    }

    /// 重命名压缩包内的单个条目（文件或目录，目录含整棵子树）并重写归档。
    ///
    /// - `from`/`to` 均为压缩包内完整路径（目录可带或不带尾部 `/`）；
    /// - `to` 不能是已存在的条目名（调用方负责预检，后端仍应防御）；
    /// - `password` 为加密压缩包的密码（None 表示调用方未提供）；
    /// - 重写走"同目录临时文件 + 成功后原子替换"，失败/取消不得破坏原压缩包。
    ///
    /// 默认返回 [`MzipError::UnsupportedFeature`]。
    ///
    /// # Errors
    /// 源条目不存在、目标已存在、加密压缩包缺少密码、IO 失败或取消。
    fn rename_entry(
        &self,
        _archive: &Path,
        _from: &str,
        _to: &str,
        _password: Option<&str>,
        _ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        Err(MzipError::UnsupportedFeature(format!(
            "{} 重命名条目",
            self.format().name()
        )))
    }

    /// 在压缩包内复制条目（同包内复制为副本；跨包时把 `dest_archive` 的
    /// 条目复制进 `archive`），并重写目标归档。
    ///
    /// - `names` 为源包内的条目完整路径（目录含整棵子树）；
    /// - `dest_archive` 等于 `archive` 时为同包复制，副本名由 `new_name`
    ///   指定（调用方负责生成不冲突名）；
    /// - 重写走"同目录临时文件 + 成功后原子替换"，失败/取消不得破坏目标压缩包。
    ///
    /// 默认返回 [`MzipError::UnsupportedFeature`]。
    ///
    /// # Errors
    /// 源条目不存在、目标已存在、加密压缩包缺少密码、IO 失败或取消。
    fn copy_entries(
        &self,
        _archive: &Path,
        _dest_archive: &Path,
        _names: &[String],
        _new_name: Option<&str>,
        _password: Option<&str>,
        _ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        Err(MzipError::UnsupportedFeature(format!(
            "{} 复制条目",
            self.format().name()
        )))
    }

    /// 把条目移动到目标压缩包（同包内为纯重命名路径；跨包为复制后删除），
    /// 并重写涉及的归档。
    ///
    /// 默认返回 [`MzipError::UnsupportedFeature`]。
    ///
    /// # Errors
    /// 源条目不存在、目标已存在、加密压缩包缺少密码、IO 失败或取消。
    fn move_entries(
        &self,
        _archive: &Path,
        _dest_archive: &Path,
        _names: &[String],
        _new_name: Option<&str>,
        _password: Option<&str>,
        _ctx: &TaskContext,
    ) -> Result<(), MzipError> {
        Err(MzipError::UnsupportedFeature(format!(
            "{} 移动条目",
            self.format().name()
        )))
    }
}
