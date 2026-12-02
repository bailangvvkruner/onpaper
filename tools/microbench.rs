// 微基准：把本轮修掉的三个热路径，用「改动前 / 改动后」两份实现同进程对比。
// 只用标准库，服务器上 `rustc -O` 直接编译。
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

/* ---------------- 1. plain_text 的链接折叠：O(N²) vs O(N) ---------------- */

fn plain_old(chars: &[char]) -> String {
    let mut result = String::with_capacity(chars.len());
    let mut idx = 0;
    while idx < chars.len() {
        if chars[idx] == '[' {
            if let Some(close) = chars[idx..].iter().position(|c| *c == ']') {
                let close = idx + close;
                if chars.get(close + 1) == Some(&'(') {
                    if let Some(paren) = chars[close..].iter().position(|c| *c == ')') {
                        let text: String = chars[idx + 1..close].iter().collect();
                        result.push_str(&text);
                        idx = close + paren + 1;
                        continue;
                    }
                }
            }
        }
        result.push(chars[idx]);
        idx += 1;
    }
    result
}

fn plain_new(chars: &[char]) -> String {
    let mut result = String::with_capacity(chars.len());
    let mut idx = 0;
    let mut close_scan = 0;
    let mut paren_scan = 0;
    while idx < chars.len() {
        if chars[idx] == '[' {
            let mut s = close_scan.max(idx + 1);
            let mut close = None;
            while s < chars.len() {
                if chars[s] == ']' { close = Some(s); break; }
                s += 1;
            }
            close_scan = s;
            if let Some(close) = close {
                if chars.get(close + 1) == Some(&'(') {
                    let mut p = paren_scan.max(close + 1);
                    let mut paren = None;
                    while p < chars.len() {
                        if chars[p] == ')' { paren = Some(p); break; }
                        p += 1;
                    }
                    paren_scan = p;
                    if let Some(paren) = paren {
                        result.extend(&chars[idx + 1..close]);
                        idx = paren + 1;
                        continue;
                    }
                }
                close_scan = close;
            }
        }
        result.push(chars[idx]);
        idx += 1;
    }
    result
}

/* ---------------- 2. strip_block：每轮 lowercase 剩余全文 vs 单次 CI 查找 ---------------- */

fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() { return None; }
    'outer: for i in 0..=(h.len() - n.len()) {
        for j in 0..n.len() {
            if h[i + j].to_ascii_lowercase() != n[j] { continue 'outer; }
        }
        return Some(i);
    }
    None
}

fn strip_old(html: &str, tag: &str) -> (String, u64) {
    let open = format!("<{tag}");
    let close = format!("</{tag}");
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    let mut bytes = 0u64;
    loop {
        let lower = rest.to_ascii_lowercase();
        bytes += rest.len() as u64;                 // 每次循环都分配一份剩余全文
        let Some(start) = lower.find(&open) else { out.push_str(rest); break; };
        out.push_str(&rest[..start]);
        let after = &lower[start..];
        let Some(gt) = after.find('>') else { break; };
        if after[..gt].ends_with('/') { rest = &rest[start + gt + 1..]; continue; }
        match after.find(&close) {
            Some(cend) => match lower[start + cend..].find('>') {
                Some(gend) => rest = &rest[start + cend + gend + 1..],
                None => break,
            },
            None => break,
        }
    }
    (out, bytes)
}

fn strip_new(html: &str, tag: &str) -> (String, u64) {
    let open = format!("<{tag}");
    let close = format!("</{tag}");
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    loop {
        let Some(start) = find_ci(rest, &open) else { out.push_str(rest); break; };
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let Some(gt) = after.find('>') else { break; };
        if after[..gt].trim_end().ends_with('/') { rest = &rest[start + gt + 1..]; continue; }
        match find_ci(&rest[start..], &close) {
            Some(cend) => match rest[start + cend..].find('>') {
                Some(gend) => rest = &rest[start + cend + gend + 1..],
                None => break,
            },
            None => break,
        }
    }
    (out, 0)
}

/* ---------------- 3. PageCache insert：整表 clone vs 1/16 分片 clone ---------------- */

