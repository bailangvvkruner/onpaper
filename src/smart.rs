//! 智能识别与自动排版。
//!
//! 目标：把任何来源的内容（公众号 / Word / 网页 / Notion / 纯文本 / Markdown）
//! 整理成一篇结构干净的 Markdown：推断标题、摘要、标签，修掉复制粘贴带来的
//! 排版垃圾（零宽字符、软换行、全角空格、重复标题、Word 的 mso 样式等）。
//!
//! 这里只负责「文本 → Markdown」，输出仍会走 `markdown::render` + `sanitize`，
//! 所以哪怕输入里带脚本，最终也不会进入页面。

use crate::backup;

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub chars: usize,
    pub paragraphs: usize,
    pub headings: usize,
    pub images: usize,
    pub lists: usize,
}

#[derive(Debug, Clone)]
pub struct Analysis {
    /// 识别出的来源格式，用于界面展示
    pub format: &'static str,
    pub markdown: String,
    pub title: String,
    pub excerpt: String,
    pub tags: Vec<String>,
    pub lead: String,
    pub stats: Stats,
    pub warnings: Vec<String>,
}

/// 内联 base64 图片：从粘贴内容里抽出来，落盘后再替换成 /uploads 链接
#[derive(Debug)]
pub struct InlineImage {
    pub mime: &'static str,
    pub ext: &'static str,
    pub bytes: Vec<u8>,
}

/* ----------------------------- 入口 ----------------------------- */

pub fn analyze(input: &str) -> Analysis {
    let mut warnings: Vec<String> = Vec::new();
    let cleaned = clean_input(input);

    let has_front = has_frontmatter(&cleaned);
    let (mut meta_title, mut meta_excerpt, mut meta_tags, mut meta_lead, mut body) =
        (String::new(), String::new(), Vec::new(), String::new(), cleaned.clone());
    let mut format = "纯文本";

    if has_front {
        if let Some(front) = backup::split_frontmatter(&cleaned) {
            meta_title = front.get(&["title", "name"]).unwrap_or("").trim().to_string();
            meta_excerpt = front
                .get(&["excerpt", "description", "summary", "seo_description"])
                .unwrap_or("")
                .trim()
                .to_string();
            meta_lead = front.get(&["lead", "subtitle"]).unwrap_or("").trim().to_string();
            if let Some(raw) = front.get(&["tags", "categories", "keywords"]) {
                meta_tags = split_tags(&raw.replace(['[', ']', '"'], ""));
            }
            body = front.body.clone();
            format = "带 frontmatter 的文章";
        }
    }

    // 去掉 <head> 之前先抓标题与描述
    let mut html_title = String::new();
    let mut html_desc = String::new();
    let mut html_keywords = Vec::new();
    if looks_like_html(&body) {
        if let Some(t) = extract_tag_text(&body, "title") {
            html_title = collapse_ws(&decode_entities(&t));
        }
        if let Some(d) = meta_content(&body, "description")
            .or_else(|| meta_content(&body, "og:description"))
        {
            html_desc = collapse_ws(&decode_entities(&d));
        }
        if let Some(k) = meta_content(&body, "keywords") {
            html_keywords = split_tags(&decode_entities(&k));
        }
        let (md, inner_title) = html_to_markdown(&body, &mut warnings);
        body = md;
        if html_title.is_empty() {
            html_title = inner_title;
        }
        format = if looks_like_rich_paste(&cleaned) { "富文本（公众号 / Word）" } else { "HTML" };
    } else if format == "纯文本" {
        if has_front {
            // 已经是 Markdown 正文
            format = "Markdown";
        } else if looks_like_markdown(&body) {
            format = "Markdown";
        } else {
            body = text_to_markdown(&body);
            format = "纯文本";
        }
    }

    let mut markdown = normalize_markdown(&body);

    // 标题：frontmatter > <title> > 首个一级标题 > 首个短行
    let mut title = if !meta_title.is_empty() { meta_title } else { html_title };
    if title.is_empty() {
        if let Some((t, _)) = leading_heading(&markdown) {
            title = t;
        }
    }
    if title.is_empty() {
        title = guess_title_from_text(&cleaned);
    }
    if title.is_empty() {
        title = "未命名草稿".to_string();
    }

    markdown = strip_leading_heading(&markdown, &title);
    markdown = demote_h1(&markdown);
    markdown = normalize_markdown(&markdown);

    // 标签：frontmatter / meta keywords / 正文末尾「标签：」
    let mut tags = if !meta_tags.is_empty() { meta_tags } else { html_keywords };
    if tags.is_empty() {
        let (rest, trailing) = take_trailing_tags(&markdown);
        if !trailing.is_empty() {
            tags = trailing;
            markdown = rest;
        }
    }
    tags.retain(|t| !t.trim().is_empty() && t.chars().count() <= 24);
    tags.truncate(12);

    let plain = crate::markdown::plain_text(&markdown);
    let excerpt = if !meta_excerpt.is_empty() {
        truncate_chars(&meta_excerpt, 160)
    } else if !html_desc.is_empty() {
        truncate_chars(&html_desc, 160)
    } else {
        crate::markdown::excerpt_from(&plain, 90)
    };

    let stats = Stats {
        chars: crate::markdown::char_count(&plain) as usize,
        paragraphs: markdown.split("\n\n").filter(|b| !b.trim().is_empty()).count(),
        headings: markdown.lines().filter(|l| l.starts_with('#')).count(),
        images: markdown.matches("![").count(),
        lists: markdown.lines().filter(|l| is_list_line(l)).count(),
    };

    if stats.chars == 0 {
        warnings.push("正文是空的，可能粘贴的只是图片或样式".to_string());
    }
    if markdown.len() < cleaned.len() / 8 && cleaned.len() > 2000 {
        warnings.push("原始内容被大幅精简，可能含有大量脚本或样式".to_string());
    }

    Analysis {
        format,
        markdown,
        title,
        excerpt,
        tags,
        lead: meta_lead,
        stats,
        warnings,
    }
}

