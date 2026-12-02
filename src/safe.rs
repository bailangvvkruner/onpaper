//! 用户输入的兜底执行。
//!
//! 导入包、粘贴的富文本、备份 ZIP 都是不可信输入。解析器里只要有一处
//! 下标算错，`panic` 就会沿着调用栈往上冲——`panic = "unwind"` 下它只结束
//! 当前任务，客户端拿到的却是一个被掐断的连接。这里把它收敛成一次普通的
//! 失败，交给上层回一句「内容异常」，站点的其余部分完全不受影响。

/// 在隔离边界里运行纯同步的解析工作。
///
/// 返回 `None` 表示内部 panic 已被吞掉并记入日志；调用方应当按「解析失败」
/// 处理，而不是继续使用返回值。
pub fn guarded<T>(what: &str, f: impl FnOnce() -> T) -> Option<T> {
    // 默认的 panic 输出会直接打到 stderr，这里换成本地化的一行日志，
    // 顺便保留 original hook 的行为（panic = abort 时不会走到这里）。
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(value) => Some(value),
        Err(_) => {
            tracing::error!(target: "onpaper::safe", "解析「{}」时触发内部错误，已按失败处理", what);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passes_through_normal_values() {
        assert_eq!(guarded("ok", || 7), Some(7));
    }

    #[test]
    fn swallows_panic() {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let out = guarded::<u8>("boom", || panic!("坏输入"));
        std::panic::set_hook(prev);
        assert_eq!(out, None);
    }
}
