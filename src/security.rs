use std::collections::HashMap;
use std::sync::{Arc, RwLock};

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

pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
            return Some(rest.to_string());
        }
    }
    None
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
}

/// 会话：内存缓存 + redb 持久化，重启不掉登录。
pub struct SessionStore {
    store: Arc<Store>,
    cache: RwLock<HashMap<String, Session>>,
    pub secure_cookie: bool,
}

impl SessionStore {
    pub fn new(store: Arc<Store>, secure_cookie: bool) -> Arc<Self> {
        Arc::new(Self { store, cache: RwLock::new(HashMap::new()), secure_cookie })
    }

    pub fn create(&self, user: &str) -> Result<String> {
        let token = random_hex(32);
        let exp = crate::util::now_secs() + SESSION_TTL;
        let session = Session { user: user.to_string(), exp };
        self.store.session_put(&token, &format!("{}|{}", session.user, exp))?;
        if let Ok(mut cache) = self.cache.write() {
            cache.insert(token.clone(), session);
        }
        Ok(token)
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
        // 缓存未命中：回落数据库（多进程或重启后会走到这里）
        let text = self.store.session_get(token).ok().flatten()?;
        let mut parts = text.split('|');
        let user = parts.next()?.to_string();
        let exp: i64 = parts.next()?.parse().ok()?;
        if exp <= crate::util::now_secs() {
            return None;
        }
        let session = Session { user, exp };
        if let Ok(mut cache) = self.cache.write() {
            cache.insert(token.to_string(), session.clone());
        }
        Some(session)
    }

    pub fn destroy(&self, token: &str) {
        if let Ok(mut cache) = self.cache.write() {
            cache.remove(token);
        }
        let _ = self.store.session_del(token);
    }

    /// 踢掉某个账号的其它会话（改密码后调用）
    pub fn destroy_user(&self, user: &str, except: Option<&str>) {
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
