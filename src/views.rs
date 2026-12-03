use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;

use crate::render::FastHash;

type Counts = HashMap<Box<str>, Arc<AtomicU64>, FastHash>;

/// 分片数。文章页每次命中都要 `bump` 一次，全局单个原子会让所有核
/// 抢同一条缓存行 —— `PageCache::hits` 已经因为同样的原因分过片了，
/// 这里漏了一处。分片后不同文章的计数落在不同缓存行，互不干扰。
const VIEW_SHARDS: usize = 16;

struct ViewShard {
    counts: ArcSwap<Counts>,
    write: Mutex<()>,
    total: AtomicU64,
}

/// 进程内浏览量统计。
/// 热路径只有「一次原子装载 + 一次分片原子自增」，没有互斥量，
/// 也没有字符串分配；只有某篇文章第一次被访问时才走写路径。
pub struct ViewCounter {
    shards: Box<[ViewShard]>,
}

impl ViewCounter {
    pub fn new() -> Self {
        let shards: Vec<ViewShard> = (0..VIEW_SHARDS)
            .map(|_| ViewShard {
                counts: ArcSwap::from_pointee(Counts::default()),
                write: Mutex::new(()),
                total: AtomicU64::new(0),
            })
            .collect();
        Self { shards: shards.into_boxed_slice() }
    }

    #[inline]
    fn shard_of(&self, id: &str) -> &ViewShard {
        // 与缓存层同一套廉价散列：id 是 20 来字节的十六进制串，只需「够散」
        let b = id.as_bytes();
        let mut x = b.len();
        if let Some(&first) = b.first() {
            x = x.wrapping_mul(31).wrapping_add(first as usize);
        }
        if let Some(&last) = b.last() {
            x = x.wrapping_mul(31).wrapping_add(last as usize);
        }
        &self.shards[x & (VIEW_SHARDS - 1)]
    }

    #[inline]
    pub fn bump(&self, id: &str) {
        let shard = self.shard_of(id);
        shard.total.fetch_add(1, Ordering::Relaxed);
        {
            let map = shard.counts.load();
            if let Some(counter) = map.get(id) {
                counter.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        // 首次访问：写路径串行化，避免并发写丢计数
        let _guard = shard.write.lock();
        {
            let map = shard.counts.load();
            if let Some(counter) = map.get(id) {
                counter.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        // 只复制本分片（1/16），首访不再 O(N) 全表克隆
        let mut next = (**shard.counts.load()).clone();
        next.insert(id.into(), Arc::new(AtomicU64::new(1)));
        shard.counts.store(Arc::new(next));
    }

    pub fn total(&self) -> u64 {
        self.shards
            .iter()
            .map(|s| s.total.load(Ordering::Relaxed))
            .sum()
    }

    pub fn of(&self, id: &str) -> u64 {
        self.shard_of(id)
            .counts
            .load()
            .get(id)
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    pub fn top(&self, limit: usize) -> Vec<(String, u64)> {
        let mut items: Vec<(String, u64)> = Vec::with_capacity(64);
        for shard in self.shards.iter() {
            let map = shard.counts.load();
            items.extend(
                map.iter()
                    .map(|(k, v)| (k.to_string(), v.load(Ordering::Relaxed)))
                    .filter(|(_, count)| *count > 0),
            );
        }
        items.sort_by(|a, b| b.1.cmp(&a.1));
        items.truncate(limit);
        items
    }

    /// 拍一份「id → 累计增量」的快照，供持久化用。
    pub fn snapshot(&self) -> Vec<(String, u64)> {
        let mut out = Vec::with_capacity(64);
        for shard in self.shards.iter() {
            let map = shard.counts.load();
            out.extend(
                map.iter()
                    .map(|(k, v)| (k.to_string(), v.load(Ordering::Relaxed)))
                    .filter(|(_, count)| *count > 0),
            );
        }
        out
    }

    /// 持久化成功后，把已经落盘的增量减掉。
    ///
    /// **必须用饱和减法**：计数是 `u64`，`fetch_sub` 越界不是变成 0，
    /// 而是回绕成 `u64::MAX - n`（一个 20 位数字）。页面模板只在 `== 0`
    /// 时隐藏，`top()` 的 `> 0` 过滤也拦不住 —— 回绕值是正数，
    /// 于是必然把一个天文数字显示出来。
    ///
    /// 「落盘值一定 >= 当前计数」这个前提并不成立：落盘慢于一轮 tick、
    /// 或退出路径与定时任务各扣一次，都会越界。所以这里不赌前提。
    /// CAS 只在落盘路径（5 分钟一次）跑，命中路径仍然是一次纯自增。
    pub fn settle(&self, snapshot: &[(String, u64)]) {
        for (id, n) in snapshot {
            if *n == 0 {
                continue;
            }
            let shard = self.shard_of(id);
            let map = shard.counts.load();
            if let Some(counter) = map.get(id.as_str()) {
                let _ = counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                    Some(cur.saturating_sub(*n))
                });
            }
        }
    }
}

impl Default for ViewCounter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::ViewCounter;

    /// 落盘扣减必须饱和。
    ///
    /// 这是上一轮引入的真 bug：`fetch_sub` 在 `u64` 上越界不会停在 0，
    /// 而是回绕成 `u64::MAX - n`。模板只在 `== 0` 时隐藏浏览量，
    /// `top()` 的 `> 0` 过滤也拦不住（回绕值是正数），
    /// 于是页面上会显示一个 20 位数字。
    #[test]
    fn settle_never_wraps_below_zero() {
        let c = ViewCounter::new();
        c.bump("a");
        c.bump("a");
        assert_eq!(c.of("a"), 2);

        // 快照比当前计数大：模拟「两轮各扣一次」或落盘慢于一轮 tick
        c.settle(&[("a".to_string(), 100)]);
        assert_eq!(c.of("a"), 0);

        // 再扣一次也不会回绕
        c.settle(&[("a".to_string(), 1)]);
        assert_eq!(c.of("a"), 0);
        assert!(c.of("a") < 1000, "回绕会把这里变成 1.8e19");
    }

    /// 正常路径：只扣掉已落盘的部分，落盘之后新增的浏览要留着。
    #[test]
    fn settle_keeps_new_bumps() {
        let c = ViewCounter::new();
        for _ in 0..3 {
            c.bump("b");
        }
        c.settle(&[("b".to_string(), 2)]);
        assert_eq!(c.of("b"), 1);
    }

    /// 快照里出现 0 不该影响任何东西（空增量不该进 CAS）。
    #[test]
    fn settle_ignores_zero_and_unknown_ids() {
        let c = ViewCounter::new();
        c.bump("c");
        c.settle(&[("c".to_string(), 0), ("missing".to_string(), 5)]);
        assert_eq!(c.of("c"), 1);
        assert_eq!(c.of("missing"), 0);
    }
}
