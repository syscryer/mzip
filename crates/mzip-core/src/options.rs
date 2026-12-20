//! 创建与解压的任务选项。

/// 压缩等级，对应产品口径：存储 / 快速 / 标准 / 最大。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompressionLevel {
    /// 仅打包不压缩。
    Store,
    /// 速度优先。
    Fast,
    /// 常规均衡（默认）。
    #[default]
    Normal,
    /// 压缩率优先。
    Maximum,
}

/// 同名冲突策略。
///
/// `Ask` 必须由任务调度层 / UI 先解析成其余三种之一再传给后端；
/// 后端遇到未解析的 `Ask` 且发生冲突时会返回
/// [`MzipError::OverwriteUnresolved`](crate::MzipError::OverwriteUnresolved)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverwritePolicy {
    /// 询问用户（默认；需要上层决策）。
    #[default]
    Ask,
    /// 覆盖已有文件。
    Overwrite,
    /// 跳过冲突条目，保留已有文件。
    Skip,
    /// 自动重命名，如 `a.txt` → `a (2).txt`。
    AutoRename,
}

/// 解压安全限制，用于降低压缩炸弹与异常归档的风险。
///
/// 声明大小预检（`max_total_size`）只对“头部长度字段诚实”的归档有效；
/// 实际输出上限（`max_entry_output` / `max_total_output`）在写入前按
/// 已解出的字节数强制执行，不信任归档声明大小，用于拦截伪造头部的炸弹。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafetyLimits {
    /// 条目数上限。
    pub max_entries: Option<u64>,
    /// 展开总大小上限（字节，按归档声明的未压缩大小预检）。
    pub max_total_size: Option<u64>,
    /// 单条目相对路径字节长度上限。
    pub max_path_len: Option<usize>,
    /// 单条目实际解压输出上限（字节，写入时强制）。
    pub max_entry_output: Option<u64>,
    /// 任务累计实际写入上限（字节，写入时强制，含符号链接目标载荷）。
    pub max_total_output: Option<u64>,
}

impl Default for SafetyLimits {
    fn default() -> Self {
        Self {
            max_entries: Some(200_000),
            max_total_size: Some(1 << 40), // 1 TiB
            max_path_len: Some(4096),
            max_entry_output: Some(1 << 40), // 1 TiB
            max_total_output: Some(1 << 40), // 1 TiB
        }
    }
}

impl SafetyLimits {
    /// 收紧的限制，适合不可信来源的压缩包。
    #[must_use]
    pub fn strict() -> Self {
        Self {
            max_entries: Some(10_000),
            max_total_size: Some(512 << 20),
            max_path_len: Some(260),
            max_entry_output: Some(512 << 20),
            max_total_output: Some(512 << 20),
        }
    }
}

/// 创建压缩包的选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateOptions {
    /// 压缩等级。
    pub level: CompressionLevel,
    /// 加密密码。ZIP（AES-256）与 7z（AES-256）创建均支持；TAR 系不支持（报错）。
    pub password: Option<String>,
    /// 输出压缩包已存在时的处理。
    ///
    /// - `Overwrite`：替换现有压缩包（先写临时文件，成功后原子替换）；
    /// - `Skip`：保留现有压缩包，任务直接成功返回；
    /// - `AutoRename`：输出改为 `name (2).zip`；
    /// - `Ask`：返回 `OverwriteUnresolved`，由上层先决策。
    pub overwrite: OverwritePolicy,
    /// 固实压缩（solid，7z：整包一体的压缩块，压缩率更高但随机访问更慢；
    /// 不支持固实的格式忽略该标志）。默认 `false`。
    pub solid: bool,
    /// 加密文件名（仅 7z 且有密码时生效：加密归档头，文件名、大小、
    /// 时间均不可见，浏览列表也需要密码；`false` 时仅内容加密，浏览
    /// 无需密码，解压时才校验。其他格式忽略该标志）。默认 `false`。
    pub encrypt_names: bool,
    /// 分卷大小（字节，`None` = 不分卷）。7z 按整包字节流切分为
    /// `.001/.002/...` 首卷可用扩展名直接打开；不支持的格式忽略或报错。
    pub volume: Option<u64>,
    /// 压缩包注释（支持注释的格式写入归档注释；否则忽略）。
    pub comment: Option<String>,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self {
            level: CompressionLevel::Normal,
            password: None,
            overwrite: OverwritePolicy::Ask,
            solid: false,
            encrypt_names: false,
            volume: None,
            comment: None,
        }
    }
}

/// 解压缩的选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractOptions {
    /// 目标已存在文件的处理策略（目录始终合并，见后端文档）。
    pub overwrite: OverwritePolicy,
    /// 解压安全限制。
    pub limits: SafetyLimits,
    /// 加密压缩包的密码。ZIP 与 7z 后端均支持 AES 解密（ZIP 另兼容传统 `ZipCrypto` 读取）。
    pub password: Option<String>,
    /// 是否保留空目录（默认 `true`；`false` 时解压后清理未写入文件的空目录）。
    pub keep_empty_dirs: bool,
    /// 只解压这些条目（`None` = 全部）。条目为压缩包内完整路径；
    /// 列出的目录（带或不带尾部 `/`）表示其整棵子树；空列表解出 0 个文件。
    /// 用于预览单个文件、提取部分条目等场景。
    pub entries: Option<Vec<String>>,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            overwrite: OverwritePolicy::Ask,
            limits: SafetyLimits::default(),
            password: None,
            keep_empty_dirs: true,
            entries: None,
        }
    }
}

