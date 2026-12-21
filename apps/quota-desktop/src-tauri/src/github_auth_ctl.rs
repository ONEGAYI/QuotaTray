//! GitHub OAuth Device Flow 控制器：在途会话状态机、并发取消、后台轮询与更新联动。
//!
//! 职责边界：
//! - 协议与加密存储由 `quota_core::github_auth` 承担；本模块只做 GUI 侧会话编排；
//! - DTO（[`GithubAuthStatusDto`]）严格遵循安全红线：绝不向前端暴露明文或密文 token、
//!   以及 `device_code`；
//! - 全平台（桌面 + Android）无条件编译，桌面专属托盘/自动下载联动统一以
//!   `#[cfg(not(any(target_os = "android", target_os = "ios")))]` 隔离。

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use quota_core::Vault;
use quota_core::github_auth::{
    DevicePollOutcome, DevicePollWithRenewal, GITHUB_DEVICE_VERIFICATION_URI, GithubAuthError,
    GithubRenewal, clear_github_auth, fetch_github_login, load_github_auth,
    poll_device_token_with_renewal, resolve_client_id, save_github_auth_with_renewal,
    start_device_flow,
};
use quota_core::update::{DualHttpClients, build_dual_http_clients};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Notify;

use crate::i18n::Lang;
use crate::state::{AppState, now_ms};

/// GitHub 授权状态变更事件（桌面与移动端共用；payload 为 [`GithubAuthStatusDto`]）。
pub const GITHUB_AUTH_CHANGED_EVENT: &str = "github-auth-changed";

/// Device Flow 网络请求超时（15s，覆盖跨境代理握手）。
const OAUTH_HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// RFC 8628 轮询最小间隔与 `slow_down` 缺省增量。
const MIN_POLL_INTERVAL_SECS: u64 = 5;
const SLOW_DOWN_STEP_SECS: u64 = 5;

/// 前端可见的 GitHub 认证状态（与前端 `GithubAuthStatus` 契约逐字对齐）。
///
/// 安全约束：不含 `access_token`、`token_enc` 或 `device_code`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum GithubAuthStatusDto {
    SignedOut {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_error: Option<String>,
    },
    SignedIn {
        login: Option<String>,
    },
    Invalid {
        login: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_error: Option<String>,
    },
    Authorizing {
        user_code: String,
        verification_uri: String,
        expires_at_ms: u64,
    },
}

/// 在途轮询会话取消令牌（防丢唤醒的 `AtomicBool + Notify`）。
pub(crate) struct SessionCancel {
    cancelled: AtomicBool,
    notify: Notify,
}

impl SessionCancel {
    pub(crate) fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    pub(crate) fn trigger(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub(crate) async fn wait_cancelled(&self) {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }
}

struct ActiveAuthSession {
    session_id: u64,
    user_code: String,
    verification_uri: String,
    expires_at_ms: u64,
    cancel: Arc<SessionCancel>,
    abort: Option<Box<dyn FnOnce() + Send>>,
}

impl ActiveAuthSession {
    fn cancel_and_abort(self) {
        self.cancel.trigger();
        if let Some(abort) = self.abort {
            abort();
        }
    }
}

#[derive(Default)]
struct AuthCtlInner {
    /// 单调递增会话纪元：新发起、取消、退出、清空配置均递增，
    /// 使旧的在途 `start_device_flow` 与旧轮询无法覆盖新状态或回写磁盘。
    generation: u64,
    active: Option<ActiveAuthSession>,
    /// 最近一次后台授权异常终止时的双语原因（新发起、取消、登出、成功或清空时归空）。
    last_error: Option<String>,
}

/// 进程内 GitHub OAuth 授权会话控制器。
#[derive(Default)]
pub struct GithubAuthCtl {
    inner: Mutex<AuthCtlInner>,
}

impl GithubAuthCtl {
    /// 当前对前端展示的认证状态：存在在途授权会话优先返回 `Authorizing`，
    /// 否则回读磁盘持久化态并附带进程内 `last_error`（损坏/读盘异常兜底 `Invalid { login: None }`）。
    pub fn current_status(&self, data_root: &Path) -> GithubAuthStatusDto {
        let last_error = {
            let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(active) = &guard.active {
                return GithubAuthStatusDto::Authorizing {
                    user_code: active.user_code.clone(),
                    verification_uri: active.verification_uri.clone(),
                    expires_at_ms: active.expires_at_ms,
                };
            }
            guard.last_error.clone()
        };
        disk_status_with_error(data_root, last_error)
    }

    /// 预占新会话纪元、清空上次错误并中止任何旧在途轮询；返回 `(session_id, had_previous_active)`。
    pub(crate) fn reserve_session(&self) -> (u64, bool) {
        let (session_id, previous) = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.generation = guard.generation.wrapping_add(1);
            guard.last_error = None;
            let id = guard.generation;
            let prev = guard.active.take();
            (id, prev)
        };
        let had_previous = previous.is_some();
        if let Some(prev) = previous {
            prev.cancel_and_abort();
        }
        (session_id, had_previous)
    }

