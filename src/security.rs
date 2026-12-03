use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{anyhow, Result};
use argon2::password_hash::SaltString;
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use axum::http::{header, HeaderMap, HeaderValue};
use rand::RngCore;

use crate::store::Store;

pub fn hash_password(password: &str) -> Result<String> {
    let mut salt_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt_bytes);
    let salt = SaltString::encode_b64(&salt_bytes).map_err(|e| anyhow!("生成盐失败: {e}"))?;
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow!("计算密码哈希失败: {e}"))?;
    Ok(hash.to_string())
}

pub fn verify_password(hash: &str, password: &str) -> bool {
    match PasswordHash::new(hash) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    let mut out = String::with_capacity(bytes * 2);
    for b in buf {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/* ----------------------------- Cookie ----------------------------- */

/// 从 Cookie 头里取一个值。
///
/// 返回 `&str` 而不是 `String`：这条路径每个请求都走一次（会话 +
/// CSRF + 语言，最多三次），每次都 `to_string()` 就是三次白白的分配。
/// 借用的生命周期跟着 `headers`，调用方本来就在同一个函数里用它。
pub fn cookie_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
            return Some(rest);
        }
    }
    None
}

/// 需要独立字符串时用这个（会话令牌要存进 extensions，得 owned）
pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    cookie_str(headers, name).map(|s| s.to_string())
}

pub fn cookie_header(name: &str, value: &str, max_age: i64, http_only: bool, secure: bool) -> HeaderValue {
    let mut s = format!(
        "{name}={value}; Path=/; Max-Age={max_age}; SameSite=Lax"
    );
    if http_only {
        s.push_str("; HttpOnly");
    }
    if secure {
        s.push_str("; Secure");
    }
    HeaderValue::from_str(&s).unwrap_or_else(|_| HeaderValue::from_static(""))
}

pub fn clear_cookie(name: &str) -> HeaderValue {
    HeaderValue::from_str(&format!("{name}=; Path=/; Max-Age=0; SameSite=Lax"))
        .unwrap_or_else(|_| HeaderValue::from_static(""))
}

pub const SESSION_COOKIE: &str = "op_session";
pub const CSRF_COOKIE: &str = "op_csrf";
pub const SESSION_TTL: i64 = 7 * 24 * 3600;

/* --------------------------- 会话令牌 --------------------------- */

/// 会话令牌是 32 字节随机数的十六进制形式，固定 64 位。
/// 严格校验格式有三个作用：挡住超长 Cookie 造成的查表开销、
/// 避免把垃圾键写进数据库、以及让伪造尝试在第一跳就被拒。
pub fn valid_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

/* ----------------------------- 会话 ----------------------------- */

#[derive(Debug, Clone)]
pub struct Session {
    pub user: String,
    pub exp: i64,
    /// 会话绑定的 CSRF 令牌。
    ///
    /// 早先 CSRF 令牌放在一个独立 Cookie 里（双提交模式），校验只比较
    /// 「Cookie 里的值 == 表单里的值」。这条路有个结构性弱点：能控制
    /// 任一同站子域的人，可以用 `Domain=.example.com` 往父域塞一个
    /// 自己知道值的 `op_csrf`，双提交立刻成立，CSRF 防护归零。
    /// 令牌改成会话的一部分之后，攻击者必须知道受害者的 op_session
    /// （HttpOnly，拿不到）才能算出对应令牌，投毒 Cookie 不再有用。
    pub csrf: String,
}

impl Session {
    /// 把会话压成一行存进 redb：`user|exp|csrf`
    fn encode(&self) -> String {
        format!("{}|{}|{}", self.user, self.exp, self.csrf)
    }

    /// 第三段是后加的：老会话没有，解析成空串，调用方会回退到旧的双提交校验。
    ///
    /// `pub` 是为了让 `store::session_gc` 用同一套解析：它以前自己
    /// `split('|').next_back()` 取 exp，取到的是 csrf，结果把全部会话删光。
    /// 两处解析必须只有一份实现，不然下次加字段又会漏。
    pub fn decode(text: &str) -> Option<Session> {
        let mut parts = text.split('|');
        let user = parts.next()?.to_string();
        let exp: i64 = parts.next()?.parse().ok()?;
        let csrf = parts.next().unwrap_or("").to_string();
        Some(Session { user, exp, csrf })
    }
}

/// 会话：内存缓存 + redb 持久化，重启不掉登录。
pub struct SessionStore {
    store: Arc<Store>,
    cache: RwLock<HashMap<String, Session>>,
    /// 已注销 / 被踢下线的令牌。
    ///
    /// `get()` 在缓存未命中时会回落数据库并无条件回填。注销与改密的
    /// 顺序是「先删缓存 → 再删库」，中间任何一个并发的 `get()` 只要
    /// 读到了还没删掉的库记录，就会把这条会话重新塞回缓存 —— 结果是
    /// 注销不生效、改密也踢不掉人，直到下次重启。
    /// 把作废的令牌记在这里，回填前先查一下，就堵住了这条窗口。
    /// 只存有上限的最近若干条，防止被刷爆内存。
    revoked: Mutex<VecDeque<String>>,
    /// 仅作为启动配置的兜底；实际是否带 Secure 由请求上下文判断
    /// （见 `AppState::is_secure`），这样后台改 https 后不必重启。
    #[allow(dead_code)]
    pub secure_cookie: bool,
}

/// 作废令牌的保留条数。注销/改密是低频操作，1024 条足够覆盖
/// 「删库到回填」之间的并发窗口，再多也只是白占内存。
const REVOKED_CAP: usize = 1024;