/* --------------------------- 输入清理 --------------------------- */

fn clean_input(input: &str) -> String {
    let mut s = input.replace("\r\n", "\n").replace('\r', "\n");
    if s.starts_with('\u{feff}') {
        s.remove(0);
    }
    // 零宽字符会让搜索、slug、摘要全部变得古怪
    s.retain(|c| !matches!(c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}' | '\u{2060}'));
    s.replace('\u{00a0}', " ").replace('\u{3000}', " ")
}

fn has_frontmatter(text: &str) -> bool {
    let t = text.trim_start();
    if t.starts_with("+++\n") {
        return t[4..].contains("\n+++");
    }
    if t.starts_with("---\n") {
        return t[4..].contains("\n---");
    }
    false
}

fn looks_like_html(text: &str) -> bool {
    let t = text.trim_start();
    if t.starts_with("<!DOCTYPE") || t.starts_with("<html") || t.starts_with("<!--") {
        return true;
    }
    if !t.starts_with('<') {
        // 公众号复制的内容有时前面带一行空白或说明
        let sample: String = text.chars().take(400).collect();
        let lower = sample.to_ascii_lowercase();
        let tags = ["<p", "<div", "<section", "<h1", "<h2", "<span", "<img", "<br"];
        return tags.iter().filter(|tag| lower.contains(*tag)).count() >= 2;
    }
    let rest = &t[1..];
    rest.starts_with('!')
        || rest.starts_with('/')
        || rest.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false)
}

fn looks_like_rich_paste(text: &str) -> bool {
    let sample: String = text.chars().take(4000).collect();
    let lower = sample.to_ascii_lowercase();
    lower.contains("mso-")
        || lower.contains("urn:schemas-microsoft-com")
        || lower.contains("data-")
        || (lower.matches("<section").count() >= 2 && lower.contains("style="))
        || lower.contains("<!--startfragment-->")
}

fn looks_like_markdown(text: &str) -> bool {
    let mut signals = 0;
    for line in text.lines().take(200) {
        let l = line.trim_start();
        if l.starts_with("# ")
            || l.starts_with("## ")
            || l.starts_with("### ")
            || l.starts_with("- ")
            || l.starts_with("* ")
            || l.starts_with("> ")
            || l.starts_with("```")
            || l.starts_with("~~~")
            || l.starts_with("| ")
            || l.starts_with("1. ")
        {
            signals += 1;
        }
        if l.contains("](") || l.contains("**") {
            signals += 1;
        }
    }
    signals >= 2
}

/* --------------------------- HTML 转 MD --------------------------- */

/// 供迁移模块调用：把一段 HTML 转成 Markdown
pub fn html_to_md(html: &str) -> String {
    let mut warnings = Vec::new();
    html_to_markdown(html, &mut warnings).0
}

/// 供迁移模块判断内容形态
pub fn is_html(text: &str) -> bool {
    looks_like_html(text)
}

