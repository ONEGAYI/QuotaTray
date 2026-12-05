//! HTTP 访问抽象：Provider 实现只依赖 [`HttpClient`] trait，
//! 单测注入 mock，生产使用 reqwest 实现。

pub mod redact;
pub mod reqwest;

pub use self::reqwest::ReqwestHttpClient;

use async_trait::async_trait;

/// 请求方法。M1 仅需 GET/POST（声明式模板与脚本引擎后续按需扩展）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

impl Method {
    pub fn as_str(&self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
        }
    }
}

/// 与具体 HTTP 栈无关的请求描述。
#[derive(Clone)]
pub struct HttpRequest {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    /// 执行器显式登记的明文凭据（模板 DSL 允许把 apiKey 替换进任意自定义
    /// 头/参数，按敏感名猜不可靠，由模板执行器从根登记）。
    /// 仅供错误详情脱敏的字面量替换使用；不参与 Debug 输出与实际请求。
    pub(crate) declared_secrets: Vec<String>,
}

// 手写 Debug：敏感头、URL query 与 body 打码，防止请求日志泄漏凭据
//（M2 模板支持自定义 URL 后，用户可能把 key 写进 query string；
// OAuth Device Flow 等 POST body 可能含 device_code 等敏感字段；
// declared_secrets 仅用于清洗 body，不直接输出清单）。
impl std::fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let masked_body = self.body.as_deref().map(|b| redact::redact_body(b, self));
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &mask_url_query(&self.url))
            .field(
                "headers",
                &self
                    .headers
                    .iter()
                    .map(|(k, v)| {
                        (
                            k,
                            if redact::is_sensitive_header(k) {
                                "***"
                            } else {
                                v.as_str()
                            },
                        )
                    })
                    .collect::<Vec<_>>(),
            )
            .field("body", &masked_body)
            .finish()
    }
}

/// URL 的 query 部分整体打码（参数名也不保留——key 本身可能出现在参数名中）。
fn mask_url_query(url: &str) -> String {
    match url.split_once('?') {
        None => url.to_string(),
        Some((base, _)) => format!("{base}?***"),
    }
}

impl HttpRequest {
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: Method::Get,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            declared_secrets: Vec::new(),
        }
    }

    pub fn post(url: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            method: Method::Post,
            url: url.into(),
            headers: Vec::new(),
            body: Some(body.into()),
            declared_secrets: Vec::new(),
        }
    }

    pub fn bearer(self, token: &str) -> Self {
        self.header("Authorization", &format!("Bearer {token}"))
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    /// 显式登记本次请求携带的明文凭据，确保 Debug 与错误详情清洗一律打码。
    pub fn with_declared_secret(mut self, secret: impl Into<String>) -> Self {
        let secret = secret.into();
        if !secret.is_empty() {
            self.declared_secrets.push(secret);
        }
        self
    }
}

/// 与具体 HTTP 栈无关的响应。
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
    /// 响应体的字节保真通道：生产实现（reqwest）与 body 同源（bytes
    /// 先行，body 为其 lossy UTF-8 文本）；手造测试响应可为空（不读
    /// raw 的路径无影响）。二进制协议（grok 的 gRPC-web+proto）必须走
    /// 本字段，禁止从 body 还原字节——恰好构成合法 UTF-8 的二进制会
    /// 静默损坏。
    pub raw: Vec<u8>,
}

impl HttpResponse {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// 带响应头的 HTTP 响应（兼容扩展：不改动 [`HttpResponse`] 既有字段与字面量构造）。
#[derive(Debug, Clone)]
pub struct HttpResponseWithHeaders {
    pub response: HttpResponse,
    pub headers: Vec<(String, String)>,
}

impl HttpResponseWithHeaders {
    /// 大小写不敏感查找首个匹配的响应头值。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    /// 网络层失败（DNS、连接中断、TLS 等）——瞬时。
    #[error("网络错误：{0}")]
    Network(String),
    /// 请求超时——瞬时。
    #[error("请求超时")]
    Timeout,
    /// 请求本身非法（URL 解析失败、重定向过多等配置错误）——确定性，重试无意义。
    #[error("请求非法：{0}")]
    InvalidRequest(String),
}

#[async_trait]
pub trait HttpClient: Send + Sync {
    async fn execute(&self, req: HttpRequest) -> Result<HttpResponse, HttpError>;

