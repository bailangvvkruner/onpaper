mod admin;
mod archive;
mod backup;
mod guard;
mod i18n;
mod i18n_extra;
mod importer;
mod markdown;
mod media;
mod model;
mod render;
mod safe;
mod sanitize;
mod security;
mod seed;
mod smart;
mod store;
mod util;
mod views;
mod web;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use arc_swap::ArcSwap;
use axum::extract::{DefaultBodyLimit, Request};
use axum::http::{header, HeaderName, HeaderValue};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;

use model::SiteData;

pub struct Config {
    pub addr: SocketAddr,
    pub data_dir: PathBuf,
    pub base_url: String,
    pub admin_user: String,
    pub admin_pass: Option<String>,
    /// 只有显式开启时才信任 X-Forwarded-For，默认关闭以防限流被绕过
    pub trust_proxy: bool,
    /// 信任几层反代：XFF 自右向左数第 N 个才是客户端（默认 1）
    pub trusted_hops: usize,
    /// base_url 是 https 时给 Cookie 加 Secure、给响应加 HSTS
    pub secure: bool,
    /// 是否在响应头里带 Server-Timing（默认关闭，格式化浮点数在热路径上很贵）
    pub timing: bool,
}

/// 全局状态。外面只包一层 `Arc`：每个请求都要 clone 一次状态，
/// 12 个 `Arc` 字段逐个 clone/drop 就是 24 次原子操作，
/// 火焰图里这一项占了 10%——包成单层之后只剩 1 次。
#[derive(Clone)]
pub struct AppState(Arc<Inner>);

pub struct Inner {
    pub cfg: Arc<Config>,
    pub store: Arc<store::Store>,
    pub data: Arc<ArcSwap<SiteData>>,
    pub cache: Arc<render::PageCache>,
    /// 搜索页的有界 LRU：键是访客输入，不能进无界的 PageCache
    pub search: render::SearchCache,
    pub env: Arc<render::Envs>,
    pub assets: Arc<render::Assets>,
    pub media: Arc<media::MediaIndex>,
    pub sessions: Arc<security::SessionStore>,
    pub login: Arc<guard::LoginGuard>,
    pub shield: Arc<guard::Shield>,
    pub views: Arc<views::ViewCounter>,
    pub started: Instant,
}

impl std::ops::Deref for AppState {
    type Target = Inner;
    #[inline]
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl AppState {
    /// 写操作之后重建内存索引并清空页面缓存
    /// 重建索引，并把公开页面重新预热。
    ///
    /// 读库 + 解析全部正文是纯阻塞活。以前它直接在 async 线程上跑：
    /// 站长点一次保存，所有正在读的请求就跟着排队等这一次全量重建。
    /// 现在丢给 blocking 线程池，await 回来后数据已经换好 ——
    /// 顺序没变（保存完立刻重定向能看到新内容），但 worker 不再被占住。
    pub async fn reload(&self) {
        let st = self.clone();
        if let Err(err) = tokio::task::spawn_blocking(move || st.reload_blocking()).await {
            tracing::error!("重建索引任务失败: {err}");
        }
    }

    fn reload_blocking(&self) {
        match store::load_site(&self.store) {
            Ok(data) => {
                self.data.store(Arc::new(data));
                self.cache.clear();
                // 预热本来就在 blocking 线程里，直接跑，不再多套一层
                web::prewarm(self);
            }
            Err(err) => tracing::error!("重建索引失败: {err:#}"),
        }
    }

    /// 对外的站点基地址。**绝不回落到监听地址**——监听地址常常是
    /// `127.0.0.1:8080` 或内网端口，写进 RSS / Sitemap 就等于把源站
    /// 的内网坐标公开（挂 CDN 之后更是直接被绕过）。
    ///
    /// 优先级：后台「站点地址」→ 环境变量 ONPAPER_BASE_URL → 空。
    /// 为空时 RSS / Sitemap 一律输出站内相对路径，宁可少一点绝对链接，
    /// 也不把服务器信息带出去。
    pub fn base_url(&self) -> String {
        let data = self.data.load();
        let configured = data.settings.base_url.trim().trim_end_matches('/');
        if !configured.is_empty() {
            return configured.to_string();
        }
        self.cfg.base_url.trim().trim_end_matches('/').to_string()
    }
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn env_flag(key: &str) -> bool {
    matches!(
        env_or(key, "").trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "onpaper=info,tower_http=warn".into()),
        )
        .with_target(false)
        .compact()
        .init();

    // panic 只影响当前请求：记录位置，别让 stderr 里只剩一段裸 panic 输出
    std::panic::set_hook(Box::new(|info| {
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "未知错误".to_string());
        tracing::error!(target: "onpaper::panic", "请求处理中断 @ {}：{}", at, msg);
    }));

