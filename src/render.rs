use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::path::{Path, PathBuf};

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
    // 浏览器实际发出来的就这几种，先做常数次比较，省掉 split 与浮点解析
    match raw.trim() {
        "gzip" => return "gzip",
        "br" => return "br",
        "identity" | "" => return "identity",
        "gzip, deflate" => return "gzip",
        "gzip, deflate, br" | "gzip, br" | "br, gzip" | "gzip, deflate, br, zstd" => return "br",
        _ => {}
    }

    // 完整解析：按 q 值取**偏好最高**的那个。
    // 旧写法只判断「出现过」，于是 `gzip;q=1.0, br;q=0.1` 也会选 br ——
    // 声明了偏好却被无视，慢的一方反而赢。
    let mut br_q = 0.0f32;
    let mut gzip_q = 0.0f32;
    let mut star_q = 0.0f32;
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
            "br" => br_q = br_q.max(q),
            "gzip" => gzip_q = gzip_q.max(q),
            "*" => star_q = star_q.max(q),
            _ => {}
        }
    }
    let br = if br_q > 0.0 { br_q } else { star_q };
    let gzip = if gzip_q > 0.0 { gzip_q } else { star_q };
    // 打平时选 br：同样的内容它比 gzip 小一截
    if br > 0.0 && br >= gzip {
        "br"
    } else if gzip > 0.0 {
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
    /// 三种编码下的完整响应头，构造时一次算好。
    /// 命中路径原本要做 4 次 `HeaderMap::insert`（每次哈希 + 值校验 + 可能的扩容），
    /// 现在只做一次 `HeaderMap::clone`（一次分配 + 连续拷贝）。
    headers: [HeaderMap; 3],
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
        let etag_value = HeaderValue::from_str(&etag)
            .unwrap_or_else(|_| HeaderValue::from_static("\"0\""));
        let headers = {
            let build = |encoding: Option<&'static str>| {
                let mut h = HeaderMap::with_capacity(5);
                h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
                h.insert(header::ETAG, etag_value.clone());
                h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
                h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
                if let Some(e) = encoding {
                    h.insert(header::CONTENT_ENCODING, HeaderValue::from_static(e));
                }
                h
            };
            [build(None), build(Some("br")), build(Some("gzip"))]
        };
        Self {
            etag_value,
            etag,
            modified,
            identity,
            br,
            gzip,
            compressed,
            cache_control,
            headers,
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
        let (body, tmpl) = match encoding {
            "br" => (self.br.clone(), &self.headers[1]),
            "gzip" => (self.gzip.clone(), &self.headers[2]),
            _ => (self.identity.clone(), &self.headers[0]),
        };

        let mut res = Response::new(Body::from(body));
        *res.status_mut() = status;
        *res.headers_mut() = tmpl.clone();
        res
    }
}

type PageMap = HashMap<String, Arc<CachedPage>, FastHash>;

/// 分片数。16 片意味着一次写入只需复制 1/16 的表，
/// 而读路径依然是「一次原子装载 + 一次哈希查找」，没有锁。
const CACHE_SHARDS: usize = 16;

/// singleflight 用的构建锁数量：按 key 取模，固定大小，
/// 不会像 `HashMap<String, Mutex>` 那样被随机键撑爆内存。
const BUILD_LOCKS: usize = 64;

struct Shard {
    map: arc_swap::ArcSwap<PageMap>,
    write: Mutex<()>,
}

/// 读路径完全无锁：命中时只做一次原子装载 + 一次哈希查找。
/// 写路径（渲染新页面）按 key 分片串行化。
///
/// 早先是**一张表一把锁**：每次 insert 都把整张表 clone 一遍再换上去，
/// 缓存里几百个页面时一次渲染要多复制几百个 Arc，还把全部写者串成一队。
/// 分片之后复制量降到 1/16，不同分片之间也不再互相等待。
pub struct PageCache {
    shards: Box<[Shard]>,
    /// per-key singleflight：未命中时先按 key 拿构建锁，再双检缓存。
    /// 于是改稿 / 清缓存后涌进来的 N 个请求，只有一个真正渲染 + 压缩，
    /// 其余等锁释放后直接命中，不再重复烧 CPU。
    build_locks: Box<[Mutex<()>]>,
    pub hits: AtomicU64,
    pub misses: AtomicU64,
}