impl ExtractOptions {
    /// 批量匹配时只建一次索引。短列表直接比较，避免单文件预览时分配哈希表。
    pub fn entry_matcher(&self) -> impl Fn(&str) -> bool + '_ {
        let index = self
            .entries
            .as_ref()
            .filter(|list| list.len() > 8)
            .map(|list| {
                list.iter()
                    .map(|s| s.strip_suffix('/').unwrap_or(s))
                    .collect::<std::collections::HashSet<_>>()
            });
        move |name| {
            let Some(index) = &index else {
                return self.entry_selected(name);
            };
            index.contains("")
                || index.contains(name)
                || name
                    .match_indices('/')
                    .any(|(end, _)| index.contains(&name[..end]))
        }
    }

    /// 判断压缩包内条目 `name` 是否在 `entries` 选择集内（`None` = 全部命中）。
    ///
    /// 命中规则：与选择集中的名字完整相等（目录条目带或不带尾部 `/` 均可），
    /// 或位于选择集中某目录的子树内（`name` 以 `目录 + "/"` 开头）。
    /// 选择集中的空字符串代表整个压缩包。空选择集解出 0 个条目。
    #[must_use]
    pub fn entry_selected(&self, name: &str) -> bool {
        let Some(list) = &self.entries else {
            return true;
        };
        list.iter().any(|sel| entry_matches(name, sel))
    }
}

/// 单条选择器的匹配：自身相等或位于其子树。
fn entry_matches(name: &str, selector: &str) -> bool {
    let selector = selector.strip_suffix('/').unwrap_or(selector);
    // 空选择器代表整个压缩包
    if selector.is_empty() {
        return true;
    }
    if name == selector || name.strip_suffix('/') == Some(selector) {
        return true;
    }
    // 子树：name 以 "selector/" 开头
    let name_bytes = name.as_bytes();
    let sel_bytes = selector.as_bytes();
    name_bytes.len() > sel_bytes.len() + 1
        && &name_bytes[..sel_bytes.len()] == sel_bytes
        && name_bytes[sel_bytes.len()] == b'/'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_matches_single_selector_rules() {
        let mut names = (0..12).map(|n| format!("file{n}")).collect::<Vec<_>>();
        for extra in ["目录/", "file1/sub", "dir//", ""] {
            names.push(extra.to_owned());
            let options = ExtractOptions {
                entries: Some(names.clone()),
                ..Default::default()
            };
            let matches = options.entry_matcher();
            for path in [
                "",
                "file0",
                "file1/",
                "file1/sub/test",
                "目录",
                "目录/子/文件",
                "目录2/a",
                "dir/",
                "dir//a",
                "unknown",
            ] {
                assert_eq!(matches(path), options.entry_selected(path), "{path}");
            }
        }
    }

    #[test]
    fn defaults() {
        let create = CreateOptions::default();
        assert_eq!(create.level, CompressionLevel::Normal);
        assert_eq!(create.overwrite, OverwritePolicy::Ask);
        assert!(!create.solid);
        assert!(!create.encrypt_names);
        assert!(create.volume.is_none());
        assert!(create.comment.is_none());

        let extract = ExtractOptions::default();
        assert_eq!(extract.overwrite, OverwritePolicy::Ask);
        assert!(extract.keep_empty_dirs);
        assert!(extract.entries.is_none());
        assert_eq!(extract.limits, SafetyLimits::default());
        assert!(extract.limits.max_entries.is_some());
        // 实际输出上限必须默认启用（不能只依赖声明大小预检）。
        assert!(extract.limits.max_entry_output.is_some());
        assert!(extract.limits.max_total_output.is_some());
    }

    #[test]
    fn strict_limits_are_tighter_than_default() {
        let strict = SafetyLimits::strict();
        let default = SafetyLimits::default();
        assert!(strict.max_entries.unwrap() < default.max_entries.unwrap());
        assert!(strict.max_total_size.unwrap() < default.max_total_size.unwrap());
        assert!(strict.max_path_len.unwrap() < default.max_path_len.unwrap());
        assert!(strict.max_entry_output.unwrap() < default.max_entry_output.unwrap());
        assert!(strict.max_total_output.unwrap() < default.max_total_output.unwrap());
    }

    #[test]
    fn entry_selection_matches_exact_and_subtree() {
        let opts = |list: &[&str]| ExtractOptions {
            entries: Some(list.iter().map(|s| (*s).to_owned()).collect()),
            ..ExtractOptions::default()
        };

        // None = 全部
        assert!(ExtractOptions::default().entry_selected("a.txt"));
        // 精确命中（目录条目名带或不带尾部斜杠）
        let sel = opts(&["docs/a.txt"]);
        assert!(sel.entry_selected("docs/a.txt"));
        assert!(!sel.entry_selected("docs/b.txt"));
        // 目录选择器命中整棵子树（两种写法）
        let dir = opts(&["docs"]);
        assert!(dir.entry_selected("docs"));
        assert!(dir.entry_selected("docs/"));
        assert!(dir.entry_selected("docs/sub/c.txt"));
        assert!(!dir.entry_selected("docsx/c.txt"));
        let dir_slash = opts(&["docs/"]);
        assert!(dir_slash.entry_selected("docs/sub/c.txt"));
        // 空字符串选择器 = 整包
        let all = opts(&[""]);
        assert!(all.entry_selected("a.txt"));
        assert!(all.entry_selected("docs/sub/c.txt"));
        // 空选择集 = 全不命中
        let none = opts(&[]);
        assert!(!none.entry_selected("a.txt"));
    }
}
