use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;

use crate::render::FastHash;

type Counts = HashMap<Box<str>, Arc<AtomicU64>, FastHash>;

/// 进程内浏览量统计。
/// 热路径只有「一次原子装载 + 一次原子自增」，既没有互斥量，也没有字符串分配；
/// 只有某篇文章第一次被访问时才走写路径。
pub struct ViewCounter {
    counts: ArcSwap<Counts>,
    write: Mutex<()>,
    total: AtomicU64,
}

impl ViewCounter {
    pub fn new() -> Self {
        Self {
            counts: ArcSwap::from_pointee(Counts::default()),
            write: Mutex::new(()),
            total: AtomicU64::new(0),
        }
    }

    #[inline]
    pub fn bump(&self, id: &str) {
        self.total.fetch_add(1, Ordering::Relaxed);
        {
            let map = self.counts.load();
            if let Some(counter) = map.get(id) {
                counter.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        // 首次访问：写路径串行化，避免并发写丢计数
        let _guard = self.write.lock();
        {
            let map = self.counts.load();
            if let Some(counter) = map.get(id) {
                counter.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        let mut next = (**self.counts.load()).clone();
        next.insert(id.into(), Arc::new(AtomicU64::new(1)));
        self.counts.store(Arc::new(next));
    }

    pub fn total(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }

    pub fn of(&self, id: &str) -> u64 {
        self.counts
            .load()
            .get(id)
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    pub fn top(&self, limit: usize) -> Vec<(String, u64)> {
        let map = self.counts.load();
        let mut items: Vec<(String, u64)> = map
            .iter()
            .map(|(k, v)| (k.to_string(), v.load(Ordering::Relaxed)))
            .filter(|(_, count)| *count > 0)
            .collect();
        drop(map);
        items.sort_by(|a, b| b.1.cmp(&a.1));
        items.truncate(limit);
        items
    }
}

impl Default for ViewCounter {
    fn default() -> Self {
        Self::new()
    }
}
