//! GitHub release 更新检测与安装包下载（M4-b）。
//!
//! 职责边界：本模块只承载纯业务逻辑——版本比较、release 响应解析、
//! 安装包资产挑选、检测节流判定、字节原子落盘；检测时机的调度
//! （CLI 启动钩子 / GUI 常驻轮询）与 UI 提示留在端侧。
//!
//! 通道拆分：release 元数据是 JSON 文本，复用 [`HttpClient`]（自定义
//! header 与 302 跟随均支持）；安装包是二进制字节流，走独立的
//! [`AssetDownloader`]——HttpClient 的 body 是 String 且整请求带秒级总超时，
//! 载不动安装包，也不为此扩展 M2 冻结的 trait API 面。
//! 检测通道策略：端侧配了代理时走双通道（直连优先、失败经代理重试，
//! [`check_update_with_fallback`]）；安装包下载不做直连回退（配了代理
//! 即经代理）。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::github_auth::{GithubTokenVerdict, verify_github_token};
use crate::http::{HttpClient, HttpError, HttpRequest, ReqwestHttpClient, redact};
use crate::vault::Vault;

/// 当前程序版本（workspace 单源继承，与 CLI `--version` / GUI app 版本一致）。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// 当前构建的目标架构标签，对齐发布资产命名（x64 / ARM64）。
/// GUI 更新页与 CLI `--version` 共用，保证两端展示一致。
pub fn arch_label() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "ARM64"
    } else {
        "unknown"
    }
}

/// 分发形态（资产选择契约：架构 × 形态精确匹配，绝不回退）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    /// NSIS 安装包（仅 x64 发布）。
    SetupExe,
    /// 普通 zip（ARM64 Preview 发布，不启用便携数据模式）。
    StandaloneZip,
    /// 便携 zip（x64 与 ARM64 均发布）。
    PortableZip,
    /// Android 签名 APK（`android-release.yml` 产物，仅 Android 编译
    /// 目标选中；段名固定 `android-arm64`，与 WoA 的 `arm64-preview`
    /// zip 天然消歧）。
    AndroidApk,
}

impl Flavor {
    /// zip 资产需退出应用后手动覆盖、APK 由系统安装器经用户确认接管，
    /// 都不能像 NSIS 安装包那样直接运行。
    pub fn requires_manual_update(self) -> bool {
        !matches!(self, Self::SetupExe)
    }
}

/// 运行形态 → 分发形态的分流判定（纯函数）。Android 恒 APK——移动端
/// 无安装/便携之分（`RuntimeMode` 恒 `Installed`），arch/portable 参数
/// 在该分支无效；其余目标按便携优先、arm64 安装态 WoA zip、x64 安装态
/// NSIS 分流。抽为纯函数是为了让 CI 在任意宿主架构上都能锁定 Android
/// 分流行为（`for_runtime` 的 cfg 分支在非 Android 宿主编译为 false）。
pub fn flavor_for(arch: &str, portable: bool, is_android: bool) -> Flavor {
    if is_android {
        Flavor::AndroidApk
    } else if portable {
        Flavor::PortableZip
    } else if arch.eq_ignore_ascii_case("arm64") {
        Flavor::StandaloneZip
    } else {
        Flavor::SetupExe
    }
}

/// 资产选择器：调用端按自身运行形态（架构 × 安装/便携）构造。
#[derive(Debug, Clone, Copy)]
pub struct AssetSelector {
    pub arch: &'static str,
    pub flavor: Flavor,
}

impl AssetSelector {
    /// 按运行架构与数据形态构造选择器。Android 编译目标恒 APK（见
    /// [`flavor_for`]）；x64 安装态使用 NSIS；ARM64 Preview 安装态使用
    /// 普通 zip；两种架构的便携态均使用 portable zip。
    pub fn for_runtime(arch: &'static str, portable: bool) -> Self {
        Self {
            arch,
            flavor: flavor_for(arch, portable, cfg!(target_os = "android")),
        }
    }

    /// 当前构建安装态的选择器。
    pub fn installed() -> Self {
        Self::for_runtime(arch_label(), false)
    }

    /// 便携版选择器（本机架构的便携 zip）。
    pub fn portable() -> Self {
        Self::for_runtime(arch_label(), true)
    }

    /// 当前选择器的更新是否必须走“打开目录、退出后覆盖”。
    pub fn requires_manual_update(self) -> bool {
        self.flavor.requires_manual_update()
    }
}

/// 期望资产名（发布命名契约，见预研报告 §五）：
/// `QuotaTray_{version}_{arch}[-preview]-{suffix}`——ARM64 在完成真实
/// WoA 验收前统一带 `preview` 段；Android APK 例外，段名固定
/// `android-arm64`、后缀 `.apk`（`android-release.yml` 命名逐字一致）。
pub fn expected_asset_name(version: &str, arch: &str, flavor: Flavor) -> String {
    // APK 段名不由 arch 参数拼装：arch_label() 在 Android 返回 "ARM64"
    // （展示层标签），参与拼装会得到 arm64.apk 误撞 WoA 命名空间。
    if flavor == Flavor::AndroidApk {
        return format!("QuotaTray_{version}_android-arm64.apk");
    }
    let arch_lower = arch.to_ascii_lowercase();
    let arch_tag = match arch_lower.as_str() {
        "arm64" => "arm64-preview",
        _ => arch_lower.as_str(),
    };
    let base = format!("QuotaTray_{version}_{arch_tag}");
    match flavor {
        Flavor::SetupExe => format!("{base}-setup.exe"),
        Flavor::StandaloneZip => format!("{base}.zip"),
        Flavor::PortableZip => format!("{base}-portable.zip"),
        // 函数开头的提前返回已拦截，此处不可达；显式穷举防未来误删
        Flavor::AndroidApk => unreachable!("AndroidApk 已在函数开头提前返回"),
    }
}

/// [`expected_asset_name`] 的反向解析：下载目录惰性清理用。
///
/// 只认命名契约内的形态——前缀 `QuotaTray_`、合法 arch 段（`x64` /
/// `arm64-preview` / `android-arm64`）且与 flavor 后缀配对合法
/// （段 × 后缀交叉混配不命中）、四种 flavor 后缀之一；arch 与大小写
/// 均精确匹配（与 pick_asset 的「大小写变体不命中」同精神）。
/// 版本段不校验可比较性（形态合法即返回，版本语义交给
/// [`is_stale_installer`] 的比较判定）。
pub fn parse_asset_filename(name: &str) -> Option<(String, Flavor)> {
    let (flavor, stripped) = if let Some(base) = name.strip_suffix("-setup.exe") {
        (Flavor::SetupExe, base)
    } else if let Some(base) = name.strip_suffix("-portable.zip") {
        (Flavor::PortableZip, base)
    } else if let Some(base) = name.strip_suffix(".apk") {
        (Flavor::AndroidApk, base)
    } else {
        // 判序在后的裸 `.zip`：`-portable.zip` 已被上一分支截住
        let base = name.strip_suffix(".zip")?;
        (Flavor::StandaloneZip, base)
    };
    let rest = stripped.strip_prefix("QuotaTray_")?;
    // `QuotaTray_{version}_{arch_tag}`：arch 段在尾部，按下划线自右拆分，
    // 版本段为三段数字不含下划线，rSplit 一次即得两段。
    let (version, arch_tag) = rest.rsplit_once('_')?;
    // arch 段 × flavor 的合法配对矩阵：段与后缀不得交叉混配——如
    // `android-arm64.zip`、`arm64-preview-setup.exe` 这类从未发布的组合
    // 一律不命中（清理只作用于真实命名空间）。x64 臂为已知的历史宽松：
    // x64 裸 zip（StandaloneZip）实际从未随 Release 发布（x64 只发
    // setup.exe/portable.zip），本轮只收紧 android/arm64-preview 两段，
    // x64 宽松仅影响 is_stale_installer 对残留旧文件的清理面，无选择
    // 风险，维持现状不扩大本轮契约变更面。
    let valid_pair = match arch_tag {
        "x64" => !matches!(flavor, Flavor::AndroidApk),
        "arm64-preview" => matches!(flavor, Flavor::StandaloneZip | Flavor::PortableZip),
        "android-arm64" => flavor == Flavor::AndroidApk,
        _ => false,
    };
    if !valid_pair {
        return None;
    }
    Some((version.to_string(), flavor))
}

/// 下载目录惰性清理判定：文件名落在命名契约内、且其版本不严格新于
/// 当前运行版本（含版本不可比较——无法证明更新的文件不构成有效安装源）。
///
/// 命名契约外的文件一律不判陈旧（清理只作用于本命名空间，用户自放的
/// 杂项文件不动）。该策略同时满足：安装成功后新版启动清理旧包、安装
/// 失败/稍后安装时旧版保留新包（版本更高 → 不陈旧）。
pub fn is_stale_installer(name: &str, current_version: &str) -> bool {
    match parse_asset_filename(name) {
        Some((file_version, _)) => !is_newer(&file_version, current_version).unwrap_or(false),
        None => false,
    }
}

/// release 所在仓库（owner/repo）。
pub const GITHUB_REPO: &str = "ONEGAYI/QuotaTray";

/// 数据根下的 ETag 持久化缓存文件名（纯公开 Release 元数据，不含任何凭据）。
pub const UPDATE_CACHE_FILE: &str = "update_cache.json";

/// CLI 启动节流的最小间隔（一次性进程，24h 至多自动提示一次）。
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// GUI 常驻轮询间隔：应用运行期间每 5 分钟检测一次（GitHub 未认证
/// API 限额 60 次/小时，12 次/小时留足手动检测与 CLI 启动钩子余量）。
pub const POLL_INTERVAL_MS: u64 = 5 * 60 * 1000;

/// 下载大小上限（256MB）：NSIS 安装包为 MB 级，超限视为远端异常，防御性拒绝。
const MAX_DOWNLOAD_BYTES: usize = 256 * 1024 * 1024;

/// 建立连接的超时（与 10 分钟总超时独立）：直连不可达时快速失败，
/// 避免长时间零进度挂起后才报错。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

// ---- 类型 -----------------------------------------------------------------

/// 一次检测的结果。
#[derive(Debug, Clone, PartialEq)]
pub enum UpdateStatus {
    /// 仓库还没有任何 release（GitHub API 404）。
    NoRelease,
    /// 已是最新版本（含 tag 不规范无法比较——宁可不提示，不误报更新）。
    UpToDate,
    /// 有新版本。`asset` 为 None 表示该 release 没有匹配的安装包资产，
    /// 端侧应引导去发布页（html_url）手动下载。
    Available {
        /// 去掉 v 前缀的版本号（如 "0.2.1"）。
        version: String,
        /// 发布页地址。
        html_url: String,
        /// release 说明（CHANGELOG 正文，可能为空）。
        notes: Option<String>,
        /// 选中的安装包资产。
        asset: Option<ReleaseAsset>,
    },
}

/// release 附带的可下载资产。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
    pub size: u64,
}

/// GitHub `releases/latest` 响应中感兴趣的子集（多余字段忽略）。
#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<ReleaseAsset>,
}

/// 检测/下载错误。Http 网络类可按瞬时处理（自动检测静默、手动检测提示）；
/// Parse 为确定性（远端响应结构异常，重试无意义）。
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("{0}")]
    Http(#[from] HttpError),
    /// HTTP 状态异常（非 200/404，典型如 GitHub 对代理共享出口 IP 的
    /// 限流 403）：`status_text` 为主文案（"HTTP 403"），`detail` 为响应
    /// 体 message（限流原因等，None = 无可解析详情）。Display 只输出主
    /// 文案保持简短，完整信息走 [`UpdateError::full_message`]——端侧按
    /// 交互形态取舍（GUI 悬停展示详情，CLI 直接输出）。
    #[error("网络错误：{status_text}")]
    HttpStatus {
        status_text: String,
        detail: Option<String>,
    },
    #[error("GitHub 续期后无法保存凭据，请检查数据目录权限并重新登录")]
    RenewalStorage,
    #[error("release 信息解析失败：{0}")]
    Parse(String),
}

impl UpdateError {
    /// 是否瞬时（网络类，可重试/可静默）。限流 403 等状态异常与网络
    /// 失败同归瞬时：自动检测静默、手动检测提示后由用户择机重试
    /// （共享出口 IP 的配额会随窗口滚动恢复）。
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            UpdateError::Http(HttpError::Network(_) | HttpError::Timeout)
                | UpdateError::HttpStatus { .. }
        )
    }

    /// 是否为 GitHub API 限流错误（HTTP 429，或 HTTP 403 且详情含 `rate limit`）。
    pub fn is_rate_limited(&self) -> bool {
        match self {
            UpdateError::HttpStatus {
                status_text,
                detail,
            } => {
                if status_text == "HTTP 429" {
                    return true;
                }
                status_text == "HTTP 403"
                    && detail
                        .as_deref()
                        .is_some_and(|d| d.to_ascii_lowercase().contains("rate limit"))
            }
            _ => false,
        }
    }

    /// 完整错误文案：HttpStatus 有详情时以括号追加响应体 message，
    /// 其余变体同 Display。无悬停交互的端（CLI）应展示此文案。
    pub fn full_message(&self) -> String {
        match self {
            UpdateError::HttpStatus {
                status_text,
                detail: Some(detail),
            } => format!("网络错误：{status_text}（{detail}）"),
            _ => self.to_string(),
        }
    }
}

// ---- 版本比较（手写三段比较，不引 semver 依赖） ---------------------------

/// 解析 "vX.Y.Z" / "X.Y.Z" 为三段数字；忽略 `-rc.1` / `+build` 等前后缀；
/// 任何一段非数字或段数不是 3 → None。
pub fn parse_version(tag: &str) -> Option<(u64, u64, u64)> {
    let s = tag.trim().trim_start_matches(['v', 'V']);
    let s = s.split(['-', '+']).next()?.trim();
    let mut parts = s.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next()?.parse().ok()?;
    let patch: u64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// remote 是否严格新于 current；任一解析失败返回 None（不提示更新）。
pub fn is_newer(remote: &str, current: &str) -> Option<bool> {
    Some(parse_version(remote)? > parse_version(current)?)
}

// ---- ETag 持久化缓存与条件检测类型 ----------------------------------------

/// 持久化 ETag 缓存（`update_cache.json`，纯公开 Release 元数据）。
///
/// 命中 `304 Not Modified` 时按当前运行版本与目标架构经 [`Self::to_status`] 重新判定，
/// 确保应用重启升级或跨 CLI/GUI 共享缓存后绝不误判更新状态。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateEtagCache {
    pub etag: String,
    pub tag_name: String,
    #[serde(default)]
    pub html_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

impl UpdateEtagCache {
    /// 基于缓存的公开 Release 元数据，按当前版本与目标架构计算 [`UpdateStatus`]。
    pub fn to_status(&self, current: &str, selector: AssetSelector) -> UpdateStatus {
        evaluate_release_status(
            &self.tag_name,
            &self.html_url,
            self.notes.as_deref(),
            &self.assets,
            current,
            selector,
        )
    }
}

/// 数据根下的 ETag 缓存文件路径。
pub fn update_cache_path(data_root: &Path) -> PathBuf {
    data_root.join(UPDATE_CACHE_FILE)
}

/// 读取持久化 ETag 缓存；文件不存在、损坏或关键字段缺失时降级返回 `None`。
pub fn load_update_etag_cache(data_root: &Path) -> Option<UpdateEtagCache> {
    let path = update_cache_path(data_root);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            log::warn!(target: crate::EVENT_TARGET, "读取更新缓存失败：{e}");
            return None;
        }
    };
    let cache: UpdateEtagCache = match serde_json::from_str(&text) {
        Ok(cache) => cache,
        Err(e) => {
            log::warn!(target: crate::EVENT_TARGET, "解析更新缓存失败，将忽略旧缓存：{e}");
            return None;
        }
    };
    if cache.etag.trim().is_empty() || cache.tag_name.trim().is_empty() {
        return None;
    }
    Some(cache)
}

