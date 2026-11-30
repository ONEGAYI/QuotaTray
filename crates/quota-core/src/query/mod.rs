//! 查询引擎：解密凭据 → 分派 Provider → 统一超时。
//!
//! 引擎不持有 Vault（解密是 config 层与调用方的职责组合点），
//! 不感知前端形态（CLI / GUI 同一入口）。

use std::sync::Arc;
use std::time::Duration;

use crate::config::{Credentials, ProviderEntry, ProviderKind};
use crate::http::{HttpClient, ReqwestHttpClient};
use crate::model::QueryError;
use crate::model::UsageData;
use crate::provider;
use crate::vault::Vault;

/// 业务级默认超时（取 cc-switch clamp(2,30) 区间内的 15 秒）。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);

/// 瞬时失败自动重试的间隔：代理软件切换节点/重载配置的扰动窗口多为
/// 秒级，2.5 秒足以跨过绝大多数。单条目最坏总时长 15 + 2.5 + 15 ≈
/// 32.5 秒；消费方时限按条目数核对——桌面/CLI 轮询周期内各条目并发
/// 查询（≥ 1 分钟周期无虞），Android 后台刷新是**串行**循环，N 条全
/// 瞬时失败时总时长上限 N × 32.5 秒（18 条逼近、第 19 条即越限
/// WorkManager 10 分钟限；典型条目数 ≤10 时 ≤325 秒，安全余量充足）。
pub const TRANSIENT_RETRY_DELAY: Duration = Duration::from_millis(2500);

#[derive(Clone)]
pub struct QueryEngine {
    /// 直连通道（默认路由）。
    http: Arc<dyn HttpClient>,
    /// 代理通道：条目 `use_proxy` 开启且设置中配了全局代理端口时构造；
    /// None = 引擎无代理能力（条目开代理 → 确定性引导错误）。
    http_proxied: Option<Arc<dyn HttpClient>>,
    timeout: Duration,
}

impl QueryEngine {
    pub fn new(http: Arc<dyn HttpClient>, timeout: Duration) -> Self {
        Self {
            http,
            http_proxied: None,
            timeout,
        }
    }

    /// 双通道构造（GUI/CLI 按 settings 代理端口装配）。
    pub fn with_proxied(
        http: Arc<dyn HttpClient>,
        http_proxied: Option<Arc<dyn HttpClient>>,
        timeout: Duration,
    ) -> Self {
        Self {
            http,
            http_proxied,
            timeout,
        }
    }

    /// 生产默认构造：reqwest 客户端（rustls）+ 15 秒业务超时。
    ///
    /// 引擎应全局复用单个实例——reqwest Client 内部持有连接池与 DNS 缓存。
    pub fn with_default_client() -> Result<Self, crate::http::HttpError> {
        let http = ReqwestHttpClient::new(DEFAULT_TIMEOUT)?;
        Ok(Self::new(Arc::new(http), DEFAULT_TIMEOUT))
    }

    /// 按条目的代理开关选择通道：本机回环客户端平台始终直连且不受
    /// `use_proxy` 门控；其余条目开启代理但未配全局端口 → 确定性引导。
    fn route_http(&self, entry: &ProviderEntry) -> Result<&dyn HttpClient, QueryError> {
        let local_only = matches!(
            &entry.kind,
            ProviderKind::Native { provider } if provider::is_local_client_provider(provider)
        );
        if entry.use_proxy && !local_only {
            self.http_proxied.as_deref().ok_or_else(|| {
                QueryError::deterministic(
                    "该条目开启了查询代理，但设置中未配置网络代理端口——请前往设置填写或在条目上关闭代理",
                )
            })
        } else {
            Ok(self.http.as_ref())
        }
    }

    /// 查询单个供应商条目：解密凭据 → 按 kind 分派 → 超时包裹。
    ///
    /// 外层统一打 `query_done` 事件（desktop/CLI/Android 后台三路消费方
    /// 的单点观测面）：通道、成败、错误分类与耗时进滚动日志，代理故障
    /// 排障的时间线以此锚定。
    ///
    /// 瞬时失败自动重试一次（代理软件秒级扰动窗口的直接止血）：
    /// `is_transient()` 家族的错误在 [`TRANSIENT_RETRY_DELAY`] 后重发
    /// 一次——除超时/网络错误外还包括 HTTP 408/429/5xx（限流 429 时
    /// 2.5 秒后再打一次对端，固定间隔暂不读 Retry-After）；确定性
    /// 错误（认证/解析类）零重试——立即透出。重试用同一 HTTP 客户端，
    /// 但失败连接已被 hyper 丢弃，重发即新连接。
    pub async fn query(
        &self,
        vault: &Vault,
        entry: &ProviderEntry,
    ) -> Result<Vec<UsageData>, QueryError> {
        self.query_with_retry_if(vault, entry, || true).await
    }