    /// 激活在途授权会话；若 `start_device_flow` 在途期间已有新操作推进了纪元，
    /// 返回 `None`（不写入过时会话、不启动轮询）。
    pub(crate) fn activate_session(
        &self,
        session_id: u64,
        user_code: String,
        verification_uri: String,
        expires_at_ms: u64,
    ) -> Option<Arc<SessionCancel>> {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.generation != session_id {
            return None;
        }
        let cancel = Arc::new(SessionCancel::new());
        guard.last_error = None;
        guard.active = Some(ActiveAuthSession {
            session_id,
            user_code,
            verification_uri,
            expires_at_ms,
            cancel: Arc::clone(&cancel),
            abort: None,
        });
        Some(cancel)
    }

    /// 绑定后台任务的硬中止句柄；若绑定时会话已被取代，立即中止该任务。
    pub(crate) fn attach_abort(&self, session_id: u64, abort: Box<dyn FnOnce() + Send>) {
        let stale = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if guard.generation == session_id
                && let Some(active) = &mut guard.active
                && active.session_id == session_id
            {
                active.abort = Some(abort);
                None
            } else {
                Some(abort)
            }
        };
        if let Some(abort) = stale {
            abort();
        }
    }

    /// 中止当前在途授权会话、清空 `last_error` 并推进纪元（同时作废任何在途 `start_device_flow`）。
    /// 返回 `true` 表示当时确实存在在途会话。
    pub fn cancel_active(&self) -> bool {
        let previous = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.generation = guard.generation.wrapping_add(1);
            guard.last_error = None;
            guard.active.take()
        };
        let had_active = previous.is_some();
        if let Some(prev) = previous {
            prev.cancel_and_abort();
        }
        had_active
    }

    pub(crate) fn is_current_session(&self, session_id: u64) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.generation == session_id
            && guard
                .active
                .as_ref()
                .is_some_and(|active| active.session_id == session_id)
    }

    /// 仅当 `session_id` 仍为当前在途会话时清空在途态并记录终止错误，防止旧轮询退出覆盖新状态。
    pub(crate) fn finish_session_if_current(
        &self,
        session_id: u64,
        last_error: Option<String>,
    ) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.generation == session_id
            && guard
                .active
                .as_ref()
                .is_some_and(|active| active.session_id == session_id)
        {
            guard.active = None;
            guard.last_error = last_error;
            true
        } else {
            false
        }
    }

    /// 原子校验会话仍为当前 → 加密落盘 → 清理在途态与 `last_error`。
    ///
    /// 在锁内完成「纪元校验 + 写盘」，彻底杜绝用户刚点取消/登出/清空配置时
    /// 旧轮询将 token 偷写回磁盘的竞态。
    pub(crate) fn complete_session_and_save(
        &self,
        session_id: u64,
        data_root: &Path,
        vault: &Vault,
        access_token: &str,
        login: Option<String>,
        renewal: Option<&GithubRenewal>,
    ) -> Result<Option<GithubAuthStatusDto>, GithubAuthError> {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.generation != session_id
            || !guard
                .active
                .as_ref()
                .is_some_and(|active| active.session_id == session_id)
        {
            return Ok(None);
        }
        let saved = save_github_auth_with_renewal(data_root, vault, access_token, login, renewal)?;
        guard.active = None;
        guard.last_error = None;
        Ok(Some(GithubAuthStatusDto::SignedIn { login: saved.login }))
    }
}

/// 从磁盘读取持久化 GitHub 认证状态并附加可选的异常终止原因（无在途会话时使用）。
fn disk_status_with_error(data_root: &Path, last_error: Option<String>) -> GithubAuthStatusDto {
    match load_github_auth(data_root) {
        Ok(Some(record)) if record.invalid => GithubAuthStatusDto::Invalid {
            login: record.login,
            last_error,
        },
        Ok(Some(record)) => GithubAuthStatusDto::SignedIn {
            login: record.login,
        },
        Ok(None) => GithubAuthStatusDto::SignedOut { last_error },
        Err(e) => {
            log::warn!("读取 GitHub 认证记录失败，按失效处理以允许用户重新登录或清除：{e}");
            GithubAuthStatusDto::Invalid {
                login: None,
                last_error,
            }
        }
    }
}

/// 向所有前端窗口广播最新 GitHub 认证状态。
pub fn emit_auth_changed(app: &AppHandle, status: &GithubAuthStatusDto) {
    if let Err(e) = app.emit(GITHUB_AUTH_CHANGED_EVENT, status.clone()) {
        log::warn!("GitHub 认证状态事件发送失败：{e}");
    }
}

/// 轮询循环的退出分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PollLoopExit {
    /// 授权成功且已加密落盘（携带最新 `SignedIn` 状态）。
    Authorized(GithubAuthStatusDto),
    /// 会话异常终止（超时 / 拒绝 / 协议失败 / 落盘失败），携带恢复后的磁盘状态与双语 `last_error`。
    Ended(GithubAuthStatusDto),
    /// 会话已被新发起/取消/登出/清空取代，不覆盖状态、不广播事件。
    Superseded,
}

/// 轮询阶段的网络传输抽象（生产自动感知代理设置变化，测试直接注入 mock）。
#[async_trait]
pub(crate) trait PollTransport: Send {
    async fn poll_token(
        &mut self,
        client_id: &str,
        device_code: &str,
    ) -> Result<DevicePollWithRenewal, GithubAuthError>;

    async fn fetch_login(&mut self, access_token: &str) -> Result<Option<String>, GithubAuthError>;
}

struct AppPollTransport {
    app: AppHandle,
    cached_proxy: Option<String>,
    clients: DualHttpClients,
}

