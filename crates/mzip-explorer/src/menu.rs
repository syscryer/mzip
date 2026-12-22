//! 级联子菜单的纯逻辑：选中集 → 各动作的适用性、标题与 `mzip-ui.exe` 参数。
//!
//! 全部动作转交 GUI 的 `mzip-ui.exe`（界面显示进度，任何情况下不出现
//! cmd 窗口）；参数口径与 `mzip-platform/src/windows/plan.rs` 的
//! `command_line` 保持一致，动态命名参照 360压缩 / 7-Zip 习惯
//! （如 添加到 "sample.zip"）。本模块不接触 COM，可在任意平台单测。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub use mzip_platform::ShellAction as Action;

/// 一条子菜单项：动作 + 展示标题 + 传给 `mzip-ui.exe` 的参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuItem {
    /// 对应动作。
    pub action: Action,
    /// 菜单标题（含加速键，动态命名）。
    pub title: String,
    /// `mzip-ui.exe` 参数（不含程序名）。
    pub args: Vec<OsString>,
}

/// 选中集是否是单个受支持的压缩包。
fn single_archive(items: &[PathBuf]) -> Option<&Path> {
    match items {
        [path] if is_archive(path) => Some(path.as_path()),
        _ => None,
    }
}

fn is_archive(path: &Path) -> bool {
    mzip_core::ArchiveFormat::detect(path).is_some()
}

/// 给完整路径追加扩展名（`C:\a\b` → `C:\a\b.zip`，与 plan.rs 的 `%1.zip` 口径一致）。
fn append_ext(path: &Path, ext: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".");
    name.push(ext);
    PathBuf::from(name)
}

/// 多选压缩的输出名：第一项所在目录 + 第一项主名（不含扩展名）。
fn multi_output(items: &[PathBuf], ext: &str) -> Option<PathBuf> {
    let first = items.first()?;
    let stem = first.file_stem()?;
    Some(
        first
            .parent()
            .unwrap_or(Path::new("."))
            .join(append_ext(Path::new(stem), ext)),
    )
}

fn os(value: &str) -> OsString {
    OsString::from(value)
}

/// 按选中集过滤动作，批量解压要求全部选中项均为受支持的归档。
#[must_use]
pub fn applicable_actions(items: &[PathBuf]) -> Vec<Action> {
    Action::ALL
        .into_iter()
        .filter(|&a| applies(a, items))
        .collect()
}

pub(crate) fn applies(action: Action, items: &[PathBuf]) -> bool {
    if items.is_empty() {
        return false;
    }
    match action {
        Action::OpenArchive => single_archive(items).is_some(),
        Action::Checksum => matches!(items,[path] if !path.is_dir()),
        Action::ExtractHere
        | Action::ExtractToFolder
        | Action::ExtractToPath
        | Action::ExtractSmart => items.iter().all(|p| is_archive(p)),
        _ => single_archive(items).is_none(),
    }
}

/// 动作对选中集是否可用；返回 `mzip-ui.exe` 参数（不可用时为 `None`）。
#[must_use]
pub fn args_for(action: Action, items: &[PathBuf]) -> Option<Vec<OsString>> {
    if !applies(action, items) {
        return None;
    }
    let flag = match action {
        Action::OpenArchive => Some("--open"),
        Action::ExtractHere => Some("--extract-here"),
        Action::ExtractToFolder => Some("--extract-direct"),
        Action::ExtractToPath => Some("--extract-pick-dest"),
        Action::ExtractSmart => Some("--extract-smart"),
        Action::Checksum => Some("--checksum"),
        _ => None,
    };
    if let Some(flag) = flag {
        let mut args = vec![os(flag)];
        args.extend(items.iter().map(|p| p.as_os_str().to_owned()));
        return Some(args);
    }
    match action {
        Action::CompressWithDialog => Some({
            let mut argv = vec![os("--compress-dialog")];
            argv.extend(items.iter().map(|path| path.as_os_str().to_owned()));
            argv
        }),
        Action::CompressToZip => {
            let output = single_output(items, "zip")?;
            Some(direct_compress(output, items))
        }
        Action::CompressToSevenZ => {
            let output = single_output(items, "7z")?;
            Some(direct_compress(output, items))
        }
        _ => None,
    }
}

/// 单选时的输出路径（`%1.zip` 口径）。
fn single_output(items: &[PathBuf], ext: &str) -> Option<PathBuf> {
    match items {
        [path] => Some(append_ext(path, ext)),
        _ => multi_output(items, ext),
    }
}

/// 直接压缩（`--compress-direct <输出> <输入…>`）：跳过选项对话框，
/// 任务在界面内执行并显示进度。
fn direct_compress(output: PathBuf, items: &[PathBuf]) -> Vec<OsString> {
    let mut argv = vec![os("--compress-direct")];
    argv.push(output.into_os_string());
    argv.extend(items.iter().map(|path| path.as_os_str().to_owned()));
    argv
}

