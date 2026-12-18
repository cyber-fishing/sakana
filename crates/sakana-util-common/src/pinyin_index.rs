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

    #[test]
    fn pinyin_keys_invariants_across_mixed_unicode_inputs() {
        let samples = [
            "",
            "ASCII Only 123!@#",
            "备忘录 Notes 2026 🚀",
            "剪贴板历史·统一收藏夹",
            "👩\u{200d}💻\t\n\0中文",
            "日本語と漢字",
        ];
        for s in samples {
            let (full, init) = keys(s);
            assert!(full.is_ascii(), "full must be ASCII for {s:?}");
            assert!(init.is_ascii(), "initials must be ASCII for {s:?}");
            assert!(init.len() <= full.len());
            if s.is_ascii() {
                assert!(full.is_empty() && init.is_empty());
            }
        }
    }
}
