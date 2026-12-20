use super::Destination;
use std::{ffi::OsString, path::PathBuf};
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupAction {
    Browse,
    Settings,
    Open(PathBuf),
    CompressDialog(Vec<PathBuf>),
    /// 右键「添加到 "x.zip"」：跳过选项对话框直接开压缩任务（界面显示进度）。
    CompressDirect {
        output: PathBuf,
        inputs: Vec<PathBuf>,
    },
    Extract {
        paths: Vec<PathBuf>,
        mode: Destination,
    },
    Checksum(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupOptions {
    pub dark: bool,
    pub action: StartupAction,
}

pub fn parse_startup_args(args: &[OsString]) -> Result<StartupOptions, String> {
    let dark = args.iter().any(|arg| arg == "--dark");
    let values: Vec<&OsString> = args.iter().filter(|arg| *arg != "--dark").collect();
    let action = match values.as_slice() {
        [] => StartupAction::Browse,
        [arg] if arg.as_os_str() == "--settings" => StartupAction::Settings,
        [command, paths @ ..] if command.as_os_str() == "--open" => {
            let [path] = paths else {
                return Err("--open 需要且只接受一个压缩包路径".to_owned());
            };
            StartupAction::Open(PathBuf::from(*path))
        }
        [command, paths @ ..] if command.as_os_str() == "--compress-dialog" => {
            if paths.is_empty() {
                return Err("--compress-dialog 需要至少一个输入路径".to_owned());
            }
            StartupAction::CompressDialog(paths.iter().map(|path| PathBuf::from(*path)).collect())
        }
        [command, paths @ ..] if command.as_os_str() == "--compress-direct" => {
            let [output, inputs @ ..] = paths else {
                return Err("--compress-direct 需要一个输出路径和至少一个输入路径".to_owned());
            };
            StartupAction::CompressDirect {
                output: PathBuf::from(*output),
                inputs: inputs.iter().map(|path| PathBuf::from(*path)).collect(),
            }
        }
        [command, path] if command.as_os_str() == "--checksum" => {
            StartupAction::Checksum(PathBuf::from(*path))
        }
        [command, paths @ ..]
            if !paths.is_empty() && command.to_string_lossy().starts_with("--extract-") =>
        {
            let mode = match command.to_str() {
                Some("--extract-smart") => Destination::Smart,
                Some("--extract-here") => Destination::Here,
                Some("--extract-direct") => Destination::Named,
                Some("--extract-pick-dest") => Destination::Exact,
                _ => return Err("不支持的解压命令".into()),
            };
            StartupAction::Extract {
                paths: paths.iter().map(|p| PathBuf::from(*p)).collect(),
                mode,
            }
        }
        [path] if !path.to_string_lossy().starts_with('-') => {
            StartupAction::Open(PathBuf::from(*path))
        }
        [command, ..] => {
            return Err(format!(
                "不支持的界面启动参数：{}",
                command.to_string_lossy()
            ));
        }
    };
    Ok(StartupOptions { dark, action })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(args: &[&str]) -> Result<StartupOptions, String> {
        parse_startup_args(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }
    #[test]
    fn actions_and_dark_override() {
        let opt = parse(&["--dark", "--open", "光盘.iso"]).unwrap();
        assert!(opt.dark);
        assert_eq!(opt.action, StartupAction::Open("光盘.iso".into()));
        assert_eq!(
            parse(&["--settings"]).unwrap().action,
            StartupAction::Settings
        );
        assert_eq!(
            parse(&["--compress-direct", "输出.zip", "a", "b"])
                .unwrap()
                .action,
            StartupAction::CompressDirect {
                output: "输出.zip".into(),
                inputs: vec!["a".into(), "b".into()]
            }
        );
        for (flag, mode) in [
            ("--extract-direct", Destination::Named),
            ("--extract-here", Destination::Here),
            ("--extract-smart", Destination::Smart),
            ("--extract-pick-dest", Destination::Exact),
        ] {
            assert_eq!(
                parse(&[flag, "档案.7z", "打包.zip"]).unwrap().action,
                StartupAction::Extract {
                    paths: vec!["档案.7z".into(), "打包.zip".into()],
                    mode
                }
            );
        }
    }
    #[test]
    fn reject_incomplete_shell_commands() {
        for flag in [
            "--open",
            "--compress-direct",
            "--compress-dialog",
            "--extract-pick-dest",
            "--extract-smart",
            "--checksum",
            "--extract-direct",
            "--extract-here",
        ] {
            assert!(parse(&[flag]).is_err());
        }
        assert!(parse(&["--open", "one.zip", "two.7z"]).is_err());
    }
}
