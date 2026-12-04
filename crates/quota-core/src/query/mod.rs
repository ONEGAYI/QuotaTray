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

/// 业务级默认超时（取 cc-switch clamp(2,30) 区间内的 15 秒）：非 CLI 路径
/// （其余预置平台、模板、脚本）单次查询的端到端上限，也是全部路径的下限
/// （调用方显式配置了更长的超时不被截短）。
///
/// 单条目最坏总时长 = 单次超时 + [`TRANSIENT_RETRY_DELAY`] + 单次超时：
/// - 非 CLI 路径：15 + 2.5 + 15 ≈ 32.5 秒；
/// - CLI 凭据型平台（[`CLI_PATH_TIMEOUT`]）：30 + 2.5 + 30 = 62.5 秒；
/// - Antigravity CLI 优先分支（[`ANTIGRAVITY_CLI_TIMEOUT`]）：39 + 2.5 + 39 = 80.5 秒。
///
/// 消费方时限核对：
/// - 桌面轮询周期 ≥ 1 分钟（设置 sanitize 的下限）且从上一次查询**结束**时刻
///   起算，在途查询不与下一轮重叠；CLI `--watch` 同为「查完再睡」；
///   IPC 层没有自己的超时。
/// - Android 后台刷新是**串行**循环：CLI 路径在 Android 不放宽
///   （见 [`query_path_timeout`]），N 条全瞬时失败时总时长上限仍为
///   N × 32.5 秒（18 条逼近、第 19 条即越限 WorkManager 10 分钟限；
///   典型条目数 ≤10 时 ≤325 秒，安全余量充足）。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);

/// 瞬时失败自动重试的间隔：代理软件切换节点/重载配置的扰动窗口多为
/// 秒级，2.5 秒足以跨过绝大多数。
pub const TRANSIENT_RETRY_DELAY: Duration = Duration::from_millis(2500);

/// CLI 路径的单次查询超时档：CLI 凭据型平台（claude / codex / gemini /
/// grok / antigravity，见 [`provider::uses_cli_credentials`]）与 Antigravity
/// CLI 优先分支都从本机官方 CLI 取数——CLI 的启动与认证阶段耗时以十秒计
/// （`agy --print /usage` 按进程退出计，慢时 8~14 秒），15 秒会把尚可
/// 成功的慢查询误判成超时，故放宽到 30 秒。
///
/// 只在存在官方 CLI 的平台生效：Android 不放宽（应用层另以
/// `mobile_cli_provider_blocked` 挡掉这些平台；登录文件缺失本身也是立即的
/// 确定性失败，不占超时）。
pub const CLI_PATH_TIMEOUT: Duration = Duration::from_secs(30);

/// 引擎外层超时在 provider 单次总预算之外的余量。provider 的截止时间在被首次
/// 轮询时才锁定，比外层计时晚一截；余量为零时，CLI 用满 30 秒后需要完整份额
/// 的桌面兜底会被外层先一步掐断——到手的兜底结果被当成超时丢弃，或只剩笼统
/// 的「查询超时」而看不到桌面兜底的失败原因。
pub(crate) const OUTER_TIMEOUT_MARGIN: Duration = Duration::from_secs(1);

/// 「antigravity + prefer_antigravity_cli」分支的外层超时：provider 的单次总
/// 预算（官方 CLI 30 秒 + 桌面兜底份额 8 秒）加 [`OUTER_TIMEOUT_MARGIN`]——
/// 外层必须盖过它，否则 CLI 预算被外层先一步截断、桌面兜底拿不到份额。
pub(crate) const ANTIGRAVITY_CLI_TIMEOUT: Duration = Duration::from_secs(
    provider::CLI_FALLBACK_QUERY_BUDGET.as_secs() + OUTER_TIMEOUT_MARGIN.as_secs(),
);

/// HTTP 栈兜底超时：`reqwest::Client` 的整请求超时（从发起到读完响应体）。
/// 恒取引擎各路径超时的最大值——查询用的客户端一律以它构造（见
/// [`ReqwestHttpClient::new_query_channel`]），由引擎按路径收紧（非 CLI 15 秒 /
/// CLI 30 秒 / Antigravity CLI 优先 39 秒），先超时的永远是引擎，用户看到的
/// 是与实际预算一致的「查询超时（N 秒）」而非 HTTP 栈的「请求超时」。兜底若
/// 小于引擎给 CLI 路径的超时，30 秒放宽会被 HTTP 栈在 15 秒掐掉而不生效。
pub const HTTP_FALLBACK_TIMEOUT: Duration =
    if ANTIGRAVITY_CLI_TIMEOUT.as_secs() > CLI_PATH_TIMEOUT.as_secs() {
        ANTIGRAVITY_CLI_TIMEOUT
    } else {
        CLI_PATH_TIMEOUT
    };

