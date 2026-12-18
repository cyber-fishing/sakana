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
}
