use std::collections::HashMap;
use std::hash::{BuildHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use minijinja::{AutoEscape, Environment, UndefinedBehavior};

use crate::AppState;

/* ----------------------------- 压缩 ----------------------------- */

pub fn brotli_compress(data: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    let mut out = Vec::with_capacity(data.len() / 3 + 64);
    {
        // 质量 5 / 窗口 22：压缩比与耗时的平衡点
        let mut writer = brotli::CompressorWriter::new(&mut out, 8192, 5, 22);
        let _ = writer.write_all(data);
        let _ = writer.flush();
    }
    out
}

pub fn gzip_compress(data: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    let mut encoder = GzEncoder::new(Vec::with_capacity(data.len() / 3 + 64), Compression::new(6));
    let _ = encoder.write_all(data);
    encoder.finish().unwrap_or_default()
}

fn etag_of(data: &[u8]) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    data.hash(&mut hasher);
    data.len().hash(&mut hasher);
    format!("\"{:x}-{:x}\"", hasher.finish(), data.len())
}

fn pick_encoding(headers: &HeaderMap) -> &'static str {
    let raw = match headers.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()) {
        Some(v) => v,
        None => return "identity",
    };
    let mut br = false;
    let mut gzip = false;
    for part in raw.split(',') {
        let mut pieces = part.trim().split(';');
        let name = pieces.next().unwrap_or("").trim();
        let mut q = 1.0f32;
        for attr in pieces {
            if let Some(v) = attr.trim().strip_prefix("q=") {
                q = v.parse().unwrap_or(1.0);
            }
        }
        if q <= 0.0 {
            continue;
        }
        match name {
            "br" => br = true,
            "gzip" => gzip = true,
            _ => {}
        }
    }
    if br {
        "br"
    } else if gzip {
        "gzip"
    } else {
        "identity"
    }
}

fn if_none_match(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok())
}

/* --------------------------- 缓存页面 --------------------------- */

/// 短键快速哈希（FxHash 变体）。
/// 缓存键只有几十字节，SipHash 的抗碰撞强度在这里没有意义，
/// 而它的开销正好落在每一次请求上。
#[derive(Default, Clone, Copy)]
pub struct FastHash;

pub struct FastHasher(u64);

impl Default for FastHasher {
    #[inline]
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Hasher for FastHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = self.0;
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            let v = u64::from_le_bytes(chunk.try_into().unwrap_or([0; 8]));
            h = (h.rotate_left(5) ^ v).wrapping_mul(K);
        }
        let mut tail: u64 = 0;
        for (i, b) in chunks.remainder().iter().enumerate() {
            tail |= (*b as u64) << (i * 8);
        }
        self.0 = (h.rotate_left(5) ^ tail).wrapping_mul(K);
    }

    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.write(&[n]);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

impl BuildHasher for FastHash {
    type Hasher = FastHasher;

    #[inline]
    fn build_hasher(&self) -> FastHasher {
        FastHasher::default()
    }
}

pub struct CachedPage {
    pub etag: String,
    /// ETag 的头部形态只解析一次：命中路径上不再走一遍字符串校验
    etag_value: HeaderValue,
    pub modified: i64,
    identity: Bytes,
    br: Bytes,
    gzip: Bytes,
    /// 太小的页面不做预压缩；此时必须回退 identity，否则会声明 gzip 却发原文
    compressed: bool,
    cache_control: &'static str,
    content_type: &'static str,
}

impl CachedPage {
    pub fn new(html: String, modified: i64, cache_control: &'static str) -> Self {
        Self::typed(html, modified, cache_control, "text/html; charset=utf-8")
    }

    /// 同 `new`，但允许指定 Content-Type（RSS / sitemap 这类非 HTML 响应）
    pub fn typed(
        html: String,
        modified: i64,
        cache_control: &'static str,
        content_type: &'static str,
    ) -> Self {
        let identity = Bytes::from(html.into_bytes());
        let compressed = identity.len() >= 1024;
        let (br, gzip) = if compressed {
            (Bytes::from(brotli_compress(&identity)), Bytes::from(gzip_compress(&identity)))
        } else {
            (identity.clone(), identity.clone())
        };
        let etag = etag_of(&identity);
        Self {
            etag_value: HeaderValue::from_str(&etag)
                .unwrap_or_else(|_| HeaderValue::from_static("\"0\"")),
            etag,
            modified,
            identity,
            br,
            gzip,
            compressed,
            cache_control,
            content_type,
        }
    }

    pub fn respond(&self, headers: &HeaderMap) -> Response {
        self.respond_status(StatusCode::OK, headers)
    }

