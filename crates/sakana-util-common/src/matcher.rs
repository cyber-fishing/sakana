//! 模糊子序列匹配与打分（Rule of Three 下沉自 App/Clipboard/Favorites）。

/// 对单个键做子序列 fuzzy 打分。不匹配返回 `None`。
/// 调用方保证 `query` 已小写；`key` 允许保留原始大小写以识别驼峰词首边界。
pub fn fuzzy_score(query: &str, key: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let q: Vec<char> = query.chars().collect();
    let k: Vec<char> = key.chars().collect();
    if q.len() > k.len() {
        return None;
    }
    let mut score = 0i32;
    let mut qi = 0;
    let mut prev_matched = false;
    for (i, &c) in k.iter().enumerate() {
        let lower_c = if c.is_ascii() {
            c.to_ascii_lowercase()
        } else {
            c.to_lowercase().next().unwrap_or(c)
        };
        if qi < q.len() && lower_c == q[qi] {
            score += 10;
            if prev_matched {
                score += 6;
            }
            if i == 0 {
                score += 8;
            } else if word_boundary(&k, i) {
                score += 4;
            }
            prev_matched = true;
            qi += 1;
        } else {
            prev_matched = false;
        }
    }
    if qi < q.len() {
        return None;
    }
    score -= ((k.len() - q.len()) as i32).min(20);
    Some(score)
}

fn word_boundary(k: &[char], i: usize) -> bool {
    matches!(k[i - 1], ' ' | '-' | '_' | '.' | '/' | ':')
        || (k[i - 1].is_lowercase() && k[i].is_uppercase())
}

/// 在多个候选键（原文、全拼、首字母、别名等）中取最高分。
pub fn best_score(query: &str, keys: &[&str]) -> Option<i32> {
    keys.iter().filter_map(|k| fuzzy_score(query, k)).max()
}

/// 支持空格分词的多词匹配：每个词都必须命中任意一个候选键，总分相加。
pub fn multi_token_score(query: &str, keys: &[&str]) -> Option<i32> {
    let tokens: Vec<&str> = query.split_whitespace().collect();
    if tokens.is_empty() {
        return Some(0);
    }
    let mut total = 0i32;
    for tok in tokens {
        total += best_score(tok, keys)?;
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subsequence_and_camel_scoring() {
        assert!(fuzzy_score("zz", "visual studio code").is_none());
        let camel = fuzzy_score("vc", "VisualStudioCode").unwrap();
        let flat = fuzzy_score("vc", "visualstudiocode").unwrap();
        assert_eq!(camel - flat, 4);
    }

    #[test]
    fn multi_token_matches_across_keys() {
        let s = multi_token_score("wx chat", &["微信", "weixin", "wx", "WeChat"]);
        assert!(s.is_some());
        assert!(multi_token_score("wx nope", &["微信", "weixin", "wx"]).is_none());
    }

    /// 15 行笨参考实现：纯粹判定 `q_lower` 是否是 `key` 逐字符小写后的子序列。
    fn naive_is_subsequence(q_lower: &str, key: &str) -> bool {
        let mut q_chars = q_lower.chars().peekable();
        for c in key.chars() {
            let lc = if c.is_ascii() {
                c.to_ascii_lowercase()
            } else {
                c.to_lowercase().next().unwrap_or(c)
            };
            if q_chars.peek() == Some(&lc) {
                q_chars.next();
            }
        }
        q_chars.peek().is_none()
    }

    #[test]
    fn differential_fuzzy_and_multi_token_match_naive_oracle() {
        const ALPHABET: &[char] = &[
            'a', 'b', 'c', 'A', 'B', 'C', '0', '1', '-', '_', ' ', '/', '微', '信', '鱼', '🚀',
        ];
        let mut rng: u64 = 0xD1FF_F022_0001;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let gen_str = |next: &mut dyn FnMut() -> u64, max_len: usize| -> String {
            let len = (next() as usize) % (max_len + 1);
            (0..len)
                .map(|_| ALPHABET[(next() as usize) % ALPHABET.len()])
                .collect()
        };

        for _ in 0..600 {
            let key1 = gen_str(&mut next, 24);
            let key2 = gen_str(&mut next, 24);
            let raw_q = gen_str(&mut next, 6);
            let q_lower = raw_q.to_lowercase();

            assert_eq!(
                fuzzy_score(&q_lower, &key1).is_some(),
                naive_is_subsequence(&q_lower, &key1),
                "fuzzy_score disagreed with naive oracle for q={q_lower:?} key={key1:?}"
            );

            let multi_q = format!(
                "{} {}",
                gen_str(&mut next, 3).to_lowercase(),
                gen_str(&mut next, 3).to_lowercase()
            );
            let expected_multi = multi_q
                .split_whitespace()
                .all(|tok| naive_is_subsequence(tok, &key1) || naive_is_subsequence(tok, &key2));
            assert_eq!(
                multi_token_score(&multi_q, &[key1.as_str(), key2.as_str()]).is_some(),
                expected_multi,
                "multi_token_score disagreed with naive oracle for q={multi_q:?}"
            );
        }
    }
}
