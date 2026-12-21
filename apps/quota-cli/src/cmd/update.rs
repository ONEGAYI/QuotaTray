//! `quota update`：检测 GitHub release 新版本、可选下载安装包，以及管理
//! 用于提升 GitHub API 额度的 OAuth Device Flow 登录态（`login` / `logout`）。
//!
//! 退出码：成功 0（含无 release / 已最新 / 仅检测）；检测、下载或授权的
//! 网络/HTTP 状态类失败 2（瞬时）、解析/拒绝/过期/配置类失败 1（确定性）
//! ——与既有三分约定对齐。

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use dialoguer::{Confirm, theme::ColorfulTheme};
use quota_core::github_auth::{DevicePollOutcome, GithubAuthError};
use quota_core::http::HttpClient;
use quota_core::update::{
    self, AssetDownloader, DownloadProgress, DownloadProgressReporter, ManagedCheckReport,
    UpdateStatus, VERSION,
};

use crate::ctx::Ctx;
use crate::lang::Lang;
use crate::texts::{self, T, t};

pub struct UpdateArgs {
    /// 仅检测不下载。
    pub check_only: bool,
    /// 跳过下载确认（CI/脚本用）。
    pub yes: bool,
    /// 安装包保存目录（默认当前目录）。
    pub output: Option<PathBuf>,
}

struct CliProgressReporter {
    enabled: bool,
    lang: crate::lang::Lang,
    previous_width: Mutex<usize>,
}

impl CliProgressReporter {
    fn new(lang: crate::lang::Lang) -> Self {
        Self {
            enabled: std::io::stderr().is_terminal(),
            lang,
            previous_width: Mutex::new(0),
        }
    }

    fn finish_line(&self) {
        if self.enabled {
            eprintln!();
        }
    }
}

impl DownloadProgressReporter for CliProgressReporter {
    fn report(&self, progress: DownloadProgress) {
        if !self.enabled {
            return;
        }
        let line = format_cli_progress(self.lang, progress);
        let width = line.chars().count();
        let mut previous = self.previous_width.lock().unwrap();
        let padding = previous.saturating_sub(width);
        eprint!("\r{line}{:padding$}", "");
        let _ = std::io::stderr().flush();
        *previous = width;
    }
}

fn format_cli_progress(lang: crate::lang::Lang, progress: DownloadProgress) -> String {
    let prefix = t(lang, T::UpdateDownloading);
    let downloaded = format_bytes(progress.downloaded_bytes);
    let speed = format!("{}/s", format_bytes(progress.bytes_per_second));
    match progress.total_bytes.filter(|total| *total > 0) {
        Some(total) => {
            let percent = (progress.downloaded_bytes.saturating_mul(100) / total).min(100);
            format!(
                "{prefix} {downloaded} / {} · {speed} · {percent}%",
                format_bytes(total)
            )
        }
        None => format!("{prefix} {downloaded} · {speed}"),
    }
}

fn format_bytes(value: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    if value == 0 {
        return "0 B".into();
    }
    let mut scaled = value as f64;
    let mut unit = 0;
    while scaled >= 1024.0 && unit < UNITS.len() - 1 {
        scaled /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} B")
    } else {
        format!("{scaled:.1} {}", UNITS[unit])
    }
}

/// 复用持久化 GitHub 登录态与 ETag 缓存执行托管更新检测（显式 `quota update` 与启动自动更新提示共用）。
///
/// 仅当磁盘存在未标记失效的 `github_auth.json` 时按需打开 `vault`（失败平滑降级匿名，
/// 避免未登录用户或启动提示钩子无谓触碰系统凭据库）。解密、ETag、匿名补查
/// 和授权复核由 core 处理。启动提示传入总截止时间，手动检查使用各通道超时。
pub async fn check_update_with_state(
    direct: &dyn HttpClient,
    proxied: Option<&dyn HttpClient>,
    ctx: &Ctx,
    deadline: Option<tokio::time::Instant>,
) -> ManagedCheckReport {
    let data_root = ctx.data_root();
    let needs_vault = matches!(
        quota_core::load_github_auth(&data_root),
        Ok(Some(ref rec)) if !rec.invalid
    );
    let vault = if needs_vault {
        ctx.open_vault().ok()
    } else {
        None
    };
    update::check_update_managed_with_deadline(
        &data_root,
        vault.as_ref(),
        direct,
        proxied,
        VERSION,
        ctx.update_selector(),
        deadline,
    )
    .await
}

/// 生产入口：reqwest 双通道检测（直连优先 10s + 代理兜底 10s）+ reqwest
/// 下载（10 分钟超时）。更新代理端口读自 settings.json（GUI 设置页写入，
/// 两端口径一致）。
pub async fn run(ctx: &Ctx, args: UpdateArgs) -> i32 {
    let prefs = crate::settings_io::load_prefs(&ctx.config_path);
    if let Some(port) = prefs.update_proxy_port {
        println!("{}", texts::update_proxy_note(ctx.lang, port));
    }
    let proxy = quota_core::update::proxy_url_of(prefs.update_proxy_port);
    let Ok(clients) =
        quota_core::update::build_dual_http_clients(Duration::from_secs(10), proxy.as_deref())
    else {
        eprintln!(
            "{}{}",
            t(ctx.lang, T::Err),
            t(ctx.lang, T::UpdateClientFail)
        );
        return 1;
    };
    let Ok(downloader) = update::ReqwestAssetDownloader::try_with_proxy(proxy.as_deref()) else {
        eprintln!(
            "{}{}",
            t(ctx.lang, T::Err),
            t(ctx.lang, T::UpdateClientFail)
        );
        return 1;
    };
    let (direct, proxied) = clients.as_dyn();
    run_with(direct, proxied, &downloader, ctx, args).await
}

/// 可注入入口（测试传 mock 直连/代理通道与 downloader）。
pub async fn run_with(
    direct: &dyn HttpClient,
    proxied: Option<&dyn HttpClient>,
    downloader: &dyn AssetDownloader,
    ctx: &Ctx,
    args: UpdateArgs,
) -> i32 {
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    run_with_io(direct, proxied, downloader, ctx, args, &mut out, &mut err).await
}

