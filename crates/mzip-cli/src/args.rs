//! 命令行参数解析：把 `mzip.exe` 的启动参数解析为 [`Command`]。
//!
//! 这是右键菜单、文件关联与命令行共用的统一参数协议；
//! 解析只做语法检查，路径存在性与格式识别在执行层（[`crate::run`]）完成。

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::PathBuf;

use mzip_core::{ArchiveFormat, CompressionLevel, OverwritePolicy};

/// 解析错误（面向用户的中文消息）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParseError {
    message: String,
}

impl ParseError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// 错误消息（测试断言用；正常运行经 `Display` 输出）。
    #[cfg(test)]
    #[must_use]
    pub(crate) fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// 一次 CLI 调用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cli {
    /// 要执行的命令。
    pub(crate) command: Command,
}

/// 顶层命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Command {
    /// 显示帮助。
    Help,
    /// 显示版本。
    Version,
    /// 打开压缩包（移交主界面）。
    Open {
        /// 要打开的压缩包（至少一个）。
        archives: Vec<PathBuf>,
    },
    /// 解压压缩包。
    Extract {
        password_stdin: bool,
        /// 压缩包路径。
        archive: PathBuf,
        /// 解压目标。
        dest: ExtractDestination,
        /// 同名冲突策略。
        overwrite: OverwritePolicy,
    },
    /// 创建压缩包。
    Compress(CompressArgs),
    /// 测试压缩包完整性。
    Test {
        password_stdin: bool,
        /// 压缩包路径。
        archive: PathBuf,
    },
    /// 平台系统集成（安装器与高级用途）。
    Platform(PlatformCommand),
}

/// 解压目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExtractDestination {
    /// 压缩包同名目录（默认，对应“解压到同名目录”）。
    SameNameFolder,
    /// 压缩包所在目录（对应“解压到当前目录”）。
    Here,
    /// 指定目录。
    Dir(PathBuf),
    /// 由界面弹出目录选择（对应“解压到指定目录”）。
    PickInUi,
}

/// 创建压缩包参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompressArgs {
    /// 输入文件或目录（至少一个）。
    pub(crate) inputs: Vec<PathBuf>,
    /// 输出路径；`None` 表示按首个输入派生，或由界面弹窗选择。
    pub(crate) output: Option<PathBuf>,
    /// 目标格式，省略时按输出扩展名选择，`None` 默认 ZIP。
    pub(crate) format: Option<ArchiveFormat>,
    /// 压缩等级（默认标准）。
    pub(crate) level: CompressionLevel,
    /// 弹出压缩选项窗口（与 `output` 互斥，需要主界面）。
    pub(crate) dialog: bool,
}

/// `mzip platform` 子命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PlatformCommand {
    /// 查询集成状态。
    Status,
    /// 注册右键菜单。
    RegisterMenu {
        /// 写入全局位置（需要管理员）。
        machine_wide: bool,
        /// 只生成计划，不改系统。
        dry_run: bool,
    },
    /// 注销右键菜单。
    UnregisterMenu { machine_wide: bool, dry_run: bool },
    /// 注册文件关联。
    RegisterAssociations {
        /// 扩展名列表（如 zip、7z）。
        extensions: Vec<String>,
        /// 申请接管默认应用（默认只注册“打开方式”）。
        become_default: bool,
        machine_wide: bool,
        dry_run: bool,
    },
    /// 注销文件关联。
    UnregisterAssociations {
        extensions: Vec<String>,
        machine_wide: bool,
        dry_run: bool,
    },
    /// 注册卸载项。
    RegisterUninstall { machine_wide: bool, dry_run: bool },
    /// 注销卸载项。
    UnregisterUninstall { machine_wide: bool, dry_run: bool },
    /// 注销全部集成项（卸载流程使用）。
    UnregisterAll { machine_wide: bool, dry_run: bool },
}