impl SessionStore {
    pub fn new(store: Arc<Store>, secure_cookie: bool) -> Arc<Self> {
        Arc::new(Self {
            store,
            cache: RwLock::new(HashMap::new()),
            revoked: Mutex::new(VecDeque::new()),
            secure_cookie,
        })
    }

    /// 记一笔作废令牌（有上限的环形队列，满了丢最老的）
    fn revoke(&self, token: &str) {
        if let Ok(mut list) = self.revoked.lock() {
            if list.len() >= REVOKED_CAP {
                list.pop_front();
            }
            list.push_back(token.to_string());
        }
    }

    fn is_revoked(&self, token: &str) -> bool {
        self.revoked
            .lock()
            .map(|list| list.iter().any(|t| t == token))
            .unwrap_or(false)
    }

    pub fn create(&self, user: &str) -> Result<String> {
        let token = random_hex(32);
        let exp = crate::util::now_secs() + SESSION_TTL;
        let session = Session { user: user.to_string(), exp, csrf: random_hex(16) };
        self.store.session_put(&token, &session.encode())?;
        if let Ok(mut cache) = self.cache.write() {
            cache.insert(token.clone(), session);
        }
        Ok(token)
    }

    /// 登录后要把**会话里绑定的那个** CSRF 值写进 Cookie。
    /// 另生成一个随机值会让「Cookie 双提交」和「会话绑定」对不上，
    /// 结果是登录成功后的每一个后台表单都 403。
    pub fn csrf_of(&self, token: &str) -> Option<String> {
        self.get(token).map(|s| s.csrf).filter(|c| !c.is_empty())
    }

    pub fn get(&self, token: &str) -> Option<Session> {
        // 格式不对的令牌连查表都不用做
        if !valid_token(token) {
            return None;
        }
        if let Ok(cache) = self.cache.read() {
            if let Some(session) = cache.get(token) {
                if session.exp > crate::util::now_secs() {
                    return Some(session.clone());
                }
            }
        }
        // 缓存未命中：回落数据库（多进程或重启后会走到这里）。
        // 回填之前必须先看做废表：注销是「删缓存 → 删库」，这中间
        // 并发进来的请求可能刚到读库这一步，它会把已注销的会话写回缓存。
        let text = self.store.session_get(token).ok().flatten()?;
        let session = Session::decode(&text)?;
        if session.exp <= crate::util::now_secs() || self.is_revoked(token) {
            return None;
        }
        if let Ok(mut cache) = self.cache.write() {
            // 等锁期间可能刚被注销，写之前再确认一次
            if self.is_revoked(token) {
                return None;
            }
            cache.insert(token.to_string(), session.clone());
        }
        Some(session)
    }

    pub fn destroy(&self, token: &str) {
        // 顺序很重要：先记作废，再删缓存，最后删库。
        // 记作废放在最前面，保证任何读到旧库记录的请求都无法回填。
        self.revoke(token);
        if let Ok(mut cache) = self.cache.write() {
            cache.remove(token);
        }
        let _ = self.store.session_del(token);
    }

    /// 踢掉某个账号的其它会话（改密码后调用）
    pub fn destroy_user(&self, user: &str, except: Option<&str>) {
        let victims: Vec<String> = match self.cache.read() {
            Ok(cache) => cache
                .iter()
                .filter(|(token, session)| {
                    session.user == user && Some(token.as_str()) != except
                })
                .map(|(token, _)| token.clone())
                .collect(),
            Err(_) => Vec::new(),
        };
        for token in &victims {
            self.revoke(token);
        }
        if let Ok(mut cache) = self.cache.write() {
            cache.retain(|token, session| {
                session.user != user || Some(token.as_str()) == except
            });
        }
        if let Err(err) = self.store.session_delete_user(user, except) {
            tracing::warn!("清理账号会话失败: {err:#}");
        }
    }

    pub fn gc(&self) -> usize {
        let now = crate::util::now_secs();
        if let Ok(mut cache) = self.cache.write() {
            cache.retain(|_, s| s.exp > now);
        }
        self.store.session_gc(now).unwrap_or(0)
    }
}

/* --------------------------- 常量时间比较 --------------------------- */

/// 常量时间比较，避免时序侧信道
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 登录响应必须把 session.csrf 写进 op_csrf（见 SessionStore::csrf_of）。
    /// 这里锁住「编解码不丢第三段」——丢了的后果是登录后所有表单 403。
    #[test]
    fn csrf_survives_a_round_trip() {
        let s = Session {
            user: "admin".to_string(),
            exp: 1_700_000_000,
            csrf: "a1b2c3d4".to_string(),
        };
        let text = s.encode();
        assert_eq!(text, "admin|1700000000|a1b2c3d4");
        let back = Session::decode(&text).unwrap();
        assert_eq!(back.user, "admin");
        assert_eq!(back.exp, 1_700_000_000);
        assert_eq!(back.csrf, s.csrf);
    }

    /// 升级前写下的老会话只有两段，必须能读出来且 csrf 为空，
    /// 让 csrf_from 回退到双提交，而不是把老用户全部踢下线。
    #[test]
    fn legacy_session_without_csrf_still_loads() {
        let s = Session::decode("admin|1700000000").unwrap();
        assert!(s.csrf.is_empty());
    }

    #[test]
    fn malformed_session_is_rejected() {
        assert!(Session::decode("").is_none());
        assert!(Session::decode("admin|not-a-number|x").is_none());
    }
}
