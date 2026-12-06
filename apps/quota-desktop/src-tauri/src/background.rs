//! Android 后台刷新编排核（C 项，WorkManager Worker 经 JNI 调入）。
//!
//! 无 AppHandle/tauri runtime——WorkManager 冷启动拉起已死进程时
//! MainActivity 与 tauri run() 均不执行，本模块必须完全自足：按传入
//! dataDir 现开 vault/engine/settings/history；结果只落 history.db
//! （不碰内存 results 与 cache.json——避免与前台实例双写竞态，卡片
//! 数值回前台由既有轮询/聚焦刷新追上）；低余额/恢复边沿判定与前台命令
//! 路径共享 [`crate::state::LOW_BALANCE_NOTIFIED`] 全局静态及其磁盘镜像
//! `alert_state.json`（恢复消息落盘，前台启动或恢复可见时读取）。
//! 通知只由同一提交守卫下验票后同步调用 Kotlin 送达；若已回前台，
//! 尚未送达的有效边沿交给应用内消息中心。
//!
//! 决策与组装纯函数全平台编译（host 单测）；IO 编排与 JNI 导出仅
//! android 编译（模拟器/CI android-preview 验收）。

use crate::alert_state::BalanceNotice;
use crate::commands::{BalanceAlertAction, deliver_pending_balance_alert, remember_balance_alert};
use crate::state::{CommitTarget, DataDirCommitGuard, DataPaths, QueryTicket};
use quota_core::{AppConfig, ProviderEntry, UsageData};

/// 仅保存本轮可能送达的票据，不传未经最终核验的通知文本。
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) struct NotificationCandidate {
    id: String,
    ticket: QueryTicket,
}

/// 后台刷新单轮决策（纯函数，host 单测；生产消费方在 android 模块，
/// host 侧仅测试使用故 allow(dead_code)，先例同 MESSAGES_CHANNEL_ID）：
/// - `refresh`：`background_refresh_enabled` 关闭时整体跳过（用户关
///   后台刷新的核心诉求是别偷跑流量，查询本身也不做）；
/// - `judge_alerts`：边沿判定路径成立条件 = 后台，**与系统通知开关
///   解耦**（#132 修复）——恢复消息与低额度登记始终判定并落盘
///   （「恢复消息始终进软件通知中心」的票面口径，桌面同场景 emit
///   照达的对称面），开关只拦系统 toast；
/// - `notify`：系统通知路径成立条件 = 系统通知开 && 应用后台（调用侧已把
///   「未校准」坍缩为后台）。Worker 可能在应用前台时被调度（15 分钟
///   周期到了而用户正开着 app）——查询照做写历史（无打扰），通知与
///   低余额边沿判定都留给前端轮询路径（红点归前台，否则 Worker 抢先
///   登记全局会吞掉前台的首次达标提醒）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackgroundDecision {
    pub refresh: bool,
    pub judge_alerts: bool,
    pub notify: bool,
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn decide_background_refresh(
    background_refresh_enabled: bool,
    notifications_enabled: bool,
    app_foreground: bool,
) -> BackgroundDecision {
    BackgroundDecision {
        refresh: background_refresh_enabled,
        judge_alerts: !app_foreground,
        notify: notifications_enabled && !app_foreground,
    }
}

/// 单条目提醒判定的输入束。
struct BalanceAlertJob<'a> {
    paths: &'a DataPaths,
    entry: &'a ProviderEntry,
    data: &'a [UsageData],
    low_threshold: u8,
    recovery_threshold: u8,
    at: u64,
}

/// 低额度/恢复边沿判定：恢复事件额外落盘（#132），不受系统通知开关影响。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn evaluate_background_alert(job: BalanceAlertJob<'_>) -> BalanceAlertAction {
    /// Worker 侧落盘失败的日志来源前缀（与前台路径共用
    /// alert_state::commit_alert_edge_with_windows_quietly 单一实现，以前缀区分）。
    const LOG_SOURCE: &str = "后台刷新：";
    let BalanceAlertJob {
        paths,
        entry,
        data,
        low_threshold,
        recovery_threshold,
        at,
    } = job;
    crate::commands::evaluate_and_commit_balance_alert(
        &paths.alert_state(),
        LOG_SOURCE,
        entry,
        Some((&entry.name, at)),
        None,
        data,
        low_threshold,
        recovery_threshold,
    )
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn deliver_background_balance_alert(
    guard: &DataDirCommitGuard,
    paths: &DataPaths,
    candidate: &NotificationCandidate,
    is_foreground: impl FnOnce() -> bool,
    send: impl FnOnce(&BalanceNotice, crate::i18n::Lang) -> bool,
) -> bool {
    deliver_pending_balance_alert(guard, paths, &candidate.id, candidate.ticket, |notice| {
        let settings = crate::settings::Settings::load(&paths.settings());
        let decision = decide_background_refresh(
            settings.background_refresh_enabled,
            settings.notifications_enabled,
            is_foreground(),
        );
        if decision.refresh
            && decision.notify
            && send(notice, crate::i18n::Lang::parse(&settings.language))
        {
            crate::commands::BalanceDelivery::SystemNotification {
                handoff_to_message_center: false,
            }
        } else {
            crate::commands::BalanceDelivery::NotDelivered
        }
    })
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn is_app_foreground_live() -> bool {
    crate::state::APP_FOREGROUND_CALIBRATED.load(std::sync::atomic::Ordering::Relaxed)
        && crate::state::APP_FOREGROUND.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BackgroundCommitOutcome {
    Committed { alert_evaluated: bool },
    RejectedStale,
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) struct BackgroundCommitJob<'a> {
    pub guard: &'a DataDirCommitGuard,
    pub paths: &'a DataPaths,
    pub history: &'a quota_core::HistoryStore,
    pub baseline_entry: &'a ProviderEntry,
    pub ticket: QueryTicket,
    pub data: &'a [UsageData],
    pub at: u64,
}

fn live_background_entry<'a>(
    cfg: &'a AppConfig,
    baseline: &ProviderEntry,
) -> Option<&'a ProviderEntry> {
    cfg.providers.iter().find(|live| {
        live.id == baseline.id
            && live.enabled
            && crate::commands::source_fingerprint(baseline)
                == crate::commands::source_fingerprint(live)
    })
}