/// 解析启动参数（不含程序名）。
///
/// # Errors
/// 参数缺失、未知选项或取值非法。
pub(crate) fn parse(argv: &[OsString]) -> Result<Cli, ParseError> {
    let mut parser = Parser::new(argv);
    match parser.peek_str() {
        Some("-h" | "--help") => {
            return Ok(Cli {
                command: Command::Help,
            });
        }
        Some("-V" | "--version") => {
            return Ok(Cli {
                command: Command::Version,
            });
        }
        _ => {}
    }
    if parser.is_empty() {
        return Err(ParseError::new(
            "缺少子命令；可用：open/extract/compress/test/platform",
        ));
    }
    let word = parser
        .next_word()
        .ok_or_else(|| ParseError::new("子命令必须是有效文本"))?;
    // 裸路径（包激活双击 / 拖入终端传入的文件）不是命令：回退按 open 处理。
    // 路径特征：盘符冒号、目录分隔符或扩展名点；选项（- 开头）仍按未知命令报错。
    let looks_like_path = |text: &str| {
        text.contains(':') || text.contains('\\') || text.contains('/') || text.contains('.')
    };
    let command = match word {
        "help" => Command::Help,
        "version" => Command::Version,
        "open" => parse_open(&mut parser)?,
        "extract" => parse_extract(&mut parser)?,
        "compress" => parse_compress(&mut parser)?,
        "test" => parse_test(&mut parser)?,
        "platform" => parse_platform(&mut parser)?,
        other if looks_like_path(other) => {
            // 裸路径：回退为 open（next_word 已消费首 token，remaining 只补后续参数）
            let mut argv = vec![OsString::from(word)];
            argv.extend(parser.remaining().iter().cloned());
            parse_open_argv(&argv)?
        }
        other => {
            return Err(ParseError::new(format!(
                "未知子命令：{other}；可用：open/extract/compress/test/platform"
            )));
        }
    };
    Ok(Cli { command })
}

/// 判断 token 是否是选项（以 `-` 开头且不是单独的 `-`）。
fn is_flag(text: &str) -> bool {
    text.len() > 1 && text.starts_with('-')
}

fn parse_open(parser: &mut Parser) -> Result<Command, ParseError> {
    let rest = parser.remaining().to_vec();
    parser.skip_all();
    parse_open_argv(&rest)
}

/// `open` 的参数解析（`Parser` 或裸路径回退共用）。
fn parse_open_argv(argv: &[OsString]) -> Result<Command, ParseError> {
    let mut archives = Vec::new();
    for token in argv {
        if let Some(text) = token.to_str() {
            if is_flag(text) {
                return Err(ParseError::new(format!(
                    "open 不支持选项：{text}（见 mzip --help）"
                )));
            }
        }
        archives.push(PathBuf::from(token));
    }
    if archives.is_empty() {
        return Err(ParseError::new("open 需要至少一个压缩包路径"));
    }
    Ok(Command::Open { archives })
}

fn parse_extract(parser: &mut Parser) -> Result<Command, ParseError> {
    let mut archive: Option<PathBuf> = None;
    let mut password_stdin = false;
    let mut dest: Option<ExtractDestination> = None;
    let mut overwrite = OverwritePolicy::Ask;
    while let Some(token) = parser.next_os() {
        match token.to_str() {
            Some(flag) if is_flag(flag) => match flag {
                "--password-stdin" => password_stdin = true,
                "-d" | "--dest" => {
                    ensure_dest_free(dest.as_ref())?;
                    let value = parser.value_os("--dest")?;
                    dest = Some(ExtractDestination::Dir(PathBuf::from(value)));
                }
                "--here" => {
                    ensure_dest_free(dest.as_ref())?;
                    dest = Some(ExtractDestination::Here);
                }
                "--pick-dest" => {
                    ensure_dest_free(dest.as_ref())?;
                    dest = Some(ExtractDestination::PickInUi);
                }
                "--overwrite" => {
                    overwrite = parse_overwrite(&parser.value_str("--overwrite")?)?;
                }
                other => {
                    return Err(ParseError::new(format!(
                        "extract 不支持选项：{other}（见 mzip --help）"
                    )));
                }
            },
            _ => {
                if archive.is_some() {
                    return Err(ParseError::new("extract 只接受一个压缩包路径"));
                }
                archive = Some(PathBuf::from(token));
            }
        }
    }
    let archive = archive.ok_or_else(|| ParseError::new("extract 需要一个压缩包路径"))?;
    let dest = dest.unwrap_or(ExtractDestination::SameNameFolder);
    if password_stdin && dest == ExtractDestination::PickInUi {
        return Err(ParseError::new(
            "--password-stdin 不能与 --pick-dest 一起使用，请在窗口内输入密码",
        ));
    }
    Ok(Command::Extract {
        password_stdin,
        archive,
        dest,
        overwrite,
    })
}

