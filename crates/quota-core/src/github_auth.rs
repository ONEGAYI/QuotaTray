//! GitHub OAuth Device Flow 授权与凭据加密存储（更新检测提额用）。
//!
//! 职责边界：
//! - 使用 RFC 8628 Device Flow（空 scope，仅用于提升 GitHub API 公开接口额度）；
//! - 访问令牌与可选的刷新令牌经 [`Vault`] 使用不同 AAD 分别加密，整组原子落盘至
//!   `<data_root>/github_auth.json`，不进入 `config.json` 与 `.qtray-export` 迁移包；
//! - 所有网络请求均遵循「直连优先、失败且有代理时经代理重试」双通道策略；
//! - 严格遵循安全红线：明文 `access_token`、`refresh_token` 与 `device_code` 绝不落盘、绝不进入
//!   `Debug` 输出或错误文案。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::form_urlencoded;
use zeroize::Zeroizing;

use crate::http::{HttpClient, HttpError, HttpRequest, redact};
use crate::update::{VERSION, write_atomic_bytes};
use crate::vault::{Vault, VaultError};

/// 默认 GitHub OAuth App Client ID（公开客户端标识，非机密）。
pub const DEFAULT_GITHUB_OAUTH_CLIENT_ID: &str = "Ov23lisg6Xj33liV242V";

/// 覆盖默认 OAuth Client ID 的环境变量名。
pub const GITHUB_OAUTH_CLIENT_ID_ENV: &str = "QUOTATRAY_GITHUB_OAUTH_CLIENT_ID";

/// 数据根下的 GitHub 认证记录文件名。
pub const GITHUB_AUTH_FILE: &str = "github_auth.json";

/// 加密 GitHub 访问令牌使用的独立 AAD（与 provider 条目 id 严格隔离）。
pub const GITHUB_AUTH_AAD: &str = "github-update-oauth";

/// GitHub Device Flow 默认用户验证页地址。
pub const GITHUB_DEVICE_VERIFICATION_URI: &str = "https://github.com/login/device";

const GITHUB_DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
const GITHUB_ACCESS_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
const GITHUB_USER_URL: &str = "https://api.github.com/user";
const DEVICE_CODE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";
const MIN_POLL_INTERVAL_SECS: u64 = 5;

/// 解析当前生效的 GitHub OAuth Client ID：优先读取环境变量
/// [`GITHUB_OAUTH_CLIENT_ID_ENV`]（非空 trim），否则回退
/// [`DEFAULT_GITHUB_OAUTH_CLIENT_ID`]。
pub fn resolve_client_id() -> String {
    let env_val = std::env::var(GITHUB_OAUTH_CLIENT_ID_ENV).ok();
    resolve_client_id_from(env_val.as_deref())
}

fn resolve_client_id_from(env_val: Option<&str>) -> String {
    env_val
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_GITHUB_OAUTH_CLIENT_ID)
        .to_string()
}

/// 数据根下的 GitHub 认证记录文件路径。
pub fn github_auth_path(data_root: &Path) -> PathBuf {
    data_root.join(GITHUB_AUTH_FILE)
}

/// 持久化的 GitHub 认证记录（`github_auth.json`）。
///
/// `token_enc` 为 `Vault::encrypt(token, GITHUB_AUTH_AAD)` 生成的 `v1:<base64>` 密文，
/// 不含明文凭据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubAuthRecord {
    pub token_enc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    #[serde(default)]
    pub invalid: bool,
}

/// RFC 8628 设备码申请响应。
///
/// 手写 `Debug` 对 `device_code` 打码，防止日志或断言意外泄露设备凭据；
/// 刻意不派生 `Serialize`，避免端侧误把 `device_code` 透传到前端。
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

impl std::fmt::Debug for DeviceCodeResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceCodeResponse")
            .field("device_code", &"<redacted>")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

/// RFC 8628 轮询换取访问令牌的协议结果。
///
/// 手写 `Debug` 对 `access_token` 打码。
#[derive(Clone, PartialEq, Eq)]
pub enum DevicePollOutcome {
    Authorized { access_token: Zeroizing<String> },
    Pending,
    SlowDown { interval: Option<u64> },
    Expired,
    Denied,
    Failed(String),
}

impl std::fmt::Debug for DevicePollOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Authorized { .. } => f
                .debug_struct("Authorized")
                .field("access_token", &"<redacted>")
                .finish(),
            Self::Pending => f.write_str("Pending"),
            Self::SlowDown { interval } => f
                .debug_struct("SlowDown")
                .field("interval", interval)
                .finish(),
            Self::Expired => f.write_str("Expired"),
            Self::Denied => f.write_str("Denied"),
            Self::Failed(reason) => f.debug_tuple("Failed").field(reason).finish(),
        }
    }
}

/// GitHub 认证与 OAuth Device Flow 错误。
#[derive(Debug, thiserror::Error)]
pub enum GithubAuthError {
    #[error("GitHub 认证文件读写失败：{0}")]
    Io(#[from] std::io::Error),
    #[error("GitHub 认证响应解析失败：{0}")]
    Parse(String),
    #[error("GitHub 凭据加解密失败：{0}")]
    Vault(#[from] VaultError),
    #[error("{0}")]
    Http(#[from] HttpError),
    #[error("网络错误：HTTP {status}")]
    HttpStatus { status: u16, detail: Option<String> },
    #[error("参数无效：{0}")]
    InvalidInput(String),
}

impl GithubAuthError {
    /// 完整错误文案：`HttpStatus` 带脱敏详情时以括号追加。
    pub fn full_message(&self) -> String {
        match self {
            Self::HttpStatus {
                status,
                detail: Some(detail),
            } => format!("网络错误：HTTP {status}（{detail}）"),
            _ => self.to_string(),
        }
    }

    /// 是否属于可重试的瞬时网络或服务端异常（网络错/超时、HTTP 429 或 5xx）。
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Http(HttpError::Network(_) | HttpError::Timeout) => true,
            Self::HttpStatus { status, .. } => *status == 429 || *status >= 500,
            _ => false,
        }
    }
}

// ---- 加密存储 --------------------------------------------------------------

const REFRESH_AAD: &str = "github-update-oauth-refresh";
const REFRESH_MARGIN_SECS: i64 = 300;

/// 仅在 Device Flow 成功到加密保存之间持有；不实现 Serialize 或 Debug。
pub struct GithubRenewal {
    refresh_token: Zeroizing<String>,
    client_id: String,
    expires_at: i64,
    refresh_expires_at: Option<i64>,
}

#[derive(Serialize, Deserialize)]
struct StoredRenewal {
    refresh_token_enc: String,
    client_id: String,
    expires_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh_expires_at: Option<i64>,
}

// 保留原公开记录和磁盘顶层字段。旧版没有 renewal，不能假设其令牌会过期。
#[derive(Serialize, Deserialize)]
pub(crate) struct StoredAuth {
    #[serde(flatten)]
    pub record: GithubAuthRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    renewal: Option<StoredRenewal>,
}

impl StoredAuth {
    pub fn renewable(&self) -> bool {
        self.renewal.is_some()
    }

