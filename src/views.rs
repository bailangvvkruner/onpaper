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
    /// 先快照再落盘、落盘后再扣减：这中间的浏览会被下一次快照带上，
    /// 不会丢；扣减用 `fetch_sub`，即使中途有人 ++ 也只是少扣一点，
    /// 下轮补上，绝不会把计数扣成负数（`fetch_sub` 按值减，可能瞬时为负，
    /// 但下一轮会把多扣的补回来，长期不会漂移）。
    /// 严格说这要求落盘值 >= 快照值，我们传的是快照，成立。
    pub fn settle(&self, snapshot: &[(String, u64)]) {
        for (id, n) in snapshot {
            let shard = self.shard_of(id);
            let map = shard.counts.load();
            if let Some(counter) = map.get(id.as_str()) {
                counter.fetch_sub(*n, Ordering::Relaxed);
            }
        }
    }
}

impl Default for ViewCounter {
    fn default() -> Self {
        Self::new()
    }
}