    /// 在退避结束后复核是否仍可重发；拒绝重试时返回首个错误，不取消已开始的查询。
    pub async fn query_with_retry_if(
        &self,
        vault: &Vault,
        entry: &ProviderEntry,
        can_retry: impl FnOnce() -> bool,
    ) -> Result<Vec<UsageData>, QueryError> {
        let started = std::time::Instant::now();
        let mut attempt = 1u32;
        let mut result = self.query_once(vault, entry).await;
        if let Err(e) = &result
            && e.is_transient()
        {
            tokio::time::sleep(TRANSIENT_RETRY_DELAY).await;
            if can_retry() {
                attempt = 2;
                crate::qt_event!(warn, "query_retry", {
                    "entry": entry.id,
                    "name": entry.name,
                    "attempt": attempt,
                    "reason": e.message().to_string(),
                });
                result = self.query_once(vault, entry).await;
            }
        }
        log_query_done(
            entry,
            &result,
            attempt,
            started.elapsed().as_millis() as u64,
        );
        result
    }

    /// 查询单个供应商条目：解密凭据 → 按 kind 分派 → 超时包裹。
    async fn query_once(
        &self,
        vault: &Vault,
        entry: &ProviderEntry,
    ) -> Result<Vec<UsageData>, QueryError> {
        let http = self.route_http(entry)?;
        match &entry.kind {
            ProviderKind::Native { provider: id } => {
                if id == "antigravity" && entry.prefer_antigravity_cli {
                    return self
                        .with_timeout(provider::query_antigravity_with_cli())
                        .await;
                }
                let native = provider::find(id)
                    .ok_or_else(|| QueryError::deterministic(format!("未知的预置平台 id：{id}")))?;
                // CLI 凭据型平台（订阅四家）：凭据由 provider 查询时从本机
                // 官方 CLI 的登录文件只读获取，跳过 api_key 解密前置——
                // api_key_enc 为 None 不再是错误
                let creds = if provider::uses_cli_credentials(id) {
                    Credentials::new("")
                } else {
                    entry.credentials(vault)?
                };
                let fut = native.query(&creds, http, entry.plan_variant);
                self.with_timeout(fut).await
            }
            ProviderKind::Template(config) => {
                let creds = entry.credentials(vault)?;
                let fut = crate::template::execute(http, config, &creds, entry.base_url.as_deref());
                self.with_timeout(fut).await
            }
            ProviderKind::Script(config) => {
                let creds = entry.credentials(vault)?;
                let fut = crate::script::execute(http, config, &creds, entry.base_url.as_deref());
                self.with_timeout(fut).await
            }
        }
    }

    async fn with_timeout<F>(&self, fut: F) -> Result<Vec<UsageData>, QueryError>
    where
        F: std::future::Future<Output = Result<Vec<UsageData>, QueryError>>,
    {
        match tokio::time::timeout(self.timeout, fut).await {
            Ok(result) => result,
            Err(_elapsed) => Err(QueryError::transient(format!(
                "查询超时（{} 秒）",
                self.timeout.as_secs()
            ))),
        }
    }
}

