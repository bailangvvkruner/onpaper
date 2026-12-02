use std::io::SeekFrom;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use minijinja::context;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use crate::model::*;
use crate::{markdown, media, render, util, AppState};

#[derive(Debug, Deserialize)]
pub struct PageQuery {
    pub page: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub q: Option<String>,
}

/* --------------------------- 视图转换 --------------------------- */

fn tag_refs(data: &SiteData, names: &[String]) -> Vec<TagRef> {
    names
        .iter()
        .map(|name| {
            let slug = markdown::slugify(name);
            let count = data.tags.iter().find(|t| &t.name == name).map(|t| t.count).unwrap_or(0);
            TagRef { name: name.clone(), slug, count }
        })
        .collect()
}

fn to_card(post: &Post, data: &SiteData, lang: crate::i18n::Lang) -> PostCard {
    PostCard {
        id: post.id.clone(),
        slug: post.slug.clone(),
        title: post.title.clone(),
        excerpt: post.excerpt.clone(),
        date_text: util::fmt_date(post.sort_ts(), lang),
        date_iso: util::fmt_iso(post.sort_ts()),
        date_short: util::fmt_short(post.sort_ts()),
        minutes: markdown::reading_minutes(&markdown::plain_text(&post.content)),
        tags: tag_refs(data, &post.tags),
        views: post.views,
    }
}

fn build_pager(page: usize, total_pages: usize, total: usize) -> Pager {
    let url = |n: usize| -> String {
        if n <= 1 {
            "/".to_string()
        } else {
            format!("/page/{n}")
        }
    };
    let start = page.saturating_sub(2).max(1);
    let end = (page + 2).min(total_pages);
    Pager {
        page,
        total_pages,
        total,
        has_prev: page > 1,
        has_next: page < total_pages,
        prev_url: url(page.saturating_sub(1).max(1)),
        next_url: url((page + 1).min(total_pages)),
        numbers: (start..=end).map(|n| n as u32).collect(),
    }
}

fn last_modified(data: &SiteData) -> i64 {
    data.posts
        .iter()
        .map(|p| p.updated_at)
        .chain(std::iter::once(data.settings.updated_at))
        .max()
        .unwrap_or(0)
}

pub fn not_found(st: &AppState, headers: &HeaderMap, lang: crate::i18n::Lang) -> Response {
    let key = if lang == crate::i18n::Lang::En { "404:en" } else { "404:zh" };
    if let Some(page) = st.cache.peek(key) {
        let mut res = page.respond(headers);
        *res.status_mut() = StatusCode::NOT_FOUND;
        return res;
    }
    let data = st.data.load_full();
    let html = render::render(
        st,
        lang,
        "404.html",
        context! { site => &data.settings, nav => "" },
    )
    .unwrap_or_else(|_| "<h1>404</h1>".to_string());
    let page = std::sync::Arc::new(render::CachedPage::new(html, 0, "public, max-age=60"));
    st.cache.insert(key.to_string(), page.clone());
    let mut res = page.respond(headers);
    *res.status_mut() = StatusCode::NOT_FOUND;
    res
}

/* ----------------------------- 首页 ----------------------------- */

fn index_page(
    st: &AppState,
    data: &SiteData,
    page: usize,
    headers: &HeaderMap,
    lang: crate::i18n::Lang,
) -> Response {
    let per = data.settings.per_page.max(1);
    let total = data.posts.len();
    let total_pages = if total == 0 { 1 } else { total.div_ceil(per) };
    let en = lang == crate::i18n::Lang::En;
    // 首页第一页是最高频路径，键直接借用常量，省掉一次堆分配
    let key: std::borrow::Cow<'_, str> = match (page, en) {
        (1, false) => std::borrow::Cow::Borrowed("index:1"),
        (1, true) => std::borrow::Cow::Borrowed("index:1:en"),
        (n, false) => std::borrow::Cow::Owned(format!("index:{n}")),
        (n, true) => std::borrow::Cow::Owned(format!("index:{n}:en")),
    };

    render::cached(st, key.as_ref(), headers, || {
        let start = (page - 1) * per;
        let end = (start + per).min(total);
        let cards: Vec<PostCard> = data.posts[start..end].iter().map(|p| to_card(p, data, lang)).collect();
        let pager = build_pager(page, total_pages, total);
        let html = render::render(
            st,
            lang,
            "index.html",
            context! {
                site => &data.settings,
                posts => cards,
                pager => pager,
                show_hero => page == 1,
                tag_count => data.tags.len(),
                updated => util::fmt_date(last_modified(data), lang),
                nav => "home",
            },
        )?;
        Ok((html, last_modified(data), "public, max-age=60, stale-while-revalidate=600"))
    })
}

