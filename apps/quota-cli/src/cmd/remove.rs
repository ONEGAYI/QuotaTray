//! `quota remove`：删除条目（确认提示，`--yes` 跳过）。

use dialoguer::{Confirm, theme::ColorfulTheme};
use quota_core::AppConfig;

use crate::ctx::Ctx;
use crate::texts::{self, T, t};

pub fn run(ctx: &Ctx, id: String, yes: bool) -> i32 {
    let lang = ctx.lang;
    let mut cfg = match AppConfig::load(&ctx.config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}{e}", t(lang, T::Err));
            return 1;
        }
    };
    let Some(pos) = cfg.providers.iter().position(|e| e.id == id) else {
        eprintln!("{}{}", t(lang, T::Err), texts::entry_not_found(lang, &id));
        return 1;
    };
    let entry = cfg.providers[pos].clone();

    if !yes {
        let confirmed = Confirm::with_theme(&ColorfulTheme::default())
            .with_prompt(texts::remove_confirm(lang, &entry.name, &id))
            .default(false)
            .interact()
            .unwrap_or(false);
        if !confirmed {
            println!("{}", texts::cancelled(lang));
            return 0;
        }
    }

    cfg.providers.remove(pos);
    if let Err(e) = cfg.save(&ctx.config_path) {
        eprintln!("{}{e}", t(lang, T::Err));
        return 1;
    }
    // 条目已删，历史随删（与 desktop remove_provider 及快照孤儿过滤语义
    // 对齐）；打开/清理失败仅告警，不影响删除结果
    if let Err(e) =
        quota_core::HistoryStore::open(&ctx.history_path()).and_then(|store| store.clear(Some(&id)))
    {
        eprintln!("{}{e}", t(lang, T::HistoryClearFail));
    }
    println!("{}", texts::removed(lang, &entry.name, &id));
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctx::Ctx;
    use quota_core::InMemoryStore;
    use quota_core::PlanVariant;
    use quota_core::config::{ProviderEntry, ProviderKind};
    use std::sync::Arc;

    fn test_ctx(tag: &str) -> Ctx {
        let dir = std::env::temp_dir().join(format!("quota-cli-rm-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let _ = std::fs::remove_file(&path);
        Ctx::with_store(path, Arc::new(InMemoryStore::new()))
    }

    fn native(id: &str) -> ProviderEntry {
        ProviderEntry {
            id: id.into(),
            name: format!("n-{id}"),
            kind: ProviderKind::Native {
                provider: "deepseek".into(),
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

    /// 契约：--yes 删除落盘——配置文件中该条目消失，历史随之清除（M5）。
    #[test]
    fn remove_yes_persists() {
        let ctx = test_ctx("yes");
        let cfg = AppConfig {
            custom_models: Default::default(),
            providers: vec![native("e1"), native("e2")],
        };
        cfg.save(&ctx.config_path).unwrap();
        quota_core::HistoryStore::open(&ctx.history_path())
            .unwrap()
            .record("e1", &[quota_core::UsageData::default()], 1_700_000_000_000)
            .unwrap();

        assert_eq!(run(&ctx, "e1".into(), true), 0);
        let after = AppConfig::load(&ctx.config_path).unwrap();
        assert_eq!(after.providers.len(), 1);
        assert_eq!(after.providers[0].id, "e2");
        assert!(
            quota_core::HistoryStore::open(&ctx.history_path())
                .unwrap()
                .range("e1", 0)
                .unwrap()
                .is_empty(),
            "删除条目应同步清其历史"
        );
        let _ = std::fs::remove_dir_all(ctx.config_path.parent().unwrap());
    }

    /// 契约：删除不存在的 id → 退出 1。
    #[test]
    fn remove_missing_fails() {
        let ctx = test_ctx("missing");
        assert_eq!(run(&ctx, "zzz".into(), true), 1);
        let _ = std::fs::remove_dir_all(ctx.config_path.parent().unwrap());
    }

    /// 契约：确认提示/结果文案双语形态。
    #[test]
    fn remove_texts_both_languages() {
        for lang in [crate::lang::Lang::Zh, crate::lang::Lang::En] {
            let confirm = texts::remove_confirm(lang, "DS", "ab1");
            assert!(!confirm.is_empty());
            assert_ne!(
                texts::remove_confirm(crate::lang::Lang::Zh, "DS", "ab1"),
                texts::remove_confirm(crate::lang::Lang::En, "DS", "ab1")
            );
        }
        assert_eq!(texts::cancelled(crate::lang::Lang::Zh), "已取消。");
        assert_eq!(texts::cancelled(crate::lang::Lang::En), "cancelled.");
    }
}
