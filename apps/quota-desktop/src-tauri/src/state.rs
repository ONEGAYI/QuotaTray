//! 应用状态：查询引擎、保险库、数据路径与条目结果表。
//!
//! 结果表（`results`）是托盘与前端共享的数据源：
//! 查询命令写入它，托盘重建读取它；启动时从快照恢复，
//! 使托盘在首次查询完成前即有内容（消除空窗）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::RwLock;

use quota_core::pricing::PeakKind;
use quota_core::{
    AppConfig, HistoryStore, ProviderEntry, ProviderKind, QueryEngine, UsageData, Vault,
};
use serde::Serialize;

use crate::settings::Settings;
use crate::snapshot::Snapshots;
use crate::update_ctl::UpdateCtlState;

/// 数据目录布局：`~/.quotatray/`（可被 `--data-dir` 调试参数覆盖）。
#[derive(Debug, Clone)]
pub struct DataPaths {
    root: PathBuf,
}

impl DataPaths {
    pub fn new(override_dir: Option<PathBuf>) -> Result<Self, String> {
        let root = match override_dir {
            Some(dir) => dir,
            None => {
                let home = dirs::home_dir().ok_or("无法定位用户主目录")?;
                home.join(".quotatray")
            }
        };
        Ok(Self { root })
    }

    pub fn config(&self) -> PathBuf {
        self.root.join("config.json")
    }

    /// 缺文件可供新用户从空列表开始，但不能作为清空已有快照的依据。
    fn existing_config(&self) -> Result<Option<AppConfig>, String> {
        let path = self.config();
        if path.try_exists().map_err(|e| e.to_string())? {
            AppConfig::load(&path).map(Some).map_err(|e| e.to_string())
        } else {
            Ok(None)
        }
    }

    pub fn settings(&self) -> PathBuf {
        self.root.join("settings.json")
    }

    pub fn snapshot(&self) -> PathBuf {
        self.root.join("cache.json")
    }

    /// 查询历史库（M5，30 天滚动）。
    pub fn history(&self) -> PathBuf {
        self.root.join("history.db")
    }

    /// 提醒状态（#132）：低额度登记镜像 + 待展示恢复消息。
    pub fn alert_state(&self) -> PathBuf {
        self.root.join("alert_state.json")
    }

    /// 滚动日志目录（JSONL，7 天保留；目录由装配方按需创建）。
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// 数据根（定价目录缓存与写锁所在；与 config/history 同根）。
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }
}

/// 错误信息（IPC 传输形状，kind 对齐 CLI `--json` 约定的小写字符串）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ErrorInfo {
    pub kind: String,
    pub message: String,
    /// 排查详情（core 已脱敏的响应体片段、serde 解析位置等），
    /// 仅供用户在卡片上显式复制；仅在存在时序列化。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ErrorInfo {
    pub fn from_query_error(e: &quota_core::QueryError) -> Self {
        Self {
            kind: if e.is_transient() {
                "transient"
            } else {
                "deterministic"
            }
            .into(),
            message: e.message().to_string(),
            detail: e.detail().map(str::to_string),
        }
    }
}

/// 单条目的当前状态（结果表条目）。
///
/// `data` / `at` 保留最后一次成功结果（keep-last-good 数据源），
/// `error` 是最近一次查询的错误（覆盖式更新）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EntryState {
    // 只驻留内存，不进入 cache.json 或前端 IPC。延后的快照写回也要核对来源。
    pub(crate) source: Option<std::sync::Arc<crate::commands::SourceFingerprint>>,
    pub(crate) source_hash: Option<String>,
    pub data: Option<Vec<UsageData>>,
    /// 启动恢复的数据在本会话的首次查询结束前仍是快照。
    pub from_snapshot: bool,
    /// 最后一次成功时刻（epoch 毫秒）。
    pub at: Option<u64>,
    pub error: Option<ErrorInfo>,
    /// 与 data 按原数组位置对齐，随最后一次成功结果保留，不参与历史记录。
    pub tray_window_ids: Vec<String>,
}

impl EntryState {
    pub(crate) fn from_sample(data: Vec<UsageData>, at: u64, kind: Option<&ProviderKind>) -> Self {
        let tray_window_ids = tray_window_ids(&data, kind);
        Self {
            source: None,
            source_hash: None,
            data: Some(data),
            from_snapshot: false,
            at: Some(at),
            error: None,
            tray_window_ids,
        }
    }

    pub(crate) fn outcome(&self) -> QueryOutcome {
        QueryOutcome {
            ok: self.error.is_none(),
            from_snapshot: self.from_snapshot && self.error.is_none(),
            data: self.data.clone(),
            error: self.error.clone(),
            at: self.at,
            tray_window_ids: self.tray_window_ids.clone(),
        }
    }
}

/// 托盘只接受来源明确的身份。没有身份（或声明重复）的窗口分配采样内唯一 ID，
/// 同一份结果重复渲染/透传 IPC 时不变，下一次成功采样不能命中旧的临时 ID。
fn tray_window_ids(data: &[UsageData], kind: Option<&ProviderKind>) -> Vec<String> {
    let native = match kind {
        Some(ProviderKind::Native { provider }) => Some(provider.as_str()),
        _ => None,
    };
    let stable = data
        .iter()
        .map(|item| {
            if item.ephemeral_identity == Some(true) {
                return None;
            }
            let extra = item.extra.as_ref()?;
            // extra 也能透传上游附加数据，稳定字段必须由对应适配器产出。
            let field = match native {
                Some("antigravity")
                    if extra.get("window_key_contract").and_then(|v| v.as_str())
                        == Some("quota-core/v1") =>
                {
                    "window_key"
                }
                Some(
                    "codex" | "claude" | "gemini" | "kimi_code_cn" | "kimi_code_global" | "minimax"
                    | "minimax_global" | "opencode_go" | "zhipu" | "zai",
                ) => "tray_window_id",
                _ => return None,
            };
            extra
                .get(field)?
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
        })
        .collect::<Vec<_>>();
    let mut counts = HashMap::new();
    for &id in stable.iter().flatten() {
        *counts.entry(id).or_insert(0) += 1;
    }
    let mut sample_id = None;
    stable
        .into_iter()
        .enumerate()
        .map(|(index, stable)| match stable {
            Some(id) if counts[id] == 1 => id.to_owned(),
            _ => {
                let sample_id = sample_id.get_or_insert_with(uuid::Uuid::new_v4);
                format!("tray:snapshot:{sample_id}:{index}")
            }
        })
        .collect()
}

/// 查询命令的 IPC 返回形状。
#[derive(Debug, Clone, Default, Serialize)]
pub struct QueryOutcome {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub from_snapshot: bool,
    /// 本次查询是否成功。
    pub ok: bool,
    /// 保留的（可能是上一次成功的）用量数据。
    pub data: Option<Vec<quota_core::UsageData>>,
    pub error: Option<ErrorInfo>,
    /// 最后成功时刻（epoch 毫秒）。
    pub at: Option<u64>,
    /// 只用于已发布结果的选窗，试查不分配。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tray_window_ids: Vec<String>,
}

