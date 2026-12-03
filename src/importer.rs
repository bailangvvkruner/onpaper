//! 一键迁移：识别并导入其他博客系统的备份。
//!
//! 支持：
//! - 纸上自己的 JSON / Markdown ZIP
//! - Kite 项目目录的 ZIP（`kite.yaml` + `content/**/*.md`）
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
    /// 站点信息（标题 / 描述 / 语言）。只带这三个字段，其余设置沿用现有值，
    /// 免得一次导入把每页篇数、主题这些本地偏好也冲掉。
    pub meta: Option<SiteMeta>,
    pub warnings: Vec<String>,
    pub media: Vec<MediaFile>,
}

#[derive(Default, Clone)]
pub struct SiteMeta {
    pub title: Option<String>,
    pub description: Option<String>,
    pub language: Option<String>,
}

impl Bundle {
    fn new(source: &str) -> Self {
        Self {
            source: source.to_string(),
            posts: Vec::new(),
            settings: None,
            meta: None,
            warnings: Vec::new(),
            media: Vec::new(),
        }
    }
}

const MAX_MEDIA_FILE: usize = 20 * 1024 * 1024;
const MAX_MEDIA_TOTAL: usize = 150 * 1024 * 1024;
const MAX_MEDIA_COUNT: usize = 300;

/* --------------------------- 凭据过滤 --------------------------- */