impl PageCache {
    pub fn new() -> Arc<Self> {
        let shards: Vec<Shard> = (0..CACHE_SHARDS)
            .map(|_| Shard {
                map: arc_swap::ArcSwap::from_pointee(PageMap::default()),
                write: Mutex::new(()),
            })
            .collect();
        let build_locks: Vec<Mutex<()>> = (0..BUILD_LOCKS).map(|_| Mutex::new(())).collect();
        Arc::new(Self {
            shards: shards.into_boxed_slice(),
            build_locks: build_locks.into_boxed_slice(),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        })
    }

    #[inline]
    fn shard_of(&self, key: &str) -> &Shard {
        // 缓存键只有几十字节，且 `HashMap::get` 内部本来就会再算一次完整哈希。
        // 分片只需要「够散」而不需要抗碰撞，用首/尾字节 + 长度几次整数运算就够，
        // 省掉命中路径上一整轮 FxHash。
        let b = key.as_bytes();
        let mut x = b.len();
        if let Some(&first) = b.first() {
            x = x.wrapping_mul(31).wrapping_add(first as usize);
        }
        if let Some(&last) = b.last() {
            x = x.wrapping_mul(31).wrapping_add(last as usize);
        }
        &self.shards[x & (CACHE_SHARDS - 1)]
    }

    pub fn len(&self) -> usize {
        self.shards.iter().map(|s| s.map.load().len()).sum()
    }

    /// 命中计数版本（对外服务）
    #[inline]
    pub fn get(&self, key: &str, headers: &HeaderMap) -> Option<Response> {
        // 先把 Arc 取出来再释放装载守卫，避免守卫在 respond 期间一直占着
        let page = self.shard_of(key).map.load().get(key)?.clone();
        self.hits.fetch_add(1, Ordering::Relaxed);
        Some(page.respond(headers))
    }

    /// singleflight 的锁：与分片表用同一套廉价 key 散列，只是取模不同。
    #[inline]
    fn build_lock(&self, key: &str) -> &Mutex<()> {
        let b = key.as_bytes();
        let mut x = b.len().wrapping_mul(131);
        for &c in b.iter().take(32) {
            x = x.wrapping_mul(33).wrapping_add(c as usize);
        }
        &self.build_locks[x & (BUILD_LOCKS - 1)]
    }

    /// 命中直接返回；未命中时同一个 key 只执行一次 `build`。
    /// 返回 `None` 表示构建失败（由调用方决定如何出错误页）。
    pub fn get_or_build<F>(&self, key: &str, headers: &HeaderMap, build: F) -> Option<Response>
    where
        F: FnOnce() -> Option<Arc<CachedPage>>,
    {
        if let Some(res) = self.get(key, headers) {
            return Some(res);
        }
        // 锁被污染时（构建线程 panic）照样继续，不能让一个 panic 卡死整个键
        let _guard = match self.build_lock(key).lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        // 双检：等锁的这段时间里，前一个构建者可能已经把页面放好了
        if let Some(res) = self.get(key, headers) {
            return Some(res);
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let page = build()?;
        let res = page.respond(headers);
        self.insert(key.to_string(), page);
        Some(res)
    }

    /// 静默读取（404 这类不该计入命中率的页面）
    pub fn peek(&self, key: &str) -> Option<Arc<CachedPage>> {
        self.shard_of(key).map.load().get(key).cloned()
    }

    pub fn insert(&self, key: String, page: Arc<CachedPage>) {
        let shard = self.shard_of(&key);
        let _guard = shard.write.lock();
        let mut next = (**shard.map.load()).clone();
        next.insert(key, page);
        shard.map.store(Arc::new(next));
    }

    pub fn clear(&self) {
        for shard in self.shards.iter() {
            let _guard = shard.write.lock();
            shard.map.store(Arc::new(PageMap::default()));
        }
    }

    pub fn stats(&self) -> (u64, u64, usize) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
            self.len(),
        )
    }
}

/* --------------------------- 搜索页缓存 --------------------------- */

/// 搜索页的键是访客随手输入的词，**不能**直接塞进 `PageCache`：
/// 那是无界的，一个爬虫换着关键词刷就能把内存顶到天花板。
/// 这里给一个固定容量的 LRU，满了就淘汰最久没被问过的那个词。
pub struct SearchCache {
    cap: usize,
    inner: Mutex<(VecDeque<String>, HashMap<String, Arc<CachedPage>, FastHash>)>,
}