    pub fn respond_status(&self, status: StatusCode, headers: &HeaderMap) -> Response {
        if let Some(inm) = if_none_match(headers) {
            let clean = inm.trim().trim_start_matches("W/");
            if clean == self.etag {
                let mut res = Response::new(Body::empty());
                *res.status_mut() = StatusCode::NOT_MODIFIED;
                let h = res.headers_mut();
                h.reserve(2);
                h.insert(header::ETAG, self.etag_value.clone());
                h.insert(header::CACHE_CONTROL, HeaderValue::from_static(self.cache_control));
                return res;
            }
        }

        let encoding = if self.compressed { pick_encoding(headers) } else { "identity" };
        let body = match encoding {
            "br" => self.br.clone(),
            "gzip" => self.gzip.clone(),
            _ => self.identity.clone(),
        };

        let mut res = Response::new(Body::from(body));
        *res.status_mut() = status;
        let h = res.headers_mut();
        // 五个头一次分配到位，省掉 HeaderMap 的两次扩容
        h.reserve(5);
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(self.content_type));
        h.insert(header::ETAG, self.etag_value.clone());
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static(self.cache_control));
        h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        if encoding != "identity" {
            h.insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
        }
        res
    }
}

type PageMap = HashMap<String, Arc<CachedPage>, FastHash>;

/// 读路径完全无锁：命中时只做一次原子装载 + 一次哈希查找。
/// 写路径（渲染新页面）用互斥量串行化，避免并发渲染互相覆盖。
pub struct PageCache {
    map: arc_swap::ArcSwap<PageMap>,
    write: Mutex<()>,
    pub hits: AtomicU64,
    pub misses: AtomicU64,
}

impl PageCache {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            map: arc_swap::ArcSwap::from_pointee(PageMap::default()),
            write: Mutex::new(()),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        })
    }

    pub fn len(&self) -> usize {
        self.map.load().len()
    }

    /// 命中计数版本（对外服务）
    pub fn get(&self, key: &str, headers: &HeaderMap) -> Option<Response> {
        let map = self.map.load();
        let page = map.get(key)?;
        self.hits.fetch_add(1, Ordering::Relaxed);
        Some(page.respond(headers))
    }

    /// 静默读取（404 这类不该计入命中率的页面）
    pub fn peek(&self, key: &str) -> Option<Arc<CachedPage>> {
        self.map.load().get(key).cloned()
    }

    pub fn insert(&self, key: String, page: Arc<CachedPage>) {
        let _guard = self.write.lock();
        let mut next = (**self.map.load()).clone();
        next.insert(key, page);
        self.map.store(Arc::new(next));
    }

    pub fn clear(&self) {
        let _guard = self.write.lock();
        self.map.store(Arc::new(PageMap::default()));
    }

    pub fn stats(&self) -> (u64, u64, usize) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
            self.len(),
        )
    }
}

/* ---------------------------- 静态资源 ---------------------------- */

pub struct Asset {
    pub mime: String,
    pub etag: String,
    etag_value: HeaderValue,
    mime_value: HeaderValue,
    identity: Bytes,
    br: Bytes,
    gzip: Bytes,
    /// 小于阈值不预压缩；声明编码时必须与真实字节一致
    compressed: bool,
}

impl Asset {
    fn new(data: Vec<u8>, mime: String) -> Self {
        let identity = Bytes::from(data);
        let compressed = identity.len() >= 512;
        let (br, gzip) = if compressed {
            (Bytes::from(brotli_compress(&identity)), Bytes::from(gzip_compress(&identity)))
        } else {
            (identity.clone(), identity.clone())
        };
        let etag = etag_of(&identity);
        Self {
            etag_value: HeaderValue::from_str(&etag)
                .unwrap_or_else(|_| HeaderValue::from_static("\"0\"")),
            mime_value: HeaderValue::from_str(&mime).unwrap_or_else(|_| {
                HeaderValue::from_static("application/octet-stream")
            }),
            etag,
            mime,
            identity,
            br,
            gzip,
            compressed,
        }
    }

