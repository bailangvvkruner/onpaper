# OnPaper · 纸上

[![CI](https://github.com/q815881722/onpaper/actions/workflows/ci.yml/badge.svg)](https://github.com/q815881722/onpaper/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

一个用纯 Rust 写的自托管博客引擎。目标不是功能最多，而是**在极小体积内做到极低延迟与高并发**。

```
Rust 1.100 · axum 0.8 · tokio · redb · minijinja · pulldown-cmark
零 C 依赖 · 单二进制 · 内存索引 · 预压缩页面缓存
```

![首页](docs/home.jpg)

<details>
<summary>更多截图（深色模式 / 文章页 / 后台导入 / 手机）</summary>

![深色模式](docs/dark.jpg)
![文章页](docs/post.jpg)
![智能导入](docs/admin-import.jpg)
![识别预览](docs/smart-preview.jpg)
<img src="docs/mobile.jpg" width="320" alt="手机端">

</details>

---

## 一、它是什么

类似 Halo 的自托管博客：前台展示 + 后台写作，但不带插件市场、不带主题系统、不带工作流引擎。

**前台**：首页分页、文章页（目录/上下篇/阅读进度）、标签页、归档、搜索、独立页面、RSS、Sitemap、robots.txt、404、中英双语切换
**后台**：登录（argon2id + 会话 Cookie）、仪表盘、文章增删改、草稿、独立页面、标签、图片上传、站点设置、改密码、**粘贴即排版**、**旧站一键迁移**（Kite / Hugo / Halo / Hexo / Jekyll / Ghost / WordPress / RSS，只搬内容不搬凭据）、中英双语界面

## 二、性能是怎么做到的

这不是一句「用了 Rust 所以快」，而是八个具体决定：

| 决定 | 效果 |
| --- | --- |
| **全量内存索引**：启动时把文章读进 `ArcSwap<SiteData>`，请求路径零数据库访问 | 读请求不再触碰磁盘与锁竞争 |
| **无锁页面缓存**：缓存表本身也是 `ArcSwap<HashMap>`，读路径只做一次原子装载 + 一次 FxHash 查找 | 400 并发下没有读写锁争用，无锁自旋 |
| **启动预热**：进程起来后立刻把首页、全部文章页、独立页面渲染并预压缩好 | 第一位访客也是缓存命中，冷启动首字节 0.5 ms |
| **改稿即预热**：写操作重建索引后异步预热，不阻塞保存请求 | 发布瞬间的流量洪峰也不会打穿缓存 |
| **预压缩双份字节**：缓存时就压好 brotli 与 gzip，按 `Accept-Encoding` 直接取 | 省掉每请求的压缩 CPU，命中时几乎是 memcpy |
| **304 协商**：`If-None-Match` 命中直接返回空体 | 回访用户带宽接近 0 |
| **纯 Rust 存储 redb**：MVCC 单文件，无 C 依赖、无连接池 | 写入不阻塞读，二进制可静态分发 |
| **读路径零分配**：首页第一页用 `&'static str` 当缓存键，浏览量用原子计数器而非互斥表 | 每请求少一次堆分配、少一次加锁 |

外加：`lto=fat` + `codegen-units=1` + `panic=unwind`，多线程 tokio 运行时按 CPU 核心数启动，静态资源启动时载入内存并预压缩。响应头里也不再做 `Server-Timing` 的浮点格式化（需要时用 `ONPAPER_TIMING=1` 打开），静态资源只回必要的头。

> `panic` 用 `unwind` 而不是 `abort`：一次请求里的意外只该结束那条连接，而不是让整个进程被信号杀掉、靠 systemd 重启。这条不是理论洁癖——曾经有个摘要截断把中文标点切成半个字符，一次后台粘贴就让整站重启了一轮，`NRestarts` 计数器涨到 14。

### 实测（2 核 Xeon 8269CY / 2GB 内存 / Loopback）

这一版换了更严格的测法：wrk 只用 1 个线程（避免压测机自己抢满两个核），并发 100，取多次的中位数。

| 场景 | 并发 | 吞吐 | p50 | p99 |
| --- | --- | --- | --- | --- |
| 首页（缓存命中 + brotli） | 100 | 49,410 req/s | 1.71 ms | 6.19 ms |
| 文章页（缓存命中，identity） | 100 | 37,340–39,137 req/s | 2.15 ms | 7.0 ms |
| 缓存预热 | — | 8 个页面 / 16 ms | — | — |
| 清空缓存后首字节 | 1 | 首页 0.57 ms / 文章页 2.3 ms | — | — |

体积：首页 7.4 KB → brotli 2.2 KB；文章页 10.3 KB → brotli 3.4 KB；归档 4.6 KB → brotli 1.5 KB；回访走 304，响应体 0 字节。空闲 RSS 16 MB，二进制 7.3 MB（strip 后）。

> 这台机器是共享 2 vCPU，邻居一忙数字会掉 30% 以上，所以看趋势比看绝对值更靠谱。同一次运行里，`/healthz`（不碰缓存）与文章页的差值约 5–7 µs，那就是命中缓存的完整开销。

加上全站限速层之后用 `wrk -t2 -c200 -d12s` 复测：文章页 31,011 req/s、brotli 文章页 31,291 req/s、首页 29,080 req/s、CSS 22,067 req/s、`/healthz` 43,558 req/s，每请求 CPU 约 29–51 µs；清空缓存后首字节 0.47–0.67 ms。限速层每请求只多一次分片锁的计数，热路径开销可忽略。

### 双语 + 安全头之后的复测（同机 A/B）

上一版之后又做了三件事：限速热路径去掉每请求的全局锁、响应头改成启动时预构建的 `HeaderValue`、页面上多了双语和安全头。为了不拿「感觉更快了」糊弄自己，把改动前的提交单独编译了一份，两个二进制在同一台机器、同一份数据上交替压测：

| 场景 | 改动前 | 改动后 | 结论 |
| --- | --- | --- | --- |
| 首页（identity，c=200） | 49,867 req/s，23.1 µs/req | 50,174 req/s，25.5 µs/req | 吞吐 +0.6%，落在噪声内 |
| 文章页（identity，c=200） | 47,533 req/s，25.9 µs/req | 56,858 req/s，21.4 µs/req | 最好的一轮 +19.6%，重复测只有 +7～10% |
| 首页（gzip） | 44,903 req/s，27.0 µs/req | 58,425 req/s，20.4 µs/req | 最好的一轮 +30%，重复测 +4～8% |
| 素材 CSS | 52,124 req/s，23.5 µs/req | 53,379 req/s，22.7 µs/req | 持平 |

**同一份二进制连测两轮，每请求 CPU 就从 24.9 µs 跳到 28.0 µs**——这台 2 vCPU 是共享的，邻居一忙整体±15%。所以诚实的结论是：**页路径的吞吐提升在 5–10% 量级，但被噪声盖住，不能宣称「快了一倍」**；真正确定的是限速路径不再有每请求的锁（旧实现所有请求抢同一个分片 `Mutex`，新实现是原子计数 + 线程本地 8 项缓存，同一 IP 的第二次请求起完全不进临界区），这在多 IP 高并发下才有体现，单机回环压测看不到。

前端指标（4× CPU + 1.6 Mbps 节流）：**CLS 0**、LCP 2.6 s、单个长任务 54 ms、交互延迟最大 128 ms、DOM 节点 137。语言按钮只占一行、不参与重排，所以没有带来任何布局位移。

### 火焰图：钱花在哪儿

不靠猜。单独编一份带 DWARF 与帧指针的二进制（`CARGO_PROFILE_RELEASE_DEBUG=1 RUSTFLAGS='-C force-frame-pointers=yes'`，注意 `strip` 要关掉，否则 `perf` 连符号都找不到），`perf record -F 199 -g --call-graph dwarf` 采 30 秒，`stackcollapse-perf.pl` + `rustfilt` 还原成可读栈，最后画图：

- 优化前：[docs/perf/flame-before.svg](docs/perf/flame-before.svg)
- 优化后：[docs/perf/flame-after.svg](docs/perf/flame-after.svg)

首页在 200 并发下的自身耗时分布（占全部采样）：

| 位置 | 优化前 | 优化后 | 说明 |
| --- | --- | --- | --- |
| `AppState::clone` | 5.0% | 1.1% | 每个请求 clone 一次状态，原来是 12 个 `Arc` 字段逐个克隆 |
| `drop_glue::<AppState>` | 5.3% | 0.5% | 请求结束时同样 12 次原子减 |
| `malloc` + `cfree` + `realloc` | 5.4% | 5.2% | 主要来自 hyper 的读写缓冲 |
| `clear_page_erms`（内核清零页） | 6.4% | 6.3% | 全在 `write` 系统调用里，是发送缓冲的页分配，不是堆 |
| `shield_middleware`（限速） | 25.4% | 21.5% | 含下游整条链路，自身只有原子计数与线程本地查表 |
| `security_headers` | 19.6% | 18.3% | 12 个静态头逐个插入，名字都是常量 |

**最值得改的一处很反直觉**：不是业务代码，是状态的克隆。12 个字段各自 `Arc::clone` 再各自 drop，一个请求就是 24 次原子操作。把 `AppState` 改成 `AppState(Arc<Inner>)`，克隆变成 1 次原子加，火焰图里那 10.3% 直接掉到 1.6%。

另一处不体现在火焰图、但真实网络里很要命的是 **TCP_NODELAY**：hyper 默认不碰这个选项，一个页面要发十几个小响应，开着 Nagle 每个响应都得等对端 ACK 才发下一段，RTT 30 ms 时首屏就平白多等几十毫秒。改成在监听套接字上 `set_nodelay(true)`（accept 出来的连接会继承），回环压测看不出来，真机才有差别。Go 的 `net/http` 默认就开着，不补上就是白送。

改完用同一份数据、同一端口、新旧二进制交替跑 5 轮（每轮 3 次 8 秒取最好）：

| 轮次 | 新版 req/s | 旧版 req/s | 差值 |
| --- | --- | --- | --- |
| 1 | 43,422 | 39,041 | +11.2% |
| 2 | 42,063 | 37,888 | +11.0% |
| 3 | 40,744 | 38,421 | +6.0% |
| 4 | 43,374 | 36,630 | +18.4% |
| 5 | 39,154 | 37,460 | +4.5% |
| 中位 | **41,752** | **37,888** | **+10.2%** |

p99 同时从 11.3 ms 降到 10.6 ms。这次和上一轮不同：上一轮的改动被机器噪声盖住了，这一轮 5 轮里 4 轮都赢，且赢的幅度和火焰图上少掉的 8.7 个百分点对得上。

### 内存：heaptrack 说什么

`heaptrack` 挂在同一路负载下（`wrk -t1 -c4 -d12s`，heaptrack 本身会把程序拖慢十倍，所以并发降下来）：

| 指标 | 数值 |
| --- | --- |
| 采样时长 | 58.7 s |
| 分配次数 | 6,472,149 次（110,274 次/秒） |
| 临时分配 | 857,845 次 |
| 峰值堆占用 | 20.80 MB |
| 峰值 RSS（含 heaptrack 开销） | 31.90 MB |
| 全程未释放 | 100.58 KB |

两个结论：

1. **峰值堆的 96% 是一次性的**：`argon2` 计算口令哈希时按参数申请 19.92 MB，只发生 141 次（登录/建号），和请求量无关。也就是说 2 GB 的机器上，这个博客的常驻内存只有 16 MB 上下，剩下的都是内核页缓存。
2. **没有泄漏**：跑了 6.47M 次分配之后只留下 100 KB，是进程生命周期内的一次性结构。分配次数看着多，但除以请求数约 60～70 次/请求，属于 hyper + axum 的正常水平。

## 三、目录结构

```
src/
  main.rs       启动、路由表、安全响应头、优雅退出
  model.rs      Post / Settings / User / 模板视图对象
  store.rs      redb 封装、内存索引构建、种子数据
  render.rs     模板环境、页面缓存、压缩、静态资源
  web.rs        前台路由
  admin.rs      后台路由与鉴权
  security.rs   密码哈希、会话、CSRF 双重提交
  guard.rs      全站限速、登录防爆破、Argon2 并发闸门、安全日志
  i18n.rs       中英文案表、语言判定、后台任务的语言上下文
  sanitize.rs   HTML 白名单过滤（含实体解码，防协议绕过）
  archive.rs    自写 ZIP 读写（单条目/总量/条目数三重上限）
  backup.rs     JSON 全量备份与 Markdown ZIP 导入导出
  media.rs      文件头嗅探、图片尺寸探测、懒加载增强
  markdown.rs   Markdown 渲染 + 目录 + 摘要 + 阅读时长
  smart.rs      智能识别：富文本/纯文本 → Markdown，标题摘要标签推断，内联图抽取
  importer.rs   Kite / Hugo / Halo / Hexo / Jekyll / Ghost / WordPress / RSS 一键迁移
  safe.rs       不可信输入的兜底边界（解析 panic 收敛成一次失败）
  seed.rs       首次启动的演示文章
  util.rs       时间与体积格式化
  views.rs      进程内浏览量统计
templates/      minijinja 模板（自动转义）
assets/         CSS / JS（启动时载入内存）
Dockerfile      多阶段构建
docker-compose.yml
deploy/         systemd unit 与一键安装脚本
tools/          压测、渗透、导入测试、性能与截图脚本
.github/        CI：单元测试 + 构建 + 容器冒烟
```

## 四、跑起来

最快的方式是 Docker，一条命令起来，**默认账号 `admin` / 密码 `admin`**：

```bash
git clone https://github.com/q815881722/onpaper.git
cd onpaper
docker compose up -d --build
```

打开 `http://localhost:8080`，后台在 `/admin`。

> 生产环境请先把默认密码改掉：登录后台 → 设置 → 修改密码。也可以用 `.env` 预先指定
> （`ONPAPER_ADMIN_PASS=你的密码`，**只在数据库还没有管理员时生效**）。

不用 Docker 就直接编译：

```bash
cargo build --release
./target/release/onpaper
```

默认监听 `0.0.0.0:8080`，数据写入 `./data`。

首次启动会：
1. 建库并写入几篇演示文章
2. 创建管理员账号 `admin`
3. 密码取 `ONPAPER_ADMIN_PASS`；没设就**随机生成**，打印在日志里，同时写入 `data/initial-admin.txt`

后台地址：`http://<host>:8080/admin`

## 五、环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `ONPAPER_ADDR` | `0.0.0.0:8080` | 监听地址 |
| `ONPAPER_DATA` | `./data` | 数据与上传目录 |
| `ONPAPER_BASE_URL` | 空 | 对外站点地址（RSS/Sitemap 的绝对链接），后台「站点地址」优先。**留空则输出相对路径**——默认值绝不取监听地址，否则等于把源站坐标写进订阅文件 |
| `ONPAPER_ADMIN_USER` | `admin` | 首次启动创建的管理员用户名 |
| `ONPAPER_ADMIN_PASS` | 随机 | 首次启动创建的管理员密码 |
| `ONPAPER_WORKERS` | CPU 核心数 | tokio 工作线程数 |
| `ONPAPER_TIMING` | 关闭 | 设为 1 时在响应头返回 `Server-Timing`（默认关闭，省掉每请求的浮点格式化） |
| `ONPAPER_TRUST_PROXY` | 关闭 | 信任 `X-Forwarded-For`，仅在反向代理后面才开 |
| `ONPAPER_SECURE` | 自动 | 设为 1 时给 Cookie 加 `Secure`、响应加 HSTS。HTTPS 在反向代理上终止、`ONPAPER_BASE_URL` 又是空的时候需要显式打开 |
| `ONPAPER_RATE_DYNAMIC` | `600` | 每 IP 每分钟动态请求上限（本机压测时可临时调高） |
| `ONPAPER_RATE_ASSETS` | `2400` | 每 IP 每分钟静态/媒体请求上限（视频拖动会连发 Range） |
| `RUST_LOG` | `onpaper=info` | 日志级别；安全事件用 `target: "security"`，可单独过滤 |

## 六、部署

### 6.1 Docker（推荐）

多阶段构建：`rust:1.100-slim-bookworm` 编译，`debian:bookworm-slim` 运行。程序本体 7.3 MB，其余基本是 debian-slim 基础层。容器以 UID `10001` 非 root 运行，带 `HEALTHCHECK`。

```bash
docker compose up -d --build     # 首次启动
docker compose logs -f           # 看日志
docker compose ps                # 看健康状态（healthy 才算起来）
docker compose down              # 停止，数据仍在卷里
```

| 项目 | 值 |
| --- | --- |
| 默认账号 | `admin` / `admin`（首次启动写入，之后改 `.env` 不生效） |
| 端口 | 宿主机 `8080` → 容器 `8080`，改 `.env` 里的 `ONPAPER_PORT` |
| 数据卷 | 命名卷 `onpaper-data` → 容器 `/data`（redb 数据库 + `uploads/`） |
| 配置 | 复制 `.env.example` 为 `.env`，改端口/密码/站点地址 |

不用 compose 也可以直接跑：

```bash
docker build -t onpaper:latest .
docker run -d --name onpaper --restart unless-stopped \
  -p 8080:8080 \
  -v onpaper-data:/data \
  -e ONPAPER_ADMIN_USER=admin \
  -e ONPAPER_ADMIN_PASS=admin \
  -e ONPAPER_BASE_URL=http://localhost:8080 \
  onpaper:latest
```

**备份**只需要备份卷（或卷里的 `/data`）：

```bash
docker run --rm -v onpaper-data:/data -v "$PWD":/backup alpine \
  tar czf /backup/onpaper-$(date +%F).tar.gz -C /data .
```

**升级**：`git pull && docker compose up -d --build`，数据目录不受影响。

> 放在 Nginx / Caddy 后面时，把 `.env` 里的 `ONPAPER_TRUST_PROXY` 设为 `1`，否则限速看到的是反代 IP，会把所有访客算成同一个人。
> 用 HTTPS 时把 `ONPAPER_BASE_URL` 设为 `https://你的域名`，会话 Cookie 会自动加 `Secure`。

### 6.2 直接部署（systemd）

```bash
git clone https://github.com/q815881722/onpaper.git /opt/onpaper && cd /opt/onpaper
cargo build --release
install -m755 target/release/onpaper /usr/local/bin/onpaper
mkdir -p /var/lib/onpaper
cp deploy/onpaper.service /etc/systemd/system/
systemctl daemon-reload && systemctl enable --now onpaper
```

也可以直接跑 `sudo ./deploy/install.sh https://你的域名` 一步装好（会建独立用户、写 unit、启动服务）。

Nginx 反代示例：

```nginx
location / {
    proxy_pass http://127.0.0.1:8080;
    proxy_http_version 1.1;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
}
```

> 站点用 HTTPS 时把 `ONPAPER_BASE_URL` 设为 `https://你的域名`，会话 Cookie 会自动加上 `Secure`。

## 七、双语（默认中文，可手动切换）

前台和后台都做了中英双语，**默认中文**，访客自己决定要不要换。

**访客怎么切**：右上角导航里的 `EN` / `中文` 胶囊按钮，点一下换语言，位置不变、页面不刷新到别的地址，Cookie 记一年。

**后台怎么设默认语言**：`/admin/settings` → 语言 → 中文 / English。这只影响「第一次来、还没选过」的访客；已经手动选过的人仍然按自己的选择走。

语言判定顺序：`op_lang` Cookie → 站点设置里的默认语言，**不读 `Accept-Language`**。这一点是刻意的：按浏览器语言自动切会让站长的选择失效（英文系统的中文访客会看到英文），所以「默认」就是站长定的那门语言，访客想换就点按钮。

实现上有三个决定值得说：

| 决定 | 原因 |
| --- | --- |
| 两个 `minijinja::Environment`，模板里只写 `t('nav.posts')` | 语言在编译模板时绑定，渲染时不做任何查表或字符串拼接，模板文件也只有一份 |
| 缓存键按语言分片（`index` / `index:en`） | 中英文各存一份预压缩好的字节，切换语言仍然是缓存命中 |
| 后台用 `tokio::task_local!` 传语言 | 12 个 handler 不用各自加参数，登录页这种未鉴权页面也能正确显示语言 |

`src/i18n.rs` 里是一张 285 条的对照表，`cargo test` 会断言「每个 key 中英文都非空」，漏翻会直接失败。

这一轮补掉的翻译漏洞：

- **日期**：英文界面原来显示「2026 年 12 月 2 日」，现在跟着语言走，英文是 `Dec 2, 2026`。列表、文章页、搜索、后台仪表盘统一改成一个 `fmt_date(ts, lang)`。
- **登录失败提示**：原来写死中文「用户名或密码不正确」，现在跟着访客的语言走。
- **限速页**：`429` 那一页是限速层在最外层直接吐的，原来也是写死中文，现在同样按 `op_lang` 输出。
- **改默认语言看不到变化**：访客的 Cookie 优先级高于站点默认，站长以前点过切换的话，改完设置自己看还是旧语言。现在保存时如果默认语言变了，顺手把 Cookie 同步成新值，保存完立刻看到效果。
- **提示文案**：站点地址、页脚文字、默认语言三处都补了说明，页脚字段还标了「`© 作者 ·` 由模板自动加」，避免重复。



## 八、智能识别与一键迁移

后台 `/admin/import` 有两个入口，都走同一套识别引擎（`smart.rs`）：

**智能粘贴**：把公众号文章、Word 文档、网页正文整段 Ctrl+V 进来，直接出成稿。
**一键迁移**：拖入旧站导出的 ZIP / JSON / XML，自动认平台、批量入库。

### 粘贴时它做对了什么

| 输入 | 处理 |
| --- | --- |
| 带格式的富文本（公众号 / Word / 网页） | 自写标签状态机转 Markdown：标题、段落、加粗斜体删除线、链接、引用、有序无序列表、表格、代码块、图片 |
| Markdown | 识别后归一化：补齐空行、折叠中文之间的多余空格、把重复的一级标题降级 |
| 无格式纯文本 | 首行短且无标点 → 当标题；其余按空行切段，列表符号保留 |
| `data:` 内联图片 | 抽出来验真实类型 → 落盘改名 → 换成站内链接，占位符不残留 |

自动推断标题（frontmatter > `<title>` > 首个 H1 > 首个短行）、摘要（`meta description` > 正文首 90 字）、标签（frontmatter / `meta keywords` / 文末「标签：」）。`<script>` `<style>` `<iframe>` `<svg>` `<object>` 与所有 `on*` 事件属性在转换阶段就被剥掉，正文再走一遍 `markdown::render` + `sanitize` 做双保险；文末「点个在看」「长按识别二维码」这类公众号模板尾巴会被识别并删除。

编辑器里也有：工具栏「智能整理」一键重排当前正文，粘贴富文本时前端只拦 `text/html`（纯文本走原生粘贴，零延迟），失败自动回退。

### 认得出的平台

| 平台 | 判定依据 | 备注 |
| --- | --- | --- |
| Kite | ZIP 内有 `kite.yaml` / `kite.yml` | 读 `content/**/*.md` 的 YAML frontmatter；`content/pages/` 进独立页面；`status: scheduled` 落成草稿；同目录图片（page bundle）自动展开引用；`kite.yaml` 的 `site.title` / `description` / `language` 一并带过来 |
| Hugo | ZIP 内有 `config.toml` / `hugo.toml` / `content/` | TOML frontmatter（`+++`），短代码剥离 |
| Halo | `site.json` 或 `posts/` 目录；JSON 备份的 `posts` 数组 | 兼容 `originalContent` 与草稿状态 |
| Hexo | `source/_posts/` | YAML frontmatter，`<!-- more -->` 之前作摘要 |
| Jekyll | `_posts/` | 文件名 `2024-05-06-slug.md` 拆日期与 slug |
| Ghost | JSON 里递归找 `posts` 数组（`db` 字段） | 秒/毫秒时间戳都能认 |
| WordPress | WXR 的 `wp:post_type` | 跳过 `attachment` / `nav_menu_item` / `revision`，CDATA 正文转 Markdown |
| RSS / Atom | `<item>` / `<entry>` | `link href` 与 `<category>` 都读 |
| 本机 | `backup.rs` 导出的全量 JSON | 原样往返 |

`tags` 与 `categories` 会合并进标签（Kite、Hugo 都分两个字段写，只取其一等于丢一半信息）。

### 只搬内容，不搬凭据

备份包里跟内容无关的东西一律不读：Kite 的 `.kite/secrets/account.json`（用户名 + 口令摘要）、`.git/config` 里带 token 的远程地址、`id_rsa` / `*.pem` / `*.key` 私钥、`wp-config.php` 里的数据库口令、`.env` 系列。导入完成后会在提示里写「已跳过 N 个凭据 / 私钥文件」，新站的账号仍然要在新站单独设置。

过滤在 `importer::is_secret_path`，对所有格式生效（不只 Kite）：`/.git/`、`/.kite/secrets/`、`/.ssh/`、`/.gnupg/`、`/.aws/`、`/.kube/`、`/.docker/`、`/secrets/` 这些目录，`.env*`、`id_*`、`credentials*`、`wp-config.php`、`*.pem`、`*.key`、`*.p12`、`*.pfx`、`*.kdbx` 这些文件名，命中即跳过，连内存都不进。

frontmatter 解析是共享底座（`backup::split_frontmatter`）：YAML 的 `|` `>` 多行、`- ` 列表、TOML 的 `=` 与行内 `#` 注释、`publishDate` / `lastmod` / `permalink` / `uri` 这些别名字段都照顾到了。

### 媒体文件怎么搬

ZIP 里的图片按真实文件头校验类型（不信扩展名），写入 `uploads/import-YYYYMMDD/<名字>-<hash>.<ext>`，同名不同内容靠 hash 区分、同内容不重复落盘。链接重写覆盖 Markdown 的 `](...)` 和 HTML 的 `<img src="...">`，映射表同时登记「ZIP 内完整路径」「去掉 `static/` `content/` 等前缀的路径」「唯一的 basename」「逐层剥 `../` 后的路径」四种形态，所以 `../../images/a.png`、`/uploads/a.png`、`a.png` 都能对上。

上传路径一律由 `ascii_stem` + hash 重命名，`../../evil.png` 里的目录段在写盘前就被丢掉——测试里专门验证了站点根目录不会出现这个文件。

### 布局稳定与交互响应

| 指标 | 首页 | 归档 | 文章页 | 移动端 + 4× CPU + 1.6 Mbps |
| --- | --- | --- | --- | --- |
| CLS | **0** | **0** | **0** | **0** |
| LCP | 1.34 s | 1.09 s | 1.21 s | 1.54 s |
| 长任务 | 0 | 0 | 0 | 1 个 / 57 ms |
| 交互（点击到下一帧绘制） | 66 ms | 65 ms | 66 ms | 69 ms |

手段都不玄：`scrollbar-gutter: stable` 让滚动条出现时不再挤动版心；首屏以下的卡片用 `content-visibility: auto` + `contain-intrinsic-size` 预留准确高度；标题 `text-wrap: balance`、正文 `text-wrap: pretty`；图片容器先给底色，避免解码后闪一下;悬停预取用 70 ms 防抖 + `rel=prefetch`，`saveData` 或 2G 网络下自动关闭;预览请求带 `AbortController`，旧请求返回也不会覆盖新内容;灯箱改成事件委托，不再给每张图绑监听。按钮的悬停增亮从 `filter: brightness()` 换成一层 `opacity` 叠层——前者每次悬停都要重新栅格化。

## 九、安全加固

| 攻击面 | 防御 |
| --- | --- |
| 口令爆破 | IP / 账号 / 全局三维度失败计数，超限封禁 15 分钟并回 `Retry-After`；用户名不存在也跑一次等价 Argon2，消除账号枚举的时序差 |
| 内存放大 | Argon2 校验并发闸门（最多 2 个，约 38MB 峰值）；上传 512MB、导入 64MB、正文 4MB、搜索词 64 字，全部在流式读取时卡上限 |
| 解压炸弹 | ZIP 单条目 64MB、整包 256MB、最多 4096 个条目；deflate 用 `take()` 限流，不信任目录里声明的长度 |
| XSS | 自写 HTML 白名单，先还原 HTML 实体再判协议，拒绝 `javascript:` / `data:text/html` / `data:image/svg+xml`；SVG 上传后强制附件下载并加 `sandbox` CSP |
| 反向标签劫持 | `target="_blank"` 时由服务端重写 `rel`：用户自己写的 `rel="opener"` 会被剔掉，`noopener noreferrer` 只出现一次（重复 `rel` 浏览器只认第一个，等于把防护顶掉）；`_BLANK` 这种大小写变体同样识别 |
| URL 走私 | `srcset` 按候逐个校验协议（整串只看开头会被第二个候选绕过）；`formaction` / `srcdoc` / `dynsrc` / `lowsrc` / `ping` 这类「换个标签就变成脚本或外链」的属性统一进黑名单 |
| 开放重定向 | 语言切换只接受站内路径，`//host`、`/\host`、`\host`、带 CR/LF 的 Referer 全部回首页 |
| 响应头 | CSP 不含 `unsafe-inline`（内联样式已全部换成 class，错误页也改成外置 `error.css`）；`frame-src 'none'`、`base-uri 'none'`、`object-src 'none'`；文档加 `Cross-Origin-Resource-Policy: same-origin`，媒体文件不加（否则 RSS 阅读器与外站引用会挂） |
| 缓存投毒 | 页面按语言分区，HTML 响应带 `Vary: Accept-Encoding, Cookie`，共享缓存不会把中文页喂给英文用户 |
| CSRF | 所有写操作（含预览、上传、退出）都校验双重提交令牌；上传额外接受自定义头 `X-CSRF-Token` |
| CC / 扫目录 | 分片计数全站限速，IPv6 按 /64 聚合；静态资源单独一档，被拦请求在最外层直接返回，不进渲染逻辑 |
| 会话 | 令牌固定 64 位十六进制，格式非法直接拒；`HttpOnly` 会话 Cookie，改密码后踢掉该账号其它会话 |
| 目录穿越 | 上传、媒体删除、快照下载统一走 `safe_rel_path` / `safe_snapshot_name`；上传文件名由服务端随机生成 |
| 信息泄露 | 公开 `/healthz` 只回 `{"status":"ok"}`（不再带运行时长）；后台页面 `noindex`；错误页转义动态文案、不引内联样式；默认不发 `Server-Timing`；响应里没有 `Server` / `X-Powered-By` |
| 源站地址泄露 | RSS、Sitemap、robots.txt 里的绝对链接只认后台配置的「站点地址」或 `ONPAPER_BASE_URL`，**绝不回落到监听地址**；两者都没配时输出站内相对路径，宁可不合规也不把内网坐标写出去。后台填成裸 IP 会当场告警 |
| 恶意导入包 | 识别失败的包只回一句「结构异常」；ZIP 条目数/总量/单文件三重上限；解压时 `take()` 限流，不信目录声明长度 |
| 解析层崩溃 | 富文本、备份包、智能识别的纯同步解析全部跑在 `safe::guarded` 里，`panic` 被收敛成一次普通失败（400 + 提示），不会掐断连接、更不会带走进程 |

回归测试：

```bash
# 63 项：篡改会话 / CSRF / XSS / SSTI / 注入 / 头注入 / 请求走私 / 上传多态 / 目录穿越 / 爆破 / 限速 / 信息泄露
PENTEST_HOST=你的域名 python tools/pentest.py
# 线上复测可跳过会消耗额度的爆破与限速段
PENTEST_HOST=你的域名 PENTEST_SKIP=J,K python tools/pentest.py

# 48 项：Kite / Hugo / Halo / Hexo / Ghost / WordPress / RSS 导入 + ZIP 穿越 + 智能粘贴
IMPORT_HOST=你的域名 IMPORT_PASS=后台密码 python tools/test_import.py

# 前端指标：CLS / LCP / 长任务 / 交互延迟（--mobile --throttle 走 4× CPU + 1.6 Mbps）
python tools/perf.py --path=/ --mobile --throttle

cargo test --release                            # 43 个单元测试（XSS / 跳转 / ZIP / 备份 / 识别 / 压缩协商 / 双语词表）
```

> 爆破与限速测试会消耗来源 IP 的计数额度，跑完重启一次服务即可清空内存中的计数。

## 十、几个设计取舍

- **不用 SQLite**：目标机可能没有 C 编译器；redb 纯 Rust，`cargo build` 无需任何系统依赖。代价是没有 SQL，查询逻辑写在 Rust 里（对博客足够）。
- **不用 ORM/连接池**：读全在内存，写只有后台操作，连接池是多余的一层。
- **不用前端框架**：全站两个 JS 文件，共约 200 行，无构建步骤。
- **页面缓存用全量清空**：文章数在千级时清空成本可忽略，换来绝对的一致性。
- **没有评论**：需要评论时再加，但不想为了它把攻击面和数据库写入量放大十倍。

## 十一、已知限制

- 单机单进程（没有多副本同步），适合个人博客与中小团队站点
- Markdown 不支持数学公式与嵌套列表（pulldown-cmark 的常见子集）
- 图片上传只做类型白名单与随机文件名，没有做图片压缩与裁剪
- 没有全文倒排索引，搜索是内存线性扫描（万级文章仍是毫秒级）
- 迁移只搬正文、标签、时间、状态与图片；主题模板、菜单、评论、插件配置不迁移（各家格式差异太大，强行映射反而失真）
- 智能识别面向「正文」，粘整页 HTML 时导航栏、侧边栏、页脚可能被一并带进来，需要在预览里手动删两段