fn html_to_markdown(html: &str, warnings: &mut Vec<String>) -> (String, String) {
    let mut src = html.to_string();
    // 先记住 <title>，再整块剔除：粘贴片段里的裸 <title> 不应当成正文段落
    let inner_title = extract_tag_text(&src, "title")
        .map(|t| collapse_ws(&decode_entities(&t)))
        .unwrap_or_default();
    for tag in [
        "script", "style", "noscript", "template", "svg", "iframe", "object", "embed", "title",
    ] {
        src = strip_block(&src, tag);
    }
    src = strip_comments(&src);

    // head 里的 meta/link 对正文没有意义
    src = strip_block(&src, "head");

    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    let mut in_pre = false;
    let mut fence = "~~~";
    let mut lists: Vec<u8> = Vec::new(); // 0=ul 1=ol
    let mut counters: Vec<u32> = Vec::new();
    let mut quote_starts: Vec<usize> = Vec::new();
    let mut links: Vec<(usize, String)> = Vec::new();
    let mut table: Option<Table> = None;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'<' {
                i += 1;
            }
            let text = &src[start..i];
            if let Some(t) = table.as_mut() {
                if t.in_cell {
                    t.cur.push_str(&decode_entities(text));
                }
                continue;
            }
            if in_pre {
                out.push_str(&decode_entities(text));
            } else {
                push_text(&mut out, text);
            }
            continue;
        }

        // 注释已在前面剥离，这里只剩标签
        let Some(rel_end) = find_tag_end(&src[i..]) else {
            out.push_str(&src[i..]);
            break;
        };
        let end = i + rel_end;
        let tag = &src[i..=end];
        let (name, closing, self_closing) = parse_tag(tag);
        i = end + 1;

        if name.is_empty() {
            continue;
        }

        if in_pre && name != "pre" && name != "code" {
            // pre 内部的标签按纯文本处理
            continue;
        }

        match name.as_str() {
            "table" => {
                if closing {
                    if let Some(t) = table.take() {
                        emit_table(&mut out, t);
                    }
                } else if table.is_none() {
                    block_break(&mut out);
                    table = Some(Table::default());
                }
            }
            "tr" => {
                if let Some(t) = table.as_mut() {
                    if t.in_cell {
                        t.end_cell();
                    }
                    if closing {
                        t.end_row();
                    } else {
                        t.start_row();
                    }
                }
            }
            "td" | "th" => {
                if let Some(t) = table.as_mut() {
                    if closing {
                        t.end_cell();
                    } else {
                        t.start_cell();
                    }
                }
            }
            "br" => {
                if let Some(t) = table.as_mut() {
                    if t.in_cell {
                        t.cur.push(' ');
                    }
                } else if in_pre {
                    out.push('\n');
                } else {
                    // 两个空格是 Markdown 的硬换行
                    while out.ends_with(' ') {
                        out.pop();
                    }
                    out.push_str("  \n");
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = name.as_bytes()[1] - b'0';
                if closing {
                    out.push_str("\n\n");
                } else {
                    block_break(&mut out);
                    out.push_str(&"#".repeat(level as usize));
                    out.push(' ');
                }
            }
            "p" | "div" | "section" | "article" | "main" | "header" | "footer" | "aside"
            | "figure" | "figcaption" | "address" | "dl" | "dt" | "dd" => {
                if table.is_none() {
                    block_break(&mut out);
                }
            }
            "blockquote" => {
                if table.is_none() {
                    if closing {
                        if let Some(start) = quote_starts.pop() {
                            let seg = out[start..].trim().to_string();
                            out.truncate(start);
                            let quoted: Vec<String> = seg
                                .lines()
                                .map(|l| {
                                    if l.trim().is_empty() {
                                        ">".to_string()
                                    } else {
                                        format!("> {}", l.trim_end())
                                    }
                                })
                                .collect();
                            out.push_str(&quoted.join("\n"));
                            out.push_str("\n\n");
                        }
                    } else {
                        block_break(&mut out);
                        quote_starts.push(out.len());
                    }
                }
            }
            "ul" | "ol" => {
                if closing {
                    lists.pop();
                    counters.pop();
                    if table.is_none() {
                        out.push('\n');
                    }
                } else if table.is_none() {
                    line_start(&mut out);
                    lists.push(if name == "ol" { 1 } else { 0 });
                    counters.push(0);
                }
            }
            "li" => {
                if table.is_none() {
                    if closing {
                        line_start(&mut out);
                    } else {
                        line_start(&mut out);
                        let depth = lists.len().saturating_sub(1);
                        for _ in 0..depth {
                            out.push_str("  ");
                        }
                        if lists.last() == Some(&1) {
                            let n = match counters.last_mut() {
                                Some(c) => {
                                    *c += 1;
                                    *c
                                }
                                None => 1,
                            };
                            out.push_str(&format!("{n}. "));
                        } else {
                            out.push_str("- ");
                        }
                    }
                }
            }
            "pre" => {
                if closing {
                    out.push('\n');
                    out.push_str(fence);
                    out.push_str("\n\n");
                    in_pre = false;
                } else {
                    block_break(&mut out);
                    fence = if tag.contains("```") { "````" } else { "~~~" };
                    out.push_str(fence);
                    out.push('\n');
                    in_pre = true;
                }
            }
            "code" => {
                if in_pre {
                    // pre 里第一个 code 只是容器
                } else if closing {
                    out.push('`');
                } else {
                    out.push('`');
                }
            }
            "strong" | "b" => {
                if table.is_none() {
                    out.push_str("**");
                }
            }
            "em" | "i" => {
                if table.is_none() {
                    out.push('*');
                }
            }
            "del" | "s" | "strike" => {
                if table.is_none() {
                    out.push_str("~~");
                }
            }
            "a" => {
                if table.is_none() {
                    if closing {
                        if let Some((start, href)) = links.pop() {
                            let text = out[start..].trim().to_string();
                            out.truncate(start);
                            if text.is_empty() {
                                // 纯锚点没有文字，直接丢掉
                            } else if href.is_empty() || href.starts_with('#') || href.starts_with("javascript:") {
                                out.push_str(&text);
                            } else {
                                out.push('[');
                                out.push_str(&text);
                                out.push_str("](");
                                out.push_str(&sanitize_url(&href));
                                out.push(')');
                            }
                        }
                    } else {
                        let href = attr(tag, "href").unwrap_or_default();
                        links.push((out.len(), trim_url(&decode_entities(&href))));
                    }
                }
            }
            "img" => {
                let src = attr(tag, "src")
                    .or_else(|| attr(tag, "data-src"))
                    .or_else(|| attr(tag, "data-original"))
                    .unwrap_or_default();
                let alt = attr(tag, "alt").unwrap_or_default();
                if table.is_some() {
                    if let Some(t) = table.as_mut() {
                        if t.in_cell && !alt.is_empty() {
                            t.cur.push_str(&alt);
                        }
                    }
                    continue;
                }
                let src = trim_url(&decode_entities(&src));
                if src.is_empty()
                    || src.starts_with("cid:")
                    || src.starts_with("javascript:")
                    || src.starts_with("blob:")
                {
                    continue;
                }
                block_break(&mut out);
                out.push_str("![");
                out.push_str(&alt.replace(['[', ']'], ""));
                out.push_str("](");
                out.push_str(&sanitize_url(&src));
                out.push_str(")\n\n");
            }
            "hr" => {
                block_break(&mut out);
                out.push_str("---\n\n");
            }
            _ => {
                if self_closing {
                    continue;
                }
            }
        }
    }

    if in_pre {
        out.push('\n');
        out.push_str(fence);
        warnings.push("代码块没有闭合，已自动补齐".to_string());
    }

    let mut md = normalize_markdown(&out);
    // 公众号常见的尾部招揽语，单独出现时删掉
    md = drop_trailing_boilerplate(&md);
    (md, inner_title)
}