/// 原子保存 ETag 缓存至 `<data_root>/update_cache.json`。
pub fn save_update_etag_cache(data_root: &Path, cache: &UpdateEtagCache) -> std::io::Result<()> {
    std::fs::create_dir_all(data_root)?;
    let bytes = serde_json::to_vec_pretty(cache)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    write_atomic_bytes(&update_cache_path(data_root), &bytes)
}

/// 清理 ETag 缓存文件（文件不存在时幂等成功）。
pub fn clear_update_etag_cache(data_root: &Path) -> std::io::Result<()> {
    let path = update_cache_path(data_root);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// 条件更新检测入参（可选 GitHub Bearer Token 与 `If-None-Match` ETag）。
#[derive(Clone, Copy, Default)]
pub struct CheckUpdateOptions<'a> {
    pub auth_token: Option<&'a str>,
    pub if_none_match: Option<&'a str>,
}

impl std::fmt::Debug for CheckUpdateOptions<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckUpdateOptions")
            .field("auth_token", &self.auth_token.map(|_| "<redacted>"))
            .field("if_none_match", &self.if_none_match)
            .finish()
    }
}

/// 条件更新检测状态。
#[derive(Debug, Clone, PartialEq)]
pub enum ConditionalUpdateStatus {
    /// 命中 `304 Not Modified`，沿用本地持久化缓存。
    NotModified,
    /// 获取到最新响应（200 或 404）。
    Fresh(UpdateStatus),
}

/// 条件更新检测成功结果。
#[derive(Debug, Clone, PartialEq)]
pub struct CheckUpdateOutcome {
    pub status: ConditionalUpdateStatus,
    pub channel: UpdateChannel,
    pub etag: Option<String>,
    pub release_cache: Option<UpdateEtagCache>,
    pub auth_invalidated: bool,
}

/// 条件更新检测完整报告。
///
/// `auth_invalidated` 表示 GitHub 账户接口复核后明确拒绝了令牌，
/// 独立于匿名回退的成败。仅更新接口返回 401 不代表授权失效。
#[derive(Debug)]
pub struct CheckUpdateReport {
    pub result: Result<CheckUpdateOutcome, UpdateError>,
    pub auth_invalidated: bool,
}

/// 托管更新检测结果（桌面端与 CLI 共用编排的输出）。
#[derive(Debug)]
pub struct ManagedCheckReport {
    pub result: Result<UpdateStatus, UpdateError>,
    /// 实际应答通道（失败时为 `None`）。
    pub channel: Option<UpdateChannel>,
    /// 本次检查是否命中 `304 Not Modified` 并由本地 ETag 缓存还原状态。
    pub not_modified: bool,
    /// 本次检查期间是否实际将磁盘持久化 GitHub 授权标记为失效
    /// （刷新令牌被拒、旧版访问令牌复核被拒或密文解密失败；写回前核对同一份密文）。
    pub auth_invalidated: bool,
    /// 本次检查结束时是否仍以有效已登录态完成（匿名或本次已判定失效均为 `false`）。
    pub used_valid_auth: bool,
}

fn evaluate_release_status(
    tag_name: &str,
    html_url: &str,
    notes: Option<&str>,
    assets: &[ReleaseAsset],
    current: &str,
    selector: AssetSelector,
) -> UpdateStatus {
    match is_newer(tag_name, current) {
        Some(true) => {
            let version = tag_name.trim().trim_start_matches(['v', 'V']).to_string();
            // 精确完整匹配（与 release 资产顺序无关），绝不跨架构/形态回退
            let expected = expected_asset_name(&version, selector.arch, selector.flavor);
            UpdateStatus::Available {
                version,
                html_url: html_url.to_string(),
                notes: notes.filter(|s| !s.trim().is_empty()).map(str::to_string),
                asset: pick_asset(assets, &expected),
            }
        }
        // 解析失败（tag 不规范）也归入 UpToDate：不误报
        _ => UpdateStatus::UpToDate,
    }
}

// ---- 检测 -----------------------------------------------------------------

/// 查询 GitHub 最新 release 并与 `current` 比较。
///
/// 请求 GitHub API 需带 User-Agent（API 硬性要求）与 vnd Accept；
/// 404 = 无 release（`releases/latest` 不含 draft/prerelease）。
pub async fn check_update(
    http: &dyn HttpClient,
    current: &str,
    selector: AssetSelector,
) -> Result<UpdateStatus, UpdateError> {
    let req = HttpRequest::get(format!(
        "https://api.github.com/repos/{GITHUB_REPO}/releases/latest"
    ))
    .header("User-Agent", &format!("QuotaTray/{VERSION}"))
    .header("Accept", "application/vnd.github+json");
    let resp = http.execute(req).await?;
    match resp.status {
        200 => {}
        404 => return Ok(UpdateStatus::NoRelease),
        // 限流/5xx 等归为网络类（端侧按瞬时处理）；主文案只透状态码，
        // 响应体 message（如限流 403 的 "API rate limit exceeded for
        // IP..."）作为 detail 结构化携带，端侧按交互形态决定是否展示。
        status => {
            return Err(UpdateError::HttpStatus {
                status_text: format!("HTTP {status}"),
                detail: extract_error_message(&resp.body),
            });
        }
    }
    let release: GithubRelease =
        serde_json::from_str(&resp.body).map_err(|e| UpdateError::Parse(e.to_string()))?;
    Ok(evaluate_release_status(
        &release.tag_name,
        &release.html_url,
        release.body.as_deref(),
        &release.assets,
        current,
        selector,
    ))
}

/// 提取 GitHub 错误响应体的 `message` 字段并按本次请求凭据脱敏后截断。
fn extract_error_message_redacted(body: &str, req: &HttpRequest) -> Option<String> {
    redact::extract_json_error_message(body, &["message"], Some(req))
}

/// 提取 GitHub 错误响应体的 `message` 字段（如限流 403 的
/// "API rate limit exceeded for IP..."）；非 JSON / 无 message / 空白 → None。
/// 按字符截断到 200 并加省略号，防异常响应塞超长文案刷屏。
fn extract_error_message(body: &str) -> Option<String> {
    redact::extract_json_error_message(body, &["message"], None)
}

/// 挑选资产：按期望文件名**完整相等**匹配（与资产顺序无关，无任何
/// 回退——跨架构/跨形态相似名一律不命中，由端侧引导去发布页）。
fn pick_asset(assets: &[ReleaseAsset], expected: &str) -> Option<ReleaseAsset> {
    assets.iter().find(|a| a.name == expected).cloned()
}

// ---- 双通道检测（直连优先，代理兜底） -------------------------------------

/// 检测实际应答的通道：双通道回退策略的可观测结果（端侧当前未消费；
/// 回退触发率等打点/展示可在此扩展）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateChannel {
    Direct,
    Proxied,
}

/// 双通道检测：先直连，直连成功（含无 release / 已最新）即用且**不发出
/// 代理请求**；直连任何失败（网络/超时/限流/解析——直连被劫持时既可能
/// 表现为网络错、也可能是 200 + 烂 JSON）且配置了代理时经代理重试一次，
/// 代理结果（无论成败）为最终结果。未配置代理时直连错误即最终错误
/// （单通道现状不变）。
///
/// 动机：匿名 GitHub API 按 IP 限额（60 次/小时），代理出口是共享 IP、
/// 额度易被耗尽——能直连拿到就绝不消耗代理额度。必须串行而非并行
/// 双发：并行必然消耗代理共享额度，违背目的。
pub async fn check_update_with_fallback(
    direct: &dyn HttpClient,
    proxied: Option<&dyn HttpClient>,
    current: &str,
    selector: AssetSelector,
) -> Result<(UpdateStatus, UpdateChannel), UpdateError> {
    match check_update(direct, current, selector).await {
        Ok(status) => Ok((status, UpdateChannel::Direct)),
        // 直连错误不透出：有代理时经代理重试、以代理结果（无论成败）
        // 为最终结果；无代理时直连错误才是最终错误
        Err(direct_err) => match proxied {
            Some(http) => check_update(http, current, selector)
                .await
                .map(|status| (status, UpdateChannel::Proxied)),
            None => Err(direct_err),
        },
    }
}

struct SingleConditionalOutcome {
    status: ConditionalUpdateStatus,
    etag: Option<String>,
    release_cache: Option<UpdateEtagCache>,
}

enum SingleAttempt {
    Ok(Box<SingleConditionalOutcome>),
    Unauthorized,
    Err(UpdateError),
}

enum DualAttempt {
    Ok(Box<CheckUpdateOutcome>),
    Unauthorized(UpdateChannel),
    Err(UpdateError),
}

async fn check_update_single_conditional(
    http: &dyn HttpClient,
    current: &str,
    selector: AssetSelector,
    auth_token: Option<&str>,
    if_none_match: Option<&str>,
) -> SingleAttempt {
    let mut req = HttpRequest::get(format!(
        "https://api.github.com/repos/{GITHUB_REPO}/releases/latest"
    ))
    .header("User-Agent", &format!("QuotaTray/{VERSION}"))
    .header("Accept", "application/vnd.github+json");
    if let Some(token) = auth_token {
        req = req.bearer(token).with_declared_secret(token);
    }
    if let Some(etag) = if_none_match {
        req = req.header("If-None-Match", etag);
    }

    let resp_with_headers = match http.execute_with_headers(req.clone()).await {
        Ok(resp) => resp,
        Err(err) => return SingleAttempt::Err(UpdateError::Http(err)),
    };
    let resp_etag = resp_with_headers
        .header("etag")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let resp = resp_with_headers.response;

    match resp.status {
        200 => {
            let release: GithubRelease = match serde_json::from_str(&resp.body) {
                Ok(release) => release,
                Err(e) => {
                    return SingleAttempt::Err(UpdateError::Parse(redact::redact_with_request(
                        &e.to_string(),
                        &req,
                    )));
                }
            };
            let status = evaluate_release_status(
                &release.tag_name,
                &release.html_url,
                release.body.as_deref(),
                &release.assets,
                current,
                selector,
            );
            let release_cache = resp_etag.as_ref().map(|etag| UpdateEtagCache {
                etag: etag.clone(),
                tag_name: release.tag_name,
                html_url: release.html_url,
                notes: release.body.filter(|s| !s.trim().is_empty()),
                assets: release.assets,
            });
            SingleAttempt::Ok(Box::new(SingleConditionalOutcome {
                status: ConditionalUpdateStatus::Fresh(status),
                etag: resp_etag,
                release_cache,
            }))
        }
        304 => SingleAttempt::Ok(Box::new(SingleConditionalOutcome {
            status: ConditionalUpdateStatus::NotModified,
            etag: resp_etag.or_else(|| if_none_match.map(str::to_string)),
            release_cache: None,
        })),
        404 => SingleAttempt::Ok(Box::new(SingleConditionalOutcome {
            status: ConditionalUpdateStatus::Fresh(UpdateStatus::NoRelease),
            etag: resp_etag,
            release_cache: None,
        })),
        401 if auth_token.is_some() => SingleAttempt::Unauthorized,
        status => SingleAttempt::Err(UpdateError::HttpStatus {
            status_text: format!("HTTP {status}"),
            detail: extract_error_message_redacted(&resp.body, &req),
        }),
    }
}

async fn run_dual_conditional(
    direct: &dyn HttpClient,
    proxied: Option<&dyn HttpClient>,
    current: &str,
    selector: AssetSelector,
    auth_token: Option<&str>,
    if_none_match: Option<&str>,
) -> DualAttempt {
    match check_update_single_conditional(direct, current, selector, auth_token, if_none_match)
        .await
    {
        SingleAttempt::Ok(single) => DualAttempt::Ok(Box::new(CheckUpdateOutcome {
            status: single.status,
            channel: UpdateChannel::Direct,
            etag: single.etag,
            release_cache: single.release_cache,
            auth_invalidated: false,
        })),
        SingleAttempt::Unauthorized => DualAttempt::Unauthorized(UpdateChannel::Direct),
        SingleAttempt::Err(direct_err) => match proxied {
            Some(proxy) => match check_update_single_conditional(
                proxy,
                current,
                selector,
                auth_token,
                if_none_match,
            )
            .await
            {
                SingleAttempt::Ok(single) => DualAttempt::Ok(Box::new(CheckUpdateOutcome {
                    status: single.status,
                    channel: UpdateChannel::Proxied,
                    etag: single.etag,
                    release_cache: single.release_cache,
                    auth_invalidated: false,
                })),
                SingleAttempt::Unauthorized => DualAttempt::Unauthorized(UpdateChannel::Proxied),
                SingleAttempt::Err(proxy_err) => DualAttempt::Err(proxy_err),
            },
            None => DualAttempt::Err(direct_err),
        },
    }
}

/// 支持可选 GitHub Bearer Token、ETag 条件请求（`If-None-Match` / 304）与
/// 401 自动回退匿名的双通道更新检测。
///
/// - 携带 `auth_token` 收到 401 时，保留 `If-None-Match` 并匿名补查一次。
///   同时经 GitHub `/user` 复核同一令牌；只有明确的 401 Bad credentials
///   才在报告中标记失效，复核不可用或未确认时由下次检查继续使用原令牌。
/// - 命中 `304 Not Modified` 时返回 [`ConditionalUpdateStatus::NotModified`]，调用方可结合
///   本地 [`UpdateEtagCache::to_status`] 按当前版本与架构准确重算状态。
pub async fn check_update_with_options(
    direct: &dyn HttpClient,
    proxied: Option<&dyn HttpClient>,
    current: &str,
    selector: AssetSelector,
    opts: CheckUpdateOptions<'_>,
) -> CheckUpdateReport {
    check_update_conditional(direct, proxied, current, selector, opts, None)
        .await
        .0
}

/// 启动检查的单通道超时。与兑换前的预算判定共用，确保不在总截止前截断正常兑换。
pub fn startup_channel_timeout(has_proxy: bool) -> Duration {
    Duration::from_secs(if has_proxy { 2 } else { 4 })
}

pub(crate) async fn before_deadline<F: std::future::Future>(
    deadline: Option<tokio::time::Instant>,
    task: F,
) -> Option<F::Output> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, task).await.ok(),
        None => Some(task.await),
    }
}

/// 同时返回更新请求是否使用了授权（匿名回退时为 false），与令牌是否失效分开。
async fn check_update_conditional(
    direct: &dyn HttpClient,
    proxied: Option<&dyn HttpClient>,
    current: &str,
    selector: AssetSelector,
    opts: CheckUpdateOptions<'_>,
    deadline: Option<tokio::time::Instant>,
) -> (CheckUpdateReport, bool) {
    let auth_token = opts.auth_token.map(str::trim).filter(|s| !s.is_empty());
    let if_none_match = opts.if_none_match.map(str::trim).filter(|s| !s.is_empty());
    let get_release = |token| {
        before_deadline(
            deadline,
            run_dual_conditional(direct, proxied, current, selector, token, if_none_match),
        )
    };
    let (mut result, used_valid_auth, auth_invalidated) = match get_release(auth_token).await {
        None => (Err(HttpError::Timeout.into()), auth_token.is_some(), false),
        Some(DualAttempt::Ok(outcome)) => (Ok(*outcome), auth_token.is_some(), false),
        Some(DualAttempt::Err(err)) => (Err(err), auth_token.is_some(), false),
        Some(DualAttempt::Unauthorized(channel)) => {
            let token = auth_token.expect("只有携带令牌的请求才会进入复核");
            // 两项互不依赖，并行避免复核增加一轮串行超时。各项内部仍直连优先。
            let (anonymous, verification) = tokio::join!(
                biased;
                get_release(None),
                before_deadline(deadline, verify_github_token(direct, proxied, token)),
            );
            let verdict = verification.unwrap_or(GithubTokenVerdict::Unconfirmed);
            let label = match verdict {
                GithubTokenVerdict::Accepted => "accepted",
                GithubTokenVerdict::Rejected => "rejected",
                GithubTokenVerdict::Unconfirmed => "unconfirmed",
            };
            // 只记录分类，不记录响应、用户名或凭据。
            crate::qt_event!(info, "github_auth_recheck", {
                "release_channel": match channel {
                    UpdateChannel::Direct => "direct",
                    UpdateChannel::Proxied => "proxied",
                },
                "verdict": label,
            });
            let result = match anonymous {
                Some(DualAttempt::Ok(outcome)) => Ok(*outcome),
                Some(DualAttempt::Err(err)) => Err(err),
                Some(DualAttempt::Unauthorized(_)) => unreachable!("匿名请求不携带令牌"),
                None => Err(HttpError::Timeout.into()),
            };
            (result, false, verdict == GithubTokenVerdict::Rejected)
        }
    };
    if let Ok(outcome) = &mut result {
        outcome.auth_invalidated = auth_invalidated;
    }
    (
        CheckUpdateReport {
            result,
            auth_invalidated,
        },
        used_valid_auth,
    )
}

