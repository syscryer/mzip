//! mzip-format-7z：基于 [`sevenz_rust2`] 的 7z 后端。
//!
//! 当前能力：
//! - 创建、列举与解压（LZMA/LZMA2 等常见编码，多线程解码）；
//! - 创建与追加保留空目录，固实压缩按需打开文件，逐块检查取消。
//! - 固实压缩（`CreateOptions::solid`）：全部文件合入单一固实块，
//!   压缩率更高；条目命名与非固实路径一致；
//! - 分卷（`CreateOptions::volume`，字节）：临时单包写好后切分为
//!   `输出.7z.001/.002/...`（末卷为余量，大小 < 1KiB 视为非法输入）；
//!   读取侧以首卷 `.001` 打开时自动探测同目录连续分卷并直接跨卷读取
//!   （缺失分卷报明确错误），list/extract/test/remove 全部可用，
//!   单卷 `.7z` 行为不变；
//! - 解压支持条目选择（`ExtractOptions::entries`：单条目、目录子树、部分提取）；
//! - 删除条目（`remove_entries`）：保留条目解压后重新压缩重写整包，
//!   同目录临时文件 + 成功后原子替换，未命中静默忽略（幂等）；
//!   分卷输入按原分卷大小重新切分，单卷 `.001` 原地替换；
//! - 追加条目（`add_entries`）：整包重写（全部保留条目解压重压 + 新条目
//!   按创建语义写入，固实 / AES 沿用 `CreateOptions`）；加密包用
//!   `options.password` 打开，缺密码报 `PasswordRequired`；分卷包按原
//!   分卷大小重新切分；同名新条目直接追加（解压时后者覆盖前者）；
//! - 完整性测试会实际解码并校验每个条目；
//! - 加密归档：创建侧 `CreateOptions::password` 以 AES-256 加密
//!   （可与固实、分卷组合），解压侧 `ExtractOptions::password` 提供密码
//!   即可解压，未提供密码时返回 [`MzipError::PasswordRequired`]；
//!   `CreateOptions::encrypt_names` 加密归档头（文件名/大小/时间不可见，
//!   浏览列表也需要密码；默认 `false` = 仅内容加密，文件名可见）；
//!   编辑类整包重写（删除/重命名/追加）保持原包的头加密属性；
//! - 解压路径安全复用 [`mzip_core::path`]，不安全条目跳过并记录；
//! - 写入前对单条目与任务累计的实际输出字节数强制上限（压缩炸弹防护）；
//! - 同名冲突按 [`OverwritePolicy`] 处理，文件先写临时文件再原子替换。
//!
//! 明确限制：
//! - 注释：sevenz-rust2 0.23 未实现 7z 归档注释的读写（上游 TODO），
//!   `CreateOptions::comment` 当前被忽略；
//! - 删除条目为"解压后重新压缩"整包重写（sevenz-rust2 无原始数据复制），
//!   大压缩包耗时接近重新创建；重写后条目顺序可能与原包不同（无数据流
//!   的条目移至末尾）；删除加密包需在 `remove_entries` 的 password 参数
//!   提供密码。追加条目（`add_entries`）同属整包重写：固实块结构重写
//!   后不保留、大包耗时接近重新创建；删除/追加共用上述限制；
//!
//! [`sevenz_rust2`] 默认特性含 `aes256`/`compress`/`util`，全部为纯 Rust 依赖。

mod backend;
mod edit;
mod volume;

pub use backend::SevenZBackend;