    pub fn due(&self) -> bool {
        self.renewal
            .as_ref()
            .is_some_and(|r| r.expires_at <= chrono::Utc::now().timestamp() + REFRESH_MARGIN_SECS)
    }

    pub fn expired(&self) -> bool {
        self.renewal
            .as_ref()
            .is_some_and(|r| r.expires_at <= chrono::Utc::now().timestamp())
    }

    fn encrypt(
        vault: &Vault,
        token: &str,
        login: Option<String>,
        renewal: Option<&GithubRenewal>,
    ) -> Result<Self, GithubAuthError> {
        let token = token.trim();
        if token.is_empty() {
            return Err(GithubAuthError::InvalidInput(
                "GitHub 访问令牌不能为空".into(),
            ));
        }
        let record = GithubAuthRecord {
            token_enc: vault.encrypt(token, GITHUB_AUTH_AAD)?,
            login: login
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            invalid: false,
        };
        let renewal = renewal
            .map(|r| -> Result<_, VaultError> {
                Ok(StoredRenewal {
                    refresh_token_enc: vault.encrypt(&r.refresh_token, REFRESH_AAD)?,
                    client_id: r.client_id.clone(),
                    expires_at: r.expires_at,
                    refresh_expires_at: r.refresh_expires_at,
                })
            })
            .transpose()?;
        Ok(Self { record, renewal })
    }
}

// 只在读改写临界区持有；联网期间允许重新登录和清除，回包提交时再比较旧密文。
fn auth_lock(root: &Path) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(root)?;
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("github_auth.lock"))?;
    fs2::FileExt::lock_exclusive(&file)?;
    Ok(file)
}

/// 读取持久化 GitHub 认证记录；文件不存在返回 `Ok(None)`。
pub fn load_github_auth(data_root: &Path) -> Result<Option<GithubAuthRecord>, GithubAuthError> {
    Ok(load_stored_auth(data_root)?.map(|stored| stored.record))
}

pub(crate) fn load_stored_auth(data_root: &Path) -> Result<Option<StoredAuth>, GithubAuthError> {
    let text = match std::fs::read_to_string(github_auth_path(data_root)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|_| GithubAuthError::Parse("GitHub 授权记录格式错误".into()))
}

/// 兼容仅有访问令牌的旧登录入口。
pub fn save_github_auth(
    data_root: &Path,
    vault: &Vault,
    token: &str,
    login: Option<String>,
) -> Result<GithubAuthRecord, GithubAuthError> {
    save_github_auth_with_renewal(data_root, vault, token, login, None)
}

/// 一次原子替换整组授权，避免跨登录复用旧的刷新令牌。
pub fn save_github_auth_with_renewal(
    data_root: &Path,
    vault: &Vault,
    token: &str,
    login: Option<String>,
    renewal: Option<&GithubRenewal>,
) -> Result<GithubAuthRecord, GithubAuthError> {
    let stored = StoredAuth::encrypt(vault, token, login, renewal)?;
    let _lock = auth_lock(data_root)?;
    write_record_atomic(data_root, &stored)?;
    Ok(stored.record)
}

/// 使用 [`GITHUB_AUTH_AAD`] 解密持久化记录中的 GitHub 访问令牌。
pub fn decrypt_github_token(
    record: &GithubAuthRecord,
    vault: &Vault,
) -> Result<Zeroizing<String>, GithubAuthError> {
    let plain = vault.decrypt(&record.token_enc, GITHUB_AUTH_AAD)?;
    Ok(Zeroizing::new(plain))
}

/// 若存在持久化记录，则将 `invalid` 标记为 `true` 并原子写回（保留 `login` 与 `token_enc`）。
/// 文件不存在时返回 `Ok(None)`。
pub fn mark_github_auth_invalid(
    data_root: &Path,
) -> Result<Option<GithubAuthRecord>, GithubAuthError> {
    let _lock = auth_lock(data_root)?;
    let Some(mut stored) = load_stored_auth(data_root)? else {
        return Ok(None);
    };
    if !stored.record.invalid {
        stored.record.invalid = true;
        write_record_atomic(data_root, &stored)?;
    }
    Ok(Some(stored.record))
}

/// CAS 标记持久化记录失效：仅当磁盘记录存在、`token_enc == expected_token_enc` 且当前
/// `invalid == false` 时才原子写回 `invalid = true` 并返回 `Ok(true)`。
///
/// 用于防止并发重新登录换入新 token 后，旧请求迟到的 401 将新有效凭据误标为失效。
pub fn mark_github_auth_invalid_if_matches(
    data_root: &Path,
    expected_token_enc: &str,
) -> Result<bool, GithubAuthError> {
    let _lock = auth_lock(data_root)?;
    let Some(mut stored) = load_stored_auth(data_root)? else {
        return Ok(false);
    };
    if stored.record.invalid || stored.record.token_enc != expected_token_enc {
        return Ok(false);
    }
    stored.record.invalid = true;
    write_record_atomic(data_root, &stored)?;
    Ok(true)
}

