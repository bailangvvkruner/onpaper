//! HTML 白名单过滤器。
//!
//! Markdown 渲染时 pulldown-cmark 会原样透传内联 HTML，导入外部文章时更是不可信。
//! 这里做一次线性扫描：只保留白名单标签与属性，丢掉事件处理器、`javascript:` 协议、
//! 内联脚本与样式、以及所有未知标签，但保留标签内部的文字。
//!
//! 设计取向是「宁可少显示，也不执行」：未知标签整对丢弃，`style` 属性一律丢弃。

/// 允许输出的标签
const TAGS: &[&str] = &[
    "a", "abbr", "b", "bdi", "bdo", "blockquote", "br", "caption", "cite", "code", "col",
    "colgroup", "dd", "del", "details", "dfn", "div", "dl", "dt", "em", "figcaption", "figure",
    "h1", "h2", "h3", "h4", "h5", "h6", "hr", "i", "img", "input", "ins", "kbd", "li", "mark",
    "ol", "p", "picture", "pre", "q", "rp", "rt", "ruby", "s", "samp", "small", "source", "span",
    "strong", "sub", "summary", "sup", "table", "tbody", "td", "tfoot", "th", "thead", "time",
    "tr", "u", "ul", "var", "video", "audio", "track", "wbr",
];

/// 空元素：没有闭合标签
const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// 内容需要整段跳过的标签（脚本、样式等）
const RAW_TEXT: &[&str] = &["script", "style", "textarea", "title", "xmp", "iframe", "noscript"];

/// 即使白名单里没有，也在源头拦掉这些「换个标签就能变成脚本/外链」的属性。
/// 白名单是主防线，这里是纵深防御：以后往 TAGS 里加标签时不会顺手把洞带进来。
const DENY_ATTRS: &[&str] = &[
    "srcdoc",
    "formaction",
    "action",
    "xlink:href",
    "background",
    "dynsrc",
    "lowsrc",
    "ping",
    "manifest",
];

fn tag_allowed(name: &str) -> bool {
    TAGS.contains(&name)
}

fn attr_allowed(tag: &str, attr: &str) -> bool {
    if attr.is_empty() {
        return false;
    }
    if DENY_ATTRS.contains(&attr) {
        return false;
    }
    // 事件处理器一律拒绝
    if attr.starts_with("on") {
        return false;
    }
    if attr == "style" {
        return false;
    }
    let global = matches!(
        attr,
        "class" | "id" | "title" | "lang" | "dir" | "role" | "tabindex" | "hidden" | "translate"
    ) || attr.starts_with("aria-")
        || attr.starts_with("data-");
    if global {
        return true;
    }
    match tag {
        "a" => matches!(attr, "href" | "name" | "rel" | "target" | "download" | "hreflang"),
        "img" => matches!(
            attr,
            "src" | "alt" | "width" | "height" | "loading" | "decoding" | "srcset" | "sizes"
                | "fetchpriority" | "referrerpolicy"
        ),
        "video" | "audio" => matches!(
            attr,
            "src" | "controls" | "poster" | "preload" | "loop" | "muted" | "playsinline"
                | "autoplay" | "width" | "height" | "crossorigin"
        ),
        "source" => matches!(attr, "src" | "srcset" | "type" | "media" | "sizes"),
        "track" => matches!(attr, "src" | "kind" | "srclang" | "label" | "default"),
        "td" | "th" => matches!(attr, "colspan" | "rowspan" | "scope" | "align" | "valign"),
        "ol" => matches!(attr, "start" | "reversed" | "type"),
        "ul" => matches!(attr, "type"),
        "input" => matches!(attr, "type" | "checked" | "disabled"),
        "time" => matches!(attr, "datetime"),
        "details" => matches!(attr, "open"),
        "blockquote" | "q" | "del" | "ins" => matches!(attr, "cite"),
        "col" | "colgroup" => matches!(attr, "span"),
        _ => false,
    }
}

