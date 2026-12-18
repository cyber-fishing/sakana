//! sakana-util-common —— 平台中立的模块共享助手。
//!
//! 只沉淀被多个模块复用的纯逻辑（Rule of Three 下沉，永不上浮进 Core）：
//! - `usage_bonus`: 频次 + 近因加权排序
//! - `matcher`: 子序列模糊打分（含驼峰/词边界加分）
//! - `pinyin_index`: 中文全拼 + 首字母索引
//! - `url`: URL 识别与域名提取
//! - `favorites_store`: 剪贴板收藏项与自定义收藏项的单写者原子 TOML 存储

pub mod favorites_store;
pub mod matcher;
pub mod pinyin_index;
pub mod url;

use sakana_protocol::{ActionId, UsageReader};
use std::time::{Duration, SystemTime};

const DAY: Duration = Duration::from_secs(86_400);
const WEEK: Duration = Duration::from_secs(7 * 86_400);

/// 频次 + 近因加权：`min(count, 20) * 2`；24h 内 +10，7d 内 +5。
pub fn usage_bonus(usage: Option<&UsageReader>, item_key: &str) -> i32 {
    let Some(stat) = usage.and_then(|u| u.stat(item_key, ActionId::PRIMARY)) else {
        return 0;
    };
    let freq = (stat.count.min(20) as i32) * 2;
    let age = SystemTime::now()
        .duration_since(stat.last_used)
        .unwrap_or(Duration::ZERO);
    let recency = if age < DAY {
        10
    } else if age < WEEK {
        5
    } else {
        0
    };
    freq + recency
}

#[cfg(test)]
mod tests {
    use super::*;
    use sakana_protocol::{UsageRead, UsageStat};
    use std::sync::Arc;

    struct FakeUsage {
        stat: Option<UsageStat>,
    }

    impl UsageRead for FakeUsage {
        fn stat(&self, item_key: &str, action: ActionId) -> Option<UsageStat> {
            (item_key == "hit" && action == ActionId::PRIMARY)
                .then_some(self.stat)
                .flatten()
        }
    }

    #[test]
    fn usage_bonus_covers_all_recency_buckets_and_count_cap() {
        assert_eq!(usage_bonus(None, "hit"), 0);

        let now = SystemTime::now();
        let make = |count: u64, age: Duration| -> UsageReader {
            Arc::new(FakeUsage {
                stat: Some(UsageStat {
                    count,
                    last_used: now.checked_sub(age).unwrap_or(now),
                }),
            })
        };

        let recent = make(3, Duration::from_secs(60));
        assert_eq!(usage_bonus(Some(&recent), "miss"), 0);
        assert_eq!(usage_bonus(Some(&recent), "hit"), 3 * 2 + 10);

        let within_week = make(5, Duration::from_secs(2 * 86_400));
        assert_eq!(usage_bonus(Some(&within_week), "hit"), 5 * 2 + 5);

        let stale_capped = make(99, Duration::from_secs(14 * 86_400));
        assert_eq!(usage_bonus(Some(&stale_capped), "hit"), 20 * 2);
    }
}