/// 清除持久化 GitHub 认证记录（文件不存在时幂等成功）。
pub fn clear_github_auth(data_root: &Path) -> Result<(), GithubAuthError> {
    let path = github_auth_path(data_root);
    if !path.try_exists()? {
        return Ok(());
    }
    let _lock = auth_lock(data_root)?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(GithubAuthError::Io(e)),
    }
}

fn write_record_atomic(data_root: &Path, record: &StoredAuth) -> Result<(), GithubAuthError> {
    std::fs::create_dir_all(data_root)?;
    let bytes =
        serde_json::to_vec_pretty(record).map_err(|e| GithubAuthError::Parse(e.to_string()))?;
    write_atomic_bytes(&github_auth_path(data_root), &bytes)?;
    Ok(())
}

// ---- OAuth Device Flow -----------------------------------------------------

/// 启动 RFC 8628 Device Flow（空 scope，公开只读）。
///
/// 走双通道：直连优先，直连失败且配置代理时经代理重试一次。
pub async fn start_device_flow(
    direct: &dyn HttpClient,
    proxied: Option<&dyn HttpClient>,
    client_id: &str,
) -> Result<DeviceCodeResponse, GithubAuthError> {
    let client_id = client_id.trim();
    if client_id.is_empty() {
        return Err(GithubAuthError::InvalidInput("client_id 不能为空".into()));
    }
    match start_device_flow_single(direct, client_id).await {
        Ok(resp) => Ok(resp),
        Err(direct_err) => match proxied {
            Some(proxy) => start_device_flow_single(proxy, client_id).await,
            None => Err(direct_err),
        },
    }
}

async fn start_device_flow_single(
    http: &dyn HttpClient,
    client_id: &str,
) -> Result<DeviceCodeResponse, GithubAuthError> {
    let body = form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", client_id)
        .finish();
    let req = github_oauth_post(GITHUB_DEVICE_CODE_URL, body);
    let resp = http.execute(req.clone()).await?;
    if !resp.is_success() {
        return Err(GithubAuthError::HttpStatus {
            status: resp.status,
            detail: extract_redacted_error_detail(&resp.body, &req),
        });
    }

    #[derive(Deserialize)]
    struct RawDeviceCode {
        #[serde(default)]
        device_code: Option<String>,
        #[serde(default)]
        user_code: Option<String>,
        #[serde(default)]
        verification_uri: Option<String>,
        #[serde(default)]
        expires_in: Option<u64>,
        #[serde(default)]
        interval: Option<u64>,
        #[serde(default)]
        error: Option<String>,
        #[serde(default)]
        error_description: Option<String>,
    }

    let raw: RawDeviceCode = serde_json::from_str(&resp.body)
        .map_err(|e| GithubAuthError::Parse(redact::redact_with_request(&e.to_string(), &req)))?;

    if let Some(err_code) = raw
        .error
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let reason = raw
            .error_description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(err_code);
        return Err(GithubAuthError::Parse(redact_and_limit(reason, &req)));
    }

    let device_code = raw
        .device_code
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| GithubAuthError::Parse("响应缺少 device_code 字段".into()))?;
    let user_code = raw
        .user_code
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| GithubAuthError::Parse("响应缺少 user_code 字段".into()))?;
    let verification_uri = raw
        .verification_uri
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| GITHUB_DEVICE_VERIFICATION_URI.to_string());
    let expires_in = raw
        .expires_in
        .filter(|&v| v > 0)
        .ok_or_else(|| GithubAuthError::Parse("响应缺少有效的 expires_in 字段".into()))?;
    let interval = raw
        .interval
        .unwrap_or(MIN_POLL_INTERVAL_SECS)
        .max(MIN_POLL_INTERVAL_SECS);

    Ok(DeviceCodeResponse {
        device_code,
        user_code,
        verification_uri,
        expires_in,
        interval,
    })
}

/// 轮询 RFC 8628 访问令牌接口。
///
/// 走双通道：直连优先，网络/状态/解析错误且有代理时经代理重试；
/// 服务端正常返回的 OAuth 状态（`Pending` / `SlowDown` / `Expired` / `Denied` /
/// `Authorized` / `Failed`）视为已应答，不触发代理重试。
pub async fn poll_device_token(
    direct: &dyn HttpClient,
    proxied: Option<&dyn HttpClient>,
    client_id: &str,
    device_code: &str,
) -> Result<DevicePollOutcome, GithubAuthError> {
    poll_device_token_with_renewal(direct, proxied, client_id, device_code)
        .await
        .map(|(outcome, _)| outcome)
}

pub type DevicePollWithRenewal = (DevicePollOutcome, Option<GithubRenewal>);

/// 登录入口同时接收可选续期信息；旧轮询接口保留仅取访问令牌的约定。
pub async fn poll_device_token_with_renewal(
    direct: &dyn HttpClient,
    proxied: Option<&dyn HttpClient>,
    client_id: &str,
    device_code: &str,
) -> Result<DevicePollWithRenewal, GithubAuthError> {
    let client_id = client_id.trim();
    let device_code = device_code.trim();
    if client_id.is_empty() {
        return Err(GithubAuthError::InvalidInput("client_id 不能为空".into()));
    }
    if device_code.is_empty() {
        return Err(GithubAuthError::InvalidInput("device_code 不能为空".into()));
    }
    match poll_device_token_single(direct, client_id, device_code).await {
        Ok(outcome) => Ok(outcome),
        Err(direct_err) => match proxied {
            Some(proxy) => poll_device_token_single(proxy, client_id, device_code).await,
            None => Err(direct_err),
        },
    }
}

