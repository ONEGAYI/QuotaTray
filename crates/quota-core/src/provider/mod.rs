//! 预置平台（native provider）：trait、注册表与共用解析工具。
//!
//! 平台实现的端点与字段映射依据 `docs/CC-Switch调研报告.md` §4.2。

pub mod aliyun_bss;
mod antigravity;
pub mod claude;
pub mod codex;
pub mod deepseek;
pub mod gemini;
pub mod grok;
pub mod kimi;
pub mod kimi_coding;
pub mod minimax;
pub mod novita;
pub mod opencode;
pub mod openrouter;
pub mod siliconflow;
pub mod stepfun;
pub mod zhipu;
pub mod zhipu_metered;

pub use aliyun_bss::AliyunBss;
/// 「官方 CLI + 桌面兜底」的 provider 单次总预算（引擎为该分支的外层超时须覆盖它）。
pub(crate) use antigravity::CLI_FALLBACK_QUERY_BUDGET as ANTIGRAVITY_CLI_QUERY_BUDGET;
pub(crate) use antigravity::query_with_official_cli as query_antigravity_with_cli;
pub use claude::Claude;
pub use codex::Codex;
pub use deepseek::DeepSeek;
pub use gemini::Gemini;
pub use grok::Grok;
pub use kimi::{KIMI_CN, KIMI_GLOBAL, Kimi};
pub use kimi_coding::{KIMI_CODE_CN, KIMI_CODE_GLOBAL, KimiCode};
pub use minimax::{MINIMAX_CN, MINIMAX_GLOBAL, MiniMax};
pub use novita::Novita;
pub use opencode::{OPENCODE_GO, OpenCode};
pub use openrouter::OpenRouter;
pub use siliconflow::{SILICONFLOW_CN, SILICONFLOW_GLOBAL, SiliconFlow};
pub use stepfun::StepFun;
pub use zhipu::{ZAI, ZHIPU, ZhipuApi};
pub use zhipu_metered::{ZAI_API, ZHIPU_API, ZhipuMetered};

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

use async_trait::async_trait;
use serde_json::Value;

use crate::config::{Credentials, PlanVariant, ProviderEntry, ProviderKind};
use crate::http::{HttpClient, HttpRequest};
use crate::model::{QueryError, UsageData};

/// 预置平台元信息（供 CLI/GUI 列表展示）。
#[derive(Debug, Clone, PartialEq)]
pub struct NativeMeta {
    pub id: &'static str,
    pub name: &'static str,
    /// 控制台直达预置 URL（平台固有属性，随版本分发；双站为独立
    /// 注册项、各自域名）。条目级 `console_url` 覆盖优先于该默认值。
    pub console_url: Option<&'static str>,
}

/// 预置平台的原生查询实现。
#[async_trait]
pub trait NativeProvider: Send + Sync {
    fn meta(&self) -> NativeMeta;

    /// 查询该平台余额。`http` 由调用方注入（生产=reqwest，测试=mock），
    /// 实现内部不得直接依赖具体 HTTP 栈；`variant` 为条目声明的套餐
    /// 变体（订阅型平台据此过滤限额窗口，按量平台忽略）。
    async fn query(
        &self,
        creds: &Credentials,
        http: &dyn HttpClient,
        variant: PlanVariant,
    ) -> Result<Vec<UsageData>, QueryError>;
}

/// 全部预置平台（进程内固化，避免每次查找重建注册表）。
static REGISTRY: LazyLock<Vec<Arc<dyn NativeProvider>>> = LazyLock::new(|| {
    vec![
        Arc::new(DeepSeek),
        Arc::new(SILICONFLOW_CN),
        Arc::new(SILICONFLOW_GLOBAL),
        Arc::new(OpenRouter),
        Arc::new(OPENCODE_GO),
        Arc::new(KIMI_CN),
        Arc::new(KIMI_GLOBAL),
        Arc::new(KIMI_CODE_CN),
        Arc::new(KIMI_CODE_GLOBAL),
        Arc::new(ZHIPU_API),
        Arc::new(ZHIPU),
        Arc::new(ZAI_API),
        Arc::new(ZAI),
        Arc::new(StepFun),
        Arc::new(Novita),
        Arc::new(MINIMAX_CN),
        Arc::new(MINIMAX_GLOBAL),
        Arc::new(AliyunBss),
        Arc::new(Claude),
        Arc::new(Codex),
        Arc::new(Gemini),
        Arc::new(antigravity::Antigravity),
        Arc::new(Grok),
    ]
});

/// 全部预置平台。
pub fn all() -> Vec<Arc<dyn NativeProvider>> {
    REGISTRY.clone()
}

/// 按 id 查找预置平台。
pub fn find(id: &str) -> Option<Arc<dyn NativeProvider>> {
    all().into_iter().find(|p| p.meta().id == id)
}

/// 该 native 平台是否支持套餐变体声明（[`crate::config::PlanVariant`]）。
/// 当前仅智谱系订阅套餐使用（v1 无周限 / v2+ 有周限），其他平台查询
/// 忽略该字段；UI/向导据此决定是否展示变体选择。
pub fn supports_plan_variant(id: &str) -> bool {
    matches!(id, "zhipu" | "zai")
}

/// 该平台是否为「CLI 凭据型」：凭据在查询时从本机官方 CLI 的登录
/// 文件（或本机运行中的桌面客户端）只读获取，条目无需也不应配置
/// api_key——引擎跳过解密前置，凭据/连接由 provider 内部收口。
pub fn uses_cli_credentials(id: &str) -> bool {
    matches!(id, "claude" | "codex" | "gemini" | "antigravity" | "grok")
}