/// 单条查询票据：绑定查询开始时刻的配置全局纪元、条目配置版本号与递增采样序号（#11）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryTicket {
    pub epoch: u64,
    pub rev: u64,
    pub seq: u64,
}

/// 同一张采样票据可以分别提交三类产物；只写历史的 Worker 不推进可见结果或告警的游标。
#[derive(Debug, Clone, Copy)]
pub(crate) enum CommitTarget {
    VisibleResult,
    History,
    Alert,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PendingBalanceAlert {
    pub source: std::sync::Arc<crate::commands::SourceFingerprint>,
    pub ticket: QueryTicket,
    pub kind: crate::alert_state::BalanceNoticeKind,
    pub remaining_percent: f64,
    pub at: u64,
    pub system_delivered: bool,
}

#[derive(Debug, Default)]
struct EntryOrderState {
    rev: u64,
    visible_seq: u64,
    history_seq: u64,
    alert_seq: u64,
    pending_alert: Option<PendingBalanceAlert>,
}

#[derive(Debug, Default)]
struct TrackerInner {
    epoch: u64,
    entries: HashMap<String, EntryOrderState>,
}

/// 条目提交顺序与配置版本守卫：
/// 1. 每条目独立 `entry_lock` 串行化「结果表 + 历史 + 告警边沿」的同步提交；
/// 2. `epoch/rev` 拦截跨越删除、导入或查询源切换的在途迟到结果；
/// 3. 单调递增 `seq` 拒收同一版本内并发乱序先发后到的旧采样（#11）。
#[derive(Debug, Default)]
pub struct EntryCommitTracker {
    next_seq: std::sync::atomic::AtomicU64,
    inner: Mutex<TrackerInner>,
    locks: Mutex<HashMap<String, std::sync::Arc<Mutex<()>>>>,
}

impl EntryCommitTracker {
    pub fn entry_lock(&self, id: &str) -> std::sync::Arc<Mutex<()>> {
        let mut guard = self.locks.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .entry(id.to_string())
            .or_insert_with(|| std::sync::Arc::new(Mutex::new(())))
            .clone()
    }

    pub fn issue_ticket(&self, id: &str) -> QueryTicket {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let rev = guard.entries.get(id).map(|e| e.rev).unwrap_or(0);
        let seq = self
            .next_seq
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        QueryTicket {
            epoch: guard.epoch,
            rev,
            seq,
        }
    }

    /// 配置修改始终作废旧查询与送达票据；启用的同源条目可将现有边沿
    /// 重新绑定新版本，保留给前台交接。
    pub fn bump_entry_rev(&self, id: &str, preserve_pending_alert: bool) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = guard.entries.entry(id.to_string()).or_default();
        entry.rev = entry.rev.wrapping_add(1);
        if !preserve_pending_alert {
            entry.pending_alert = None;
        } else if let Some(alert) = &mut entry.pending_alert {
            alert.ticket.rev = entry.rev;
        }
    }

    /// 同账户路由切换时重绑待发送边沿；不可把旧账户的边沿改签给新账户。
    pub(crate) fn bump_route(&self, entry: &ProviderEntry) {
        let mut guard = self.inner.lock().unwrap();
        let order = guard.entries.entry(entry.id.clone()).or_default();
        order.rev = order.rev.wrapping_add(1);
        if let Some(alert) = order.pending_alert.as_mut() {
            if entry.enabled && alert.source.same_account(entry) {
                alert.ticket.rev = order.rev;
                alert.source = std::sync::Arc::new(crate::commands::source_fingerprint(entry));
            } else {
                order.pending_alert = None;
            }
        }
    }

    pub fn bump_all(&self) {
        self.bump_all_preserving_pending(|_| false);
    }

    /// 全库变更仍使所有旧查询/送达票据失效；只将合并后仍有效的边沿绑定到新版本。
    pub(crate) fn bump_all_preserving_pending(&self, preserve_pending: impl Fn(&str) -> bool) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.epoch = guard.epoch.wrapping_add(1);
        let epoch = guard.epoch;
        for (id, entry) in &mut guard.entries {
            entry.rev = entry.rev.wrapping_add(1);
            match &mut entry.pending_alert {
                Some(alert) if preserve_pending(id) => {
                    alert.ticket.epoch = epoch;
                    alert.ticket.rev = entry.rev;
                }
                _ => entry.pending_alert = None,
            }
        }
    }

    /// 只复核配置版本，不认领任何提交游标；重试沿用原查询的采样序号。
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn is_config_current(&self, id: &str, ticket: QueryTicket) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        ticket.epoch == guard.epoch
            && ticket.rev == guard.entries.get(id).map_or(0, |entry| entry.rev)
    }

    pub(crate) fn accept_and_commit(
        &self,
        id: &str,
        ticket: QueryTicket,
        target: CommitTarget,
    ) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if ticket.epoch != guard.epoch {
            return false;
        }
        let entry = guard.entries.entry(id.to_string()).or_default();
        let seq = match target {
            CommitTarget::VisibleResult => &mut entry.visible_seq,
            CommitTarget::History => &mut entry.history_seq,
            CommitTarget::Alert => &mut entry.alert_seq,
        };
        if ticket.rev != entry.rev || ticket.seq <= *seq {
            return false;
        }
        *seq = ticket.seq;
        true
    }

    // 调用方持 barrier 和条目锁。同版本的 Silent 采样推进 alert_seq，但不吞掉未送达的边沿。
    pub(crate) fn replace_pending_alert(&self, id: &str, alert: Option<PendingBalanceAlert>) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .entries
            .entry(id.to_string())
            .or_default()
            .pending_alert = alert;
    }

    pub(crate) fn pending_alert(
        &self,
        id: &str,
        ticket: QueryTicket,
    ) -> Option<PendingBalanceAlert> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .entries
            .get(id)?
            .pending_alert
            .as_ref()
            .filter(|alert| alert.ticket == ticket)
            .cloned()
    }

    /// 桌面在配置变更后补送保留的边沿；只复制票据，真正送达时仍须验票。
    pub(crate) fn pending_deliveries(&self, only_id: Option<&str>) -> Vec<(String, QueryTicket)> {
        let guard = self.inner.lock().unwrap();
        guard
            .entries
            .iter()
            .filter_map(|(id, entry)| {
                let alert = entry.pending_alert.as_ref()?;
                (!alert.system_delivered && only_id.is_none_or(|wanted| wanted == id))
                    .then(|| (id.clone(), alert.ticket))
            })
            .collect()
    }

    /// 回前台移交由 barrier 写锁覆盖整个取出动作，不与 Worker 验票送达交错。
    pub(crate) fn take_pending_alerts(&self) -> Vec<(String, PendingBalanceAlert)> {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mut items: Vec<_> = guard
            .entries
            .iter_mut()
            .filter_map(|(id, e)| e.pending_alert.take().map(|alert| (id.clone(), alert)))
            .collect();
        items.sort_by_key(|(_, alert)| alert.ticket.seq);
        items
    }
}