    pub fn respond(&self, headers: &HeaderMap, immutable: bool) -> Response {
        if let Some(inm) = if_none_match(headers) {
            if inm.trim().trim_start_matches("W/") == self.etag {
                let mut res = Response::new(Body::empty());
                *res.status_mut() = StatusCode::NOT_MODIFIED;
                let h = res.headers_mut();
                h.reserve(2);
                h.insert(header::ETAG, self.etag_value.clone());
                h.insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static(if immutable { "public, max-age=31536000, immutable" } else { "public, max-age=3600" }),
                );
                return res;
            }
        }
        let encoding = if self.compressed { pick_encoding(headers) } else { "identity" };
        let body = match encoding {
            "br" => self.br.clone(),
            "gzip" => self.gzip.clone(),
            _ => self.identity.clone(),
        };
        let mut res = Response::new(Body::from(body));
        let h = res.headers_mut();
        h.reserve(5);
        h.insert(header::CONTENT_TYPE, self.mime_value.clone());
        h.insert(header::ETAG, self.etag_value.clone());
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(if immutable { "public, max-age=31536000, immutable" } else { "public, max-age=3600" }),
        );
        h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        if encoding != "identity" {
            h.insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
        }
        res
    }
}

pub struct Assets {
    map: HashMap<String, Asset>,
}

impl Assets {
    pub fn load(dir: &Path) -> Result<Self> {
        let mut map = HashMap::new();
        if dir.exists() {
            collect_assets(dir, dir, &mut map)?;
        }
        Ok(Self { map })
    }

    pub fn get(&self, path: &str) -> Option<&Asset> {
        self.map.get(path)
    }

    pub fn count(&self) -> usize {
        self.map.len()
    }
}

fn collect_assets(root: &Path, dir: &Path, map: &mut HashMap<String, Asset>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_assets(root, &path, map)?;
            continue;
        }
        let rel = path
            .strip_prefix(root)?
            .to_string_lossy()
            .replace('\\', "/");
        let data = std::fs::read(&path)?;
        let mime = mime_guess::from_path(&path)
            .first_or_octet_stream()
            .to_string();
        map.insert(rel, Asset::new(data, mime));
    }
    Ok(())
}

/* ---------------------------- 模板 ---------------------------- */

/// 一门语言一套模板环境：`t` 在环境里绑定到那门语言，
/// 模板不必在每个调用点传语言，渲染时按请求选环境即可。
pub struct Envs {
    zh: Environment<'static>,
    en: Environment<'static>,
}

impl Envs {
    pub fn of(&self, lang: crate::i18n::Lang) -> &Environment<'static> {
        match lang {
            crate::i18n::Lang::Zh => &self.zh,
            crate::i18n::Lang::En => &self.en,
        }
    }
}

pub fn templates(dir: &PathBuf) -> Result<Envs> {
    Ok(Envs {
        zh: build_env(dir, crate::i18n::Lang::Zh)?,
        en: build_env(dir, crate::i18n::Lang::En)?,
    })
}

fn build_env(dir: &PathBuf, lang: crate::i18n::Lang) -> Result<Environment<'static>> {
    let mut env = Environment::new();
    let root = dir.clone();
    env.set_loader(move |name: &str| {
        let path = root.join(name);
        match std::fs::read_to_string(&path) {
            Ok(source) => Ok(Some(source)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(minijinja::Error::new(
                minijinja::ErrorKind::InvalidOperation,
                format!("读取模板 {name} 失败: {err}"),
            )),
        }
    });
    env.set_auto_escape_callback(|name| {
        if name.ends_with(".html") || name.ends_with(".xml") {
            AutoEscape::Html
        } else {
            AutoEscape::None
        }
    });
    env.set_undefined_behavior(UndefinedBehavior::Lenient);
    env.set_trim_blocks(true);
    env.set_lstrip_blocks(true);
    env.add_function("t", move |key: String| -> &'static str {
        crate::i18n::t(lang, &key)
    });
    env.add_global("lang", lang.code());
    env.add_global("lang_short", lang.short());
    env.add_global("lang_next", match lang {
        crate::i18n::Lang::Zh => "en",
        crate::i18n::Lang::En => "zh-CN",
    });
    env.add_global("lang_next_label", match lang {
        crate::i18n::Lang::Zh => "EN",
        crate::i18n::Lang::En => "中文",
    });
    env.add_filter("striptags", |value: String| -> String {
        strip_tags(&value)
    });
    env.add_filter("plain", |value: String| -> String {
        // 先去标签，再把残留的 [文字](链接) 语法收敛成纯文字
        crate::markdown::plain_text(&strip_tags(&value))
    });
    env.add_filter("excerpt", |value: String, limit: usize| -> String {
        let chars: Vec<char> = value.chars().collect();
        if chars.len() <= limit {
            value
        } else {
            let mut out: String = chars[..limit].iter().collect();
            out.push('…');
            out
        }
    });
    Ok(env)
}

/// 去掉 HTML 标签，压缩空白，供 meta 描述使用
pub fn strip_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    let mut last_space = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                if !last_space {
                    out.push(' ');
                    last_space = true;
                }
            }
            _ if in_tag => {}
            c if c.is_whitespace() => {
                if !last_space && !out.is_empty() {
                    out.push(' ');
                    last_space = true;
                }
            }
            c => {
                out.push(c);
                last_space = false;
            }
        }
    }
    out.trim().to_string()
}