pub async fn index(
    State(st): State<AppState>,
    headers: HeaderMap,
    path_page: Option<Path<String>>,
    Query(q): Query<PageQuery>,
) -> Response {
    let data = st.data.load_full();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    let per = data.settings.per_page.max(1);
    let total = data.posts.len();
    let total_pages = if total == 0 { 1 } else { total.div_ceil(per) };
    // 分页参数按字符串收，自己解析：/page/abc 应该是 404，
    // 让类型提取器直接回 400 对搜索引擎和用户都不友好
    let raw = path_page.map(|p| p.0).or(q.page).unwrap_or_else(|| "1".to_string());
    let requested = match raw.trim().parse::<usize>() {
        Ok(n) => n,
        Err(_) => return not_found(&st, &headers, lang),
    };
    if requested == 0 || requested > total_pages {
        return not_found(&st, &headers, lang);
    }
    index_page(&st, &data, requested, &headers, lang)
}

/* ----------------------------- 文章 ----------------------------- */

fn post_page(
    st: &AppState,
    data: &SiteData,
    post: &Post,
    headers: &HeaderMap,
    lang: crate::i18n::Lang,
) -> Response {
    let key = if lang == crate::i18n::Lang::En {
        format!("post:{}:en", post.slug)
    } else {
        format!("post:{}", post.slug)
    };
    render::cached(st, &key, headers, || {
        let (html, toc) = markdown::render(&post.content);
        let html = media::enhance(&html, &st.media);
        let plain = markdown::plain_text(&post.content);
        let position = data.posts.iter().position(|p| p.id == post.id);
        let (prev, next) = match position {
            Some(idx) => (
                data.posts.get(idx + 1).map(|p| NavLink { slug: p.slug.clone(), title: p.title.clone() }),
                if idx == 0 {
                    None
                } else {
                    data.posts.get(idx - 1).map(|p| NavLink { slug: p.slug.clone(), title: p.title.clone() })
                },
            ),
            None => (None, None),
        };
        let view = PostPage {
            id: post.id.clone(),
            slug: post.slug.clone(),
            title: post.title.clone(),
            html,
            toc,
            date_text: util::fmt_date(post.sort_ts(), lang),
            date_iso: util::fmt_iso(post.sort_ts()),
            minutes: markdown::reading_minutes(&plain),
            characters: markdown::char_count(&plain),
            views: post.views + st.views.of(&post.id),
            tags: tag_refs(data, &post.tags),
            prev,
            next,
        };
        let html = render::render(
            st,
            lang,
            "post.html",
            context! {
                site => &data.settings,
                post => view,
                nav => "home",
                description => post.excerpt.clone(),
            },
        )?;
        Ok((html, post.updated_at, "public, max-age=60, stale-while-revalidate=600"))
    })
}

pub async fn post_detail(State(st): State<AppState>, headers: HeaderMap, Path(slug): Path<String>) -> Response {
    let data = st.data.load_full();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    let post = match data.by_slug.get(&slug) {
        Some(p) if p.is_published() && !p.is_page() => p.clone(),
        _ => return not_found(&st, &headers, lang),
    };
    st.views.bump(&post.id);
    post_page(&st, &data, &post, &headers, lang)
}

/* ----------------------------- 标签 ----------------------------- */