fn mark_invalid(root: &Path, expected: &str) -> bool {
    crate::github_auth::mark_github_auth_invalid_if_matches(root, expected).unwrap_or_else(|e| {
        log::warn!(target: crate::EVENT_TARGET,"标记 GitHub 授权失效落盘失败：{e}");
        false
    })
}

/// 桌面端与 CLI 共用的托管更新检查编排：
///
/// 1. 读取 `<data_root>/github_auth.json`：仅当存在且 `!invalid` 且调用方提供了 `vault`
///    时解密令牌；解密失败则经 CAS（`mark_github_auth_invalid_if_matches`）标记失效并回退匿名；
/// 2. 读取 `<data_root>/update_cache.json` 获取 ETag；
/// 3. 执行双通道条件请求；401 时匿名补查并复核令牌；
/// 4. 可续期授权提前 5 分钟轮换，提前拒绝时复核后补救；无续期信息的记录沿用旧失效策略；
/// 5. 统一同步 ETag 缓存：`304` 带新 ETag 时刷新落盘并按当前版本与架构重算状态，
///    `200` 带 ETag 时写入缓存，`404 NoRelease` 或 `200` 缺少 ETag 时清理旧缓存。
pub async fn check_update_managed(
    data_root: &Path,
    vault: Option<&Vault>,
    direct: &dyn HttpClient,
    proxied: Option<&dyn HttpClient>,
    current: &str,
    selector: AssetSelector,
) -> ManagedCheckReport {
    check_update_managed_with_deadline(data_root, vault, direct, proxied, current, selector, None)
        .await
}

/// 对有总时限的调用方（如 CLI 启动提示），两个网络分支各自遵守同一截止时间。
/// 复核到期按未确认处理，不会丢弃已经完成的匿名更新结果及其 ETag。
/// 传入 `None` 时只使用 HTTP 客户端自己的超时。
pub async fn check_update_managed_with_deadline(
    data_root: &Path,
    vault: Option<&Vault>,
    direct: &dyn HttpClient,
    proxied: Option<&dyn HttpClient>,
    current: &str,
    selector: AssetSelector,
    deadline: Option<tokio::time::Instant>,
) -> ManagedCheckReport {
    use crate::github_auth::{self, RefreshResult};
    let mut auth_invalidated = false;
    let mut stored = match github_auth::load_stored_auth(data_root) {
        Ok(record) => record.filter(|s| !s.record.invalid && vault.is_some()),
        Err(e) => {
            log::warn!(target: crate::EVENT_TARGET, "读取 GitHub 授权记录失败，本次走匿名检查：{e}");
            None
        }
    };
    let cached = load_update_etag_cache(data_root);
    let mut fallback: Option<CheckUpdateReport> = None;
    let mut attempted = false;
    // 至多轮换一次。正常在到期前续期；服务端提前拒绝时，保留匿名结果再重试。
    let (report, used_valid_auth) = loop {
        if let (Some(auth), Some(vault)) = (&stored, vault)
            && !attempted
            && (auth.due() || fallback.is_some())
        {
            attempted = true;
            let result =
                github_auth::refresh(data_root, vault, auth, direct, proxied, deadline).await;
            match result {
                Ok(RefreshResult::Rotated(next)) => stored = Some(next),
                Ok(RefreshResult::Invalidated) => {
                    auth_invalidated = true;
                    stored = None;
                }
                Ok(RefreshResult::Superseded) => stored = None,
                Ok(RefreshResult::StorageFailed) => {
                    return ManagedCheckReport {
                        result: Err(UpdateError::RenewalStorage),
                        channel: None,
                        not_modified: false,
                        auth_invalidated: false,
                        used_valid_auth: false,
                    };
                }
                Err(_) => {
                    log::warn!(target: crate::EVENT_TARGET, "GitHub 授权续期读写失败，本次匿名检查");
                    stored = None;
                }
                Ok(RefreshResult::Deferred) => {
                    // 超时或网络异常不能证明授权失效。尚未到期的旧令牌可用至到期。
                    if auth.expired() || fallback.is_some() {
                        stored = None;
                    }
                }
            }
        }
        let token = if let (Some(auth), Some(vault)) = (&stored, vault) {
            match github_auth::decrypt_github_token(&auth.record, vault) {
                Ok(token) => Some(token),
                Err(_) => {
                    log::warn!(target: crate::EVENT_TARGET, "解密 GitHub 授权令牌失败，本次走匿名检查");
                    auth_invalidated = mark_invalid(data_root, &auth.record.token_enc);
                    None
                }
            }
        } else {
            None
        };
        if token.is_none()
            && let Some(previous) = fallback.take()
        {
            break (previous, false);
        }
        let opts = CheckUpdateOptions {
            auth_token: token.as_deref().map(String::as_str),
            if_none_match: cached.as_ref().map(|c| c.etag.as_str()),
        };
        let (report, used_auth) =
            check_update_conditional(direct, proxied, current, selector, opts, deadline).await;
        if report.auth_invalidated
            && let Some(auth) = &stored
        {
            if !auth.renewable() {
                auth_invalidated = mark_invalid(data_root, &auth.record.token_enc);
            } else if !attempted {
                fallback = Some(report);
                continue;
            }
        }
        if report.result.is_err()
            && let Some(previous) = fallback
            && previous.result.is_ok()
        {
            break (previous, false);
        }
        break (report, used_auth);
    };
    let mut channel = None;
    let mut not_modified = false;
    let result = match report.result {
        Ok(outcome) => {
            channel = Some(outcome.channel);
            match outcome.status {
                ConditionalUpdateStatus::NotModified => {
                    not_modified = true;
                    match cached {
                        Some(mut cache) => {
                            if let Some(ref new_etag) = outcome.etag
                                && new_etag != &cache.etag
                            {
                                cache.etag = new_etag.clone();
                                if let Err(e) = save_update_etag_cache(data_root, &cache) {
                                    log::warn!(
                                        target: crate::EVENT_TARGET,
                                        "刷新更新 ETag 缓存失败：{e}"
                                    );
                                }
                            }
                            Ok(cache.to_status(current, selector))
                        }
                        None => Ok(UpdateStatus::UpToDate),
                    }
                }
                ConditionalUpdateStatus::Fresh(status) => {
                    if matches!(status, UpdateStatus::NoRelease) {
                        if let Err(e) = clear_update_etag_cache(data_root) {
                            log::warn!(
                                target: crate::EVENT_TARGET,
                                "清理更新 ETag 缓存失败：{e}"
                            );
                        }
                    } else if let Some(new_cache) = outcome.release_cache.as_ref() {
                        if let Err(e) = save_update_etag_cache(data_root, new_cache) {
                            log::warn!(
                                target: crate::EVENT_TARGET,
                                "写入更新 ETag 缓存失败：{e}"
                            );
                        }
                    } else if let Err(e) = clear_update_etag_cache(data_root) {
                        log::warn!(
                            target: crate::EVENT_TARGET,
                            "200 响应缺少 ETag，清理旧更新缓存失败：{e}"
                        );
                    }
                    Ok(status)
                }
            }
        }
        Err(err) => Err(err),
    };

    ManagedCheckReport {
        result,
        channel,
        not_modified,
        auth_invalidated,
        used_valid_auth,
    }
}

/// 双通道检测的生产客户端对（[`check_update_with_fallback`] 的注入材料）。
pub struct DualHttpClients {
    pub direct: ReqwestHttpClient,
    pub proxied: Option<ReqwestHttpClient>,
}

impl DualHttpClients {
    /// trait 对象注入视图（直连 + 可选代理），直传
    /// [`check_update_with_fallback`] 或端侧的 run_check 类封装。
    pub fn as_dyn(&self) -> (&dyn HttpClient, Option<&dyn HttpClient>) {
        (
            &self.direct,
            self.proxied.as_ref().map(|c| c as &dyn HttpClient),
        )
    }
}

/// 按代理配置构造双通道检测客户端：
///
/// - 配置了代理：直连通道用 [`ReqwestHttpClient::new_direct`] **真直连**
///   （显式禁用系统/环境代理——默认构造会被常开的系统代理静默劫持，
///   「直连」出口仍是代理共享 IP，双通道形同虚设），代理通道显式挂
///   该代理；
/// - 未配置代理：单通道，直连客户端维持默认构造（环境变量代理语义
///   与既有行为一致，不回归依赖环境变量代理的用户）。
///
/// 任一构造失败整体返回 Err（沿用「非法代理 URL 不静默回退直连」契约）。
pub fn build_dual_http_clients(
    timeout: Duration,
    proxy: Option<&str>,
) -> Result<DualHttpClients, HttpError> {
    let (direct, proxied) = match proxy {
        None => (ReqwestHttpClient::new_with_proxy(timeout, None)?, None),
        Some(url) => (
            ReqwestHttpClient::new_direct(timeout)?,
            Some(ReqwestHttpClient::new_with_proxy(timeout, Some(url))?),
        ),
    };
    Ok(DualHttpClients { direct, proxied })
}

// ---- 下载 -----------------------------------------------------------------

/// 安装包下载进度。`total_bytes=None` 表示服务器未返回 Content-Length，
/// 此时调用方应展示不定总量进度；速率为从本次下载开始计算的平均字节/秒。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub bytes_per_second: u64,
}

/// 下载进度接收端。同步回调应快速返回；GUI 可在此转发事件，CLI 可刷新终端行。
pub trait DownloadProgressReporter: Send + Sync {
    fn report(&self, progress: DownloadProgress);
}

/// 安装包下载通道：独立于 HttpClient（String body 与秒级超时载不动字节流）。
#[async_trait]
pub trait AssetDownloader: Send + Sync {
    async fn download(&self, url: &str) -> Result<Vec<u8>, HttpError>;

    /// 带进度的兼容入口。旧下载器只实现 [`Self::download`] 仍可用，完成时
    /// 至少收到一次终态；生产下载器覆写此方法以提供实时分块进度。
    async fn download_with_progress(
        &self,
        url: &str,
        reporter: &dyn DownloadProgressReporter,
    ) -> Result<Vec<u8>, HttpError> {
        let bytes = self.download(url).await?;
        reporter.report(DownloadProgress {
            downloaded_bytes: bytes.len() as u64,
            total_bytes: Some(bytes.len() as u64),
            bytes_per_second: 0,
        });
        Ok(bytes)
    }
}

/// 更新通道的代理 URL：设置层只存端口（本机 HTTP 代理，如 Clash），
/// 此处统一拼接为 `http://127.0.0.1:{port}`，CLI 与 GUI 共用同一口径。
pub fn proxy_url_of(port: Option<u16>) -> Option<String> {
    proxy_url_of_host(None, port)
}

/// [`proxy_url_of`] 的主机可寻址超集：端口是代理的必要维度（None 即
/// 直连）；主机缺省/空白回退 `127.0.0.1`——桌面「本机代理」语义不变，
/// Android 等场景可显式传局域网主机（如指向电脑上的 Clash）。
/// 只增不改以维持 M2 冻结的既有签名（CLI 仍用 [`proxy_url_of`]）。
pub fn proxy_url_of_host(host: Option<&str>, port: Option<u16>) -> Option<String> {
    port.map(|p| {
        let host = host.map(str::trim).filter(|h| !h.is_empty());
        format!("http://{}:{p}", host.unwrap_or("127.0.0.1"))
    })
}

/// reqwest 实现的安装包下载器。
///
/// 要点：10 分钟总超时 + 15 秒连接超时（不可达快速失败）；默认 302 跟随
/// （browser_download_url 会跳转到 objects.githubusercontent.com）；
/// 256MB 上限（Content-Length 预检 + 实际字节数复检）。不依赖
/// [`crate::http::ReqwestHttpClient`] 的客户端——那是查询用的秒级短超时配置。
pub struct ReqwestAssetDownloader {
    client: reqwest::Client,
}

impl Default for ReqwestAssetDownloader {
    fn default() -> Self {
        Self::new()
    }
}

impl ReqwestAssetDownloader {
    pub fn new() -> Self {
        // builder 仅设超时与代理，失败回退默认客户端（与历史行为一致）
        Self {
            client: build_client(None).unwrap_or_default(),
        }
    }

    /// 带可选代理构造。显式设置代理后 reqwest 不再叠加环境变量代理——
    /// 填了端口就用手动端口，未填走环境变量/直连默认。非法代理 URL
    /// 返回 Err（不静默回退直连，避免用户以为走了代理实际裸连）。
    pub fn try_with_proxy(proxy: Option<&str>) -> Result<Self, HttpError> {
        build_client(proxy).map(|client| Self { client })
    }

    async fn download_inner(
        &self,
        url: &str,
        reporter: Option<&dyn DownloadProgressReporter>,
    ) -> Result<Vec<u8>, HttpError> {
        let mut resp = self
            .client
            .get(url)
            .header("User-Agent", &format!("QuotaTray/{VERSION}"))
            .send()
            .await
            .map_err(map_reqwest_err)?;
        if !resp.status().is_success() {
            return Err(HttpError::Network(format!(
                "HTTP {}",
                resp.status().as_u16()
            )));
        }
        let total_bytes = resp.content_length();
        if let Some(len) = total_bytes
            && len > MAX_DOWNLOAD_BYTES as u64
        {
            return Err(HttpError::Network(format!(
                "安装包过大（{len} 字节，上限 {MAX_DOWNLOAD_BYTES}）"
            )));
        }

        let mut bytes = Vec::with_capacity(
            total_bytes
                .unwrap_or_default()
                .min(MAX_DOWNLOAD_BYTES as u64) as usize,
        );
        let started = Instant::now();
        let mut last_report = started;
        if let Some(reporter) = reporter {
            reporter.report(DownloadProgress {
                downloaded_bytes: 0,
                total_bytes,
                bytes_per_second: 0,
            });
        }

        while let Some(chunk) = resp.chunk().await.map_err(map_reqwest_err)? {
            if bytes.len().saturating_add(chunk.len()) > MAX_DOWNLOAD_BYTES {
                return Err(HttpError::Network("安装包超过大小上限".into()));
            }
            bytes.extend_from_slice(&chunk);
            if let Some(reporter) = reporter
                && last_report.elapsed() >= Duration::from_millis(200)
            {
                let elapsed = started.elapsed();
                reporter.report(DownloadProgress {
                    downloaded_bytes: bytes.len() as u64,
                    total_bytes,
                    bytes_per_second: calculate_bytes_per_second(bytes.len() as u64, elapsed),
                });
                last_report = Instant::now();
            }
        }

        if let Some(reporter) = reporter {
            reporter.report(DownloadProgress {
                downloaded_bytes: bytes.len() as u64,
                total_bytes,
                bytes_per_second: calculate_bytes_per_second(bytes.len() as u64, started.elapsed()),
            });
        }
        Ok(bytes)
    }
}

#[async_trait]
impl AssetDownloader for ReqwestAssetDownloader {
    async fn download(&self, url: &str) -> Result<Vec<u8>, HttpError> {
        self.download_inner(url, None).await
    }

    async fn download_with_progress(
        &self,
        url: &str,
        reporter: &dyn DownloadProgressReporter,
    ) -> Result<Vec<u8>, HttpError> {
        self.download_inner(url, Some(reporter)).await
    }
}