async fn run_with_io(
    direct: &dyn HttpClient,
    proxied: Option<&dyn HttpClient>,
    downloader: &dyn AssetDownloader,
    ctx: &Ctx,
    args: UpdateArgs,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let lang = ctx.lang;
    let checked = check_update_with_state(direct, proxied, ctx, None).await;
    if checked.auth_invalidated {
        let _ = writeln!(err, "{}", t(lang, T::UpdateAuthInvalidated));
    }
    let status = match checked.result {
        Ok(s) => s,
        Err(e) => {
            // 手动检测也算一次检测：写回节流时间戳（失败也写，语义与启动钩子一致）
            let _ = crate::settings_io::write_last_check(
                &ctx.config_path,
                crate::settings_io::now_ms(),
            );
            // 终端无悬停交互，直接展示完整文案（限流 403 等状态异常
            // 在括号内附 GitHub 响应 message）
            let _ = writeln!(err, "{}{}", t(lang, T::UpdateCheckFail), e.full_message());
            // 临时匿名回退不等于未登录：复核未确认失效时用户无须重新登录。
            if e.is_rate_limited()
                && !checked.used_valid_auth
                && !matches!(
                    quota_core::load_github_auth(&ctx.data_root()),
                    Ok(Some(record)) if !record.invalid
                )
            {
                let _ = writeln!(err, "{}", t(lang, T::UpdateRateLimitLoginHint));
            }
            return if e.is_transient() { 2 } else { 1 };
        }
    };
    let _ = crate::settings_io::write_last_check(&ctx.config_path, crate::settings_io::now_ms());
    match status {
        UpdateStatus::NoRelease => {
            let _ = writeln!(out, "{}", t(lang, T::UpdateNoRelease));
            0
        }
        UpdateStatus::UpToDate => {
            let _ = writeln!(out, "{}", texts::update_up_to_date(lang));
            0
        }
        UpdateStatus::Available {
            version,
            html_url,
            notes,
            asset,
        } => {
            let _ = writeln!(out, "{}", texts::update_found(lang, &version));
            if let Some(n) = notes {
                let _ = writeln!(out, "{n}");
            }
            if args.check_only {
                match &asset {
                    Some(a) => {
                        let _ =
                            writeln!(out, "{}", texts::update_asset_info(lang, &a.name, a.size));
                    }
                    None => {
                        let _ = writeln!(out, "{}", t(lang, T::UpdateManualUrl));
                        let _ = writeln!(out, "{html_url}");
                    }
                }
                return 0;
            }
            let Some(asset) = asset else {
                let _ = writeln!(out, "{}", t(lang, T::UpdateManualUrl));
                let _ = writeln!(out, "{html_url}");
                return 0;
            };
            let dir = args.output.unwrap_or_else(|| PathBuf::from("."));
            if !args.yes {
                let confirmed = Confirm::with_theme(&ColorfulTheme::default())
                    .with_prompt(texts::update_confirm(lang, &dir.join(&asset.name)))
                    .default(false)
                    .interact()
                    .unwrap_or(false);
                if !confirmed {
                    let _ = writeln!(out, "{}", texts::cancelled(lang));
                    return 0;
                }
            }
            let progress = CliProgressReporter::new(lang);
            if progress.enabled {
                progress.report(DownloadProgress {
                    downloaded_bytes: 0,
                    total_bytes: (asset.size > 0).then_some(asset.size),
                    bytes_per_second: 0,
                });
            } else {
                let _ = writeln!(out, "{}", t(lang, T::UpdateDownloading));
            }
            let result = downloader
                .download_with_progress(&asset.browser_download_url, &progress)
                .await;
            progress.finish_line();
            match result {
                Err(e) => {
                    let _ = writeln!(err, "{}{e}", t(lang, T::UpdateDownloadFail));
                    // HttpError 全三分类中仅 InvalidRequest 是确定性
                    match e {
                        quota_core::http::HttpError::InvalidRequest(_) => 1,
                        _ => 2,
                    }
                }
                Ok(bytes) => {
                    let path = dir.join(&asset.name);
                    if let Err(e) = update::write_atomic_bytes(&path, &bytes) {
                        let _ = writeln!(err, "{}{e}", t(lang, T::UpdateSaveFail));
                        return 1;
                    }
                    let _ = writeln!(out, "{}", texts::update_saved(lang, &path));
                    // 收尾指引按资产形态分流：zip 退出后手动解压覆盖，
                    // NSIS 才引导运行 installer。
                    let _ = writeln!(
                        out,
                        "{}",
                        t(
                            lang,
                            if ctx.update_selector().requires_manual_update() {
                                T::UpdateRunHintPortable
                            } else {
                                T::UpdateRunHint
                            }
                        )
                    );
                    0
                }
            }
        }
    }
}

// ---- `quota update login` / `logout` ---------------------------------------

/// 轮询节拍器抽象：生产使用 `tokio::time::sleep`，测试可零等待记录退避间隔并模拟取消。
#[async_trait]
trait PollPacer: Send + Sync {
    async fn wait(&self, dur: Duration) -> bool;
}

struct RealPollPacer;

#[async_trait]
impl PollPacer for RealPollPacer {
    async fn wait(&self, dur: Duration) -> bool {
        tokio::time::sleep(dur).await;
        true
    }
}

fn github_auth_exit_code(err: &GithubAuthError) -> i32 {
    if err.is_retryable() { 2 } else { 1 }
}

/// `quota update login` 轮询会话依赖打包（避免散传过多参数）。
struct LoginSession<'a> {
    direct: &'a dyn HttpClient,
    proxied: Option<&'a dyn HttpClient>,
    ctx: &'a Ctx,
    json: bool,
    client_id: &'a str,
    pacer: &'a dyn PollPacer,
}

/// `quota update login` 生产入口：沿用 settings.json 代理端口构造双通道客户端，
/// 走 RFC 8628 Device Flow 授权并经 Vault 加密落盘；全程支持 Ctrl+C 取消。
pub async fn run_login(ctx: &Ctx, json: bool) -> i32 {
    let prefs = crate::settings_io::load_prefs(&ctx.config_path);
    let proxy = quota_core::update::proxy_url_of(prefs.update_proxy_port);
    let Ok(clients) =
        quota_core::update::build_dual_http_clients(Duration::from_secs(10), proxy.as_deref())
    else {
        eprintln!(
            "{}{}",
            t(ctx.lang, T::Err),
            t(ctx.lang, T::UpdateClientFail)
        );
        return 1;
    };
    let (direct, proxied) = clients.as_dyn();
    let client_id = quota_core::resolve_client_id();
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    let pacer = RealPollPacer;
    let session = LoginSession {
        direct,
        proxied,
        ctx,
        json,
        client_id: &client_id,
        pacer: &pacer,
    };
    tokio::select! {
        code = run_login_with(&session, &mut out, &mut err) => code,
        _ = tokio::signal::ctrl_c() => {
            let _ = writeln!(err, "{}", texts::cancelled(ctx.lang));
            1
        }
    }
}