/// 本机查询型平台：QuotaTray 使用本机服务或官方 CLI，不套用条目的外网代理。
pub fn is_local_client_provider(id: &str) -> bool {
    id == "antigravity"
}

/// 该 native 平台是否使用第二凭据槽（`api_key2`）：当前仅阿里云余额
/// （AccessKey Secret 与 AccessKey ID 成对，`api_key` 存 ID、`api_key2`
/// 存 Secret）。UI 据此在 native 表单渲染第二凭据槽（必填语义）；
/// 引擎已把双凭据整包传入，缺失由 provider 实现内引导补配。
pub fn uses_api_key2(id: &str) -> bool {
    matches!(id, "aliyun_bss")
}

/// 全部平台元信息。
pub fn metas() -> Vec<NativeMeta> {
    all().into_iter().map(|p| p.meta()).collect()
}

/// 条目的控制台直达 URL：自定义覆盖（`ProviderEntry::console_url`）优先；
/// native 条目回退注册表预置值；模板/脚本条目仅取自定义值；均无则 None
/// （UI 据此不渲染直达入口）。
///
/// 前端 `providerCardView.ts` 的 `resolveConsoleUrl` 是本函数的镜像实现
/// （当前 GUI 生产路径走前端镜像，本函数为 CLI 预留）；语义变更需两端同步。
pub fn resolve_console_url(entry: &ProviderEntry) -> Option<String> {
    if let Some(url) = entry.console_url.as_ref() {
        return Some(url.clone());
    }
    match &entry.kind {
        ProviderKind::Native { provider } => find(provider)
            .and_then(|p| p.meta().console_url)
            .map(str::to_string),
        ProviderKind::Template(_) | ProviderKind::Script(_) => None,
    }
}

// ---- 共用工具 -----------------------------------------------------------

/// 本机 CLI 凭据文件读取失败的用户文案。
///
/// `install_hint` 为各平台的安装引导尾巴（如"安装 Codex CLI 并用
/// ChatGPT 账号登录"），NotFound 时逐字拼回既有引导文案；权限拒绝与
/// 其余 IO 错误（共享冲突、占用等）透出真实原因——安全软件/游戏反
/// 作弊窗口期拦截读取时，笼统的"未找到"会掩盖实际故障（真机案例：
/// 2026-09-05 Codex 卡片持续误报未找到，实为读取被拒）。
fn cli_creds_read_error(
    path: &std::path::Path,
    err: &std::io::Error,
    install_hint: &str,
) -> String {
    match err.kind() {
        std::io::ErrorKind::NotFound => format!(
            "未找到 {}，请先在本机{}后再添加本平台",
            path.display(),
            install_hint
        ),
        std::io::ErrorKind::PermissionDenied => format!(
            "无权读取 {}：文件存在但访问被拒（安全软件/反作弊拦截或权限不足时会出现），可稍后重试或检查文件权限",
            path.display()
        ),
        _ => format!("读取 {} 失败：{err}", path.display()),
    }
}

/// CLI 凭据型平台定位登录文件所用的用户主目录。生产恒为 `dirs::home_dir()`；
/// 测试可经 [`testing::override_cli_home`] 定向到临时目录，使「登录文件缺失 /
/// 存在」两种分支的契约测试不依赖开发机是否安装并登录过对应 CLI。
pub(crate) fn cli_home_dir() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(dir) = testing::current_cli_home_override() {
        return Some(dir);
    }
    dirs::home_dir()
}

/// CLI 凭据文件的进程内快照（key = 凭据文件路径，value = 文件内容）。
static CLI_CREDS_CACHE: LazyLock<Mutex<HashMap<PathBuf, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 读 CLI 凭据文件：读得到就更新进程内快照并返回；读取被环境性
/// 拦截（权限拒绝/共享冲突——游戏反作弊窗口期 ACE 会全局拒绝读取
/// auth.json 这类凭据文件）时回退旧快照继续查询，不打断常规刷新
/// （仿 CLI 自身"启动读一次、token 驻留内存"的行为；token 有效期
/// 远长于拦截窗口，游戏退出后读取恢复即同步新 token）。
///
/// 仅 NotFound 直接报引导：文件消失是登出/卸载信号，旧 token 对
/// 服务端已无意义；且不清快照——与瞬时拦截共用回退路径。
///
/// `attempt` 注入实际读取动作（生产为 `std::fs::read_to_string`，
/// 测试注入 mock），使缓存行为可脱离真实文件系统单测。
pub(crate) fn read_cli_creds_cached(
    path: &std::path::Path,
    install_hint: &str,
    attempt: impl FnOnce(&std::path::Path) -> std::io::Result<String>,
) -> Result<String, String> {
    // 快照 Map 无需不变量保护：锁中毒时直接取回数据（持有者 panic
    // 至多留下旧快照，不影响正确性），避免毒锁让四个 CLI 凭据查询
    // 在桌面常驻进程中永久 panic。
    let cache = || {
        CLI_CREDS_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    };
    match attempt(path) {
        Ok(content) => {
            cache().insert(path.to_path_buf(), content.clone());
            Ok(content)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(cli_creds_read_error(path, &e, install_hint))
        }
        Err(e) => match cache().get(path) {
            Some(cached) => Ok(cached.clone()),
            None => Err(cli_creds_read_error(path, &e, install_hint)),
        },
    }
}

