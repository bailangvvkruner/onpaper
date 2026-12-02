//! 一键迁移：识别并导入其他博客系统的备份。
//!
//! 支持：
//! - 纸上自己的 JSON / Markdown ZIP
//! - Halo 1.x JSON、Halo 2.x 导出包
//! - Hugo（`content/**/*.md`，YAML 或 TOML frontmatter）
//! - Hexo（`source/_posts/*.md`）、Jekyll（`_posts/*.md`）
//! - Ghost JSON 导出
//! - WordPress WXR（`.xml`）
//! - RSS 2.0 / Atom 订阅文件
//! - 单个 Markdown / HTML / 纯文本文件
//!
//! ZIP 里的图片会一起搬到 `uploads/`，正文里的相对路径会被重写成新地址。
//! 所有条目名都经过白名单清洗，压缩包内的 `../` 不会落到磁盘上。

use std::collections::HashMap;
use std::path::Path;

use anyhow::{anyhow, Result};
use serde_json::Value;

use crate::archive;
use crate::backup;
use crate::media::{self, MediaIndex, MediaMeta};
use crate::model::*;
use crate::smart;
use crate::util;

pub struct MediaFile {
    pub key: String,
    pub bytes: Vec<u8>,
    pub mime: String,
    pub ext: String,
}

pub struct Bundle {
    pub source: String,
    pub posts: Vec<Post>,
    pub settings: Option<Settings>,
    pub warnings: Vec<String>,
    pub media: Vec<MediaFile>,
}

impl Bundle {
    fn new(source: &str) -> Self {
        Self {
            source: source.to_string(),
            posts: Vec::new(),
            settings: None,
            warnings: Vec::new(),
            media: Vec::new(),
        }
    }
}

const MAX_MEDIA_FILE: usize = 20 * 1024 * 1024;
const MAX_MEDIA_TOTAL: usize = 150 * 1024 * 1024;
const MAX_MEDIA_COUNT: usize = 300;

/* ----------------------------- 入口 ----------------------------- */

pub fn import_bytes(filename: &str, bytes: &[u8]) -> Result<Bundle> {
    if bytes.is_empty() {
        return Err(anyhow!("文件是空的"));
    }
    let lower = filename.to_ascii_lowercase();
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).trim_start().to_ascii_lowercase();

    if bytes.starts_with(b"PK\x03\x04") || lower.ends_with(".zip") {
        return import_zip(bytes);
    }
    if lower.ends_with(".json") || bytes.first() == Some(&b'{') || bytes.first() == Some(&b'[') {
        return import_json(bytes);
    }
    if lower.ends_with(".xml") || head.starts_with("<?xml") || head.starts_with("<rss") || head.starts_with("<feed") {
        return import_xml(&String::from_utf8_lossy(bytes));
    }
    if lower.ends_with(".html") || lower.ends_with(".htm") || head.starts_with("<!doctype html") || head.starts_with("<html") {
        return import_html(&String::from_utf8_lossy(bytes), filename);
    }
    if lower.ends_with(".md") || lower.ends_with(".markdown") {
        return import_markdown(&String::from_utf8_lossy(bytes), filename);
    }
    if lower.ends_with(".txt") {
        return import_text(&String::from_utf8_lossy(bytes), filename);
    }
    Err(anyhow!("认不出这个文件格式，支持 ZIP / JSON / XML / Markdown / HTML / TXT"))
}

/* ----------------------------- ZIP ----------------------------- */

