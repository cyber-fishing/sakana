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