/// 按查询路径选单次超时（纯函数；`android` 由调用方以 `cfg!` 传入，主机
/// 单测得以覆盖 Android 分支）：
/// - Antigravity CLI 优先分支：覆盖 provider 的「CLI + 桌面兜底」总预算；
/// - 其余 CLI 凭据型平台：[`CLI_PATH_TIMEOUT`] 档；
/// - 其余路径（其他预置平台、模板、脚本）：`base`。
///
/// 各档均以 `base` 为下限；Android 上 CLI 路径不存在，一律沿用 `base`——
/// 这是 [`DEFAULT_TIMEOUT`] 文档中 Android 串行上限推导成立的结构性保证，
/// 不依赖应用层屏蔽是否完备。
pub(crate) fn query_path_timeout(entry: &ProviderEntry, base: Duration, android: bool) -> Duration {
    if android {
        return base;
    }
    let ProviderKind::Native { provider } = &entry.kind else {
        return base;
    };
    if is_official_cli_first(entry) {
        base.max(ANTIGRAVITY_CLI_TIMEOUT)
    } else if provider::uses_cli_credentials(provider) {
        base.max(CLI_PATH_TIMEOUT)
    } else {
        base
    }
}

/// 官方 CLI 优先分支的条目（「antigravity + prefer_antigravity_cli」）。路由
/// （[`QueryEngine::query_once`]）与超时档（[`query_path_timeout`]）按同一
/// 判定走，避免二者失配。
fn is_official_cli_first(entry: &ProviderEntry) -> bool {
    matches!(
        &entry.kind,
        ProviderKind::Native { provider }
            if provider == "antigravity" && entry.prefer_antigravity_cli
    )
}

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

    /// 生产默认构造：直连查询通道 + [`DEFAULT_TIMEOUT`] 业务超时。需要代理
    /// 通道的装配方用 [`Self::with_query_channels`]。
    pub fn with_default_client() -> Result<Self, crate::http::HttpError> {
        Self::with_query_channels(None, DEFAULT_TIMEOUT)
    }

    /// 双通道生产装配：直连通道恒在；给了全局代理 URL 时再装配代理通道
    /// （条目 `use_proxy` 决定路由）。两条通道的客户端都走
    /// [`ReqwestHttpClient::new_query_channel`]，HTTP 栈兜底由此固化——桌面、
    /// CLI 的装配方只传代理 URL，不自行选择构造函数。`timeout` 是业务超时，
    /// 引擎按查询路径分档、各档以它为下限。
    ///
    /// 引擎应全局复用单个实例——reqwest Client 内部持有连接池与 DNS 缓存。
    pub fn with_query_channels(
        proxy: Option<&str>,
        timeout: Duration,
    ) -> Result<Self, crate::http::HttpError> {
        let direct = Arc::new(ReqwestHttpClient::new_query_channel(None)?);
        let proxied =
            match proxy {
                Some(url) => Some(Arc::new(ReqwestHttpClient::new_query_channel(Some(url))?)
                    as Arc<dyn HttpClient>),
                None => None,
            };
        Ok(Self::with_proxied(direct, proxied, timeout))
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
    ///
    /// 单次查询的超时按路径分档（[`query_path_timeout`]）：非 CLI 路径
    /// [`DEFAULT_TIMEOUT`]，CLI 凭据型平台 [`CLI_PATH_TIMEOUT`]，Antigravity
    /// CLI 优先分支 [`ANTIGRAVITY_CLI_TIMEOUT`]；超时文案「查询超时（N 秒）」
    /// 的 N 即该档取值。每次重试各自计一份完整的单次超时。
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
        let timeout = query_path_timeout(entry, self.timeout, cfg!(target_os = "android"));
        match &entry.kind {
            ProviderKind::Native { provider: id } => {
                if is_official_cli_first(entry) {
                    return self
                        .with_timeout(provider::query_antigravity_with_cli(), timeout)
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
                self.with_timeout(fut, timeout).await
            }
            ProviderKind::Template(config) => {
                let creds = entry.credentials(vault)?;
                let fut = crate::template::execute(http, config, &creds, entry.base_url.as_deref());
                self.with_timeout(fut, timeout).await
            }
            ProviderKind::Script(config) => {
                let creds = entry.credentials(vault)?;
                let fut = crate::script::execute(http, config, &creds, entry.base_url.as_deref());
                self.with_timeout(fut, timeout).await
            }
        }
    }

    /// 以 `timeout`（调用方按 [`query_path_timeout`] 选定）包裹单次查询；超时
    /// 归为瞬时失败，文案中的秒数与实际超时一致。
    async fn with_timeout<F>(&self, fut: F, timeout: Duration) -> Result<Vec<UsageData>, QueryError>
    where
        F: std::future::Future<Output = Result<Vec<UsageData>, QueryError>>,
    {
        match tokio::time::timeout(timeout, fut).await {
            Ok(result) => result,
            Err(_elapsed) => Err(QueryError::transient(format!(
                "查询超时（{} 秒）",
                timeout.as_secs()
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

    /// 模板条目：`GET {{baseUrl}}/user/balance`，余额取 `$.balance`。
    fn template_entry(vault: &Vault, id: &str) -> ProviderEntry {
        let template: crate::TemplateConfig = serde_json::from_value(serde_json::json!({
            "request": { "url": "{{baseUrl}}/user/balance" },
            "extract": { "remaining": "$.balance" }
        }))
        .unwrap();
        let mut e = ProviderEntry {
            id: id.into(),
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
        e.set_api_key(vault, "sk-tpl").unwrap();
        e
    }

    /// 脚本条目：带 `X-Key` 头请求 `{{baseUrl}}/v1/balance`，余额取 `resp.balance`。
    fn script_entry(vault: &Vault, id: &str) -> ProviderEntry {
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
            id: id.into(),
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
        e.set_api_key(vault, "sk-scr").unwrap();
        e
    }

    /// 契约：Template 条目经引擎全链执行（解密→模板→mock HTTP→UsageData）。
    #[tokio::test]
    async fn engine_executes_template_entry() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let e = template_entry(&vault, "tpl1");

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
        let e = script_entry(&vault, "scr1");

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

    // ---- 查询超时按路径分档 ------------------------------------------------

    const CLAUDE_LOGIN_FILE: (&str, &str) = (
        ".claude/.credentials.json",
        r#"{"claudeAiOauth":{"accessToken":"test-access-token"}}"#,
    );
    const CODEX_LOGIN_FILE: (&str, &str) = (
        ".codex/auth.json",
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"test-access-token"}}"#,
    );
    const CLAUDE_USAGE: &str = r#"{"five_hour":{"utilization":12.5}}"#;
    const CODEX_USAGE: &str =
        r#"{"rate_limit":{"primary_window":{"used_percent":20,"limit_window_seconds":18000}}}"#;

    /// `delay` 秒后才返回 `body` 的慢响应用于平台 `provider`，返回 (引擎, mock)。
    fn slow_response_engine(
        delay: Duration,
        body: &str,
    ) -> (QueryEngine, std::sync::Arc<MockHttp>) {
        let mut http = MockHttp::delayed(delay);
        http.body = body.to_string();
        let http = std::sync::Arc::new(http);
        (QueryEngine::new(http.clone(), DEFAULT_TIMEOUT), http)
    }

    /// 契约：CLI 凭据型平台的单次查询超时放宽到 30 秒档且端到端生效——
    /// 20 秒才返回的慢响应必须成功（旧的 15 秒上限会把它掐断成瞬时超时，
    /// 再白等一次重试）。登录文件放在临时主目录，结果与开发机是否安装并
    /// 登录过对应 CLI 无关。
    #[tokio::test(start_paused = true)]
    async fn cli_credential_platform_allows_slow_response_beyond_fifteen_seconds() {
        let home =
            crate::provider::testing::TempHome::with_files(&[CLAUDE_LOGIN_FILE, CODEX_LOGIN_FILE]);
        let _override = crate::provider::testing::override_cli_home(home.path().to_path_buf());
        assert_eq!(
            crate::provider::cli_home_dir(),
            Some(home.path().to_path_buf()),
            "主目录定向未生效"
        );
        let vault = Vault::open(&InMemoryStore::new()).unwrap();

        let started = tokio::time::Instant::now();
        let (engine, http) = slow_response_engine(Duration::from_secs(20), CLAUDE_USAGE);
        let data = engine.query(&vault, &entry("claude")).await.unwrap();
        assert_eq!(data[0].remaining, Some(87.5));
        assert_eq!(started.elapsed(), Duration::from_secs(20));
        assert_eq!(http.captured_requests().len(), 1, "不应触发重试");

        let (engine, http) = slow_response_engine(Duration::from_secs(20), CODEX_USAGE);
        let data = engine.query(&vault, &entry("codex")).await.unwrap();
        assert_eq!(data.len(), 1);
        assert_eq!(http.captured_requests().len(), 1, "不应触发重试");
    }

    /// 契约：CLI 凭据型平台的超时档是 30 秒（不是无限放宽）——更慢的响应
    /// 在 30 秒被切断，文案与实际超时一致。
    #[tokio::test(start_paused = true)]
    async fn cli_credential_platform_times_out_at_thirty_second_tier() {
        let home = crate::provider::testing::TempHome::with_files(&[CLAUDE_LOGIN_FILE]);
        let _override = crate::provider::testing::override_cli_home(home.path().to_path_buf());
        let vault = Vault::open(&InMemoryStore::new()).unwrap();

        let started = tokio::time::Instant::now();
        let (engine, http) = slow_response_engine(Duration::from_secs(60), CLAUDE_USAGE);
        let err = engine.query(&vault, &entry("claude")).await.unwrap_err();
        assert!(err.is_transient());
        assert_eq!(err.message(), "查询超时（30 秒）");
        // 首次 30 秒超时 + 2.5 秒重试间隔 + 重试 30 秒超时
        assert_eq!(started.elapsed(), Duration::from_millis(62_500));
        assert_eq!(http.captured_requests().len(), 2, "瞬时失败仍重试一次");
    }

    /// 契约：登录文件缺失是立即的确定性失败——不发起网络请求、不重试、
    /// 不占用（放宽后的）超时预算。放宽超时不得把「未登录」变成干等 30 秒。
    #[tokio::test(start_paused = true)]
    async fn missing_cli_login_file_fails_immediately_without_consuming_timeout() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        for provider in ["claude", "codex", "gemini", "grok"] {
            let home = crate::provider::testing::TempHome::with_files(&[]);
            let _override = crate::provider::testing::override_cli_home(home.path().to_path_buf());
            let started = tokio::time::Instant::now();
            let (engine, http) = slow_response_engine(Duration::from_secs(60), "{}");
            let err = engine.query(&vault, &entry(provider)).await.unwrap_err();
            assert!(
                !err.is_transient(),
                "{provider}：登录文件缺失应为确定性失败"
            );
            assert!(
                http.captured_requests().is_empty(),
                "{provider}：登录文件缺失不得发网络请求"
            );
            assert_eq!(
                tokio::time::Instant::now(),
                started,
                "{provider}：登录文件缺失不得占用超时预算"
            );
        }
    }

    /// 契约：非 CLI 路径（其余预置平台、模板、脚本）端到端仍是 15 秒，
    /// 不随 CLI 路径的放宽而变化。
    #[tokio::test(start_paused = true)]
    async fn non_cli_paths_keep_fifteen_second_timeout() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut deep = entry("deepseek");
        deep.set_api_key(&vault, "sk-k").unwrap();

        let (engine, _) = slow_response_engine(
            Duration::from_secs(20),
            r#"{"is_available":true,"balance_infos":[{"currency":"CNY","total_balance":"88.00"}]}"#,
        );
        let err = engine.query(&vault, &deep).await.unwrap_err();
        assert!(err.is_transient());
        assert_eq!(err.message(), "查询超时（15 秒）");

        let (engine, _) = slow_response_engine(Duration::from_secs(20), r#"{"balance":"7.5"}"#);
        for e in [template_entry(&vault, "tpl"), script_entry(&vault, "scr")] {
            let err = engine.query(&vault, &e).await.unwrap_err();
            assert!(err.is_transient(), "{}", e.id);
            assert_eq!(err.message(), "查询超时（15 秒）", "{}", e.id);
        }
    }

    /// 契约：超时按路径分档——非 CLI 路径保持 15 秒；CLI 凭据型平台 30 秒档；
    /// Antigravity CLI 优先分支覆盖「CLI 30 秒 + 桌面兜底份额」；显式配置的
    /// 更长超时不被截短；Android 一律不放宽（后台串行上限推导的结构性保证）。
    #[test]
    fn timeout_tiers_follow_the_query_path() {
        let base = DEFAULT_TIMEOUT;
        for id in ["deepseek", "openrouter", "aliyun_bss", "zhipu"] {
            assert_eq!(query_path_timeout(&entry(id), base, false), base, "{id}");
        }
        for id in ["claude", "codex", "gemini", "grok", "antigravity"] {
            assert_eq!(
                query_path_timeout(&entry(id), base, false),
                CLI_PATH_TIMEOUT,
                "{id} 应为 CLI 路径 30 秒档"
            );
            assert_eq!(
                query_path_timeout(&entry(id), base, true),
                base,
                "Android 上 {id} 不放宽"
            );
        }

        let cli_first = ProviderEntry {
            prefer_antigravity_cli: true,
            ..entry("antigravity")
        };
        let outer = query_path_timeout(&cli_first, base, false);
        assert_eq!(
            outer,
            provider::CLI_FALLBACK_QUERY_BUDGET + OUTER_TIMEOUT_MARGIN,
            "外层超时 = provider 单次总预算 + 余量"
        );
        assert!(
            outer > CLI_PATH_TIMEOUT,
            "外层超时必须在 CLI 预算之外给桌面兜底留出份额：{outer:?}"
        );
        assert_eq!(
            query_path_timeout(&cli_first, base, true),
            base,
            "Android 上 Antigravity CLI 分支不放宽"
        );

        // 下限语义：显式配置的更长超时不被截短
        let generous = Duration::from_secs(120);
        assert_eq!(
            query_path_timeout(&entry("deepseek"), generous, false),
            generous
        );
        assert_eq!(
            query_path_timeout(&entry("claude"), generous, false),
            generous
        );
        assert_eq!(query_path_timeout(&cli_first, generous, false), generous);

        // 模板 / 脚本不属于 CLI 路径
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        assert_eq!(
            query_path_timeout(&template_entry(&vault, "tpl"), base, false),
            base
        );
        assert_eq!(
            query_path_timeout(&script_entry(&vault, "scr"), base, false),
            base
        );
    }

    /// 契约：HTTP 栈兜底不早于任何一条路径的引擎超时——先超时的永远是
    /// 引擎，用户看到的才是与预算一致的「查询超时（N 秒）」。
    #[test]
    fn http_stack_fallback_never_precedes_engine_timeouts() {
        assert!(HTTP_FALLBACK_TIMEOUT >= ANTIGRAVITY_CLI_TIMEOUT);
        assert!(HTTP_FALLBACK_TIMEOUT > CLI_PATH_TIMEOUT);
        assert!(HTTP_FALLBACK_TIMEOUT > DEFAULT_TIMEOUT);
    }

    /// 契约：生产装配（`with_query_channels`——默认构造与桌面、CLI 的装配方
    /// 都走它）的直连与代理两条查询通道，HTTP 栈兜底都是 `HTTP_FALLBACK_TIMEOUT`，
    /// 而不是会让 CLI 路径 30 秒放宽失效的 `DEFAULT_TIMEOUT`。
    #[cfg(not(target_os = "android"))]
    #[test]
    fn production_assembly_comes_from_the_query_channel_constructor() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        rt.block_on(async {
            let port = crate::http::testing::spawn_hanging_server().await;
            // 挂起的服务器同时充当代理：经代理的请求同样发往它、同样挂起
            let proxy_url = format!("http://127.0.0.1:{port}");
            let direct_url = format!("http://127.0.0.1:{port}/hang");
            let default = QueryEngine::with_default_client().unwrap();
            let direct = QueryEngine::with_query_channels(None, DEFAULT_TIMEOUT).unwrap();
            let dual = QueryEngine::with_query_channels(Some(&proxy_url), DEFAULT_TIMEOUT).unwrap();

            let channels: [(&dyn HttpClient, &str); 4] = [
                (default.http.as_ref(), &direct_url),
                (direct.http.as_ref(), &direct_url),
                (dual.http.as_ref(), &direct_url),
                (
                    dual.http_proxied.as_ref().unwrap().as_ref(),
                    "http://quotatray.invalid/hang",
                ),
            ];
            for (client, url) in channels {
                let elapsed = crate::http::testing::hanging_elapsed(client, url).await;
                assert_eq!(elapsed, HTTP_FALLBACK_TIMEOUT, "{url}");
            }
        });
    }
}