fn import_zip(bytes: &[u8]) -> Result<Bundle> {
    let files = archive::zip_read(bytes)?;
    let names: Vec<String> = files.iter().map(|(k, _)| k.to_ascii_lowercase()).collect();
    let source = if names.iter().any(|n| n.ends_with("config.toml") || n.ends_with("hugo.toml") || n.ends_with("config.yaml")) {
        "Hugo"
    } else if names.iter().any(|n| n.contains("source/_posts/")) {
        "Hexo"
    } else if names.iter().any(|n| n.contains("_posts/")) {
        "Jekyll"
    } else if names.iter().any(|n| n.contains("site.json") || n.starts_with("posts/")) {
        "纸上"
    } else if names.iter().any(|n| n.starts_with("post/") || n.contains("/post/")) {
        "Halo"
    } else {
        "Markdown 压缩包"
    };

    let mut bundle = Bundle::new(source);
    let mut total_media = 0usize;
    let mut media_count = 0usize;

    for (key, content) in &files {
        let lower = key.to_ascii_lowercase();
        if lower.ends_with("site.json") {
            if let Ok(settings) = serde_json::from_slice::<Settings>(content) {
                bundle.settings = Some(settings);
            }
            continue;
        }
        if is_markdown_key(&lower) {
            if !should_import_md(key, content) {
                continue;
            }
            let text = String::from_utf8_lossy(content);
            match backup::from_markdown(&text, key) {
                Ok(mut post) => {
                    if prepare_post(&mut post, key) {
                        bundle.posts.push(post);
                    }
                }
                Err(err) => bundle.warnings.push(format!("{key}：{err}")),
            }
            continue;
        }
        // 媒体文件
        if lower.contains("node_modules/") || lower.contains(".git/") || lower.contains("themes/") {
            continue;
        }
        if media_count >= MAX_MEDIA_COUNT || content.len() > MAX_MEDIA_FILE {
            continue;
        }
        if let Some((ext, mime)) = media::sniff(content) {
            if !(mime.starts_with("image/") || mime.starts_with("video/")) {
                continue;
            }
            if total_media + content.len() > MAX_MEDIA_TOTAL {
                bundle.warnings.push("压缩包内媒体总量超过 150MB，多余文件已跳过".to_string());
                break;
            }
            total_media += content.len();
            media_count += 1;
            bundle.media.push(MediaFile {
                key: key.clone(),
                bytes: content.clone(),
                mime: mime.to_string(),
                ext: ext.to_string(),
            });
        }
    }

    if bundle.posts.is_empty() {
        return Err(anyhow!("压缩包里没有找到可导入的文章"));
    }
    Ok(bundle)
}

fn is_markdown_key(lower: &str) -> bool {
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

fn should_import_md(key: &str, content: &[u8]) -> bool {
    let lower = key.to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    if matches!(base, "readme.md" | "changelog.md" | "license.md" | "contributing.md" | "code_of_conduct.md") {
        return false;
    }
    if lower.contains("node_modules/")
        || lower.contains(".git/")
        || lower.contains("themes/")
        || lower.contains("archetypes/")
        || lower.contains("templates/")
    {
        return false;
    }
    let text = String::from_utf8_lossy(&content[..content.len().min(4096)]);
    if text.trim_start().starts_with("---") || text.trim_start().starts_with("+++") {
        return true;
    }
    lower.starts_with("content/")
        || lower.contains("/content/")
        || lower.starts_with("posts/")
        || lower.starts_with("pages/")
        || lower.starts_with("drafts/")
        || lower.contains("_posts/")
        || lower.starts_with("source/")
        || lower.starts_with("post/")
}

/* ----------------------------- JSON ----------------------------- */

fn import_json(bytes: &[u8]) -> Result<Bundle> {
    let value: Value = serde_json::from_slice(bytes).map_err(|e| anyhow!("JSON 解析失败：{e}"))?;

    if value.get("format").and_then(|v| v.as_str()) == Some(backup::FORMAT) {
        let backup: backup::Backup =
            serde_json::from_value(value).map_err(|e| anyhow!("备份结构不完整：{e}"))?;
        let mut bundle = Bundle::new("纸上");
        bundle.posts = backup.posts;
        bundle.settings = Some(backup.site);
        if bundle.posts.is_empty() {
            return Err(anyhow!("备份里没有文章"));
        }
        return Ok(bundle);
    }

    let is_ghost = value.get("db").is_some();
    let items = find_posts_array(&value, 0).ok_or_else(|| anyhow!("这个 JSON 里没有找到文章列表"))?;
    let source = if is_ghost {
        "Ghost"
    } else if items.iter().any(|i| i.get("originalContent").is_some() || i.get("createTime").is_some()) {
        "Halo"
    } else {
        "JSON 备份"
    };

    let mut bundle = Bundle::new(source);
    for item in items {
        match post_from_json(item) {
            Some(mut post) => {
                let key = format!("{source}/{}", post.slug);
                if prepare_post(&mut post, &key) {
                    bundle.posts.push(post);
                }
            }
            None => bundle.warnings.push("跳过一条缺少标题或正文的记录".to_string()),
        }
    }
    if bundle.posts.is_empty() {
        return Err(anyhow!("JSON 里没有可导入的文章"));
    }
    Ok(bundle)
}

fn find_posts_array<'a>(value: &'a Value, depth: usize) -> Option<&'a Vec<Value>> {
    if depth > 5 {
        return None;
    }
    if let Some(obj) = value.as_object() {
        for key in ["posts", "contents", "articles", "entries", "items"] {
            if let Some(arr) = obj.get(key).and_then(|v| v.as_array()) {
                if !arr.is_empty() && arr.iter().any(|v| v.is_object()) {
                    return Some(arr);
                }
            }
        }
        for key in ["data", "db", "result", "payload", "backup"] {
            if let Some(next) = obj.get(key) {
                if let Some(found) = find_posts_array(next, depth + 1) {
                    return Some(found);
                }
            }
        }
    }
    if let Some(arr) = value.as_array() {
        for item in arr {
            if let Some(found) = find_posts_array(item, depth + 1) {
                return Some(found);
            }
        }
    }
    None
}