#[derive(Default)]
struct Table {
    rows: Vec<Vec<String>>,
    cur: String,
    in_cell: bool,
}

impl Table {
    fn start_row(&mut self) {
        self.rows.push(Vec::new());
    }
    fn end_row(&mut self) {
        if self.in_cell {
            self.end_cell();
        }
    }
    fn start_cell(&mut self) {
        if self.in_cell {
            self.end_cell();
        }
        self.in_cell = true;
        self.cur.clear();
    }
    fn end_cell(&mut self) {
        if !self.in_cell {
            return;
        }
        let cell = collapse_ws(&self.cur).replace('|', "\\|");
        if let Some(row) = self.rows.last_mut() {
            row.push(cell);
        }
        self.in_cell = false;
        self.cur.clear();
    }
}

fn emit_table(out: &mut String, mut table: Table) {
    if table.in_cell {
        table.end_cell();
    }
    table.rows.retain(|r| !r.is_empty());
    if table.rows.is_empty() {
        return;
    }
    let cols = table.rows.iter().map(|r| r.len()).max().unwrap_or(0).min(12);
    if cols == 0 {
        return;
    }
    block_break(out);
    for (idx, row) in table.rows.iter().enumerate() {
        out.push('|');
        for c in 0..cols {
            out.push(' ');
            out.push_str(row.get(c).map(|s| s.as_str()).unwrap_or(""));
            out.push_str(" |");
        }
        out.push('\n');
        if idx == 0 {
            out.push('|');
            for _ in 0..cols {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
    }
    out.push('\n');
}

fn parse_tag(tag: &str) -> (String, bool, bool) {
    let inner = tag.trim_start_matches('<').trim_end_matches('>');
    let closing = inner.trim_start().starts_with('/');
    let body = inner.trim_start_matches('/').trim_start();
    let name: String = body
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == ':' || *c == '-')
        .collect::<String>()
        .to_ascii_lowercase();
    (name, closing, inner.trim_end().ends_with('/'))
}

fn find_tag_end(s: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (idx, ch) in s.char_indices().skip(1) {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                } else if ch == '>' {
                    return Some(idx);
                }
            }
        }
    }
    None
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let bytes = tag.as_bytes();
    let mut i = 1usize;
    // 跳过标签名
    while i < lower.len() && (lower.as_bytes()[i].is_ascii_alphanumeric() || lower.as_bytes()[i] == b':' || lower.as_bytes()[i] == b'-') {
        i += 1;
    }
    while i < lower.len() {
        while i < lower.len() && lower.as_bytes()[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= lower.len() || lower.as_bytes()[i] == b'>' || lower.as_bytes()[i] == b'/' {
            break;
        }
        let key_start = i;
        while i < lower.len()
            && !lower.as_bytes()[i].is_ascii_whitespace()
            && lower.as_bytes()[i] != b'='
            && lower.as_bytes()[i] != b'>'
        {
            i += 1;
        }
        let key = &lower[key_start..i];
        while i < lower.len() && lower.as_bytes()[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= lower.len() || lower.as_bytes()[i] != b'=' {
            continue;
        }
        i += 1;
        while i < lower.len() && lower.as_bytes()[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= lower.len() {
            break;
        }
        let (value, next) = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && bytes[j] != q {
                j += 1;
            }
            (&tag[start..j.min(tag.len())], (j + 1).min(bytes.len()))
        } else {
            let start = i;
            let mut j = start;
            while j < bytes.len() && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' {
                j += 1;
            }
            (&tag[start..j], j)
        };
        if key == name {
            return Some(value.to_string());
        }
        i = next;
    }
    None
}

fn push_text(out: &mut String, text: &str) {
    let decoded = decode_entities(text);
    let mut prev_space = out.is_empty() || out.ends_with([' ', '\n']);
    for ch in decoded.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
}

