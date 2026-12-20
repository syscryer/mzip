//! mzip 统一入口：右键菜单、文件关联与命令行操作共用这里的参数协议。
//!
//! 解析并执行压缩任务；打开命令在部署 UI 时移交给同目录的 mzip-ui。
//! 任何路径都不启动外部压缩程序（压缩引擎直接编译进 mzip 自身）。
//!
//! 退出码：`0` 成功；`1` 参数错误；`2` 执行失败。

mod args;
mod run;

use std::ffi::OsString;
use std::process::ExitCode;

fn main() -> ExitCode {
    mzip_platform::logging::install_panic_hook();
    mzip_platform::logging::init(env!("CARGO_PKG_VERSION"));
    let argv: Vec<OsString> = std::env::args_os().skip(1).collect();
    match args::parse(&argv) {
        Ok(cli) => match run::run(cli) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                mzip_platform::logging::log(
                    mzip_platform::logging::Level::Error,
                    &format!("命令执行失败：{err}"),
                );
                eprintln!("mzip: {err}");
                ExitCode::from(2)
            }
        },
        Err(err) => {
            mzip_platform::logging::log(
                mzip_platform::logging::Level::Error,
                &format!("命令参数错误：{err}"),
            );
            eprintln!("mzip: {err}");
            eprintln!("运行 mzip --help 查看用法。");
            ExitCode::from(1)
        }
    }
}