async fn poll_device_token_single(
    http: &dyn HttpClient,
    client_id: &str,
    device_code: &str,
) -> Result<DevicePollWithRenewal, GithubAuthError> {
    let body = form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", client_id)
        .append_pair("device_code", device_code)
        .append_pair("grant_type", DEVICE_CODE_GRANT_TYPE)
        .finish();
    let req = github_oauth_post(GITHUB_ACCESS_TOKEN_URL, body).with_declared_secret(device_code);
    let resp = http.execute(req.clone()).await?;
    if !resp.is_success() {
        return Err(GithubAuthError::HttpStatus {
            status: resp.status,
            detail: extract_redacted_error_detail(&resp.body, &req),
        });
    }

    let mut raw: TokenResponse = serde_json::from_str(&resp.body)
        .map_err(|_| GithubAuthError::Parse("GitHub 授权响应格式错误".into()))?;
    if let Some(token) = raw.take_access() {
        return Ok((
            DevicePollOutcome::Authorized {
                access_token: token,
            },
            raw.take_renewal(client_id),
        ));
    }

    let Some(error) = raw
        .error
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(GithubAuthError::Parse(
            "响应缺少 access_token 与 error 字段".into(),
        ));
    };

    match error {
        "authorization_pending" => Ok(DevicePollOutcome::Pending),
        "slow_down" => Ok(DevicePollOutcome::SlowDown {
            interval: raw.interval.map(|v| v.max(MIN_POLL_INTERVAL_SECS)),
        }),
        "expired_token" => Ok(DevicePollOutcome::Expired),
        "access_denied" => Ok(DevicePollOutcome::Denied),
        other => {
            let reason = raw
                .error_description
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(other);
            Ok(DevicePollOutcome::Failed(redact_and_limit(reason, &req)))
        }
    }
    .map(|outcome| (outcome, None))
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
    refresh_token_expires_in: Option<i64>,
    error: Option<String>,
    error_description: Option<String>,
    interval: Option<u64>,
}

impl TokenResponse {
    fn take_access(&mut self) -> Option<Zeroizing<String>> {
        self.access_token
            .take()
            .filter(|s| !s.trim().is_empty())
            .map(|s| Zeroizing::new(s.trim().to_owned()))
    }

    fn take_renewal(&mut self, client_id: &str) -> Option<GithubRenewal> {
        let refresh_token = self.refresh_token.take().filter(|s| !s.trim().is_empty())?;
        let now = chrono::Utc::now().timestamp();
        let expires_at = now.checked_add(self.expires_in.filter(|v| *v >= 0)?)?;
        Some(GithubRenewal {
            refresh_token: Zeroizing::new(refresh_token),
            client_id: client_id.to_owned(),
            expires_at,
            refresh_expires_at: self
                .refresh_token_expires_in
                .and_then(|s| now.checked_add(s)),
        })
    }
}

pub(crate) enum RefreshResult {
    Rotated(StoredAuth),
    Invalidated,
    Deferred,
    Superseded,
    StorageFailed,
}

enum Exchange {
    Tokens(Zeroizing<String>, GithubRenewal),
    Rejected,
    Retry,
}

// 刷新响应不进入日志、错误详情或前端。只有令牌端点的明确拒绝才要求重新登录。
async fn exchange(http: &dyn HttpClient, client_id: &str, secret: &str) -> Exchange {
    let body = form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", client_id)
        .append_pair("grant_type", "refresh_token")
        .append_pair("refresh_token", secret)
        .finish();
    let req = github_oauth_post(GITHUB_ACCESS_TOKEN_URL, body).with_declared_secret(secret);
    let Ok(resp) = http.execute(req).await else {
        return Exchange::Retry;
    };
    let Ok(mut raw) = serde_json::from_str::<TokenResponse>(&resp.body) else {
        return Exchange::Retry;
    };
    if matches!(resp.status, 200 | 400) && raw.error.as_deref() == Some("bad_refresh_token") {
        return Exchange::Rejected;
    }
    if !resp.is_success() || raw.error.is_some() {
        return Exchange::Retry;
    }
    match (raw.take_access(), raw.take_renewal(client_id)) {
        (Some(access), Some(renewal)) => Exchange::Tokens(access, renewal),
        _ => Exchange::Retry,
    }
}

fn invalidate_refresh(
    root: &Path,
    expected: &GithubAuthRecord,
) -> Result<RefreshResult, GithubAuthError> {
    if mark_github_auth_invalid_if_matches(root, &expected.token_enc)? {
        Ok(RefreshResult::Invalidated)
    } else {
        Ok(RefreshResult::Superseded)
    }
}

fn still_current(root: &Path, expected: &GithubAuthRecord) -> Result<bool, GithubAuthError> {
    Ok(load_github_auth(root)?.is_some_and(|r| !r.invalid && r.token_enc == expected.token_enc))
}

// 服务端已消耗旧令牌。保留同一份新密文，短暂退避后只重试提交，绝不重复兑换。
// 每次写入前重新检查登录状态；等待期间不持有登录/退出锁。
async fn commit_rotation(
    root: &Path,
    expected: &GithubAuthRecord,
    rotated: StoredAuth,
    mut write: impl FnMut(&Path, &StoredAuth) -> Result<(), GithubAuthError>,
) -> Result<RefreshResult, GithubAuthError> {
    for delay in [0, 25, 75] {
        if delay != 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }
        let Ok(_lock) = auth_lock(root) else { continue };
        match still_current(root, expected) {
            Ok(false) => return Ok(RefreshResult::Superseded),
            Err(_) => continue,
            Ok(true) => {}
        }
        if write(root, &rotated).is_ok() {
            return Ok(RefreshResult::Rotated(rotated));
        }
    }
    Ok(rotation_lost(root, expected))
}

fn rotation_lost(root: &Path, expected: &GithubAuthRecord) -> RefreshResult {
    log::warn!(target: crate::EVENT_TARGET, "GitHub 续期后保存失败，需要重新授权");
    invalidate_refresh(root, expected).unwrap_or(RefreshResult::StorageFailed)
}

