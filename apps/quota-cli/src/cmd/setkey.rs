//! `quota set-key`：隐藏输入读取 key，经 vault 加密写入配置。
//!
//! 不接受命令行参数形式的 key（避免进入 shell history）；
//! 管道 stdin 允许（`echo $KEY | quota set-key id`）。

use quota_core::AppConfig;
use quota_core::config::ProviderKind;

use crate::ctx::Ctx;
use crate::io;
use crate::texts::{self, T, t};

pub fn run(ctx: &Ctx, id: String, slot: Option<u8>) -> i32 {
    let lang = ctx.lang;
    let mut cfg = match AppConfig::load(&ctx.config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}{e}", t(lang, T::Err));
            return 1;
        }
    };
    let Some(entry) = cfg.providers.iter_mut().find(|e| e.id == id) else {
        eprintln!("{}{}", t(lang, T::Err), texts::entry_not_found(lang, &id));
        return 1;
    };
    // CLI 凭据型 / 本机客户端型无需配置 API key，set-key 无意义
    if let ProviderKind::Native { provider } = &entry.kind
        && quota_core::provider::uses_cli_credentials(provider)
    {
        let note = if provider == "antigravity" {
            T::ClientCredentialNote
        } else {
            T::CliCredentialNote
        };
        println!("{}", t(lang, note));
        return 0;
    }
    let second = match slot {
        None | Some(1) => false,
        Some(2) => true,
        Some(_) => {
            eprintln!("{}{}", t(lang, T::Err), t(lang, T::KeySlotInvalid));
            return 1;
        }
    };

    let prompt = if second {
        t(lang, T::SetKey2Prompt)
    } else {
        t(lang, T::SetKeyPrompt)
    };
    let key = match io::read_secret(prompt, lang) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("{}{}{e}", t(lang, T::Err), t(lang, T::KeyReadFail));
            return 1;
        }
    };
    if key.trim().is_empty() {
        eprintln!("{}{}", t(lang, T::Err), t(lang, T::KeyEmptyRejected));
        return 1;
    }

    let vault = match ctx.open_vault() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{}{e}", t(lang, T::Err));
            return 1;
        }
    };
    let write = if second {
        entry.set_api_key2(&vault, key.trim())
    } else {
        entry.set_api_key(&vault, key.trim())
    };
    let name = if let Err(e) = write {
        eprintln!("{}{}{e}", t(lang, T::Err), t(lang, T::EncryptFail));
        return 1;
    } else {
        entry.name.clone()
    };
    if let Err(e) = cfg.save(&ctx.config_path) {
        eprintln!("{}{e}", t(lang, T::Err));
        return 1;
    }
    println!("{}", texts::key_updated(lang, &name, &id));
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctx::Ctx;
    use quota_core::InMemoryStore;
    use std::sync::Arc;

    /// 契约：set-key 不存在的 id → 退出 1（在读取 stdin 之前拦截，测试无需喂 key）。
    #[test]
    fn setkey_missing_id_fails_before_input() {
        let dir = std::env::temp_dir().join(format!("quota-cli-sk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = Ctx::with_store(dir.join("config.json"), Arc::new(InMemoryStore::new()));
        assert_eq!(run(&ctx, "zzz".into(), None), 1);
        assert_eq!(run(&ctx, "zzz".into(), Some(2)), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约：--slot 仅接受 1/2，非法值在读 stdin 之前拦截（条目必须真实
    /// 存在——否则会先命中「条目不存在」路径，slot 分支未被覆盖）。
    #[test]
    fn setkey_rejects_invalid_slot_before_input() {
        let dir = std::env::temp_dir().join(format!("quota-cli-slot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = Ctx::with_store(dir.join("config.json"), Arc::new(InMemoryStore::new()));
        AppConfig {
            providers: vec![quota_core::config::ProviderEntry {
                id: "tpl1".into(),
                name: "Relay".into(),
                kind: ProviderKind::Template(Box::new(
                    serde_json::from_str(
                        r#"{"request":{"url":"https://a.com"},"extract":{"remaining":"$.a"}}"#,
                    )
                    .unwrap(),
                )),
                enabled: true,
                api_key_enc: None,
                api_key2_enc: None,
                base_url: None,
                pricing: None,
                plan_variant: quota_core::config::PlanVariant::Auto,
                primary_metric: Default::default(),
                prefer_antigravity_cli: false,
                use_proxy: false,
                console_url: None,
                // 头像覆盖（None = 跟随平台品牌图）
                avatar: None,
                tray_window: None,
            }],
            ..Default::default()
        }
        .save(&ctx.config_path)
        .unwrap();
        assert_eq!(run(&ctx, "tpl1".into(), Some(3)), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