fn ensure_dest_free(dest: Option<&ExtractDestination>) -> Result<(), ParseError> {
    if dest.is_some() {
        Err(ParseError::new(
            "--dest、--here 与 --pick-dest 只能选择一个",
        ))
    } else {
        Ok(())
    }
}

fn parse_compress(parser: &mut Parser) -> Result<Command, ParseError> {
    let mut inputs = Vec::new();
    let mut output = None;
    let mut format = None;
    let mut tar_suffix = None;
    let mut level = CompressionLevel::Normal;
    let mut dialog = false;
    while let Some(token) = parser.next_os() {
        match token.to_str() {
            Some(flag) if is_flag(flag) => match flag {
                "-o" | "--output" => {
                    let value = parser.value_os("--output")?;
                    output = Some(PathBuf::from(value));
                }
                "-f" | "--format" => {
                    let value = parser.value_str("--format")?.to_ascii_lowercase();
                    let selected = parse_format(&value)?;
                    tar_suffix =
                        (selected == ArchiveFormat::Tar && value != "tar").then_some(value);
                    format = Some(selected);
                }
                "-l" | "--level" => {
                    level = parse_level(&parser.value_str("--level")?)?;
                }
                "--dialog" => dialog = true,
                other => {
                    return Err(ParseError::new(format!(
                        "compress 不支持选项：{other}（见 mzip --help）"
                    )));
                }
            },
            _ => inputs.push(PathBuf::from(token)),
        }
    }
    if inputs.is_empty() {
        return Err(ParseError::new("compress 需要至少一个输入文件或目录"));
    }
    if dialog && output.is_some() {
        return Err(ParseError::new("--dialog 与 --output 互斥"));
    }
    if let Some(suffix) = tar_suffix.filter(|_| !dialog) {
        let path = output.get_or_insert_with(|| inputs[0].with_extension(&suffix));
        if !path
            .to_string_lossy()
            .to_ascii_lowercase()
            .ends_with(&format!(".{suffix}"))
        {
            return Err(ParseError::new(format!("输出文件应以 .{suffix} 结尾")));
        }
    }
    Ok(Command::Compress(CompressArgs {
        inputs,
        output,
        format,
        level,
        dialog,
    }))
}

fn parse_test(parser: &mut Parser) -> Result<Command, ParseError> {
    let mut password_stdin = false;
    let mut archive: Option<PathBuf> = None;
    while let Some(token) = parser.next_os() {
        if let Some(text) = token.to_str() {
            if text == "--password-stdin" {
                password_stdin = true;
                continue;
            }
            if is_flag(text) {
                return Err(ParseError::new(format!(
                    "test 不支持选项：{text}（见 mzip --help）"
                )));
            }
        }
        if archive.is_some() {
            return Err(ParseError::new("test 只接受一个压缩包路径"));
        }
        archive = Some(PathBuf::from(token));
    }
    let archive = archive.ok_or_else(|| ParseError::new("test 需要一个压缩包路径"))?;
    Ok(Command::Test {
        archive,
        password_stdin,
    })
}

/// `platform` 子命令解析后的通用旗标。
struct PlatformFlags {
    machine_wide: bool,
    dry_run: bool,
    become_default: bool,
    extensions: Vec<String>,
}