/// 条目配置代次：`EntryCommitTracker` 票据的 (epoch, rev)。配置变更（编辑/
/// 删除/导入）会推进它，使在途的旧查询结果作废。先后次序按字段顺序比较：
/// epoch（全库变更）优先于 rev（单条目变更），与票据的推进方式一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConfigGeneration {
    pub epoch: u64,
    pub rev: u64,
}

impl ConfigGeneration {
    /// 票据所属的配置代次——采样序号 `seq` 不参与：同一代次内的多次采样
    /// 共用一个在途闸门。
    pub(crate) fn of(ticket: QueryTicket) -> Self {
        Self {
            epoch: ticket.epoch,
            rev: ticket.rev,
        }
    }
}

/// 条目在途查询单飞闸门：同一条目、同一配置代次任一时刻至多一个在途查询。
///
/// 桌面周期轮询、托盘「立即刷新」、主窗与悬停面板的手动刷新共用此门。
/// 各窗口的缓存独立，前端去重管不到彼此和后端调度器，
/// IPC 也不可取消。后端在这里做硬保证：在途期间到达的触发**并入**在途那次
/// （等它走完、复用其已提交的结果），不排队、不叠加第二个在途请求；查询
/// 成功、失败、超时都算「走完」。查询预算放宽后（Antigravity CLI 优先分支
/// 含重试最坏 80.5 秒）这一点尤其重要——否则连续触发会叠出一串并发查询，
/// 先发起的那次还会因「被新采样超越」被拒收。
///
/// 先行者走完却未能提交（票据被拒收、条目已删除或禁用）时没有可复用的
/// 结果，它的错误原样交给并入者——并入者不拿结果表里的旧值充数。
///
/// 配置变更后的触发不并入旧代次：旧结果本就会被票据拒收，新配置必须立即用
/// 自己的查询拿到结果（旧代次的在途查询成为孤儿，与 #11 的迟到结果丢弃
/// 语义一致）。
#[derive(Debug, Default)]
pub struct QuerySingleFlight<T> {
    /// 每条目一个闸门（与 `EntryCommitTracker` 的条目锁同款：随条目 id 常驻）。
    flights: Mutex<HashMap<String, std::sync::Arc<QueryFlight<T>>>>,
}

/// 单个条目在某一配置代次下的在途闸门。
#[derive(Debug)]
pub struct QueryFlight<T> {
    generation: ConfigGeneration,
    // 每一轮独立的结果槽；调用方释放后不在常驻进程保留查询体。
    current: Mutex<std::sync::Weak<tokio::sync::OnceCell<Result<T, String>>>>,
}

impl<T: Clone> QuerySingleFlight<T> {
    /// 取得条目 `id` 在配置代次 `generation` 下的闸门。代次随配置变更单调
    /// 递增：到来的代次比现存闸门新时整体替换（旧代次的在途查询继续跑完，
    /// 其提交由票据拒收）；迟到的旧代次触发（取票据之后才发生配置变更）
    /// 既不替换新代次闸门也不并入——给一个不入表的独立闸门，其结果本就会
    /// 被票据拒收。
    pub(crate) fn acquire(
        &self,
        id: &str,
        generation: ConfigGeneration,
    ) -> std::sync::Arc<QueryFlight<T>> {
        let mut flights = self.flights.lock().unwrap_or_else(|p| p.into_inner());
        let flight = flights
            .entry(id.to_string())
            .or_insert_with(|| std::sync::Arc::new(QueryFlight::new(generation)));
        if flight.generation != generation {
            if generation < flight.generation {
                return std::sync::Arc::new(QueryFlight::new(generation));
            }
            *flight = std::sync::Arc::new(QueryFlight::new(generation));
        }
        std::sync::Arc::clone(flight)
    }
}

impl<T: Clone> QueryFlight<T> {
    fn new(generation: ConfigGeneration) -> Self {
        Self {
            generation,
            current: Mutex::default(),
        }
    }

    /// 新到的调用只加入尚未完成的槽；被唤醒的等待者始终持有同一个槽，
    /// 不受下一轮查询、换源或删除影响。先行任务取消时，OnceCell 允许等待者接手。
    pub(crate) async fn run_or_join(
        &self,
        run: impl std::future::Future<Output = Result<T, String>>,
    ) -> Result<(T, bool), String> {
        let slot = {
            let mut current = self.current.lock().unwrap();
            current
                .upgrade()
                .filter(|slot| slot.get().is_none())
                .unwrap_or_else(|| {
                    let slot = std::sync::Arc::new(tokio::sync::OnceCell::new());
                    *current = std::sync::Arc::downgrade(&slot);
                    slot
                })
        };
        let mut leader = false;
        let result = slot
            .get_or_init(|| async {
                leader = true;
                run.await
            })
            .await;
        result.clone().map(|value| (value, leader))
    }
}

/// 同一数据目录（规范化真实路径）的前台与 Android 后台 Worker 共享提交屏障（M7/M8/L4）。
#[derive(Debug, Default)]
pub struct DataDirCommitGuard {
    pub barrier: RwLock<()>,
    pub tracker: EntryCommitTracker,
    /// 条目在途查询单飞闸门（前台 `query_provider` 入口；见 [`QuerySingleFlight`]）。
    pub(crate) query_flights:
        QuerySingleFlight<(QueryOutcome, Option<crate::commands::BalanceAlertAction>)>,
    pub snapshot_lock: Mutex<()>,
    config_write: Mutex<()>,
    pub(crate) pending_reorder: Mutex<Option<crate::commands::PendingReorder>>,
}

impl DataDirCommitGuard {
    /// 固定顺序：barrier → 全配置写锁 →（需要时）条目锁。
    /// 导入/清库持 barrier 写锁，不能在普通编辑的 load 与 save 之间插入。
    pub(crate) fn with_config_write<R>(&self, write: impl FnOnce() -> R) -> R {
        let _barrier = self.barrier.read().unwrap_or_else(|p| p.into_inner());
        let _config = self.config_write.lock().unwrap_or_else(|p| p.into_inner());
        write()
    }
}

#[cfg(test)]
#[test]
fn config_edit_locks_its_read_modify_write_against_import_and_other_edits() {
    let guard = DataDirCommitGuard::default();
    guard.with_config_write(|| {
        assert!(matches!(
            guard.barrier.try_write(),
            Err(std::sync::TryLockError::WouldBlock)
        ));
        assert!(matches!(
            guard.config_write.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        ));
    });
    assert!(guard.barrier.try_write().is_ok(), "副作用发射前须释放屏障");
    assert!(guard.config_write.try_lock().is_ok());
}

