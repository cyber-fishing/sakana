//! 拼音索引：全拼 + 首字母。索引构建期预计算，查询期零 IO。

use pinyin::ToPinyin;

/// 返回 `(全拼键, 首字母键)`。ASCII 字符由原名键覆盖，不进拼音键。
pub fn keys(name: &str) -> (String, String) {
    let mut full = String::new();
    let mut initials = String::new();
    for ch in name.chars() {
        if ch.is_ascii() {
            continue;
        }
        if let Some(py) = ch.to_pinyin() {
            let plain = py.plain();
            full.push_str(plain);
            if let Some(first) = plain.chars().next() {
                initials.push(first);
            }
        }
    }
    (full, initials)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_and_mixed_keys() {
        assert_eq!(keys("微信 (WeChat)"), ("weixin".into(), "wx".into()));
        assert_eq!(keys("设置"), ("shezhi".into(), "sz".into()));
    }
}
