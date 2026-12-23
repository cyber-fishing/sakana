//! 拼音索引与音节边界匹配：支持多音字、中英混排、全拼/首字母缩写匹配与高亮定位。

use pinyin::{ToPinyin, ToPinyinMulti};

const MAX_UNITS: usize = 96;
const MAX_QUERY_BYTES: usize = 48;
const MAX_READINGS_PER_CHAR: usize = 4;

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

enum UnitKind {
    Ascii(u8),
    Hanzi(Vec<&'static str>),
}

struct Unit {
    byte_start: usize,
    byte_end: usize,
    word_start: bool,
    kind: UnitKind,
}

fn tokenize_units(text: &str) -> Vec<Unit> {
    let mut units = Vec::new();
    let mut next_word_start = true;
    let mut prev_ascii_lower = false;

    for (byte_idx, ch) in text.char_indices() {
        if units.len() >= MAX_UNITS {
            break;
        }
        if !ch.is_ascii()
            && let Some(multi) = ch.to_pinyin_multi()
        {
            let mut readings = Vec::new();
            for py in multi {
                let plain = py.plain();
                if !plain.is_empty() && plain.is_ascii() && !readings.contains(&plain) {
                    readings.push(plain);
                    if readings.len() >= MAX_READINGS_PER_CHAR {
                        break;
                    }
                }
            }
            if !readings.is_empty() {
                units.push(Unit {
                    byte_start: byte_idx,
                    byte_end: byte_idx + ch.len_utf8(),
                    word_start: true,
                    kind: UnitKind::Hanzi(readings),
                });
                next_word_start = false;
                prev_ascii_lower = false;
                continue;
            }
        }
        if ch.is_ascii_alphanumeric() {
            let is_camel = prev_ascii_lower && ch.is_ascii_uppercase();
            let ws = next_word_start || is_camel;
            units.push(Unit {
                byte_start: byte_idx,
                byte_end: byte_idx + 1,
                word_start: ws,
                kind: UnitKind::Ascii(ch.to_ascii_lowercase() as u8),
            });
            next_word_start = false;
            prev_ascii_lower = ch.is_ascii_lowercase();
        } else {
            next_word_start = true;
            prev_ascii_lower = false;
        }
    }
    units
}

#[derive(Clone, Copy)]
enum MemoCell {
    Impossible,
    Best { score: i32, consume: u8 },
}

fn solve_pinyin(query: &str, text: &str) -> Option<(i32, Vec<(usize, usize)>)> {
    if query.is_empty()
        || query.len() > MAX_QUERY_BYTES
        || !query.bytes().all(|b| b.is_ascii_alphanumeric())
        || text.is_ascii()
    {
        return None;
    }
    let units = tokenize_units(text);
    if !units.iter().any(|u| matches!(u.kind, UnitKind::Hanzi(_))) {
        return None;
    }

    let q: Vec<u8> = query.bytes().map(|b| b.to_ascii_lowercase()).collect();
    let n = units.len();
    let m = q.len();
    let stride_qi = 4;
    let stride_u = (m + 1) * stride_qi;
    let idx = |u: usize, qi: usize, pm: usize, am: usize| -> usize {
        u * stride_u + qi * stride_qi + pm * 2 + am
    };

    let mut dp = vec![MemoCell::Impossible; (n + 1) * stride_u];

    for u in (0..=n).rev() {
        for qi in (0..=m).rev() {
            for pm in 0..2 {
                for am in 0..2 {
                    let cell = if qi == m {
                        let base = if am == 1 && u == n {
                            12
                        } else {
                            -((n as i32).min(16))
                        };
                        MemoCell::Best {
                            score: base,
                            consume: 0,
                        }
                    } else if u == n {
                        MemoCell::Impossible
                    } else {
                        let mut best: Option<(i32, u8)> = None;
                        if let MemoCell::Best { score, .. } = dp[idx(u + 1, qi, 0, 0)] {
                            best = Some((score, 0));
                        }
                        match &units[u].kind {
                            UnitKind::Ascii(b) => {
                                if q[qi] == *b
                                    && let MemoCell::Best {
                                        score: next_score, ..
                                    } = dp[idx(u + 1, qi + 1, 1, am)]
                                {
                                    let gain =
                                        10 + if u == 0 {
                                            8
                                        } else if units[u].word_start {
                                            4
                                        } else {
                                            0
                                        } + if pm == 1 { 6 } else { 0 }
                                            + 1;
                                    let cand = gain + next_score;
                                    if best.is_none_or(|(bs, _)| cand > bs) {
                                        best = Some((cand, 1));
                                    }
                                }
                            }
                            UnitKind::Hanzi(readings) => {
                                let max_k = readings
                                    .iter()
                                    .map(|r| r.len())
                                    .max()
                                    .unwrap_or(0)
                                    .min(m - qi);
                                for k in 1..=max_k {
                                    let slice = &q[qi..qi + k];
                                    if !readings
                                        .iter()
                                        .any(|r| r.len() >= k && r.as_bytes()[..k] == *slice)
                                    {
                                        continue;
                                    }
                                    if let MemoCell::Best {
                                        score: next_score, ..
                                    } = dp[idx(u + 1, qi + k, 1, am)]
                                    {
                                        let full_syllable = k > 1
                                            && readings
                                                .iter()
                                                .any(|r| r.len() == k && r.as_bytes() == slice);
                                        let gain = 14
                                            + if u == 0 { 10 } else { 0 }
                                            + if pm == 1 { 8 } else { 0 }
                                            + ((k as i32 - 1) * 4)
                                            + if full_syllable { 2 } else { 0 }
                                            + 1;
                                        let cand = gain + next_score;
                                        if best.is_none_or(|(bs, _)| cand > bs) {
                                            best = Some((cand, k as u8));
                                        }
                                    }
                                }
                            }
                        }
                        match best {
                            Some((score, consume)) => MemoCell::Best { score, consume },
                            None => MemoCell::Impossible,
                        }
                    };
                    dp[idx(u, qi, pm, am)] = cell;
                }
            }
        }
    }

    let MemoCell::Best { score, .. } = dp[idx(0, 0, 0, 1)] else {
        return None;
    };

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut u = 0;
    let mut qi = 0;
    let mut pm = 0;
    let mut am = 1;
    while qi < m && u < n {
        let MemoCell::Best { consume, .. } = dp[idx(u, qi, pm, am)] else {
            break;
        };
        if consume == 0 {
            u += 1;
            pm = 0;
            am = 0;
        } else {
            let (s, e) = (units[u].byte_start, units[u].byte_end);
            if let Some(last) = ranges.last_mut()
                && s <= last.1
            {
                last.1 = last.1.max(e);
            } else {
                ranges.push((s, e));
            }
            u += 1;
            qi += consume as usize;
            pm = 1;
        }
    }
    Some((score, ranges))
}

/// 音节边界感知的拼音匹配打分（支持多音字与中英混排）。
/// 仅在 `query` 为纯 ASCII 字母数字且 `text` 含汉字时匹配；否则返回 `None`。
pub fn pinyin_score(query: &str, text: &str) -> Option<i32> {
    solve_pinyin(query, text).map(|(score, _)| score)
}

/// 返回按拼音匹配命中的 `text` UTF-8 字节区间（已合并相邻区间，可直接用于标题高亮）。
pub fn matched_byte_ranges(query: &str, text: &str) -> Vec<(usize, usize)> {
    solve_pinyin(query, text)
        .map(|(_, ranges)| ranges)
        .unwrap_or_default()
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

    #[test]
    fn syllable_polyphone_mixed_ascii_and_highlights() {
        // 缩写与全拼：大小写无关
        assert!(pinyin_score("wx", "微信").is_some());
        assert!(pinyin_score("WX", "微信").is_some());
        assert!(pinyin_score("weix", "微信").is_some());
        assert!(pinyin_score("weixin", "微信").is_some());
        assert!(pinyin_score("zd", "终端").is_some());
        assert!(pinyin_score("ZD", "终端").is_some());
        assert!(pinyin_score("zhongd", "终端").is_some());
        assert!(pinyin_score("zhongduan", "终端").is_some());

        // 拒绝跨音节尾字母误命中
        assert!(pinyin_score("gd", "终端").is_none());
        assert!(pinyin_score("nh", "中华").is_none());

        // 多音字与中英混排
        assert!(pinyin_score("qqyy", "QQ音乐").is_some());
        assert!(pinyin_score("yinyue", "音乐").is_some());
        assert!(pinyin_score("yh", "银行").is_some());
        assert!(pinyin_score("cq", "重庆").is_some());
        assert!(pinyin_score("ghzn", "GitHub 指南").is_some());

        // 精确高亮区间："sz" 命中 "系统设置" 中的 "设置"
        let text = "系统设置";
        let ranges = matched_byte_ranges("sz", text);
        assert_eq!(ranges, vec![("系统".len(), text.len())]);
        assert_eq!(&text[ranges[0].0..ranges[0].1], "设置");

        // 纯英文、空串、含符号或非 ASCII 查询不走拼音打分
        assert!(pinyin_score("terminal", "Terminal").is_none());
        assert!(pinyin_score("", "终端").is_none());
        assert!(pinyin_score("终端", "终端").is_none());
        assert!(pinyin_score("a-b", "终端").is_none());
    }

    /// 笨参考实现：纯回溯检查 `q` 是否能按音节前缀序列匹配 `units`。
    fn naive_match(q: &[u8], qi: usize, units: &[Unit], u: usize) -> bool {
        if qi == q.len() {
            return true;
        }
        if u == units.len() {
            return false;
        }
        if naive_match(q, qi, units, u + 1) {
            return true;
        }
        match &units[u].kind {
            UnitKind::Ascii(b) => q[qi] == *b && naive_match(q, qi + 1, units, u + 1),
            UnitKind::Hanzi(readings) => {
                for r in readings {
                    let rb = r.as_bytes();
                    let max_k = rb.len().min(q.len() - qi);
                    for k in 1..=max_k {
                        if rb[..k] == q[qi..qi + k] && naive_match(q, qi + k, units, u + 1) {
                            return true;
                        }
                    }
                }
                false
            }
        }
    }

    fn naive_pinyin_matches(query: &str, text: &str) -> bool {
        if query.is_empty()
            || query.len() > MAX_QUERY_BYTES
            || !query.bytes().all(|b| b.is_ascii_alphanumeric())
            || text.is_ascii()
        {
            return false;
        }
        let units = tokenize_units(text);
        if !units.iter().any(|u| matches!(u.kind, UnitKind::Hanzi(_))) {
            return false;
        }
        let q: Vec<u8> = query.bytes().map(|b| b.to_ascii_lowercase()).collect();
        naive_match(&q, 0, &units, 0)
    }

    #[test]
    fn differential_pinyin_dp_matches_naive_oracle() {
        const TEXT_CHARS: &[char] = &[
            '微', '信', '终', '端', '乐', '行', '重', '藏', '设', '置', 'Q', 'a', 'z', '0', ' ',
            '-', '🚀',
        ];
        const QUERY_CHARS: &[char] = &[
            'w', 'x', 'z', 'd', 'y', 'l', 'h', 'c', 's', 'q', 'a', '0', 'g', 'n', 'e', 'i', 'o',
            'u',
        ];
        let mut rng: u64 = 0x51A4_BEEF_1234;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for _ in 0..500 {
            let tlen = (next() as usize) % 9;
            let text: String = (0..tlen)
                .map(|_| TEXT_CHARS[(next() as usize) % TEXT_CHARS.len()])
                .collect();
            let qlen = (next() as usize) % 7;
            let query: String = (0..qlen)
                .map(|_| QUERY_CHARS[(next() as usize) % QUERY_CHARS.len()])
                .collect();

            let dp_hit = pinyin_score(&query, &text).is_some();
            let oracle_hit = naive_pinyin_matches(&query, &text);
            assert_eq!(
                dp_hit, oracle_hit,
                "pinyin DP disagreed with oracle for query={query:?} text={text:?}"
            );
            if dp_hit {
                let spans = matched_byte_ranges(&query, &text);
                assert!(!spans.is_empty());
                for (s, e) in spans {
                    assert!(s < e && e <= text.len());
                    assert!(text.is_char_boundary(s) && text.is_char_boundary(e));
                }
            }
        }
    }
}
