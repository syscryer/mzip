//! 应用配置的持久化（P2-8 设置窗口）。
//!
//! 极简 `key = value` 纯文本格式（`#` 起始行为注释），手写解析、不引入
//! toml / serde 依赖；值一律带引号写出，保持文件同时也是合法 TOML：
//!
//! ```text
//! # mzip 配置（设置窗口读写；可手工编辑，未知行会被忽略）
//! dark = false
//! context_menu_enabled = true
//! cascade_context_menu = false
//! associations = "zip,7z"
//! extract_temp_mode = "system"
//! extract_temp_path = ""
//! ```
//!
//! 存放位置：Windows `%APPDATA%\mzip\config.toml`，其他平台使用系统配置目录；目录不存在则创建。读取失败按缺省配置
//! 继续（不阻塞启动，[`try_load`] 把错误交给调用方提示）；写入失败由
//! [`save`] 返回错误字符串。

use std::path::{Path, PathBuf};

/// 使用系统临时目录作为临时解压工作区。
pub const EXTRACT_TEMP_MODE_SYSTEM: &str = "system";
/// 使用压缩包所在的当前目录作为临时解压工作区。
pub const EXTRACT_TEMP_MODE_CURRENT: &str = "current";
/// 使用 [`AppConfig::extract_temp_path`] 作为临时解压工作区。
pub const EXTRACT_TEMP_MODE_CUSTOM: &str = "custom";

/// mzip 应用配置（设置窗口读写的全部状态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub menu_items: Vec<(crate::ShellAction, bool)>,
    /// 深色主题（外观分区；启动时恢复，`--dark` 启动参数优先）。
    pub dark: bool,
    /// 资源管理器右键菜单注册开关（HKCU，不提权）。
    pub context_menu_enabled: bool,
    /// 层叠右键关联菜单偏好（P3-5 前仅记录，不改变平铺注册行为）。
    pub cascade_context_menu: bool,
    /// 已注册文件关联的扩展名（小写、不含点，如 `zip` / `7z`）。
    pub associations: Vec<String>,
    /// 临时解压工作区模式：`system`、`current` 或 `custom`。
    pub extract_temp_mode: String,
    /// 自定义临时解压工作区；模式不是 `custom` 时保留上次选择，便于切换回来。
    pub extract_temp_path: String,
}

impl Default for AppConfig {
    /// 缺省：浅色、右键菜单开、层叠关、无文件关联、使用系统临时目录。
    fn default() -> Self {
        Self {
            dark: false,
            context_menu_enabled: true,
            menu_items: parse_menu(""),
            cascade_context_menu: false,
            associations: Vec::new(),
            extract_temp_mode: EXTRACT_TEMP_MODE_SYSTEM.to_owned(),
            extract_temp_path: String::new(),
        }
    }
}

fn parse_menu(text: &str) -> Vec<(crate::ShellAction, bool)> {
    let mut result = Vec::new();
    for token in text
        .split(',')
        .map(str::trim)
        .chain(crate::ShellAction::ALL.map(crate::ShellAction::key))
    {
        let key = token.strip_prefix('-').unwrap_or(token);
        if let Some(action) = crate::ShellAction::ALL.into_iter().find(|a| a.key() == key) {
            if !result.iter().any(|&(a, _)| a == action) {
                result.push((action, key == token));
            }
        }
    }
    result
}

impl AppConfig {
    #[must_use]
    pub fn visible_actions(&self) -> Vec<crate::ShellAction> {
        self.menu_items
            .iter()
            .filter_map(|&(a, on)| on.then_some(a))
            .collect()
    }

    /// 序列化为 kv 文本（带注释头，值带引号）。
    #[must_use]
    pub fn to_text(&self) -> String {
        format!(
            "# mzip 配置（设置窗口读写；可手工编辑，未知行会被忽略）\n\
             dark = {}\n\
             context_menu_enabled = {}\n\
             cascade_context_menu = {}\n\
             menu_items = \"{}\"\n\
             associations = \"{}\"\n\
             extract_temp_mode = \"{}\"\n\
             extract_temp_path = \"{}\"\n",
            self.dark,
            self.context_menu_enabled,
            self.cascade_context_menu,
            self.menu_items
                .iter()
                .map(|(a, on)| format!("{}{}", if *on { "" } else { "-" }, a.key()))
                .collect::<Vec<_>>()
                .join(","),
            self.associations.join(","),
            self.extract_temp_mode,
            escape_basic_string(&self.extract_temp_path),
        )
    }