/// 下载客户端构造：600s 总超时 + 15s 连接超时 + 可选代理。
fn build_client(proxy: Option<&str>) -> Result<reqwest::Client, HttpError> {
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(600))
        .connect_timeout(CONNECT_TIMEOUT);
    if let Some(url) = proxy {
        let proxy = reqwest::Proxy::all(url)
            .map_err(|e| HttpError::Network(format!("代理配置无效：{e}")))?;
        builder = builder.proxy(proxy);
    }
    builder
        .build()
        .map_err(|e| HttpError::Network(e.to_string()))
}

fn calculate_bytes_per_second(downloaded_bytes: u64, elapsed: Duration) -> u64 {
    let millis = elapsed.as_millis();
    if millis == 0 {
        return 0;
    }
    ((downloaded_bytes as u128 * 1_000) / millis).min(u64::MAX as u128) as u64
}

/// reqwest 错误映射（与 http::reqwest 同语义：timeout→Timeout，其余剥 URL）。
fn map_reqwest_err(e: reqwest::Error) -> HttpError {
    if e.is_timeout() {
        HttpError::Timeout
    } else {
        // 下载 URL 来自 GitHub release 资产，不含凭据，但仍统一剥 URL 防泄漏习惯
        HttpError::Network(e.without_url().to_string())
    }
}

// ---- 落盘 -----------------------------------------------------------------

