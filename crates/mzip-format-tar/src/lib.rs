//! mzip-format-tar：基于 [`tar`]、[`flate2`]、[`bzip2`]、[`lzma_rs`] 的
//! TAR 与 GZ/BZ2/XZ 后端（全部纯 Rust，零 C 依赖）。
//!
//! 后端集合（均实现 [`mzip_core::backend::ArchiveBackend`]）：
//! - [`TarBackend`]：`.tar` 与组合流 `.tar.gz/.tgz`、`.tar.bz2/.tbz/.tbz2`、
//!   `.tar.xz/.txz`（按文件扩展名选择解码/编码器包住 [`tar`] 的读写）；
//! - [`GzBackend`] / [`Bz2Backend`] / [`XzBackend`]：单流格式，
//!   一个 `.gz/.bz2/.xz` 文件即单条目归档（条目名为去扩展名的 stem，
//!   解压产出 `target/stem`）。
//!
//! 能力范围：
//! - 创建（目录递归、中文名、mtime 保留、空目录、gzip/bzip2 等级映射）、
//!   列举、解压、完整性测试；
//! - 解压支持条目选择（`ExtractOptions::entries`：单条目、目录子树）、
//!   覆盖策略、取消与进度；
//! - 解压路径安全复用 [`mzip_core::path`]（sanitize/符号链接祖先检查），
//!   不安全条目跳过并记录；硬链接、FIFO、设备节点等特殊条目跳过；
//! - 压缩炸弹防护：声明大小增量预检之外，写入前对单条目与任务累计的
//!   实际输出字节数硬限制（见 [`mzip_core::options::SafetyLimits`]）；
//! - 输出先写同目录临时文件，成功后原子替换，取消/失败清理临时文件。
//!
//! 明确限制（第一阶段）：
//! - **TAR 为流式格式**：列举与解压需要顺序解码全部数据（组合流同样），
//!   进度的条目总数/总字节为未知（`None`）；条目无压缩后大小与 CRC；
//! - TAR.XZ 经 lzma-rust2 流式读写，支持多成员，解码内存上限 256 MiB。
//!   解压后校验尾部，再发布选中的文件。独立 .xz 仍采用 lzma-rs 单流。
//! - gzip 与 bzip2 采用多成员解码器。
//! - **gzip 大小提示**：列举的条目大小取自尾部 ISIZE（mod 2³²、多成员
//!   文件为最后一个成员），仅作展示；
//! - 密码（TAR/GZ/BZ2/XZ 均不支持加密，传入密码报
//!   `UnsupportedFeature`）、固实、分卷、注释、`remove_entries` 均未实现；
//! - 非 UTF-8 条目名按有损转换处理；GNU 稀疏条目按普通数据处理。
//!
//! 选型（`docs/压缩核心选型.md`）：tar 用 [`tar`]；gzip 用 [`flate2`]
//! （纯 Rust zlib-rs 后端，与 zip crate 8.6 的依赖特性对齐，未引入第二套
//! 后端）；bzip2 用 [`bzip2`] 0.6 crate——该 crate 由 Trifecta Tech
//! Foundation 维护，**默认链接纯 Rust 移植 `libbz2-rs-sys`**（不编译
//! C libbz2）；xz 用 [`lzma_rs`]（纯 Rust，社区在后门事件后主推）。

mod backend_stream;
mod backend_tar;
mod codec;
mod util;

pub use backend_stream::{Bz2Backend, GzBackend, XzBackend};
pub use backend_tar::TarBackend;
