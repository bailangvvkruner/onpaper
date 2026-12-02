use serde::{Deserialize, Serialize};

pub const STATUS_PUBLISHED: &str = "published";
pub const STATUS_DRAFT: &str = "draft";
pub const KIND_POST: &str = "post";
pub const KIND_PAGE: &str = "page";

/// 一篇文章（或一个独立页面）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Post {
    pub id: String,
    pub slug: String,
    pub title: String,
    #[serde(default)]
    pub excerpt: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub published_at: i64,
    #[serde(default)]
    pub views: u64,
    /// 首屏大字引言，留空则用摘要
    #[serde(default)]
    pub lead: String,
}

impl Post {
    pub fn is_published(&self) -> bool {
        self.status == STATUS_PUBLISHED
    }

    pub fn is_page(&self) -> bool {
        self.kind == KIND_PAGE
    }

    pub fn is_draft(&self) -> bool {
        self.status == STATUS_DRAFT
    }

    /// 已发布文章的时间戳，未发布则回落到创建时间
    pub fn sort_ts(&self) -> i64 {
        if self.published_at > 0 {
            self.published_at
        } else {
            self.created_at
        }
    }
}

/// 站点设置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub title: String,
    pub tagline: String,
    pub description: String,
    pub author: String,
    pub footer: String,
    pub base_url: String,
    pub per_page: usize,
    pub hero_kicker: String,
    pub hero_title: String,
    /// 站点默认界面语言：zh-CN / en。旧数据没有这一项时按中文兜底。
    #[serde(default = "default_language")]
    pub language: String,
    pub updated_at: i64,
}

fn default_language() -> String {
    "zh-CN".into()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            title: "纸上".into(),
            tagline: "写代码，也写点别的".into(),
            description: "一个关于工程、写作与阅读的个人博客。".into(),
            author: "站长".into(),
            footer: "由 Rust 驱动 · 每一行都看得懂".into(),
            base_url: String::new(),
            per_page: 8,
            hero_kicker: "Engineer · Write · Read".into(),
            hero_title: "写代码，也写点别的。".into(),
            language: "zh-CN".into(),
            updated_at: 0,
        }
    }
}

/// 后台账号
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub username: String,
    pub password_hash: String,
    pub created_at: i64,
}

/* ------------------------- 模板视图对象 ------------------------- */

#[derive(Debug, Clone, Serialize)]
pub struct TagRef {
    pub name: String,
    pub slug: String,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PostCard {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub excerpt: String,
    pub date_text: String,
    pub date_iso: String,
    pub date_short: String,
    pub minutes: u32,
    pub tags: Vec<TagRef>,
    pub views: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TocItem {
    pub id: String,
    pub text: String,
    pub level: u8,
}

#[derive(Debug, Clone, Serialize)]
pub struct PostPage {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub html: String,
    pub toc: Vec<TocItem>,
    pub date_text: String,
    pub date_iso: String,
    pub minutes: u32,
    pub characters: u32,
    pub views: u64,
    pub tags: Vec<TagRef>,
    pub prev: Option<NavLink>,
    pub next: Option<NavLink>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NavLink {
    pub slug: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Pager {
    pub page: usize,
    pub total_pages: usize,
    pub total: usize,
    pub has_prev: bool,
    pub has_next: bool,
    pub prev_url: String,
    pub next_url: String,
    pub numbers: Vec<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArchiveYear {
    pub year: i32,
    pub count: usize,
    pub posts: Vec<PostCard>,
}

/// 搜索结果条目
#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    pub slug: String,
    pub title: String,
    pub excerpt: String,
    pub date_text: String,
    pub snippet: String,
}

/// 预计算的检索文档：正文纯文本与折叠后的小写串只算一次，
/// 搜索请求不再重复遍历 Markdown。
#[derive(Debug, Clone)]
pub struct SearchDoc {
    pub slug: String,
    pub title: String,
    pub title_lower: String,
    pub excerpt: String,
    pub date_text: String,
    pub ts: i64,
    pub plain: String,
    pub haystack: String,
}

impl SearchDoc {
    pub fn new(post: &Post) -> Self {
        let plain = crate::markdown::plain_text(&post.content);
        let title_lower = post.title.to_lowercase();
        let tags_lower = post.tags.join(" ").to_lowercase();
        let haystack = format!("{} {} {}", title_lower, tags_lower, plain.to_lowercase());
        Self {
            slug: post.slug.clone(),
            title: post.title.clone(),
            title_lower,
            excerpt: post.excerpt.clone(),
            date_text: crate::util::fmt_date_zh(post.sort_ts()),
            ts: post.sort_ts(),
            plain,
            haystack,
        }
    }
}

/// 内存索引：所有读请求都只走这里，不碰磁盘
pub struct SiteData {
    pub settings: Settings,
    pub posts: Vec<Post>,
    pub pages: Vec<Post>,
    pub drafts: Vec<Post>,
    pub by_slug: std::collections::HashMap<String, Post>,
    pub by_id: std::collections::HashMap<String, Post>,
    pub tags: Vec<TagRef>,
    pub search: Vec<SearchDoc>,
    pub versions: u64,
}