fn parse_platform(parser: &mut Parser) -> Result<Command, ParseError> {
    if parser.is_empty() {
        return Err(ParseError::new(
            "platform 需要子命令：status/register-menu/unregister-menu/register-associate/unregister-associate/register-uninstall/unregister-uninstall/unregister-all",
        ));
    }
    let sub = parser
        .next_word()
        .ok_or_else(|| ParseError::new("platform 子命令必须是有效文本"))?
        .to_string();
    let command = match sub.as_str() {
        "status" => {
            parse_platform_args(parser, &sub, false, false)?;
            PlatformCommand::Status
        }
        "register-menu" => {
            let flags = parse_platform_args(parser, &sub, false, false)?;
            PlatformCommand::RegisterMenu {
                machine_wide: flags.machine_wide,
                dry_run: flags.dry_run,
            }
        }
        "unregister-menu" => {
            let flags = parse_platform_args(parser, &sub, false, false)?;
            PlatformCommand::UnregisterMenu {
                machine_wide: flags.machine_wide,
                dry_run: flags.dry_run,
            }
        }
        "register-associate" => {
            let flags = parse_platform_args(parser, &sub, true, true)?;
            if flags.extensions.is_empty() {
                return Err(ParseError::new("register-associate 需要至少一个扩展名"));
            }
            PlatformCommand::RegisterAssociations {
                extensions: flags.extensions,
                become_default: flags.become_default,
                machine_wide: flags.machine_wide,
                dry_run: flags.dry_run,
            }
        }
        "unregister-associate" => {
            let flags = parse_platform_args(parser, &sub, true, false)?;
            if flags.extensions.is_empty() {
                return Err(ParseError::new("unregister-associate 需要至少一个扩展名"));
            }
            PlatformCommand::UnregisterAssociations {
                extensions: flags.extensions,
                machine_wide: flags.machine_wide,
                dry_run: flags.dry_run,
            }
        }
        "register-uninstall" => {
            let flags = parse_platform_args(parser, &sub, false, false)?;
            PlatformCommand::RegisterUninstall {
                machine_wide: flags.machine_wide,
                dry_run: flags.dry_run,
            }
        }
        "unregister-uninstall" => {
            let flags = parse_platform_args(parser, &sub, false, false)?;
            PlatformCommand::UnregisterUninstall {
                machine_wide: flags.machine_wide,
                dry_run: flags.dry_run,
            }
        }
        "unregister-all" => {
            let flags = parse_platform_args(parser, &sub, false, false)?;
            PlatformCommand::UnregisterAll {
                machine_wide: flags.machine_wide,
                dry_run: flags.dry_run,
            }
        }
        other => {
            return Err(ParseError::new(format!("未知 platform 子命令：{other}")));
        }
    };
    Ok(Command::Platform(command))
}

/// 解析 platform 子命令的通用旗标与位置参数（扩展名）。
fn parse_platform_args(
    parser: &mut Parser,
    sub: &str,
    allow_extensions: bool,
    allow_default: bool,
) -> Result<PlatformFlags, ParseError> {
    let mut flags = PlatformFlags {
        machine_wide: false,
        dry_run: false,
        become_default: false,
        extensions: Vec::new(),
    };
    while let Some(token) = parser.next_os() {
        let text = token
            .to_str()
            .ok_or_else(|| ParseError::new("platform 参数必须是有效文本"))?;
        if is_flag(text) {
            match text {
                "--machine" => flags.machine_wide = true,
                "--dry-run" => flags.dry_run = true,
                "--default" if allow_default => flags.become_default = true,
                other => {
                    return Err(ParseError::new(format!(
                        "{sub} 不支持选项：{other}（见 mzip --help）"
                    )));
                }
            }
        } else if allow_extensions {
            flags.extensions.push(text.to_string());
        } else {
            return Err(ParseError::new(format!("{sub} 不接受参数：{text}")));
        }
    }
    Ok(flags)
}

fn parse_overwrite(value: &str) -> Result<OverwritePolicy, ParseError> {
    match value {
        "ask" => Ok(OverwritePolicy::Ask),
        "overwrite" => Ok(OverwritePolicy::Overwrite),
        "skip" => Ok(OverwritePolicy::Skip),
        "rename" => Ok(OverwritePolicy::AutoRename),
        _ => Err(ParseError::new(format!(
            "无效的覆盖策略：{value}（可选 ask/overwrite/skip/rename）"
        ))),
    }
}

fn parse_format(value: &str) -> Result<ArchiveFormat, ParseError> {
    if matches!(
        value,
        "tar.gz" | "tar.bz2" | "tar.xz" | "tar.zst" | "tar.zstd" | "tar.lz4"
    ) {
        return Ok(ArchiveFormat::Tar);
    }
    ArchiveFormat::from_extension(value)
        .filter(|format| format.capabilities().can_create)
        .ok_or_else(|| {
            ParseError::new(format!(
                "无效的格式：{value}（可选 zip/7z/tar/gz/bz2/xz/zst/zstd/lz4 或 TAR 组合）"
            ))
        })
}