pub async fn tag_detail(State(st): State<AppState>, headers: HeaderMap, Path(slug): Path<String>) -> Response {
    let data = st.data.load_full();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    let tag = match data.tags.iter().find(|t| t.slug == slug) {
        Some(t) => t.clone(),
        None => return not_found(&st, &headers, lang),
    };
    let posts: Vec<PostCard> = data
        .posts
        .iter()
        .filter(|p| p.tags.iter().any(|t| t == &tag.name))
        .map(|p| to_card(p, &data, lang))
        .collect();

    let en = lang == crate::i18n::Lang::En;
    let key = if en { format!("tag:{slug}:en") } else { format!("tag:{slug}") };
    render::cached(&st, &key, &headers, || {
        let html = render::render(
            &st,
            lang,
            "tag.html",
            context! {
                site => &data.settings,
                tag => tag,
                posts => posts,
                nav => "tags",
                description => format!("标签「{}」下的全部文章", tag.name),
            },
        )?;
        Ok((html, last_modified(&data), "public, max-age=60"))
    })
}

pub async fn tags_index(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let data = st.data.load_full();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    let key = if lang == crate::i18n::Lang::En { "tags:en" } else { "tags" };
    render::cached(&st, key, &headers, || {
        let html = render::render(
            &st,
            lang,
            "tags.html",
            context! { site => &data.settings, tags => &data.tags, total => data.posts.len(), nav => "tags" },
        )?;
        Ok((html, last_modified(&data), "public, max-age=60"))
    })
}

/* ----------------------------- 归档 ----------------------------- */

pub async fn archive(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let data = st.data.load_full();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    let key = if lang == crate::i18n::Lang::En { "archive:en" } else { "archive" };
    render::cached(&st, key, &headers, || {
        let mut years: Vec<ArchiveYear> = Vec::new();
        for post in &data.posts {
            let year = util::year_of(post.sort_ts());
            match years.last_mut() {
                Some(current) if current.year == year => {
                    current.count += 1;
                    current.posts.push(to_card(post, &data, lang));
                }
                _ => years.push(ArchiveYear { year, count: 1, posts: vec![to_card(post, &data, lang)] }),
            }
        }
        let html = render::render(
            &st,
            lang,
            "archive.html",
            context! { site => &data.settings, years => years, total => data.posts.len(), nav => "archive" },
        )?;
        Ok((html, last_modified(&data), "public, max-age=300"))
    })
}

/* ----------------------------- 搜索 ----------------------------- */

pub async fn search(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<SearchQuery>,
) -> Response {
    let data = st.data.load_full();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    let raw = q.q.unwrap_or_default();
    // 关键词长度封顶：搜索是对全部正文做子串扫描，
    // 一个 10MB 的 q 参数能让这台 2 核机器直接跪。
    let query: String = raw.chars().take(64).collect();
    let keyword = query.trim().to_lowercase();
    let mut hits: Vec<SearchHit> = Vec::new();

    if !keyword.is_empty() {
        // 索引里的 haystack 已经折叠成小写，这里只做一次子串扫描
        for doc in &data.search {
            if !doc.haystack.contains(&keyword) {
                continue;
            }
            let in_title = doc.title_lower.contains(&keyword);
            let snippet = if in_title {
                doc.excerpt.clone()
            } else {
                make_snippet(&doc.plain, &keyword)
            };
            hits.push(SearchHit {
                slug: doc.slug.clone(),
                title: doc.title.clone(),
                excerpt: doc.excerpt.clone(),
                date_text: util::fmt_date(doc.ts, lang),
                snippet,
            });
            if hits.len() >= 50 {
                break;
            }
        }
    }

    let html = match render::render(
        &st,
        lang,
        "search.html",
        context! {
            site => &data.settings,
            q => query,
            hits => hits,
            count => hits.len(),
            nav => "",
        },
    ) {
        Ok(html) => html,
        Err(err) => {
            tracing::error!("搜索页渲染失败: {err:#}");
            return render::error_page_lang(StatusCode::INTERNAL_SERVER_ERROR, lang, crate::i18n::t(lang, "err.search_down"));
        }
    };
    render::html_response(html, "no-store")
}