impl AppPollTransport {
    fn refresh_clients_if_needed(&mut self) {
        let state = self.app.state::<AppState>();
        let latest_proxy = crate::update_ctl::proxy_url(&state);
        if latest_proxy != self.cached_proxy {
            match build_dual_http_clients(OAUTH_HTTP_TIMEOUT, latest_proxy.as_deref()) {
                Ok(clients) => {
                    self.cached_proxy = latest_proxy;
                    self.clients = clients;
                }
                Err(e) => {
                    log::warn!("GitHub OAuth 轮询重建代理客户端失败，沿用旧客户端：{e}");
                }
            }
        }
    }
}

#[async_trait]
impl PollTransport for AppPollTransport {
    async fn poll_token(
        &mut self,
        client_id: &str,
        device_code: &str,
    ) -> Result<DevicePollWithRenewal, GithubAuthError> {
        self.refresh_clients_if_needed();
        let (direct, proxied) = self.clients.as_dyn();
        poll_device_token_with_renewal(direct, proxied, client_id, device_code).await
    }

    async fn fetch_login(&mut self, access_token: &str) -> Result<Option<String>, GithubAuthError> {
        self.refresh_clients_if_needed();
        let (direct, proxied) = self.clients.as_dyn();
        fetch_github_login(direct, proxied, access_token).await
    }
}

/// 单次 Device Flow 后台轮询的上下文参数打包（消除散传参数异味）。
pub(crate) struct PollSession<'a> {
    pub ctl: &'a GithubAuthCtl,
    pub session_id: u64,
    pub cancel: Arc<SessionCancel>,
    pub client_id: &'a str,
    pub device_code: &'a str,
    pub initial_interval_secs: u64,
    pub expires_in_secs: u64,
    pub data_root: &'a Path,
    pub vault: &'a Vault,
    pub lang: Lang,
}

impl PollSession<'_> {
    /// 统一收尾：若本会话仍为当前会话，则落入双语错误并恢复磁盘态；否则静默退出。
    fn finish_with_error(&self, error: String) -> PollLoopExit {
        if self
            .ctl
            .finish_session_if_current(self.session_id, Some(error))
        {
            PollLoopExit::Ended(self.ctl.current_status(self.data_root))
        } else {
            PollLoopExit::Superseded
        }
    }

    fn is_superseded(&self) -> bool {
        self.cancel.is_cancelled() || !self.ctl.is_current_session(self.session_id)
    }

    fn timeout_error(&self, last_transient_error: Option<&str>) -> String {
        match last_transient_error {
            Some(detail) => self.lang.err_github_oauth_network_timeout(detail),
            None => self.lang.err_github_oauth_expired(),
        }
    }
}

/// RFC 8628 后台轮询状态机（与 `AppHandle` 解耦，便于单元测试）。
pub(crate) async fn drive_device_poll_loop(
    session: PollSession<'_>,
    transport: &mut dyn PollTransport,
) -> PollLoopExit {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(session.expires_in_secs);
    let mut interval_secs = session.initial_interval_secs.max(MIN_POLL_INTERVAL_SECS);
    let mut last_transient_error: Option<String> = None;

    loop {
        if session.is_superseded() {
            return PollLoopExit::Superseded;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return session
                .finish_with_error(session.timeout_error(last_transient_error.as_deref()));
        }

        let step = Duration::from_secs(interval_secs);
        let remaining = deadline.saturating_duration_since(now);
        let will_expire = step >= remaining;
        let sleep_dur = if will_expire { remaining } else { step };

        tokio::select! {
            biased;
            _ = session.cancel.wait_cancelled() => return PollLoopExit::Superseded,
            _ = tokio::time::sleep(sleep_dur) => {}
        }

        if session.is_superseded() {
            return PollLoopExit::Superseded;
        }
        if will_expire {
            return session
                .finish_with_error(session.timeout_error(last_transient_error.as_deref()));
        }

        let outcome = tokio::select! {
            biased;
            _ = session.cancel.wait_cancelled() => return PollLoopExit::Superseded,
            res = transport.poll_token(session.client_id, session.device_code) => res,
        };

        if session.is_superseded() {
            return PollLoopExit::Superseded;
        }

        match outcome {
            Ok((DevicePollOutcome::Pending, _)) => {
                last_transient_error = None;
                continue;
            }
            Ok((DevicePollOutcome::SlowDown { interval }, _)) => {
                last_transient_error = None;
                interval_secs = interval
                    .unwrap_or_else(|| interval_secs.saturating_add(SLOW_DOWN_STEP_SECS))
                    .max(MIN_POLL_INTERVAL_SECS);
                continue;
            }
            Ok((DevicePollOutcome::Authorized { access_token }, renewal)) => {
                let login = tokio::select! {
                    biased;
                    _ = session.cancel.wait_cancelled() => return PollLoopExit::Superseded,
                    res = transport.fetch_login(access_token.as_str()) => match res {
                        Ok(login) => login,
                        Err(e) => {
                            log::warn!("获取 GitHub 用户名失败，降级为无用户名保存：{e}");
                            None
                        }
                    },
                };
                if session.is_superseded() {
                    return PollLoopExit::Superseded;
                }
                match session.ctl.complete_session_and_save(
                    session.session_id,
                    session.data_root,
                    session.vault,
                    access_token.as_str(),
                    login,
                    renewal.as_ref(),
                ) {
                    Ok(Some(status)) => return PollLoopExit::Authorized(status),
                    Ok(None) => return PollLoopExit::Superseded,
                    Err(e) => {
                        log::warn!("保存 GitHub 认证凭据失败：{e}");
                        return session.finish_with_error(
                            session.lang.err_github_oauth_save(&e.full_message()),
                        );
                    }
                }
            }
            Ok((DevicePollOutcome::Expired, _)) => {
                return session.finish_with_error(session.lang.err_github_oauth_expired());
            }
            Ok((DevicePollOutcome::Denied, _)) => {
                return session.finish_with_error(session.lang.err_github_oauth_denied());
            }
            Ok((DevicePollOutcome::Failed(reason), _)) => {
                log::warn!("GitHub Device Flow 授权失败：{reason}");
                return session.finish_with_error(session.lang.err_github_oauth_failed(&reason));
            }
            Err(e) if e.is_retryable() => {
                // 瞬时网络波动或移动端切回瞬断：保留会话，按间隔继续重试直到过期
                log::warn!("GitHub Device Flow 轮询瞬时错误，稍后重试：{e}");
                last_transient_error = Some(e.full_message());
                continue;
            }
            Err(e) => {
                log::warn!("GitHub Device Flow 轮询终止：{e}");
                return session
                    .finish_with_error(session.lang.err_github_oauth_poll(&e.full_message()));
            }
        }
    }
}