    /// 从 kv 文本解析：逐行 `key = value`，未知键与 malformed 行忽略，
    /// 缺行回落缺省值（容错手工编辑）。
    #[must_use]
    pub fn from_text(text: &str) -> Self {
        let mut config = Self::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = unquote(value.trim());
            match key.trim() {
                "dark" => config.dark = value == "true",
                "context_menu_enabled" => config.context_menu_enabled = value == "true",
                "cascade_context_menu" => config.cascade_context_menu = value == "true",
                "menu_items" => config.menu_items = parse_menu(value),
                "associations" => config.associations = parse_extensions(value),
                "extract_temp_mode" => {
                    config.extract_temp_mode = match value {
                        EXTRACT_TEMP_MODE_CURRENT => EXTRACT_TEMP_MODE_CURRENT.to_owned(),
                        EXTRACT_TEMP_MODE_CUSTOM => EXTRACT_TEMP_MODE_CUSTOM.to_owned(),
                        _ => EXTRACT_TEMP_MODE_SYSTEM.to_owned(),
                    };
                }
                "extract_temp_path" => config.extract_temp_path = unescape_basic_string(value),
                _ => {}
            }
        }
        config
    }
}

/// 根据配置解析一次临时解压工作区。
///
/// - `system` 或未知模式：系统临时目录；
/// - `current`：压缩包所在目录；
/// - `custom`：设置中的自定义目录，路径为空时安全回落系统临时目录。
#[must_use]
pub fn extract_temp_base(config: &AppConfig, archive: &Path) -> PathBuf {
    match config.extract_temp_mode.as_str() {
        EXTRACT_TEMP_MODE_CURRENT => archive
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
        EXTRACT_TEMP_MODE_CUSTOM if !config.extract_temp_path.trim().is_empty() => {
            PathBuf::from(config.extract_temp_path.trim())
        }
        _ => std::env::temp_dir(),
    }
}

/// 已有 Unix 用户继续沿用原配置目录，避免升级时丢失偏好。
#[must_use]
pub fn default_path() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_default();
    #[cfg(not(windows))]
    let base = {
        let current = dirs::config_dir().unwrap_or_else(|| PathBuf::from(".config"));
        dirs::home_dir()
            .map(|p| p.join(".config"))
            .filter(|old| {
                old != &current
                    && !current.join("mzip").exists()
                    && ["config.toml", "appearance.json"]
                        .iter()
                        .any(|file| old.join("mzip").join(file).is_file())
            })
            .unwrap_or(current)
    };
    base.join("mzip").join("config.toml")
}

/// 从默认路径读取配置；文件不存在返回缺省值，读取失败返回错误
/// （调用方提示后自行回落，不阻塞启动）。
///
/// # Errors
/// 配置文件存在但无法读取（权限 / 占用等），错误信息面向用户。
pub fn try_load() -> Result<AppConfig, String> {
    try_load_from(&default_path())
}

/// [`try_load`] 的路径参数版（单测经临时目录重定向）。
///
/// # Errors
/// 文件存在但无法读取；文件不存在不算错误，返回缺省值。
pub fn try_load_from(path: &Path) -> Result<AppConfig, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(AppConfig::from_text(&text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(AppConfig::default()),
        Err(err) => Err(format!("无法读取 {}：{err}", path.display())),
    }
}

/// 读取配置（缺省兜底）：任何失败都回落 [`AppConfig::default`]。
#[must_use]
pub fn load() -> AppConfig {
    try_load().unwrap_or_default()
}

/// 把配置写入默认路径（父目录不存在则创建）。
///
/// # Errors
/// 目录创建或文件写入失败，错误信息面向用户。
pub fn save(config: &AppConfig) -> Result<(), String> {
    save_to(config, &default_path())
}

/// [`save`] 的路径参数版（单测经临时目录重定向）。
///
/// # Errors
/// 目录创建或文件写入失败，错误信息面向用户。
pub fn save_to(config: &AppConfig, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("无法创建配置目录 {}：{err}", parent.display()))?;
    }
    std::fs::write(path, config.to_text())
        .map_err(|err| format!("无法写入 {}：{err}", path.display()))
}

/// 去掉值两侧的成对引号（解析兼容带引号与不带引号两种写法）。
fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .unwrap_or(value)
}

/// 转义 TOML 基本字符串中的反斜杠与双引号，保证 Windows 路径可写回合法文本。
fn escape_basic_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// 读取配置中的基本字符串转义；未知转义保留反斜杠，兼容旧手工配置。
fn unescape_basic_string(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') | None => output.push('\\'),
                Some('"') => output.push('"'),
                Some(next) => {
                    output.push('\\');
                    output.push(next);
                }
            }
        } else {
            output.push(ch);
        }
    }
    output
}