/// 解码 HTML 字符实体。
///
/// 这是 URL 校验的前置步骤，不是锦上添花：`<a href="&#106;avascript:alert(1)">`
/// 里的 `&#106;` 会被浏览器还原成 `j`，只看原始字符串的协议白名单会被直接绕过。
/// `&colon;`、`&Tab;` 同理。这里只解数字实体与少数与 URL 相关的命名实体，
/// 其它命名实体原样保留（不影响判定）。
fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'&' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'&' {
                i += 1;
            }
            out.push_str(&input[start..i]);
            continue;
        }

        let rest = &input[i..];
        let mut consumed = 0usize;
        let mut decoded: Option<char> = None;

        if let Some(after) = rest.strip_prefix("&#") {
            let (digits, radix) = match after.strip_prefix(['x', 'X']) {
                Some(hex) => (hex, 16u32),
                None => (after, 10u32),
            };
            let mut digits_len = 0usize;
            let mut value: u32 = 0;
            let mut overflow = false;
            for ch in digits.chars() {
                let Some(d) = ch.to_digit(radix) else { break };
                value = value.saturating_mul(radix).saturating_add(d);
                digits_len += ch.len_utf8();
                if value > 0x10FFFF {
                    overflow = true;
                    break;
                }
            }
            if digits_len > 0 && !overflow {
                // `&#` + 可选 `x` + 数字 + 可选 `;`
                let head = if radix == 16 { 3 } else { 2 };
                let semi = digits[digits_len..].starts_with(';');
                consumed = head + digits_len + usize::from(semi);
                decoded = char::from_u32(value);
            }
        } else if let Some(after) = rest.strip_prefix('&') {
            let end = after
                .find(|c: char| !c.is_ascii_alphanumeric())
                .unwrap_or(after.len());
            if end > 0 {
                let semi = after[end..].starts_with(';');
                let mapped = match after[..end].to_ascii_lowercase().as_str() {
                    "colon" => Some(':'),
                    "tab" => Some('\t'),
                    "newline" => Some('\n'),
                    "sol" => Some('/'),
                    "bsol" => Some('\\'),
                    "lpar" => Some('('),
                    "rpar" => Some(')'),
                    "num" => Some('#'),
                    "period" => Some('.'),
                    "comma" => Some(','),
                    "plus" => Some('+'),
                    "equals" => Some('='),
                    "quest" => Some('?'),
                    "excl" => Some('!'),
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some('\u{a0}'),
                    _ => None,
                };
                if let Some(ch) = mapped {
                    consumed = 1 + end + usize::from(semi);
                    decoded = Some(ch);
                }
            }
        }

        match decoded {
            Some(ch) if consumed > 0 => {
                out.push(ch);
                i += consumed;
            }
            _ => {
                out.push('&');
                i += 1;
            }
        }
    }
    out
}

/// 链接与资源地址校验：拒绝脚本协议与可执行的数据协议
fn url_allowed(tag: &str, attr: &str, value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() {
        return false;
    }
    // 先还原实体，再去掉控制字符与空白，最后才看协议
    let decoded = decode_entities(v);
    let compact: String = decoded
        .chars()
        .filter(|c| !c.is_control() && !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();

    if compact.starts_with("javascript:")
        || compact.starts_with("vbscript:")
        || compact.starts_with("livescript:")
        || compact.starts_with("mocha:")
    {
        return false;
    }
    if compact.starts_with("data:") {
        // 只允许图片标签内联位图，其余 data: 一律拒绝
        // （data:text/html 就是一张免登录的钓鱼页，data:image/svg+xml 能带脚本）
        let image_ctx = matches!(tag, "img" | "source") && attr.starts_with("src");
        if image_ctx
            && (compact.starts_with("data:image/png")
                || compact.starts_with("data:image/jpeg")
                || compact.starts_with("data:image/jpg")
                || compact.starts_with("data:image/gif")
                || compact.starts_with("data:image/webp")
                || compact.starts_with("data:image/avif"))
        {
            return true;
        }
        return false;
    }
    true
}

/// `srcset` 是逗号分隔的候选列表（`a.png 1x, b.png 2x`），
/// 只校验整串开头的协议会被第二个候选绕过，这里逐个候选校。
fn srcset_allowed(tag: &str, value: &str) -> bool {
    value
        .split(',')
        .map(str::trim)
        .filter(|candidate| !candidate.is_empty())
        .all(|candidate| {
            let url = candidate.split_whitespace().next().unwrap_or("");
            url_allowed(tag, "src", url)
        })
}

fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut quote = 0u8;
    let mut j = start;
    while j < bytes.len() {
        let b = bytes[j];
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b'>' {
            return Some(j);
        }
        j += 1;
    }
    None
}

struct Attr {
    name: String,
    value: Option<String>,
}

fn parse_attrs(body: &str) -> (String, Vec<Attr>) {
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let name_start = i;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
        i += 1;
    }
    let name = body[name_start..i].to_ascii_lowercase();
    let mut attrs = Vec::new();

    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
            && bytes[i] != b'>'
        {
            i += 1;
        }
        let attr_name = body[start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = None;
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let vstart = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                value = Some(body[vstart..i.min(bytes.len())].to_string());
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let vstart = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                value = Some(body[vstart..i].to_string());
            }
        }
        if !attr_name.is_empty() {
            attrs.push(Attr { name: attr_name, value });
        }
    }
    (name, attrs)
}

