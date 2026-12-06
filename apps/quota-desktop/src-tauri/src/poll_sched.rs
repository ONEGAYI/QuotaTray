//! 每个启用条目独占一个等待循环。控制句柄只传递最新计划，不积压到点或刷新请求。
#![cfg_attr(not(any(desktop, test)), allow(dead_code))]

use crate::commands::{SourceFingerprint, source_fingerprint};
use quota_core::ProviderEntry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

/// 同一条目换源时可有不同代次的查询重叠；只有跨越零的边沿才广播。
#[derive(Default)]
pub(crate) struct QueryActivity {
    counts: Mutex<BTreeMap<String, usize>>,
}

struct ActivityGuard<'a, F: Fn(&str, bool)> {
    activity: &'a QueryActivity,
    id: &'a str,
    emit: F,
}

impl<F: Fn(&str, bool)> Drop for ActivityGuard<'_, F> {
    fn drop(&mut self) {
        let mut counts = self
            .activity
            .counts
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let count = counts.get_mut(self.id).unwrap();
        *count -= 1;
        if *count == 0 {
            counts.remove(self.id);
            (self.emit)(self.id, false);
        }
    }
}

impl QueryActivity {
    pub(crate) fn ids(&self) -> Vec<String> {
        self.counts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    pub(crate) fn enter<'a, F>(&'a self, id: &'a str, emit: F) -> impl Drop + 'a
    where
        F: Fn(&str, bool) + 'a,
    {
        let guard = ActivityGuard {
            activity: self,
            id,
            emit,
        };
        let mut counts = self.counts.lock().unwrap_or_else(|p| p.into_inner());
        let count = counts.entry(id.to_owned()).or_default();
        *count += 1;
        if *count == 1 {
            (guard.emit)(id, true);
        }
        guard
    }
}

#[derive(Clone, Copy)]
struct Plan {
    interval: Duration,
    /// None 表示立即首查/刷新；Some 总是上一次结束时刻，而非下次固定节拍。
    finished: Option<Instant>,
}

type Control = Arc<watch::Sender<Plan>>;

/// 弱引用绑定到具体计划：删除或换源后，迟到的手动查询不能推迟新源的查询。
pub(crate) struct Completion(Weak<watch::Sender<Plan>>);

impl Completion {
    pub(crate) fn finish(&self) -> bool {
        let Some(tx) = self.0.upgrade() else {
            return false;
        };
        tx.send_modify(|plan| plan.finished = Some(Instant::now()));
        true
    }
}

struct PollWorker {
    changes: watch::Receiver<Plan>,
    completion: Completion,
}

impl PollWorker {
    async fn run<F: Future<Output = ()>>(mut self, mut query: impl FnMut() -> F) {
        loop {
            let plan = *self.changes.borrow_and_update();
            if self.changes.has_changed().is_err() {
                return;
            }
            if let Some(end) = plan.finished {
                tokio::select! {
                    biased;
                    changed = self.changes.changed() => {
                        if changed.is_err() { return; }
                        continue;
                    }
                    _ = tokio::time::sleep_until(end + plan.interval) => {}
                }
            }
            // 查询期间的刷新并入本轮；间隔可改，但不打断正在提交的查询。
            query().await;
            if !self.completion.finish() {
                return;
            }
        }
    }
}

struct Scheduled {
    source: Arc<SourceFingerprint>,
    tx: Control,
}

#[derive(Debug, PartialEq, Eq)]
enum DiskChange {
    Unchanged,
    ListOnly,
    Sources,
}

#[derive(Default)]
struct ObservedList {
    revision: Option<u64>,
    ids: HashSet<String>, // 包括没有轮询任务的禁用条目
}

#[derive(Default)]
pub(crate) struct PollScheduler {
    entries: Mutex<HashMap<String, Scheduled>>,
    observed_list: Mutex<ObservedList>,
}

impl PollScheduler {
    #[cfg(desktop)]
    pub(crate) fn source(&self, id: &str) -> Option<Arc<SourceFingerprint>> {
        self.entries
            .lock()
            .unwrap()
            .get(id)
            .map(|p| p.source.clone())
    }