fn make_snippet(plain: &str, keyword: &str) -> String {
    let chars: Vec<char> = plain.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    let lower = plain.to_lowercase();
    // 小写折叠可能改变长度，先把字节位置换算成字符下标，再夹紧范围，
    // 避免在非字符边界上切片导致 panic。
    let char_pos = match lower.find(keyword) {
        Some(pos) => lower[..pos].chars().count().min(chars.len()),
        None => 0,
    };
    let start = char_pos.saturating_sub(40);
    let end = (char_pos + 90).min(chars.len());
    if start >= end {
        return chars.iter().take(120).collect();
    }
    let mut text: String = chars[start..end].iter().collect();
    if start > 0 {
        text.insert(0, '…');
    }
    if end < chars.len() {
        text.push('…');
    }
    text
}

/* ----------------------------- 独立页面 ----------------------------- */

fn static_page(
    st: &AppState,
    data: &SiteData,
    post: &Post,
    headers: &HeaderMap,
    lang: crate::i18n::Lang,
) -> Response {
    let key = if lang == crate::i18n::Lang::En {
        format!("page:{}:en", post.slug)
    } else {
        format!("page:{}", post.slug)
    };
    render::cached(st, &key, headers, || {
        let (html, toc) = markdown::render(&post.content);
        let html = media::enhance(&html, &st.media);
        let plain = markdown::plain_text(&post.content);
        let view = PostPage {
            id: post.id.clone(),
            slug: post.slug.clone(),
            title: post.title.clone(),
            html,
            toc,
            date_text: util::fmt_date(post.sort_ts(), lang),
            date_iso: util::fmt_iso(post.sort_ts()),
            minutes: markdown::reading_minutes(&plain),
            characters: markdown::char_count(&plain),
            views: 0,
            tags: tag_refs(data, &post.tags),
            prev: None,
            next: None,
        };
        let html = render::render(
            st,
            lang,
            "page.html",
            context! { site => &data.settings, post => view, nav => "about" },
        )?;
        Ok((html, post.updated_at, "public, max-age=300, stale-while-revalidate=3600"))
    })
}

pub async fn page_detail(State(st): State<AppState>, headers: HeaderMap, Path(slug): Path<String>) -> Response {
    let data = st.data.load_full();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    let post = match data.by_slug.get(&slug) {
        Some(p) if p.is_published() && p.is_page() => p.clone(),
        _ => return not_found(&st, &headers, lang),
    };
    static_page(&st, &data, &post, &headers, lang)
}

/* ----------------------------- 缓存预热 ----------------------------- */

/// 启动与每次改稿后，把公开页面提前渲染好并预压缩。
/// 访客永远命中缓存，冷启动的首字节延迟归零。
/// 上限 200 篇：超大站点交给按需渲染，避免重启时长时间占 CPU。
pub fn prewarm(st: &AppState) {
    let started = std::time::Instant::now();
    let data = st.data.load_full();
    let headers = HeaderMap::new();

    let per = data.settings.per_page.max(1);
    let total_pages = if data.posts.is_empty() { 1 } else { data.posts.len().div_ceil(per) };
    // 两种语言各预热一份：读者切换语言时也是缓存命中
    for lang in [crate::i18n::Lang::Zh, crate::i18n::Lang::En] {
        for page in 1..=total_pages {
            index_page(st, &data, page, &headers, lang);
        }
        for post in data.posts.iter().take(200) {
            post_page(st, &data, post, &headers, lang);
        }
        for page in data.pages.iter().take(20) {
            static_page(st, &data, page, &headers, lang);
        }
        not_found(st, &headers, lang);
    }

    tracing::info!(
        "缓存预热完成：{} 个页面 / {:.0} ms",
        st.cache.len(),
        started.elapsed().as_secs_f64() * 1000.0
    );
}

/* ----------------------------- 界面语言 ----------------------------- */