fn post_from_json(item: &Value) -> Option<Post> {
    let title = jstr(item, &["title", "name", "postTitle", "displayName"])
        .map(|s| strip_tags(&s))
        .unwrap_or_default();
    let content = jstr(item, &["originalContent", "original_content", "markdown", "content", "html", "text", "body"])
        .unwrap_or_default();
    if title.trim().is_empty() && content.trim().is_empty() {
        return None;
    }

    let slug = jstr(item, &["slug", "alias", "url", "path", "uri"]).unwrap_or_default();
    let date = ["createTime", "createdAt", "created_at", "create_time", "published_at", "publishedAt", "publishTime", "date"]
        .iter()
        .find_map(|k| item.get(*k))
        .and_then(json_date)
        .unwrap_or_else(util::now_secs);
    let updated = ["updateTime", "updatedAt", "updated_at", "update_time", "modified"]
        .iter()
        .find_map(|k| item.get(*k))
        .and_then(json_date)
        .unwrap_or(date);

    let status = if let Some(s) = jstr(item, &["status", "state"]) {
        match s.trim().to_ascii_lowercase().as_str() {
            "draft" | "hidden" | "private" | "unpublished" | "0" => STATUS_DRAFT,
            _ => STATUS_PUBLISHED,
        }
    } else if item.get("draft").and_then(|v| v.as_bool()) == Some(true)
        || item.get("published").and_then(|v| v.as_bool()) == Some(false)
    {
        STATUS_DRAFT
    } else {
        STATUS_PUBLISHED
    };

    let kind = match jstr(item, &["type", "kind", "layout"]).unwrap_or_default().to_ascii_lowercase().as_str() {
        "page" | "pages" | "single" => KIND_PAGE,
        _ => KIND_POST,
    };

    let tags = jtags(item.get("tags"))
        .into_iter()
        .chain(jtags(item.get("categories")))
        .collect::<Vec<_>>();
    let tags = dedupe_tags(tags);

    Some(Post {
        id: crate::store::new_id(),
        slug: slug_of(&slug),
        title: title.trim().to_string(),
        excerpt: jstr(item, &["excerpt", "summary", "description", "seo_description"])
            .map(|s| strip_tags(&s))
            .unwrap_or_default(),
        content,
        tags,
        status: status.to_string(),
        kind: kind.to_string(),
        created_at: date,
        updated_at: updated,
        published_at: if status == STATUS_PUBLISHED { date } else { 0 },
        views: 0,
        lead: String::new(),
    })
}

fn jstr(value: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = value.get(*key).and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

fn json_date(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        return Some(if n > 10_000_000_000 { n / 1000 } else { n });
    }
    if let Some(f) = value.as_f64() {
        let n = f as i64;
        return Some(if n > 10_000_000_000 { n / 1000 } else { n });
    }
    value.as_str().and_then(backup::parse_date)
}

fn jtags(value: Option<&Value>) -> Vec<String> {
    let Some(value) = value else { return vec![] };
    if let Some(s) = value.as_str() {
        return s.split([',', '，', ';', '|']).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
    }
    let Some(arr) = value.as_array() else { return vec![] };
    arr.iter()
        .filter_map(|v| {
            if let Some(s) = v.as_str() {
                Some(s.trim().to_string())
            } else {
                jstr(v, &["name", "displayName", "slug", "title"]).map(|s| s.trim().to_string())
            }
        })
        .filter(|t| !t.is_empty() && t.chars().count() <= 24)
        .collect()
}

fn dedupe_tags(tags: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tag in tags {
        if !out.iter().any(|t| t == &tag) {
            out.push(tag);
        }
    }
    out.truncate(12);
    out
}

/* ----------------------------- XML ----------------------------- */

