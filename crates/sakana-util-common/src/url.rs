//! 轻量 URL 识别与域名提取（纯字符串解析，零正则、零网络）。

fn strip_http_scheme(raw: &str) -> Option<&str> {
    let bytes = raw.as_bytes();
    if bytes.len() >= 8 && bytes[..8].eq_ignore_ascii_case(b"https://") {
        Some(&raw[8..])
    } else if bytes.len() >= 7 && bytes[..7].eq_ignore_ascii_case(b"http://") {
        Some(&raw[7..])
    } else {
        None
    }
}

/// 判断单行文本是否像 http/https URL（供剪贴板 Link 筛选与收藏夹打开判定）。
pub fn is_http_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) {
        return false;
    }
    let Some(rest) = strip_http_scheme(trimmed) else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_lower = host.to_ascii_lowercase();
    !host.is_empty() && (host.contains('.') || host_lower.starts_with("localhost"))
}

/// 从 URL 中提取展示域名（去掉 `www.` 前缀和端口）。
pub fn extract_domain(raw: &str) -> String {
    let trimmed = raw.trim();
    let rest = strip_http_scheme(trimmed).unwrap_or(trimmed);
    let host_port = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host_port.split(':').next().unwrap_or(host_port);
    let lower = host.to_lowercase();
    lower.strip_prefix("www.").unwrap_or(&lower).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_urls_and_extracts_domains() {
        assert!(is_http_url("https://github.com/cyber-fishing/sakana"));
        assert!(is_http_url("HTTPS://WWW.GITHUB.COM/cyber-fishing/sakana"));
        assert!(is_http_url("http://localhost:8080/health"));
        assert!(!is_http_url("hello world"));
        assert!(!is_http_url("https://has space.com"));
        assert_eq!(extract_domain("https://www.github.com/a/b"), "github.com");
        assert_eq!(
            extract_domain("HTTPS://WWW.GitHub.com:443/a/b"),
            "github.com"
        );
    }

    #[test]
    fn fuzz_url_parser_invariants() {
        let schemes = ["http://", "https://", "HTTP://", "HTTPS://", "ftp://", ""];
        let hosts = [
            "example.com",
            "WWW.Rust-Lang.org:443",
            "localhost:3000",
            "has space.com",
            "",
            "中文.测试",
            ":::",
        ];
        let paths = ["", "/a/b?x=1#top", "/路径", " trailing "];
        for s in schemes {
            for h in hosts {
                for p in paths {
                    let cand = format!("{s}{h}{p}");
                    let valid = is_http_url(&cand);
                    let dom = extract_domain(&cand);
                    assert_eq!(dom, dom.to_lowercase());
                    if valid {
                        assert!(!dom.is_empty());
                        assert!(!dom.contains('/'));
                        assert!(!dom.contains('?'));
                        assert!(!dom.contains('#'));
                    }
                }
            }
        }
    }
}