    let workers = std::env::var("ONPAPER_WORKERS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4));

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .thread_name("onpaper-worker")
        .enable_all()
        .build()?;

    tracing::info!("运行时启动：{workers} 个工作线程");
    runtime.block_on(run())
}

async fn run() -> anyhow::Result<()> {
    let data_dir = PathBuf::from(env_or("ONPAPER_DATA", "./data"));
    std::fs::create_dir_all(&data_dir)?;

    let addr: SocketAddr = env_or("ONPAPER_ADDR", "0.0.0.0:8080").parse()?;
    // 默认留空：监听地址不等于对外地址，拿它拼绝对链接会把源站坐标写进 RSS
    let base_url = env_or("ONPAPER_BASE_URL", "");
    let admin_user = env_or("ONPAPER_ADMIN_USER", "admin");
    let admin_pass = std::env::var("ONPAPER_ADMIN_PASS").ok();

    let store = store::Store::open(&data_dir)?;
    let settings = store::ensure_settings(&store)?;

    let seeded = store::seed_if_empty(&store)?;
    if seeded {
        tracing::info!("首次启动，已写入演示内容");
    }

    // 创建管理员账号；未指定密码时随机生成并落盘
    let created = store::ensure_admin(
        &store,
        &admin_user,
        admin_pass.as_deref().unwrap_or("__random__"),
    )?;
    let mut generated = None;
    if created && admin_pass.is_none() {
        let password = security::random_hex(6);
        let hash = security::hash_password(&password)?;
        store.save_user(&model::User {
            username: admin_user.clone(),
            password_hash: hash,
            created_at: util::now_secs(),
        })?;
        std::fs::write(data_dir.join("initial-admin.txt"), format!("{admin_user}\n{password}\n"))?;
        generated = Some(password);
    }

    let site = store::load_site(&store)?;
    let templates_dir = std::env::current_dir()?.join("templates");
    let assets_dir = std::env::current_dir()?.join("assets");
    if !templates_dir.exists() {
        tracing::error!("找不到模板目录: {}", templates_dir.display());
    }
    let env_handle = render::templates(&templates_dir)?;
    // 预热一次，尽早暴露模板语法错误
    let _ = env_handle
        .of(i18n::Lang::Zh)
        .get_template("index.html")
        .map(|t| t.source().len());

    let assets = render::Assets::load(&assets_dir)?;
    let media_index = Arc::new(media::MediaIndex::load(&data_dir));
    // HTTPS 也可能由反向代理终止，此时 base_url 为空也要能给 Cookie 加 Secure
    let secure = env_flag("ONPAPER_SECURE") || base_url.starts_with("https://");

    let state = AppState(Arc::new(Inner {
        cfg: Arc::new(Config {
            addr,
            data_dir: data_dir.clone(),
            base_url: base_url.clone(),
            admin_user: admin_user.clone(),
            admin_pass: admin_pass.clone(),
            trust_proxy: env_flag("ONPAPER_TRUST_PROXY"),
            trusted_hops: env_or("ONPAPER_TRUSTED_HOPS", "1").trim().parse().unwrap_or(1),
            secure,
            timing: env_flag("ONPAPER_TIMING"),
        }),
        store: store.clone(),
        data: Arc::new(ArcSwap::from_pointee(site)),
        cache: render::PageCache::new(),
        search: render::SearchCache::new(256),
        env: Arc::new(env_handle),
        assets: Arc::new(assets),
        media: media_index,
        sessions: security::SessionStore::new(store.clone(), secure),
        login: guard::LoginGuard::new(),
        shield: guard::Shield::new(
            env_or("ONPAPER_RATE_DYNAMIC", "600").parse().unwrap_or(600),
            env_or("ONPAPER_RATE_ASSETS", "2400").parse().unwrap_or(2400),
        ),
        views: Arc::new(views::ViewCounter::new()),
        started: Instant::now(),
    }));

    // 后台任务：每小时清理过期会话 + 登录失败计数
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(3600));
            loop {
                ticker.tick().await;
                let removed = state.sessions.gc();
                state.login.gc();
                if removed > 0 {
                    tracing::info!("清理过期会话 {removed} 条");
                }
            }
        });
    }

    // 后台任务：每日本地快照，保留最近 7 份
    {
        let state = state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            loop {
                let data = state.data.load_full();
                match backup::write_snapshot(&state.cfg.data_dir, &data, &state.media.list()) {
                    Ok(name) => tracing::info!("已生成每日快照 {name}"),
                    Err(err) => tracing::warn!("生成快照失败: {err:#}"),
                }
                tokio::time::sleep(std::time::Duration::from_secs(24 * 3600)).await;
            }
        });
    }

    // 启动即预热：所有公开页面提前渲染 + 预压缩，首位访客也是缓存命中
    {
        let state = state.clone();
        tokio::task::spawn_blocking(move || web::prewarm(&state));
    }

    // 后台默认只允许 8MB 表单；上传与导入各自放宽，避免一个全局 600MB 的口子
    let protected = Router::new()
        .route("/admin", get(admin::dashboard))
        .route("/admin/posts", get(admin::posts_list))
        .route("/admin/posts/new", get(admin::post_new))
        .route("/admin/posts/{id}/edit", get(admin::post_edit))
        .route("/admin/posts/save", post(admin::post_save))
        .route("/admin/posts/{id}/delete", post(admin::post_delete))
        .route("/admin/preview", post(admin::preview))
        .route("/admin/media", get(admin::media_page))
        .route("/admin/media/delete", post(admin::media_delete))
        .route("/admin/import", get(admin::import_page))
        .route(
            "/admin/import/smart",
            post(admin::smart_preview).layer(DefaultBodyLimit::max(10 * 1024 * 1024)),
        )
        .route(
            "/admin/import/format",
            post(admin::smart_format).layer(DefaultBodyLimit::max(10 * 1024 * 1024)),
        )
        .route("/admin/backup", get(admin::backup_page))
        .route("/admin/backup/snapshot", post(admin::backup_snapshot))
        .route("/admin/backup/file/{name}", get(admin::backup_download))
        .route("/admin/backup/export.json", get(admin::backup_json))
        .route("/admin/backup/export.zip", get(admin::backup_zip))
        .route(
            "/admin/backup/import",
            post(admin::backup_import).layer(DefaultBodyLimit::max(128 * 1024 * 1024)),
        )
        .route("/admin/settings", get(admin::settings_page))
        .route("/admin/settings/save", post(admin::settings_save))
        .route("/admin/password", post(admin::password_save))
        .route(
            "/admin/upload",
            post(admin::upload).layer(DefaultBodyLimit::max(600 * 1024 * 1024)),
        )
        .route("/admin/cache/clear", post(admin::cache_clear))
        .route("/admin/logout", post(admin::logout))
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), admin::require_admin));

    let app = Router::new()
        .route("/", get(web::index))
        .route("/page/{page}", get(web::index))
        .route("/post/{slug}", get(web::post_detail))
        .route("/p/{slug}", get(web::page_detail))
        .route("/tag/{slug}", get(web::tag_detail))
        .route("/tags", get(web::tags_index))
        .route("/archive", get(web::archive))
        .route("/search", get(web::search))
        // 页面是缓存直出的，浏览量必须单独取一次，否则永远是渲染那一刻的数字
        .route("/views/{id}", get(web::views_json))
        .route("/feed.xml", get(web::feed))
        // 老读者的订阅地址五花八门，别名一律指向同一个 feed，
        // 从 WordPress / Hexo 迁过来的订阅不会断
        .route("/rss.xml", get(web::feed))
        .route("/atom.xml", get(web::feed))
        .route("/feed", get(web::feed))
        .route("/rss", get(web::feed))
        .route("/sitemap.xml", get(web::sitemap))
        .route("/robots.txt", get(web::robots))
        .route("/manifest.webmanifest", get(web::manifest))
        .route("/favicon.svg", get(web::favicon))
        .route("/favicon.ico", get(web::favicon))
        .route("/healthz", get(web::health))
        .route("/lang/{code}", get(web::set_lang))
        .route("/assets/{*path}", get(web::asset))
        .route("/uploads/{*path}", get(web::upload_file))
        .route("/admin/login", get(admin::login_page).post(admin::login_submit))
        .merge(protected)
        .fallback(web::fallback)
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), security_headers))
        // 最外层：被限速拦下的请求连模板渲染、安全头拼装的成本都不用付
        .layer(middleware::from_fn_with_state(state.clone(), guard::shield_middleware))
        .with_state(state);

    // 监听套接字上设 TCP_NODELAY，accept 出来的每条连接都会继承。
    // 一个页面要发十几个小响应，开着 Nagle 每个都得等对端 ACK 才发下一段——
    // 回环上感觉不到，真实网络 RTT 30ms 时首屏会平白多等好几十毫秒。
    // Go 的 net/http 默认就开，这里补上。
    let sock = if addr.is_ipv4() {
        tokio::net::TcpSocket::new_v4()?
    } else {
        tokio::net::TcpSocket::new_v6()?
    };
    sock.set_reuseaddr(true)?;
    sock.set_nodelay(true)?;
    sock.bind(addr)?;
    let listener = sock.listen(1024)?;

    tracing::info!("──────────────────────────────────────────");
    tracing::info!("  纸上 · OnPaper 已启动");
    tracing::info!("  监听      http://{addr}");
    tracing::info!("  数据目录  {}", data_dir.display());
    tracing::info!("  站点标题  {}", settings.title);
    tracing::info!("  管理员    {admin_user}");
    if let Some(password) = generated {
        tracing::warn!("  初始密码  {password}   （已写入 data/initial-admin.txt）");
    }
    tracing::info!("  演示数据  {}", if seeded { "已写入" } else { "已存在，跳过" });
    tracing::info!(
        "  反向代理  {}",
        if env_flag("ONPAPER_TRUST_PROXY") { "信任 X-Forwarded-For" } else { "不信任转发头（直连部署）" }
    );
    tracing::info!("──────────────────────────────────────────");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    tracing::info!("服务已优雅退出");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("收到退出信号，正在停止接收新请求");
}