/// Worker 单条目查询结果提交（M8）：通过 `DataDirCommitGuard` 的目录级读写屏障、
/// 条目互斥锁、提交前实时 `AppConfig`（仍在配置中且启用、且未变更查询源）与
/// 序号票据校验后再落历史库；并在即将判定低额/恢复提醒前重读实时前后台状态与
/// 实时 `Settings`，避免与清库/导入/删改/回前台窗口期竞态。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn commit_background_entry_result<F>(
    job: BackgroundCommitJob<'_>,
    is_foreground_fn: F,
    fresh: &mut Vec<NotificationCandidate>,
) -> BackgroundCommitOutcome
where
    F: FnOnce() -> bool,
{
    let BackgroundCommitJob {
        guard,
        paths,
        history,
        baseline_entry,
        ticket,
        data,
        at,
    } = job;
    let _barrier = guard.barrier.read().unwrap_or_else(|p| p.into_inner());
    let entry_lock = guard.tracker.entry_lock(&baseline_entry.id);
    let _entry_guard = entry_lock.lock().unwrap_or_else(|p| p.into_inner());

    let Ok(live_cfg) = AppConfig::load(&paths.config()) else {
        return BackgroundCommitOutcome::RejectedStale;
    };
    let Some(live_entry) = live_background_entry(&live_cfg, baseline_entry) else {
        return BackgroundCommitOutcome::RejectedStale;
    };
    let history_accepted =
        guard
            .tracker
            .accept_and_commit(&baseline_entry.id, ticket, CommitTarget::History);
    if history_accepted && let Err(e) = history.record(&baseline_entry.id, data, at) {
        log::warn!("后台刷新：历史写入失败（{}）：{e}", baseline_entry.id);
    }

    let live_settings = crate::settings::Settings::load(&paths.settings());
    let live_decision = decide_background_refresh(
        live_settings.background_refresh_enabled,
        live_settings.notifications_enabled,
        is_foreground_fn(),
    );
    let alert_evaluated = live_decision.refresh
        && live_decision.judge_alerts
        && guard
            .tracker
            .accept_and_commit(&baseline_entry.id, ticket, CommitTarget::Alert);
    if alert_evaluated {
        let action = evaluate_background_alert(BalanceAlertJob {
            paths,
            entry: live_entry,
            data,
            low_threshold: live_settings.low_balance_remaining_percent,
            recovery_threshold: live_settings.balance_recovery_threshold_percent,
            at,
        });
        if remember_balance_alert(guard, baseline_entry, ticket, action, at) {
            fresh.push(NotificationCandidate {
                id: live_entry.id.clone(),
                ticket,
            });
        }
    }

    if history_accepted || alert_evaluated {
        BackgroundCommitOutcome::Committed { alert_evaluated }
    } else {
        BackgroundCommitOutcome::RejectedStale
    }
}

#[cfg(any(target_os = "android", test))]
enum BackgroundQueryGate {
    Disabled,
    Stale,
    Ready(QueryTicket),
}

/// 派发前在提交屏障和条目锁内复核实时资格，与导入、删除、编辑串行。
/// 锁只覆盖派发判定，不等待网络；重试沿用首发票据。
#[cfg(any(target_os = "android", test))]
fn background_query_gate(
    paths: &DataPaths,
    guard: &DataDirCommitGuard,
    baseline: &ProviderEntry,
    engine_route: (Option<&str>, Option<u16>),
    retry: Option<QueryTicket>,
) -> BackgroundQueryGate {
    let _barrier = guard.barrier.read().unwrap_or_else(|p| p.into_inner());
    let entry_lock = guard.tracker.entry_lock(&baseline.id);
    let _entry_guard = entry_lock.lock().unwrap_or_else(|p| p.into_inner());
    let live_settings = crate::settings::Settings::load(&paths.settings());
    if !live_settings.background_refresh_enabled {
        return BackgroundQueryGate::Disabled;
    }
    if baseline.use_proxy && live_settings.proxy_route() != engine_route {
        return BackgroundQueryGate::Stale;
    }
    let Ok(cfg) = AppConfig::load(&paths.config()) else {
        return BackgroundQueryGate::Stale;
    };
    if !live_background_entry(&cfg, baseline)
        .is_some_and(|live| live.use_proxy == baseline.use_proxy)
    {
        return BackgroundQueryGate::Stale;
    }
    match retry {
        None => BackgroundQueryGate::Ready(guard.tracker.issue_ticket(&baseline.id)),
        Some(ticket) if guard.tracker.is_config_current(&baseline.id, ticket) => {
            BackgroundQueryGate::Ready(ticket)
        }
        Some(_) => BackgroundQueryGate::Stale,
    }
}