/// 动作的菜单标题；动态命名部分依选中集推导。
#[must_use]
pub fn title_for(action: Action, items: &[PathBuf]) -> String {
    let quote = |name: &str| format!("\"{name}\"");
    if matches!(action, Action::Checksum | Action::ExtractSmart)
        || items.len() > 1
            && matches!(
                action,
                Action::ExtractHere | Action::ExtractToFolder | Action::ExtractToPath
            )
    {
        return action.display_name().to_owned();
    }
    if let Some(archive) = single_archive(items) {
        let stem = mzip_core::path::output_dir(archive)
            .file_name()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        return match action {
            Action::OpenArchive => "打开(&O)".to_owned(),
            Action::ExtractHere => "解压到当前文件夹(&E)".to_owned(),
            Action::ExtractToFolder => format!("解压到 {}(&D)", quote(&format!("{stem}\\"))),
            Action::ExtractToPath => "解压到指定目录…(&P)".to_owned(),
            _ => String::new(),
        };
    }
    let zip_name = single_output(items, "zip")
        .and_then(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()));
    let sevenz_name = single_output(items, "7z")
        .and_then(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()));
    match action {
        Action::CompressWithDialog => "添加到压缩包…(&A)".to_owned(),
        Action::CompressToZip => match zip_name {
            Some(name) => format!("添加到 {}(&Z)", quote(&name)),
            None => "压缩为 ZIP(&Z)".to_owned(),
        },
        Action::CompressToSevenZ => match sevenz_name {
            Some(name) => format!("添加到 {}(&S)", quote(&name)),
            None => "压缩为 7z(&S)".to_owned(),
        },
        _ => String::new(),
    }
}

/// 动作的悬停提示（静态文案）。
#[must_use]
pub fn tooltip_for(action: Action) -> &'static str {
    match action {
        Action::ExtractSmart => "保留单个顶层目录，多项内容放入同名文件夹",
        Action::Checksum => "计算并比对文件的 SHA-256、BLAKE3、MD5 和 CRC32",
        Action::OpenArchive => "用 mzip 打开压缩包",
        Action::ExtractHere => "解压到压缩包所在目录",
        Action::ExtractToFolder => "解压到压缩包同名目录",
        Action::ExtractToPath => "解压并在 mzip 中选择目标目录",
        Action::CompressToZip => "用 mzip 压缩为 ZIP 压缩包",
        Action::CompressToSevenZ => "用 mzip 压缩为 7z 压缩包",
        Action::CompressWithDialog => "打开 mzip 压缩选项对话框",
    }
}