fn escape_attr(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn emit(name: &str, attrs: &[Attr]) -> String {
    // target 关键字大小写不敏感，`_BLANK` 一样会开新窗口
    let has_blank_target = attrs.iter().any(|a| {
        a.name == "target"
            && a.value
                .as_deref()
                .map(|v| v.trim().eq_ignore_ascii_case("_blank"))
                .unwrap_or(false)
    });
    // 新窗口时自己接管 rel：保留用户写的 nofollow/ugc，但 noopener/noreferrer
    // 必须由我们补上，且只能出现一次——重复 rel 里浏览器只认第一个，
    // 用户先写 rel="opener" 就能把防护顶掉。
    let user_rel = attrs
        .iter()
        .find(|a| a.name == "rel")
        .and_then(|a| a.value.as_deref())
        .map(|v| {
            v.split_whitespace()
                .filter(|token| {
                    !token.eq_ignore_ascii_case("noopener")
                        && !token.eq_ignore_ascii_case("noreferrer")
                        && !token.eq_ignore_ascii_case("opener")
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();

    let mut out = String::with_capacity(32);
    out.push('<');
    out.push_str(name);
    for attr in attrs {
        if attr.name == "rel" && has_blank_target {
            continue;
        }
        out.push(' ');
        out.push_str(&attr.name);
        if let Some(value) = &attr.value {
            out.push_str("=\"");
            out.push_str(&escape_attr(value));
            out.push('"');
        }
    }
    if has_blank_target {
        if user_rel.is_empty() {
            out.push_str(" rel=\"noopener noreferrer\"");
        } else {
            out.push_str(" rel=\"");
            out.push_str(&escape_attr(&user_rel));
            out.push_str(" noopener noreferrer\"");
        }
    }
    if VOID.contains(&name) {
        out.push_str(" />");
    } else {
        out.push('>');
    }
    out
}

fn find_raw_end(bytes: &[u8], from: usize, name: &str) -> usize {
    let needle = format!("</{name}");
    let lower: String = String::from_utf8_lossy(&bytes[from..]).to_ascii_lowercase();
    match lower.find(&needle) {
        Some(pos) => {
            let abs = from + pos;
            match find_tag_end(bytes, abs) {
                Some(end) => end + 1,
                None => bytes.len(),
            }
        }
        None => bytes.len(),
    }
}

/// 过滤不可信 HTML，返回安全片段
pub fn sanitize(input: &str) -> String {
    if !input.contains('<') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len() + 16);
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'<' {
                i += 1;
            }
            out.push_str(&input[start..i]);
            continue;
        }
        let rest = &input[i..];
        if rest.starts_with("<!--") {
            i = match rest[4..].find("-->") {
                Some(pos) => i + 4 + pos + 3,
                None => bytes.len(),
            };
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            i = match rest.find('>') {
                Some(pos) => i + pos + 1,
                None => bytes.len(),
            };
            continue;
        }

        let end = match find_tag_end(bytes, i + 1) {
            Some(end) => end,
            None => {
                // 没有闭合的 '<' 当普通文本处理
                out.push_str("&lt;");
                i += 1;
                continue;
            }
        };
        let inner = &input[i + 1..end];
        let closing = inner.starts_with('/');
        let body = if closing { &inner[1..] } else { inner };
        let (name, attrs) = parse_attrs(body);

        if closing {
            if tag_allowed(&name) && !VOID.contains(&name.as_str()) {
                out.push_str("</");
                out.push_str(&name);
                out.push('>');
            }
            i = end + 1;
            continue;
        }

        // 脚本、样式、iframe 等：整段丢弃（含标签本身与内部内容）
        if RAW_TEXT.contains(&name.as_str()) {
            i = find_raw_end(bytes, end + 1, &name);
            continue;
        }

        if !tag_allowed(&name) {
            // 未知标签：丢弃标签本身，保留内部文字
            i = end + 1;
            continue;
        }

        let filtered: Vec<Attr> = attrs
            .into_iter()
            .filter(|attr| attr_allowed(&name, &attr.name))
            .filter(|attr| match &attr.value {
                Some(v) => {
                    if attr.name == "srcset" {
                        return srcset_allowed(&name, v);
                    }
                    let is_url = matches!(
                        attr.name.as_str(),
                        "href" | "src" | "poster" | "srcset" | "cite" | "data" | "action"
                    );
                    !is_url || url_allowed(&name, &attr.name, v)
                }
                None => true,
            })
            .collect();

        out.push_str(&emit(&name, &filtered));
        i = end + 1;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::sanitize;

    #[test]
    fn drops_scripts() {
        let out = sanitize("<p>hi</p><script>alert(1)</script><b>ok</b>");
        assert!(!out.contains("script"));
        assert!(out.contains("<p>hi</p>"));
        assert!(out.contains("<b>ok</b>"));
    }

    #[test]
    fn drops_event_handlers() {
        let out = sanitize("<img src=\"/a.png\" onerror=\"alert(1)\">");
        assert!(!out.contains("onerror"));
        assert!(out.contains("src=\"/a.png\""));
    }

    #[test]
    fn blocks_javascript_urls() {
        let out = sanitize("<a href=\"java\tscript:alert(1)\">x</a>");
        assert!(!out.contains("javascript"));
        assert!(out.contains("<a>x</a>"));
    }

    #[test]
    fn keeps_video() {
        let out = sanitize("<video src=\"/v.mp4\" controls playsinline></video>");
        assert!(out.contains("controls"));
        assert!(out.contains("playsinline"));
    }

    #[test]
    fn blocks_entity_encoded_javascript() {
        // 十进制实体
        let out = sanitize(r#"<a href="&#106;avascript:alert(1)">x</a>"#);
        assert!(!out.contains("javascript"), "十进制实体绕过: {out}");
        // 十六进制实体
        let out = sanitize(r#"<a href="&#x6a;avascript:alert(1)">x</a>"#);
        assert!(!out.contains("javascript"), "十六进制实体绕过: {out}");
        // 每个字符都编码
        let out = sanitize(
            r#"<a href="&#106;&#97;&#118;&#97;&#115;&#99;&#114;&#105;&#112;&#116;&#58;alert(1)">x</a>"#,
        );
        assert!(!out.contains("javascript"), "全编码绕过: {out}");
        // 命名实体
        let out = sanitize(r#"<a href="javascript&colon;alert(1)">x</a>"#);
        assert!(!out.contains("javascript"), "命名实体绕过: {out}");
        // Tab 实体拆词
        let out = sanitize(r#"<a href="jav&Tab;ascript:alert(1)">x</a>"#);
        assert!(!out.contains("ascript"), "Tab 实体绕过: {out}");
    }

    #[test]
    fn blocks_data_urls_outside_images() {
        let out = sanitize(r#"<a href="data:text/html,<script>alert(1)</script>">x</a>"#);
        assert!(!out.contains("data:"), "data:text/html 应被拒绝: {out}");
        let out = sanitize(r#"<img src="data:image/svg+xml;base64,PHN2Zz4=">"#);
        assert!(!out.contains("svg"), "SVG data URL 应被拒绝: {out}");
        let out = sanitize(r#"<img src="data:image/png;base64,iVBORw0KGgo=">"#);
        assert!(out.contains("data:image/png"), "PNG data URL 应保留: {out}");
    }

    #[test]
    fn entity_edge_cases_do_not_panic() {
        for payload in [
            "&#", "&#x", "&#9999999999;", "&;", "&#xZZ;", "&&#x41;",
            "<a href=\"&#x110000;x\">x</a>", "<a href=\"&colon\">x</a>",
        ] {
            let _ = sanitize(payload);
        }
    }

    #[test]
    fn blank_target_keeps_a_single_rel() {
        // 用户先写 rel="opener" 不能顶掉我们补的 noopener
        let out = sanitize(r#"<a href="/x" target="_blank" rel="opener">x</a>"#);
        assert_eq!(out.matches("rel=").count(), 1, "rel 只能出现一次: {out}");
        assert!(out.contains("noopener"), "{out}");
        assert!(!out.contains("opener\""), "opener 必须被剔除: {out}");

        // 大小写变体同样是开新窗口
        let out = sanitize(r#"<a href="/x" target="_BLANK">x</a>"#);
        assert!(out.contains("rel=\"noopener noreferrer\""), "{out}");

        // 用户自己的 nofollow 保留
        let out = sanitize(r#"<a href="/x" target="_blank" rel="nofollow">x</a>"#);
        assert!(out.contains("nofollow") && out.contains("noopener"), "{out}");
    }

    #[test]
    fn srcset_is_checked_candidate_by_candidate() {
        let out = sanitize(r#"<img src="/a.png" srcset="/a.png 1x, javascript:alert(1) 2x">"#);
        assert!(!out.contains("javascript"), "第二个候选绕过了: {out}");
        let out = sanitize(r#"<img src="/a.png" srcset="/a.png 1x, /b.png 2x">"#);
        assert!(out.contains("srcset"), "正常 srcset 应保留: {out}");
    }

    #[test]
    fn dangerous_attributes_stay_out() {
        for payload in [
            r#"<a href="/x" formaction="javascript:alert(1)">x</a>"#,
            r#"<img src="/a.png" dynsrc="javascript:alert(1)">"#,
            r#"<a href="/x" ping="https://evil.com/track">x</a>"#,
        ] {
            let out = sanitize(payload);
            assert!(!out.contains("formaction"), "{out}");
            assert!(!out.contains("dynsrc"), "{out}");
            assert!(!out.contains("ping="), "{out}");
        }
    }
}