/// 单轮查询串行运行，Worker 和宿主契约测试共用这一路径。
#[cfg(any(target_os = "android", test))]
async fn refresh_background_entries(
    paths: &DataPaths,
    guard: &DataDirCommitGuard,
    vault: &quota_core::Vault,
    engine: &quota_core::QueryEngine,
    engine_route: (Option<&str>, Option<u16>),
    history: &quota_core::HistoryStore,
    entries: &[ProviderEntry],
) -> Vec<NotificationCandidate> {
    let mut fresh = Vec::new();
    for entry in entries.iter().filter(|entry| {
        // 桌面 CLI 凭据条目在 Android 无凭据来源，跳过（同前台口径）。
        entry.enabled
            && !matches!(&entry.kind, quota_core::ProviderKind::Native { provider }
                if crate::commands::mobile_cli_provider_blocked("android", provider))
    }) {
        let ticket = match background_query_gate(paths, guard, entry, engine_route, None) {
            BackgroundQueryGate::Disabled => break,
            BackgroundQueryGate::Stale => continue,
            BackgroundQueryGate::Ready(ticket) => ticket,
        };
        // 查询失败不单独打点：core query_done 事件已含条目与错误分类（含重试）。
        if let Ok(data) = engine
            .query_with_retry_if(vault, entry, || {
                matches!(
                    background_query_gate(paths, guard, entry, engine_route, Some(ticket)),
                    BackgroundQueryGate::Ready(_)
                )
            })
            .await
        {
            let outcome = commit_background_entry_result(
                BackgroundCommitJob {
                    guard,
                    paths,
                    history,
                    baseline_entry: entry,
                    ticket,
                    data: &data,
                    at: crate::state::now_ms(),
                },
                is_app_foreground_live,
                &mut fresh,
            );
            if matches!(outcome, BackgroundCommitOutcome::RejectedStale) {
                log::debug!("后台刷新：跳过已过期查询结果（{}）", entry.id);
            }
        }
    }
    fresh
}

// ---- Android IO 编排与 JNI 导出（host 不编译，模拟器/CI 验收） ----------

#[cfg(target_os = "android")]
pub(crate) use android::schedule_background_work;

#[cfg(target_os = "android")]
mod android {
    use super::{
        deliver_background_balance_alert, is_app_foreground_live, refresh_background_entries,
    };
    use crate::i18n::Lang;
    use crate::settings::Settings;
    use crate::state::DataPaths;
    use quota_core::AppConfig;
    use std::path::Path;

    /// 单轮后台刷新（Worker 调入）：任何失败仅日志，Worker 无 UI 可透错。
    ///
    /// 冷启动场景（前台从未跑过）stderr 无处可去，此处幂等初始化滚动
    /// 日志是后台链路唯一的留痕通道（前台已装时为 no-op）。
    pub fn background_refresh_once(data_dir: &Path) {
        let Ok(paths) = DataPaths::new(Some(data_dir.to_path_buf())) else {
            return;
        };
        // 冷启动场景（前台从未跑过）stderr 无处可去，此处幂等初始化滚动
        // 日志是后台链路唯一的留痕通道（前台已装时为 no-op）
        if let Err(e) = quota_core::logging::rolling::init_logging(
            &paths.logs(),
            quota_core::logging::rolling::LOG_BASENAME_DESKTOP,
        ) {
            eprintln!("后台刷新：日志初始化失败（继续不留痕）：{e}");
        }
        let settings = Settings::load(&paths.settings());
        let lang = Lang::parse(&settings.language);
        crate::notification_android::ensure_balance_channel(&lang.notification_channel_name());
        if !settings.background_refresh_enabled {
            return;
        }
        // 自足构造查询上下文：vault（Keystore 经 ndk-context，Worker 侧
        // Kotlin 已先补调 initializeNdkContext）、引擎（代理主机/端口随
        // 设置）、历史库（WAL + busy_timeout 兜底与前台并发）
        let Ok(vault) = quota_core::Vault::open(&quota_core::KeyringStore::new()) else {
            log::warn!("后台刷新：保险库打开失败，本轮跳过");
            return;
        };
        let Ok(engine) = crate::state::build_engine(
            settings.update_proxy_host.as_deref(),
            settings.update_proxy_port,
        ) else {
            log::warn!("后台刷新：查询引擎构造失败，本轮跳过");
            return;
        };
        let Ok(history) = quota_core::HistoryStore::open(&paths.history()) else {
            log::warn!("后台刷新：历史库打开失败，本轮跳过");
            return;
        };
        let Ok(cfg) = AppConfig::load(&paths.config()) else {
            log::warn!("后台刷新：配置读取失败，本轮跳过");
            return;
        };
        let guard = crate::state::commit_guard_for_path(paths.root());
        // 低额度登记从磁盘灌入（#132 跨重启）：WorkManager 冷启动拉起的
        // 新进程里 LOW_BALANCE_NOTIFIED 为空，不灌入会把已处于低额度
        // （或已恢复待重新进入）的条目重复判定通知；并集语义不冲掉
        // 本进程（前台实例同进程）已有登记
        crate::alert_state::hydrate_low_balance_notified(&paths.alert_state());
        let fresh = tauri::async_runtime::block_on(refresh_background_entries(
            &paths,
            &guard,
            &vault,
            &engine,
            settings.proxy_route(),
            &history,
            &cfg.providers,
        ));
        // 每条消息在同步送达之前复核。失败或回前台不消耗待发边沿。
        for candidate in &fresh {
            deliver_background_balance_alert(
                &guard,
                &paths,
                candidate,
                is_app_foreground_live,
                |notice, lang| {
                    let (title, body) = crate::commands::balance_notification_text(notice, lang);
                    crate::notification_android::post_balance_notification(&title, &body)
                },
            );
        }
    }