fn import_xml(xml: &str) -> Result<Bundle> {
    let lower = xml.to_ascii_lowercase();
    let is_wxr = lower.contains("wp:post_type") || lower.contains("wordpress");
    let tag = if lower.contains("<item") { "item" } else { "entry" };
    let items = split_elements(xml, tag);
    if items.is_empty() {
        return Err(anyhow!("XML 里没有找到 item 或 entry"));
    }
    let source = if is_wxr {
        "WordPress"
    } else if tag == "entry" {
        "Atom"
    } else {
        "RSS"
    };
    let mut bundle = Bundle::new(source);

    for item in &items {
        if is_wxr {
            let post_type = element_text(item, "wp:post_type").unwrap_or_default();
            if matches!(post_type.trim(), "attachment" | "nav_menu_item" | "revision") {
                continue;
            }
        }
        let title = element_text(item, "title").map(|s| strip_tags(&s)).unwrap_or_default();
        let content = element_text(item, "content:encoded")
            .or_else(|| element_text(item, "content"))
            .or_else(|| element_text(item, "description"))
            .unwrap_or_default();
        if title.trim().is_empty() && content.trim().is_empty() {
            continue;
        }
        let slug_raw = element_text(item, "wp:post_name")
            .or_else(|| element_text(item, "link"))
            .or_else(|| element_attr(item, "link", "href"))
            .unwrap_or_default();
        let date_raw = element_text(item, "wp:post_date")
            .or_else(|| element_text(item, "pubDate"))
            .or_else(|| element_text(item, "published"))
            .or_else(|| element_text(item, "updated"))
            .unwrap_or_default();
        let status_raw = element_text(item, "wp:status").unwrap_or_default().to_ascii_lowercase();
        let status = match status_raw.as_str() {
            "draft" | "pending" | "private" | "future" => STATUS_DRAFT,
            _ => STATUS_PUBLISHED,
        };
        let kind = if element_text(item, "wp:post_type").as_deref() == Some("page") {
            KIND_PAGE
        } else {
            KIND_POST
        };
        let tags = xml_categories(item);
        let mut post = Post {
            id: crate::store::new_id(),
            slug: slug_of(&slug_raw),
            title: title.trim().to_string(),
            excerpt: element_text(item, "excerpt:encoded")
                .map(|s| strip_tags(&s))
                .unwrap_or_default(),
            content,
            tags,
            status: status.to_string(),
            kind: kind.to_string(),
            created_at: backup::parse_date(&date_raw).unwrap_or_else(util::now_secs),
            updated_at: backup::parse_date(&date_raw).unwrap_or_else(util::now_secs),
            published_at: 0,
            views: 0,
            lead: String::new(),
        };
        if post.status == STATUS_PUBLISHED {
            post.published_at = post.created_at;
        }
        if prepare_post(&mut post, &slug_raw) {
            bundle.posts.push(post);
        }
    }

    if bundle.posts.is_empty() {
        return Err(anyhow!("XML 里没有可导入的文章"));
    }
    Ok(bundle)
}

fn split_elements(xml: &str, tag: &str) -> Vec<String> {
    let lower = xml.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(pos) = lower[from..].find(&open) {
        let start = from + pos;
        let after = &lower[start..];
        let next = after.as_bytes().get(open.len()).copied().unwrap_or(b'>');
        if !(next == b'>' || next == b' ' || next == b'\n' || next == b'\r' || next == b'\t' || next == b'/') {
            from = start + open.len();
            continue;
        }
        if lower[start..].find('>').is_none() {
            break;
        }
        let Some(cend) = lower[start..].find(&close) else { break };
        let end = start + cend + close.len();
        out.push(xml[start..end].to_string());
        from = end;
        if out.len() >= 5000 {
            break;
        }
    }
    out
}

fn element_text(xml: &str, tag: &str) -> Option<String> {
    let lower = xml.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut from = 0usize;
    while let Some(pos) = lower[from..].find(&open) {
        let start = from + pos;
        let next = lower.as_bytes().get(start + open.len()).copied().unwrap_or(b'>');
        if !(next == b'>' || next == b' ' || next == b'\n' || next == b'\r' || next == b'\t' || next == b'/') {
            from = start + open.len();
            continue;
        }
        let gt = lower[start..].find('>')?;
        if lower[start..start + gt].ends_with('/') {
            return None;
        }
        let body_start = start + gt + 1;
        let end = lower[body_start..].find(&close)?;
        let raw = &xml[body_start..body_start + end];
        return Some(cdata_or_text(raw));
    }
    None
}

fn element_attr(xml: &str, tag: &str, attr: &str) -> Option<String> {
    let lower = xml.to_ascii_lowercase();
    let open = format!("<{tag}");
    let start = lower.find(&open)?;
    let end = lower[start..].find('>')?;
    let element = &xml[start..=start + end];
    let key = format!("{attr}=");
    let pos = element.to_ascii_lowercase().find(&key)?;
    let after = &element[pos + key.len()..];
    let quote = after.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &after[1..];
    let end = rest.find(quote)?;
    Some(smart::decode_entities(&rest[..end]))
}