/// `query_done` 事件：成功 info、失败 warn（按 level 快速过滤故障）。
/// 错误文案沿用面向用户的同一脱敏管道（不含 URL 与凭据），入日志安全。
/// `elapsed_ms` 为端到端耗时——attempt = 2 时含 2.5 秒重试等待
/// （如超时重试后约 17.5s，并非 DEFAULT_TIMEOUT 的 15s）。
fn log_query_done(
    entry: &crate::config::ProviderEntry,
    result: &Result<Vec<UsageData>, QueryError>,
    attempt: u32,
    elapsed_ms: u64,
) {
    let local_only = matches!(
        &entry.kind,
        ProviderKind::Native { provider } if provider::is_local_client_provider(provider)
    );
    let channel = if entry.use_proxy && !local_only {
        "proxied"
    } else {
        "direct"
    };
    match result {
        Ok(data) => crate::qt_event!(info, "query_done", {
            "entry": entry.id,
            "name": entry.name,
            "channel": channel,
            "ok": true,
            "attempt": attempt,
            "windows": data.len(),
            "elapsed_ms": elapsed_ms,
        }),
        Err(e) => crate::qt_event!(warn, "query_done", {
            "entry": entry.id,
            "name": entry.name,
            "channel": channel,
            "ok": false,
            "attempt": attempt,
            "err_kind": if e.is_transient() { "transient" } else { "deterministic" },
            "err_msg": e.message().to_string(),
            "elapsed_ms": elapsed_ms,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PlanVariant;
    use crate::config::ProviderEntry;
    use crate::provider::testing::MockHttp;
    use crate::provider::testing::MockResp;
    use crate::vault::InMemoryStore;

    fn entry(provider: &str) -> ProviderEntry {
        ProviderEntry {
            id: "e1".into(),
            name: "测试条目".into(),
            kind: ProviderKind::Native {
                provider: provider.into(),
            },
            enabled: true,
            api_key_enc: None,
            api_key2_enc: None,
            base_url: None,
            pricing: None,
            plan_variant: PlanVariant::Auto,
            primary_metric: Default::default(),
            prefer_antigravity_cli: false,
            use_proxy: false,
            console_url: None,
            // 头像覆盖（None = 跟随平台品牌图）
            avatar: None,
            tray_window: None,
        }
    }

    /// 全链契约：密文凭据 → 解密 → mock HTTP → UsageData。
    #[tokio::test]
    async fn full_pipeline_with_encrypted_credentials() {
        let store = InMemoryStore::new();
        let vault = Vault::open(&store).unwrap();
        let mut e = entry("deepseek");
        e.set_api_key(&vault, "sk-real-key").unwrap();

        let http = MockHttp::ok(
            r#"{"is_available":true,"balance_infos":[{"currency":"CNY","total_balance":"88.00"}]}"#,
        );
        let engine = QueryEngine::new(Arc::new(http), DEFAULT_TIMEOUT);
        let data = engine.query(&vault, &e).await.unwrap();
        assert_eq!(data[0].remaining, Some(88.0));
    }

    /// 契约：超时 → 瞬时失败（瞬时失败会触发一次自动重试，paused 时钟
    /// 下重试间隔即时推进，测试不真实等待）。
    #[tokio::test(start_paused = true)]
    async fn timeout_is_transient() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut e = entry("deepseek");
        e.set_api_key(&vault, "k").unwrap();

        let engine = QueryEngine::new(
            Arc::new(MockHttp::delayed(Duration::from_millis(200))),
            Duration::from_millis(20),
        );
        let err = engine.query(&vault, &e).await.unwrap_err();
        assert!(err.is_transient());
    }

    /// 契约：瞬时网络失败自动重试一次并成功——重试后结果正常返回，
    /// HTTP 层实际发起两次请求（代理软件秒级扰动的止血语义）。
    #[tokio::test(start_paused = true)]
    async fn transient_network_error_retries_once() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut e = entry("deepseek");
        e.set_api_key(&vault, "k").unwrap();

        let http = std::sync::Arc::new(MockHttp::seq_of(&[
            MockResp::Fail,
            MockResp::ok(
                r#"{"is_available":true,"balance_infos":[{"currency":"CNY","total_balance":"88.00"}]}"#,
            ),
        ]));
        let engine = QueryEngine::new(http.clone(), DEFAULT_TIMEOUT);
        let data = engine.query(&vault, &e).await.expect("重试后应成功");
        assert_eq!(data[0].remaining, Some(88.0));
        assert_eq!(http.captured_requests().len(), 2, "应恰好发起两次请求");
    }

    /// 契约：超时归类（HttpError::Timeout）同样进入重试路径——代理
    /// 黑洞（写成功等响应直到超时）与连接失败（reset/refused）同为
    /// 瞬时扰动，重试语义一致。
    #[tokio::test(start_paused = true)]
    async fn timeout_classified_transient_also_retries() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut e = entry("deepseek");
        e.set_api_key(&vault, "k").unwrap();

        let http = std::sync::Arc::new(MockHttp::seq_of(&[
            MockResp::Timeout,
            MockResp::ok(
                r#"{"is_available":true,"balance_infos":[{"currency":"CNY","total_balance":"1.00"}]}"#,
            ),
        ]));
        let engine = QueryEngine::new(http.clone(), DEFAULT_TIMEOUT);
        assert!(engine.query(&vault, &e).await.is_ok());
        assert_eq!(http.captured_requests().len(), 2);
    }

    /// 契约：确定性错误零重试——认证失败（401）立即透出，即使下一次
    /// 会成功也不重试（重试无意义且放大对端压力）。
    #[tokio::test(start_paused = true)]
    async fn deterministic_error_does_not_retry() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut e = entry("deepseek");
        e.set_api_key(&vault, "k").unwrap();

        let http = std::sync::Arc::new(MockHttp::seq_of(&[
            MockResp::Resp {
                status: 401,
                body: String::new(),
            },
            // 若错误地发生了重试，第二次会成功——测试将因 Err 断言失败
            MockResp::ok("{}"),
        ]));
        let engine = QueryEngine::new(http.clone(), DEFAULT_TIMEOUT);
        let err = engine.query(&vault, &e).await.unwrap_err();
        assert!(!err.is_transient(), "401 应为确定性失败");
        assert_eq!(http.captured_requests().len(), 1, "确定性错误不得重试");
    }

    /// 契约：重试耗尽返回最后一次错误（仍为瞬时分类，keep-last-good
    /// 语义由调用方承接），请求恰为两次、无额外放大。
    #[tokio::test(start_paused = true)]
    async fn retry_exhausted_returns_last_error() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut e = entry("deepseek");
        e.set_api_key(&vault, "k").unwrap();

        let http = std::sync::Arc::new(MockHttp::seq_of(&[MockResp::Fail, MockResp::Fail]));
        let engine = QueryEngine::new(http.clone(), DEFAULT_TIMEOUT);
        let err = engine.query(&vault, &e).await.unwrap_err();
        assert!(err.is_transient());
        assert_eq!(http.captured_requests().len(), 2, "只重试一次，不放大");
    }

    /// 契约：未注册的平台 id → 确定性失败。
    #[tokio::test]
    async fn unknown_native_id_is_deterministic() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut e = entry("no-such-platform");
        e.set_api_key(&vault, "k").unwrap();
        let engine = QueryEngine::new(Arc::new(MockHttp::ok("{}")), DEFAULT_TIMEOUT);
        assert!(!engine.query(&vault, &e).await.unwrap_err().is_transient());
    }

    /// 契约：未配置凭据 → 确定性失败（不发起网络请求）。
    #[tokio::test]
    async fn missing_credentials_is_deterministic() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let engine = QueryEngine::new(Arc::new(MockHttp::ok("{}")), DEFAULT_TIMEOUT);
        assert!(
            !engine
                .query(&vault, &entry("deepseek"))
                .await
                .unwrap_err()
                .is_transient()
        );
    }

    /// 契约：CLI 凭据型平台（订阅四家）api_key_enc 为 None 也不在
    /// 解密前置报「未配置 API key」——凭据由 provider 从本机 CLI 登录
    /// 文件获取（本机文件缺失时是 provider 层的确定性引导错误）。
    #[tokio::test]
    async fn cli_credential_platform_runs_without_api_key() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let engine = QueryEngine::new(Arc::new(MockHttp::ok("{}")), DEFAULT_TIMEOUT);
        let err = engine.query(&vault, &entry("claude")).await.unwrap_err();
        assert!(!err.is_transient(), "凭据缺失属确定性失败");
        let message = err.message();
        assert!(
            !message.contains("未配置 API key"),
            "CLI 凭据型平台不应报缺 key：{message}"
        );
    }

    /// 契约：条目 use_proxy 开启时路由代理通道；引擎无代理通道
    /// （未配全局端口）→ 确定性引导错误。
    #[tokio::test]
    async fn proxy_routing_per_entry() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut e = entry("deepseek");
        e.set_api_key(&vault, "sk-k").unwrap();

        // 无代理通道 + use_proxy → 确定性引导（不触网）
        e.use_proxy = true;
        let engine = QueryEngine::new(Arc::new(MockHttp::ok("{}")), DEFAULT_TIMEOUT);
        let err = engine.query(&vault, &e).await.unwrap_err();
        assert!(!err.is_transient());
        assert!(err.message().contains("代理端口"), "{}", err.message());
        assert!(
            engine
                .query(&vault, &e)
                .await
                .unwrap_err()
                .message()
                .contains("代理端口"),
            "MockHttp 也不该被触达（错误在路由层短路）"
        );

        // 双通道：use_proxy 走代理 mock、关闭走直连 mock（响应体可区分）
        let direct = MockHttp::ok(
            r#"{"is_available":true,"balance_infos":[{"currency":"CNY","total_balance":"1.00"}]}"#,
        );
        let proxied = MockHttp::ok(
            r#"{"is_available":true,"balance_infos":[{"currency":"CNY","total_balance":"2.00"}]}"#,
        );
        let engine = QueryEngine::with_proxied(
            Arc::new(direct.clone()),
            Some(Arc::new(proxied.clone())),
            DEFAULT_TIMEOUT,
        );
        e.use_proxy = true;
        let via_proxy = engine.query(&vault, &e).await.unwrap();
        assert_eq!(via_proxy[0].remaining, Some(2.0), "use_proxy 走代理通道");
        e.use_proxy = false;
        let via_direct = engine.query(&vault, &e).await.unwrap();
        assert_eq!(via_direct[0].remaining, Some(1.0), "关闭走直连通道");
    }

    /// 契约：引擎层透传 provider 的 401 → 确定性失败。
    #[tokio::test]
    async fn engine_passes_through_401_as_deterministic() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut e = entry("openrouter");
        e.set_api_key(&vault, "sk-bad").unwrap();
        let engine = QueryEngine::new(Arc::new(MockHttp::status(401)), DEFAULT_TIMEOUT);
        let err = engine.query(&vault, &e).await.unwrap_err();
        assert!(!err.is_transient());
        assert!(err.message().contains("401"), "实际：{err}");
    }

    /// 契约：Template 条目经引擎全链执行（解密→模板→mock HTTP→UsageData）。
    #[tokio::test]
    async fn engine_executes_template_entry() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let template: crate::TemplateConfig = serde_json::from_value(serde_json::json!({
            "request": { "url": "{{baseUrl}}/user/balance" },
            "extract": { "remaining": "$.balance" }
        }))
        .unwrap();
        let mut e = ProviderEntry {
            id: "tpl1".into(),
            name: "模板测试".into(),
            kind: ProviderKind::Template(Box::new(template)),
            enabled: true,
            api_key_enc: None,
            api_key2_enc: None,
            base_url: Some("https://api.demo.com".into()),
            pricing: None,
            plan_variant: PlanVariant::Auto,
            primary_metric: Default::default(),
            prefer_antigravity_cli: false,
            use_proxy: false,
            console_url: None,
            // 头像覆盖（None = 跟随平台品牌图）
            avatar: None,
            tray_window: None,
        };
        e.set_api_key(&vault, "sk-tpl").unwrap();

        let engine = QueryEngine::new(
            Arc::new(MockHttp::ok(r#"{"balance":"7.5"}"#)),
            DEFAULT_TIMEOUT,
        );
        let data = engine.query(&vault, &e).await.unwrap();
        assert_eq!(data[0].remaining, Some(7.5));
    }

    /// 契约：Script 条目经引擎全链执行（解密→沙箱→mock HTTP→UsageData）。
    #[tokio::test]
    async fn engine_executes_script_entry() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let script = crate::ScriptConfig {
            code: r#"
                function request() {
                    return { url: "{{baseUrl}}/v1/balance", headers: { "X-Key": "{{apiKey}}" } };
                }
                function extract(resp) { return { remaining: resp.balance }; }
            "#
            .into(),
            allow_insecure: false,
        };
        let mut e = ProviderEntry {
            id: "scr1".into(),
            name: "脚本测试".into(),
            kind: ProviderKind::Script(Box::new(script)),
            enabled: true,
            api_key_enc: None,
            api_key2_enc: None,
            base_url: Some("https://api.demo.com".into()),
            pricing: None,
            plan_variant: PlanVariant::Auto,
            primary_metric: Default::default(),
            prefer_antigravity_cli: false,
            use_proxy: false,
            console_url: None,
            // 头像覆盖（None = 跟随平台品牌图）
            avatar: None,
            tray_window: None,
        };
        e.set_api_key(&vault, "sk-scr").unwrap();

        let http = Arc::new(MockHttp::ok(r#"{"balance":"3.25"}"#));
        let engine = QueryEngine::new(http.clone(), DEFAULT_TIMEOUT);
        let data = engine.query(&vault, &e).await.unwrap();
        assert_eq!(data[0].remaining, Some(3.25));
        let reqs = http.captured_requests();
        assert_eq!(reqs[0].url, "https://api.demo.com/v1/balance");
        assert!(
            reqs[0]
                .headers
                .iter()
                .any(|(k, v)| k == "X-Key" && v == "sk-scr")
        );
    }

    /// 契约：本机回环客户端（antigravity）即便条目开启 use_proxy 且未配置
    /// 全局代理端口，也直接走直连通道而不被路由层阻断。
    #[test]
    fn local_client_provider_bypasses_proxy_gate() {
        let mut ag = entry("antigravity");
        ag.use_proxy = true;
        let engine = QueryEngine::new(Arc::new(MockHttp::ok("{}")), DEFAULT_TIMEOUT);
        assert!(engine.route_http(&ag).is_ok());

        let deep = {
            let mut e = entry("deepseek");
            e.use_proxy = true;
            e
        };
        assert!(engine.route_http(&deep).is_err());
    }
}
