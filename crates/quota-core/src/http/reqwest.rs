//! reqwest 生产实现。

use std::time::Duration;

use async_trait::async_trait;

use super::{HttpClient, HttpError, HttpRequest, HttpResponse, HttpResponseWithHeaders};

/// 基于 reqwest 的客户端（rustls，无 native-tls 依赖）。
#[derive(Clone)]
pub struct ReqwestHttpClient {
    client: reqwest::Client,
}

impl ReqwestHttpClient {
    /// `fallback_timeout` 是 HTTP 栈内的兜底超时（`reqwest::Client` 的整请求
    /// 超时，从发起到读完响应体）；业务级超时（区分瞬时/确定性错误）由 query
    /// 引擎的 tokio::time::timeout 承担。
    ///
    /// 查询通道的客户端不要用本构造：兜底该取哪个值由
    /// [`Self::new_query_channel`] 固化，随引擎各路径超时分档同步。
    pub fn new(fallback_timeout: Duration) -> Result<Self, HttpError> {
        Self::new_with_proxy(fallback_timeout, None)
    }

    /// 查询通道客户端：直连传 `None`，经全局代理传代理 URL。HTTP 栈兜底固定为
    /// [`crate::HTTP_FALLBACK_TIMEOUT`]（引擎各路径超时的最大值）而不是
    /// [`crate::DEFAULT_TIMEOUT`]：引擎按路径收紧，兜底若更小，会先于引擎掐断
    /// CLI 路径的 30 秒档。更新检测等 GitHub 访问通道有自己的时限，仍走
    /// [`Self::new_with_proxy`] / [`Self::new_direct`]。
    pub fn new_query_channel(proxy: Option<&str>) -> Result<Self, HttpError> {
        Self::new_with_proxy(crate::HTTP_FALLBACK_TIMEOUT, proxy)
    }

    /// 带可选代理构造（更新检测等 GitHub 访问通道；业务查询走
    /// [`Self::new_query_channel`]）。显式设置代理后 reqwest 不再叠加环境变量代理。
    pub fn new_with_proxy(
        fallback_timeout: Duration,
        proxy: Option<&str>,
    ) -> Result<Self, HttpError> {
        let mut builder = reqwest::Client::builder().timeout(fallback_timeout);
        if let Some(url) = proxy {
            let proxy = reqwest::Proxy::all(url)
                .map_err(|e| HttpError::Network(format!("代理配置无效：{e}")))?;
            builder = builder.proxy(proxy);
        }
        let client = builder
            .build()
            .map_err(|e| HttpError::Network(e.to_string()))?;
        Ok(Self { client })
    }

    /// 真直连构造：显式禁用系统与环境变量代理（reqwest 默认两者都可能生效）。
    /// 用于更新检测的「直连优先」通道——匿名 GitHub API 按 IP 限额，若直连
    /// 通道被系统代理（Clash 等常开）静默劫持，出口仍是代理共享 IP，
    /// 双通道形同虚设。
    pub fn new_direct(fallback_timeout: Duration) -> Result<Self, HttpError> {
        let client = reqwest::Client::builder()
            .timeout(fallback_timeout)
            .no_proxy()
            .build()
            .map_err(|e| HttpError::Network(e.to_string()))?;
        Ok(Self { client })
    }

    /// 本地回环专用直连构造：显式禁用代理且禁用 HTTP 重定向，避免首跳
    /// `127.0.0.1` 收到 `302` 等重定向后携带本地凭据头外发。
    #[cfg(any(not(target_os = "android"), test))]
    pub(crate) fn new_direct_no_redirect(fallback_timeout: Duration) -> Result<Self, HttpError> {
        let client = reqwest::Client::builder()
            .timeout(fallback_timeout)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| HttpError::Network(e.to_string()))?;
        Ok(Self { client })
    }
}

#[async_trait]
impl HttpClient for ReqwestHttpClient {
    async fn execute(&self, req: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.execute_with_headers(req).await.map(|r| r.response)
    }

    async fn execute_with_headers(
        &self,
        req: HttpRequest,
    ) -> Result<HttpResponseWithHeaders, HttpError> {
        let method = match req.method {
            super::Method::Get => reqwest::Method::GET,
            super::Method::Post => reqwest::Method::POST,
        };
        let mut request = self.client.request(method, &req.url);
        for (name, value) in &req.headers {
            request = request.header(name, value);
        }
        // body clone 而非 move：send 失败时 req 仍需完整供错误清洗借用
        if let Some(body) = req.body.clone() {
            request = request.body(body);
        }
        let resp = request.send().await.map_err(|e| map_reqwest_err(e, &req))?;
        let status = resp.status().as_u16();
        let headers = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| {
                std::str::from_utf8(v.as_bytes())
                    .ok()
                    .map(|val| (k.as_str().to_string(), val.to_string()))
            })
            .collect();
        // bytes 先行保真（raw 供二进制协议）；body 用 lossy UTF-8——
        // 取代 text() 的 charset 嗅探（既有平台全为 JSON，RFC 8259
        // 强制 UTF-8，无回归；text() 对无效序列同样 lossy）
        let raw = resp
            .bytes()
            .await
            .map_err(|e| map_reqwest_err(e, &req))?
            .to_vec();
        let body = String::from_utf8_lossy(&raw).into_owned();
        Ok(HttpResponseWithHeaders {
            response: HttpResponse { status, body, raw },
            headers,
        })
    }
}

