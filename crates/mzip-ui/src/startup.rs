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

#[cfg(unix)]
pub fn local_file_url(text: &str) -> Option<PathBuf> {
    let url = url::Url::parse(text).ok()?;
    if url.scheme() != "file" || url.host_str().is_some() {
        return None;
    }
    let path = url.to_file_path().ok()?;
    (path.is_absolute() && !path.as_os_str().as_encoded_bytes().contains(&0)).then_some(path)
}

#[cfg(unix)]
fn shell_action(key: &std::ffi::OsStr, args: &[OsString]) -> Result<StartupAction, String> {
    use mzip_platform::ShellAction as A;
    let action = A::ALL
        .into_iter()
        .find(|a| key == a.key())
        .ok_or("不支持的文件管理器操作")?;
    // Treat every remaining argument as a file, even if its name starts with a dash.
    let paths = args
        .iter()
        .map(|p| std::path::absolute(p).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let first = paths.first().ok_or("请先选择文件")?;
    match action {
        A::CompressWithDialog => Ok(StartupAction::CompressDialog(paths)),
        A::CompressToZip | A::CompressToSevenZ => {
            let mut name = first.file_name().ok_or("请选择文件或目录")?.to_owned();
            name.push(if action == A::CompressToZip {
                ".zip"
            } else {
                ".7z"
            });
            let output = mzip_core::path::unique_sibling(&first.with_file_name(name));
            Ok(StartupAction::CompressDirect {
                output,
                inputs: paths,
            })
        }
        A::OpenArchive | A::Checksum => {
            if paths.len() != 1 {
                return Err("此操作请只选择一个文件".into());
            }
            Ok(if action == A::OpenArchive {
                StartupAction::Open(first.clone())
            } else {
                StartupAction::Checksum(first.clone())
            })
        }
        A::ExtractHere => Ok(StartupAction::Extract {
            paths,
            mode: Destination::Here,
        }),
        A::ExtractSmart => Ok(StartupAction::Extract {
            paths,
            mode: Destination::Smart,
        }),
        A::ExtractToFolder => Ok(StartupAction::Extract {
            paths,
            mode: Destination::Named,
        }),
        A::ExtractToPath => Ok(StartupAction::Extract {
            paths,
            mode: Destination::Exact,
        }),
    }
}

pub fn parse_startup_args(args: &[OsString]) -> Result<StartupOptions, String> {
    #[cfg(unix)]
    if let [flag, key, paths @ ..] = args
        && flag == "--shell"
    {
        return Ok(StartupOptions {
            dark: false,
            action: shell_action(key, paths)?,
        });
    }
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
    #[cfg(unix)]
    #[test]
    fn only_local_file_urls_reach_the_browser() {
        assert_eq!(
            local_file_url("file:///a%20b/test%23.zip"),
            Some("/a b/test#.zip".into())
        );
        for url in [
            "file://server/a.zip",
            "https://example.org/a.zip",
            "file:///a%00.zip",
        ] {
            assert!(local_file_url(url).is_none());
        }
    }
    #[cfg(unix)]
    #[test]
    fn every_shell_action_accepts_literal_paths() {
        for action in mzip_platform::ShellAction::ALL {
            assert!(parse(&["--shell", action.key(), "example archive.zip"]).is_ok());
        }
        let opt = parse(&["--shell", "mzip.compress.dialog", "--dark", "a b"]).unwrap();
        assert!(!opt.dark);
        assert!(
            matches!(opt.action,StartupAction::CompressDialog(paths) if paths.len()==2 && paths[0].ends_with("--dark"))
        );
        assert!(parse(&["--shell", "mzip.open"]).is_err());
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