    #[cfg(all(test, desktop))]
    pub(crate) fn seed_plan(&self, entry: &ProviderEntry) {
        self.upsert(entry, false, 5, None, |_, _| {});
    }

    fn upsert(
        &self,
        entry: &ProviderEntry,
        restart: bool,
        minutes: u32,
        finished: Option<Instant>,
        spawn: impl FnOnce(PollWorker, Arc<SourceFingerprint>),
    ) {
        self.observed_list
            .lock()
            .unwrap()
            .ids
            .insert(entry.id.clone());
        let mut entries = self.entries.lock().unwrap();
        let source = Arc::new(source_fingerprint(entry));
        if !entry.enabled {
            entries.remove(&entry.id);
        } else if restart
            || entries
                .get(&entry.id)
                .is_none_or(|prev| prev.source != source)
        {
            let (tx, changes) = watch::channel(Plan {
                interval: interval(minutes),
                finished,
            });
            let tx = Arc::new(tx);
            let completion = Completion(Arc::downgrade(&tx));
            entries.insert(
                entry.id.clone(),
                Scheduled {
                    source: source.clone(),
                    tx,
                },
            );
            spawn(
                PollWorker {
                    changes,
                    completion,
                },
                source,
            );
        }
    }

    pub(crate) fn completion(&self, id: &str) -> Option<Completion> {
        self.entries
            .lock()
            .unwrap()
            .get(id)
            .map(|p| Completion(Arc::downgrade(&p.tx)))
    }

    pub(crate) fn remove(&self, id: &str) {
        self.observed_list.lock().unwrap().ids.remove(id);
        self.entries.lock().unwrap().remove(id);
    }

    pub(crate) fn clear(&self) {
        *self.observed_list.lock().unwrap() = Default::default();
        self.entries.lock().unwrap().clear();
    }

    pub(crate) fn set_interval(&self, minutes: u32) {
        for p in self.entries.lock().unwrap().values() {
            p.tx.send_modify(|plan| plan.interval = interval(minutes));
        }
    }

    /// 保存完整 ID 集和展示修订号，不在调度器里另存整套头像或凭据。
    fn observe_list(&self, providers: &[ProviderEntry]) -> (bool, Vec<String>) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        for p in providers {
            // 完整条目（含禁用项）决定列表/编辑表单版本。
            // 按 JSON 值而非序列化字节比较，对象键序变化不触发伪更新。
            serde_json::to_value(p).unwrap().hash(&mut h);
        }
        let next = h.finish();
        let ids: HashSet<_> = providers.iter().map(|p| p.id.clone()).collect();
        let mut observed = self.observed_list.lock().unwrap();
        let removed = observed.ids.difference(&ids).cloned().collect();
        let changed = observed.revision != Some(next);
        *observed = ObservedList {
            revision: Some(next),
            ids,
        };
        (changed, removed)
    }

    /// 对账与显式刷新共用同一轮差异计算；新计划自带首查，不能再唤醒一次。
    #[cfg(test)]
    fn refresh_from_disk(
        &self,
        path: &std::path::Path,
        refresh: bool,
        invalidate: impl FnMut(&str, Option<&ProviderEntry>),
        start: impl FnMut(&ProviderEntry),
    ) -> Result<DiskChange, quota_core::config::ConfigError> {
        Ok(self.reconcile(
            &quota_core::AppConfig::load(path)?,
            refresh,
            invalidate,
            start,
        ))
    }

    fn reconcile(
        &self,
        cfg: &quota_core::AppConfig,
        refresh: bool,
        mut invalidate: impl FnMut(&str, Option<&ProviderEntry>),
        mut start: impl FnMut(&ProviderEntry),
    ) -> DiskChange {
        let mut missing: HashMap<_, _> = cfg
            .providers
            .iter()
            .filter(|p| p.enabled)
            .map(|p| (p.id.as_str(), p))
            .collect();
        let mut retired = HashMap::new();
        self.entries.lock().unwrap().retain(|id, plan| {
            if missing
                .get(id.as_str())
                .is_some_and(|p| source_fingerprint(p) == *plan.source)
            {
                missing.remove(id.as_str());
                if refresh {
                    plan.tx.send_modify(|plan| plan.finished = None);
                }
                true
            } else {
                let same_account = missing
                    .get(id.as_str())
                    .copied()
                    .filter(|p| plan.source.same_account(p));
                retired.insert(id.clone(), same_account);
                false
            }
        });
        let (list_changed, removed) = self.observe_list(&cfg.providers);
        for id in removed {
            retired.insert(id, None);
        }
        let changed = if !retired.is_empty() || !missing.is_empty() {
            DiskChange::Sources
        } else if list_changed {
            DiskChange::ListOnly
        } else {
            DiskChange::Unchanged
        };
        for (id, same_account) in retired {
            invalidate(&id, same_account);
        }
        for p in missing.into_values() {
            start(p);
        }
        changed
    }
}

