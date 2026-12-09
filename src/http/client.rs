//! reqwest 客户端工厂。对应 Java `core.OkHttpClientFactory`。
//!
//! - **rustls** 替代 OpenSSL，避免 Windows/CI 上引入 C 依赖；
//! - 默认跟随重定向、复用连接池、加 `Accept-Language: zh-CN,zh;q=0.9,en;q=0.8`；
//! - 只提供 async client：blocking 版在 tokio `spawn_blocking` 里 drop 会 panic。

use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::Client;

#[cfg(test)]
use crate::config::ProxyConfig;
use crate::config::{AppConfig, ProxyMode};
use crate::http::system_proxy;

/// 控制 client 行为的小参数。`unsafe_ssl` 用于关闭 SSL 校验的老书源
/// （rate-limit.json 里 `0xs.net` 的 `ignoreSsl: true`）。
#[derive(Debug, Clone, Copy, Default)]
pub struct ClientOptions {
    /// 关闭 SSL 证书校验；仅用于声明了 `ignoreSsl` 的老书源。
    pub unsafe_ssl: bool,
}

/// 默认连接/读写超时（秒）。
const DEFAULT_TIMEOUT_SECS: u64 = 10;

/// 构造 async reqwest Client。共用当前 tokio runtime，**不**创建嵌套 runtime，
/// 可在 `tokio::spawn` 内部直接 `.await`。
///
/// # Errors
///
/// proxy / TLS / 超时等配置非法导致 `reqwest::Client` 构造失败时返回错误。
pub fn build_async_client(cfg: &AppConfig, opts: &ClientOptions) -> Result<Client> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(DEFAULT_TIMEOUT_SECS))
        .timeout(Duration::from_secs(DEFAULT_TIMEOUT_SECS))
        .pool_idle_timeout(Duration::from_mins(1))
        .redirect(reqwest::redirect::Policy::limited(10))
        .cookie_store(true)
        .default_headers({
            let mut h = reqwest::header::HeaderMap::new();
            h.insert(
                reqwest::header::ACCEPT_LANGUAGE,
                reqwest::header::HeaderValue::from_static("zh-CN,zh;q=0.9,en;q=0.8"),
            );
            h
        });

    // 三态模式在 `resolve_proxy_url` 里展开：`None` = 直连，所以这里不需要 match。
    // 手动模式 host 为空、或系统模式探测不到代理，都返回 `None`（静默直连，不阻断 client 构造）。
    if let Some(proxy_url) = system_proxy::resolve_proxy_url(&cfg.proxy) {
        let mut bypass = if matches!(cfg.proxy.proxy_mode, ProxyMode::System) {
            system_proxy::detect_bypass().unwrap_or_default()
        } else {
            String::new()
        };
        // cf-bypass 走 127.0.0.1，局域网书源也不该被系统代理劫持。
        for host in ["127.0.0.1", "localhost", "::1"] {
            if !bypass.is_empty() {
                bypass.push(',');
            }
            bypass.push_str(host);
        }
        let proxy = reqwest::Proxy::all(&proxy_url)
            .with_context(|| {
                format!(
                    "invalid proxy URL: {}",
                    system_proxy::redact_url(&proxy_url)
                )
            })?
            .no_proxy(reqwest::NoProxy::from_string(&bypass));
        builder = builder.proxy(proxy);
    }

    if opts.unsafe_ssl {
        builder = builder
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true);
    }

    builder.build().context("build reqwest async client failed")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::*;

    #[test]
    fn build_async_with_default_config_succeeds() {
        let cfg = AppConfig::default();
        let _client = build_async_client(&cfg, &ClientOptions::default()).unwrap();
    }

    #[test]
    fn build_async_with_manual_proxy_still_constructs() {
        // reqwest 的 Proxy::all 只做 URL 解析；不真正连。
        let cfg = AppConfig {
            proxy: ProxyConfig {
                proxy_mode: ProxyMode::Manual,
                proxy_host: "127.0.0.1".to_string(),
                proxy_port: 1,
            },
            ..AppConfig::default()
        };
        let _client = build_async_client(&cfg, &ClientOptions::default()).unwrap();
    }

    #[test]
    fn build_async_with_manual_proxy_and_blank_host_constructs() {
        // host 为空 → resolve_proxy_url 返回 None → 直连，不构造 Proxy。
        let cfg = AppConfig {
            proxy: ProxyConfig {
                proxy_mode: ProxyMode::Manual,
                proxy_host: String::new(),
                proxy_port: 7890,
            },
            ..AppConfig::default()
        };
        let _client = build_async_client(&cfg, &ClientOptions::default()).unwrap();
    }

    #[test]
    fn build_async_with_unsafe_ssl_succeeds() {
        let cfg = AppConfig::default();
        let opts = ClientOptions { unsafe_ssl: true };
        let _client = build_async_client(&cfg, &opts).unwrap();
    }

    /// 端到端：开本地 TCP listener 当 mock proxy，断言请求**确实打到 proxy**
    /// （HTTP 代理模式下 reqwest 把完整 URL 写进请求行，不打到目标主机）。
    /// 这才能证明 `Manual` 模式不是只"URL 解析没报错"。
    #[tokio::test]
    async fn manual_proxy_actually_routes_traffic_through_proxy() {
        use std::sync::{Arc, Mutex};

        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_port = listener.local_addr().unwrap().port();
        let received: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let received_clone = received.clone();
        let proxy_task = tokio::spawn(async move {
            // 接受 1 个连接（我们的 client 只发 1 个请求），读取请求行后回 200。
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                *received_clone.lock().unwrap() = Some(req);
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                    )
                    .await;
                let _ = sock.shutdown().await;
            }
        });

        let cfg = AppConfig {
            proxy: ProxyConfig {
                proxy_mode: ProxyMode::Manual,
                proxy_host: "127.0.0.1".into(),
                proxy_port: proxy_port as u16,
            },
            ..AppConfig::default()
        };
        let client = build_async_client(&cfg, &ClientOptions::default()).unwrap();

        // 3) 真实 GET —— URL 故意选 example.com，proxy 不会去连它，走代理才命中本 listener。
        let resp = client
            .get("http://example.com/proxy-check")
            .send()
            .await
            .expect("request through proxy should succeed");
        assert!(
            resp.status().is_success(),
            "proxy returned {}",
            resp.status()
        );

        let _ = proxy_task.await;
        let req_line = received
            .lock()
            .unwrap()
            .clone()
            .expect("mock proxy should have seen the request");
        let first_line = req_line.lines().next().unwrap_or("");
        assert!(
            first_line.starts_with("GET http://example.com/proxy-check"),
            "expected absolute-URL request line (proxy mode), got: {first_line:?}"
        );
    }
}