    /// 调度接线：把 settings 的后台刷新开关/周期同步到 WorkManager
    /// （经 JNI 调 `BackgroundScheduler.schedule(Context, boolean, long)`，
    /// UPDATE 策略——间隔变更即时生效且保留周期对齐；开关关则
    /// cancelUniqueWork）。设置保存路径（persist_settings）与应用启动
    /// （setup Android 段）各调一次；失败仅日志——调度缺失仅表现为
    /// 后台不刷新，设置页开关状态不受影响。
    pub(crate) fn schedule_background_work(state: &crate::state::AppState) {
        let (enabled, interval) = {
            let s = state.settings.read().unwrap();
            (
                s.background_refresh_enabled,
                i64::from(s.background_refresh_interval_minutes),
            )
        };
        let scheduled = crate::apk_install::with_helper_class_named(
            "com.quotatray.android.BackgroundScheduler",
            |env, context, helper| {
                let ret = env
                    .call_static_method(
                        helper,
                        "schedule",
                        "(Landroid/content/Context;ZJ)Z",
                        &[
                            jni::objects::JValue::Object(context),
                            jni::objects::JValue::Bool(u8::from(enabled)),
                            jni::objects::JValue::Long(interval),
                        ],
                    )
                    .map_err(|e| format!("调用 BackgroundScheduler.schedule 失败：{e}"))?;
                ret.z().map_err(|e| format!("读取调度结果失败：{e}"))
            },
        );
        if let Err(e) = scheduled {
            log::warn!("后台刷新调度同步失败：{e}");
        }
    }

    /// JNI 导出：`Native.backgroundRefresh(dataDir: String)`
    /// （独立 object 的实例方法——companion 的 external fun 符号名含
    /// `$` 转义陷阱，独立 object 无此问题；类名/包名改动会
    /// UnsatisfiedLinkError，keep 规则锁定）。receiver 是 object 单例
    /// 实例而非类对象。
    ///
    /// **env 必须按值接收**（`mut env: JNIEnv`，jni 0.21 起 JNIEnv 为
    /// Copy，官方 ABI 模式）：`&mut JNIEnv` 会多一层指针间接，JVM 传入
    /// 的 `JNIEnv*` 被错解为 `JNIEnv**`，解引用读到 null——模拟器实证
    /// （2026-08-30）表现为所有 JNI 调用报 NullDeref("*JNIEnv")。
    ///
    /// panic 不得跨 FFI；get_string 失败可能挂起的 pending exception 返回前清除。
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_quotatray_android_Native_backgroundRefresh(
        mut env: jni::JNIEnv<'_>,
        _receiver: jni::objects::JObject<'_>,
        data_dir: jni::objects::JString<'_>,
    ) {
        use std::panic::AssertUnwindSafe;
        if std::panic::catch_unwind(AssertUnwindSafe(|| {
            let dir = env
                .get_string(&data_dir)
                .map_err(|e| e.to_string())
                .map(String::from)
                .map(|dir| background_refresh_once(Path::new(&dir)));
            if let Err(e) = dir {
                let _ = env.exception_clear();
                eprintln!("后台刷新：JNI 参数读取失败：{e}");
            }
        }))
        .is_err()
        {
            let _ = env.exception_clear();
            log::warn!("后台刷新：Rust 侧 panic 已捕获");
        }
    }
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;

    fn test_entry(id: &str) -> quota_core::ProviderEntry {
        quota_core::ProviderEntry {
            id: id.into(),
            name: "测试条目".into(),
            kind: quota_core::ProviderKind::Native {
                provider: "antigravity".into(),
            },
            enabled: true,
            api_key_enc: None,
            api_key2_enc: None,
            base_url: None,
            pricing: None,
            plan_variant: quota_core::PlanVariant::Auto,
            primary_metric: Default::default(),
            prefer_antigravity_cli: false,
            use_proxy: false,
            console_url: None,
            avatar: None,
            tray_window: None,
        }
    }

    /// 契约：决策矩阵——开关关整体不刷新（省流量是关它的核心诉求）；
    /// 刷新开时通知仅在「系统通知开 && 后台」时随刷新携带；边沿判定
    /// 路径只看后台（与通知开关解耦，#132 修复）。
    #[test]
    fn decide_background_refresh_matrix() {
        // 开关关：无论通知/前后台，整体跳过
        for notify in [true, false] {
            for fg in [true, false] {
                let d = decide_background_refresh(false, notify, fg);
                assert!(!d.refresh, "开关关不刷新（notify={notify} fg={fg}）");
            }
        }
        assert_eq!(
            decide_background_refresh(true, true, false),
            BackgroundDecision {
                refresh: true,
                judge_alerts: true,
                notify: true
            },
            "后台 + 通知开 → 判定并发通知"
        );
        assert!(
            !decide_background_refresh(true, true, true).notify,
            "前台不发（留前端路径产生红点）"
        );
        assert!(
            !decide_background_refresh(true, true, true).judge_alerts,
            "前台不做边沿判定（Worker 抢先登记会吞掉前台首次达标）"
        );
        assert!(
            !decide_background_refresh(true, false, false).notify,
            "通知开关关不发"
        );
        assert!(
            decide_background_refresh(true, false, false).judge_alerts,
            "通知开关关仍做边沿判定与落盘（恢复消息始终进软件通知中心）"
        );
        assert!(
            decide_background_refresh(true, false, true).refresh,
            "刷新本身只看后台刷新开关"
        );
    }

    struct WorkerHttp<F>(F);

    #[async_trait::async_trait]
    impl<F> quota_core::http::HttpClient for WorkerHttp<F>
    where
        F: Fn(String) -> Result<quota_core::http::HttpResponse, quota_core::http::HttpError>
            + Send
            + Sync,
    {
        async fn execute(
            &self,
            request: quota_core::http::HttpRequest,
        ) -> Result<quota_core::http::HttpResponse, quota_core::http::HttpError> {
            (self.0)(request.url)
        }
    }

