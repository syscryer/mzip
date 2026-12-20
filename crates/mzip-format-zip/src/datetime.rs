//! Unix 时间戳与 `zip::DateTime` 的手工换算（按 UTC，ZIP 规范本身无时区语义）。
//! 不依赖 `time`/`chrono`，避免额外特性开关。
//! 各处整型转换发生在值域收敛之后，截断/符号转换不会实际发生。
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

/// 1980-01-01T00:00:00Z，zip DOS 时间下界。
const ZIP_EPOCH: i64 = 315_532_800;
/// 2107-12-31T23:59:58Z，zip DOS 时间上界（秒字段只有 2 秒粒度）。
const ZIP_MAX: i64 = 4_354_819_198;
const SECS_PER_DAY: i64 = 86_400;

/// Howard Hinnant 的 civil 日期算法：自 1970-01-01 的天数 → (年, 月, 日)。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 反向： (年, 月, 日) → 自 1970-01-01 的天数。
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64; // [0, 399]
    let mp = u64::from(if m > 2 { m - 3 } else { m + 9 });
    let doy = (153 * mp + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Unix 秒 → zip 日期时间，越界值收敛到边界。
pub(crate) fn unix_to_zip(secs: u64) -> zip::DateTime {
    let s = i64::try_from(secs)
        .unwrap_or(i64::MAX)
        .clamp(ZIP_EPOCH, ZIP_MAX);
    let (days, rem) = (s.div_euclid(SECS_PER_DAY), s.rem_euclid(SECS_PER_DAY));
    let (y, m, d) = civil_from_days(days);
    zip::DateTime::from_date_and_time(
        y.clamp(1980, 2107) as u16,
        m as u8,
        d as u8,
        (rem / 3600) as u8,
        ((rem % 3600) / 60) as u8,
        (rem % 60) as u8,
    )
    .unwrap_or_default()
}

/// zip 日期时间 → Unix 秒。
///
/// 1980-01-01 00:00:00 是 zip 规范的“未知时间”占位，返回 `None`。
pub(crate) fn zip_to_unix(dt: zip::DateTime) -> Option<u64> {
    if dt.year() == 1980 && dt.month() == 1 && dt.day() == 1 && dt.hour() == 0 && dt.minute() == 0 {
        return None;
    }
    let days = days_from_civil(
        i64::from(dt.year()),
        u32::from(dt.month()),
        u32::from(dt.day()),
    );
    let secs = days * SECS_PER_DAY
        + i64::from(dt.hour()) * 3600
        + i64::from(dt.minute()) * 60
        + i64::from(dt.second());
    u64::try_from(secs).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_known_timestamps() {
        for &secs in &[1_700_000_000u64, 951_782_400, 1_758_000_000] {
            let dt = unix_to_zip(secs);
            assert_eq!(zip_to_unix(dt), Some(secs), "roundtrip 失败：{secs}");
        }
    }

    #[test]
    fn clamps_out_of_range() {
        assert_eq!(unix_to_zip(0).year(), 1980);
        assert_eq!(unix_to_zip(u64::MAX).year(), 2107);
    }

    #[test]
    fn epoch_sentinel_maps_to_none() {
        assert_eq!(zip_to_unix(unix_to_zip(315_532_800)), None);
        assert_eq!(zip_to_unix(zip::DateTime::default()), None);
    }

    #[test]
    fn civil_algorithms_agree_with_reference_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(19_543), (2023, 7, 5));
        assert_eq!(days_from_civil(2023, 7, 5), 19_543);
    }
}
