//! HTTP fetcher: shared reqwest client, ETag/Last-Modified (304), timeout, backoff retries,
//! bounded response bodies, and explicit proxy support.

use std::time::Duration;

#[derive(Debug, Clone)]
pub enum FetchOutcome {
    NotModified {
        etag: Option<String>,
        last_modified: Option<String>,
    },
    Success {
        body: Vec<u8>,
        content_type: Option<String>,
        etag: Option<String>,
        last_modified: Option<String>,
        status: u16,
    },
}

#[derive(Debug, Clone)]
pub struct FetchError {
    pub message: String,
    pub retryable: bool,
    pub is_network_down: bool,
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for FetchError {}

#[derive(Clone)]
pub struct Fetcher {
    client: reqwest::Client,
    max_bytes: usize,
    max_retries: u32,
}

impl Fetcher {
    pub fn new(timeout_secs: u64, max_bytes: usize, proxy_url: &str) -> Result<Self, FetchError> {
        let mut builder = reqwest::Client::builder()
            .user_agent("Xw/0.1 (Windows; RSS Reader)")
            .timeout(Duration::from_secs(timeout_secs.clamp(5, 60)))
            .connect_timeout(Duration::from_secs(10))
            .pool_max_idle_per_host(4)
            .redirect(reqwest::redirect::Policy::limited(5))
            .gzip(true)
            .brotli(true);

        let trimmed_proxy = proxy_url.trim();
        if !trimmed_proxy.is_empty() {
            match reqwest::Proxy::all(trimmed_proxy) {
                Ok(p) => builder = builder.proxy(p),
                Err(e) => {
                    return Err(FetchError {
                        message: format!("代理地址无效: {e}"),
                        retryable: false,
                        is_network_down: false,
                    });
                }
            }
        }

        let client = builder.build().map_err(|e| FetchError {
            message: format!("HTTP 客户端初始化失败: {e}"),
            retryable: false,
            is_network_down: false,
        })?;

        Ok(Self {
            client,
            max_bytes: max_bytes.clamp(256 * 1024, 20 * 1024 * 1024),
            max_retries: 2,
        })
    }

    pub fn with_max_retries(mut self, n: u32) -> Self {
        self.max_retries = n.min(5);
        self
    }

    pub async fn fetch_feed(
        &self,
        url: &str,
        etag: Option<&str>,
        last_modified: Option<&str>,
    ) -> Result<FetchOutcome, FetchError> {
        let parsed = url::Url::parse(url).map_err(|e| FetchError {
            message: format!("订阅地址无效: {e}"),
            retryable: false,
            is_network_down: false,
        })?;
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return Err(FetchError {
                message: "仅支持 http/https 订阅地址".into(),
                retryable: false,
                is_network_down: false,
            });
        }

        let mut attempt = 0u32;
        loop {
            let result = self.fetch_once(url, etag, last_modified).await;
            match result {
                Ok(out) => return Ok(out),
                Err(e) => {
                    if !e.retryable || attempt >= self.max_retries {
                        return Err(e);
                    }
                    // Exponential backoff with small deterministic jitter: 1s, 3s, ...
                    let delay_ms =
                        800u64 * (1u64 << attempt.min(4)) + (url.len() as u64 * 37 % 300);
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    attempt += 1;
                }
            }
        }
    }