/// 备份包里夹带的凭据与私钥，一律不读进内存。
///
/// 换站的包里常有一堆跟内容无关的东西：Kite 把管理员的用户名与口令摘要放在
/// `.kite/secrets/account.json`，WordPress 的 `wp-config.php` 里有数据库口令，
/// Git 仓库的 `.git/config` 里可能存着带 token 的远程地址。这些既不是文章，
/// 也不该跟着搬家 —— 迁移只搬内容，账号在新站重建。
fn is_secret_path(raw: &str) -> bool {
    let lower = raw.replace('\\', "/").to_ascii_lowercase();
    // 前后各补一个分隔符，首段目录也能被 contains 命中
    let probe = format!("/{lower}");
    let base = lower.rsplit('/').next().unwrap_or(&lower);

    const DIRS: [&str; 9] = [
        "/.git/",
        "/.kite/secrets/",
        "/.ssh/",
        "/.gnupg/",
        "/.aws/",
        "/.kube/",
        "/.docker/",
        "/secrets/",
        "/credentials/",
    ];
    if DIRS.iter().any(|dir| probe.contains(dir)) {
        return true;
    }

    const NAMES: [&str; 15] = [
        ".env",
        ".netrc",
        ".npmrc",
        ".pypirc",
        ".htpasswd",
        "id_rsa",
        "id_dsa",
        "id_ecdsa",
        "id_ed25519",
        "credentials",
        "credentials.json",
        "wp-config.php",
        "auth.json",
        "tokens.json",
        "service-account.json",
    ];
    if NAMES.contains(&base) || base.starts_with(".env.") {
        return true;
    }

    // 私钥与证书容器
    const EXTS: [&str; 8] = ["pem", "key", "p12", "pfx", "jks", "keystore", "kdbx", "ppk"];
    base.rsplit_once('.')
        .map(|(_, ext)| EXTS.contains(&ext))
        .unwrap_or(false)
}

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
    let source = if names.iter().any(|n| n.ends_with("kite.yaml") || n.ends_with("kite.yml")) {
        "Kite"
    } else if is_kite_static_site(&names) {
        // Kite 的「导出站点」：只有构建产物（`posts/<id>/index.html`），
        // 没有 kite.yaml、也没有 .md 源码。内容只能从 HTML 里捞。
        "Kite 静态导出"
    } else if names.iter().any(|n| n.ends_with("config.toml") || n.ends_with("hugo.toml") || n.ends_with("config.yaml")) {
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

    // Kite 静态导出走另一条完全不同的解析路径（HTML → Markdown）
    if source == "Kite 静态导出" {
        return import_kite_static(&files, &names);
    }

    let mut bundle = Bundle::new(source);
    let mut total_media = 0usize;
    let mut media_count = 0usize;
    let mut secrets = 0usize;

    // Kite 的项目备份：kite.yaml 记站点信息，图片常和文章同目录（page bundle）
    let mut siblings: HashMap<String, Vec<String>> = HashMap::new();
    if source == "Kite" {
        for (key, content) in &files {
            let lower = key.to_ascii_lowercase();
            if is_secret_path(&lower) {
                continue;
            }
            if lower.ends_with("kite.yaml") || lower.ends_with("kite.yml") {
                if let Some(meta) = parse_kite_site(&String::from_utf8_lossy(content)) {
                    bundle.meta = Some(meta);
                }
            } else if is_image_key(&lower) {
                let (dir, name) = lower.rsplit_once('/').unwrap_or(("", lower.as_str()));
                siblings.entry(dir.to_string()).or_default().push(name.to_string());
            }
        }
    }

    for (key, content) in &files {
        let lower = key.to_ascii_lowercase();
        // 凭据一律不读：账号、口令摘要、私钥、CI token 都不属于内容
        if is_secret_path(&lower) {
            secrets += 1;
            continue;
        }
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
            let raw = String::from_utf8_lossy(content);
            let expanded;
            let text: &str = if source == "Kite" && !siblings.is_empty() {
                expanded = expand_bundle_refs(&raw, key, &siblings);
                &expanded
            } else {
                &raw
            };
            match backup::from_markdown(text, key) {
                Ok(mut post) => {
                    // content/pages/ 是独立页面，不该混进文章列表
                    if source == "Kite" && is_kite_page(key) {
                        post.kind = KIND_PAGE.to_string();
                    }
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
        // 项目备份里的 public/ 是上一次构建的产物，图片会和源文件重复
        if source == "Kite" && lower.contains("public/") {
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

    if secrets > 0 {
        bundle.warnings.push(format!(
            "已跳过 {secrets} 个凭据 / 私钥文件：账号、口令与密钥不随内容迁移"
        ));
    }
    if bundle.posts.is_empty() {
        return Err(anyhow!(if source == "Kite" {
            "这个压缩包里没有 Kite 的文章：文章应在 content/ 目录下（.md + front matter）"
        } else {
            "压缩包里没有找到可导入的文章"
        }));
    }
    Ok(bundle)
}

fn is_image_key(lower: &str) -> bool {
    const EXTS: [&str; 9] = ["jpg", "jpeg", "png", "gif", "webp", "avif", "svg", "bmp", "ico"];
    lower
        .rsplit_once('.')
        .map(|(_, ext)| EXTS.contains(&ext))
        .unwrap_or(false)
}

/// `content/pages/...` 是独立页面；`content/posts/...` 才是文章。
fn is_kite_page(key: &str) -> bool {
    let lower = key.replace('\\', "/").to_ascii_lowercase();
    lower.starts_with("content/pages/") || lower.contains("/content/pages/")
}

/* ---------------------- Kite「导出站点」的静态包 ---------------------- */

/// 判断是不是 Kite 的静态导出包（只有 HTML，没有源码）。
///
/// 特征：存在 `posts/<id>/index.html`、且**没有** `kite.yaml` / `content/`。
/// 单看 `posts/` 会和「纸上」的 JSON 包撞车，所以必须同时确认没有源码目录。
fn is_kite_static_site(names: &[String]) -> bool {
    let has_kite_yaml = names.iter().any(|n| n.ends_with("kite.yaml") || n.ends_with("kite.yml"));
    if has_kite_yaml {
        return false;
    }
    // 有 .md 源码说明是项目备份，走原来的 Markdown 路径
    let has_sources = names.iter().any(|n| n.ends_with(".md") && n.contains("content/"));
    if has_sources {
        return false;
    }
    names.iter().any(|n| {
        let n = n.as_str();
        // Kite 不同版本把归档页放在 posts/ 或 archives/ 下，两种都要认。
        (n.starts_with("posts/") || n.starts_with("archives/")) && n.ends_with("/index.html")
    })
}

/// 从一个 Kite 静态导出包里捞出文章。
///
/// Kite 的静态页把正文完整写在 `<div class="prose-almanac">` 里，
/// 元信息（标题 / 摘要 / 时间）在 `<meta property="og:...">` 与 JSON-LD 里。
/// 图片是外链（`https://...jpg`），不需要搬运。
fn import_kite_static(files: &[(String, Vec<u8>)], _names: &[String]) -> Result<Bundle> {
    let mut bundle = Bundle::new("Kite 静态导出");
    let mut seen_urls: HashMap<String, usize> = HashMap::new();

    // 刻意不读 Kite 首页的 og:site_name：那是对方的站名，导入文章不该把
    // 自己博客的标题/描述/语言改掉（用户实测被改成对方站名，且每次重导都会再改一次）。
    // Halo / WordPress 等真正的「整站备份」仍然会带 meta，由调用方决定是否应用。

    // 搜索索引里有标题、日期和摘要，先建一张 url -> 元信息 的表。
    // 它比 HTML 里的 og: 标签更稳（后者依赖模板，前者是 Kite 自己的数据）。
    let mut index: HashMap<String, (String, String, String)> = HashMap::new();
    if let Some((_, content)) = files
        .iter()
        .find(|(k, _)| k.to_ascii_lowercase() == "plugins/search/index.json")
    {
        if let Ok(items) = serde_json::from_slice::<Vec<Value>>(content) {
            for item in items {
                let url = item.get("url").and_then(|v| v.as_str()).unwrap_or("");
                if url.is_empty() {
                    continue;
                }
                let norm = normalize_kite_url(url);
                let title = item.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let date = item.get("date").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let text = item.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string();
                index.insert(norm, (title, date, text));
            }
        }
    }

    // 遍历所有 posts/<id>/index.html 或 archives/<id>/index.html
    for (key, content) in files {
        let lower = key.to_ascii_lowercase();
        let article = (lower.starts_with("posts/") || lower.starts_with("archives/"))
            && lower.ends_with("/index.html");
        if !article {
            continue;
        }
        // 只取 <id>/index.html 这一层，跳过更深的分页
        let depth = lower.matches('/').count();
        if depth != 2 {
            continue;
        }
        let html = String::from_utf8_lossy(content);
        // Kite 的 posts/ 与 archives/ 里混着标签页、关于页等非文章页面。
        // 它们没有正文容器，属于正常的「不是文章」，静默跳过即可；
        // 以前每篇都写一条警告，用户 15 篇文章收到 19 条「没找到正文」，
        // 看起来像导入失败。只有声称是文章却解析失败才值得提醒。
        if !html.contains("class=\"prose-almanac\"") {
            continue;
        }
        let Some((title, body_html, published, modified, _author)) = extract_kite_article(&html) else {
            bundle.warnings.push(format!("{key}：正文结构异常，未导入"));
            continue;
        };
        let url = format!("/{}", lower.trim_end_matches("index.html"));
        let norm = normalize_kite_url(&url);

        let (idx_title, _idx_date, idx_text) = index
            .get(&norm)
            .cloned()
            .unwrap_or_default();

        let title = if !title.trim().is_empty() {
            title
        } else if !idx_title.trim().is_empty() {
            idx_title
        } else {
            continue;
        };

        let mut content_md = smart::html_to_md(&body_html);
        content_md = smart::normalize_markdown(&content_md);
        if content_md.trim().is_empty() {
            // 正文是空的（Kite 里可能是纯外链卡片），退回搜索索引里的纯文本
            if idx_text.trim().is_empty() {
                bundle.warnings.push(format!("{key}：正文为空，已跳过"));
                continue;
            }
            content_md = idx_text.clone();
        }

        let mut post = Post {
            id: crate::store::new_id(),
            slug: String::new(),
            title: title.trim().to_string(),
            excerpt: String::new(),
            content: content_md,
            tags: Vec::new(),
            created_at: published.unwrap_or_else(util::now_secs),
            updated_at: modified.or(published).unwrap_or_else(util::now_secs),
            published_at: published.unwrap_or(0),
            status: STATUS_PUBLISHED.to_string(),
            kind: KIND_POST.to_string(),
            views: 0,
            lead: String::new(),
        };
        if post.published_at == 0 {
            post.published_at = post.created_at;
        }
        // 摘要优先用 Kite 搜索索引里那段（它就是 og:description 的截断版），
        // 比从正文重新抠更贴近原作者写的描述。
        if post.excerpt.trim().is_empty() {
            let plain = crate::markdown::plain_text(&post.content);
            let brief = if idx_text.trim().is_empty() {
                crate::markdown::excerpt_from(&plain, 90)
            } else {
                crate::markdown::excerpt_from(&idx_text, 90)
            };
            post.excerpt = brief;
        }

        // 用 id 段做 slug 稳定；重名时后面 make_unique 会补 -2
        let id_seg = key
            .replace('\\', "/")
            .trim_end_matches("/index.html")
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_string();
        post.slug = if id_seg.is_empty() { String::new() } else { id_seg };
        // 同一个 URL 出现多次（分页副本）只保留第一次
        if seen_urls.contains_key(&norm) {
            continue;
        }
        seen_urls.insert(norm, 1);

        if prepare_post(&mut post, key) {
            bundle.posts.push(post);
        }
    }

    if bundle.posts.is_empty() {
        return Err(anyhow!(
            "这个压缩包是 Kite 的静态站点导出，但没能从 HTML 里解析出文章。\
             请确认包内有 posts/<id>/index.html"
        ));
    }
    // 按时间倒序，导入后列表顺序就是对的
    bundle.posts.sort_by(|a, b| b.sort_ts().cmp(&a.sort_ts()));
    Ok(bundle)
}

/// `/posts/019f.../` 与 `/posts/019f.../index.html` 归一成同一个键
fn normalize_kite_url(url: &str) -> String {
    let u = url.trim().trim_end_matches("index.html");
    let u = u.trim_end_matches('/');
    u.to_ascii_lowercase()
}

/// 取 `<meta property="og:xxx" content="...">` 或 `<meta name="xxx" content="...">`
fn meta_content(html: &str, key: &str) -> Option<String> {
    // 两种顺序都试：name/property 在前，或者 content 在前
    for pat in [format!("property=\"{key}\""), format!("name=\"{key}\"")] {
        if let Some(pos) = html.find(&pat) {
            let tail = &html[pos..];
            let tag_end = tail.find('>')?;
            let tag = &tail[..tag_end];
            if let Some(cpos) = tag.find("content=\"") {
                let rest = &tag[cpos + 9..];
                if let Some(end) = rest.find('"') {
                    let v = rest[..end].trim();
                    if !v.is_empty() {
                        return Some(html_unescape_light(v));
                    }
                }
            }
        }
    }
    None
}

/// 只解最常见的几个实体，够用于标题/描述
fn html_unescape_light(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#43;", "+")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .replace("&nbsp;", " ")
}

/// 从一篇 Kite 静态文章页里抽出 (标题, 正文 HTML, 发布时间, 修改时间, 作者)
fn extract_kite_article(html: &str) -> Option<(String, String, Option<i64>, Option<i64>, String)> {
    // 正文容器。注意 `class="prose-almanac"` 的位置在 `<div ` **之后**，
    // 配平扫描必须从 `<div` 本身开始，否则 depth 永远是 0、找不到结束标签。
    let class_at = html.find("class=\"prose-almanac\"")?;
    let div_open = html[..class_at].rfind("<div")?;
    let body_start = html[class_at..].find('>')? + class_at + 1;
    let body_end = match_closing_div(html, div_open)?;
    if body_end <= body_start {
        return None;
    }
    let body_html = html[body_start..body_end].to_string();

    let title = meta_content(html, "og:title")
        .or_else(|| {
            let t = html.split("<title>").nth(1)?.split("</title>").next()?;
            Some(t.split('·').next().unwrap_or(t).trim().to_string())
        })
        .unwrap_or_default();

    let published = meta_content(html, "article:published_time").and_then(|s| parse_rfc3339(&s));
    let modified = meta_content(html, "article:modified_time").and_then(|s| parse_rfc3339(&s));
    let author = meta_content(html, "author").unwrap_or_default();

    Some((title, body_html, published, modified, author))
}

/// 从 `open_at`（指向 `<div class="prose-almanac"`）开始，找到与之配平的 `</div>` 之后的位置。
///
/// **必须按字节扫描**：正文是中文，`html[i..]` 一旦落在多字节字符中间就会
/// panic（`byte index ... is not a char boundary`）。这里只用 `as_bytes()`
/// 做前缀匹配，切片只发生在确认过是 ASCII 标签的位置。
fn match_closing_div(html: &str, open_at: usize) -> Option<usize> {
    const OPEN: &[u8] = b"<div";
    const CLOSE: &[u8] = b"</div>";
    let bytes = html.as_bytes();
    let mut depth = 0i32;
    let mut i = open_at;
    while i < bytes.len() {
        if bytes[i..].starts_with(OPEN) {
            // `<div` 后面必须是空白或 `>`，避免误匹配 `<divider`
            match bytes.get(i + 4) {
                Some(&b) if b == b' ' || b == b'>' || b == b'\n' || b == b'\t' || b == b'\r' => {
                    depth += 1;
                    i += 4;
                    continue;
                }
                _ => {}
            }
        } else if bytes[i..].starts_with(CLOSE) {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
            i += CLOSE.len();
            continue;
        }
        i += 1;
    }
    None
}

/// 解析 `2026-06-27T09:45:40Z` / `...+08:00`
fn parse_rfc3339(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s.trim())
        .ok()
        .map(|d| d.timestamp())
}

/// Kite 把一篇文章和它的图片放在同一个目录，正文里只写文件名。
/// 这里把 `photo.jpg` 展开成压缩包内路径，媒体替换才认得出。
fn expand_bundle_refs(text: &str, md_key: &str, siblings: &HashMap<String, Vec<String>>) -> String {
    let key = md_key.replace('\\', "/").to_ascii_lowercase();
    let Some((dir, _)) = key.rsplit_once('/') else {
        return text.to_string();
    };
    let Some(names) = siblings.get(dir) else {
        return text.to_string();
    };
    let mut out = text.to_string();
    for name in names {
        // 只补没有目录部分的引用，带路径的原样保留
        if name.contains('/') {
            continue;
        }
        for lead in ["](", "src=\"", "src='"] {
            for prefix in ["", "./"] {
                let from = format!("{lead}{prefix}{name}");
                if !out.contains(&from) {
                    continue;
                }
                let to = format!("{lead}{dir}/{name}");
                out = out.replace(&from, &to);
            }
        }
    }
    out
}

/// 只认 `site:` 段下的 title / description / language，注释与别的段一概不碰。
fn parse_kite_site(text: &str) -> Option<SiteMeta> {
    let mut meta = SiteMeta::default();
    let mut in_site = false;
    for raw in text.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('-') {
            continue;
        }
        let indent = line.len() - trimmed.len();
        if indent == 0 {
            in_site = trimmed.starts_with("site:") && trimmed.len() <= 5;
            continue;
        }
        if !in_site {
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let value = value.trim().trim_matches(['"', '\'']).trim();
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "title" => meta.title = Some(value.to_string()),
            "description" => meta.description = Some(value.to_string()),
            "language" => {
                let lang = value.to_ascii_lowercase();
                meta.language = Some(if lang.starts_with("zh") { "zh-CN".to_string() } else { "en".to_string() });
            }
            _ => {}
        }
    }
    if meta.title.is_none() && meta.description.is_none() && meta.language.is_none() {
        None
    } else {
        Some(meta)
    }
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
    if is_secret_path(&lower)
        || lower.contains("node_modules/")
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
    let items = split_elements(xml, &lower, tag);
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
        // 每篇只小写一次，后面所有取标签都复用这一份。
        // 以前 element_text 每次调用都重来一遍，一篇 5KB 的 item 要被
        // 小写化十几次 —— 万篇导出光这一项就是几百 MB 的无谓分配。
        let item_lower = item.to_ascii_lowercase();
        if is_wxr {
            let post_type = element_text(item, &item_lower, "wp:post_type").unwrap_or_default();
            if matches!(post_type.trim(), "attachment" | "nav_menu_item" | "revision") {
                continue;
            }
        }
        let title = element_text(item, &item_lower, "title").map(|s| strip_tags(&s)).unwrap_or_default();
        let content = element_text(item, &item_lower, "content:encoded")
            .or_else(|| element_text(item, &item_lower, "content"))
            .or_else(|| element_text(item, &item_lower, "description"))
            .unwrap_or_default();
        if title.trim().is_empty() && content.trim().is_empty() {
            continue;
        }
        let slug_raw = element_text(item, &item_lower, "wp:post_name")
            .or_else(|| element_text(item, &item_lower, "link"))
            .or_else(|| element_attr(item, &item_lower, "link", "href"))
            .unwrap_or_default();
        let date_raw = element_text(item, &item_lower, "wp:post_date")
            .or_else(|| element_text(item, &item_lower, "pubDate"))
            .or_else(|| element_text(item, &item_lower, "published"))
            .or_else(|| element_text(item, &item_lower, "updated"))
            .unwrap_or_default();
        let status_raw = element_text(item, &item_lower, "wp:status").unwrap_or_default().to_ascii_lowercase();
        let status = match status_raw.as_str() {
            "draft" | "pending" | "private" | "future" => STATUS_DRAFT,
            _ => STATUS_PUBLISHED,
        };
        let kind = if element_text(item, &item_lower, "wp:post_type").as_deref() == Some("page") {
            KIND_PAGE
        } else {
            KIND_POST
        };
        let tags = xml_categories(item, &item_lower);
        let mut post = Post {
            id: crate::store::new_id(),
            slug: slug_of(&slug_raw),
            title: title.trim().to_string(),
            excerpt: element_text(item, &item_lower, "excerpt:encoded")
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

/// `lower` 是调用方已经算好的整份文档小写副本，这里不再重复分配。
fn split_elements(xml: &str, lower: &str, tag: &str) -> Vec<String> {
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

fn element_text(xml: &str, lower: &str, tag: &str) -> Option<String> {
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

fn element_attr(xml: &str, lower: &str, tag: &str, attr: &str) -> Option<String> {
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

fn xml_categories(item: &str, lower: &str) -> Vec<String> {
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
        // 必须用 get()：文件名是「2024-01-中文标题」这种时，第 10 个**字节**
        // 正落在一个汉字的中间，直接切片会 panic，一条文件名就能让整批导入失败。
        let date = stem.get(..10)?;
        if chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok() {
            let rest = stem.get(10..)?.trim_start_matches(['-', '_', ' ']);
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

    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0x0D, b'I', b'H', b'D', b'R'];

    /// Kite 的「导出站点」只有 HTML 构建产物，没有 kite.yaml 也没有 .md。
    /// 以前会落到「Markdown 压缩包」分支 → 一篇都认不出来 → 报
    /// 「压缩包里没有找到可导入的文章」。
    #[test]
    fn imports_kite_static_site_html() {
        let article = r#"<!DOCTYPE html><html lang="zh-CN"><head>
<title>PVE直通高阶命令 · 我的站</title>
<meta property="og:title" content="PVE直通高阶命令">
<meta property="og:site_name" content="我的站">
<meta name="description" content="站点描述">
<meta property="article:published_time" content="2026-06-27T09:45:40Z">
<meta property="article:modified_time" content="2026-10-13T14:31:56Z">
</head><body>
<div class="prose-almanac">
<h3 id="x">1.查看磁盘信息</h3>
<pre><code>lsblk
</code></pre>
<p>输入 <code>n</code> 回车，新建分区。中文正文必须能正确切分。</p>
</div>
<nav>上一篇 / 下一篇</nav>
</body></html>"#;
        let home = r#"<!DOCTYPE html><html lang="zh-CN"><head>
<meta property="og:site_name" content="我的站"><meta name="description" content="站点描述">
</head><body><div class="prose-almanac">占位</div></body></html>"#;
        let index = r#"[{"url":"/posts/019f0876-3e66-779a-b02c-db82da029451/",
            "title":"PVE直通高阶命令","date":"2026-06-27T09:45:40Z",
            "text":"输入 n 回车，新建分区。中文正文必须能正确切分。"}]"#;
        let zip = archive::zip_write(&[
            ("index.html".to_string(), home.as_bytes().to_vec()),
            ("plugins/search/index.json".to_string(), index.as_bytes().to_vec()),
            (
                "posts/019f0876-3e66-779a-b02c-db82da029451/index.html".to_string(),
                article.as_bytes().to_vec(),
            ),
        ])
        .unwrap();
        let bundle = import_bytes("kite-export.zip", &zip).unwrap();
        assert_eq!(bundle.source, "Kite 静态导出");
        assert_eq!(bundle.posts.len(), 1, "应该认出 1 篇");
        let p = &bundle.posts[0];
        assert_eq!(p.title, "PVE直通高阶命令");
        assert!(p.content.contains("lsblk"), "代码块要保留：{}", p.content);
        assert!(p.content.contains("中文正文必须能正确切分"));
        // 发布时间来自 og:published_time
        assert_eq!(p.published_at, 1782553540, "2026-06-27T09:45:40Z");
        assert!(p.updated_at > p.published_at, "modified 应晚于 published");
        // Kite 首页写的是对方的站名，导入文章绝不能覆盖自己的站点设置
        assert!(bundle.meta.is_none(), "Kite 静态导出不应带站点信息");
        assert!(bundle.warnings.is_empty(), "正常导入不该有噪音提示");
    }

    /// Kite 的 posts/ 下混着标签页之类的非文章 HTML：静默跳过，不刷警告。
    #[test]
    fn kite_non_article_pages_are_silent() {
        let index = r#"[{"url":"/posts/019f0876-3e66-779a-b02c-db82da029451/",
            "title":"真文章","date":"2026-06-27T09:45:40Z","text":"正文"}]"#;
        let zip = archive::zip_write(&[
            ("plugins/search/index.json".to_string(), index.as_bytes().to_vec()),
            (
                "posts/tag-rust/index.html".to_string(),
                "<html><body><h1>标签页</h1></body></html>".as_bytes().to_vec(),
            ),
            (
                "posts/019f0876-3e66-779a-b02c-db82da029451/index.html".to_string(),
                r#"<html><body><div class="prose-almanac"><p>正文</p></div></body></html>"#.as_bytes().to_vec(),
            ),
        ]).unwrap();
        let bundle = import_bytes("kite-mixed.zip", &zip).unwrap();
        assert_eq!(bundle.posts.len(), 1);
        assert!(bundle.warnings.is_empty(), "非文章页面不该产生警告：{:?}", bundle.warnings);
    }

    /// 用户实际备份包用的是 `archives/<id>/index.html`，不是 `posts/`。
    /// 只认后者时整包会被判成「没有可导入的文章」——这里锁死两种布局都支持。
    #[test]
    fn imports_kite_static_archives_layout() {
        let article = r#"<!DOCTYPE html><html lang="zh-CN"><head>
<meta property="og:title" content="归档文章">
<meta property="article:published_time" content="2026-06-27T09:45:40Z">
</head><body><div class="prose-almanac"><p>归档正文</p></div></body></html>"#;
        let index = r#"[{"url":"/archives/019f0876-3e66-779a-b02c-db82da029451/",
            "title":"归档文章","date":"2026-06-27T09:45:40Z","text":"归档正文"}]"#;
        let zip = archive::zip_write(&[
            ("index.html".to_string(), b"<html><head></head><body></body></html>".to_vec()),
            ("plugins/search/index.json".to_string(), index.as_bytes().to_vec()),
            (
                "archives/019f0876-3e66-779a-b02c-db82da029451/index.html".to_string(),
                article.as_bytes().to_vec(),
            ),
        ]).unwrap();
        let bundle = import_bytes("kite-archives.zip", &zip).unwrap();
        assert_eq!(bundle.source, "Kite 静态导出");
        assert_eq!(bundle.posts.len(), 1, "archives/ 布局也必须认出来");
        assert_eq!(bundle.posts[0].title, "归档文章");
        assert!(bundle.posts[0].content.contains("归档正文"));
    }

    /// 中文正文里逐字节找 `</div>`：`html[i..]` 落在汉字中间会 panic。
    /// 这条曾经真实触发过（`byte index 25906 is not a char boundary`）。
    #[test]
    fn closing_div_scan_survives_multibyte_text() {
        let body = "中文正文".repeat(500);
        let html = format!("<div class=\"prose-almanac\">{body}</div><p>后面</p>");
        let class_at = html.find("class=\"prose-almanac\"").unwrap();
        let div_open = html[..class_at].rfind("<div").unwrap();
        let end = super::match_closing_div(&html, div_open).expect("必须找到结束标签");
        assert!(html[div_open..end].ends_with("中文正文"), "切在汉字中间了");
    }

    #[test]
    fn imports_kite_project_and_drops_secrets() {
        let kite_yaml = "site:\n  title: 纸上写字\n  description: 一个用来测试的站\n  baseURL: https://example.com/blog/\n  language: zh-CN\nbuild:\n  pageSize: 5\n";
        let post = "---\nid: 01J8KQ2P3R4S5T6V7W8X9YZ101\ntitle: 你好 Kite\nslug: hello-kite\nstatus: published\npublished_at: 2026-05-12T09:00:00Z\ntags: [Rust, 迁移]\ncategories: [指南]\ndescription: 从 Kite 搬来的一篇\n---\n\n正文第一段。\n\n![封面](cover.png)\n";
        let held = "---\ntitle: 还没到点\nslug: later\nstatus: scheduled\npublished_at: 2030-01-01T00:00:00Z\n---\n\n未来再发。\n";
        let about = "---\ntitle: 关于\nslug: about\nstatus: published\n---\n\n这是一页。\n";
        let account = r#"{"username":"admin","password_hash":"$argon2id$SECRETHASH","totp":"JBSWY3DP"}"#;

        let files = vec![
            ("myblog/kite.yaml".to_string(), kite_yaml.as_bytes().to_vec()),
            ("myblog/content/posts/hello-kite/index.md".to_string(), post.as_bytes().to_vec()),
            ("myblog/content/posts/hello-kite/cover.png".to_string(), PNG.to_vec()),
            ("myblog/content/posts/later.md".to_string(), held.as_bytes().to_vec()),
            ("myblog/content/pages/about.md".to_string(), about.as_bytes().to_vec()),
            // 备份里夹带的凭据，一个都不该进内存
            ("myblog/.kite/secrets/account.json".to_string(), account.as_bytes().to_vec()),
            ("myblog/.kite/secrets/profile.json".to_string(), br#"{"email":"a@b.c"}"#.to_vec()),
            ("myblog/.git/config".to_string(), b"[remote \"origin\"]\n\turl = https://ghp_TOKEN@github.com/a/b\n".to_vec()),
            ("myblog/id_rsa".to_string(), b"-----BEGIN OPENSSH PRIVATE KEY-----\nPRIVATEKEYBODY\n-----END OPENSSH PRIVATE KEY-----\n".to_vec()),
            ("myblog/wp-config.php".to_string(), b"<?php define('DB_PASSWORD','DBPASS');".to_vec()),
        ];
        let zip = archive::zip_write(&files).unwrap();
        let bundle = import_bytes("kite-backup.zip", &zip).unwrap();

        assert_eq!(bundle.source, "Kite");
        assert_eq!(bundle.posts.len(), 3);
        assert_eq!(bundle.media.len(), 1);

        let hello = bundle.posts.iter().find(|p| p.slug == "hello-kite").unwrap();
        assert_eq!(hello.title, "你好 Kite");
        assert_eq!(hello.excerpt, "从 Kite 搬来的一篇");
        assert!(hello.tags.contains(&"Rust".to_string()));
        assert!(hello.tags.contains(&"指南".to_string()));
        assert!(hello.content.contains("content/posts/hello-kite/cover.png"), "{}", hello.content);

        assert_eq!(bundle.posts.iter().find(|p| p.slug == "later").unwrap().status, STATUS_DRAFT);
        assert_eq!(bundle.posts.iter().find(|p| p.slug == "about").unwrap().kind, KIND_PAGE);

        let meta = bundle.meta.as_ref().expect("kite.yaml 里的站点信息");
        assert_eq!(meta.title.as_deref(), Some("纸上写字"));
        assert_eq!(meta.description.as_deref(), Some("一个用来测试的站"));
        assert_eq!(meta.language.as_deref(), Some("zh-CN"));

        let dump = format!(
            "{:?}{:?}",
            bundle
                .posts
                .iter()
                .map(|p| (&p.title, &p.slug, &p.content, &p.excerpt))
                .collect::<Vec<_>>(),
            bundle.warnings
        );
        for secret in ["SECRETHASH", "ghp_TOKEN", "PRIVATEKEYBODY", "DBPASS", "JBSWY3DP", "a@b.c"] {
            assert!(!dump.contains(secret), "备份里的凭据被导入了：{secret}");
        }
        assert!(bundle.warnings.iter().any(|w| w.contains("凭据")));
    }

    #[test]
    fn date_prefix_never_slices_inside_a_character() {
        // 「2024-01-中文标题」的第 10 个字节正落在“中”字中间，
        // 直接 &stem[..10] 会 panic，一个文件名就能让整批导入失败。
        assert_eq!(split_date_prefix("2024-01-中文标题"), None);
        assert_eq!(split_date_prefix("2024-01-15-中文标题"), Some(("2024-01-15", "中文标题")));
        assert_eq!(split_date_prefix("2024-01-15-hello"), Some(("2024-01-15", "hello")));
        assert_eq!(split_date_prefix("短"), None);
    }

    #[test]
    fn secret_paths_are_recognised() {
        for ok in [
            "content/posts/a/index.md",
            "static/img/logo.png",
            "kite.yaml",
            "config.yaml",
            "themes/paper/theme.yaml",
        ] {
            assert!(!is_secret_path(ok), "误判为凭据：{ok}");
        }
        for bad in [
            ".env",
            ".env.local",
            "a/.git/config",
            ".kite/secrets/account.json",
            "keys/site.pem",
            "id_ed25519",
            "x/credentials.json",
            "wp-config.php",
            "a/b/.ssh/id_rsa",
        ] {
            assert!(is_secret_path(bad), "凭据漏判：{bad}");
        }
    }
}