#[cfg(test)]
mod query_single_flight_tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    fn generation(epoch: u64, rev: u64) -> ConfigGeneration {
        ConfigGeneration { epoch, rev }
    }

    /// 契约：同一条目同一配置代次的并发触发只运行一次，其余全部并入在途那次
    /// （在它走完的时刻一起返回），不排队再各跑一遍。
    #[tokio::test(start_paused = true)]
    async fn concurrent_triggers_run_once_and_the_rest_join() {
        let flights = QuerySingleFlight::default();
        let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let started = tokio::time::Instant::now();
        let mut handles = Vec::new();
        for _ in 0..6 {
            let flight = flights.acquire("e1", generation(0, 0));
            let runs = std::sync::Arc::clone(&runs);
            handles.push(tokio::spawn(async move {
                let arrived_at = tokio::time::Instant::now();
                let outcome = flight
                    .run_or_join(async {
                        runs.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        Ok::<_, String>("leader")
                    })
                    .await;
                (arrived_at, tokio::time::Instant::now(), outcome)
            }));
        }
        let mut joined_at = Vec::new();
        let mut leaders = 0;
        for handle in handles {
            let (arrived_at, done_at, outcome) = handle.await.unwrap();
            assert_eq!(arrived_at, started, "全部触发都在在途期间到达");
            match outcome {
                Ok(("leader", true)) => leaders += 1,
                Ok(("leader", false)) => joined_at.push(done_at),
                other => panic!("未知结果：{other:?}"),
            }
        }
        assert_eq!(leaders, 1, "只应有一个在途查询");
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(joined_at.len(), 5);
        for done_at in joined_at {
            assert_eq!(
                done_at,
                started + Duration::from_secs(30),
                "并入者应在在途那次走完的时刻返回，不再追加查询"
            );
        }
    }

    /// 契约：上一次查询走完之后到达的触发发起自己的查询（并入只针对在途）。
    #[tokio::test(start_paused = true)]
    async fn trigger_after_completion_runs_its_own_query() {
        let flights = QuerySingleFlight::default();
        let flight = flights.acquire("e1", generation(0, 0));
        assert_eq!(
            flight.run_or_join(async { Ok::<_, String>(1) }).await,
            Ok((1, true))
        );
        assert_eq!(
            flight.run_or_join(async { Ok::<_, String>(2) }).await,
            Ok((2, true))
        );
        // 未能提交也算走完：先行者让出一次保证并入者在其在途期间到达；
        // 并入者拿到先行者的错误，之后的触发照常运行
        let leader = flights.acquire("e2", generation(0, 0));
        let (first, second) = tokio::join!(
            leader.run_or_join(async {
                tokio::task::yield_now().await;
                Err::<i32, _>("not committed".to_string())
            }),
            leader.run_or_join(async { Err::<i32, _>("must not run".to_string()) }),
        );
        assert_eq!(first, Err("not committed".to_string()));
        assert_eq!(
            second,
            Err("not committed".to_string()),
            "并入者拿到先行者未能提交的错误"
        );
        assert_eq!(
            leader.run_or_join(async { Ok::<_, String>(3) }).await,
            Ok((3, true))
        );
    }

    /// 契约：配置变更后的触发不并入旧代次的在途查询——立即运行自己的，
    /// 不等旧代次走完。
    #[tokio::test(start_paused = true)]
    async fn trigger_of_a_new_generation_does_not_join_the_stale_flight() {
        let flights = QuerySingleFlight::default();
        let stale = flights.acquire("e1", generation(0, 0));
        let started = tokio::time::Instant::now();
        let (stale_out, (new_done_at, new_out)) = tokio::join!(
            stale.run_or_join(async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok::<_, String>("stale")
            }),
            async {
                // 让旧代次先进入在途
                tokio::task::yield_now().await;
                let done = flights
                    .acquire("e1", generation(0, 1))
                    .run_or_join(async { Ok::<_, String>("current") })
                    .await;
                (tokio::time::Instant::now(), done)
            }
        );
        assert_eq!(stale_out, Ok(("stale", true)));
        assert_eq!(new_out, Ok(("current", true)));
        assert_eq!(new_done_at, started, "新代次不应等待旧代次");
    }

    /// 契约：闸门按条目隔离，不同条目的在途查询互不阻塞。
    #[tokio::test(start_paused = true)]
    async fn flights_are_isolated_per_entry() {
        let flights = QuerySingleFlight::default();
        let slow_flight = flights.acquire("a", generation(0, 0));
        let fast_flight = flights.acquire("b", generation(0, 0));
        let (slow, fast) = tokio::join!(
            slow_flight.run_or_join(async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok::<_, String>("a")
            }),
            fast_flight.run_or_join(async {
                tokio::time::sleep(Duration::from_secs(10)).await;
                Ok::<_, String>("b")
            }),
        );
        assert_eq!(slow, Ok(("a", true)));
        assert_eq!(fast, Ok(("b", true)));
    }

    /// 契约：迟到的旧代次触发（取票据之后才发生配置变更）不挤掉新代次的
    /// 闸门——之后的新代次触发仍能并入在途查询。
    #[test]
    fn stale_trigger_does_not_evict_the_current_generation_flight() {
        use std::sync::Arc;
        let flights = QuerySingleFlight::<()>::default();
        assert!(Arc::ptr_eq(
            &flights.acquire("e1", generation(0, 0)),
            &flights.acquire("e1", generation(0, 0))
        ));
        let current = flights.acquire("e1", generation(0, 1));
        let stale = flights.acquire("e1", generation(0, 0));
        assert!(!Arc::ptr_eq(&stale, &current), "旧代次触发不得并入新代次");
        assert!(
            Arc::ptr_eq(&flights.acquire("e1", generation(0, 1)), &current),
            "新代次闸门不得被迟到的旧代次触发挤掉"
        );
        // 全库变更推进 epoch 后同理
        let bumped = flights.acquire("e1", generation(1, 2));
        assert!(!Arc::ptr_eq(
            &flights.acquire("e1", generation(0, 9)),
            &bumped
        ));
        assert!(Arc::ptr_eq(
            &flights.acquire("e1", generation(1, 2)),
            &bumped
        ));
    }
}

fn strip_verbatim(p: PathBuf) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let s = p.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{stripped}"));
        }
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    p
}

fn normalize_guard_path(root: &std::path::Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(root) {
        return strip_verbatim(canon);
    }
    let abs = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(root))
            .unwrap_or_else(|_| root.to_path_buf())
    };
    let mut cur = abs.as_path();
    let mut suffix: Vec<&std::ffi::OsStr> = Vec::new();
    while let Some(parent) = cur.parent() {
        if cur.exists() {
            break;
        }
        if let Some(name) = cur.file_name() {
            suffix.push(name);
        }
        cur = parent;
    }
    let mut base = std::fs::canonicalize(cur)
        .map(strip_verbatim)
        .unwrap_or_else(|_| cur.to_path_buf());
    for comp in suffix.into_iter().rev() {
        base.push(comp);
    }
    base
}

static DATA_DIR_GUARDS: std::sync::LazyLock<
    Mutex<HashMap<PathBuf, std::sync::Arc<DataDirCommitGuard>>>,
> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn commit_guard_for_path(root: &std::path::Path) -> std::sync::Arc<DataDirCommitGuard> {
    let key = normalize_guard_path(root);
    let mut map = DATA_DIR_GUARDS.lock().unwrap_or_else(|p| p.into_inner());
    map.entry(key)
        .or_insert_with(|| std::sync::Arc::new(DataDirCommitGuard::default()))
        .clone()
}

