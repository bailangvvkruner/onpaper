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

/// 各语言的月份名。chrono 不带 locale 表（开了 unstable-locales 才能本地化），
/// 十二个词而已，自己列出来比多背一个 feature 稳。
fn month_name(lang: crate::i18n::Lang, m0: u32) -> &'static str {
    const ES: [&str; 12] = [
        "enero", "febrero", "marzo", "abril", "mayo", "junio",
        "julio", "agosto", "septiembre", "octubre", "noviembre", "diciembre",
    ];
    const FR: [&str; 12] = [
        "janvier", "février", "mars", "avril", "mai", "juin",
        "juillet", "août", "septembre", "octobre", "novembre", "décembre",
    ];
    const DE: [&str; 12] = [
        "Januar", "Februar", "März", "April", "Mai", "Juni",
        "Juli", "August", "September", "Oktober", "November", "Dezember",
    ];
    const RU: [&str; 12] = [
        "января", "февраля", "марта", "апреля", "мая", "июня",
        "июля", "августа", "сентября", "октября", "ноября", "декабря",
    ];
    let table: &[&str; 12] = match lang {
        crate::i18n::Lang::Es => &ES,
        crate::i18n::Lang::Fr => &FR,
        crate::i18n::Lang::De => &DE,
        crate::i18n::Lang::Ru => &RU,
        _ => return "",
    };
    table[(m0 as usize).min(11)]
}

/// 按界面语言格式化日期。
///
/// 中文「2026 年 12 月 1 日」、英文「Dec 1, 2026」、日文「2026年12月1日」、
/// 韩文「2026년 12월 1일」、西语「1 de diciembre de 2026」、
/// 法语「1 décembre 2026」、德语「1. Dezember 2026」、俄语「1 декабря 2026」。
pub fn fmt_date(ts: i64, lang: crate::i18n::Lang) -> String {
    use chrono::Datelike;
    let d = local(ts);
    let (y, m, day) = (d.year(), d.month(), d.day());
    match lang {
        crate::i18n::Lang::Zh => fmt_date_zh(ts),
        // 英文走 chrono 自带的月份缩写表
        crate::i18n::Lang::En => d.format("%b %-d, %Y").to_string(),
        crate::i18n::Lang::Ja => format!("{y}年{m}月{day}日"),
        crate::i18n::Lang::Ko => format!("{y}년 {m}월 {day}일"),
        crate::i18n::Lang::Es => format!("{day} de {} de {y}", month_name(lang, m - 1)),
        crate::i18n::Lang::Fr => format!("{day} {} {y}", month_name(lang, m - 1)),
        crate::i18n::Lang::De => format!("{day}. {} {y}", month_name(lang, m - 1)),
        crate::i18n::Lang::Ru => format!("{day} {} {y}", month_name(lang, m - 1)),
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
