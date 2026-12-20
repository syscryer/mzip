//! 运行日志（P4-2）：按天滚动的本地诊断文件。
//!
//! - 目录：与配置同体系，Windows `%APPDATA%\mzip\logs\`，其他平台
//!   `~/.config/mzip/logs/`；
//! - 文件：`mzip-YYYYMMDD.log`，追加写；启动时清理旧文件只保留最近
//!   [`RETENTION`] 天；
//! - 隐私边界：只记录操作类型、路径与错误信息；**绝不**记录密码或文件内容；
//! - 写日志是 best-effort：任何失败静默丢弃，绝不影响主流程。
//!
//! 崩溃记录：`install_panic_hook` 把 panic 信息与位置写入当天日志，
//! 便于用户导出（设置/菜单「打开日志文件夹」）。

use std::io::Write;
use std::path::{Path, PathBuf};

/// 保留最近多少天的日志文件。
const RETENTION: usize = 7;

/// 日志级别（仅用于行前缀展示，不做过滤）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    fn label(self) -> &'static str {
        match self {
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
}

/// 日志目录（与 [`crate::config::default_path`] 同体系）。
#[must_use]
pub fn logs_dir() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map_or_else(
            || PathBuf::from("mzip"),
            |base| PathBuf::from(base).join("mzip"),
        )
    } else {
        std::env::var_os("HOME").map_or_else(
            || PathBuf::from(".config").join("mzip"),
            |base| PathBuf::from(base).join(".config").join("mzip"),
        )
    };
    base.join("logs")
}

/// 初始化：建目录、清理过期日志、写启动行。
pub fn init(app_version: &str) {
    let dir = logs_dir();
    if std::fs::create_dir_all(&dir).is_ok() {
        cleanup_old_logs_in(&dir, RETENTION);
    }
    log(
        Level::Info,
        &format!("mzip {app_version} 启动（pid {}）", std::process::id()),
    );
}

/// 追加一行日志（best-effort，失败静默）。
pub fn log(level: Level, message: &str) {
    let now = chrono::Local::now();
    let file_name = format!("mzip-{}.log", now.format("%Y%m%d"));
    let line = format!(
        "{} [{}] {}\n",
        now.format("%Y-%m-%d %H:%M:%S"),
        level.label(),
        message.replace('\n', " "), // 单行化，防止日志注入换行
    );
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(logs_dir().join(file_name));
    if let Ok(file) = file.as_mut() {
        let _ = file.write_all(line.as_bytes());
    }
}

/// 清理目录里过期的 `mzip-YYYYMMDD.log`，按文件名日期序保留最新 `keep` 个。
/// 按文件名排序即可：日期格式保证字典序 = 时间序。
pub fn cleanup_old_logs_in(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut logs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|e| e == "log")
                && p.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.starts_with("mzip-"))
        })
        .collect();
    if logs.len() <= keep {
        return;
    }
    logs.sort();
    let excess = logs.len() - keep;
    for old in &logs[..excess] {
        let _ = std::fs::remove_file(old);
    }
}

/// 安装 panic 钩子：崩溃信息写入日志（保留默认 stderr 输出行为）。
pub fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map_or_else(|| "未知位置".to_owned(), |l| format!("{l}"));
        let payload = info.payload();
        let message = payload.downcast_ref::<&str>().map_or_else(
            || {
                payload
                    .downcast_ref::<String>()
                    .map_or_else(|| "未知 panic".to_owned(), Clone::clone)
            },
            |s| (*s).to_owned(),
        );
        log(Level::Error, &format!("panic：{message}（{location}）"));
        default_hook(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_keeps_newest_by_name() {
        let dir = tempfile::tempdir().expect("临时目录");
        for day in ["20260101", "20260102", "20260103", "20260104"] {
            let path = dir.path().join(format!("mzip-{day}.log"));
            std::fs::write(&path, b"x").expect("写入测试日志");
        }
        // 无关文件不清理
        std::fs::write(dir.path().join("other.log"), b"x").expect("写入无关文件");
        std::fs::write(dir.path().join("mzip-notes.txt"), b"x").expect("写入无关文本");

        cleanup_old_logs_in(dir.path(), 2);

        let mut remaining: Vec<String> = std::fs::read_dir(dir.path())
            .expect("读取目录")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        remaining.sort();
        assert_eq!(
            remaining,
            vec![
                "mzip-20260103.log".to_owned(),
                "mzip-20260104.log".to_owned(),
                "mzip-notes.txt".to_owned(),
                "other.log".to_owned(),
            ]
        );
    }
}