/// 当前选中集的完整子菜单（按 [`Action::ALL`] 顺序过滤适用项）。
#[must_use]
pub fn commands_for(items: &[PathBuf]) -> Vec<MenuItem> {
    Action::ALL
        .iter()
        .copied()
        .filter_map(|action| {
            let args = args_for(action, items)?;
            Some(MenuItem {
                action,
                title: title_for(action, items),
                args,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(paths: &[&str]) -> Vec<PathBuf> {
        // Run the same Windows Explorer fixtures through the host's Path API.
        paths
            .iter()
            .map(|s| PathBuf::from(s.replace('\\', std::path::MAIN_SEPARATOR_STR)))
            .collect()
    }

    fn args_strings(menu_item: &MenuItem) -> Vec<String> {
        menu_item
            .args
            .iter()
            .map(|arg| {
                arg.to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "\\")
            })
            .collect()
    }

    #[test]
    fn single_zip_offers_archive_group() {
        let menu = commands_for(&items(&[r"C:\资料\归档 件.zip"]));
        assert_eq!(
            menu.iter().map(|item| item.action).collect::<Vec<_>>(),
            [
                Action::OpenArchive,
                Action::ExtractHere,
                Action::ExtractToFolder,
                Action::ExtractToPath,
                Action::ExtractSmart,
                Action::Checksum,
            ]
        );
        assert_eq!(menu[0].title, "打开(&O)");
        assert_eq!(args_strings(&menu[0]), ["--open", r"C:\资料\归档 件.zip"]);
        assert_eq!(menu[1].title, "解压到当前文件夹(&E)");
        assert_eq!(
            args_strings(&menu[1]),
            ["--extract-here", r"C:\资料\归档 件.zip"]
        );
        assert_eq!(menu[2].title, "解压到 \"归档 件\\\"(&D)");
        assert_eq!(
            args_strings(&menu[2]),
            ["--extract-direct", r"C:\资料\归档 件.zip"]
        );
        assert_eq!(menu[3].title, "解压到指定目录…(&P)");
        assert_eq!(
            args_strings(&menu[3]),
            ["--extract-pick-dest", r"C:\资料\归档 件.zip"]
        );
    }

    #[test]
    fn every_supported_extension_is_archive() {
        for ext in mzip_platform::integration::default_archive_extensions() {
            let path = PathBuf::from(format!("a.{ext}"));
            assert!(is_archive(&path), "{ext} 应识别为压缩包");
            assert_eq!(applicable_actions(&[path]).len(), 6, "{ext} 应有六个动作");
        }
    }

    #[test]
    fn extension_matching_ignores_case() {
        assert!(is_archive(Path::new("数据.ZIP")));
        assert!(is_archive(Path::new("数据.Tar")));
        assert!(!is_archive(Path::new("数据.docx")));
        assert!(!is_archive(Path::new("无扩展名")));
    }

    #[test]
    fn single_plain_file_offers_compress_group_with_dynamic_names() {
        let menu = commands_for(&items(&[r"C:\资料\中文 报告(终).txt"]));
        assert_eq!(
            menu.iter().map(|item| item.action).collect::<Vec<_>>(),
            [
                Action::CompressWithDialog,
                Action::CompressToZip,
                Action::CompressToSevenZ,
                Action::Checksum,
            ]
        );
        assert_eq!(menu[0].title, "添加到压缩包…(&A)");
        assert_eq!(
            args_strings(&menu[0]),
            ["--compress-dialog", r"C:\资料\中文 报告(终).txt"]
        );
        assert_eq!(menu[1].title, "添加到 \"中文 报告(终).txt.zip\"(&Z)");
        assert_eq!(
            args_strings(&menu[1]),
            [
                "--compress-direct",
                r"C:\资料\中文 报告(终).txt.zip",
                r"C:\资料\中文 报告(终).txt",
            ]
        );
        assert_eq!(menu[2].title, "添加到 \"中文 报告(终).txt.7z\"(&S)");
        assert_eq!(args_strings(&menu[2])[1], r"C:\资料\中文 报告(终).txt.7z");
    }

    #[test]
    fn single_directory_uses_folder_name() {
        let menu = commands_for(&items(&[r"D:\示例\sample"]));
        assert_eq!(menu[1].title, "添加到 \"sample.zip\"(&Z)");
        assert_eq!(
            args_strings(&menu[1]),
            [
                "--compress-direct",
                r"D:\示例\sample.zip",
                r"D:\示例\sample",
            ]
        );
    }

    #[test]
    fn multi_selection_falls_back_to_fixed_titles() {
        let menu = commands_for(&items(&[r"D:\a\第一 项.txt", r"D:\a\第二 项.txt"]));
        assert_eq!(menu[1].title, "添加到 \"第一 项.zip\"(&Z)");
        assert_eq!(
            args_strings(&menu[1]),
            [
                "--compress-direct",
                r"D:\a\第一 项.zip",
                r"D:\a\第一 项.txt",
                r"D:\a\第二 项.txt",
            ]
        );
        assert_eq!(menu[0].title, "添加到压缩包…(&A)");
        assert_eq!(args_strings(&menu[0]).len(), 3);
    }

    #[test]
    fn archive_in_multi_selection_behaves_as_compress() {
        let menu = commands_for(&items(&[r"D:\a\归档.zip", r"D:\a\说明.txt"]));
        assert_eq!(
            menu.iter().map(|item| item.action).collect::<Vec<_>>(),
            [
                Action::CompressWithDialog,
                Action::CompressToZip,
                Action::CompressToSevenZ,
            ]
        );
    }

    #[test]
    fn double_extension_archives_are_recognized() {
        assert!(is_archive(Path::new("bundle.tar.gz")));
        assert!(is_archive(Path::new("bundle.tgz")));
        let menu = commands_for(&items(&["bundle.tar.gz"]));
        assert_eq!(menu[2].title, "解压到 \"bundle\\\"(&D)");
    }

    #[test]
    fn multi_archive_preserves_every_path() {
        let files = items(&["包 1.zip.001", "包 2.7z", "包 3.tar.gz"]);
        assert!(args_for(Action::OpenArchive, &files).is_none());
        assert!(args_for(Action::Checksum, &files).is_none());
        for action in [
            Action::ExtractSmart,
            Action::ExtractToFolder,
            Action::ExtractHere,
            Action::ExtractToPath,
        ] {
            let args = args_for(action, &files).unwrap();
            assert_eq!(
                args[1..],
                files.iter().map(|p| p.as_os_str()).collect::<Vec<_>>()
            );
            assert_ne!(title_for(action, &files), "");
        }
        assert!(args_for(Action::ExtractSmart, &items(&["abc.txt", "xyz.zip"])).is_none());
    }
    #[test]
    fn empty_selection_offers_nothing() {
        assert_eq!(commands_for(&[]).len(), 0);
        assert!(args_for(Action::CompressWithDialog, &[]).is_none());
        // 空选中时动态命名退化为固定标题（该状态下命令本身不可见）。
        assert_eq!(title_for(Action::CompressToZip, &[]), "压缩为 ZIP(&Z)");
    }
}