fn interval(minutes: u32) -> Duration {
    Duration::from_secs(u64::from(minutes.max(1)) * 60)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod desktop {
    use super::DiskChange;
    use crate::state::AppState;
    use quota_core::ProviderEntry;
    use tauri::{AppHandle, Manager};

    pub(crate) fn sync_entry(
        app: &AppHandle,
        state: &AppState,
        entry: &ProviderEntry,
        restart: bool,
    ) {
        start_entry(app, state, entry, restart, None);
    }

    // 手动查询本身就是首查：换源时先挂等待计划，结束回执再校正下一次到点。
    pub(crate) fn adopt_manual(app: &AppHandle, state: &AppState, entry: &ProviderEntry) {
        start_entry(app, state, entry, false, Some(tokio::time::Instant::now()));
    }

    fn start_entry(
        app: &AppHandle,
        state: &AppState,
        entry: &ProviderEntry,
        restart: bool,
        finished: Option<tokio::time::Instant>,
    ) {
        let settings = state.settings.read().unwrap();
        state.poll_scheduler.upsert(
            entry,
            restart,
            settings.refresh_interval_minutes,
            finished,
            |worker, source| {
                let (app, id) = (app.clone(), entry.id.clone());
                tauri::async_runtime::spawn(worker.run(move || {
                    let (app, id, source) = (app.clone(), id.clone(), source.clone());
                    async move {
                        let _ = crate::commands::refetch_for_source(&app, id, Some(&source)).await;
                    }
                }));
            },
        );
    }

    /// 调用者持配置写锁或全局写屏障。合并导入必须读取生效配置，而非迁移包里的子集。
    pub(crate) fn reload(app: &AppHandle, state: &AppState) {
        state.poll_scheduler.clear();
        match state.load_config() {
            Ok(cfg) => {
                state.poll_scheduler.observe_list(&cfg.providers);
                for entry in cfg.providers {
                    sync_entry(app, state, &entry, false);
                }
            }
            Err(e) => log::warn!("读取轮询配置失败：{e}"),
        }
    }

    pub(crate) fn sync_disk(app: &AppHandle, refresh: bool) {
        let state = app.state::<AppState>();
        let mut rebound = Vec::new();
        let result = state.commit_guard.with_config_write(|| {
            let cfg = state.load_config()?;
            Ok::<_, String>(state.poll_scheduler.reconcile(
                &cfg,
                refresh,
                |id, same_account| {
                    crate::commands::retire_poll_source(&state, id, same_account);
                    if same_account.is_some() {
                        rebound.push(id.to_owned());
                    }
                },
                |p| sync_entry(app, &state, p, false),
            ))
        });
        for id in rebound {
            crate::commands::redispatch_pending_alerts(app, &state, Some(&id));
        }
        match result {
            Ok(DiskChange::Sources) => {
                crate::message_center::changed(app);
                crate::commands::after_state_change(app, &state);
                let _ = tauri::Emitter::emit(app, "providers-changed", ());
            }
            Ok(DiskChange::ListOnly) => {
                crate::tray::rebuild(app, &state);
                crate::commands::emit_provider_list_changed(app);
            }
            Ok(DiskChange::Unchanged) => {}
            Err(e) => log::warn!("读取轮询配置失败：{e}"),
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) use desktop::{adopt_manual, reload, sync_disk, sync_entry};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::time::advance;

    /// 走生产同一个任务循环；用虚拟时钟和计数器代替平台请求。
    fn plan(
        s: &PollScheduler,
        id: &str,
        enabled: bool,
        new_source: bool,
        minutes: u32,
        work: u64,
        count: &Arc<AtomicUsize>,
    ) {
        let entry = serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "kind":{"type":"native","provider":"deepseek"}, "enabled":enabled
        }))
        .unwrap();
        plan_entry(s, &entry, new_source, minutes, work, count);
    }

    fn plan_entry(
        s: &PollScheduler,
        entry: &ProviderEntry,
        restart: bool,
        minutes: u32,
        work: u64,
        count: &Arc<AtomicUsize>,
    ) {
        let count = count.clone();
        s.upsert(entry, restart, minutes, None, |worker, _| {
            tokio::spawn(worker.run(move || {
                count.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(work))
            }));
        });
    }

    async fn step(seconds: u64) {
        tokio::task::yield_now().await;
        advance(Duration::from_secs(seconds)).await;
        tokio::task::yield_now().await;
    }

    fn write_config(path: &std::path::Path, entries: &[(&str, bool)]) {
        let providers: Vec<_> = entries.iter().map(|(id, enabled)| serde_json::json!({
            "id": id, "name": id, "kind": {"type": "native", "provider": "deepseek"}, "enabled": enabled
        })).collect();
        std::fs::write(
            path,
            serde_json::json!({ "providers": providers }).to_string(),
        )
        .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn tray_refresh_reconciles_disk_without_restarting_or_double_querying() {
        let path = std::env::temp_dir().join(format!("quota-poll-{}.json", uuid::Uuid::new_v4()));
        let s = PollScheduler::default();
        let counts = ["keep", "disabled", "removed", "enabled", "new"]
            .map(|id| (id, Arc::new(AtomicUsize::new(0))))
            .into_iter()
            .collect::<HashMap<_, _>>();
        let refresh = || {
            s.refresh_from_disk(
                &path,
                true,
                |_, _| {},
                |p| plan_entry(&s, p, false, 1, 1, &counts[p.id.as_str()]),
            )
        };
        let calls = || {
            ["keep", "disabled", "removed", "enabled", "new"]
                .map(|id| counts[id].load(Ordering::SeqCst))
        };
        write_config(
            &path,
            &[
                ("keep", true),
                ("disabled", true),
                ("removed", true),
                ("enabled", false),
            ],
        );
        refresh().unwrap();
        step(1).await;
        assert_eq!(calls(), [1, 1, 1, 0, 0]);
        let original = s.completion("keep").unwrap();

        write_config(
            &path,
            &[
                ("new", true),
                ("enabled", true),
                ("keep", true),
                ("disabled", false),
            ],
        );
        refresh().unwrap();
        step(1).await;
        assert_eq!(calls(), [2, 1, 1, 1, 1]);
        assert!(original.finish(), "未删的条目应沿用原任务，而不是清表重建");
        step(59).await;
        assert_eq!(calls(), [2, 1, 1, 1, 1]);
        step(1).await;
        assert_eq!(calls(), [3, 1, 1, 2, 2], "只有磁盘中仍启用的条目持续轮询");

        std::fs::write(&path, "{").unwrap();
        assert!(refresh().is_err());
        assert!(s.completion("new").is_some(), "读坏配置不能清掉已有任务");
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(desktop)]
    #[test]
    fn round4_settings_recovery_updates_existing_poll_interval() {
        let root = std::env::temp_dir().join(format!("qt-r4-interval-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        quota_core::Vault::open(&quota_core::FileStore::new(quota_core::portable_key_path(
            &root,
        )))
        .unwrap();
        let state =
            crate::state::AppState::init(quota_core::RuntimeMode::Portable { root: root.clone() })
                .unwrap();
        write_config(&state.paths.config(), &[("keep", true)]);
        let cfg = quota_core::AppConfig::load(&state.paths.config()).unwrap();
        state.poll_scheduler.seed_plan(&cfg.providers[0]);
        crate::settings::Settings {
            refresh_interval_minutes: 17,
            update_proxy_port: Some(7897),
            ..Default::default()
        }
        .save(&state.paths.settings())
        .unwrap();
        assert!(crate::state::reconcile_proxy_from_disk(&state));
        assert_eq!(
            state.poll_scheduler.entries.lock().unwrap()["keep"]
                .tx
                .borrow()
                .interval,
            Duration::from_secs(17 * 60)
        );
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn round4_deleted_disabled_entry_retires_its_balance_group() {
        let path = std::env::temp_dir().join(format!("qt-r4-off-{}.json", uuid::Uuid::new_v4()));
        write_config(&path, &[("keep", false), ("gone", false)]);
        let sched = PollScheduler::default();
        let reconcile = || {
            let mut retired = vec![];
            let changed = sched
                .refresh_from_disk(
                    &path,
                    false,
                    |id, account| {
                        assert!(account.is_none());
                        retired.push(id.to_owned());
                    },
                    |_| panic!("禁用条目不能启动查询"),
                )
                .unwrap();
            (changed, retired)
        };
        assert_eq!(reconcile().0, DiskChange::ListOnly);
        write_config(&path, &[("keep", false)]);
        assert_eq!(reconcile(), (DiskChange::Sources, vec!["gone".to_owned()]));
        assert_eq!(reconcile(), (DiskChange::Unchanged, vec![]));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn round3_disabled_edit_notifies_list_without_scheduling_queries() {
        let path = std::env::temp_dir().join(format!("qt-disabled-{}.json", uuid::Uuid::new_v4()));
        write_config(&path, &[("off", false)]);
        let sched = PollScheduler::default();
        let sync = || {
            sched
                .refresh_from_disk(
                    &path,
                    false,
                    |_, _| panic!("不能换票"),
                    |_| panic!("不能开查询"),
                )
                .unwrap()
        };
        assert_eq!(sync(), DiskChange::ListOnly);
        let mut cfg = quota_core::AppConfig::load(&path).unwrap();
        cfg.providers[0].use_proxy = true;
        cfg.save(&path).unwrap();
        assert_eq!(sync(), DiskChange::ListOnly);
        assert_eq!(sync(), DiskChange::Unchanged);
        cfg.providers[0].base_url = Some("https://changed.invalid".into());
        cfg.save(&path).unwrap();
        assert_eq!(sync(), DiskChange::ListOnly);
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn hot_sync_replaces_only_changed_source_even_during_a_query() {
        let path = std::env::temp_dir().join(format!("quota-source-{}.json", uuid::Uuid::new_v4()));
        write_config(&path, &[("account", true)]);
        let s = PollScheduler::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let invalidated = std::cell::RefCell::new(Vec::new());
        let sync = |refresh| {
            s.refresh_from_disk(
                &path,
                refresh,
                |id, _| invalidated.borrow_mut().push(id.to_owned()),
                |p| plan_entry(&s, p, false, 1, 20, &calls),
            )
            .unwrap()
        };
        sync(false);
        step(1).await;
        let mut cfg = quota_core::AppConfig::load(&path).unwrap();
        cfg.providers[0].name = "只改名".into();
        cfg.providers[0].avatar = Some("brand:deepseek".into());
        cfg.providers[0].pricing = Some(quota_core::PricingConfig {
            model: Some("display-only".into()),
            ..Default::default()
        });
        cfg.save(&path).unwrap();
        assert_eq!(sync(false), DiskChange::ListOnly, "展示变更也须通知窗口");
        assert_eq!(sync(false), DiskChange::Unchanged, "同一版展示只通知一次");
        step(1).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(invalidated.borrow().is_empty());
        let old = s.completion("account").unwrap();
        cfg.providers[0].api_key_enc = Some("v1:test-only".into());
        cfg.save(&path).unwrap();
        sync(true);
        step(1).await;
        assert!(!old.finish());
        assert_eq!(*invalidated.borrow(), ["account"]);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "旧查询仍在途，新源首查一次，不额外唤醒"
        );
        step(20).await;
        sync(false);
        step(59).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        step(1).await;
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn independent_first_queries_and_completion_based_intervals() {
        let s = PollScheduler::default();
        let (slow, fast) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        plan(&s, "慢", true, false, 0, 150, &slow);
        plan(&s, "快", true, false, 0, 5, &fast);
        step(5).await;
        assert_eq!(slow.load(Ordering::SeqCst), 1);
        assert_eq!(fast.load(Ordering::SeqCst), 1);
        step(59).await;
        assert_eq!(fast.load(Ordering::SeqCst), 1);
        step(1).await;
        assert_eq!(fast.load(Ordering::SeqCst), 2);
        step(85).await;
        step(59).await;
        assert_eq!(slow.load(Ordering::SeqCst), 1);
        step(1).await;
        assert_eq!(slow.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn edits_disable_remove_and_reload_replace_only_the_intended_plans() {
        let s = PollScheduler::default();
        let n = Arc::new(AtomicUsize::new(0));
        plan(&s, "甲", true, false, 1, 1, &n);
        step(10).await;
        plan(&s, "甲", true, false, 1, 1, &n);
        step(10).await;
        assert_eq!(n.load(Ordering::SeqCst), 1);
        plan(&s, "甲", true, true, 1, 1, &n);
        step(1).await;
        assert_eq!(n.load(Ordering::SeqCst), 2);
        plan(&s, "甲", false, false, 1, 1, &n);
        step(60).await;
        assert_eq!(n.load(Ordering::SeqCst), 2);
        plan(&s, "甲", true, false, 1, 1, &n);
        step(1).await;
        s.remove("甲");
        step(60).await;
        assert_eq!(n.load(Ordering::SeqCst), 3);
        plan(&s, "乙", true, false, 1, 5, &n);
        step(1).await;
        s.clear();
        plan(&s, "丙", true, false, 1, 1, &n);
        step(5).await;
        step(60).await;
        assert_eq!(n.load(Ordering::SeqCst), 6);
    }

    #[tokio::test(start_paused = true)]
    async fn interval_changes_and_immediate_refresh_use_latest_completion() {
        let s = PollScheduler::default();
        let path = std::env::temp_dir().join(format!("quota-poll-{}.json", uuid::Uuid::new_v4()));
        write_config(&path, &[("甲", true)]);
        let refresh = || {
            s.refresh_from_disk(&path, true, |_, _| {}, |_| panic!("不应重建已有任务"))
                .unwrap()
        };
        let n = Arc::new(AtomicUsize::new(0));
        plan(&s, "甲", true, false, 2, 10, &n);
        step(10).await;
        step(40).await;
        s.set_interval(1);
        step(19).await;
        assert_eq!(n.load(Ordering::SeqCst), 1);
        step(1).await;
        assert_eq!(n.load(Ordering::SeqCst), 2);
        s.set_interval(3);
        refresh();
        step(10).await;
        step(61).await;
        assert_eq!(n.load(Ordering::SeqCst), 2);
        refresh();
        step(10).await;
        assert_eq!(n.load(Ordering::SeqCst), 3);
        step(179).await;
        assert_eq!(n.load(Ordering::SeqCst), 3);
        step(1).await;
        assert_eq!(n.load(Ordering::SeqCst), 4);
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn manual_finish_resets_only_its_own_generation() {
        let s = PollScheduler::default();
        let n = Arc::new(AtomicUsize::new(0));
        plan(&s, "甲", true, false, 1, 1, &n);
        step(1).await;
        step(50).await;
        let marker = s.completion("甲").unwrap();
        marker.finish();
        step(59).await;
        assert_eq!(n.load(Ordering::SeqCst), 1);
        step(1).await;
        plan(&s, "甲", true, true, 1, 1, &n);
        step(1).await;
        step(59).await;
        marker.finish();
        step(1).await;
        assert_eq!(n.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn activity_overlaps_emit_only_edges_even_on_unwind() {
        let activity = QueryActivity::default();
        let edges = std::cell::RefCell::new(Vec::new());
        let emit = |id: &str, querying| edges.borrow_mut().push((id.to_owned(), querying));
        let outer = activity.enter("甲", emit);
        let inner = activity.enter("甲", emit);
        drop(outer);
        assert_eq!(activity.ids(), vec!["甲"]);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = inner;
            panic!("模拟查询中断");
        }));
        assert!(activity.ids().is_empty());
        assert_eq!(
            *edges.borrow(),
            vec![("甲".to_owned(), true), ("甲".to_owned(), false)]
        );
    }
}