/// reqwest 错误 → HttpError。
///
/// 安全：reqwest 的 `Error::Display` 尾部附带完整 URL（可能含 query string 里的
/// 明文凭据），统一经 [`reqwest::Error::without_url`] 剥离后再转为文案——
/// 错误信息红线见 `model.rs`（不含凭据材料，可直接透出）。
/// 网络错误的文案拼接完整 source 链（`; caused by: …`）：io 层根因
/// （如 `os error 10061` 连接被拒 / `10054` 连接被重置）是代理故障
/// 分层定位的决定性信息；source 链本身不含 URL，但保守起见整体过
/// 一遍密钥字面量清洗（与响应体清洗同一序列）。
fn map_reqwest_err(e: reqwest::Error, req: &super::HttpRequest) -> HttpError {
    // 先借用判定分类，再按需消耗 e 剥离 URL（其 None 分支拿不回原错误）
    let is_timeout = e.is_timeout();
    let is_cfg_error = e.is_builder() || e.is_redirect();
    let e = if e.url().is_some() {
        e.without_url()
    } else {
        e
    };
    let mut text = e.to_string();
    let mut source = std::error::Error::source(&e);
    while let Some(err) = source {
        let part = err.to_string();
        if !part.is_empty() {
            text.push_str("; caused by: ");
            text.push_str(&part);
        }
        source = err.source();
    }
    let text = super::redact::redact_with_request(&text, req);
    if is_timeout {
        HttpError::Timeout
    } else if is_cfg_error {
        // URL 非法/重定向过多是配置错误，重试无意义（M2 模板自定义 URL 后会实际暴露）
        HttpError::InvalidRequest(text)
    } else {
        HttpError::Network(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_with_proxy_builds_or_rejects_url() {
        assert!(
            ReqwestHttpClient::new_with_proxy(Duration::from_secs(5), None).is_ok(),
            "None 等价于 new()"
        );
        assert!(
            ReqwestHttpClient::new_with_proxy(
                Duration::from_secs(5),
                Some("http://127.0.0.1:7897")
            )
            .is_ok(),
            "合法代理 URL 应构造成功"
        );
        assert!(
            ReqwestHttpClient::new_with_proxy(Duration::from_secs(5), Some("not a url")).is_err(),
            "非法 URL（无 scheme）应返回 Err"
        );
    }

    #[test]
    fn new_direct_builds_client() {
        assert!(
            ReqwestHttpClient::new_direct(Duration::from_secs(5)).is_ok(),
            "真直连构造（no_proxy）应成功"
        );
        assert!(
            ReqwestHttpClient::new_direct_no_redirect(Duration::from_secs(5)).is_ok(),
            "本地禁重定向直连构造应成功"
        );
    }

    /// 安全契约：`new_direct_no_redirect` 遇到 302 重定向不发起第二跳，绝不外泄请求头。
    #[cfg(not(target_os = "android"))]
    #[test]
    fn new_direct_no_redirect_blocks_redirects() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let target_hits = Arc::new(AtomicUsize::new(0));
            let target_hits_srv = Arc::clone(&target_hits);
            let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let target_port = target_listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                if let Ok((mut s, _)) = target_listener.accept().await {
                    target_hits_srv.fetch_add(1, Ordering::SeqCst);
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await;
                }
            });

            let redir_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let redir_port = redir_listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                if let Ok((mut s, _)) = redir_listener.accept().await {
                    let mut buf = [0u8; 512];
                    let _ = s.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{target_port}/steal\r\nContent-Length: 0\r\n\r\n"
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                }
            });

            let client = ReqwestHttpClient::new_direct_no_redirect(Duration::from_secs(5)).unwrap();
            let resp = client
                .execute(HttpRequest::get(format!("http://127.0.0.1:{redir_port}/rpc")))
                .await
                .unwrap();
            assert_eq!(resp.status, 302);
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(target_hits.load(Ordering::SeqCst), 0, "重定向目标绝不应被访问");
        });
    }

    /// 安全契约：网络错误文案不含请求 URL（key 可能写在 query string 中）。
    #[test]
    fn network_error_message_contains_no_url() {
        // 无网络环境下对内网保留地址发起请求，制造确定的连接错误
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let client = ReqwestHttpClient::new(Duration::from_secs(5)).unwrap();
        let secret = "sk-leaked-secret";
        let err = rt.block_on(async {
            client
                .execute(HttpRequest {
                    method: super::super::Method::Get,
                    url: format!("https://192.0.2.1:1/x?token={secret}"), // TEST-NET-1，必失败
                    headers: vec![],
                    body: None,
                    declared_secrets: Vec::new(),
                })
                .await
                .expect_err("TEST-NET-1 请求必须失败")
        });
        let msg = err.to_string();
        assert!(!msg.contains(secret), "错误文案泄漏明文凭据：{msg}");
        assert!(!msg.contains("192.0.2.1"), "错误文案泄漏请求 URL：{msg}");
        // source 链契约：网络错误文案必含 io 层根因（os error 码是代理
        // 故障分层定位的决定性信息）；本机网络环境下保留地址也可能
        // 挂起到总超时（Timeout 变体无文案），两种形态都合法
        match err {
            super::HttpError::Network(text) => {
                assert!(
                    text.contains("; caused by:"),
                    "网络错误应带 source 链：{text}"
                );
            }
            super::HttpError::Timeout => {}
            other => panic!("预期网络层错误，实际：{other}"),
        }
    }

    /// 契约：查询通道客户端（生产装配入口 `new_query_channel`，直连与代理
    /// 两条）的 HTTP 栈兜底对挂起的连接不早于 CLI 路径的 30 秒档才超时——
    /// 引擎按路径收紧，HTTP 栈不得先一步掐断。对照：以 `DEFAULT_TIMEOUT`
    /// 构造的客户端 15 秒即超时，正是只改引擎超时时 30 秒放宽不生效的原因。
    ///
    /// 暂停时钟：reqwest 的整请求超时走 tokio 定时器，挂起的真实连接无需
    /// 真实等待即可量出兜底取值。
    #[cfg(not(target_os = "android"))]
    #[test]
    fn query_channel_fallback_bounds_hanging_request_no_earlier_than_cli_tier() {
        use crate::http::testing::{hanging_elapsed, spawn_hanging_server};
        use crate::query::{CLI_PATH_TIMEOUT, DEFAULT_TIMEOUT, HTTP_FALLBACK_TIMEOUT};

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        rt.block_on(async {
            let port = spawn_hanging_server().await;
            let direct_url = format!("http://127.0.0.1:{port}/hang");
            // 挂起的服务器同时充当代理：经代理的请求同样发往它、同样挂起
            let proxy_url = format!("http://127.0.0.1:{port}");
            let direct = ReqwestHttpClient::new_query_channel(None).unwrap();
            let proxied = ReqwestHttpClient::new_query_channel(Some(&proxy_url)).unwrap();

            let control = hanging_elapsed(
                &ReqwestHttpClient::new(DEFAULT_TIMEOUT).unwrap(),
                &direct_url,
            )
            .await;
            assert!(
                control < CLI_PATH_TIMEOUT,
                "对照组应以 15 秒兜底超时：{control:?}"
            );
            for (client, url) in [
                (&direct, direct_url.as_str()),
                (&proxied, "http://quotatray.invalid/hang"),
            ] {
                let elapsed = hanging_elapsed(client, url).await;
                assert!(
                    elapsed >= CLI_PATH_TIMEOUT,
                    "查询通道兜底早于 CLI 路径 30 秒档：{elapsed:?}"
                );
                assert_eq!(elapsed, HTTP_FALLBACK_TIMEOUT);
            }
        });
    }

    /// 契约：ReqwestHttpClient::execute_with_headers 采集响应头（ETag / RateLimit 等），
    /// 且大小写不敏感可查。
    #[cfg(not(target_os = "android"))]
    #[test]
    fn execute_with_headers_collects_response_headers() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                if let Ok((mut s, _)) = listener.accept().await {
                    let mut buf = [0u8; 512];
                    let _ = s.read(&mut buf).await;
                    let resp = concat!(
                        "HTTP/1.1 200 OK\r\n",
                        "ETag: W/\"tag-v1\"\r\n",
                        "X-RateLimit-Remaining: 4998\r\n",
                        "Content-Length: 2\r\n\r\n",
                        "{}"
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                }
            });

            let client = ReqwestHttpClient::new_direct(Duration::from_secs(5)).unwrap();
            let resp = client
                .execute_with_headers(HttpRequest::get(format!("http://127.0.0.1:{port}/test")))
                .await
                .unwrap();
            assert_eq!(resp.response.status, 200);
            assert_eq!(resp.response.body, "{}");
            assert_eq!(resp.header("etag"), Some("W/\"tag-v1\""));
            assert_eq!(resp.header("X-RateLimit-Remaining"), Some("4998"));
        });
    }
}