/// 字节原子落盘：tmp（pid+进程内序号防并发互踩）+ rename，失败清理 tmp。
/// 模式与 config/settings/snapshot 的 JSON 原子写一致。
pub fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "download".into());
    let tmp = dir.join(format!(
        "{}.{}.{}.tmp",
        file_name,
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&tmp, bytes)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

// ---- 自动检测节流（纯函数，epoch ms 入参） ---------------------------------

/// 周期检测判定（CLI 启动钩子用）：开关开启且距上次检测 ≥24h（从未
/// 检测视为应检）。
pub fn should_check(enabled: bool, last_check_ms: Option<u64>, now_ms: u64) -> bool {
    should_check_within(enabled, last_check_ms, now_ms, DAY_MS)
}

/// 泛化节流判定：开关开启且距上次检测 ≥`interval_ms`（从未检测视为
/// 应检；时钟回退 saturating 到 0，不 panic）。GUI 轮询调度以
/// `POLL_INTERVAL_MS` 为间隔调用。`interval_ms` 传 0 时恒为 true
/// （每次判定都检测），调用方应传非零间隔。
pub fn should_check_within(
    enabled: bool,
    last_check_ms: Option<u64>,
    now_ms: u64,
    interval_ms: u64,
) -> bool {
    enabled && last_check_ms.is_none_or(|t| now_ms.saturating_sub(t) >= interval_ms)
}

// ---- 测试 -----------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::testing::MockHttp;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct RecordingProgress(Mutex<Vec<DownloadProgress>>);

    impl DownloadProgressReporter for RecordingProgress {
        fn report(&self, progress: DownloadProgress) {
            self.0.lock().unwrap().push(progress);
        }
    }

    struct LegacyDownloader;

    #[async_trait]
    impl AssetDownloader for LegacyDownloader {
        async fn download(&self, _url: &str) -> Result<Vec<u8>, HttpError> {
            Ok(vec![1, 2, 3, 4])
        }
    }

    // ---- 版本比较 ----

    /// 契约：架构标签落在已发布资产命名集合内；未支持目标显式
    /// unknown 而非 panic（跨平台库约束下不应编译失败）。
    #[test]
    fn arch_label_in_known_set() {
        assert!(["x64", "ARM64", "unknown"].contains(&arch_label()));
    }

    #[test]
    fn parse_version_accepts_common_forms() {
        assert_eq!(parse_version("0.1.0"), Some((0, 1, 0)));
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("V2.0.0"), Some((2, 0, 0)));
        assert_eq!(parse_version("1.2.3-rc.1"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2.3+build.7"), Some((1, 2, 3)));
        assert_eq!(parse_version(" 1.2.3 "), Some((1, 2, 3)));
        // 非法形态
        assert_eq!(parse_version("1.2"), None, "段数不足");
        assert_eq!(parse_version("1.2.3.4"), None, "段数过多");
        assert_eq!(parse_version("a.b.c"), None, "非数字");
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("latest"), None);
    }

    #[test]
    fn is_newer_compares_and_tolerates_bad_tags() {
        assert_eq!(is_newer("v0.2.0", "0.1.9"), Some(true));
        assert_eq!(is_newer("0.1.0", "0.1.0"), Some(false), "相同版本不算新");
        assert_eq!(is_newer("v0.1.9", "0.2.0"), Some(false));
        assert_eq!(
            is_newer("nightly", "0.1.0"),
            None,
            "远端 tag 不规范 → 不提示"
        );
        assert_eq!(is_newer("0.2.0", "dev"), None, "本地版本不规范 → 不提示");
    }

    // ---- check_update（MockHttp 路由 + 请求头契约） ----

    const RELEASE_JSON: &str = r#"{
        "tag_name": "v0.2.0",
        "html_url": "https://github.com/ONEGAYI/QuotaTray/releases/v0.2.0",
        "body": "修复若干问题",
        "assets": [
            {"name": "QuotaTray_0.2.0_x64.zip", "browser_download_url": "https://x/zip", "size": 1},
            {"name": "QuotaTray_0.2.0_x64-setup.exe", "browser_download_url": "https://x/setup", "size": 2},
            {"name": "QuotaTray_0.2.0_x64-portable.zip", "browser_download_url": "https://x/portable", "size": 4},
            {"name": "QuotaTray_0.2.0_arm64-preview.zip", "browser_download_url": "https://x/arm", "size": 6},
            {"name": "QuotaTray_0.2.0_arm64-preview-portable.zip", "browser_download_url": "https://x/arm-portable", "size": 5},
            {"name": "notes.txt", "browser_download_url": "https://x/txt", "size": 3}
        ]
    }"#;

    /// 测试选择器显式固定 x64（不用 AssetSelector::installed() 的本机
    /// 架构，防未来非 x64 CI runner 改变 mock 命中结果）。
    const X64_SETUP: AssetSelector = AssetSelector {
        arch: "x64",
        flavor: Flavor::SetupExe,
    };
    const X64_PORTABLE: AssetSelector = AssetSelector {
        arch: "x64",
        flavor: Flavor::PortableZip,
    };
    const ARM64_PORTABLE: AssetSelector = AssetSelector {
        arch: "ARM64",
        flavor: Flavor::PortableZip,
    };
    const ARM64_STANDALONE: AssetSelector = AssetSelector {
        arch: "ARM64",
        flavor: Flavor::StandaloneZip,
    };
    /// Android APK 选择器（arch 与 arch_label() 在 Android 目标的返回一致）。
    const ANDROID_APK: AssetSelector = AssetSelector {
        arch: "ARM64",
        flavor: Flavor::AndroidApk,
    };

    /// 契约：WoA 误匹配修复——同一 release 并存 WoA zip 与 Android APK
    /// 时，Android 选择器只命中 APK、WoA 安装态选择器只命中 WoA zip，
    /// 互不串扰（缺口调研 §3.1「放开即暴露」风险的锁定测试）。
    #[tokio::test]
    async fn android_selector_picks_apk_not_woa_zip() {
        let body = r#"{
            "tag_name": "v0.8.1",
            "html_url": "u",
            "assets": [
                {"name": "QuotaTray_0.8.1_arm64-preview.zip", "browser_download_url": "https://x/woa", "size": 1},
                {"name": "QuotaTray_0.8.1_arm64-preview-portable.zip", "browser_download_url": "https://x/woap", "size": 2},
                {"name": "QuotaTray_0.8.1_android-arm64.apk", "browser_download_url": "https://x/apk", "size": 3}
            ]
        }"#;
        let http = MockHttp::ok(body);
        match check_update(&http, "0.8.0", ANDROID_APK).await.unwrap() {
            UpdateStatus::Available { asset, .. } => assert_eq!(
                asset.expect("Android 应选中 APK").name,
                "QuotaTray_0.8.1_android-arm64.apk"
            ),
            other => panic!("应为 Available：{other:?}"),
        }
        // 反向对照：WoA 安装态同一 release 仍只认 WoA zip
        let http = MockHttp::ok(body);
        match check_update(&http, "0.8.0", ARM64_STANDALONE)
            .await
            .unwrap()
        {
            UpdateStatus::Available { asset, .. } => assert_eq!(
                asset.expect("WoA 安装态应选中 WoA zip").name,
                "QuotaTray_0.8.1_arm64-preview.zip"
            ),
            other => panic!("应为 Available：{other:?}"),
        }
    }

    /// 契约：分流判定纯函数——is_android 恒 APK（Android 无安装/便携
    /// 之分，arch/portable 均不影响）；非 Android 保持既有三段分流。
    /// for_runtime 以 cfg 包装本函数，CI 在任意宿主架构都能锁定行为。
    #[test]
    fn flavor_for_routes_android_independently() {
        for arch in ["ARM64", "x64", "unknown"] {
            for portable in [true, false] {
                assert_eq!(
                    flavor_for(arch, portable, true),
                    Flavor::AndroidApk,
                    "Android 不分架构与形态（arch={arch} portable={portable}）"
                );
            }
        }
        assert_eq!(flavor_for("x64", false, false), Flavor::SetupExe);
        assert_eq!(flavor_for("x64", true, false), Flavor::PortableZip);
        assert_eq!(flavor_for("ARM64", false, false), Flavor::StandaloneZip);
        assert_eq!(
            flavor_for("arm64", false, false),
            Flavor::StandaloneZip,
            "大小写归一与 for_runtime 一致"
        );
        assert_eq!(flavor_for("ARM64", true, false), Flavor::PortableZip);
        // APK 与 zip 同为手动更新语义（系统安装器/手动覆盖接管）
        assert!(Flavor::AndroidApk.requires_manual_update());
    }

    #[tokio::test]
    async fn check_update_finds_new_release_and_picks_setup_asset() {
        let http = MockHttp::ok(RELEASE_JSON);
        let status = check_update(&http, "0.1.0", X64_SETUP).await.unwrap();
        match status {
            UpdateStatus::Available {
                version,
                html_url,
                notes,
                asset,
            } => {
                assert_eq!(version, "0.2.0", "版本号去掉 v 前缀");
                assert_eq!(
                    html_url,
                    "https://github.com/ONEGAYI/QuotaTray/releases/v0.2.0"
                );
                assert_eq!(notes.as_deref(), Some("修复若干问题"));
                let asset = asset.expect("应选中 setup 安装包");
                assert_eq!(asset.name, "QuotaTray_0.2.0_x64-setup.exe");
                assert_eq!(asset.browser_download_url, "https://x/setup");
            }
            other => panic!("应为 Available：{other:?}"),
        }
    }

    /// 契约：同一 release 下，安装版选 setup.exe、便携版选 portable.zip、
    /// ARM64 普通版选 arm64-preview.zip、ARM64 便携版选
    /// arm64-preview-portable.zip——选择器分流互不串扰。
    #[tokio::test]
    async fn check_update_selector_routes_flavors_and_arches() {
        let pick = |selector: AssetSelector| {
            let http = MockHttp::ok(RELEASE_JSON);
            async move {
                match check_update(&http, "0.1.0", selector).await.unwrap() {
                    UpdateStatus::Available { asset, .. } => asset.map(|a| a.name),
                    other => panic!("应为 Available：{other:?}"),
                }
            }
        };
        assert_eq!(
            pick(X64_PORTABLE).await,
            Some("QuotaTray_0.2.0_x64-portable.zip".into())
        );
        assert_eq!(
            pick(ARM64_STANDALONE).await,
            Some("QuotaTray_0.2.0_arm64-preview.zip".into())
        );
        assert_eq!(
            pick(ARM64_PORTABLE).await,
            Some("QuotaTray_0.2.0_arm64-preview-portable.zip".into())
        );
    }

    #[test]
    fn runtime_selector_routes_arch_and_distribution() {
        let x64_installed = AssetSelector::for_runtime("x64", false);
        assert_eq!(x64_installed.flavor, Flavor::SetupExe);
        assert!(!x64_installed.requires_manual_update());

        let arm64_installed = AssetSelector::for_runtime("ARM64", false);
        assert_eq!(arm64_installed.flavor, Flavor::StandaloneZip);
        assert!(arm64_installed.requires_manual_update());

        for arch in ["x64", "ARM64"] {
            let portable = AssetSelector::for_runtime(arch, true);
            assert_eq!(portable.flavor, Flavor::PortableZip);
            assert!(portable.requires_manual_update());
        }
    }

    #[tokio::test]
    async fn check_update_sends_required_headers() {
        let http = MockHttp::ok(RELEASE_JSON);
        check_update(&http, "0.1.0", X64_SETUP).await.unwrap();
        let reqs = http.captured_requests();
        assert_eq!(reqs.len(), 1);
        let req = &reqs[0];
        assert!(
            req.url
                .contains(&format!("repos/{GITHUB_REPO}/releases/latest")),
            "URL 应指向本仓库 latest：{}",
            req.url
        );
        let header = |name: &str| {
            req.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(
            header("User-Agent"),
            Some(format!("QuotaTray/{VERSION}").as_str()),
            "GitHub API 必需 UA"
        );
        assert_eq!(header("Accept"), Some("application/vnd.github+json"));
        assert!(
            !format!("{req:?}").contains("github_pat_"),
            "本请求不含凭据，Debug 应原样（回归占位）"
        );
    }

    #[tokio::test]
    async fn check_update_404_means_no_release() {
        let status = check_update(&MockHttp::status(404), "0.1.0", X64_SETUP)
            .await
            .unwrap();
        assert_eq!(
            status,
            UpdateStatus::NoRelease,
            "当前仓库无 release 的实际状态"
        );
    }

    #[tokio::test]
    async fn check_update_same_or_bad_tag_is_up_to_date() {
        let http = MockHttp::ok(r#"{"tag_name":"v0.1.0","assets":[]}"#);
        assert_eq!(
            check_update(&http, "0.1.0", X64_SETUP).await.unwrap(),
            UpdateStatus::UpToDate
        );
        // tag 不规范：宁可不提示
        let http = MockHttp::ok(r#"{"tag_name":"latest-hotfix","assets":[]}"#);
        assert_eq!(
            check_update(&http, "0.1.0", X64_SETUP).await.unwrap(),
            UpdateStatus::UpToDate
        );
    }

    #[tokio::test]
    async fn check_update_network_error_propagates_as_transient() {
        let err = check_update(&MockHttp::fail(), "0.1.0", X64_SETUP)
            .await
            .unwrap_err();
        assert!(err.is_transient(), "网络错误应归瞬时：{err}");
    }

    /// 契约：限流 403 等状态异常——主文案保持 "网络错误：HTTP {status}"
    /// （与历史行为一致），响应体 message 结构化为 detail；完整文案走
    /// full_message。场景来源：代理共享出口 IP 被 GitHub 未认证限流。
    #[tokio::test]
    async fn check_update_status_error_keeps_short_text_and_carries_detail() {
        let http = MockHttp::status_body(
            403,
            r#"{"message":"API rate limit exceeded for 103.190.179.2. (But here's the good news: Authenticated requests get a higher rate limit.)","documentation_url":"https://docs.github.com"}"#,
        );
        let err = check_update(&http, "0.1.0", X64_SETUP).await.unwrap_err();
        let UpdateError::HttpStatus {
            status_text,
            detail,
        } = &err
        else {
            panic!("非 200/404 应为 HttpStatus 变体：{err:?}");
        };
        assert_eq!(status_text, "HTTP 403");
        assert!(
            detail
                .as_deref()
                .unwrap_or_default()
                .contains("API rate limit exceeded"),
            "detail 应透出限流原因：{detail:?}"
        );
        // 主文案与历史 Display 完全一致——卡片主文字不因详情加入而变长
        assert_eq!(err.to_string(), "网络错误：HTTP 403");
        assert!(
            err.full_message()
                .starts_with("网络错误：HTTP 403（API rate limit exceeded"),
            "完整文案括号追加详情：{}",
            err.full_message()
        );
        assert!(err.is_transient(), "限流类状态异常归瞬时（可静默重试）");
    }

    /// 契约：非 JSON / 空 message 的错误响应体 → detail None，
    /// 主文案与完整文案一致（无可追加的详情）。
    #[tokio::test]
    async fn check_update_status_error_without_message_falls_back() {
        for body in ["", "<html>blocked</html>", r#"{"message":"  "}"#] {
            let err = check_update(&MockHttp::status_body(403, body), "0.1.0", X64_SETUP)
                .await
                .unwrap_err();
            let UpdateError::HttpStatus { detail, .. } = &err else {
                panic!("应仍为 HttpStatus 变体：{err:?}");
            };
            assert_eq!(detail, &None, "body={body:?} 不应解析出 detail");
            assert_eq!(err.full_message(), err.to_string());
        }
    }

    /// 契约：detail 超长截断（200 字符 + 省略号），防异常响应刷屏。
    #[test]
    fn extract_error_message_truncates_long_text() {
        let long = "x".repeat(500);
        let detail = extract_error_message(&format!(r#"{{"message":"{long}"}}"#))
            .expect("长 message 应被提取（截断后）");
        assert!(detail.chars().count() <= 201, "截断到 200 字符加省略号");
        assert!(detail.ends_with('…'));
        // 恰好不超长时不加省略号
        let exact = "y".repeat(200);
        let detail = extract_error_message(&format!(r#"{{"message":"{exact}"}}"#)).unwrap();
        assert_eq!(detail, exact);
        assert!(!detail.ends_with('…'));
    }

    /// 契约：多字节字符（中文）截断不 panic 且不出半截字符。
    #[test]
    fn extract_error_message_truncates_on_char_boundary() {
        let long = "错".repeat(300);
        let detail = extract_error_message(&format!(r#"{{"message":"{long}"}}"#)).unwrap();
        let chars: Vec<char> = detail.chars().collect();
        assert!(chars.len() <= 201);
        assert!(chars.iter().all(|c| *c != '\u{FFFD}'), "不得出现替换字符");
    }

    #[tokio::test]
    async fn check_update_bad_json_is_deterministic_parse_error() {
        let err = check_update(&MockHttp::ok("not json"), "0.1.0", X64_SETUP)
            .await
            .unwrap_err();
        assert!(!err.is_transient(), "解析失败是确定性错误：{err}");
        assert!(matches!(err, UpdateError::Parse(_)));
    }

    // ---- check_update_with_fallback（双通道：直连优先，代理兜底） ----

    /// 契约：直连成功（含已最新/无 release）即用直连结果，代理通道
    /// 零请求——并行或抢先发代理请求会必然消耗代理共享额度，违背
    /// 双通道目的。
    #[tokio::test]
    async fn fallback_direct_success_skips_proxied_channel() {
        let direct = MockHttp::ok(r#"{"tag_name":"v0.1.0","assets":[]}"#); // UpToDate
        let proxied = MockHttp::status(403);
        let (status, channel) =
            check_update_with_fallback(&direct, Some(&proxied), "0.1.0", X64_SETUP)
                .await
                .unwrap();
        assert_eq!(status, UpdateStatus::UpToDate);
        assert_eq!(channel, UpdateChannel::Direct);
        assert!(
            proxied.captured_requests().is_empty(),
            "直连成功不得发出代理请求"
        );

        // 404（无 release）同为直连 Ok，同样短路代理通道
        let direct = MockHttp::status(404);
        let proxied = MockHttp::status(403);
        let (status, channel) =
            check_update_with_fallback(&direct, Some(&proxied), "0.1.0", X64_SETUP)
                .await
                .unwrap();
        assert_eq!(status, UpdateStatus::NoRelease);
        assert_eq!(channel, UpdateChannel::Direct);
        assert!(proxied.captured_requests().is_empty());
    }

    /// 契约：直连失败的四种形态（网络错 / 限流 403 / 200 + 烂 JSON /
    /// 超时——劫持与不可达场景）都触发代理重试，且以代理结果为最终结果。
    #[tokio::test]
    async fn fallback_direct_errors_retry_via_proxy() {
        for direct in [
            MockHttp::fail(),
            MockHttp::status(403),
            MockHttp::ok("not json"),
            MockHttp::seq_of(&[crate::provider::testing::MockResp::Timeout]),
        ] {
            let proxied = MockHttp::ok(RELEASE_JSON);
            let (status, channel) =
                check_update_with_fallback(&direct, Some(&proxied), "0.1.0", X64_SETUP)
                    .await
                    .unwrap_or_else(|e| panic!("代理成功应胜出：{e}"));
            assert_eq!(channel, UpdateChannel::Proxied);
            assert!(
                matches!(status, UpdateStatus::Available { version, .. } if version == "0.2.0"),
                "应采用代理通道的 Available 结果"
            );
        }
    }

    /// 契约：未配置代理时直连错误即最终错误（单通道现状不变）。
    #[tokio::test]
    async fn fallback_without_proxy_reports_direct_error() {
        let err = check_update_with_fallback(&MockHttp::fail(), None, "0.1.0", X64_SETUP)
            .await
            .unwrap_err();
        assert!(matches!(err, UpdateError::Http(HttpError::Network(_))));
        assert!(err.is_transient());
    }

    /// 契约：双失败时以**代理通道**错误为最终结果（最后一次尝试）。
    #[tokio::test]
    async fn fallback_both_fail_reports_proxied_error() {
        let proxied = MockHttp::status(500);
        let err = check_update_with_fallback(&MockHttp::fail(), Some(&proxied), "0.1.0", X64_SETUP)
            .await
            .unwrap_err();
        let UpdateError::HttpStatus { status_text, .. } = &err else {
            panic!("应透传代理通道错误：{err:?}");
        };
        assert_eq!(status_text, "HTTP 500");
    }

    /// 契约：构造器按代理配置分流——None 单通道默认构造；Some 双通道
    /// 真直连 + 显式代理；非法代理 URL 整体 Err（不静默回退直连）。
    #[test]
    fn build_dual_http_clients_branches_on_proxy() {
        let clients = build_dual_http_clients(Duration::from_secs(5), None).unwrap();
        assert!(clients.proxied.is_none(), "未配置代理应只有直连通道");

        let clients =
            build_dual_http_clients(Duration::from_secs(5), Some("http://127.0.0.1:7897")).unwrap();
        assert!(clients.proxied.is_some(), "配置代理应有代理通道");

        assert!(
            build_dual_http_clients(Duration::from_secs(5), Some("not a url")).is_err(),
            "非法代理 URL 应整体 Err"
        );
    }

    /// 契约：pick_asset 按期望名完整相等匹配——与顺序无关，相似名
    /// （跨架构/跨形态/子串包含）一律不命中，无任何回退。
    #[test]
    fn pick_asset_matches_exactly_without_fallback() {
        let mk = |name: &str| ReleaseAsset {
            name: name.into(),
            browser_download_url: format!("https://x/{name}"),
            size: 1,
        };
        let expected = "QuotaTray_0.2.0_x64-portable.zip";
        // 顺序无关命中
        let assets = vec![
            mk("QuotaTray_0.2.0_arm64-preview-portable.zip"),
            mk("QuotaTray_0.2.0_x64-setup.exe"),
            mk(expected),
        ];
        assert_eq!(pick_asset(&assets, expected).unwrap().name, expected);
        // 相似名不回退：仅有安装包/其他架构时返回 None
        let assets = vec![
            mk("QuotaTray_0.2.0_x64-setup.exe"),
            mk("QuotaTray_0.2.0_x64-portable.zip.bak"),
            mk("prefix-QuotaTray_0.2.0_x64-portable.zip"),
        ];
        assert_eq!(pick_asset(&assets, expected), None, "绝不跨形态/名称回退");
        assert_eq!(pick_asset(&[], expected), None);
        // 大小写敏感：GitHub 资产名由本项目的打包格式固定，大小写变体
        // 视为异常上传——不命中、端侧引导发布页
        let assets = vec![mk("QUOTATRAY_0.2.0_X64-PORTABLE.ZIP")];
        assert_eq!(
            pick_asset(&assets, expected),
            None,
            "大写变体不命中（精确匹配含大小写）"
        );
    }

    /// 契约：期望资产名拼装——x64 直名，ARM64 带 preview 段
    /// （WoA 验收通过前 Preview 口径，见 AGENTS.md 发布惯例）。
    #[test]
    fn expected_asset_name_naming_contract() {
        assert_eq!(
            expected_asset_name("0.7.0", "x64", Flavor::SetupExe),
            "QuotaTray_0.7.0_x64-setup.exe"
        );
        assert_eq!(
            expected_asset_name("0.7.0", "x64", Flavor::PortableZip),
            "QuotaTray_0.7.0_x64-portable.zip"
        );
        assert_eq!(
            expected_asset_name("0.7.0", "ARM64", Flavor::StandaloneZip),
            "QuotaTray_0.7.0_arm64-preview.zip"
        );
        assert_eq!(
            expected_asset_name("0.7.0", "ARM64", Flavor::PortableZip),
            "QuotaTray_0.7.0_arm64-preview-portable.zip"
        );
        // 架构标签大小写归一（arch_label 返回 "ARM64" 大写）
        assert_eq!(
            expected_asset_name("0.7.0", "arm64", Flavor::PortableZip),
            "QuotaTray_0.7.0_arm64-preview-portable.zip"
        );
        // 版本不做归一化（v 前缀裁剪是 check_update 对 release tag 的
        // 职责，公共纯函数原样透传）——带前缀的名字永不匹配真实资产
        assert_eq!(
            expected_asset_name("v0.7.0", "x64", Flavor::SetupExe),
            "QuotaTray_v0.7.0_x64-setup.exe"
        );
        // 未支持架构不加 preview 段：拼出的名字不在发布矩阵中、永不
        // 命中 → 端侧引导去发布页（不给假下载入口）
        assert_eq!(
            expected_asset_name("0.7.0", "unknown", Flavor::SetupExe),
            "QuotaTray_0.7.0_unknown-setup.exe"
        );
        // Android APK：段名固定 android-arm64、无 preview 段，与
        // android-release.yml 命名逐字一致；arch 参数不参与拼装
        // （Android 的 arch_label() 返回 "ARM64"，参与拼装会误撞 WoA）
        assert_eq!(
            expected_asset_name("0.8.1", "ARM64", Flavor::AndroidApk),
            "QuotaTray_0.8.1_android-arm64.apk"
        );
    }

    /// 契约：文件名反向解析——三 flavor × 双 arch 段命中，与正向拼装
    /// 互为镜像；形态不合契约（前缀/arch 段/后缀/路径分隔符/大小写）
    /// 一律 None，清理只作用于本命名空间。
    #[test]
    fn parse_asset_filename_roundtrip_and_rejects_unknown_forms() {
        // 正反互为镜像：拼装结果可完整还原 (version, flavor)
        for (version, arch, flavor) in [
            ("0.8.0", "x64", Flavor::SetupExe),
            ("0.8.0", "x64", Flavor::StandaloneZip),
            ("0.8.0", "x64", Flavor::PortableZip),
            ("0.8.0", "ARM64", Flavor::StandaloneZip),
            ("0.8.0", "ARM64", Flavor::PortableZip),
            ("0.8.1", "ARM64", Flavor::AndroidApk),
        ] {
            let name = expected_asset_name(version, arch, flavor);
            assert_eq!(
                parse_asset_filename(&name),
                Some((version.to_string(), flavor)),
                "镜像解析失败：{name}"
            );
        }
        // 形态不合契约
        for bad in [
            "setup.exe",
            "QuotaTray_0.8.0-setup.exe",         // 缺 arch 段
            "QuotaTray_0.8.0_arm64-setup.exe",   // arm64 必须带 preview 段
            "QuotaTray_0.8.0_Unknown-setup.exe", // 非契约 arch 段
            "quotatray_0.8.0_x64-setup.exe",     // 前缀大小写
            "QUOTATRAY_0.8.0_X64-SETUP.EXE",     // 整体大小写变体
            "QuotaTray_0.8.0_x64-setup.exe.bak", // 后缀不完整
            "QuotaTray_0.8.0_x64.rar",           // 非发布后缀
            // android-arm64 段只配 .apk：zip/exe 后缀配该段不合契约
            "QuotaTray_0.8.0_android-arm64.zip",
            "QuotaTray_0.8.0_android-arm64-setup.exe",
            // arm64-preview 段只配 zip 系（ARM64 从不发布 NSIS）
            "QuotaTray_0.8.0_arm64-preview-setup.exe",
            "notes.txt",
            "dir/QuotaTray_0.8.0_x64-setup.exe", // 含路径分隔符
            "..\\QuotaTray_0.8.0_x64-setup.exe",
        ] {
            assert_eq!(parse_asset_filename(bad), None, "{bad} 不应命中");
        }
    }

    /// 契约：惰性清理陈旧判定——契约内文件按版本比较（不严格新于当前
    /// 即陈旧，含版本不可比较），契约外文件不动。
    #[test]
    fn is_stale_installer_version_gating() {
        let cur = "0.7.0";
        assert!(
            is_stale_installer("QuotaTray_0.7.0_x64-setup.exe", cur),
            "同版本 → 删"
        );
        assert!(
            is_stale_installer("QuotaTray_0.6.1_x64-setup.exe", cur),
            "旧版本 → 删"
        );
        assert!(
            !is_stale_installer("QuotaTray_0.8.0_x64-setup.exe", cur),
            "新版本（稍后安装/安装失败保留）→ 留"
        );
        assert!(
            !is_stale_installer("QuotaTray_0.8.0_arm64-preview-portable.zip", cur),
            "新版本便携包同样保留"
        );
        assert!(
            !is_stale_installer("QuotaTray_0.8.1_android-arm64.apk", cur),
            "新版本 APK 同样保留（命名契约内参与版本比较）"
        );
        assert!(
            is_stale_installer("QuotaTray_0.6.9_android-arm64.apk", cur),
            "旧版本 APK → 删"
        );
        // 形态契约内但版本不可比较：无法证明更新 → 视为陈旧
        // （不可能来自真实下载流——release tag 不可比较时不会产生 available）
        assert!(is_stale_installer("QuotaTray_dev_x64-setup.exe", cur));
        // 契约外文件不动（用户自放杂项）
        assert!(!is_stale_installer("payload.zip", cur));
        assert!(!is_stale_installer("setup.exe", cur));
        // 当前版本本身不可比较：所有可解析文件均视为陈旧（极端场景，
        // 开发构建下的保守行为——Temp 清理语义允许）
        assert!(is_stale_installer("QuotaTray_0.8.0_x64-setup.exe", "dev"));
    }

    #[tokio::test]
    async fn progress_api_keeps_legacy_downloaders_compatible() {
        let reporter = RecordingProgress::default();
        let bytes = LegacyDownloader
            .download_with_progress("https://x/setup.exe", &reporter)
            .await
            .unwrap();
        assert_eq!(bytes, vec![1, 2, 3, 4]);
        assert_eq!(
            reporter.0.lock().unwrap().as_slice(),
            &[DownloadProgress {
                downloaded_bytes: 4,
                total_bytes: Some(4),
                bytes_per_second: 0,
            }],
            "旧实现无需改签名，也应至少收到完成态"
        );
    }

    #[tokio::test]
    async fn reqwest_downloader_reports_initial_and_completed_progress() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nDATA")
                .unwrap();
        });

        let reporter = RecordingProgress::default();
        let bytes = ReqwestAssetDownloader::new()
            .download_with_progress(&format!("http://{addr}/setup.exe"), &reporter)
            .await
            .unwrap();
        server.join().unwrap();

        assert_eq!(bytes, b"DATA");
        let reports = reporter.0.lock().unwrap();
        assert_eq!(
            reports.first(),
            Some(&DownloadProgress {
                downloaded_bytes: 0,
                total_bytes: Some(4),
                bytes_per_second: 0,
            })
        );
        assert_eq!(reports.last().unwrap().downloaded_bytes, 4);
        assert_eq!(reports.last().unwrap().total_bytes, Some(4));
    }

    #[test]
    fn speed_uses_elapsed_time_and_handles_zero_duration() {
        assert_eq!(
            calculate_bytes_per_second(1_500, Duration::from_millis(500)),
            3_000
        );
        assert_eq!(calculate_bytes_per_second(1_500, Duration::ZERO), 0);
    }

    // ---- 代理构造 ----

    #[test]
    fn proxy_url_of_maps_port_to_local_http_proxy() {
        assert_eq!(proxy_url_of(None), None, "未配置端口 → 不走代理");
        assert_eq!(
            proxy_url_of(Some(7897)),
            Some("http://127.0.0.1:7897".into())
        );
        assert_eq!(proxy_url_of(Some(1)), Some("http://127.0.0.1:1".into()));
        assert_eq!(
            proxy_url_of(Some(u16::MAX)),
            Some(format!("http://127.0.0.1:{}", u16::MAX))
        );
    }

    #[test]
    fn proxy_url_of_host_maps_host_and_port() {
        // 端口未配置 → 无论主机如何都不走代理（端口是代理的必要维度）
        assert_eq!(proxy_url_of_host(None, None), None);
        assert_eq!(proxy_url_of_host(Some("192.168.1.5"), None), None);
        // 主机缺省/空白 → 回退 127.0.0.1（桌面「本机代理」既有行为不变）
        assert_eq!(
            proxy_url_of_host(None, Some(7897)),
            Some("http://127.0.0.1:7897".into())
        );
        assert_eq!(
            proxy_url_of_host(Some(""), Some(7897)),
            Some("http://127.0.0.1:7897".into())
        );
        assert_eq!(
            proxy_url_of_host(Some("   "), Some(7897)),
            Some("http://127.0.0.1:7897".into())
        );
        // 显式主机（Android 指向电脑等远程代理场景）原样参与拼接
        assert_eq!(
            proxy_url_of_host(Some("192.168.1.5"), Some(7897)),
            Some("http://192.168.1.5:7897".into())
        );
        assert_eq!(
            proxy_url_of_host(Some("proxy.lan"), Some(1)),
            Some("http://proxy.lan:1".into())
        );
    }

    #[test]
    fn try_with_proxy_builds_or_rejects_url() {
        assert!(
            ReqwestAssetDownloader::try_with_proxy(None).is_ok(),
            "None 等价于 new()"
        );
        assert!(
            ReqwestAssetDownloader::try_with_proxy(Some("http://127.0.0.1:7897")).is_ok(),
            "合法代理 URL 应构造成功"
        );
        assert!(
            ReqwestAssetDownloader::try_with_proxy(Some("not a url")).is_err(),
            "非法 URL（无 scheme）应返回 Err 而非静默回退"
        );
    }

    // ---- 节流 ----

    #[test]
    fn should_check_gating() {
        let now = 1_000_000_000_000u64;
        assert!(should_check(true, None, now), "从未检测 → 应检");
        assert!(!should_check(false, None, now), "开关关闭 → 不检");
        assert!(
            !should_check(true, Some(now - DAY_MS + 1), now),
            "不足 24h → 不检"
        );
        assert!(should_check(true, Some(now - DAY_MS), now), "恰 24h → 应检");
    }

    #[test]
    fn should_check_within_gating() {
        let now = 1_000_000_000_000u64;
        let interval = POLL_INTERVAL_MS;
        assert!(
            should_check_within(true, None, now, interval),
            "从未检测 → 应检"
        );
        assert!(
            !should_check_within(false, None, now, interval),
            "开关关闭 → 不检"
        );
        assert!(
            !should_check_within(true, Some(now - interval + 1), now, interval),
            "差 1ms 到间隔 → 不检"
        );
        assert!(
            should_check_within(true, Some(now - interval), now, interval),
            "恰达间隔 → 应检"
        );
        assert!(
            !should_check_within(true, Some(now + 60_000), now, interval),
            "时钟回退 → saturating 到 0，不 panic、不检"
        );
    }

    /// `should_check` 是 `should_check_within` 的 24h 特例（CLI 启动钩子依赖）。
    #[test]
    fn should_check_is_daily_specialization() {
        let now = 1_000_000_000_000u64;
        for last in [
            None,
            Some(now - 1),
            Some(now - DAY_MS),
            Some(now - DAY_MS + 1),
        ] {
            assert_eq!(
                should_check(true, last, now),
                should_check_within(true, last, now, DAY_MS),
                "last={last:?} 时两判定应一致"
            );
        }
    }

    /// 轮询间隔常量本身也是契约：GUI 调度直接引用它，防止无意改动。
    #[test]
    fn poll_interval_is_five_minutes() {
        assert_eq!(POLL_INTERVAL_MS, 5 * 60 * 1000);
    }

    // ---- 落盘 ----

    #[test]
    fn write_atomic_bytes_roundtrip_and_no_tmp_left() {
        let dir = std::env::temp_dir().join(format!("qt-update-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("setup.exe");
        let payload = vec![0x4d_u8, 0x5a, 0x00, 0xff, 0x01];
        write_atomic_bytes(&path, &payload).unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            payload,
            "二进制原样（含 0x00）"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "tmp"))
            .collect();
        assert!(leftovers.is_empty(), "不留 tmp 残留");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Downloader trait 的对象安全性与 Arc 共享（编译期契约）。
    #[test]
    fn downloader_is_object_safe() {
        let _d: Arc<dyn AssetDownloader> = Arc::new(ReqwestAssetDownloader::new());
    }

    // ---- ETag 持久化缓存、条件检测与 401 自动回退匿名 ----

    enum HeaderMockResp {
        Ok {
            status: u16,
            body: String,
            headers: Vec<(String, String)>,
        },
        NetworkFail,
    }

    fn rejected_github_token() -> HeaderMockResp {
        HeaderMockResp::Ok {
            status: 401,
            body: r#"{"message":"Bad credentials"}"#.into(),
            headers: vec![],
        }
    }

    struct HeaderMockHttp {
        queue: Mutex<Vec<HeaderMockResp>>,
        captured: Mutex<Vec<HttpRequest>>,
    }

    impl HeaderMockHttp {
        fn new(responses: Vec<HeaderMockResp>) -> Self {
            Self {
                queue: Mutex::new(responses),
                captured: Mutex::new(Vec::new()),
            }
        }

        fn captured_requests(&self) -> Vec<HttpRequest> {
            self.captured.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl HttpClient for HeaderMockHttp {
        async fn execute(&self, req: HttpRequest) -> Result<crate::http::HttpResponse, HttpError> {
            self.execute_with_headers(req).await.map(|r| r.response)
        }

        async fn execute_with_headers(
            &self,
            req: HttpRequest,
        ) -> Result<crate::http::HttpResponseWithHeaders, HttpError> {
            self.captured.lock().unwrap().push(req);
            let mut q = self.queue.lock().unwrap();
            let item = if q.is_empty() {
                HeaderMockResp::NetworkFail
            } else {
                q.remove(0)
            };
            match item {
                HeaderMockResp::NetworkFail => Err(HttpError::Network("mock fail".into())),
                HeaderMockResp::Ok {
                    status,
                    body,
                    headers,
                } => Ok(crate::http::HttpResponseWithHeaders {
                    response: crate::http::HttpResponse {
                        status,
                        raw: body.as_bytes().to_vec(),
                        body,
                    },
                    headers,
                }),
            }
        }
    }

    #[test]
    fn etag_cache_persists_roundtrips_and_recomputes_across_versions_and_arches() {
        let dir = crate::provider::testing::TempHome::with_files(&[]);
        assert_eq!(load_update_etag_cache(dir.path()), None);
        clear_update_etag_cache(dir.path()).unwrap();

        let cache = UpdateEtagCache {
            etag: "W/\"rel-0.2.0\"".into(),
            tag_name: "v0.2.0".into(),
            html_url: "https://github.com/ONEGAYI/QuotaTray/releases/v0.2.0".into(),
            notes: Some("更新说明".into()),
            assets: vec![
                ReleaseAsset {
                    name: "QuotaTray_0.2.0_x64-setup.exe".into(),
                    browser_download_url: "https://x/setup".into(),
                    size: 10,
                },
                ReleaseAsset {
                    name: "QuotaTray_0.2.0_arm64-preview-portable.zip".into(),
                    browser_download_url: "https://x/arm-portable".into(),
                    size: 20,
                },
            ],
        };
        save_update_etag_cache(dir.path(), &cache).unwrap();
        let loaded = load_update_etag_cache(dir.path()).expect("应加载持久化缓存");
        assert_eq!(loaded, cache);

        // 旧版本计算为 Available 并选中对应架构资产
        match loaded.to_status("0.1.0", X64_SETUP) {
            UpdateStatus::Available { version, asset, .. } => {
                assert_eq!(version, "0.2.0");
                assert_eq!(asset.unwrap().name, "QuotaTray_0.2.0_x64-setup.exe");
            }
            other => panic!("旧版应为 Available：{other:?}"),
        }
        // 换架构选择器（跨端共享同一缓存）按目标架构重选
        match loaded.to_status("0.1.0", ARM64_PORTABLE) {
            UpdateStatus::Available { asset, .. } => {
                assert_eq!(
                    asset.unwrap().name,
                    "QuotaTray_0.2.0_arm64-preview-portable.zip"
                );
            }
            other => panic!("ARM64 便携版应为 Available：{other:?}"),
        }
        // 应用升级到 0.2.0 后，同一份缓存命中 304 必须算作 UpToDate（绝不误报）
        assert_eq!(loaded.to_status("0.2.0", X64_SETUP), UpdateStatus::UpToDate);

        // 损坏 JSON 自动降级 None
        std::fs::write(update_cache_path(dir.path()), "{broken json").unwrap();
        assert_eq!(load_update_etag_cache(dir.path()), None);

        clear_update_etag_cache(dir.path()).unwrap();
        clear_update_etag_cache(dir.path()).unwrap();
    }

    #[tokio::test]
    async fn check_update_with_options_uses_etag_and_reuses_persisted_cache_on_304() {
        let dir = crate::provider::testing::TempHome::with_files(&[]);
        let direct = HeaderMockHttp::new(vec![
            HeaderMockResp::Ok {
                status: 200,
                body: RELEASE_JSON.into(),
                headers: vec![("ETag".into(), "\"etag-v020\"".into())],
            },
            HeaderMockResp::Ok {
                status: 304,
                body: String::new(),
                headers: vec![], // 304 响应不回传 ETag 时沿用入参 if_none_match
            },
        ]);

        // 第一次请求：200 返回 Fresh + ETag + release_cache
        let token = "gho_validTokenForUpdateCheck1234";
        let report1 = check_update_with_options(
            &direct,
            None,
            "0.1.0",
            X64_SETUP,
            CheckUpdateOptions {
                auth_token: Some(token),
                if_none_match: None,
            },
        )
        .await;
        assert!(!report1.auth_invalidated);
        let outcome1 = report1.result.unwrap();
        assert!(!outcome1.auth_invalidated);
        assert_eq!(outcome1.channel, UpdateChannel::Direct);
        assert_eq!(outcome1.etag.as_deref(), Some("\"etag-v020\""));
        assert!(matches!(
            outcome1.status,
            ConditionalUpdateStatus::Fresh(UpdateStatus::Available { ref version, .. }) if version == "0.2.0"
        ));
        let cache = outcome1.release_cache.expect("200 带 ETag 应产出缓存");
        save_update_etag_cache(dir.path(), &cache).unwrap();

        // 模拟重启后从磁盘加载缓存并带 If-None-Match 发起第二次检测
        let reloaded = load_update_etag_cache(dir.path()).unwrap();
        let report2 = check_update_with_options(
            &direct,
            None,
            "0.2.0",
            X64_SETUP,
            CheckUpdateOptions {
                auth_token: Some(token),
                if_none_match: Some(&reloaded.etag),
            },
        )
        .await;
        assert!(!report2.auth_invalidated);
        let outcome2 = report2.result.unwrap();
        assert_eq!(outcome2.status, ConditionalUpdateStatus::NotModified);
        assert_eq!(outcome2.etag.as_deref(), Some("\"etag-v020\""));
        assert_eq!(outcome2.release_cache, None);
        // 用重启后加载的缓存按新版本 0.2.0 重算 → UpToDate
        assert_eq!(
            reloaded.to_status("0.2.0", X64_SETUP),
            UpdateStatus::UpToDate
        );

        let reqs = direct.captured_requests();
        assert_eq!(reqs.len(), 2);
        fn find_hdr<'a>(req: &'a HttpRequest, name: &str) -> Option<&'a str> {
            req.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
        assert_eq!(
            find_hdr(&reqs[0], "Authorization"),
            Some(format!("Bearer {token}").as_str())
        );
        assert_eq!(find_hdr(&reqs[0], "If-None-Match"), None);
        assert_eq!(find_hdr(&reqs[1], "If-None-Match"), Some("\"etag-v020\""));
        assert!(
            !format!(
                "{:?}",
                CheckUpdateOptions {
                    auth_token: Some(token),
                    if_none_match: Some("\"etag-v020\"")
                }
            )
            .contains(token),
            "CheckUpdateOptions Debug 不得泄露 token"
        );
    }

    #[tokio::test]
    async fn confirmed_401_falls_back_to_anonymous_and_preserves_etag() {
        let token = "gho_revokedToken9999999999";
        let direct = HeaderMockHttp::new(vec![
            rejected_github_token(),
            HeaderMockResp::Ok {
                status: 304,
                body: String::new(),
                headers: vec![("ETag".into(), "\"etag-v020\"".into())],
            },
            rejected_github_token(),
        ]);
        let proxied = HeaderMockHttp::new(vec![HeaderMockResp::NetworkFail]);

        let report = check_update_with_options(
            &direct,
            Some(&proxied),
            "0.1.0",
            X64_SETUP,
            CheckUpdateOptions {
                auth_token: Some(token),
                if_none_match: Some("\"etag-v020\""),
            },
        )
        .await;
        assert!(
            report.auth_invalidated,
            "账户接口确认拒绝后才标记 auth_invalidated"
        );
        let outcome = report.result.unwrap();
        assert!(outcome.auth_invalidated);
        assert_eq!(outcome.status, ConditionalUpdateStatus::NotModified);
        assert_eq!(outcome.channel, UpdateChannel::Direct);
        assert!(
            proxied.captured_requests().is_empty(),
            "直连已经明确拒绝凭据，不应让代理覆盖这个结论"
        );

        let reqs = direct.captured_requests();
        assert_eq!(reqs.len(), 3);
        assert!(
            reqs[0]
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("Authorization"))
        );
        assert!(
            !reqs[1]
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("Authorization")),
            "匿名回退请求不得携带 Authorization 头"
        );
        assert!(
            reqs[1]
                .headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("If-None-Match") && v == "\"etag-v020\""),
            "匿名回退应保留 If-None-Match"
        );
        assert_eq!(reqs[2].url, "https://api.github.com/user");
        assert!(reqs[2].headers.iter().any(
            |(k, v)| k.eq_ignore_ascii_case("Authorization") && v == &format!("Bearer {token}")
        ));
        assert!(
            reqs[2]
                .headers
                .iter()
                .all(|(k, _)| !k.eq_ignore_ascii_case("If-None-Match"))
        );
    }

    #[tokio::test]
    async fn confirmed_401_is_reported_even_when_anonymous_check_is_rate_limited() {
        let token = "gho_revokedTokenAndRateLimited1234";
        let direct = HeaderMockHttp::new(vec![
            rejected_github_token(),
            HeaderMockResp::Ok {
                status: 403,
                body: r#"{"message":"API rate limit exceeded for 1.2.3.4."}"#.into(),
                headers: vec![],
            },
            rejected_github_token(),
        ]);

        let report = check_update_with_options(
            &direct,
            None,
            "0.1.0",
            X64_SETUP,
            CheckUpdateOptions {
                auth_token: Some(token),
                if_none_match: None,
            },
        )
        .await;
        assert!(
            report.auth_invalidated,
            "即使匿名回退撞上 403 限流，调用方仍必须感知 auth_invalidated"
        );
        let err = report.result.unwrap_err();
        assert!(
            err.is_rate_limited(),
            "匿名回退的 403 限流应被识别：{err:?}"
        );
    }

    #[tokio::test]
    async fn proxy_401_falls_back_anonymously_and_checks_authorization_separately() {
        let token = "gho_proxyRevokedToken123456";
        for direct_recovered in [true, false] {
            let direct = HeaderMockHttp::new(vec![
                HeaderMockResp::NetworkFail,
                HeaderMockResp::NetworkFail,
                if direct_recovered {
                    HeaderMockResp::Ok {
                        status: 200,
                        body: r#"{"login":"octocat"}"#.into(),
                        headers: vec![],
                    }
                } else {
                    HeaderMockResp::NetworkFail
                },
            ]);
            let proxied = HeaderMockHttp::new(vec![
                rejected_github_token(),
                HeaderMockResp::Ok {
                    status: 200,
                    body: RELEASE_JSON.into(),
                    headers: vec![("ETag".into(), "\"etag-proxy\"".into())],
                },
                rejected_github_token(),
            ]);

            let report = check_update_with_options(
                &direct,
                Some(&proxied),
                "0.1.0",
                X64_SETUP,
                CheckUpdateOptions {
                    auth_token: Some(token),
                    if_none_match: None,
                },
            )
            .await;
            assert_eq!(report.auth_invalidated, !direct_recovered);
            let outcome = report.result.unwrap();
            assert_eq!(outcome.auth_invalidated, !direct_recovered);
            assert_eq!(outcome.channel, UpdateChannel::Proxied);
            assert_eq!(outcome.etag.as_deref(), Some("\"etag-proxy\""));

            let proxy_reqs = proxied.captured_requests();
            assert_eq!(proxy_reqs.len(), if direct_recovered { 2 } else { 3 });
            assert!(
                proxy_reqs[0]
                    .headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("Authorization"))
            );
            assert!(
                !proxy_reqs[1]
                    .headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("Authorization"))
            );
            if !direct_recovered {
                assert_eq!(proxy_reqs[2].url, "https://api.github.com/user");
            }
        }
    }

    #[tokio::test]
    async fn check_update_with_options_redacts_echoed_token_in_error_detail() {
        let token = "gho_echoedSecretToken987654321";
        let direct = HeaderMockHttp::new(vec![HeaderMockResp::Ok {
            status: 502,
            body: format!(r#"{{"message":"gateway error while using {token}"}}"#),
            headers: vec![],
        }]);
        let report = check_update_with_options(
            &direct,
            None,
            "0.1.0",
            X64_SETUP,
            CheckUpdateOptions {
                auth_token: Some(token),
                if_none_match: None,
            },
        )
        .await;
        let err = report.result.unwrap_err();
        assert!(
            !err.full_message().contains(token),
            "错误详情不得泄露 Bearer token：{}",
            err.full_message()
        );
    }

    #[test]
    fn update_error_is_rate_limited_detection() {
        let rl_403 = UpdateError::HttpStatus {
            status_text: "HTTP 403".into(),
            detail: Some("API rate limit exceeded for 1.2.3.4".into()),
        };
        assert!(rl_403.is_rate_limited());

        let secondary_403 = UpdateError::HttpStatus {
            status_text: "HTTP 403".into(),
            detail: Some("You have exceeded a secondary Rate Limit".into()),
        };
        assert!(secondary_403.is_rate_limited());

        let forbidden_other = UpdateError::HttpStatus {
            status_text: "HTTP 403".into(),
            detail: Some("Resource not accessible by integration".into()),
        };
        assert!(!forbidden_other.is_rate_limited());

        let forbidden_no_detail = UpdateError::HttpStatus {
            status_text: "HTTP 403".into(),
            detail: None,
        };
        assert!(!forbidden_no_detail.is_rate_limited());

        let too_many = UpdateError::HttpStatus {
            status_text: "HTTP 429".into(),
            detail: None,
        };
        assert!(too_many.is_rate_limited());

        let server_err = UpdateError::HttpStatus {
            status_text: "HTTP 500".into(),
            detail: Some("rate limit".into()),
        };
        assert!(!server_err.is_rate_limited());

        assert!(!UpdateError::Parse("rate limit".into()).is_rate_limited());
        assert!(!UpdateError::Http(HttpError::Timeout).is_rate_limited());
    }

    /// 安全契约：ReqwestAssetDownloader 下载二进制资产时绝不携带任何 Authorization 头。
    #[tokio::test]
    async fn reqwest_downloader_sends_no_authorization_header() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(String::new()));
        let captured_srv = Arc::clone(&captured);
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 2048];
            let n = stream.read(&mut request).unwrap_or(0);
            *captured_srv.lock().unwrap() = String::from_utf8_lossy(&request[..n]).into_owned();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nBIN")
                .unwrap();
        });

        let bytes = ReqwestAssetDownloader::new()
            .download(&format!("http://{addr}/asset.exe"))
            .await
            .unwrap();
        server.join().unwrap();
        assert_eq!(bytes, b"BIN");
        let raw_req = captured.lock().unwrap().to_ascii_lowercase();
        assert!(
            !raw_req.contains("authorization:"),
            "下载器绝不应携带 Authorization 头：{raw_req}"
        );
    }

    // ---- check_update_managed（托管编排：CAS 401 防竞态 + 缓存一致性） ----

    fn renewable_auth(root: &std::path::Path, vault: &Vault, expires_in: i64) {
        let record =
            crate::github_auth::save_github_auth(root, vault, "old_access", Some("octocat".into()))
                .unwrap();
        let mut json = serde_json::to_value(record).unwrap();
        let now = chrono::Utc::now().timestamp();
        json["renewal"] = serde_json::json!({
            "client_id":"app-at-login",
            "refresh_token_enc":vault.encrypt("test_refresh_value", "github-update-oauth-refresh").unwrap(),
            "expires_at":now + expires_in,
            "refresh_expires_at":now + 36000
        });
        std::fs::write(crate::github_auth::github_auth_path(root), json.to_string()).unwrap();
    }

    fn github_ok(body: &str) -> HeaderMockResp {
        HeaderMockResp::Ok {
            status: 200,
            body: body.into(),
            headers: vec![],
        }
    }

    const ROTATED: &str = r#"{"access_token":"rotated_access","refresh_token":"rotated_refresh","expires_in":28800,"refresh_token_expires_in":15897600}"#;

    #[tokio::test]
    async fn renewal_rotates_both_tokens_before_release_and_reuses_them_after_restart() {
        use crate::github_auth::*;
        for expires_in in [-1, 60] {
            let dir = crate::provider::testing::TempHome::with_files(&[]);
            let vault = Vault::open(&crate::vault::InMemoryStore::new()).unwrap();
            renewable_auth(dir.path(), &vault, expires_in);
            let http = HeaderMockHttp::new(vec![
                github_ok(ROTATED),
                github_ok(RELEASE_JSON),
                github_ok(RELEASE_JSON),
            ]);
            for _ in 0..2 {
                let report =
                    check_update_managed(dir.path(), Some(&vault), &http, None, "0.1.0", X64_SETUP)
                        .await;
                assert!(
                    report.result.is_ok() && report.used_valid_auth && !report.auth_invalidated
                );
            }
            let requests = http.captured_requests();
            assert_eq!(requests.len(), 3);
            assert_eq!(
                requests[0].url,
                "https://github.com/login/oauth/access_token"
            );
            assert_eq!(requests[0].method, crate::http::Method::Post);
            let body = requests[0].body.as_deref().unwrap();
            assert!(
                body.contains("grant_type=refresh_token")
                    && body.contains("client_id=app-at-login")
                    && body.contains("refresh_token=test_refresh_value")
                    && !body.contains("client_secret")
            );
            assert!(!format!("{:?}", requests[0]).contains("test_refresh_value"));
            for req in &requests[1..] {
                assert!(
                    req.headers
                        .iter()
                        .any(|(_, v)| v == "Bearer rotated_access")
                );
            }
            let record = load_github_auth(dir.path()).unwrap().unwrap();
            assert_eq!(record.login.as_deref(), Some("octocat"));
            assert!(decrypt_github_token(&record, &vault).unwrap().as_str() == "rotated_access");
            let raw = std::fs::read_to_string(github_auth_path(dir.path())).unwrap();
            assert!(!raw.contains("rotated_access") && !raw.contains("rotated_refresh"));
            let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
            let enc = json["renewal"]["refresh_token_enc"].as_str().unwrap();
            assert!(vault.decrypt(enc, GITHUB_AUTH_AAD).is_err());
            assert!(
                vault.decrypt(enc, "github-update-oauth-refresh").unwrap() == "rotated_refresh"
            );
        }
    }

    #[tokio::test]
    async fn renewal_transient_failures_keep_credentials_and_bad_refresh_requires_login() {
        for (response, invalid) in [
            (HeaderMockResp::NetworkFail, false),
            (github_ok(r#"{"error":"temporarily_unavailable"}"#), false),
            (github_ok(r#"{"access_token":"incomplete"}"#), false),
            (github_ok(r#"{"error":"bad_refresh_token"}"#), true),
        ] {
            let dir = crate::provider::testing::TempHome::with_files(&[]);
            let vault = Vault::open(&crate::vault::InMemoryStore::new()).unwrap();
            renewable_auth(dir.path(), &vault, -1);
            let path = crate::github_auth::github_auth_path(dir.path());
            let old = std::fs::read(&path).unwrap();
            let http = HeaderMockHttp::new(vec![response, github_ok(RELEASE_JSON)]);
            let report =
                check_update_managed(dir.path(), Some(&vault), &http, None, "0.1.0", X64_SETUP)
                    .await;
            assert!(report.result.is_ok() && !report.used_valid_auth);
            assert_eq!(report.auth_invalidated, invalid);
            assert_eq!(
                crate::github_auth::load_github_auth(dir.path())
                    .unwrap()
                    .unwrap()
                    .invalid,
                invalid
            );
            if !invalid {
                assert!(std::fs::read(path).unwrap() == old);
            }
            let requests = http.captured_requests();
            assert!(
                !requests[1]
                    .headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            );
        }
    }

    #[tokio::test]
    async fn renewal_single_flight_does_not_overwrite_logout_or_relogin() {
        use crate::github_auth::{self, RefreshResult};
        struct PausedExchange(tokio::sync::Notify, tokio::sync::Notify);
        #[async_trait]
        impl HttpClient for PausedExchange {
            async fn execute(
                &self,
                _: HttpRequest,
            ) -> Result<crate::http::HttpResponse, HttpError> {
                self.0.notify_one();
                self.1.notified().await;
                Ok(crate::http::HttpResponse {
                    status: 200,
                    body: ROTATED.into(),
                    raw: Vec::new(),
                })
            }
        }
        for logout in [true, false] {
            let dir = crate::provider::testing::TempHome::with_files(&[]);
            let root = dir.path();
            let vault = Vault::open(&crate::vault::InMemoryStore::new()).unwrap();
            renewable_auth(root, &vault, -1);
            let auth = github_auth::load_stored_auth(root).unwrap().unwrap();
            let http = PausedExchange(Default::default(), Default::default());
            let first = github_auth::refresh(root, &vault, &auth, &http, None, None);
            let concurrent = async {
                http.0.notified().await;
                let other = HeaderMockHttp::new(vec![]);
                let second = github_auth::refresh(root, &vault, &auth, &other, None, None)
                    .await
                    .unwrap();
                assert!(matches!(second, RefreshResult::Deferred));
                assert!(other.captured_requests().is_empty());
                if logout {
                    github_auth::clear_github_auth(root).unwrap();
                } else {
                    github_auth::save_github_auth(
                        root,
                        &vault,
                        "other_account",
                        Some("new".into()),
                    )
                    .unwrap();
                }
                http.1.notify_one();
            };
            let (result, ()) = tokio::join!(first, concurrent);
            assert!(matches!(result.unwrap(), RefreshResult::Superseded));
            let saved = github_auth::load_github_auth(root).unwrap();
            if logout {
                assert!(saved.is_none());
            } else {
                let record = saved.unwrap();
                assert_eq!(record.login.as_deref(), Some("new"));
                assert!(!record.invalid);
            }
        }
    }

    #[tokio::test]
    async fn renewal_retries_via_proxy_and_preserves_anonymous_result_on_failed_retry() {
        let dir = crate::provider::testing::TempHome::with_files(&[]);
        let vault = Vault::open(&crate::vault::InMemoryStore::new()).unwrap();
        renewable_auth(dir.path(), &vault, 60);
        let http = HeaderMockHttp::new(vec![HeaderMockResp::NetworkFail, github_ok(RELEASE_JSON)]);
        let proxy = HeaderMockHttp::new(vec![github_ok(ROTATED)]);
        let report = check_update_managed(
            dir.path(),
            Some(&vault),
            &http,
            Some(&proxy),
            "0.1.0",
            X64_SETUP,
        )
        .await;
        assert!(report.used_valid_auth && !report.auth_invalidated && report.result.is_ok());
        assert!(
            proxy.captured_requests()[0]
                .url
                .ends_with("/oauth/access_token")
        );
        let http = HeaderMockHttp::new(vec![
            rejected_github_token(),
            github_ok(RELEASE_JSON),
            rejected_github_token(),
            github_ok(ROTATED),
            HeaderMockResp::NetworkFail,
        ]);
        let report =
            check_update_managed(dir.path(), Some(&vault), &http, None, "0.1.0", X64_SETUP).await;
        assert!(report.result.is_ok() && !report.used_valid_auth && !report.auth_invalidated);
        let requests = http.captured_requests();
        assert!(
            requests[3]
                .body
                .as_deref()
                .unwrap()
                .contains("refresh_token=rotated_refresh")
        );
    }

    #[tokio::test]
    async fn renewal_broken_refresh_ciphertext_needs_relogin_not_infinite_anonymous_checks() {
        let dir = crate::provider::testing::TempHome::with_files(&[]);
        let vault = Vault::open(&crate::vault::InMemoryStore::new()).unwrap();
        renewable_auth(dir.path(), &vault, -1);
        let path = crate::github_auth::github_auth_path(dir.path());
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        json["renewal"]["refresh_token_enc"] = json["token_enc"].clone();
        std::fs::write(path, json.to_string()).unwrap();
        let http = HeaderMockHttp::new(vec![github_ok(RELEASE_JSON)]);
        let report =
            check_update_managed(dir.path(), Some(&vault), &http, None, "0.1.0", X64_SETUP).await;
        assert!(report.result.is_ok() && !report.used_valid_auth && report.auth_invalidated);
        assert_eq!(http.captured_requests().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn review_budget_never_starts_a_late_direct_or_proxy_exchange() {
        struct Delayed(HeaderMockHttp);
        #[async_trait]
        impl HttpClient for Delayed {
            async fn execute(
                &self,
                req: HttpRequest,
            ) -> Result<crate::http::HttpResponse, HttpError> {
                if req.url.ends_with("/user") || req.url.ends_with("/oauth/access_token") {
                    tokio::time::sleep(Duration::from_millis(1800)).await;
                }
                self.0.execute(req).await
            }
            async fn execute_with_headers(
                &self,
                req: HttpRequest,
            ) -> Result<crate::http::HttpResponseWithHeaders, HttpError> {
                self.0.execute_with_headers(req).await
            }
        }
        for early_401 in [true, false] {
            let dir = crate::provider::testing::TempHome::with_files(&[]);
            let vault = Vault::open(&crate::vault::InMemoryStore::new()).unwrap();
            renewable_auth(dir.path(), &vault, if early_401 { 7200 } else { -1 });
            let old = crate::github_auth::load_github_auth(dir.path()).unwrap();
            let direct = Delayed(HeaderMockHttp::new(if early_401 {
                vec![
                    rejected_github_token(),
                    github_ok(RELEASE_JSON),
                    rejected_github_token(),
                    github_ok(ROTATED),
                ]
            } else {
                vec![HeaderMockResp::NetworkFail, github_ok(RELEASE_JSON)]
            }));
            let proxy = HeaderMockHttp::new(vec![github_ok(ROTATED)]);
            let deadline = tokio::time::Instant::now()
                + Duration::from_millis(if early_401 { 5000 } else { 3000 });
            let result = check_update_managed_with_deadline(
                dir.path(),
                Some(&vault),
                &direct,
                if early_401 { None } else { Some(&proxy) },
                "0.1.0",
                X64_SETUP,
                Some(deadline),
            )
            .await;
            assert!(result.result.is_ok() && !result.auth_invalidated && !result.used_valid_auth);
            assert!(proxy.captured_requests().is_empty());
            assert_eq!(
                direct.0.captured_requests().len(),
                if early_401 { 3 } else { 2 }
            );
            assert!(crate::github_auth::load_github_auth(dir.path()).unwrap() == old);
        }
    }

    #[tokio::test]
    async fn renewal_confirmed_early_401_refreshes_and_retries_with_new_access() {
        let dir = crate::provider::testing::TempHome::with_files(&[]);
        let vault = Vault::open(&crate::vault::InMemoryStore::new()).unwrap();
        renewable_auth(dir.path(), &vault, 7200);
        let http = HeaderMockHttp::new(vec![
            rejected_github_token(),
            github_ok(RELEASE_JSON),
            rejected_github_token(),
            github_ok(ROTATED),
            github_ok(RELEASE_JSON),
        ]);
        let report =
            check_update_managed(dir.path(), Some(&vault), &http, None, "0.1.0", X64_SETUP).await;
        assert!(report.result.is_ok() && !report.auth_invalidated && report.used_valid_auth);
        let requests = http.captured_requests();
        assert_eq!(requests.len(), 5);
        assert!(
            requests[4]
                .headers
                .iter()
                .any(|(_, v)| v == "Bearer rotated_access")
        );
    }

    #[tokio::test]
    async fn check_update_managed_refreshes_etag_on_304_and_clears_cache_when_200_lacks_etag() {
        let dir = crate::provider::testing::TempHome::with_files(&[]);
        let vault = Vault::open(&crate::vault::InMemoryStore::new()).unwrap();
        crate::github_auth::save_github_auth(
            dir.path(),
            &vault,
            "gho_managedValidToken12345",
            Some("octocat".into()),
        )
        .unwrap();

        let direct = HeaderMockHttp::new(vec![
            // 第 1 次：200 带 ETag → 落盘缓存
            HeaderMockResp::Ok {
                status: 200,
                body: RELEASE_JSON.into(),
                headers: vec![("ETag".into(), "\"etag-v1\"".into())],
            },
            // 第 2 次：304 带更新后的 ETag → 刷新缓存里的 etag 字段
            HeaderMockResp::Ok {
                status: 304,
                body: String::new(),
                headers: vec![("ETag".into(), "\"etag-v1-revalidated\"".into())],
            },
            // 第 3 次：200 但响应缺 ETag → 清理旧缓存，防陈旧缓存残留
            HeaderMockResp::Ok {
                status: 200,
                body: RELEASE_JSON.into(),
                headers: vec![],
            },
        ]);

        let r1 =
            check_update_managed(dir.path(), Some(&vault), &direct, None, "0.1.0", X64_SETUP).await;
        assert!(!r1.not_modified);
        assert!(!r1.auth_invalidated);
        assert!(r1.used_valid_auth);
        assert_eq!(r1.channel, Some(UpdateChannel::Direct));
        assert!(matches!(
            r1.result.unwrap(),
            UpdateStatus::Available { ref version, .. } if version == "0.2.0"
        ));
        assert_eq!(
            load_update_etag_cache(dir.path()).unwrap().etag,
            "\"etag-v1\""
        );

        let r2 =
            check_update_managed(dir.path(), Some(&vault), &direct, None, "0.1.0", X64_SETUP).await;
        assert!(r2.not_modified);
        assert!(!r2.auth_invalidated);
        assert!(r2.used_valid_auth);
        assert!(matches!(
            r2.result.unwrap(),
            UpdateStatus::Available { ref version, .. } if version == "0.2.0"
        ));
        assert_eq!(
            load_update_etag_cache(dir.path()).unwrap().etag,
            "\"etag-v1-revalidated\"",
            "304 带新 ETag 时必须回写刷新缓存"
        );

        let r3 =
            check_update_managed(dir.path(), Some(&vault), &direct, None, "0.1.0", X64_SETUP).await;
        assert!(!r3.not_modified);
        assert!(r3.result.is_ok());
        assert_eq!(
            load_update_etag_cache(dir.path()),
            None,
            "200 响应缺少 ETag 时必须清理旧缓存"
        );
    }

    #[tokio::test]
    async fn check_update_managed_unconfirmed_401_keeps_and_reuses_authorization() {
        for (case, verification) in [
            (
                "valid",
                HeaderMockResp::Ok {
                    status: 200,
                    body: r#"{"login":"octocat"}"#.into(),
                    headers: vec![],
                },
            ),
            ("network failure", HeaderMockResp::NetworkFail),
            (
                "gateway 401",
                HeaderMockResp::Ok {
                    status: 401,
                    body: "<html>Gateway authentication required</html>".into(),
                    headers: vec![],
                },
            ),
            (
                "gateway error description",
                HeaderMockResp::Ok {
                    status: 401,
                    body: r#"{"message":"Proxy authentication required","error_description":"Bad credentials"}"#.into(),
                    headers: vec![],
                },
            ),
            (
                "rate limit",
                HeaderMockResp::Ok {
                    status: 429,
                    body: r#"{"message":"API rate limit exceeded"}"#.into(),
                    headers: vec![],
                },
            ),
        ] {
            let dir = crate::provider::testing::TempHome::with_files(&[]);
            let vault = Vault::open(&crate::vault::InMemoryStore::new()).unwrap();
            let token = "gho_test_update_token";
            let saved = crate::github_auth::save_github_auth(
                dir.path(),
                &vault,
                token,
                Some("octocat".into()),
            )
            .unwrap();
            let release = || HeaderMockResp::Ok {
                status: 200,
                body: RELEASE_JSON.into(),
                headers: vec![],
            };
            let http = HeaderMockHttp::new(vec![
                rejected_github_token(),
                release(),
                verification,
                release(),
            ]);
            let result =
                check_update_managed(dir.path(), Some(&vault), &http, None, "0.1.0", X64_SETUP)
                    .await;
            assert!(result.result.is_ok(), "{case}: 本轮仍可匿名检测更新");
            assert!(
                !result.auth_invalidated,
                "{case}: 不能用未复核的 401 作废授权"
            );
            assert!(
                !result.used_valid_auth,
                "{case}: 本轮更新检查以匿名通道完成"
            );
            assert!(
                crate::github_auth::load_github_auth(dir.path()).unwrap() == Some(saved),
                "{case}: 本地记录必须完整保留"
            );

            let recovered =
                check_update_managed(dir.path(), Some(&vault), &http, None, "0.1.0", X64_SETUP)
                    .await;
            assert!(recovered.result.is_ok(), "{case}: 链路恢复后能正常查更新");
            assert!(recovered.used_valid_auth, "{case}: 下次检查自动复用令牌");

            let reqs = http.captured_requests();
            assert_eq!(reqs.len(), 4);
            assert!(reqs[0].url.ends_with("/releases/latest"));
            assert!(reqs[1].url.ends_with("/releases/latest"));
            assert_eq!(reqs[2].url, "https://api.github.com/user");
            assert!(reqs[3].url.ends_with("/releases/latest"));
            let expected = format!("Bearer {token}");
            for idx in [0, 2, 3] {
                assert!(
                    reqs[idx]
                        .headers
                        .iter()
                        .any(|(k, v)| k.eq_ignore_ascii_case("Authorization") && v == &expected)
                );
            }
            assert!(
                !reqs[1]
                    .headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("Authorization"))
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cli_deadline_keeps_a_completed_release_when_verification_stalls() {
        struct SlowProbeHttp(HeaderMockHttp);

        #[async_trait]
        impl HttpClient for SlowProbeHttp {
            async fn execute(
                &self,
                req: HttpRequest,
            ) -> Result<crate::http::HttpResponse, HttpError> {
                self.execute_with_headers(req).await.map(|r| r.response)
            }

            async fn execute_with_headers(
                &self,
                req: HttpRequest,
            ) -> Result<crate::http::HttpResponseWithHeaders, HttpError> {
                if req.url == "https://api.github.com/user" {
                    tokio::time::sleep(Duration::from_secs(4)).await;
                    return Err(HttpError::Timeout);
                }
                if req
                    .headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("Authorization"))
                {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                self.0.execute_with_headers(req).await
            }
        }

        let dir = crate::provider::testing::TempHome::with_files(&[]);
        let vault = Vault::open(&crate::vault::InMemoryStore::new()).unwrap();
        let saved =
            crate::github_auth::save_github_auth(dir.path(), &vault, "gho_mock_token", None)
                .unwrap();
        let http = SlowProbeHttp(HeaderMockHttp::new(vec![
            rejected_github_token(),
            HeaderMockResp::Ok {
                status: 200,
                body: RELEASE_JSON.into(),
                headers: vec![("ETag".into(), "\"cached-release\"".into())],
            },
        ]));
        let start = tokio::time::Instant::now();
        let budget = Duration::from_secs(5);
        let checked = check_update_managed_with_deadline(
            dir.path(),
            Some(&vault),
            &http,
            None,
            "0.1.0",
            X64_SETUP,
            Some(start + budget),
        )
        .await;
        assert!(start.elapsed() <= budget);
        assert!(
            matches!(checked.result, Ok(UpdateStatus::Available { version, .. }) if version == "0.2.0")
        );
        assert!(!checked.auth_invalidated);
        assert!(crate::github_auth::load_github_auth(dir.path()).unwrap() == Some(saved));
        assert_eq!(
            load_update_etag_cache(dir.path()).unwrap().etag,
            "\"cached-release\""
        );
    }

    #[tokio::test]
    async fn confirmed_401_invalidates_only_the_checked_record() {
        let dir = crate::provider::testing::TempHome::with_files(&[]);
        let vault = Vault::open(&crate::vault::InMemoryStore::new()).unwrap();

        // 无并发修改：确认拒绝后标记同一份凭据失效。
        crate::github_auth::save_github_auth(
            dir.path(),
            &vault,
            "gho_staleTokenCaseA12345",
            Some("alice".into()),
        )
        .unwrap();
        let direct = HeaderMockHttp::new(vec![
            rejected_github_token(),
            HeaderMockResp::Ok {
                status: 200,
                body: RELEASE_JSON.into(),
                headers: vec![("ETag".into(), "\"etag-anon\"".into())],
            },
            rejected_github_token(),
        ]);
        let r_a =
            check_update_managed(dir.path(), Some(&vault), &direct, None, "0.1.0", X64_SETUP).await;
        assert!(r_a.auth_invalidated);
        assert!(!r_a.used_valid_auth);
        assert!(r_a.result.is_ok());
        assert!(
            crate::github_auth::load_github_auth(dir.path())
                .unwrap()
                .unwrap()
                .invalid
        );

        // 复核在途时重新登录：迟到的拒绝不得覆盖新记录。
        crate::github_auth::save_github_auth(
            dir.path(),
            &vault,
            "gho_oldInFlightToken1111",
            Some("alice".into()),
        )
        .unwrap();

        struct ConcurrentReloginHttp {
            data_root: PathBuf,
            vault: Arc<Vault>,
            calls: Mutex<usize>,
        }

        #[async_trait]
        impl HttpClient for ConcurrentReloginHttp {
            async fn execute(
                &self,
                req: HttpRequest,
            ) -> Result<crate::http::HttpResponse, HttpError> {
                self.execute_with_headers(req).await.map(|r| r.response)
            }

            async fn execute_with_headers(
                &self,
                req: HttpRequest,
            ) -> Result<crate::http::HttpResponseWithHeaders, HttpError> {
                let idx = {
                    let mut c = self.calls.lock().unwrap();
                    let cur = *c;
                    *c += 1;
                    cur
                };
                if req.url == "https://api.github.com/user" {
                    // 复核在途时换入新令牌；迟到的拒绝仍针对旧令牌。
                    crate::github_auth::save_github_auth(
                        &self.data_root,
                        &self.vault,
                        "gho_freshReloginToken2222",
                        Some("bob".into()),
                    )
                    .unwrap();
                }
                if idx == 0 || req.url == "https://api.github.com/user" {
                    Ok(crate::http::HttpResponseWithHeaders {
                        response: crate::http::HttpResponse {
                            status: 401,
                            body: r#"{"message":"Bad credentials"}"#.into(),
                            raw: b"{\"message\":\"Bad credentials\"}".to_vec(),
                        },
                        headers: vec![],
                    })
                } else {
                    Ok(crate::http::HttpResponseWithHeaders {
                        response: crate::http::HttpResponse {
                            status: 200,
                            body: RELEASE_JSON.into(),
                            raw: RELEASE_JSON.as_bytes().to_vec(),
                        },
                        headers: vec![],
                    })
                }
            }
        }

        let shared_vault = Arc::new(vault);
        let race_http = ConcurrentReloginHttp {
            data_root: dir.path().to_path_buf(),
            vault: Arc::clone(&shared_vault),
            calls: Mutex::new(0),
        };
        let r_b = check_update_managed(
            dir.path(),
            Some(shared_vault.as_ref()),
            &race_http,
            None,
            "0.1.0",
            X64_SETUP,
        )
        .await;
        assert!(
            !r_b.auth_invalidated,
            "并发重登后旧 401 被 CAS 拦截，不应向调用方报告失效"
        );
        assert!(!r_b.used_valid_auth);
        assert!(r_b.result.is_ok());
        let on_disk = crate::github_auth::load_github_auth(dir.path())
            .unwrap()
            .unwrap();
        assert!(!on_disk.invalid, "新登录态绝不可被误标失效");
        assert_eq!(on_disk.login.as_deref(), Some("bob"));
        assert_eq!(
            crate::github_auth::decrypt_github_token(&on_disk, shared_vault.as_ref())
                .unwrap()
                .as_str(),
            "gho_freshReloginToken2222"
        );
    }

    #[tokio::test]
    async fn check_update_managed_handles_decrypt_failure_and_missing_vault() {
        let dir = crate::provider::testing::TempHome::with_files(&[]);
        let vault_a = Vault::open(&crate::vault::InMemoryStore::new()).unwrap();
        let vault_b = Vault::open(&crate::vault::InMemoryStore::new()).unwrap();
        crate::github_auth::save_github_auth(
            dir.path(),
            &vault_a,
            "gho_encryptedByVaultA123",
            Some("octocat".into()),
        )
        .unwrap();

        // 无 vault（例如 CLI 无 keyring 环境）→ 不误标失效，平滑走匿名
        let direct_no_vault = HeaderMockHttp::new(vec![HeaderMockResp::Ok {
            status: 200,
            body: RELEASE_JSON.into(),
            headers: vec![],
        }]);
        let r_none =
            check_update_managed(dir.path(), None, &direct_no_vault, None, "0.1.0", X64_SETUP)
                .await;
        assert!(!r_none.auth_invalidated);
        assert!(!r_none.used_valid_auth);
        assert!(r_none.result.is_ok());
        assert!(
            !crate::github_auth::load_github_auth(dir.path())
                .unwrap()
                .unwrap()
                .invalid,
            "未传 vault 不应误标磁盘记录失效"
        );

        // 传入不匹配主密钥的 vault_b → 解密失败，CAS 标失效并回退匿名完成检测
        let direct_wrong_vault = HeaderMockHttp::new(vec![HeaderMockResp::Ok {
            status: 200,
            body: RELEASE_JSON.into(),
            headers: vec![],
        }]);
        let r_bad = check_update_managed(
            dir.path(),
            Some(&vault_b),
            &direct_wrong_vault,
            None,
            "0.1.0",
            X64_SETUP,
        )
        .await;
        assert!(r_bad.auth_invalidated);
        assert!(!r_bad.used_valid_auth);
        assert!(r_bad.result.is_ok());
        assert!(
            crate::github_auth::load_github_auth(dir.path())
                .unwrap()
                .unwrap()
                .invalid
        );
    }
}