pub fn render(
    st: &AppState,
    lang: crate::i18n::Lang,
    name: &str,
    ctx: minijinja::Value,
) -> Result<String> {
    let template = st
        .env
        .of(lang)
        .get_template(name)
        .map_err(|e| anyhow!("模板 {name} 加载失败: {e}"))?;
    template
        .render(ctx)
        .map_err(|e| anyhow!("模板 {name} 渲染失败: {e}"))
}

/* ---------------------------- 响应构造 ---------------------------- */

pub fn cached(
    st: &AppState,
    key: &str,
    headers: &HeaderMap,
    build: impl FnOnce() -> Result<(String, i64, &'static str)>,
) -> Response {
    if let Some(res) = st.cache.get(key, headers) {
        return res;
    }
    st.cache.misses.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    match build() {
        Ok((html, modified, cache_control)) => {
            let page = Arc::new(CachedPage::new(html, modified, cache_control));
            let res = page.respond(headers);
            st.cache.insert(key.to_string(), page);
            res
        }
        Err(err) => {
            tracing::error!("渲染失败 {key}: {err:#}");
            error_page(StatusCode::INTERNAL_SERVER_ERROR, "服务器内部错误")
        }
    }
}

pub fn html_response(html: String, cache_control: &'static str) -> Response {
    let mut res = Response::new(Body::from(html));
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
    res
}

pub fn error_page(status: StatusCode, message: &str) -> Response {
    let body = format!(
        "<!DOCTYPE html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><title>{code}</title>\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <style>body{{margin:0;min-height:100vh;display:grid;place-items:center;background:#faf8f4;color:#1b1a17;\
         font-family:-apple-system,\"PingFang SC\",sans-serif}}main{{text-align:center;padding:40px}}\
         h1{{font-family:Georgia,serif;font-size:5rem;margin:0;color:#a4471c;letter-spacing:-.04em}}\
         p{{color:#565149;margin:12px 0 28px}}a{{color:#a4471c;text-decoration:none;border-bottom:1px solid currentColor}}</style>\
         </head><body><main><h1>{code}</h1><p>{message}</p><a href=\"/\">返回首页</a></main></body></html>",
        code = status.as_u16(),
        // 消息即便当前全是常量也做一次转义：这条路径以后难免会带上动态内容
        message = escape_html(message)
    );
    let mut res = Response::new(Body::from(body));
    *res.status_mut() = status;
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    fn accept(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::ACCEPT_ENCODING, HeaderValue::from_str(value).unwrap());
        h
    }

    /// 小资源不预压缩，绝不能声明 Content-Encoding（浏览器会 ERR_CONTENT_DECODING_FAILED）
    #[test]
    fn small_asset_never_claims_an_encoding() {
        let asset = Asset::new(b"(function(){})".to_vec(), "text/javascript".to_string());
        for ae in ["gzip", "br", "gzip, deflate, br"] {
            let res = asset.respond(&accept(ae), false);
            assert!(
                res.headers().get(header::CONTENT_ENCODING).is_none(),
                "AE={ae} 不该带 content-encoding"
            );
            assert_eq!(res.headers().get(header::VARY).unwrap(), "Accept-Encoding");
        }
    }

    #[tokio::test]
    async fn large_asset_body_matches_declared_encoding() {
        let raw = "<p>正文段落</p>".repeat(200).into_bytes();
        let asset = Asset::new(raw.clone(), "text/html".to_string());

        let plain = asset.respond(&accept("identity"), false);
        let plain_body = to_bytes(plain.into_body(), usize::MAX).await.unwrap();
        assert_eq!(&plain_body[..], &raw[..]);

        let gz = asset.respond(&accept("gzip"), false);
        assert_eq!(gz.headers().get(header::CONTENT_ENCODING).unwrap(), "gzip");
        let gz_body = to_bytes(gz.into_body(), usize::MAX).await.unwrap();
        let mut decoder = flate2::read::GzDecoder::new(&gz_body[..]);
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut decoder, &mut out).unwrap();
        assert_eq!(out, raw);
    }

    /// 极短页面走 CachedPage 也要回退 identity
    #[test]
    fn tiny_page_never_claims_an_encoding() {
        let page = CachedPage::new("ok".to_string(), 0, "no-cache");
        let res = page.respond(&accept("br"));
        assert!(res.headers().get(header::CONTENT_ENCODING).is_none());
    }
}