fn current_lang(state: &AppState) -> Lang {
    Lang::parse(&state.settings.read().unwrap().language)
}

/// 发起 GitHub OAuth Device Flow 并在后台轮询直至完成/超时/取消。
pub async fn start_oauth(
    app: &AppHandle,
    state: &AppState,
    lang: Lang,
) -> Result<GithubAuthStatusDto, String> {
    let (session_id, had_previous) = state.github_auth.reserve_session();
    let proxy = crate::update_ctl::proxy_url(state);
    let clients = match build_dual_http_clients(OAUTH_HTTP_TIMEOUT, proxy.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            if had_previous {
                emit_auth_changed(app, &state.github_auth.current_status(state.paths.root()));
            }
            return Err(lang.err_update_client(&e));
        }
    };
    let client_id = resolve_client_id();
    let device = {
        let (direct, proxied) = clients.as_dyn();
        match start_device_flow(direct, proxied, &client_id).await {
            Ok(resp) => resp,
            Err(e) => {
                if had_previous {
                    emit_auth_changed(app, &state.github_auth.current_status(state.paths.root()));
                }
                return Err(lang.err_github_oauth_start(&e.full_message()));
            }
        }
    };

    let expires_at_ms = now_ms().saturating_add(device.expires_in.saturating_mul(1000));
    let Some(cancel) = state.github_auth.activate_session(
        session_id,
        device.user_code.clone(),
        device.verification_uri.clone(),
        expires_at_ms,
    ) else {
        // start_device_flow 在途期间已被取消/登出/清空/新发起抢占
        return Ok(state.github_auth.current_status(state.paths.root()));
    };

    let authorizing = GithubAuthStatusDto::Authorizing {
        user_code: device.user_code,
        verification_uri: device.verification_uri,
        expires_at_ms,
    };
    emit_auth_changed(app, &authorizing);

    let app_bg = app.clone();
    let device_code = device.device_code;
    let initial_interval = device.interval;
    let expires_in = device.expires_in;
    let handle = tauri::async_runtime::spawn(async move {
        let mut transport = AppPollTransport {
            app: app_bg.clone(),
            cached_proxy: proxy,
            clients,
        };
        let exit = {
            let state = app_bg.state::<AppState>();
            let session = PollSession {
                ctl: &state.github_auth,
                session_id,
                cancel,
                client_id: &client_id,
                device_code: &device_code,
                initial_interval_secs: initial_interval,
                expires_in_secs: expires_in,
                data_root: state.paths.root(),
                vault: &state.vault,
                lang: current_lang(&state),
            };
            drive_device_poll_loop(session, &mut transport).await
        };

        match exit {
            PollLoopExit::Authorized(status) => {
                emit_auth_changed(&app_bg, &status);
                spawn_post_auth_update_check(app_bg);
            }
            PollLoopExit::Ended(status) => {
                emit_auth_changed(&app_bg, &status);
            }
            PollLoopExit::Superseded => {}
        }
    });

    state
        .github_auth
        .attach_abort(session_id, Box::new(move || handle.abort()));

    Ok(authorizing)
}

/// 授权成功后异步触发一次更新检查，广播最新更新状态并在桌面重建托盘。
fn spawn_post_auth_update_check(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let proxy = crate::update_ctl::proxy_url(&state);
        let Ok(clients) = build_dual_http_clients(Duration::from_secs(10), proxy.as_deref()) else {
            return;
        };
        let (direct, proxied) = clients.as_dyn();
        let outcome = crate::update_ctl::run_check(&state, direct, proxied).await;
        if outcome.auth_invalidated {
            emit_auth_changed(&app, &state.github_auth.current_status(state.paths.root()));
        }
        let _ = app.emit(
            crate::update_ctl::UPDATE_STATE_EVENT,
            crate::update_ctl::dto_of(&outcome.state, state.mode.is_portable()),
        );
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            crate::tray::rebuild(&app, &state);
            crate::update_ctl::post_check(&app, &state);
        }
        #[cfg(target_os = "android")]
        crate::update_ctl::notify_available_once(&app, &state);
    });
}