/// 解析逗号分隔的扩展名：去空白与点前缀、转小写，丢弃空项并保持顺序去重。
fn parse_extensions(value: &str) -> Vec<String> {
    let mut seen = Vec::new();
    for ext in value.split(',') {
        let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        if !ext.is_empty() && !seen.contains(&ext) {
            seen.push(ext);
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_order_deduplicates_and_preserves_hidden_actions() {
        let config = AppConfig::from_text(
            "menu_items = \"mzip.checksum,-mzip.open,unknown,mzip.open,mzip.checksum\"",
        );
        assert_eq!(config.menu_items.len(), crate::ShellAction::ALL.len());
        let menu = config.visible_actions();
        assert_eq!(menu[0], crate::ShellAction::Checksum);
        assert!(!menu.contains(&crate::ShellAction::OpenArchive));
        assert!(menu.contains(&crate::ShellAction::ExtractSmart));
        assert_eq!(AppConfig::from_text(&config.to_text()), config);
    }
    /// 往临时目录写配置再读回，字段应完全一致。
    #[test]
    fn roundtrip_preserves_all_fields() {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let path = dir.path().join("config.toml");
        let config = AppConfig {
            dark: true,
            context_menu_enabled: false,
            cascade_context_menu: true,
            menu_items: parse_menu("mzip.checksum,-mzip.open"),
            associations: ["zip", "7z", "tar"].map(str::to_string).to_vec(),
            extract_temp_mode: EXTRACT_TEMP_MODE_CUSTOM.to_owned(),
            extract_temp_path: r"D:\mzip temp\preview".to_owned(),
        };
        save_to(&config, &path).expect("写入配置");
        assert_eq!(try_load_from(&path).expect("读回配置"), config);
    }

    /// 文件不存在 → 缺省值；save 会连父目录一起创建。
    #[test]
    fn missing_file_yields_default_and_save_creates_dirs() {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let path = dir.path().join("nested").join("mzip").join("config.toml");
        assert_eq!(try_load_from(&path).expect("缺省"), AppConfig::default());

        save_to(&AppConfig::default(), &path).expect("创建目录并写入");
        assert!(path.is_file());
        assert_eq!(try_load_from(&path).expect("读回"), AppConfig::default());
    }

    /// 手工编辑容错：注释、未知键、缺行、不带引号的值都能解析。
    #[test]
    fn from_text_tolerates_manual_edits() {
        let text = "# 注释行\n\
                    dark=true\n\
                    unknown = 42\n\
                    context_menu_enabled = false\n\
                    associations = .ZIP, 7z,,tar,\n\
                    broken line without equals\n";
        let config = AppConfig::from_text(text);
        assert!(config.dark);
        assert!(!config.context_menu_enabled);
        assert!(!config.cascade_context_menu);
        assert_eq!(
            config.associations,
            ["zip", "7z", "tar"].map(str::to_string)
        );
        assert_eq!(config.extract_temp_mode, EXTRACT_TEMP_MODE_SYSTEM);
        assert_eq!(config.extract_temp_path, "");
    }

    /// 扩展名解析：去重、保序、大小写与点前缀归一。
    #[test]
    fn parse_extensions_normalizes_and_dedups() {
        assert_eq!(
            parse_extensions("zip,ZIP,.7z, tar ,,"),
            ["zip", "7z", "tar"].map(str::to_string)
        );
        assert_eq!(parse_extensions("").len(), 0);
        assert_eq!(parse_extensions(",,,,").len(), 0);
    }

    /// 写出的文本带引号值（保持合法 TOML），解析器两种写法都接受。
    #[test]
    fn to_text_quotes_values_and_parses_back() {
        let config = AppConfig {
            associations: vec!["zip".to_owned()],
            ..AppConfig::default()
        };
        let text = config.to_text();
        assert!(text.contains("associations = \"zip\""));
        assert_eq!(AppConfig::from_text(&text), config);
    }

    #[test]
    fn extract_temp_base_resolves_modes_and_legacy_defaults() {
        let archive = Path::new("archives/sample.zip");
        let config = AppConfig::default();
        assert_eq!(extract_temp_base(&config, archive), std::env::temp_dir());

        let current = AppConfig {
            extract_temp_mode: EXTRACT_TEMP_MODE_CURRENT.to_owned(),
            ..AppConfig::default()
        };
        assert_eq!(
            extract_temp_base(&current, archive),
            PathBuf::from("archives")
        );

        let custom = AppConfig {
            extract_temp_mode: EXTRACT_TEMP_MODE_CUSTOM.to_owned(),
            extract_temp_path: r"D:\mzip-temp".to_owned(),
            ..AppConfig::default()
        };
        assert_eq!(
            extract_temp_base(&custom, archive),
            PathBuf::from(r"D:\mzip-temp")
        );

        let legacy = AppConfig::from_text("associations = \"zip\"\n");
        assert_eq!(legacy.extract_temp_mode, EXTRACT_TEMP_MODE_SYSTEM);
        assert_eq!(extract_temp_base(&legacy, archive), std::env::temp_dir());
    }

    /// 默认路径落在平台约定的 mzip 目录下。
    #[test]
    fn default_path_is_platform_conventional() {
        let path = default_path();
        let text = path.to_string_lossy();
        if cfg!(windows) {
            assert!(text.contains("mzip"), "APPDATA 下的 mzip 目录：{text}");
        } else {
            assert!(path.ends_with("mzip/config.toml"), "系统配置路径：{text}");
        }
    }
}
