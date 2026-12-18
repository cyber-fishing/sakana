//! 轻量 URL 识别与域名提取（纯字符串解析，零正则、零网络）。

/// 判断单行文本是否像 http/https URL（供剪贴板 Link 筛选与收藏夹打开判定）。
pub fn is_http_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) {
        return false;
    }
    let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty() && (host.contains('.') || host.starts_with("localhost"))
}

/// 从 URL 中提取展示域名（去掉 `www.` 前缀和端口）。
pub fn extract_domain(raw: &str) -> String {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host_port = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host_port.split(':').next().unwrap_or(host_port);
    host.strip_prefix("www.").unwrap_or(host).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_urls_and_extracts_domains() {
        assert!(is_http_url("https://github.com/cyber-fishing/sakana"));
        assert!(is_http_url("http://localhost:8080/health"));
        assert!(!is_http_url("hello world"));
        assert!(!is_http_url("https://has space.com"));
        assert_eq!(extract_domain("https://www.github.com/a/b"), "github.com");
    }
}