type M = HashMap<String, Arc<String>>;

fn old_insert(all: &mut Arc<M>, k: String, v: Arc<String>) -> u64 {
    let n = all.len() as u64;
    let mut next = (**all).clone();
    next.insert(k, v);
    *all = Arc::new(next);
    n
}

fn new_insert(shards: &mut [Arc<M>; 16], k: String, v: Arc<String>) -> u64 {
    // 与 render.rs::shard_of 同一个散列：首字节 + 尾字节 + 长度
    let b = k.as_bytes();
    let mut x = b.len();
    x = x.wrapping_mul(31).wrapping_add(b[0] as usize);
    x = x.wrapping_mul(31).wrapping_add(b[b.len() - 1] as usize);
    let idx = x & 15;
    let n = shards[idx].len() as u64;
    let mut next = (*shards[idx]).clone();
    next.insert(k, v);
    shards[idx] = Arc::new(next);
    n
}

fn ms(d: std::time::Duration) -> f64 { d.as_secs_f64() * 1000.0 }

fn main() {
    println!("=== 1. plain_text：全是 '[' 的正文（管理员粘贴 / ZIP 导入） ===");
    println!("{:>10} {:>14} {:>14} {:>10}", "字符数", "旧版 ms", "新版 ms", "倍数");
    for n in [2_000usize, 5_000, 10_000, 20_000] {
        let chars: Vec<char> = "[".repeat(n).chars().collect();
        let t = Instant::now(); let a = plain_old(&chars); let d1 = t.elapsed();
        let t = Instant::now(); let b = plain_new(&chars); let d2 = t.elapsed();
        assert_eq!(a, b);
        println!("{:>10} {:>14.3} {:>14.3} {:>9.1}x", n, ms(d1), ms(d2), ms(d1) / ms(d2).max(0.0001));
    }

    println!();
    println!("=== 2. strip_block：含多个 <script> 块的大段 HTML ===");
    println!("{:>10} {:>10} {:>12} {:>12} {:>12} {:>10}", "字节", "块数", "旧版 ms", "新版 ms", "旧版临时分配", "倍数");
    for blocks in [200usize, 600, 1200] {
        let unit = format!("<script>var x = {};</script>{}", "a".repeat(2000), "p".repeat(1000));
        let html = unit.repeat(blocks);
        let t = Instant::now(); let (o1, b1) = strip_old(&html, "script"); let d1 = t.elapsed();
        let t = Instant::now(); let (o2, b2) = strip_new(&html, "script"); let d2 = t.elapsed();
        assert_eq!(o1, o2);
        println!("{:>10} {:>10} {:>12.2} {:>12.2} {:>10} MB {:>9.1}x",
                 html.len(), blocks, ms(d1), ms(d2), b1 / 1_048_576, ms(d1) / ms(d2).max(0.0001));
        let _ = b2;
    }

    println!();
    println!("=== 3. PageCache insert：缓存里 512 页，连续 2000 次写入 ===");
    let v = Arc::new("x".repeat(64));
    let mut all: Arc<M> = Arc::new(M::new());
    for i in 0..512 { old_insert(&mut all, format!("post:{i}"), v.clone()); }
    let mut shards: [Arc<M>; 16] = std::array::from_fn(|_| Arc::new(M::new()));
    for i in 0..512 { new_insert(&mut shards, format!("post:{i}"), v.clone()); }
    let t = Instant::now(); let mut c1 = 0u64;
    for i in 0..2000 { c1 += old_insert(&mut all, format!("new:{i}"), v.clone()); }
    let d1 = t.elapsed();
    let t = Instant::now(); let mut c2 = 0u64;
    for i in 0..2000 { c2 += new_insert(&mut shards, format!("new:{i}"), v.clone()); }
    let d2 = t.elapsed();
    println!("旧版 {:>8.2} ms · 累计复制 {:>9} 个条目", ms(d1), c1);
    println!("新版 {:>8.2} ms · 累计复制 {:>9} 个条目", ms(d2), c2);
    println!("耗时 {:>5.1}x · 复制量 {:>5.1}x", ms(d1) / ms(d2), c1 as f64 / c2 as f64);
}