async fn run_login_with(
    session: &LoginSession<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let lang = session.ctx.lang;
    // 先校验并打开保险库（遵守便携版门控与 Ctx::open_vault 约定，避免浏览器授权完才报密钥错误）
    let vault = match session.ctx.open_vault() {
        Ok(v) => v,
        Err(e) => {
            let _ = writeln!(err, "{}{e}", t(lang, T::Err));
            return 1;
        }
    };

    let device =
        match quota_core::start_device_flow(session.direct, session.proxied, session.client_id)
            .await
        {
            Ok(resp) => resp,
            Err(e) => {
                let _ = writeln!(
                    err,
                    "{}{}",
                    t(lang, T::UpdateLoginStartFail),
                    e.full_message()
                );
                return github_auth_exit_code(&e);
            }
        };

    // --json 模式下 stdout 留给最终机器可读 JSON，人工交互指引走 stderr
    {
        let prompt_writer: &mut dyn Write = if session.json { err } else { out };
        let _ = writeln!(prompt_writer, "{}", t(lang, T::UpdateLoginScopeNote));
        let _ = writeln!(
            prompt_writer,
            "{}",
            texts::update_login_open_url(lang, &device.verification_uri)
        );
        let _ = writeln!(
            prompt_writer,
            "{}",
            texts::update_login_enter_code(lang, &device.user_code)
        );
        let _ = writeln!(prompt_writer, "{}", t(lang, T::UpdateLoginWaiting));
        let _ = prompt_writer.flush();
    }

    let mut interval_secs = device.interval.max(5);
    let expires_in = Duration::from_secs(device.expires_in);
    let started = Instant::now();
    let mut logical_elapsed = Duration::ZERO;

    let (access_token, renewal) = loop {
        let wait_dur = Duration::from_secs(interval_secs);
        let elapsed = started.elapsed().max(logical_elapsed);
        if elapsed.saturating_add(wait_dur) > expires_in {
            let _ = writeln!(err, "{}", t(lang, T::UpdateLoginExpired));
            return 1;
        }
        if !session.pacer.wait(wait_dur).await {
            let _ = writeln!(err, "{}", texts::cancelled(lang));
            return 1;
        }
        logical_elapsed = logical_elapsed.saturating_add(wait_dur);

        match quota_core::github_auth::poll_device_token_with_renewal(
            session.direct,
            session.proxied,
            session.client_id,
            &device.device_code,
        )
        .await
        {
            Ok((DevicePollOutcome::Authorized { access_token }, renewal)) => {
                break (access_token, renewal);
            }
            Ok((DevicePollOutcome::Pending, _)) => continue,
            Ok((DevicePollOutcome::SlowDown { interval }, _)) => {
                interval_secs = match interval {
                    Some(secs) => secs.max(interval_secs).max(5),
                    None => interval_secs.saturating_add(5),
                };
            }
            Ok((DevicePollOutcome::Denied, _)) => {
                let _ = writeln!(err, "{}", t(lang, T::UpdateLoginDenied));
                return 1;
            }
            Ok((DevicePollOutcome::Expired, _)) => {
                let _ = writeln!(err, "{}", t(lang, T::UpdateLoginExpired));
                return 1;
            }
            Ok((DevicePollOutcome::Failed(reason), _)) => {
                let _ = writeln!(err, "{}", texts::update_login_failed_reason(lang, &reason));
                return 1;
            }
            Err(e) => {
                let _ = writeln!(
                    err,
                    "{}{}",
                    t(lang, T::UpdateLoginPollFail),
                    e.full_message()
                );
                return github_auth_exit_code(&e);
            }
        }
    };

    // 拉取用户名仅用于展示，失败降级为 None，不阻断登录成功
    let login = quota_core::fetch_github_login(session.direct, session.proxied, &access_token)
        .await
        .ok()
        .flatten();
    let saved = match quota_core::github_auth::save_github_auth_with_renewal(
        &session.ctx.data_root(),
        &vault,
        &access_token,
        login,
        renewal.as_ref(),
    ) {
        Ok(record) => record,
        Err(e) => {
            let _ = writeln!(
                err,
                "{}{}",
                t(lang, T::UpdateLoginSaveFail),
                e.full_message()
            );
            return 1;
        }
    };

    if session.json {
        let payload = serde_json::json!({
            "authenticated": true,
            "login": saved.login,
        });
        match serde_json::to_string_pretty(&payload) {
            Ok(text) => {
                let _ = writeln!(out, "{text}");
            }
            Err(e) => {
                let _ = writeln!(err, "{}{e}", t(lang, T::Err));
                return 1;
            }
        }
    } else {
        match saved.login.as_deref() {
            Some(user) => {
                let _ = writeln!(out, "{}", texts::update_login_success(lang, user));
            }
            None => {
                let _ = writeln!(out, "{}", t(lang, T::UpdateLoginSuccessAnon));
            }
        }
    }
    0
}

/// `quota update logout` 生产入口：清除已保存的 GitHub 登录态。
pub fn run_logout(ctx: &Ctx, json: bool) -> i32 {
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    run_logout_with(ctx, json, &mut out, &mut err)
}