    /// 执行请求并附带响应头。默认实现委托给 [`Self::execute`] 并返回空头列表，
    /// 保证既有 mock 与实现无需改动即可保持兼容。
    async fn execute_with_headers(
        &self,
        req: HttpRequest,
    ) -> Result<HttpResponseWithHeaders, HttpError> {
        let response = self.execute(req).await?;
        Ok(HttpResponseWithHeaders {
            response,
            headers: Vec::new(),
        })
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! HTTP 层共用的测试支撑：挂起的回环服务器，量出客户端整请求超时用。

    use std::time::Duration;

    use super::{HttpClient, HttpError, HttpRequest};

    /// 起一个「接受连接、读掉请求、永不响应」的回环服务器，返回端口。请求方
    /// 看到的是挂起的连接，可在暂停时钟下量出客户端的整请求超时。
    pub(crate) async fn spawn_hanging_server() -> u16 {
        use tokio::io::AsyncReadExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = socket.read(&mut buf).await;
                    std::future::pending::<()>().await;
                });
            }
        });
        port
    }

    /// 用 `client` 请求挂起的服务器，返回从发起到以超时收场的时长。
    pub(crate) async fn hanging_elapsed(client: &dyn HttpClient, url: &str) -> Duration {
        let started = tokio::time::Instant::now();
        let err = client
            .execute(HttpRequest::get(url))
            .await
            .expect_err("挂起的连接必须以超时收场");
        assert!(matches!(err, HttpError::Timeout), "实际：{err:?}");
        started.elapsed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 安全契约：Debug 输出对敏感头与 URL query 打码，明文 token 不得出现。
    #[test]
    fn debug_masks_sensitive_headers() {
        let req = HttpRequest::get("https://example.com/api?token=sk-plaintext-secret")
            .bearer("sk-plaintext-secret")
            .header("Accept", "application/json")
            .header("x-api-key", "another-secret");
        let dbg = format!("{req:?}");
        assert!(!dbg.contains("sk-plaintext-secret"), "凭据泄漏：{dbg}");
        assert!(!dbg.contains("another-secret"), "x-api-key 泄漏：{dbg}");
        assert!(!dbg.contains("token="), "URL query 泄漏：{dbg}");
        assert!(dbg.contains("***"), "应有打码占位：{dbg}");
        // 普通头不受影响
        assert!(dbg.contains("application/json"), "{dbg}");
        // 无 query 的 URL 原样输出
        let plain = format!("{:?}", HttpRequest::get("https://example.com/api"));
        assert!(plain.contains("https://example.com/api"), "{plain}");
    }

    /// 安全契约：敏感名判断为子串匹配的保守放宽——复合头名
    /// （X-Trace-Token 等）宁可多打码不可漏打码。
    #[test]
    fn debug_masks_compound_sensitive_header_names() {
        let req = HttpRequest::get("https://example.com/api")
            .header("X-Trace-Token", "trace-value-999")
            .header("X-Request-Signature", "sig-value-999");
        let dbg = format!("{req:?}");
        assert!(!dbg.contains("trace-value-999"), "复合头名漏打码：{dbg}");
        assert!(!dbg.contains("sig-value-999"), "签名头漏打码：{dbg}");
    }

    /// 安全契约：declared_secrets 不参与 Debug 输出，且 POST body 中的
    /// device_code / declared_secrets 均被打码。
    #[test]
    fn debug_never_outputs_declared_secrets() {
        let req = HttpRequest::post(
            "https://github.com/login/oauth/access_token",
            "client_id=cid&device_code=secret-device-code-12345&grant_type=urn:ietf",
        )
        .with_declared_secret("declared-plaintext-key-000")
        .with_declared_secret("secret-device-code-12345");
        let dbg = format!("{req:?}");
        assert!(
            !dbg.contains("declared-plaintext-key-000"),
            "登记密钥泄漏：{dbg}"
        );
        assert!(
            !dbg.contains("secret-device-code-12345"),
            "POST body device_code 泄漏：{dbg}"
        );
        assert!(dbg.contains("client_id=cid"), "非敏感参数应保留：{dbg}");
    }

    #[test]
    fn response_with_headers_lookup_is_case_insensitive() {
        let resp = HttpResponseWithHeaders {
            response: HttpResponse {
                status: 200,
                body: "{}".into(),
                raw: b"{}".to_vec(),
            },
            headers: vec![
                ("ETag".into(), "W/\"abc\"".into()),
                ("X-RateLimit-Remaining".into(), "4999".into()),
            ],
        };
        assert_eq!(resp.header("etag"), Some("W/\"abc\""));
        assert_eq!(resp.header("ETAG"), Some("W/\"abc\""));
        assert_eq!(resp.header("x-ratelimit-remaining"), Some("4999"));
        assert_eq!(resp.header("x-missing"), None);
    }

    #[tokio::test]
    async fn default_execute_with_headers_delegates_to_execute() {
        struct LegacyClient;

        #[async_trait]
        impl HttpClient for LegacyClient {
            async fn execute(&self, _req: HttpRequest) -> Result<HttpResponse, HttpError> {
                Ok(HttpResponse {
                    status: 200,
                    body: "ok".into(),
                    raw: b"ok".to_vec(),
                })
            }
        }

        let resp = LegacyClient
            .execute_with_headers(HttpRequest::get("https://example.com"))
            .await
            .unwrap();
        assert_eq!(resp.response.status, 200);
        assert_eq!(resp.response.body, "ok");
        assert!(resp.headers.is_empty());
    }
}
