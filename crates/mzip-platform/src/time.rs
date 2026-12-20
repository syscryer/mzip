//! 本地时区时间格式化（P4-1）：压缩包条目 / 文件列表的修改时间显示。
//!
//! chrono 的 `Local` 按系统时区与 DST 规则换算；失败（极端平台问题）
//! 返回 `None`，调用方回退 UTC 口径。

/// Unix 秒 → `YYYY-MM-DD HH:MM`（本地时区）。
#[must_use]
pub fn format_local_datetime(unix_secs: u64) -> Option<String> {
    use chrono::TimeZone;
    let secs = i64::try_from(unix_secs).ok()?;
    let local = chrono::Local.timestamp_opt(secs, 0).single()?;
    Some(local.format("%Y-%m-%d %H:%M").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_datetime_shape() {
        let text = format_local_datetime(1_727_410_604).expect("正常时间戳应可格式化");
        // 形状校验（本地日期可能跨天，不做具体值断言）
        let bytes = text.as_bytes();
        assert_eq!(bytes.len(), 16, "长度应为 16：{text}");
        assert_eq!(&text[4..5], "-", "年月分隔：{text}");
        assert_eq!(&text[10..11], " ", "日期时间分隔：{text}");
        assert!(text.starts_with("20"), "2024 年的时间戳：{text}");
    }

    #[test]
    fn epoch_is_formattable() {
        assert!(format_local_datetime(0).is_some());
    }
}
