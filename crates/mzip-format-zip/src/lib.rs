//! mzip-format-zip：基于 [`zip`] crate 的 ZIP 后端。
//!
//! 能力范围：
//! - 创建（存储 / Deflate 快速、标准、最大）、列举、解压、完整性测试；
//! - 解压支持条目选择（`ExtractOptions::entries`：单条目、目录子树、部分提取）；
//! - AES-256（AE-2）加密创建与解密：密码非空时文件条目 AES 加密
//!   （压缩等级照常生效，不退化为 `ZipCrypto`）；读取侧同时兼容 AES
//!   与传统 `ZipCrypto` 归档；需要密码 → `PasswordRequired`，密码错误 →
//!   `WrongPassword`；
//! - 归档注释写入（`CreateOptions::comment`，≤ 65535 字节）；
//! - 扩展时间戳：每条目附 Info-ZIP UT extra（Unix 秒全精度），
//!   同时写 DOS 时间（`zip` crate 写入端不自动生成 UT）；
//! - 删除条目（`remove_entries`）：保留条目按原始压缩数据原样复制到
//!   同目录临时包，成功后原子替换；不解密、不重压缩、无需密码，
//!   加密条目的密文原样搬运；
//! - 追加条目（`add_entries`）：保留条目 `raw_copy` + 新条目按创建语义
//!   压缩写入（同目录临时包 + 原子替换）；新条目与保留条目同名时自动
//!   改名 `name (2).ext`（非破坏性追加）；加密包可追加（保留条目密文
//!   搬运，新条目按密码 AES-256 加密）；注释非空时替换、否则保留原注释；
//! - UTF-8（含中文）文件名、目录条目、空目录、ZIP64 读取与按需写入；
//! - 解压路径安全复用 [`mzip_core::path`]，不安全条目跳过并记录；
//! - 输出先写同目录临时文件，成功后原子替换，取消/失败清理临时文件；
//! - 压缩炸弹防护双层：声明大小预检之外，写入前对单条目与任务累计的
//!   实际解压输出字节数硬限制（见 [`mzip_core::options::SafetyLimits`]），
//!   超限中止、清理临时文件并返回 `LimitExceeded`。
//!
//! 明确限制：
//! - 加密条目的文件名不隐藏（ZIP AES 规范不加密元数据；如需隐藏文件名
//!   请使用 7z 加密头）；
//! - 传统 `ZipCrypto` 归档的密码校验只有 1/256 概率可信，错误密码可能
//!   表现为 CRC 校验失败（`InvalidArchive`）而非 `WrongPassword`；
//! - `test`（完整性校验）接口不携带密码，加密压缩包校验返回
//!   `PasswordRequired`；
//! - 旧归档文件名自动识别可能有歧义，列举和解压支持手动指定编码；
//! - Windows 下包内符号链接以普通文本文件保存（内容为链接目标）；
//! - `zip` crate 读取端会把归档内重名条目折叠为最后一条；
//!   创建端因此对多个输入产生的同名条目主动处理——`AutoRename`
//!   自动改为 `name (2).ext`（目录重命名同步子树前缀），其余策略返回
//!   `InvalidInput` 错误由上层决策；
//! - 分卷支持按字节切分的 .zip.001 序列；
//! - ZIP64：读取与 >4GiB 条目写入均支持；未在 CI 中覆盖真实超大文件场景。

mod add;
mod backend;
mod create;
mod datetime;
mod edit;
mod encoding;
mod extract;
mod remove;
mod util;
mod verify;
mod volume;

pub use backend::ZipBackend;
pub use encoding::NameEncoding;
