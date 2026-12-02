use std::collections::HashMap;

use pulldown_cmark::{html, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::model::TocItem;

/// 渲染 Markdown，返回 HTML 与目录。
pub fn render(md: &str) -> (String, Vec<TocItem>) {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_FOOTNOTES);
    opts.insert(Options::ENABLE_HEADING_ATTRIBUTES);

    let mut events: Vec<Event> = Parser::new_ext(md, opts).collect();
    let mut toc = Vec::new();
    let mut seen: HashMap<String, u32> = HashMap::new();

    let mut i = 0;
    while i < events.len() {
        let level = match &events[i] {
            Event::Start(Tag::Heading { level, .. }) => *level,
            _ => {
                i += 1;
                continue;
            }
        };

        // 收集标题内的纯文本，用于生成锚点
        let mut text = String::new();
        let mut j = i + 1;
        while j < events.len() {
            match &events[j] {
                Event::End(TagEnd::Heading(_)) => break,
                Event::Text(t) | Event::Code(t) => text.push_str(t),
                _ => {}
            }
            j += 1;
        }

        let base = slugify(if text.trim().is_empty() { "section" } else { text.trim() });
        let n = seen.entry(base.clone()).or_insert(0);
        let id = if *n == 0 { base.clone() } else { format!("{base}-{n}") };
        *n += 1;

        if let Event::Start(Tag::Heading { id: slot, .. }) = &mut events[i] {
            *slot = Some(id.clone().into());
        }

        let lvl = match level {
            HeadingLevel::H1 => 1,
            HeadingLevel::H2 => 2,
            HeadingLevel::H3 => 3,
            HeadingLevel::H4 => 4,
            HeadingLevel::H5 => 5,
            HeadingLevel::H6 => 6,
        };
        if (2..=3).contains(&lvl) {
            toc.push(TocItem { id, text: text.trim().to_string(), level: lvl });
        }
        i = j;
    }

    let mut out = String::with_capacity(md.len() * 2);
    html::push_html(&mut out, events.into_iter());
    (crate::sanitize::sanitize(&out), toc)
}

/// URL 片段：保留中英文与数字，其余折叠为连字符
pub fn slugify(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            dash = false;
        } else if ch.is_alphanumeric() {
            out.push(ch);
            dash = false;
        } else if ch.is_whitespace() || ch == '-' || ch == '_' {
            if !dash && !out.is_empty() {
                out.push('-');
                dash = true;
            }
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "p".to_string()
    } else {
        out
    }
}

/// 去掉 Markdown 标记，得到纯文本（用于摘要、搜索、字数）
pub fn plain_text(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut in_code = false;
    for line in md.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            out.push(' ');
            continue;
        }
        let cleaned = trimmed
            .trim_start_matches('#')
            .trim_start_matches('>')
            .trim_start_matches(|c| c == '-' || c == '*' || c == '+')
            .trim();
        let mut in_html = false;
        let mut chars = cleaned.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '*' | '`' | '~' | '|' => {}
                // 图片语法 ![]() 只保留说明文字，不要感叹号
                '!' if chars.peek() == Some(&'[') => {}
                '<' => in_html = true,
                '>' if in_html => in_html = false,
                _ if in_html => {}
                _ => out.push(ch),
            }
        }
        out.push(' ');
    }
    // 折叠链接语法：[text](url) -> text
    let mut result = String::with_capacity(out.len());
    let chars: Vec<char> = out.chars().collect();
    let mut idx = 0;
    while idx < chars.len() {
        if chars[idx] == '[' {
            if let Some(close) = chars[idx..].iter().position(|c| *c == ']') {
                let close = idx + close;
                if chars.get(close + 1) == Some(&'(') {
                    if let Some(paren) = chars[close..].iter().position(|c| *c == ')') {
                        let text: String = chars[idx + 1..close].iter().collect();
                        result.push_str(&text);
                        idx = close + paren + 1;
                        continue;
                    }
                }
            }
        }
        result.push(chars[idx]);
        idx += 1;
    }
    result.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 阅读时长：中文按每秒 380 字，英文按每分钟 200 词估算
pub fn reading_minutes(plain: &str) -> u32 {
    let cjk = plain.chars().filter(|c| is_cjk(*c)).count();
    let words = plain
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .count();
    let minutes = (cjk as f64 / 380.0) + (words as f64 / 200.0);
    minutes.round().max(1.0) as u32
}

pub fn char_count(plain: &str) -> u32 {
    plain.chars().filter(|c| !c.is_whitespace()).count() as u32
}

pub fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3000..=0x303F | 0xFF00..=0xFFEF)
}

/// 摘要：优先用 frontmatter/表单提供的，否则从正文截取
pub fn excerpt_from(plain: &str, limit: usize) -> String {
    let count = plain.chars().count();
    if count <= limit {
        return plain.to_string();
    }
    let cut: String = plain.chars().take(limit).collect();
    // rfind 返回的是字节下标，中文标点是多字节，必须按字符边界收尾
    let trimmed = match cut.rfind(['。', '！', '？', '；', '.', '!', '?', ';']) {
        Some(pos) if pos > limit / 3 => {
            let end = cut[pos..].chars().next().map_or(pos, |c| pos + c.len_utf8());
            cut[..end].to_string()
        }
        _ => format!("{cut}…"),
    };
    trimmed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpt_cuts_on_chinese_punctuation() {
        // 句号落在截断区间的后 2/3，会走「标点处断开」分支；
        // 中文标点是 3 字节，早期用 cut[..=pos] 会切在字符中间直接 panic
        let text = "这是一段没有任何标点的开头用来占位凑长度。后面还有很多内容不会进到摘要里。";
        let out = excerpt_from(text, 30);
        assert!(out.ends_with('。'), "{out}");
        assert_eq!(out.chars().count(), 21, "{out}");
        assert!(text.starts_with(&out), "{out}");
    }

    #[test]
    fn excerpt_never_panics_on_any_limit() {
        let text = "中文段落，用来测试边界。第二句！第三句？第四句；English tail. Done!";
        for limit in 1..text.chars().count() {
            let out = excerpt_from(text, limit);
            assert!(!out.is_empty(), "limit={limit}");
        }
    }

    #[test]
    fn excerpt_keeps_short_text_intact() {
        assert_eq!(excerpt_from("很短的一句。", 90), "很短的一句。");
    }
}