fn block_break(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
    if out.is_empty() {
        return;
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.ends_with("\n\n") {
        out.push('\n');
    }
}

fn line_start(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn strip_comments(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        match rest[start + 4..].find("-->") {
            Some(end) => rest = &rest[start + 4 + end + 3..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// 大小写不敏感的字节查找，`needle` 必须是 ASCII 小写。
///
/// 存在的理由：同一段逻辑写成「每次循环把剩余全文 to_ascii_lowercase() 再 find」
/// 是 O(N²) 的**分配**放大 —— 一份 10MB、含上千个 `<script>` 的 HTML，
/// 会一路产生几十 GB 临时字符串，导入时直接把机器拖进 OOM。
/// 这里只读不复制，按字节比较，外层的搜索起点又只前进，整体是线性的。
fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return Some(0);
    }
    if h.len() < n.len() {
        return None;
    }
    let last = h.len() - n.len();
    let mut i = 0;
    while i <= last {
        if h[i].eq_ignore_ascii_case(&n[0])
            && h[i..i + n.len()]
                .iter()
                .zip(n)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn strip_block(html: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}");
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    loop {
        let Some(start) = find_ci(rest, &open) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let Some(gt) = after.find('>') else {
            break;
        };
        if after[..gt].trim_end().ends_with('/') {
            rest = &rest[start + gt + 1..];
            continue;
        }
        match find_ci(&rest[start..], &close) {
            Some(cend) => match rest[start + cend..].find('>') {
                Some(gend) => rest = &rest[start + cend + gend + 1..],
                None => break,
            },
            None => break,
        }
    }
    out
}

fn extract_tag_text(html: &str, tag: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let start = lower.find(&open)?;
    let gt = lower[start..].find('>')?;
    let body_start = start + gt + 1;
    let end = lower[body_start..].find(&close)?;
    Some(html[body_start..body_start + end].to_string())
}

fn meta_content(html: &str, name: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(pos) = lower[from..].find("<meta") {
        let start = from + pos;
        let end = lower[start..].find('>')?;
        let tag = &html[start..=start + end];
        let key = attr(tag, "name").or_else(|| attr(tag, "property")).unwrap_or_default();
        if key.eq_ignore_ascii_case(name) {
            return attr(tag, "content");
        }
        from = start + end + 1;
        if from >= lower.len() {
            break;
        }
    }
    None
}

/* --------------------------- 纯文本转 MD --------------------------- */

fn text_to_markdown(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::with_capacity(text.len() + 64);
    let mut i = 0usize;

    // 第一行当标题时先跳过
    if let Some((title, consume)) = guess_title(lines.as_slice()) {
        out.push_str("# ");
        out.push_str(&title);
        out.push_str("\n\n");
        i = consume;
    }

    let mut prev_blank = true;
    while i < lines.len() {
        let raw = lines[i].trim_end();
        let line = raw.trim_start_matches([' ', '\t']).trim_end();
        i += 1;
        if line.is_empty() {
            if !prev_blank {
                out.push('\n');
                prev_blank = true;
            }
            continue;
        }
        if is_markdown_block(line) {
            out.push_str(line);
            out.push('\n');
            prev_blank = false;
            continue;
        }
        let bullet = line
            .strip_prefix('•')
            .or_else(|| line.strip_prefix('·'))
            .or_else(|| line.strip_prefix('◦'))
            .or_else(|| line.strip_prefix('▪'))
            .or_else(|| line.strip_prefix('－'))
            .or_else(|| line.strip_prefix('-'))
            .or_else(|| line.strip_prefix('*'));
        if let Some(rest) = bullet {
            if !rest.trim().is_empty() {
                out.push_str("- ");
                out.push_str(rest.trim());
                out.push('\n');
                prev_blank = false;
                continue;
            }
        }
        if let Some((_, rest)) = split_ordered(line) {
            out.push_str("1. ");
            out.push_str(rest);
            out.push('\n');
            prev_blank = false;
            continue;
        }
        out.push_str(line);
        out.push('\n');
        prev_blank = false;
    }
    out
}

fn is_ordered(line: &str) -> bool {
    split_ordered(line).is_some()
}

fn split_ordered(line: &str) -> Option<(u32, &str)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() && i < 3 {
        i += 1;
    }
    if i == 0 || i >= bytes.len() {
        return None;
    }
    let sep = line[i..].chars().next()?;
    if !matches!(sep, '.' | '、' | ')' | '）') {
        return None;
    }
    let n: u32 = line[..i].parse().ok()?;
    let rest = line[i + sep.len_utf8()..].trim_start();
    if rest.is_empty() {
        return None;
    }
    Some((n, rest))
}

fn is_markdown_block(line: &str) -> bool {
    line.starts_with('#')
        || line.starts_with("```")
        || line.starts_with("~~~")
        || line.starts_with("> ")
        || line.starts_with("| ")
        || line == "---"
        || line == "***"
}

fn is_list_line(line: &str) -> bool {
    let l = line.trim_start();
    l.starts_with("- ") || l.starts_with("* ") || is_ordered(l)
}

fn guess_title_from_text(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    guess_title(&lines).map(|(t, _)| t).unwrap_or_default()
}

fn guess_title(lines: &[&str]) -> Option<(String, usize)> {
    for (idx, raw) in lines.iter().enumerate().take(6) {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('#') {
            let t = line.trim_start_matches('#').trim();
            if !t.is_empty() && t.chars().count() <= 80 {
                return Some((t.to_string(), idx + 1));
            }
        }
        if line.chars().count() > 80 {
            return None;
        }
        if line.ends_with(['。', '！', '？', '.', '!', '?', '，', ',', '；', ';', '：', ':']) {
            return None;
        }
        if line.starts_with(['-', '*', '>', '|', '•', '·']) || is_ordered(line) {
            return None;
        }
        // 至少要有两行，且下一非空行存在，才敢把第一行当标题
        let next = lines.iter().skip(idx + 1).find(|l| !l.trim().is_empty());
        if next.is_none() {
            return None;
        }
        return Some((line.to_string(), idx + 1));
    }
    None
}

fn leading_heading(md: &str) -> Option<(String, usize)> {
    for line in md.lines().take(8) {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if let Some(rest) = l.strip_prefix("# ") {
            let t = rest.trim();
            if !t.is_empty() {
                return Some((t.to_string(), 0));
            }
        }
        return None;
    }
    None
}

fn strip_leading_heading(md: &str, title: &str) -> String {
    let mut lines = md.lines().peekable();
    let mut skipped_blanks = 0;
    while let Some(line) = lines.peek() {
        if line.trim().is_empty() && skipped_blanks < 3 {
            skipped_blanks += 1;
            lines.next();
            continue;
        }
        break;
    }
    if let Some(line) = lines.peek() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix('#') {
            let rest = rest.trim_start_matches('#').trim();
            if rest == title.trim() {
                lines.next();
                while let Some(l) = lines.peek() {
                    if l.trim().is_empty() {
                        lines.next();
                    } else {
                        break;
                    }
                }
                return lines.collect::<Vec<_>>().join("\n");
            }
        }
    }
    md.to_string()
}

fn demote_h1(md: &str) -> String {
    let mut out = String::with_capacity(md.len() + 16);
    for line in md.lines() {
        if let Some(rest) = line.strip_prefix("# ") {
            out.push_str("## ");
            out.push_str(rest);
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/* --------------------------- 归一化 --------------------------- */

#[derive(PartialEq, Eq, Clone, Copy)]
enum Kind {
    Text,
    Heading,
    Fence,
    Quote,
    List,
    Table,
    Hr,
}

fn classify(line: &str) -> Kind {
    let l = line.trim_start();
    if l.starts_with('#') {
        Kind::Heading
    } else if l.starts_with("```") || l.starts_with("~~~") {
        Kind::Fence
    } else if l.starts_with('>') {
        Kind::Quote
    } else if l.starts_with("| ") || l.starts_with('|') {
        Kind::Table
    } else if is_list_line(l) {
        Kind::List
    } else if l == "---" || l == "***" || l == "___" {
        Kind::Hr
    } else {
        Kind::Text
    }
}

fn need_blank(prev: Kind, next: Kind) -> bool {
    match (prev, next) {
        (Kind::Text, Kind::Text) => false,
        (Kind::List, Kind::List) | (Kind::Quote, Kind::Quote) | (Kind::Table, Kind::Table) => false,
        _ => true,
    }
}

pub fn normalize_markdown(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 64);
    let mut prev: Option<Kind> = None;
    let mut blank_run = 0usize;
    let mut in_fence = false;

    for raw in input.lines() {
        let line = raw.trim_end_matches([' ', '\t']);
        let fence_line = line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~");

        // 代码块内部原样保留，不做空行折叠，也不动中文空格
        if in_fence {
            out.push_str(raw);
            out.push('\n');
            if fence_line {
                in_fence = false;
                prev = Some(Kind::Fence);
            }
            continue;
        }

        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !out.is_empty() {
                out.push('\n');
            }
            prev = None;
            continue;
        }
        blank_run = 0;

        let kind = if fence_line { Kind::Fence } else { classify(line) };
        if let Some(p) = prev {
            if need_blank(p, kind) && !out.ends_with("\n\n") {
                out.push('\n');
            }
        }
        out.push_str(&collapse_cjk_spaces(line));
        if raw.ends_with("  ") {
            out.push_str("  ");
        }
        out.push('\n');
        prev = Some(kind);
        if fence_line {
            in_fence = true;
        }
    }

    if in_fence {
        out.push_str("~~~\n");
    }

    let mut final_out = out.trim_end().to_string();
    final_out.push('\n');
    final_out
}

/// 去掉中文之间因 HTML 换行折叠产生的多余半角空格
fn collapse_cjk_spaces(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == ' ' && i > 0 && i + 1 < chars.len() {
            let prev_c = chars[i - 1];
            let next_c = chars[i + 1];
            if is_cjk(prev_c) && is_cjk(next_c) {
                i += 1;
                continue;
            }
            if matches!(
                next_c,
                '，' | '。' | '！' | '？' | '；' | '：' | '、' | '）' | '》' | '」' | '』' | '】' | '…'
            ) {
                i += 1;
                continue;
            }
            if matches!(prev_c, '(' | '（' | '《' | '「' | '『' | '【') {
                i += 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0x3000..=0x303F | 0xFF00..=0xFFEF)
}

fn drop_trailing_boilerplate(md: &str) -> String {
    const NOISE: [&str; 10] = [
        "点个在看",
        "点个赞",
        "长按识别二维码",
        "扫码关注",
        "关注我们",
        "阅读原文",
        "预览时标签不可点",
        "微信扫一扫",
        "分享收藏点赞在看",
        "写下你的留言",
    ];
    let mut lines: Vec<&str> = md.lines().collect();
    while let Some(last) = lines.last() {
        let t = last.trim();
        if t.is_empty() {
            lines.pop();
            continue;
        }
        if t.chars().count() <= 20 && NOISE.iter().any(|n| t.contains(n)) {
            lines.pop();
            continue;
        }
        break;
    }
    lines.join("\n")
}

/* --------------------------- 其他工具 --------------------------- */

fn take_trailing_tags(md: &str) -> (String, Vec<String>) {
    let mut lines: Vec<&str> = md.lines().collect();
    let mut tags = Vec::new();
    for _ in 0..3 {
        let Some(last) = lines.last() else { break };
        let t = last.trim();
        if t.is_empty() {
            lines.pop();
            continue;
        }
        let lower = t.to_ascii_lowercase();
        let rest = if let Some(r) = lower.strip_prefix("标签：") {
            Some(&t[t.len() - r.len()..])
        } else if let Some(r) = lower.strip_prefix("标签:") {
            Some(&t[t.len() - r.len()..])
        } else if let Some(r) = lower.strip_prefix("tags:") {
            Some(&t[t.len() - r.len()..])
        } else {
            None
        };
        if let Some(rest) = rest {
            tags = split_tags(rest);
            lines.pop();
        }
        break;
    }
    (lines.join("\n"), tags)
}

fn split_tags(raw: &str) -> Vec<String> {
    raw.split([',', '，', ';', '；', '|', '/', '#'])
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && s.chars().count() <= 24)
        .take(12)
        .map(|s| s.to_string())
        .collect()
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max).collect();
    format!("{cut}…")
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn trim_url(raw: &str) -> String {
    raw.trim().trim_matches(['"', '\'', '<', '>']).replace(' ', "%20")
}

fn sanitize_url(raw: &str) -> String {
    let compact: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .replace(' ', "%20");
    let lower = compact.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("data:text/html")
        || lower.starts_with("file:")
    {
        return String::new();
    }
    compact.replace('(', "%28").replace(')', "%29")
}

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let end = after.find(';').filter(|e| *e <= 10);
        if let Some(end) = end {
            let name = &after[1..end];
            if let Some(ch) = named_entity(name) {
                out.push(ch);
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

fn named_entity(name: &str) -> Option<char> {
    let lower = name.to_ascii_lowercase();
    if let Some(num) = lower.strip_prefix("#x").or_else(|| lower.strip_prefix("#X")) {
        return u32::from_str_radix(num, 16).ok().and_then(char::from_u32);
    }
    if let Some(num) = lower.strip_prefix('#') {
        return num.parse::<u32>().ok().and_then(char::from_u32);
    }
    Some(match lower.as_str() {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "mdash" => '—',
        "ndash" => '–',
        "hellip" => '…',
        "ldquo" => '“',
        "rdquo" => '”',
        "lsquo" => '‘',
        "rsquo" => '’',
        "middot" => '·',
        "bull" => '•',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "times" => '×',
        "divide" => '÷',
        "laquo" => '«',
        "raquo" => '»',
        "ensp" => ' ',
        "emsp" => ' ',
        "thinsp" => ' ',
        _ => return None,
    })
}

/* ---------------------- 内联 base64 图片 ---------------------- */

/// 把 `data:image/...;base64,...` 抽出来，正文里留下 `__OP_IMG_n__` 占位符。
/// 返回的图片由调用方落盘，再把占位符替换成 /uploads 路径。
pub fn extract_inline_images(input: &str, max_total: usize) -> (String, Vec<InlineImage>, Vec<String>) {
    let mut out = String::with_capacity(input.len());
    let mut images = Vec::new();
    let mut warnings = Vec::new();
    let mut rest = input;
    let mut total = 0usize;

    loop {
        // 只做不复制的大小写无关查找：这里每处理一张图就把 rest 往后推，
        // 旧写法在循环里对剩余全文 to_ascii_lowercase()，图片多时是 O(N²) 分配。
        let Some(pos) = find_ci(rest, "data:image/") else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let Some(marker) = after.find(";base64,") else {
            out.push_str(after);
            break;
        };
        let mime = &after[5..marker];
        let data_start = marker + 8;
        let data = &after[data_start..];
        let end = data
            .find(|c: char| c == '"' || c == '\'' || c == ')' || c == '>' || c.is_whitespace())
            .unwrap_or(data.len());
        let b64 = &data[..end];
        let mime_clean = mime.split(';').next().unwrap_or("image/png").trim().to_ascii_lowercase();

        match decode_base64(b64) {
            Some(bytes) if bytes.len() >= 32 => {
                let sniffed = crate::media::sniff(&bytes);
                match sniffed {
                    Some((ext, real)) if real.starts_with("image/") && bytes.len() <= 8 * 1024 * 1024 => {
                        if total + bytes.len() > max_total {
                            warnings.push("内联图片总量超过上限，剩余图片已跳过".to_string());
                            out.push_str("__OP_IMG_SKIPPED__");
                        } else {
                            total += bytes.len();
                            out.push_str(&format!("__OP_IMG_{}__", images.len()));
                            images.push(InlineImage { mime: real, ext, bytes });
                        }
                    }
                    _ => {
                        warnings.push(format!("跳过了一段伪装成图片的 {mime_clean} 数据"));
                        out.push_str("__OP_IMG_SKIPPED__");
                    }
                }
            }
            _ => {
                warnings.push("有一段内联图片无法解码，已移除".to_string());
                out.push_str("__OP_IMG_SKIPPED__");
            }
        }
        rest = &data[end..];
    }

    (out, images, warnings)
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits = 0u8;
    for b in input.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b'\n' | b'\r' | b' ' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

pub fn short_hash(bytes: &[u8]) -> String {
    // FNV-1a，够用来给文件名去重
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes.iter().step_by(7) {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{:06x}", (h & 0xffffff) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_basic_html() {
        let html = "<h2>小节</h2><p>这是<strong>加粗</strong>与<a href=\"/x\">链接</a>。</p><ul><li>一</li><li>二</li></ul>";
        let a = analyze(html);
        assert!(a.markdown.contains("## 小节"), "{}", a.markdown);
        assert!(a.markdown.contains("**加粗**"), "{}", a.markdown);
        assert!(a.markdown.contains("[链接](/x)"), "{}", a.markdown);
        assert!(a.markdown.contains("- 一"), "{}", a.markdown);
    }

    #[test]
    fn strips_scripts_and_event_handlers() {
        let html = "<p onclick=\"alert(1)\">正文</p><script>alert(1)</script><iframe src=\"x\"></iframe>";
        let a = analyze(html);
        assert!(!a.markdown.contains("alert"));
        assert!(!a.markdown.contains("iframe"));
        assert!(a.markdown.contains("正文"));
    }

    #[test]
    fn bare_title_tag_never_becomes_a_paragraph() {
        // 公众号 / 网页片段常带裸 <title>，不能当成正文第一段
        let same = "<title>同一标题</title><h1>同一标题</h1><p>正文。</p>";
        let a = analyze(same);
        assert_eq!(a.title, "同一标题");
        assert_eq!(a.markdown.matches("同一标题").count(), 0, "{}", a.markdown);
        assert!(a.markdown.starts_with("正文。"));

        let diff = "<title>页面标题</title><h1>正文大标题</h1><p>正文。</p>";
        let b = analyze(diff);
        assert_eq!(b.title, "页面标题");
        assert!(!b.markdown.contains("页面标题"), "{}", b.markdown);
        assert!(b.markdown.contains("正文大标题"));
    }

    #[test]
    fn picks_title_and_paragraphs_from_plain_text() {
        let text = "我的标题\n\n第一段。\n第二段。\n\n- 列表项\n";
        let a = analyze(text);
        assert_eq!(a.title, "我的标题");
        assert!(a.markdown.contains("第一段。"));
        assert!(a.markdown.contains("- 列表项"));
        assert!(!a.markdown.contains("# 我的标题"));
    }

    #[test]
    fn normalizes_chinese_spacing() {
        let text = "中文 之间 的 空格 。\n";
        let a = analyze(text);
        assert!(a.markdown.contains("中文之间的空格。"), "{}", a.markdown);
    }

    #[test]
    fn keeps_code_block_content() {
        let html = "<pre><code>let a = 1;\n  let b = 2;</code></pre>";
        let a = analyze(html);
        assert!(a.markdown.contains("let a = 1;"));
        assert!(a.markdown.contains("  let b = 2;"));
    }

    #[test]
    fn recognises_markdown_and_demotes_h1() {
        let md = "# 标题\n\n## 小节\n\n正文";
        let a = analyze(md);
        assert_eq!(a.title, "标题");
        assert!(!a.markdown.contains("# 标题"));
        assert!(a.markdown.contains("## 小节"));
    }

    #[test]
    fn extracts_inline_image() {
        // 1x1 PNG
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let html = format!("<p>图</p><img src=\"data:image/png;base64,{png}\">");
        let (stripped, images, _) = extract_inline_images(&html, 10 * 1024 * 1024);
        assert_eq!(images.len(), 1);
        assert!(stripped.contains("__OP_IMG_0__"));
        assert!(images[0].bytes.starts_with(&[0x89, b'P', b'N', b'G']));
    }

    #[test]
    fn table_to_markdown() {
        let html = "<table><tr><th>甲</th><th>乙</th></tr><tr><td>1</td><td>2</td></tr></table>";
        let a = analyze(html);
        assert!(a.markdown.contains("| 甲 | 乙 |"), "{}", a.markdown);
        assert!(a.markdown.contains("| --- | --- |"), "{}", a.markdown);
    }
}
