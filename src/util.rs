use chrono::{DateTime, FixedOffset, TimeZone, Utc};

pub fn now_secs() -> i64 {
    Utc::now().timestamp()
}

#[allow(dead_code)]
pub fn now_millis() -> i64 {
    Utc::now().timestamp_millis()
}

fn offset() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).unwrap()
}

fn local(ts: i64) -> DateTime<FixedOffset> {
    let dt = Utc.timestamp_opt(ts, 0).single().unwrap_or_else(|| Utc.timestamp_opt(0, 0).unwrap());
    dt.with_timezone(&offset())
}

/// 2026 年 11 月 28 日
pub fn fmt_date_zh(ts: i64) -> String {
    let d = local(ts);
    format!("{} 年 {} 月 {} 日", d.format("%Y"), d.format("%-m"), d.format("%-d"))
}

/// 按界面语言格式化日期：中文「2026 年 12 月 1 日」，英文「Dec 1, 2026」。
pub fn fmt_date(ts: i64, lang: crate::i18n::Lang) -> String {
    match lang {
        crate::i18n::Lang::Zh => fmt_date_zh(ts),
        crate::i18n::Lang::En => local(ts).format("%b %-d, %Y").to_string(),
    }
}

/// 2026-11-28
pub fn fmt_iso(ts: i64) -> String {
    local(ts).format("%Y-%m-%d").to_string()
}

/// 11/28
pub fn fmt_short(ts: i64) -> String {
    local(ts).format("%m/%d").to_string()
}

/// 2026-11-28 14:03
pub fn fmt_datetime(ts: i64) -> String {
    local(ts).format("%Y-%m-%d %H:%M").to_string()
}

/// 2026-11-28T14:03:05+08:00
#[allow(dead_code)]
pub fn fmt_rfc3339(ts: i64) -> String {
    local(ts).to_rfc3339()
}

pub fn year_of(ts: i64) -> i32 {
    use chrono::Datelike;
    local(ts).year()
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

/// 把秒数写成「3 天 2 小时」这种人类可读形式
pub fn human_uptime(secs: u64) -> String {
    let days = secs / 86400;
    let hours = (secs % 86400) / 3600;
    let minutes = (secs % 3600) / 60;
    if days > 0 {
        format!("{days} 天 {hours} 小时")
    } else if hours > 0 {
        format!("{hours} 小时 {minutes} 分")
    } else if minutes > 0 {
        format!("{minutes} 分 {} 秒", secs % 60)
    } else {
        format!("{secs} 秒")
    }
}