fn cdata_or_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix("<![CDATA[") {
        return inner.strip_suffix("]]>").unwrap_or(inner).to_string();
    }
    smart::decode_entities(trimmed)
}

fn xml_categories(item: &str) -> Vec<String> {
    let lower = item.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(pos) = lower[from..].find("<category") {
        let start = from + pos;
        let Some(gt) = lower[start..].find('>') else { break };
        let body_start = start + gt + 1;
        if let Some(end) = lower[body_start..].find("</category>") {
            let name = smart::decode_entities(item[body_start..body_start + end].trim());
            if !name.is_empty() && name.chars().count() <= 24 && !out.contains(&name) {
                out.push(name);
            }
            from = body_start + end + 11;
        } else {
            break;
        }
    }
    out.truncate(12);
    out
}

/* ------------------------ 单文件 Markdown / HTML ------------------------ */

fn import_markdown(text: &str, filename: &str) -> Result<Bundle> {
    let mut bundle = Bundle::new("Markdown");
    let mut post = backup::from_markdown(text, filename)?;
    if prepare_post(&mut post, filename) {
        bundle.posts.push(post);
    } else {
        return Err(anyhow!("文件里没有正文"));
    }
    Ok(bundle)
}

fn import_text(text: &str, filename: &str) -> Result<Bundle> {
    let mut bundle = Bundle::new("纯文本");
    let analysis = smart::analyze(text);
    let mut post = Post {
        id: crate::store::new_id(),
        slug: String::new(),
        title: analysis.title,
        excerpt: analysis.excerpt,
        content: analysis.markdown,
        tags: analysis.tags,
        status: STATUS_PUBLISHED.to_string(),
        kind: KIND_POST.to_string(),
        created_at: util::now_secs(),
        updated_at: util::now_secs(),
        published_at: util::now_secs(),
        views: 0,
        lead: analysis.lead,
    };
    let stem = filename.rsplit('/').next().unwrap_or(filename);
    if post.title == "未命名草稿" {
        post.title = stem.trim_end_matches(".txt").to_string();
    }
    if prepare_post(&mut post, filename) {
        bundle.posts.push(post);
    } else {
        return Err(anyhow!("文件里没有正文"));
    }
    Ok(bundle)
}

fn import_html(html: &str, filename: &str) -> Result<Bundle> {
    let mut bundle = Bundle::new("HTML");
    let analysis = smart::analyze(html);
    let stem = filename.rsplit('/').next().unwrap_or(filename);
    let mut title = analysis.title;
    if title == "未命名草稿" {
        title = stem.trim_end_matches(".html").trim_end_matches(".htm").to_string();
    }
    let mut post = Post {
        id: crate::store::new_id(),
        slug: String::new(),
        title,
        excerpt: analysis.excerpt,
        content: analysis.markdown,
        tags: analysis.tags,
        status: STATUS_PUBLISHED.to_string(),
        kind: KIND_POST.to_string(),
        created_at: util::now_secs(),
        updated_at: util::now_secs(),
        published_at: util::now_secs(),
        views: 0,
        lead: analysis.lead,
    };
    if prepare_post(&mut post, filename) {
        bundle.posts.push(post);
    } else {
        return Err(anyhow!("文件里没有正文"));
    }
    Ok(bundle)
}

/* --------------------------- 统一整理 --------------------------- */

/// 返回 false 表示这篇应跳过
fn prepare_post(post: &mut Post, key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    let stem = base
        .trim_end_matches(".md")
        .trim_end_matches(".markdown")
        .trim_end_matches(".html")
        .trim_end_matches(".htm")
        .trim_end_matches(".txt");

    // Hexo / Jekyll 的 `2024-01-02-title.md`
    let (file_date, stem_rest) = match split_date_prefix(stem) {
        Some((d, rest)) => (backup::parse_date(d), rest),
        None => (None, stem),
    };

    if post.title == "未命名" || post.title.is_empty() || post.title == stem {
        let candidate = if base == "_index.md" || base == "index.md" {
            key.trim_end_matches(base)
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_string()
        } else {
            stem_rest.replace(['-', '_'], " ")
        };
        if !candidate.trim().is_empty() {
            post.title = candidate.trim().to_string();
        }
    }

    if post.slug.is_empty() {
        post.slug = stem_rest.to_string();
    }
    if post.slug.len() > 200 {
        post.slug.truncate(200);
    }

    if let Some(date) = file_date {
        // frontmatter 没有日期时，文件名里的日期更可信
        if (post.created_at - util::now_secs()).abs() < 86_400 * 2 {
            post.created_at = date;
            post.updated_at = date;
            if post.status == STATUS_PUBLISHED {
                post.published_at = date;
            }
        }
    }

    if base == "_index.md" {
        post.kind = KIND_PAGE.to_string();
    }

    if smart::is_html(&post.content) {
        post.content = smart::html_to_md(&post.content);
    }
    post.content = smart::normalize_markdown(&post.content);
    post.content = drop_hugo_shortcodes(&post.content);

    if post.content.trim().is_empty() {
        return false;
    }
    if post.title.trim().is_empty() {
        post.title = "未命名".to_string();
    }
    if post.excerpt.trim().is_empty() {
        let plain = crate::markdown::plain_text(&post.content);
        post.excerpt = crate::markdown::excerpt_from(&plain, 90);
    }
    true
}