/// 切换界面语言：把选择写进 Cookie，然后回到来源页面。
/// 只接受站内路径，协议相对地址（`//host`）一律拒绝，避免变成开放重定向。
///
/// 光看 `starts_with('/')` 还不够：浏览器会把 `/\evil.com` 和 `\/evil.com`
/// 都当成 `//evil.com` 解析，反斜杠必须一起排掉。
fn safe_local_path(raw: &str) -> Option<String> {
    let rest = raw.split_once("://").map(|(_, tail)| tail).unwrap_or(raw);
    let idx = rest.find('/')?;
    let path = &rest[idx..];
    if !path.starts_with('/') || path.starts_with("//") || path.starts_with("/\\") {
        return None;
    }
    if path.contains('\\') || path.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(path.to_string())
}

pub async fn set_lang(
    State(st): State<AppState>,
    Path(code): Path<String>,
    headers: HeaderMap,
) -> Response {
    let lang = crate::i18n::Lang::from_code(&code).unwrap_or(crate::i18n::Lang::Zh);
    let mut target = headers
        .get(header::REFERER)
        .and_then(|value| value.to_str().ok())
        .and_then(safe_local_path)
        .unwrap_or_else(|| "/".to_string());
    // 头里放不下的字符不做转义，直接回首页，别让一次跳转变成 500
    if HeaderValue::from_str(&target).is_err() {
        target = "/".to_string();
    }
    // 站点跑在 HTTPS 上时必须带 Secure，否则这条偏好会在明文连接里裸奔
    let cookie = if st.cfg.secure {
        format!(
            "{}={}; Path=/; Max-Age=31536000; SameSite=Lax; HttpOnly; Secure",
            crate::i18n::COOKIE,
            lang.code()
        )
    } else {
        format!(
            "{}={}; Path=/; Max-Age=31536000; SameSite=Lax; HttpOnly",
            crate::i18n::COOKIE,
            lang.code()
        )
    };
    let mut res = Redirect::to(&target).into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        res.headers_mut().append(header::SET_COOKIE, value);
    }
    res
}

/* ----------------------------- 订阅与索引 ----------------------------- */

pub async fn feed(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let data = st.data.load_full();
    if let Some(res) = st.cache.get("feed", &headers) {
        return res;
    }
    let base_url = st.base_url();
    let base = base_url.as_str();
    let mut items = String::new();
    for post in data.posts.iter().take(20) {
        let (html, _) = markdown::render(&post.content);
        let full = media::enhance(&html, &st.media);
        items.push_str(&format!(
            "<item><title>{}</title><link>{}/post/{}</link><guid isPermaLink=\"true\">{}/post/{}</guid>\
             <pubDate>{}</pubDate><description>{}</description>\
             <content:encoded><![CDATA[{}]]></content:encoded>{}</item>",
            xml_escape(&post.title),
            base,
            post.slug,
            base,
            post.slug,
            chrono_pubdate(post.sort_ts()),
            xml_escape(&post.excerpt),
            full.replace("]]>", "]]&gt;"),
            post.tags
                .iter()
                .map(|t| format!("<category>{}</category>", xml_escape(t)))
                .collect::<String>()
        ));
    }
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <rss version=\"2.0\" xmlns:atom=\"http://www.w3.org/2005/Atom\" \
         xmlns:content=\"http://purl.org/rss/1.0/modules/content/\"><channel>\
         <title>{title}</title><link>{base}/</link><description>{desc}</description>\
         <language>{lang}</language><lastBuildDate>{now}</lastBuildDate>\
         <atom:link href=\"{base}/feed.xml\" rel=\"self\" type=\"application/rss+xml\"/>\
         {items}</channel></rss>",
        title = xml_escape(&data.settings.title),
        desc = xml_escape(&data.settings.description),
        lang = crate::i18n::site_default(&data.settings.language).code(),
        now = chrono_pubdate(util::now_secs()),
        items = items
    );
    // 生成一次就缓存：以前每个请求都要把 20 篇正文重新渲染一遍 Markdown
    let page = std::sync::Arc::new(render::CachedPage::typed(
        xml,
        last_modified(&data),
        "public, max-age=600",
        "application/rss+xml; charset=utf-8",
    ));
    let res = page.respond(&headers);
    st.cache.insert("feed".to_string(), page);
    res
}