/// 发送请求并解析 JSON。
///
/// 错误映射：网络/超时 → 瞬时；请求非法（配置错误）→ 确定性；
/// 非 2xx 按状态码分类并尽量透出响应体中的错误说明。
pub(crate) async fn fetch_json(
    http: &dyn HttpClient,
    req: HttpRequest,
) -> Result<Value, QueryError> {
    let resp = http.execute(req.clone()).await.map_err(|e| match &e {
        crate::http::HttpError::Timeout | crate::http::HttpError::Network(_) => {
            QueryError::transient(e.to_string())
        }
        crate::http::HttpError::InvalidRequest(_) => QueryError::deterministic(e.to_string()),
    })?;
    if !resp.is_success() {
        return Err(status_error_with_body(resp.status, &resp.body, &req));
    }
    parse_success_json(&req, &resp)
}

/// 对错误文案整体过脱敏后重建（保留分类与 detail）。用于 2xx 业务错误/
/// 取值错误的 message 可能携带响应体内容的场景（网关可能在业务错误
/// 说明或字段值中回显凭据，message 传播面比 detail 更广）。
pub(crate) fn redact_error_message(e: QueryError, req: &HttpRequest) -> QueryError {
    let message = crate::http::redact::redact_body(e.message(), req);
    let rebuilt = if e.is_transient() {
        QueryError::transient(message)
    } else {
        QueryError::deterministic(message)
    };
    match e.detail() {
        Some(d) => rebuilt.with_detail(d),
        None => rebuilt,
    }
}

/// CLI 凭据型平台（订阅四家）的取数入口：同 [`fetch_json`]，但
/// 401/403 的确定性错误直接透出「重新登录官方 CLI」引导文案，
/// 并把 token 登记进脱敏清单（错误响应体若回显 token 一并打码）。
pub(crate) async fn fetch_json_relogin(
    http: &dyn HttpClient,
    mut req: HttpRequest,
    token: &str,
    relogin_hint: &str,
) -> Result<Value, QueryError> {
    req.declared_secrets.push(token.to_string());
    let resp = http.execute(req.clone()).await.map_err(|e| match &e {
        crate::http::HttpError::Timeout | crate::http::HttpError::Network(_) => {
            QueryError::transient(e.to_string())
        }
        crate::http::HttpError::InvalidRequest(_) => QueryError::deterministic(e.to_string()),
    })?;
    if resp.status == 401 || resp.status == 403 {
        return Err(QueryError::deterministic(relogin_hint.to_string()));
    }
    if !resp.is_success() {
        return Err(status_error_with_body(resp.status, &resp.body, &req));
    }
    parse_success_json(&req, &resp)
}

/// RFC3339 字符串 → epoch 毫秒（订阅四家的重置时间透传）。
/// 格式非法返回 None，不伪造时间戳（kimi_coding 同款语义）。
pub(crate) fn rfc3339_to_epoch_ms(raw: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|time| time.timestamp_millis())
}

/// 2xx 响应体 → JSON：解析失败为确定性错误，detail 携带 serde 位置
/// （行列，说明"怎么不合法"）与脱敏响应体片段（说明"响应长什么样"）。
pub(crate) fn parse_success_json(
    req: &HttpRequest,
    resp: &crate::http::HttpResponse,
) -> Result<Value, QueryError> {
    serde_json::from_str(&resp.body).map_err(|e| {
        QueryError::deterministic("响应不是合法 JSON").with_detail(format!(
            "JSON 解析错误：{e}\n响应体（已脱敏）：\n{}",
            crate::http::redact::redact_and_truncate(&resp.body, req)
        ))
    })
}

/// HTTP 状态码 → 错误双轨分类：
/// 408（请求超时）/429（限流）/5xx = 瞬时（可重试）；
/// 其余 4xx（401/403/404/402 等）= 确定性（认证失效、欠费、端点错误，重试无意义）。
/// 响应体含 `error.message` 时附加到文案并同样过脱敏（网关可能在错误说明中
/// 回显请求凭据，message 的传播面比 detail 更广：托盘/表格/卡片）；
/// detail 携带脱敏后的完整响应体片段（用户显式复制排查用）。
pub(crate) fn status_error_with_body(status: u16, body: &str, req: &HttpRequest) -> QueryError {
    let transient = status == 408 || status == 429 || (500..600).contains(&status);
    let message = match error_detail(body, req) {
        Some(detail) => format!("HTTP {status}: {detail}"),
        None => format!("HTTP {status}"),
    };
    let err = if transient {
        QueryError::transient(message)
    } else {
        QueryError::deterministic(message)
    };
    if body.trim().is_empty() {
        return err;
    }
    err.with_detail(format!(
        "HTTP {status} 响应体（已脱敏）：\n{}",
        crate::http::redact::redact_and_truncate(body, req)
    ))
}

/// 从错误响应体提取说明（嵌套 `error.message` 为 OpenRouter/one-api 系
/// 主流形态；平铺 `{"error":"plain string"}` 为 one-api 系少数端点，作
/// 回退；非字符串形态不误提取，纯空白视为无信息），**先脱敏后截断**到 120 字符，
/// 避免密钥或 CSRF 令牌跨越截断边界导致残片逃逸到 message / 日志中。
fn error_detail(body: &str, req: &HttpRequest) -> Option<String> {
    let parsed: Value = serde_json::from_str(body).ok()?;
    let error = parsed.get("error")?;
    let msg = error
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error.as_str())?;
    let raw_trimmed = msg.trim();
    if raw_trimmed.is_empty() {
        return None;
    }
    let redacted = crate::http::redact::redact_body(raw_trimmed, req);
    let trimmed: String = redacted.trim().chars().take(120).collect();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// 内置适配器提供独立于展示名的托盘窗口 ID，不占用历史窗口键。