impl SearchCache {
    pub fn new(cap: usize) -> Self {
        Self {
            cap,
            inner: Mutex::new((VecDeque::new(), HashMap::default())),
        }
    }

    pub fn get(&self, key: &str, headers: &HeaderMap) -> Option<Response> {
        let mut guard = self.inner.lock().ok()?;
        let (order, map) = &mut *guard;
        let page = map.get(key)?.clone();
        // 命中即提到队尾，保证淘汰的永远是最冷的那个词
        if let Some(pos) = order.iter().position(|k| k == key) {
            if let Some(k) = order.remove(pos) {
                order.push_back(k);
            }
        }
        drop(guard);
        Some(page.respond(headers))
    }

    pub fn put(&self, key: String, page: Arc<CachedPage>) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        let (order, map) = &mut *guard;
        if map.insert(key.clone(), page).is_none() {
            order.push_back(key);
        }
        while order.len() > self.cap {
            match order.pop_front() {
                Some(old) => {
                    map.remove(&old);
                }
                None => break,
            }
        }
    }

    pub fn len(&self) -> usize {
        self.inner.lock().map(|g| g.1.len()).unwrap_or(0)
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

/// 语言菜单的一项。`active` 由当前环境所属的语言决定。
#[derive(serde::Serialize)]
struct LangOption {
    code: &'static str,
    label: &'static str,
    short: &'static str,
    active: bool,
}

/// 一门语言一套模板环境：`t` 在环境里绑定到那门语言。
///
/// **按需构建**：八门语言一次性全编译，等于把八份模板 AST 常驻内存，
/// 而实际流量几乎只落在「站点默认语言 + 英文」上。改成 `OnceLock` 后
/// 预热构建两门，其余六门等第一次有人切换过去才编译，内存与启动时间都省下来。
pub struct Envs {
    /// 下标就是 `Lang::index()`
    slots: [OnceLock<Environment<'static>>; 8],
    dir: PathBuf,
}

impl Envs {
    pub fn of(&self, lang: crate::i18n::Lang) -> &Environment<'static> {
        self.slots[lang.index()].get_or_init(|| {
            build_env(&self.dir, lang)
                .unwrap_or_else(|e| panic!("模板环境构建失败 ({:?}): {e:#}", lang))
        })
    }
}

pub fn templates(dir: &PathBuf) -> Result<Envs> {
    // 启动时先验证目录，之后按需构建就不会再因路径问题失败
    if !dir.is_dir() {
        return Err(anyhow!("模板目录不存在: {}", dir.display()));
    }
    let slots: [OnceLock<Environment<'static>>; 8] = std::array::from_fn(|_| OnceLock::new());
    Ok(Envs { slots, dir: dir.clone() })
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
    // 语言菜单：每门语言自己的名字，当前这门打上 active
    let langs: Vec<minijinja::Value> = crate::i18n::Lang::ALL
        .iter()
        .map(|&l| {
            minijinja::Value::from_serialize(LangOption {
                code: l.code(),
                label: l.label(),
                short: l.short(),
                active: l == lang,
            })
        })
        .collect();
    env.add_global("langs", langs);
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
    if let Some(res) = st.cache.get_or_build(key, headers, || match build() {
        Ok((html, modified, cache_control)) => {
            Some(Arc::new(CachedPage::new(html, modified, cache_control)))
        }
        Err(err) => {
            tracing::error!("渲染失败 {key}: {err:#}");
            None
        }
    }) {
        return res;
    }
    error_page(StatusCode::INTERNAL_SERVER_ERROR, "服务器内部错误")
}

pub fn html_response(html: String, cache_control: &'static str) -> Response {
    let mut res = Response::new(Body::from(html));
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
    res
}

pub fn error_page(status: StatusCode, message: &str) -> Response {
    error_page_lang(status, crate::i18n::Lang::Zh, message)
}

/// 错误页也分语言。样式走外置的 /assets/error.css——
/// 内联 <style> 在 style-src 'self' 的 CSP 下会被拦掉，页面会变成一篇裸文本。
pub fn error_page_lang(
    status: StatusCode,
    lang: crate::i18n::Lang,
    message: &str,
) -> Response {
    let body = format!(
        "<!DOCTYPE html><html lang=\"{lang}\"><head><meta charset=\"utf-8\"><title>{code}</title>\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <link rel=\"stylesheet\" href=\"/assets/error.css\">\
         </head><body><main><h1>{code}</h1><p>{message}</p><a href=\"/\">{home}</a></main></body></html>",
        lang = lang.code(),
        code = status.as_u16(),
        home = crate::i18n::t(lang, "notfound.home"),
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

    /// 32 个请求同时撞上一个空缓存：只允许渲染一次。
    /// 旧实现没有 singleflight，这里会渲染 32 遍（含 32 次 brotli + gzip）。
    #[test]
    fn singleflight_builds_only_once_under_a_stampede() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        use std::sync::Barrier;
        use std::time::Duration;

        const N: usize = 32;
        let cache = PageCache::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(N));
        let mut handles = Vec::with_capacity(N);
        for _ in 0..N {
            let cache = cache.clone();
            let calls = calls.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                cache.get_or_build("index:1", &HeaderMap::new(), || {
                    calls.fetch_add(1, AtomicOrdering::SeqCst);
                    // 故意放大构建窗口，确保所有线程都撞进 miss 分支
                    std::thread::sleep(Duration::from_millis(25));
                    Some(Arc::new(CachedPage::new(
                        "<p>首页内容</p>".repeat(200),
                        0,
                        "public, max-age=60",
                    )))
                })
            }));
        }
        for h in handles {
            assert!(h.join().unwrap().is_some());
        }
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);
        // 后续全部命中，miss 只记了一次
        assert_eq!(cache.misses.load(Ordering::Relaxed), 1);
    }

    /// 不同 key 不该全被同一把构建锁串成一队（64 把锁按 key 散列）。
    #[test]
    fn build_locks_are_spread_across_keys() {
        let cache = PageCache::new();
        let mut seen = std::collections::HashSet::new();
        for i in 0..128 {
            seen.insert(cache.build_lock(&format!("post:{i}")) as *const Mutex<()>);
        }
        assert!(seen.len() > 1, "所有 key 都落到同一把锁上了");
    }

    /// 预构建的头模板必须覆盖三种编码，且命中路径不再遗漏 Vary。
    #[test]
    fn header_templates_cover_all_encodings() {
        let page = CachedPage::new("<p>正文</p>".repeat(200), 0, "public, max-age=60");
        for (enc, expect) in [("identity", None), ("br", Some("br")), ("gzip", Some("gzip"))] {
            let res = page.respond(&accept(enc));
            let h = res.headers();
            assert_eq!(h.get(header::CONTENT_TYPE).unwrap(), "text/html; charset=utf-8");
            assert_eq!(h.get(header::VARY).unwrap(), "Accept-Encoding");
            assert_eq!(h.get(header::CACHE_CONTROL).unwrap(), "public, max-age=60");
            assert!(h.get(header::ETAG).is_some());
            assert_eq!(h.get(header::CONTENT_ENCODING).map(|v| v.to_str().unwrap()), expect);
        }
    }

    /// q 值是「偏好」，不是「出现过」。旧实现只要出现过 br 就选 br，
    /// 于是 `gzip;q=1.0, br;q=0.1` 也会被无视偏好压成 br。
    #[test]
    fn honours_quality_values() {
        assert_eq!(pick_encoding(&accept("gzip;q=1.0, br;q=0.2")), "gzip");
        assert_eq!(pick_encoding(&accept("br;q=0.2, gzip;q=1.0")), "gzip");
        assert_eq!(pick_encoding(&accept("br;q=1.0, gzip;q=0.2")), "br");
        assert_eq!(pick_encoding(&accept("br;q=0, gzip")), "gzip");
        assert_eq!(pick_encoding(&accept("br;q=0")), "identity");
        assert_eq!(pick_encoding(&accept("*")), "br");
        // 浏览器真实发出来的那几种走快路径
        assert_eq!(pick_encoding(&accept("gzip, deflate, br")), "br");
        assert_eq!(pick_encoding(&accept("gzip, deflate")), "gzip");
        assert_eq!(pick_encoding(&accept("identity")), "identity");
    }
}