/// 全局应用状态（Tauri manage 托管）。
pub struct AppState {
    /// 查询引擎：代理端口设置变更时热重建（save_settings），
    /// 读多写少用 RwLock。
    pub engine: std::sync::RwLock<QueryEngine>,
    pub vault: Vault,
    pub paths: DataPaths,
    /// 运行形态（安装/便携）：更新资产选择与自启动门控的依据，
    /// 与 paths/vault 的构造来源在 init 时一次性绑定。
    pub mode: quota_core::RuntimeMode,
    pub settings: RwLock<Settings>,
    pub results: RwLock<HashMap<String, EntryState>>,
    // 配置启动读取失败时延后恢复；完成恢复前不能写回空快照。
    pub(crate) snapshots_pending: std::sync::atomic::AtomicBool,
    pub commit_guard: std::sync::Arc<DataDirCommitGuard>,
    #[cfg(desktop)]
    pub(crate) poll_scheduler: crate::poll_sched::PollScheduler,
    pub(crate) querying: crate::poll_sched::QueryActivity,
    pub(crate) message_center: Mutex<crate::message_center::MessageCenterState>,
    /// 托盘实际配色。Windows 直接解析设置与系统应用主题，不等待 WebView 首帧。
    pub resolved_theme: RwLock<bool>,
    /// 更新检测的展示状态（版本信息/上次检测/错误）；
    /// 节流判定权威源是 settings.update_last_check（磁盘），此处为展示镜像。
    pub update_ctl: RwLock<UpdateCtlState>,
    pub(crate) installer_downloads: crate::update_download::InstallerDownloads,
    /// GitHub OAuth Device Flow 在途授权会话控制器（更新检测提额用）。
    pub github_auth: crate::github_auth_ctl::GithubAuthCtl,
    pub(crate) webdav: crate::webdav::Controller,
    /// 上次峰谷检测时全部启用条目的判定快照（条目 id → 峰/谷）。
    /// 每分钟调度比对（`tray::rebuild_on_peak_flip`，覆盖全部有峰谷配置
    /// 的条目而非仅图标条目——主窗卡片与悬停面板同样消费该判定），
    /// 翻转才重建托盘并向 WebView 广播，避免轮询间隔长时标签过期。
    pub last_peak: RwLock<HashMap<String, PeakKind>>,
    /// 查询历史库（M5）。非关键数据：打开失败降级内存库（eprintln 告警），
    /// 查询主链路照常，仅历史不落盘。
    pub history: Mutex<HistoryStore>,
    /// 有效定价目录快照（init 时 load_effective；目录更新成功后重载）。
    /// native metas 与托盘定价消费同一快照，保证主窗/托盘 revision 一致。
    pub catalog: RwLock<quota_core::EffectiveCatalog>,
    /// 目录更新在途门（手动/自动共用；同一时刻至多一次网络更新，
    /// RAII 复位；跨进程互斥由数据根锁文件兜底）。
    pub catalog_updating: std::sync::atomic::AtomicBool,
}

/// 应用是否前台（Android 消息通知的发射条件：仅后台时补发系统通知，
/// 桌面不消费）。由前端 visibilitychange 经 `set_app_foreground` 命令
/// 同步；初始 true（乐观假设启动即前台，首个 visibility 事件即校正）。
/// C 项起为模块级静态——前台命令路径与 WorkManager 后台刷新核
/// （无 AppHandle、不经 AppState）共享同一判定。
pub static APP_FOREGROUND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// [`APP_FOREGROUND`] 是否已被前端校准过（set_app_foreground 首次调用置
/// true）。WorkManager 冷启动拉起已死进程时 MainActivity 与前端均不
/// 执行，APP_FOREGROUND 停在乐观初值 true——而后台刷新核恰以「后台
/// 才发通知」为条件，未校准时须视为后台，否则冷启动（本功能主场景）
/// 通知恒不发。仅后台刷新核消费，前台命令路径不读。
pub static APP_FOREGROUND_CALIBRATED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 低余额提醒的会话级登记（条目 id 集合，边沿触发防重）：「已用 ≥
/// 阈值」是持续状态，直接广播会随轮询周期重复打扰（后台时即重复
/// 系统通知）——首次达标广播一次并登记，持续达标静默，回落阈值
/// 以下清除登记（下次达标重新提醒）。C 项起为模块级静态——前台
/// 命令路径与后台刷新核共享同一防重（否则冷热两路各自首次达标会
/// 双份通知）。#132 起登记同时镜像到磁盘（`alert_state.json`，进程
/// 启动/Worker 每轮经 `alert_state::hydrate_low_balance_notified`
/// 灌入并集）——跨重启保留「先前已进入低额度状态」的恢复判定前提。
/// `HashSet::new` 非 const，用 [`LazyLock`] 延迟构造。
pub static LOW_BALANCE_NOTIFIED: std::sync::LazyLock<Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(|| Mutex::new(std::collections::HashSet::new()));

/// 低余额条目触发时的受监控 `%` 窗口键集合（跨轮次与跨重启保留）：
/// 防止局部缺失窗口的结果连续多次返回后用缺失快照覆盖 `prev_data` 而误报已恢复。
pub static LOW_BALANCE_WINDOWS: std::sync::LazyLock<
    Mutex<HashMap<String, std::collections::BTreeSet<String>>>,
> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// 启动门控：便携形态首次运行（`portable.key` 缺失）时，setup 阶段
/// 不初始化 AppState/托盘/调度器，前端先渲染首启安全确认页；用户确认
/// 后由 `confirm_portable_init` 命令建钥并补齐全部启动步骤。
///
/// 认领与关窗在同一把锁内转移状态：初始化中的一次关窗只影响失败路径。
pub struct BootGate(Mutex<PortablePhase>);

enum PortablePhase {
    Pending(quota_core::RuntimeMode),
    Initializing { closed: bool },
    Ready,
}

impl BootGate {
    pub(crate) fn new(mode: quota_core::RuntimeMode) -> Self {
        Self(Mutex::new(PortablePhase::Pending(mode)))
    }

    /// 单次加锁读取待确认、正在初始化两种互斥状态。
    pub(crate) fn portable_flags(&self) -> (bool, bool) {
        match *self.0.lock().unwrap() {
            PortablePhase::Pending(_) => (true, false),
            PortablePhase::Initializing { .. } => (false, true),
            PortablePhase::Ready => (false, false),
        }
    }

    pub(crate) fn pending_mode(&self) -> Option<quota_core::RuntimeMode> {
        match &*self.0.lock().unwrap() {
            PortablePhase::Pending(mode) => Some(mode.clone()),
            _ => None,
        }
    }

    pub(crate) fn claim(&self) -> Option<quota_core::RuntimeMode> {
        let mut phase = self.0.lock().unwrap();
        if let PortablePhase::Pending(mode) = &*phase {
            let mode = mode.clone();
            *phase = PortablePhase::Initializing { closed: false };
            Some(mode)
        } else {
            None
        }
    }

    #[cfg(desktop)]
    pub(crate) fn on_close(&self) -> bool {
        match &mut *self.0.lock().unwrap() {
            PortablePhase::Pending(_) => true,
            PortablePhase::Initializing { closed } => {
                *closed = true;
                false
            }
            PortablePhase::Ready => false,
        }
    }