fn parse_level(value: &str) -> Result<CompressionLevel, ParseError> {
    match value {
        "store" => Ok(CompressionLevel::Store),
        "fast" => Ok(CompressionLevel::Fast),
        "normal" => Ok(CompressionLevel::Normal),
        "max" => Ok(CompressionLevel::Maximum),
        _ => Err(ParseError::new(format!(
            "无效的压缩等级：{value}（可选 store/fast/normal/max）"
        ))),
    }
}

struct Parser<'a> {
    args: &'a [OsString],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(args: &'a [OsString]) -> Self {
        Self { args, pos: 0 }
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.args.len()
    }

    /// 尚未消费的参数（裸路径回退 open 时重建 argv 用）。
    fn remaining(&self) -> &'a [OsString] {
        &self.args[self.pos.min(self.args.len())..]
    }

    /// 标记剩余参数已消费。
    fn skip_all(&mut self) {
        self.pos = self.args.len();
    }

    fn peek_str(&self) -> Option<&str> {
        self.args.get(self.pos).and_then(|token| token.to_str())
    }

    fn next_os(&mut self) -> Option<&'a OsStr> {
        let token = self.args.get(self.pos)?;
        self.pos += 1;
        Some(token.as_os_str())
    }

    fn next_word(&mut self) -> Option<&'a str> {
        let token = self.args.get(self.pos)?;
        self.pos += 1;
        token.to_str()
    }

    fn value_os(&mut self, flag: &str) -> Result<OsString, ParseError> {
        self.next_os()
            .map(OsStr::to_owned)
            .ok_or_else(|| ParseError::new(format!("选项 {flag} 缺少值")))
    }

    fn value_str(&mut self, flag: &str) -> Result<String, ParseError> {
        let raw = self.value_os(flag)?;
        raw.into_string()
            .map_err(|_| ParseError::new(format!("选项 {flag} 的值必须是有效文本")))
    }
}

