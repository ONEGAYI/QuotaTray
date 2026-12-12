//! Antigravity（`agy`）订阅额度查询——可选官方 CLI + 本机客户端双通道。
//!
//! 为避免复用 Antigravity OAuth 令牌触发平台条款与风控，本模块不读取
//! 系统凭据库、也不直接请求 Google 云端接口。条目显式启用后优先使用
//! 已登录的官方 CLI 的只读额度命令，无可用结果时继续原有本机客户端路径：
//! - **路径 1（本地 Language Server Connect-RPC）**：扫描已核实属于
//!   Antigravity 的运行中 `language_server` / `agy` 进程及日志，严格核验
//!   PID、回环监听地址与端口归属后，通过禁代理禁重定向的本地通道调用
//!   `RetrieveUserQuotaSummary`（空时回退 `GetUserStatus`）。
//! - **路径 2（Electron CDP 渲染器代理）**：Antigravity v2.34.0+ 不再暴露
//!   `--csrf_token`；读取 `DevToolsActivePort` 候选，经 `/json/version` 核对
//!   浏览器实例、版本与端口绑定后，连接同端口合法页面目标并执行只读
//!   `Runtime.evaluate`：`< 2.38` 保留宿主 `ls.retrieveUserQuotaSummary({})`，
//!   `>= 2.38` 只走当前 LS 对应的 `cloudCodeService`，版本未知时依次尝试两者；
//!   无可用摘要时按需回退 `ls.getUserStatus({})`。
//!
//! 冷却保护：从不主动发送 `forceRefresh: true`，生产路径保留 15 秒进程内
//! 短期缓存与并发单飞合并（仅缓存完整成功结果，失败不入缓存）。

use std::borrow::Cow;
use std::collections::HashMap;
#[cfg(not(target_os = "android"))]
use std::sync::LazyLock;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
#[cfg(any(not(target_os = "android"), test))]
use tokio::sync::Mutex as AsyncMutex;

use super::{NativeMeta, NativeProvider, parse_error, parse_num, rfc3339_to_epoch_ms};
use crate::config::{Credentials, PlanVariant};
use crate::http::HttpClient;
#[cfg(test)]
use crate::http::{HttpError, HttpRequest, Method};
use crate::model::{QueryError, UsageData};

#[cfg(any(not(target_os = "android"), test))]
mod official_cli;

#[cfg_attr(target_os = "android", allow(dead_code))]
const LS_SERVICE_PREFIX: &str = "/exa.language_server_pb.LanguageServerService/";
#[cfg_attr(target_os = "android", allow(dead_code))]
const NO_CLIENT_ERR: &str = "未检测到运行中的 Antigravity 客户端，无法获取订阅额度——请启动 Antigravity 后重试（新版需按「配置指引」开启 --remote-debugging-port=0）";
#[cfg_attr(target_os = "android", allow(dead_code))]
const NEED_CDP_ERR: &str = "检测到 Antigravity 正在运行，但无法直连本地服务且未检测到调试端口（--remote-debugging-port=0）——请按「配置指引」添加启动参数并重启 Antigravity";
#[cfg_attr(target_os = "android", allow(dead_code))]
const CDP_UNVERIFIED_ERR: &str = "找到 Antigravity 的调试端口配置，但未能确认对应的本机实例。请按「配置指引」确认安装版本，重启 Antigravity 后刷新。";
#[cfg_attr(target_os = "android", allow(dead_code))]
const CDP_NOT_READY_ERR: &str = concat!(
    "已识别 Antigravity，但没有收到可用的额度数据。请确认主窗口能显示额度后再刷新。",
    "若客户端单独提示地区不可用，请查看「配置方法」中的地区排查说明。"
);
#[cfg_attr(target_os = "android", allow(dead_code))]
const CDP_NO_WINDOW_ERR: &str = "Antigravity 正在运行，但未找到可查询的主窗口。若已关闭到托盘，请重新打开；若窗口在后台或已最小化，可先恢复，等加载完成后再刷新。";
#[cfg_attr(target_os = "android", allow(dead_code))]
const LOCAL_TRANSIENT_ERR: &str = "连接本机 Antigravity 额度服务临时失败，请稍后重试";

// 同一组白名单用于官方 CLI 与桌面端仅限额度查询的错误识别。
macro_rules! region_phrases {
    () => {
        "not currently available in your location|not available in your location|your location is not eligible for this service|当前地区不可用|地区受限不可用"
    };
}

macro_rules! region_codes {
    () => {
        "UNSUPPORTED_LOCATION|LOCATION_NOT_ELIGIBLE"
    };
}

#[cfg(any(not(target_os = "android"), test))]
fn is_region_message(message: &str) -> bool {
    let normalized = message.to_ascii_lowercase();
    region_phrases!()
        .split('|')
        .any(|phrase| normalized.contains(phrase))
}

#[cfg(any(not(target_os = "android"), test))]
const CLI_SOURCE_LABEL: &str = "官方 Antigravity CLI 报告";
#[cfg(any(not(target_os = "android"), test))]
const DESKTOP_SOURCE_LABEL: &str = "Antigravity 桌面客户端报告";

#[cfg_attr(target_os = "android", allow(dead_code))]
#[derive(Debug, Clone)]
pub(crate) enum SourceError {
    RegionUnavailable { transient: bool },
    Query(QueryError),
}

impl From<QueryError> for SourceError {
    fn from(error: QueryError) -> Self {
        Self::Query(error)
    }
}

impl SourceError {
    #[cfg_attr(target_os = "android", allow(dead_code))]
    fn is_transient(&self) -> bool {
        match self {
            Self::RegionUnavailable { transient } => *transient,
            Self::Query(error) => error.is_transient(),
        }
    }

    #[cfg(any(not(target_os = "android"), test))]
    fn for_source(self, reporter: &str) -> QueryError {
        match self {
            Self::RegionUnavailable { transient } => {
                let message = format!(
                    "{reporter}当前地区不可用。请按配置指引核对账号关联地区。{}",
                    concat!(
                        "请检查网络代理是否可用，检查是否开启 TUN 模式；",
                        "如果以上均已满足但仍不可行，可能是客户端本身的校验拦截。",
                        "请询问你的 AI：“我已经开启了代理，但是Antigravity仍显示地区不可用，如何解决”。"
                    )
                );
                if transient {
                    QueryError::transient(message)
                } else {
                    QueryError::deterministic(message)
                }
            }
            Self::Query(error) => error,
        }
    }
}

#[cfg(any(not(target_os = "android"), test))]
const QUOTA_CACHE_TTL: Duration = Duration::from_secs(15);

pub struct Antigravity;

#[async_trait]
impl NativeProvider for Antigravity {
    fn meta(&self) -> NativeMeta {
        NativeMeta {
            id: "antigravity",
            name: "Antigravity",
            console_url: Some("https://antigravity.google"),
        }
    }

    async fn query(
        &self,
        _creds: &Credentials,
        _http: &dyn HttpClient,
        _variant: PlanVariant,
    ) -> Result<Vec<UsageData>, QueryError> {
        query_impl(false).await
    }
}

pub(crate) async fn query_with_official_cli() -> Result<Vec<UsageData>, QueryError> {
    query_impl(true).await
}

#[cfg(target_os = "android")]
async fn query_impl(_prefer_cli: bool) -> Result<Vec<UsageData>, QueryError> {
    Err(QueryError::deterministic(
        "Antigravity 额度查询仅支持桌面端（依赖本机运行中的 Antigravity 客户端）",
    ))
}

#[cfg(not(target_os = "android"))]
static PRODUCTION_CACHE: LazyLock<QuotaCache> = LazyLock::new(QuotaCache::default);

#[cfg(not(target_os = "android"))]
static CLI_FIRST_CACHE: LazyLock<QuotaCache> = LazyLock::new(QuotaCache::default);

#[cfg(not(target_os = "android"))]
async fn query_impl(prefer_cli: bool) -> Result<Vec<UsageData>, QueryError> {
    // 本地回环访问绝不退回外网/条目代理，也不允许 HTTP 重定向离开本机回环
    let direct_client =
        crate::http::ReqwestHttpClient::new_direct_no_redirect(Duration::from_secs(4))
            .map_err(|e| QueryError::transient(format!("初始化本地直连客户端失败：{e}")))?;
    let env = desktop::RealDesktopEnv;
    let cache = if prefer_cli {
        &CLI_FIRST_CACHE
    } else {
        &PRODUCTION_CACHE
    };
    query_with_cache(cache, &env, &direct_client, prefer_cli).await
}

// ---- 15s 进程内缓存与并发单飞合并 -----------------------------------------

#[cfg(any(not(target_os = "android"), test))]
struct CacheSlot {
    fetched_at: tokio::time::Instant,
    rows: Vec<UsageData>,
}

/// 进程内短期成功缓存 + 异步单飞合并：防止多视图/并发刷新反复调用同一宿主。
/// 失败或取消绝不写入缓存。
#[cfg(any(not(target_os = "android"), test))]
#[derive(Default)]
pub(crate) struct QuotaCache {
    inner: std::sync::Mutex<Option<CacheSlot>>,
    gate: AsyncMutex<()>,
}

#[cfg(any(not(target_os = "android"), test))]
impl QuotaCache {
    fn get_fresh(&self, ttl: Duration) -> Option<Vec<UsageData>> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .as_ref()
            .and_then(|slot| (slot.fetched_at.elapsed() < ttl).then(|| slot.rows.clone()))
    }

    fn store_success(&self, rows: Vec<UsageData>) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        *guard = Some(CacheSlot {
            fetched_at: tokio::time::Instant::now(),
            rows,
        });
    }
}

#[cfg(any(not(target_os = "android"), test))]
fn rows_are_complete(rows: &[UsageData]) -> bool {
    !rows.iter().any(|row| {
        row.extra
            .as_ref()
            .and_then(|e| e.get("incomplete"))
            .and_then(Value::as_bool)
            == Some(true)
    })
}

#[cfg_attr(target_os = "android", allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessInstance {
    pub pid: u32,
    pub start_token: u64,
}

#[cfg(any(not(target_os = "android"), test))]
pub(crate) async fn query_with_cache(
    cache: &QuotaCache,
    env: &dyn DesktopEnv,
    loopback_http: &dyn HttpClient,
    prefer_cli: bool,
) -> Result<Vec<UsageData>, QueryError> {
    // 排队等待单飞锁前先锁定全局截止时间，保证排队者在引擎外层超时内完成
    // 受控回退与哨兵保留（M2）；外层超时按查询路径分档，见
    // `query::query_path_timeout`
    let total_budget = if prefer_cli {
        CLI_FALLBACK_QUERY_BUDGET
    } else {
        TOTAL_QUERY_BUDGET
    };
    let total_deadline = tokio::time::Instant::now() + total_budget;
    if let Some(hit) = cache.get_fresh(QUOTA_CACHE_TTL) {
        return Ok(hit);
    }
    let _flight = match tokio::time::timeout_at(total_deadline, cache.gate.lock()).await {
        Ok(guard) => guard,
        Err(_) => return Err(QueryError::transient(LOCAL_TRANSIENT_ERR)),
    };
    if let Some(hit) = cache.get_fresh(QUOTA_CACHE_TTL) {
        return Ok(hit);
    }
    let rows = query_preferred_sources(
        prefer_cli,
        total_deadline,
        official_cli::query(),
        query_with_deadline(env, loopback_http, total_deadline),
    )
    .await?;
    // 仅完整成功结果进入 15s 缓存；含 incomplete 标记的部分结果透出但不长期钉死缓存
    if rows_are_complete(&rows) {
        cache.store_success(rows.clone());
    }
    Ok(rows)
}

// ---- 发现层数据结构与抽象 ------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListenEndpoint {
    pub port: u16,
    /// 通过 OS 套接字状态核实的可安全连接回环主机（`"127.0.0.1"` 或 `"[::1]"`）。
    pub host: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscoveredProcess {
    pub pid: u32,
    pub name: String,
    pub exe_path: String,
    pub command_line: String,
    /// Linux `/proc/<pid>/cmdline` 等来源的原始 NUL 分隔参数表（非空时优先于 `command_line` 分词，避免丢失含空格参数边界）。
    pub command_args: Option<Vec<String>>,
    pub ports: Vec<ListenEndpoint>,
    pub hub_port: Option<u16>,
}

#[cfg(any(not(target_os = "android"), test))]
impl DiscoveredProcess {
    pub(crate) fn tokens(&self) -> Vec<String> {
        match &self.command_args {
            Some(args) => args.clone(),
            None => split_cmdline_tokens(&self.command_line),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LsEndpoint {
    pub port: u16,
    pub host: String,
    pub csrf_token: String,
    pub pid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CdpCandidate {
    pub port: u16,
    pub browser_ws_path: Option<String>,
    pub explicit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CdpTarget {
    pub id: String,
    pub url: String,
    pub title: String,
    pub ws_url: String,
    page: CdpPageScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CdpPageScope {
    Workbench,
    /// Windows Hub 固定在 127.0.0.1；保留协议与端口，执行查询前另核验监听归属。
    WindowsHub {
        port: u16,
        https: bool,
    },
}

impl CdpPageScope {
    #[cfg(any(not(target_os = "android"), test))]
    fn matches_frame(self, url: &str) -> bool {
        match self {
            Self::Workbench => is_eligible_cdp_target_url(url),
            Self::WindowsHub { .. } => windows_hub_scope(url) == Some(self),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(crate) enum CdpEvalError {
    InvalidUrl,
    ConnectRefused,
    Transport,
    Timeout,
    HandshakeFailed,
    Protocol,
    UnverifiedPage,
    Closed,
    RemoteError,
    Exception,
    MissingValue,
}

#[cfg_attr(target_os = "android", allow(dead_code))]
impl CdpEvalError {
    fn into_user_message(self) -> &'static str {
        match self {
            Self::Timeout => "读取本机 Antigravity 调试窗口超时，请稍后重试",
            Self::ConnectRefused => CDP_NOT_READY_ERR,
            Self::UnverifiedPage => CDP_NO_WINDOW_ERR,
            Self::Closed => "本机 Antigravity 调试连接已关闭，请稍后重试",
            Self::HandshakeFailed | Self::Protocol | Self::Transport | Self::InvalidUrl => {
                "与本机 Antigravity 调试窗口通信异常，请稍后重试"
            }
            Self::RemoteError | Self::Exception | Self::MissingValue => {
                "Antigravity 调试窗口暂未返回有效额度，请稍后重试"
            }
        }
    }

    fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Timeout
                | Self::Transport
                | Self::Closed
                | Self::Protocol
                | Self::HandshakeFailed
                | Self::RemoteError
                | Self::Exception
                | Self::MissingValue
        )
    }
}

#[derive(Debug)]
pub(crate) struct DiscoveryUnavailable;

pub(crate) type DiscoveryResult<T> = Result<T, DiscoveryUnavailable>;

#[cfg(any(not(target_os = "android"), test))]
fn checked_cdp_process_instance(
    pid: u32,
    image_path: Option<String>,
    trusted_image: impl FnOnce(&str) -> DiscoveryResult<bool>,
    read_start_token: impl FnOnce() -> Option<u64>,
) -> DiscoveryResult<Option<ProcessInstance>> {
    let image = image_path.ok_or(DiscoveryUnavailable)?;
    if !trusted_image(&image)? {
        return Ok(None);
    }
    let start_token = read_start_token().ok_or(DiscoveryUnavailable)?;
    Ok(Some(ProcessInstance { pid, start_token }))
}

#[async_trait]
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(crate) trait DesktopEnv: Send + Sync {
    async fn read_log_ports(&self) -> Vec<u16>;
    async fn discover_processes(&self) -> DiscoveryResult<Vec<DiscoveredProcess>>;
    /// `None` 表示检查未完成，不能作为客户端未运行的依据。
    async fn has_antigravity_running(&self) -> Option<bool>;
    async fn read_cdp_candidates(&self) -> Vec<CdpCandidate>;
    async fn verify_cdp_port(
        &self,
        probe_host: &str,
        port: u16,
    ) -> DiscoveryResult<Option<ProcessInstance>>;
    async fn fetch_cdp_json(
        &self,
        http: &dyn HttpClient,
        probe_host: &str,
        port: u16,
        path: &str,
        expected_owner: &ProcessInstance,
    ) -> Result<Value, LoopbackHttpErr>;
    async fn eval_cdp(
        &self,
        ws_url: &str,
        expression: &str,
        expected_owner: &ProcessInstance,
        page: CdpPageScope,
    ) -> Result<Value, CdpEvalError>;
    async fn post_ls_rpc(
        &self,
        http: &dyn HttpClient,
        ep: &LsEndpoint,
        method: &str,
        body: &Value,
    ) -> Result<Value, SourceError>;
}

#[cfg_attr(target_os = "android", allow(dead_code))]
const TOTAL_QUERY_BUDGET: Duration = Duration::from_secs(12);

/// 官方 CLI（`agy --print /usage`）单次查询预算。
///
/// 墙钟按**进程退出**计：实现读到 EOF 后还要 `wait()` 并以退出状态判定，
/// 而 JSON 就绪后关闭阶段还有 0.9~4 秒。本机实测进程退出耗时：常规 3~5
/// 秒，慢时 8~14 秒；耗时主要在启动与认证阶段（`--print-timeout` 不约束该
/// 阶段），后台自更新器每 15 分钟的真实检查还可能多一次网络往返。旧的
/// 6 秒上限会把这类尚可成功的慢查询误判成「CLI 超时」，放宽到 30 秒。
pub(crate) const OFFICIAL_CLI_BUDGET: Duration = Duration::from_secs(30);

/// CLI 超时或失败之后，桌面兜底（本地服务 / CDP 窗口）保有的份额：沿用
/// CLI 预算 6 秒时代的 14 − 6 = 8 秒（发现 3 秒 + 本地服务 4 秒 + 候选
/// 读取 1 秒），不因 CLI 放宽而被挤占。
pub(crate) const DESKTOP_FALLBACK_SHARE: Duration = Duration::from_secs(8);

/// CLI 优先时的 provider 单次总预算 = CLI 预算 + 桌面兜底份额。引擎为
/// 「antigravity + prefer_antigravity_cli」分支给的外层超时
/// （`crate::query::ANTIGRAVITY_CLI_TIMEOUT`）在本预算之上再加余量——外层
/// 必须盖过它，否则 CLI 预算被外层先一步截断、桌面兜底拿不到份额。
pub(crate) const CLI_FALLBACK_QUERY_BUDGET: Duration =
    Duration::from_secs(OFFICIAL_CLI_BUDGET.as_secs() + DESKTOP_FALLBACK_SHARE.as_secs());

#[cfg_attr(target_os = "android", allow(dead_code))]
const DISCOVERY_BUDGET: Duration = Duration::from_secs(3);
#[cfg_attr(target_os = "android", allow(dead_code))]
const LS_TOTAL_BUDGET: Duration = Duration::from_secs(4);
#[cfg_attr(target_os = "android", allow(dead_code))]
const CDP_CANDIDATES_BUDGET: Duration = Duration::from_secs(1);
#[cfg_attr(target_os = "android", allow(dead_code))]
const MAX_CDP_HTTP_BYTES: usize = 2 * 1024 * 1024;

#[cfg(test)]
pub(crate) async fn query_with_env(
    env: &dyn DesktopEnv,
    loopback_http: &dyn HttpClient,
) -> Result<Vec<UsageData>, QueryError> {
    query_with_deadline(
        env,
        loopback_http,
        tokio::time::Instant::now() + TOTAL_QUERY_BUDGET,
    )
    .await
    .map_err(|e| e.for_source(DESKTOP_SOURCE_LABEL))
}

#[cfg(any(not(target_os = "android"), test))]
async fn query_with_deadline(
    env: &dyn DesktopEnv,
    loopback_http: &dyn HttpClient,
    total_deadline: tokio::time::Instant,
) -> Result<Vec<UsageData>, SourceError> {
    // 全局唯一绝对截止时间（低于引擎对该路径给的外层超时），把发现、LS 与双栈 CDP 统一纳入同一预算（#4/M2）
    let now = tokio::time::Instant::now();
    if now >= total_deadline {
        return Err(QueryError::transient(LOCAL_TRANSIENT_ERR).into());
    }
    let disc_deadline = total_deadline.min(now + DISCOVERY_BUDGET);
    let (ports_res, procs_res) = tokio::join!(
        tokio::time::timeout_at(disc_deadline, env.read_log_ports()),
        tokio::time::timeout_at(disc_deadline, env.discover_processes()),
    );
    let procs = procs_res.ok().and_then(Result::ok);
    let disc_incomplete = ports_res.is_err() || procs.is_none();
    let log_ports = ports_res.unwrap_or_default();
    let procs = procs.unwrap_or_default();
    let ls_running = !procs.is_empty();
    let mut path1_transient: Option<QueryError> = None;
    let mut saw_region_unavailable = false;

    // 路径 1：本地 Language Server HTTP Connect-RPC（实际承载连接的对端 PID 校验通过后才发送 `--csrf_token`）
    if let Some(ep) = select_ls_endpoint(&log_ports, &procs) {
        let now = tokio::time::Instant::now();
        if now < total_deadline {
            let ls_deadline = total_deadline.min(now + LS_TOTAL_BUDGET);
            match query_via_ls_http(env, loopback_http, &ep, ls_deadline).await {
                Ok(rows) => {
                    crate::qt_event!(info, "antigravity_quota_source", { "source": "local_service" });
                    return Ok(with_query_source(rows, "desktop"));
                }
                Err(SourceError::RegionUnavailable { transient }) => {
                    saw_region_unavailable = true;
                    if transient {
                        path1_transient = Some(QueryError::transient(LOCAL_TRANSIENT_ERR));
                    }
                }
                Err(SourceError::Query(e)) if e.is_transient() => {
                    path1_transient = Some(e);
                }
                Err(_) => {}
            }
        }
    }

    // 路径 2：Electron CDP 渲染器代理（Antigravity v2.34.0+ 默认路径），候选读取单独设上限避免吞掉全部剩余预算（M2）
    let mut path2_transient: Option<QueryError> = None;
    let now_cand = tokio::time::Instant::now();
    let cdp_candidates = if now_cand < total_deadline {
        let cand_read_deadline = total_deadline.min(now_cand + CDP_CANDIDATES_BUDGET);
        match tokio::time::timeout_at(cand_read_deadline, env.read_cdp_candidates()).await {
            Ok(cands) => cands,
            Err(_) => {
                path2_transient.get_or_insert_with(|| QueryError::transient(LOCAL_TRANSIENT_ERR));
                Vec::new()
            }
        }
    } else {
        path2_transient.get_or_insert_with(|| QueryError::transient(LOCAL_TRANSIENT_ERR));
        Vec::new()
    };
    let cdp_deadline = total_deadline;
    let mut saw_not_ready: Option<String> = None;
    let mut saw_live_cdp_instance = false;
    let has_cdp_configuration = !cdp_candidates.is_empty();
    let cand_count = cdp_candidates.len().max(1) as u32;

    for (idx, candidate) in cdp_candidates.into_iter().enumerate() {
        let now = tokio::time::Instant::now();
        if now >= cdp_deadline {
            path2_transient.get_or_insert_with(|| QueryError::transient(LOCAL_TRANSIENT_ERR));
            break;
        }
        let remaining = cdp_deadline - now;
        let remaining_slots = cand_count.saturating_sub(idx as u32).max(1);
        let cand_deadline = now + remaining / remaining_slots;
        match query_via_cdp(env, loopback_http, &candidate, cand_deadline).await {
            Ok(rows) => {
                crate::qt_event!(info, "antigravity_quota_source", { "source": "desktop_window" });
                return Ok(with_query_source(rows, "desktop"));
            }
            Err(CdpAttemptError::PortUnreachable) => {
                // 死端口或实例不匹配：继续尝试后续候选
            }
            Err(CdpAttemptError::Transient(msg)) => {
                saw_live_cdp_instance = true;
                path2_transient.get_or_insert_with(|| QueryError::transient(msg));
            }
            Err(CdpAttemptError::NotReady(msg)) => {
                saw_live_cdp_instance = true;
                saw_not_ready.get_or_insert(msg);
            }
            Err(CdpAttemptError::RegionUnavailable { transient }) => {
                saw_region_unavailable = true;
                if transient {
                    path2_transient
                        .get_or_insert_with(|| QueryError::transient(LOCAL_TRANSIENT_ERR));
                }
            }
        }
    }

    if saw_region_unavailable {
        return Err(SourceError::RegionUnavailable {
            transient: path1_transient.is_some() || path2_transient.is_some() || disc_incomplete,
        });
    }
    if let Some(err) = path2_transient.or(path1_transient) {
        return Err(err.into());
    }
    // 部分发现可证明客户端存在，不能据此断定两条本地查询路径都不可用。
    if disc_incomplete {
        return Err(QueryError::transient(LOCAL_TRANSIENT_ERR).into());
    }
    if saw_live_cdp_instance && let Some(msg) = saw_not_ready {
        return Err(QueryError::deterministic(msg).into());
    }

    let running_opt = if ls_running {
        Some(true)
    } else {
        let check_deadline =
            total_deadline.min(tokio::time::Instant::now() + Duration::from_millis(800));
        tokio::time::timeout_at(check_deadline, env.has_antigravity_running())
            .await
            .ok()
            .flatten()
    };
    Err(match running_opt {
        Some(true) if has_cdp_configuration => QueryError::deterministic(CDP_UNVERIFIED_ERR),
        Some(true) => QueryError::deterministic(NEED_CDP_ERR),
        Some(false) => QueryError::deterministic(NO_CLIENT_ERR),
        None => QueryError::transient(LOCAL_TRANSIENT_ERR),
    }
    .into())
}

#[cfg_attr(target_os = "android", allow(dead_code))]
enum CdpAttemptError {
    PortUnreachable,
    Transient(String),
    NotReady(String),
    RegionUnavailable { transient: bool },
}

/// 来源属于本次额度数据，而非用户的查询偏好；快照和旧数据可沿用此标记。
#[cfg(any(not(target_os = "android"), test))]
fn with_query_source(mut rows: Vec<UsageData>, source: &'static str) -> Vec<UsageData> {
    for row in &mut rows {
        let extra = row.extra.get_or_insert_with(|| json!({}));
        if let Some(obj) = extra.as_object_mut() {
            obj.insert("antigravity_source".into(), json!(source));
        }
    }
    rows
}

#[cfg(any(not(target_os = "android"), test))]
async fn query_preferred_sources(
    prefer_cli: bool,
    deadline: tokio::time::Instant,
    cli: impl Future<Output = Result<Vec<UsageData>, SourceError>>,
    desktop: impl Future<Output = Result<Vec<UsageData>, SourceError>>,
) -> Result<Vec<UsageData>, QueryError> {
    if !prefer_cli {
        return desktop
            .await
            .map_err(|e| e.for_source(DESKTOP_SOURCE_LABEL));
    }
    let now = tokio::time::Instant::now();
    if now >= deadline {
        return Err(QueryError::transient(LOCAL_TRANSIENT_ERR));
    }
    // CLI 只用自己的预算（调用方剩余预算更短时取较短者），不挤占桌面兜底份额
    let cli_budget = OFFICIAL_CLI_BUDGET.min(deadline - now);
    let cli_deadline = now + cli_budget;
    let cli_error = match tokio::time::timeout_at(cli_deadline, cli).await {
        Ok(Ok(rows)) => {
            if is_disabled_only_sentinel(&rows)
                && let Ok(fallback) = desktop.await
                && has_active_usage_rows(&fallback)
            {
                return Ok(fallback);
            }
            crate::qt_event!(info, "antigravity_quota_source", { "source": "official_cli" });
            return Ok(with_query_source(rows, "cli"));
        }
        Ok(Err(err)) => err,
        Err(_) => QueryError::transient(format!(
            "官方 Antigravity CLI 查询超时（{} 秒）。",
            cli_budget.as_secs()
        ))
        .into(),
    };
    desktop.await.map_err(|desktop_error| {
        if let (
            SourceError::RegionUnavailable { transient: cli },
            SourceError::RegionUnavailable { transient: desktop },
        ) = (&cli_error, &desktop_error)
        {
            return SourceError::RegionUnavailable {
                transient: *cli || *desktop,
            }
            .for_source("官方 Antigravity CLI 和桌面客户端均报告");
        }
        let cli_error = cli_error.for_source(CLI_SOURCE_LABEL);
        let desktop_error = desktop_error.for_source(DESKTOP_SOURCE_LABEL);
        let message = format!("{} {}", cli_error.message(), desktop_error.message());
        let mut error = if cli_error.is_transient() || desktop_error.is_transient() {
            QueryError::transient(message)
        } else {
            QueryError::deterministic(message)
        };
        if let Some(detail) = desktop_error.detail() {
            error = error.with_detail(detail);
        }
        error
    })
}

#[cfg_attr(target_os = "android", allow(dead_code))]
#[derive(Debug)]
pub(crate) enum LoopbackHttpErr {
    Refused,
    Transient(QueryError),
    Deterministic(#[cfg_attr(not(test), allow(dead_code))] QueryError),
}

impl From<QueryError> for LoopbackHttpErr {
    fn from(error: QueryError) -> Self {
        if error.is_transient() {
            Self::Transient(error)
        } else {
            Self::Deterministic(error)
        }
    }
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn is_loopback_host(host: &str) -> bool {
    matches!(
        host.trim_matches(|c| c == '[' || c == ']')
            .to_ascii_lowercase()
            .as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn normalize_loopback_ip(host: &str) -> Option<&'static str> {
    let bare = host.trim_matches(|c| c == '[' || c == ']');
    match bare.to_ascii_lowercase().as_str() {
        "127.0.0.1" => Some("127.0.0.1"),
        "::1" => Some("[::1]"),
        _ => None,
    }
}

#[cfg(test)]
fn ensure_loopback_http_url(url_str: &str, expected_port: u16) -> Result<(), QueryError> {
    let parsed =
        url::Url::parse(url_str).map_err(|_| QueryError::deterministic("本地请求地址格式无效"))?;
    if parsed.scheme() != "http" {
        return Err(QueryError::deterministic("本地查询仅允许 http:// 回环协议"));
    }
    let host = parsed.host_str().unwrap_or("");
    if !is_loopback_host(host) {
        return Err(QueryError::deterministic("本地查询禁止离开本机回环地址"));
    }
    if parsed.port() != Some(expected_port) {
        return Err(QueryError::deterministic("本地请求端口与目标实例不一致"));
    }
    Ok(())
}

#[cfg(test)]
fn looks_connection_refused(msg: &str) -> bool {
    let low = msg.to_ascii_lowercase();
    low.contains("connection refused")
        || low.contains("os error 10061")
        || low.contains("os error 61")
        || low.contains("os error 111")
        || low.contains("actively refused")
}

#[cfg(any(not(target_os = "android"), test))]
fn loopback_status_is_transient(status: u16) -> bool {
    status == 408 || status == 429 || (500..600).contains(&status)
}

/// 本地宿主响应可能含凭据、路径或后台状态。错误只使用已知状态码和固定文案，
/// 包括成功状态下无法解析的正文；不进入通用响应片段脱敏流程。
#[cfg(any(not(target_os = "android"), test))]
fn decode_loopback_json(
    status: u16,
    body: &[u8],
    service: &'static str,
) -> Result<Value, QueryError> {
    if (300..400).contains(&status) {
        return Err(QueryError::deterministic(
            "本地服务返回重定向，已按安全策略拦截",
        ));
    }
    if loopback_status_is_transient(status) {
        return Err(QueryError::transient(format!(
            "{service}暂不可用（HTTP {status}），请稍后重试"
        )));
    }
    if !(200..300).contains(&status) {
        return Err(QueryError::deterministic(format!(
            "{service}返回异常（HTTP {status}）"
        )));
    }
    serde_json::from_slice(body)
        .map_err(|_| QueryError::deterministic(format!("{service}返回非 JSON 响应")))
}

/// 仅从已核验 LS 的失败响应识别明确地区错误；包括被上游包装成 5xx 的地区拒绝。
/// 地区诊断与是否重试独立，普通权限失败及瞬时故障保持原分类。
#[cfg(any(not(target_os = "android"), test))]
fn decode_ls_rpc_json(status: u16, body: &[u8]) -> Result<Value, SourceError> {
    if (400..600).contains(&status)
        && let Ok(payload) = serde_json::from_slice::<Value>(body)
    {
        let fault = payload.get("error").unwrap_or(&payload);
        let region_code = |value: &Value| {
            value
                .get("reason")
                .and_then(Value::as_str)
                .is_some_and(|reason| region_codes!().split('|').any(|code| code == reason))
        };
        if fault.as_str().is_some_and(is_region_message)
            || fault
                .get("message")
                .and_then(Value::as_str)
                .is_some_and(is_region_message)
            || region_code(fault)
            || fault
                .get("details")
                .and_then(Value::as_array)
                .is_some_and(|details| details.iter().take(8).any(region_code))
        {
            return Err(SourceError::RegionUnavailable {
                transient: loopback_status_is_transient(status),
            });
        }
    }
    decode_loopback_json(status, body, "Antigravity 本地服务").map_err(SourceError::from)
}

#[cfg(test)]
async fn fetch_mock_loopback_response(
    http: &dyn HttpClient,
    req: HttpRequest,
    expected_port: u16,
) -> Result<crate::http::HttpResponse, LoopbackHttpErr> {
    ensure_loopback_http_url(&req.url, expected_port).map_err(LoopbackHttpErr::Deterministic)?;
    let resp = http.execute(req).await.map_err(|e| match e {
        HttpError::Timeout => LoopbackHttpErr::Transient(QueryError::transient("本地服务响应超时")),
        HttpError::Network(msg) => {
            if looks_connection_refused(&msg) {
                LoopbackHttpErr::Refused
            } else {
                LoopbackHttpErr::Transient(QueryError::transient(LOCAL_TRANSIENT_ERR))
            }
        }
        HttpError::InvalidRequest(_) => {
            LoopbackHttpErr::Deterministic(QueryError::deterministic("本地请求参数无效"))
        }
    })?;

    if resp.body.len() > MAX_CDP_HTTP_BYTES {
        return Err(LoopbackHttpErr::Deterministic(QueryError::deterministic(
            "Antigravity 本地服务响应过大",
        )));
    }
    Ok(resp)
}

#[cfg(test)]
async fn fetch_loopback_json_inner(
    http: &dyn HttpClient,
    req: HttpRequest,
    expected_port: u16,
    service: &'static str,
) -> Result<Value, LoopbackHttpErr> {
    let resp = fetch_mock_loopback_response(http, req, expected_port).await?;
    decode_loopback_json(resp.status, resp.body.as_bytes(), service).map_err(LoopbackHttpErr::from)
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn is_disabled_only_sentinel(rows: &[UsageData]) -> bool {
    !rows.is_empty()
        && rows.iter().all(|r| r.is_valid == Some(false))
        && rows.iter().any(|r| {
            r.extra.as_ref().is_some_and(|e| {
                e.get("disabled_only").and_then(Value::as_bool) == Some(true)
                    || e.get("disabled_pool_ids")
                        .and_then(Value::as_array)
                        .is_some_and(|a| !a.is_empty())
                    || e.get("disabled_window_keys")
                        .and_then(Value::as_array)
                        .is_some_and(|a| !a.is_empty())
            })
        })
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn has_active_usage_rows(rows: &[UsageData]) -> bool {
    !rows.is_empty() && rows.iter().any(|r| r.is_valid != Some(false))
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn collect_disabled_lists(rows: &[UsageData]) -> (Vec<String>, Vec<String>, bool) {
    let mut pools = Vec::new();
    let mut windows = Vec::new();
    let mut incomplete = false;
    for r in rows {
        if let Some(obj) = r.extra.as_ref().and_then(Value::as_object) {
            if obj.get("incomplete").and_then(Value::as_bool) == Some(true) {
                incomplete = true;
            }
            if let Some(arr) = obj.get("disabled_pool_ids").and_then(Value::as_array) {
                for v in arr.iter().filter_map(Value::as_str) {
                    pools.push(v.to_string());
                }
            }
            if let Some(arr) = obj.get("disabled_window_keys").and_then(Value::as_array) {
                for v in arr.iter().filter_map(Value::as_str) {
                    windows.push(v.to_string());
                }
            }
        }
    }
    (pools, windows, incomplete)
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn merge_disabled_into_rows(mut rows: Vec<UsageData>, extra_from: &[UsageData]) -> Vec<UsageData> {
    let (mut pools, mut windows, extra_incomplete) = collect_disabled_lists(extra_from);
    let (own_pools, own_windows, own_incomplete) = collect_disabled_lists(&rows);
    pools.extend(own_pools);
    windows.extend(own_windows);
    attach_disabled_metadata(&mut rows, &pools, &windows);
    if extra_incomplete || own_incomplete {
        for row in &mut rows {
            if let Some(obj) = row.extra.get_or_insert_with(|| json!({})).as_object_mut() {
                obj.insert("incomplete".into(), json!(true));
            }
        }
    }
    rows
}

#[cfg_attr(target_os = "android", allow(dead_code))]
async fn query_via_ls_http(
    env: &dyn DesktopEnv,
    http: &dyn HttpClient,
    ep: &LsEndpoint,
    ls_deadline: tokio::time::Instant,
) -> Result<Vec<UsageData>, SourceError> {
    let summary_res = match tokio::time::timeout_at(
        ls_deadline,
        env.post_ls_rpc(http, ep, "RetrieveUserQuotaSummary", &json!({})),
    )
    .await
    {
        Ok(res) => res,
        Err(_) => Err(QueryError::transient("本地服务响应超时").into()),
    };
    let mut summary_disabled: Option<Vec<UsageData>> = None;
    if let Ok(ref payload) = summary_res
        && let Ok(rows) = parse_quota_summary(payload)
    {
        if has_active_usage_rows(&rows) {
            return Ok(rows);
        }
        if is_disabled_only_sentinel(&rows) {
            summary_disabled = Some(rows);
        }
    }

    if tokio::time::Instant::now() >= ls_deadline {
        if let Some(dis) = summary_disabled {
            return Ok(dis);
        }
        if matches!(summary_res, Err(SourceError::RegionUnavailable { .. })) {
            return Err(SourceError::RegionUnavailable { transient: true });
        }
        return Err(summary_res
            .err()
            .filter(SourceError::is_transient)
            .unwrap_or_else(|| QueryError::transient("本地服务响应超时").into()));
    }

    let user_res = match tokio::time::timeout_at(
        ls_deadline,
        env.post_ls_rpc(http, ep, "GetUserStatus", &json!({})),
    )
    .await
    {
        Ok(res) => res,
        Err(_) => Err(QueryError::transient("本地服务响应超时").into()),
    };
    if let Ok(ref payload) = user_res
        && let Ok(rows) = parse_user_status_fallback(payload)
    {
        if has_active_usage_rows(&rows) {
            return Ok(match summary_disabled {
                Some(dis) => merge_disabled_into_rows(rows, &dis),
                None => rows,
            });
        }
        if is_disabled_only_sentinel(&rows) {
            return Ok(match summary_disabled {
                Some(dis) => merge_disabled_into_rows(rows, &dis),
                None => rows,
            });
        }
    }

    // 回退失败或耗尽预算时，绝不能丢掉已确认的停用哨兵（#9）
    if let Some(dis) = summary_disabled {
        return Ok(dis);
    }

    let errors = [user_res.err(), summary_res.err()];
    if errors
        .iter()
        .flatten()
        .any(|e| matches!(e, SourceError::RegionUnavailable { .. }))
    {
        return Err(SourceError::RegionUnavailable {
            transient: errors.iter().flatten().any(SourceError::is_transient),
        });
    }
    // 瞬时失败不可被另一路的 404/解析错误掩盖。
    if let Some(transient) = errors.iter().flatten().find(|e| e.is_transient()).cloned() {
        return Err(transient);
    }

    Err(errors
        .into_iter()
        .flatten()
        .next()
        .unwrap_or_else(|| parse_error("Antigravity", "可用额度窗口").into()))
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn build_ls_rpc_request(
    ep: &LsEndpoint,
    method: &str,
    body: &Value,
) -> Result<(&'static str, String, String, String), QueryError> {
    if !is_valid_http_header_value(&ep.csrf_token) {
        return Err(QueryError::deterministic(
            "本地服务认证令牌包含非法控制字符，已拒绝构造请求",
        ));
    }
    let bare = ep.host.trim_matches(|c| c == '[' || c == ']');
    let (addr_host, host_header) = match bare {
        "127.0.0.1" => ("127.0.0.1", format!("127.0.0.1:{}", ep.port)),
        "::1" => ("::1", format!("[::1]:{}", ep.port)),
        _ => return Err(QueryError::deterministic("本地查询禁止离开本机回环地址")),
    };
    let path = format!("{LS_SERVICE_PREFIX}{method}");
    Ok((addr_host, host_header, path, body.to_string()))
}

#[cfg(test)]
async fn post_ls_rpc_via_http(
    http: &dyn HttpClient,
    ep: &LsEndpoint,
    method: &str,
    body: &Value,
) -> Result<Value, SourceError> {
    let (_, host_header, path, body_str) = build_ls_rpc_request(ep, method, body)?;
    let req = HttpRequest {
        method: Method::Post,
        url: format!("http://{host_header}{path}"),
        headers: vec![
            ("Content-Type".into(), "application/json".into()),
            ("Accept".into(), "application/json".into()),
            ("Connect-Protocol-Version".into(), "1".into()),
            ("x-codeium-csrf-token".into(), ep.csrf_token.clone()),
        ],
        body: Some(body_str),
        declared_secrets: vec![ep.csrf_token.clone()],
    };
    let response = fetch_mock_loopback_response(http, req, ep.port)
        .await
        .map_err(|e| match e {
            LoopbackHttpErr::Refused => {
                QueryError::deterministic("本地 Language Server 端口不可达")
            }
            LoopbackHttpErr::Transient(qe) | LoopbackHttpErr::Deterministic(qe) => qe,
        })?;
    decode_ls_rpc_json(response.status, response.body.as_bytes())
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn verify_cdp_version_payload(val: &Value, candidate: &CdpCandidate, expected_host: &str) -> bool {
    if !candidate.explicit && candidate.browser_ws_path.is_none() {
        return false;
    }
    let Some(browser) = val.get("Browser").and_then(Value::as_str) else {
        return false;
    };
    let low_browser = browser.to_ascii_lowercase();
    let plausible = low_browser.contains("electron")
        || low_browser.contains("chrome")
        || low_browser.contains("chromium")
        || low_browser.contains("antigravity");
    if !plausible || low_browser.contains("edge") || low_browser.contains("edg/") {
        return false;
    }

    let Some(ws) = val.get("webSocketDebuggerUrl").and_then(Value::as_str) else {
        return false;
    };
    let Ok(parsed) = url::Url::parse(ws) else {
        return false;
    };
    if parsed.scheme() != "ws"
        || parsed.host_str().and_then(normalize_loopback_ip) != Some(expected_host)
        || parsed.port() != Some(candidate.port)
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return false;
    }
    if let Some(expected_path) = candidate.browser_ws_path.as_deref() {
        return parsed.path() == expected_path;
    }

    // 显式手填端口无 DevToolsActivePort 指纹，仍要求完整 `/devtools/browser/<id>` 与 Electron/Antigravity 产品证据（#4）
    let valid_browser_ws = parsed
        .path()
        .strip_prefix("/devtools/browser/")
        .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'));
    if !valid_browser_ws {
        return false;
    }
    let ua = val
        .get("User-Agent")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    // 显式手填端口绝不仅凭通用 electron/chrome 字符串放行，除 OS 进程归属校验外，版本信息亦需显式出现 antigravity（#5）
    low_browser.contains("antigravity") || ua.contains("antigravity")
}

#[cfg_attr(target_os = "android", allow(dead_code))]
async fn probe_cdp_family(
    env: &dyn DesktopEnv,
    http: &dyn HttpClient,
    candidate: &CdpCandidate,
    probe_host: &'static str,
    family_deadline: tokio::time::Instant,
) -> Result<Vec<UsageData>, CdpAttemptError> {
    let pinned_owner = match env.verify_cdp_port(probe_host, candidate.port).await {
        Ok(Some(owner)) => owner,
        Ok(None) => return Err(CdpAttemptError::PortUnreachable),
        Err(_) => return Err(CdpAttemptError::Transient(LOCAL_TRANSIENT_ERR.into())),
    };
    let ver = match env
        .fetch_cdp_json(
            http,
            probe_host,
            candidate.port,
            "/json/version",
            &pinned_owner,
        )
        .await
    {
        Ok(ver) => ver,
        Err(LoopbackHttpErr::Refused | LoopbackHttpErr::Deterministic(_)) => {
            return Err(CdpAttemptError::PortUnreachable);
        }
        Err(LoopbackHttpErr::Transient(qe)) => {
            return Err(CdpAttemptError::Transient(qe.message().to_string()));
        }
    };
    if !verify_cdp_version_payload(&ver, candidate, probe_host) {
        return Err(CdpAttemptError::PortUnreachable);
    }
    let summary_order = detect_cdp_summary_order(&ver);

    // `/json/version` 已确认实例存活、指纹与进程实例归属；后续 `/json/list` 与 WS 必须匹配同一 pinned_owner（M3）
    let targets_val = match env
        .fetch_cdp_json(
            http,
            probe_host,
            candidate.port,
            "/json/list",
            &pinned_owner,
        )
        .await
    {
        Ok(v) => v,
        Err(LoopbackHttpErr::Refused) => {
            return Err(CdpAttemptError::Transient(LOCAL_TRANSIENT_ERR.into()));
        }
        Err(LoopbackHttpErr::Transient(qe)) => {
            return Err(CdpAttemptError::Transient(qe.message().to_string()));
        }
        Err(LoopbackHttpErr::Deterministic(_)) => {
            return Err(CdpAttemptError::NotReady(CDP_NOT_READY_ERR.into()));
        }
    };

    let targets = parse_cdp_targets(&targets_val, candidate.port, probe_host);
    if targets.is_empty() {
        return Err(CdpAttemptError::NotReady(CDP_NO_WINDOW_ERR.into()));
    }

    let targets: Vec<CdpTarget> = targets.into_iter().take(8).collect();
    let total_targets = targets.len() as u32;
    let mut last_transient: Option<&'static str> = None;
    let mut saw_region_unavailable = false;
    let mut saw_unverified_window = false;
    let mut saw_verified_window = false;

    for (t_idx, target) in targets.into_iter().enumerate() {
        let now = tokio::time::Instant::now();
        if now >= family_deadline {
            last_transient.get_or_insert(LOCAL_TRANSIENT_ERR);
            break;
        }
        let rem = family_deadline - now;
        let rem_count = total_targets.saturating_sub(t_idx as u32).max(1);
        let target_deadline = now + (rem / rem_count).max(rem.min(Duration::from_millis(1200)));

        match eval_cdp_target(
            env,
            &target.ws_url,
            &pinned_owner,
            target.page,
            target_deadline,
            summary_order,
        )
        .await
        {
            Ok(Some(rows)) => return Ok(rows),
            Ok(None) => saw_verified_window = true,
            Err(TargetEvalErr::Transient(msg)) => {
                last_transient.get_or_insert(msg);
            }
            Err(TargetEvalErr::RegionUnavailable { transient }) => {
                saw_region_unavailable = true;
                if transient {
                    last_transient.get_or_insert(LOCAL_TRANSIENT_ERR);
                }
            }
            Err(TargetEvalErr::UnverifiedWindow) => saw_unverified_window = true,
        }
    }

    if saw_region_unavailable {
        return Err(CdpAttemptError::RegionUnavailable {
            transient: last_transient.is_some(),
        });
    }
    // 存在任何瞬时故障（如目标 1 未就绪 + 目标 2 超时）时必须保留瞬时错误，允许重试与 keep-last-good
    if let Some(msg) = last_transient {
        Err(CdpAttemptError::Transient(msg.into()))
    } else if saw_unverified_window && !saw_verified_window {
        Err(CdpAttemptError::NotReady(CDP_NO_WINDOW_ERR.into()))
    } else {
        Err(CdpAttemptError::NotReady(CDP_NOT_READY_ERR.into()))
    }
}

#[cfg_attr(target_os = "android", allow(dead_code))]
#[derive(Debug)]
enum TargetEvalErr {
    Transient(&'static str),
    RegionUnavailable { transient: bool },
    UnverifiedWindow,
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn renderer_reports_region_unavailable(value: &Value) -> bool {
    value.get("error").and_then(Value::as_str) == Some("region_unavailable")
}

#[cfg_attr(target_os = "android", allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CdpSummaryOrder {
    /// Antigravity < 2.38：严格保留原方式（`ls.retrieveUserQuotaSummary({})`）。
    LsOnly,
    /// Antigravity >= 2.38：只走新版 cloudCodeService 摘要接口。
    CloudOnly,
    /// 版本未知：先尝试 LS 摘要，未得到可用结构时再尝试 cloudCodeService。
    LsThenCloud,
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn parse_antigravity_version(raw: &str) -> Option<(u32, u32)> {
    let lower = raw.to_ascii_lowercase();
    const PREFIX: &str = "antigravity/";
    let mut offset = 0usize;
    while let Some(rel) = lower[offset..].find(PREFIX) {
        let start = offset + rel;
        let prev_ok = start == 0
            || !lower[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        let ver_start = start + PREFIX.len();
        if prev_ok {
            let token = raw[ver_start..]
                .split(|c: char| c.is_ascii_whitespace() || matches!(c, '(' | ')' | ';'))
                .next()
                .unwrap_or_default();
            let parts: Vec<_> = token.split('.').collect();
            if let [major, minor] | [major, minor, _] = parts.as_slice()
                && parts
                    .iter()
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
                && let (Ok(major), Ok(minor)) = (major.parse(), minor.parse())
            {
                return Some((major, minor));
            }
        }
        offset = ver_start;
    }
    None
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn detect_cdp_summary_order(version_payload: &Value) -> CdpSummaryOrder {
    let parsed = ["User-Agent", "Browser"]
        .into_iter()
        .filter_map(|key| version_payload.get(key).and_then(Value::as_str))
        .find_map(parse_antigravity_version);
    match parsed {
        Some(version) if version >= (2, 38) => CdpSummaryOrder::CloudOnly,
        Some(_) => CdpSummaryOrder::LsOnly,
        None => CdpSummaryOrder::LsThenCloud,
    }
}

#[cfg_attr(target_os = "android", allow(dead_code))]
async fn eval_cdp_target(
    env: &dyn DesktopEnv,
    ws_url: &str,
    expected_owner: &ProcessInstance,
    page: CdpPageScope,
    deadline: tokio::time::Instant,
    summary_order: CdpSummaryOrder,
) -> Result<Option<Vec<UsageData>>, TargetEvalErr> {
    let summary_val = match tokio::time::timeout_at(
        deadline,
        env.eval_cdp(ws_url, summary_order.eval_expr(), expected_owner, page),
    )
    .await
    {
        Ok(Ok(val)) => val,
        Ok(Err(CdpEvalError::UnverifiedPage)) => return Err(TargetEvalErr::UnverifiedWindow),
        Ok(Err(err)) => {
            if err.is_transient() || err == CdpEvalError::ConnectRefused {
                let msg = if err == CdpEvalError::ConnectRefused {
                    LOCAL_TRANSIENT_ERR
                } else {
                    err.into_user_message()
                };
                return Err(TargetEvalErr::Transient(msg));
            }
            return Ok(None);
        }
        Err(_) => return Err(TargetEvalErr::Transient(LOCAL_TRANSIENT_ERR)),
    };

    if summary_val.get("error").and_then(Value::as_str) == Some("renderer_ls_unavailable") {
        return Ok(None);
    }

    let mut region_unavailable = renderer_reports_region_unavailable(&summary_val);
    let mut summary_disabled: Option<Vec<UsageData>> = None;
    if let Some(summary) = summary_val.get("summary").filter(|v| !v.is_null())
        && let Ok(rows) = parse_quota_summary(summary)
    {
        if has_active_usage_rows(&rows) {
            return Ok(Some(rows));
        }
        if is_disabled_only_sentinel(&rows) {
            summary_disabled = Some(rows);
        }
    }

    // 兼容单次回传完整对象的单测固件；生产路径由 Rust 判定摘要无效后再按需调用 getUserStatus（#6）
    if let Some(user_status) = summary_val.get("userStatus").filter(|v| !v.is_null())
        && let Ok(rows) = parse_user_status_fallback(user_status)
    {
        if has_active_usage_rows(&rows) {
            return Ok(Some(match summary_disabled {
                Some(dis) => merge_disabled_into_rows(rows, &dis),
                None => rows,
            }));
        }
        if is_disabled_only_sentinel(&rows) {
            return Ok(Some(match summary_disabled {
                Some(dis) => merge_disabled_into_rows(rows, &dis),
                None => rows,
            }));
        }
    }

    if summary_val.get("hasGetUserStatus").and_then(Value::as_bool) == Some(true) {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            if let Some(dis) = summary_disabled {
                return Ok(Some(dis));
            }
            if region_unavailable {
                return Err(TargetEvalErr::RegionUnavailable { transient: true });
            }
            return Err(TargetEvalErr::Transient(LOCAL_TRANSIENT_ERR));
        }
        match tokio::time::timeout_at(
            deadline,
            env.eval_cdp(ws_url, CDP_USER_STATUS_EVAL_EXPR, expected_owner, page),
        )
        .await
        {
            Ok(Ok(status_val)) => {
                region_unavailable |= renderer_reports_region_unavailable(&status_val);
                if status_val.get("ok").and_then(Value::as_bool) == Some(true)
                    && let Some(user_status) = status_val.get("userStatus").filter(|v| !v.is_null())
                    && let Ok(rows) = parse_user_status_fallback(user_status)
                {
                    if has_active_usage_rows(&rows) {
                        return Ok(Some(match summary_disabled {
                            Some(dis) => merge_disabled_into_rows(rows, &dis),
                            None => rows,
                        }));
                    }
                    if is_disabled_only_sentinel(&rows) {
                        return Ok(Some(match summary_disabled {
                            Some(dis) => merge_disabled_into_rows(rows, &dis),
                            None => rows,
                        }));
                    }
                }
            }
            Ok(Err(err)) => {
                if let Some(dis) = summary_disabled {
                    return Ok(Some(dis));
                }
                if !region_unavailable && err == CdpEvalError::UnverifiedPage {
                    return Err(TargetEvalErr::UnverifiedWindow);
                }
                if err.is_transient() || err == CdpEvalError::ConnectRefused {
                    if region_unavailable {
                        return Err(TargetEvalErr::RegionUnavailable { transient: true });
                    }
                    let msg = if err == CdpEvalError::ConnectRefused {
                        LOCAL_TRANSIENT_ERR
                    } else {
                        err.into_user_message()
                    };
                    return Err(TargetEvalErr::Transient(msg));
                }
            }
            Err(_) => {
                if let Some(dis) = summary_disabled {
                    return Ok(Some(dis));
                }
                if region_unavailable {
                    return Err(TargetEvalErr::RegionUnavailable { transient: true });
                }
                return Err(TargetEvalErr::Transient(LOCAL_TRANSIENT_ERR));
            }
        }
    }

    if let Some(dis) = summary_disabled {
        return Ok(Some(dis));
    }

    if region_unavailable {
        Err(TargetEvalErr::RegionUnavailable { transient: false })
    } else {
        Ok(None)
    }
}

#[cfg_attr(target_os = "android", allow(dead_code))]
async fn query_via_cdp(
    env: &dyn DesktopEnv,
    http: &dyn HttpClient,
    candidate: &CdpCandidate,
    cand_deadline: tokio::time::Instant,
) -> Result<Vec<UsageData>, CdpAttemptError> {
    if !candidate.explicit && candidate.browser_ws_path.is_none() {
        return Err(CdpAttemptError::PortUnreachable);
    }

    let mut last_transient: Option<String> = None;
    let mut saw_not_ready: Option<String> = None;
    let mut saw_region_unavailable = false;

    // 两地址族独立核验并为 IPv6 保留固定预算份额，避免 IPv4 多次超时先耗尽本路径的剩余预算（#4）
    for (idx, probe_host) in ["127.0.0.1", "[::1]"].into_iter().enumerate() {
        let now = tokio::time::Instant::now();
        if now >= cand_deadline {
            last_transient.get_or_insert_with(|| LOCAL_TRANSIENT_ERR.to_string());
            break;
        }
        let rem = cand_deadline - now;
        let family_deadline = if idx == 0 {
            now + rem / 2
        } else {
            cand_deadline
        };
        let res = tokio::time::timeout_at(
            family_deadline,
            probe_cdp_family(env, http, candidate, probe_host, family_deadline),
        )
        .await;
        match res {
            Ok(Ok(rows)) => return Ok(rows),
            Ok(Err(CdpAttemptError::PortUnreachable)) => {}
            Ok(Err(CdpAttemptError::Transient(msg))) => {
                last_transient.get_or_insert(msg);
            }
            Ok(Err(CdpAttemptError::NotReady(msg))) => {
                saw_not_ready.get_or_insert(msg);
            }
            Ok(Err(CdpAttemptError::RegionUnavailable { transient })) => {
                saw_region_unavailable = true;
                if transient {
                    last_transient.get_or_insert_with(|| LOCAL_TRANSIENT_ERR.to_string());
                }
            }
            Err(_) => {
                last_transient.get_or_insert_with(|| LOCAL_TRANSIENT_ERR.to_string());
            }
        }
    }

    if saw_region_unavailable {
        Err(CdpAttemptError::RegionUnavailable {
            transient: last_transient.is_some(),
        })
    } else if let Some(msg) = last_transient {
        Err(CdpAttemptError::Transient(msg))
    } else if let Some(msg) = saw_not_ready {
        Err(CdpAttemptError::NotReady(msg))
    } else {
        Err(CdpAttemptError::PortUnreachable)
    }
}

// 只识别本次额度 RPC 的明确诊断；不读取页面文案，也不把错误原文返回给 QuotaTray。
macro_rules! cdp_region_classifier {
    () => {
        concat!(
            r#"const regionPhrases = '"#, region_phrases!(), r#"'.split('|');
  const regionText = (text) => typeof text === 'string' &&
    regionPhrases.some((phrase) => text.toLowerCase().includes(phrase));
  const regionCodes = '"#, region_codes!(), r#"'.split('|');
  const regionCode = (reason) => regionCodes.includes(reason);
  const isRegionError = (failure) => {
    const e = failure?.error ?? failure;
    return regionText(e) || regionCode(e?.reason) || regionText(e?.rawMessage) || regionText(e?.message) ||
      (Array.isArray(e?.details) && e.details.slice(0, 8).some((detail) => regionCode(detail?.reason)));
  };
  const errorKind = (fallback, error) => isRegionError(error) ? 'region_unavailable' : fallback;"#
        )
    };
}

/// CDP 公共前置脚本：遍历 React Fiber 查找宿主 LS 客户端及当前 LS 所属的云端服务，
/// 并以只保留结构、不做任何 JS 类型强转的 `rawJson` 透传给 Rust 解析。
macro_rules! cdp_common_prefix {
    () => {
        r#"const isStrongLs = (v) => Boolean(
    v &&
    typeof v === 'object' &&
    typeof v.getUserStatus === 'function' &&
    (typeof v.retrieveUserQuotaSummary === 'function' || typeof v.getCascadeTrajectory === 'function')
  );
  const isWeakLs = (v) => Boolean(
    v &&
    typeof v === 'object' &&
    (typeof v.retrieveUserQuotaSummary === 'function' || typeof v.getUserStatus === 'function')
  );
  const fiberValue = (node) => node.memoizedProps?.value;
  const findReturnedAncestorLs = (node) => {
    for (let parent = node.return, hops = 0; parent && hops < 60; parent = parent.return, hops += 1) {
      const v = fiberValue(parent);
      if (isWeakLs(v)) return v;
    }
    return null;
  };
  const findClients = (includeCloudCode) => {
    const maxVisit = 8000;
    const roots = [document.getElementById('root'), document.body].filter(Boolean);
    const q = [];
    const seen = new Set();
    const pushNode = (node, ancestorLs = null) => {
      if (node && typeof node === 'object' && !seen.has(node)) q.push({ node, ancestorLs });
    };
    for (const root of roots) {
      for (const k of Object.keys(root)) {
        if (
          k.startsWith('__reactContainer$') ||
          k.startsWith('__reactFiber$') ||
          k === '_reactRootContainer'
        ) {
          const entry = root[k];
          if (entry && entry._internalRoot && entry._internalRoot.current) {
            pushNode(entry._internalRoot.current);
          } else {
            pushNode(entry);
          }
        }
      }
    }
    let strongLs = null;
    let weakLs = null;
    const coreByLs = new Map();
    for (let qi = 0, vis = 0; qi < q.length && vis < maxVisit; qi += 1) {
      const { node, ancestorLs } = q[qi];
      if (seen.has(node)) continue;
      seen.add(node);
      vis += 1;
      const v = fiberValue(node);
      const lsHere = isWeakLs(v) ? v : null;
      if (lsHere) {
        weakLs ??= lsHere;
        if (!strongLs && isStrongLs(lsHere)) strongLs = lsHere;
      }
      if (includeCloudCode) {
        const service = v?.core?.cloudCodeService;
        if (typeof service?.retrieveUserQuotaSummary === 'function') {
          // React 的回链可核实从多个 DOM 入口直接发现的 Fiber 所属的 LS。
          const owner = lsHere ?? findReturnedAncestorLs(node) ?? ancestorLs;
          if (!coreByLs.has(owner)) coreByLs.set(owner, service);
        }
      }
      if (strongLs && (!includeCloudCode || coreByLs.has(strongLs))) break;
      const childAncestorLs = lsHere ?? ancestorLs;
      pushNode(node.current, childAncestorLs);
      pushNode(node.child, childAncestorLs);
      pushNode(node.sibling, ancestorLs);
    }
    const activeLs = strongLs || weakLs;
    if (!includeCloudCode) return { activeLs, cloud: null };
    const direct = activeLs?.cloudCodeService;
    if (typeof direct?.retrieveUserQuotaSummary === 'function') {
      return { activeLs, cloud: { client: direct, arg: {} } };
    }
    const bound = coreByLs.get(activeLs);
    return { activeLs, cloud: bound ? { client: bound, arg: false } : null };
  };
  const findLs = () => findClients(false).activeLs;
  const rawJson = (v, depth = 7) => {
    if (v === undefined) return undefined;
    if (v === null) return null;
    if (typeof v === 'boolean' || typeof v === 'string') return v;
    if (typeof v === 'number') return Number.isFinite(v) ? v : null;
    if (typeof v === 'bigint') return v.toString();
    if (depth <= 0) return { _truncated: true };
    if (Array.isArray(v)) {
      return v.slice(0, 256).map((item) => {
        const mapped = rawJson(item, depth - 1);
        return mapped === undefined ? null : mapped;
      });
    }
    if (typeof v === 'object') {
      const out = {};
      for (const k of Object.keys(v).slice(0, 64)) {
        const mapped = rawJson(v[k], depth - 1);
        if (mapped !== undefined) out[k] = mapped;
      }
      return out;
    }
    return undefined;
  };
  const pickRemainingRaw = (r) => {
    if (r === undefined) return undefined;
    if (r === null) return null;
    if (typeof r !== 'object' || Array.isArray(r)) return rawJson(r, 1);
    return {
      case: rawJson(r.case, 1),
      value: rawJson(r.value, 1),
      remainingFraction: rawJson(r.remainingFraction, 1),
      remainingAmount: rawJson(r.remainingAmount, 1),
    };
  };
  const mapBucket = (b) => {
    if (!b || typeof b !== 'object' || Array.isArray(b)) return rawJson(b, 2);
    return {
      bucketId: rawJson(b.bucketId, 1),
      groupId: rawJson(b.groupId, 1),
      poolId: rawJson(b.poolId, 1),
      displayName: rawJson(b.displayName, 1),
      description: rawJson(b.description, 1),
      window: rawJson(b.window, 1),
      disabled: rawJson(b.disabled, 1),
      remaining: pickRemainingRaw(b.remaining),
      remainingFraction: rawJson(b.remainingFraction, 1),
      remainingAmount: rawJson(b.remainingAmount, 1),
      resetTime: rawJson(b.resetTime, 3),
    };
  };"#
    };
}

/// 摘要通道按版本给定的顺序尝试来源，并原样透传字段给 Rust 裁决（#6/#7）。
macro_rules! cdp_summary_eval_expr {
    ($sources:literal) => {
        concat!(
            r#"(async () => {
  "#,
            cdp_common_prefix!(),
            cdp_region_classifier!(),
            "\n  const sources = ",
            $sources,
            r#";
  const { activeLs, cloud } = findClients(sources.includes('cloud'));
  if (!activeLs && !cloud) return { ok: false, error: 'renderer_ls_unavailable', hasGetUserStatus: false };
  const hasGetUserStatus = typeof activeLs?.getUserStatus === 'function';
  const mapGroup = (g) => {
    if (!g || typeof g !== 'object' || Array.isArray(g)) return rawJson(g, 2);
    return {
      groupId: rawJson(g.groupId, 1),
      id: rawJson(g.id, 1),
      poolId: rawJson(g.poolId, 1),
      displayName: rawJson(g.displayName, 1),
      description: rawJson(g.description, 1),
      disabled: rawJson(g.disabled, 1),
      buckets: Array.isArray(g.buckets) ? g.buckets.slice(0, 256).map(mapBucket) : rawJson(g.buckets, 2),
    };
  };
  const isObject = (v) => v && typeof v === 'object' && !Array.isArray(v);
  let error = 'no_summary';
  for (const src of sources) {
    const client = src === 'ls' ? activeLs : cloud?.client;
    if (typeof client?.retrieveUserQuotaSummary !== 'function') continue;
    try {
      const r = await client.retrieveUserQuotaSummary(src === 'ls' ? {} : cloud.arg);
      const root = isObject(r?.response) ? r.response : (isObject(r) ? r : {});
      const { groups, buckets } = root;
      const hasGroups = Array.isArray(groups) && groups.length > 0;
      const hasBuckets = Array.isArray(buckets) && buckets.length > 0;
      if (hasGroups || hasBuckets) {
        // 所有窗口停用也有意义：交给 Rust 保留停用信息，再决定是否查用户状态。
        const summary = {
          groups: Array.isArray(groups) ? groups.slice(0, 128).map(mapGroup) : rawJson(groups, 2),
          buckets: Array.isArray(buckets) ? buckets.slice(0, 256).map(mapBucket) : rawJson(buckets, 2),
        };
        return { ok: true, summary, hasGetUserStatus };
      }
      error = errorKind('no_summary', root);
    } catch (e) {
      error = errorKind('summary_err', e);
    }
    if (error === 'region_unavailable') break;
  }
  return { ok: false, error, hasGetUserStatus };
})()"#
        )
    };
}

#[cfg_attr(target_os = "android", allow(dead_code))]
impl CdpSummaryOrder {
    fn eval_expr(self) -> &'static str {
        match self {
            Self::LsOnly => cdp_summary_eval_expr!("['ls']"),
            Self::CloudOnly => cdp_summary_eval_expr!("['cloud']"),
            Self::LsThenCloud => cdp_summary_eval_expr!("['ls', 'cloud']"),
        }
    }
}

/// 兜底通道只读表达式：仅当 Rust 确认摘要不可用时按需执行，原样透传字段不做 JS 强转（#7）。
#[cfg_attr(target_os = "android", allow(dead_code))]
const CDP_USER_STATUS_EVAL_EXPR: &str = concat!(
    r#"(async () => {
  "#,
    cdp_common_prefix!(),
    cdp_region_classifier!(),
    r#"
  const ls = findLs();
  if (!ls) return { ok: false, error: 'renderer_ls_unavailable' };
  if (typeof ls.getUserStatus !== 'function') {
    return { ok: false, error: 'no_status' };
  }
  try {
    const u = await ls.getUserStatus({});
    const us = [u?.userStatus, u?.response?.userStatus]
      .find((v) => v && typeof v === 'object' && !Array.isArray(v)) ?? {};
    const rawCfgs = us.cascadeModelConfigData && us.cascadeModelConfigData.clientModelConfigs;
    const clientModelConfigs = Array.isArray(rawCfgs)
      ? rawCfgs.slice(0, 256).map((c) => {
          if (!c || typeof c !== 'object' || Array.isArray(c)) return rawJson(c, 2);
          const qi = c.quotaInfo;
          const mappedQi = qi && typeof qi === 'object' && !Array.isArray(qi)
            ? {
                remaining: pickRemainingRaw(qi.remaining),
                remainingFraction: rawJson(qi.remainingFraction, 1),
                remainingAmount: rawJson(qi.remainingAmount, 1),
                window: rawJson(qi.window, 1),
                disabled: rawJson(qi.disabled, 1),
                resetTime: rawJson(qi.resetTime, 3),
                resetAt: rawJson(qi.resetAt, 3),
              }
            : rawJson(qi, 2);
          const moa = c.modelOrAlias;
          const mappedMoa = moa && typeof moa === 'object' && !Array.isArray(moa)
            ? {
                model: rawJson(moa.model, 1),
                choice: moa.choice && typeof moa.choice === 'object' && !Array.isArray(moa.choice)
                  ? { case: rawJson(moa.choice.case, 1), value: rawJson(moa.choice.value, 1) }
                  : rawJson(moa.choice, 2),
              }
            : rawJson(moa, 2);
          return {
            label: rawJson(c.label, 1),
            displayName: rawJson(c.displayName, 1),
            groupId: rawJson(c.groupId, 1),
            poolId: rawJson(c.poolId, 1),
            model: rawJson(c.model, 1),
            modelId: rawJson(c.modelId, 1),
            modelOrAlias: mappedMoa,
            quotaInfo: mappedQi,
          };
        })
      : rawJson(rawCfgs, 2);
    const userStatus = {
      userStatus: {
        cascadeModelConfigData: {
          clientModelConfigs,
        },
      },
    };
    const error = clientModelConfigs?.length ? undefined : errorKind(undefined, u?.response ?? u);
    return { ok: true, summary: null, userStatus, error };
  } catch (e) {
    return { ok: false, error: errorKind('status_err', e) };
  }
})()"#
);

// ---- 纯解析函数（进程 / 日志 / CDP 目标 / 额度响应） ------------------------

/// 解析 Antigravity 日志中的本地 HTTP 端口（最新端口优先，去重）。
#[cfg(any(not(target_os = "android"), test))]
pub(crate) fn parse_http_log_ports(log: &str) -> Vec<u16> {
    const NEEDLE: &str = "listening on random port at ";
    let mut ordered = Vec::new();
    for line in log.lines() {
        let mut rest = line;
        while let Some(idx) = rest.find(NEEDLE) {
            let after = &rest[idx + NEEDLE.len()..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty()
                && after[digits.len()..].starts_with(" for HTTP")
                && let Ok(port) = digits.parse::<u16>()
                && port > 0
            {
                ordered.retain(|&p| p != port);
                ordered.push(port);
            }
            rest = after;
        }
    }
    ordered.reverse();
    ordered
}

/// 基于 NUL 分隔或引号已剥离的原始参数列表按边界精确提取 `--flag` 值（保留含空格参数）。
#[cfg(any(not(target_os = "android"), test))]
fn extract_cli_flag_value_tokens(tokens: &[String], flag: &str) -> Option<String> {
    for (idx, tok) in tokens.iter().enumerate() {
        if let Some((k, v)) = tok.split_once('=')
            && k == flag
            && !v.is_empty()
        {
            return Some(v.to_string());
        }
        if tok == flag
            && let Some(next) = tokens.get(idx + 1)
            && !next.is_empty()
        {
            return Some(next.to_string());
        }
    }
    None
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn is_valid_http_header_value(val: &str) -> bool {
    !val.trim().is_empty()
        && !val.bytes().any(|b| {
            b == b'\r' || b == b'\n' || b == b'\0' || (b < 0x20 && b != b'\t') || b == 0x7f
        })
}

#[cfg(any(not(target_os = "android"), test))]
fn extract_csrf_token_tokens(tokens: &[String]) -> Option<String> {
    extract_cli_flag_value_tokens(tokens, "--csrf_token")
        .filter(|tok| is_valid_http_header_value(tok))
}

#[cfg(any(not(target_os = "android"), test))]
fn extract_hub_port_tokens(tokens: &[String]) -> Option<u16> {
    extract_cli_flag_value_tokens(tokens, "--hub-port")?
        .parse::<u16>()
        .ok()
        .filter(|&p| p > 0)
}

#[cfg_attr(
    all(not(test), any(not(unix), target_os = "macos", target_os = "android")),
    allow(dead_code)
)]
fn split_nul_cmdline(raw: &[u8]) -> Vec<String> {
    if raw.is_empty() {
        return Vec::new();
    }
    // 仅剥离单个末尾 NUL 终止符，保留内部空参数 `""` 避免分离式选项把后续标志误当作值（#2）
    let core = raw.strip_suffix(b"\0").unwrap_or(raw);
    core.split(|&b| b == 0)
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

#[cfg(any(not(target_os = "android"), test))]
fn binary_base_name(path_or_name: &str) -> String {
    let lower = path_or_name.trim().to_ascii_lowercase();
    let base = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
    base.strip_suffix(".exe").unwrap_or(base).to_string()
}

/// 初步筛选候选进程名（Windows tasklist 与全平台身份确认共用，之后仍须按路径/命令行二次确认身份）。
#[cfg(any(not(target_os = "android"), test))]
pub(crate) fn is_antigravity_ls_name(name: &str) -> bool {
    let base = binary_base_name(name);
    base == "agy"
        || base == "language_server"
        || base.starts_with("language_server_windows")
        || base.starts_with("language_server_macos")
        || base.starts_with("language_server_linux")
}

/// 按 Microsoft `CommandLineToArgvW` 规则拆解命令行（L2/L5）：
/// - 仅 ASCII 空格 `' '` 与制表符 `'\t'` 为分隔符（保留 Unicode 空白如 NBSP 在用户名/路径中的完整性）；
/// - 严格区分配对 `argv[0]`（前置空白产出空 `argv[0]`，不触发反斜杠转义）与后续参数（`CommandLineToArgvW` 反斜杠与双引号转义规则）；
/// - Windows 宿主单独使用原生拆词；此实现仅用于其他目标的合成命令行与测试。
#[cfg(all(not(target_os = "windows"), any(not(target_os = "android"), test)))]
fn split_cmdline_tokens_portable(cmd: &str) -> Vec<String> {
    if cmd.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut chars = cmd.chars().peekable();

    // 1) argv[0]：不按反斜杠转义，仅双引号切换引号态；若首字符即为 `' '|'\t'`，argv[0] 为 ""
    let mut arg0 = String::new();
    let mut in_quotes = false;
    while let Some(&ch) = chars.peek() {
        if !in_quotes && matches!(ch, ' ' | '\t') {
            break;
        }
        chars.next();
        if ch == '"' {
            in_quotes = !in_quotes;
        } else {
            arg0.push(ch);
        }
    }
    out.push(arg0);

    loop {
        while matches!(chars.peek(), Some(&' ' | &'\t')) {
            chars.next();
        }
        if chars.peek().is_none() {
            break;
        }
        let mut cur = String::new();
        let mut in_q = false;
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                let mut bs_count = 1usize;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    bs_count += 1;
                }
                if chars.peek() == Some(&'"') {
                    for _ in 0..(bs_count / 2) {
                        cur.push('\\');
                    }
                    let _quote = chars.next();
                    if bs_count % 2 == 1 {
                        cur.push('"');
                    } else if in_q {
                        if chars.peek() == Some(&'"') {
                            chars.next();
                            cur.push('"');
                        } else {
                            in_q = false;
                        }
                    } else {
                        in_q = true;
                    }
                } else {
                    for _ in 0..bs_count {
                        cur.push('\\');
                    }
                }
            } else if ch == '"' {
                if in_q {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        cur.push('"');
                    } else {
                        in_q = false;
                    }
                } else {
                    in_q = true;
                }
            } else if matches!(ch, ' ' | '\t') && !in_q {
                break;
            } else {
                cur.push(ch);
            }
        }
        out.push(cur);
    }
    out
}

#[cfg(any(not(target_os = "android"), test))]
fn split_cmdline_tokens(cmd: &str) -> Vec<String> {
    #[cfg(target_os = "windows")]
    {
        desktop::win_native::split_cmdline_tokens_win32(cmd).unwrap_or_default()
    }
    #[cfg(not(target_os = "windows"))]
    {
        split_cmdline_tokens_portable(cmd)
    }
}

#[cfg(any(not(target_os = "android"), test))]
fn is_untrusted_staging_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed.ends_with(" (deleted)")
        || trimmed.starts_with("\\\\")
        || trimmed.starts_with("//")
    {
        return true;
    }
    let normalized = trimmed.replace('\\', "/").to_ascii_lowercase();
    normalized
        .split('/')
        .filter(|s| !s.is_empty())
        .any(|seg| matches!(seg, "tmp" | "temp" | "downloads" | "shm"))
}

#[cfg(any(not(target_os = "android"), test))]
fn is_antigravity_product_dir_comp(seg: &str) -> bool {
    let low = seg.to_ascii_lowercase();
    low == "antigravity"
        || low == ".antigravity"
        || low == "google-antigravity"
        || low.starts_with(".antigravity-")
        || low.starts_with("antigravity-")
}

#[cfg(not(target_os = "android"))]
fn path_components_ci(path: &str) -> Vec<String> {
    path.trim()
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect()
}

#[cfg(any(not(target_os = "android"), test))]
fn has_antigravity_product_path(path: &str) -> bool {
    let trimmed = path.trim();
    if is_untrusted_staging_path(trimmed) {
        return false;
    }
    let parts: Vec<&str> = trimmed
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() <= 1 {
        return false;
    }
    let dirs = &parts[..parts.len() - 1];
    dirs.iter().any(|seg| is_antigravity_product_dir_comp(seg))
        || dirs.windows(2).any(|pair| {
            pair[0].eq_ignore_ascii_case("Antigravity.app")
                && pair[1].eq_ignore_ascii_case("Contents")
        })
}

#[cfg(any(not(target_os = "android"), test))]
fn has_exact_flag(tokens: &[String], flag: &str) -> bool {
    tokens.iter().any(|tok| tok.eq_ignore_ascii_case(flag))
}

#[cfg(any(not(target_os = "android"), test))]
fn has_flag_prefix(tokens: &[String], flag_eq: &str) -> bool {
    let low_prefix = flag_eq.to_ascii_lowercase();
    tokens
        .iter()
        .any(|tok| tok.to_ascii_lowercase().starts_with(&low_prefix))
}

#[cfg(any(not(target_os = "android"), test))]
fn has_flag_value_ci(tokens: &[String], flag: &str, expected_val: &str) -> bool {
    for (idx, tok) in tokens.iter().enumerate() {
        if let Some((k, v)) = tok.split_once('=')
            && k.eq_ignore_ascii_case(flag)
            && v.eq_ignore_ascii_case(expected_val)
        {
            return true;
        }
        if tok.eq_ignore_ascii_case(flag)
            && tokens
                .get(idx + 1)
                .is_some_and(|next| next.eq_ignore_ascii_case(expected_val))
        {
            return true;
        }
    }
    false
}

/// 严格确认进程属于 Antigravity Language Server / Hub（禁止仅靠命令行任意子串误命中其他 IDE）。
#[cfg(test)]
pub(crate) fn is_confirmed_antigravity_ls(exe_path: &str, cmd: &str) -> bool {
    let tokens = split_cmdline_tokens(cmd);
    is_confirmed_antigravity_ls_tokens(exe_path, &tokens)
}

/// 严格确认进程属于 Antigravity Language Server / Hub（禁止空可执行路径回退到 `argv[0]` 身份自证）。
#[cfg(any(not(target_os = "android"), test))]
pub(crate) fn is_confirmed_antigravity_ls_tokens(exe_path: &str, tokens: &[String]) -> bool {
    let exe_trimmed = exe_path.trim();
    if exe_trimmed.is_empty() {
        return false;
    }
    let base_exe = binary_base_name(exe_trimmed);
    let product_path_ok = has_antigravity_product_path(exe_trimmed);

    let is_agy_bin = base_exe == "agy";
    let is_ls_bin = is_antigravity_ls_name(&base_exe) && !is_agy_bin;
    let has_app_data_ag = has_flag_value_ci(tokens, "--app_data_dir", "antigravity");

    let has_ls_flags = is_ls_bin
        && (has_exact_flag(tokens, "--standalone")
            || has_exact_flag(tokens, "--subclient_type")
            || has_flag_prefix(tokens, "--subclient_type="))
        && (product_path_ok || has_app_data_ag);

    let has_hub_flags = is_agy_bin
        && (product_path_ok || has_app_data_ag)
        && has_exact_flag(tokens, "--hub")
        && !has_exact_flag(tokens, "--enable_lsp")
        && !has_flag_prefix(tokens, "--enable_lsp=");

    has_ls_flags || has_hub_flags
}

/// 严格确认监听 CDP 调试端口的可执行文件属于按路径组件校验的可信 Antigravity 产品布局（拒绝 UNC/临时/下载目录、深层伪装父目录与非标准 `.app` 布局）（M3）。
#[cfg(not(target_os = "android"))]
pub(crate) fn is_confirmed_antigravity_cdp_binary(exe_path: &str) -> bool {
    let Some(path) = local_cdp_exe_path(exe_path) else {
        return false;
    };
    let comps = path_components_ci(path);
    if comps.len() < 2 {
        return false;
    }
    let base = comps.last().expect("len >= 2");
    let base = base.strip_suffix(".exe").unwrap_or(base);
    let dir_comps = &comps[..comps.len() - 1];
    if let Some(app_idx) = dir_comps.iter().position(|c| c.ends_with(".app")) {
        // 绝不允许外层嵌套任何非 Antigravity `.app`
        if dir_comps[app_idx] != "antigravity.app" {
            return false;
        }
        let tail = &dir_comps[app_idx + 1..];
        return (tail == ["contents", "macos"] && is_cdp_main_exe(base))
            || (tail.len() == 5
                && tail[0] == "contents"
                && tail[1] == "frameworks"
                && tail[2].strip_suffix(".app") == Some(base)
                && ["antigravity helper", "electron helper"]
                    .iter()
                    .any(|helper| {
                        base == *helper
                            || base.strip_prefix(helper).is_some_and(|s| {
                                matches!(s, " (gpu)" | " (renderer)" | " (plugin)")
                            })
                    })
                && tail[3] == "contents"
                && tail[4] == "macos");
    }

    let parent = &dir_comps[dir_comps.len() - 1];
    is_cdp_main_exe(base)
        && (is_antigravity_product_dir_comp(parent)
            || (parent == "bin"
                && dir_comps.len() >= 2
                && is_antigravity_product_dir_comp(&dir_comps[dir_comps.len() - 2])))
}

#[cfg(not(target_os = "android"))]
fn is_cdp_main_exe(base: &str) -> bool {
    matches!(base, "antigravity" | "antigravity ide" | "agy" | "electron")
}

#[cfg(not(target_os = "android"))]
fn local_cdp_exe_path(path: &str) -> Option<&str> {
    if path.trim() != path {
        return None;
    }
    // Win32 canonicalize 常给出 verbatim 磁盘路径；只接收盘符绝对式，
    // 不剥掉 UNC、设备命名空间或盘符相对式的合法性边界。
    let local = path.strip_prefix(r"\\?\").unwrap_or(path);
    let dos_absolute =
        matches!(local.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic());
    let unix_absolute = local.starts_with('/') && !local.contains('\\') && local == path;
    if !(dos_absolute || unix_absolute) || is_untrusted_staging_path(local) {
        return None;
    }
    (!local
        .split(['/', '\\'])
        .any(|part| matches!(part, "." | "..")))
    .then_some(local)
}

#[cfg(not(target_os = "android"))]
fn resolve_cdp_bundle_root(canon: &std::path::Path) -> Option<std::path::PathBuf> {
    let exe_dir = canon.parent()?;
    let comps: Vec<String> = exe_dir
        .iter()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .collect();
    if comps.len() >= 5
        && comps[comps.len() - 1] == "macos"
        && comps[comps.len() - 2] == "contents"
        && comps[comps.len() - 3].ends_with(".app")
        && comps[comps.len() - 4] == "frameworks"
        && comps[comps.len() - 5] == "contents"
    {
        return exe_dir
            .parent()?
            .parent()?
            .parent()?
            .parent()
            .map(std::path::Path::to_path_buf);
    }
    if comps.len() >= 2 && comps[comps.len() - 1] == "macos" && comps[comps.len() - 2] == "contents"
    {
        return exe_dir.parent().map(std::path::Path::to_path_buf);
    }
    if comps.last().is_some_and(|c| c == "bin") {
        return exe_dir.parent().map(std::path::Path::to_path_buf);
    }
    Some(exe_dir.to_path_buf())
}

#[cfg(not(target_os = "android"))]
pub(crate) fn manifest_identifies_antigravity(text: &str) -> bool {
    let Ok(manifest) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    [
        "name",
        "applicationName",
        "nameShort",
        "nameLong",
        "productName",
        "darwinBundleIdentifier",
    ]
    .into_iter()
    .filter_map(|key| manifest.get(key).and_then(Value::as_str))
    .any(|value| {
        is_antigravity_display_name(value) || value.eq_ignore_ascii_case("com.google.antigravity")
    })
}

#[cfg(not(target_os = "android"))]
fn is_antigravity_display_name(name: &str) -> bool {
    ["Antigravity", "Google Antigravity", "Antigravity IDE"]
        .into_iter()
        .any(|known| name.eq_ignore_ascii_case(known))
}

#[cfg(not(target_os = "android"))]
fn has_antigravity_bundle_resources(bundle_root: &std::path::Path) -> std::io::Result<bool> {
    use std::fs::Metadata;
    use std::io::{ErrorKind, Read as _};

    let root = bundle_root.canonicalize()?;
    let metadata_if_present = |p: &std::path::Path| match p.metadata() {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    };
    let is_internal =
        |p: &std::path::Path| -> std::io::Result<bool> { Ok(p.canonicalize()?.starts_with(&root)) };
    let matches_resource =
        |p: &std::path::Path, expected: fn(&Metadata) -> bool| -> std::io::Result<bool> {
            Ok(metadata_if_present(p)?.as_ref().is_some_and(expected) && is_internal(p)?)
        };
    let mut resources = None;
    for name in ["resources", "Resources"] {
        let res = root.join(name);
        if matches_resource(&res.join("app"), Metadata::is_dir)?
            || matches_resource(&res.join("app.asar"), Metadata::is_file)?
        {
            resources = Some(res);
            break;
        }
    }
    let Some(res) = resources else {
        return Ok(false);
    };
    let check_manifest = |manifest: &std::path::Path| -> Result<Option<bool>, std::io::Error> {
        let Some(meta) = metadata_if_present(manifest)? else {
            return Ok(None);
        };
        if !meta.is_file() || !is_internal(manifest)? {
            return Ok(Some(false));
        }
        const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
        let mut content = Vec::new();
        let bytes = std::fs::File::open(manifest)?
            .take(MAX_MANIFEST_BYTES + 1)
            .read_to_end(&mut content)?;
        Ok(Some(
            bytes as u64 <= MAX_MANIFEST_BYTES
                && std::str::from_utf8(&content).is_ok_and(manifest_identifies_antigravity),
        ))
    };
    let app = res.join("app");
    let mut has_product_manifest = false;
    for manifest in [res.join("product.json"), app.join("product.json")] {
        match check_manifest(&manifest)? {
            Some(true) => has_product_manifest = true,
            Some(false) => return Ok(false),
            None => {}
        }
    }
    // 解包布局的 package.json 可用通用构建名，优先使用产品 manifest。
    // 不解包 app.asar；macOS Info.plist（含二进制 plist）由 codesign 核验。
    Ok(has_product_manifest || check_manifest(&app.join("package.json"))? != Some(false))
}

#[cfg(not(target_os = "android"))]
fn verify_cdp_bundle_and_trust_with<F>(
    canon: &std::path::Path,
    trust_verifier: F,
) -> DiscoveryResult<bool>
where
    F: FnOnce(&std::path::Path, &std::path::Path) -> DiscoveryResult<bool>,
{
    let Some(bundle_root) = resolve_cdp_bundle_root(canon) else {
        return Ok(false);
    };
    if !has_antigravity_bundle_resources(&bundle_root).map_err(|_| DiscoveryUnavailable)? {
        return Ok(false);
    }
    trust_verifier(canon, &bundle_root)
}

#[cfg(not(target_os = "android"))]
fn verify_cdp_installation_native(
    canon: &std::path::Path,
    bundle_root: &std::path::Path,
) -> DiscoveryResult<bool> {
    #[cfg(target_os = "windows")]
    {
        let _ = bundle_root;
        desktop::win_native::verify_windows_product(canon)
    }
    #[cfg(target_os = "macos")]
    {
        desktop::macos_native::verify_macos_codesign_and_ownership(canon, bundle_root)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        desktop::verify_linux_install_trust(canon, bundle_root)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", unix)))]
    {
        let _ = (canon, bundle_root);
        Ok(false)
    }
}

#[cfg(all(test, not(target_os = "android")))]
mod native_trust_contracts {
    use super::*;

    struct FixtureDir(std::path::PathBuf);

    impl FixtureDir {
        fn new() -> Self {
            static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("qt-native-trust-{}-{seq}", std::process::id()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for FixtureDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn cdp_layout_is_component_based_and_local() {
        for accepted in [
            r"C:\Users\fixture\AppData\Local\Programs\Antigravity\Antigravity.exe",
            r"\\?\C:\Program Files\Antigravity\Antigravity.exe",
            "/Applications/Antigravity.app/Contents/MacOS/Electron",
            "/Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper (Renderer).app/Contents/MacOS/Antigravity Helper (Renderer)",
            "/opt/Antigravity/bin/antigravity",
        ] {
            assert!(is_confirmed_antigravity_cdp_binary(accepted), "{accepted}");
        }
        for rejected in [
            "Antigravity/antigravity",
            "C:Antigravity/antigravity.exe",
            "/opt/Antigravity/../Antigravity/antigravity",
            "/opt/Antigravity/nested/antigravity",
            "/opt/Antigravity/antigravity ",
            "/Applications/Other.app/Contents/Applications/Antigravity.app/Contents/MacOS/Antigravity",
            "/Applications/Antigravity.app/Contents/MacOS/extra/Antigravity",
            r"\\?\UNC\server\share\Antigravity\Antigravity.exe",
        ] {
            assert!(!is_confirmed_antigravity_cdp_binary(rejected), "{rejected}");
        }
    }

    #[test]
    fn manifest_matches_product_fields_not_unrelated_text() {
        assert!(manifest_identifies_antigravity(
            r#"{"applicationName":"antigravity","nameLong":"Antigravity"}"#
        ));
        assert!(manifest_identifies_antigravity(
            r#"{"name":"antigravity","description":"Desktop IDE"}"#
        ));
        for rejected in [
            r#"{"name":"other","description":"antigravity support"}"#,
            r#"{"name":"antigravity-helper-lookalike"}"#,
            "not json: antigravity",
        ] {
            assert!(!manifest_identifies_antigravity(rejected), "{rejected}");
        }
    }

    #[test]
    fn unreadable_listener_image_does_not_count_as_rejected_product() {
        let vanished = format!(
            "/quotatray-missing-image-fixture-{}/Antigravity/electron",
            std::process::id()
        );
        assert!(is_confirmed_antigravity_cdp_binary(&vanished));
        assert!(!std::path::Path::new(&vanished).try_exists().unwrap());
        let result =
            checked_cdp_process_instance(999, Some(vanished), verify_cdp_exe_on_disk, || {
                panic!("未核验的映像不能形成进程身份")
            });
        assert!(result.is_err(), "无法读取已找到的映像不是明确拒绝");
    }

    #[test]
    fn non_electron_needs_bundle_resources_and_native_trust() {
        let fixture = FixtureDir::new();
        let bundle = fixture.0.join("Antigravity");
        let resources = bundle.join("resources");
        let exe = bundle.join("Antigravity.exe");
        std::fs::create_dir_all(&resources).unwrap();
        std::fs::write(&exe, b"test only").unwrap();
        assert!(
            !verify_cdp_bundle_and_trust_with(&exe, |_, _| {
                panic!("unexpected trust probe without bundle resources")
            })
            .unwrap()
        );

        std::fs::write(resources.join("app.asar"), b"fixture marker").unwrap();
        assert!(!verify_cdp_bundle_and_trust_with(&exe, |_, _| Ok(false)).unwrap());
        assert!(
            verify_cdp_bundle_and_trust_with(&exe, |image, root| {
                Ok(image == exe && root == bundle)
            })
            .unwrap()
        );

        let product = resources.join("product.json");
        std::fs::write(
            &product,
            br#"{"nameShort":"other","description":"antigravity"}"#,
        )
        .unwrap();
        assert!(
            !verify_cdp_bundle_and_trust_with(&exe, |_, _| {
                panic!("unexpected trust probe for an unrelated product")
            })
            .unwrap()
        );
        std::fs::write(product, br#"{"nameShort":"Antigravity"}"#).unwrap();
        assert!(verify_cdp_bundle_and_trust_with(&exe, |_, _| Ok(true)).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn posix_bundle_ownership_rejects_shared_write_and_other_owner() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let fixture = FixtureDir::new();
        let dir = fixture.0.join("Antigravity");
        let exe = dir.join("Antigravity");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(&exe, b"test only").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let uid = std::fs::metadata(&exe).unwrap().uid();
        assert!(desktop::posix_install_ownership(&exe, &dir, |owner| owner == uid).unwrap());
        assert!(!desktop::posix_install_ownership(&exe, &dir, |owner| owner != uid).unwrap());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(!desktop::posix_install_ownership(&exe, &dir, |owner| owner == uid).unwrap());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_argv_uses_the_native_abi() {
        for (cmd, expected) in [
            ("  app.exe\t--flag", vec!["", "app.exe", "--flag"]),
            ("app.exe\tword\u{a0}word", vec!["app.exe", "word\u{a0}word"]),
            (
                r#""C:\Program Files\Antigravity\app.exe" "" "a\"b" --tail"#,
                vec![
                    r"C:\Program Files\Antigravity\app.exe",
                    "",
                    r#"a"b"#,
                    "--tail",
                ],
            ),
        ] {
            let native = desktop::win_native::split_cmdline_tokens_win32(cmd).unwrap();
            assert_eq!(native, expected);
            assert_eq!(split_cmdline_tokens(cmd), native);
        }
        assert!(split_cmdline_tokens("").is_empty());
        assert!(split_cmdline_tokens("app.exe\0--irrelevant").is_empty());
    }
}

/// 运行期按真实磁盘路径核验产品目录、资源及平台特有的安装条件。
/// Windows 核对映像内产品名，不要求 EXE 签名。
#[cfg(not(target_os = "android"))]
fn verify_cdp_exe_on_disk(exe_path: &str) -> DiscoveryResult<bool> {
    // 先排除远程/设备路径再接触磁盘，仍按真实路径验证安装布局。
    if local_cdp_exe_path(exe_path).is_none() {
        return Ok(false);
    }
    // 此路径已由监听进程报告，消失或无法读取意味着本轮没有核验结论。
    let canon = std::fs::canonicalize(exe_path).map_err(|_| DiscoveryUnavailable)?;
    if !is_confirmed_antigravity_cdp_binary(&canon.to_string_lossy()) {
        return Ok(false);
    }
    verify_cdp_bundle_and_trust_with(&canon, verify_cdp_installation_native)
}

/// 严格按 PID + 确认过的回环监听端口匹配 LS 端点；端口归属未知时绝不发送 `--csrf_token`。
#[cfg(any(not(target_os = "android"), test))]
pub(crate) fn select_ls_endpoint(
    log_ports: &[u16],
    processes: &[DiscoveredProcess],
) -> Option<LsEndpoint> {
    let parsed: Vec<(&DiscoveredProcess, Vec<String>)> = processes
        .iter()
        .filter_map(|p| {
            let tokens = p.tokens();
            if is_confirmed_antigravity_ls_tokens(&p.exe_path, &tokens)
                && !p.ports.is_empty()
                && extract_csrf_token_tokens(&tokens).is_some()
            {
                Some((p, tokens))
            } else {
                None
            }
        })
        .collect();
    if parsed.is_empty() {
        return None;
    }

    // 1) 显式 --hub-port（IDE 2.6+ agy --hub），必须由该 PID 实际监听此端口
    for (proc, tokens) in &parsed {
        let hub_port = proc.hub_port.or_else(|| extract_hub_port_tokens(tokens));
        if let Some(hp) = hub_port
            && let Some(listen) = proc.ports.iter().find(|ep| ep.port == hp)
            && let Some(csrf) = extract_csrf_token_tokens(tokens)
        {
            return Some(LsEndpoint {
                port: hp,
                host: listen.host.clone(),
                csrf_token: csrf,
                pid: proc.pid,
            });
        }
    }

    // 2) 单实例快速路径：必须是“该 PID 正在监听的回环端口”与“日志端口”交集
    if parsed.len() == 1 {
        let (proc, tokens) = &parsed[0];
        if let Some(csrf) = extract_csrf_token_tokens(tokens) {
            for &port in log_ports {
                if let Some(listen) = proc.ports.iter().find(|ep| ep.port == port) {
                    return Some(LsEndpoint {
                        port,
                        host: listen.host.clone(),
                        csrf_token: csrf,
                        pid: proc.pid,
                    });
                }
            }
        }
    }

    // 3) 多实例回退：匹配唯一持有最近 HTTP 日志端口的已核实进程
    for &port in log_ports {
        let owners: Vec<(&DiscoveredProcess, &Vec<String>, &ListenEndpoint)> = parsed
            .iter()
            .filter_map(|(p, tokens)| {
                p.ports
                    .iter()
                    .find(|ep| ep.port == port)
                    .map(|ep| (*p, tokens, ep))
            })
            .collect();
        if owners.len() == 1
            && let Some(csrf) = extract_csrf_token_tokens(owners[0].1)
        {
            return Some(LsEndpoint {
                port,
                host: owners[0].2.host.clone(),
                csrf_token: csrf,
                pid: owners[0].0.pid,
            });
        }
    }

    None
}

/// 合并 `DevToolsActivePort`（强制浏览器实例绑定）与环境变量显式端口；
/// 同端口已有端口文件指纹时，绝不用无指纹的手填候选绕过实例校验。
#[cfg(any(not(target_os = "android"), test))]
pub(crate) fn merge_cdp_candidates(
    file_entries: Vec<(u16, String)>,
    env_ports: Vec<u16>,
) -> Vec<CdpCandidate> {
    let mut out: Vec<CdpCandidate> = Vec::new();
    for (port, ws_path) in file_entries {
        let duplicate = out
            .iter()
            .any(|c| c.port == port && c.browser_ws_path.as_deref() == Some(ws_path.as_str()));
        if !duplicate {
            out.push(CdpCandidate {
                port,
                browser_ws_path: Some(ws_path),
                explicit: false,
            });
        }
    }
    for port in env_ports {
        if port > 0 && !out.iter().any(|c| c.port == port) {
            out.push(CdpCandidate {
                port,
                browser_ws_path: None,
                explicit: true,
            });
        }
    }
    out
}

/// 解析 Electron `DevToolsActivePort` 文件首行端口与第二行浏览器 WS 路径；缺合法实例 ID 时拒绝。
#[cfg(any(not(target_os = "android"), test))]
pub(crate) fn parse_devtools_active_port_info(content: &str) -> Option<(u16, String)> {
    let mut lines = content.lines();
    let first = lines.next()?.trim();
    let port = first.parse::<u16>().ok().filter(|&p| p > 0)?;
    let second = lines.next()?.trim();
    let suffix = second.strip_prefix("/devtools/browser/")?;
    if suffix.is_empty() || suffix.contains('/') || suffix.chars().any(char::is_whitespace) {
        return None;
    }
    Some((port, second.to_string()))
}

#[cfg(test)]
pub(crate) fn is_eligible_cdp_target(
    target: &Value,
    expected_port: Option<u16>,
    expected_host: Option<&str>,
) -> bool {
    // 纯 URL 核验只能认可旧工作台；Hub 还必须由原生层核对监听进程。
    cdp_target_scope(target, expected_port, expected_host) == Some(CdpPageScope::Workbench)
}

/// 分类候选页面；其 WebSocket 必须与已核验调试端口、地址族及页面 ID 完全对应。
fn cdp_target_scope(
    target: &Value,
    expected_port: Option<u16>,
    expected_host: Option<&str>,
) -> Option<CdpPageScope> {
    if target.get("type").and_then(Value::as_str) != Some("page") {
        return None;
    }
    let id = target
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('/') && !s.chars().any(char::is_whitespace))?;
    let ws_url = target.get("webSocketDebuggerUrl").and_then(Value::as_str)?;
    let ws_parsed = url::Url::parse(ws_url.trim()).ok()?;
    if ws_parsed.scheme() != "ws" || ws_parsed.query().is_some() || ws_parsed.fragment().is_some() {
        return None;
    }
    let ws_norm_host = ws_parsed.host_str().and_then(normalize_loopback_ip)?;
    let ws_port = ws_parsed.port()?;
    if expected_host.is_some_and(|host| host != ws_norm_host)
        || expected_port.is_some_and(|port| port != ws_port)
    {
        return None;
    }
    let expected_ws_path = format!("/devtools/page/{id}");
    if ws_parsed.path() != expected_ws_path {
        return None;
    }

    let url = target
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let title = target
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let low_title = title.to_ascii_lowercase();
    if low_title == "untitled" || low_title == "launchpad" {
        return None;
    }
    if is_eligible_cdp_target_url(url) {
        Some(CdpPageScope::Workbench)
    } else if cfg!(any(target_os = "windows", test)) {
        windows_hub_scope(url)
    } else {
        None
    }
}

/// Windows Hub 兼容 HTTP（2.40.0）与 HTTPS；从首页进入工作区时允许切换路由，但不能换源。
fn windows_hub_scope(raw_url: &str) -> Option<CdpPageScope> {
    let url = url::Url::parse(raw_url.trim()).ok()?;
    let https = match url.scheme() {
        "http" => false,
        "https" => true,
        _ => return None,
    };
    if url.host_str() != Some("127.0.0.1") || !url.username().is_empty() || url.password().is_some()
    {
        return None;
    }
    let port = url.port().filter(|&port| port > 0)?;
    Some(CdpPageScope::WindowsHub { port, https })
}

/// 校验 CDP 页面目标与 `Page.getFrameTree` 主框架 URL 是否命中受信任的 Antigravity 工作台入口（#4/#5）。
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(crate) fn is_eligible_cdp_target_url(raw_url: &str) -> bool {
    let url = raw_url.trim();
    if url.is_empty() {
        return false;
    }
    let low_url = url.to_ascii_lowercase();
    for blocked in [
        "devtools://",
        "data:",
        "about:",
        "chrome:",
        "chrome-extension:",
        "edge:",
        "blob:",
        "plugin:",
    ] {
        if low_url.starts_with(blocked) {
            return false;
        }
    }
    for aux in [
        "/launchpad",
        "/devtools",
        "/worker",
        "/background",
        "/offscreen",
        "/notification",
    ] {
        if low_url.contains(aux) {
            return false;
        }
    }

    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let scheme = parsed.scheme();
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();
    let is_workbench_entry = path == "/workbench.html"
        || path == "/workbench-jetski.html"
        || path.ends_with("/vs/code/electron-browser/workbench/workbench.html")
        || path.ends_with("/vs/code/electron-browser/workbench/workbench-jetski.html");
    match scheme {
        "vscode-file" => host == "vscode-app" && is_workbench_entry,
        "app" => host == "antigravity" && (is_workbench_entry || path == "/index.html"),
        // file:// 入口必须明确处于 Antigravity 产品目录内，不再对泛化 /resources/app/ 放行（#5）
        "file" => {
            (path.contains("/antigravity/") || path.contains("/antigravity.app/"))
                && is_workbench_entry
        }
        _ => false,
    }
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let idx = start + rel;
        let end = idx + needle.len();
        let prev_ok = idx == 0
            || !haystack[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        let next_ok = end == haystack.len()
            || !haystack[end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        if prev_ok && next_ok {
            return true;
        }
        start = end;
    }
    false
}

/// 解析 `/json/list` JSON 数组并按优先级排序（workbench / app 页面优先，且强制端口与回环地址族一致）。
pub(crate) fn parse_cdp_targets(
    raw: &Value,
    expected_port: u16,
    expected_host: &str,
) -> Vec<CdpTarget> {
    let Some(arr) = raw.as_array() else {
        return Vec::new();
    };
    let mut targets: Vec<CdpTarget> = arr
        .iter()
        .filter_map(|t| {
            let page = cdp_target_scope(t, Some(expected_port), Some(expected_host))?;
            let ws_url = t.get("webSocketDebuggerUrl")?.as_str()?.trim().to_string();
            let url = t.get("url")?.as_str()?.trim().to_string();
            let title = t
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let id = t
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            Some(CdpTarget {
                id,
                url,
                title,
                ws_url,
                page,
            })
        })
        .collect();
    targets.sort_by_key(|t| {
        let low = t.url.to_ascii_lowercase();
        if low.contains("workbench") {
            0
        } else if low.starts_with("vscode-file://") || low.starts_with("app://") {
            1
        } else {
            2
        }
    });
    targets
}

fn window_rank(win_key: &str) -> u8 {
    match win_key {
        "5h" => 0,
        "weekly" => 1,
        _ => 2,
    }
}

fn window_display_token(win_key: &str) -> &str {
    match win_key {
        "weekly" => "week",
        other => other,
    }
}

/// 同名池只改变展示标签；按池 ID 排序编号，避免上游重排时交换标签。
/// 历史键和告警身份始终由原池 ID 与窗口决定。
fn duplicate_pool_labels<'a>(
    pools: impl Iterator<Item = (&'a str, &'a str)>,
) -> HashMap<String, String> {
    let mut by_name = std::collections::BTreeMap::<&str, Vec<&str>>::new();
    for (id, name) in pools {
        by_name.entry(name).or_default().push(id);
    }
    let mut labels = HashMap::new();
    let mut used_labels: std::collections::HashSet<String> =
        by_name.keys().map(|name| (*name).to_owned()).collect();
    for (name, mut ids) in by_name {
        if ids.len() > 1 {
            ids.sort_unstable();
            let mut next = 1;
            for id in ids {
                loop {
                    let label = format!("{name} ({next})");
                    next += 1;
                    if used_labels.insert(label.clone()) {
                        labels.insert(id.to_owned(), label);
                        break;
                    }
                }
            }
        }
    }
    labels
}

fn build_usage_row(
    pool_id: &str,
    pool_name: &str,
    win_key: &str,
    frac: f64,
    reset_at: Option<i64>,
    saw_incomplete: bool,
) -> UsageData {
    let win_token = window_display_token(win_key);
    let remaining_pct = ((frac * 10_000.0).round() / 100.0).clamp(0.0, 100.0);
    let used_pct = (((100.0 - remaining_pct) * 100.0).round() / 100.0).clamp(0.0, 100.0);
    let ephemeral_identity = pool_id.starts_with("anon-");
    let mut extra = if ephemeral_identity {
        // 无稳定身份的匿名池允许在界面/托盘实时展示，但通过 UsageData.ephemeral_identity 禁止写入持久历史或告警跟踪（M6/M9）
        json!({
            "pool_id": pool_id,
            "pool_name": pool_name,
            "window": win_key,
        })
    } else {
        json!({
            "pool_id": pool_id,
            "pool_name": pool_name,
            "window": win_key,
            "window_key_contract": "quota-core/v1",
            "window_key": format!("Antigravity::{pool_id}::{win_token}"),
        })
    };
    if saw_incomplete && let Some(obj) = extra.as_object_mut() {
        obj.insert("incomplete".into(), json!(true));
    }
    // 与 claude/codex/zhipu 等 `%` 窗口一致：不设置 `remaining`（避免「金额」偏好误认百分比）
    UsageData {
        plan_name: Some(format!("Antigravity（{pool_name} · {win_token}）")),
        total: Some(100.0),
        used: Some(used_pct),
        remaining: None,
        unit: Some("%".into()),
        reset_at,
        extra: Some(extra),
        ephemeral_identity: ephemeral_identity.then_some(true),
        ..Default::default()
    }
}

fn normalize_disabled_list(mut items: Vec<String>) -> Vec<String> {
    items.sort();
    items.dedup();
    items
}

fn attach_disabled_metadata(
    rows: &mut [UsageData],
    disabled_pool_ids: &[String],
    disabled_window_keys: &[String],
) {
    if disabled_pool_ids.is_empty() && disabled_window_keys.is_empty() {
        return;
    }
    let pools = normalize_disabled_list(disabled_pool_ids.to_vec());
    let windows = normalize_disabled_list(disabled_window_keys.to_vec());
    for row in rows {
        let extra = row.extra.get_or_insert_with(|| json!({}));
        if let Some(obj) = extra.as_object_mut() {
            if !pools.is_empty() {
                obj.insert("disabled_pool_ids".into(), json!(pools));
            }
            if !windows.is_empty() {
                obj.insert("disabled_window_keys".into(), json!(windows));
            }
        }
    }
}

fn build_disabled_sentinel_row(
    disabled_pool_ids: &[String],
    disabled_window_keys: &[String],
    saw_incomplete: bool,
) -> UsageData {
    let mut rows = vec![UsageData {
        plan_name: Some("Antigravity".into()),
        is_valid: Some(false),
        invalid_message: Some("额度窗口已停用".into()),
        extra: Some(json!({ "disabled_only": true })),
        ..Default::default()
    }];
    attach_disabled_metadata(&mut rows, disabled_pool_ids, disabled_window_keys);
    if saw_incomplete && let Some(obj) = rows[0].extra.as_mut().and_then(Value::as_object_mut) {
        obj.insert("incomplete".into(), json!(true));
    }
    rows.into_iter().next().expect("single sentinel row")
}

fn first_non_empty_str<'a>(obj: &'a serde_json::Map<String, Value>, keys: &[&str]) -> &'a str {
    keys.iter()
        .find_map(|k| {
            obj.get(*k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("")
}

fn first_non_null<'a>(obj: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .find_map(|k| obj.get(*k).filter(|v| !v.is_null()))
}

/// 解析 `RetrieveUserQuotaSummary` 响应 → `Vec<UsageData>`。
pub(crate) fn parse_quota_summary(payload: &Value) -> Result<Vec<UsageData>, QueryError> {
    let root = payload
        .get("response")
        .filter(|v| v.is_object())
        .unwrap_or(payload);

    struct GroupCandidate<'a> {
        has_explicit: bool,
        raw_group_id: String,
        display_name: String,
        anon_tag: Option<String>,
        buckets: Vec<&'a Value>,
    }

    let mut groups: Vec<GroupCandidate<'_>> = Vec::new();
    let mut saw_incomplete = false;
    let mut saw_disabled = false;
    let mut disabled_pool_ids_raw: Vec<String> = Vec::new();
    let mut disabled_window_keys_raw: Vec<String> = Vec::new();

    if let Some(arr) = root.get("groups").and_then(Value::as_array)
        && !arr.is_empty()
    {
        let mut anon_idx = 0usize;
        for g in arr {
            let Some(obj) = g.as_object() else {
                saw_incomplete = true;
                continue;
            };
            let group_disabled = obj.get("disabled").and_then(Value::as_bool) == Some(true);
            let group_id = first_non_empty_str(obj, &["groupId", "id", "poolId"]).to_string();
            let name = first_non_empty_str(obj, &["displayName"]).to_string();
            let raw_buckets = obj.get("buckets").and_then(Value::as_array);
            let buckets: Vec<&Value> = raw_buckets
                .map(|arr| arr.iter().filter(|x| x.is_object()).collect())
                .unwrap_or_default();
            let tech_ids: Vec<&str> = buckets
                .iter()
                .filter_map(|b| b.get("bucketId").and_then(Value::as_str))
                .collect();
            let has_explicit = !group_id.is_empty();
            let has_tech_stem = tech_ids
                .iter()
                .map(|s| strip_window_suffix(s).trim())
                .any(|s| !s.is_empty());
            if group_disabled {
                saw_disabled = true;
                if has_explicit || has_tech_stem {
                    let pool_id = classify_pool(&group_id, &tech_ids, &name, None).0;
                    disabled_pool_ids_raw.push(pool_id);
                }
                continue;
            }
            if raw_buckets.is_some_and(|raw| raw.len() != buckets.len()) {
                saw_incomplete = true;
            }
            let anon_tag = if !has_explicit && !has_tech_stem {
                let tag = format!("anon-{anon_idx}");
                anon_idx += 1;
                Some(tag)
            } else {
                None
            };
            if raw_buckets.is_none() || buckets.is_empty() {
                saw_incomplete = true;
                continue;
            }
            groups.push(GroupCandidate {
                has_explicit,
                raw_group_id: group_id,
                display_name: name,
                anon_tag,
                buckets,
            });
        }
    } else if let Some(arr) = root.get("buckets").and_then(Value::as_array) {
        let mut by_family: Vec<GroupCandidate<'_>> = Vec::new();
        let mut anon_idx = 0usize;
        for b in arr {
            let Some(b_obj) = b.as_object() else {
                saw_incomplete = true;
                continue;
            };
            let explicit_bid_str = first_non_empty_str(b_obj, &["groupId", "poolId"]);
            let explicit_bid_group =
                (!explicit_bid_str.is_empty()).then(|| explicit_bid_str.to_string());
            let bid = first_non_empty_str(b_obj, &["bucketId"]);
            let stem = strip_window_suffix(bid).trim();
            if b.get("disabled").and_then(Value::as_bool) == Some(true) {
                saw_disabled = true;
                if explicit_bid_group.is_none() && stem.is_empty() {
                    continue;
                }
            }
            let is_explicit = explicit_bid_group.is_some();
            let (raw_key, anon_tag) = if let Some(g) = explicit_bid_group {
                (format!("exp-{}", stable_pool_id_from_raw(&g)), Some(g))
            } else if !stem.is_empty() {
                let inferred_key = if let Some((canon_id, _, _)) = infer_brand(stem) {
                    format!("inferred-{canon_id}")
                } else {
                    format!("inferred-stem-{}", stable_pool_id_from_raw(stem))
                };
                (inferred_key, None)
            } else {
                let tag = format!("anon-{anon_idx}");
                anon_idx += 1;
                (tag.clone(), Some(tag))
            };
            let display = first_non_empty_str(b_obj, &["displayName"]).to_string();
            let stored_group_id = if is_explicit {
                anon_tag.clone().unwrap_or_default()
            } else {
                raw_key.clone()
            };
            let stored_anon_tag = if is_explicit { None } else { anon_tag };
            if let Some(entry) = by_family
                .iter_mut()
                .find(|g| g.has_explicit == is_explicit && g.raw_group_id == stored_group_id)
            {
                entry.buckets.push(b);
                if entry.display_name.is_empty() && !display.is_empty() {
                    entry.display_name = display;
                }
            } else {
                by_family.push(GroupCandidate {
                    has_explicit: is_explicit,
                    raw_group_id: stored_group_id,
                    display_name: display,
                    anon_tag: stored_anon_tag,
                    buckets: vec![b],
                });
            }
        }
        groups = by_family;
    }

    struct ParsedPool {
        pool_id: String,
        pool_name: String,
        rank: usize,
        windows: Vec<(String, f64, Option<i64>)>,
    }

    let mut pools: Vec<ParsedPool> = Vec::new();
    for cand in groups {
        let has_enabled_bucket = cand
            .buckets
            .iter()
            .any(|b| b.get("disabled").and_then(Value::as_bool) != Some(true));

        let tech_ids: Vec<&str> = cand
            .buckets
            .iter()
            .filter_map(|b| b.get("bucketId").and_then(Value::as_str))
            .collect();
        let explicit_id_arg = if cand.has_explicit {
            cand.raw_group_id.as_str()
        } else {
            ""
        };
        let (pool_id, pool_name, rank) = classify_pool(
            explicit_id_arg,
            &tech_ids,
            &cand.display_name,
            cand.anon_tag.as_deref(),
        );

        let mut windows_map: HashMap<String, (f64, Option<i64>)> = HashMap::new();
        for b in &cand.buckets {
            if b.get("disabled").and_then(Value::as_bool) == Some(true) {
                saw_disabled = true;
                if !pool_id.starts_with("anon-")
                    && let Some(win_key) = bucket_window(b)
                {
                    disabled_window_keys_raw.push(format!(
                        "Antigravity::{pool_id}::{}",
                        window_display_token(&win_key)
                    ));
                }
                continue;
            }
            let Some(win_key) = bucket_window(b) else {
                saw_incomplete = true;
                continue;
            };
            let Some(frac) = extract_remaining_fraction(b) else {
                saw_incomplete = true;
                continue;
            };
            let reset_at = parse_reset_time(b.get("resetTime"));
            let replace = windows_map
                .get(&win_key)
                .is_none_or(|(prev_frac, _)| frac < *prev_frac);
            if replace {
                windows_map.insert(win_key, (frac, reset_at));
            }
        }

        if windows_map.is_empty() {
            if has_enabled_bucket {
                saw_incomplete = true;
            }
            continue;
        }

        let mut windows: Vec<(String, f64, Option<i64>)> = windows_map
            .into_iter()
            .map(|(k, (frac, reset))| (k, frac, reset))
            .collect();

        if let Some(existing) = pools.iter_mut().find(|p| p.pool_id == pool_id) {
            for (win_key, frac, reset_at) in windows {
                if let Some(slot) = existing.windows.iter_mut().find(|w| w.0 == win_key) {
                    if frac < slot.1 {
                        *slot = (win_key, frac, reset_at);
                    }
                } else {
                    existing.windows.push((win_key, frac, reset_at));
                }
            }
        } else {
            windows.sort_by(|a, b| {
                window_rank(&a.0)
                    .cmp(&window_rank(&b.0))
                    .then_with(|| a.0.cmp(&b.0))
            });
            pools.push(ParsedPool {
                pool_id,
                pool_name,
                rank,
                windows,
            });
        }
    }

    let disabled_pool_ids = disabled_pool_ids_raw;
    let disabled_window_keys = disabled_window_keys_raw;

    for pool in &mut pools {
        pool.windows.sort_by(|a, b| {
            window_rank(&a.0)
                .cmp(&window_rank(&b.0))
                .then_with(|| a.0.cmp(&b.0))
        });
    }
    pools.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.pool_id.cmp(&b.pool_id)));
    let duplicate_labels = duplicate_pool_labels(
        pools
            .iter()
            .map(|p| (p.pool_id.as_str(), p.pool_name.as_str())),
    );

    let mut rows = Vec::new();
    for pool in pools {
        let label = duplicate_labels
            .get(&pool.pool_id)
            .unwrap_or(&pool.pool_name);
        for (win_key, frac, reset_at) in pool.windows {
            rows.push(build_usage_row(
                &pool.pool_id,
                label,
                &win_key,
                frac,
                reset_at,
                saw_incomplete,
            ));
        }
    }

    if rows.is_empty() {
        if saw_disabled || !disabled_pool_ids.is_empty() || !disabled_window_keys.is_empty() {
            return Ok(vec![build_disabled_sentinel_row(
                &disabled_pool_ids,
                &disabled_window_keys,
                saw_incomplete,
            )]);
        }
        return Err(parse_error("Antigravity", "可用额度窗口（groups/buckets）"));
    }
    attach_disabled_metadata(&mut rows, &disabled_pool_ids, &disabled_window_keys);
    Ok(rows)
}

/// 兜底回退：`GetUserStatus` 中的 `clientModelConfigs[].quotaInfo` → `Vec<UsageData>`。
pub(crate) fn parse_user_status_fallback(payload: &Value) -> Result<Vec<UsageData>, QueryError> {
    let configs = payload
        .get("userStatus")
        .filter(|v| v.is_object())
        .or_else(|| {
            payload
                .pointer("/response/userStatus")
                .filter(|v| v.is_object())
        })
        .and_then(|v| v.get("cascadeModelConfigData"))
        .and_then(|v| v.get("clientModelConfigs"))
        .and_then(Value::as_array)
        .ok_or_else(|| parse_error("Antigravity", "clientModelConfigs"))?;

    struct Agg {
        pool_id: String,
        pool_name: String,
        rank: usize,
        buckets: HashMap<String, (f64, Option<Value>)>,
    }
    let mut by_pool: Vec<Agg> = Vec::new();
    let mut saw_incomplete = false;
    let mut saw_disabled = false;
    let mut disabled_window_keys: Vec<String> = Vec::new();
    let mut anon_idx = 0usize;

    for cfg in configs {
        let Some(cfg_obj) = cfg.as_object() else {
            continue;
        };
        let Some(qi_obj) = cfg_obj.get("quotaInfo").and_then(Value::as_object) else {
            continue;
        };
        let qi = &cfg_obj["quotaInfo"];
        let label = first_non_empty_str(cfg_obj, &["label", "displayName"]);
        let explicit_group_id = first_non_empty_str(cfg_obj, &["groupId", "poolId"]);
        let moa = cfg_obj.get("modelOrAlias").and_then(Value::as_object);
        let model_choice = moa
            .and_then(|m| m.get("choice"))
            .filter(|c| c.get("case").and_then(Value::as_str) == Some("model"))
            .and_then(|c| c.get("value"));
        let model_id = [
            moa.map_or("", |m| first_non_empty_str(m, &["model"])),
            model_choice
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default(),
            first_non_empty_str(cfg_obj, &["model", "modelId"]),
        ]
        .into_iter()
        .find(|id| !id.is_empty())
        .map(Cow::Borrowed)
        .or_else(|| {
            model_choice
                .and_then(Value::as_u64)
                .map(|n| Cow::Owned(format!("model-enum-{n}")))
        });
        let model_id = model_id.as_deref();
        let tech_slice = model_id.as_slice();
        let is_disabled = qi_obj.get("disabled").and_then(Value::as_bool) == Some(true);
        let has_stable_src = !explicit_group_id.is_empty() || !tech_slice.is_empty();
        if is_disabled {
            saw_disabled = true;
            if !has_stable_src {
                continue;
            }
        }
        let anon_tag = if !has_stable_src {
            let tag = format!("anon-{anon_idx}");
            anon_idx += 1;
            Some(tag)
        } else {
            None
        };
        let (pool_id, pool_name, rank) =
            classify_pool(explicit_group_id, tech_slice, label, anon_tag.as_deref());

        let parsed_win = match qi_obj.get("window") {
            None | Some(Value::Null) => Some("5h".to_string()),
            Some(Value::String(w)) => normalize_window(w),
            Some(_) => None,
        };
        if is_disabled {
            if !pool_id.starts_with("anon-")
                && let Some(win_key) = parsed_win
            {
                disabled_window_keys.push(format!(
                    "Antigravity::{pool_id}::{}",
                    window_display_token(&win_key)
                ));
            }
            continue;
        }
        let Some(frac) = extract_remaining_fraction(qi) else {
            saw_incomplete = true;
            continue;
        };
        let Some(win_key) = parsed_win else {
            saw_incomplete = true;
            continue;
        };
        let reset = first_non_null(qi_obj, &["resetTime", "resetAt"]).cloned();

        let agg = if let Some(existing) = by_pool.iter_mut().find(|a| a.pool_id == pool_id) {
            existing
        } else {
            by_pool.push(Agg {
                pool_id: pool_id.clone(),
                pool_name,
                rank,
                buckets: HashMap::new(),
            });
            by_pool.last_mut().expect("just pushed")
        };

        let replace = agg
            .buckets
            .get(&win_key)
            .is_none_or(|(prev, _)| frac < *prev);
        if replace {
            agg.buckets.insert(win_key, (frac, reset));
        }
    }

    if by_pool.is_empty() {
        if saw_disabled || !disabled_window_keys.is_empty() {
            return Ok(vec![build_disabled_sentinel_row(
                &[],
                &disabled_window_keys,
                saw_incomplete,
            )]);
        }
        return Err(parse_error("Antigravity", "quotaInfo 额度信息"));
    }

    by_pool.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.pool_id.cmp(&b.pool_id)));
    let duplicate_labels = duplicate_pool_labels(
        by_pool
            .iter()
            .map(|p| (p.pool_id.as_str(), p.pool_name.as_str())),
    );

    let mut rows = Vec::new();
    for agg in by_pool {
        let label = duplicate_labels.get(&agg.pool_id).unwrap_or(&agg.pool_name);
        let mut entries: Vec<(String, f64, Option<Value>)> = agg
            .buckets
            .into_iter()
            .map(|(w, (f, r))| (w, f, r))
            .collect();
        entries.sort_by(|a, b| {
            window_rank(&a.0)
                .cmp(&window_rank(&b.0))
                .then_with(|| a.0.cmp(&b.0))
        });
        for (win_key, frac, reset_val) in entries {
            rows.push(build_usage_row(
                &agg.pool_id,
                label,
                &win_key,
                frac,
                parse_reset_time(reset_val.as_ref()),
                saw_incomplete,
            ));
        }
    }
    attach_disabled_metadata(&mut rows, &[], &disabled_window_keys);
    Ok(rows)
}

fn infer_brand(hint: &str) -> Option<(&'static str, &'static str, usize)> {
    let low = hint.to_ascii_lowercase();
    if contains_word(&low, "claude")
        || contains_word(&low, "anthropic")
        || contains_word(&low, "sonnet")
        || contains_word(&low, "opus")
        || contains_word(&low, "haiku")
        || contains_word(&low, "gpt")
        || contains_word(&low, "openai")
        || contains_word(&low, "o1")
        || contains_word(&low, "o3")
        || contains_word(&low, "o4")
        || contains_word(&low, "3p")
    {
        return Some(("claude", "Claude / GPT", 1));
    }
    if contains_word(&low, "gemini")
        || contains_word(&low, "google")
        || contains_word(&low, "neon")
        || contains_word(&low, "hydrogen")
        || contains_word(&low, "carbon")
        || contains_word(&low, "argon")
        || contains_word(&low, "orchestrator")
    {
        return Some(("gemini", "Gemini", 0));
    }
    None
}

/// 无歧义双射编码：保留 `[a-z0-9-]` 原样，其余 UTF-8 字节统一编码为 `_{b:02x}`（任意长度均保证数学双射、零哈希碰撞）（M6/L4）。
fn stable_pool_id_from_raw(raw: &str) -> String {
    let mut encoded = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-') {
            encoded.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "_{b:02x}");
        }
    }
    encoded
}

/// 互斥且不随同轮数据变化的池身份命名空间（`exp-` / `inferred-` / `inferred-stem-` / `anon-`），
/// 同时用于活跃窗口与停用窗口键生成，避免同轮出现显式池后重命名推断池或发生命名冲突（#9/#10）。
fn classify_pool(
    raw_group_id: &str,
    technical_ids: &[&str],
    display_name: &str,
    anon_fallback_id: Option<&str>,
) -> (String, String, usize) {
    let clean_name = display_name.trim();
    let explicit_id = raw_group_id.trim();

    if !explicit_id.is_empty() {
        let mut tech_hint = String::from(explicit_id);
        for tid in technical_ids {
            tech_hint.push(' ');
            tech_hint.push_str(tid);
        }
        let brand = infer_brand(&tech_hint);
        let rank = brand.map(|b| b.2).unwrap_or(3);
        let pool_name = if !clean_name.is_empty() {
            clean_name.to_string()
        } else if let Some((_, brand_label, _)) = brand {
            brand_label.to_string()
        } else {
            "Quota".to_string()
        };
        return (
            format!("exp-{}", stable_pool_id_from_raw(explicit_id)),
            pool_name,
            rank,
        );
    }

    let tech_joined = technical_ids.join(" ");
    if let Some((canon_id, canon_name, rank)) = infer_brand(&tech_joined) {
        return (format!("inferred-{canon_id}"), canon_name.into(), rank);
    }

    let pool_name = if !clean_name.is_empty() {
        clean_name.to_string()
    } else {
        "Quota".to_string()
    };
    let tech_stem = technical_ids
        .iter()
        .map(|s| strip_window_suffix(s).trim())
        .find(|s| !s.is_empty());
    if let Some(stem) = tech_stem {
        let pool_id = format!("inferred-stem-{}", stable_pool_id_from_raw(stem));
        return (pool_id, pool_name, 3);
    }

    let anon_id = anon_fallback_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("anon-0");
    let pool_id = if anon_id.starts_with("anon-") {
        anon_id.to_string()
    } else {
        format!("anon-{}", stable_pool_id_from_raw(anon_id))
    };
    (pool_id, pool_name, 3)
}

fn strip_window_suffix(bucket_id: &str) -> &str {
    let lower = bucket_id.to_ascii_lowercase();
    for suffix in [
        "-5h",
        "_5h",
        "-5hr",
        "_5hr",
        "-5_hours",
        "_5_hours",
        "-five_hours",
        "_five_hours",
        "-weekly",
        "_weekly",
        "-7_days",
        "_7_days",
        "-monthly",
        "_monthly",
        "-month",
        "_month",
        "-daily",
        "_daily",
    ] {
        if lower.ends_with(suffix) {
            return &bucket_id[..bucket_id.len() - suffix.len()];
        }
    }
    bucket_id
}

fn is_weekly_label(raw: &str) -> bool {
    let norm = raw.trim().to_ascii_lowercase();
    let norm = norm
        .strip_prefix("quota_window_")
        .or_else(|| norm.strip_prefix("quota-window-"))
        .unwrap_or(&norm);
    matches!(norm, "weekly" | "week" | "1w" | "7d" | "7_days" | "7-days")
}

fn normalize_window(raw: &str) -> Option<String> {
    let norm = raw.trim().to_ascii_lowercase();
    let norm = norm
        .strip_prefix("quota_window_")
        .or_else(|| norm.strip_prefix("quota-window-"))
        .unwrap_or(&norm);
    if matches!(
        norm,
        "5h" | "5hr" | "5_hours" | "5-hours" | "5_hour" | "five_hours" | "five-hours"
    ) {
        return Some("5h".into());
    }
    if is_weekly_label(norm) {
        return Some("weekly".into());
    }
    if matches!(norm, "monthly" | "month" | "1m" | "30d" | "30_days") {
        return Some("month".into());
    }
    if matches!(norm, "daily" | "day" | "1d" | "24h") {
        return Some("daily".into());
    }
    None
}

fn bucket_window(bucket: &Value) -> Option<String> {
    if let Some(w_val) = bucket.get("window")
        && !w_val.is_null()
    {
        return w_val.as_str().and_then(normalize_window);
    }
    let bid = bucket.get("bucketId").and_then(Value::as_str)?;
    let stripped = strip_window_suffix(bid);
    if stripped.len() < bid.len() {
        let suffix = &bid[stripped.len() + 1..];
        return normalize_window(suffix);
    }
    None
}

fn extract_remaining_fraction(obj: &Value) -> Option<f64> {
    let direct = parse_num(obj.get("remainingFraction"));
    let nested = obj.get("remaining").and_then(|r| {
        if let Some(case) = r.get("case").and_then(Value::as_str)
            && case == "remainingFraction"
        {
            return parse_num(r.get("value"));
        }
        parse_num(r.get("remainingFraction")).or_else(|| parse_num(Some(r)))
    });
    direct.or(nested).filter(|&v| (0.0..=1.0).contains(&v))
}

fn parse_reset_time(val: Option<&Value>) -> Option<i64> {
    const MIN_MS: i64 = 1_577_836_800_000; // 2020-01-01T00:00:00Z
    const MAX_MS: i64 = 4_102_444_800_000; // 2100-01-01T00:00:00Z
    let v = val?;
    let epoch_num_to_ms = |num: f64| -> Option<i64> {
        if !num.is_finite() || num <= 0.0 {
            return None;
        }
        let ms_f = if num > 1e11 { num } else { num * 1000.0 };
        if ms_f > (MAX_MS as f64) {
            return None;
        }
        Some(ms_f as i64)
    };
    let ms = match v {
        Value::String(s) => {
            if let Some(rfc) = rfc3339_to_epoch_ms(s) {
                rfc
            } else {
                let parsed = s.trim().parse::<f64>().ok()?;
                epoch_num_to_ms(parsed)?
            }
        }
        Value::Number(n) => epoch_num_to_ms(n.as_f64()?)?,
        Value::Object(map) => {
            let sec = parse_num(map.get("seconds")).filter(|&s| s > 0.0)?;
            let nanos = parse_num(map.get("nanos"))
                .filter(|&n| n >= 0.0)
                .unwrap_or(0.0);
            let ms_f = sec * 1000.0 + (nanos / 1_000_000.0).floor();
            if ms_f > (MAX_MS as f64) {
                return None;
            }
            ms_f as i64
        }
        _ => return None,
    };
    (MIN_MS..=MAX_MS).contains(&ms).then_some(ms)
}

// ---- 桌面运行时实现（进程探测 + DevToolsActivePort + Loopback WebSocket） ----

#[cfg(not(target_os = "android"))]
mod desktop {
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use sha1::{Digest, Sha1};
    use std::io::{Read as _, Seek as _, SeekFrom};
    use std::net::{IpAddr, SocketAddr};
    use std::path::PathBuf;
    #[cfg(target_os = "macos")]
    use std::process::Stdio;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
    pub(super) const MAX_WS_FRAME_BYTES: usize = MAX_CDP_HTTP_BYTES;
    const CDP_TIMEOUT: Duration = Duration::from_secs(4);
    const LS_RPC_TIMEOUT: Duration = Duration::from_secs(4);
    const CDP_HTTP_TIMEOUT: Duration = Duration::from_secs(3);
    const MAX_LS_HTTP_BYTES: usize = 4 * 1024 * 1024;
    const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
    const MAX_LOG_TAIL_BYTES: u64 = 256 * 1024;
    const MAX_PORT_FILE_BYTES: u64 = 4096;

    #[derive(Debug)]
    pub(super) struct PeerVerificationUnavailable;
    type PeerVerification = Result<bool, PeerVerificationUnavailable>;

    pub(super) struct RealDesktopEnv;

    fn read_log_tail_sync(
        path: &std::path::Path,
    ) -> Option<(Option<std::time::SystemTime>, String)> {
        let meta = std::fs::metadata(path).ok()?;
        let mtime = meta.modified().ok();
        let mut file = std::fs::File::open(path).ok()?;
        let len = meta.len();
        if len > MAX_LOG_TAIL_BYTES {
            let _ = file.seek(SeekFrom::End(-(MAX_LOG_TAIL_BYTES as i64)));
        }
        let mut buf = Vec::new();
        file.take(MAX_LOG_TAIL_BYTES).read_to_end(&mut buf).ok()?;
        Some((mtime, String::from_utf8_lossy(&buf).into_owned()))
    }

    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(super) const MAX_CMD_STDOUT_BYTES: usize = 2 * 1024 * 1024;

    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(super) async fn read_bounded_stdout<R: tokio::io::AsyncRead + Unpin>(
        reader: R,
    ) -> Option<Vec<u8>> {
        let mut buf = Vec::new();
        // 多读 1 字节哨兵以区分精确 2 MiB 输出与超限截断；读错或超限立即拒收（#8）
        reader
            .take((MAX_CMD_STDOUT_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .await
            .ok()?;
        (buf.len() <= MAX_CMD_STDOUT_BYTES).then_some(buf)
    }

    #[cfg(target_os = "macos")]
    enum MacProbe {
        Processes,
        Sockets,
    }

    #[cfg(target_os = "macos")]
    async fn run_mac_probe(probe: MacProbe, args: &[&str]) -> Option<Vec<u8>> {
        let mut cmd = tokio::process::Command::new(match probe {
            MacProbe::Processes => "/bin/ps",
            MacProbe::Sockets => "/usr/sbin/lsof",
        });
        cmd.args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().ok()?;
        let stdout = child.stdout.take()?;
        let mut stderr = child.stderr.take()?;
        let fut = async move {
            let mut discard = tokio::io::sink();
            let (buf, diagnostics) = tokio::join!(
                read_bounded_stdout(stdout),
                tokio::io::copy(&mut stderr, &mut discard)
            );
            let buf = buf?;
            let diagnostics = diagnostics.ok()?;
            let status = child.wait().await.ok()?;
            // lsof(8) 在查询无匹配时也可退出 1；真正的执行错误写 stderr。
            // 仅认无输出、无诊断的退出 1 为查无同类套接字，不读取或传播诊断正文。
            let empty_match = matches!(probe, MacProbe::Sockets)
                && status.code() == Some(1)
                && buf.is_empty()
                && diagnostics == 0;
            (status.success() || empty_match).then_some(buf)
        };
        // 超时丢弃 future 即由 kill_on_drop 请求终止，不再次等待子进程。
        tokio::time::timeout(Duration::from_secs(2), fut)
            .await
            .ok()
            .flatten()
    }

    #[async_trait]
    impl DesktopEnv for RealDesktopEnv {
        async fn read_log_ports(&self) -> Vec<u16> {
            let candidates = log_file_candidates();
            let mut ranked: Vec<(Option<std::time::SystemTime>, Vec<u16>)> = Vec::new();
            for path in candidates {
                if let Some(content) = tokio::task::spawn_blocking({
                    let p = path.clone();
                    move || read_log_tail_sync(&p)
                })
                .await
                .ok()
                .flatten()
                {
                    let ports = parse_http_log_ports(&content.1);
                    if !ports.is_empty() {
                        ranked.push((content.0, ports));
                    }
                }
            }
            ranked.sort_by_key(|a| std::cmp::Reverse(a.0));
            let mut merged = Vec::new();
            for (_, ports) in ranked {
                for p in ports {
                    if !merged.contains(&p) {
                        merged.push(p);
                    }
                }
            }
            merged
        }

        async fn discover_processes(&self) -> DiscoveryResult<Vec<DiscoveredProcess>> {
            discover_ls_processes().await
        }

        async fn has_antigravity_running(&self) -> Option<bool> {
            has_antigravity_process().await
        }

        async fn read_cdp_candidates(&self) -> Vec<CdpCandidate> {
            let mut file_entries = Vec::new();
            for path in devtools_port_candidates() {
                if let Ok(Some(text)) = tokio::task::spawn_blocking({
                    let p = path.clone();
                    move || {
                        let file = std::fs::File::open(&p).ok()?;
                        let mut buf = Vec::new();
                        file.take(MAX_PORT_FILE_BYTES).read_to_end(&mut buf).ok()?;
                        Some(String::from_utf8_lossy(&buf).into_owned())
                    }
                })
                .await
                    && let Some((port, ws_path)) = parse_devtools_active_port_info(&text)
                {
                    file_entries.push((port, ws_path));
                }
            }
            let mut env_ports = Vec::new();
            for var in ["ANTIGRAVITY_CDP_PORT", "AG_CDP_PORT"] {
                if let Ok(val) = std::env::var(var)
                    && let Ok(port) = val.trim().parse::<u16>()
                    && port > 0
                {
                    env_ports.push(port);
                }
            }
            merge_cdp_candidates(file_entries, env_ports)
        }

        async fn verify_cdp_port(
            &self,
            probe_host: &str,
            port: u16,
        ) -> DiscoveryResult<Option<ProcessInstance>> {
            verify_cdp_listening_owner(probe_host, port).await
        }

        async fn fetch_cdp_json(
            &self,
            _http: &dyn HttpClient,
            probe_host: &str,
            port: u16,
            path: &str,
            expected_owner: &ProcessInstance,
        ) -> Result<Value, LoopbackHttpErr> {
            let owner = expected_owner.clone();
            send_verified_cdp_http_get_with(probe_host, port, path, move |local_addr, peer_addr| {
                verify_cdp_connection_peer(local_addr, peer_addr, owner)
            })
            .await
        }

        async fn eval_cdp(
            &self,
            ws_url: &str,
            expression: &str,
            expected_owner: &ProcessInstance,
            page: CdpPageScope,
        ) -> Result<Value, CdpEvalError> {
            let owner = expected_owner.clone();
            cdp_runtime_evaluate_with(
                ws_url,
                expression,
                page,
                move |local_addr, peer_addr| {
                    verify_cdp_connection_peer(local_addr, peer_addr, owner)
                },
                |port| verify_cdp_hub_origin(expected_owner.clone(), port),
            )
            .await
        }

        async fn post_ls_rpc(
            &self,
            _http: &dyn HttpClient,
            ep: &LsEndpoint,
            method: &str,
            body: &Value,
        ) -> Result<Value, SourceError> {
            send_verified_ls_http_rpc_with(ep, method, body, |local_addr, peer_addr| {
                verify_ls_connection_peer(ep, local_addr, peer_addr)
            })
            .await
        }
    }

    fn log_file_candidates() -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(explicit) = std::env::var("AG_PULSE_LOG")
            && !explicit.trim().is_empty()
        {
            out.push(PathBuf::from(explicit));
            return out;
        }
        #[cfg(target_os = "windows")]
        {
            if let Ok(appdata) = std::env::var("APPDATA") {
                out.push(
                    PathBuf::from(appdata)
                        .join("Antigravity")
                        .join("logs")
                        .join("language_server.log"),
                );
            }
            if let Some(home) = dirs::home_dir() {
                out.push(
                    home.join(".gemini")
                        .join("antigravity")
                        .join("logs")
                        .join("language_server.log"),
                );
            }
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(home) = dirs::home_dir() {
                out.push(
                    home.join("Library")
                        .join("Logs")
                        .join("Antigravity")
                        .join("language_server.log"),
                );
                out.push(
                    home.join("Library")
                        .join("Application Support")
                        .join("Antigravity")
                        .join("logs")
                        .join("language_server.log"),
                );
            }
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            if let Some(cfg) = dirs::config_dir() {
                out.push(
                    cfg.join("Antigravity")
                        .join("logs")
                        .join("language_server.log"),
                );
            }
        }
        out
    }

    fn devtools_port_candidates() -> Vec<PathBuf> {
        let mut out = Vec::new();
        #[cfg(target_os = "windows")]
        {
            if let Ok(appdata) = std::env::var("APPDATA") {
                out.push(
                    PathBuf::from(appdata)
                        .join("Antigravity")
                        .join("DevToolsActivePort"),
                );
            }
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(home) = dirs::home_dir() {
                out.push(
                    home.join("Library")
                        .join("Application Support")
                        .join("Antigravity")
                        .join("DevToolsActivePort"),
                );
            }
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            if let Some(cfg) = dirs::config_dir() {
                out.push(cfg.join("Antigravity").join("DevToolsActivePort"));
            }
        }
        out
    }

    /// 若多个 PID 同时监听相同 `(host, port)`（含通配 `0.0.0.0`/`::` 与精确绑定同族冲突），
    /// 归属存在歧义，全部剔除以免误发 CSRF 令牌给错误的进程。
    #[cfg(any(target_os = "windows", target_os = "macos", test))]
    fn filter_unique_loopback_owners(
        raw: HashMap<u32, Vec<ListenEndpoint>>,
    ) -> HashMap<u32, Vec<ListenEndpoint>> {
        let mut owners_by_ep: HashMap<(String, u16), std::collections::HashSet<u32>> =
            HashMap::new();
        for (&pid, eps) in &raw {
            for ep in eps {
                owners_by_ep
                    .entry((ep.host.clone(), ep.port))
                    .or_default()
                    .insert(pid);
            }
        }
        let mut out = HashMap::new();
        for (pid, eps) in raw {
            let unique: Vec<ListenEndpoint> = eps
                .into_iter()
                .filter(|ep| {
                    owners_by_ep
                        .get(&(ep.host.clone(), ep.port))
                        .is_some_and(|pids| pids.len() == 1)
                })
                .collect();
            if !unique.is_empty() {
                out.insert(pid, unique);
            }
        }
        out
    }

    fn normalize_sock_addr(addr: SocketAddr) -> SocketAddr {
        match addr {
            SocketAddr::V6(v6) => {
                if let Some(v4) = v6.ip().to_ipv4_mapped() {
                    SocketAddr::new(IpAddr::V4(v4), v6.port())
                } else {
                    addr
                }
            }
            _ => addr,
        }
    }

    #[cfg_attr(all(not(test), not(target_os = "windows")), allow(dead_code))]
    pub(super) const WIN_TCP_STATE_LISTEN: u32 = 2;
    #[cfg_attr(all(not(test), not(target_os = "windows")), allow(dead_code))]
    pub(super) const WIN_TCP_STATE_ESTAB: u32 = 5;

    #[cfg_attr(all(not(test), not(target_os = "windows")), allow(dead_code))]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) struct WinTcpRow {
        pub state: u32,
        pub local: SocketAddr,
        pub remote: SocketAddr,
        pub pid: u32,
    }

    #[cfg(any(target_os = "windows", test))]
    pub(super) fn extract_windows_listening_endpoints(
        rows: &[WinTcpRow],
    ) -> HashMap<u32, Vec<ListenEndpoint>> {
        let mut raw: HashMap<u32, Vec<ListenEndpoint>> = HashMap::new();
        for row in rows {
            if row.state != WIN_TCP_STATE_LISTEN || row.pid == 0 {
                continue;
            }
            let port = row.local.port();
            if port == 0 {
                continue;
            }
            let norm = normalize_sock_addr(row.local);
            let connect_host = match norm.ip() {
                IpAddr::V4(v4) if v4.is_loopback() || v4.is_unspecified() => "127.0.0.1",
                IpAddr::V6(v6) if v6.is_loopback() || v6.is_unspecified() => "[::1]",
                _ => continue,
            };
            let list = raw.entry(row.pid).or_default();
            let ep = ListenEndpoint {
                port,
                host: connect_host.to_string(),
            };
            if !list.contains(&ep) {
                list.push(ep);
            }
        }
        filter_unique_loopback_owners(raw)
    }

    #[cfg(any(target_os = "windows", test))]
    pub(super) fn windows_hub_listener(rows: &[WinTcpRow], port: u16) -> Option<u32> {
        let mut owners = rows.iter().filter(|row| {
            row.state == WIN_TCP_STATE_LISTEN
                && row.pid != 0
                && row.local.port() == port
                && matches!(
                    normalize_sock_addr(row.local).ip(),
                    IpAddr::V4(ip) if ip == std::net::Ipv4Addr::LOCALHOST || ip.is_unspecified()
                )
        });
        let first = owners.next()?.pid;
        owners.all(|row| row.pid == first).then_some(first)
    }

    #[cfg(any(target_os = "windows", test))]
    pub(super) fn match_windows_established_owner(
        rows: &[WinTcpRow],
        local_addr: SocketAddr,
        peer_addr: SocketAddr,
    ) -> Option<u32> {
        let exp_srv = normalize_sock_addr(peer_addr);
        let exp_cli = normalize_sock_addr(local_addr);
        let mut pids = std::collections::HashSet::new();
        for row in rows {
            if row.state != WIN_TCP_STATE_ESTAB || row.pid == 0 {
                continue;
            }
            if normalize_sock_addr(row.local) == exp_srv
                && normalize_sock_addr(row.remote) == exp_cli
            {
                pids.insert(row.pid);
            }
        }
        (pids.len() == 1).then(|| *pids.iter().next().expect("single pid"))
    }

    #[cfg(target_os = "windows")]
    pub(super) mod win_native {
        use super::*;
        use std::ffi::c_void;
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
        use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt};
        use std::path::Path;
        use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE, LocalFree};
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, VerQueryValueW};
        use windows_sys::Win32::System::LibraryLoader::{
            FindResourceW, LOAD_LIBRARY_AS_DATAFILE_EXCLUSIVE, LOAD_LIBRARY_AS_IMAGE_RESOURCE,
            LoadLibraryExW, LoadResource, LockResource, SizeofResource,
        };
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

        const INVALID_HANDLE_VALUE: isize = -1;
        const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
        const ERROR_NO_MORE_FILES: u32 = 18;
        const ERROR_NOT_SUPPORTED: u32 = 50;
        const NO_ERROR: u32 = 0;
        const AF_INET: u32 = 2;
        const AF_INET6: u32 = 23;
        const TCP_TABLE_OWNER_PID_ALL: i32 = 5;
        const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;

        struct LocalArgv(*mut *mut u16);

        impl Drop for LocalArgv {
            fn drop(&mut self) {
                // SAFETY: CommandLineToArgvW returns one LocalAlloc allocation for argv.
                unsafe { LocalFree(self.0.cast()) };
            }
        }

        pub(in super::super) fn split_cmdline_tokens_win32(cmd: &str) -> Option<Vec<String>> {
            if cmd.is_empty() {
                // Win32 interprets an empty string as this process's image name; no args is
                // the discovery contract for an unavailable remote command line.
                return Some(Vec::new());
            }
            if cmd.contains('\0') {
                return None;
            }
            let cmd: Vec<u16> = cmd.encode_utf16().chain(Some(0)).collect();
            let mut argc = 0;
            // SAFETY: `cmd` is NUL-terminated, `argc` writable.
            let argv = unsafe { CommandLineToArgvW(cmd.as_ptr(), &mut argc) };
            if argv.is_null() {
                return None;
            }
            let _argv_guard = LocalArgv(argv);
            // SAFETY: Win32 guarantees argc entries and one terminated UTF-16 string per
            // entry. Keep the owning allocation live until every argument is copied.
            let args = unsafe { std::slice::from_raw_parts(argv, usize::try_from(argc).ok()?) };
            args.iter()
                .map(|&arg| {
                    let len = (0..).find(|&i| unsafe { *arg.add(i) } == 0)?;
                    String::from_utf16(unsafe { std::slice::from_raw_parts(arg, len) }).ok()
                })
                .collect()
        }

        fn version_words(
            version: &[u32],
            sub_block: &str,
            length_in_bytes: bool,
        ) -> Option<Vec<u16>> {
            let key: Vec<u16> = sub_block.encode_utf16().chain(Some(0)).collect();
            let mut value = std::ptr::null_mut();
            let mut length = 0u32;
            // SAFETY: `version` contains the version block written by Win32.
            if unsafe {
                VerQueryValueW(
                    version.as_ptr().cast(),
                    key.as_ptr(),
                    &mut value,
                    &mut length,
                )
            } == 0
                || value.is_null()
            {
                return None;
            }
            let byte_count = if length_in_bytes {
                length as usize
            } else {
                (length as usize).checked_mul(2)?
            };
            let base = version.as_ptr().addr();
            let start = value.addr().checked_sub(base)?;
            let end = start.checked_add(byte_count)?;
            if end > std::mem::size_of_val(version) || byte_count % 2 != 0 {
                return None;
            }
            // SAFETY: Win32 returned a block within the aligned, initialized version buffer.
            // Read bytes instead of assuming alignment of each returned sub-block.
            let bytes = unsafe { std::slice::from_raw_parts(value.cast::<u8>(), byte_count) };
            Some(
                bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(u16::from_le_bytes)
                    .collect(),
            )
        }

        struct DataModule(HMODULE);

        impl Drop for DataModule {
            fn drop(&mut self) {
                // SAFETY: this handle is owned from LoadLibraryExW.
                unsafe { FreeLibrary(self.0) };
            }
        }

        fn embedded_pe_version(path: &[u16]) -> Option<Vec<u32>> {
            // GetFileVersionInfoW can merge version strings from a separate .mui. Map
            // the executable as data without executing it, and require RT_VERSION to be in that
            // mapping before relying on its string metadata.
            // SAFETY: the caller provides a terminated absolute path; resource-only
            // flags prevent initialization or executing PE code.
            let module = unsafe {
                LoadLibraryExW(
                    path.as_ptr(),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_AS_DATAFILE_EXCLUSIVE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
                )
            };
            if module.is_null() {
                return None;
            }
            let _module = DataModule(module);
            // SAFETY: the module remains alive; both names are documented MAKEINTRESOURCE
            // values (VS_VERSION_INFO = 1, RT_VERSION = 16).
            let resource = unsafe {
                FindResourceW(
                    module,
                    std::ptr::without_provenance(1),
                    std::ptr::without_provenance(16),
                )
            };
            if resource.is_null() {
                return None;
            }
            // SAFETY: resource and module were returned by the loader for this mapping.
            let bytes = unsafe { SizeofResource(module, resource) } as usize;
            let loaded = unsafe { LoadResource(module, resource) };
            if loaded.is_null() || bytes == 0 || bytes > 1024 * 1024 {
                return None;
            }
            // SAFETY: LoadResource yielded a live resource handle.
            let data = unsafe { LockResource(loaded) };
            if data.is_null() {
                return None;
            }
            let mut info = MEMORY_BASIC_INFORMATION::default();
            let info_size = std::mem::size_of_val(&info);
            // SAFETY: info points to writable, correctly sized memory. Windows
            // tags image/resource HMODULE pointers in the bottom two bits.
            if unsafe { VirtualQuery(data, &mut info, info_size) } != info_size
                || info.AllocationBase.addr() != module.addr() & !3
                || data
                    .addr()
                    .checked_sub(info.BaseAddress.addr())?
                    .checked_add(bytes)?
                    > info.RegionSize
            {
                return None;
            }
            let mut version = vec![0u32; bytes.div_ceil(4)];
            // SAFETY: the range is valid in the live PE mapping and the aligned
            // destination is allocated for `bytes` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    data.cast::<u8>(),
                    version.as_mut_ptr().cast(),
                    bytes,
                );
            }
            Some(version)
        }

        fn has_pe_product_version(path: &[u16], is_expected: impl Fn(&str) -> bool) -> bool {
            let Some(version) = embedded_pe_version(path) else {
                return false;
            };
            version_words(&version, r"\VarFileInfo\Translation", true).is_some_and(|translations| {
                let (languages, remainder) = translations.as_chunks::<2>();
                remainder.is_empty()
                    && languages.iter().any(|[lang, codepage]| {
                        let sub_block =
                            format!(r"\StringFileInfo\{lang:04x}{codepage:04x}\ProductName");
                        version_words(&version, &sub_block, false)
                            .and_then(|value| {
                                String::from_utf16(value.strip_suffix(&[0]).unwrap_or(&value)).ok()
                            })
                            .is_some_and(|name| is_expected(&name))
                    })
            })
        }

        pub(in super::super) fn verify_windows_product(
            canon: &std::path::Path,
        ) -> DiscoveryResult<bool> {
            verify_windows_product_with(canon, |path| {
                has_pe_product_version(path, is_antigravity_display_name)
            })
        }

        fn verify_windows_product_with(
            canon: &std::path::Path,
            matches_product: impl FnOnce(&[u16]) -> bool,
        ) -> DiscoveryResult<bool> {
            let path: Vec<u16> = canon.as_os_str().encode_wide().chain(Some(0)).collect();
            // Keep the on-disk image stable while its embedded product is read.
            let _image = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(canon)
                .map_err(|_| DiscoveryUnavailable)?;
            Ok(matches_product(&path))
        }

        #[cfg(test)]
        mod windows_native_trust_contracts {
            use super::*;

            #[test]
            fn standalone_window_backend_must_belong_to_the_same_windows_bundle() {
                let browser = Path::new(r"C:\Apps\Antigravity\Antigravity.exe");
                assert!(windows_hub_matches_browser_bundle(
                    browser,
                    Path::new(r"c:\apps\antigravity\Resources\bin\language_server.exe"),
                ));
                for other in [
                    r"C:\Apps\Other\resources\bin\language_server.exe",
                    r"C:\Apps\Antigravity\resources\other\language_server.exe",
                    r"C:\Apps\Antigravity\resources\bin\agy.exe",
                ] {
                    assert!(!windows_hub_matches_browser_bundle(
                        browser,
                        Path::new(other)
                    ));
                }
            }

            #[test]
            fn unreadable_product_image_is_unavailable() {
                let exe = std::env::current_exe().unwrap();
                let missing = exe.join("missing-fixture.exe");
                let result = checked_cdp_process_instance(
                    999,
                    Some(missing.to_string_lossy().into_owned()),
                    |_| verify_windows_product(&missing),
                    || panic!("未打开的映像文件不能形成进程身份"),
                );
                assert!(result.is_err(), "打不开映像不等于产品明确不匹配");
            }

            #[test]
            fn readable_unsigned_image_depends_on_embedded_product_match() {
                let exe = std::env::current_exe().unwrap().canonicalize().unwrap();
                // Mock only the embedded version reader; CI's test binary is unsigned.
                assert!(verify_windows_product_with(&exe, |_| true).unwrap());
                assert!(!verify_windows_product_with(&exe, |_| false).unwrap());
                assert!(!verify_windows_product(&exe).unwrap());
            }
        }

        #[repr(C)]
        #[derive(Clone, Copy, Default)]
        struct WinFileTime {
            dw_low_date_time: u32,
            dw_high_date_time: u32,
        }

        #[repr(C)]
        struct PROCESSENTRY32W {
            dw_size: u32,
            cnt_usage: u32,
            th32_process_id: u32,
            th32_default_heap_id: usize,
            th32_module_id: u32,
            cnt_threads: u32,
            th32_parent_process_id: u32,
            pc_pri_class_base: i32,
            dw_flags: u32,
            sz_exe_file: [u16; 260],
        }

        #[repr(C)]
        struct UNICODE_STRING {
            length: u16,
            maximum_length: u16,
            buffer: *mut u16,
        }

        #[repr(C)]
        #[derive(Clone, Copy)]
        struct MIB_TCPROW_OWNER_PID {
            dw_state: u32,
            dw_local_addr: u32,
            dw_local_port: u32,
            dw_remote_addr: u32,
            dw_remote_port: u32,
            dw_owning_pid: u32,
        }

        #[repr(C)]
        #[derive(Clone, Copy)]
        struct MIB_TCP6ROW_OWNER_PID {
            uc_local_addr: [u8; 16],
            dw_local_scope_id: u32,
            dw_local_port: u32,
            uc_remote_addr: [u8; 16],
            dw_remote_scope_id: u32,
            dw_remote_port: u32,
            dw_state: u32,
            dw_owning_pid: u32,
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> *mut c_void;
            fn Process32FirstW(h_snapshot: *mut c_void, lppe: *mut PROCESSENTRY32W) -> i32;
            fn Process32NextW(h_snapshot: *mut c_void, lppe: *mut PROCESSENTRY32W) -> i32;
            fn OpenProcess(
                dw_desired_access: u32,
                b_inherit_handle: i32,
                dw_process_id: u32,
            ) -> *mut c_void;
            fn QueryFullProcessImageNameW(
                h_process: *mut c_void,
                dw_flags: u32,
                lp_exe_name: *mut u16,
                lpdw_size: *mut u32,
            ) -> i32;
            fn GetProcessTimes(
                h_process: *mut c_void,
                lp_creation_time: *mut WinFileTime,
                lp_exit_time: *mut WinFileTime,
                lp_kernel_time: *mut WinFileTime,
                lp_user_time: *mut WinFileTime,
            ) -> i32;
            fn CloseHandle(h_object: *mut c_void) -> i32;
            fn GetLastError() -> u32;
        }

        #[link(name = "iphlpapi")]
        unsafe extern "system" {
            fn GetExtendedTcpTable(
                p_tcp_table: *mut c_void,
                pdw_size: *mut u32,
                b_order: i32,
                ul_af: u32,
                table_class: i32,
                reserved: u32,
            ) -> u32;
        }

        #[link(name = "ntdll")]
        unsafe extern "system" {
            fn NtQueryInformationProcess(
                process_handle: *mut c_void,
                process_information_class: u32,
                process_information: *mut c_void,
                process_information_length: u32,
                return_length: *mut u32,
            ) -> i32;
        }

        struct HandleGuard(*mut c_void);
        impl Drop for HandleGuard {
            fn drop(&mut self) {
                if !self.0.is_null() && (self.0 as isize) != INVALID_HANDLE_VALUE {
                    // SAFETY: `self.0` 是有效内核句柄且即将超出作用域释放。
                    unsafe {
                        let _ = CloseHandle(self.0);
                    }
                }
            }
        }

        fn decode_port(raw_port: u32) -> u16 {
            u16::from_be((raw_port & 0xffff) as u16)
        }

        fn query_tcp_family_rows(af: u32, out: &mut Vec<WinTcpRow>) -> Result<(), u32> {
            let mut size = 0u32;
            // SAFETY: 首次传入空指针仅探测所需缓冲区大小。
            let probe_rc = unsafe {
                GetExtendedTcpTable(
                    std::ptr::null_mut(),
                    &mut size,
                    0,
                    af,
                    TCP_TABLE_OWNER_PID_ALL,
                    0,
                )
            };
            if probe_rc == NO_ERROR {
                return Ok(());
            }
            if probe_rc != ERROR_INSUFFICIENT_BUFFER {
                return Err(probe_rc);
            }
            let mut buf = vec![0u64; ((size as usize) + 64).div_ceil(8)];
            for _ in 0..4 {
                let mut cap = (buf.len() * std::mem::size_of::<u64>()) as u32;
                // SAFETY: `buf` 按 8 字节对齐且总长度至少 `cap` 字节。
                let rc = unsafe {
                    GetExtendedTcpTable(
                        buf.as_mut_ptr().cast::<c_void>(),
                        &mut cap,
                        0,
                        af,
                        TCP_TABLE_OWNER_PID_ALL,
                        0,
                    )
                };
                if rc == ERROR_INSUFFICIENT_BUFFER {
                    buf.resize(((cap as usize) + 64).div_ceil(8), 0);
                    continue;
                }
                if rc != NO_ERROR {
                    return Err(rc);
                }
                let byte_slice = unsafe {
                    std::slice::from_raw_parts(
                        buf.as_ptr().cast::<u8>(),
                        (cap as usize).min(buf.len() * std::mem::size_of::<u64>()),
                    )
                };
                if byte_slice.len() < std::mem::size_of::<u32>() {
                    return Ok(());
                }
                let count = u32::from_ne_bytes(byte_slice[..4].try_into().unwrap()) as usize;
                let table_bytes = &byte_slice[4..];
                if af == AF_INET {
                    let stride = std::mem::size_of::<MIB_TCPROW_OWNER_PID>();
                    let max_rows = table_bytes.len() / stride;
                    for i in 0..count.min(max_rows) {
                        // SAFETY: 索引已核对不超过缓冲区与 stride。
                        let row = unsafe {
                            std::ptr::read_unaligned(
                                table_bytes.as_ptr().add(i * stride) as *const MIB_TCPROW_OWNER_PID
                            )
                        };
                        let local = SocketAddr::new(
                            IpAddr::V4(Ipv4Addr::from(row.dw_local_addr.to_ne_bytes())),
                            decode_port(row.dw_local_port),
                        );
                        let remote = SocketAddr::new(
                            IpAddr::V4(Ipv4Addr::from(row.dw_remote_addr.to_ne_bytes())),
                            decode_port(row.dw_remote_port),
                        );
                        out.push(WinTcpRow {
                            state: row.dw_state,
                            local,
                            remote,
                            pid: row.dw_owning_pid,
                        });
                    }
                } else {
                    let stride = std::mem::size_of::<MIB_TCP6ROW_OWNER_PID>();
                    let max_rows = table_bytes.len() / stride;
                    for i in 0..count.min(max_rows) {
                        // SAFETY: 索引已核对不超过缓冲区与 stride。
                        let row = unsafe {
                            std::ptr::read_unaligned(table_bytes.as_ptr().add(i * stride)
                                as *const MIB_TCP6ROW_OWNER_PID)
                        };
                        let local = SocketAddr::new(
                            IpAddr::V6(Ipv6Addr::from(row.uc_local_addr)),
                            decode_port(row.dw_local_port),
                        );
                        let remote = SocketAddr::new(
                            IpAddr::V6(Ipv6Addr::from(row.uc_remote_addr)),
                            decode_port(row.dw_remote_port),
                        );
                        out.push(WinTcpRow {
                            state: row.dw_state,
                            local,
                            remote,
                            pid: row.dw_owning_pid,
                        });
                    }
                }
                return Ok(());
            }
            Err(ERROR_INSUFFICIENT_BUFFER)
        }

        /// 原生双栈查询系统 TCP 套接字表（`AF_INET` + `AF_INET6`），任何非缺栈错误均 fail-closed（#1/#3）。
        pub(in super::super) fn query_extended_tcp_rows() -> Option<Vec<WinTcpRow>> {
            let mut rows = Vec::new();
            let v4_res = query_tcp_family_rows(AF_INET, &mut rows);
            let v6_res = query_tcp_family_rows(AF_INET6, &mut rows);
            let ok_or_unsupported = |r: Result<(), u32>| match r {
                Ok(()) => Ok(true),
                Err(code) if code == ERROR_NOT_SUPPORTED => Ok(false),
                Err(_) => Err(()),
            };
            let has_v4 = ok_or_unsupported(v4_res).ok()?;
            let has_v6 = ok_or_unsupported(v6_res).ok()?;
            if !has_v4 && !has_v6 {
                return None;
            }
            Some(rows)
        }

        pub(in super::super) fn enumerate_process_names() -> DiscoveryResult<Vec<(String, u32)>> {
            // SAFETY: 创建全系统进程快照并在 Guard 内释放。
            let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
            if snap.is_null() || (snap as isize) == INVALID_HANDLE_VALUE {
                return Err(DiscoveryUnavailable);
            }
            let _guard = HandleGuard(snap);
            let mut pe = PROCESSENTRY32W {
                dw_size: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                cnt_usage: 0,
                th32_process_id: 0,
                th32_default_heap_id: 0,
                th32_module_id: 0,
                cnt_threads: 0,
                th32_parent_process_id: 0,
                pc_pri_class_base: 0,
                dw_flags: 0,
                sz_exe_file: [0u16; 260],
            };
            // SAFETY: `pe.dw_size` 已初始化且指向可写结构。
            if unsafe { Process32FirstW(snap, &mut pe) } == 0 {
                // SAFETY: 紧接失败的 Win32 API 读取本线程最后错误；只有枚举终止代表无匹配。
                return if unsafe { GetLastError() } == ERROR_NO_MORE_FILES {
                    Ok(Vec::new())
                } else {
                    Err(DiscoveryUnavailable)
                };
            }
            let mut out = Vec::new();
            loop {
                if pe.th32_process_id > 0 {
                    let end = pe
                        .sz_exe_file
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(pe.sz_exe_file.len());
                    let name = String::from_utf16_lossy(&pe.sz_exe_file[..end]);
                    out.push((name, pe.th32_process_id));
                }
                // SAFETY: 同一有效快照句柄继续遍历下一条进程。
                if unsafe { Process32NextW(snap, &mut pe) } == 0 {
                    // SAFETY: 与 Process32FirstW 检查相同。
                    return if unsafe { GetLastError() } == ERROR_NO_MORE_FILES {
                        Ok(out)
                    } else {
                        Err(DiscoveryUnavailable)
                    };
                }
            }
        }

        fn read_process_start_token_from_handle(h: *mut c_void) -> Option<u64> {
            let mut creation = WinFileTime::default();
            let mut exit = WinFileTime::default();
            let mut kernel = WinFileTime::default();
            let mut user = WinFileTime::default();
            // SAFETY: `h` 持有 `PROCESS_QUERY_LIMITED_INFORMATION` 权限且四个 FILETIME 指针合法可写。
            if unsafe { GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user) } == 0
            {
                return None;
            }
            Some(((creation.dw_high_date_time as u64) << 32) | (creation.dw_low_date_time as u64))
        }

        pub(in super::super) fn read_cdp_process_instance(
            pid: u32,
        ) -> DiscoveryResult<Option<ProcessInstance>> {
            // SAFETY: 仅申请 `PROCESS_QUERY_LIMITED_INFORMATION` 最小只读权限。
            let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if h.is_null() {
                return Err(DiscoveryUnavailable);
            }
            let _guard = HandleGuard(h);
            checked_cdp_process_instance(
                pid,
                read_process_exe_path_from_handle(h),
                verify_cdp_exe_on_disk,
                || read_process_start_token_from_handle(h),
            )
        }

        pub(in super::super) fn owns_bundled_language_server(
            browser: &ProcessInstance,
            ls_pid: u32,
            port: u16,
        ) -> DiscoveryResult<bool> {
            fn open(pid: u32) -> DiscoveryResult<HandleGuard> {
                // SAFETY: 只读取内核提供的映像路径和创建时间，不读取进程内存。
                let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
                if h.is_null() {
                    return Err(DiscoveryUnavailable);
                }
                Ok(HandleGuard(h))
            }

            fn canonical_image(process: &HandleGuard) -> DiscoveryResult<Option<PathBuf>> {
                let path =
                    read_process_exe_path_from_handle(process.0).ok_or(DiscoveryUnavailable)?;
                if local_cdp_exe_path(&path).is_none() {
                    return Ok(None);
                }
                let canonical = std::fs::canonicalize(path).map_err(|_| DiscoveryUnavailable)?;
                Ok(local_cdp_exe_path(&canonical.to_string_lossy())
                    .is_some()
                    .then_some(canonical))
            }

            if ls_pid == browser.pid {
                return Ok(false);
            }
            let browser_process = open(browser.pid)?;
            if read_process_start_token_from_handle(browser_process.0)
                .ok_or(DiscoveryUnavailable)?
                != browser.start_token
            {
                return Ok(false);
            }
            let Some(browser_image) = canonical_image(&browser_process)? else {
                return Ok(false);
            };
            let ls_process = open(ls_pid)?;
            let Some(ls_image) = canonical_image(&ls_process)? else {
                return Ok(false);
            };
            if !windows_hub_matches_browser_bundle(&browser_image, &ls_image) {
                return Ok(false);
            }
            // 两个进程句柄仍存活时再核对一次监听归属，不复用旧的端口快照。
            let rows = query_extended_tcp_rows().ok_or(DiscoveryUnavailable)?;
            Ok(windows_hub_listener(&rows, port) == Some(ls_pid))
        }

        fn windows_hub_matches_browser_bundle(browser: &Path, language_server: &Path) -> bool {
            resolve_cdp_bundle_root(browser).is_some_and(|root| {
                let expected = root
                    .join("resources")
                    .join("bin")
                    .join("language_server.exe");
                expected
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&language_server.to_string_lossy())
            })
        }

        fn read_process_exe_path_from_handle(h: *mut c_void) -> Option<String> {
            let mut cap = 1024usize;
            for _ in 0..3 {
                let mut buf = vec![0u16; cap];
                let mut len = buf.len() as u32;
                // SAFETY: `h` 有效且 `buf` 至少可写 `len` 个 UTF-16 字符。
                let ok = unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) };
                if ok != 0 {
                    return Some(String::from_utf16_lossy(&buf[..len as usize]));
                }
                // SAFETY: 刚调用完 Win32 API 立即读取线程错误码。
                if unsafe { GetLastError() } == ERROR_INSUFFICIENT_BUFFER && cap < 32768 {
                    cap *= 4;
                    continue;
                }
                return None;
            }
            None
        }

        pub(in super::super) fn read_process_identity(pid: u32) -> Option<(String, String)> {
            // SAFETY: 仅申请 `PROCESS_QUERY_LIMITED_INFORMATION` 最小只读权限。
            let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if h.is_null() {
                return None;
            }
            let _guard = HandleGuard(h);
            let exe = read_process_exe_path_from_handle(h)?;
            if exe.trim().is_empty() {
                return None;
            }
            let mut buf = vec![0u64; 128];
            let mut ret_len = 0u32;
            for _ in 0..3 {
                let cap_bytes = (buf.len() * std::mem::size_of::<u64>()) as u32;
                // SAFETY: `buf` 对齐且长度至少为 `cap_bytes` 字节。
                let status = unsafe {
                    NtQueryInformationProcess(
                        h,
                        PROCESS_COMMAND_LINE_INFORMATION,
                        buf.as_mut_ptr().cast::<c_void>(),
                        cap_bytes,
                        &mut ret_len,
                    )
                };
                if status >= 0 {
                    // SAFETY: 内核已写满前置 `UNICODE_STRING` 结构。
                    let us =
                        unsafe { std::ptr::read_unaligned(buf.as_ptr().cast::<UNICODE_STRING>()) };
                    let len_bytes = us.length as usize;
                    if len_bytes == 0 {
                        return Some((exe, String::new()));
                    }
                    if (len_bytes & 1) != 0 || us.buffer.is_null() {
                        return None;
                    }
                    let base = buf.as_ptr() as usize;
                    let end = base + buf.len() * std::mem::size_of::<u64>();
                    let ptr_addr = us.buffer as usize;
                    if ptr_addr < base || ptr_addr.saturating_add(len_bytes) > end {
                        return None;
                    }
                    // SAFETY: 已确认切片完全位于 `buf` 已分配范围且长度为偶数字节。
                    let wide = unsafe { std::slice::from_raw_parts(us.buffer, len_bytes / 2) };
                    return Some((exe, String::from_utf16_lossy(wide)));
                }
                if ret_len > cap_bytes && ret_len <= 1024 * 1024 {
                    buf.resize(((ret_len as usize) + 64).div_ceil(8), 0);
                    continue;
                }
                return None;
            }
            None
        }
    }

    #[cfg(target_os = "windows")]
    async fn discover_ls_processes() -> DiscoveryResult<Vec<DiscoveredProcess>> {
        tokio::task::spawn_blocking(|| {
            let candidates: Vec<(String, u32)> = win_native::enumerate_process_names()?
                .into_iter()
                .filter(|(name, _)| is_antigravity_ls_name(name))
                .collect();
            if candidates.is_empty() {
                return Ok(Vec::new());
            }
            let tcp_rows = win_native::query_extended_tcp_rows().ok_or(DiscoveryUnavailable)?;
            let net_ports = extract_windows_listening_endpoints(&tcp_rows);
            Ok(candidates
                .into_iter()
                .filter_map(|(name, pid)| {
                    let (exe_path, command_line) = win_native::read_process_identity(pid)?;
                    if exe_path.trim().is_empty() {
                        return None;
                    }
                    let tokens = split_cmdline_tokens(&command_line);
                    if !is_confirmed_antigravity_ls_tokens(&exe_path, &tokens) {
                        return None;
                    }
                    let ports = net_ports.get(&pid).cloned().unwrap_or_default();
                    if ports.is_empty() {
                        return None;
                    }
                    let hub_port = extract_hub_port_tokens(&tokens);
                    Some(DiscoveredProcess {
                        pid,
                        name,
                        exe_path,
                        command_line,
                        command_args: None,
                        ports,
                        hub_port,
                    })
                })
                .collect())
        })
        .await
        .map_err(|_| DiscoveryUnavailable)?
    }

    #[cfg(target_os = "windows")]
    async fn has_antigravity_process() -> Option<bool> {
        tokio::task::spawn_blocking(|| {
            Some(
                win_native::enumerate_process_names()
                    .ok()?
                    .into_iter()
                    .any(|(name, _)| {
                        let base = binary_base_name(&name);
                        base.contains("antigravity") || base == "agy"
                    }),
            )
        })
        .await
        .ok()
        .flatten()
    }

    /// 解析 macOS `sysctl(CTL_KERN, KERN_PROCARGS2, pid)` 内核缓冲区：
    /// 前 4 字节为 `argc`，随后是 NUL 终止的 `exec_path`、对齐填充 `\0` 与 `argc` 个保留空参数边界的 `argv`（#2）。
    #[cfg(any(target_os = "macos", test))]
    pub(super) fn parse_darwin_procargs2(raw: &[u8]) -> Option<(String, Vec<String>)> {
        if raw.len() < std::mem::size_of::<i32>() {
            return None;
        }
        let argc = i32::from_ne_bytes(raw[..4].try_into().ok()?);
        if argc <= 0 || argc > 16_384 {
            return None;
        }
        let body = &raw[4..];
        let exec_end = body.iter().position(|&b| b == 0)?;
        let exec_path = String::from_utf8_lossy(&body[..exec_end]).into_owned();
        if exec_path.trim().is_empty() {
            return None;
        }
        let mut pos = exec_end + 1;
        while pos < body.len() && body[pos] == 0 {
            pos += 1;
        }
        if pos >= body.len() {
            return None;
        }
        let mut args = Vec::with_capacity(argc as usize);
        for _ in 0..argc {
            if pos >= body.len() {
                return None;
            }
            let rel_end = body[pos..].iter().position(|&b| b == 0)?;
            args.push(String::from_utf8_lossy(&body[pos..pos + rel_end]).into_owned());
            pos += rel_end + 1;
        }
        Some((exec_path, args))
    }

    #[cfg(target_os = "macos")]
    pub(super) mod macos_native {
        use super::*;
        use std::ffi::{c_char, c_void};

        const CTL_KERN: i32 = 1;
        const KERN_PROCARGS2: i32 = 49;
        const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;
        const PROC_PIDTBSDINFO: i32 = 3;

        #[repr(C)]
        struct ProcBsdInfo {
            pbi_flags: u32,
            pbi_status: u32,
            pbi_xstatus: u32,
            pbi_pid: u32,
            pbi_ppid: u32,
            pbi_uid: u32,
            pbi_gid: u32,
            pbi_ruid: u32,
            pbi_rgid: u32,
            pbi_svuid: u32,
            pbi_svgid: u32,
            rfu_1: u32,
            pbi_comm: [c_char; 16],
            pbi_name: [c_char; 32],
            pbi_nfiles: u32,
            pbi_pgid: u32,
            pbi_pjobc: u32,
            e_tdev: u32,
            e_tpgid: u32,
            pbi_nice: i32,
            pbi_start_tvsec: u64,
            pbi_start_tvusec: u64,
        }

        unsafe extern "C" {
            fn geteuid() -> u32;
            fn proc_pidpath(pid: i32, buffer: *mut u8, buffersize: u32) -> i32;
            fn proc_pidinfo(
                pid: i32,
                flavor: i32,
                arg: u64,
                buffer: *mut c_void,
                buffersize: i32,
            ) -> i32;
            fn sysctl(
                name: *const i32,
                namelen: u32,
                oldp: *mut c_void,
                oldlenp: *mut usize,
                newp: *const c_void,
                newlen: usize,
            ) -> i32;
        }

        pub(in super::super) fn verify_macos_codesign_and_ownership(
            canon: &std::path::Path,
            contents: &std::path::Path,
        ) -> DiscoveryResult<bool> {
            let Some(app) = contents.parent().filter(|_| contents.ends_with("Contents")) else {
                return Ok(false);
            };
            // SAFETY: geteuid takes no arguments and returns the current effective UID.
            let uid = unsafe { geteuid() };
            if !posix_install_ownership(canon, app, |owner| owner == 0 || owner == uid)? {
                return Ok(false);
            }
            // Developer ID Application 证书 + Google Team ID + 签名内的产品标识。
            // ad hoc、自签和同一发行者的其他产品均不能满足该要求。
            const GOOGLE_DEVELOPER_ID: &str = concat!(
                "anchor apple generic",
                " and certificate 1[field.1.2.840.113635.100.6.2.6] exists",
                " and certificate leaf[field.1.2.840.113635.100.6.1.13] exists",
                " and certificate leaf[subject.OU] = \"EQHXZ8M8AV\"",
            );
            let bundle_req =
                format!("={GOOGLE_DEVELOPER_ID} and identifier \"com.google.antigravity\"");
            if canon.parent() == Some(contents.join("MacOS").as_path()) {
                return codesign_satisfies(canon, &bundle_req);
            }
            // 嵌套 helper 既要属于签名匹配的外层产品，也要验证实际运行映像。
            if !codesign_satisfies(app, &bundle_req)? {
                return Ok(false);
            }
            codesign_satisfies(canon, &format!("={GOOGLE_DEVELOPER_ID}"))
        }

        fn codesign_satisfies(path: &std::path::Path, requirement: &str) -> DiscoveryResult<bool> {
            let status = std::process::Command::new("/usr/bin/codesign")
                .args([
                    "--verify",
                    "--strict",
                    "--all-architectures",
                    "-R",
                    requirement,
                    "--",
                ])
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|_| DiscoveryUnavailable)?;
            status
                .code()
                .map(|code| code == 0)
                .ok_or(DiscoveryUnavailable)
        }

        pub(super) fn read_process_exe_path(pid: u32) -> Option<String> {
            let pid_i32 = i32::try_from(pid).ok()?;
            let mut buf = vec![0u8; PROC_PIDPATHINFO_MAXSIZE];
            // SAFETY: `buf` 具备 `PROC_PIDPATHINFO_MAXSIZE` 字节可写容量。
            let written = unsafe { proc_pidpath(pid_i32, buf.as_mut_ptr(), buf.len() as u32) };
            if written <= 0 {
                return None;
            }
            let slice = &buf[..written as usize];
            let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
            let path = String::from_utf8_lossy(&slice[..end]).into_owned();
            (!path.trim().is_empty()).then_some(path)
        }

        fn read_process_start_token(pid: u32) -> Option<u64> {
            let pid_i32 = i32::try_from(pid).ok()?;
            // SAFETY: `ProcBsdInfo` 为全标量/数组 C POD 结构，全零初始化安全合法。
            let mut info: ProcBsdInfo = unsafe { std::mem::zeroed() };
            let expected = std::mem::size_of::<ProcBsdInfo>() as i32;
            // SAFETY: 传入与 `ProcBsdInfo` 精确匹配的可写缓冲区及字节长度。
            let written = unsafe {
                proc_pidinfo(
                    pid_i32,
                    PROC_PIDTBSDINFO,
                    0,
                    (&mut info as *mut ProcBsdInfo).cast::<c_void>(),
                    expected,
                )
            };
            if written != expected {
                return None;
            }
            Some(
                info.pbi_start_tvsec
                    .wrapping_mul(1_000_000)
                    .wrapping_add(info.pbi_start_tvusec),
            )
        }

        pub(super) fn read_cdp_process_instance(
            pid: u32,
        ) -> DiscoveryResult<Option<ProcessInstance>> {
            checked_cdp_process_instance(
                pid,
                read_process_exe_path(pid),
                verify_cdp_exe_on_disk,
                || read_process_start_token(pid),
            )
        }

        pub(super) fn read_process_identity(pid: u32) -> Option<(String, Vec<String>)> {
            let exe_path = read_process_exe_path(pid)?;
            let pid_i32 = i32::try_from(pid).ok()?;
            let mut mib = [CTL_KERN, KERN_PROCARGS2, pid_i32];
            let mut len = 0usize;
            // SAFETY: 首次传入空指针探测 `KERN_PROCARGS2` 所需长度。
            if unsafe {
                sysctl(
                    mib.as_mut_ptr(),
                    3,
                    std::ptr::null_mut(),
                    &mut len,
                    std::ptr::null(),
                    0,
                )
            } != 0
                || len == 0
                || len > 2 * 1024 * 1024
            {
                return None;
            }
            let mut buf = vec![0u8; len];
            // SAFETY: `buf` 容量至少 `len` 字节。
            if unsafe {
                sysctl(
                    mib.as_mut_ptr(),
                    3,
                    buf.as_mut_ptr().cast::<c_void>(),
                    &mut len,
                    std::ptr::null(),
                    0,
                )
            } != 0
            {
                return None;
            }
            let (_saved_exec, args) = parse_darwin_procargs2(&buf[..len])?;
            Some((exe_path, args))
        }
    }

    #[cfg(any(target_os = "macos", test))]
    pub(super) fn parse_lsof_endpoint(
        sock_type: Option<&str>,
        spec: &str,
    ) -> Option<ListenEndpoint> {
        let (host_part, port_str) = spec.rsplit_once(':')?;
        let port = port_str.trim().parse::<u16>().ok().filter(|&p| p > 0)?;
        let h = host_part
            .trim_matches(|c| c == '[' || c == ']')
            .to_ascii_lowercase();
        let host = match h.as_str() {
            "127.0.0.1" => match sock_type {
                None | Some("IPv4") => "127.0.0.1",
                _ => return None,
            },
            "::1" => match sock_type {
                None | Some("IPv6") => "[::1]",
                _ => return None,
            },
            "*" => match sock_type {
                Some("IPv4") => "127.0.0.1",
                Some("IPv6") => "[::1]",
                // 缺少 t(IPv4/IPv6) 字段时拒绝解析通配监听 *，避免地址族错配
                _ => return None,
            },
            _ => return None,
        };
        Some(ListenEndpoint {
            port,
            host: host.to_string(),
        })
    }

    #[cfg(target_os = "macos")]
    async fn discover_ls_processes() -> DiscoveryResult<Vec<DiscoveredProcess>> {
        let ps_bytes = run_mac_probe(MacProbe::Processes, &["-axo", "pid=,comm="])
            .await
            .ok_or(DiscoveryUnavailable)?;
        let ps_str = String::from_utf8_lossy(&ps_bytes);
        let mut pids = Vec::new();
        for line in ps_str.lines() {
            let trimmed = line.trim_start();
            let Some((pid_part, comm_part)) = trimmed.split_once(char::is_whitespace) else {
                continue;
            };
            let Ok(pid) = pid_part.trim().parse::<u32>() else {
                continue;
            };
            if pid == 0 {
                continue;
            }
            if is_antigravity_ls_name(comm_part.trim()) {
                pids.push(pid);
            }
        }
        if pids.is_empty() {
            return Ok(Vec::new());
        }
        let mut candidates = Vec::new();
        for pid in pids {
            if let Some((exe_path, tokens)) =
                tokio::task::spawn_blocking(move || macos_native::read_process_identity(pid))
                    .await
                    .map_err(|_| DiscoveryUnavailable)?
                && is_confirmed_antigravity_ls_tokens(&exe_path, &tokens)
            {
                candidates.push((pid, exe_path, tokens));
            }
        }
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        // 全量扫描监听 TCP（带 `-Fptn` 区分 IPv4/IPv6），防止同主机同端口被其他 PID 抢占时误判
        let mut raw_by_pid: HashMap<u32, Vec<ListenEndpoint>> = HashMap::new();
        let lsof_bytes = run_mac_probe(
            MacProbe::Sockets,
            &["-nP", "-iTCP", "-sTCP:LISTEN", "-Fptn"],
        )
        .await
        .ok_or(DiscoveryUnavailable)?;
        let mut cur_pid: Option<u32> = None;
        let mut cur_type: Option<String> = None;
        for line in String::from_utf8_lossy(&lsof_bytes).lines() {
            if let Some(rest) = line.strip_prefix('p') {
                cur_pid = rest.trim().parse::<u32>().ok();
                cur_type = None;
            } else if let Some(rest) = line.strip_prefix('t') {
                cur_type = Some(rest.trim().to_string());
            } else if let Some(rest) = line.strip_prefix('n')
                && let Some(pid) = cur_pid
                && let Some(ep) = parse_lsof_endpoint(cur_type.as_deref(), rest)
            {
                let list = raw_by_pid.entry(pid).or_default();
                if !list.contains(&ep) {
                    list.push(ep);
                }
            }
        }
        let mut ports_by_pid = filter_unique_loopback_owners(raw_by_pid);
        Ok(candidates
            .into_iter()
            .filter_map(|(pid, exe_path, tokens)| {
                let ports = ports_by_pid.remove(&pid).unwrap_or_default();
                if ports.is_empty() {
                    return None;
                }
                Some(DiscoveredProcess {
                    pid,
                    name: String::new(),
                    exe_path,
                    hub_port: extract_hub_port_tokens(&tokens),
                    command_line: String::new(),
                    command_args: Some(tokens),
                    ports,
                })
            })
            .collect())
    }

    #[cfg(target_os = "macos")]
    async fn has_antigravity_process() -> Option<bool> {
        let ps_bytes = run_mac_probe(MacProbe::Processes, &["-axo", "pid=,comm="]).await?;
        let pids: Vec<u32> = String::from_utf8_lossy(&ps_bytes)
            .lines()
            .filter_map(|line| {
                let trimmed = line.trim_start();
                let (pid_part, comm_part) = trimmed.split_once(char::is_whitespace)?;
                let pid = pid_part.trim().parse::<u32>().ok()?;
                let base = binary_base_name(comm_part.trim());
                (base.contains("antigravity") || base == "agy" || base == "electron").then_some(pid)
            })
            .collect();
        tokio::task::spawn_blocking(move || {
            pids.into_iter().any(|pid| {
                macos_native::read_process_exe_path(pid).is_some_and(|p| {
                    let base = binary_base_name(&p);
                    has_antigravity_product_path(&p)
                        || base.contains("antigravity")
                        || base == "agy"
                })
            })
        })
        .await
        .ok()
    }

    #[cfg(any(all(unix, not(target_os = "macos")), test))]
    pub(super) fn parse_proc_net_listen_entry(
        is_ipv6: bool,
        local_hex: &str,
    ) -> Option<ListenEndpoint> {
        let (ip_hex, port_hex) = local_hex.split_once(':')?;
        let port = u16::from_str_radix(port_hex, 16).ok().filter(|&p| p > 0)?;
        let host = if !is_ipv6 {
            match ip_hex.to_ascii_uppercase().as_str() {
                "0100007F" | "00000000" => "127.0.0.1",
                _ => return None,
            }
        } else {
            match ip_hex.to_ascii_uppercase().as_str() {
                "0000000000000000FFFF00000100007F" => "127.0.0.1",
                "00000000000000000000000001000000" | "00000000000000000000000000000000" => "[::1]",
                _ => return None,
            }
        };
        Some(ListenEndpoint {
            port,
            host: host.to_string(),
        })
    }

    /// 通过本进程网络命名空间 `/proc/self/net/{tcp,tcp6}` 与候选 PID 的 FD socket inode 交集确认监听归属：
    /// 隔离 netns 中的同端口号套接字不出现在 `/proc/self/net`，同 netns 的他进程共享端口也会被 `foreign` 排除（#2）。
    #[cfg(any(all(unix, not(target_os = "macos")), test))]
    pub(super) fn match_linux_self_net_endpoints(
        self_tcp: &str,
        self_tcp6: &str,
        pid_inodes: &std::collections::HashSet<String>,
    ) -> Vec<ListenEndpoint> {
        if pid_inodes.is_empty() {
            return Vec::new();
        }
        let mut owned = Vec::new();
        let mut foreign = std::collections::HashSet::new();
        for (text, is_ipv6) in [(self_tcp, false), (self_tcp6, true)] {
            for line in text.lines().skip(1) {
                let fields: Vec<&str> = line.split_whitespace().collect();
                if fields.len() > 9
                    && fields[3] == "0A"
                    && let Some(ep) = parse_proc_net_listen_entry(is_ipv6, fields[1])
                {
                    if pid_inodes.contains(fields[9]) {
                        if !owned.contains(&ep) {
                            owned.push(ep);
                        }
                    } else {
                        foreign.insert((ep.host, ep.port));
                    }
                }
            }
        }
        owned
            .into_iter()
            .filter(|ep| !foreign.contains(&(ep.host.clone(), ep.port)))
            .collect()
    }

    #[cfg(any(all(unix, not(target_os = "macos")), test))]
    pub(super) fn resolve_linux_net_tables(
        tcp_res: std::io::Result<String>,
        tcp6_res: std::io::Result<String>,
    ) -> Option<(String, String)> {
        let map_opt = |res: std::io::Result<String>| -> Result<Option<String>, ()> {
            match res {
                Ok(s) => Ok(Some(s)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(_) => Err(()),
            }
        };
        let tcp = map_opt(tcp_res).ok()?;
        let tcp6 = map_opt(tcp6_res).ok()?;
        if tcp.is_none() && tcp6.is_none() {
            return None;
        }
        Some((tcp.unwrap_or_default(), tcp6.unwrap_or_default()))
    }

    #[cfg(any(all(unix, not(target_os = "macos")), test))]
    fn parse_proc_net_addr_tuple(is_ipv6: bool, hex_addr: &str) -> Option<SocketAddr> {
        let (ip_hex, port_hex) = hex_addr.split_once(':')?;
        let port = u16::from_str_radix(port_hex, 16).ok().filter(|&p| p > 0)?;
        let ip = if !is_ipv6 {
            if ip_hex.len() != 8 {
                return None;
            }
            let word = u32::from_str_radix(ip_hex, 16).ok()?;
            let b = word.to_ne_bytes();
            std::net::IpAddr::V4(std::net::Ipv4Addr::new(b[0], b[1], b[2], b[3]))
        } else {
            if ip_hex.len() != 32 {
                return None;
            }
            let mut raw = [0u8; 16];
            for i in 0..4 {
                let word = u32::from_str_radix(&ip_hex[i * 8..(i + 1) * 8], 16).ok()?;
                raw[i * 4..(i + 1) * 4].copy_from_slice(&word.to_ne_bytes());
            }
            std::net::IpAddr::V6(std::net::Ipv6Addr::from(raw))
        };
        Some(normalize_sock_addr(std::net::SocketAddr::new(ip, port)))
    }

    #[cfg(any(all(unix, not(target_os = "macos")), test))]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum LinuxPeerMatch {
        Verified,
        PendingAccept,
        Rejected,
    }

    /// 检查 `/proc/self/net/{tcp,tcp6}` 中与当前已建连四元组 `(local_addr, peer_addr)` 对应的服务端
    /// ESTABLISHED（状态 `01`）套接字 inode 是否归属于目标 PID 的 FD 表（#2）。
    #[cfg(any(all(unix, not(target_os = "macos")), test))]
    pub(super) fn match_linux_established_peer(
        self_tcp: &str,
        self_tcp6: &str,
        pid_inodes: &std::collections::HashSet<String>,
        local_addr: std::net::SocketAddr,
        peer_addr: std::net::SocketAddr,
    ) -> LinuxPeerMatch {
        let exp_srv = normalize_sock_addr(peer_addr);
        let exp_cli = normalize_sock_addr(local_addr);
        let mut saw_server_row = false;
        let mut saw_zero_inode = false;
        let mut all_owned = true;

        for (text, is_ipv6) in [(self_tcp, false), (self_tcp6, true)] {
            for line in text.lines().skip(1) {
                let fields: Vec<&str> = line.split_whitespace().collect();
                if fields.len() <= 9 || fields[3] != "01" {
                    continue;
                }
                let Some(row_local) = parse_proc_net_addr_tuple(is_ipv6, fields[1]) else {
                    continue;
                };
                let Some(row_rem) = parse_proc_net_addr_tuple(is_ipv6, fields[2]) else {
                    continue;
                };
                if row_local == exp_srv && row_rem == exp_cli {
                    saw_server_row = true;
                    let inode = fields[9];
                    if inode == "0" || inode.is_empty() {
                        saw_zero_inode = true;
                        all_owned = false;
                    } else if !pid_inodes.contains(inode) {
                        all_owned = false;
                    }
                }
            }
        }

        if saw_server_row && all_owned {
            LinuxPeerMatch::Verified
        } else if !saw_server_row || saw_zero_inode {
            LinuxPeerMatch::PendingAccept
        } else {
            LinuxPeerMatch::Rejected
        }
    }

    #[cfg(any(target_os = "macos", test))]
    pub(super) fn parse_lsof_established_owners(
        stdout: &str,
        local_addr: std::net::SocketAddr,
        peer_addr: std::net::SocketAddr,
    ) -> Vec<u32> {
        let parse_hp = |raw: &str| -> Option<std::net::SocketAddr> {
            let (h, p) = raw.rsplit_once(':')?;
            let port = p.trim().parse::<u16>().ok().filter(|&v| v > 0)?;
            let ip: std::net::IpAddr = h.trim_matches(|c| c == '[' || c == ']').parse().ok()?;
            Some(match ip {
                std::net::IpAddr::V6(v6) => v6
                    .to_ipv4_mapped()
                    .map(|v4| std::net::SocketAddr::new(std::net::IpAddr::V4(v4), port))
                    .unwrap_or(std::net::SocketAddr::new(std::net::IpAddr::V6(v6), port)),
                v4 => std::net::SocketAddr::new(v4, port),
            })
        };
        let exp_srv = match peer_addr {
            std::net::SocketAddr::V6(v6) => v6
                .ip()
                .to_ipv4_mapped()
                .map(|v4| std::net::SocketAddr::new(std::net::IpAddr::V4(v4), v6.port()))
                .unwrap_or(peer_addr),
            _ => peer_addr,
        };
        let exp_cli = match local_addr {
            std::net::SocketAddr::V6(v6) => v6
                .ip()
                .to_ipv4_mapped()
                .map(|v4| std::net::SocketAddr::new(std::net::IpAddr::V4(v4), v6.port()))
                .unwrap_or(local_addr),
            _ => local_addr,
        };

        let mut cur_pid: Option<u32> = None;
        let mut owners = Vec::new();
        for line in stdout.lines() {
            if let Some(rest) = line.strip_prefix('p') {
                cur_pid = rest.trim().parse::<u32>().ok().filter(|&p| p > 0);
            } else if let Some(rest) = line.strip_prefix('n')
                && let Some(pid) = cur_pid
                && let Some((lhs, rhs)) = rest.trim().split_once("->")
                && let (Some(n_local), Some(n_rem)) = (parse_hp(lhs), parse_hp(rhs))
                && n_local == exp_srv
                && n_rem == exp_cli
                && !owners.contains(&pid)
            {
                owners.push(pid);
            }
        }
        owners
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn collect_proc_socket_inodes(pid: u32) -> Option<std::collections::HashSet<String>> {
        let entries = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
        let mut inodes = std::collections::HashSet::new();
        for entry in entries.flatten() {
            if let Ok(target) = std::fs::read_link(entry.path()) {
                let s = target.to_string_lossy();
                if let Some(inner) = s.strip_prefix("socket:[").and_then(|x| x.strip_suffix(']')) {
                    inodes.insert(inner.to_string());
                }
            }
        }
        Some(inodes)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn linux_listening_ports(pid: u32, self_tcp: &str, self_tcp6: &str) -> Vec<ListenEndpoint> {
        let Some(inodes) = collect_proc_socket_inodes(pid) else {
            return Vec::new();
        };
        match_linux_self_net_endpoints(self_tcp, self_tcp6, &inodes)
    }

    #[cfg(any(all(unix, not(target_os = "macos")), test))]
    pub(super) fn linux_ls_candidate(
        pid: u32,
        exe_path: String,
        read_ports: impl FnOnce() -> Vec<ListenEndpoint>,
        read_cmdline: impl FnOnce() -> Option<Vec<u8>>,
    ) -> Option<DiscoveredProcess> {
        if !is_antigravity_ls_name(&exe_path) {
            return None;
        }
        let ports = read_ports();
        if ports.is_empty() {
            return None;
        }
        let tokens = split_nul_cmdline(&read_cmdline()?);
        if !is_confirmed_antigravity_ls_tokens(&exe_path, &tokens) {
            return None;
        }
        // 保留端点与身份复核需要的最小参数集，不保留进程的其他参数。
        let mut args = Vec::new();
        for flag in ["--standalone", "--hub"] {
            if has_exact_flag(&tokens, flag) {
                args.push(flag.into());
            }
        }
        if has_exact_flag(&tokens, "--subclient_type")
            || has_flag_prefix(&tokens, "--subclient_type=")
        {
            args.push("--subclient_type".into());
        }
        if has_flag_value_ci(&tokens, "--app_data_dir", "antigravity") {
            args.push("--app_data_dir=antigravity".into());
        }
        if let Some(token) = extract_csrf_token_tokens(&tokens) {
            args.push(format!("--csrf_token={token}"));
        }
        Some(DiscoveredProcess {
            pid,
            name: String::new(),
            exe_path,
            hub_port: extract_hub_port_tokens(&tokens),
            command_line: String::new(),
            command_args: Some(args),
            ports,
        })
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    async fn discover_ls_processes() -> DiscoveryResult<Vec<DiscoveredProcess>> {
        tokio::time::timeout(
            Duration::from_secs(2),
            tokio::task::spawn_blocking(discover_ls_processes_linux_sync),
        )
        .await
        .map_err(|_| DiscoveryUnavailable)?
        .map_err(|_| DiscoveryUnavailable)?
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn discover_ls_processes_linux_sync() -> DiscoveryResult<Vec<DiscoveredProcess>> {
        let mut out = Vec::new();
        let entries = std::fs::read_dir("/proc").map_err(|_| DiscoveryUnavailable)?;
        // 缺少自身 netns 或 /proc/self/net 任一读取异常（非 NotFound）时必须拒绝直连发现，禁止跳过检查（#2）
        let own_ns = std::fs::read_link("/proc/self/ns/net").map_err(|_| DiscoveryUnavailable)?;
        let (self_tcp, self_tcp6) = resolve_linux_net_tables(
            std::fs::read_to_string("/proc/self/net/tcp"),
            std::fs::read_to_string("/proc/self/net/tcp6"),
        )
        .ok_or(DiscoveryUnavailable)?;
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(pid_str) = fname.to_str() else {
                continue;
            };
            let Ok(pid) = pid_str.parse::<u32>() else {
                continue;
            };
            let Ok(cand_ns) = std::fs::read_link(entry.path().join("ns/net")) else {
                continue;
            };
            if cand_ns != own_ns {
                continue;
            }
            let Ok(exe_buf) = std::fs::read_link(entry.path().join("exe")) else {
                continue;
            };
            let exe_path = exe_buf.to_string_lossy().into_owned();
            if let Some(process) = linux_ls_candidate(
                pid,
                exe_path,
                || linux_listening_ports(pid, &self_tcp, &self_tcp6),
                || std::fs::read(entry.path().join("cmdline")).ok(),
            ) {
                out.push(process);
            }
        }
        Ok(out)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn verify_linux_ls_pid_identity(
        pid: u32,
        own_ns: &std::path::Path,
        expected_csrf: &str,
    ) -> bool {
        let Ok(cand_ns) = std::fs::read_link(format!("/proc/{pid}/ns/net")) else {
            return false;
        };
        if cand_ns != own_ns {
            return false;
        }
        let Ok(exe_buf) = std::fs::read_link(format!("/proc/{pid}/exe")) else {
            return false;
        };
        let exe_path = exe_buf.to_string_lossy().into_owned();
        if !is_antigravity_ls_name(&exe_path) {
            return false;
        }
        let Ok(raw_cmd) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            return false;
        };
        let tokens = split_nul_cmdline(&raw_cmd);
        is_confirmed_antigravity_ls_tokens(&exe_path, &tokens)
            && extract_csrf_token_tokens(&tokens).as_deref() == Some(expected_csrf)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    async fn verify_ls_connection_peer(
        ep: &LsEndpoint,
        local_addr: std::net::SocketAddr,
        peer_addr: std::net::SocketAddr,
    ) -> PeerVerification {
        let pid = ep.pid;
        let expected_csrf = ep.csrf_token.clone();
        for wait_ms in [0u64, 2, 5, 10, 20, 30] {
            if wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            let csrf = expected_csrf.clone();
            let res = tokio::task::spawn_blocking(move || {
                let own_ns = std::fs::read_link("/proc/self/ns/net")
                    .map_err(|_| PeerVerificationUnavailable)?;
                if !verify_linux_ls_pid_identity(pid, &own_ns, &csrf) {
                    return Ok(LinuxPeerMatch::Rejected);
                }
                let (self_tcp, self_tcp6) = resolve_linux_net_tables(
                    std::fs::read_to_string("/proc/self/net/tcp"),
                    std::fs::read_to_string("/proc/self/net/tcp6"),
                )
                .ok_or(PeerVerificationUnavailable)?;
                let Some(inodes) = collect_proc_socket_inodes(pid) else {
                    return Ok(LinuxPeerMatch::Rejected);
                };
                let m = match_linux_established_peer(
                    &self_tcp, &self_tcp6, &inodes, local_addr, peer_addr,
                );
                if m == LinuxPeerMatch::Verified
                    && !verify_linux_ls_pid_identity(pid, &own_ns, &csrf)
                {
                    return Ok(LinuxPeerMatch::Rejected);
                }
                Ok::<_, PeerVerificationUnavailable>(m)
            })
            .await
            .map_err(|_| PeerVerificationUnavailable)??;

            match res {
                LinuxPeerMatch::Verified => return Ok(true),
                LinuxPeerMatch::Rejected => return Ok(false),
                LinuxPeerMatch::PendingAccept => continue,
            }
        }
        Ok(false)
    }

    #[cfg(target_os = "windows")]
    async fn verify_ls_connection_peer(
        ep: &LsEndpoint,
        local_addr: SocketAddr,
        peer_addr: SocketAddr,
    ) -> PeerVerification {
        let pid = ep.pid;
        let expected_csrf = ep.csrf_token.clone();
        for wait_ms in [0u64, 5, 15, 30] {
            if wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            let csrf = expected_csrf.clone();
            let ok = tokio::task::spawn_blocking(move || {
                let Some((exe_path, cmd_line)) = win_native::read_process_identity(pid) else {
                    return Ok(Some(false));
                };
                if exe_path.trim().is_empty() {
                    return Ok(Some(false));
                }
                let tokens = split_cmdline_tokens(&cmd_line);
                if !is_confirmed_antigravity_ls_tokens(&exe_path, &tokens)
                    || extract_csrf_token_tokens(&tokens).as_deref() != Some(csrf.as_str())
                {
                    return Ok(Some(false));
                }
                let tcp_rows =
                    win_native::query_extended_tcp_rows().ok_or(PeerVerificationUnavailable)?;
                Ok::<_, PeerVerificationUnavailable>(
                    match_windows_established_owner(&tcp_rows, local_addr, peer_addr)
                        .map(|owner| owner == pid),
                )
            })
            .await
            .map_err(|_| PeerVerificationUnavailable)??;
            if let Some(res) = ok {
                return Ok(res);
            }
        }
        Ok(false)
    }

    #[cfg(target_os = "macos")]
    async fn verify_ls_connection_peer(
        ep: &LsEndpoint,
        local_addr: SocketAddr,
        peer_addr: SocketAddr,
    ) -> PeerVerification {
        let pid = ep.pid;
        let expected_csrf = ep.csrf_token.clone();
        let identity_ok = tokio::task::spawn_blocking(move || {
            let Some((exe_path, tokens)) = macos_native::read_process_identity(pid) else {
                return false;
            };
            is_confirmed_antigravity_ls_tokens(&exe_path, &tokens)
                && extract_csrf_token_tokens(&tokens).as_deref() == Some(expected_csrf.as_str())
        })
        .await
        .map_err(|_| PeerVerificationUnavailable)?;
        if !identity_ok {
            return Ok(false);
        }
        let mut unavailable = false;
        for wait_ms in [0u64, 10] {
            if wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            let local_args = [
                "-nP",
                &format!("-iTCP:{}", peer_addr.port()),
                "-sTCP:ESTABLISHED",
                "-Fptn",
            ];
            if let Some(lsof_bytes) = run_mac_probe(MacProbe::Sockets, &local_args).await {
                let owners = parse_lsof_established_owners(
                    &String::from_utf8_lossy(&lsof_bytes),
                    local_addr,
                    peer_addr,
                );
                if owners == [ep.pid] {
                    return Ok(true);
                }
                if !owners.is_empty() {
                    return Ok(false);
                }
            } else {
                unavailable = true;
            }
        }
        if unavailable {
            Err(PeerVerificationUnavailable)
        } else {
            Ok(false)
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", unix)))]
    async fn verify_ls_connection_peer(
        _ep: &LsEndpoint,
        _local_addr: SocketAddr,
        _peer_addr: SocketAddr,
    ) -> PeerVerification {
        Ok(false)
    }

    #[cfg(any(all(unix, not(target_os = "macos")), test))]
    pub(super) fn parse_linux_stat_starttime(stat: &str) -> Option<u64> {
        let rparen = stat.rfind(')')?;
        // `/proc/<pid>/stat` 第 2 字段 (comm) 结束于最后个 `)`；其后第 0 项为第 3 字段 state，故第 22 字段 starttime 为第 19 项
        stat[rparen + 1..]
            .split_whitespace()
            .nth(19)
            .and_then(|s| s.parse::<u64>().ok())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    pub(super) fn verify_linux_install_trust(
        canon: &std::path::Path,
        bundle_root: &std::path::Path,
    ) -> DiscoveryResult<bool> {
        // 先核验整条路径不可被非 root 替换，再将系统安装或系统包数据库视作
        // 管理员对本地安装来源的确认（不把普通用户解压目录当成受信安装）。
        if !posix_install_ownership(canon, std::path::Path::new("/"), |uid| uid == 0)? {
            return Ok(false);
        }
        Ok(is_linux_system_bundle(bundle_root) || linux_antigravity_package_owns_file(canon))
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn is_linux_system_bundle(root: &std::path::Path) -> bool {
        let Some(parent) = root.parent().and_then(|p| p.to_str()) else {
            return false;
        };
        let Some(name) = root.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        matches!(
            parent,
            "/opt"
                | "/opt/google"
                | "/usr/lib"
                | "/usr/lib64"
                | "/usr/share"
                | "/usr/local/lib"
                | "/usr/local/share"
        ) && (name.eq_ignore_ascii_case("Antigravity")
            || name.eq_ignore_ascii_case("google-antigravity"))
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn linux_antigravity_package_owns_file(canon: &std::path::Path) -> bool {
        let Some(path) = canon.to_str() else {
            return false;
        };
        let query = |bin: &str, args: &[&str]| {
            let out = std::process::Command::new(bin)
                .args(args)
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .env_clear()
                .output()
                .ok()?;
            out.status
                .success()
                .then(|| String::from_utf8(out.stdout).ok())
                .flatten()
        };
        if query("/usr/bin/dpkg-query", &["-S", "--", path]).is_some_and(|output| {
            output.lines().any(|line| {
                line.split_once(": ").is_some_and(|(owner, entry)| {
                    let package = owner.split_once(':').map_or(owner, |(p, _)| p);
                    package == "antigravity" && entry == path
                })
            })
        }) {
            return true;
        }
        query(
            "/usr/bin/rpm",
            &["-qf", "--queryformat", "%{NAME}\\n", "--", path],
        )
        .is_some_and(|output| output.trim() == "antigravity")
    }

    #[cfg(unix)]
    pub(super) fn posix_install_ownership(
        exe: &std::path::Path,
        root: &std::path::Path,
        acceptable_owner: impl Fn(u32) -> bool,
    ) -> DiscoveryResult<bool> {
        use std::os::unix::fs::MetadataExt as _;

        if !exe.starts_with(root) || exe == root {
            return Ok(false);
        }
        for (index, path) in exe.ancestors().enumerate() {
            let meta = std::fs::symlink_metadata(path).map_err(|_| DiscoveryUnavailable)?;
            if (if index == 0 {
                !meta.is_file()
            } else {
                !meta.is_dir()
            }) || meta.mode() & 0o022 != 0
                || !acceptable_owner(meta.uid())
            {
                return Ok(false);
            }
            if path == root {
                return Ok(true);
            }
        }
        Ok(false)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn read_linux_cdp_process_instance(pid: u32) -> DiscoveryResult<Option<ProcessInstance>> {
        let exe = std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .map(|path| path.to_string_lossy().into_owned());
        checked_cdp_process_instance(pid, exe, verify_cdp_exe_on_disk, || {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            parse_linux_stat_starttime(&stat)
        })
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    async fn verify_cdp_listening_owner(
        probe_host: &str,
        port: u16,
    ) -> DiscoveryResult<Option<ProcessInstance>> {
        let Some(expected_host) = normalize_loopback_ip(probe_host) else {
            return Ok(None);
        };
        tokio::task::spawn_blocking(move || {
            let own_ns =
                std::fs::read_link("/proc/self/ns/net").map_err(|_| DiscoveryUnavailable)?;
            let (self_tcp, self_tcp6) = resolve_linux_net_tables(
                std::fs::read_to_string("/proc/self/net/tcp"),
                std::fs::read_to_string("/proc/self/net/tcp6"),
            )
            .ok_or(DiscoveryUnavailable)?;
            let mut target_inodes = std::collections::HashSet::new();
            for (text, is_ipv6) in [(&self_tcp, false), (&self_tcp6, true)] {
                for line in text.lines().skip(1) {
                    let fields: Vec<&str> = line.split_whitespace().collect();
                    if fields.len() > 9
                        && fields[3] == "0A"
                        && let Some(ep) = parse_proc_net_listen_entry(is_ipv6, fields[1])
                        && ep.port == port
                        && ep.host == expected_host
                    {
                        let inode = fields[9];
                        if inode == "0" || inode.is_empty() {
                            return Ok(None);
                        }
                        target_inodes.insert(inode.to_string());
                    }
                }
            }
            if target_inodes.is_empty() {
                return Ok(None);
            }
            let entries = std::fs::read_dir("/proc").map_err(|_| DiscoveryUnavailable)?;
            let mut owners = Vec::new();
            for entry in entries.flatten() {
                let fname = entry.file_name();
                let Some(pid) = fname.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                    continue;
                };
                let Ok(cand_ns) = std::fs::read_link(entry.path().join("ns/net")) else {
                    continue;
                };
                if cand_ns != own_ns {
                    continue;
                }
                let Some(inodes) = collect_proc_socket_inodes(pid) else {
                    continue;
                };
                if target_inodes.iter().any(|ino| inodes.contains(ino)) {
                    let Some(inst) = read_linux_cdp_process_instance(pid)? else {
                        return Ok(None);
                    };
                    owners.push(inst);
                }
            }
            Ok((owners.len() == 1).then(|| owners.swap_remove(0)))
        })
        .await
        .map_err(|_| DiscoveryUnavailable)?
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    async fn verify_cdp_connection_peer(
        local_addr: SocketAddr,
        peer_addr: SocketAddr,
        expected_owner: ProcessInstance,
    ) -> PeerVerification {
        let pid = expected_owner.pid;
        for wait_ms in [0u64, 2, 5, 10, 20, 30] {
            if wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            let exp_inst = expected_owner.clone();
            let res = tokio::task::spawn_blocking(move || {
                let own_ns = std::fs::read_link("/proc/self/ns/net")
                    .map_err(|_| PeerVerificationUnavailable)?;
                let Ok(cand_ns) = std::fs::read_link(format!("/proc/{pid}/ns/net")) else {
                    return Ok(LinuxPeerMatch::Rejected);
                };
                if cand_ns != own_ns {
                    return Ok(LinuxPeerMatch::Rejected);
                }
                if read_linux_cdp_process_instance(pid)
                    .map_err(|_| PeerVerificationUnavailable)?
                    .as_ref()
                    != Some(&exp_inst)
                {
                    return Ok(LinuxPeerMatch::Rejected);
                }
                let (self_tcp, self_tcp6) = resolve_linux_net_tables(
                    std::fs::read_to_string("/proc/self/net/tcp"),
                    std::fs::read_to_string("/proc/self/net/tcp6"),
                )
                .ok_or(PeerVerificationUnavailable)?;
                let Some(inodes) = collect_proc_socket_inodes(pid) else {
                    return Ok(LinuxPeerMatch::Rejected);
                };
                let m = match_linux_established_peer(
                    &self_tcp, &self_tcp6, &inodes, local_addr, peer_addr,
                );
                if m == LinuxPeerMatch::Verified
                    && read_linux_cdp_process_instance(pid)
                        .map_err(|_| PeerVerificationUnavailable)?
                        .as_ref()
                        != Some(&exp_inst)
                {
                    return Ok(LinuxPeerMatch::Rejected);
                }
                Ok::<_, PeerVerificationUnavailable>(m)
            })
            .await
            .map_err(|_| PeerVerificationUnavailable)??;

            match res {
                LinuxPeerMatch::Verified => return Ok(true),
                LinuxPeerMatch::Rejected => return Ok(false),
                LinuxPeerMatch::PendingAccept => continue,
            }
        }
        Ok(false)
    }

    #[cfg(target_os = "windows")]
    async fn verify_cdp_hub_origin(browser: ProcessInstance, port: u16) -> DiscoveryResult<bool> {
        tokio::task::spawn_blocking(move || {
            let rows = win_native::query_extended_tcp_rows().ok_or(DiscoveryUnavailable)?;
            let Some(ls_pid) = windows_hub_listener(&rows, port) else {
                return Ok(false);
            };
            win_native::owns_bundled_language_server(&browser, ls_pid, port)
        })
        .await
        .map_err(|_| DiscoveryUnavailable)?
    }

    #[cfg(not(target_os = "windows"))]
    async fn verify_cdp_hub_origin(_browser: ProcessInstance, _port: u16) -> DiscoveryResult<bool> {
        Ok(false)
    }

    #[cfg(target_os = "windows")]
    async fn verify_cdp_listening_owner(
        probe_host: &str,
        port: u16,
    ) -> DiscoveryResult<Option<ProcessInstance>> {
        let Some(expected_host) = normalize_loopback_ip(probe_host) else {
            return Ok(None);
        };
        tokio::task::spawn_blocking(move || {
            let tcp_rows = win_native::query_extended_tcp_rows().ok_or(DiscoveryUnavailable)?;
            let by_pid = extract_windows_listening_endpoints(&tcp_rows);
            let owners: Vec<u32> = by_pid
                .into_iter()
                .filter(|(_, eps)| {
                    eps.iter()
                        .any(|ep| ep.port == port && ep.host == expected_host)
                })
                .map(|(pid, _)| pid)
                .collect();
            if owners.len() != 1 {
                return Ok(None);
            }
            win_native::read_cdp_process_instance(owners[0])
        })
        .await
        .map_err(|_| DiscoveryUnavailable)?
    }

    #[cfg(target_os = "windows")]
    async fn verify_cdp_connection_peer(
        local_addr: SocketAddr,
        peer_addr: SocketAddr,
        expected_owner: ProcessInstance,
    ) -> PeerVerification {
        for wait_ms in [0u64, 5, 15, 30] {
            if wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            let exp_inst = expected_owner.clone();
            let ok = tokio::task::spawn_blocking(move || {
                let tcp_rows =
                    win_native::query_extended_tcp_rows().ok_or(PeerVerificationUnavailable)?;
                let Some(pid) = match_windows_established_owner(&tcp_rows, local_addr, peer_addr)
                else {
                    return Ok(None);
                };
                if pid != exp_inst.pid {
                    return Ok(Some(false));
                }
                let instance = win_native::read_cdp_process_instance(pid)
                    .map_err(|_| PeerVerificationUnavailable)?;
                Ok::<_, PeerVerificationUnavailable>(Some(instance.as_ref() == Some(&exp_inst)))
            })
            .await
            .map_err(|_| PeerVerificationUnavailable)??;
            if let Some(res) = ok {
                return Ok(res);
            }
        }
        Ok(false)
    }

    #[cfg(target_os = "macos")]
    async fn verify_cdp_listening_owner(
        probe_host: &str,
        port: u16,
    ) -> DiscoveryResult<Option<ProcessInstance>> {
        let Some(expected_host) = normalize_loopback_ip(probe_host) else {
            return Ok(None);
        };
        let lsof_bytes = run_mac_probe(
            MacProbe::Sockets,
            &["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fptn"],
        )
        .await
        .ok_or(DiscoveryUnavailable)?;
        let mut raw_by_pid: HashMap<u32, Vec<ListenEndpoint>> = HashMap::new();
        let mut cur_pid: Option<u32> = None;
        let mut cur_type: Option<String> = None;
        for line in String::from_utf8_lossy(&lsof_bytes).lines() {
            if let Some(rest) = line.strip_prefix('p') {
                cur_pid = rest.trim().parse::<u32>().ok().filter(|&p| p > 0);
                cur_type = None;
            } else if let Some(rest) = line.strip_prefix('t') {
                cur_type = Some(rest.trim().to_string());
            } else if let Some(rest) = line.strip_prefix('n')
                && let Some(pid) = cur_pid
                && let Some(ep) = parse_lsof_endpoint(cur_type.as_deref(), rest)
            {
                let list = raw_by_pid.entry(pid).or_default();
                if !list.contains(&ep) {
                    list.push(ep);
                }
            }
        }
        let by_pid = filter_unique_loopback_owners(raw_by_pid);
        let owners: Vec<u32> = by_pid
            .into_iter()
            .filter(|(_, eps)| {
                eps.iter()
                    .any(|ep| ep.port == port && ep.host == expected_host)
            })
            .map(|(pid, _)| pid)
            .collect();
        if owners.len() != 1 {
            return Ok(None);
        }
        let pid = owners[0];
        tokio::task::spawn_blocking(move || macos_native::read_cdp_process_instance(pid))
            .await
            .map_err(|_| DiscoveryUnavailable)?
    }

    #[cfg(target_os = "macos")]
    async fn verify_cdp_connection_peer(
        local_addr: SocketAddr,
        peer_addr: SocketAddr,
        expected_owner: ProcessInstance,
    ) -> PeerVerification {
        let mut unavailable = false;
        for wait_ms in [0u64, 10] {
            if wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            let local_args = [
                "-nP",
                &format!("-iTCP:{}", peer_addr.port()),
                "-sTCP:ESTABLISHED",
                "-Fptn",
            ];
            if let Some(lsof_bytes) = run_mac_probe(MacProbe::Sockets, &local_args).await {
                let owners = parse_lsof_established_owners(
                    &String::from_utf8_lossy(&lsof_bytes),
                    local_addr,
                    peer_addr,
                );
                if owners.is_empty() {
                    continue;
                }
                if owners != [expected_owner.pid] {
                    return Ok(false);
                }
                let exp_inst = expected_owner.clone();
                return tokio::task::spawn_blocking(move || {
                    macos_native::read_cdp_process_instance(exp_inst.pid)
                        .map(|instance| instance.as_ref() == Some(&exp_inst))
                })
                .await
                .map_err(|_| PeerVerificationUnavailable)?
                .map_err(|_| PeerVerificationUnavailable);
            } else {
                unavailable = true;
            }
        }
        if unavailable {
            Err(PeerVerificationUnavailable)
        } else {
            Ok(false)
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", unix)))]
    async fn verify_cdp_listening_owner(
        _probe_host: &str,
        _port: u16,
    ) -> DiscoveryResult<Option<ProcessInstance>> {
        Ok(None)
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", unix)))]
    async fn verify_cdp_connection_peer(
        _local_addr: SocketAddr,
        _peer_addr: SocketAddr,
        _expected_owner: ProcessInstance,
    ) -> PeerVerification {
        Ok(false)
    }

    #[cfg(test)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(super) enum ChunkedDecode {
        Complete(Vec<u8>),
        Incomplete,
        Invalid,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ChunkParseStep {
        SizeLine { scan_pos: usize },
        Data { remaining: usize },
        DataCrlf,
        Trailers { scan_pos: usize },
        Done,
    }

    /// 增量式分块响应解码器：单遍游标推进 + 分块大小防溢出 + trailer 空行校验，总时间严格 O(N)（M4）。
    pub(super) struct IncrementalChunkDecoder {
        max_bytes: usize,
        buf: Vec<u8>,
        cursor: usize,
        decoded: Vec<u8>,
        state: ChunkParseStep,
        #[cfg(test)]
        pub(super) step_scans: usize,
    }

    impl IncrementalChunkDecoder {
        pub(super) fn new(max_bytes: usize) -> Self {
            Self {
                max_bytes,
                buf: Vec::new(),
                cursor: 0,
                decoded: Vec::new(),
                state: ChunkParseStep::SizeLine { scan_pos: 0 },
                #[cfg(test)]
                step_scans: 0,
            }
        }

        fn compact(&mut self) {
            if self.cursor >= 8192 {
                let drained = self.cursor;
                self.buf.drain(..drained);
                match &mut self.state {
                    ChunkParseStep::SizeLine { scan_pos }
                    | ChunkParseStep::Trailers { scan_pos } => {
                        *scan_pos = scan_pos.saturating_sub(drained);
                    }
                    _ => {}
                }
                self.cursor = 0;
            }
        }

        pub(super) fn push(&mut self, incoming: &[u8]) -> Result<bool, std::io::Error> {
            const MAX_CHUNK_LINE_BYTES: usize = 4096;
            if !incoming.is_empty() {
                self.buf.extend_from_slice(incoming);
            }
            loop {
                match self.state {
                    ChunkParseStep::Done => return Ok(true),
                    ChunkParseStep::SizeLine { scan_pos } => {
                        let start = self.cursor.max(scan_pos);
                        #[cfg(test)]
                        {
                            self.step_scans += self.buf.len().saturating_sub(start);
                        }
                        if let Some(rel) = self.buf[start..].windows(2).position(|w| w == b"\r\n") {
                            let line_end = start + rel;
                            let line_bytes = &self.buf[self.cursor..line_end];
                            if line_bytes.len() > MAX_CHUNK_LINE_BYTES {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    "chunk size line too long",
                                ));
                            }
                            let Ok(line) = std::str::from_utf8(line_bytes) else {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    "invalid chunk size utf8",
                                ));
                            };
                            let size_hex = line.split(';').next().unwrap_or("").trim();
                            if size_hex.is_empty()
                                || !size_hex.bytes().all(|b| b.is_ascii_hexdigit())
                            {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    "invalid chunk size hex",
                                ));
                            }
                            let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    "chunk size overflow",
                                ));
                            };
                            self.cursor = line_end + 2;
                            if chunk_len == 0 {
                                self.state = ChunkParseStep::Trailers {
                                    scan_pos: self.cursor,
                                };
                            } else {
                                if chunk_len > self.max_bytes
                                    || self
                                        .decoded
                                        .len()
                                        .checked_add(chunk_len)
                                        .is_none_or(|n| n > self.max_bytes)
                                {
                                    return Err(std::io::Error::new(
                                        std::io::ErrorKind::InvalidData,
                                        "chunked body too large",
                                    ));
                                }
                                self.state = ChunkParseStep::Data {
                                    remaining: chunk_len,
                                };
                            }
                        } else {
                            if self.buf.len().saturating_sub(self.cursor) > MAX_CHUNK_LINE_BYTES {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    "chunk size line too long",
                                ));
                            }
                            self.state = ChunkParseStep::SizeLine {
                                scan_pos: self.buf.len().saturating_sub(1),
                            };
                            self.compact();
                            return Ok(false);
                        }
                    }
                    ChunkParseStep::Data { remaining } => {
                        let avail = self.buf.len() - self.cursor;
                        if avail == 0 {
                            self.compact();
                            return Ok(false);
                        }
                        let take = avail.min(remaining);
                        if self
                            .decoded
                            .len()
                            .checked_add(take)
                            .is_none_or(|n| n > self.max_bytes)
                        {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "chunked body too large",
                            ));
                        }
                        self.decoded
                            .extend_from_slice(&self.buf[self.cursor..self.cursor + take]);
                        self.cursor += take;
                        let left = remaining - take;
                        if left == 0 {
                            self.state = ChunkParseStep::DataCrlf;
                        } else {
                            self.state = ChunkParseStep::Data { remaining: left };
                        }
                    }
                    ChunkParseStep::DataCrlf => {
                        if self.buf.len() - self.cursor < 2 {
                            self.compact();
                            return Ok(false);
                        }
                        if &self.buf[self.cursor..self.cursor + 2] != b"\r\n" {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "missing chunk data crlf",
                            ));
                        }
                        self.cursor += 2;
                        self.state = ChunkParseStep::SizeLine {
                            scan_pos: self.cursor,
                        };
                    }
                    ChunkParseStep::Trailers { scan_pos } => {
                        let start = self.cursor.max(scan_pos);
                        #[cfg(test)]
                        {
                            self.step_scans += self.buf.len().saturating_sub(start);
                        }
                        if let Some(rel) = self.buf[start..].windows(2).position(|w| w == b"\r\n") {
                            let line_end = start + rel;
                            if line_end == self.cursor {
                                self.cursor += 2;
                                self.state = ChunkParseStep::Done;
                                return Ok(true);
                            }
                            if line_end - self.cursor > MAX_CHUNK_LINE_BYTES {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    "trailer line too long",
                                ));
                            }
                            self.cursor = line_end + 2;
                            self.state = ChunkParseStep::Trailers {
                                scan_pos: self.cursor,
                            };
                        } else {
                            if self.buf.len().saturating_sub(self.cursor) > MAX_CHUNK_LINE_BYTES {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    "trailer line too long",
                                ));
                            }
                            self.state = ChunkParseStep::Trailers {
                                scan_pos: self.buf.len().saturating_sub(1),
                            };
                            self.compact();
                            return Ok(false);
                        }
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn decode_chunked_body_checked(raw: &[u8], max_bytes: usize) -> ChunkedDecode {
        let mut dec = IncrementalChunkDecoder::new(max_bytes);
        match dec.push(raw) {
            Ok(true) => ChunkedDecode::Complete(dec.decoded),
            Ok(false) => ChunkedDecode::Incomplete,
            Err(_) => ChunkedDecode::Invalid,
        }
    }

    enum HttpBodyAccumulator {
        Chunked(IncrementalChunkDecoder),
        ContentLength { expected: usize, body: Vec<u8> },
        CloseDelimited { body: Vec<u8> },
    }

    enum HttpParsePhase {
        Headers {
            buf: Vec<u8>,
            scan_pos: usize,
        },
        Body {
            status: u16,
            acc: HttpBodyAccumulator,
        },
        Done,
    }

    enum HttpHeadErr {
        TooLarge,
        InvalidStatus,
        Redirect,
        InvalidHeaders,
    }

    /// 增量式 HTTP/1.x 本地回环响应读取器：响应头只扫描一次，分块/定长体按流单遍增量接收（M4）。
    pub(super) struct IncrementalHttpResponse {
        max_bytes: usize,
        wire_bytes: usize,
        phase: HttpParsePhase,
        #[cfg(test)]
        pub(super) header_scans: usize,
        #[cfg(test)]
        completed_chunk_scans: usize,
    }

    impl IncrementalHttpResponse {
        pub(super) fn new(max_bytes: usize) -> Self {
            Self {
                max_bytes,
                wire_bytes: 0,
                phase: HttpParsePhase::Headers {
                    buf: Vec::new(),
                    scan_pos: 0,
                },
                #[cfg(test)]
                header_scans: 0,
                #[cfg(test)]
                completed_chunk_scans: 0,
            }
        }

        fn feed(&mut self, incoming: &[u8]) -> Result<Option<(u16, Vec<u8>)>, LoopbackHttpErr> {
            self.wire_bytes = self
                .wire_bytes
                .checked_add(incoming.len())
                .filter(|&t| t <= self.max_bytes)
                .ok_or_else(|| {
                    LoopbackHttpErr::Deterministic(QueryError::deterministic(
                        "Antigravity 本地服务响应过大",
                    ))
                })?;

            let phase = std::mem::replace(&mut self.phase, HttpParsePhase::Done);
            match phase {
                HttpParsePhase::Headers { mut buf, scan_pos } => {
                    buf.extend_from_slice(incoming);
                    let start = scan_pos;
                    #[cfg(test)]
                    {
                        self.header_scans += buf.len().saturating_sub(start);
                    }
                    let Some(rel) = buf[start..].windows(4).position(|w| w == b"\r\n\r\n") else {
                        if buf.len() > MAX_HTTP_HEADER_BYTES {
                            return Err(LoopbackHttpErr::Deterministic(QueryError::deterministic(
                                "Antigravity 本地服务响应头过大",
                            )));
                        }
                        let next_scan = buf.len().saturating_sub(3);
                        self.phase = HttpParsePhase::Headers {
                            buf,
                            scan_pos: next_scan,
                        };
                        return Ok(None);
                    };
                    let h_end = start + rel;
                    if h_end > MAX_HTTP_HEADER_BYTES {
                        return Err(LoopbackHttpErr::Deterministic(QueryError::deterministic(
                            "Antigravity 本地服务响应头过大",
                        )));
                    }
                    let (status, mut acc) = Self::parse_headers(&buf[..h_end], self.max_bytes)
                        .map_err(|e| match e {
                            HttpHeadErr::TooLarge => LoopbackHttpErr::Deterministic(
                                QueryError::deterministic("Antigravity 本地服务响应过大"),
                            ),
                            HttpHeadErr::Redirect => LoopbackHttpErr::Deterministic(
                                QueryError::deterministic("本地服务返回重定向，已按安全策略拦截"),
                            ),
                            HttpHeadErr::InvalidStatus => LoopbackHttpErr::Deterministic(
                                QueryError::deterministic("Antigravity 本地服务返回无效状态行"),
                            ),
                            HttpHeadErr::InvalidHeaders => LoopbackHttpErr::Deterministic(
                                QueryError::deterministic("Antigravity 本地服务返回无效 HTTP 头"),
                            ),
                        })?;
                    let initial_body = &buf[h_end + 4..];
                    match self.push_body(&mut acc, initial_body)? {
                        Some(body) => Ok(Some((status, body))),
                        None => {
                            self.phase = HttpParsePhase::Body { status, acc };
                            Ok(None)
                        }
                    }
                }
                HttpParsePhase::Body { status, mut acc } => {
                    match self.push_body(&mut acc, incoming)? {
                        Some(body) => Ok(Some((status, body))),
                        None => {
                            self.phase = HttpParsePhase::Body { status, acc };
                            Ok(None)
                        }
                    }
                }
                HttpParsePhase::Done => Err(LoopbackHttpErr::Deterministic(
                    QueryError::deterministic("Antigravity 本地服务响应状态异常"),
                )),
            }
        }

        fn parse_headers(
            head_bytes: &[u8],
            max_bytes: usize,
        ) -> Result<(u16, HttpBodyAccumulator), HttpHeadErr> {
            let head = String::from_utf8_lossy(head_bytes);
            let mut lines = head.split("\r\n");
            let status_line = lines.next().unwrap_or("");
            let mut status_parts = status_line.split_ascii_whitespace();
            let ver_ok = status_parts
                .next()
                .is_some_and(|v| v.starts_with("HTTP/1."));
            let status: u16 = status_parts
                .next()
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|_| ver_ok)
                .ok_or(HttpHeadErr::InvalidStatus)?;

            if (300..400).contains(&status) {
                return Err(HttpHeadErr::Redirect);
            }

            let mut is_chunked = false;
            let mut content_len: Option<usize> = None;
            for line in lines {
                let Some((k, v)) = line.split_once(':') else {
                    continue;
                };
                let key = k.trim();
                let val = v.trim_matches([' ', '\t']);
                if key.eq_ignore_ascii_case("Transfer-Encoding") {
                    if is_chunked || !val.eq_ignore_ascii_case("chunked") {
                        return Err(HttpHeadErr::InvalidHeaders);
                    }
                    is_chunked = true;
                } else if key.eq_ignore_ascii_case("Content-Length") {
                    let parsed = val
                        .parse::<usize>()
                        .map_err(|_| HttpHeadErr::InvalidHeaders)?;
                    if let Some(prev) = content_len
                        && prev != parsed
                    {
                        return Err(HttpHeadErr::InvalidHeaders);
                    }
                    content_len = Some(parsed);
                }
            }

            if is_chunked && content_len.is_some() {
                return Err(HttpHeadErr::InvalidHeaders);
            }
            if is_chunked {
                Ok((
                    status,
                    HttpBodyAccumulator::Chunked(IncrementalChunkDecoder::new(max_bytes)),
                ))
            } else if let Some(n) = content_len {
                if n > max_bytes {
                    return Err(HttpHeadErr::TooLarge);
                }
                Ok((
                    status,
                    HttpBodyAccumulator::ContentLength {
                        expected: n,
                        body: Vec::with_capacity(n.min(64 * 1024)),
                    },
                ))
            } else {
                Ok((
                    status,
                    HttpBodyAccumulator::CloseDelimited { body: Vec::new() },
                ))
            }
        }

        fn push_body(
            &mut self,
            acc: &mut HttpBodyAccumulator,
            chunk: &[u8],
        ) -> Result<Option<Vec<u8>>, LoopbackHttpErr> {
            match acc {
                HttpBodyAccumulator::Chunked(dec) => match dec.push(chunk) {
                    Ok(true) => {
                        #[cfg(test)]
                        {
                            self.completed_chunk_scans = dec.step_scans;
                        }
                        Ok(Some(std::mem::take(&mut dec.decoded)))
                    }
                    Ok(false) => Ok(None),
                    Err(_) => Err(LoopbackHttpErr::Deterministic(QueryError::deterministic(
                        "Antigravity 本地服务分块响应格式无效",
                    ))),
                },
                HttpBodyAccumulator::ContentLength { expected, body } => {
                    let need = expected.saturating_sub(body.len());
                    if need > 0 && !chunk.is_empty() {
                        body.extend_from_slice(&chunk[..chunk.len().min(need)]);
                    }
                    if body.len() >= *expected {
                        Ok(Some(std::mem::take(body)))
                    } else {
                        Ok(None)
                    }
                }
                HttpBodyAccumulator::CloseDelimited { body } => {
                    if body
                        .len()
                        .checked_add(chunk.len())
                        .is_none_or(|n| n > self.max_bytes)
                    {
                        return Err(LoopbackHttpErr::Deterministic(QueryError::deterministic(
                            "Antigravity 本地服务响应过大",
                        )));
                    }
                    body.extend_from_slice(chunk);
                    Ok(None)
                }
            }
        }

        pub(super) fn finish_eof(self) -> Result<(u16, Vec<u8>), LoopbackHttpErr> {
            match self.phase {
                HttpParsePhase::Body {
                    status,
                    acc: HttpBodyAccumulator::CloseDelimited { body },
                } => Ok((status, body)),
                HttpParsePhase::Body {
                    status,
                    acc: HttpBodyAccumulator::ContentLength { expected, body },
                } if body.len() >= expected => Ok((status, body)),
                HttpParsePhase::Body { .. } => Err(LoopbackHttpErr::Transient(
                    QueryError::transient(LOCAL_TRANSIENT_ERR),
                )),
                HttpParsePhase::Headers { .. } | HttpParsePhase::Done => {
                    Err(LoopbackHttpErr::Deterministic(QueryError::deterministic(
                        "Antigravity 本地服务返回无效 HTTP 响应",
                    )))
                }
            }
        }
    }

    #[cfg(test)]
    impl IncrementalHttpResponse {
        pub(super) fn feed_test(&mut self, incoming: &[u8]) -> Result<Option<(u16, Vec<u8>)>, ()> {
            self.feed(incoming).map_err(|_| ())
        }

        pub(super) fn chunk_scans(&self) -> usize {
            match &self.phase {
                HttpParsePhase::Body {
                    acc: HttpBodyAccumulator::Chunked(dec),
                    ..
                } => dec.step_scans,
                _ => self.completed_chunk_scans,
            }
        }
    }

    async fn send_verified_loopback_http_raw<F, Fut>(
        addr_host: &str,
        port: u16,
        http_req: &[u8],
        body_bytes: &[u8],
        max_bytes: usize,
        timeout: Duration,
        verifier: F,
    ) -> Result<(u16, Vec<u8>), LoopbackHttpErr>
    where
        F: FnOnce(SocketAddr, SocketAddr) -> Fut + Send,
        Fut: std::future::Future<Output = PeerVerification> + Send,
    {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut stream =
            match tokio::time::timeout_at(deadline, TcpStream::connect((addr_host, port))).await {
                Ok(Ok(s)) => s,
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                    return Err(LoopbackHttpErr::Refused);
                }
                Ok(Err(_)) => {
                    return Err(LoopbackHttpErr::Transient(QueryError::transient(
                        LOCAL_TRANSIENT_ERR,
                    )));
                }
                Err(_) => {
                    return Err(LoopbackHttpErr::Transient(QueryError::transient(
                        "本地服务响应超时",
                    )));
                }
            };

        let (Ok(local_addr), Ok(peer_addr)) = (stream.local_addr(), stream.peer_addr()) else {
            return Err(LoopbackHttpErr::Deterministic(QueryError::deterministic(
                "无法获取本地连接端点，已跳过直连",
            )));
        };

        match tokio::time::timeout_at(deadline, verifier(local_addr, peer_addr)).await {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                return Err(LoopbackHttpErr::Deterministic(QueryError::deterministic(
                    "本地服务连接对端归属核验未通过，已跳过直连",
                )));
            }
            Ok(Err(_)) | Err(_) => {
                return Err(LoopbackHttpErr::Transient(QueryError::transient(
                    "暂未能核验本地服务连接对端归属，请稍后重试",
                )));
            }
        }

        let mut parser = IncrementalHttpResponse::new(max_bytes);
        let io_res = tokio::time::timeout_at(deadline, async {
            if let Err(_e) = stream.write_all(http_req).await {
                return Err(LoopbackHttpErr::Transient(QueryError::transient(
                    LOCAL_TRANSIENT_ERR,
                )));
            }
            if !body_bytes.is_empty() && stream.write_all(body_bytes).await.is_err() {
                return Err(LoopbackHttpErr::Transient(QueryError::transient(
                    LOCAL_TRANSIENT_ERR,
                )));
            }
            if stream.flush().await.is_err() {
                return Err(LoopbackHttpErr::Transient(QueryError::transient(
                    LOCAL_TRANSIENT_ERR,
                )));
            }
            let mut tmp = [0u8; 4096];
            loop {
                let n = match stream.read(&mut tmp).await {
                    Ok(n) => n,
                    Err(_) => {
                        return Err(LoopbackHttpErr::Transient(QueryError::transient(
                            LOCAL_TRANSIENT_ERR,
                        )));
                    }
                };
                if n == 0 {
                    return parser.finish_eof();
                }
                if let Some((status, body_raw)) = parser.feed(&tmp[..n])? {
                    return Ok((status, body_raw));
                }
            }
        })
        .await;

        match io_res {
            Ok(inner) => inner,
            Err(_) => Err(LoopbackHttpErr::Transient(QueryError::transient(
                "本地服务响应超时",
            ))),
        }
    }

    pub(super) async fn send_verified_ls_http_rpc_with<F, Fut>(
        ep: &LsEndpoint,
        method: &str,
        body: &Value,
        verifier: F,
    ) -> Result<Value, SourceError>
    where
        F: FnOnce(SocketAddr, SocketAddr) -> Fut + Send,
        Fut: std::future::Future<Output = PeerVerification> + Send,
    {
        let (addr_host, host_header, path, body_str) = build_ls_rpc_request(ep, method, body)?;
        let body_bytes = body_str.as_bytes();
        let http_req = format!(
            "POST {path} HTTP/1.1\r\n\
             Host: {host_header}\r\n\
             Content-Type: application/json\r\n\
             Accept: application/json\r\n\
             Connect-Protocol-Version: 1\r\n\
             x-codeium-csrf-token: {}\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n",
            ep.csrf_token,
            body_bytes.len()
        );
        let (status, body_raw) = send_verified_loopback_http_raw(
            addr_host,
            ep.port,
            http_req.as_bytes(),
            body_bytes,
            MAX_LS_HTTP_BYTES,
            LS_RPC_TIMEOUT,
            verifier,
        )
        .await
        .map_err(|e| match e {
            LoopbackHttpErr::Refused => {
                QueryError::deterministic("本地 Language Server 端口不可达")
            }
            LoopbackHttpErr::Transient(qe) | LoopbackHttpErr::Deterministic(qe) => qe,
        })?;

        decode_ls_rpc_json(status, &body_raw)
    }

    pub(super) async fn send_verified_cdp_http_get_with<F, Fut>(
        probe_host: &str,
        port: u16,
        path: &str,
        verifier: F,
    ) -> Result<Value, LoopbackHttpErr>
    where
        F: FnOnce(SocketAddr, SocketAddr) -> Fut + Send,
        Fut: std::future::Future<Output = PeerVerification> + Send,
    {
        let Some(norm_host) = normalize_loopback_ip(probe_host) else {
            return Err(LoopbackHttpErr::Deterministic(QueryError::deterministic(
                "本地查询禁止离开本机回环地址",
            )));
        };
        let addr_host = if norm_host == "[::1]" {
            "::1"
        } else {
            "127.0.0.1"
        };
        let host_header = format!("{norm_host}:{port}");
        let http_req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host_header}\r\n\
             Accept: application/json\r\n\
             Connection: close\r\n\r\n"
        );
        let (status, body_raw) = send_verified_loopback_http_raw(
            addr_host,
            port,
            http_req.as_bytes(),
            &[],
            MAX_CDP_HTTP_BYTES,
            CDP_HTTP_TIMEOUT,
            verifier,
        )
        .await?;

        decode_loopback_json(status, &body_raw, "Antigravity 本地调试接口")
            .map_err(LoopbackHttpErr::from)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    async fn has_antigravity_process() -> Option<bool> {
        tokio::task::spawn_blocking(|| {
            let entries = std::fs::read_dir("/proc").ok()?;
            for entry in entries.flatten() {
                let fname = entry.file_name();
                if fname
                    .to_str()
                    .is_none_or(|s| !s.chars().all(|c| c.is_ascii_digit()))
                {
                    continue;
                }
                if let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) {
                    let base = binary_base_name(&comm);
                    if base.contains("antigravity") || base == "agy" {
                        return Some(true);
                    }
                }
            }
            Some(false)
        })
        .await
        .ok()
        .flatten()
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", unix)))]
    async fn discover_ls_processes() -> DiscoveryResult<Vec<DiscoveredProcess>> {
        Ok(Vec::new())
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", unix)))]
    async fn has_antigravity_process() -> Option<bool> {
        Some(false)
    }

    // ---- 轻量 RFC 6455 本地回环 WebSocket + CDP Runtime.evaluate --------

    pub(super) fn parse_loopback_ws_url(
        ws_url: &str,
        expected_port: Option<u16>,
    ) -> Result<(&'static str, String, u16, String), CdpEvalError> {
        let parsed = url::Url::parse(ws_url).map_err(|_| CdpEvalError::InvalidUrl)?;
        if parsed.scheme() != "ws" {
            return Err(CdpEvalError::InvalidUrl);
        }
        let host = parsed.host_str().unwrap_or("");
        if !is_loopback_host(host) {
            return Err(CdpEvalError::InvalidUrl);
        }
        let port = parsed.port().ok_or(CdpEvalError::InvalidUrl)?;
        if let Some(exp) = expected_port
            && port != exp
        {
            return Err(CdpEvalError::InvalidUrl);
        }
        let mut path = parsed.path().to_string();
        if path.is_empty() {
            path.push('/');
        }
        if let Some(q) = parsed.query() {
            path.push('?');
            path.push_str(q);
        }
        let is_v6 = host == "::1" || host == "[::1]";
        let addr_host = if is_v6 { "::1" } else { "127.0.0.1" };
        let host_header = if is_v6 {
            format!("[::1]:{port}")
        } else {
            format!("127.0.0.1:{port}")
        };
        Ok((addr_host, host_header, port, path))
    }

    fn verify_ws_handshake_headers(head: &str, expected_accept: &str) -> Result<(), CdpEvalError> {
        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap_or("");
        let mut parts = status_line.split_ascii_whitespace();
        let version_ok = parts.next().is_some_and(|v| v.starts_with("HTTP/1."));
        let status_ok = parts.next() == Some("101");
        if !version_ok || !status_ok {
            return Err(CdpEvalError::HandshakeFailed);
        }

        let mut upgrade_ok = false;
        let mut connection_ok = false;
        let mut accept_ok = false;

        for line in lines {
            let Some((k, v)) = line.split_once(':') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("Upgrade") {
                upgrade_ok = val.eq_ignore_ascii_case("websocket");
            } else if key.eq_ignore_ascii_case("Connection") {
                connection_ok = val
                    .split(',')
                    .any(|tok| tok.trim().eq_ignore_ascii_case("upgrade"));
            } else if key.eq_ignore_ascii_case("Sec-WebSocket-Accept") {
                accept_ok = val == expected_accept;
            }
        }

        if upgrade_ok && connection_ok && accept_ok {
            Ok(())
        } else {
            Err(CdpEvalError::HandshakeFailed)
        }
    }

    #[cfg(test)]
    pub(super) async fn cdp_runtime_evaluate(
        ws_url: &str,
        expression: &str,
    ) -> Result<Value, CdpEvalError> {
        cdp_runtime_evaluate_with(
            ws_url,
            expression,
            CdpPageScope::Workbench,
            |_, _| async { Ok(true) },
            |_| async { Ok(false) },
        )
        .await
    }

    pub(super) async fn cdp_runtime_evaluate_with<F, Fut, G, HubFut>(
        ws_url: &str,
        expression: &str,
        page: CdpPageScope,
        verifier: F,
        verify_hub: G,
    ) -> Result<Value, CdpEvalError>
    where
        F: FnOnce(SocketAddr, SocketAddr) -> Fut + Send,
        Fut: std::future::Future<Output = PeerVerification> + Send,
        G: FnOnce(u16) -> HubFut + Send,
        HubFut: std::future::Future<Output = DiscoveryResult<bool>> + Send,
    {
        tokio::time::timeout(
            CDP_TIMEOUT,
            cdp_runtime_evaluate_inner(ws_url, expression, page, verifier, verify_hub),
        )
        .await
        .map_err(|_| CdpEvalError::Timeout)?
    }

    struct ExecutionContextEntry {
        frame_id: String,
        unique_id: String,
        is_default: bool,
    }

    fn handle_cdp_event(msg: &Value, contexts: &mut HashMap<i64, ExecutionContextEntry>) {
        match msg.get("method").and_then(Value::as_str) {
            Some("Runtime.executionContextCreated") => {
                let Some(ctx) = msg.get("params").and_then(|p| p.get("context")) else {
                    return;
                };
                let Some(id) = ctx.get("id").and_then(Value::as_i64) else {
                    return;
                };
                let Some(unique_id) = ctx
                    .get("uniqueId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return;
                };
                let Some(aux) = ctx.get("auxData") else {
                    return;
                };
                let Some(frame_id) = aux
                    .get("frameId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return;
                };
                let is_default = aux
                    .get("isDefault")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                contexts.insert(
                    id,
                    ExecutionContextEntry {
                        frame_id: frame_id.to_string(),
                        unique_id: unique_id.to_string(),
                        is_default,
                    },
                );
            }
            Some("Runtime.executionContextDestroyed") => {
                if let Some(params) = msg.get("params") {
                    if let Some(id) = params.get("executionContextId").and_then(Value::as_i64) {
                        contexts.remove(&id);
                    }
                    if let Some(uid) = params
                        .get("executionContextUniqueId")
                        .and_then(Value::as_str)
                    {
                        contexts.retain(|_, v| v.unique_id != uid);
                    }
                }
            }
            Some("Runtime.executionContextsCleared") => {
                contexts.clear();
            }
            _ => {}
        }
    }

    async fn read_cdp_reply(
        stream: &mut TcpStream,
        leftover: &mut Vec<u8>,
        expected_id: u64,
        contexts: &mut HashMap<i64, ExecutionContextEntry>,
    ) -> Result<Value, CdpEvalError> {
        loop {
            let text = read_ws_text_message(stream, leftover).await?;
            let Ok(msg) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if msg.get("id").and_then(Value::as_u64).is_none() {
                handle_cdp_event(&msg, contexts);
                continue;
            }
            if msg.get("id").and_then(Value::as_u64) != Some(expected_id) {
                continue;
            }
            if msg.get("error").is_some() {
                return Err(CdpEvalError::RemoteError);
            }
            return msg.get("result").cloned().ok_or(CdpEvalError::MissingValue);
        }
    }

    async fn cdp_runtime_evaluate_inner<F, Fut, G, HubFut>(
        ws_url: &str,
        expression: &str,
        page: CdpPageScope,
        verifier: F,
        verify_hub: G,
    ) -> Result<Value, CdpEvalError>
    where
        F: FnOnce(SocketAddr, SocketAddr) -> Fut + Send,
        Fut: std::future::Future<Output = PeerVerification> + Send,
        G: FnOnce(u16) -> HubFut + Send,
        HubFut: std::future::Future<Output = DiscoveryResult<bool>> + Send,
    {
        let (addr_host, host_header, port, path) = parse_loopback_ws_url(ws_url, None)?;
        let mut stream = TcpStream::connect((addr_host, port)).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::ConnectionRefused {
                CdpEvalError::ConnectRefused
            } else {
                CdpEvalError::Transport
            }
        })?;
        let (Ok(local_addr), Ok(peer_addr)) = (stream.local_addr(), stream.peer_addr()) else {
            return Err(CdpEvalError::Transport);
        };
        // WS 握手前先按实际四元组核对对端进程实例确属已固定 Antigravity 实例（M3）
        if !verifier(local_addr, peer_addr)
            .await
            .map_err(|_| CdpEvalError::Transport)?
        {
            return Err(CdpEvalError::HandshakeFailed);
        }

        let mut key_raw = [0u8; 16];
        getrandom::fill(&mut key_raw).map_err(|_| CdpEvalError::Transport)?;
        let sec_key = BASE64.encode(key_raw);

        let handshake = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host_header}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {sec_key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream
            .write_all(handshake.as_bytes())
            .await
            .map_err(|_| CdpEvalError::Transport)?;

        let mut buf = Vec::with_capacity(2048);
        let mut header_end = None;
        let mut scan_pos = 0usize;
        let mut tmp = [0u8; 1024];
        while header_end.is_none() {
            if buf.len() > 16 * 1024 {
                return Err(CdpEvalError::HandshakeFailed);
            }
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|_| CdpEvalError::Transport)?;
            if n == 0 {
                return Err(CdpEvalError::HandshakeFailed);
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf[scan_pos..].windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(scan_pos + pos + 4);
            } else {
                scan_pos = buf.len().saturating_sub(3);
            }
        }
        let end = header_end.expect("header_end");
        let head = String::from_utf8_lossy(&buf[..end]);

        let expected_accept = {
            let mut hasher = Sha1::new();
            hasher.update(sec_key.as_bytes());
            hasher.update(WS_GUID.as_bytes());
            BASE64.encode(hasher.finalize())
        };
        verify_ws_handshake_headers(&head, &expected_accept)?;
        let mut leftover = buf[end..].to_vec();

        // 1) 启用 Runtime 域接收并持续跟踪活跃执行上下文创建/销毁/清空事件（M3）
        let mut contexts: HashMap<i64, ExecutionContextEntry> = HashMap::new();
        let rt_enable_req = json!({
            "id": 1u64,
            "method": "Runtime.enable",
            "params": {}
        })
        .to_string();
        send_ws_frame(&mut stream, 0x1, rt_enable_req.as_bytes())
            .await
            .map_err(|_| CdpEvalError::Transport)?;
        let _ = read_cdp_reply(&mut stream, &mut leftover, 1, &mut contexts).await?;

        // 2) 通过只读 `Page.getFrameTree` 锁定主框架 id 与当前 URL，并查找对应的未销毁 `uniqueContextId`（M3）
        let frame_req_id: u64 = 2;
        let frame_req = json!({
            "id": frame_req_id,
            "method": "Page.getFrameTree",
            "params": {}
        })
        .to_string();
        send_ws_frame(&mut stream, 0x1, frame_req.as_bytes())
            .await
            .map_err(|_| CdpEvalError::Transport)?;
        let frame_res =
            read_cdp_reply(&mut stream, &mut leftover, frame_req_id, &mut contexts).await?;
        let main_frame = frame_res.get("frameTree").and_then(|ft| ft.get("frame"));
        let frame_id = main_frame
            .and_then(|f| f.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let frame_url = main_frame
            .and_then(|f| f.get("url"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let matching_unique_ids: Vec<&str> =
            if frame_id.is_empty() || !page.matches_frame(frame_url) {
                Vec::new()
            } else {
                contexts
                    .values()
                    .filter(|c| c.frame_id == frame_id && c.is_default && !c.unique_id.is_empty())
                    .map(|c| c.unique_id.as_str())
                    .collect()
            };
        if matching_unique_ids.len() != 1 {
            let _ = send_ws_frame(&mut stream, 0x8, &[]).await;
            return Err(CdpEvalError::Protocol);
        }
        let unique_context_id = matching_unique_ids[0].to_string();
        if let CdpPageScope::WindowsHub { port, .. } = page {
            match verify_hub(port).await {
                Ok(true) => {}
                Ok(false) => {
                    let _ = send_ws_frame(&mut stream, 0x8, &[]).await;
                    return Err(CdpEvalError::UnverifiedPage);
                }
                Err(_) => return Err(CdpEvalError::Transport),
            }
        }

        // 3) 显式绑定已核验主框架的唯一执行上下文（禁止缺省上下文回退，主框架导航后由 V8 拒绝旧 uniqueContextId）（M3）
        let eval_req_id: u64 = 3;
        let req_payload = json!({
            "id": eval_req_id,
            "method": "Runtime.evaluate",
            "params": {
                "expression": expression,
                "uniqueContextId": unique_context_id,
                "awaitPromise": true,
                "returnByValue": true,
            }
        })
        .to_string();
        send_ws_frame(&mut stream, 0x1, req_payload.as_bytes())
            .await
            .map_err(|_| CdpEvalError::Transport)?;

        let result = read_cdp_reply(&mut stream, &mut leftover, eval_req_id, &mut contexts).await?;
        if result.get("exceptionDetails").is_some() {
            return Err(CdpEvalError::Exception);
        }
        let value = result
            .get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .ok_or(CdpEvalError::MissingValue)?;
        let _ = send_ws_frame(&mut stream, 0x8, &[]).await;
        Ok(value)
    }

    async fn send_ws_frame(
        stream: &mut TcpStream,
        opcode: u8,
        payload: &[u8],
    ) -> std::io::Result<()> {
        let mut header = Vec::with_capacity(14);
        header.push(0x80 | (opcode & 0x0f));
        let len = payload.len();
        if len < 126 {
            header.push(0x80 | (len as u8));
        } else if len <= u16::MAX as usize {
            header.push(0x80 | 126);
            header.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            header.push(0x80 | 127);
            header.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let mut mask = [0u8; 4];
        getrandom::fill(&mut mask).map_err(|e| std::io::Error::other(e.to_string()))?;
        header.extend_from_slice(&mask);

        let mut masked = Vec::with_capacity(len);
        for (i, &b) in payload.iter().enumerate() {
            masked.push(b ^ mask[i % 4]);
        }
        stream.write_all(&header).await?;
        if !masked.is_empty() {
            stream.write_all(&masked).await?;
        }
        Ok(())
    }

    async fn read_exact_buffered(
        stream: &mut TcpStream,
        leftover: &mut Vec<u8>,
        out: &mut [u8],
    ) -> Result<(), CdpEvalError> {
        let take = leftover.len().min(out.len());
        if take > 0 {
            out[..take].copy_from_slice(&leftover[..take]);
            leftover.drain(..take);
        }
        if take < out.len() {
            stream
                .read_exact(&mut out[take..])
                .await
                .map_err(|_| CdpEvalError::Closed)?;
        }
        Ok(())
    }

    async fn read_ws_text_message(
        stream: &mut TcpStream,
        leftover: &mut Vec<u8>,
    ) -> Result<String, CdpEvalError> {
        let mut message = Vec::new();
        let mut collecting = false;
        loop {
            let mut h2 = [0u8; 2];
            read_exact_buffered(stream, leftover, &mut h2).await?;
            let fin = (h2[0] & 0x80) != 0;
            let rsv = h2[0] & 0x70;
            let opcode = h2[0] & 0x0f;
            let masked = (h2[1] & 0x80) != 0;
            let len7 = h2[1] & 0x7f;

            // RFC 6455：客户端不得接收非零 RSV 或带 MASK=1 的服务端帧
            if rsv != 0 || masked {
                return Err(CdpEvalError::Protocol);
            }

            let len: usize = match len7 {
                126 => {
                    let mut b = [0u8; 2];
                    read_exact_buffered(stream, leftover, &mut b).await?;
                    let v = u16::from_be_bytes(b) as usize;
                    // RFC 6455 §5.2：必须使用最短长度编码（126 对应 126..=65535）
                    if v < 126 {
                        return Err(CdpEvalError::Protocol);
                    }
                    v
                }
                127 => {
                    let mut b = [0u8; 8];
                    read_exact_buffered(stream, leftover, &mut b).await?;
                    let raw = u64::from_be_bytes(b);
                    if raw < 65_536 || (raw & (1u64 << 63)) != 0 {
                        return Err(CdpEvalError::Protocol);
                    }
                    usize::try_from(raw).map_err(|_| CdpEvalError::Protocol)?
                }
                n => n as usize,
            };

            // RFC 6455 §5.5：控制帧（>= 0x8）禁止分片且载荷 ≤ 125 字节
            if opcode >= 0x8 && (!fin || len > 125) {
                return Err(CdpEvalError::Protocol);
            }
            if len > MAX_WS_FRAME_BYTES
                || message
                    .len()
                    .checked_add(len)
                    .is_none_or(|n| n > MAX_WS_FRAME_BYTES)
            {
                return Err(CdpEvalError::Protocol);
            }

            let mut payload = vec![0u8; len];
            if len > 0 {
                read_exact_buffered(stream, leftover, &mut payload).await?;
            }

            match opcode {
                0x8 => {
                    // RFC 6455 §5.5.1：Close 载荷长度不得为 1，且 2 字节状态码后的原因必须为合法 UTF-8
                    if len == 1 || (len >= 2 && std::str::from_utf8(&payload[2..]).is_err()) {
                        return Err(CdpEvalError::Protocol);
                    }
                    let _ = send_ws_frame(stream, 0x8, &[]).await;
                    return Err(CdpEvalError::Closed);
                }
                0x9 => {
                    let _ = send_ws_frame(stream, 0xA, &payload).await;
                }
                0xA => {}
                0x1 => {
                    if collecting {
                        return Err(CdpEvalError::Protocol);
                    }
                    collecting = true;
                    message.extend_from_slice(&payload);
                    if fin {
                        return String::from_utf8(message).map_err(|_| CdpEvalError::Protocol);
                    }
                }
                0x0 => {
                    if !collecting {
                        return Err(CdpEvalError::Protocol);
                    }
                    message.extend_from_slice(&payload);
                    if fin {
                        return String::from_utf8(message).map_err(|_| CdpEvalError::Protocol);
                    }
                }
                _ => return Err(CdpEvalError::Protocol),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::testing::MockHttp;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[cfg(not(target_os = "android"))]
    #[test]
    fn linux_discovery_reads_args_only_for_listening_ls_candidates() {
        let endpoint = ListenEndpoint {
            port: 43123,
            host: "127.0.0.1".into(),
        };
        let args = || {
            Some(b"agy\0--hub\0--app_data_dir\0antigravity\0--hub-port=43123\0--csrf_token\0fixture\0private-fixture".to_vec())
        };
        assert!(
            desktop::linux_ls_candidate(
                1,
                "/usr/bin/some-other-program".into(),
                || panic!("无关进程连监听表也不必检查"),
                || panic!("无关进程禁止读取命令行"),
            )
            .is_none()
        );
        assert!(
            desktop::linux_ls_candidate(2, "/opt/Antigravity/agy".into(), Vec::new, || panic!(
                "无本地监听的进程禁止读取命令行"
            ),)
            .is_none()
        );
        let candidate =
            desktop::linux_ls_candidate(3, "/opt/Antigravity/agy".into(), || vec![endpoint], args)
                .unwrap();
        assert!(
            !candidate
                .tokens()
                .iter()
                .any(|v| v.contains("private-fixture"))
        );
        assert_eq!(select_ls_endpoint(&[], &[candidate]).unwrap().port, 43123);
    }

    struct FakeEnv {
        log_ports: Vec<u16>,
        procs: Vec<DiscoveredProcess>,
        running: bool,
        log_scan_pending: bool,
        process_scan_pending: bool,
        process_scan_unavailable: bool,
        liveness_pending: bool,
        cdp_candidates: Vec<CdpCandidate>,
        cdp_port_allowed: Option<bool>,
        cdp_probe_unavailable: bool,
        cdp_instance_unavailable: bool,
        cdp_hub_port: Option<u16>,
        cdp_eval_queue: Mutex<Vec<Result<Value, CdpEvalError>>>,
        cdp_eval_calls: Mutex<Vec<String>>,
        probe_count: AtomicUsize,
    }

    impl FakeEnv {
        fn empty() -> Self {
            Self {
                log_ports: Vec::new(),
                procs: Vec::new(),
                running: false,
                log_scan_pending: false,
                process_scan_pending: false,
                process_scan_unavailable: false,
                liveness_pending: false,
                cdp_candidates: Vec::new(),
                cdp_port_allowed: None,
                cdp_probe_unavailable: false,
                cdp_instance_unavailable: false,
                cdp_hub_port: None,
                cdp_eval_queue: Mutex::new(Vec::new()),
                cdp_eval_calls: Mutex::new(Vec::new()),
                probe_count: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl DesktopEnv for FakeEnv {
        async fn read_log_ports(&self) -> Vec<u16> {
            self.probe_count.fetch_add(1, Ordering::SeqCst);
            if self.log_scan_pending {
                return std::future::pending().await;
            }
            self.log_ports.clone()
        }
        async fn discover_processes(&self) -> DiscoveryResult<Vec<DiscoveredProcess>> {
            if self.process_scan_unavailable {
                return Err(DiscoveryUnavailable);
            }
            if self.process_scan_pending {
                return std::future::pending().await;
            }
            Ok(self.procs.clone())
        }
        async fn has_antigravity_running(&self) -> Option<bool> {
            if self.liveness_pending {
                return std::future::pending().await;
            }
            Some(self.running)
        }
        async fn read_cdp_candidates(&self) -> Vec<CdpCandidate> {
            self.cdp_candidates.clone()
        }
        async fn verify_cdp_port(
            &self,
            _probe_host: &str,
            _port: u16,
        ) -> DiscoveryResult<Option<ProcessInstance>> {
            if self.cdp_probe_unavailable {
                tokio::time::sleep(Duration::from_millis(50)).await;
                return Err(DiscoveryUnavailable);
            }
            if self.cdp_instance_unavailable {
                return checked_cdp_process_instance(
                    999,
                    Some("fixture".into()),
                    |_| Ok(true),
                    || None,
                );
            }
            Ok(
                (self.cdp_port_allowed != Some(false)).then_some(ProcessInstance {
                    pid: 999,
                    start_token: 1,
                }),
            )
        }
        async fn fetch_cdp_json(
            &self,
            http: &dyn HttpClient,
            probe_host: &str,
            port: u16,
            path: &str,
            _expected_owner: &ProcessInstance,
        ) -> Result<Value, LoopbackHttpErr> {
            let req = HttpRequest::get(format!("http://{probe_host}:{port}{path}"))
                .header("Accept", "application/json");
            fetch_loopback_json_inner(http, req, port, "Antigravity 本地调试接口").await
        }
        async fn eval_cdp(
            &self,
            ws_url: &str,
            _expr: &str,
            _expected_owner: &ProcessInstance,
            page: CdpPageScope,
        ) -> Result<Value, CdpEvalError> {
            let hub_port = match page {
                CdpPageScope::Workbench => None,
                CdpPageScope::WindowsHub { port, .. } => Some(port),
            };
            if hub_port != self.cdp_hub_port {
                return Err(CdpEvalError::UnverifiedPage);
            }
            self.cdp_eval_calls.lock().unwrap().push(ws_url.to_string());
            let mut q = self.cdp_eval_queue.lock().unwrap();
            if q.is_empty() {
                Err(CdpEvalError::Transport)
            } else {
                q.remove(0)
            }
        }
        async fn post_ls_rpc(
            &self,
            http: &dyn HttpClient,
            ep: &LsEndpoint,
            method: &str,
            body: &Value,
        ) -> Result<Value, SourceError> {
            post_ls_rpc_via_http(http, ep, method, body).await
        }
    }

    #[cfg(not(target_os = "android"))]
    async fn read_unmasked_client_ws_frame(
        sock: &mut tokio::net::TcpStream,
    ) -> Option<(u8, String)> {
        use tokio::io::AsyncReadExt;
        let mut h2 = [0u8; 2];
        if sock.read_exact(&mut h2).await.is_err() {
            return None;
        }
        let opcode = h2[0] & 0x0f;
        let masked = (h2[1] & 0x80) != 0;
        let len = match h2[1] & 0x7f {
            126 => {
                let mut b = [0u8; 2];
                sock.read_exact(&mut b).await.ok()?;
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0u8; 8];
                sock.read_exact(&mut b).await.ok()?;
                u64::from_be_bytes(b) as usize
            }
            n => n as usize,
        };
        let mut mask = [0u8; 4];
        if masked {
            sock.read_exact(&mut mask).await.ok()?;
        }
        let mut payload = vec![0u8; len];
        if len > 0 {
            sock.read_exact(&mut payload).await.ok()?;
        }
        if masked {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
        }
        Some((opcode, String::from_utf8_lossy(&payload).into_owned()))
    }

    #[cfg(not(target_os = "android"))]
    async fn write_server_ws_text(sock: &mut tokio::net::TcpStream, msg: &[u8]) {
        use tokio::io::AsyncWriteExt;
        if msg.len() < 126 {
            sock.write_all(&[0x81, msg.len() as u8]).await.unwrap();
        } else {
            sock.write_all(&[0x81, 126]).await.unwrap();
            sock.write_all(&(msg.len() as u16).to_be_bytes())
                .await
                .unwrap();
        }
        sock.write_all(msg).await.unwrap();
    }

    const SAMPLE_SUMMARY: &str = r#"{
        "groups": [
            {
                "displayName": "Gemini",
                "buckets": [
                    {"bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.85, "resetTime": "2026-11-29T18:00:00Z"},
                    {"bucketId": "gemini-weekly", "window": "weekly", "remainingFraction": 0.62, "resetTime": "2026-12-06T00:00:00Z"}
                ]
            },
            {
                "displayName": "Claude / GPT",
                "buckets": [
                    {"bucketId": "3p-5h", "window": "5h", "remainingFraction": 0.40, "resetTime": "2026-11-29T17:00:00Z"},
                    {"bucketId": "3p-weekly", "window": "weekly", "remainingFraction": 0.90}
                ]
            }
        ]
    }"#;

    const SAMPLE_USER_STATUS: &str = r#"{
        "userStatus": {
            "email": "user@example.com",
            "cascadeModelConfigData": {
                "clientModelConfigs": [
                    {
                        "label": "Gemini 3 Pro",
                        "modelId": "gemini-3-pro",
                        "quotaInfo": {"remainingFraction": 0.75, "resetTime": "2026-11-29T18:00:00Z"}
                    },
                    {
                        "label": "Gemini 3 Flash",
                        "modelId": "gemini-3-flash",
                        "quotaInfo": {"remainingFraction": 0.92}
                    },
                    {
                        "label": "Claude Sonnet 4.5",
                        "modelId": "claude-sonnet-4-5",
                        "quotaInfo": {"remainingFraction": 0.50, "window": "weekly"}
                    }
                ]
            }
        }
    }"#;

    const CDP_VERSION_9229: &str = r#"{"Browser":"Chrome/120.0.0.0","webSocketDebuggerUrl":"ws://127.0.0.1:9229/devtools/browser/ag1"}"#;
    const CDP_VERSION_9333: &str = r#"{"Browser":"Electron/32.0.0","webSocketDebuggerUrl":"ws://127.0.0.1:9333/devtools/browser/ag2"}"#;

    fn sample_ls_proc(pid: u32, port: u16, host: &str, token: &str) -> DiscoveredProcess {
        DiscoveredProcess {
            pid,
            name: "language_server_windows_x64.exe".into(),
            exe_path: r"C:\Users\u\AppData\Local\Programs\antigravity\resources\app\extensions\antigravity\bin\language_server_windows_x64.exe".into(),
            command_line: format!(
                r#""language_server_windows_x64.exe" --app_data_dir antigravity --standalone --csrf_token "{token}""#
            ),
            command_args: None,
            ports: vec![ListenEndpoint {
                port,
                host: host.into(),
            }],
            hub_port: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn r7_discovery_uses_completed_evidence_and_never_confirms_absence_on_timeout() {
        let mut proc = sample_ls_proc(1, 43123, "127.0.0.1", "fixture");
        proc.hub_port = Some(43123);
        let found_hub = FakeEnv {
            log_scan_pending: true,
            procs: vec![proc],
            ..FakeEnv::empty()
        };
        let rows = query_with_env(&found_hub, &MockHttp::ok(SAMPLE_SUMMARY))
            .await
            .expect("日志超时不应丢掉已核实的 Hub 端口");
        assert_eq!(rows.len(), 4);

        for env in [
            FakeEnv {
                log_ports: vec![43123],
                process_scan_pending: true,
                running: true,
                ..FakeEnv::empty()
            },
            FakeEnv {
                log_scan_pending: true,
                procs: vec![sample_ls_proc(1, 43123, "127.0.0.1", "fixture")],
                ..FakeEnv::empty()
            },
            FakeEnv {
                liveness_pending: true,
                ..FakeEnv::empty()
            },
        ] {
            let err = query_with_env(&env, &MockHttp::ok("{}")).await.unwrap_err();
            assert!(err.is_transient(), "发现超时不等于未运行或未配置：{err}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn review_listener_verification_timeout_cannot_confirm_port_is_absent() {
        let mut env = FakeEnv {
            running: true,
            cdp_probe_unavailable: true,
            cdp_candidates: vec![CdpCandidate {
                port: 43123,
                browser_ws_path: Some("/devtools/browser/fixture".into()),
                explicit: false,
            }],
            ..FakeEnv::empty()
        };
        let start = tokio::time::Instant::now();
        let err = query_with_env(&env, &MockHttp::ok("{}")).await.unwrap_err();
        assert!(err.is_transient(), "内层监听核验超时应该可重试");
        assert_eq!(start.elapsed(), Duration::from_millis(100));

        env.cdp_probe_unavailable = false;
        env.cdp_port_allowed = Some(false);
        let absent = query_with_env(&env, &MockHttp::ok("{}")).await.unwrap_err();
        assert!(!absent.is_transient(), "已确认无可信监听时才给配置提示");
    }

    #[tokio::test(start_paused = true)]
    async fn review_failed_process_enumeration_is_not_a_complete_empty_scan() {
        let env = FakeEnv {
            process_scan_unavailable: true,
            running: true,
            ..FakeEnv::empty()
        };
        let err = query_with_env(&env, &MockHttp::ok("{}")).await.unwrap_err();
        assert!(err.is_transient(), "进程枚举失败不代表旧版服务未配置");
    }

    #[tokio::test(start_paused = true)]
    async fn review_r2_found_listener_with_unreadable_identity_is_transient() {
        assert!(checked_cdp_process_instance(999, None, |_| Ok(true), || Some(1)).is_err());
        assert!(
            checked_cdp_process_instance(
                999,
                Some("wrong product".into()),
                |_| Ok(false),
                || { panic!("产品被拒绝，不继续读进程启动时间") }
            )
            .unwrap()
            .is_none()
        );
        let env = FakeEnv {
            running: true,
            cdp_instance_unavailable: true,
            cdp_candidates: vec![CdpCandidate {
                port: 43123,
                browser_ws_path: Some("/devtools/browser/fixture".into()),
                explicit: false,
            }],
            ..FakeEnv::empty()
        };
        assert!(
            query_with_env(&env, &MockHttp::ok("{}"))
                .await
                .unwrap_err()
                .is_transient()
        );
    }

    #[cfg(not(target_os = "android"))]
    #[tokio::test]
    async fn r7_unavailable_peer_verifier_is_transient_without_writing_request() {
        use tokio::io::AsyncReadExt as _;

        for timeout in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let ep = LsEndpoint {
                port: listener.local_addr().unwrap().port(),
                host: "127.0.0.1".into(),
                csrf_token: "fixture".into(),
                pid: 1,
            };
            let accepted = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut received = Vec::new();
                socket.read_to_end(&mut received).await.unwrap();
                received
            });
            let entered = std::sync::atomic::AtomicBool::new(false);
            let err = desktop::send_verified_ls_http_rpc_with(
                &ep,
                "RetrieveUserQuotaSummary",
                &json!({}),
                |_, _| async {
                    entered.store(true, Ordering::SeqCst);
                    if timeout {
                        // 暂停虚拟时钟前已建立 TCP，确保命中核验超时而非建连超时。
                        tokio::time::pause();
                        return std::future::pending().await;
                    }
                    Err(desktop::PeerVerificationUnavailable)
                },
            )
            .await
            .unwrap_err();
            assert!(entered.load(Ordering::SeqCst));
            assert!(accepted.await.unwrap().is_empty());
            assert!(err.is_transient(), "核验未完成不等于确认归属不符：{err:?}");
        }
    }

    #[test]
    fn r7_invalid_csrf_controls_are_rejected_without_echo() {
        for ch in ['\r', '\n', '\0', '\u{001f}', '\u{007f}'] {
            let marker = "synthetic-header-value";
            let token = format!("{marker}{ch}end");
            let mut process = sample_ls_proc(1, 43123, "127.0.0.1", "fixture");
            process.command_args = Some(vec![
                "language_server_windows_x64.exe".into(),
                "--standalone".into(),
                "--csrf_token".into(),
                token.clone(),
            ]);
            assert!(select_ls_endpoint(&[43123], &[process]).is_none());
            let endpoint = LsEndpoint {
                port: 43123,
                host: "127.0.0.1".into(),
                csrf_token: token,
                pid: 1,
            };
            let Err(err) = build_ls_rpc_request(&endpoint, "GetUserStatus", &json!({})) else {
                panic!("非法头值不能构造任何请求");
            };
            assert!(!err.is_transient());
            assert!(!err.message().contains(marker));
        }
    }

    /// 契约：路径 1 通过日志端口与 --csrf_token 直连 LS HTTP 解析多池多窗口，且 `%` 不设 `remaining`。
    #[tokio::test]
    async fn path1_ls_http_parses_multi_pool_and_windows() {
        let env = FakeEnv {
            log_ports: vec![43123],
            procs: vec![sample_ls_proc(1001, 43123, "127.0.0.1", "secret-csrf-xyz")],
            running: true,
            ..FakeEnv::empty()
        };
        let http = MockHttp::ok(SAMPLE_SUMMARY);
        let rows = query_with_env(&env, &http).await.unwrap();

        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows[0].plan_name.as_deref(),
            Some("Antigravity（Gemini · 5h）")
        );
        assert_eq!(rows[0].remaining, None);
        assert_eq!(crate::remaining_percent(&rows[0]), Some(85.0));
        assert!((rows[0].used.unwrap() - 15.0).abs() < 1e-6);
        assert_eq!(rows[0].unit.as_deref(), Some("%"));
        assert_eq!(
            rows[0]
                .extra
                .as_ref()
                .and_then(|v| v.get("pool_id"))
                .and_then(Value::as_str),
            Some("inferred-gemini")
        );

        assert_eq!(
            rows[1].plan_name.as_deref(),
            Some("Antigravity（Gemini · week）")
        );
        assert_eq!(crate::remaining_percent(&rows[1]), Some(62.0));
        assert_eq!(
            rows[2].plan_name.as_deref(),
            Some("Antigravity（Claude / GPT · 5h）")
        );
        assert_eq!(crate::remaining_percent(&rows[2]), Some(40.0));
        assert_eq!(
            rows[3].plan_name.as_deref(),
            Some("Antigravity（Claude / GPT · week）")
        );
        assert_eq!(crate::remaining_percent(&rows[3]), Some(90.0));

        let reqs = http.captured_requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            reqs[0].url,
            "http://127.0.0.1:43123/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary"
        );
        assert!(
            reqs[0]
                .headers
                .iter()
                .any(|(k, v)| k == "x-codeium-csrf-token" && v == "secret-csrf-xyz")
        );
        assert!(env.cdp_eval_calls.lock().unwrap().is_empty());
    }

    /// 契约：路径 1 的 RetrieveUserQuotaSummary 空池时回退 GetUserStatus 的 clientModelConfigs。
    #[tokio::test]
    async fn path1_falls_back_to_get_user_status_when_summary_empty() {
        let env = FakeEnv {
            log_ports: vec![41000],
            procs: vec![DiscoveredProcess {
                pid: 2002,
                name: "agy.exe".into(),
                exe_path: r"C:\Apps\Antigravity\agy.exe".into(),
                command_line: "agy --hub --hub-port=41000 --csrf_token=tok-abc".into(),
                command_args: None,
                ports: vec![ListenEndpoint {
                    port: 41000,
                    host: "127.0.0.1".into(),
                }],
                hub_port: Some(41000),
            }],
            running: true,
            ..FakeEnv::empty()
        };
        let http = MockHttp::seq(&[(200, r#"{"groups":[]}"#), (200, SAMPLE_USER_STATUS)]);
        let rows = query_with_env(&env, &http).await.unwrap();

        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].plan_name.as_deref(),
            Some("Antigravity（Gemini · 5h）")
        );
        assert_eq!(crate::remaining_percent(&rows[0]), Some(75.0));
        assert_eq!(
            rows[1].plan_name.as_deref(),
            Some("Antigravity（Claude / GPT · week）")
        );
        assert_eq!(crate::remaining_percent(&rows[1]), Some(50.0));
    }

    /// 安全契约：未知端口归属（ports 为空）、非 Antigravity 同名进程、日志旧端口未确认归属、
    /// 及未监听的 hub_port 一律拒绝发送 `x-codeium-csrf-token`。
    #[tokio::test]
    async fn never_sends_csrf_token_without_confirmed_port_ownership_and_identity() {
        let env = FakeEnv {
            log_ports: vec![55555],
            procs: vec![
                // 1) 无端口归属证据（权限不足或探测失败）
                DiscoveredProcess {
                    pid: 1,
                    name: "language_server_windows_x64.exe".into(),
                    exe_path: r"C:\Users\u\Antigravity\language_server_windows_x64.exe".into(),
                    command_line: "--app_data_dir antigravity --standalone --csrf_token secret-a"
                        .into(),
                    command_args: None,
                    ports: vec![],
                    hub_port: Some(55555),
                },
                // 2) 非 Antigravity 进程（e.g. Windsurf/Rust LS），即便端口一致也不能发
                DiscoveredProcess {
                    pid: 2,
                    name: "language_server_other.exe".into(),
                    exe_path: r"C:\Apps\OtherIDE\language_server_other.exe".into(),
                    command_line: "language_server_other --standalone --csrf_token secret-b".into(),
                    command_args: None,
                    ports: vec![ListenEndpoint {
                        port: 55555,
                        host: "127.0.0.1".into(),
                    }],
                    hub_port: None,
                },
            ],
            running: true,
            ..FakeEnv::empty()
        };
        let http = MockHttp::ok(SAMPLE_SUMMARY);
        let err = query_with_env(&env, &http).await.unwrap_err();
        assert!(!err.is_transient());
        assert!(
            http.captured_requests().is_empty(),
            "绝不向未核实端口发 LS HTTP"
        );
    }

    /// 安全契约：仅 IPv6 `[::1]` 监听的 LS 进程不得连接 `127.0.0.1`，应连接 `[::1]`。
    #[tokio::test]
    async fn ipv6_only_ls_listener_connects_to_ipv6_loopback() {
        let env = FakeEnv {
            log_ports: vec![43999],
            procs: vec![sample_ls_proc(9, 43999, "[::1]", "tok-v6")],
            running: true,
            ..FakeEnv::empty()
        };
        let http = MockHttp::ok(SAMPLE_SUMMARY);
        let rows = query_with_env(&env, &http).await.unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(
            http.captured_requests()[0].url,
            "http://[::1]:43999/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary"
        );
    }

    /// 安全契约：遇到 HTTP 302 重定向不发起第二跳且拒绝。
    #[tokio::test]
    async fn ls_http_rejects_redirect() {
        let env = FakeEnv {
            log_ports: vec![43123],
            procs: vec![sample_ls_proc(1, 43123, "127.0.0.1", "tok")],
            running: true,
            ..FakeEnv::empty()
        };
        let http = MockHttp::seq(&[(302, ""), (302, "")]);
        let err = query_with_env(&env, &http).await.unwrap_err();
        assert!(!err.is_transient());
    }

    /// 契约：Antigravity v2.34.0+ 隐藏 --csrf_token 时，自动降级走路径 2（CDP）。
    #[tokio::test]
    async fn path2_cdp_fallback_when_csrf_hidden() {
        let summary_val: Value = serde_json::from_str(SAMPLE_SUMMARY).unwrap();
        let env = FakeEnv {
            log_ports: vec![41000],
            procs: vec![DiscoveredProcess {
                pid: 3003,
                name: "language_server_windows_x64.exe".into(),
                exe_path: r"C:\Apps\Antigravity\language_server_windows_x64.exe".into(),
                command_line:
                    "language_server_windows_x64.exe --standalone --app_data_dir antigravity".into(),
                command_args: None,
                ports: vec![ListenEndpoint {
                    port: 41000,
                    host: "127.0.0.1".into(),
                }],
                hub_port: None,
            }],
            running: true,
            cdp_candidates: vec![CdpCandidate {
                port: 9229,
                browser_ws_path: Some("/devtools/browser/ag1".into()),
                explicit: false,
            }],
            cdp_eval_queue: Mutex::new(vec![Ok(json!({
                "ok": true,
                "summary": summary_val,
                "userStatus": null
            }))]),
            ..FakeEnv::empty()
        };
        let http = MockHttp::seq(&[
            (200, CDP_VERSION_9229),
            (
                200,
                r#"[
                    {"id": "1", "type": "page", "url": "devtools://devtools/bundled/inspector.html", "webSocketDebuggerUrl": "ws://127.0.0.1:9229/devtools/page/1"},
                    {"id": "x", "type": "page", "title": "Antigravity", "url": "vscode-file://vscode-app/workbench.html", "webSocketDebuggerUrl": "ws://127.0.0.1:9999/devtools/page/cross"},
                    {"id": "2", "type": "page", "title": "Antigravity", "url": "vscode-file://vscode-app/workbench.html", "webSocketDebuggerUrl": "ws://127.0.0.1:9229/devtools/page/2"}
                ]"#,
            ),
        ]);
        let rows = query_with_env(&env, &http).await.unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(
            env.cdp_eval_calls.lock().unwrap().as_slice(),
            ["ws://127.0.0.1:9229/devtools/page/2"]
        );
    }

    /// 安全与多实例契约：`DevToolsActivePort` 实例路径不匹配（端口被其他浏览器复用）或首候选死端口时，
    /// 跳过错实例/死端口并安全切到后续合法候选，不向错实例发送 eval。
    #[tokio::test]
    async fn cdp_skips_mismatched_browser_instance_and_picks_next_candidate() {
        let summary_val: Value = serde_json::from_str(SAMPLE_SUMMARY).unwrap();
        let env = FakeEnv {
            running: true,
            cdp_candidates: vec![
                CdpCandidate {
                    port: 9229,
                    browser_ws_path: Some("/devtools/browser/expected-old".into()),
                    explicit: false,
                },
                CdpCandidate {
                    port: 9333,
                    browser_ws_path: Some("/devtools/browser/ag2".into()),
                    explicit: false,
                },
            ],
            cdp_eval_queue: Mutex::new(vec![Ok(json!({
                "ok": true,
                "summary": summary_val,
                "userStatus": null
            }))]),
            ..FakeEnv::empty()
        };
        struct SkipMismatchHttp;
        #[async_trait]
        impl HttpClient for SkipMismatchHttp {
            async fn execute(
                &self,
                req: HttpRequest,
            ) -> Result<crate::http::HttpResponse, HttpError> {
                let body = match req.url.as_str() {
                    // 第一个候选 /json/version 返回的是另一个 UUID 实例 -> 跳过
                    "http://127.0.0.1:9229/json/version" => {
                        r#"{"Browser":"Chrome/120.0.0.0","webSocketDebuggerUrl":"ws://127.0.0.1:9229/devtools/browser/other-app"}"#
                    }
                    // 第二个候选实例匹配
                    "http://127.0.0.1:9333/json/version" => CDP_VERSION_9333,
                    "http://127.0.0.1:9333/json/list" => {
                        r#"[{"id": "p1", "type": "page", "url": "app://antigravity/index.html", "webSocketDebuggerUrl": "ws://127.0.0.1:9333/devtools/page/p1"}]"#
                    }
                    _ => return Err(HttpError::Network("connection refused".into())),
                };
                Ok(crate::http::HttpResponse {
                    status: 200,
                    body: body.to_string(),
                    raw: Vec::new(),
                })
            }
        }
        let rows = query_with_env(&env, &SkipMismatchHttp).await.unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(
            env.cdp_eval_calls.lock().unwrap().as_slice(),
            ["ws://127.0.0.1:9333/devtools/page/p1"]
        );
    }

    /// 契约：路径 2 中 RetrieveUserQuotaSummary 空/不可用时，使用同一响应的 userStatus 兜底。
    #[tokio::test]
    async fn path2_uses_user_status_fallback_inside_eval_result() {
        let us_val: Value = serde_json::from_str(SAMPLE_USER_STATUS).unwrap();
        let env = FakeEnv {
            cdp_candidates: vec![CdpCandidate {
                port: 9333,
                browser_ws_path: Some("/devtools/browser/ag2".into()),
                explicit: false,
            }],
            cdp_eval_queue: Mutex::new(vec![Ok(json!({
                "ok": true,
                "summary": null,
                "userStatus": us_val
            }))]),
            ..FakeEnv::empty()
        };
        let http = MockHttp::seq(&[
            (200, CDP_VERSION_9333),
            (
                200,
                r#"[{"id": "p1", "type": "page", "url": "app://antigravity/index.html", "webSocketDebuggerUrl": "ws://127.0.0.1:9333/devtools/page/p1"}]"#,
            ),
        ]);
        let rows = query_with_env(&env, &http).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(crate::remaining_percent(&rows[0]), Some(75.0));
        assert_eq!(crate::remaining_percent(&rows[1]), Some(50.0));
    }

    /// 契约：路径 1 5xx 等短暂故障不误报“缺少 --remote-debugging-port=0”，应保留瞬时错误以触发重试与 keep-last-good。
    #[tokio::test]
    async fn transient_failure_on_verified_instance_stays_transient() {
        let env = FakeEnv {
            log_ports: vec![43123],
            procs: vec![sample_ls_proc(1, 43123, "127.0.0.1", "tok")],
            running: true,
            ..FakeEnv::empty()
        };
        let http = MockHttp::seq(&[(503, "busy"), (503, "busy")]);
        let err = query_with_env(&env, &http).await.unwrap_err();
        assert!(
            err.is_transient(),
            "临时 503 不得降级成确定性配置提示：{err}"
        );

        // CDP 遇到 WS 超时同样保持瞬时（即使前一目标 NotReady、后一目标 Timeout，也不得覆盖进日志）
        let cdp_env = FakeEnv {
            running: true,
            cdp_candidates: vec![CdpCandidate {
                port: 9229,
                browser_ws_path: Some("/devtools/browser/ag1".into()),
                explicit: false,
            }],
            cdp_eval_queue: Mutex::new(vec![Err(CdpEvalError::Timeout)]),
            ..FakeEnv::empty()
        };
        let cdp_http = MockHttp::seq(&[
            (200, CDP_VERSION_9229),
            (
                200,
                r#"[{"id":"1","type":"page","url":"vscode-file://vscode-app/workbench.html","webSocketDebuggerUrl":"ws://127.0.0.1:9229/devtools/page/1"}]"#,
            ),
        ]);
        let err = query_with_env(&cdp_env, &cdp_http).await.unwrap_err();
        assert!(err.is_transient(), "CDP 超时应返回瞬时错误：{err}");
    }

    /// 契约：多目标循环中一目标未就绪 + 另一目标报错，外部绝不泄漏任何底层路径/异常/WS URL。
    #[tokio::test]
    async fn cdp_multi_target_failure_never_leaks_raw_messages() {
        let env = FakeEnv {
            running: true,
            cdp_candidates: vec![CdpCandidate {
                port: 9229,
                browser_ws_path: Some("/devtools/browser/ag1".into()),
                explicit: false,
            }],
            cdp_eval_queue: Mutex::new(vec![
                Ok(json!({ "ok": false, "error": "renderer_ls_unavailable" })),
                Err(CdpEvalError::RemoteError),
            ]),
            ..FakeEnv::empty()
        };
        let http = MockHttp::seq(&[
            (200, CDP_VERSION_9229),
            (
                200,
                r#"[
                    {"id":"1","type":"page","url":"vscode-file://vscode-app/workbench.html","webSocketDebuggerUrl":"ws://127.0.0.1:9229/devtools/page/1"},
                    {"id":"2","type":"page","url":"app://antigravity/index.html","webSocketDebuggerUrl":"ws://127.0.0.1:9229/devtools/page/2"}
                ]"#,
            ),
        ]);
        let err = query_with_env(&env, &http).await.unwrap_err();
        assert!(!err.message().contains("9229"));
        assert!(!err.message().contains("devtools"));
        assert_eq!(err.detail(), None);
    }

    /// 契约：15s 进程内缓存合并并发请求，到期后刷新，且失败结果绝不入缓存。
    #[tokio::test(start_paused = true)]
    async fn quota_cache_coalesces_expires_and_skips_failures() {
        let cache = QuotaCache::default();
        let bad_env = FakeEnv::empty();
        let dummy_http = MockHttp::ok("{}");
        assert!(
            query_with_cache(&cache, &bad_env, &dummy_http, false)
                .await
                .is_err()
        );

        // 失败未入缓存，随后健康环境立刻可查到
        let good_env = FakeEnv {
            log_ports: vec![43123],
            procs: vec![sample_ls_proc(1, 43123, "127.0.0.1", "tok")],
            running: true,
            ..FakeEnv::empty()
        };
        let http = MockHttp::ok(SAMPLE_SUMMARY);
        let (r1, r2) = tokio::join!(
            query_with_cache(&cache, &good_env, &http, false),
            query_with_cache(&cache, &good_env, &http, false),
        );
        assert_eq!(r1.unwrap().len(), 4);
        assert_eq!(r2.unwrap().len(), 4);
        assert_eq!(
            good_env.probe_count.load(Ordering::SeqCst),
            1,
            "并发应合并为单次发现与请求"
        );

        // 14 秒内命中缓存
        tokio::time::advance(Duration::from_secs(14)).await;
        let _ = query_with_cache(&cache, &good_env, &http, false)
            .await
            .unwrap();
        assert_eq!(good_env.probe_count.load(Ordering::SeqCst), 1);

        // 越过 15 秒 TTL 后重新发现与查询
        tokio::time::advance(Duration::from_secs(2)).await;
        let _ = query_with_cache(&cache, &good_env, &http, false)
            .await
            .unwrap();
        assert_eq!(good_env.probe_count.load(Ordering::SeqCst), 2);
    }

    /// 契约：客户端未运行时返回明确确定性引导错误（指引启动与配置）。
    #[tokio::test]
    async fn deterministic_error_when_client_not_running() {
        let env = FakeEnv::empty();
        let http = MockHttp::ok("{}");
        let err = query_with_env(&env, &http).await.unwrap_err();
        assert!(!err.is_transient());
        assert!(err.message().contains("未检测到运行中的 Antigravity"));
    }

    /// 契约：客户端已运行但既无 --csrf_token 又无可用调试端口时提示 --remote-debugging-port=0。
    #[tokio::test]
    async fn deterministic_error_when_running_without_cdp_port() {
        let env = FakeEnv {
            running: true,
            ..FakeEnv::empty()
        };
        let http = MockHttp::ok("{}");
        let err = query_with_env(&env, &http).await.unwrap_err();
        assert!(!err.is_transient());
        assert!(err.message().contains("--remote-debugging-port=0"));
    }

    #[tokio::test]
    async fn desktop_region_guidance_survives_local_service_fallback() {
        let env = FakeEnv {
            log_ports: vec![43123],
            procs: vec![sample_ls_proc(1, 43123, "127.0.0.1", "fixture")],
            running: true,
            ..FakeEnv::empty()
        };
        for (status, body, region) in [
            (
                403,
                r#"{"code":"permission_denied","message":"Your location is not eligible for this service (fixture-private)"}"#,
                true,
            ),
            (
                400,
                r#"{"code":"failed_precondition","message":"fixture-private","details":[{"reason":"LOCATION_NOT_ELIGIBLE"}]}"#,
                true,
            ),
            (
                403,
                r#"{"code":"permission_denied","message":"fixture-private other access error"}"#,
                false,
            ),
            (
                503,
                r#"{"message":"not currently available in your location (fixture-private)"}"#,
                true,
            ),
            (
                503,
                r#"{"message":"Temporarily unavailable (fixture-private)"}"#,
                false,
            ),
        ] {
            let http = MockHttp::seq(&[(status, body), (200, "{}")]);
            let err = query_with_env(&env, &http).await.unwrap_err();
            assert_eq!(
                err.message().contains("检查网络代理是否可用"),
                region,
                "{err}"
            );
            assert_eq!(err.is_transient(), status == 503);
            assert!(!err.message().contains("fixture-private"));
            assert_eq!(err.detail(), None);
        }
        let http = MockHttp::seq(&[
            (
                403,
                r#"{"message":"not currently available in your location"}"#,
            ),
            (200, SAMPLE_USER_STATUS),
        ]);
        let rows = query_with_env(&env, &http).await.unwrap();
        assert!(has_active_usage_rows(&rows), "地区提示不应阻断仍可用的回退");
    }

    #[tokio::test]
    async fn reports_discovered_cdp_configuration_without_a_verified_instance() {
        let env = FakeEnv {
            running: true,
            cdp_candidates: vec![CdpCandidate {
                port: 43123,
                browser_ws_path: Some("/devtools/browser/fixture".into()),
                explicit: false,
            }],
            cdp_port_allowed: Some(false),
            ..FakeEnv::empty()
        };
        let http = MockHttp::seq(&[]);
        let err = query_with_env(&env, &http).await.unwrap_err();
        assert!(!err.is_transient());
        assert!(
            err.message().contains("找到 Antigravity 的调试端口配置"),
            "{err}"
        );
        assert!(err.message().contains("未能确认对应"), "{err}");
        assert!(!err.message().contains("未检测到调试端口"), "{err}");
        assert!(http.captured_requests().is_empty());
    }

    #[tokio::test]
    async fn cdp_without_main_window_explains_tray_and_minimized_recovery() {
        let env = FakeEnv {
            running: true,
            cdp_candidates: vec![CdpCandidate {
                port: 9229,
                browser_ws_path: Some("/devtools/browser/ag1".into()),
                explicit: false,
            }],
            ..FakeEnv::empty()
        };
        let http = MockHttp::seq(&[(200, CDP_VERSION_9229), (200, "[]")]);
        let err = query_with_env(&env, &http).await.unwrap_err();
        assert!(!err.is_transient());
        let message = err.message();
        assert!(message.contains("未找到可查询的主窗口"), "{message}");
        assert!(message.contains("关闭到托盘，请重新打开"), "{message}");
        assert!(
            message.contains("若窗口在后台或已最小化，可先恢复"),
            "{message}"
        );
        assert!(message.contains("等加载完成后再刷新"), "{message}");
        assert!(env.cdp_eval_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn unverified_desktop_window_reports_tray_and_minimized_recovery() {
        let env = FakeEnv {
            running: true,
            cdp_candidates: vec![CdpCandidate {
                port: 9229,
                browser_ws_path: Some("/devtools/browser/ag1".into()),
                explicit: false,
            }],
            cdp_eval_queue: Mutex::new(vec![Err(CdpEvalError::UnverifiedPage)]),
            ..FakeEnv::empty()
        };
        let http = MockHttp::seq(&[
            (200, CDP_VERSION_9229),
            (
                200,
                r#"[{"id":"p1","type":"page","url":"app://antigravity/index.html","webSocketDebuggerUrl":"ws://127.0.0.1:9229/devtools/page/p1"}]"#,
            ),
        ]);
        let err = query_with_env(&env, &http).await.unwrap_err();
        assert!(!err.is_transient());
        assert!(err.message().contains("关闭到托盘"), "{err}");
        assert!(err.message().contains("在后台或已最小化"), "{err}");
        assert!(!err.message().contains("地区"), "{err}");
    }

    #[tokio::test]
    async fn disabled_cli_quota_does_not_preempt_active_desktop_quota() {
        let disabled = || async {
            parse_quota_summary(&json!({"groups": [{"groupId": "gemini", "disabled": true}]}))
                .map_err(SourceError::from)
        };
        let env = FakeEnv {
            log_ports: vec![43123],
            procs: vec![sample_ls_proc(1, 43123, "127.0.0.1", "fixture")],
            ..FakeEnv::empty()
        };
        let http = MockHttp::ok(SAMPLE_SUMMARY);
        let deadline = tokio::time::Instant::now() + TOTAL_QUERY_BUDGET;
        let rows = query_preferred_sources(
            true,
            deadline,
            disabled(),
            query_with_deadline(&env, &http, deadline),
        )
        .await
        .unwrap();
        assert!(has_active_usage_rows(&rows));
        assert_eq!(
            rows[0].extra.as_ref().unwrap()["antigravity_source"],
            "desktop"
        );

        let rows = query_preferred_sources(true, deadline, disabled(), async {
            Err(QueryError::deterministic("未找到可查询的主窗口").into())
        })
        .await
        .unwrap();
        assert!(is_disabled_only_sentinel(&rows));
        assert_eq!(rows[0].extra.as_ref().unwrap()["antigravity_source"], "cli");
    }

    #[tokio::test]
    async fn region_guidance_is_shown_once_when_cli_and_desktop_both_report_it() {
        let env = FakeEnv {
            running: true,
            cdp_candidates: vec![CdpCandidate {
                port: 9229,
                browser_ws_path: Some("/devtools/browser/ag1".into()),
                explicit: false,
            }],
            cdp_eval_queue: Mutex::new(vec![Ok(json!({"ok":false,"error":"region_unavailable"}))]),
            ..FakeEnv::empty()
        };
        let http = MockHttp::seq(&[
            (200, CDP_VERSION_9229),
            (
                200,
                r#"[{"id":"p1","type":"page","url":"app://antigravity/index.html","webSocketDebuggerUrl":"ws://127.0.0.1:9229/devtools/page/p1"}]"#,
            ),
        ]);
        let deadline = tokio::time::Instant::now() + TOTAL_QUERY_BUDGET;
        let err = query_preferred_sources(
            true,
            deadline,
            async { Err(SourceError::RegionUnavailable { transient: false }) },
            query_with_deadline(&env, &http, deadline),
        )
        .await
        .unwrap_err();
        assert!(!err.is_transient());
        assert!(err.message().contains("CLI 和桌面客户端"));
        assert_eq!(err.message().matches("检查网络代理是否可用").count(), 1);
        assert!(err.message().contains("是否开启 TUN 模式"));
        assert!(
            err.message()
                .contains("我已经开启了代理，但是Antigravity仍显示地区不可用，如何解决")
        );
        assert_eq!(err.detail(), None);
    }

    #[tokio::test]
    async fn desktop_region_guidance_does_not_suppress_transient_retry() {
        let env = FakeEnv {
            running: true,
            cdp_candidates: vec![CdpCandidate {
                port: 9229,
                browser_ws_path: Some("/devtools/browser/ag1".into()),
                explicit: false,
            }],
            cdp_eval_queue: Mutex::new(vec![
                Ok(json!({"ok":false,"error":"region_unavailable"})),
                Err(CdpEvalError::Timeout),
            ]),
            ..FakeEnv::empty()
        };
        let http = MockHttp::seq(&[
            (200, CDP_VERSION_9229),
            (
                200,
                r#"[
                {"id":"p1","type":"page","url":"app://antigravity/index.html","webSocketDebuggerUrl":"ws://127.0.0.1:9229/devtools/page/p1"},
                {"id":"p2","type":"page","url":"app://antigravity/index.html","webSocketDebuggerUrl":"ws://127.0.0.1:9229/devtools/page/p2"}
            ]"#,
            ),
        ]);
        let err = query_with_env(&env, &http).await.unwrap_err();
        assert!(err.is_transient(), "{err}");
        assert!(
            err.message()
                .contains("Antigravity 桌面客户端报告当前地区不可用"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn official_cli_preference_succeeds_without_any_desktop_instance() {
        let env = FakeEnv::empty();
        let http = MockHttp::seq(&[]);
        let deadline = tokio::time::Instant::now() + TOTAL_QUERY_BUDGET;
        let cli = async {
            parse_quota_summary(&json!({"groups": [{
                "groupId": "gemini",
                "buckets": [{"window": "5h", "remainingFraction": 0.37}]
            }]}))
            .map_err(SourceError::from)
        };
        let rows = query_preferred_sources(
            true,
            deadline,
            cli,
            query_with_deadline(&env, &http, deadline),
        )
        .await
        .unwrap();
        assert_eq!(crate::remaining_percent(&rows[0]), Some(37.0));
        assert!(
            rows.iter()
                .all(|row| row.extra.as_ref().unwrap()["antigravity_source"] == "cli"),
            "CLI 成功必须让调用方知道实际来源"
        );
        assert_eq!(env.probe_count.load(Ordering::SeqCst), 0);
        assert!(http.captured_requests().is_empty());
    }

    #[tokio::test]
    async fn official_cli_preference_falls_back_to_local_service_then_window() {
        let service_env = FakeEnv {
            log_ports: vec![43123],
            procs: vec![sample_ls_proc(1, 43123, "127.0.0.1", "fixture")],
            ..FakeEnv::empty()
        };
        let window_env = FakeEnv {
            running: true,
            cdp_candidates: vec![CdpCandidate {
                port: 9229,
                browser_ws_path: Some("/devtools/browser/ag1".into()),
                explicit: false,
            }],
            cdp_eval_queue: Mutex::new(vec![Ok(json!({
                "ok": true,
                "summary": serde_json::from_str::<Value>(SAMPLE_SUMMARY).unwrap()
            }))]),
            ..FakeEnv::empty()
        };
        let service_http = MockHttp::ok(SAMPLE_SUMMARY);
        let window_http = MockHttp::seq(&[
            (200, CDP_VERSION_9229),
            (
                200,
                r#"[{"id":"window","type":"page","url":"app://antigravity/index.html","webSocketDebuggerUrl":"ws://127.0.0.1:9229/devtools/page/window"}]"#,
            ),
        ]);
        let unavailable = || async { Err(QueryError::deterministic("CLI not available").into()) };
        let deadline = tokio::time::Instant::now() + TOTAL_QUERY_BUDGET;
        for (env, http) in [(&service_env, &service_http), (&window_env, &window_http)] {
            let rows = query_preferred_sources(
                true,
                deadline,
                unavailable(),
                query_with_deadline(env, http, deadline),
            )
            .await
            .unwrap();
            assert_eq!(rows.len(), 4);
            assert!(
                rows.iter()
                    .all(|row| row.extra.as_ref().unwrap()["antigravity_source"] == "desktop"),
                "两种桌面回退都必须标记实际来源"
            );
        }
        assert!(service_env.cdp_eval_calls.lock().unwrap().is_empty());
        assert_eq!(window_env.cdp_eval_calls.lock().unwrap().len(), 1);
    }

    /// 契约：官方 CLI 分支可用满 30 秒预算——实测 8.4~12 秒、高峰更久的
    /// `/usage` 不再被 6 秒上限误判成超时；这期间不得落入桌面兜底。
    #[tokio::test(start_paused = true)]
    async fn official_cli_may_take_up_to_thirty_seconds() {
        let deadline = tokio::time::Instant::now() + CLI_FALLBACK_QUERY_BUDGET;
        let started = tokio::time::Instant::now();
        let cli = async {
            tokio::time::sleep(Duration::from_secs(20)).await;
            parse_quota_summary(&json!({"groups": [{
                "groupId": "gemini",
                "buckets": [{"window": "5h", "remainingFraction": 0.37}]
            }]}))
            .map_err(SourceError::from)
        };
        let rows = query_preferred_sources(true, deadline, cli, async {
            panic!("CLI 预算内成功前不得启动桌面兜底")
        })
        .await
        .unwrap();
        assert_eq!(crate::remaining_percent(&rows[0]), Some(37.0));
        assert_eq!(rows[0].extra.as_ref().unwrap()["antigravity_source"], "cli");
        assert_eq!(started.elapsed(), Duration::from_secs(20));
    }

    /// 契约：CLI 超时只消耗自己的 30 秒，其后的桌面兜底仍保有原有份额
    /// （6 秒时代 14 − 6 = 8 秒，不因 CLI 放宽而缩水）；关闭 CLI 优先时
    /// CLI 路由绝不启动。
    #[tokio::test(start_paused = true)]
    async fn official_cli_timeout_leaves_desktop_fallback_its_own_share() {
        let deadline = tokio::time::Instant::now() + CLI_FALLBACK_QUERY_BUDGET;
        let mut desktop_polled_with = None;
        let err = query_preferred_sources(true, deadline, std::future::pending(), async {
            desktop_polled_with = Some(deadline - tokio::time::Instant::now());
            Err::<Vec<UsageData>, _>(QueryError::deterministic("desktop window unavailable").into())
        })
        .await
        .unwrap_err();
        assert!(err.is_transient());
        assert!(err.message().contains("CLI 查询超时"));
        assert!(err.message().contains("desktop window unavailable"));
        let share = desktop_polled_with.expect("CLI 超时后应轮询桌面兜底");
        assert!(
            share + Duration::from_millis(50) >= DESKTOP_FALLBACK_SHARE,
            "桌面兜底份额被 CLI 侵占：剩余 {share:?}"
        );

        // 份额内的慢桌面兜底仍能成功：CLI 30 秒超时 + 桌面 7.9 秒
        let deadline = tokio::time::Instant::now() + CLI_FALLBACK_QUERY_BUDGET;
        let started = tokio::time::Instant::now();
        query_preferred_sources(true, deadline, std::future::pending(), async {
            tokio::time::sleep(Duration::from_millis(7_900)).await;
            parse_quota_summary(&json!({"groups": [{
                "groupId": "gemini",
                "buckets": [{"window": "5h", "remainingFraction": 0.37}]
            }]}))
            .map_err(SourceError::from)
        })
        .await
        .unwrap();
        assert_eq!(
            started.elapsed(),
            Duration::from_millis(37_900),
            "应为 CLI 30 秒超时 + 桌面兜底 7.9 秒"
        );

        let result = query_preferred_sources(
            false,
            deadline,
            async { panic!("disabled CLI route started") },
            async { Err(QueryError::deterministic("desktop only").into()) },
        )
        .await
        .unwrap_err();
        assert_eq!(result.message(), "desktop only");
    }

    /// 契约：引擎外层超时盖得住 provider 的完整预算并留有余量。provider 的
    /// 截止时间在被首次轮询时才锁定，比引擎外层计时晚一截；外层若恰好等于
    /// 总预算，余量就是零——CLI 用满 30 秒后桌面兜底要用完自己的份额，外层
    /// 会先一步掐断：失败时用户看到的是笼统的「查询超时」而不是「CLI 超时 +
    /// 桌面兜底失败原因」，成功时到手的兜底结果被当成超时丢弃。
    #[tokio::test(start_paused = true)]
    async fn engine_outer_timeout_outlasts_a_late_locked_provider_budget() {
        let outer = crate::query::ANTIGRAVITY_CLI_TIMEOUT;
        async fn provider_run<D>(desktop: D) -> Result<Vec<UsageData>, QueryError>
        where
            D: Future<Output = Result<Vec<UsageData>, SourceError>>,
        {
            // 进入 provider 前的耗时（路由、凭据装配），使 provider 的截止晚于外层
            tokio::time::sleep(Duration::from_millis(100)).await;
            let deadline = tokio::time::Instant::now() + CLI_FALLBACK_QUERY_BUDGET;
            query_preferred_sources(true, deadline, std::future::pending(), desktop).await
        }

        let slow_failure = async {
            tokio::time::sleep(DESKTOP_FALLBACK_SHARE).await;
            Err::<Vec<UsageData>, _>(QueryError::deterministic("desktop window unavailable").into())
        };
        let err = tokio::time::timeout(outer, provider_run(slow_failure))
            .await
            .expect("外层不得先于 provider 的预算掐断")
            .unwrap_err();
        let message = err.message();
        assert!(message.contains("CLI 查询超时"), "实际：{message}");
        assert!(
            message.contains("desktop window unavailable"),
            "实际：{message}"
        );

        let last_moment_success = async {
            tokio::time::sleep(DESKTOP_FALLBACK_SHARE - Duration::from_millis(50)).await;
            parse_quota_summary(&json!({"groups": [{
                "groupId": "gemini",
                "buckets": [{"window": "5h", "remainingFraction": 0.37}]
            }]}))
            .map_err(SourceError::from)
        };
        let rows = tokio::time::timeout(outer, provider_run(last_moment_success))
            .await
            .expect("份额内成功的桌面兜底不得被外层当成超时丢弃")
            .unwrap();
        assert_eq!(crate::remaining_percent(&rows[0]), Some(37.0));
    }

    /// 契约：预算链各环节数值自洽——CLI 30 秒；桌面兜底份额沿用 8 秒；
    /// provider 单次总预算 = 二者之和；引擎为该分支给的外层超时在总预算之上
    /// 留出余量。
    #[test]
    fn cli_first_budget_chain_is_self_consistent() {
        assert_eq!(OFFICIAL_CLI_BUDGET, Duration::from_secs(30));
        assert_eq!(DESKTOP_FALLBACK_SHARE, Duration::from_secs(8));
        assert_eq!(
            CLI_FALLBACK_QUERY_BUDGET,
            OFFICIAL_CLI_BUDGET + DESKTOP_FALLBACK_SHARE
        );
        assert!(
            crate::query::OUTER_TIMEOUT_MARGIN >= Duration::from_secs(1),
            "余量须盖得住 provider 截止晚于外层计时的那一截"
        );
        assert_eq!(
            crate::query::ANTIGRAVITY_CLI_TIMEOUT,
            CLI_FALLBACK_QUERY_BUDGET + crate::query::OUTER_TIMEOUT_MARGIN,
            "引擎外层超时须盖过 provider 单次总预算，否则 CLI 预算被外层截断"
        );
    }

    fn windows_hub_target(url: &str) -> Value {
        json!({
            "id": "hub",
            "type": "page",
            "title": "Antigravity",
            "url": url,
            "webSocketDebuggerUrl": "ws://127.0.0.1:43123/devtools/page/hub",
        })
    }

    #[tokio::test]
    async fn reads_quota_from_verified_windows_hub_over_http_and_https() {
        for scheme in ["https", "http"] {
            for path in ["/", "/agent/fixture?view=conversation"] {
                let url = format!("{scheme}://127.0.0.1:45231{path}");
                assert_reads_quota_from_verified_windows_hub(&url).await;
            }
        }
    }

    async fn assert_reads_quota_from_verified_windows_hub(url: &str) {
        let env = FakeEnv {
            running: true,
            cdp_candidates: vec![CdpCandidate {
                port: 43123,
                browser_ws_path: Some("/devtools/browser/fixture".into()),
                explicit: false,
            }],
            cdp_eval_queue: Mutex::new(vec![Ok(json!({
                "ok": true,
                "summary": {"groups": [{
                    "groupId": "gemini",
                    "buckets": [{"window": "5h", "remainingFraction": 0.62}]
                }]},
                "hasGetUserStatus": false
            }))]),
            cdp_hub_port: Some(45231),
            ..FakeEnv::empty()
        };
        let target = json!([windows_hub_target(url)]).to_string();
        let replies = [
            (
                200,
                r#"{"Browser":"Chrome/152.0","webSocketDebuggerUrl":"ws://127.0.0.1:43123/devtools/browser/fixture"}"#,
            ),
            (200, target.as_str()),
            (200, "{}"),
        ];
        let http = MockHttp::seq(&replies);
        let rows = query_with_env(&env, &http).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(crate::remaining_percent(&rows[0]), Some(62.0));
        assert_eq!(env.cdp_eval_calls.lock().unwrap().len(), 1);

        let unverified = FakeEnv {
            running: true,
            cdp_candidates: env.cdp_candidates.clone(),
            ..FakeEnv::empty()
        };
        assert!(
            query_with_env(&unverified, &MockHttp::seq(&replies))
                .await
                .is_err()
        );
        assert!(unverified.cdp_eval_calls.lock().unwrap().is_empty());
    }

    #[test]
    fn windows_hub_frame_must_keep_the_selected_origin() {
        for (scheme, other_scheme) in [("https", "http"), ("http", "https")] {
            let origin = format!("{scheme}://127.0.0.1:45231");
            let target = windows_hub_target(&format!("{origin}/"));
            let scope = cdp_target_scope(&target, Some(43123), Some("127.0.0.1"))
                .unwrap_or_else(|| panic!("未识别 {origin}"));
            assert!(scope.matches_frame(&format!("{origin}/#fixture")));
            assert!(scope.matches_frame(&format!("{origin}/agent/fixture?view=conversation")));
            assert!(!scope.matches_frame(&format!("{other_scheme}://127.0.0.1:45231/")));
            assert!(!scope.matches_frame(&format!("{scheme}://127.0.0.1:45232/")));
            assert!(!scope.matches_frame("app://antigravity/index.html"));
            for authority in [
                "127.0.0.2:45231",
                "localhost:45231",
                "fixture@127.0.0.1:45231",
                "example.test:45231",
                "127.0.0.1:0",
                "127.0.0.1",
            ] {
                let url = format!("{scheme}://{authority}/");
                assert!(
                    cdp_target_scope(&windows_hub_target(&url), None, None).is_none(),
                    "{url}"
                );
                assert!(!scope.matches_frame(&url), "{url}");
            }
        }
        let target = windows_hub_target("ws://127.0.0.1:45231/");
        assert!(cdp_target_scope(&target, None, None).is_none());
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn windows_236_hub_requires_one_reachable_listener() {
        use desktop::{WIN_TCP_STATE_LISTEN, WinTcpRow, windows_hub_listener};
        let row = |addr: &str, pid| WinTcpRow {
            state: WIN_TCP_STATE_LISTEN,
            local: addr.parse().unwrap(),
            remote: "0.0.0.0:0".parse().unwrap(),
            pid,
        };
        let valid = row("127.0.0.1:45231", 42);
        let unrelated = row("127.0.0.2:45231", 43);
        let conflict = row("0.0.0.0:45231", 44);
        assert_eq!(windows_hub_listener(&[unrelated], 45231), None);
        assert_eq!(windows_hub_listener(&[valid, unrelated], 45231), Some(42));
        assert_eq!(windows_hub_listener(&[valid, conflict], 45231), None);
    }

    /// 契约：路径 1 HTTP 响应错误体脱敏，不得泄漏 `x-codeium-csrf-token` 到 `message` 或 `detail`。
    #[tokio::test]
    async fn path1_redacts_csrf_token_in_error_detail() {
        let ep = LsEndpoint {
            port: 43123,
            host: "127.0.0.1".into(),
            csrf_token: "super-secret-csrf".into(),
            pid: 1,
        };
        let http = MockHttp::seq(&[
            (
                403,
                r#"{"error":{"message":"invalid token super-secret-csrf"}}"#,
            ),
            (
                403,
                r#"{"error":{"message":"invalid token super-secret-csrf"}}"#,
            ),
        ]);
        let err = query_via_ls_http(
            &FakeEnv::empty(),
            &http,
            &ep,
            tokio::time::Instant::now() + LS_TOTAL_BUDGET,
        )
        .await
        .unwrap_err()
        .for_source(DESKTOP_SOURCE_LABEL);
        assert!(!err.is_transient());
        assert!(!err.message().contains("super-secret-csrf"));
        assert!(!err.detail().unwrap_or("").contains("super-secret-csrf"));
    }

    #[cfg(not(target_os = "android"))]
    #[tokio::test]
    async fn review_ls_http_errors_never_return_response_content() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        for (status, body) in [
            (
                503,
                r#"{"error":{"message":"Cannot open /synthetic/private/file"}}"#,
            ),
            (503, "<html>/synthetic/private/file</html>"),
            (200, "<html>/synthetic/private/file</html>"),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = LsEndpoint {
                port: listener.local_addr().unwrap().port(),
                host: "127.0.0.1".into(),
                csrf_token: "fixture".into(),
                pid: 1,
            };
            let peer = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buf = [0; 1024];
                loop {
                    let n = stream.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&buf[..n]);
                    if request
                        .windows(4)
                        .position(|p| p == b"\r\n\r\n")
                        .is_some_and(|end| request.len() >= end + 4 + 2)
                    {
                        break;
                    }
                }
                let reply = format!(
                    "HTTP/1.1 {status} Result\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(reply.as_bytes()).await.unwrap();
            });
            let error = desktop::send_verified_ls_http_rpc_with(
                &endpoint,
                "GetUserStatus",
                &json!({}),
                |_, _| async { Ok(true) },
            )
            .await
            .unwrap_err()
            .for_source(DESKTOP_SOURCE_LABEL);
            peer.await.unwrap();
            assert_eq!(error.is_transient(), status == 503);
            assert!(!error.message().contains("/synthetic/private"));
            assert!(error.detail().is_none());
            if status == 503 {
                assert!(error.message().contains("HTTP 503"));
            }
        }
    }

    #[test]
    fn review_malformed_bucket_keeps_samples_but_marks_the_summary_incomplete() {
        let mixed = |malformed| {
            json!({ "groups": [
            { "groupId": "fixture", "buckets": [
                { "window": "5h", "remainingFraction": 0.97 },
                malformed,
            ] }
        ] })
        };
        let partial = parse_quota_summary(&mixed(Value::Null)).unwrap();
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].used, Some(3.0));
        assert!(!rows_are_complete(&partial));

        let complete = parse_quota_summary(&mixed(json!({
            "window": "weekly", "disabled": true
        })))
        .unwrap();
        assert!(rows_are_complete(&complete));
    }

    #[tokio::test]
    async fn review_wrapped_status_produces_the_same_key_and_quota_over_both_routes() {
        let payload = json!({"response": {"userStatus": {"cascadeModelConfigData": {
            "clientModelConfigs": [{
                "poolId": "fixture-group", "label": "Workspace",
                "quotaInfo": {"window": "weekly", "remainingFraction": 0.67}
            }]
        }}}});
        let setup = format!(
            r#"
          globalThis.__statusCalls = 0;
          globalThis.document = {{ body: null, getElementById() {{ return {{
            __reactContainer$fixture: {{memoizedProps: {{value: {{
              async getUserStatus() {{ globalThis.__statusCalls++; return {payload}; }},
            }} }} }}
          }}; }} }};
        "#
        );
        let (cdp, calls) =
            eval_quickjs_with_rust_fallback(&setup, CdpSummaryOrder::LsThenCloud).await;
        let ls =
            parse_user_status_fallback(&payload).expect("LS 必须接受 CDP 已支持的 response 包裹");
        assert_eq!(calls, 1);
        assert_eq!(
            ls[0].extra.as_ref().unwrap()["window_key"],
            "Antigravity::exp-fixture-group::week"
        );
        assert_eq!(ls[0].used, Some(33.0));
        assert_eq!(
            serde_json::to_value(ls).unwrap(),
            serde_json::to_value(cdp).unwrap()
        );
    }

    #[test]
    fn review_same_name_pools_get_distinct_labels_without_changing_keys() {
        let group = |id| {
            json!({
                "groupId": id, "buckets": [{"window": "5h", "remainingFraction": 0.5}]
            })
        };
        let model = |id| {
            json!({
                "groupId": id, "quotaInfo": {"window": "5h", "remainingFraction": 0.50}
            })
        };
        let summary = parse_quota_summary(&json!({
            "groups": [group("pool-b"), group("pool-a")]
        }))
        .unwrap();
        let status = parse_user_status_fallback(&json!({
            "userStatus": {"cascadeModelConfigData": {"clientModelConfigs": [model("pool-a"), model("pool-b")]}}
        })).unwrap();
        for rows in [summary, status] {
            assert_eq!(rows.len(), 2);
            assert_ne!(rows[0].plan_name, rows[1].plan_name);
            assert_eq!(rows[0].extra.as_ref().unwrap()["pool_name"], "Quota (1)");
            assert_eq!(rows[1].extra.as_ref().unwrap()["pool_name"], "Quota (2)");
            assert_eq!(
                rows[0].extra.as_ref().unwrap()["window_key"],
                "Antigravity::exp-pool-a::5h"
            );
            assert_eq!(
                rows[1].extra.as_ref().unwrap()["window_key"],
                "Antigravity::exp-pool-b::5h"
            );
        }
    }

    #[test]
    fn review_r2_pool_numbers_never_overwrite_an_existing_display_name() {
        let group = |id, name| {
            json!({
                "groupId": id, "displayName": name,
                "buckets": [{"window": "5h", "remainingFraction": 0.5}]
            })
        };
        let rows = parse_quota_summary(&json!({"groups": [
            group("c", "Quota (1)"),
            group("b", "Quota"),
            group("a", "Quota")
        ]}))
        .unwrap();
        let labels: Vec<_> = rows
            .iter()
            .map(|row| row.extra.as_ref().unwrap()["pool_name"].as_str().unwrap())
            .collect();
        assert_eq!(labels, ["Quota (2)", "Quota (3)", "Quota (1)"]);
    }

    /// 契约：日志端口解析、DevToolsActivePort 第二行识别、身份判断与 CDP 目标过滤行为。
    #[test]
    fn discovery_parsers_match_contract() {
        let log = "\
2026-11-29 listening on random port at 51001 for HTTP\n\
2026-11-29 listening on random port at 51002 for HTTP\n\
2026-11-29 listening on random port at 51001 for HTTP\n";
        assert_eq!(parse_http_log_ports(log), vec![51001, 51002]);
        assert_eq!(
            parse_devtools_active_port_info("9222\n/devtools/browser/abc\n"),
            Some((9222, "/devtools/browser/abc".into()))
        );
        // 缺少或非法第二行浏览器实例 ID 时直接拒绝，不允许降级为无指纹放行
        assert_eq!(parse_devtools_active_port_info("9222\n"), None);
        assert_eq!(
            parse_devtools_active_port_info("9222\n/devtools/page/1\n"),
            None
        );
        assert_eq!(
            parse_devtools_active_port_info("0\n/devtools/browser/a"),
            None
        );
        let merged = merge_cdp_candidates(
            vec![(9222, "/devtools/browser/ag1".into())],
            vec![9222, 9333],
        );
        assert_eq!(merged.len(), 2);
        assert_eq!(
            merged[0].browser_ws_path.as_deref(),
            Some("/devtools/browser/ag1")
        );
        assert!(!merged[0].explicit);
        assert_eq!(merged[1].port, 9333);
        assert!(merged[1].explicit);

        assert!(!is_eligible_cdp_target(
            &json!({
                "id": "1", "type": "page", "title": "Launchpad", "url": "app://antigravity/launchpad.html", "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/page/1"
            }),
            Some(9222),
            Some("127.0.0.1"),
        ));
        assert!(!is_eligible_cdp_target(
            &json!({
                "id": "1", "type": "page", "title": "Antigravity", "url": "vscode-file://vscode-app/workbench.html", "webSocketDebuggerUrl": "ws://127.0.0.1:9999/devtools/page/1"
            }),
            Some(9222),
            Some("127.0.0.1"),
        ));
        assert!(!is_eligible_cdp_target(
            &json!({
                "id": "1", "type": "page", "title": "Antigravity", "url": "vscode-file://vscode-app/workbench.html", "webSocketDebuggerUrl": "ws://evil.example:9222/devtools/page/1"
            }),
            Some(9222),
            Some("127.0.0.1"),
        ));
        // 回环地址族跨族不匹配（HTTP 127.0.0.1 获取列表后拒绝 WS 连往 [::1]）
        assert!(!is_eligible_cdp_target(
            &json!({
                "id": "1", "type": "page", "title": "Antigravity", "url": "vscode-file://vscode-app/workbench.html", "webSocketDebuggerUrl": "ws://[::1]:9222/devtools/page/1"
            }),
            Some(9222),
            Some("127.0.0.1"),
        ));
        // 缺少或错配 /devtools/page/<id>、泛化回环 HTTP 与子目录任意页必须拒收（#4）
        assert!(!is_eligible_cdp_target(
            &json!({
                "id": "1", "type": "page", "title": "Antigravity", "url": "vscode-file://vscode-app/workbench.html", "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/page/2"
            }),
            Some(9222),
            Some("127.0.0.1"),
        ));
        assert!(!is_eligible_cdp_target(
            &json!({
                "id": "1", "type": "page", "title": "Antigravity", "url": "vscode-file://vscode-app/workbench.html", "webSocketDebuggerUrl": "ws://127.0.0.1:9222/x"
            }),
            Some(9222),
            Some("127.0.0.1"),
        ));
        assert!(!is_eligible_cdp_target(
            &json!({
                "id": "1", "type": "page", "title": "Antigravity", "url": "http://127.0.0.1:9222/workbench.html", "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/page/1"
            }),
            Some(9222),
            Some("127.0.0.1"),
        ));
        assert!(!is_eligible_cdp_target(
            &json!({
                "id": "1", "type": "page", "title": "Antigravity", "url": "vscode-file://vscode-app/vs/code/electron-browser/workbench/aux.html", "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/page/1"
            }),
            Some(9222),
            Some("127.0.0.1"),
        ));
        // 非 Antigravity Electron 的通用 index.html 与无标题 HTTPS 页不得误命中
        assert!(!is_eligible_cdp_target(
            &json!({
                "id": "1", "type": "page", "title": "Other Electron", "url": "app://other-app/index.html", "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/page/1"
            }),
            Some(9222),
            Some("127.0.0.1"),
        ));
        assert!(!is_eligible_cdp_target(
            &json!({
                "id": "1", "type": "page", "title": "", "url": "https://127.0.0.1:9222/", "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/page/1"
            }),
            Some(9222),
            Some("127.0.0.1"),
        ));
        assert!(is_eligible_cdp_target(
            &json!({
                "id": "1", "type": "page", "title": "Antigravity", "url": "vscode-file://vscode-app/workbench.html", "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/page/1"
            }),
            Some(9222),
            Some("127.0.0.1"),
        ));
        assert!(is_eligible_cdp_target(
            &json!({
                "id": "ag2", "type": "page", "title": "Antigravity", "url": "vscode-file://vscode-app/out/vs/code/electron-browser/workbench/workbench-jetski.html", "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/page/ag2"
            }),
            Some(9222),
            Some("127.0.0.1"),
        ));

        assert!(is_antigravity_ls_name("language_server_windows_x64.exe"));
        assert!(is_antigravity_ls_name("agy.exe"));
        assert!(!is_antigravity_ls_name("language_server_rust_analyzer.exe"));
        assert!(!is_confirmed_antigravity_ls(
            "/other-ide/language_server_linux_x64",
            "language_server_linux_x64 --standalone"
        ));
        // 命令行工作区路径含 antigravity 子串但无真实产品安装路径/app_data_dir 标记时不得误命中
        assert!(!is_confirmed_antigravity_ls(
            "/other-ide/language_server_linux_x64",
            "language_server_linux_x64 --standalone --workspace=/tmp/antigravity/proj"
        ));
        assert!(!is_confirmed_antigravity_ls(
            "/other-ide/agy",
            "agy --hub --hub-port=40000"
        ));
        assert!(!is_confirmed_antigravity_ls(
            "/opt/Antigravity/agy",
            "agy --hub-extra --hub-port=40000"
        ));
        assert!(is_confirmed_antigravity_ls(
            "/opt/Antigravity/bin/language_server_linux_x64",
            "language_server_linux_x64 --standalone"
        ));
        assert!(is_confirmed_antigravity_ls(
            "/opt/Antigravity/agy",
            "agy --hub --hub-port=40000"
        ));
        assert!(!is_confirmed_antigravity_ls(
            "/opt/Antigravity/agy",
            "agy --hub --enable_lsp"
        ));
    }

    /// 契约：平铺 buckets、首桶非法但次桶合法、未知非 ASCII 池不碰撞、固定窗口序与时间越界防护。
    #[test]
    fn parse_quota_summary_handles_flat_invalid_first_pool_hash_and_bounds() {
        let payload = json!({
            "groups": [],
            "buckets": [
                {"bucketId": "alpha-5h", "displayName": "中文池甲", "remainingFraction": 1.5},
                {"bucketId": "alpha-5h", "displayName": "中文池甲", "remainingFraction": 0.65, "resetTime": 9e18},
                {"bucketId": "beta-weekly", "displayName": "中文池乙", "remainingFraction": 0.40},
                {"bucketId": "beta-5h", "displayName": "中文池乙", "remainingFraction": 0.80, "resetTime": "2026-11-29T18:00:00Z"}
            ]
        });
        let rows = parse_quota_summary(&payload).unwrap();
        // 即使 beta-weekly 在前、beta-5h 在后，仍固定排序 5h 在 week 前，且中文池甲/乙不折叠到同 ID
        assert_eq!(rows.len(), 3);
        let alpha_id = rows[0].extra.as_ref().unwrap()["pool_id"].as_str().unwrap();
        let beta_id = rows[1].extra.as_ref().unwrap()["pool_id"].as_str().unwrap();
        assert_ne!(alpha_id, beta_id);
        assert_eq!(crate::remaining_percent(&rows[0]), Some(65.0));
        // 越界时间戳被丢弃而非饱和
        assert_eq!(rows[0].reset_at, None);
        assert_eq!(
            rows[1].plan_name.as_deref(),
            Some("Antigravity（中文池乙 · 5h）")
        );
        assert_eq!(
            rows[2].plan_name.as_deref(),
            Some("Antigravity（中文池乙 · week）")
        );
    }

    /// 契约：某非禁用组内部全桶无效时打 `incomplete: true` 供上游恢复通知熔断。
    #[test]
    fn parse_quota_summary_marks_incomplete_when_group_fails() {
        let payload = json!({
            "groups": [
                {
                    "displayName": "Gemini",
                    "buckets": [
                        {"bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.90}
                    ]
                },
                {
                    "displayName": "Claude / GPT",
                    "buckets": [
                        {"bucketId": "3p-5h", "window": "5h"}
                    ]
                }
            ]
        });
        let rows = parse_quota_summary(&payload).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]
                .extra
                .as_ref()
                .and_then(|e| e.get("incomplete"))
                .and_then(Value::as_bool),
            Some(true)
        );
    }

    type JsJob = (String, tokio::sync::oneshot::Sender<Value>);

    struct QuickJsEnv {
        tx: std::sync::mpsc::Sender<JsJob>,
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct QuickJsCalls {
        ls_summary: u32,
        cloud: u32,
        cloud_reads: u32,
        status: u32,
    }

    #[async_trait]
    impl DesktopEnv for QuickJsEnv {
        async fn read_log_ports(&self) -> Vec<u16> {
            Vec::new()
        }
        async fn discover_processes(&self) -> DiscoveryResult<Vec<DiscoveredProcess>> {
            Ok(Vec::new())
        }
        async fn has_antigravity_running(&self) -> Option<bool> {
            Some(true)
        }
        async fn read_cdp_candidates(&self) -> Vec<CdpCandidate> {
            vec![CdpCandidate {
                port: 9229,
                browser_ws_path: Some("/devtools/browser/ag1".into()),
                explicit: false,
            }]
        }
        async fn verify_cdp_port(
            &self,
            _probe_host: &str,
            _port: u16,
        ) -> DiscoveryResult<Option<ProcessInstance>> {
            Ok(Some(ProcessInstance {
                pid: 999,
                start_token: 1,
            }))
        }
        async fn fetch_cdp_json(
            &self,
            http: &dyn HttpClient,
            probe_host: &str,
            port: u16,
            path: &str,
            _expected_owner: &ProcessInstance,
        ) -> Result<Value, LoopbackHttpErr> {
            let req = HttpRequest::get(format!("http://{probe_host}:{port}{path}"));
            fetch_loopback_json_inner(http, req, port, "Antigravity 本地调试接口").await
        }
        async fn eval_cdp(
            &self,
            _ws_url: &str,
            expr: &str,
            _expected_owner: &ProcessInstance,
            _page: CdpPageScope,
        ) -> Result<Value, CdpEvalError> {
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            self.tx
                .send((expr.to_string(), reply_tx))
                .map_err(|_| CdpEvalError::Closed)?;
            reply_rx.await.map_err(|_| CdpEvalError::Closed)
        }
        async fn post_ls_rpc(
            &self,
            _http: &dyn HttpClient,
            _ep: &LsEndpoint,
            _method: &str,
            _body: &Value,
        ) -> Result<Value, SourceError> {
            panic!("QuickJS 测试应只走 CDP");
        }
    }

    fn start_quickjs(setup_js: &str) -> (QuickJsEnv, std::thread::JoinHandle<QuickJsCalls>) {
        let (req_tx, req_rx) = std::sync::mpsc::channel::<JsJob>();
        let setup = setup_js.to_string();
        let worker = std::thread::spawn(move || {
            let rt = rquickjs::Runtime::new().unwrap();
            let ctx = rquickjs::Context::full(&rt).unwrap();
            ctx.with(|ctx| ctx.eval::<(), _>(setup).unwrap());
            while let Ok((expr, reply)) = req_rx.recv() {
                ctx.with(|ctx| {
                    let script = format!(
                        r#"
                        var __eval_done = null;
                        ({expr}).then(
                            function(v) {{ __eval_done = JSON.stringify(v); }},
                            function(e) {{ __eval_done = JSON.stringify({{ __err: String(e) }}); }}
                        );
                        "#
                    );
                    ctx.eval::<(), _>(script).unwrap();
                });
                while rt.is_job_pending() {
                    rt.execute_pending_job().unwrap();
                }
                let val: Value = ctx.with(|ctx| {
                    let out: String = ctx.eval("__eval_done").unwrap();
                    serde_json::from_str(&out).unwrap()
                });
                let _ = reply.send(val);
            }
            ctx.with(|ctx| {
                let count = |name| {
                    ctx.eval::<u32, _>(format!("globalThis.{name} ?? 0"))
                        .unwrap()
                };
                QuickJsCalls {
                    ls_summary: count("__lsSummaryCalls"),
                    cloud: count("__cloudCalls"),
                    cloud_reads: count("__cloudReads"),
                    status: count("__statusCalls"),
                }
            })
        });
        (QuickJsEnv { tx: req_tx }, worker)
    }

    /// 执行真实 CDP 表达式与 Rust 的两步摘要→兜底裁决。
    async fn eval_quickjs_target(
        setup_js: &str,
        summary_order: CdpSummaryOrder,
    ) -> (Result<Option<Vec<UsageData>>, TargetEvalErr>, QuickJsCalls) {
        let (env, worker) = start_quickjs(setup_js);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let owner = ProcessInstance {
            pid: 999,
            start_token: 1,
        };
        let rows = eval_cdp_target(
            &env,
            "ws://127.0.0.1:9229/devtools/page/1",
            &owner,
            CdpPageScope::Workbench,
            deadline,
            summary_order,
        )
        .await;
        drop(env);
        (rows, worker.join().unwrap())
    }

    async fn eval_quickjs_with_rust_fallback(
        setup_js: &str,
        summary_order: CdpSummaryOrder,
    ) -> (Vec<UsageData>, u32) {
        let (result, calls) = eval_quickjs_target(setup_js, summary_order).await;
        (result.unwrap().unwrap_or_default(), calls.status)
    }

    #[tokio::test]
    async fn desktop_region_guidance_recognizes_explicit_renderer_errors() {
        let setup = r#"
          var ls = {
            retrieveUserQuotaSummary() { throw Error('Your location is not eligible for this service (fixture-private)'); },
            getUserStatus() { return {}; }
          };
          var root = { '__reactContainer$fixture': {memoizedProps: {value: ls}} };
          var document = { getElementById: () => root };
        "#;
        let (result, _) = eval_quickjs_target(setup, CdpSummaryOrder::LsThenCloud).await;
        assert!(
            result.is_err(),
            "桌面摘要明确报告地区受限却只得到窗口未就绪"
        );

        let setup = r#"
          var ls = {
            retrieveUserQuotaSummary() { return {}; },
            getUserStatus() { throw { reason: 'UNSUPPORTED_LOCATION', message: 'fixture-private' }; }
          };
          var root = { '__reactContainer$fixture': {memoizedProps: {value: ls}} };
          var document = { getElementById: () => root };
        "#;
        let (result, _) = eval_quickjs_target(setup, CdpSummaryOrder::LsThenCloud).await;
        assert!(
            result.is_err(),
            "桌面用户状态明确报告地区受限却只得到窗口未就绪"
        );
    }

    #[tokio::test]
    async fn desktop_region_guidance_does_not_read_workbench_alert_text() {
        let setup = r#"
          var document = {
            getElementById: () => null,
            querySelectorAll() {
              globalThis.__statusCalls = 1;
              return [{ innerText: '地区受限不可用', getClientRects: () => [{}] }];
            }
          };
          var getComputedStyle = () => ({ visibility: 'visible' });
        "#;
        let (result, calls) = eval_quickjs_target(setup, CdpSummaryOrder::LsThenCloud).await;
        assert_eq!(calls.status, 0, "只检查额度 RPC，不读取工作区通知");
        assert!(matches!(result, Ok(None)));
    }

    /// 契约：在真实 QuickJS 引擎与 `eval_cdp_target` 下验证：
    /// 1) Fiber `.current` 根解包 + 摘要成功时不触发可能挂起的 `getUserStatus`；
    /// 2) 平铺 `buckets` 保留而非被空 `groups: []` 掩盖；
    /// 3) 仅有 `getUserStatus` 的弱 LS 实例也能正常回退。
    #[tokio::test]
    async fn cdp_eval_js_runs_on_rquickjs_handles_current_flat_and_hanging_fallback() {
        // 用例 1：summary 成功则返回且不调用永不 resolve 的 getUserStatus，并走 `.current` 根且保留平铺 buckets
        let (parsed, status_calls) = eval_quickjs_with_rust_fallback(
            r#"
            globalThis.__statusCalls = 0;
            var ls = {
              retrieveUserQuotaSummary: function() {
                return Promise.resolve({
                  response: {
                    buckets: [{ bucketId: 'gemini-5h', displayName: 'Gemini', remainingFraction: 0.7 }]
                  }
                });
              },
              getUserStatus: function() {
                globalThis.__statusCalls += 1;
                return new Promise(function() {}); // 永不 resolve
              }
            };
            var rootEl = {
              _reactRootContainer: {
                _internalRoot: {
                  current: {
                    child: { memoizedProps: { value: ls } }
                  }
                }
              }
            };
            globalThis.document = {
              getElementById: function(id) { return id === 'root' ? rootEl : null; },
              body: null
            };
            "#,
            CdpSummaryOrder::LsThenCloud,
        )
        .await;
        assert_eq!(status_calls, 0, "summary 已足够时不得调用 getUserStatus");
        assert_eq!(crate::remaining_percent(&parsed[0]), Some(70.0));

        // 用例 2：只有 getUserStatus（无 getCascadeTrajectory/retrieveUserQuotaSummary）也能命中回退
        let (parsed2, _) = eval_quickjs_with_rust_fallback(
            r#"
            var lsOnly = {
              getUserStatus: function() {
                return Promise.resolve({
                  userStatus: {
                    cascadeModelConfigData: {
                      clientModelConfigs: [{
                        label: 'Claude Sonnet',
                        modelId: 'claude-sonnet',
                        quotaInfo: { remainingFraction: 0.55 }
                      }]
                    }
                  }
                });
              }
            };
            var rootEl = { __reactContainer$1: { memoizedProps: { value: lsOnly } } };
            globalThis.document = {
              getElementById: function() { return rootEl; },
              body: null
            };
            "#,
            CdpSummaryOrder::LsThenCloud,
        )
        .await;
        assert_eq!(crate::remaining_percent(&parsed2[0]), Some(55.0));

        // 用例 3：非禁用但字段无效/缺失周期/空串与布尔强转的 summary 不得早返，应继续调用 getUserStatus
        let (parsed3, status_calls3) = eval_quickjs_with_rust_fallback(
            r#"
            globalThis.__statusCalls = 0;
            var lsBadSummary = {
              retrieveUserQuotaSummary: function() {
                return Promise.resolve({
                  response: {
                    groups: [{
                      displayName: 'Broken',
                      buckets: [
                        { bucketId: 'b-empty-frac', window: '5h', remainingFraction: '' },
                        { bucketId: 'b-bool-frac', window: '5h', remainingFraction: true },
                        { bucketId: 'b-no-win', remainingFraction: 0.5 }
                      ]
                    }]
                  }
                });
              },
              getUserStatus: function() {
                globalThis.__statusCalls += 1;
                return Promise.resolve({
                  userStatus: {
                    cascadeModelConfigData: {
                      clientModelConfigs: [{
                        label: 'Gemini',
                        modelId: 'gemini',
                        quotaInfo: { remainingFraction: 0.8 }
                      }]
                    }
                  }
                });
              }
            };
            var rootEl = { __reactContainer$1: { memoizedProps: { value: lsBadSummary } } };
            globalThis.document = {
              getElementById: function() { return rootEl; },
              body: null
            };
            "#,
            CdpSummaryOrder::LsThenCloud,
        )
        .await;
        assert_eq!(status_calls3, 1, "无效 summary 必须退回 getUserStatus");
        assert_eq!(crate::remaining_percent(&parsed3[0]), Some(80.0));
    }

    /// 契约：本地回环 WebSocket 握手头校验、126 扩展长度、分片文本、Ping/Pong、以及拒绝服务端掩码/非零 RSV/非法控制帧。
    #[cfg(not(target_os = "android"))]
    #[tokio::test]
    async fn loopback_ws_validates_protocol_states() {
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD as BASE64;
        use sha1::{Digest, Sha1};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        fn compute_accept(req: &str) -> String {
            let key = req
                .lines()
                .find_map(|l| {
                    l.split_once(':').and_then(|(k, v)| {
                        k.trim()
                            .eq_ignore_ascii_case("Sec-WebSocket-Key")
                            .then(|| v.trim().to_string())
                    })
                })
                .unwrap();
            let mut hasher = Sha1::new();
            hasher.update(key.as_bytes());
            hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
            BASE64.encode(hasher.finalize())
        }

        // 1) IPv6 URL 映射与 Host 方括号格式
        let (_addr, host_hdr, port, _path) =
            desktop::parse_loopback_ws_url("ws://[::1]:9229/devtools/page/1", Some(9229)).unwrap();
        assert_eq!(host_hdr, "[::1]:9229");
        assert_eq!(port, 9229);
        assert!(desktop::parse_loopback_ws_url("ws://127.0.0.1:9999/x", Some(9229)).is_err());

        // 2) 粘包（101 握手 + 事件帧同包）、126 扩展长度 + 分片中插入 Ping + 正常返回
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req_buf = Vec::new();
            let mut tmp = [0u8; 1024];
            while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut tmp).await.unwrap();
                req_buf.extend_from_slice(&tmp[..n]);
            }
            let accept = compute_accept(&String::from_utf8_lossy(&req_buf));
            let evt = br#"{"method":"Runtime.consoleAPICalled"}"#;
            let mut burst = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: WebSocket\r\nConnection: keep-alive, Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            )
            .into_bytes();
            burst.push(0x81);
            burst.push(evt.len() as u8);
            burst.extend_from_slice(evt);
            sock.write_all(&burst).await.unwrap();

            // 1) 读出 Runtime.enable（id: 1）并下发主框架 default executionContext（含 uniqueId）
            let (_, req1_str) = read_unmasked_client_ws_frame(&mut sock).await.unwrap();
            let req1: Value = serde_json::from_str(&req1_str).unwrap();
            assert_eq!(req1["method"], "Runtime.enable");
            let ctx_evt = br#"{"method":"Runtime.executionContextCreated","params":{"context":{"id":9,"uniqueId":"ctx-frag-9","auxData":{"frameId":"main-f1","isDefault":true}}}}"#;
            write_server_ws_text(&mut sock, ctx_evt).await;
            write_server_ws_text(&mut sock, br#"{"id":1,"result":{}}"#).await;

            // 2) 读出 Page.getFrameTree（id: 2）并返回主框架 id + 受信任 workbench URL
            let (_, req2_str) = read_unmasked_client_ws_frame(&mut sock).await.unwrap();
            let req2: Value = serde_json::from_str(&req2_str).unwrap();
            assert_eq!(req2["method"], "Page.getFrameTree");
            write_server_ws_text(
                &mut sock,
                br#"{"id":2,"result":{"frameTree":{"frame":{"id":"main-f1","url":"vscode-file://vscode-app/workbench.html"}}}}"#,
            )
            .await;

            // 3) 读出 Runtime.evaluate（id: 3），断言其显式绑定唯一执行上下文 `uniqueContextId`
            let (_, req3_str) = read_unmasked_client_ws_frame(&mut sock).await.unwrap();
            let req3: Value = serde_json::from_str(&req3_str).unwrap();
            assert_eq!(req3["method"], "Runtime.evaluate");
            assert_eq!(req3["params"]["uniqueContextId"], "ctx-frag-9");

            let big_pad = "x".repeat(160);
            let full = format!(
                r#"{{"id":3,"result":{{"result":{{"value":{{"ok":true,"pad":"{big_pad}"}}}}}}}}"#
            );
            let bytes = full.as_bytes();
            let mid = bytes.len() / 2;
            sock.write_all(&[0x01, mid as u8]).await.unwrap();
            sock.write_all(&bytes[..mid]).await.unwrap();
            sock.write_all(&[0x89, 2, b'h', b'i']).await.unwrap();
            let mut pong = [0u8; 8];
            sock.read_exact(&mut pong).await.unwrap();
            assert_eq!(pong[0] & 0x0f, 0xA);
            let rem = &bytes[mid..];
            if rem.len() >= 126 {
                sock.write_all(&[0x80, 126]).await.unwrap();
                sock.write_all(&(rem.len() as u16).to_be_bytes())
                    .await
                    .unwrap();
            } else {
                sock.write_all(&[0x80, rem.len() as u8]).await.unwrap();
            }
            sock.write_all(rem).await.unwrap();
        });
        let ws_url = format!("ws://127.0.0.1:{port}/devtools/page/test");
        let val = desktop::cdp_runtime_evaluate(&ws_url, "1+1").await.unwrap();
        assert_eq!(val["ok"], json!(true));
        assert_eq!(val["pad"].as_str().unwrap().len(), 160);
        server.await.unwrap();

        // 3) 服务端发送带 MASK=1 帧、非零 RSV、分片 Ping、非最短 126/127、单字节/非法 UTF-8 Close、
        //    意外 continuation 均必须严格报 Protocol；错误握手头必须报 HandshakeFailed（#7）
        for bad_kind in [
            "masked",
            "rsv",
            "frag_ping",
            "stray_cont",
            "non_min_126",
            "non_min_127",
            "close_one_byte",
            "close_bad_utf8",
            "bad_accept",
            "missing_upgrade",
        ] {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let p = l.local_addr().unwrap().port();
            tokio::spawn(async move {
                let (mut sock, _) = l.accept().await.unwrap();
                let mut req_buf = Vec::new();
                let mut tmp = [0u8; 1024];
                while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = sock.read(&mut tmp).await.unwrap();
                    req_buf.extend_from_slice(&tmp[..n]);
                }
                let accept = compute_accept(&String::from_utf8_lossy(&req_buf));
                if bad_kind == "bad_accept" {
                    let _ = sock.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: wrong==\r\n\r\n").await;
                    return;
                }
                if bad_kind == "missing_upgrade" {
                    let resp = format!(
                        "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    return;
                }
                let resp = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                let mut h2 = [0u8; 2];
                let _ = sock.read_exact(&mut h2).await;
                let len = match h2[1] & 0x7f {
                    126 => {
                        let mut b = [0u8; 2];
                        let _ = sock.read_exact(&mut b).await;
                        u16::from_be_bytes(b) as usize
                    }
                    n => n as usize,
                };
                let mut discard = vec![0u8; 4 + len];
                let _ = sock.read_exact(&mut discard).await;
                let frame: &[u8] = match bad_kind {
                    "masked" => &[0x81, 0x82, 1, 2, 3, 4, 0, 0],
                    "rsv" => &[0xC1, 0x00],
                    "frag_ping" => &[0x09, 0x00],
                    "non_min_126" => &[0x81, 126, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                    "non_min_127" => &[0x81, 127, 0, 0, 0, 0, 0, 0, 0, 100],
                    "close_one_byte" => &[0x88, 0x01, 0x00],
                    "close_bad_utf8" => &[0x88, 0x05, 0x03, 0xE8, 0xFF, 0xFE, 0xFD],
                    _ => &[0x80, 0x00],
                };
                let _ = sock.write_all(frame).await;
            });
            let err = desktop::cdp_runtime_evaluate(&format!("ws://127.0.0.1:{p}/x"), "1")
                .await
                .unwrap_err();
            if matches!(bad_kind, "bad_accept" | "missing_upgrade") {
                assert!(
                    matches!(err, CdpEvalError::HandshakeFailed),
                    "{bad_kind} 应触发 HandshakeFailed：{err:?}"
                );
            } else {
                assert!(
                    matches!(err, CdpEvalError::Protocol),
                    "{bad_kind} 应触发 Protocol：{err:?}"
                );
            }
        }
    }

    /// 契约：Windows 原生双栈 TCP 枚举模型、macOS KERN_PROCARGS2/lsof、Linux `/proc/net` 解析及跨进程/跨地址族独占校验。
    #[cfg(not(target_os = "android"))]
    #[test]
    fn os_process_and_socket_parsers_handle_encoding_and_loopback() {
        let win_rows = vec![
            desktop::WinTcpRow {
                state: desktop::WIN_TCP_STATE_LISTEN,
                local: "127.0.0.1:43123".parse().unwrap(),
                remote: "0.0.0.0:0".parse().unwrap(),
                pid: 1001,
            },
            desktop::WinTcpRow {
                state: desktop::WIN_TCP_STATE_LISTEN,
                local: "192.168.1.5:43124".parse().unwrap(),
                remote: "0.0.0.0:0".parse().unwrap(),
                pid: 1001,
            },
            desktop::WinTcpRow {
                state: desktop::WIN_TCP_STATE_LISTEN,
                local: "[::1]:43125".parse().unwrap(),
                remote: "[::]:0".parse().unwrap(),
                pid: 1002,
            },
            desktop::WinTcpRow {
                state: desktop::WIN_TCP_STATE_LISTEN,
                local: "[::]:43126".parse().unwrap(),
                remote: "[::]:0".parse().unwrap(),
                pid: 1003,
            },
            desktop::WinTcpRow {
                state: desktop::WIN_TCP_STATE_LISTEN,
                local: "127.0.0.1:43126".parse().unwrap(),
                remote: "0.0.0.0:0".parse().unwrap(),
                pid: 2001,
            },
            desktop::WinTcpRow {
                state: desktop::WIN_TCP_STATE_LISTEN,
                local: "0.0.0.0:43127".parse().unwrap(),
                remote: "0.0.0.0:0".parse().unwrap(),
                pid: 1004,
            },
            desktop::WinTcpRow {
                state: desktop::WIN_TCP_STATE_LISTEN,
                local: "127.0.0.1:43127".parse().unwrap(),
                remote: "0.0.0.0:0".parse().unwrap(),
                pid: 2002,
            },
        ];
        let ports = desktop::extract_windows_listening_endpoints(&win_rows);
        assert_eq!(
            ports[&1001],
            vec![ListenEndpoint {
                port: 43123,
                host: "127.0.0.1".into()
            }]
        );
        assert_eq!(
            ports[&1002],
            vec![ListenEndpoint {
                port: 43125,
                host: "[::1]".into()
            }]
        );
        // [::]:43126（PID 1003）严格走 IPv6，不与 127.0.0.1:43126（PID 2001）混淆
        assert_eq!(
            ports[&1003],
            vec![ListenEndpoint {
                port: 43126,
                host: "[::1]".into()
            }]
        );
        assert_eq!(
            ports[&2001],
            vec![ListenEndpoint {
                port: 43126,
                host: "127.0.0.1".into()
            }]
        );
        // 同族冲突（0.0.0.0:43127 vs 127.0.0.1:43127 被两个 PID 持有）必须全部剔除
        assert!(!ports.contains_key(&1004));
        assert!(!ports.contains_key(&2002));

        assert_eq!(
            desktop::parse_lsof_endpoint(Some("IPv6"), "*:43123"),
            Some(ListenEndpoint {
                port: 43123,
                host: "[::1]".into()
            })
        );
        assert_eq!(desktop::parse_lsof_endpoint(None, "*:43123"), None);

        assert_eq!(
            desktop::parse_proc_net_listen_entry(false, "0100007F:A873"),
            Some(ListenEndpoint {
                port: 0xA873,
                host: "127.0.0.1".into()
            })
        );
        assert_eq!(
            desktop::parse_proc_net_listen_entry(false, "0501A8C0:A873"),
            None
        );
        assert_eq!(
            desktop::parse_proc_net_listen_entry(true, "00000000000000000000000001000000:A874"),
            Some(ListenEndpoint {
                port: 0xA874,
                host: "[::1]".into()
            })
        );
        // Linux tcp6 `::` 通配严格归 `[::1]`，不得错归 `127.0.0.1`
        assert_eq!(
            desktop::parse_proc_net_listen_entry(true, "00000000000000000000000000000000:A875"),
            Some(ListenEndpoint {
                port: 0xA875,
                host: "[::1]".into()
            })
        );
    }

    /// 契约（Round 2 #3/#4/#5）：CDP `/json/version` 与 `/json/list` 503 错误体里的敏感信息与路径
    /// 绝不泄漏到 `QueryError` 或详情；混合 `404 -> 503`、未就绪与超时并存、版本核验后 `/json/list` 拒连均保留瞬时分类。
    #[tokio::test]
    async fn round2_cdp_error_isolation_and_transient_precedence() {
        let secret_body =
            r#"{"error":{"message":"SECRET_MARKER_999 /home/u/.ssh/id_rsa","path":"C:\\secret"}}"#;
        for (tag, seq) in [
            ("version_503", vec![(503, secret_body)]),
            (
                "list_503",
                vec![(200, CDP_VERSION_9229), (503, secret_body)],
            ),
        ] {
            let env = FakeEnv {
                running: true,
                cdp_candidates: vec![CdpCandidate {
                    port: 9229,
                    browser_ws_path: Some("/devtools/browser/ag1".into()),
                    explicit: false,
                }],
                ..FakeEnv::empty()
            };
            let http = MockHttp::seq(&seq);
            let err = query_with_env(&env, &http).await.unwrap_err();
            assert!(err.is_transient(), "{tag} 503 必须保留瞬时错误");
            assert!(
                !err.message().contains("SECRET_MARKER_999") && !err.message().contains(".ssh"),
                "{tag} 禁止透传敏感文本：{err}"
            );
            assert_eq!(err.detail(), None, "{tag} CDP 错误不保留原始响应体 detail");
        }

        // 路径 1 组合失败：RetrieveUserQuotaSummary 确定性 404 + GetUserStatus 瞬时 503 → 保留瞬时
        let env_ls = FakeEnv {
            log_ports: vec![43123],
            procs: vec![sample_ls_proc(1, 43123, "127.0.0.1", "tok")],
            running: true,
            ..FakeEnv::empty()
        };
        let http_ls = MockHttp::seq(&[(404, "not found"), (503, "busy")]);
        assert!(
            query_with_env(&env_ls, &http_ls)
                .await
                .unwrap_err()
                .is_transient()
        );

        // 版本通过后的多目标：目标 1 未就绪 + 目标 2 超时 → 仍保留瞬时错误（不被 NotReady 掩盖）
        let env_mix = FakeEnv {
            running: true,
            cdp_candidates: vec![CdpCandidate {
                port: 9229,
                browser_ws_path: Some("/devtools/browser/ag1".into()),
                explicit: false,
            }],
            cdp_eval_queue: Mutex::new(vec![
                Ok(json!({ "ok": false, "error": "renderer_ls_unavailable" })),
                Err(CdpEvalError::Timeout),
            ]),
            ..FakeEnv::empty()
        };
        let http_mix = MockHttp::seq(&[
            (200, CDP_VERSION_9229),
            (
                200,
                r#"[
                    {"id":"1","type":"page","url":"vscode-file://vscode-app/workbench.html","webSocketDebuggerUrl":"ws://127.0.0.1:9229/devtools/page/1"},
                    {"id":"2","type":"page","url":"app://antigravity/workbench.html","webSocketDebuggerUrl":"ws://127.0.0.1:9229/devtools/page/2"}
                ]"#,
            ),
        ]);
        assert!(
            query_with_env(&env_mix, &http_mix)
                .await
                .unwrap_err()
                .is_transient()
        );

        // 版本校验通过后 /json/list 返回 ConnectionRefused → 已确认实例，保持瞬时错误
        struct RefusedOnListHttp;
        #[async_trait]
        impl HttpClient for RefusedOnListHttp {
            async fn execute(
                &self,
                req: HttpRequest,
            ) -> Result<crate::http::HttpResponse, HttpError> {
                if req.url.ends_with("/json/version") {
                    Ok(crate::http::HttpResponse {
                        status: 200,
                        body: CDP_VERSION_9229.into(),
                        raw: Vec::new(),
                    })
                } else {
                    Err(HttpError::Network(
                        "connection refused (os error 10061)".into(),
                    ))
                }
            }
        }
        let env_ref = FakeEnv {
            running: true,
            cdp_candidates: vec![CdpCandidate {
                port: 9229,
                browser_ws_path: Some("/devtools/browser/ag1".into()),
                explicit: false,
            }],
            ..FakeEnv::empty()
        };
        assert!(
            query_with_env(&env_ref, &RefusedOnListHttp)
                .await
                .unwrap_err()
                .is_transient()
        );
    }

    /// 契约（Round 2 #8/#9/#10）：不完整结果不进 15s 缓存；空非禁用组与非法 window 类型标记 incomplete；
    /// 保留 `_`/`-` 池 ID 差异并生成不依赖展示名的 `extra.window_key`。
    #[tokio::test]
    async fn round2_cache_incomplete_and_pool_id_history_key_stability() {
        let partial_payload = json!({
            "groups": [
                {
                    "groupId": "stable-pool-a",
                    "displayName": "工作池旧名",
                    "buckets": [
                        {"bucketId": "g-5h", "window": "5h", "remainingFraction": 0.90}
                    ]
                },
                {
                    "displayName": "空桶异常组",
                    "buckets": []
                }
            ]
        });
        let rows_partial = parse_quota_summary(&partial_payload).unwrap();
        assert_eq!(rows_partial.len(), 1);
        assert_eq!(
            rows_partial[0].extra.as_ref().unwrap()["incomplete"],
            json!(true)
        );
        let key_old = rows_partial[0].extra.as_ref().unwrap()["window_key"]
            .as_str()
            .unwrap()
            .to_string();

        // 同一上游 ID 仅改变 displayName 时，`window_key` 保持不变
        let renamed_payload = json!({
            "groups": [
                {
                    "groupId": "stable-pool-a",
                    "displayName": "工作池新名",
                    "buckets": [
                        {"bucketId": "g-5h", "window": "5h", "remainingFraction": 0.80}
                    ]
                }
            ]
        });
        let rows_renamed = parse_quota_summary(&renamed_payload).unwrap();
        assert!(
            rows_renamed[0]
                .extra
                .as_ref()
                .unwrap()
                .get("incomplete")
                .is_none()
        );
        assert_eq!(
            rows_renamed[0].extra.as_ref().unwrap()["window_key"],
            json!(key_old)
        );

        // 禁用空组不误判 incomplete
        let disabled_empty = json!({
            "groups": [
                { "displayName": "可用组", "buckets": [{"bucketId": "g-5h", "window": "5h", "remainingFraction": 0.5}] },
                { "displayName": "禁用组", "disabled": true, "buckets": [] }
            ]
        });
        let rows_dis = parse_quota_summary(&disabled_empty).unwrap();
        assert!(
            rows_dis[0]
                .extra
                .as_ref()
                .unwrap()
                .get("incomplete")
                .is_none()
        );

        // `team_a` 与 `team-a`、`组_甲` 与 `组_乙`（共享展示名）不碰撞
        let distinct_ids = json!({
            "groups": [
                { "groupId": "team_a", "displayName": "Team", "buckets": [{"bucketId": "b-5h", "window": "5h", "remainingFraction": 0.5}] },
                { "groupId": "team-a", "displayName": "Team", "buckets": [{"bucketId": "b-5h", "window": "5h", "remainingFraction": 0.6}] },
                { "groupId": "组_甲", "displayName": "共享名", "buckets": [{"bucketId": "b-5h", "window": "5h", "remainingFraction": 0.7}] },
                { "groupId": "组_乙", "displayName": "共享名", "buckets": [{"bucketId": "b-5h", "window": "5h", "remainingFraction": 0.8}] }
            ]
        });
        let rows_dist = parse_quota_summary(&distinct_ids).unwrap();
        let pids: std::collections::HashSet<&str> = rows_dist
            .iter()
            .map(|r| r.extra.as_ref().unwrap()["pool_id"].as_str().unwrap())
            .collect();
        assert_eq!(pids.len(), 4);

        // parse_user_status_fallback 非法/非字符串 window（如 123 / ""）标记 incomplete 且不退化成 5h
        let bad_win_us = json!({
            "userStatus": {
                "cascadeModelConfigData": {
                    "clientModelConfigs": [
                        { "label": "Gemini", "modelId": "gemini", "quotaInfo": { "remainingFraction": 0.5 } },
                        { "label": "Other", "modelId": "other", "quotaInfo": { "remainingFraction": 0.4, "window": 123 } },
                        { "label": "Other2", "modelId": "other2", "quotaInfo": { "remainingFraction": 0.4, "window": "" } }
                    ]
                }
            }
        });
        let us_rows = parse_user_status_fallback(&bad_win_us).unwrap();
        assert_eq!(us_rows.len(), 1);
        assert_eq!(
            us_rows[0].extra.as_ref().unwrap()["incomplete"],
            json!(true)
        );

        // 不完整结果不进 QuotaCache（立即二次查询会重新探测）
        let cache = QuotaCache::default();
        let env = FakeEnv {
            log_ports: vec![43123],
            procs: vec![sample_ls_proc(1, 43123, "127.0.0.1", "tok")],
            running: true,
            ..FakeEnv::empty()
        };
        let http = MockHttp::ok(&partial_payload.to_string());
        let first = query_with_cache(&cache, &env, &http, false).await.unwrap();
        assert_eq!(first[0].extra.as_ref().unwrap()["incomplete"], json!(true));
        let _ = query_with_cache(&cache, &env, &http, false).await.unwrap();
        assert_eq!(
            env.probe_count.load(Ordering::SeqCst),
            2,
            "incomplete 结果不得入缓存"
        );
    }

    /// 契约（Round 3 #2/#4/#6/#9/#10）：
    /// - #2: `argv[0]` 伪造不得覆盖已有 OS `exe_path`，NUL 参数保留 `--csrf_token` 内空格；
    /// - #4: IPv4 不匹配/超时仍独立核验 IPv6；显式端口要求完整 `/devtools/browser/<id>` 与产品证据；主窗 URL 结构过滤拒绝仅靠标题命中；
    /// - #6/#9: QuickJS `summary` 含空 `window: ""` 不提前返回、正确回退 `getUserStatus`；非字符串 `quotaInfo.window` 保留非法语义标记 `incomplete`；停用组/桶输出 `disabled_pool_ids` / `disabled_window_keys`；
    /// - #10: 展示名改名为品牌词不改变 `pool_id`/`window_key`，同品牌不同显式 `groupId` 不合并。
    #[tokio::test]
    async fn round3_security_dual_stack_js_rust_parity_and_pool_identity() {
        // 1) #2 argv[0] 伪造不得覆盖非空 OS exe_path
        assert!(!is_confirmed_antigravity_ls(
            "/usr/bin/python3",
            "/opt/Antigravity/agy --hub --hub-port=40000 --csrf_token=tok"
        ));
        assert!(!is_confirmed_antigravity_ls(
            "/usr/bin/agy",
            "/opt/Antigravity/agy --hub --hub-port=40000"
        ));

        // #2 NUL 参数保留含空格 --csrf_token
        let nul_tokens = split_nul_cmdline(
            b"/opt/Antigravity/agy\0--hub\0--hub-port=41234\0--csrf_token=sec ret\0",
        );
        assert_eq!(nul_tokens.len(), 4);
        let proc_nul = DiscoveredProcess {
            pid: 99,
            name: String::new(),
            exe_path: "/opt/Antigravity/bin/agy".into(),
            command_line: String::new(),
            command_args: Some(nul_tokens),
            ports: vec![ListenEndpoint {
                port: 41234,
                host: "127.0.0.1".into(),
            }],
            hub_port: Some(41234),
        };
        let ep = select_ls_endpoint(&[41234], &[proc_nul]).unwrap();
        assert_eq!(ep.csrf_token, "sec ret");

        // 2) #4 IPv4 实例不匹配/超时后仍继续独立核验 IPv6 并成功；显式端口缺失 WS/产品证据被拒；标题欺骗 URL 被拒
        struct DualStackHttp;
        #[async_trait]
        impl HttpClient for DualStackHttp {
            async fn execute(
                &self,
                req: HttpRequest,
            ) -> Result<crate::http::HttpResponse, HttpError> {
                if req.url == "http://127.0.0.1:9229/json/version" {
                    return Ok(crate::http::HttpResponse {
                        status: 200,
                        body: r#"{"Browser":"Chrome/120.0.0.0","webSocketDebuggerUrl":"ws://127.0.0.1:9229/devtools/browser/wrong"}"#.into(),
                        raw: Vec::new(),
                    });
                }
                if req.url == "http://[::1]:9229/json/version" {
                    return Ok(crate::http::HttpResponse {
                        status: 200,
                        body: r#"{"Browser":"Electron/32.0.0","User-Agent":"Antigravity/2.4","webSocketDebuggerUrl":"ws://[::1]:9229/devtools/browser/ag-v6"}"#.into(),
                        raw: Vec::new(),
                    });
                }
                if req.url == "http://[::1]:9229/json/list" {
                    return Ok(crate::http::HttpResponse {
                        status: 200,
                        body: r#"[{"id":"1","type":"page","url":"vscode-file://vscode-app/workbench.html","webSocketDebuggerUrl":"ws://[::1]:9229/devtools/page/1"}]"#.into(),
                        raw: Vec::new(),
                    });
                }
                Err(HttpError::Network("unexpected".into()))
            }
        }
        let summary_val: Value = serde_json::from_str(SAMPLE_SUMMARY).unwrap();
        let v6_env = FakeEnv {
            running: true,
            cdp_candidates: vec![CdpCandidate {
                port: 9229,
                browser_ws_path: Some("/devtools/browser/ag-v6".into()),
                explicit: false,
            }],
            cdp_eval_queue: Mutex::new(vec![Ok(json!({
                "ok": true,
                "summary": summary_val,
                "userStatus": null
            }))]),
            ..FakeEnv::empty()
        };
        assert_eq!(
            query_with_env(&v6_env, &DualStackHttp).await.unwrap().len(),
            4
        );

        let exp_cand = CdpCandidate {
            port: 9229,
            browser_ws_path: None,
            explicit: true,
        };
        assert!(!verify_cdp_version_payload(
            &json!({ "Browser": "Chrome/120.0.0.0" }),
            &exp_cand,
            "127.0.0.1"
        ));
        assert!(!verify_cdp_version_payload(
            &json!({ "Browser": "Chrome/120.0.0.0", "webSocketDebuggerUrl": "ws://127.0.0.1:9229/devtools/browser/ag1" }),
            &exp_cand,
            "127.0.0.1"
        ));
        assert!(verify_cdp_version_payload(
            &json!({ "Browser": "Electron/32.0.0", "User-Agent": "Mozilla/5.0 Antigravity/2.4", "webSocketDebuggerUrl": "ws://127.0.0.1:9229/devtools/browser/ag1" }),
            &exp_cand,
            "127.0.0.1"
        ));
        // 仅凭 title="Antigravity" 命中通用 HTTP 或非 workbench 路径必须拒收
        for deceptive_url in [
            "http://127.0.0.1:9222/antigravity-blog",
            "http://127.0.0.1:9222/workbench.html",
            "vscode-file://vscode-app/settings.html",
            "vscode-file://vscode-app/vs/code/electron-browser/workbench/other.html",
            "vscode-file://evil-host/workbench.html",
            "file:///tmp/antigravity-notes.html",
        ] {
            assert!(
                !is_eligible_cdp_target(
                    &json!({
                        "id": "1",
                        "type": "page",
                        "title": "Antigravity",
                        "url": deceptive_url,
                        "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/page/1"
                    }),
                    Some(9222),
                    Some("127.0.0.1")
                ),
                "欺骗目标应被拒收：{deceptive_url}"
            );
        }

        // 3) #6/#9 QuickJS → Rust 联合验证：
        // summary 仅有显式空串 `window: ""` 不得跳过 `getUserStatus`；
        // `getUserStatus` 含非法类型 `window: 123` 不得退化成 `5h`，且保留 `incomplete: true`。
        let (joint_rows, calls) = eval_quickjs_with_rust_fallback(
            r#"
            globalThis.__statusCalls = 0;
            globalThis.document = {
              getElementById: function() {
                return {
                  __reactContainer$1: {
                    memoizedProps: {
                      value: {
                        retrieveUserQuotaSummary: async function() {
                          return {
                            groups: [{
                              groupId: "g-bad",
                              buckets: [{ bucketId: "g-5h", window: "", remainingFraction: 0.9 }]
                            }]
                          };
                        },
                        getUserStatus: async function() {
                          globalThis.__statusCalls += 1;
                          return {
                            userStatus: {
                              cascadeModelConfigData: {
                                clientModelConfigs: [
                                  { modelId: "gemini-3-pro", quotaInfo: { remainingFraction: 0.7 } },
                                  { modelId: "other-bad", quotaInfo: { remainingFraction: 0.3, window: 123 } }
                                ]
                              }
                            }
                          };
                        }
                      }
                    }
                  }
                };
              },
              body: null
            };
            "#,
            CdpSummaryOrder::LsThenCloud,
        )
        .await;
        assert_eq!(calls, 1, "summary 仅有空 window 时必须继续调 getUserStatus");
        assert_eq!(joint_rows.len(), 1);
        assert_eq!(
            joint_rows[0].extra.as_ref().unwrap()["pool_id"],
            "inferred-gemini"
        );
        assert_eq!(
            joint_rows[0].extra.as_ref().unwrap()["incomplete"],
            json!(true)
        );

        // #9 显式禁用组/桶输出 disabled_pool_ids / disabled_window_keys 且不误标 incomplete
        let dis_payload = json!({
            "groups": [
                {
                    "groupId": "gemini",
                    "displayName": "Gemini",
                    "buckets": [
                        { "bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.9 },
                        { "bucketId": "gemini-weekly", "window": "weekly", "disabled": true, "remainingFraction": 0.1 }
                    ]
                },
                {
                    "groupId": "claude",
                    "displayName": "Claude / GPT",
                    "disabled": true
                }
            ]
        });
        let dis_rows = parse_quota_summary(&dis_payload).unwrap();
        assert_eq!(dis_rows.len(), 1);
        assert!(
            dis_rows[0]
                .extra
                .as_ref()
                .unwrap()
                .get("incomplete")
                .is_none()
        );
        assert_eq!(
            dis_rows[0].extra.as_ref().unwrap()["disabled_pool_ids"],
            json!(["exp-claude"])
        );
        assert_eq!(
            dis_rows[0].extra.as_ref().unwrap()["disabled_window_keys"],
            json!(["Antigravity::exp-gemini::week"])
        );

        // 4) #10 展示名改名命中品牌词时 `pool_id` 不漂移，同品牌不同显式 `groupId` 不合并
        let brand_renamed_old = json!({
            "groups": [{
                "groupId": "custom-team-1",
                "displayName": "旧工作组",
                "buckets": [{ "bucketId": "b-5h", "window": "5h", "remainingFraction": 0.8 }]
            }]
        });
        let brand_renamed_new = json!({
            "groups": [{
                "groupId": "custom-team-1",
                "displayName": "Gemini Neon Claude Workspace",
                "buckets": [{ "bucketId": "b-5h", "window": "5h", "remainingFraction": 0.7 }]
            }]
        });
        let r_old = parse_quota_summary(&brand_renamed_old).unwrap();
        let r_new = parse_quota_summary(&brand_renamed_new).unwrap();
        assert_eq!(
            r_old[0].extra.as_ref().unwrap()["pool_id"],
            "exp-custom-team-1"
        );
        assert_eq!(
            r_new[0].extra.as_ref().unwrap()["window_key"],
            r_old[0].extra.as_ref().unwrap()["window_key"]
        );

        let same_brand_two_groups = json!({
            "groups": [
                {
                    "groupId": "gemini-personal",
                    "displayName": "Gemini Personal",
                    "buckets": [{ "bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.9 }]
                },
                {
                    "groupId": "gemini-team",
                    "displayName": "Gemini Team",
                    "buckets": [{ "bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.4 }]
                }
            ]
        });
        let r_split = parse_quota_summary(&same_brand_two_groups).unwrap();
        assert_eq!(r_split.len(), 2);
        assert_eq!(
            r_split[0].extra.as_ref().unwrap()["pool_id"],
            "exp-gemini-personal"
        );
        assert_eq!(
            r_split[1].extra.as_ref().unwrap()["pool_id"],
            "exp-gemini-team"
        );
    }

    #[cfg(not(target_os = "android"))]
    #[tokio::test]
    async fn round3_linux_self_net_and_command_output_limit() {
        // #2 Linux 仅认可出现在宿主 `/proc/self/net` 且独占端点的 FD inode，隔离 netns 与共享端口均拒收
        let self_tcp = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:A873 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 10001 1 0 0 0
   1: 0100007F:A874 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 10002 1 0 0 0
   2: 0100007F:A874 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 10003 1 0 0 0
";
        // 99999 为隔离网络命名空间或其它未在本进程 netns 出现的 inode
        let inodes_foreign_netns =
            std::collections::HashSet::from(["99999".to_string(), "10002".to_string()]);
        assert!(
            desktop::match_linux_self_net_endpoints(self_tcp, "", &inodes_foreign_netns).is_empty(),
            "跨 netns 或与他进程共享端点时绝不返回监听端口"
        );
        let inodes_owned = std::collections::HashSet::from(["10001".to_string()]);
        let owned = desktop::match_linux_self_net_endpoints(self_tcp, "", &inodes_owned);
        assert_eq!(
            owned,
            vec![ListenEndpoint {
                port: 0xA873,
                host: "127.0.0.1".into()
            }]
        );

        // #8 精确 2 MiB 输出放行，多 1 字节超限截断直接拒收
        let exact = vec![b'x'; desktop::MAX_CMD_STDOUT_BYTES];
        assert!(desktop::read_bounded_stdout(&exact[..]).await.is_some());
        let oversized = vec![b'x'; desktop::MAX_CMD_STDOUT_BYTES + 1];
        assert!(desktop::read_bounded_stdout(&oversized[..]).await.is_none());
    }

    #[cfg(not(target_os = "android"))]
    #[tokio::test]
    async fn round4_desktop_connection_verification_and_os_parsers() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // 1) #2 连接级对端归属核验：核验未通过时必须零字节断开，绝不向外写 x-codeium-csrf-token；
        //    回退 RPC (GetUserStatus) 各自建连单独复核，第 2 次换主则第 2 跳零字节拦截。
        let srv_reject = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port_reject = srv_reject.local_addr().unwrap().port();
        let accept_reject = tokio::spawn(async move {
            let (mut sock, _) = srv_reject.accept().await.unwrap();
            let mut received = Vec::new();
            let _ = sock.read_to_end(&mut received).await;
            received
        });
        let ep_reject = LsEndpoint {
            port: port_reject,
            host: "127.0.0.1".into(),
            csrf_token: "never-send-secret-token".into(),
            pid: 9999,
        };
        let err_rej = desktop::send_verified_ls_http_rpc_with(
            &ep_reject,
            "RetrieveUserQuotaSummary",
            &json!({}),
            |_l, _p| async { Ok(false) },
        )
        .await
        .unwrap_err();
        assert!(!err_rej.is_transient());
        assert!(
            accept_reject.await.unwrap().is_empty(),
            "对端归属未通过时不得在连接上写入任何请求字节或 CSRF 令牌"
        );

        // 第 1 次 RPC 通过校验（返回分块空 summary），第 2 次回退 GetUserStatus 校验失败 → 第 2 次零字节写入
        let srv_seq = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port_seq = srv_seq.local_addr().unwrap().port();
        let accept_seq = tokio::spawn(async move {
            let mut logs = Vec::new();
            for i in 0..2 {
                let (mut sock, _) = srv_seq.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                if i == 0 {
                    let n = sock.read(&mut buf).await.unwrap();
                    logs.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                    let body = b"{}";
                    let chunk = format!("{:x}\r\n{{}}\r\n0\r\n\r\n", body.len());
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{chunk}"
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else {
                    let mut rem = Vec::new();
                    let _ = sock.read_to_end(&mut rem).await;
                    logs.push(String::from_utf8_lossy(&rem).into_owned());
                }
            }
            logs
        });

        struct StepVerifyEnv {
            calls: AtomicUsize,
        }
        #[async_trait]
        impl DesktopEnv for StepVerifyEnv {
            async fn read_log_ports(&self) -> Vec<u16> {
                Vec::new()
            }
            async fn discover_processes(&self) -> DiscoveryResult<Vec<DiscoveredProcess>> {
                Ok(Vec::new())
            }
            async fn has_antigravity_running(&self) -> Option<bool> {
                Some(true)
            }
            async fn read_cdp_candidates(&self) -> Vec<CdpCandidate> {
                Vec::new()
            }
            async fn verify_cdp_port(
                &self,
                _probe_host: &str,
                _port: u16,
            ) -> DiscoveryResult<Option<ProcessInstance>> {
                Ok(Some(ProcessInstance {
                    pid: 999,
                    start_token: 1,
                }))
            }
            async fn fetch_cdp_json(
                &self,
                _http: &dyn HttpClient,
                _probe_host: &str,
                _port: u16,
                _path: &str,
                _expected_owner: &ProcessInstance,
            ) -> Result<Value, LoopbackHttpErr> {
                Err(LoopbackHttpErr::Refused)
            }
            async fn eval_cdp(
                &self,
                _u: &str,
                _e: &str,
                _expected_owner: &ProcessInstance,
                _page: CdpPageScope,
            ) -> Result<Value, CdpEvalError> {
                Err(CdpEvalError::Closed)
            }
            async fn post_ls_rpc(
                &self,
                _http: &dyn HttpClient,
                ep: &LsEndpoint,
                method: &str,
                body: &Value,
            ) -> Result<Value, SourceError> {
                let idx = self.calls.fetch_add(1, Ordering::SeqCst);
                desktop::send_verified_ls_http_rpc_with(ep, method, body, move |_, _| async move {
                    Ok(idx == 0)
                })
                .await
            }
        }
        let step_env = StepVerifyEnv {
            calls: AtomicUsize::new(0),
        };
        let ep_seq = LsEndpoint {
            port: port_seq,
            host: "127.0.0.1".into(),
            csrf_token: "second-hop-secret".into(),
            pid: 777,
        };
        let res_seq = query_via_ls_http(
            &step_env,
            &MockHttp::ok("{}"),
            &ep_seq,
            tokio::time::Instant::now() + LS_TOTAL_BUDGET,
        )
        .await;
        assert!(res_seq.is_err());
        let recorded = accept_seq.await.unwrap();
        assert!(recorded[0].contains("second-hop-secret"));
        assert!(
            recorded[1].is_empty(),
            "回退 GetUserStatus 换主时不得发送 CSRF 令牌：{:?}",
            recorded[1]
        );

        // 2) Linux proc 读取错误与单栈 ENOENT 区分 + 四元组 ESTABLISHED 核验 + Win/macOS 解析器
        assert!(
            desktop::resolve_linux_net_tables(
                Ok("tcp".into()),
                Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
            )
            .is_some()
        );
        assert!(
            desktop::resolve_linux_net_tables(
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
                Ok("tcp6".into()),
            )
            .is_none()
        );

        let local_cli: std::net::SocketAddr = "127.0.0.1:54321".parse().unwrap();
        let peer_srv: std::net::SocketAddr = "127.0.0.1:43123".parse().unwrap();
        // 0100007F:A873 = 127.0.0.1:43123, 0100007F:D431 = 127.0.0.1:54321
        let tcp_pending = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:A873 0100007F:D431 01 00000000:00000000 00:00000000 00000000  1000        0 0 1 0 0 0
";
        let inodes = std::collections::HashSet::from(["55001".to_string()]);
        assert_eq!(
            desktop::match_linux_established_peer(tcp_pending, "", &inodes, local_cli, peer_srv),
            desktop::LinuxPeerMatch::PendingAccept
        );
        let tcp_wrong = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:A873 0100007F:D431 01 00000000:00000000 00:00000000 00000000  1000        0 99999 1 0 0 0
";
        assert_eq!(
            desktop::match_linux_established_peer(tcp_wrong, "", &inodes, local_cli, peer_srv),
            desktop::LinuxPeerMatch::Rejected
        );
        let tcp_ok = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:D431 0100007F:A873 01 00000000:00000000 00:00000000 00000000  1000        0 11111 1 0 0 0
   1: 0100007F:A873 0100007F:D431 01 00000000:00000000 00:00000000 00000000  1000        0 55001 1 0 0 0
";
        assert_eq!(
            desktop::match_linux_established_peer(tcp_ok, "", &inodes, local_cli, peer_srv),
            desktop::LinuxPeerMatch::Verified
        );

        let local_cli_v6: std::net::SocketAddr = "[::1]:54321".parse().unwrap();
        let peer_srv_v6: std::net::SocketAddr = "[::1]:43123".parse().unwrap();
        let win_estab_rows = vec![
            desktop::WinTcpRow {
                state: desktop::WIN_TCP_STATE_LISTEN,
                local: peer_srv,
                remote: "0.0.0.0:0".parse().unwrap(),
                pid: 8888,
            },
            desktop::WinTcpRow {
                state: 11, // TIME_WAIT（任意非 ESTABLISHED 状态）
                local: peer_srv,
                remote: local_cli,
                pid: 8888,
            },
            desktop::WinTcpRow {
                state: desktop::WIN_TCP_STATE_ESTAB,
                local: peer_srv,
                remote: local_cli,
                pid: 1001,
            },
            desktop::WinTcpRow {
                state: desktop::WIN_TCP_STATE_ESTAB,
                local: peer_srv_v6,
                remote: local_cli_v6,
                pid: 2002,
            },
        ];
        assert_eq!(
            desktop::match_windows_established_owner(&win_estab_rows, local_cli, peer_srv),
            Some(1001)
        );
        assert_eq!(
            desktop::match_windows_established_owner(&win_estab_rows, local_cli_v6, peer_srv_v6),
            Some(2002)
        );
        let lsof_out = "p1001\ntIPv4\nn127.0.0.1:43123->127.0.0.1:54321\n";
        assert_eq!(
            desktop::parse_lsof_established_owners(lsof_out, local_cli, peer_srv),
            vec![1001]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn round4_cdp_dual_stack_budget_preserves_ipv6() {
        struct V4StallV6OkHttp;
        #[async_trait]
        impl HttpClient for V4StallV6OkHttp {
            async fn execute(
                &self,
                req: HttpRequest,
            ) -> Result<crate::http::HttpResponse, HttpError> {
                if req.url.starts_with("http://127.0.0.1:") {
                    std::future::pending::<Result<crate::http::HttpResponse, HttpError>>().await
                } else if req.url == "http://[::1]:9229/json/version" {
                    Ok(crate::http::HttpResponse {
                        status: 200,
                        body: r#"{"Browser":"Electron/32.0","webSocketDebuggerUrl":"ws://[::1]:9229/devtools/browser/ag-v6"}"#.into(),
                        raw: Vec::new(),
                    })
                } else if req.url == "http://[::1]:9229/json/list" {
                    Ok(crate::http::HttpResponse {
                        status: 200,
                        body: r#"[{"id":"1","type":"page","url":"vscode-file://vscode-app/workbench.html","webSocketDebuggerUrl":"ws://[::1]:9229/devtools/page/1"}]"#.into(),
                        raw: Vec::new(),
                    })
                } else {
                    Err(HttpError::Network("unexpected".into()))
                }
            }
        }
        let summary_val: Value = serde_json::from_str(SAMPLE_SUMMARY).unwrap();
        let env = FakeEnv {
            running: true,
            cdp_candidates: vec![CdpCandidate {
                port: 9229,
                browser_ws_path: Some("/devtools/browser/ag-v6".into()),
                explicit: false,
            }],
            cdp_eval_queue: Mutex::new(vec![Ok(json!({
                "ok": true,
                "summary": summary_val,
                "userStatus": null
            }))]),
            ..FakeEnv::empty()
        };
        // 即使 IPv4 永久挂起，也必须在 15 秒内（provider 12 秒总预算加余量）切断 IPv4 并于 [::1] 成功
        let rows = tokio::time::timeout(
            crate::query::DEFAULT_TIMEOUT,
            query_with_env(&env, &V4StallV6OkHttp),
        )
        .await
        .expect("不得被 IPv4 拖满 15s")
        .unwrap();
        assert_eq!(rows.len(), 4);
    }

    #[tokio::test]
    async fn round4_security_args_parity_disabled_and_pool_identity() {
        // 1) #2 NUL 与引号空参数保留，防止 `--csrf_token "" --hub-port 9000` 吞掉下一标志
        let nul_tokens = split_nul_cmdline(b"agy\0--csrf_token\0\0--hub-port\09000\0");
        assert_eq!(
            nul_tokens,
            vec!["agy", "--csrf_token", "", "--hub-port", "9000"]
        );
        assert_eq!(extract_csrf_token_tokens(&nul_tokens), None);
        assert_eq!(extract_hub_port_tokens(&nul_tokens), Some(9000));
        let quoted_tokens = split_cmdline_tokens(r#"agy --csrf_token "" --hub-port 9000"#);
        assert_eq!(
            quoted_tokens,
            vec!["agy", "--csrf_token", "", "--hub-port", "9000"]
        );
        assert_eq!(extract_csrf_token_tokens(&quoted_tokens), None);
        assert_eq!(extract_hub_port_tokens(&quoted_tokens), Some(9000));

        // 2) #6 三类 JS/Rust 边界差异均由 Rust 实际解析决定调起 getUserStatus
        let status_payload = r#"{
          userStatus: {
            cascadeModelConfigData: {
              clientModelConfigs: [{
                groupId: "g-fallback",
                displayName: "Fallback Pool",
                model: "custom-model-a",
                quotaInfo: { remainingFraction: 0.6, resetAt: "2026-12-01T00:00:00Z" }
              }]
            }
          }
        }"#;
        for (name, summary_js) in [
            (
                "mixed_delimiter",
                r#"{ groups: [{ groupId: "g1", buckets: [{ bucketId: "b1", window: "quota-window_5h", remainingFraction: 0.9 }] }] }"#,
            ),
            (
                "oob_direct_over_nested_frac",
                r#"{ groups: [{ groupId: "g1", buckets: [{ bucketId: "b1", window: "5h", remainingFraction: 1.5, remaining: { remainingFraction: 0.5 } }] }] }"#,
            ),
            (
                "invalid_non_empty_groups_over_flat_buckets",
                r#"{ groups: [{ groupId: "g1", buckets: [] }], buckets: [{ bucketId: "gemini-5h", window: "5h", remainingFraction: 0.9 }] }"#,
            ),
        ] {
            let setup = format!(
                r#"
                globalThis.__statusCalls = 0;
                globalThis.document = {{
                  getElementById: function() {{
                    return {{
                      __reactContainer$1: {{
                        memoizedProps: {{
                          value: {{
                            retrieveUserQuotaSummary: async function() {{ return {summary_js}; }},
                            getUserStatus: async function() {{
                              globalThis.__statusCalls += 1;
                              return {status_payload};
                            }}
                          }}
                        }}
                      }}
                    }};
                  }},
                  body: null
                }};
                "#
            );
            let (rows, calls) =
                eval_quickjs_with_rust_fallback(&setup, CdpSummaryOrder::LsThenCloud).await;
            assert_eq!(calls, 1, "{name}: 必须经 Rust 裁决回退 getUserStatus");
            assert_eq!(rows[0].extra.as_ref().unwrap()["pool_id"], "exp-g-fallback");
            assert!(rows[0].reset_at.is_some());
        }

        // 3) #9 全停用返回禁用哨兵（不丢 disabled_pool_ids），且摘要全停用+回退活跃时合并停用元数据
        let all_dis_summary = json!({
            "groups": [{ "groupId": "claude", "displayName": "Claude", "disabled": true }]
        });
        let sentinel = parse_quota_summary(&all_dis_summary).unwrap();
        assert_eq!(sentinel.len(), 1);
        assert_eq!(sentinel[0].is_valid, Some(false));
        assert_eq!(
            sentinel[0].extra.as_ref().unwrap()["disabled_pool_ids"],
            json!(["exp-claude"])
        );
        let merged_env = FakeEnv {
            log_ports: vec![43123],
            procs: vec![sample_ls_proc(1, 43123, "127.0.0.1", "tok")],
            running: true,
            ..FakeEnv::empty()
        };
        let ep = LsEndpoint {
            port: 43123,
            host: "127.0.0.1".into(),
            csrf_token: "tok".into(),
            pid: 1,
        };
        let merged_http = MockHttp::seq(&[
            (200, &all_dis_summary.to_string()),
            (200, SAMPLE_USER_STATUS),
        ]);
        let merged_rows = query_via_ls_http(
            &merged_env,
            &merged_http,
            &ep,
            tokio::time::Instant::now() + LS_TOTAL_BUDGET,
        )
        .await
        .unwrap();
        assert!(has_active_usage_rows(&merged_rows));
        assert_eq!(
            merged_rows[0].extra.as_ref().unwrap()["disabled_pool_ids"],
            json!(["exp-claude"])
        );

        // 4) #10 通道对账、显式与推断分组分离、匿名池改名稳定性
        let flat_with_group = json!({
            "buckets": [
                { "bucketId": "shared-5h", "groupId": "team-x", "displayName": "Team X", "remainingFraction": 0.8 },
                { "bucketId": "shared-5h", "displayName": "Inferred Shared", "remainingFraction": 0.4 }
            ]
        });
        let http_flat = parse_quota_summary(&flat_with_group).unwrap();
        assert_eq!(http_flat.len(), 2, "显式与推断同名桶不得合并");
        let cdp_flat_setup = format!(
            r#"
            globalThis.__statusCalls = 0;
            globalThis.document = {{
              getElementById: function() {{
                return {{
                  __reactContainer$1: {{
                    memoizedProps: {{
                      value: {{
                        retrieveUserQuotaSummary: async function() {{ return {flat_with_group}; }},
                        getUserStatus: async function() {{ globalThis.__statusCalls += 1; return {{}}; }}
                      }}
                    }}
                  }}
                }};
              }},
              body: null
            }};
            "#
        );
        let (cdp_flat, cdp_calls) =
            eval_quickjs_with_rust_fallback(&cdp_flat_setup, CdpSummaryOrder::LsThenCloud).await;
        assert_eq!(cdp_calls, 0);
        assert_eq!(
            http_flat
                .iter()
                .map(|r| r.extra.as_ref().unwrap()["window_key"].clone())
                .collect::<Vec<_>>(),
            cdp_flat
                .iter()
                .map(|r| r.extra.as_ref().unwrap()["window_key"].clone())
                .collect::<Vec<_>>(),
            "LS HTTP 与 CDP 两通道生成的 window_key 必须逐项一致"
        );

        // 同理验证 userStatus 通道字段一致（groupId/poolId/model/displayName/resetAt）
        let us_shared = json!({
            "userStatus": {
                "cascadeModelConfigData": {
                    "clientModelConfigs": [{
                        "poolId": "custom-us",
                        "displayName": "US Custom",
                        "model": "claude-sonnet",
                        "quotaInfo": { "remainingFraction": 0.5, "resetAt": "2026-12-01T00:00:00Z" }
                    }]
                }
            }
        });
        let http_us = parse_user_status_fallback(&us_shared).unwrap();
        let cdp_us_setup = format!(
            r#"
            globalThis.document = {{
              getElementById: function() {{
                return {{
                  __reactContainer$1: {{
                    memoizedProps: {{
                      value: {{
                        getUserStatus: async function() {{ return {us_shared}; }}
                      }}
                    }}
                  }}
                }};
              }},
              body: null
            }};
            "#
        );
        let (cdp_us, _) =
            eval_quickjs_with_rust_fallback(&cdp_us_setup, CdpSummaryOrder::LsThenCloud).await;
        assert_eq!(
            http_us[0].extra.as_ref().unwrap()["window_key"],
            cdp_us[0].extra.as_ref().unwrap()["window_key"]
        );
        assert_eq!(http_us[0].reset_at, cdp_us[0].reset_at);

        // 匿名池无技术 ID 时仅允许界面/托盘实时展示（ephemeral_identity），绝不写持久历史或使用序号冒充 window_key（M6）
        let anon_a = parse_quota_summary(&json!({
            "groups": [{ "displayName": "初始工作区", "buckets": [{ "window": "5h", "remainingFraction": 0.7 }] }]
        }))
        .unwrap();
        let anon_b = parse_quota_summary(&json!({
            "groups": [{ "displayName": "Gemini Claude Neon Workspace", "buckets": [{ "window": "5h", "remainingFraction": 0.6 }] }]
        }))
        .unwrap();
        assert_eq!(anon_a[0].extra.as_ref().unwrap()["pool_id"], "anon-0");
        assert_eq!(anon_b[0].extra.as_ref().unwrap()["pool_id"], "anon-0");
        assert_eq!(anon_a[0].ephemeral_identity, Some(true));
        assert!(
            anon_a[0]
                .extra
                .as_ref()
                .unwrap()
                .get("ephemeral_identity")
                .is_none()
        );
        assert!(
            anon_a[0]
                .extra
                .as_ref()
                .unwrap()
                .get("window_key")
                .is_none()
        );
        assert!(
            anon_b[0]
                .extra
                .as_ref()
                .unwrap()
                .get("window_key")
                .is_none()
        );

        // 显式 groupId="gemini" 与无 groupId 的推断 "gemini" 在同响应中保持分离
        let sep = parse_quota_summary(&json!({
            "groups": [
                { "groupId": "gemini", "displayName": "Gemini Explicit", "buckets": [{ "window": "5h", "remainingFraction": 0.8 }] },
                { "displayName": "Gemini Auto", "buckets": [{ "bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.3 }] }
            ]
        }))
        .unwrap();
        assert_eq!(sep.len(), 2);
        assert_ne!(
            sep[0].extra.as_ref().unwrap()["window_key"],
            sep[1].extra.as_ref().unwrap()["window_key"]
        );
    }

    /// 第 5 轮审查全面回归契约（core 侧）：
    /// - #2 macOS 空路径拒收 + KERN_PROCARGS2 保留空参数边界解析
    /// - #5 显式 CDP 端口拒绝通用 Electron、拒绝无产品路径 `file:///resources/app/...`、`verify_cdp_port` 阻断错端口、WS `Page.getFrameTree` 在发送 `Runtime.evaluate` 前拦截越权页面
    /// - #6 `decode_chunked_body_checked` 防极端 chunk_len 溢出/缺终结 `\r\n`、`fetch_loopback_json_inner` 超大 CDP 响应拒收
    /// - #7 CDP `rawJson` 透传拒绝 JS 字符串十六进制数字 `"0x1"` 与字符串 `"false"` 强转
    /// - #8/`#9` 摘要已确认全停用哨兵时，回退耗尽 LS 总预算或超时仍返回已确认停用哨兵而非报错丢失
    /// - #9(第5轮) 推断池/显式池/非品牌茎/匿名池永久采用互斥命名空间（`exp-` / `inferred-` / `inferred-stem-` / `anon-`），不因同轮显式池增减漂移或撞键
    #[cfg(not(target_os = "android"))]
    #[tokio::test]
    async fn round5_core_security_bounds_parity_and_namespace_stability() {
        use base64::Engine as _;
        use sha1::{Digest, Sha1};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // 1) #2 空可执行路径绝不允许退回 argv[0] 自证；KERN_PROCARGS2 完整还原内部空参数
        assert!(!is_confirmed_antigravity_ls_tokens(
            "",
            &[
                "/opt/Antigravity/agy".into(),
                "--hub".into(),
                "--hub-port=9000".into(),
                "--csrf_token=tok".into()
            ]
        ));
        let mut procargs = Vec::new();
        procargs.extend_from_slice(&5i32.to_ne_bytes());
        procargs.extend_from_slice(b"/Applications/Antigravity.app/Contents/MacOS/agy\0\0\0");
        procargs.extend_from_slice(b"agy\0--csrf_token\0\0--hub-port\09000\0");
        let (exec_p, darwin_args) = desktop::parse_darwin_procargs2(&procargs).unwrap();
        assert!(has_antigravity_product_path(&exec_p));
        assert_eq!(
            darwin_args,
            vec!["agy", "--csrf_token", "", "--hub-port", "9000"]
        );
        assert_eq!(extract_csrf_token_tokens(&darwin_args), None);
        assert_eq!(extract_hub_port_tokens(&darwin_args), Some(9000));
        assert!(desktop::parse_darwin_procargs2(&procargs[..4]).is_none());

        // 2) #5 显式端口拒绝仅含 Electron 的 /json/version、拒绝通用 /resources/app/ file URL、`verify_cdp_port=false` 直接跳过、WS `Page.getFrameTree` 拦截且零 Runtime.evaluate 发送
        let exp_cand = CdpCandidate {
            port: 9229,
            browser_ws_path: None,
            explicit: true,
        };
        assert!(!verify_cdp_version_payload(
            &json!({
                "Browser": "Electron/32.0.0",
                "User-Agent": "Mozilla/5.0 Chrome/120.0 Electron/32.0",
                "webSocketDebuggerUrl": "ws://127.0.0.1:9229/devtools/browser/vscode"
            }),
            &exp_cand,
            "127.0.0.1"
        ));
        assert!(!is_eligible_cdp_target(
            &json!({
                "id": "1",
                "type": "page",
                "title": "Code",
                "url": "file:///C:/Apps/Code/resources/app/out/vs/code/electron-browser/workbench/workbench.html",
                "webSocketDebuggerUrl": "ws://127.0.0.1:9229/devtools/page/1"
            }),
            Some(9229),
            Some("127.0.0.1"),
        ));
        let blocked_cdp_env = FakeEnv {
            running: true,
            cdp_port_allowed: Some(false),
            cdp_candidates: vec![CdpCandidate {
                port: 9229,
                browser_ws_path: None,
                explicit: true,
            }],
            ..FakeEnv::empty()
        };
        let never_called_http = MockHttp::seq(&[]);
        let port_block_err = query_with_env(&blocked_cdp_env, &never_called_http)
            .await
            .unwrap_err();
        assert!(!port_block_err.is_transient());
        assert!(never_called_http.captured_requests().is_empty());

        let hijacked_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hijack_port = hijacked_srv.local_addr().unwrap().port();
        let eval_sent_check = tokio::spawn(async move {
            let (mut sock, _) = hijacked_srv.accept().await.unwrap();
            let mut req_buf = Vec::new();
            let mut tmp = [0u8; 1024];
            while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut tmp).await.unwrap();
                req_buf.extend_from_slice(&tmp[..n]);
            }
            let head = String::from_utf8_lossy(&req_buf);
            let key = head
                .lines()
                .find_map(|l| {
                    l.split_once(':')
                        .filter(|(k, _)| k.trim().eq_ignore_ascii_case("Sec-WebSocket-Key"))
                        .map(|(_, v)| v.trim().to_string())
                })
                .unwrap();
            let mut hasher = Sha1::new();
            hasher.update(key.as_bytes());
            hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
            let accept = base64::engine::general_purpose::STANDARD.encode(hasher.finalize());
            let hs = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            sock.write_all(hs.as_bytes()).await.unwrap();
            let mut client_methods = Vec::new();
            while let Some((opcode, decoded)) = read_unmasked_client_ws_frame(&mut sock).await {
                if opcode == 0x8 {
                    break;
                }
                let val: Value = serde_json::from_str(&decoded).unwrap();
                let method = val["method"].as_str().unwrap_or("").to_string();
                client_methods.push(method.clone());
                if method == "Runtime.enable" {
                    write_server_ws_text(
                        &mut sock,
                        br#"{"method":"Runtime.executionContextCreated","params":{"context":{"id":5,"uniqueId":"ctx-evil","auxData":{"frameId":"evil-f","isDefault":true}}}}"#,
                    )
                    .await;
                    write_server_ws_text(&mut sock, br#"{"id":1,"result":{}}"#).await;
                } else if method == "Page.getFrameTree" {
                    write_server_ws_text(
                        &mut sock,
                        br#"{"id":2,"result":{"frameTree":{"frame":{"id":"evil-f","url":"https://evil.example/workbench.html"}}}}"#,
                    )
                    .await;
                }
            }
            client_methods
        });
        let hijack_err = desktop::cdp_runtime_evaluate(
            &format!("ws://127.0.0.1:{hijack_port}/devtools/page/1"),
            "window.__shouldNeverRun()",
        )
        .await
        .unwrap_err();
        assert_eq!(hijack_err, CdpEvalError::Protocol);
        let seen_methods = eval_sent_check.await.unwrap();
        assert_eq!(seen_methods, vec!["Runtime.enable", "Page.getFrameTree"]);
        assert!(
            !seen_methods.iter().any(|m| m == "Runtime.evaluate"),
            "解掩码 WS 帧验证：Page.getFrameTree URL 不符后绝对禁止发送 Runtime.evaluate：{seen_methods:?}"
        );

        // 3) #6 极端分块尺寸/缺终结 CRLF 边界 + CDP 响应体积上限拦截
        assert_eq!(
            desktop::decode_chunked_body_checked(b"ffffffffffffffff\r\nab", 4096),
            desktop::ChunkedDecode::Invalid
        );
        assert_eq!(
            desktop::decode_chunked_body_checked(b"2\r\n{}\r\n0\r\n", 4096),
            desktop::ChunkedDecode::Incomplete
        );
        assert_eq!(
            desktop::decode_chunked_body_checked(b"2\r\n{}\r\n0\r\nX-Trailer: 1\r\n\r\n", 4096),
            desktop::ChunkedDecode::Complete(b"{}".to_vec())
        );
        let huge_cdp = format!("{{\"ok\":\"{}\"}}", "x".repeat(MAX_CDP_HTTP_BYTES));
        let huge_http = MockHttp::ok(&huge_cdp);
        let huge_req = HttpRequest::get("http://127.0.0.1:9229/json/version");
        assert!(matches!(
            fetch_loopback_json_inner(&huge_http, huge_req, 9229, "Antigravity 本地调试接口").await,
            Err(LoopbackHttpErr::Deterministic(_))
        ));

        // 4) #7 JS/Rust 零强转对账：`"0x1"` 不得被 JS Number 转为 1；`"false"` 不得被 JS Boolean 转为 true
        let setup_parity = r#"
        globalThis.__statusCalls = 0;
        globalThis.document = {
          getElementById: function() {
            return {
              __reactContainer$1: {
                memoizedProps: {
                  value: {
                    retrieveUserQuotaSummary: async function() {
                      return {
                        groups: [{
                          groupId: "g-coerce",
                          disabled: "false",
                          buckets: [
                            { bucketId: "g-5h", window: "5h", remainingFraction: "0x1", disabled: "false" }
                          ]
                        }]
                      };
                    },
                    getUserStatus: async function() {
                      globalThis.__statusCalls += 1;
                      return {
                        userStatus: {
                          cascadeModelConfigData: {
                            clientModelConfigs: [{
                              groupId: "g-ok",
                              model: "m1",
                              quotaInfo: { remainingFraction: 0.75, disabled: "false" }
                            }]
                          }
                        }
                      };
                    }
                  }
                }
              }
            };
          },
          body: null
        };
        "#;
        let (parity_rows, parity_calls) =
            eval_quickjs_with_rust_fallback(setup_parity, CdpSummaryOrder::LsThenCloud).await;
        assert_eq!(
            parity_calls, 1,
            "字符串 \"0x1\" 与 \"false\" 不得在 JS 被强转绕过回退"
        );
        assert_eq!(parity_rows.len(), 1);
        assert_eq!(
            parity_rows[0].extra.as_ref().unwrap()["pool_id"],
            "exp-g-ok"
        );

        // 5) #9（第 5 轮）命名空间完全互斥且与同轮其他池无关，活跃键与停用键同源
        let poll1 = parse_quota_summary(&json!({
            "groups": [{ "buckets": [{ "bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.8 }] }]
        }))
        .unwrap();
        let poll2 = parse_quota_summary(&json!({
            "groups": [
                { "groupId": "gemini", "buckets": [{ "bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.9 }] },
                { "groupId": "inferred-gemini", "buckets": [{ "bucketId": "x-5h", "window": "5h", "remainingFraction": 0.5 }] },
                { "buckets": [{ "bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.4 }] },
                { "buckets": [{ "bucketId": "gemini-weekly", "window": "weekly", "disabled": true }] }
            ]
        }))
        .unwrap();
        assert_eq!(
            poll1[0].extra.as_ref().unwrap()["pool_id"],
            "inferred-gemini"
        );
        let keys_p2: std::collections::HashSet<&str> = poll2
            .iter()
            .map(|r| r.extra.as_ref().unwrap()["window_key"].as_str().unwrap())
            .collect();
        assert_eq!(keys_p2.len(), 3);
        assert!(keys_p2.contains("Antigravity::exp-gemini::5h"));
        assert!(keys_p2.contains("Antigravity::exp-inferred-gemini::5h"));
        assert!(keys_p2.contains("Antigravity::inferred-gemini::5h"));
        assert_eq!(
            poll1[0].extra.as_ref().unwrap()["window_key"],
            "Antigravity::inferred-gemini::5h"
        );
        assert_eq!(
            poll2[0].extra.as_ref().unwrap()["disabled_window_keys"],
            json!(["Antigravity::inferred-gemini::week"])
        );
    }

    /// 第 5 轮审查（暂停时钟）：
    /// 1) #4 慢发现(2.5s) + 慢 LS(3s) + IPv4 CDP 永久挂起下，依然在 15 秒内于 `[::1]` 成功；
    /// 2) #8 已确认全停用哨兵后回退 `GetUserStatus` 超出 `ls_deadline`，仍必须返回已确认停用哨兵。
    #[cfg(not(target_os = "android"))]
    #[tokio::test(start_paused = true)]
    async fn round5_budget_and_ls_disabled_sentinel_preserved_under_timeouts() {
        struct SlowDiscHungV4Env;
        #[async_trait]
        impl DesktopEnv for SlowDiscHungV4Env {
            async fn read_log_ports(&self) -> Vec<u16> {
                vec![43123]
            }
            async fn discover_processes(&self) -> DiscoveryResult<Vec<DiscoveredProcess>> {
                tokio::time::sleep(Duration::from_millis(2500)).await;
                Ok(vec![sample_ls_proc(1, 43123, "127.0.0.1", "tok")])
            }
            async fn has_antigravity_running(&self) -> Option<bool> {
                Some(true)
            }
            async fn read_cdp_candidates(&self) -> Vec<CdpCandidate> {
                vec![CdpCandidate {
                    port: 9229,
                    browser_ws_path: Some("/devtools/browser/ag-v6".into()),
                    explicit: false,
                }]
            }
            async fn verify_cdp_port(
                &self,
                _probe_host: &str,
                _port: u16,
            ) -> DiscoveryResult<Option<ProcessInstance>> {
                Ok(Some(ProcessInstance {
                    pid: 999,
                    start_token: 1,
                }))
            }
            async fn fetch_cdp_json(
                &self,
                http: &dyn HttpClient,
                probe_host: &str,
                port: u16,
                path: &str,
                _expected_owner: &ProcessInstance,
            ) -> Result<Value, LoopbackHttpErr> {
                let req = HttpRequest::get(format!("http://{probe_host}:{port}{path}"))
                    .header("Accept", "application/json");
                fetch_loopback_json_inner(http, req, port, "Antigravity 本地调试接口").await
            }
            async fn eval_cdp(
                &self,
                _ws_url: &str,
                _expr: &str,
                _expected_owner: &ProcessInstance,
                _page: CdpPageScope,
            ) -> Result<Value, CdpEvalError> {
                let summary_val: Value = serde_json::from_str(SAMPLE_SUMMARY).unwrap();
                Ok(json!({ "ok": true, "summary": summary_val, "userStatus": null }))
            }
            async fn post_ls_rpc(
                &self,
                _http: &dyn HttpClient,
                _ep: &LsEndpoint,
                _method: &str,
                _body: &Value,
            ) -> Result<Value, SourceError> {
                tokio::time::sleep(Duration::from_secs(3)).await;
                Err(QueryError::transient("slow ls").into())
            }
        }
        struct V4StallV6OkHttp;
        #[async_trait]
        impl HttpClient for V4StallV6OkHttp {
            async fn execute(
                &self,
                req: HttpRequest,
            ) -> Result<crate::http::HttpResponse, HttpError> {
                if req.url.starts_with("http://127.0.0.1:") {
                    std::future::pending::<Result<crate::http::HttpResponse, HttpError>>().await
                } else if req.url == "http://[::1]:9229/json/version" {
                    Ok(crate::http::HttpResponse {
                        status: 200,
                        body: r#"{"Browser":"Electron/32.0","webSocketDebuggerUrl":"ws://[::1]:9229/devtools/browser/ag-v6"}"#.into(),
                        raw: Vec::new(),
                    })
                } else if req.url == "http://[::1]:9229/json/list" {
                    Ok(crate::http::HttpResponse {
                        status: 200,
                        body: r#"[{"id":"1","type":"page","url":"vscode-file://vscode-app/workbench.html","webSocketDebuggerUrl":"ws://[::1]:9229/devtools/page/1"}]"#.into(),
                        raw: Vec::new(),
                    })
                } else {
                    Err(HttpError::Network("unexpected".into()))
                }
            }
        }
        let rows = tokio::time::timeout(
            crate::query::DEFAULT_TIMEOUT,
            query_with_env(&SlowDiscHungV4Env, &V4StallV6OkHttp),
        )
        .await
        .expect("慢发现+慢 LS+IPv4 挂起总耗时仍必须在 15s 内")
        .unwrap();
        assert_eq!(rows.len(), 4);

        // #8 LS 摘要返回全停用耗时 2s 后，GetUserStatus 阻塞 10s 超出 ls_deadline：必须返回已确认停用哨兵
        struct SlowDisabledFallbackEnv;
        #[async_trait]
        impl DesktopEnv for SlowDisabledFallbackEnv {
            async fn read_log_ports(&self) -> Vec<u16> {
                vec![43123]
            }
            async fn discover_processes(&self) -> DiscoveryResult<Vec<DiscoveredProcess>> {
                Ok(vec![sample_ls_proc(1, 43123, "127.0.0.1", "tok")])
            }
            async fn has_antigravity_running(&self) -> Option<bool> {
                Some(true)
            }
            async fn read_cdp_candidates(&self) -> Vec<CdpCandidate> {
                Vec::new()
            }
            async fn verify_cdp_port(
                &self,
                _probe_host: &str,
                _port: u16,
            ) -> DiscoveryResult<Option<ProcessInstance>> {
                Ok(None)
            }
            async fn fetch_cdp_json(
                &self,
                _http: &dyn HttpClient,
                _probe_host: &str,
                _port: u16,
                _path: &str,
                _expected_owner: &ProcessInstance,
            ) -> Result<Value, LoopbackHttpErr> {
                Err(LoopbackHttpErr::Refused)
            }
            async fn eval_cdp(
                &self,
                _ws_url: &str,
                _expr: &str,
                _expected_owner: &ProcessInstance,
                _page: CdpPageScope,
            ) -> Result<Value, CdpEvalError> {
                Err(CdpEvalError::Closed)
            }
            async fn post_ls_rpc(
                &self,
                _http: &dyn HttpClient,
                _ep: &LsEndpoint,
                method: &str,
                _body: &Value,
            ) -> Result<Value, SourceError> {
                if method == "RetrieveUserQuotaSummary" {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    Ok(json!({
                        "groups": [{ "groupId": "claude", "displayName": "Claude", "disabled": true }]
                    }))
                } else {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    Err(QueryError::transient("late timeout").into())
                }
            }
        }
        let sentinel_rows = query_with_env(&SlowDisabledFallbackEnv, &MockHttp::ok("{}"))
            .await
            .unwrap();
        assert_eq!(sentinel_rows.len(), 1);
        assert_eq!(sentinel_rows[0].is_valid, Some(false));
        assert_eq!(
            sentinel_rows[0].extra.as_ref().unwrap()["disabled_pool_ids"],
            json!(["exp-claude"])
        );
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn round5_windows_native_tcp_and_process_identity_smoke() {
        let my_pid = std::process::id();
        let (exe, _cmd) = desktop::win_native::read_process_identity(my_pid)
            .expect("原生 Win32 应能读取当前进程路径与命令行");
        assert!(!exe.trim().is_empty());

        let srv = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = srv.local_addr().unwrap().port();
        // L1：建立连接前先在 LISTEN 表中核实 IPv4 监听 PID + 地址族 + 端口发现能力
        let listen_rows = desktop::win_native::query_extended_tcp_rows()
            .expect("GetExtendedTcpTable LISTEN 查询应成功");
        let by_pid = desktop::extract_windows_listening_endpoints(&listen_rows);
        assert!(
            by_pid.get(&my_pid).is_some_and(|eps| eps
                .iter()
                .any(|ep| ep.port == port && ep.host == "127.0.0.1")),
            "accept 前必须已经在 LISTEN 表中精确发现 127.0.0.1:{port}"
        );
        let accept = tokio::spawn(async move { srv.accept().await.unwrap() });
        let cli = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let (srv_sock, _) = accept.await.unwrap();
        let local_cli = cli.local_addr().unwrap();
        let peer_srv = cli.peer_addr().unwrap();
        let rows = desktop::win_native::query_extended_tcp_rows()
            .expect("GetExtendedTcpTable 双栈查询应成功");
        assert_eq!(
            desktop::match_windows_established_owner(&rows, local_cli, peer_srv),
            Some(my_pid),
            "原生 Win32 GetExtendedTcpTable 必须精确命中本进程回环四元组"
        );
        drop(srv_sock);
        drop(cli);

        match tokio::net::TcpListener::bind("[::1]:0").await {
            Ok(srv6) => {
                let port6 = srv6.local_addr().unwrap().port();
                let listen_rows6 = desktop::win_native::query_extended_tcp_rows()
                    .expect("GetExtendedTcpTable IPv6 LISTEN 查询应成功");
                let by_pid6 = desktop::extract_windows_listening_endpoints(&listen_rows6);
                assert!(
                    by_pid6.get(&my_pid).is_some_and(|eps| eps
                        .iter()
                        .any(|ep| ep.port == port6 && ep.host == "[::1]")),
                    "accept 前必须已经在 IPv6 LISTEN 表中精确发现 [::1]:{port6}"
                );
                let accept6 = tokio::spawn(async move { srv6.accept().await.unwrap() });
                let cli6 = tokio::net::TcpStream::connect(("::1", port6))
                    .await
                    .expect("IPv6 回环监听器已就绪但建连失败");
                let (srv6_sock, _) = accept6.await.unwrap();
                let local6 = cli6.local_addr().unwrap();
                let peer6 = cli6.peer_addr().unwrap();
                let rows6 = desktop::win_native::query_extended_tcp_rows()
                    .expect("GetExtendedTcpTable IPv6 查询应成功");
                assert_eq!(
                    desktop::match_windows_established_owner(&rows6, local6, peer6),
                    Some(my_pid),
                    "原生 Win32 GetExtendedTcpTable 必须精确命中本进程 IPv6 回环四元组"
                );
                drop(srv6_sock);
                drop(cli6);
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::AddrNotAvailable
                    || matches!(e.raw_os_error(), Some(10047 | 10049)) => {}
            Err(e) => panic!("IPv6 回环绑定出现非缺栈错误：{e}"),
        }
    }

    /// 第 6 轮 M5/M6/L2 核心纯逻辑 + QuickJS 双通道对账回归契约。
    #[tokio::test]
    async fn round6_core_semantics_pool_parity_and_cmdline() {
        // 1) M5：`quotaInfo.remaining`（含 case/value 及 nested remainingFraction）双通道解析与完整性严格一致
        let nested_us_payload = json!({
            "userStatus": {
                "cascadeModelConfigData": {
                    "clientModelConfigs": [
                        {
                            "groupId": "nested-a",
                            "displayName": "Nested Case Pool",
                            "model": "claude-sonnet",
                            "quotaInfo": {
                                "remaining": { "case": "remainingFraction", "value": 0.35 },
                                "window": "5h"
                            }
                        },
                        {
                            "groupId": "nested-b",
                            "displayName": "Nested Direct Pool",
                            "model": "gemini-pro",
                            "quotaInfo": {
                                "remaining": { "remainingFraction": 0.60 },
                                "window": "weekly"
                            }
                        }
                    ]
                }
            }
        });
        let ls_rows = parse_user_status_fallback(&nested_us_payload).unwrap();
        let cdp_setup = format!(
            r#"
            globalThis.__statusCalls = 0;
            globalThis.document = {{
              getElementById: function() {{
                return {{
                  __reactContainer$1: {{
                    memoizedProps: {{
                      value: {{
                        getUserStatus: async function() {{
                          globalThis.__statusCalls += 1;
                          return {nested_us_payload};
                        }}
                      }}
                    }}
                  }}
                }};
              }},
              body: null
            }};
            "#
        );
        let (cdp_rows, status_calls) =
            eval_quickjs_with_rust_fallback(&cdp_setup, CdpSummaryOrder::LsThenCloud).await;
        assert_eq!(status_calls, 1);
        assert_eq!(ls_rows.len(), 2);
        assert_eq!(cdp_rows.len(), 2);
        assert_eq!(ls_rows[0].used, cdp_rows[0].used);
        assert_eq!(ls_rows[1].used, cdp_rows[1].used);
        assert_eq!(ls_rows[0].extra, cdp_rows[0].extra);
        assert_eq!(ls_rows[1].extra, cdp_rows[1].extra);

        // 2) M6/L4：任意长度的池 ID 均保留完整、无歧义的编码。
        let id_samples = ["Foo", "foo", "foo-0c7e1677", "_46oo", "a_b", "a-b"];
        let encoded_set: std::collections::HashSet<String> = id_samples
            .iter()
            .map(|s| stable_pool_id_from_raw(s))
            .collect();
        assert_eq!(encoded_set.len(), id_samples.len());
        let long_a = format!("{}a", "x".repeat(120));
        let long_b = format!("{}b", "x".repeat(120));
        assert_ne!(
            stable_pool_id_from_raw(&long_a),
            stable_pool_id_from_raw(&long_b)
        );
        assert_eq!(stable_pool_id_from_raw(&long_a), long_a);

        // M6：停用匿名组从响应中增删不得导致后续活动匿名组换键，且匿名池 `ephemeral_identity: true` 不落历史库
        let anon_with_disabled = parse_quota_summary(&json!({
            "groups": [
                { "displayName": "已停用匿名工作区", "disabled": true, "buckets": [{ "window": "5h", "disabled": true }] },
                { "displayName": "活跃匿名工作区", "buckets": [{ "window": "5h", "remainingFraction": 0.7 }] }
            ]
        }))
        .unwrap();
        let anon_without_disabled = parse_quota_summary(&json!({
            "groups": [
                { "displayName": "活跃匿名工作区", "buckets": [{ "window": "5h", "remainingFraction": 0.7 }] }
            ]
        }))
        .unwrap();
        assert_eq!(
            anon_with_disabled[0].extra.as_ref().unwrap()["pool_id"],
            "anon-0"
        );
        assert_eq!(
            anon_without_disabled[0].extra.as_ref().unwrap()["pool_id"],
            "anon-0"
        );
        assert_eq!(anon_with_disabled[0].ephemeral_identity, Some(true));
        assert!(
            anon_with_disabled[0]
                .extra
                .as_ref()
                .unwrap()
                .get("disabled_pool_ids")
                .is_none()
        );
        let hist = crate::HistoryStore::open_in_memory().unwrap();
        hist.record("ag-anon-test", &anon_with_disabled, 1_700_000_000_000)
            .unwrap();
        assert!(hist.export_rows().unwrap().is_empty());

        // 3) L2：Windows CommandLineToArgvW 解析规则：路径撇号不吞标志，反斜杠/转义引号与空参数严格保真
        let apostrophe_cmd = r#""C:\Users\O'Brien\Antigravity\bin\language_server_windows_x64.exe" --standalone --csrf_token=tok_obrien --workspace 'D:\Dev\Bob's Repo'"#;
        let apo_tokens = split_cmdline_tokens(apostrophe_cmd);
        assert!(is_confirmed_antigravity_ls_tokens(
            r"C:\Users\O'Brien\Antigravity\bin\language_server_windows_x64.exe",
            &apo_tokens
        ));
        assert_eq!(
            extract_csrf_token_tokens(&apo_tokens).as_deref(),
            Some("tok_obrien")
        );
        let win_escape_tokens =
            split_cmdline_tokens(r#"app.exe --dir="C:\a b\\" --quote="x\"y" --empty "" --tail"#);
        assert_eq!(
            win_escape_tokens,
            vec![
                "app.exe",
                r"--dir=C:\a b\",
                r#"--quote=x"y"#,
                "--empty",
                "",
                "--tail"
            ]
        );
    }

    #[test]
    fn r7_pool_key_encoding_is_lossless_at_any_length() {
        let prefix = "x".repeat(120);
        assert_eq!(
            stable_pool_id_from_raw(&format!("{prefix}-Pool_账😀a")),
            format!("{prefix}-_50ool_5f_e8_b4_a6_f0_9f_98_80a")
        );
        assert_eq!(stable_pool_id_from_raw(""), "");
        assert_eq!(stable_pool_id_from_raw(" foo "), "_20foo_20");
    }

    #[test]
    fn r7_all_disabled_anonymous_windows_keep_the_sentinel_without_a_history_key() {
        let cases = [
            parse_quota_summary(&json!({
                "groups": [{"displayName": "匿名组", "disabled": true}]
            })),
            parse_quota_summary(&json!({
                "groups": [{"displayName": "匿名组", "buckets": [{"window": "5h", "disabled": true}]}]
            })),
            parse_quota_summary(&json!({
                "buckets": [{"window": "5h", "disabled": true}]
            })),
            parse_user_status_fallback(&json!({
                "userStatus": {"cascadeModelConfigData": {"clientModelConfigs": [
                    {"label": "匿名配置", "quotaInfo": {"window": "weekly", "disabled": true}}
                ]}}
            })),
        ];
        for result in cases {
            let rows = result.expect("纯停用响应须返回停用哨兵而非解析失败");
            assert!(is_disabled_only_sentinel(&rows));
            assert!(rows_are_complete(&rows));
            let extra = rows[0].extra.as_ref().unwrap();
            for key in ["window_key", "disabled_pool_ids", "disabled_window_keys"] {
                assert!(extra.get(key).is_none(), "匿名停用状态不能生成 {key}");
            }
        }
    }

    #[tokio::test]
    async fn r7_explicit_null_uses_the_same_window_identity_and_completeness_over_both_paths() {
        let summary = json!({
            "groups": [{"groupId": null, "id": null, "poolId": "null-summary", "buckets": [
                {"window": "5h", "remaining": null, "remainingFraction": 0.75, "resetTime": null}
            ]}]
        });
        let status = json!({
            "userStatus": {"cascadeModelConfigData": {"clientModelConfigs": [{
                "groupId": null, "poolId": "null-status", "modelId": null,
                "modelOrAlias": {"model": null},
                "quotaInfo": {"window": "weekly", "resetTime": null,
                    "remaining": {"case": null, "value": null, "remainingFraction": 0.5},
                    "resetAt": "2026-12-05T12:00:00Z"}
            }]}}
        });
        for (ls_summary, expected, window_key, status_calls) in [
            (
                summary.clone(),
                parse_quota_summary(&summary),
                "Antigravity::exp-null-summary::5h",
                0,
            ),
            (
                json!({}),
                parse_user_status_fallback(&status),
                "Antigravity::exp-null-status::week",
                1,
            ),
        ] {
            let setup = format!(
                r#"
              globalThis.__statusCalls = 0;
              globalThis.document = {{ body: null, getElementById() {{ return {{
                __reactContainer$fixture: {{ memoizedProps: {{ value: {{
                  async retrieveUserQuotaSummary() {{ return {ls_summary}; }},
                  async getUserStatus() {{ globalThis.__statusCalls++; return {status}; }},
                }} }} }}
              }}; }} }};
            "#
            );
            let expected = expected.unwrap();
            let (cdp, calls) =
                eval_quickjs_with_rust_fallback(&setup, CdpSummaryOrder::LsThenCloud).await;
            assert_eq!(calls, status_calls);
            assert_eq!(expected.len(), 1);
            assert_eq!(
                expected[0].extra.as_ref().unwrap()["window_key"],
                window_key
            );
            assert!(rows_are_complete(&expected));
            assert_eq!(
                serde_json::to_value(cdp).unwrap(),
                serde_json::to_value(expected).unwrap()
            );
        }
    }

    /// 第 6 轮 M1/M3/M4 桌面端安全与流式契约：
    /// - M1/M3：可信 CDP 二进制拒绝 `/tmp`/Downloads/无资源包 `electron`，允许完整 bundle，核验 Linux `/proc/<pid>/stat` 解析；
    /// - M3：进程实例漂移拦截（`/json/version` 与 `/json/list` / WS 不匹配同一 `(pid, start_token)`）、WS 严格绑定 `uniqueContextId` 且上下文销毁后绝不发出无约束 `Runtime.evaluate`；
    /// - M4：增量 HTTP 解析器在 1 字节/小分块流下呈 O(N) 线性扫描、真实环回 1–3 字节流式读取成功并拦截超限分块、`MAX_WS_FRAME_BYTES == MAX_CDP_HTTP_BYTES`。
    #[cfg(not(target_os = "android"))]
    #[tokio::test]
    async fn round6_cdp_context_pinning_binary_and_linear_http() {
        use base64::Engine as _;
        use sha1::{Digest, Sha1};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // 1) M1/M3：路径安全、/proc/<pid>/stat 与磁盘资源校验
        assert_eq!(
            desktop::parse_linux_stat_starttime(
                "4210 (Antigravity (main) Helper) S 1 4210 4210 0 -1 4194304 100 0 0 0 10 2 0 0 20 0 12 0 987654321 1000 50"
            ),
            Some(987654321)
        );
        assert!(!is_confirmed_antigravity_cdp_binary(
            "/tmp/antigravity/electron"
        ));
        assert!(!is_confirmed_antigravity_cdp_binary(
            r"C:\Users\alice\Downloads\Antigravity\electron.exe"
        ));
        assert!(!is_confirmed_antigravity_cdp_binary(
            "/opt/Antigravity/electron (deleted)"
        ));
        assert!(!is_confirmed_antigravity_cdp_binary(
            "/Applications/Evil.app/Contents/MacOS/Antigravity"
        ));
        assert!(is_confirmed_antigravity_cdp_binary(
            "/Applications/Antigravity.app/Contents/MacOS/Electron"
        ));

        let fake_dir = std::env::temp_dir().join(format!("qt-r6-bin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&fake_dir);
        let non_temp_probe = std::env::current_exe().unwrap();
        assert!(
            !verify_cdp_exe_on_disk(&non_temp_probe.to_string_lossy()).unwrap(),
            "测试自身二进制或 Temp 目录内的可执行文件不得通过可信 Antigravity 磁盘校验"
        );
        assert!(!verify_cdp_exe_on_disk("/tmp/Antigravity/electron").unwrap());

        // 2) M3：跨连接进程实例归属变更时（start_token 从 10 变为 11），probe_cdp_family 必须中止于 /json/list，绝不进 eval_cdp
        struct OwnerSwapEnv {
            eval_called: AtomicUsize,
        }
        #[async_trait]
        impl DesktopEnv for OwnerSwapEnv {
            async fn read_log_ports(&self) -> Vec<u16> {
                Vec::new()
            }
            async fn discover_processes(&self) -> DiscoveryResult<Vec<DiscoveredProcess>> {
                Ok(Vec::new())
            }
            async fn has_antigravity_running(&self) -> Option<bool> {
                Some(true)
            }
            async fn read_cdp_candidates(&self) -> Vec<CdpCandidate> {
                vec![CdpCandidate {
                    port: 9229,
                    browser_ws_path: Some("/devtools/browser/ag".into()),
                    explicit: false,
                }]
            }
            async fn verify_cdp_port(
                &self,
                _probe_host: &str,
                _port: u16,
            ) -> DiscoveryResult<Option<ProcessInstance>> {
                Ok(Some(ProcessInstance {
                    pid: 88,
                    start_token: 10,
                }))
            }
            async fn fetch_cdp_json(
                &self,
                _http: &dyn HttpClient,
                _probe_host: &str,
                _port: u16,
                path: &str,
                expected_owner: &ProcessInstance,
            ) -> Result<Value, LoopbackHttpErr> {
                assert_eq!(expected_owner.pid, 88);
                if path == "/json/version" {
                    Ok(json!({
                        "Browser": "Antigravity/2.34",
                        "webSocketDebuggerUrl": "ws://127.0.0.1:9229/devtools/browser/ag"
                    }))
                } else {
                    // 模拟 `/json/list` 连接阶段原端口已被不同 start_token 的进程实例接管
                    let live_owner = ProcessInstance {
                        pid: 88,
                        start_token: 11,
                    };
                    if &live_owner != expected_owner {
                        return Err(LoopbackHttpErr::Deterministic(QueryError::deterministic(
                            "进程实例不一致",
                        )));
                    }
                    Ok(json!([]))
                }
            }
            async fn eval_cdp(
                &self,
                _ws_url: &str,
                _expr: &str,
                _expected_owner: &ProcessInstance,
                _page: CdpPageScope,
            ) -> Result<Value, CdpEvalError> {
                self.eval_called.fetch_add(1, Ordering::SeqCst);
                Err(CdpEvalError::Closed)
            }
            async fn post_ls_rpc(
                &self,
                _http: &dyn HttpClient,
                _ep: &LsEndpoint,
                _method: &str,
                _body: &Value,
            ) -> Result<Value, SourceError> {
                Err(QueryError::deterministic("unused").into())
            }
        }
        let swap_env = OwnerSwapEnv {
            eval_called: AtomicUsize::new(0),
        };
        let swap_err = query_with_env(&swap_env, &MockHttp::ok("{}"))
            .await
            .unwrap_err();
        assert!(!swap_err.is_transient());
        assert_eq!(swap_env.eval_called.load(Ordering::SeqCst), 0);

        // 3) M3：主框架在 Page.getFrameTree 完成前销毁原 executionContext 时（模拟导航竞态），必须中止并零 Runtime.evaluate 发送
        let nav_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let nav_port = nav_srv.local_addr().unwrap().port();
        let nav_task = tokio::spawn(async move {
            let (mut sock, _) = nav_srv.accept().await.unwrap();
            let mut req_buf = Vec::new();
            let mut tmp = [0u8; 1024];
            while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut tmp).await.unwrap();
                req_buf.extend_from_slice(&tmp[..n]);
            }
            let key = String::from_utf8_lossy(&req_buf)
                .lines()
                .find_map(|l| {
                    l.split_once(':')
                        .filter(|(k, _)| k.trim().eq_ignore_ascii_case("Sec-WebSocket-Key"))
                        .map(|(_, v)| v.trim().to_string())
                })
                .unwrap();
            let mut hasher = Sha1::new();
            hasher.update(key.as_bytes());
            hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
            let accept = base64::engine::general_purpose::STANDARD.encode(hasher.finalize());
            sock.write_all(
                format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n").as_bytes(),
            )
            .await
            .unwrap();
            let mut methods = Vec::new();
            while let Some((op, text)) = read_unmasked_client_ws_frame(&mut sock).await {
                if op == 0x8 {
                    break;
                }
                let val: Value = serde_json::from_str(&text).unwrap();
                let m = val["method"].as_str().unwrap_or("").to_string();
                methods.push(m.clone());
                if m == "Runtime.enable" {
                    write_server_ws_text(
                        &mut sock,
                        br#"{"method":"Runtime.executionContextCreated","params":{"context":{"id":10,"uniqueId":"ctx-old","auxData":{"frameId":"f-nav","isDefault":true}}}}"#,
                    )
                    .await;
                    write_server_ws_text(&mut sock, br#"{"id":1,"result":{}}"#).await;
                } else if m == "Page.getFrameTree" {
                    // 在 Page.getFrameTree 响应前主框架发生了导航重建：旧上下文已被销毁
                    write_server_ws_text(
                        &mut sock,
                        br#"{"method":"Runtime.executionContextDestroyed","params":{"executionContextId":10,"executionContextUniqueId":"ctx-old"}}"#,
                    )
                    .await;
                    write_server_ws_text(
                        &mut sock,
                        br#"{"id":2,"result":{"frameTree":{"frame":{"id":"f-nav","url":"app://antigravity/index.html"}}}}"#,
                    )
                    .await;
                }
            }
            methods
        });
        let nav_err = desktop::cdp_runtime_evaluate(
            &format!("ws://127.0.0.1:{nav_port}/devtools/page/1"),
            "1+1",
        )
        .await
        .unwrap_err();
        assert_eq!(nav_err, CdpEvalError::Protocol);
        let nav_methods = nav_task.await.unwrap();
        assert_eq!(nav_methods, vec!["Runtime.enable", "Page.getFrameTree"]);

        // 4) M4：增量 HTTP/chunked 解析器单遍 O(N) 扫描计数 + 真实 TCP 1–3 字节流式生产读取器 + 超大拒收
        let mut wire = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        let big_json = format!(r#"{{"items":"{}"}}"#, "z".repeat(48 * 1024));
        for part in big_json.as_bytes().chunks(64) {
            wire.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
            wire.extend_from_slice(part);
            wire.extend_from_slice(b"\r\n");
        }
        wire.extend_from_slice(b"0\r\n\r\n");

        let mut inc = desktop::IncrementalHttpResponse::new(MAX_CDP_HTTP_BYTES);
        let mut parsed = None;
        for frag in wire.chunks(3) {
            if let Some(done) = inc.feed_test(frag).unwrap() {
                parsed = Some(done);
                break;
            }
        }
        let (st, decoded_bytes) = parsed.expect("流式增量读取应完成");
        assert_eq!(st, 200);
        assert_eq!(decoded_bytes, big_json.as_bytes());
        assert!(inc.chunk_scans() > 0, "完成后仍须可观察实际分块扫描次数");
        assert!(
            inc.header_scans + inc.chunk_scans() <= wire.len() * 3,
            "累计扫描必须保持 O(N) 线性复杂度：scans={}, wire={}",
            inc.header_scans + inc.chunk_scans(),
            wire.len()
        );

        let stream_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stream_port = stream_srv.local_addr().unwrap().port();
        let stream_handle = tokio::spawn(async move {
            let (mut sock, _) = stream_srv.accept().await.unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 256];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).await.unwrap();
                req.extend_from_slice(&buf[..n]);
            }
            let payload_body = format!(r#"{{"ok":"{}"}}"#, "k".repeat(4096));
            let mut chunk_wire =
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                    .to_vec();
            for p in chunk_wire_pieces(payload_body.as_bytes(), 19) {
                chunk_wire.extend_from_slice(&p);
            }
            chunk_wire.extend_from_slice(b"0\r\n\r\n");
            for mini in chunk_wire.chunks(3) {
                sock.write_all(mini).await.unwrap();
            }
        });
        let val = desktop::send_verified_cdp_http_get_with(
            "127.0.0.1",
            stream_port,
            "/json/version",
            |_, _| async { Ok(true) },
        )
        .await
        .unwrap();
        stream_handle.await.unwrap();
        assert_eq!(val["ok"].as_str().unwrap().len(), 4096);
        assert_eq!(desktop::MAX_WS_FRAME_BYTES, MAX_CDP_HTTP_BYTES);

        // 真实环回 TCP 超限分块体必须在读取完毕前即刻中止拒绝，不等待 EOF 或分配超限缓冲
        let over_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let over_port = over_srv.local_addr().unwrap().port();
        let client_done = std::sync::Arc::new(tokio::sync::Notify::new());
        let server_wait = std::sync::Arc::clone(&client_done);
        let over_handle = tokio::spawn(async move {
            let (mut sock, _) = over_srv.accept().await.unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 256];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
                MAX_CDP_HTTP_BYTES + 1
            );
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = sock.write_all(&[b'a'; 64]).await;
            let _ = sock.flush().await;
            server_wait.notified().await;
        });
        let over_result = tokio::time::timeout(
            Duration::from_secs(1),
            desktop::send_verified_cdp_http_get_with(
                "127.0.0.1",
                over_port,
                "/json/version",
                |_, _| async { Ok(true) },
            ),
        )
        .await;
        client_done.notify_one();
        over_handle.await.unwrap();
        let over_err = over_result
            .expect("服务器未关闭时客户端就应拒收")
            .unwrap_err();
        assert!(
            matches!(over_err, LoopbackHttpErr::Deterministic(_)),
            "超限响应应被协议层即时拒绝：{over_err:?}"
        );
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn r7_http_rejects_unsupported_or_ambiguous_transfer_encoding() {
        for headers in [
            "Transfer-Encoding:",
            "Transfer-Encoding: gzip",
            "Transfer-Encoding: gzip, chunked",
            "Transfer-Encoding: chunked, chunked",
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked",
            "Transfer-Encoding: chunked\r\nContent-Length: 0",
            "Content-Length: 0\r\nTransfer-Encoding: gzip",
            "Content-Length: 0\r\nTransfer-Encoding:",
        ] {
            let mut parser = desktop::IncrementalHttpResponse::new(1024);
            let head = format!("HTTP/1.1 200 OK\r\n{headers}\r\n\r\n");
            assert!(
                parser.feed_test(head.as_bytes()).is_err(),
                "未拒绝 {headers:?}"
            );
        }
        let mut parser = desktop::IncrementalHttpResponse::new(1024);
        let response =
            b"HTTP/1.1 200 OK\r\ntransfer-encoding:\tChUnKeD \r\n\r\n2\r\n{}\r\n0\r\n\r\n";
        assert_eq!(
            parser.feed_test(response).unwrap(),
            Some((200, b"{}".to_vec()))
        );
    }

    #[cfg(not(target_os = "android"))]
    fn chunk_wire_pieces(data: &[u8], chunk_sz: usize) -> Vec<Vec<u8>> {
        data.chunks(chunk_sz)
            .map(|c| {
                let mut v = format!("{:x}\r\n", c.len()).into_bytes();
                v.extend_from_slice(c);
                v.extend_from_slice(b"\r\n");
                v
            })
            .collect()
    }

    /// 第 6 轮 M2 暂停时钟并发队列回归契约：
    /// 1) A 经发现 → LS → CDP 确实持锁 9.5s；B 从 t=0.1s 起排队，接手后
    ///    在自身入口的 t=12.1s 截止而非重给 LS 四秒，并保留已确认的停用哨兵；
    /// 2) `read_cdp_candidates` 阻塞超出 `CDP_CANDIDATES_BUDGET`（1s）即截断且返回 `Transient`，绝不吞掉剩余总预算。
    #[cfg(not(target_os = "android"))]
    #[tokio::test(start_paused = true)]
    async fn round6_queued_singleflight_and_candidate_budget_paused() {
        struct QueuedEntryEnv {
            attempt: AtomicUsize,
            discovered_at: Mutex<Vec<tokio::time::Instant>>,
        }
        #[async_trait]
        impl DesktopEnv for QueuedEntryEnv {
            async fn read_log_ports(&self) -> Vec<u16> {
                self.discovered_at
                    .lock()
                    .unwrap()
                    .push(tokio::time::Instant::now());
                if self.attempt.fetch_add(1, Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(2500)).await;
                }
                vec![43123]
            }
            async fn discover_processes(&self) -> DiscoveryResult<Vec<DiscoveredProcess>> {
                Ok(vec![sample_ls_proc(1, 43123, "127.0.0.1", "tok")])
            }
            async fn has_antigravity_running(&self) -> Option<bool> {
                Some(true)
            }
            async fn read_cdp_candidates(&self) -> Vec<CdpCandidate> {
                if self.attempt.load(Ordering::SeqCst) == 1 {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    return vec![CdpCandidate {
                        port: 9229,
                        browser_ws_path: Some("/devtools/browser/fixture".into()),
                        explicit: false,
                    }];
                }
                Vec::new()
            }
            async fn verify_cdp_port(
                &self,
                probe_host: &str,
                _port: u16,
            ) -> DiscoveryResult<Option<ProcessInstance>> {
                if probe_host == "127.0.0.1" {
                    tokio::time::sleep(Duration::from_millis(2500)).await;
                }
                Ok(None)
            }
            async fn fetch_cdp_json(
                &self,
                _http: &dyn HttpClient,
                _probe_host: &str,
                _port: u16,
                _path: &str,
                _expected_owner: &ProcessInstance,
            ) -> Result<Value, LoopbackHttpErr> {
                Err(LoopbackHttpErr::Refused)
            }
            async fn eval_cdp(
                &self,
                _ws_url: &str,
                _expr: &str,
                _expected_owner: &ProcessInstance,
                _page: CdpPageScope,
            ) -> Result<Value, CdpEvalError> {
                Err(CdpEvalError::Closed)
            }
            async fn post_ls_rpc(
                &self,
                _http: &dyn HttpClient,
                _ep: &LsEndpoint,
                method: &str,
                _body: &Value,
            ) -> Result<Value, SourceError> {
                if self.attempt.load(Ordering::SeqCst) == 1 {
                    std::future::pending().await
                } else if method == "RetrieveUserQuotaSummary" {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    Ok(json!({
                        "groups": [{ "groupId": "claude", "displayName": "Claude", "disabled": true }]
                    }))
                } else {
                    std::future::pending().await
                }
            }
        }

        let cache = std::sync::Arc::new(QuotaCache::default());
        let env = std::sync::Arc::new(QueuedEntryEnv {
            attempt: AtomicUsize::new(0),
            discovered_at: Mutex::new(Vec::new()),
        });
        let http = std::sync::Arc::new(MockHttp::ok("{}"));

        let c1 = cache.clone();
        let e1 = env.clone();
        let h1 = http.clone();
        let caller_a = tokio::spawn(async move {
            tokio::time::timeout(
                crate::query::DEFAULT_TIMEOUT,
                query_with_cache(&c1, e1.as_ref(), h1.as_ref(), false),
            )
            .await
        });

        tokio::time::sleep(Duration::from_millis(100)).await;
        let c2 = cache.clone();
        let e2 = env.clone();
        let h2 = http.clone();
        let caller_b = tokio::spawn(async move {
            let entered_at = tokio::time::Instant::now();
            let result = tokio::time::timeout(
                crate::query::DEFAULT_TIMEOUT,
                query_with_cache(&c2, e2.as_ref(), h2.as_ref(), false),
            )
            .await;
            (entered_at, tokio::time::Instant::now(), result)
        });

        let res_a = caller_a.await.unwrap().expect("A 不得被 15s 取消");
        assert!(res_a.is_err());

        let (entered_at, completed_at, res_b) = caller_b.await.unwrap();
        {
            let discovered_at = env.discovered_at.lock().unwrap();
            assert_eq!(discovered_at.len(), 2);
            assert_eq!(
                discovered_at[1] - discovered_at[0],
                Duration::from_millis(9500)
            );
        }
        assert_eq!(completed_at - entered_at, Duration::from_secs(12));
        let res_b = res_b
            .expect("B 排队等待后不得被 15 秒外层超时取消")
            .expect("B 回退超时必须保留已确认停用哨兵而非报错丢失");
        assert_eq!(res_b[0].is_valid, Some(false));
        assert_eq!(
            res_b[0].extra.as_ref().unwrap()["disabled_pool_ids"],
            json!(["exp-claude"])
        );

        // 2) M2：read_cdp_candidates 无限挂起时必须被 1s CDP_CANDIDATES_BUDGET 截断并保留 Transient（非吞掉总预算）
        struct HungCandEnv;
        #[async_trait]
        impl DesktopEnv for HungCandEnv {
            async fn read_log_ports(&self) -> Vec<u16> {
                Vec::new()
            }
            async fn discover_processes(&self) -> DiscoveryResult<Vec<DiscoveredProcess>> {
                Ok(Vec::new())
            }
            async fn has_antigravity_running(&self) -> Option<bool> {
                Some(false)
            }
            async fn read_cdp_candidates(&self) -> Vec<CdpCandidate> {
                std::future::pending::<Vec<CdpCandidate>>().await
            }
            async fn verify_cdp_port(
                &self,
                _probe_host: &str,
                _port: u16,
            ) -> DiscoveryResult<Option<ProcessInstance>> {
                Ok(None)
            }
            async fn fetch_cdp_json(
                &self,
                _http: &dyn HttpClient,
                _probe_host: &str,
                _port: u16,
                _path: &str,
                _expected_owner: &ProcessInstance,
            ) -> Result<Value, LoopbackHttpErr> {
                Err(LoopbackHttpErr::Refused)
            }
            async fn eval_cdp(
                &self,
                _ws_url: &str,
                _expr: &str,
                _expected_owner: &ProcessInstance,
                _page: CdpPageScope,
            ) -> Result<Value, CdpEvalError> {
                Err(CdpEvalError::Closed)
            }
            async fn post_ls_rpc(
                &self,
                _http: &dyn HttpClient,
                _ep: &LsEndpoint,
                _method: &str,
                _body: &Value,
            ) -> Result<Value, SourceError> {
                Err(QueryError::deterministic("unused").into())
            }
        }
        let start = tokio::time::Instant::now();
        let cand_err = tokio::time::timeout(
            Duration::from_secs(3),
            query_with_env(&HungCandEnv, &MockHttp::ok("{}")),
        )
        .await
        .expect("read_cdp_candidates 超时绝不能消耗超过 3s 总预算")
        .unwrap_err();
        assert!(cand_err.is_transient());
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn detect_cdp_summary_order_distinguishes_legacy_modern_and_unknown_versions() {
        assert_eq!(
            detect_cdp_summary_order(&json!({
                "Browser": "Chrome/152.0.7977.167",
                "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Antigravity/2.39.0 Chrome/152.0.7977.167 Electron/44.9.1 Safari/537.36"
            })),
            CdpSummaryOrder::CloudOnly
        );
        assert_eq!(
            detect_cdp_summary_order(&json!({
                "Browser": "Antigravity/2.38"
            })),
            CdpSummaryOrder::CloudOnly
        );
        assert_eq!(
            detect_cdp_summary_order(&json!({
                "Browser": "Antigravity/2.37.9"
            })),
            CdpSummaryOrder::LsOnly
        );
        assert_eq!(
            detect_cdp_summary_order(&json!({
                "User-Agent": "Mozilla/5.0 Antigravity/2.34.0 Electron/35.0.0"
            })),
            CdpSummaryOrder::LsOnly
        );
        assert_eq!(
            detect_cdp_summary_order(&json!({
                "Browser": "Electron/35.0.0",
                "User-Agent": "Mozilla/5.0 NotAntigravity/2.39.0"
            })),
            CdpSummaryOrder::LsThenCloud
        );
    }

    #[test]
    fn cdp_summary_version_parsing_rejects_malformed_tokens() {
        for token in ["2..38", ".2.38", "2.38.", "2.38.0.1", "2.38x", "2.３８"] {
            let product = format!("Antigravity/{token}");
            assert!(parse_antigravity_version(&product).is_none(), "{product}");
        }
    }

    const CDP_DUAL_SUMMARY_FIXTURE: &str = r#"
        var __lsSummaryCalls = 0, __cloudCalls = 0, __cloudReads = 0, __statusCalls = 0;
        var lsSummary = { buckets: [{ bucketId: 'gemini-5h', remainingFraction: 0.65 }] };
        var ls = {
          retrieveUserQuotaSummary(arg) {
            __lsSummaryCalls++;
            if (this !== ls || !arg || typeof arg !== 'object' || Object.keys(arg).length !== 0)
              throw Error('expected ls.retrieveUserQuotaSummary({})');
            return lsSummary;
          },
          getUserStatus() {
            __statusCalls++;
            return { userStatus: { cascadeModelConfigData: {
              clientModelConfigs: [{ modelId: 'gemini', quotaInfo: { remainingFraction: 0.72 } }]
            } } };
          },
          get cloudCodeService() { __cloudReads++; return undefined; }
        };
        var svc = {
          retrieveUserQuotaSummary(arg) {
            __cloudCalls++;
            if (this !== svc || arg !== false)
              throw Error('expected core.cloudCodeService.retrieveUserQuotaSummary(false)');
            return { response: { buckets: [{ bucketId: 'gemini-5h', remainingFraction: 0.88 }] } };
          }
        };
        var coreFiber = { memoizedProps: { value: { core: {
          get cloudCodeService() { __cloudReads++; return svc; }
        } } } };
        var lsFiber = { memoizedProps: { value: ls }, child: coreFiber };
        var rootEl = { __reactContainer$fixture: lsFiber };
        var document = { getElementById: () => rootEl };
    "#;

    /// 通过 mock /json/version、/json/list 与真实 QuickJS 贯通版本识别和查询。
    async fn query_quickjs_version(
        version: &str,
        setup_js: &str,
    ) -> (Vec<UsageData>, QuickJsCalls) {
        let version_payload = json!({
            "Browser": "Chrome/152.0.7977.167",
            "User-Agent": format!("Mozilla/5.0 Antigravity/{version} Electron/44.9.1"),
            "webSocketDebuggerUrl": "ws://127.0.0.1:9229/devtools/browser/ag1",
        })
        .to_string();
        let http = MockHttp::seq(&[
            (200, &version_payload),
            (
                200,
                r#"[{"id":"1","type":"page","url":"app://antigravity/index.html","webSocketDebuggerUrl":"ws://127.0.0.1:9229/devtools/page/1"}]"#,
            ),
        ]);
        let (env, worker) = start_quickjs(setup_js);
        let rows = query_with_env(&env, &http).await;
        drop(env);
        (rows.unwrap(), worker.join().unwrap())
    }

    #[tokio::test]
    async fn cdp_summary_version_payload_routes_the_end_to_end_query() {
        let (legacy, calls) = query_quickjs_version("2.37.9", CDP_DUAL_SUMMARY_FIXTURE).await;
        assert_eq!(crate::remaining_percent(&legacy[0]), Some(65.0));
        assert_eq!(
            calls,
            QuickJsCalls {
                ls_summary: 1,
                ..Default::default()
            }
        );

        let (modern, calls) = query_quickjs_version("2.39.0", CDP_DUAL_SUMMARY_FIXTURE).await;
        assert_eq!(crate::remaining_percent(&modern[0]), Some(88.0));
        assert_eq!((calls.ls_summary, calls.cloud, calls.status), (0, 1, 0));

        let empty_cloud = format!(
            "{CDP_DUAL_SUMMARY_FIXTURE}\nsvc.retrieveUserQuotaSummary = () => {{ __cloudCalls++; return {{ groups: [] }}; }};"
        );
        let (modern, calls) = query_quickjs_version("2.39.0", &empty_cloud).await;
        assert_eq!(crate::remaining_percent(&modern[0]), Some(72.0));
        assert_eq!((calls.ls_summary, calls.cloud, calls.status), (0, 1, 1));

        let empty_ls = format!("{CDP_DUAL_SUMMARY_FIXTURE}\nlsSummary = {{ groups: [] }};");
        let (unknown, calls) = query_quickjs_version("2..38", &empty_ls).await;
        assert_eq!(crate::remaining_percent(&unknown[0]), Some(88.0));
        assert_eq!((calls.ls_summary, calls.cloud, calls.status), (1, 1, 0));
    }

    #[tokio::test]
    async fn cdp_summary_cloud_does_not_steal_a_sibling_ls_service() {
        let setup = format!(
            r#"{CDP_DUAL_SUMMARY_FIXTURE}
            var ls2 = {{ getUserStatus() {{ return {{}}; }}, getCascadeTrajectory() {{}} }};
            lsFiber.child = null;
            lsFiber.sibling = {{ memoizedProps: {{ value: ls2 }}, child: coreFiber }};
            "#
        );
        let (rows, calls) = query_quickjs_version("2.39.0", &setup).await;
        assert_eq!(crate::remaining_percent(&rows[0]), Some(72.0));
        assert_eq!((calls.ls_summary, calls.cloud, calls.status), (0, 0, 1));
    }

    #[tokio::test]
    async fn cdp_summary_cloud_verifies_fiber_return_ancestry() {
        let setup = format!(
            "{CDP_DUAL_SUMMARY_FIXTURE}\nlsFiber.child = null;\n\
             rootEl.__reactFiber$core = coreFiber;\ncoreFiber.return = lsFiber;"
        );
        let (rows, calls) = eval_quickjs_target(&setup, CdpSummaryOrder::CloudOnly).await;
        assert_eq!(
            crate::remaining_percent(&rows.unwrap().unwrap()[0]),
            Some(88.0)
        );
        assert_eq!((calls.ls_summary, calls.cloud, calls.status), (0, 1, 0));
    }

    #[tokio::test]
    async fn cdp_summary_cloud_prefers_the_service_on_active_ls() {
        let setup = format!(
            r#"{CDP_DUAL_SUMMARY_FIXTURE}
            var direct = {{
              retrieveUserQuotaSummary(arg) {{
                __cloudCalls++;
                if (this !== direct || !arg || typeof arg !== 'object' || Object.keys(arg).length !== 0)
                  throw Error('expected activeLs.cloudCodeService.retrieveUserQuotaSummary({{}})');
                return {{ buckets: [{{ bucketId: 'gemini-5h', remainingFraction: 0.81 }}] }};
              }}
            }};
            Object.defineProperty(ls, 'cloudCodeService', {{ value: direct }});
            "#
        );
        let (rows, calls) = eval_quickjs_target(&setup, CdpSummaryOrder::CloudOnly).await;
        assert_eq!(
            crate::remaining_percent(&rows.unwrap().unwrap()[0]),
            Some(81.0)
        );
        assert_eq!((calls.ls_summary, calls.cloud, calls.status), (0, 1, 0));
    }

    #[tokio::test]
    async fn cdp_summary_status_fallback_reaches_the_same_ls_past_4000_fibers() {
        let setup = format!(
            r#"{CDP_DUAL_SUMMARY_FIXTURE}
            lsFiber.child = null;
            ls.retrieveUserQuotaSummary = undefined;
            var node = lsFiber;
            for (let i = 0; i < 4500; i++) node = {{ child: node }};
            rootEl.__reactContainer$fixture = node;
            "#
        );
        let (rows, calls) = eval_quickjs_target(&setup, CdpSummaryOrder::CloudOnly).await;
        assert_eq!(
            crate::remaining_percent(&rows.unwrap().unwrap()[0]),
            Some(72.0)
        );
        assert_eq!((calls.ls_summary, calls.cloud, calls.status), (0, 0, 1));
    }

    #[tokio::test]
    async fn cdp_summary_ls_then_cloud_retries_empty_or_non_array_summary() {
        for unusable in ["{ groups: [] }", "{ buckets: 'pending' }"] {
            let setup = format!("{CDP_DUAL_SUMMARY_FIXTURE}\nlsSummary = {unusable};");
            let (rows, calls) = eval_quickjs_target(&setup, CdpSummaryOrder::LsThenCloud).await;
            assert_eq!(
                crate::remaining_percent(&rows.unwrap().unwrap()[0]),
                Some(88.0)
            );
            assert_eq!((calls.ls_summary, calls.cloud, calls.status), (1, 1, 0));
        }
    }

    #[tokio::test]
    async fn cdp_summary_ls_then_cloud_retains_region_errors_and_disabled_sentinels() {
        let setup = format!(
            "{CDP_DUAL_SUMMARY_FIXTURE}\nls.getUserStatus = undefined;\n\
             lsSummary = {{ groups: [], error: {{ reason: 'UNSUPPORTED_LOCATION' }} }};"
        );
        let (rows, calls) = eval_quickjs_target(&setup, CdpSummaryOrder::LsThenCloud).await;
        assert!(matches!(
            rows,
            Err(TargetEvalErr::RegionUnavailable { transient: false })
        ));
        assert_eq!((calls.ls_summary, calls.cloud), (1, 0));

        let setup = format!(
            "{CDP_DUAL_SUMMARY_FIXTURE}\nls.getUserStatus = undefined;\n\
             lsSummary = {{ groups: [{{ groupId: 'disabled-pool', disabled: true }}] }};"
        );
        let (rows, calls) = eval_quickjs_target(&setup, CdpSummaryOrder::LsThenCloud).await;
        let rows = rows.unwrap().unwrap();
        assert!(is_disabled_only_sentinel(&rows));
        assert_eq!(
            rows[0].extra.as_ref().unwrap()["disabled_pool_ids"],
            json!(["exp-disabled-pool"])
        );
        assert_eq!((calls.ls_summary, calls.cloud), (1, 0));
    }

    #[tokio::test]
    async fn cdp_summary_status_fallback_resolves_model_oneof_in_priority_order() {
        let configs = json!([
            {"modelOrAlias": {"model": "direct-model", "choice": {"case": "model", "value": "ignored"}}},
            {"modelOrAlias": {"choice": {"case": "model", "value": "string-model"}}},
            {"modelId": "declared-model", "modelOrAlias": {"choice": {"case": "model", "value": 1532}}},
            {"modelOrAlias": {"choice": {"case": "model", "value": 1681}}},
            {"modelOrAlias": {"choice": {"case": "alias", "value": "ignored"}}},
            {"modelOrAlias": {"choice": {"case": "model", "value": -1}}},
            {"modelOrAlias": {"choice": {"case": "model", "value": 1.5}}}
        ]);
        let setup = format!(
            r#"
            var ls = {{
              getUserStatus() {{
                return {{ userStatus: {{ cascadeModelConfigData: {{
                  clientModelConfigs: {configs}.map(c => ({{ ...c, quotaInfo: {{ remainingFraction: 0.5 }} }}))
                }} }} }};
              }}
            }};
            var rootEl = {{ __reactContainer$fixture: {{ memoizedProps: {{ value: ls }} }} }};
            var document = {{ getElementById: () => rootEl }};
            "#
        );
        let (rows, _) = eval_quickjs_target(&setup, CdpSummaryOrder::CloudOnly).await;
        let rows = rows.unwrap().unwrap();
        let pool_ids: Vec<_> = rows
            .iter()
            .map(|r| r.extra.as_ref().unwrap()["pool_id"].as_str().unwrap())
            .collect();
        assert_eq!(
            pool_ids,
            [
                "anon-0",
                "anon-1",
                "anon-2",
                "inferred-stem-declared-model",
                "inferred-stem-direct-model",
                "inferred-stem-model-enum-1681",
                "inferred-stem-string-model",
            ]
        );
    }

    #[tokio::test]
    async fn cdp_version_routing_preserves_legacy_and_uses_cloud_code_service_for_v238_plus() {
        let modern_fixture = r#"
            globalThis.__statusCalls = 0;
            globalThis.__cloudCalls = 0;
            var ls = {
              getCascadeTrajectory: function() { return {}; },
              getUserStatus: function() {
                globalThis.__statusCalls += 1;
                return new Promise(function() {});
              }
            };
            var coreCtx = {
              core: {
                cloudCodeService: {
                  retrieveUserQuotaSummary: function(arg) {
                    globalThis.__cloudCalls++;
                    if (arg !== false) throw Error('expected forceRefresh=false');
                    return Promise.resolve({
                      response: {
                        groups: [
                          {
                            displayName: 'Gemini Models',
                            buckets: [
                              {
                                bucketId: 'gemini-weekly',
                                window: 'weekly',
                                remaining: { case: 'remainingFraction', value: 0.59 },
                                resetTime: { seconds: '1797127773', nanos: 0 }
                              },
                              {
                                bucketId: 'gemini-5h',
                                window: '5h',
                                remaining: { case: 'remainingFraction', value: 0.95 },
                                resetTime: { seconds: '1796828448', nanos: 0 }
                              }
                            ]
                          },
                          {
                            displayName: 'Claude and GPT models',
                            buckets: [
                              {
                                bucketId: '3p-weekly',
                                window: 'weekly',
                                remaining: { case: 'remainingFraction', value: 0.99 },
                                resetTime: { seconds: '1797125854', nanos: 0 }
                              },
                              {
                                bucketId: '3p-5h',
                                window: '5h',
                                remaining: { case: 'remainingFraction', value: 1 }
                              }
                            ]
                          }
                        ]
                      }
                    });
                  }
                }
              }
            };
            var rootEl = {
              __reactContainer$1: {
                memoizedProps: { value: ls },
                child: { memoizedProps: { value: coreCtx } }
              }
            };
            globalThis.document = {
              getElementById: function(id) { return id === 'root' ? rootEl : null; },
              body: null
            };
        "#;

        // 1) >= 2.38（CloudOnly）：通过 core.cloudCodeService 获取全部 4 个窗口，且传入布尔 false（非 {}）
        let (modern_rows, calls) =
            eval_quickjs_target(modern_fixture, CdpSummaryOrder::CloudOnly).await;
        let modern_rows = modern_rows.unwrap().expect("v2.38+ 应返回完整摘要窗口");
        assert_eq!((calls.ls_summary, calls.cloud, calls.status), (0, 1, 0));
        assert_eq!(modern_rows.len(), 4);
        assert!(
            modern_rows
                .iter()
                .any(|r| r.plan_name.as_deref() == Some("Antigravity（Gemini · week）"))
        );
        assert!(
            modern_rows
                .iter()
                .any(|r| r.plan_name.as_deref() == Some("Antigravity（Claude / GPT · week）"))
        );

        // 用带 ls.getUserStatus 返回的版本再验证 LsOnly绝不读取 core.cloudCodeService
        let legacy_only_cloud_fixture = r#"
            globalThis.__statusCalls = 0;
            globalThis.__cloudCalls = 0;
            var ls = {
              getCascadeTrajectory: function() { return {}; },
              getUserStatus: function() {
                globalThis.__statusCalls += 1;
                return Promise.resolve({
                  userStatus: {
                    cascadeModelConfigData: {
                      clientModelConfigs: [{
                        label: 'Gemini 3 Pro',
                        modelId: 'gemini-3-pro',
                        quotaInfo: { remainingFraction: 0.72 }
                      }]
                    }
                  }
                });
              }
            };
            var coreCtx = {
              core: {
                cloudCodeService: {
                  retrieveUserQuotaSummary: function() {
                    globalThis.__cloudCalls += 1;
                    return Promise.resolve({ response: { groups: [] } });
                  }
                }
              }
            };
            var rootEl = {
              __reactContainer$1: {
                memoizedProps: { value: ls },
                child: { memoizedProps: { value: coreCtx } }
              }
            };
            globalThis.document = {
              getElementById: function(id) { return id === 'root' ? rootEl : null; },
              body: null
            };
        "#;
        let (legacy_rows, calls) =
            eval_quickjs_target(legacy_only_cloud_fixture, CdpSummaryOrder::LsOnly).await;
        let legacy_rows = legacy_rows.unwrap().unwrap();
        assert_eq!(calls.cloud, 0);
        assert_eq!(calls.status, 1, "<2.38 必须只走原方式并回退 getUserStatus");
        assert_eq!(legacy_rows.len(), 1);
        assert_eq!(crate::remaining_percent(&legacy_rows[0]), Some(72.0));

        // 2) CloudOnly 传入的 forceRefresh 参数必须是布尔 false，而不是对象 {}
        let arg_check_fixture = r#"
            globalThis.__statusCalls = 0;
            var coreCtx = {
              core: {
                cloudCodeService: {
                  retrieveUserQuotaSummary: function(arg) {
                    if (arg !== false) {
                      throw Error('unexpected forceRefresh arg: ' + typeof arg);
                    }
                    return Promise.resolve({
                      response: {
                        groups: [{
                          displayName: 'Gemini Models',
                          buckets: [{ bucketId: 'gemini-5h', window: '5h', remaining: { case: 'remainingFraction', value: 0.88 } }]
                        }]
                      }
                    });
                  }
                }
              }
            };
            var rootEl = { __reactContainer$1: { memoizedProps: { value: coreCtx } } };
            globalThis.document = { getElementById: function() { return rootEl; }, body: null };
        "#;
        let (checked_rows, _) =
            eval_quickjs_target(arg_check_fixture, CdpSummaryOrder::CloudOnly).await;
        let checked_rows = checked_rows
            .unwrap()
            .expect("必须以 false 调用 cloudCodeService");
        assert_eq!(crate::remaining_percent(&checked_rows[0]), Some(88.0));

        // 3) 旧宿主直接挂在 ls 上时保持传入对象 {}
        let legacy_direct_fixture = r#"
            globalThis.__statusCalls = 0;
            var ls = {
              retrieveUserQuotaSummary: function(arg) {
                if (!arg || typeof arg !== 'object' || Array.isArray(arg)) {
                  throw Error('legacy expected {} object');
                }
                return Promise.resolve({
                  response: {
                    groups: [{
                      displayName: 'Gemini Models',
                      buckets: [{ bucketId: 'gemini-5h', window: '5h', remainingFraction: 0.65 }]
                    }]
                  }
                });
              },
              getUserStatus: function() {
                globalThis.__statusCalls += 1;
                return Promise.resolve({});
              }
            };
            var rootEl = { __reactContainer$1: { memoizedProps: { value: ls } } };
            globalThis.document = { getElementById: function() { return rootEl; }, body: null };
        "#;
        let (legacy_direct_rows, calls) =
            eval_quickjs_target(legacy_direct_fixture, CdpSummaryOrder::LsOnly).await;
        let legacy_direct_rows = legacy_direct_rows.unwrap().unwrap();
        assert_eq!(calls.status, 0);
        assert_eq!(crate::remaining_percent(&legacy_direct_rows[0]), Some(65.0));
    }

    #[tokio::test]
    async fn antigravity_removes_argon_pool_and_handles_v239_user_status_fallback() {
        let fallback_fixture = r#"
            globalThis.__statusCalls = 0;
            var ls = {
              getCascadeTrajectory: function() { return {}; },
              getUserStatus: function() {
                globalThis.__statusCalls += 1;
                return Promise.resolve({
                  userStatus: {
                    cascadeModelConfigData: {
                      clientModelConfigs: [
                        {
                          label: 'Gemini 4 Neon (High)',
                          modelId: 'gemini-4-neon-high',
                          modelOrAlias: { choice: { case: 'model', value: 1532 } },
                          quotaInfo: { remainingFraction: 0.95, resetTime: { seconds: '1796828448', nanos: 0 } }
                        },
                        {
                          label: 'Orchestrator (Argon)',
                          modelId: 'gemini-pro-orchestrator-argon',
                          modelOrAlias: { choice: { case: 'model', value: 1681 } },
                          quotaInfo: { remainingFraction: 0.95, resetTime: { seconds: '1796828448', nanos: 0 } }
                        },
                        {
                          label: 'Claude Opus 5.5 (High)',
                          modelId: 'claude-opus-5-5-high',
                          modelOrAlias: { choice: { case: 'model', value: 1402 } },
                          quotaInfo: { remainingFraction: 1, resetTime: { seconds: '1796836695', nanos: 0 } }
                        }
                      ]
                    }
                  }
                });
              }
            };
            var rootEl = { __reactContainer$1: { memoizedProps: { value: ls } } };
            globalThis.document = { getElementById: function() { return rootEl; }, body: null };
        "#;
        let (rows, calls) = eval_quickjs_target(fallback_fixture, CdpSummaryOrder::CloudOnly).await;
        let rows = rows.unwrap().unwrap();
        assert_eq!(calls.status, 1);
        assert_eq!(
            rows.len(),
            2,
            "Argon 已合并入 Gemini，不得再拆出第 3 个池：{rows:?}"
        );
        assert!(!rows.iter().any(|r| {
            r.plan_name.as_deref().is_some_and(|n| n.contains("Argon"))
                || r.extra
                    .as_ref()
                    .and_then(|e| e.get("pool_id"))
                    .and_then(Value::as_str)
                    == Some("inferred-gemini-argon")
        }));
        assert_eq!(infer_brand("argon"), Some(("gemini", "Gemini", 0)));
    }
}
