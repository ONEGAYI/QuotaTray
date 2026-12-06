//! 桌面消息以进程为会话；窗口仅消费快照。合并规则与移动端 messageCenterView.ts 成对。
#[cfg(any(desktop, test))]
use crate::alert_state::{BalanceNotice, BalanceNoticeKind};
use crate::state::{AppState, now_ms};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};
use tauri::{AppHandle, Emitter, State};

pub(crate) const RECOVERED_TTL_MS: u64 = 24 * 60 * 60 * 1000;
#[cfg(any(desktop, test))]
const BALANCE_CAP: usize = 5;
const CHANGED: &str = "message-center-changed";

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub(crate) enum CenterMessage {
    #[cfg_attr(not(any(desktop, test)), allow(dead_code))]
    UpdateReady { version: String },
    #[cfg(test)]
    UpdateAvailable { version: String },
    #[cfg_attr(not(any(desktop, test)), allow(dead_code))]
    LowBalance {
        provider_id: String,
        name: String,
        remaining_percent: f64,
    },
    #[cfg_attr(not(any(desktop, test)), allow(dead_code))]
    BalanceRecovered {
        provider_id: String,
        name: String,
        remaining_percent: f64,
        at: u64,
    },
}

impl CenterMessage {
    fn id(&self) -> String {
        match self {
            Self::UpdateReady { version } => format!("update-ready:{version}"),
            #[cfg(test)]
            Self::UpdateAvailable { version } => format!("update-available:{version}"),
            Self::LowBalance { provider_id, .. } => format!("low-balance:{provider_id}"),
            Self::BalanceRecovered { provider_id, .. } => {
                format!("balance-recovered:{provider_id}")
            }
        }
    }