fn split_date_prefix(stem: &str) -> Option<(&str, &str)> {
    if stem.len() < 12 {
        return None;
    }
    let bytes = stem.as_bytes();
    if bytes[4] == b'-' && bytes[7] == b'-' {
        let date = &stem[..10];
        if chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok() {
            let rest = stem[10..].trim_start_matches(['-', '_', ' ']);
            if !rest.is_empty() {
                return Some((date, rest));
            }
        }
    }
    None
}

/// Hugo 的 `{{< figure >}}` 之类短代码直接留着会变成乱码，降级成普通文本
fn drop_hugo_shortcodes(md: &str) -> String {
    if !md.contains("{{<") && !md.contains("{{%") {
        return md.to_string();
    }
    let mut out = String::with_capacity(md.len());
    let mut rest = md;
    while let Some(pos) = rest.find("{{") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let closer = if after.starts_with("{{<") { ">}}" } else { "%}}" };
        match after.find(closer) {
            Some(end) => rest = &after[end + 3..],
            None => {
                rest = after;
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

fn strip_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn slug_of(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    // 完整 URL 取最后一段
    let path = raw.split(['?', '#']).next().unwrap_or(raw);
    let path = path.trim_end_matches('/');
    let last = path.rsplit('/').next().unwrap_or(path);
    let last = last
        .trim_end_matches(".html")
        .trim_end_matches(".htm")
        .trim_end_matches(".php");
    last.to_string()
}

/* --------------------------- 媒体落盘 --------------------------- */

/// 把压缩包里的图片写进 uploads，返回「原路径 → 新 URL」映射。
pub fn persist_media(files: &[MediaFile], uploads: &Path, index: &MediaIndex) -> (HashMap<String, String>, Vec<String>) {
    let mut map: HashMap<String, String> = HashMap::new();
    let mut warnings = Vec::new();
    if files.is_empty() {
        return (map, warnings);
    }
    let stamp = util::fmt_iso(util::now_secs()).replace('-', "");
    let dir_name = format!("import-{stamp}");
    let dir = uploads.join(&dir_name);
    if let Err(err) = std::fs::create_dir_all(&dir) {
        warnings.push(format!("创建媒体目录失败：{err}"));
        return (map, warnings);
    }

    let mut by_hash: HashMap<String, String> = HashMap::new();
    let mut used: HashMap<String, usize> = HashMap::new();

    for file in files {
        if file.bytes.len() > MAX_MEDIA_FILE {
            continue;
        }
        let hash = smart::short_hash(&file.bytes);
        if let Some(url) = by_hash.get(&hash) {
            add_key(&mut map, &file.key, url);
            continue;
        }
        let stem = ascii_stem(&file.key);
        let base = format!("{stem}-{hash}");
        let count = used.entry(base.clone()).or_insert(0);
        *count += 1;
        let name = if *count == 1 {
            format!("{base}.{}", file.ext)
        } else {
            format!("{base}-{}.{}", *count, file.ext)
        };
        let path = dir.join(&name);
        if let Err(err) = std::fs::write(&path, &file.bytes) {
            warnings.push(format!("写入 {} 失败：{err}", file.key));
            continue;
        }
        let rel = format!("{dir_name}/{name}");
        let url = format!("/uploads/{rel}");
        let (width, height) = if file.mime.starts_with("image/") {
            media::probe_image(&file.bytes).unwrap_or((0, 0))
        } else {
            (0, 0)
        };
        index.insert(MediaMeta {
            path: rel,
            size: file.bytes.len() as u64,
            mime: file.mime.clone(),
            width,
            height,
            created: util::now_secs(),
        });
        by_hash.insert(hash, url.clone());
        add_key(&mut map, &file.key, &url);
    }

    // 只有不重名的 basename 才作为兜底键，避免 A/a.png 抢同一个地址
    let mut basenames: HashMap<String, Option<String>> = HashMap::new();
    for (key, url) in &map {
        if let Some(base) = key.rsplit('/').next() {
            match basenames.get(base) {
                None => {
                    basenames.insert(base.to_string(), Some(url.clone()));
                }
                Some(Some(existing)) if existing != url => {
                    basenames.insert(base.to_string(), None);
                }
                _ => {}
            }
        }
    }
    for (base, resolved) in basenames {
        if let Some(url) = resolved {
            map.entry(base).or_insert(url);
        }
    }

    (map, warnings)
}

fn add_key(map: &mut HashMap<String, String>, raw: &str, url: &str) {
    let key = normalize_key(raw);
    if key.is_empty() {
        return;
    }
    map.insert(key.clone(), url.to_string());
    for root in ["static/", "public/", "content/", "source/", "uploads/", "assets/", "images/", "img/", "media/", "files/"] {
        if let Some(rest) = key.strip_prefix(root) {
            map.entry(rest.to_string()).or_insert_with(|| url.to_string());
        }
    }
    if let Some((_, rest)) = key.split_once("/static/") {
        map.entry(rest.to_string()).or_insert_with(|| url.to_string());
    }
}

fn normalize_key(raw: &str) -> String {
    let raw = raw.replace('\\', "/");
    let raw = raw.split(['?', '#']).next().unwrap_or(&raw);
    let decoded = percent_encoding::percent_decode_str(raw).decode_utf8_lossy().to_string();
    decoded
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

fn ascii_stem(key: &str) -> String {
    let base = key.rsplit('/').next().unwrap_or("file");
    let stem = base.rsplit_once('.').map(|(s, _)| s).unwrap_or(base);
    let mut out: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' })
        .collect();
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    let out = out.trim_matches(['-', '_']).to_string();
    if out.is_empty() {
        "media".to_string()
    } else {
        out.chars().take(48).collect()
    }
}

/// 把正文里指向压缩包内图片的路径换成 /uploads 地址
pub fn rewrite_media_links(posts: &mut [Post], map: &HashMap<String, String>) {
    if map.is_empty() {
        return;
    }
    for post in posts {
        post.content = rewrite_urls(&post.content, map);
    }
}

fn rewrite_urls(md: &str, map: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(md.len() + 64);
    let mut i = 0usize;
    while let Some(pos) = md[i..].find("](") {
        let open = i + pos;
        out.push_str(&md[i..open + 2]);
        let dest_start = open + 2;
        let rest = &md[dest_start..];
        let end = rest.find(')').unwrap_or(rest.len());
        let dest = &rest[..end];
        out.push_str(&rewrite_one(dest, map));
        if end < rest.len() {
            out.push(')');
        }
        i = dest_start + end + 1;
        if i > md.len() {
            break;
        }
    }
    if i < md.len() {
        out.push_str(&md[i..]);
    }

    // 少数正文里还留着原始 <img src="...">
    let mut second = String::with_capacity(out.len());
    let mut i = 0usize;
    while let Some(pos) = out[i..].find("src=\"") {
        let start = i + pos;
        second.push_str(&out[i..start + 5]);
        let rest = &out[start + 5..];
        let end = rest.find('"').unwrap_or(rest.len());
        second.push_str(&rewrite_one(&rest[..end], map));
        if end < rest.len() {
            second.push('"');
        }
        i = start + 5 + end + 1;
        if i > out.len() {
            break;
        }
    }
    if i < out.len() {
        second.push_str(&out[i..]);
    }
    second
}

fn rewrite_one(dest: &str, map: &HashMap<String, String>) -> String {
    let trimmed = dest.trim();
    let (url, suffix) = if trimmed.starts_with('<') {
        match trimmed.find('>') {
            Some(end) => (&trimmed[1..end], &trimmed[end + 1..]),
            None => return dest.to_string(),
        }
    } else {
        match trimmed.find(char::is_whitespace) {
            Some(end) => (&trimmed[..end], &trimmed[end..]),
            None => (trimmed, ""),
        }
    };
    if url.is_empty() || url.starts_with('/') || url.starts_with("http://") || url.starts_with("https://") || url.starts_with("data:") {
        return dest.to_string();
    }
    let key = normalize_key(url);
    let candidates = [key.clone(), url.trim_start_matches("./").to_string()];
    for candidate in &candidates {
        if let Some(mapped) = map.get(candidate) {
            return format!("{mapped}{suffix}");
        }
    }
    // `../../images/a.png` 这类相对路径逐层剥掉前缀再试
    let mut trimmed = key.as_str();
    loop {
        match trimmed.split_once('/') {
            Some((head, rest)) if head == ".." || head == "." => {
                trimmed = rest;
                if let Some(mapped) = map.get(trimmed) {
                    return format!("{mapped}{suffix}");
                }
            }
            _ => break,
        }
    }
    if let Some(base) = key.rsplit('/').next() {
        if let Some(mapped) = map.get(base) {
            return format!("{mapped}{suffix}");
        }
    }
    dest.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_halo_json() {
        let json = r##"{"posts":[{"title":"你好","originalContent":"# 正文\n\n内容","slug":"hello","createTime":"2024-01-02T03:04:05Z","status":"PUBLISHED","tags":[{"name":"随笔"}]}]}"##;
        let bundle = import_json(json.as_bytes()).unwrap();
        assert_eq!(bundle.source, "Halo");
        assert_eq!(bundle.posts.len(), 1);
        assert_eq!(bundle.posts[0].title, "你好");
        assert_eq!(bundle.posts[0].tags, vec!["随笔"]);
    }

    #[test]
    fn parses_ghost_json() {
        let json = r#"{"db":[{"data":{"posts":[{"title":"Ghost 文章","html":"<p>正文</p>","slug":"ghost-post","status":"draft","published_at":"2024-05-06T07:08:09.000Z"}]}}]}"#;
        let bundle = import_json(json.as_bytes()).unwrap();
        assert_eq!(bundle.source, "Ghost");
        assert_eq!(bundle.posts[0].status, STATUS_DRAFT);
        assert!(bundle.posts[0].content.contains("正文"));
    }

    #[test]
    fn parses_wordpress_wxr() {
        let xml = r#"<?xml version="1.0"?><rss><channel>
        <item><title><![CDATA[老文章]]></title><wp:post_name>old-post</wp:post_name>
        <wp:post_date>2023-02-03 04:05:06</wp:post_date><wp:status>publish</wp:status>
        <wp:post_type>post</wp:post_type><content:encoded><![CDATA[<p>正文<strong>加粗</strong></p><script>alert(1)</script>]]></content:encoded>
        <category domain="post_tag" nicename="tag">标签甲</category></item>
        <item><title>附件</title><wp:post_type>attachment</wp:post_type></item>
        </channel></rss>"#;
        let bundle = import_xml(xml).unwrap();
        assert_eq!(bundle.source, "WordPress");
        assert_eq!(bundle.posts.len(), 1);
        assert_eq!(bundle.posts[0].title, "老文章");
        assert!(bundle.posts[0].content.contains("**加粗**"));
        assert!(!bundle.posts[0].content.contains("alert"));
        assert_eq!(bundle.posts[0].tags, vec!["标签甲"]);
    }

    #[test]
    fn parses_rss() {
        let xml = r#"<rss><channel><item><title>RSS 文章</title><link>https://example.com/p/rss-post</link><description>摘要</description><pubDate>Wed, 02 Oct 2024 13:00:00 GMT</pubDate></item></channel></rss>"#;
        let bundle = import_xml(xml).unwrap();
        assert_eq!(bundle.source, "RSS");
        assert_eq!(bundle.posts[0].slug, "rss-post");
    }

    #[test]
    fn rewrites_media_urls() {
        let mut map = HashMap::new();
        map.insert("images/a.png".to_string(), "/uploads/import-1/a-abc.png".to_string());
        let posts = vec![Post {
            id: "1".into(), slug: "x".into(), title: "x".into(), excerpt: String::new(),
            content: "![图](../images/a.png)\n\n<img src=\"./images/a.png\">".into(),
            tags: vec![], status: STATUS_PUBLISHED.into(), kind: KIND_POST.into(),
            created_at: 0, updated_at: 0, published_at: 0, views: 0, lead: String::new(),
        }];
        let mut posts = posts;
        rewrite_media_links(&mut posts, &map);
        assert!(posts[0].content.contains("/uploads/import-1/a-abc.png"));
        assert_eq!(posts[0].content.matches("/uploads/import-1/a-abc.png").count(), 2);
    }

    #[test]
    fn media_paths_are_sanitized() {
        assert_eq!(ascii_stem("../../etc/passwd.png"), "passwd");
        assert_eq!(ascii_stem("中文 图片.png"), "media");
        assert_eq!(normalize_key("./a/../b.png"), "a/../b.png");
    }
}