/// 取消在途 GitHub OAuth 轮询并恢复磁盘态，广播变更事件。
pub fn cancel_oauth(app: &AppHandle, state: &AppState) -> GithubAuthStatusDto {
    state.github_auth.cancel_active();
    let status = state.github_auth.current_status(state.paths.root());
    emit_auth_changed(app, &status);
    status
}

/// 退出登录：中止在途轮询、删除加密凭据记录并广播最新状态。
pub fn logout_oauth(
    app: &AppHandle,
    state: &AppState,
    lang: Lang,
) -> Result<GithubAuthStatusDto, String> {
    state.github_auth.cancel_active();
    clear_github_auth(state.paths.root())
        .map_err(|e| lang.err_github_oauth_logout(&e.full_message()))?;
    let status = state.github_auth.current_status(state.paths.root());
    emit_auth_changed(app, &status);
    Ok(status)
}

/// 在系统浏览器打开固定白名单 GitHub Device Flow 验证地址（桌面与 Android 通用）。
pub fn open_device_url(app: &AppHandle, lang: Lang) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_url(GITHUB_DEVICE_VERIFICATION_URI, None::<&str>)
        .map_err(|e| lang.err_github_oauth_open_url(&e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;

    use quota_core::InMemoryStore;
    use quota_core::github_auth::{
        GITHUB_AUTH_FILE, github_auth_path, mark_github_auth_invalid, save_github_auth,
    };
    use quota_core::http::HttpError;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qt-gh-auth-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct ScriptedTransport {
        polls: VecDeque<Result<DevicePollWithRenewal, GithubAuthError>>,
        login_res: Option<Result<Option<String>, GithubAuthError>>,
        poll_times: Vec<tokio::time::Instant>,
        poll_count: Arc<AtomicUsize>,
    }

    impl ScriptedTransport {
        fn new(
            polls: Vec<Result<DevicePollOutcome, GithubAuthError>>,
            login_res: Result<Option<String>, GithubAuthError>,
        ) -> Self {
            Self {
                polls: polls
                    .into_iter()
                    .map(|r| r.map(|outcome| (outcome, None)))
                    .collect(),
                login_res: Some(login_res),
                poll_times: Vec::new(),
                poll_count: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    #[async_trait]
    impl PollTransport for ScriptedTransport {
        async fn poll_token(
            &mut self,
            _client_id: &str,
            _device_code: &str,
        ) -> Result<DevicePollWithRenewal, GithubAuthError> {
            self.poll_times.push(tokio::time::Instant::now());
            self.poll_count.fetch_add(1, Ordering::SeqCst);
            self.polls
                .pop_front()
                .unwrap_or(Ok((DevicePollOutcome::Pending, None)))
        }

        async fn fetch_login(
            &mut self,
            _access_token: &str,
        ) -> Result<Option<String>, GithubAuthError> {
            self.login_res.take().unwrap_or(Ok(None))
        }
    }

    /// 契约：DTO JSON 序列化与前端契约逐字对齐，且绝不含任何凭据或 device_code 字段。
    #[test]
    fn dto_serialization_matches_ipc_contract_and_never_exposes_secrets() {
        assert_eq!(
            serde_json::to_value(GithubAuthStatusDto::SignedOut { last_error: None }).unwrap(),
            serde_json::json!({ "state": "signed_out" })
        );
        assert_eq!(
            serde_json::to_value(GithubAuthStatusDto::SignedOut {
                last_error: Some("denied".into()),
            })
            .unwrap(),
            serde_json::json!({ "state": "signed_out", "last_error": "denied" })
        );
        assert_eq!(
            serde_json::to_value(GithubAuthStatusDto::SignedIn {
                login: Some("octocat".into()),
            })
            .unwrap(),
            serde_json::json!({ "state": "signed_in", "login": "octocat" })
        );
        assert_eq!(
            serde_json::to_value(GithubAuthStatusDto::SignedIn { login: None }).unwrap(),
            serde_json::json!({ "state": "signed_in", "login": null })
        );
        assert_eq!(
            serde_json::to_value(GithubAuthStatusDto::Invalid {
                login: Some("octocat".into()),
                last_error: None,
            })
            .unwrap(),
            serde_json::json!({ "state": "invalid", "login": "octocat" })
        );
        assert_eq!(
            serde_json::to_value(GithubAuthStatusDto::Invalid {
                login: Some("octocat".into()),
                last_error: Some("expired".into()),
            })
            .unwrap(),
            serde_json::json!({ "state": "invalid", "login": "octocat", "last_error": "expired" })
        );
        let auth_json = serde_json::to_value(GithubAuthStatusDto::Authorizing {
            user_code: "WDJB-MJHT".into(),
            verification_uri: GITHUB_DEVICE_VERIFICATION_URI.into(),
            expires_at_ms: 1_700_000_000_000,
        })
        .unwrap();
        assert_eq!(
            auth_json,
            serde_json::json!({
                "state": "authorizing",
                "user_code": "WDJB-MJHT",
                "verification_uri": "https://github.com/login/device",
                "expires_at_ms": 1_700_000_000_000u64,
            })
        );
        let raw = auth_json.to_string();
        assert!(!raw.contains("token"));
        assert!(!raw.contains("device_code"));
    }

    /// 契约：磁盘态准确映射缺失/有效/失效/损坏四种场景，损坏兜底 Invalid 不阻断界面。
    #[test]
    fn disk_status_maps_all_states_and_handles_corrupt_file() {
        let dir = temp_dir("disk-status");
        let vault = Vault::open(&InMemoryStore::new()).unwrap();

        assert_eq!(
            disk_status_with_error(&dir, None),
            GithubAuthStatusDto::SignedOut { last_error: None }
        );

        save_github_auth(
            &dir,
            &vault,
            "gho_secretToken123456",
            Some("octocat".into()),
        )
        .unwrap();
        assert_eq!(
            disk_status_with_error(&dir, Some("ignored".into())),
            GithubAuthStatusDto::SignedIn {
                login: Some("octocat".into()),
            }
        );

        mark_github_auth_invalid(&dir).unwrap();
        assert_eq!(
            disk_status_with_error(&dir, Some("expired".into())),
            GithubAuthStatusDto::Invalid {
                login: Some("octocat".into()),
                last_error: Some("expired".into()),
            }
        );

        // 损坏文件不报错阻断，兜底 Invalid { login: None }
        std::fs::write(github_auth_path(&dir), "{ broken json").unwrap();
        assert_eq!(
            disk_status_with_error(&dir, None),
            GithubAuthStatusDto::Invalid {
                login: None,
                last_error: None,
            }
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约：轮询完整流程——Pending → SlowDown(+5s 缺省) → SlowDown(显式 12s) → Authorized，
    /// 成功后以密文落盘、清在途态与 last_error、明文绝不入盘。
    #[tokio::test(start_paused = true)]
    async fn poll_loop_handles_pending_slowdown_and_persists_encrypted_token() {
        let dir = temp_dir("poll-ok");
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let ctl = GithubAuthCtl::default();
        let (sid, had_prev) = ctl.reserve_session();
        assert!(!had_prev);
        let cancel = ctl
            .activate_session(
                sid,
                "WDJB-MJHT".into(),
                GITHUB_DEVICE_VERIFICATION_URI.into(),
                9_999_999,
            )
            .unwrap();
        assert!(matches!(
            ctl.current_status(&dir),
            GithubAuthStatusDto::Authorizing { .. }
        ));

        let token = "gho_superSecretTokenForDesktopTest";
        let start = tokio::time::Instant::now();
        let mut transport = ScriptedTransport::new(
            vec![
                Ok(DevicePollOutcome::Pending),
                Ok(DevicePollOutcome::SlowDown { interval: None }),
                Ok(DevicePollOutcome::SlowDown { interval: Some(12) }),
            ],
            Ok(Some("octocat".into())),
        );
        // 让真实 Device Flow 解析器提供密钥对，覆盖控制器向存储传递续期信息的边界。
        struct LoginHttp(&'static str);
        #[async_trait]
        impl quota_core::http::HttpClient for LoginHttp {
            async fn execute(
                &self,
                _: quota_core::http::HttpRequest,
            ) -> Result<quota_core::http::HttpResponse, HttpError> {
                Ok(quota_core::http::HttpResponse {
                    status: 200,
                    body: serde_json::json!({"access_token":self.0,"expires_in":28800,"refresh_token":"desktop_renewal_test","refresh_token_expires_in":15897600}).to_string(),
                    raw: vec![],
                })
            }
        }
        transport.polls.push_back(
            poll_device_token_with_renewal(&LoginHttp(token), None, "cid", "dc_secret_999").await,
        );

        let exit = drive_device_poll_loop(
            PollSession {
                ctl: &ctl,
                session_id: sid,
                cancel,
                client_id: "cid",
                device_code: "dc_secret_999",
                initial_interval_secs: 5,
                expires_in_secs: 300,
                data_root: &dir,
                vault: &vault,
                lang: Lang::Zh,
            },
            &mut transport,
        )
        .await;

        assert_eq!(
            exit,
            PollLoopExit::Authorized(GithubAuthStatusDto::SignedIn {
                login: Some("octocat".into()),
            })
        );
        // 核对退避间隔：5s → +5s(10s) → +10s(20s, SlowDown None => 5+5=10) → +12s(32s)
        assert_eq!(transport.poll_times.len(), 4);
        assert_eq!(transport.poll_times[0] - start, Duration::from_secs(5));
        assert_eq!(transport.poll_times[1] - start, Duration::from_secs(10));
        assert_eq!(transport.poll_times[2] - start, Duration::from_secs(20));
        assert_eq!(transport.poll_times[3] - start, Duration::from_secs(32));

        // 状态回归已登录，磁盘文件不含明文 token
        assert_eq!(
            ctl.current_status(&dir),
            GithubAuthStatusDto::SignedIn {
                login: Some("octocat".into()),
            }
        );
        let raw = std::fs::read_to_string(dir.join(GITHUB_AUTH_FILE)).unwrap();
        assert!(!raw.contains(token), "磁盘不得落明文 token");
        assert!(raw.contains("v1:"), "磁盘应存密文");
        let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert!(
            json["renewal"]["refresh_token_enc"]
                .as_str()
                .is_some_and(|s| s.starts_with("v1:"))
        );
        assert!(!raw.contains("desktop_renewal_test"));
        let dto = serde_json::to_string(&ctl.current_status(&dir)).unwrap();
        assert!(!dto.contains("renewal") && !dto.contains("token") && !dto.contains("v1:"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约：Authorized 后获取 login 失败时降级保存 `login: None`，不导致授权失败。
    #[tokio::test(start_paused = true)]
    async fn poll_loop_degrades_login_fetch_failure_to_none() {
        let dir = temp_dir("login-fallback");
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let ctl = GithubAuthCtl::default();
        let (sid, _) = ctl.reserve_session();
        let cancel = ctl
            .activate_session(
                sid,
                "ABCD-EFGH".into(),
                GITHUB_DEVICE_VERIFICATION_URI.into(),
                9_999_999,
            )
            .unwrap();
        let mut transport = ScriptedTransport::new(
            vec![Ok(DevicePollOutcome::Authorized {
                access_token: "gho_valid_token_without_login".to_string().into(),
            })],
            Err(GithubAuthError::Http(HttpError::Network("timeout".into()))),
        );

        let exit = drive_device_poll_loop(
            PollSession {
                ctl: &ctl,
                session_id: sid,
                cancel,
                client_id: "cid",
                device_code: "dc_1",
                initial_interval_secs: 5,
                expires_in_secs: 60,
                data_root: &dir,
                vault: &vault,
                lang: Lang::En,
            },
            &mut transport,
        )
        .await;
        assert_eq!(
            exit,
            PollLoopExit::Authorized(GithubAuthStatusDto::SignedIn { login: None })
        );
        assert_eq!(
            ctl.current_status(&dir),
            GithubAuthStatusDto::SignedIn { login: None }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约：拒绝授权 / 超时过期 / 瞬时网络耗尽 / 非重试错误均清理在途态、恢复磁盘态
    /// 并透传双语 `last_error`；新发起或取消后 `last_error` 归空。
    #[tokio::test(start_paused = true)]
    async fn poll_loop_abnormal_exits_surface_bilingual_last_error_and_clear_on_reset() {
        let dir = temp_dir("denied-timeout");
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        save_github_auth(&dir, &vault, "gho_old_token", Some("olduser".into())).unwrap();
        mark_github_auth_invalid(&dir).unwrap();

        let ctl = GithubAuthCtl::default();

        // 1) Denied（英文）→ 恢复磁盘 Invalid 并携带英文 last_error
        let (sid1, _) = ctl.reserve_session();
        let cancel1 = ctl
            .activate_session(
                sid1,
                "CODE-1111".into(),
                GITHUB_DEVICE_VERIFICATION_URI.into(),
                9_999_999,
            )
            .unwrap();
        let mut transport1 = ScriptedTransport::new(vec![Ok(DevicePollOutcome::Denied)], Ok(None));
        let exit1 = drive_device_poll_loop(
            PollSession {
                ctl: &ctl,
                session_id: sid1,
                cancel: cancel1,
                client_id: "cid",
                device_code: "dc_1",
                initial_interval_secs: 5,
                expires_in_secs: 60,
                data_root: &dir,
                vault: &vault,
                lang: Lang::En,
            },
            &mut transport1,
        )
        .await;
        assert_eq!(
            exit1,
            PollLoopExit::Ended(GithubAuthStatusDto::Invalid {
                login: Some("olduser".into()),
                last_error: Some(Lang::En.err_github_oauth_denied()),
            })
        );
        assert_eq!(
            ctl.current_status(&dir),
            GithubAuthStatusDto::Invalid {
                login: Some("olduser".into()),
                last_error: Some(Lang::En.err_github_oauth_denied()),
            }
        );

        // 取消/清除后 last_error 归空
        ctl.cancel_active();
        assert_eq!(
            ctl.current_status(&dir),
            GithubAuthStatusDto::Invalid {
                login: Some("olduser".into()),
                last_error: None,
            }
        );

        // 2) 瞬时网络错误持续到过期（中文）→ 重试直到 deadline，透出网络超时文案
        let (sid2, _) = ctl.reserve_session();
        let cancel2 = ctl
            .activate_session(
                sid2,
                "CODE-2222".into(),
                GITHUB_DEVICE_VERIFICATION_URI.into(),
                9_999_999,
            )
            .unwrap();
        let mut transport2 = ScriptedTransport::new(
            vec![
                Ok(DevicePollOutcome::Pending),
                Err(GithubAuthError::Http(HttpError::Network(
                    "transient".into(),
                ))),
            ],
            Ok(None),
        );
        let exit2 = drive_device_poll_loop(
            PollSession {
                ctl: &ctl,
                session_id: sid2,
                cancel: cancel2,
                client_id: "cid",
                device_code: "dc_2",
                initial_interval_secs: 5,
                expires_in_secs: 12,
                data_root: &dir,
                vault: &vault,
                lang: Lang::Zh,
            },
            &mut transport2,
        )
        .await;
        assert_eq!(
            transport2.poll_times.len(),
            2,
            "瞬时网络错误应继续重试直到过期"
        );
        match exit2 {
            PollLoopExit::Ended(GithubAuthStatusDto::Invalid {
                login,
                last_error: Some(err),
            }) => {
                assert_eq!(login.as_deref(), Some("olduser"));
                assert!(
                    err.contains("网络异常超时"),
                    "持续瞬时网络错误超时应提示网络原因：{err}"
                );
            }
            other => panic!("预期带网络超时 last_error 的 Invalid：{other:?}"),
        }

        // 3) 服务端返回不可重试 400（非 429/5xx）→ 立即终止并透传错误
        clear_github_auth(&dir).unwrap();
        let (sid3, _) = ctl.reserve_session();
        let cancel3 = ctl
            .activate_session(
                sid3,
                "CODE-3333".into(),
                GITHUB_DEVICE_VERIFICATION_URI.into(),
                9_999_999,
            )
            .unwrap();
        let mut transport3 = ScriptedTransport::new(
            vec![Err(GithubAuthError::HttpStatus {
                status: 400,
                detail: Some("bad_client".into()),
            })],
            Ok(None),
        );
        let exit3 = drive_device_poll_loop(
            PollSession {
                ctl: &ctl,
                session_id: sid3,
                cancel: cancel3,
                client_id: "cid",
                device_code: "dc_3",
                initial_interval_secs: 5,
                expires_in_secs: 60,
                data_root: &dir,
                vault: &vault,
                lang: Lang::En,
            },
            &mut transport3,
        )
        .await;
        assert_eq!(transport3.poll_times.len(), 1, "400 非可重试错误应立即终止");
        match exit3 {
            PollLoopExit::Ended(GithubAuthStatusDto::SignedOut {
                last_error: Some(err),
            }) => {
                assert!(err.starts_with("GitHub sign-in polling error:"), "{err}");
                assert!(err.contains("400"), "{err}");
            }
            other => panic!("预期带 last_error 的 SignedOut：{other:?}"),
        }

        // 4) 新发起 reserve_session 立即清空旧 last_error
        let (_sid4, _) = ctl.reserve_session();
        assert_eq!(
            ctl.current_status(&dir),
            GithubAuthStatusDto::SignedOut { last_error: None }
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约：取消 / 新发起覆盖旧会话时，旧轮询即时中止且不得覆盖新状态或回写磁盘。
    #[tokio::test(start_paused = true)]
    async fn cancel_and_supersede_prevent_stale_poll_from_overwriting_state() {
        let dir = temp_dir("supersede");
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let ctl = Arc::new(GithubAuthCtl::default());

        // 启动会话 1，并挂接 abort 探针
        let (sid1, _) = ctl.reserve_session();
        let cancel1 = ctl
            .activate_session(
                sid1,
                "OLD-CODE".into(),
                GITHUB_DEVICE_VERIFICATION_URI.into(),
                1000,
            )
            .unwrap();
        let aborted = Arc::new(AtomicBool::new(false));
        let aborted_clone = Arc::clone(&aborted);
        ctl.attach_abort(
            sid1,
            Box::new(move || aborted_clone.store(true, Ordering::SeqCst)),
        );

        // 发起会话 2 取代会话 1
        let (sid2, had_prev) = ctl.reserve_session();
        assert!(had_prev, "应识别存在旧在途会话");
        assert!(
            aborted.load(Ordering::SeqCst),
            "旧会话 abort 句柄必须被调用"
        );
        assert!(cancel1.is_cancelled(), "旧会话取消令牌必须置位");
        let _cancel2 = ctl
            .activate_session(
                sid2,
                "NEW-CODE".into(),
                GITHUB_DEVICE_VERIFICATION_URI.into(),
                2000,
            )
            .unwrap();

        // 旧轮询即使后续尝试运行或完成保存，也必须返回 Superseded 且不写盘、不覆盖新会话
        let mut stale_transport = ScriptedTransport::new(
            vec![Ok(DevicePollOutcome::Authorized {
                access_token: "gho_stale_must_not_save".to_string().into(),
            })],
            Ok(Some("stale".into())),
        );
        let stale_exit = drive_device_poll_loop(
            PollSession {
                ctl: &ctl,
                session_id: sid1,
                cancel: cancel1,
                client_id: "cid",
                device_code: "dc_old",
                initial_interval_secs: 5,
                expires_in_secs: 60,
                data_root: &dir,
                vault: &vault,
                lang: Lang::Zh,
            },
            &mut stale_transport,
        )
        .await;
        assert_eq!(stale_exit, PollLoopExit::Superseded);
        assert_eq!(
            ctl.complete_session_and_save(
                sid1,
                &dir,
                &vault,
                "gho_stale_must_not_save",
                Some("stale".into()),
                None,
            )
            .unwrap(),
            None,
            "过时会话绝不可写盘"
        );
        assert!(!github_auth_path(&dir).exists(), "磁盘不得残留旧会话凭据");
        assert_eq!(
            ctl.current_status(&dir),
            GithubAuthStatusDto::Authorizing {
                user_code: "NEW-CODE".into(),
                verification_uri: GITHUB_DEVICE_VERIFICATION_URI.into(),
                expires_at_ms: 2000,
            },
            "新会话状态不受旧会话退出影响"
        );

        // 显式取消清空新会话，且在途期间预占的旧 attempt 无法再激活
        let (sid3, _) = ctl.reserve_session();
        assert!(
            !ctl.cancel_active(),
            "reserve 已清 active，cancel 再推进纪元"
        );
        assert!(
            ctl.activate_session(
                sid3,
                "LATE-CODE".into(),
                GITHUB_DEVICE_VERIFICATION_URI.into(),
                3000,
            )
            .is_none(),
            "start_device_flow 在途期间被取消后不得再激活"
        );
        assert_eq!(
            ctl.current_status(&dir),
            GithubAuthStatusDto::SignedOut { last_error: None }
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
