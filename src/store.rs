use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use redb::{Database, ReadableTable, TableDefinition};

use crate::model::*;

const POSTS: TableDefinition<&str, &[u8]> = TableDefinition::new("posts");
const SLUGS: TableDefinition<&str, &str> = TableDefinition::new("slugs");
const USERS: TableDefinition<&str, &[u8]> = TableDefinition::new("users");
const SESSIONS: TableDefinition<&str, &[u8]> = TableDefinition::new("sessions");
const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");

/// redb 封装：写入走这里，读取几乎全在内存索引里完成。
pub struct Store {
    db: Database,
    pub dir: PathBuf,
}

impl Store {
    pub fn open(dir: &PathBuf) -> Result<Arc<Self>> {
        std::fs::create_dir_all(dir).with_context(|| format!("创建数据目录失败: {}", dir.display()))?;
        let file = dir.join("onpaper.redb");
        let db = Database::create(&file).context("打开数据库失败")?;

        // 确保所有表都已创建
        let txn = db.begin_write()?;
        {
            txn.open_table(POSTS)?;
            txn.open_table(SLUGS)?;
            txn.open_table(USERS)?;
            txn.open_table(SESSIONS)?;
            txn.open_table(META)?;
        }
        txn.commit()?;

        Ok(Arc::new(Self { db, dir: dir.clone() }))
    }

    pub fn put_post(&self, post: &Post) -> Result<()> {
        let bytes = serde_json::to_vec(post)?;
        let txn = self.db.begin_write()?;
        {
            let mut posts = txn.open_table(POSTS)?;
            posts.insert(post.id.as_str(), bytes.as_slice())?;
            let mut slugs = txn.open_table(SLUGS)?;
            slugs.insert(post.slug.as_str(), post.id.as_str())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn delete_post(&self, post: &Post) -> Result<()> {
        let txn = self.db.begin_write()?;
        {
            let mut posts = txn.open_table(POSTS)?;
            posts.remove(post.id.as_str())?;
            let mut slugs = txn.open_table(SLUGS)?;
            let owner = {
                let guard = slugs.get(post.slug.as_str())?;
                guard.map(|g| g.value().to_string())
            };
            if owner.as_deref() == Some(post.id.as_str()) {
                slugs.remove(post.slug.as_str())?;
            }
        }
        txn.commit()?;
        Ok(())
    }

    pub fn slug_owner(&self, slug: &str) -> Result<Option<String>> {
        let txn = self.db.begin_read()?;
        let slugs = txn.open_table(SLUGS)?;
        Ok(slugs.get(slug)?.map(|g| g.value().to_string()))
    }

    pub fn all_posts(&self) -> Result<Vec<Post>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(POSTS)?;
        let mut out = Vec::new();
        for item in table.iter()? {
            let (_, value) = item?;
            match serde_json::from_slice::<Post>(value.value()) {
                Ok(post) => out.push(post),
                Err(err) => tracing::warn!("跳过损坏的文章记录: {err}"),
            }
        }
        Ok(out)
    }

    pub fn get_post(&self, id: &str) -> Result<Option<Post>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(POSTS)?;
        Ok(match table.get(id)? {
            Some(v) => Some(serde_json::from_slice(v.value())?),
            None => None,
        })
    }

    pub fn settings(&self) -> Result<Option<Settings>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(META)?;
        Ok(match table.get("settings")? {
            Some(v) => Some(serde_json::from_slice(v.value())?),
            None => None,
        })
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        let bytes = serde_json::to_vec(settings)?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(META)?;
            table.insert("settings", bytes.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn user(&self, username: &str) -> Result<Option<User>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(USERS)?;
        Ok(match table.get(username)? {
            Some(v) => Some(serde_json::from_slice(v.value())?),
            None => None,
        })
    }

    pub fn save_user(&self, user: &User) -> Result<()> {
        let bytes = serde_json::to_vec(user)?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(USERS)?;
            table.insert(user.username.as_str(), bytes.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn user_count(&self) -> Result<usize> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(USERS)?;
        let mut n = 0;
        for item in table.iter()? {
            item?;
            n += 1;
        }
        Ok(n)
    }

    pub fn session_put(&self, token: &str, value: &str) -> Result<()> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(SESSIONS)?;
            table.insert(token, value.as_bytes())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn session_get(&self, token: &str) -> Result<Option<String>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(SESSIONS)?;
        Ok(match table.get(token)? {
            Some(v) => Some(String::from_utf8_lossy(v.value()).to_string()),
            None => None,
        })
    }