pub async fn sitemap(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let data = st.data.load_full();
    if let Some(res) = st.cache.get("sitemap", &headers) {
        return res;
    }
    let base_url = st.base_url();
    let base = base_url.as_str();
    let mut urls = String::new();
    let mut push = |loc: String, lastmod: String, priority: &str| {
        urls.push_str(&format!(
            "<url><loc>{loc}</loc><lastmod>{lastmod}</lastmod><priority>{priority}</priority></url>"
        ));
    };
    let newest = util::fmt_iso(last_modified(&data));
    push(format!("{base}/"), newest.clone(), "1.0");
    for post in &data.posts {
        push(format!("{base}/post/{}", post.slug), util::fmt_iso(post.updated_at), "0.8");
    }
    for page in &data.pages {
        push(format!("{base}/p/{}", page.slug), util::fmt_iso(page.updated_at), "0.6");
    }
    for tag in &data.tags {
        let last = data
            .posts
            .iter()
            .filter(|p| p.tags.iter().any(|t| t == &tag.name))
            .map(|p| p.updated_at)
            .max()
            .unwrap_or(0);
        push(format!("{base}/tag/{}", tag.slug), util::fmt_iso(last), "0.4");
    }
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">{urls}</urlset>"
    );
    let page = std::sync::Arc::new(render::CachedPage::typed(
        xml,
        last_modified(&data),
        "public, max-age=600",
        "application/xml; charset=utf-8",
    ));
    let res = page.respond(&headers);
    st.cache.insert("sitemap".to_string(), page);
    res
}

pub async fn robots(State(st): State<AppState>) -> Response {
    let base = st.base_url();
    // robots.txt 的 Sitemap 只接受绝对地址。没配置对外地址时宁可不写，
    // 也不要写一条带内网端口的地址把源站暴露出去。
    let body = if base.is_empty() {
        "User-agent: *\nAllow: /\nDisallow: /admin\n".to_string()
    } else {
        format!(
            "User-agent: *\nAllow: /\nDisallow: /admin\nSitemap: {}/sitemap.xml\n",
            base.trim_end_matches('/')
        )
    };
    let mut res = Response::new(Body::from(body));
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    res
}

pub async fn manifest(State(st): State<AppState>) -> Response {
    let data = st.data.load_full();
    let body = serde_json::json!({
        "name": data.settings.title,
        "short_name": data.settings.title,
        "description": data.settings.description,
        "start_url": "/",
        "scope": "/",
        "display": "standalone",
        "background_color": "#faf8f4",
        "theme_color": "#faf8f4",
        "lang": crate::i18n::site_default(&data.settings.language).code(),
        "icons": [
            { "src": "/assets/icon-192.png", "sizes": "192x192", "type": "image/png", "purpose": "any" },
            { "src": "/assets/icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "any" },
            { "src": "/favicon.svg", "sizes": "any", "type": "image/svg+xml" }
        ],
    });
    let mut res = Response::new(Body::from(body.to_string()));
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/manifest+json; charset=utf-8"),
    );
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=3600"));
    res
}

const FAVICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
<rect width="64" height="64" rx="14" fill="#faf8f4"/>
<rect x="0.75" y="0.75" width="62.5" height="62.5" rx="13.5" fill="none" stroke="#e2dccd" stroke-width="1.5"/>
<path d="M20 17h18l8 8v22a3 3 0 0 1-3 3H20a3 3 0 0 1-3-3V20a3 3 0 0 1 3-3z" fill="none" stroke="#a4471c" stroke-width="3" stroke-linejoin="round"/>
<path d="M37 17v9h9" fill="none" stroke="#a4471c" stroke-width="3" stroke-linejoin="round"/>
<path d="M24 34h16M24 41h11" stroke="#a4471c" stroke-width="3" stroke-linecap="round" opacity="0.55"/>
</svg>"##;