/// 刷新令牌仅能兑换一次。跨进程非阻塞认领，另一方可用旧令牌或匿名查询；
/// 登录/退出不等待网络，迟到的兑换结果不能覆盖用户的新选择。
pub(crate) async fn refresh(
    root: &Path,
    vault: &Vault,
    stored: &StoredAuth,
    direct: &dyn HttpClient,
    proxied: Option<&dyn HttpClient>,
    deadline: Option<tokio::time::Instant>,
) -> Result<RefreshResult, GithubAuthError> {
    let Some(renewal) = &stored.renewal else {
        return Ok(RefreshResult::Deferred);
    };
    let flight = std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("github_auth.refresh.lock"))?;
    if let Err(err) = fs2::FileExt::try_lock_exclusive(&flight) {
        if err.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
            return Ok(RefreshResult::Deferred);
        }
        return Err(err.into());
    }
    if !still_current(root, &stored.record)? {
        return Ok(RefreshResult::Superseded);
    }
    let Ok(plain) = vault.decrypt(&renewal.refresh_token_enc, REFRESH_AAD) else {
        log::warn!(target: crate::EVENT_TARGET, "GitHub 刷新令牌解密失败，需要重新授权");
        return invalidate_refresh(root, &stored.record);
    };
    let secret = Zeroizing::new(plain);
    // 只有 CLI 启动检查有总期限。每个通道都先预留完整请求时限和写入余量，
    // 防止在复核或直连耗尽预算后才发出不可撤销的兑换。
    let budget = crate::update::startup_channel_timeout(proxied.is_some())
        + std::time::Duration::from_millis(150);
    let exchange_once = async |http: &dyn HttpClient| {
        if deadline
            .is_some_and(|end| end.saturating_duration_since(tokio::time::Instant::now()) < budget)
        {
            return Exchange::Retry;
        }
        crate::update::before_deadline(deadline, exchange(http, &renewal.client_id, &secret))
            .await
            .unwrap_or(Exchange::Retry)
    };
    let first = exchange_once(direct).await;
    let result = match (first, proxied) {
        (Exchange::Retry, Some(proxy)) => exchange_once(proxy).await,
        (verdict, _) => verdict,
    };
    match result {
        Exchange::Tokens(access, next) => {
            let Ok(rotated) =
                StoredAuth::encrypt(vault, &access, stored.record.login.clone(), Some(&next))
            else {
                return Ok(rotation_lost(root, &stored.record));
            };
            commit_rotation(root, &stored.record, rotated, write_record_atomic).await
        }
        Exchange::Rejected => invalidate_refresh(root, &stored.record),
        Exchange::Retry => Ok(RefreshResult::Deferred),
    }
}

/// 获取已授权 GitHub 账号的用户名（`login`）。
///
/// 走双通道：直连优先，失败且配置代理时经代理重试。
pub async fn fetch_github_login(
    direct: &dyn HttpClient,
    proxied: Option<&dyn HttpClient>,
    access_token: &str,
) -> Result<Option<String>, GithubAuthError> {
    let access_token = access_token.trim();
    if access_token.is_empty() {
        return Err(GithubAuthError::InvalidInput(
            "GitHub 访问令牌不能为空".into(),
        ));
    }
    match fetch_github_login_single(direct, access_token).await {
        Ok(login) => Ok(login),
        Err(direct_err) => match proxied {
            Some(proxy) => fetch_github_login_single(proxy, access_token).await,
            None => Err(direct_err),
        },
    }
}