    fn worker_entry(id: &str, vault: &quota_core::Vault) -> quota_core::ProviderEntry {
        let template = serde_json::from_value(serde_json::json!({
            "request": { "url": "{{baseUrl}}/balance" },
            "extract": { "remaining": "$.balance" }
        }))
        .unwrap();
        let mut entry = test_entry(id);
        entry.kind = quota_core::ProviderKind::Template(template);
        entry.base_url = Some(format!("https://{id}.example"));
        entry.set_api_key(vault, "fixture").unwrap();
        entry
    }

    fn worker_settings(paths: &DataPaths, enabled: bool) {
        crate::settings::Settings {
            background_refresh_enabled: enabled,
            ..Default::default()
        }
        .save(&paths.settings())
        .unwrap();
    }

    fn worker_config(paths: &DataPaths, entries: &[quota_core::ProviderEntry]) {
        quota_core::AppConfig {
            providers: entries.to_vec(),
            ..Default::default()
        }
        .save(&paths.config())
        .unwrap();
    }

    #[tokio::test]
    async fn worker_dispatch_rechecks_entries_changed_while_waiting() {
        use std::sync::{Arc, Mutex};

        let root = std::env::temp_dir().join(format!("qt-bg-live-dispatch-{}", std::process::id()));
        let paths = DataPaths::new(Some(root.clone())).unwrap();
        let guard = Arc::new(DataDirCommitGuard::default());
        let vault = quota_core::Vault::open(&quota_core::InMemoryStore::new()).unwrap();
        let history = quota_core::HistoryStore::open_in_memory().unwrap();
        let entries: Vec<_> = ["first", "removed", "disabled", "edited", "untouched"]
            .into_iter()
            .map(|id| worker_entry(id, &vault))
            .collect();
        worker_config(&paths, &entries);
        worker_settings(&paths, true);

        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let mock_paths = paths.clone();
        let mock_guard = Arc::clone(&guard);
        let mut live = entries.clone();
        live.remove(1);
        live[1].enabled = false;
        live[2].base_url = Some("https://new-source.example".into());
        let engine = quota_core::QueryEngine::new(
            Arc::new(WorkerHttp(move |url| {
                if url == "https://first.example/balance" {
                    mock_guard.with_config_write(|| {
                        worker_config(&mock_paths, &live);
                        for id in ["removed", "disabled", "edited"] {
                            mock_guard.tracker.bump_entry_rev(id, false);
                        }
                    });
                } else if url == "https://untouched.example/balance" {
                    // 开关变更不取消已发出的请求，其成功结果仍可落历史。
                    worker_settings(&mock_paths, false);
                }
                seen.lock().unwrap().push(url);
                Ok(quota_core::http::HttpResponse {
                    status: 200,
                    body: r#"{"balance":"9.0"}"#.into(),
                    raw: Vec::new(),
                })
            })),
            quota_core::DEFAULT_TIMEOUT,
        );
        refresh_background_entries(
            &paths,
            &guard,
            &vault,
            &engine,
            (None, None),
            &history,
            &entries,
        )
        .await;
        assert_eq!(
            *requests.lock().unwrap(),
            [
                "https://first.example/balance",
                "https://untouched.example/balance"
            ],
        );
        assert_eq!(history.export_rows().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn round3_worker_refuses_new_ticket_and_retry_on_obsolete_proxy() {
        let root = std::env::temp_dir().join(format!("qt-worker-route-{}", uuid::Uuid::new_v4()));
        let paths = DataPaths::new(Some(root.clone())).unwrap();
        let guard = DataDirCommitGuard::default();
        let mut routed = test_entry("routed");
        routed.use_proxy = true;
        let direct = test_entry("direct");
        worker_config(&paths, &[routed.clone(), direct.clone()]);
        worker_settings(&paths, true);
        let gate = |entry: &ProviderEntry, ticket| {
            background_query_gate(&paths, &guard, entry, (None, None), ticket)
        };
        let BackgroundQueryGate::Ready(old) = gate(&routed, None) else {
            panic!("初始路由相符")
        };
        let mut settings = crate::settings::Settings::load(&paths.settings());
        settings.update_proxy_port = Some(8123);
        settings.save(&paths.settings()).unwrap();
        assert!(matches!(gate(&routed, None), BackgroundQueryGate::Stale));
        assert!(matches!(
            gate(&routed, Some(old)),
            BackgroundQueryGate::Stale
        ));
        assert!(matches!(gate(&direct, None), BackgroundQueryGate::Ready(_)));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn worker_retry_rechecks_switch_during_backoff() {
        use quota_core::http::HttpError;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let root = std::env::temp_dir().join(format!("qt-bg-live-retry-{}", std::process::id()));
        let paths = DataPaths::new(Some(root.clone())).unwrap();
        let guard = DataDirCommitGuard::default();
        let vault = quota_core::Vault::open(&quota_core::InMemoryStore::new()).unwrap();
        let history = quota_core::HistoryStore::open_in_memory().unwrap();
        let entries = [
            worker_entry("first", &vault),
            worker_entry("second", &vault),
        ];
        worker_config(&paths, &entries);
        worker_settings(&paths, true);

        let requests = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&requests);
        let engine = quota_core::QueryEngine::new(
            Arc::new(WorkerHttp(move |_| {
                seen.fetch_add(1, Ordering::SeqCst);
                Err(HttpError::Timeout)
            })),
            quota_core::DEFAULT_TIMEOUT,
        );
        tokio::join!(
            refresh_background_entries(
                &paths,
                &guard,
                &vault,
                &engine,
                (None, None),
                &history,
                &entries
            ),
            async {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                assert_eq!(requests.load(Ordering::SeqCst), 1, "只在退避中关闭");
                worker_settings(&paths, false);
            },
        );
        assert_eq!(
            requests.load(Ordering::SeqCst),
            1,
            "退避后和后续条目都不再发起请求"
        );
        assert!(history.export_rows().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    /// 契约（#132 修复）：系统通知开关关闭且应用后台时，恢复事件仍判定、
    /// 待展示消息仍落盘（前台下次启动进软件通知中心），仅系统 toast 被
    /// 拦——与桌面同场景（前台 emit 照达消息中心、开关只拦系统通知）
    /// 对称。边沿判定与通知开关分离，实际发送再由实时开关门控。
    #[test]
    fn recovery_judged_and_persisted_when_notify_disabled() {
        // 决策层：通知开关关（notify=false）不影响判定路径（judge_alerts）
        let decision = decide_background_refresh(true, false, false);
        assert!(decision.refresh);
        assert!(decision.judge_alerts, "通知开关关仍做边沿判定与落盘");
        assert!(!decision.notify, "系统 toast 被通知开关拦截");

        // 判定层：Worker 判定路径（judge_alerts 门控下的调用）——预置
        // 「先前低额度」登记 + 恢复数据 → 恢复事件产生且待展示消息落盘。
        // 独特 id 避免与其他并行测试共享的 LOW_BALANCE_NOTIFIED 全局集合踩踏
        let dir = std::env::temp_dir().join(format!("qt-bg-notify-off-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = crate::state::DataPaths::new(Some(dir.clone())).unwrap();
        let id = "notify-off-recovery";
        crate::alert_state::commit_low_edge(&paths.alert_state(), &[id], &[], None).unwrap();
        crate::alert_state::hydrate_low_balance_notified(&paths.alert_state());

        let data = vec![quota_core::UsageData {
            used: Some(3.0),
            total: None,
            unit: Some("%".into()),
            ..Default::default()
        }];
        let action = evaluate_background_alert(BalanceAlertJob {
            paths: &paths,
            entry: &test_entry(id),
            data: &data,
            low_threshold: 80,
            recovery_threshold: 95,
            at: 1_755_000_000_000,
        });
        assert_eq!(
            action,
            BalanceAlertAction::Recovered {
                remaining_percent: 97.0
            }
        );
        let pending = crate::alert_state::take_pending_recovery(&paths.alert_state());
        assert_eq!(pending.len(), 1, "待展示恢复消息落盘（下次打开应用可见）");
        assert_eq!(pending[0].provider_id, id);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约：Android 后台路径 `prev_data = None` 时同样受持久化的 `low_windows` 约束——
    /// 已低额的窗口若连续多轮从部分快照中缺失，不得误判已恢复，直至该窗口随完整结果达标恢复。
    #[test]
    fn missing_breached_window_across_background_polls_blocks_false_recovery() {
        let dir = std::env::temp_dir().join(format!("qt-bg-missing-win-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = crate::state::DataPaths::new(Some(dir.clone())).unwrap();
        let id = "bg-missing-window";
        let tracked = std::collections::BTreeSet::from(["Antigravity::claude::week".to_string()]);
        crate::alert_state::commit_low_edge_with_windows(
            &paths.alert_state(),
            &[id],
            &[],
            Some((id, &tracked)),
            None,
        )
        .unwrap();
        crate::alert_state::hydrate_low_balance_notified(&paths.alert_state());

        let make_row = |pool_id: &str, used_pct: f64| UsageData {
            plan_name: Some(format!("Antigravity（{pool_id} · week）")),
            used: Some(used_pct),
            unit: Some("%".into()),
            extra: Some(serde_json::json!({
                "pool_id": pool_id,
                "pool_name": pool_id,
                "window": "weekly",
                "window_key_contract": "quota-core/v1",
                "window_key": format!("Antigravity::{pool_id}::week")
            })),
            ..Default::default()
        };

        // 第 1、2 轮均缺少 `Antigravity::claude::week`，仅返回另一池高余量 → 连续保持 Silent
        let partial = vec![make_row("gemini", 1.0)];
        for at in [1_755_000_100_000_u64, 1_755_000_200_000_u64] {
            let action = evaluate_background_alert(BalanceAlertJob {
                paths: &paths,
                entry: &test_entry(id),
                data: &partial,
                low_threshold: 20,
                recovery_threshold: 95,
                at,
            });
            assert_eq!(
                action,
                BalanceAlertAction::Silent,
                "缺失受监控窗口期间不得产生恢复通知"
            );
            assert!(
                crate::alert_state::take_pending_recovery(&paths.alert_state()).is_empty(),
                "缺失期间不得落盘恢复消息"
            );
            crate::alert_state::hydrate_low_balance_notified(&paths.alert_state());
        }

        // 第 3 轮所有受监控池恢复至 >= 95% → 正确触发 Recovered
        let full_recovered = vec![make_row("gemini", 1.0), make_row("claude", 2.0)];
        let action = evaluate_background_alert(BalanceAlertJob {
            paths: &paths,
            entry: &test_entry(id),
            data: &full_recovered,
            low_threshold: 20,
            recovery_threshold: 95,
            at: 1_755_000_300_000,
        });
        assert_eq!(
            action,
            BalanceAlertAction::Recovered {
                remaining_percent: 98.0
            }
        );
        let pending = crate::alert_state::take_pending_recovery(&paths.alert_state());
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].provider_id, id);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn worker_commit_respects_revisions_source_changes_barriers_and_foreground_flip() {
        use quota_core::{AppConfig, HistoryStore, ProviderEntry};
        use std::sync::{Arc, mpsc};

        let dir = std::env::temp_dir().join(format!("qt-bg-m8-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = DataPaths::new(Some(dir.clone())).unwrap();
        let guard = crate::state::commit_guard_for_path(paths.root());
        let history = HistoryStore::open_in_memory().unwrap();

        let pid = "r6-m8-worker";
        crate::state::LOW_BALANCE_NOTIFIED
            .lock()
            .unwrap()
            .remove(pid);
        crate::state::LOW_BALANCE_WINDOWS
            .lock()
            .unwrap()
            .remove(pid);

        let base_entry = test_entry(pid);
        let save_cfg = |entries: Vec<ProviderEntry>| {
            AppConfig {
                providers: entries,
                custom_models: Default::default(),
            }
            .save(&paths.config())
            .unwrap();
        };
        save_cfg(vec![base_entry.clone()]);

        let settings = crate::settings::Settings {
            background_refresh_enabled: true,
            notifications_enabled: true,
            low_balance_remaining_percent: 20,
            balance_recovery_threshold_percent: 95,
            ..Default::default()
        };
        settings.save(&paths.settings()).unwrap();

        let low_row = UsageData {
            plan_name: Some("Antigravity（Claude · week）".into()),
            used: Some(92.0),
            unit: Some("%".into()),
            extra: Some(serde_json::json!({
                "pool_id": "claude",
                "window": "weekly",
                "window_key_contract": "quota-core/v1",
                "window_key": format!("Antigravity::{pid}::week"),
            })),
            ..Default::default()
        };

        // 1) bump_entry_rev 使旧 ticket 拒绝，零历史/告警副作用
        let stale_rev = guard.tracker.issue_ticket(pid);
        guard.tracker.bump_entry_rev(pid, false);
        let mut fresh = Vec::new();
        assert_eq!(
            commit_background_entry_result(
                BackgroundCommitJob {
                    guard: &guard,
                    paths: &paths,
                    history: &history,
                    baseline_entry: &base_entry,
                    ticket: stale_rev,
                    data: std::slice::from_ref(&low_row),
                    at: 1_760_000_000_000,
                },
                || false,
                &mut fresh,
            ),
            BackgroundCommitOutcome::RejectedStale
        );
        assert!(history.export_rows().unwrap().is_empty());
        assert!(fresh.is_empty());

        // 2) bump_all 使旧 ticket 拒绝
        let stale_epoch = guard.tracker.issue_ticket(pid);
        guard.tracker.bump_all();
        assert_eq!(
            commit_background_entry_result(
                BackgroundCommitJob {
                    guard: &guard,
                    paths: &paths,
                    history: &history,
                    baseline_entry: &base_entry,
                    ticket: stale_epoch,
                    data: std::slice::from_ref(&low_row),
                    at: 1_760_000_001_000,
                },
                || false,
                &mut fresh,
            ),
            BackgroundCommitOutcome::RejectedStale
        );

        // 3) 实时 AppConfig 显示查询源变化（即使未递增 revision）→ 拒绝
        let t_src = guard.tracker.issue_ticket(pid);
        let mut changed_src = base_entry.clone();
        changed_src.base_url = Some("https://changed.example.com".into());
        save_cfg(vec![changed_src]);
        assert_eq!(
            commit_background_entry_result(
                BackgroundCommitJob {
                    guard: &guard,
                    paths: &paths,
                    history: &history,
                    baseline_entry: &base_entry,
                    ticket: t_src,
                    data: std::slice::from_ref(&low_row),
                    at: 1_760_000_002_000,
                },
                || false,
                &mut fresh,
            ),
            BackgroundCommitOutcome::RejectedStale
        );

        // 4) 实时 AppConfig 禁用或删除 → 拒绝
        let mut disabled = base_entry.clone();
        disabled.enabled = false;
        save_cfg(vec![disabled]);
        let t_dis = guard.tracker.issue_ticket(pid);
        assert_eq!(
            commit_background_entry_result(
                BackgroundCommitJob {
                    guard: &guard,
                    paths: &paths,
                    history: &history,
                    baseline_entry: &base_entry,
                    ticket: t_dis,
                    data: std::slice::from_ref(&low_row),
                    at: 1_760_000_003_000,
                },
                || false,
                &mut fresh,
            ),
            BackgroundCommitOutcome::RejectedStale
        );
        save_cfg(vec![]);
        let t_del = guard.tracker.issue_ticket(pid);
        assert_eq!(
            commit_background_entry_result(
                BackgroundCommitJob {
                    guard: &guard,
                    paths: &paths,
                    history: &history,
                    baseline_entry: &base_entry,
                    ticket: t_del,
                    data: std::slice::from_ref(&low_row),
                    at: 1_760_000_004_000,
                },
                || false,
                &mut fresh,
            ),
            BackgroundCommitOutcome::RejectedStale
        );
        assert!(history.export_rows().unwrap().is_empty());

        // 5) 在途切回前台（is_foreground_fn = true）：允许记录历史，但跳过低额提醒判定与 toast，不抢前台登记
        let mut renamed = base_entry.clone();
        renamed.name = "新展示名".into();
        save_cfg(vec![renamed]);
        let t_fg = guard.tracker.issue_ticket(pid);
        assert_eq!(
            commit_background_entry_result(
                BackgroundCommitJob {
                    guard: &guard,
                    paths: &paths,
                    history: &history,
                    baseline_entry: &base_entry,
                    ticket: t_fg,
                    data: std::slice::from_ref(&low_row),
                    at: 1_760_000_005_000,
                },
                || true,
                &mut fresh,
            ),
            BackgroundCommitOutcome::Committed {
                alert_evaluated: false,
            }
        );
        assert_eq!(history.export_rows().unwrap().len(), 1);
        assert!(fresh.is_empty());
        assert!(
            !crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .contains(pid)
        );

        // 6) 写屏障持有时 Worker 不能提交；释放后正常提交。
        let write_hold = guard.barrier.write().unwrap_or_else(|p| p.into_inner());
        let t_bg = guard.tracker.issue_ticket(pid);
        let (blocked, checked) = mpsc::sync_channel(0);
        let bg_outcome = std::thread::scope(|s| {
            let g = Arc::clone(&guard);
            let p = &paths;
            let be = &base_entry;
            let lr = &low_row;
            let handle = s.spawn(move || {
                let cannot_enter = g.barrier.try_read().is_err();
                blocked.send(cannot_enter).unwrap();
                let mut local_fresh = Vec::new();
                let outcome = commit_background_entry_result(
                    BackgroundCommitJob {
                        guard: &g,
                        paths: p,
                        history: &history,
                        baseline_entry: be,
                        ticket: t_bg,
                        data: std::slice::from_ref(lr),
                        at: 1_760_000_006_000,
                    },
                    || false,
                    &mut local_fresh,
                );
                (outcome, local_fresh, history)
            });
            assert!(checked.recv().unwrap(), "写屏障持锁期间后台提交不得越过");
            drop(write_hold);
            handle.join().unwrap()
        });
        assert_eq!(
            bg_outcome.0,
            BackgroundCommitOutcome::Committed {
                alert_evaluated: true,
            }
        );
        assert_eq!(bg_outcome.2.export_rows().unwrap().len(), 2);
        assert_eq!(bg_outcome.1.len(), 1);
        let candidate = &bg_outcome.1[0];
        assert!(!deliver_background_balance_alert(
            &guard,
            &paths,
            candidate,
            || true,
            |_, _| { panic!("提交后回前台，不发送系统通知") }
        ));
        let transferred = {
            let _barrier = guard.barrier.write().unwrap();
            crate::commands::take_balance_alerts_locked(&guard, &paths)
        };
        assert_eq!(transferred.len(), 1, "已登记的低额边沿不能在回前台时丢失");
        assert_eq!(transferred[0].name, "新展示名");
        assert_eq!(transferred[0].remaining_percent, 8.0);
        assert!(!deliver_background_balance_alert(
            &guard,
            &paths,
            candidate,
            || false,
            |_, _| { panic!("前台已经取走，不再发系统通知") }
        ));

        // 7) 新的恢复边沿在通知开关关闭时也必须保留供移交。
        let t_recovered = guard.tracker.issue_ticket(pid);
        let mut recovered = low_row.clone();
        recovered.used = Some(2.0);
        let mut later = Vec::new();
        let history = bg_outcome.2;
        assert_eq!(
            commit_background_entry_result(
                BackgroundCommitJob {
                    guard: &guard,
                    paths: &paths,
                    history: &history,
                    baseline_entry: &base_entry,
                    ticket: t_recovered,
                    data: std::slice::from_ref(&recovered),
                    // 本例验证关闭通知后重开仍能送达；恢复边沿须在 24h 有效期内。
                    at: crate::state::now_ms(),
                },
                || false,
                &mut later,
            ),
            BackgroundCommitOutcome::Committed {
                alert_evaluated: true
            },
        );
        let candidate = &later[0];
        let mut disabled = settings.clone();
        disabled.notifications_enabled = false;
        disabled.save(&paths.settings()).unwrap();
        assert!(!deliver_background_balance_alert(
            &guard,
            &paths,
            candidate,
            || false,
            |_, _| { panic!("通知已关闭") }
        ));
        settings.save(&paths.settings()).unwrap();
        assert!(deliver_background_balance_alert(
            &guard,
            &paths,
            candidate,
            || false,
            |notice, _| {
                assert_eq!(
                    notice.kind,
                    crate::alert_state::BalanceNoticeKind::BalanceRecovered
                );
                assert!(guard.barrier.try_write().is_err(), "系统送达仍持全库屏障");
                assert!(
                    guard.tracker.entry_lock(pid).try_lock().is_err(),
                    "系统送达仍持条目锁"
                );
                true
            }
        ));
        assert!(!deliver_background_balance_alert(
            &guard,
            &paths,
            candidate,
            || false,
            |_, _| panic!("已经送达系统，不重发")
        ));
        let historical_recovery = {
            let _barrier = guard.barrier.write().unwrap();
            crate::commands::take_balance_alerts_locked(&guard, &paths)
        };
        assert_eq!(
            historical_recovery.len(),
            1,
            "#132 已系统送达的恢复消息仍在进入应用时可见"
        );
        assert_eq!(
            historical_recovery[0].seq,
            Some(t_recovered.seq),
            "同进程的恢复必须比先前的低额新，不可退化成无序号的历史消息"
        );

        // 8) 迟到的 Pending 票据先经历删除/覆盖导入版本变化，绝不能发出或移交。
        let to_invalidate = guard.tracker.issue_ticket(pid);
        assert!(remember_balance_alert(
            &guard,
            &base_entry,
            to_invalidate,
            BalanceAlertAction::LowNotify {
                remaining_percent: 8.0
            },
            1_760_000_008_000
        ));
        let obsolete = NotificationCandidate {
            id: pid.into(),
            ticket: to_invalidate,
        };
        {
            let _barrier = guard.barrier.write().unwrap();
            save_cfg(vec![]);
            guard.tracker.bump_all();
            assert!(crate::commands::take_balance_alerts_locked(&guard, &paths).is_empty());
        }
        assert!(!deliver_background_balance_alert(
            &guard,
            &paths,
            &obsolete,
            || false,
            |_, _| { panic!("删除或覆盖后的旧票据不发送") }
        ));

        crate::commands::clear_balance_alerts_for_entries(&paths.alert_state(), &[pid]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