pub async fn favicon() -> Response {
    let mut res = Response::new(Body::from(FAVICON));
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/svg+xml"));
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    res
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn chrono_pubdate(ts: i64) -> String {
    use chrono::{TimeZone, Utc};
    Utc.timestamp_opt(ts, 0)
        .single()
        .map(|d| d.to_rfc2822())
        .unwrap_or_default()
}

/* ----------------------------- 静态文件 ----------------------------- */

/// 文件找不到时的错误页：跟着访客的 Cookie 语言走，站点默认这里拿不到就按中文
fn file_missing(headers: &HeaderMap) -> Response {
    let lang = crate::i18n::from_headers(headers, "zh-CN");
    render::error_page_lang(StatusCode::NOT_FOUND, lang, crate::i18n::t(lang, "err.file_missing"))
}

pub async fn asset(State(st): State<AppState>, headers: HeaderMap, Path(path): Path<String>) -> Response {
    match st.assets.get(&path) {
        Some(asset) => asset.respond(&headers, false),
        None => file_missing(&headers),
    }
}

/// 上传文件：支持 Range 请求（视频拖动进度条必需）、ETag 协商与流式输出
pub async fn upload_file(State(st): State<AppState>, headers: HeaderMap, Path(path): Path<String>) -> Response {
    let Some(rel) = media::safe_rel_path(&path) else {
        return file_missing(&headers);
    };
    let full = st.cfg.data_dir.join("uploads").join(&rel);

    let meta = match tokio::fs::metadata(&full).await {
        Ok(meta) if meta.is_file() => meta,
        _ => return file_missing(&headers),
    };
    let size = meta.len();
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let etag = format!("\"{:x}-{:x}\"", size, modified);

    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm.trim().trim_start_matches("W/") == etag {
            let mut res = Response::new(Body::empty());
            *res.status_mut() = StatusCode::NOT_MODIFIED;
            if let Ok(value) = HeaderValue::from_str(&etag) {
                res.headers_mut().insert(header::ETAG, value);
            }
            res.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            );
            return res;
        }
    }

    let mime = st
        .media
        .get(&rel)
        .map(|m| m.mime)
        .unwrap_or_else(|| mime_guess::from_path(&full).first_or_octet_stream().to_string());

    let mut file = match tokio::fs::File::open(&full).await {
        Ok(f) => f,
        Err(_) => return file_missing(&headers),
    };

    let range = parse_range(&headers, size);
    let (status, start, len) = match range {
        Some((start, end)) if start < size => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
        _ => (StatusCode::OK, 0, size),
    };

    if start > 0 {
        if file.seek(SeekFrom::Start(start)).await.is_err() {
            let lang = crate::i18n::from_headers(&headers, "zh-CN");
            return render::error_page_lang(
                StatusCode::INTERNAL_SERVER_ERROR,
                lang,
                crate::i18n::t(lang, "err.read_failed"),
            );
        }
    }
    let stream = ReaderStream::with_capacity(file.take(len), 64 * 1024);

    let mut res = Response::new(Body::from_stream(stream));
    *res.status_mut() = status;
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&mime).unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    // PDF 内联打开等于把同源页面交给一个能跑脚本的文档格式；
    // 统一按附件下发，要看就在本地阅读器里看。
    if mime == "application/pdf" {
        let name = rel.rsplit('/').next().unwrap_or("file.pdf");
        if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
            h.insert(header::CONTENT_DISPOSITION, value);
        }
    }
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(value) = HeaderValue::from_str(&len.to_string()) {
        h.insert(header::CONTENT_LENGTH, value);
    }
    if let Ok(value) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, value);
    }
    if modified > 0 {
        if let Ok(value) = HeaderValue::from_str(&httpdate(modified)) {
            h.insert(header::LAST_MODIFIED, value);
        }
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    if status == StatusCode::PARTIAL_CONTENT {
        if let Some((start, end)) = range {
            if let Ok(value) = HeaderValue::from_str(&format!("bytes {start}-{end}/{size}")) {
                h.insert(header::CONTENT_RANGE, value);
            }
        }
    }

    let inline = mime.starts_with("image/")
        || mime.starts_with("video/")
        || mime.starts_with("audio/")
        || mime == "application/pdf";
    // SVG 是唯一能内联脚本的图片格式：作为子资源加载时浏览器不会执行脚本，
    // 但被直接打开就是一张可以伪造任何界面的网页。所以一律改成附件下载，
    // 页面里的 <img src> 仍然正常显示（子资源不受 Content-Disposition 影响）。
    let force_download = mime == "image/svg+xml";
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static(if inline && !force_download {
            "inline"
        } else {
            "attachment"
        }),
    );
    // SVG 直接打开时可能执行脚本，单独加沙箱
    if force_download {
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
        );
    }
    res
}