/// 正常的对象 extra 保留原有字段；非对象的原始 extra 原样透传。
fn tray_window_extra(id: String, extra: Option<Value>) -> Value {
    let mut extra = extra.unwrap_or_else(|| Value::Object(Default::default()));
    if let Some(fields) = extra.as_object_mut() {
        fields.insert("tray_window_id".into(), Value::String(id));
    }
    extra
}

/// 数值解析：兼容 JSON number 与字符串数字（各平台 API 风格不一），
/// 拒绝非有限值——`"NaN"`/`"Infinity"` 等在 Rust 中可成功 parse，
/// 会静默绕过比较判断并污染序列化（f64 非有限值序列化为 null）。
pub(crate) fn parse_num(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

/// 整数字段解析：兼容 JSON number 与字符串数字（Kimi/SiliconFlow 的
/// 业务码字段历史上两种形态都出现过）。
pub(crate) fn parse_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// 响应结构不符合预期 → 确定性失败（带上平台名便于定位）。
pub(crate) fn parse_error(provider: &str, expected: &str) -> QueryError {
    QueryError::deterministic(format!("{provider} 响应缺少字段或格式异常：{expected}"))
}

#[cfg(test)]
pub(crate) mod testing {
    //! 平台实现共用的 mock HTTP 客户端与 CLI 登录目录测试缝。

    use async_trait::async_trait;
    use std::time::Duration;

    use crate::http::{HttpClient, HttpError, HttpRequest, HttpResponse};

    thread_local! {
        static CLI_HOME_OVERRIDE: std::cell::RefCell<Option<std::path::PathBuf>> =
            const { std::cell::RefCell::new(None) };
    }

    /// 当前线程生效的主目录定向（见 [`override_cli_home`]）。
    pub(crate) fn current_cli_home_override() -> Option<std::path::PathBuf> {
        CLI_HOME_OVERRIDE.with(|slot| slot.borrow().clone())
    }

    /// 把 [`super::cli_home_dir`] 定向到 `home`，守卫存活期间本线程持续生效
    /// （引擎重试的第二次查询同样落在临时目录内），析构时还原。
    /// 同一线程不支持嵌套定向。
    pub(crate) fn override_cli_home(home: std::path::PathBuf) -> CliHomeOverride {
        CLI_HOME_OVERRIDE.with(|slot| *slot.borrow_mut() = Some(home));
        CliHomeOverride(())
    }

    #[must_use]
    pub(crate) struct CliHomeOverride(());

    impl Drop for CliHomeOverride {
        fn drop(&mut self) {
            CLI_HOME_OVERRIDE.with(|slot| *slot.borrow_mut() = None);
        }
    }

    /// 临时「用户主目录」：按 `(相对路径, 文件内容)` 写入若干文件（父目录
    /// 自动创建），守卫析构时整目录删除。用于让 CLI 凭据型平台的分支测试
    /// 与开发机真实主目录解耦。
    pub(crate) struct TempHome {
        root: std::path::PathBuf,
    }

    impl TempHome {
        pub(crate) fn with_files(files: &[(&str, &str)]) -> Self {
            static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let unique = format!(
                "quota-core-test-home-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            let root = std::env::temp_dir().join(unique);
            for (relative, content) in files {
                let path = root.join(relative);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, content).unwrap();
            }
            Self { root }
        }

        pub(crate) fn path(&self) -> &std::path::Path {
            &self.root
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    pub struct MockHttp {
        pub status: u16,
        pub body: String,
        pub network_fail: bool,
        pub delay: Option<Duration>,
        /// 多响应序列（非空时按调用序弹出——多步请求的 provider 如
        /// Gemini 刷新→loadCodeAssist→retrieveUserQuota，与瞬时失败
        /// 重试测试的「先失败后成功」编排）；耗尽后回落单响应字段。
        queue: std::sync::Mutex<Vec<MockResp>>,
        /// 二进制协议（grok gRPC-web）的精确 raw 注入；None 时
        /// raw = body 的 UTF-8 字节（文本响应等价）。
        raw_override: Option<Vec<u8>>,
        /// 收到的请求记录（update 模块用它断言 User-Agent/Accept 等头契约）。
        /// Mutex 无 Clone，手动实现（克隆快照进新 Mutex）。
        captured: std::sync::Mutex<Vec<HttpRequest>>,
    }

    /// 序列元素：网络级失败 / 网络级超时 / 正常响应。
    /// Timeout 直接模拟 `HttpError::Timeout` 分类（不经真实等待）。
    #[derive(Clone, Debug)]
    pub enum MockResp {
        Fail,
        Timeout,
        Resp { status: u16, body: String },
    }

    impl MockResp {
        pub fn ok(body: &str) -> Self {
            Self::Resp {
                status: 200,
                body: body.into(),
            }
        }
    }

    impl Clone for MockHttp {
        fn clone(&self) -> Self {
            Self {
                status: self.status,
                body: self.body.clone(),
                network_fail: self.network_fail,
                delay: self.delay,
                queue: std::sync::Mutex::new(self.queue.lock().unwrap().clone()),
                raw_override: self.raw_override.clone(),
                captured: std::sync::Mutex::new(self.captured_requests()),
            }
        }
    }

    impl MockHttp {
        pub fn ok(body: &str) -> Self {
            Self {
                status: 200,
                body: body.into(),
                network_fail: false,
                delay: None,
                queue: std::sync::Mutex::new(Vec::new()),
                raw_override: None,
                captured: std::sync::Mutex::new(Vec::new()),
            }
        }

        /// 二进制精确注入（grok gRPC-web 测试）：body 为 lossy 文本、
        /// raw 为原始字节。
        pub fn ok_raw(raw: &[u8]) -> Self {
            Self {
                status: 200,
                body: String::from_utf8_lossy(raw).into_owned(),
                network_fail: false,
                delay: None,
                queue: std::sync::Mutex::new(Vec::new()),
                raw_override: Some(raw.to_vec()),
                captured: std::sync::Mutex::new(Vec::new()),
            }
        }

        /// 按调用序依次返回的多响应序列（gemini 三步请求等场景）。
        pub fn seq(responses: &[(u16, &str)]) -> Self {
            Self::seq_of(
                &responses
                    .iter()
                    .map(|(s, b)| MockResp::Resp {
                        status: *s,
                        body: (*b).into(),
                    })
                    .collect::<Vec<_>>(),
            )
        }

        /// 序列化多响应（含网络级失败/超时形态）：瞬时失败重试测试的
        /// 「先 Fail 后 ok」编排入口。
        pub fn seq_of(responses: &[MockResp]) -> Self {
            Self {
                status: 200,
                body: String::new(),
                network_fail: false,
                delay: None,
                queue: std::sync::Mutex::new(responses.to_vec()),
                raw_override: None,
                captured: std::sync::Mutex::new(Vec::new()),
            }
        }

        pub fn status(status: u16) -> Self {
            Self {
                status,
                body: String::new(),
                network_fail: false,
                delay: None,
                queue: std::sync::Mutex::new(Vec::new()),
                raw_override: None,
                captured: std::sync::Mutex::new(Vec::new()),
            }
        }

        /// 指定状态码 + 响应体（如 GitHub 限流 403 的 JSON message）。
        pub fn status_body(status: u16, body: &str) -> Self {
            Self {
                body: body.into(),
                ..Self::status(status)
            }
        }

        pub fn fail() -> Self {
            Self {
                status: 0,
                body: String::new(),
                network_fail: true,
                delay: None,
                queue: std::sync::Mutex::new(Vec::new()),
                raw_override: None,
                captured: std::sync::Mutex::new(Vec::new()),
            }
        }

        pub fn delayed(delay: Duration) -> Self {
            Self {
                status: 200,
                body: "{}".into(),
                network_fail: false,
                delay: Some(delay),
                queue: std::sync::Mutex::new(Vec::new()),
                raw_override: None,
                captured: std::sync::Mutex::new(Vec::new()),
            }
        }

        /// 已捕获的请求快照。
        pub fn captured_requests(&self) -> Vec<HttpRequest> {
            self.captured.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl HttpClient for MockHttp {
        async fn execute(&self, req: HttpRequest) -> Result<HttpResponse, HttpError> {
            self.captured.lock().unwrap().push(req);
            if let Some(d) = self.delay {
                tokio::time::sleep(d).await;
            }
            if self.network_fail {
                return Err(HttpError::Network("mock 网络故障".into()));
            }
            let item = {
                let mut queue = self.queue.lock().unwrap();
                match queue.first() {
                    Some(_) => queue.remove(0),
                    None => MockResp::Resp {
                        status: self.status,
                        body: self.body.clone(),
                    },
                }
            };
            match item {
                MockResp::Fail => Err(HttpError::Network("mock 网络故障".into())),
                MockResp::Timeout => Err(HttpError::Timeout),
                MockResp::Resp { status, body } => Ok(HttpResponse {
                    status,
                    raw: self
                        .raw_override
                        .clone()
                        .unwrap_or_else(|| body.clone().into_bytes()),
                    body,
                }),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 凭据读取错误分类：NotFound 维持既有安装引导（install_hint 逐字
    /// 拼回原文案）；权限拒绝/其他 IO 错误透出真实原因，不得误报"未找到"。
    #[test]
    fn cli_creds_read_error_classifies_io_kinds() {
        let p = std::path::Path::new(r"C:\Users\u\.codex\auth.json");
        let hint = "安装 Codex CLI 并用 ChatGPT 账号登录";

        let not_found =
            cli_creds_read_error(p, &std::io::Error::from(std::io::ErrorKind::NotFound), hint);
        assert!(not_found.contains("未找到"));
        assert!(not_found.contains(hint));

        let denied = cli_creds_read_error(
            p,
            &std::io::Error::from(std::io::ErrorKind::PermissionDenied),
            hint,
        );
        assert!(denied.contains("无权读取"));
        assert!(!denied.contains("未找到"), "权限拒绝不得误报为未找到");

        // Windows ERROR_SHARING_VIOLATION（os error 32）等未映射
        // kind 的错误走兜底分支：透出原始错误信息
        let sharing = cli_creds_read_error(p, &std::io::Error::from_raw_os_error(32), hint);
        assert!(sharing.contains("读取"));
        assert!(sharing.contains("32"), "应携带 os 错误码：{sharing}");
        assert!(!sharing.contains("未找到"));
    }

    /// 凭据快照缓存：读得到就更新快照；被环境性拦截（权限拒绝等）
    /// 时回退旧快照继续查询；NotFound 直接报引导且不清缓存。
    /// 每个测试用独立路径 key 隔离全局缓存。
    #[test]
    fn cli_creds_cache_updates_and_falls_back() {
        let p = std::path::PathBuf::from(r"C:\__qt_test_cache_1__\.codex\auth.json");
        let denied = || std::io::Error::from(std::io::ErrorKind::PermissionDenied);

        // 无快照 + 读取被拒 → 报真实错误，不得误报未找到
        let err = read_cli_creds_cached(&p, "安装 X CLI", |_| Err(denied())).unwrap_err();
        assert!(!err.contains("未找到"), "被拒时不得误报未找到：{err}");

        // 能读 → 更新快照并返回内容
        let ok = read_cli_creds_cached(&p, "安装 X CLI", |_| Ok(r#"{"t":1}"#.into())).unwrap();
        assert_eq!(ok, r#"{"t":1}"#);

        // 再次被拒 → 回退旧快照（查询不中断）
        let cached = read_cli_creds_cached(&p, "安装 X CLI", |_| Err(denied())).unwrap();
        assert_eq!(cached, r#"{"t":1}"#);

        // 共享冲突（os error 32，无稳定 ErrorKind 映射）同样回退
        let sharing = read_cli_creds_cached(&p, "安装 X CLI", |_| {
            Err(std::io::Error::from_raw_os_error(32))
        })
        .unwrap();
        assert_eq!(sharing, r#"{"t":1}"#);
    }

    /// NotFound 语义独立于拦截：文件消失按登出/卸载报引导，
    /// 且不清掉快照（后续拦截仍可回退）。
    #[test]
    fn cli_creds_not_found_reports_hint_and_keeps_cache() {
        let p = std::path::PathBuf::from(r"C:\__qt_test_cache_2__\.codex\auth.json");
        read_cli_creds_cached(&p, "安装 X CLI", |_| Ok("tok".into())).unwrap();

        let nf = || std::io::Error::from(std::io::ErrorKind::NotFound);
        let err = read_cli_creds_cached(&p, "安装 X CLI", |_| Err(nf())).unwrap_err();
        assert!(err.contains("未找到"));
        assert!(err.contains("安装 X CLI"));

        // NotFound 未清缓存：再被拦截仍回退
        let again = read_cli_creds_cached(&p, "安装 X CLI", |_| {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        })
        .unwrap();
        assert_eq!(again, "tok");
    }

    fn native_entry(provider: &str) -> ProviderEntry {
        ProviderEntry {
            id: "e1".into(),
            name: "测试".into(),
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

    fn template_entry() -> ProviderEntry {
        let template: crate::TemplateConfig = serde_json::from_value(serde_json::json!({
            "request": { "url": "https://api.demo.com/balance" },
            "extract": { "remaining": "$.balance" }
        }))
        .unwrap();
        ProviderEntry {
            id: "tpl".into(),
            name: "模板".into(),
            kind: ProviderKind::Template(Box::new(template)),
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

    /// 契约：注册表全部预置平台均带 https 控制台直达 URL（含双站分立域名），
    /// UI 才能保证 native 条目默认都有直达入口。
    #[test]
    fn registry_console_urls_present_and_https() {
        let metas = metas();
        assert_eq!(metas.len(), 23, "注册表应为 23 项");
        for m in metas {
            let url = m
                .console_url
                .unwrap_or_else(|| panic!("{} 缺 console_url", m.id));
            assert!(url.starts_with("https://"), "{} 非 https：{url}", m.id);
        }
    }

    /// 契约：uses_api_key2 仅对阿里云余额为真（native 双凭据平台清单）。
    #[test]
    fn uses_api_key2_only_for_aliyun() {
        let dual: Vec<&str> = metas()
            .iter()
            .map(|m| m.id)
            .filter(|id| uses_api_key2(id))
            .collect();
        assert_eq!(dual, vec!["aliyun_bss"]);
    }

    /// 契约：resolve_console_url——条目自定义覆盖优先；native 回退注册表
    /// 预置（双站域名分立）；模板/脚本仅取自定义值；均无则 None。
    #[test]
    fn resolve_console_url_precedence() {
        // native 无自定义 → 注册表预置（deepseek 固定域，防回归锚点）
        assert_eq!(
            resolve_console_url(&native_entry("deepseek")).as_deref(),
            Some("https://platform.deepseek.com/")
        );
        // 双站域名分立
        assert_eq!(
            resolve_console_url(&native_entry("siliconflow")).as_deref(),
            Some("https://cloud.siliconflow.cn/")
        );
        assert_eq!(
            resolve_console_url(&native_entry("siliconflow_global")).as_deref(),
            Some("https://cloud.siliconflow.com/")
        );
        // 自定义覆盖优先
        let mut e = native_entry("deepseek");
        e.console_url = Some("https://custom.example.com/".into());
        assert_eq!(
            resolve_console_url(&e).as_deref(),
            Some("https://custom.example.com/")
        );
        // 模板条目：仅自定义生效，无则 None
        let mut tpl = template_entry();
        assert_eq!(resolve_console_url(&tpl), None);
        tpl.console_url = Some("https://relay.example.com/".into());
        assert_eq!(
            resolve_console_url(&tpl).as_deref(),
            Some("https://relay.example.com/")
        );
        // 脚本条目与模板同语义（仅自定义，无则 None）
        let mut script = ProviderEntry {
            id: "s1".into(),
            name: "脚本".into(),
            kind: ProviderKind::Script(Box::new(crate::ScriptConfig {
                code: "function request(){}".into(),
                allow_insecure: false,
            })),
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
        };
        assert_eq!(resolve_console_url(&script), None);
        script.console_url = Some("https://script.example.com/".into());
        assert_eq!(
            resolve_console_url(&script).as_deref(),
            Some("https://script.example.com/")
        );
        // 未知 native id（注册表无此项）→ None
        assert_eq!(resolve_console_url(&native_entry("no-such-id")), None);
    }

    /// 状态码分类契约：401/402/404 确定性（认证/欠费/端点错误），
    /// 408/429/5xx 瞬时（请求超时/限流/服务端故障，可重试）。
    #[test]
    fn status_classification() {
        let req = HttpRequest::get("https://api.example.com");
        for code in [400, 401, 402, 403, 404, 422] {
            assert!(
                !status_error_with_body(code, "", &req).is_transient(),
                "{code} 应为确定性"
            );
        }
        for code in [408, 429, 500, 502, 503] {
            assert!(
                status_error_with_body(code, "", &req).is_transient(),
                "{code} 应为瞬时"
            );
        }
    }

    /// 状态码错误透出响应体说明（error.message）契约。
    #[test]
    fn status_error_includes_body_detail() {
        let req = HttpRequest::get("https://api.example.com");
        let body = r#"{"error":{"message":"Insufficient credits"}}"#;
        let err = status_error_with_body(402, body, &req);
        assert!(!err.is_transient());
        assert!(
            err.message().contains("Insufficient credits"),
            "实际：{err}"
        );
        // 非 JSON 响应体回退为纯状态码文案
        let plain = status_error_with_body(404, "<html>Not Found</html>", &req);
        assert_eq!(plain.message(), "HTTP 404");
    }

    /// 契约：one-api 系少数端点的平铺错误形态 `{"error":"plain string"}`
    /// 同样进入 message（嵌套 error.message 之后的回退）。
    #[test]
    fn status_error_includes_plain_string_error() {
        let req = HttpRequest::get("https://api.example.com");
        let body = r#"{"error":"Insufficient credits"}"#;
        let err = status_error_with_body(402, body, &req);
        assert!(
            err.message().contains("Insufficient credits"),
            "实际：{err}"
        );
        // 空串平铺与嵌套空串一致：回退纯状态码文案
        let empty = status_error_with_body(404, r#"{"error":""}"#, &req);
        assert_eq!(empty.message(), "HTTP 404");
    }

    /// 安全契约：平铺形态中的远端回显凭据同样在进入 message 前脱敏
    /// （脱敏在 status_error_with_body 收口，形态不应成为旁路）。
    #[test]
    fn plain_string_error_redacts_echoed_secret() {
        let req = HttpRequest::get("https://api.example.com").bearer("sk-live-secret-000");
        let body = r#"{"error":"Incorrect API key: sk-live-secret-000 provided"}"#;
        let err = status_error_with_body(401, body, &req);
        assert!(
            !err.message().contains("sk-live-secret-000"),
            "message 泄漏明文凭据：{}",
            err.message()
        );
        assert!(
            err.message().contains("<redacted>"),
            "应保留打码占位：{}",
            err.message()
        );
    }

    /// 契约：非字符串 error 形态（数字/数组/空对象/null，含嵌套 message
    /// 非字符串）不误提取，回退裸状态码文案——平铺回退依赖 serde_json
    /// 「非 Object 取值返回 None」语义，测试锁定防回归改写。
    #[test]
    fn non_string_error_shapes_fall_back_to_status_only() {
        let req = HttpRequest::get("https://api.example.com");
        for body in [
            r#"{"error":42}"#,
            r#"{"error":["a"]}"#,
            r#"{"error":{}}"#,
            r#"{"error":null}"#,
            r#"{"error":{"message":123}}"#,
        ] {
            let err = status_error_with_body(402, body, &req);
            assert_eq!(err.message(), "HTTP 402", "形态 {body} 不应误提取");
        }
    }

    /// 契约：纯空白的错误说明（嵌套或平铺）视为无有效信息，
    /// 回退裸状态码文案，不产出带尾随空白的 `HTTP 402:  `。
    #[test]
    fn whitespace_only_error_message_falls_back() {
        let req = HttpRequest::get("https://api.example.com");
        let err = status_error_with_body(402, r#"{"error":"   "}"#, &req);
        assert_eq!(err.message(), "HTTP 402");
        let err = status_error_with_body(402, r#"{"error":{"message":"  "}}"#, &req);
        assert_eq!(err.message(), "HTTP 402");
    }

    /// 安全契约：error.message 中的远端回显凭据在进入 message 前已脱敏
    /// （message 传播面比 detail 更广：托盘/CLI 表格/卡片）。
    #[test]
    fn status_error_message_redacts_echoed_secret() {
        let req = HttpRequest::get("https://api.example.com").bearer("sk-live-secret-000");
        let body = r#"{"error":{"message":"Incorrect API key: sk-live-secret-000 provided"}}"#;
        let err = status_error_with_body(401, body, &req);
        assert!(
            !err.message().contains("sk-live-secret-000"),
            "message 泄漏明文凭据：{}",
            err.message()
        );
        assert!(
            err.message().contains("<redacted>"),
            "应保留打码占位：{}",
            err.message()
        );
    }

    /// 安全契约：错误 detail 中的响应体已脱敏——服务端回显请求密钥时
    /// 只出现 `<redacted>` 占位，明文凭据不得出现。
    #[test]
    fn error_detail_body_is_redacted() {
        let req = HttpRequest::get("https://api.example.com").bearer("sk-live-secret-000");

        let err = status_error_with_body(403, "Forbidden: key sk-live-secret-000", &req);
        assert_eq!(err.message(), "HTTP 403");
        let detail = err.detail().expect("非空 body 应携带 detail");
        assert!(detail.contains("已脱敏"), "应标注脱敏来源：{detail}");
        assert!(
            !detail.contains("sk-live-secret-000"),
            "detail 泄漏明文凭据：{detail}"
        );

        // 空 body 不携带 detail
        assert!(
            status_error_with_body(500, "", &req).detail().is_none(),
            "空 body 不应有 detail"
        );
    }

    /// 契约：2xx 非 JSON 响应——确定性失败，detail 携带 serde 解析位置
    /// 与脱敏响应体（回显密钥同样打码）。
    #[test]
    fn parse_success_json_detail_includes_position_and_redacted_body() {
        let req = HttpRequest::get("https://api.example.com").bearer("sk-live-secret-000");
        let resp = crate::http::HttpResponse {
            status: 200,
            body: "<html>oops sk-live-secret-000</html>".into(),
            raw: Vec::new(),
        };
        let err = parse_success_json(&req, &resp).unwrap_err();
        assert!(!err.is_transient());
        assert_eq!(err.message(), "响应不是合法 JSON");
        let detail = err.detail().expect("应携带 detail");
        assert!(
            detail.contains("JSON 解析错误"),
            "应含 serde 位置说明：{detail}"
        );
        assert!(
            !detail.contains("sk-live-secret-000"),
            "detail 泄漏明文凭据：{detail}"
        );
        assert!(detail.contains("<redacted>"), "应含打码占位：{detail}");
    }

    /// 数值解析契约：number 与字符串数字均可，其余为 None。
    #[test]
    fn number_parsing_flexibility() {
        assert_eq!(parse_num(Some(&serde_json::json!(1.5))), Some(1.5));
        assert_eq!(parse_num(Some(&serde_json::json!("42.50"))), Some(42.5));
        assert_eq!(parse_num(Some(&serde_json::json!(" 7 "))), Some(7.0));
        assert_eq!(parse_num(Some(&serde_json::json!(null))), None);
        assert_eq!(parse_num(Some(&serde_json::json!(true))), None);
        assert_eq!(parse_num(Some(&serde_json::json!("abc"))), None);
        assert_eq!(parse_num(None), None);
    }

    /// 数值解析契约：拒绝非有限值——Rust 的 f64 parse 接受 "NaN"/"Infinity"
    /// 等字面量，放行会静默绕过比较判断且序列化为 null 污染快照。
    #[test]
    fn number_parsing_rejects_non_finite() {
        for bad in ["NaN", "nan", "Infinity", "-inf", "1e999"] {
            assert_eq!(
                parse_num(Some(&serde_json::json!(bad))),
                None,
                "{bad} 应被拒绝"
            );
        }
    }

    /// 注册表契约：id 唯一且可按 id 找到。
    #[test]
    fn registry_ids_unique_and_findable() {
        let metas = metas();
        let mut ids: Vec<_> = metas.iter().map(|m| m.id).collect();
        let total = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), total, "存在重复的平台 id");
        for id in ids {
            assert!(find(id).is_some(), "id {id} 应能在注册表中找到");
        }
    }

    /// Kimi Code 使用固定的 5h + 周窗口协议，不复用 GLM 套餐变体开关。
    #[test]
    fn registry_contains_kimi_code_without_plan_variant() {
        for id in ["kimi_code_cn", "kimi_code_global"] {
            assert!(find(id).is_some(), "注册表缺少 {id}");
            assert!(!supports_plan_variant(id), "{id} 不应展示 GLM 套餐变体");
        }
    }

    /// 智谱通用 API 按量计费与 Coding Plan 是独立凭据/查询语义；
    /// 新条目进入注册表，但不展示订阅套餐变体。
    #[test]
    fn registry_contains_zhipu_metered_without_plan_variant() {
        for id in ["zhipu_api", "zai_api"] {
            assert!(find(id).is_some(), "注册表缺少 {id}");
            assert!(!supports_plan_variant(id), "{id} 不应展示套餐变体");
        }
    }

    /// StepFun/Novita 按量余额与 MiniMax 固定 5h+周窗口协议，
    /// 均不展示套餐变体（MiniMax 周桶由响应 status 字段自描述）。
    #[test]
    fn registry_contains_batch1_providers_without_plan_variant() {
        for id in ["stepfun", "novita", "minimax", "minimax_global"] {
            assert!(find(id).is_some(), "注册表缺少 {id}");
            assert!(!supports_plan_variant(id), "{id} 不应展示套餐变体");
        }
    }

    /// 订阅批次（CLI 凭据型）：标记与注册表对齐；非订阅平台不受影响。
    /// gemini/grok 随后续 PR 注册（uses_cli_credentials 已预先声明四家）。
    #[test]
    fn registry_contains_cli_credential_providers() {
        for id in ["claude", "codex", "gemini", "antigravity", "grok"] {
            assert!(find(id).is_some(), "注册表缺少 {id}");
            assert!(uses_cli_credentials(id), "{id} 应为 CLI 凭据型");
            assert!(!supports_plan_variant(id), "{id} 不应展示套餐变体");
        }
        assert!(
            uses_cli_credentials("gemini"),
            "gemini 应预先声明为 CLI 凭据型"
        );
        assert!(uses_cli_credentials("grok"), "grok 应预先声明为 CLI 凭据型");
        for id in ["deepseek", "stepfun", "novita"] {
            assert!(!uses_cli_credentials(id), "{id} 不应为 CLI 凭据型");
        }
    }

    /// 契约：error.message 中的声明凭据跨越 120 字符截断边界时，也必须在截断前整串打码。
    #[test]
    fn error_detail_redacts_declared_secret_crossing_truncation_boundary() {
        let token = "tok_edge_secret_val_9988";
        let pad = "a".repeat(110);
        let body = serde_json::json!({
            "error": { "message": format!("{pad}{token}") }
        })
        .to_string();
        let mut req = HttpRequest::get("http://127.0.0.1:43123/rpc");
        req.declared_secrets = vec![token.to_string()];
        let err = status_error_with_body(500, &body, &req);
        assert!(
            !err.message().contains("tok_edge"),
            "跨越 120 字符边界的凭据前缀绝不可泄漏：{}",
            err.message()
        );
        assert!(err.message().contains("<redacted>"));
    }
}