    pub fn session_del(&self, token: &str) -> Result<()> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(SESSIONS)?;
            table.remove(token)?;
        }
        txn.commit()?;
        Ok(())
    }

    /// 删除某个账号的会话（改密后踢掉其它设备）
    pub fn session_delete_user(&self, user: &str, except: Option<&str>) -> Result<usize> {
        let txn = self.db.begin_write()?;
        let mut removed = 0;
        {
            let mut table = txn.open_table(SESSIONS)?;
            let mut stale: Vec<String> = Vec::new();
            for item in table.iter()? {
                let (k, v) = item?;
                let text = std::str::from_utf8(v.value()).unwrap_or("");
                let owner = text.split('|').next().unwrap_or("");
                if owner == user && Some(k.value()) != except {
                    stale.push(k.value().to_string());
                }
            }
            for token in stale {
                table.remove(token.as_str())?;
                removed += 1;
            }
        }
        txn.commit()?;
        Ok(removed)
    }

    pub fn session_gc(&self, now: i64) -> Result<usize> {
        let txn = self.db.begin_write()?;
        let mut removed = 0;
        {
            let mut table = txn.open_table(SESSIONS)?;
            let mut stale = Vec::new();
            for item in table.iter()? {
                let (k, v) = item?;
                let text = std::str::from_utf8(v.value()).unwrap_or("");
                let exp = text
                    .split('|')
                    .next_back()
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(0);
                if exp < now {
                    stale.push(k.value().to_string());
                }
            }
            for token in stale {
                table.remove(token.as_str())?;
                removed += 1;
            }
        }
        txn.commit()?;
        Ok(removed)
    }

    pub fn db_size(&self) -> u64 {
        std::fs::metadata(self.dir.join("onpaper.redb")).map(|m| m.len()).unwrap_or(0)
    }
}

/// 从磁盘重建内存索引
pub fn load_site(store: &Store) -> Result<SiteData> {
    let settings = store.settings()?.unwrap_or_default();
    let mut all = store.all_posts()?;

    all.sort_by(|a, b| b.sort_ts().cmp(&a.sort_ts()).then_with(|| b.created_at.cmp(&a.created_at)));

    let mut posts = Vec::new();
    let mut pages = Vec::new();
    let mut drafts = Vec::new();
    let mut by_slug = HashMap::new();
    let mut by_id = HashMap::new();

    for post in all {
        by_slug.insert(post.slug.clone(), post.clone());
        by_id.insert(post.id.clone(), post.clone());
        if !post.is_published() {
            drafts.push(post);
        } else if post.is_page() {
            pages.push(post);
        } else {
            posts.push(post);
        }
    }

    let mut counts: HashMap<String, u64> = HashMap::new();
    for post in &posts {
        for tag in &post.tags {
            *counts.entry(tag.clone()).or_insert(0) += 1;
        }
    }
    let mut tags: Vec<TagRef> = counts
        .into_iter()
        .map(|(name, count)| TagRef { slug: crate::markdown::slugify(&name), name, count })
        .collect();
    tags.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));

    // 检索索引在这里一次算好，搜索请求不再重复解析 Markdown
    let search = posts.iter().chain(pages.iter()).map(SearchDoc::new).collect();

    Ok(SiteData {
        settings,
        posts,
        pages,
        drafts,
        by_slug,
        by_id,
        tags,
        search,
        versions: crate::util::now_secs() as u64,
    })
}

pub fn new_id() -> String {
    use rand::RngCore;
    let mut buf = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut buf);
    let tail: String = buf.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}{}", crate::util::now_secs(), tail)
}

/// 首次启动时写入演示内容，避免面对一个空白站点
pub fn seed_if_empty(store: &Store) -> Result<bool> {
    let existing = store.all_posts()?;
    if !existing.is_empty() {
        return Ok(false);
    }
    let now = crate::util::now_secs();
    let samples = crate::seed::samples(now);
    for post in samples {
        store.put_post(&post)?;
    }
    Ok(true)
}

pub fn ensure_admin(store: &Store, username: &str, password: &str) -> Result<bool> {
    if store.user(username)?.is_some() {
        return Ok(false);
    }
    let hash = crate::security::hash_password(password)?;
    store.save_user(&User {
        username: username.to_string(),
        password_hash: hash,
        created_at: crate::util::now_secs(),
    })?;
    Ok(true)
}

pub fn ensure_settings(store: &Store) -> Result<Settings> {
    if let Some(s) = store.settings()? {
        return Ok(s);
    }
    let s = Settings::default();
    store.save_settings(&s)?;
    Ok(s)
}

/// 生成唯一 slug（重名时追加 -2、-3）
pub fn unique_slug(store: &Store, desired: &str, except_id: Option<&str>) -> Result<String> {
    let base = crate::markdown::slugify(desired);
    let mut candidate = base.clone();
    let mut n = 1;
    loop {
        match store.slug_owner(&candidate)? {
            None => return Ok(candidate),
            Some(owner) if Some(owner.as_str()) == except_id => return Ok(candidate),
            Some(_) => {
                n += 1;
                candidate = format!("{base}-{n}");
            }
        }
    }
}

pub fn kind_or_default(kind: &str) -> &str {
    if kind == KIND_PAGE {
        KIND_PAGE
    } else {
        KIND_POST
    }
}

pub fn status_or_default(status: &str) -> &str {
    if status == STATUS_DRAFT {
        STATUS_DRAFT
    } else {
        STATUS_PUBLISHED
    }
}

pub fn parse_tags(input: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in input.split([',', '，', ';', '；', ' ', '#']) {
        let tag = raw.trim();
        if tag.is_empty() || tag.len() > 24 {
            continue;
        }
        if !out.iter().any(|t| t == tag) {
            out.push(tag.to_string());
        }
    }
    out.truncate(12);
    out
}