/// 只接受单段 `bytes=` 范围；多段范围退回整文件
fn parse_range(headers: &HeaderMap, size: u64) -> Option<(u64, u64)> {
    if size == 0 {
        return None;
    }
    let raw = headers.get(header::RANGE)?.to_str().ok()?.trim();
    let spec = raw.strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start_raw, end_raw) = spec.split_once('-')?;
    if start_raw.is_empty() {
        // 后缀范围：最后 N 字节
        let suffix: u64 = end_raw.trim().parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = size.saturating_sub(suffix);
        return Some((start, size.saturating_sub(1)));
    }
    let start: u64 = start_raw.trim().parse().ok()?;
    let end: u64 = if end_raw.trim().is_empty() {
        size.saturating_sub(1)
    } else {
        end_raw.trim().parse().ok()?
    };
    if start > end {
        return None;
    }
    Some((start, end.min(size.saturating_sub(1))))
}

/// RFC 7231 IMF-fixdate，例如 `Sun, 06 Nov 1994 08:49:37 GMT`
fn httpdate(ts: u64) -> String {
    use chrono::{TimeZone, Utc};
    Utc.timestamp_opt(ts as i64, 0)
        .single()
        .map(|d| d.format("%a, %d %b %Y %H:%M:%S GMT").to_string())
        .unwrap_or_default()
}

/// 健康检查：公开端点上只回答「活着」，内部指标留在后台仪表盘。
/// 把文章数、缓存命中率、媒体体积、运行时长暴露给公网没有收益，
/// 只有信息收集价值——运行时长还能被用来判断服务何时重启过。
pub async fn health(State(_st): State<AppState>) -> Response {
    let mut res = Response::new(Body::from("{\"status\":\"ok\"}"));
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

pub async fn fallback(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let lang = crate::i18n::from_headers(&headers, &st.data.load().settings.language);
    not_found(&st, &headers, lang)
}

#[allow(dead_code)]
fn _assert_into_response(marker: impl IntoResponse) -> Response {
    marker.into_response()
}

#[cfg(test)]
mod tests {
    use super::safe_local_path;

    #[test]
    fn lang_switch_only_returns_local_paths() {
        assert_eq!(safe_local_path("https://blog.example/posts/a?x=1").as_deref(), Some("/posts/a?x=1"));
        assert_eq!(safe_local_path("http://127.0.0.1:8080/tag/rust").as_deref(), Some("/tag/rust"));
        assert_eq!(safe_local_path("/archive"), Some("/archive".to_string()));
        // 开放重定向的几种写法
        assert_eq!(safe_local_path("https://evil.com"), None);
        assert_eq!(safe_local_path("//evil.com/x"), None);
        assert_eq!(safe_local_path("https://evil.com//x"), None);
        assert_eq!(safe_local_path("/\\evil.com"), None);
        assert_eq!(safe_local_path("\\\\evil.com"), None);
        assert_eq!(safe_local_path("/a\r\nSet-Cookie: x=1"), None);
    }
}
