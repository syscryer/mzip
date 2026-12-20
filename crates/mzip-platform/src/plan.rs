//! 系统变更计划：以纯数据描述将要写入或删除的系统状态。
//!
//! 计划由平台模块的纯函数生成（Windows 布局见 [`crate::windows::plan`]）；
//! dry-run 只展示计划，真实执行（第一阶段尚未接入）按计划逐条落盘，
//! 便于审计与测试。

use std::fmt::Write as _;

/// Windows 注册表根键。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RegistryHive {
    /// `HKEY_CLASSES_ROOT`。
    ClassesRoot,
    /// `HKEY_CURRENT_USER`。
    CurrentUser,
    /// `HKEY_LOCAL_MACHINE`。
    LocalMachine,
}

impl RegistryHive {
    /// 计划输出使用的缩写名。
    #[must_use]
    pub fn short_name(self) -> &'static str {
        match self {
            Self::ClassesRoot => "HKCR",
            Self::CurrentUser => "HKCU",
            Self::LocalMachine => "HKLM",
        }
    }
}

/// 注册表值数据（第一阶段只用到这三类）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryData {
    /// `REG_SZ` 字符串。
    Sz(String),
    /// `REG_EXPAND_SZ` 可展开字符串。
    ExpandSz(String),
    /// `REG_DWORD` 32 位无符号整数。
    Dword(u32),
}

/// 单条计划变更。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedChange {
    /// 写入或覆盖一个注册表值；`value` 为 `None` 表示键的默认值。
    SetValue {
        /// 根键。
        hive: RegistryHive,
        /// 键路径（相对根键）。
        key: String,
        /// 值名；`None` 为默认值。
        value: Option<String>,
        /// 值数据。
        data: RegistryData,
    },
    /// 删除一个注册表值；`value` 为 `None` 表示默认值。
    RemoveValue {
        /// 根键。
        hive: RegistryHive,
        /// 键路径（相对根键）。
        key: String,
        /// 值名；`None` 为默认值。
        value: Option<String>,
    },
    /// 删除注册表键及其全部子键与值。
    RemoveKey {
        /// 根键。
        hive: RegistryHive,
        /// 键路径（相对根键）。
        key: String,
    },
    /// 说明性条目：dry-run 输出中展示，执行时忽略。
    Note(String),
}

/// 一组变更与面向用户的描述。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangePlan {
    /// 计划描述（一行）。
    pub description: String,
    /// 变更条目，按执行顺序排列。
    pub changes: Vec<PlannedChange>,
}

impl ChangePlan {
    /// 创建空计划。
    #[must_use]
    pub fn new(description: impl Into<String>) -> Self {
        Self {
            description: description.into(),
            changes: Vec::new(),
        }
    }

    /// 追加一条注册表值写入。
    pub fn set(&mut self, hive: RegistryHive, key: &str, value: Option<&str>, data: RegistryData) {
        self.changes.push(PlannedChange::SetValue {
            hive,
            key: key.to_string(),
            value: value.map(str::to_string),
            data,
        });
    }

    /// 追加一条注册表值删除。
    pub fn remove_value(&mut self, hive: RegistryHive, key: &str, value: Option<&str>) {
        self.changes.push(PlannedChange::RemoveValue {
            hive,
            key: key.to_string(),
            value: value.map(str::to_string),
        });
    }

    /// 追加一条注册表键删除。
    pub fn remove_key(&mut self, hive: RegistryHive, key: &str) {
        self.changes.push(PlannedChange::RemoveKey {
            hive,
            key: key.to_string(),
        });
    }

    /// 追加一条说明。
    pub fn note(&mut self, text: impl Into<String>) {
        self.changes.push(PlannedChange::Note(text.into()));
    }

    /// 合并另一份计划的变更条目（忽略其描述）。
    pub fn extend_plan(&mut self, other: ChangePlan) {
        self.changes.extend(other.changes);
    }

    /// 是否没有任何变更条目。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// 渲染为逐行可读文本（每行一条，不含描述头）。
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        for change in &self.changes {
            match change {
                PlannedChange::SetValue {
                    hive,
                    key,
                    value,
                    data,
                } => {
                    let data_text = match data {
                        RegistryData::Sz(s) | RegistryData::ExpandSz(s) => format!("\"{s}\""),
                        RegistryData::Dword(n) => n.to_string(),
                    };
                    let _ = writeln!(
                        out,
                        "{}\\{key}  {} = {data_text}",
                        hive.short_name(),
                        value.as_deref().unwrap_or("(默认)")
                    );
                }
                PlannedChange::RemoveValue { hive, key, value } => {
                    let _ = writeln!(
                        out,
                        "{}\\{key}  删除值 {}",
                        hive.short_name(),
                        value.as_deref().unwrap_or("(默认)")
                    );
                }
                PlannedChange::RemoveKey { hive, key } => {
                    let _ = writeln!(out, "{}\\{key}  删除键（含子键）", hive.short_name());
                }
                PlannedChange::Note(text) => {
                    let _ = writeln!(out, "# {text}");
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_lists_all_change_kinds() {
        let mut plan = ChangePlan::new("测试计划");
        plan.set(
            RegistryHive::CurrentUser,
            r"Software\Classes\mzip.zip",
            None,
            RegistryData::Sz("mzip ZIP 压缩包".to_string()),
        );
        plan.set(
            RegistryHive::LocalMachine,
            r"Software\Classes\mzip.zip",
            Some("NoModify"),
            RegistryData::Dword(1),
        );
        plan.remove_value(
            RegistryHive::CurrentUser,
            r"Software\Classes\.zip\OpenWithProgids",
            Some("mzip.zip"),
        );
        plan.remove_key(RegistryHive::CurrentUser, r"Software\Classes\mzip.zip");
        plan.note("说明");

        let text = plan.render();
        assert!(text.contains(r#"HKCU\Software\Classes\mzip.zip  (默认) = "mzip ZIP 压缩包""#));
        assert!(text.contains("HKLM"));
        assert!(text.contains("NoModify = 1"));
        assert!(text.contains(r"删除值 mzip.zip"));
        assert!(text.contains(r"删除键（含子键）"));
        assert!(text.contains("# 说明"));
        assert!(!plan.is_empty());
    }

    #[test]
    fn extend_plan_merges_changes_only() {
        let mut combined = ChangePlan::new("合并");
        let mut other = ChangePlan::new("被合并");
        other.note("条目");
        assert!(combined.is_empty());
        combined.extend_plan(other);
        assert_eq!(combined.changes.len(), 1);
    }
}