/// 完整用法说明。
#[must_use]
pub(crate) fn usage() -> String {
    [
        format!("mzip {} — 本地压缩软件统一入口", env!("CARGO_PKG_VERSION")),
        String::new(),
        "用法：".to_string(),
        "  mzip open <压缩包>...                        打开压缩包（移交主界面）".to_string(),
        "  mzip extract [选项] <压缩包>                  解压压缩包".to_string(),
        "  mzip compress [选项] <输入>...                创建压缩包".to_string(),
        "  mzip test [--password-stdin] <压缩包>                            测试压缩包完整性"
            .to_string(),
        "  mzip platform <子命令> [选项]                 系统集成（安装器与高级用途）".to_string(),
        String::new(),
        "只读格式：ISO/UDF 光盘镜像、RAR（含密码保护），可打开、解压、测试".to_string(),
        "extract 和 test 可用 --password-stdin 从标准输入读取一行密码".to_string(),
        "extract 选项：".to_string(),
        "  -d, --dest <目录>      解压到指定目录（默认：压缩包同名目录）".to_string(),
        "      --here             解压到压缩包所在目录".to_string(),
        "      --pick-dest        在界面中选择目录（需主界面）".to_string(),
        "      --overwrite <策略> ask|overwrite|skip|rename（默认 ask）".to_string(),
        String::new(),
        "compress 选项：".to_string(),
        "  -o, --output <文件>    输出压缩包路径（默认按首个输入派生）".to_string(),
        "  -f, --format <格式>    zip|7z|tar|gz|bz2|xz|zst|zstd|lz4".to_string(),
        "                         或 tar.gz|tar.bz2|tar.xz|tar.zst|tar.lz4".to_string(),
        "                         省略时按输出扩展名选择，默认 zip".to_string(),
        "  -l, --level <等级>     store|fast|normal|max（默认 normal）".to_string(),
        "      --dialog           弹出压缩选项窗口（需主界面）".to_string(),
        String::new(),
        "platform 子命令：".to_string(),
        "  status                                      查看集成状态".to_string(),
        "  register-menu [--machine] [--dry-run]       注册右键菜单".to_string(),
        "  unregister-menu [--machine] [--dry-run]     注销右键菜单".to_string(),
        "  register-associate [--default] [--machine] [--dry-run] <扩展名>...".to_string(),
        "  unregister-associate [--machine] [--dry-run] <扩展名>...".to_string(),
        "  register-uninstall [--machine] [--dry-run]  注册卸载项".to_string(),
        "  unregister-uninstall [--machine] [--dry-run] 注销卸载项".to_string(),
        "  unregister-all [--machine] [--dry-run]      注销全部集成项".to_string(),
        String::new(),
        "通用选项：".to_string(),
        "  -h, --help     显示本帮助".to_string(),
        "  -V, --version  显示版本".to_string(),
    ]
    .join("\n")
        + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(args: &[&str]) -> Cli {
        let tokens: Vec<OsString> = args.iter().map(OsString::from).collect();
        parse(&tokens).expect("解析成功")
    }

    fn parse_err(args: &[&str]) -> ParseError {
        let tokens: Vec<OsString> = args.iter().map(OsString::from).collect();
        parse(&tokens).expect_err("应当解析失败")
    }

    #[test]
    fn bare_path_falls_back_to_open() {
        let cli = parse(&[OsString::from("C:\\归档 件\\数据.zip")]).expect("绝对路径按 open 解析");
        assert!(matches!(cli.command, Command::Open { ref archives } if archives.len() == 1));
        let cli = parse(&[OsString::from("样例.zip")]).expect("相对文件名按 open 解析");
        assert!(matches!(cli.command, Command::Open { .. }));
        // 选项与未知单词仍按未知命令报错
        assert!(parse(&[OsString::from("--wat")]).is_err());
        assert!(parse(&[OsString::from("wat")]).is_err());
    }

    #[test]
    fn top_level_flags() {
        assert_eq!(parse_ok(&["--help"]).command, Command::Help);
        assert_eq!(parse_ok(&["-V"]).command, Command::Version);
        assert_eq!(parse_ok(&["help"]).command, Command::Help);
        assert_eq!(parse_ok(&["version"]).command, Command::Version);
        assert!(parse_err(&[]).message().contains("缺少子命令"));
        assert!(parse_err(&["--wat"]).message().contains("未知子命令"));
    }

    #[test]
    fn open_parses_multiple_archives() {
        let cli = parse_ok(&["open", "a.zip", "目录/样本.7z"]);
        let Command::Open { archives } = cli.command else {
            panic!("应当是 Open");
        };
        assert_eq!(archives.len(), 2);
        assert!(parse_err(&["open"]).message().contains("至少一个"));
        assert!(
            parse_err(&["open", "a.zip", "-x"])
                .message()
                .contains("不支持选项")
        );
    }

    #[test]
    fn extract_destinations_and_overwrite() {
        let cli = parse_ok(&["extract", "a.zip"]);
        let Command::Extract {
            dest, overwrite, ..
        } = cli.command
        else {
            panic!("应当是 Extract");
        };
        assert_eq!(dest, ExtractDestination::SameNameFolder);
        assert_eq!(overwrite, OverwritePolicy::Ask);

        let cli = parse_ok(&["extract", "--here", "a.zip"]);
        let Command::Extract { dest, .. } = cli.command else {
            panic!("应当是 Extract");
        };
        assert_eq!(dest, ExtractDestination::Here);

        let cli = parse_ok(&["extract", "-d", r"D:\out", "--overwrite", "rename", "a.zip"]);
        let Command::Extract {
            dest, overwrite, ..
        } = cli.command
        else {
            panic!("应当是 Extract");
        };
        assert_eq!(dest, ExtractDestination::Dir(PathBuf::from(r"D:\out")));
        assert_eq!(overwrite, OverwritePolicy::AutoRename);

        let cli = parse_ok(&["extract", "--pick-dest", "a.zip"]);
        let Command::Extract { dest, .. } = cli.command else {
            panic!("应当是 Extract");
        };
        assert_eq!(dest, ExtractDestination::PickInUi);

        assert!(
            parse_err(&["extract", "--here", "-d", "out", "a.zip"])
                .message()
                .contains("只能选择一个")
        );
        assert!(parse_err(&["extract"]).message().contains("需要一个"));
        assert!(
            parse_err(&["extract", "a.zip", "b.zip"])
                .message()
                .contains("只接受一个")
        );
        assert!(
            parse_err(&["extract", "--overwrite", "nope", "a.zip"])
                .message()
                .contains("覆盖策略")
        );
    }

    #[test]
    fn compressed_tar_suffix_is_preserved() {
        for suffix in ["tar.zst", "tar.zstd", "tzst", "tar.lz4", "tgz", "txz"] {
            let Command::Compress(args) = parse_ok(&["compress", "-f", suffix, "docs"]).command
            else {
                panic!()
            };
            assert_eq!(args.format, Some(ArchiveFormat::Tar));
            assert_eq!(args.output, Some(PathBuf::from(format!("docs.{suffix}"))));
        }
        assert!(
            parse_err(&["compress", "-f", "tar.zst", "-o", "out.tar.lz4", "docs"])
                .message()
                .contains("tar.zst")
        );
    }

    #[test]
    fn compress_flags_and_conflicts() {
        let cli = parse_ok(&[
            "compress", "-o", "out.zip", "-f", "zip", "-l", "max", "a.txt", "dir",
        ]);
        let Command::Compress(args) = cli.command else {
            panic!("应当是 Compress");
        };
        assert_eq!(args.output, Some(PathBuf::from("out.zip")));
        assert_eq!(args.format, Some(ArchiveFormat::Zip));
        assert_eq!(args.level, CompressionLevel::Maximum);
        assert_eq!(args.inputs.len(), 2);
        assert!(!args.dialog);

        let cli = parse_ok(&["compress", "--dialog", "a.txt"]);
        let Command::Compress(args) = cli.command else {
            panic!("应当是 Compress");
        };
        assert!(args.dialog);

        assert!(parse_err(&["compress"]).message().contains("至少一个"));
        assert!(
            parse_err(&["compress", "--dialog", "-o", "x.zip", "a"])
                .message()
                .contains("互斥")
        );
        assert!(
            parse_err(&["compress", "-f", "rar", "a"])
                .message()
                .contains("格式")
        );
        assert!(
            parse_err(&["compress", "-l", "ultra", "a"])
                .message()
                .contains("压缩等级")
        );
    }

    #[test]
    fn test_single_archive() {
        assert!(matches!(
            parse_ok(&["test", "--password-stdin", "x.rar"]).command,
            Command::Test {
                password_stdin: true,
                ..
            }
        ));
        assert!(matches!(
            parse_ok(&["extract", "x.rar", "--password-stdin"]).command,
            Command::Extract {
                password_stdin: true,
                ..
            }
        ));
        parse_err(&["extract", "x.rar", "--password-stdin", "--pick-dest"]);
        let cli = parse_ok(&["test", "a.zip"]);
        assert_eq!(
            cli.command,
            Command::Test {
                password_stdin: false,
                archive: PathBuf::from("a.zip")
            }
        );
        assert!(
            parse_err(&["test", "a.zip", "b.zip"])
                .message()
                .contains("只接受一个")
        );
    }

    #[test]
    fn platform_subcommands() {
        assert_eq!(
            parse_ok(&["platform", "status"]).command,
            Command::Platform(PlatformCommand::Status)
        );

        let cli = parse_ok(&["platform", "register-menu", "--machine", "--dry-run"]);
        assert_eq!(
            cli.command,
            Command::Platform(PlatformCommand::RegisterMenu {
                machine_wide: true,
                dry_run: true
            })
        );

        let cli = parse_ok(&["platform", "register-associate", "--default", ".ZIP", "7z"]);
        assert_eq!(
            cli.command,
            Command::Platform(PlatformCommand::RegisterAssociations {
                extensions: vec![".ZIP".to_string(), "7z".to_string()],
                become_default: true,
                machine_wide: false,
                dry_run: false
            })
        );

        let cli = parse_ok(&["platform", "unregister-all", "--dry-run"]);
        assert_eq!(
            cli.command,
            Command::Platform(PlatformCommand::UnregisterAll {
                machine_wide: false,
                dry_run: true
            })
        );

        assert!(parse_err(&["platform"]).message().contains("子命令"));
        assert!(
            parse_err(&["platform", "bogus"])
                .message()
                .contains("未知 platform 子命令")
        );
        assert!(
            parse_err(&["platform", "register-associate"])
                .message()
                .contains("至少一个扩展名")
        );
        assert!(
            parse_err(&["platform", "status", "extra"])
                .message()
                .contains("不接受参数")
        );
        assert!(
            parse_err(&["platform", "unregister-menu", "--fast"])
                .message()
                .contains("不支持选项")
        );
    }
}