    #[cfg(desktop)]
    pub(crate) fn on_open(&self) {
        if let PortablePhase::Initializing { closed } = &mut *self.0.lock().unwrap() {
            *closed = false;
        }
    }

    pub(crate) fn finish(&self, mode: quota_core::RuntimeMode, success: bool) -> bool {
        let mut phase = self.0.lock().unwrap();
        let exit = !success && matches!(*phase, PortablePhase::Initializing { closed: true });
        *phase = if success {
            PortablePhase::Ready
        } else {
            PortablePhase::Pending(mode)
        };
        exit
    }
}

#[cfg(all(test, desktop))]
#[test]
fn portable_gate_closing_while_initializing_exits_only_on_failure() {
    let mode = quota_core::RuntimeMode::Portable {
        root: "unused".into(),
    };
    let gate = BootGate::new(mode.clone());
    assert_eq!(gate.portable_flags(), (true, false));
    assert!(gate.on_close(), "尚未确认时直接退出");
    let claimed = gate.claim().unwrap();
    assert_eq!(gate.portable_flags(), (false, true));
    assert!(gate.claim().is_none());
    assert!(!gate.on_close(), "认领后等初始化结果");
    assert!(gate.finish(claimed, false), "失败且确认窗已关必须退出");
    let claimed = gate.claim().unwrap();
    assert!(!gate.finish(claimed, false), "窗口未关允许重试");
    let claimed = gate.claim().unwrap();
    assert!(!gate.on_close());
    assert!(!gate.finish(claimed, true), "成功后由托盘驻留");
    assert_eq!(gate.portable_flags(), (false, false));
    assert!(!gate.on_close());
}

/// 当前 epoch 毫秒。
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 网络代理（主机/端口）变更后热重建查询引擎（save_settings 调用）。
///
/// `trigger` 进入 `engine_rebuild` 事件日志（settings_change / reconcile）；
/// 启动路径不经此处（AppState::init 直接 build_engine，以 startup 事件
/// 记录），代理诊断时用于区分引擎被谁换过、何时换的。
pub(crate) fn install_engine(
    state: &AppState,
    settings: &Settings,
    engine: QueryEngine,
    trigger: &str,
) {
    let (proxy_host, proxy_port) = settings.proxy_route();
    *state.engine.write().unwrap() = engine;
    quota_core::qt_event!(
        info,
        "engine_rebuild",
        {
            "trigger": trigger,
            "proxy_host": proxy_host,
            "proxy_port": proxy_port,
        }
    );
}

/// 代理端口磁盘对账自愈：内存端口为空时读磁盘 settings 比对，磁盘有
/// 端口（典型成因：启动加载抖动回退了默认值）则整体以磁盘同步内存并
/// 热重建引擎。返回 true = 已修复。
///
/// 窄触发设计：内存端口非空直接返回（一次读锁，零磁盘开销），只在
/// "将要产生『未配置代理端口』确定性错误"的脱节状态才触碰磁盘——
/// 正常态永不覆盖内存，避免与用户刚保存的设置竞争。
/// 候选引擎不可用时，保持原内存设置及引擎并返回 false。
pub fn reconcile_proxy_from_disk(state: &AppState) -> bool {
    if state.settings.read().unwrap().update_proxy_port.is_some() {
        return false;
    }
    let _barrier = state.commit_guard.barrier.write().unwrap();
    let mut current = state.settings.write().unwrap();
    if current.update_proxy_port.is_some() {
        return false;
    }
    let disk = Settings::load(&state.paths.settings());
    let (host, port) = disk.proxy_route();
    if port.is_none() {
        return false;
    }
    let engine = match build_engine(host, port) {
        Ok(engine) => engine,
        Err(e) => {
            log::warn!("代理端口对账后重建查询引擎失败：{e}");
            return false;
        }
    };
    install_engine(state, &disk, engine, "reconcile");
    #[cfg(desktop)]
    state
        .poll_scheduler
        .set_interval(disk.refresh_interval_minutes);
    *current = disk;
    quota_core::qt_event!(
        info,
        "proxy_reconcile",
        {
            "recovered": true,
            "port": port,
        }
    );
    true
}

/// 按代理主机/端口构造双通道查询引擎：直连通道恒在，代理通道仅在配了
/// 全局网络代理端口时装配（条目 use_proxy 决定路由，未配端口而条目
/// 开代理 → 引擎路由层确定性引导）。主机缺省回退 127.0.0.1（桌面本机
/// 代理语义；Android 经主机字段指向电脑等远程代理）。
pub(crate) fn build_engine(
    proxy_host: Option<&str>,
    proxy_port: Option<u16>,
) -> Result<QueryEngine, quota_core::http::HttpError> {
    let proxy = quota_core::update::proxy_url_of_host(proxy_host, proxy_port);
    QueryEngine::with_query_channels(proxy.as_deref())
}

pub(crate) fn restore_snapshots(
    paths: &DataPaths,
    config: &AppConfig,
) -> HashMap<String, EntryState> {
    Snapshots::load(&paths.snapshot())
        .entries
        .into_iter()
        .filter_map(|(id, snap)| {
            let entry = config.providers.iter().find(|p| p.id == id)?;
            let source = crate::commands::source_fingerprint(entry);
            if snap
                .source_hash
                .as_ref()
                .is_some_and(|hash| *hash != source.digest())
            {
                return None;
            }
            Some((
                id,
                EntryState {
                    from_snapshot: true,
                    source: Some(std::sync::Arc::new(source)),
                    source_hash: snap.source_hash,
                    ..EntryState::from_sample(snap.data, snap.at, Some(&entry.kind))
                },
            ))
        })
        .collect()
}