/// 统一安全响应头 + 服务端耗时
async fn security_headers(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let started = if state.cfg.timing { Some(Instant::now()) } else { None };
    // 静态资源不需要文档级安全头，少写 5 个头就少 5 次哈希插入
    let lean = req.uri().path().starts_with("/assets/");
    let mut res = next.run(req).await;

    let headers = res.headers_mut();
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if !lean {
        // 页面正文随语言变化（Cookie / Accept-Language），共享缓存必须知道这件事，
        // 否则 CDN 上中文页会被喂给英文用户
        if headers
            .get(header::CONTENT_TYPE)
            .map(|ct| ct.as_bytes().starts_with(b"text/html"))
            .unwrap_or(false)
        {
            headers.insert(
                header::VARY,
                HeaderValue::from_static("Accept-Encoding, Cookie"),
            );
            // 只给文档加：媒体文件要允许站外引用（RSS 阅读器、图床），
            // 加了 same-origin 会把热链和订阅里的图一起挡掉
            headers.insert(
                HeaderName::from_static("cross-origin-resource-policy"),
                HeaderValue::from_static("same-origin"),
            );
        }
        headers.insert(
            HeaderName::from_static("x-permitted-cross-domain-policies"),
            HeaderValue::from_static("none"),
        );
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN"));
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("strict-origin-when-cross-origin"),
        );
        headers.insert(
            HeaderName::from_static("permissions-policy"),
            HeaderValue::from_static("geolocation=(), microphone=(), camera=(), payment=()"),
        );
        headers.insert(
            HeaderName::from_static("cross-origin-opener-policy"),
            HeaderValue::from_static("same-origin"),
        );
        headers.insert(
            HeaderName::from_static("x-dns-prefetch-control"),
            HeaderValue::from_static("off"),
        );
        // 前台与后台统一收紧：内联脚本与内联样式都已外置，
        // style-src 也不再需要 unsafe-inline（模板里的行内 style 已换成 class）
        if !headers.contains_key(header::CONTENT_SECURITY_POLICY) {
            headers.insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(
                    "default-src 'self'; script-src 'self'; style-src 'self'; \
                     img-src 'self' data: blob:; media-src 'self' blob:; font-src 'self'; \
                     connect-src 'self'; object-src 'none'; frame-src 'none'; \
                     worker-src 'none'; manifest-src 'self'; base-uri 'none'; \
                     form-action 'self'; frame-ancestors 'self'",
                ),
            );
        }
    }
    if state.cfg.secure {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        );
    }
    if let Some(started) = started {
        if let Ok(value) = HeaderValue::from_str(&format!("total;dur={:.1}", started.elapsed().as_secs_f64() * 1000.0)) {
            headers.insert(HeaderName::from_static("server-timing"), value);
        }
    }
    res
}