    fn balance_group(&self) -> Option<&str> {
        match self {
            Self::LowBalance { provider_id, .. } | Self::BalanceRecovered { provider_id, .. } => {
                Some(provider_id)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct MessageCenterSnapshot {
    messages: Vec<CenterMessage>,
    seen: Vec<String>,
}

#[derive(Default)]
pub(crate) struct MessageCenterState {
    messages: Vec<CenterMessage>,
    seen: BTreeSet<String>,
    #[cfg(any(desktop, test))]
    newest: HashMap<String, u64>,
}

impl MessageCenterState {
    fn snapshot(&self) -> MessageCenterSnapshot {
        MessageCenterSnapshot {
            messages: self.messages.clone(),
            seen: self.seen.iter().cloned().collect(),
        }
    }

    fn converge_seen(&mut self) {
        self.seen
            .retain(|id| self.messages.iter().any(|m| m.id() == *id));
    }

    #[cfg(any(desktop, test))]
    fn merge_message(&mut self, incoming: CenterMessage) -> bool {
        let id = incoming.id();
        if self.messages.iter().any(|m| m.id() == id) {
            return false;
        }
        if let Some(group) = incoming.balance_group() {
            self.messages.retain(|m| m.balance_group() != Some(group));
            if self
                .messages
                .iter()
                .filter(|m| m.balance_group().is_some())
                .count()
                >= BALANCE_CAP
                && let Some(oldest) = self
                    .messages
                    .iter()
                    .position(|m| m.balance_group().is_some())
            {
                self.messages.remove(oldest);
            }
        } else {
            self.messages
                .retain(|m| std::mem::discriminant(m) != std::mem::discriminant(&incoming));
        }
        self.converge_seen();
        self.messages.push(incoming);
        true
    }

    #[cfg(any(desktop, test))]
    pub(crate) fn accept_balance_notices<'a>(
        &mut self,
        notices: impl IntoIterator<Item = &'a BalanceNotice>,
        now: u64,
    ) -> bool {
        let mut changed = false;
        for n in notices {
            if let Some(last) = self.newest.get(&n.provider_id)
                && n.seq.is_none_or(|seq| seq <= *last)
            {
                continue;
            }
            if let Some(seq) = n.seq {
                self.newest.insert(n.provider_id.clone(), seq);
            }
            let message = match n.kind {
                BalanceNoticeKind::BalanceRecovered
                    if now.saturating_sub(n.at) >= RECOVERED_TTL_MS =>
                {
                    continue;
                }
                BalanceNoticeKind::BalanceRecovered => CenterMessage::BalanceRecovered {
                    provider_id: n.provider_id.clone(),
                    name: n.name.clone(),
                    remaining_percent: n.remaining_percent,
                    at: n.at,
                },
                BalanceNoticeKind::LowBalance => CenterMessage::LowBalance {
                    provider_id: n.provider_id.clone(),
                    name: n.name.clone(),
                    remaining_percent: n.remaining_percent,
                },
            };
            changed |= self.merge_message(message);
        }
        changed
    }

    /// 配置提交内同时清卡和防乱序记录；已关闭的卡也可能仍有序号。
    pub(crate) fn retain_balance_groups(&mut self, keep: impl Fn(&str) -> bool) {
        self.messages
            .retain(|m| m.balance_group().is_none_or(&keep));
        #[cfg(any(desktop, test))]
        self.newest.retain(|id, _| keep(id));
        self.converge_seen();
    }

    fn mark_all_seen(&mut self) {
        self.seen
            .extend(self.messages.iter().map(CenterMessage::id));
    }

    fn dismiss(&mut self, id: &str) {
        self.messages.retain(|m| m.id() != id);
        self.seen.remove(id);
    }

    fn prune_recovered(&mut self, snapshot_at: &HashMap<String, u64>, now: u64) -> bool {
        let before = self.messages.len();
        self.messages.retain(|m| match m {
            CenterMessage::BalanceRecovered {
                provider_id, at, ..
            } => {
                now.saturating_sub(*at) < RECOVERED_TTL_MS
                    && !(self.seen.contains(&m.id())
                        && snapshot_at.get(provider_id).is_some_and(|s| s > at))
            }
            _ => true,
        });
        if self.messages.len() == before {
            return false;
        }
        self.converge_seen();
        true
    }
}

pub(crate) fn changed(app: &AppHandle) {
    // 只发失效信号：跨线程事件即使交错，窗口重读的也是当前权威快照。
    let _ = app.emit(CHANGED, ());
}

#[cfg(desktop)]
pub(crate) fn record_update(app: &AppHandle, state: &AppState, message: CenterMessage) {
    if state.message_center.lock().unwrap().merge_message(message) {
        changed(app);
    }
}

#[cfg(desktop)]
pub(crate) fn record_balance(app: &AppHandle, state: &AppState, notice: &BalanceNotice) {
    if state
        .message_center
        .lock()
        .unwrap()
        .accept_balance_notices([notice], now_ms())
    {
        changed(app);
    }
}

pub(crate) fn prune(app: &AppHandle, state: &AppState) {
    let removed = {
        let results = state.results.read().unwrap();
        let mut center = state.message_center.lock().unwrap();
        // 只读恢复卡片对应的成功时刻，不克隆整张结果表或用量数据。
        let at = center
            .messages
            .iter()
            .filter_map(|m| {
                if let CenterMessage::BalanceRecovered { provider_id, .. } = m {
                    Some((provider_id.clone(), results.get(provider_id)?.at?))
                } else {
                    None
                }
            })
            .collect();
        center.prune_recovered(&at, now_ms())
    };
    if removed {
        changed(app);
    }
}

#[tauri::command]
pub(crate) fn get_message_center_state(
    app: AppHandle,
    state: State<'_, AppState>,
) -> MessageCenterSnapshot {
    prune(&app, &state);
    state.message_center.lock().unwrap().snapshot()
}

#[tauri::command]
pub(crate) fn mark_message_center_seen(
    app: AppHandle,
    state: State<'_, AppState>,
) -> MessageCenterSnapshot {
    let snapshot = {
        let mut center = state.message_center.lock().unwrap();
        center.mark_all_seen();
        center.snapshot()
    };
    changed(&app);
    snapshot
}

#[tauri::command]
pub(crate) fn dismiss_message_center_item(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> MessageCenterSnapshot {
    let snapshot = {
        let mut center = state.message_center.lock().unwrap();
        center.dismiss(&id);
        center.snapshot()
    };
    changed(&app);
    snapshot
}

#[cfg(test)]
mod tests {
    use super::*;

    fn low(id: &str) -> CenterMessage {
        CenterMessage::LowBalance {
            provider_id: id.into(),
            name: id.into(),
            remaining_percent: 12.5,
        }
    }

    fn recovered(id: &str, at: u64, seq: Option<u64>) -> BalanceNotice {
        BalanceNotice {
            kind: BalanceNoticeKind::BalanceRecovered,
            provider_id: id.into(),
            name: id.into(),
            remaining_percent: 88.5,
            at,
            seq,
        }
    }

    /// 无窗口启动也接管磁盘队列；同次恢复快照不能冒充本会话刚查到的结果。
    #[cfg(desktop)]
    #[test]
    fn startup_hydrates_recovery_once_and_labels_disk_samples() {
        use crate::alert_state::{AlertState, RecoveryNotice};
        use crate::snapshot::{SnapshotEntry, Snapshots};
        use crate::state::DataPaths;
        use quota_core::{AppConfig, FileStore, RuntimeMode, Vault};
        let root = std::env::temp_dir().join(format!("qt-center-{}", uuid::Uuid::new_v4()));
        let paths = DataPaths::new(Some(root.clone())).unwrap();
        let mode = RuntimeMode::Portable { root: root.clone() };
        Vault::open(&FileStore::new(quota_core::portable_key_path(&root))).unwrap();
        let cfg: AppConfig = serde_json::from_value(serde_json::json!({"providers": [
            {"id":"center-start","name":"账户","enabled":true,"kind":{"type":"native","provider":"deepseek"}}
        ]})).unwrap();
        cfg.save(&paths.config()).unwrap();
        let at = now_ms();
        let id = "center-start".to_owned();
        let mut disk = AlertState::default();
        disk.pending_recovery.insert(
            id.clone(),
            RecoveryNotice {
                provider_id: id.clone(),
                name: "账户".into(),
                remaining_percent: 86.0,
                at,
            },
        );
        disk.save(&paths.alert_state()).unwrap();
        let mut snapshots = Snapshots::default();
        snapshots.entries.insert(
            id.clone(),
            SnapshotEntry {
                data: vec![],
                at,
                source_hash: None,
            },
        );
        snapshots.save(&paths.snapshot()).unwrap();
        crate::settings::Settings {
            theme: "dark".into(),
            ..Default::default()
        }
        .save(&paths.settings())
        .unwrap();
        let state = AppState::init(mode.clone()).unwrap();
        assert!(*state.resolved_theme.read().unwrap());
        assert!(state.results.read().unwrap()[&id].outcome().from_snapshot);
        let first = state.message_center.lock().unwrap().snapshot();
        assert_eq!(first.messages[0].id(), "balance-recovered:center-start");
        assert!(first.seen.is_empty());
        drop(state);
        assert!(
            AlertState::load(&paths.alert_state())
                .pending_recovery
                .is_empty()
        );
        let restarted = AppState::init(mode).unwrap();
        assert!(
            restarted
                .message_center
                .lock()
                .unwrap()
                .snapshot()
                .messages
                .is_empty()
        );
        drop(restarted);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// 同 ID 不重排，两个更新种类分别单例；替换、关闭都及时回收已读标记。
    #[test]
    fn dedup_replace_dismiss_and_replay_unread() {
        let mut center = MessageCenterState::default();
        let ready = |v: &str| CenterMessage::UpdateReady { version: v.into() };
        let available = CenterMessage::UpdateAvailable {
            version: "1".into(),
        };
        center.merge_message(ready("1"));
        center.merge_message(available.clone());
        center.mark_all_seen();
        assert!(!center.merge_message(ready("1")));
        assert_eq!(
            center.snapshot().messages,
            vec![ready("1"), available.clone()]
        );
        center.merge_message(ready("2"));
        assert_eq!(
            center.snapshot().messages,
            vec![available.clone(), ready("2")]
        );
        assert_eq!(center.snapshot().seen, vec!["update-available:1"]);
        center.dismiss("update-available:1");
        center.merge_message(available);
        assert!(center.snapshot().seen.is_empty());
    }

    #[test]
    fn balance_cap_exclusive_groups_and_wire_shape() {
        let mut center = MessageCenterState::default();
        for id in ["a", "b", "c", "d", "e"] {
            center.merge_message(low(id));
        }
        center.mark_all_seen();
        center.accept_balance_notices([&recovered("a", 100, Some(2))], 101);
        center.merge_message(low("f"));
        let snapshot = center.snapshot();
        assert_eq!(snapshot.messages.len(), 5);
        assert_eq!(
            snapshot.seen,
            vec!["low-balance:c", "low-balance:d", "low-balance:e"]
        );
        assert_eq!(
            serde_json::to_value(&snapshot.messages[3]).unwrap(),
            serde_json::json!({
                "kind":"balance-recovered", "providerId":"a", "name":"a", "remainingPercent":88.5, "at":100
            })
        );
        center.accept_balance_notices(
            [&BalanceNotice {
                kind: BalanceNoticeKind::LowBalance,
                ..recovered("a", 90, Some(3))
            }],
            102,
        );
        assert_eq!(
            center.snapshot().messages.last().unwrap().id(),
            "low-balance:a"
        );
        assert!(
            center
                .snapshot()
                .messages
                .iter()
                .all(|m| m.id() != "balance-recovered:a")
        );
    }

    /// 旧移交不能覆盖新边沿；24 小时到点不入列，不能挤掉现存卡片。
    #[test]
    fn round2_forgetting_balance_removes_seen_sequences_but_preserves_update() {
        let mut center = MessageCenterState::default();
        center.merge_message(CenterMessage::UpdateReady {
            version: "2".into(),
        });
        center.accept_balance_notices(
            [&recovered("a", 10, Some(7)), &recovered("b", 10, Some(5))],
            10,
        );
        center.mark_all_seen();
        center.dismiss("balance-recovered:b"); // 卡片已关，但仍留有防乱序记录
        center.retain_balance_groups(|_| false);
        assert_eq!(center.snapshot().seen, ["update-ready:2"]);
        assert_eq!(center.snapshot().messages.len(), 1);
        for id in ["a", "b"] {
            assert!(center.accept_balance_notices([&recovered(id, 11, Some(1))], 11));
        }
    }

    #[test]
    fn session_order_and_historical_ttl_precede_merge() {
        let mut center = MessageCenterState::default();
        let low = BalanceNotice {
            kind: BalanceNoticeKind::LowBalance,
            ..recovered("a", 10, Some(4))
        };
        center.accept_balance_notices([&low], 20);
        for seq in [None, Some(3), Some(4)] {
            assert!(!center.accept_balance_notices([&recovered("a", 30, seq)], 35));
        }
        assert!(!center.accept_balance_notices([&recovered("b", 20, None)], 20 + RECOVERED_TTL_MS));
        assert!(center.accept_balance_notices([&recovered("b", 20, None)], 19 + RECOVERED_TTL_MS));
        assert_eq!(center.snapshot().messages[0].id(), "low-balance:a");
    }

    #[test]
    fn recovered_retires_only_on_newer_seen_sample_or_ttl() {
        let mut center = MessageCenterState::default();
        center.accept_balance_notices([&recovered("a", 30, Some(1))], 31);
        center.merge_message(low("b"));
        let mut at = HashMap::from([("a".to_owned(), 40)]);
        assert!(!center.prune_recovered(&at, 40));
        center.mark_all_seen();
        at.insert("a".into(), 30);
        assert!(!center.prune_recovered(&at, 40));
        at.insert("a".into(), 31);
        assert!(center.prune_recovered(&at, 40));
        center.accept_balance_notices([&recovered("a", 50, Some(2))], 51);
        assert!(!center.prune_recovered(&at, 49 + RECOVERED_TTL_MS));
        assert!(center.prune_recovered(&at, 50 + RECOVERED_TTL_MS));
        assert_eq!(center.snapshot().seen, vec!["low-balance:b"]);
        assert_eq!(center.snapshot().messages, vec![low("b")]);
    }
}