async fn fetch_github_login_single(
    http: &dyn HttpClient,
    access_token: &str,
) -> Result<Option<String>, GithubAuthError> {
    let req = github_user_request(access_token);
    let resp = http.execute(req.clone()).await?;
    if !resp.is_success() {
        return Err(GithubAuthError::HttpStatus {
            status: resp.status,
            detail: extract_redacted_error_detail(&resp.body, &req),
        });
    }

    #[derive(Deserialize)]
    struct RawUser {
        #[serde(default)]
        login: Option<String>,
    }

    let raw: RawUser = serde_json::from_str(&resp.body)
        .map_err(|e| GithubAuthError::Parse(redact::redact_with_request(&e.to_string(), &req)))?;
    Ok(raw
        .login
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum GithubTokenVerdict {
    Accepted,
    Rejected,
    Unconfirmed,
}

/// 复核令牌与获取用户名的容错策略不同：明确结论不再尝试另一通道。
pub(crate) async fn verify_github_token(
    direct: &dyn HttpClient,
    proxied: Option<&dyn HttpClient>,
    token: &str,
) -> GithubTokenVerdict {
    let verdict = verify_github_token_single(direct, token).await;
    match (verdict, proxied) {
        (GithubTokenVerdict::Unconfirmed, Some(proxy)) => {
            verify_github_token_single(proxy, token).await
        }
        _ => verdict,
    }
}

async fn verify_github_token_single(http: &dyn HttpClient, token: &str) -> GithubTokenVerdict {
    let Ok(response) = http.execute(github_user_request(token)).await else {
        return GithubTokenVerdict::Unconfirmed;
    };
    if !matches!(response.status, 200 | 401) {
        return GithubTokenVerdict::Unconfirmed;
    }
    let Ok(body) = serde_json::from_str::<serde_json::Value>(&response.body) else {
        return GithubTokenVerdict::Unconfirmed;
    };
    match response.status {
        200 if body
            .get("login")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty()) =>
        {
            GithubTokenVerdict::Accepted
        }
        // GitHub REST 错误使用 message；其他面向展示的错误字段不能作为作废凭据的依据。
        401 if body.get("message").and_then(|v| v.as_str()) == Some("Bad credentials") => {
            GithubTokenVerdict::Rejected
        }
        _ => GithubTokenVerdict::Unconfirmed,
    }
}

fn github_user_request(token: &str) -> HttpRequest {
    HttpRequest::get(GITHUB_USER_URL)
        .header("User-Agent", &format!("QuotaTray/{VERSION}"))
        .header("Accept", "application/vnd.github+json")
        .bearer(token)
        .with_declared_secret(token)
}

fn github_oauth_post(url: &str, body: String) -> HttpRequest {
    HttpRequest::post(url, body)
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("User-Agent", &format!("QuotaTray/{VERSION}"))
}

fn extract_redacted_error_detail(body: &str, req: &HttpRequest) -> Option<String> {
    redact::extract_json_error_message(body, &["error_description", "message", "error"], Some(req))
}

fn redact_and_limit(raw: &str, req: &HttpRequest) -> String {
    redact::redact_and_limit_message(raw, Some(req)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AppConfig, ExportOptions, export_config_with_options};
    use crate::http::Method;
    use crate::provider::testing::{MockHttp, TempHome};
    use crate::vault::InMemoryStore;

    #[test]
    fn resolve_client_id_from_prefers_non_empty_trimmed_env() {
        assert_eq!(resolve_client_id_from(None), DEFAULT_GITHUB_OAUTH_CLIENT_ID);
        assert_eq!(
            resolve_client_id_from(Some("")),
            DEFAULT_GITHUB_OAUTH_CLIENT_ID
        );
        assert_eq!(
            resolve_client_id_from(Some("   ")),
            DEFAULT_GITHUB_OAUTH_CLIENT_ID
        );
        assert_eq!(
            resolve_client_id_from(Some("  Ov23customClient123  ")),
            "Ov23customClient123"
        );
    }

    #[tokio::test]
    async fn review_rotation_retries_same_ciphertext_and_never_restores_an_old_session() {
        for mode in ["transient", "permanent", "logout"] {
            let dir = TempHome::with_files(&[]);
            let root = dir.path();
            let vault = Vault::open(&InMemoryStore::new()).unwrap();
            let old = save_github_auth(root, &vault, "mock_old", None).unwrap();
            let next = StoredAuth::encrypt(&vault, "mock_new", None, None).unwrap();
            let encrypted = next.record.token_enc.clone();
            let mut calls = 0;
            let result = commit_rotation(root, &old, next, |root, record| {
                calls += 1;
                assert!(record.record.token_enc == encrypted);
                if calls == 1 || mode == "permanent" {
                    return Err(GithubAuthError::Io(
                        std::io::ErrorKind::PermissionDenied.into(),
                    ));
                }
                write_record_atomic(root, record)
            });
            let result = if mode == "logout" {
                tokio::pin!(result);
                tokio::select! {
                    biased;
                    done=&mut result=>done,
                    _=tokio::task::yield_now()=>{
                        clear_github_auth(root).unwrap();
                        result.await
                    }
                }
            } else {
                result.await
            };
            let disk = load_github_auth(root).unwrap();
            match mode {
                "transient" => {
                    assert!(matches!(result, Ok(RefreshResult::Rotated(_))));
                    assert_eq!(calls, 2);
                    assert!(disk.unwrap().token_enc == encrypted);
                }
                "permanent" => {
                    assert!(matches!(result, Ok(RefreshResult::Invalidated)));
                    assert!(disk.unwrap().invalid);
                }
                _ => {
                    assert!(matches!(result, Ok(RefreshResult::Superseded)));
                    assert!(disk.is_none());
                }
            }
        }
    }

    #[test]
    fn auth_storage_encrypts_roundtrips_and_marks_invalid_atomically() {
        let dir = TempHome::with_files(&[]);
        let vault = Vault::open(&InMemoryStore::new()).unwrap();

        // 不存在时返回 None，清理幂等成功
        assert_eq!(load_github_auth(dir.path()).unwrap(), None);
        assert_eq!(mark_github_auth_invalid(dir.path()).unwrap(), None);
        clear_github_auth(dir.path()).unwrap();

        let token = "gho_superSecretTokenForTest1234567890";
        let saved = save_github_auth(dir.path(), &vault, token, Some("octocat".into())).unwrap();
        assert!(saved.token_enc.starts_with("v1:"));
        assert_eq!(saved.login.as_deref(), Some("octocat"));
        assert!(!saved.invalid);

        // 磁盘文件绝不含明文 token，且不留 tmp 残留
        let raw_file = std::fs::read_to_string(github_auth_path(dir.path())).unwrap();
        assert!(!raw_file.contains(token), "磁盘文件泄露明文：{raw_file}");
        assert!(raw_file.contains("v1:"), "磁盘应存储 v1 密文：{raw_file}");

        let loaded = load_github_auth(dir.path()).unwrap().unwrap();
        assert_eq!(loaded, saved);
        let decrypted = decrypt_github_token(&loaded, &vault).unwrap();
        assert_eq!(decrypted.as_str(), token);

        // 标记失效：保留 login 与 token_enc
        let marked = mark_github_auth_invalid(dir.path()).unwrap().unwrap();
        assert!(marked.invalid);
        assert_eq!(marked.login.as_deref(), Some("octocat"));
        assert_eq!(marked.token_enc, saved.token_enc);
        let reloaded = load_github_auth(dir.path()).unwrap().unwrap();
        assert!(reloaded.invalid);

        // 再次保存会重置 invalid = false
        let resaved = save_github_auth(dir.path(), &vault, "gho_newToken987654321", None).unwrap();
        assert!(!resaved.invalid);
        assert_eq!(resaved.login, None);

        // 清理后返回 None，再次清理幂等
        clear_github_auth(dir.path()).unwrap();
        assert_eq!(load_github_auth(dir.path()).unwrap(), None);
        clear_github_auth(dir.path()).unwrap();
    }

    #[test]
    fn auth_storage_enforces_aad_isolation_and_vault_isolation() {
        let dir = TempHome::with_files(&[]);
        let vault_a = Vault::open(&InMemoryStore::new()).unwrap();
        let vault_b = Vault::open(&InMemoryStore::new()).unwrap();

        let record = save_github_auth(dir.path(), &vault_a, "gho_tokenA_123456", None).unwrap();
        // 其他 AAD 不可解
        assert!(vault_a.decrypt(&record.token_enc, "provider-a").is_err());
        // 用其他 AAD 加密的密文放进 GithubAuthRecord 也不可解
        let wrong_aad_record = GithubAuthRecord {
            token_enc: vault_a.encrypt("gho_tokenA_123456", "provider-a").unwrap(),
            login: None,
            invalid: false,
        };
        assert!(decrypt_github_token(&wrong_aad_record, &vault_a).is_err());
        // 不同机器主密钥不可解
        assert!(decrypt_github_token(&record, &vault_b).is_err());
    }

    #[test]
    fn github_auth_is_excluded_from_qtray_export() {
        let dir = TempHome::with_files(&[]);
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let token = "gho_neverExportThisToken123456";
        let record = save_github_auth(dir.path(), &vault, token, Some("octocat".into())).unwrap();

        let cfg = AppConfig::default();
        let exported =
            export_config_with_options(&cfg, &vault, None, None, &ExportOptions::Convenient)
                .unwrap();
        let exported_lossy = String::from_utf8_lossy(&exported);
        assert!(
            !exported_lossy.contains(token),
            "导出包绝不可包含 GitHub 明文 token"
        );
        assert!(
            !exported_lossy.contains(&record.token_enc),
            "导出包绝不可包含 GitHub 密文 token"
        );
        assert!(
            !exported_lossy.contains(GITHUB_AUTH_FILE),
            "导出包绝不可包含 github_auth 文件内容"
        );
    }

    #[tokio::test]
    async fn start_device_flow_sends_empty_scope_and_clamps_interval() {
        let direct = MockHttp::ok(
            r#"{
                "device_code": "dc_secret_device_code_99999",
                "user_code": "WDJB-MJHT",
                "expires_in": 900,
                "interval": 2
            }"#,
        );
        let proxied = MockHttp::status(500);

        let resp = start_device_flow(&direct, Some(&proxied), "Ov23testClient")
            .await
            .unwrap();
        assert_eq!(resp.device_code, "dc_secret_device_code_99999");
        assert_eq!(resp.user_code, "WDJB-MJHT");
        assert_eq!(
            resp.verification_uri, GITHUB_DEVICE_VERIFICATION_URI,
            "缺省 verification_uri 应回退默认地址"
        );
        assert_eq!(resp.expires_in, 900);
        assert_eq!(resp.interval, 5, "interval 最小钳制为 5");
        assert!(
            proxied.captured_requests().is_empty(),
            "直连成功不得触发代理请求"
        );

        // 安全契约：Debug 不得泄露 device_code
        let dbg = format!("{resp:?}");
        assert!(
            !dbg.contains("dc_secret_device_code_99999"),
            "DeviceCodeResponse Debug 泄露 device_code：{dbg}"
        );
        assert!(dbg.contains("WDJB-MJHT"));

        // 校验请求方法、头、无 scope
        let reqs = direct.captured_requests();
        assert_eq!(reqs.len(), 1);
        let req = &reqs[0];
        assert_eq!(req.method, Method::Post);
        assert_eq!(req.url, GITHUB_DEVICE_CODE_URL);
        assert_eq!(req.body.as_deref(), Some("client_id=Ov23testClient"));
        assert!(
            !req.body.as_deref().unwrap_or_default().contains("scope"),
            "必须空 scope（不传 scope 参数）"
        );
        let header = |name: &str| {
            req.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(header("Accept"), Some("application/json"));
        assert_eq!(
            header("Content-Type"),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(
            header("User-Agent"),
            Some(format!("QuotaTray/{VERSION}").as_str())
        );
    }

    #[tokio::test]
    async fn start_device_flow_falls_back_to_proxy_on_direct_failure() {
        let direct = MockHttp::fail();
        let proxied = MockHttp::ok(
            r#"{
                "device_code": "dc_via_proxy_123",
                "user_code": "ABCD-1234",
                "verification_uri": "https://github.com/login/device",
                "expires_in": 600,
                "interval": 10
            }"#,
        );
        let resp = start_device_flow(&direct, Some(&proxied), "Ov23testClient")
            .await
            .unwrap();
        assert_eq!(resp.user_code, "ABCD-1234");
        assert_eq!(resp.interval, 10);
        assert_eq!(direct.captured_requests().len(), 1);
        assert_eq!(proxied.captured_requests().len(), 1);
    }

    #[tokio::test]
    async fn poll_device_token_covers_all_rfc8628_outcomes_and_redacts_secrets() {
        let device_code = "dc_poll_secret_1234567890";

        // 1. authorization_pending
        let http = MockHttp::ok(r#"{"error":"authorization_pending"}"#);
        let proxied = MockHttp::status(500);
        let out = poll_device_token(&http, Some(&proxied), "cid", device_code)
            .await
            .unwrap();
        assert_eq!(out, DevicePollOutcome::Pending);
        assert!(
            proxied.captured_requests().is_empty(),
            "协议级 Pending 不触发代理回退"
        );

        // 校验 POST body 与 Debug 打码
        let req = &http.captured_requests()[0];
        assert_eq!(req.method, Method::Post);
        assert_eq!(req.url, GITHUB_ACCESS_TOKEN_URL);
        let body = req.body.as_deref().unwrap();
        assert!(body.contains("client_id=cid"));
        assert!(body.contains(&format!("device_code={device_code}")));
        assert!(body.contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code"));
        let req_dbg = format!("{req:?}");
        assert!(
            !req_dbg.contains(device_code),
            "请求 Debug 泄露 device_code：{req_dbg}"
        );

        // 2. slow_down（带 interval 钳制与缺省 interval）
        let http = MockHttp::ok(r#"{"error":"slow_down","interval":10}"#);
        assert_eq!(
            poll_device_token(&http, None, "cid", device_code)
                .await
                .unwrap(),
            DevicePollOutcome::SlowDown { interval: Some(10) }
        );
        let http = MockHttp::ok(r#"{"error":"slow_down","interval":2}"#);
        assert_eq!(
            poll_device_token(&http, None, "cid", device_code)
                .await
                .unwrap(),
            DevicePollOutcome::SlowDown { interval: Some(5) }
        );
        let http = MockHttp::ok(r#"{"error":"slow_down"}"#);
        assert_eq!(
            poll_device_token(&http, None, "cid", device_code)
                .await
                .unwrap(),
            DevicePollOutcome::SlowDown { interval: None }
        );

        // 3. expired_token / access_denied
        let http = MockHttp::ok(r#"{"error":"expired_token"}"#);
        assert_eq!(
            poll_device_token(&http, None, "cid", device_code)
                .await
                .unwrap(),
            DevicePollOutcome::Expired
        );
        let http = MockHttp::ok(r#"{"error":"access_denied"}"#);
        assert_eq!(
            poll_device_token(&http, None, "cid", device_code)
                .await
                .unwrap(),
            DevicePollOutcome::Denied
        );

        // 4. authorized（Debug 打码 access_token）
        let token = "gho_authorizedSecretToken999999";
        let http = MockHttp::ok(&format!(
            r#"{{"access_token":"{token}","token_type":"bearer"}}"#
        ));
        let out = poll_device_token(&http, None, "cid", device_code)
            .await
            .unwrap();
        let dbg = format!("{out:?}");
        assert!(
            !dbg.contains(token),
            "DevicePollOutcome Debug 泄露 token：{dbg}"
        );
        match out {
            DevicePollOutcome::Authorized { access_token } => {
                assert_eq!(access_token.as_str(), token)
            }
            other => panic!("应为 Authorized：{other:?}"),
        }

        // 5. 其他错误码返回 Failed 且清洗回显的 device_code
        let http = MockHttp::ok(&format!(
            r#"{{"error":"incorrect_device_code","error_description":"invalid code {device_code}"}}"#
        ));
        match poll_device_token(&http, None, "cid", device_code)
            .await
            .unwrap()
        {
            DevicePollOutcome::Failed(reason) => {
                assert!(
                    !reason.contains(device_code),
                    "Failed 文案泄露 device_code：{reason}"
                );
                assert!(reason.contains("<redacted>"));
            }
            other => panic!("应为 Failed：{other:?}"),
        }

        // 6. 非 2xx 错误响应回显 device_code 时同样脱敏，并支持双通道回退
        let direct = MockHttp::status_body(
            500,
            &format!(r#"{{"message":"upstream failed for {device_code}"}}"#),
        );
        let err = poll_device_token(&direct, None, "cid", device_code)
            .await
            .unwrap_err();
        let full = err.full_message();
        assert!(
            !full.contains(device_code),
            "HttpStatus 错误文案泄露 device_code：{full}"
        );
    }

    #[tokio::test]
    async fn poll_device_token_falls_back_to_proxy_on_network_error() {
        let direct = MockHttp::fail();
        let proxied = MockHttp::ok(r#"{"access_token":"gho_proxy_ok_123456"}"#);
        let out = poll_device_token(&direct, Some(&proxied), "cid", "dc_abc12345")
            .await
            .unwrap();
        assert!(matches!(
            out,
            DevicePollOutcome::Authorized { access_token } if access_token.as_str() == "gho_proxy_ok_123456"
        ));
    }

    #[tokio::test]
    async fn fetch_github_login_sends_bearer_falls_back_and_redacts_errors() {
        let token = "gho_fetchLoginSecretToken98765";
        let direct = MockHttp::fail();
        let proxied = MockHttp::ok(r#"{"login":"  octocat  "}"#);
        let login = fetch_github_login(&direct, Some(&proxied), token)
            .await
            .unwrap();
        assert_eq!(login.as_deref(), Some("octocat"));

        let req = &proxied.captured_requests()[0];
        assert_eq!(req.method, Method::Get);
        assert_eq!(req.url, GITHUB_USER_URL);
        let auth_hdr = req
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("Authorization"))
            .map(|(_, v)| v.as_str());
        assert_eq!(auth_hdr, Some(format!("Bearer {token}").as_str()));
        assert!(
            !format!("{req:?}").contains(token),
            "请求 Debug 泄露 Bearer token"
        );

        // 错误响应回显 token 时必须打码
        let bad = MockHttp::status_body(
            401,
            &format!(r#"{{"message":"Bad credentials for {token}"}}"#),
        );
        let err = fetch_github_login(&bad, None, token).await.unwrap_err();
        assert!(
            !err.full_message().contains(token),
            "错误信息泄露 access_token：{}",
            err.full_message()
        );
    }

    #[test]
    fn mark_invalid_if_matches_prevents_stale_401_from_invalidating_newer_login() {
        let dir = TempHome::with_files(&[]);
        let vault = Vault::open(&InMemoryStore::new()).unwrap();

        // 文件不存在 → Ok(false)
        assert!(!mark_github_auth_invalid_if_matches(dir.path(), "v1:missing").unwrap());

        let old_rec =
            save_github_auth(dir.path(), &vault, "gho_old_token_111", Some("old".into())).unwrap();
        // 并发重新登录写入新 token
        let new_rec =
            save_github_auth(dir.path(), &vault, "gho_new_token_222", Some("new".into())).unwrap();
        assert_ne!(old_rec.token_enc, new_rec.token_enc);

        // 旧请求迟到的 401 使用 old_rec.token_enc 执行 CAS → 必须拒绝覆写新记录
        assert!(!mark_github_auth_invalid_if_matches(dir.path(), &old_rec.token_enc).unwrap());
        let on_disk = load_github_auth(dir.path()).unwrap().unwrap();
        assert!(!on_disk.invalid, "新登录态绝不可被旧 401 误标失效");
        assert_eq!(on_disk.token_enc, new_rec.token_enc);
        assert_eq!(on_disk.login.as_deref(), Some("new"));

        // 匹配当前新记录 → 标失效并返回 true；再次调用幂等返回 false
        assert!(mark_github_auth_invalid_if_matches(dir.path(), &new_rec.token_enc).unwrap());
        assert!(load_github_auth(dir.path()).unwrap().unwrap().invalid);
        assert!(!mark_github_auth_invalid_if_matches(dir.path(), &new_rec.token_enc).unwrap());
    }

    #[test]
    fn github_auth_error_http_status_display_and_retryable_contract() {
        let e503 = GithubAuthError::HttpStatus {
            status: 503,
            detail: Some("Service Unavailable".into()),
        };
        assert_eq!(e503.to_string(), "网络错误：HTTP 503");
        assert_eq!(
            e503.full_message(),
            "网络错误：HTTP 503（Service Unavailable）"
        );
        assert!(e503.is_retryable());

        assert!(
            GithubAuthError::HttpStatus {
                status: 429,
                detail: None
            }
            .is_retryable()
        );
        assert!(
            !GithubAuthError::HttpStatus {
                status: 401,
                detail: None
            }
            .is_retryable()
        );
        assert!(
            !GithubAuthError::HttpStatus {
                status: 403,
                detail: None
            }
            .is_retryable()
        );
        assert!(GithubAuthError::Http(HttpError::Timeout).is_retryable());
        assert!(GithubAuthError::Http(HttpError::Network("reset".into())).is_retryable());
        assert!(!GithubAuthError::Http(HttpError::InvalidRequest("bad url".into())).is_retryable());
        assert!(!GithubAuthError::Parse("bad json".into()).is_retryable());
        assert!(!GithubAuthError::InvalidInput("empty".into()).is_retryable());
    }
}