fn run_logout_with(ctx: &Ctx, json: bool, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let lang: Lang = ctx.lang;
    let data_root = ctx.data_root();
    let existed = match quota_core::load_github_auth(&data_root) {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err(_) => quota_core::github_auth_path(&data_root).exists(),
    };
    if let Err(e) = quota_core::clear_github_auth(&data_root) {
        let _ = writeln!(err, "{}{}", t(lang, T::UpdateLogoutFail), e.full_message());
        return 1;
    }
    if json {
        let payload = serde_json::json!({
            "authenticated": false,
            "cleared": existed,
        });
        match serde_json::to_string_pretty(&payload) {
            Ok(text) => {
                let _ = writeln!(out, "{text}");
            }
            Err(e) => {
                let _ = writeln!(err, "{}{e}", t(lang, T::Err));
                return 1;
            }
        }
    } else if existed {
        let _ = writeln!(out, "{}", t(lang, T::UpdateLogoutDone));
    } else {
        let _ = writeln!(out, "{}", t(lang, T::UpdateLogoutNotSignedIn));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::Lang;
    use async_trait::async_trait;
    use quota_core::http::{HttpError, HttpRequest, HttpResponse};
    use std::sync::Arc;

    /// 按 URL 子串路由的 mock（query.rs RouteHttp 同款），另捕获请求。
    struct RouteHttp {
        routes: Vec<(&'static str, u16, String)>,
    }

    #[async_trait]
    impl HttpClient for RouteHttp {
        async fn execute(&self, req: HttpRequest) -> Result<HttpResponse, HttpError> {
            for (frag, status, body) in &self.routes {
                if req.url.contains(frag) {
                    return Ok(HttpResponse {
                        status: *status,
                        body: body.clone(),
                        raw: Vec::new(),
                    });
                }
            }
            Err(HttpError::Network("no route".into()))
        }
    }

    struct FakeDownloader {
        url_frag: &'static str,
        bytes: Vec<u8>,
        fail: bool,
    }

    #[async_trait]
    impl AssetDownloader for FakeDownloader {
        async fn download(&self, url: &str) -> Result<Vec<u8>, HttpError> {
            if self.fail || !url.contains(self.url_frag) {
                return Err(HttpError::Network("mock download fail".into()));
            }
            Ok(self.bytes.clone())
        }
    }

    fn ctx_with(tag: &str, lang: Lang) -> Ctx {
        let dir = std::env::temp_dir().join(format!("quota-cli-upd-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        crate::ctx::Ctx::with_store(
            dir.join("config.json"),
            Arc::new(quota_core::InMemoryStore::new()),
        )
        .with_lang(lang)
    }

    /// mock 资产名按本机架构动态拼装（与 `AssetSelector::installed()`
    /// 的期望名一致）：精确匹配语义下硬编码 x64 名会让测试退化为
    /// x64-only（WoA ARM CI 必炸），动态生成保证任意架构可跑。
    fn local_installed_asset() -> String {
        let selector = quota_core::update::AssetSelector::installed();
        quota_core::update::expected_asset_name("9.9.9", selector.arch, selector.flavor)
    }

    fn release_json() -> String {
        format!(
            r#"{{
        "tag_name": "v9.9.9",
        "html_url": "https://github.com/ONEGAYI/QuotaTray/releases/v9.9.9",
        "body": "changelog",
        "assets": [{{"name": "{}",
                    "browser_download_url": "https://x/setup.exe", "size": 4}}]
    }}"#,
            local_installed_asset()
        )
    }

    fn release_http() -> RouteHttp {
        RouteHttp {
            routes: vec![("releases/latest", 200, release_json())],
        }
    }

    /// 便携形态的 mock release：资产只含 portable zip（与
    /// `Ctx::portable` 的选择器期望名一致）。
    fn portable_release_http() -> RouteHttp {
        let asset = quota_core::update::expected_asset_name(
            "9.9.9",
            quota_core::update::arch_label(),
            quota_core::update::Flavor::PortableZip,
        );
        RouteHttp {
            routes: vec![(
                "releases/latest",
                200,
                format!(
                    r#"{{"tag_name": "v9.9.9",
                    "html_url": "https://github.com/ONEGAYI/QuotaTray/releases/v9.9.9",
                    "body": "changelog",
                    "assets": [{{"name": "{asset}",
                                "browser_download_url": "https://x/setup.exe", "size": 4}}]}}"#
                ),
            )],
        }
    }

    /// 契约：便携上下文的检测只命中 portable zip——同一 release 不含
    /// setup.exe 时仍可下载（形态分流不回退到安装包）。
    #[tokio::test]
    async fn portable_ctx_selects_portable_zip_asset() {
        let root = std::env::temp_dir().join(format!("quota-cli-upd-port-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let out =
            std::env::temp_dir().join(format!("quota-cli-upd-portout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).unwrap();
        let store = quota_core::FileStore::new(quota_core::portable_key_path(&root));
        quota_core::Vault::open(&store).unwrap();
        let ctx = Ctx::portable(root.clone(), Lang::Zh);
        let dl = FakeDownloader {
            url_frag: "setup.exe",
            bytes: vec![0x50, 0x4b, 0x00],
            fail: false,
        };
        let code = run_with(
            &portable_release_http(),
            None,
            &dl,
            &ctx,
            UpdateArgs {
                check_only: false,
                yes: true,
                output: Some(out.clone()),
            },
        )
        .await;
        assert_eq!(code, 0);
        let saved = out.join(quota_core::update::expected_asset_name(
            "9.9.9",
            quota_core::update::arch_label(),
            quota_core::update::Flavor::PortableZip,
        ));
        assert_eq!(
            std::fs::read(&saved).unwrap(),
            vec![0x50, 0x4b, 0x00],
            "便携形态下载 portable zip"
        );
        let _ = std::fs::remove_dir_all(&out);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn no_release_and_up_to_date_exit_zero_both_langs() {
        for lang in [Lang::Zh, Lang::En] {
            let ctx = ctx_with("norelease", lang);
            let http = RouteHttp {
                routes: vec![("releases/latest", 404, "".into())],
            };
            let code = run_with(
                &http,
                None,
                &never_downloader(),
                &ctx,
                UpdateArgs {
                    check_only: true,
                    yes: true,
                    output: None,
                },
            )
            .await;
            assert_eq!(code, 0, "{lang:?} 无 release → 0");
        }
        // 已最新（tag 相同）
        let ctx = ctx_with("uptodate", Lang::Zh);
        let http = RouteHttp {
            routes: vec![(
                "releases/latest",
                200,
                r#"{"tag_name":"v0.1.0","assets":[]}"#.into(),
            )],
        };
        let code = run_with(
            &http,
            None,
            &never_downloader(),
            &ctx,
            UpdateArgs {
                check_only: true,
                yes: true,
                output: None,
            },
        )
        .await;
        assert_eq!(code, 0);
    }

    #[tokio::test]
    async fn found_and_download_roundtrip() {
        let dir = std::env::temp_dir().join(format!("quota-cli-upd-dl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = ctx_with("dl", Lang::Zh);
        let dl = FakeDownloader {
            url_frag: "setup.exe",
            bytes: vec![0x4d, 0x5a, 0x00],
            fail: false,
        };
        let code = run_with(
            &release_http(),
            None,
            &dl,
            &ctx,
            UpdateArgs {
                check_only: false,
                yes: true,
                output: Some(dir.clone()),
            },
        )
        .await;
        assert_eq!(code, 0);
        let saved = dir.join(local_installed_asset());
        assert_eq!(
            std::fs::read(&saved).unwrap(),
            vec![0x4d, 0x5a, 0x00],
            "二进制原样落盘"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn download_failure_is_transient_exit_two() {
        let ctx = ctx_with("dlfail", Lang::En);
        let dl = FakeDownloader {
            url_frag: "setup.exe",
            bytes: vec![],
            fail: true,
        };
        let code = run_with(
            &release_http(),
            None,
            &dl,
            &ctx,
            UpdateArgs {
                check_only: false,
                yes: true,
                output: None,
            },
        )
        .await;
        assert_eq!(code, 2, "网络类下载失败 → 2");
    }

    #[tokio::test]
    async fn check_error_transient_vs_parse_exit_codes() {
        let ctx = ctx_with("err", Lang::Zh);
        // 网络失败 → 2
        let http = RouteHttp { routes: vec![] }; // 无路由 → Network 错
        let code = run_with(
            &http,
            None,
            &never_downloader(),
            &ctx,
            UpdateArgs {
                check_only: true,
                yes: true,
                output: None,
            },
        )
        .await;
        assert_eq!(code, 2);
        // 解析失败 → 1
        let http = RouteHttp {
            routes: vec![("releases/latest", 200, "not json".into())],
        };
        let code = run_with(
            &http,
            None,
            &never_downloader(),
            &ctx,
            UpdateArgs {
                check_only: true,
                yes: true,
                output: None,
            },
        )
        .await;
        assert_eq!(code, 1);
    }

    /// 契约：双通道检测——直连网络失败且代理通道返回 release 时，
    /// 以代理结果为准正常走完检测（check_only → 0）。
    #[tokio::test]
    async fn dual_channel_direct_failure_falls_back_to_proxy() {
        let ctx = ctx_with("dual", Lang::Zh);
        let direct = RouteHttp { routes: vec![] }; // 无路由 → Network 错
        let code = run_with(
            &direct,
            Some(&release_http()),
            &never_downloader(),
            &ctx,
            UpdateArgs {
                check_only: true,
                yes: true,
                output: None,
            },
        )
        .await;
        assert_eq!(code, 0, "直连失败经代理成功应按成功处理");
    }

    #[test]
    fn cli_progress_formats_known_and_unknown_totals() {
        let known = format_cli_progress(
            Lang::En,
            DownloadProgress {
                downloaded_bytes: 5 * 1024 * 1024,
                total_bytes: Some(20 * 1024 * 1024),
                bytes_per_second: 2 * 1024 * 1024,
            },
        );
        assert_eq!(known, "Downloading… 5.0 MB / 20.0 MB · 2.0 MB/s · 25%");

        let unknown = format_cli_progress(
            Lang::Zh,
            DownloadProgress {
                downloaded_bytes: 1536,
                total_bytes: None,
                bytes_per_second: 0,
            },
        );
        assert_eq!(unknown, "下载中… 1.5 KB · 0 B/s");
    }

    fn never_downloader() -> FakeDownloader {
        FakeDownloader {
            url_frag: "\0",
            bytes: vec![],
            fail: true,
        }
    }

    // ---- GitHub OAuth 登录与条件更新（ETag 304 / 401 / 403 / login / logout）----

    type ScriptedStep = Box<
        dyn Fn(&HttpRequest) -> Result<quota_core::http::HttpResponseWithHeaders, HttpError>
            + Send
            + Sync,
    >;

    struct ScriptedHttp {
        steps: Mutex<std::collections::VecDeque<ScriptedStep>>,
        captured: Mutex<Vec<HttpRequest>>,
    }

    impl ScriptedHttp {
        fn new(steps: Vec<ScriptedStep>) -> Self {
            Self {
                steps: Mutex::new(steps.into()),
                captured: Mutex::new(Vec::new()),
            }
        }

        fn captured(&self) -> Vec<HttpRequest> {
            self.captured.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl HttpClient for ScriptedHttp {
        async fn execute(&self, req: HttpRequest) -> Result<HttpResponse, HttpError> {
            self.execute_with_headers(req).await.map(|r| r.response)
        }

        async fn execute_with_headers(
            &self,
            req: HttpRequest,
        ) -> Result<quota_core::http::HttpResponseWithHeaders, HttpError> {
            self.captured.lock().unwrap().push(req.clone());
            let step = self
                .steps
                .lock()
                .unwrap()
                .pop_front()
                .expect("ScriptedHttp 收到超出预期的请求");
            step(&req)
        }
    }

    fn resp_with_headers(
        status: u16,
        body: impl Into<String>,
        headers: Vec<(&str, &str)>,
    ) -> Result<quota_core::http::HttpResponseWithHeaders, HttpError> {
        Ok(quota_core::http::HttpResponseWithHeaders {
            response: HttpResponse {
                status,
                body: body.into(),
                raw: Vec::new(),
            },
            headers: headers
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        })
    }

    fn req_header<'a>(req: &'a HttpRequest, name: &str) -> Option<&'a str> {
        req.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn reject_github_user_probe(
        req: &HttpRequest,
    ) -> Result<quota_core::http::HttpResponseWithHeaders, HttpError> {
        assert_eq!(req.url, "https://api.github.com/user");
        assert!(req_header(req, "Authorization").is_some());
        resp_with_headers(401, r#"{"message":"Bad credentials"}"#, vec![])
    }

    fn fresh_ctx(tag: &str, lang: Lang) -> (Ctx, PathBuf) {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "quota-cli-upd-oauth-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = Ctx::with_store(
            dir.join("config.json"),
            Arc::new(quota_core::InMemoryStore::new()),
        )
        .with_lang(lang);
        (ctx, dir)
    }

    struct RecordingPacer {
        waits: Mutex<Vec<Duration>>,
        cancel_after: Option<usize>,
    }

    impl RecordingPacer {
        fn new() -> Self {
            Self {
                waits: Mutex::new(Vec::new()),
                cancel_after: None,
            }
        }

        fn cancel_at(index: usize) -> Self {
            Self {
                waits: Mutex::new(Vec::new()),
                cancel_after: Some(index),
            }
        }

        fn recorded(&self) -> Vec<Duration> {
            self.waits.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl PollPacer for RecordingPacer {
        async fn wait(&self, dur: Duration) -> bool {
            let mut waits = self.waits.lock().unwrap();
            let idx = waits.len();
            waits.push(dur);
            self.cancel_after != Some(idx)
        }
    }

    /// 契约：ETag 304 复用与 404 清理——首轮 200 持久化 update_cache.json，
    /// 次轮带 If-None-Match 命中 304 后用本地缓存还原出 Available 状态；
    /// 随后 404 NoRelease 清理缓存文件。
    #[tokio::test]
    async fn etag_304_reuses_cached_release_and_404_clears_cache() {
        let (ctx, dir) = fresh_ctx("etag304", Lang::Zh);
        let http = ScriptedHttp::new(vec![
            // 第 1 次：无 If-None-Match，200 + ETag
            Box::new(|req| {
                assert!(req_header(req, "If-None-Match").is_none());
                resp_with_headers(200, release_json(), vec![("ETag", "\"etag-999\"")])
            }),
            // 第 2 次：携带 If-None-Match，返回 304 Not Modified
            Box::new(|req| {
                assert_eq!(req_header(req, "If-None-Match"), Some("\"etag-999\""));
                resp_with_headers(304, "", vec![("ETag", "\"etag-999\"")])
            }),
            // 第 3 次：404 NoRelease → 清除本地 ETag 缓存
            Box::new(|req| {
                assert_eq!(req_header(req, "If-None-Match"), Some("\"etag-999\""));
                resp_with_headers(404, "", vec![])
            }),
        ]);

        let mut out1 = Vec::new();
        let mut err1 = Vec::new();
        let code1 = run_with_io(
            &http,
            None,
            &never_downloader(),
            &ctx,
            UpdateArgs {
                check_only: true,
                yes: true,
                output: None,
            },
            &mut out1,
            &mut err1,
        )
        .await;
        assert_eq!(code1, 0);
        assert!(
            String::from_utf8(out1).unwrap().contains("9.9.9"),
            "首轮 200 发现新版本"
        );
        assert!(
            update::load_update_etag_cache(&ctx.data_root()).is_some(),
            "首轮 200 应持久化 ETag 缓存"
        );

        let mut out2 = Vec::new();
        let mut err2 = Vec::new();
        let code2 = run_with_io(
            &http,
            None,
            &never_downloader(),
            &ctx,
            UpdateArgs {
                check_only: true,
                yes: true,
                output: None,
            },
            &mut out2,
            &mut err2,
        )
        .await;
        assert_eq!(code2, 0);
        assert!(
            String::from_utf8(out2).unwrap().contains("9.9.9"),
            "304 应通过 UpdateEtagCache::to_status 还原新版本状态"
        );

        let mut out3 = Vec::new();
        let mut err3 = Vec::new();
        let code3 = run_with_io(
            &http,
            None,
            &never_downloader(),
            &ctx,
            UpdateArgs {
                check_only: true,
                yes: true,
                output: None,
            },
            &mut out3,
            &mut err3,
        )
        .await;
        assert_eq!(code3, 0);
        assert!(
            update::load_update_etag_cache(&ctx.data_root()).is_none(),
            "NoRelease 时应清理 update_cache.json"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约：401 自动回退匿名；账户接口确认拒绝时持久化 invalid=true、输出失效提示；
    /// 后续再次检查不再发送失效 token。
    #[tokio::test]
    async fn auth_401_falls_back_anonymously_marks_invalid_and_skips_next_time() {
        let (ctx, dir) = fresh_ctx("401", Lang::Zh);
        let vault = ctx.open_vault().unwrap();
        let secret = "gho_expired_token_abcdef123456";
        quota_core::save_github_auth(&ctx.data_root(), &vault, secret, Some("octocat".into()))
            .unwrap();

        let http = ScriptedHttp::new(vec![
            // 第 1 次携带 Bearer → 401
            Box::new(move |req| {
                assert_eq!(
                    req_header(req, "Authorization"),
                    Some(format!("Bearer {secret}").as_str())
                );
                resp_with_headers(401, r#"{"message":"Bad credentials"}"#, vec![])
            }),
            // 自动去头匿名回退 → 200
            Box::new(|req| {
                assert!(req_header(req, "Authorization").is_none());
                resp_with_headers(200, release_json(), vec![])
            }),
            Box::new(reject_github_user_probe),
            // 下一轮检查因磁盘已标 invalid → 直接匿名（不再带 Authorization）
            Box::new(|req| {
                assert!(req_header(req, "Authorization").is_none());
                resp_with_headers(200, release_json(), vec![])
            }),
        ]);

        let mut out1 = Vec::new();
        let mut err1 = Vec::new();
        let code1 = run_with_io(
            &http,
            None,
            &never_downloader(),
            &ctx,
            UpdateArgs {
                check_only: true,
                yes: true,
                output: None,
            },
            &mut out1,
            &mut err1,
        )
        .await;
        assert_eq!(code1, 0, "匿名回退成功应退出 0");
        let err1_str = String::from_utf8(err1).unwrap();
        assert!(
            err1_str.contains("quota update login"),
            "应提示用户重新登录：{err1_str}"
        );
        assert!(
            !err1_str.contains(secret),
            "错误/提示绝不可泄露明文 token：{err1_str}"
        );
        let saved = quota_core::load_github_auth(&ctx.data_root())
            .unwrap()
            .unwrap();
        assert!(saved.invalid, "磁盘记录应被标记 invalid=true");
        assert_eq!(saved.login.as_deref(), Some("octocat"), "login 字段保留");

        // 第二轮：不发 Authorization，不重复报失效提示
        let mut out2 = Vec::new();
        let mut err2 = Vec::new();
        let code2 = run_with_io(
            &http,
            None,
            &never_downloader(),
            &ctx,
            UpdateArgs {
                check_only: true,
                yes: true,
                output: None,
            },
            &mut out2,
            &mut err2,
        )
        .await;
        assert_eq!(code2, 0);
        assert!(
            String::from_utf8(err2).unwrap().is_empty(),
            "已标记 invalid 后不应重复刷失效提示"
        );
        assert_eq!(http.captured().len(), 4, "两轮检测只追加一次账户接口复核");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约：密文对当前主密钥不可解密时立即标记 invalid 并走匿名检查，同时输出失效提示。
    #[tokio::test]
    async fn undecryptable_auth_marks_invalid_and_falls_back_anonymously() {
        let (ctx, dir) = fresh_ctx("decrypt-fail", Lang::En);
        let other_vault = quota_core::Vault::open(&quota_core::InMemoryStore::new()).unwrap();
        quota_core::save_github_auth(
            &ctx.data_root(),
            &other_vault,
            "gho_other_machine_token_999",
            Some("other".into()),
        )
        .unwrap();

        let http = ScriptedHttp::new(vec![Box::new(|req| {
            assert!(
                req_header(req, "Authorization").is_none(),
                "解密失败后必须匿名请求"
            );
            resp_with_headers(200, release_json(), vec![])
        })]);

        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_with_io(
            &http,
            None,
            &never_downloader(),
            &ctx,
            UpdateArgs {
                check_only: true,
                yes: true,
                output: None,
            },
            &mut out,
            &mut err,
        )
        .await;
        assert_eq!(code, 0);
        assert!(
            quota_core::load_github_auth(&ctx.data_root())
                .unwrap()
                .unwrap()
                .invalid,
            "解密失败应持久化 invalid=true"
        );
        let err_str = String::from_utf8(err).unwrap();
        assert!(
            err_str.contains("quota update login"),
            "英文失效提示应引导重新登录：{err_str}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约：403 限流引导——未登录或确认令牌失效时附带 `quota update login` 引导；
    /// 已处于有效登录态遇 403 限流时不误导重复登录。
    #[tokio::test]
    async fn rate_limit_403_shows_login_hint_only_when_unauthenticated() {
        let rate_limit_body = r#"{"message":"API rate limit exceeded for 1.2.3.4."}"#;

        // 1. 匿名遇 403 限流（中英双语）→ 退出码 2 + 引导文案
        for lang in [Lang::Zh, Lang::En] {
            let (ctx, dir) = fresh_ctx("403-anon", lang);
            let http = ScriptedHttp::new(vec![Box::new(move |_| {
                resp_with_headers(403, rate_limit_body, vec![])
            })]);
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code = run_with_io(
                &http,
                None,
                &never_downloader(),
                &ctx,
                UpdateArgs {
                    check_only: true,
                    yes: true,
                    output: None,
                },
                &mut out,
                &mut err,
            )
            .await;
            assert_eq!(code, 2, "{lang:?} 403 限流为瞬时退出码 2");
            let err_str = String::from_utf8(err).unwrap();
            assert!(
                err_str.contains("quota update login"),
                "{lang:?} 匿名 403 限流应提示登录：{err_str}"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        // 2. 账户接口确认拒绝，且匿名补查遇 403 限流 → 失效提示 + 限流登录引导
        let (ctx, dir) = fresh_ctx("401-then-403", Lang::Zh);
        let vault = ctx.open_vault().unwrap();
        quota_core::save_github_auth(&ctx.data_root(), &vault, "gho_dead_token_123", None).unwrap();
        let http = ScriptedHttp::new(vec![
            Box::new(|_| resp_with_headers(401, r#"{"message":"Bad credentials"}"#, vec![])),
            Box::new(move |_| resp_with_headers(403, rate_limit_body, vec![])),
            Box::new(reject_github_user_probe),
        ]);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_with_io(
            &http,
            None,
            &never_downloader(),
            &ctx,
            UpdateArgs {
                check_only: true,
                yes: true,
                output: None,
            },
            &mut out,
            &mut err,
        )
        .await;
        assert_eq!(code, 2);
        assert!(
            quota_core::load_github_auth(&ctx.data_root())
                .unwrap()
                .unwrap()
                .invalid
        );
        let err_str = String::from_utf8(err).unwrap();
        assert!(err_str.contains(t(Lang::Zh, T::UpdateAuthInvalidated)));
        assert!(err_str.contains(t(Lang::Zh, T::UpdateRateLimitLoginHint)));
        let _ = std::fs::remove_dir_all(&dir);

        // 3. 有效登录态遇 403 限流 → 退出码 2，不出现匿名限流登录引导
        let (ctx, dir) = fresh_ctx("403-authed", Lang::En);
        let vault = ctx.open_vault().unwrap();
        quota_core::save_github_auth(&ctx.data_root(), &vault, "gho_valid_token_456", None)
            .unwrap();
        let http = ScriptedHttp::new(vec![Box::new(move |req| {
            assert!(req_header(req, "Authorization").is_some());
            resp_with_headers(403, rate_limit_body, vec![])
        })]);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_with_io(
            &http,
            None,
            &never_downloader(),
            &ctx,
            UpdateArgs {
                check_only: true,
                yes: true,
                output: None,
            },
            &mut out,
            &mut err,
        )
        .await;
        assert_eq!(code, 2);
        let err_str = String::from_utf8(err).unwrap();
        assert!(
            !err_str.contains("quota update login"),
            "有效登录态不应误导用户重新登录：{err_str}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn unconfirmed_401_then_rate_limit_does_not_ask_to_relogin() {
        let (ctx, dir) = fresh_ctx("unconfirmed-401", Lang::Zh);
        let vault = ctx.open_vault().unwrap();
        let saved =
            quota_core::save_github_auth(&ctx.data_root(), &vault, "gho_mock_token", None).unwrap();
        let http = ScriptedHttp::new(vec![
            Box::new(|_| resp_with_headers(401, r#"{"message":"Bad credentials"}"#, vec![])),
            Box::new(|_| {
                resp_with_headers(403, r#"{"message":"API rate limit exceeded"}"#, vec![])
            }),
            Box::new(|req| {
                assert_eq!(req.url, "https://api.github.com/user");
                Err(HttpError::Timeout)
            }),
        ]);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_with_io(
            &http,
            None,
            &never_downloader(),
            &ctx,
            UpdateArgs {
                check_only: true,
                yes: true,
                output: None,
            },
            &mut out,
            &mut err,
        )
        .await;
        let local_record = quota_core::load_github_auth(&ctx.data_root()).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let err = String::from_utf8(err).unwrap();
        assert_eq!(code, 2);
        assert!(local_record == Some(saved), "复核超时后应保留现有授权");
        assert!(err.contains("HTTP 403"));
        assert!(
            !err.contains("quota update login"),
            "已保存授权，不能误导重复登录"
        );
    }

    /// 契约：`quota update login` 完整 Device Flow——遵守 interval 与 SlowDown 退避、
    /// 拉取用户名、加密落盘、文本带 @login、`--json` 仅含 authenticated/login 且绝不泄露 token。
    #[tokio::test]
    async fn login_device_flow_handles_slow_down_saves_encrypted_and_json_never_leaks_token() {
        let token = "gho_superSecretLoginToken_987654321";
        let device_code = "dc_secret_device_code_xyz";

        // 文本模式：Pending -> SlowDown(10) -> SlowDown(None -> +5=15) -> Authorized -> /user
        let (ctx, dir) = fresh_ctx("login-text", Lang::Zh);
        let http = ScriptedHttp::new(vec![
            Box::new(move |_| {
                resp_with_headers(
                    200,
                    format!(
                        r#"{{"device_code":"{device_code}","user_code":"WDJB-MJHT","verification_uri":"https://github.com/login/device","expires_in":900,"interval":5}}"#
                    ),
                    vec![],
                )
            }),
            Box::new(|_| resp_with_headers(200, r#"{"error":"authorization_pending"}"#, vec![])),
            Box::new(|_| resp_with_headers(200, r#"{"error":"slow_down","interval":10}"#, vec![])),
            Box::new(|_| resp_with_headers(200, r#"{"error":"slow_down"}"#, vec![])),
            Box::new(move |_| {
                resp_with_headers(
                    200,
                    format!(
                        r#"{{"access_token":"{token}","expires_in":28800,"refresh_token":"cli_renewal_test","refresh_token_expires_in":15897600}}"#
                    ),
                    vec![],
                )
            }),
            Box::new(|_| resp_with_headers(200, r#"{"login":"octocat"}"#, vec![])),
        ]);
        let pacer = RecordingPacer::new();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_login_with(
            &LoginSession {
                direct: &http,
                proxied: None,
                ctx: &ctx,
                json: false,
                client_id: "Ov23test",
                pacer: &pacer,
            },
            &mut out,
            &mut err,
        )
        .await;
        assert_eq!(code, 0);
        assert_eq!(
            pacer.recorded(),
            vec![
                Duration::from_secs(5),
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(15),
            ],
            "必须严格遵守初始 interval 与 SlowDown 退避"
        );
        let out_str = String::from_utf8(out).unwrap();
        assert!(out_str.contains("WDJB-MJHT"), "应打印 user_code：{out_str}");
        assert!(
            out_str.contains("https://github.com/login/device"),
            "应打印验证链接：{out_str}"
        );
        assert!(out_str.contains("@octocat"), "应展示 @login：{out_str}");
        assert!(!out_str.contains(token), "stdout 绝不可泄露明文 token");
        assert!(
            !out_str.contains(device_code),
            "stdout 绝不可泄露 device_code"
        );

        // 磁盘密文校验 + 回读解密校验
        let raw_file =
            std::fs::read_to_string(quota_core::github_auth_path(&ctx.data_root())).unwrap();
        assert!(!raw_file.contains(token), "磁盘文件绝不可含明文 token");
        let json: serde_json::Value = serde_json::from_str(&raw_file).unwrap();
        assert!(
            json["renewal"]["refresh_token_enc"]
                .as_str()
                .is_some_and(|v| v.starts_with("v1:"))
        );
        assert_eq!(json["renewal"]["client_id"], "Ov23test");
        assert!(!raw_file.contains("cli_renewal_test") && !out_str.contains("cli_renewal_test"));
        let rec = quota_core::load_github_auth(&ctx.data_root())
            .unwrap()
            .unwrap();
        assert_eq!(rec.login.as_deref(), Some("octocat"));
        assert!(!rec.invalid);
        let decrypted = quota_core::decrypt_github_token(&rec, &ctx.open_vault().unwrap()).unwrap();
        assert_eq!(decrypted.as_str(), token);
        let _ = std::fs::remove_dir_all(&dir);

        // --json 模式 + /user 失败降级 None
        let (ctx, dir) = fresh_ctx("login-json", Lang::En);
        let http = ScriptedHttp::new(vec![
            Box::new(move |_| {
                resp_with_headers(
                    200,
                    format!(
                        r#"{{"device_code":"{device_code}","user_code":"ABCD-1234","verification_uri":"https://github.com/login/device","expires_in":900,"interval":5}}"#
                    ),
                    vec![],
                )
            }),
            Box::new(move |_| {
                resp_with_headers(200, format!(r#"{{"access_token":"{token}"}}"#), vec![])
            }),
            Box::new(|_| Err(HttpError::Network("user api down".into()))),
        ]);
        let pacer = RecordingPacer::new();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_login_with(
            &LoginSession {
                direct: &http,
                proxied: None,
                ctx: &ctx,
                json: true,
                client_id: "Ov23test",
                pacer: &pacer,
            },
            &mut out,
            &mut err,
        )
        .await;
        assert_eq!(code, 0, "/user 失败应降级 login=None，不阻断登录");
        let out_str = String::from_utf8(out).unwrap();
        let err_str = String::from_utf8(err).unwrap();
        assert!(
            err_str.contains("ABCD-1234"),
            "--json 模式指引应输出到 stderr 避免污染 stdout：{err_str}"
        );
        let parsed: serde_json::Value =
            serde_json::from_str(&out_str).expect("--json 模式 stdout 须为纯净合法 JSON");
        assert_eq!(
            parsed,
            serde_json::json!({"authenticated": true, "login": null})
        );
        assert!(!out_str.contains(token));
        assert!(!out_str.contains(device_code));
        assert!(!err_str.contains(token));
        assert!(!err_str.contains(device_code));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约：`quota update login` 拒绝 / 过期（含本地 expires_in 超时）/ 协议失败 / 取消 / 网络瞬时错误退出码。
    #[tokio::test]
    async fn login_failure_and_cancellation_exit_codes() {
        let device_json = r#"{"device_code":"dc_fail_123","user_code":"FAIL-0001","verification_uri":"https://github.com/login/device","expires_in":10,"interval":5}"#;

        // 1. Denied → 1
        let (ctx, dir) = fresh_ctx("login-denied", Lang::Zh);
        let http = ScriptedHttp::new(vec![
            Box::new(move |_| resp_with_headers(200, device_json, vec![])),
            Box::new(|_| resp_with_headers(200, r#"{"error":"access_denied"}"#, vec![])),
        ]);
        let pacer = RecordingPacer::new();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_login_with(
            &LoginSession {
                direct: &http,
                proxied: None,
                ctx: &ctx,
                json: false,
                client_id: "Ov23test",
                pacer: &pacer,
            },
            &mut out,
            &mut err,
        )
        .await;
        assert_eq!(code, 1);
        assert!(
            quota_core::load_github_auth(&ctx.data_root())
                .unwrap()
                .is_none()
        );
        let _ = std::fs::remove_dir_all(&dir);

        // 2. 本地 expires_in=10 超时（两轮 5s Pending 后第三轮超过 10s）→ 1
        let (ctx, dir) = fresh_ctx("login-timeout", Lang::En);
        let http = ScriptedHttp::new(vec![
            Box::new(move |_| resp_with_headers(200, device_json, vec![])),
            Box::new(|_| resp_with_headers(200, r#"{"error":"authorization_pending"}"#, vec![])),
            Box::new(|_| resp_with_headers(200, r#"{"error":"authorization_pending"}"#, vec![])),
        ]);
        let pacer = RecordingPacer::new();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_login_with(
            &LoginSession {
                direct: &http,
                proxied: None,
                ctx: &ctx,
                json: false,
                client_id: "Ov23test",
                pacer: &pacer,
            },
            &mut out,
            &mut err,
        )
        .await;
        assert_eq!(code, 1);
        assert_eq!(pacer.recorded().len(), 2, "超过 expires_in 后立即停止轮询");
        assert!(String::from_utf8(err).unwrap().contains("expired"));
        let _ = std::fs::remove_dir_all(&dir);

        // 3. Ctrl+C 取消 → 1
        let (ctx, dir) = fresh_ctx("login-cancel", Lang::Zh);
        let http = ScriptedHttp::new(vec![Box::new(move |_| {
            resp_with_headers(200, device_json, vec![])
        })]);
        let pacer = RecordingPacer::cancel_at(0);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_login_with(
            &LoginSession {
                direct: &http,
                proxied: None,
                ctx: &ctx,
                json: false,
                client_id: "Ov23test",
                pacer: &pacer,
            },
            &mut out,
            &mut err,
        )
        .await;
        assert_eq!(code, 1);
        assert!(String::from_utf8(err).unwrap().contains("已取消"));
        let _ = std::fs::remove_dir_all(&dir);

        // 4. 网络错误 → 瞬时退出码 2；HTTP 400 → 确定性退出码 1
        let (ctx, dir) = fresh_ctx("login-neterr", Lang::En);
        let http = ScriptedHttp::new(vec![Box::new(|_| {
            Err(HttpError::Network("dns failed".into()))
        })]);
        let pacer = RecordingPacer::new();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_login_with(
            &LoginSession {
                direct: &http,
                proxied: None,
                ctx: &ctx,
                json: false,
                client_id: "Ov23test",
                pacer: &pacer,
            },
            &mut out,
            &mut err,
        )
        .await;
        assert_eq!(code, 2, "网络错误应返回瞬时退出码 2");
        let _ = std::fs::remove_dir_all(&dir);

        let (ctx, dir) = fresh_ctx("login-400", Lang::En);
        let http = ScriptedHttp::new(vec![Box::new(|_| {
            resp_with_headers(400, r#"{"error":"invalid_request"}"#, vec![])
        })]);
        let pacer = RecordingPacer::new();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_login_with(
            &LoginSession {
                direct: &http,
                proxied: None,
                ctx: &ctx,
                json: false,
                client_id: "Ov23test",
                pacer: &pacer,
            },
            &mut out,
            &mut err,
        )
        .await;
        assert_eq!(code, 1, "HTTP 400 属确定性错误应返回 1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约：`quota update logout`——已登录清除并返回 cleared=true；未登录幂等返回 cleared=false。
    #[test]
    fn logout_clears_auth_and_reports_state_text_and_json() {
        let (ctx, dir) = fresh_ctx("logout", Lang::Zh);
        let vault = ctx.open_vault().unwrap();
        quota_core::save_github_auth(
            &ctx.data_root(),
            &vault,
            "gho_logout_123456",
            Some("u".into()),
        )
        .unwrap();

        // 已登录 → 文本模式
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(run_logout_with(&ctx, false, &mut out, &mut err), 0);
        assert!(String::from_utf8(out).unwrap().contains("已退出"));
        assert!(
            quota_core::load_github_auth(&ctx.data_root())
                .unwrap()
                .is_none()
        );

        // 再次执行（未登录）→ 文本模式
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(run_logout_with(&ctx, false, &mut out, &mut err), 0);
        assert!(String::from_utf8(out).unwrap().contains("未登录"));

        // --json 模式（已登录与未登录两态）
        quota_core::save_github_auth(&ctx.data_root(), &vault, "gho_logout_789", None).unwrap();
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(run_logout_with(&ctx, true, &mut out, &mut err), 0);
        let j1: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(
            j1,
            serde_json::json!({"authenticated": false, "cleared": true})
        );

        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(run_logout_with(&ctx, true, &mut out, &mut err), 0);
        let j2: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(
            j2,
            serde_json::json!({"authenticated": false, "cleared": false})
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约（S3 并发防竞态）：旧 token 在途收到 401 期间，若并发重新登录写入了新 token，
    /// CAS 拦截绝不误将新 token 标为 invalid，也不向用户误报授权失效。
    #[tokio::test]
    async fn concurrent_relogin_during_401_does_not_invalidate_new_token() {
        let (ctx, dir) = fresh_ctx("401-cas", Lang::Zh);
        let vault = ctx.open_vault().unwrap();
        let data_root = ctx.data_root();
        quota_core::save_github_auth(&data_root, &vault, "gho_old_token_111", Some("old".into()))
            .unwrap();

        let data_root_for_step = data_root.clone();
        let vault_for_step = ctx.open_vault().unwrap();
        let http = ScriptedHttp::new(vec![
            // 在途旧请求收到 401 时，模拟并发重新登录已落盘新 token
            Box::new(move |_| {
                quota_core::save_github_auth(
                    &data_root_for_step,
                    &vault_for_step,
                    "gho_fresh_token_222",
                    Some("fresh".into()),
                )
                .unwrap();
                resp_with_headers(401, r#"{"message":"Bad credentials"}"#, vec![])
            }),
            // 匿名回退返回 200
            Box::new(|_| resp_with_headers(200, release_json(), vec![])),
            Box::new(reject_github_user_probe),
        ]);

        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_with_io(
            &http,
            None,
            &never_downloader(),
            &ctx,
            UpdateArgs {
                check_only: true,
                yes: true,
                output: None,
            },
            &mut out,
            &mut err,
        )
        .await;
        assert_eq!(code, 0);
        let saved = quota_core::load_github_auth(&data_root).unwrap().unwrap();
        assert!(!saved.invalid, "新 token 绝不可被旧请求 401 误标失效");
        assert_eq!(saved.login.as_deref(), Some("fresh"));
        assert!(
            String::from_utf8(err).unwrap().is_empty(),
            "新 token 仍有效时不应向用户误报失效提示"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约：未登录时 `check_update_with_state` 按需跳过 vault 打开，不无谓触碰凭据库。
    #[tokio::test]
    async fn anonymous_check_does_not_touch_vault() {
        struct PanicStore;
        impl quota_core::SecretStore for PanicStore {
            fn get(&self) -> Result<Option<Vec<u8>>, quota_core::vault::VaultError> {
                panic!("未登录场景不得触碰凭据库")
            }
            fn set(&self, _key: &[u8]) -> Result<(), quota_core::vault::VaultError> {
                panic!("未登录场景不得触碰凭据库")
            }
        }

        let dir =
            std::env::temp_dir().join(format!("quota-cli-upd-novault-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = Ctx::with_store(dir.join("config.json"), Arc::new(PanicStore));
        let report = check_update_with_state(&release_http(), None, &ctx, None).await;
        assert!(matches!(report.result, Ok(UpdateStatus::Available { .. })));
        assert!(!report.auth_invalidated);
        assert!(!report.used_valid_auth);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