impl AppState {
    /// 初始化：按运行形态打开保险库（安装态 keyring / 便携态
    /// `Data/portable.key`）、构造引擎、恢复设置与快照。
    ///
    /// 便携形态的防御：密钥文件必须已存在（首启建钥的确认门控在
    /// 调用方完成，见 lib.rs BootGate）——此处缺失即报错，杜绝任何
    /// 未经「固定安全提示 + 显式确认」的静默建钥路径。
    pub fn init(mode: quota_core::RuntimeMode) -> Result<Self, String> {
        let paths = DataPaths::new(match &mode {
            quota_core::RuntimeMode::Installed { data_dir } => data_dir.clone(),
            quota_core::RuntimeMode::Portable { root } => Some(root.clone()),
        })?;
        let vault = match &mode {
            quota_core::RuntimeMode::Installed { .. } => {
                Vault::open(&quota_core::KeyringStore::new())
            }
            quota_core::RuntimeMode::Portable { root } => {
                let key_path = quota_core::portable_key_path(root);
                if !key_path.is_file() {
                    return Err(format!(
                        "便携主密钥不存在（{}）：请先完成首次运行的安全确认",
                        key_path.display()
                    ));
                }
                Vault::open(&quota_core::FileStore::new(key_path))
            }
        }
        .map_err(|e| format!("凭据保险库初始化失败：{e}"))?;
        let settings = Settings::load(&paths.settings());
        // 查询通道代理：复用设置中的网络代理主机/端口（chatgpt.com 等
        // 被墙站点的订阅查询必需），proxy_url_of_host 与更新通道同口径。
        // 坏代理（sanitize 未能收口的形态）不阻断启动——settings 本就是
        // 非关键数据（损坏都回默认），降级直连 + 告警（review 轮定案：
        // 此前直接 Err 会把应用挡在启动失败弹窗，Android 自救需清数据）
        let engine = match build_engine(
            settings.update_proxy_host.as_deref(),
            settings.update_proxy_port,
        ) {
            Ok(engine) => engine,
            Err(e) => {
                log::warn!("代理客户端构造失败（{e}），降级直连启动");
                build_engine(None, None).map_err(|e| format!("HTTP 客户端初始化失败：{e}"))?
            }
        };
        // last_check 展示镜像从磁盘恢复（info 留空：启动后调度任务会补检）
        let last_check = settings.update_last_check;
        let (results, snapshots_pending) = match paths.existing_config() {
            Ok(Some(config)) => (restore_snapshots(&paths, &config), false),
            Ok(None) => (HashMap::new(), true),
            Err(_) => {
                log::warn!("启动时未能读取配置；保留缓存，等待读盘恢复");
                (HashMap::new(), true)
            }
        };
        // 历史库（M5）非关键：打开失败降级内存库，不阻断启动
        let history = match HistoryStore::open(&paths.history()) {
            Ok(store) => store,
            Err(e) => {
                log::warn!("历史库打开失败（本次运行不落盘）：{e}");
                HistoryStore::open_in_memory().map_err(|e| e.to_string())?
            }
        };
        // 低额度登记从磁盘灌入（#132 跨重启）：重启后既有条目的防重与
        // 恢复判定前提（「先前已进入低额度状态」）从盘上恢复
        crate::alert_state::hydrate_low_balance_notified(&paths.alert_state());
        // 启动惰性清理：删除下载目录中不新于当前版本的旧安装包/旧 zip
        // （安装成功后的回收路径；失败仅告警，见 update_ctl 契约）
        crate::update_ctl::cleanup_stale_installers();
        // 有效定价目录（缓存 vs 内置种子；本地读取不联网）
        let catalog = quota_core::load_effective(paths.root());
        // 启动事件：版本/运行形态/数据目录进日志（代理诊断的时间锚点）
        quota_core::qt_event!(
            info,
            "startup",
            {
                "version": env!("CARGO_PKG_VERSION"),
                "mode": if mode.is_portable() { "portable" } else { "installed" },
                "data_dir": paths.root.display().to_string(),
            }
        );
        let commit_guard = commit_guard_for_path(paths.root());
        let resolved_theme = crate::theme_watch::resolve_current_dark(&settings.theme);
        let message_center = crate::message_center::MessageCenterState::default();
        #[cfg(desktop)]
        let message_center = {
            let mut center = message_center;
            let _barrier = commit_guard.barrier.write().unwrap();
            let notices = crate::commands::take_balance_alerts_locked(&commit_guard, &paths);
            center.accept_balance_notices(&notices, now_ms());
            center
        };
        Ok(Self {
            engine: std::sync::RwLock::new(engine),
            vault,
            settings: RwLock::new(settings),
            results: RwLock::new(results),
            snapshots_pending: snapshots_pending.into(),
            commit_guard,
            paths,
            mode,
            #[cfg(desktop)]
            poll_scheduler: Default::default(),
            querying: Default::default(),
            message_center: Mutex::new(message_center),
            resolved_theme: RwLock::new(resolved_theme),
            // last_check 展示镜像从磁盘恢复（info 留空：启动后调度任务会补检）
            update_ctl: RwLock::new(UpdateCtlState {
                last_check,
                ..Default::default()
            }),
            installer_downloads: Default::default(),
            webdav: Default::default(),
            github_auth: crate::github_auth_ctl::GithubAuthCtl::default(),
            last_peak: RwLock::new(HashMap::new()),
            history: Mutex::new(history),
            catalog: RwLock::new(catalog),
            catalog_updating: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// 首次成功读盘时在结果表写锁内恢复同源快照。已有新采样优先；随后不再读缓存文件。
    pub(crate) fn load_config(&self) -> Result<AppConfig, String> {
        use std::sync::atomic::Ordering;
        if !self.snapshots_pending.load(Ordering::Acquire) {
            return AppConfig::load(&self.paths.config()).map_err(|e| e.to_string());
        }
        self.config_for_snapshots().map(Option::unwrap_or_default)
    }

    pub(crate) fn config_for_snapshots(&self) -> Result<Option<AppConfig>, String> {
        use std::sync::atomic::Ordering;
        let Some(cfg) = self.paths.existing_config()? else {
            return Ok(None);
        };
        if self.snapshots_pending.load(Ordering::Acquire) {
            let mut results = self.results.write().unwrap();
            if self.snapshots_pending.load(Ordering::Relaxed) {
                for (id, sample) in restore_snapshots(&self.paths, &cfg) {
                    results.entry(id).or_insert(sample);
                }
                self.snapshots_pending.store(false, Ordering::Release);
            }
        }
        Ok(Some(cfg))
    }

    /// 配置与结果按源指纹联结。读取失败由调用方决定保留旧视图或返回空结果。
    pub(crate) fn matching_results<'a>(
        cfg: &'a AppConfig,
        results: &'a HashMap<String, EntryState>,
    ) -> impl Iterator<Item = (&'a String, &'a EntryState)> {
        cfg.providers.iter().filter_map(|p| {
            let sample = results.get(&p.id)?;
            (sample.source.as_deref()? == &crate::commands::source_fingerprint(p))
                .then_some((&p.id, sample))
        })
    }

    /// 当前有效定价目录（克隆快照）。
    pub fn catalog_effective(&self) -> quota_core::EffectiveCatalog {
        self.catalog.read().unwrap().clone()
    }

    /// 磁盘目录重载：出现更高 revision（本进程更新落盘或他进程写入）时
    /// 升级内存快照并返回 true（调用方据此广播目录变更事件）。
    pub fn catalog_reload_if_newer(&self) -> bool {
        let on_disk = quota_core::load_effective(self.paths.root());
        let mut current = self.catalog.write().unwrap();
        if on_disk.catalog.revision > current.catalog.revision {
            *current = on_disk;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 契约：ErrorInfo 分类字符串与 CLI --json 约定一致。
    #[test]
    fn error_info_kind_strings() {
        let t = ErrorInfo::from_query_error(&quota_core::QueryError::transient("x"));
        assert_eq!(t.kind, "transient");
        let d = ErrorInfo::from_query_error(&quota_core::QueryError::deterministic("y"));
        assert_eq!(d.kind, "deterministic");
        assert_eq!(d.message, "y");
    }

    /// 契约：便携形态的 init 防御——密钥文件必须已存在（首启建钥的
    /// 确认门控在调用方），缺失即确定性错误，绝不静默建钥；key 就位后
    /// init 成功且 paths/mode 均绑定便携数据根（FileStore 后端互通）。
    #[test]
    fn app_state_init_portable_requires_existing_key() {
        let root = std::env::temp_dir().join(format!("qt-init-port-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mode = quota_core::RuntimeMode::Portable { root: root.clone() };

        let err = match AppState::init(mode.clone()) {
            Err(e) => e,
            Ok(_) => panic!("密钥缺失时 init 不应成功"),
        };
        assert!(
            err.contains("便携主密钥不存在") && err.contains("portable.key"),
            "缺失密钥应确定性报错并带路径：{err}"
        );
        assert!(
            !quota_core::portable_key_path(&root).exists(),
            "防御分支不得创建密钥"
        );

        // 就位后成功：mode/paths 绑定便携根，密钥经 FileStore 互通
        quota_core::Vault::open(&quota_core::FileStore::new(quota_core::portable_key_path(
            &root,
        )))
        .unwrap();
        let state = AppState::init(mode).unwrap();
        assert!(state.mode.is_portable());
        assert_eq!(state.paths.config(), root.join("config.json"));
        assert_eq!(state.paths.settings(), root.join("settings.json"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 契约：坏代理（磁盘手改绕过 sanitize、拼接出非法 URL 的 host）
    /// 不得阻断启动——init 降级直连 + 告警（settings 是非关键数据，
    /// 第 2 轮 review 定案：此前直接 Err 会把应用挡在启动失败弹窗，
    /// Android 自救需清数据连带丢凭据）。
    #[test]
    fn app_state_init_degrades_on_invalid_proxy() {
        let root = std::env::temp_dir().join(format!("qt-init-proxy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mode = quota_core::RuntimeMode::Portable { root: root.clone() };
        quota_core::Vault::open(&quota_core::FileStore::new(quota_core::portable_key_path(
            &root,
        )))
        .unwrap();
        // 全角冒号主机：保存路径的 sanitize/URL 预检可拦，但磁盘手改
        // 绕过一切收口——init 必须兜住（拼出的 URL 使 reqwest 拒绝构造）
        let paths = DataPaths::new(Some(root.clone())).unwrap();
        Settings {
            update_proxy_port: Some(7897),
            update_proxy_host: Some("１９２：８０".into()),
            ..Settings::default()
        }
        .save(&paths.settings())
        .unwrap();

        let state = AppState::init(mode).expect("坏代理应降级直连而非挡启动");
        assert!(state.mode.is_portable());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 契约：--data-dir 覆盖生效；缺省落到 ~/.quotatray。
    #[test]
    fn data_paths_respect_override() {
        let p = DataPaths::new(Some(PathBuf::from("/tmp/sandbox"))).unwrap();
        assert_eq!(p.config(), PathBuf::from("/tmp/sandbox/config.json"));
        assert_eq!(p.snapshot(), PathBuf::from("/tmp/sandbox/cache.json"));
        assert_eq!(
            p.alert_state(),
            PathBuf::from("/tmp/sandbox/alert_state.json"),
            "提醒状态文件跟随数据根派生"
        );
        assert_eq!(
            p.logs(),
            PathBuf::from("/tmp/sandbox/logs"),
            "日志目录跟随数据根派生"
        );
        let default = DataPaths::new(None).unwrap();
        assert!(
            default.config().ends_with(".quotatray\\config.json")
                || default.config().ends_with(".quotatray/config.json")
        );
    }

    /// 手工组装最小 AppState（AppState 依赖 keyring，测试绕开生产构造；
    /// 与 update_ctl 测试的 sandbox_state 同款）。
    fn sandbox_state(dir: &std::path::Path) -> AppState {
        let paths = DataPaths::new(Some(dir.to_path_buf())).unwrap();
        let catalog = quota_core::load_effective(paths.root());
        let vault = quota_core::Vault::open(&quota_core::InMemoryStore::new()).unwrap();
        let engine = quota_core::QueryEngine::with_default_client().unwrap();
        let commit_guard = commit_guard_for_path(paths.root());
        AppState {
            mode: quota_core::RuntimeMode::Installed {
                data_dir: Some(dir.to_path_buf()),
            },
            engine: std::sync::RwLock::new(engine),
            vault,
            paths,
            settings: RwLock::new(Settings::default()),
            results: RwLock::new(HashMap::new()),
            snapshots_pending: false.into(),
            commit_guard,
            #[cfg(desktop)]
            poll_scheduler: Default::default(),
            querying: Default::default(),
            message_center: Default::default(),
            resolved_theme: RwLock::new(false),
            update_ctl: RwLock::new(crate::update_ctl::UpdateCtlState::default()),
            installer_downloads: Default::default(),
            webdav: Default::default(),
            github_auth: crate::github_auth_ctl::GithubAuthCtl::default(),
            last_peak: RwLock::new(HashMap::new()),
            catalog: RwLock::new(catalog),
            catalog_updating: std::sync::atomic::AtomicBool::new(false),
            history: std::sync::Mutex::new(quota_core::HistoryStore::open_in_memory().unwrap()),
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qt-reconcile-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 契约：内存端口为空而磁盘有端口（启动加载抖动丢字段）→ 同步内存
    /// 并重建引擎，返回 true。同步是 `*guard = disk` 整体替换——磁盘
    /// host 随端口一并进内存（review 轮钉住的语义）。
    #[test]
    fn reconcile_recovers_port_from_disk() {
        let dir = temp_dir("recover");
        let state = sandbox_state(&dir);
        Settings {
            update_proxy_port: Some(7897),
            update_proxy_host: Some("192.168.1.5".into()),
            ..Settings::default()
        }
        .save(&state.paths.settings())
        .unwrap();

        assert!(reconcile_proxy_from_disk(&state), "脱节状态应修复");
        assert_eq!(
            state.settings.read().unwrap().update_proxy_port,
            Some(7897),
            "内存端口已从磁盘同步"
        );
        assert_eq!(
            state.settings.read().unwrap().update_proxy_host,
            Some("192.168.1.5".into()),
            "内存代理主机随整体替换一并从磁盘同步"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 契约：内存端口非空（正常态）不触盘不改动——磁盘端口与内存不同
    /// 也不覆盖，避免与用户刚保存的设置竞争。
    #[test]
    fn reconcile_noop_when_memory_has_port() {
        let dir = temp_dir("noop");
        let state = sandbox_state(&dir);
        *state.settings.write().unwrap() = Settings {
            update_proxy_port: Some(1080),
            ..Settings::default()
        };
        Settings {
            update_proxy_port: Some(7897),
            ..Settings::default()
        }
        .save(&state.paths.settings())
        .unwrap();

        assert!(!reconcile_proxy_from_disk(&state));
        assert_eq!(
            state.settings.read().unwrap().update_proxy_port,
            Some(1080),
            "正常态内存不被磁盘覆盖"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 契约：内存与磁盘都无端口（用户确实没配）→ 不动，返回 false。
    #[test]
    fn reconcile_noop_when_disk_also_empty() {
        let dir = temp_dir("both-empty");
        let state = sandbox_state(&dir);

        assert!(!reconcile_proxy_from_disk(&state));
        assert_eq!(state.settings.read().unwrap().update_proxy_port, None);
        std::fs::remove_dir_all(&dir).ok();
    }
}