    async fn fetch_once(
        &self,
        url: &str,
        etag: Option<&str>,
        last_modified: Option<&str>,
    ) -> Result<FetchOutcome, FetchError> {
        let mut req = self
            .client
            .get(url)
            .header(reqwest::header::ACCEPT, "application/rss+xml, application/atom+xml, application/xml, text/xml, application/json, text/html;q=0.8, */*;q=0.5");
        if let Some(tag) = etag.filter(|s| !s.trim().is_empty()) {
            req = req.header(reqwest::header::IF_NONE_MATCH, tag);
        }
        if let Some(lm) = last_modified.filter(|s| !s.trim().is_empty()) {
            req = req.header(reqwest::header::IF_MODIFIED_SINCE, lm);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| map_reqwest_err(&e, "连接失败"))?;
        let status = resp.status().as_u16();

        if status == 304 {
            let etag_new =
                header_string(&resp, reqwest::header::ETAG).or_else(|| etag.map(|s| s.to_string()));
            let lm_new = header_string(&resp, reqwest::header::LAST_MODIFIED)
                .or_else(|| last_modified.map(|s| s.to_string()));
            return Ok(FetchOutcome::NotModified {
                etag: etag_new,
                last_modified: lm_new,
            });
        }

        if status == 429 || status >= 500 {
            return Err(FetchError {
                message: format!("HTTP {status} 服务器暂时不可用或限流"),
                retryable: true,
                is_network_down: false,
            });
        }
        if !(200..300).contains(&status) {
            return Err(FetchError {
                message: format!("HTTP {status} 请求被拒绝"),
                retryable: false,
                is_network_down: false,
            });
        }

        let content_type = header_string(&resp, reqwest::header::CONTENT_TYPE);
        let etag_new = header_string(&resp, reqwest::header::ETAG);
        let lm_new = header_string(&resp, reqwest::header::LAST_MODIFIED);

        if let Some(len_str) = resp
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
        {
            if let Ok(len) = len_str.parse::<usize>() {
                if len > self.max_bytes {
                    return Err(FetchError {
                        message: format!(
                            "响应体超过大小限制 ({} MB)",
                            self.max_bytes / (1024 * 1024)
                        ),
                        retryable: false,
                        is_network_down: false,
                    });
                }
            }
        }

        // Reject HTML pages early if Content-Type clearly declares text/html — though some valid feeds
        // (like wallstreetcn) label text/html, so we check body content below instead of rejecting on header.
        let mut body = Vec::new();
        let mut stream = resp;
        while let Some(chunk) = stream
            .chunk()
            .await
            .map_err(|e| map_reqwest_err(&e, "读取响应失败"))?
        {
            if body.len() + chunk.len() > self.max_bytes {
                return Err(FetchError {
                    message: format!("响应体超过大小限制 ({} MB)", self.max_bytes / (1024 * 1024)),
                    retryable: false,
                    is_network_down: false,
                });
            }
            body.extend_from_slice(&chunk);
        }

        if body.is_empty() {
            return Err(FetchError {
                message: "服务器返回空内容".into(),
                retryable: true,
                is_network_down: false,
            });
        }

        // If content_type says html and body starts with <!doctype html or <html, fail fast with clear message
        if let Some(ct) = &content_type {
            if ct.to_ascii_lowercase().contains("text/html") {
                let head =
                    String::from_utf8_lossy(&body[..body.len().min(512)]).to_ascii_lowercase();
                if head.contains("<!doctype html")
                    || head
                        .trim_start_matches('\u{feff}')
                        .trim_start()
                        .starts_with("<html")
                {
                    return Err(FetchError {
                        message: "该地址返回的是网页而非 RSS/Atom 订阅源".into(),
                        retryable: false,
                        is_network_down: false,
                    });
                }
            }
        }

        Ok(FetchOutcome::Success {
            body,
            content_type,
            etag: etag_new,
            last_modified: lm_new,
            status,
        })
    }
}

fn header_string(resp: &reqwest::Response, name: reqwest::header::HeaderName) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn map_reqwest_err(e: &reqwest::Error, context: &str) -> FetchError {
    let is_timeout = e.is_timeout();
    let is_connect = e.is_connect();
    let retryable = is_timeout || is_connect || e.is_request() || e.is_body();
    let short = e.to_string();
    let msg = if is_timeout {
        format!("{context}：请求超时")
    } else if is_connect {
        // Extract concise reason without giant URL noise
        format!("{context}：无法连接服务器（检查网络或代理）")
    } else {
        let first_line = short.lines().next().unwrap_or(&short);
        format!(
            "{context}：{}",
            first_line.chars().take(120).collect::<String>()
        )
    };
    FetchError {
        message: msg,
        retryable,
        is_network_down: is_connect || is_timeout,
    }
}
