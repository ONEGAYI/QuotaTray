//! 配置层：供应商条目与 `~/.quotatray/config.json` 读写。
//!
//! 凭据字段以 vault 密文（`v1:` 前缀）落盘，AAD 绑定条目 id；
//! 配置文件明文 JSON（除凭据密文外均为普通字段），人工可读可备份。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::QueryError;
use crate::pricing::{CustomModelDef, PricingConfig};
use crate::vault::Vault;

mod provider;
mod transfer;

pub use provider::{Credentials, PlanVariant, PrimaryMetric, ProviderKind};
pub use transfer::{
    CONFIG_EXPORT_EXTENSION, ConfigTransferError, ExportOptions, ImportCounts, ImportOptions,
    ImportStrategy, MAX_EXPORT_SIZE, MAX_USAGE_COMPARISON_SERIES, TransferBundle,
    TransferContainerInfo, TransferMode, UsageComparisonSeries, UsageMetric, export_config,
    export_config_to_path, export_config_to_path_with_options, export_config_to_path_with_usage,
    export_config_with_options, export_config_with_usage, import_config,
    import_config_bytes_to_path_with_options, import_config_from_path,
    import_config_from_path_with_options, import_config_to_path,
    import_config_to_path_with_options, inspect_transfer_container, merge_usage_comparison_series,
    precheck_transfer_file_size, sanitize_usage_comparison_series,
};

/// 单个供应商条目。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderEntry {
    /// 稳定唯一 id（同时作为凭据密文的 AAD）。
    pub id: String,
    /// 显示名。
    pub name: String,
    pub kind: ProviderKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// API key 密文（`v1:...`）。None = 尚未配置凭据。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_enc: Option<String>,
    /// 第二凭据密文（`v1:...`，如 new-api 系站点的用户 ID 槽）。
    /// None = 未使用双凭据形态；旧配置无此字段天然兼容。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key2_enc: Option<String>,
    /// 模板供应商的 {{baseUrl}} 变量来源（明文，非敏感，如 `https://api.xxx.com`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// 峰谷定价自定义（None/字段缺省 = 回退预置；见 `pricing::resolve`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<PricingConfig>,
    /// 订阅套餐变体（默认 Auto 不落盘，旧配置天然兼容；语义见定义处）。
    #[serde(default, skip_serializing_if = "PlanVariant::is_auto")]
    pub plan_variant: PlanVariant,
    /// 主度量展示偏好（默认 Auto 不落盘，旧配置天然兼容；语义见定义处
    /// 与 CONTEXT.md「主度量」词条）。未知值 serde 拒绝（deny 惯例）。
    #[serde(default, skip_serializing_if = "PrimaryMetric::is_auto")]
    pub primary_metric: PrimaryMetric,
    /// Antigravity 条目优先调用已登录的官方 CLI，未启用时保留桌面通道。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prefer_antigravity_cli: bool,
    /// 查询是否走代理（条目级开关，默认 false 直连）。代理端口来自
    /// settings.json 的全局网络代理端口——开启但未配端口时查询报
    /// 确定性引导错误。旧配置无此字段天然兼容。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_proxy: bool,
    /// 控制台直达 URL 覆盖（明文导航信息，非凭据，不进 vault）。
    /// None = native 条目回退注册表预置默认（`provider::resolve_console_url`）；
    /// 模板/脚本条目仅此字段生效。旧配置无此字段天然兼容。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console_url: Option<String>,
    /// 条目头像覆盖（`brand:<slug>` 或 data URL，取值契约见 `avatar` 模块）。
    /// None = 跟随平台品牌图（native 官方 logo / 模板脚本按名称启发）。
    /// 内嵌进配置而非外置文件：导出包自动携带，清理与删除无需额外
    /// 文件生命周期。旧配置无此字段天然兼容。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    /// 托盘默认显示窗口键（多窗口条目时指定托盘圆环/悬停面板默认展示哪个窗口；
    /// 键格式与 `history::window_keys` 一致，含重名 `#2` 消歧）。
    /// None = 回退首个可算圆环的有效窗口；匹配不到时静默回退而不覆写。
    /// 旧配置无此字段天然兼容，随配置迁移包往返保留。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tray_window: Option<String>,
}

fn default_true() -> bool {
    true
}

impl ProviderEntry {
    /// 写入/更新 API key：以条目 id 为 AAD 加密后保存。
    pub fn set_api_key(
        &mut self,
        vault: &Vault,
        key: &str,
    ) -> Result<(), crate::vault::VaultError> {
        self.api_key_enc = Some(vault.encrypt(key, &self.id)?);
        Ok(())
    }

    /// 写入/更新第二凭据：与主 key 同一 AAD（条目 id）。
    pub fn set_api_key2(
        &mut self,
        vault: &Vault,
        key: &str,
    ) -> Result<(), crate::vault::VaultError> {
        self.api_key2_enc = Some(vault.encrypt(key, &self.id)?);
        Ok(())
    }

    /// 解密凭据。未配置凭据视为确定性失败（引导用户补配，而非重试）；
    /// 第二凭据为可选槽，未配置时 `api_key2` 为 None（引用它的模板在
    /// 替换期得到确定性错误）。
    pub fn credentials(&self, vault: &Vault) -> Result<Credentials, QueryError> {
        let enc = self.api_key_enc.as_ref().ok_or_else(|| {
            QueryError::deterministic(format!("供应商 {}（{}）未配置 API key", self.name, self.id))
        })?;
        let api_key = vault
            .decrypt(enc, &self.id)
            .map_err(|e| QueryError::deterministic(format!("凭据解密失败：{e}")))?;
        let creds = Credentials::new(api_key);
        Ok(match self.api_key2_enc.as_ref() {
            Some(enc2) => creds.with_api_key2(
                vault
                    .decrypt(enc2, &self.id)
                    .map_err(|e| QueryError::deterministic(format!("凭据解密失败：{e}")))?,
            ),
            None => creds,
        })
    }
}

/// 应用配置（整个配置文件）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub providers: Vec<ProviderEntry>,
    /// 用户自定义模型定价，按 native id 聚类（见 `pricing::resolve_with`）。
    /// 一次定义、同平台多个条目复用；template 条目不参与（无 native id）。
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_models: std::collections::BTreeMap<String, Vec<CustomModelDef>>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("配置读取失败：{0}")]
    Read(#[source] std::io::Error),
    #[error("配置解析失败：{0}")]
    Parse(#[source] serde_json::Error),
    #[error("配置写入失败：{0}")]
    Write(#[source] std::io::Error),
    #[error("无法定位用户主目录")]
    NoHomeDir,
}

impl AppConfig {
    /// 默认配置路径：`~/.quotatray/config.json`。
    pub fn default_path() -> Result<PathBuf, ConfigError> {
        let home = dirs::home_dir().ok_or(ConfigError::NoHomeDir)?;
        Ok(home.join(".quotatray").join("config.json"))
    }

    /// 加载配置；文件不存在返回空配置（首次运行）。
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(ConfigError::Parse),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(ConfigError::Read(e)),
        }
    }

    /// 原子保存：先写临时文件再重命名，避免写一半损坏配置。
    ///
    /// tmp 名含进程 id（多进程并发保存不互踩）；rename 失败时清理 tmp 残留。
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(ConfigError::Write)?;
        }
        let text = serde_json::to_string_pretty(self).map_err(ConfigError::Parse)?;
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, text).map_err(ConfigError::Write)?;
        std::fs::rename(&tmp, path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            ConfigError::Write(e)
        })?;
        Ok(())
    }

    /// 清空全部用户数据（供应商条目含凭据密文、峰谷定价、自定义模型库），
    /// 用于「清空配置」功能——条目级定价随 providers 一并消失。
    /// 不涉及 settings.json（应用偏好）与历史库（由调用方另行清理）。
    pub fn clear_user_data(&mut self) {
        self.providers.clear();
        self.custom_models.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::InMemoryStore;

    fn temp_path(tag: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("quotatray-test-{tag}-{}.json", std::process::id()));
        p
    }

    #[test]
    fn antigravity_cli_preference_is_opt_in_and_roundtrips() {
        let old = serde_json::json!({
            "id": "agy",
            "name": "Antigravity",
            "kind": { "type": "native", "provider": "antigravity" }
        });
        let entry: ProviderEntry = serde_json::from_value(old.clone()).unwrap();
        assert!(
            serde_json::to_value(entry)
                .unwrap()
                .get("prefer_antigravity_cli")
                .is_none()
        );

        let mut opted_in = old;
        opted_in["prefer_antigravity_cli"] = serde_json::json!(true);
        let entry: ProviderEntry = serde_json::from_value(opted_in).unwrap();
        assert_eq!(
            serde_json::to_value(entry).unwrap()["prefer_antigravity_cli"],
            true
        );
    }

    /// 契约：旧配置无 avatar 字段天然兼容；None 不落盘；设值可往返。
    #[test]
    fn avatar_field_compat() {
        let json = r#"{"id":"e1","name":"n","kind":{"type":"native","provider":"deepseek"}}"#;
        let e: ProviderEntry = serde_json::from_str(json).unwrap();
        assert_eq!(e.avatar, None);
        assert!(
            !serde_json::to_string(&e).unwrap().contains("avatar"),
            "None 应省略字段"
        );

        for value in [
            "brand:openai".to_string(),
            crate::avatar::to_data_url(crate::avatar::AvatarMime::Png, b"\x89PNG fake"),
        ] {
            assert!(
                crate::avatar::validate(&value).is_ok(),
                "测试前置：取值应合法 {value}"
            );
            let with_avatar = ProviderEntry {
                avatar: Some(value.clone()),
                ..e.clone()
            };
            let s = serde_json::to_string(&with_avatar).unwrap();
            let back: ProviderEntry = serde_json::from_str(&s).unwrap();
            assert_eq!(back.avatar.as_deref(), Some(value.as_str()));
        }
    }

    /// 契约：头像随配置整条落盘往返，清空后回到「跟随平台」。
    #[test]
    fn avatar_roundtrip_through_disk() {
        let dir = std::env::temp_dir().join(format!("qt-avatar-cfg-{}", std::process::id()));
        let path = dir.join("config.json");
        let mut cfg = AppConfig::default();
        cfg.providers.push(ProviderEntry {
            id: "e1".into(),
            name: "n".into(),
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
            avatar: Some("brand:kimi".into()),
            tray_window: None,
        });
        cfg.save(&path).unwrap();
        assert_eq!(
            AppConfig::load(&path).unwrap().providers[0]
                .avatar
                .as_deref(),
            Some("brand:kimi")
        );

        cfg.providers[0].avatar = None;
        cfg.save(&path).unwrap();
        let loaded = AppConfig::load(&path).unwrap();
        assert_eq!(loaded.providers[0].avatar, None);
        assert!(!std::fs::read_to_string(&path).unwrap().contains("avatar"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约：tray_window 为可选托盘默认窗口键——旧配置（无该字段）解析为
    /// None，None 序列化时省略，有值时序列化与磁盘往返保真。
    #[test]
    fn tray_window_field_compat() {
        let dir = std::env::temp_dir().join(format!("qt-tray-window-cfg-{}", std::process::id()));
        let path = dir.join("config.json");
        let json = r#"{"id":"e1","name":"n","kind":{"type":"native","provider":"deepseek"}}"#;
        let e: ProviderEntry = serde_json::from_str(json).unwrap();
        assert_eq!(e.tray_window, None);
        assert!(
            !serde_json::to_string(&e).unwrap().contains("tray_window"),
            "None 应省略字段"
        );

        let with_window = ProviderEntry {
            tray_window: Some("GLM Coding Plan（MCP）".into()),
            ..e.clone()
        };
        let s = serde_json::to_string(&with_window).unwrap();
        assert!(s.contains("GLM Coding Plan（MCP）"));
        let back: ProviderEntry = serde_json::from_str(&s).unwrap();
        assert_eq!(back.tray_window.as_deref(), Some("GLM Coding Plan（MCP）"));

        let mut cfg = AppConfig::default();
        cfg.providers.push(with_window);
        cfg.save(&path).unwrap();
        assert_eq!(
            AppConfig::load(&path).unwrap().providers[0]
                .tray_window
                .as_deref(),
            Some("GLM Coding Plan（MCP）")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约：console_url 为可选明文字段——旧配置（无该字段）可解析，
    /// None 序列化时省略，有值时 roundtrip 保真。
    #[test]
    fn console_url_field_compat() {
        let json = r#"{"id":"e1","name":"n","kind":{"type":"native","provider":"deepseek"}}"#;
        let e: ProviderEntry = serde_json::from_str(json).unwrap();
        assert_eq!(e.console_url, None);
        assert!(
            !serde_json::to_string(&e).unwrap().contains("console_url"),
            "None 应省略字段"
        );
        let with_url = ProviderEntry {
            console_url: Some("https://console.example.com/".into()),
            ..e.clone()
        };
        let s = serde_json::to_string(&with_url).unwrap();
        assert!(s.contains("https://console.example.com/"));
        let back: ProviderEntry = serde_json::from_str(&s).unwrap();
        assert_eq!(
            back.console_url.as_deref(),
            Some("https://console.example.com/")
        );
    }

    /// 契约：primary_metric 为三值偏好字段（PlanVariant 同模式）——
    /// 旧配置（无该字段）缺省 Auto；Auto 不落盘；三值合法且 roundtrip
    /// 保真；未知值 serde 拒绝（config.json 严格解析，deny 惯例）。
    #[test]
    fn primary_metric_field_compat() {
        let base = r#"{"id":"e1","name":"n","kind":{"type":"native","provider":"deepseek"}}"#;
        // 旧配置无该字段 → 缺省 Auto；Auto 序列化省略字段
        let e: ProviderEntry = serde_json::from_str(base).unwrap();
        assert_eq!(e.primary_metric, PrimaryMetric::Auto);
        assert!(
            !serde_json::to_string(&e)
                .unwrap()
                .contains("primary_metric"),
            "Auto 应省略字段"
        );
        // 三值各自合法且 roundtrip 保真（snake_case）
        for (raw, value) in [
            ("\"auto\"", PrimaryMetric::Auto),
            ("\"percent\"", PrimaryMetric::Percent),
            ("\"amount\"", PrimaryMetric::Amount),
        ] {
            let json = format!(
                r#"{{"id":"e1","name":"n","kind":{{"type":"native","provider":"deepseek"}},"primary_metric":{raw}}}"#
            );
            let e: ProviderEntry = serde_json::from_str(&json).unwrap();
            assert_eq!(e.primary_metric, value);
            let back: ProviderEntry =
                serde_json::from_str(&serde_json::to_string(&e).unwrap()).unwrap();
            assert_eq!(back.primary_metric, value);
        }
        // 未知值拒绝（手写错值整配置加载失败，与 PlanVariant 行为一致）
        let bad = r#"{"id":"e1","name":"n","kind":{"type":"native","provider":"deepseek"},"primary_metric":"ratio"}"#;
        assert!(serde_json::from_str::<ProviderEntry>(bad).is_err());
    }

    /// 契约：保存后加载 roundtrip 无损。
    #[test]
    fn save_load_roundtrip() {
        let path = temp_path("roundtrip");
        let cfg = AppConfig::default();
        cfg.save(&path).unwrap();
        let back = AppConfig::load(&path).unwrap();
        assert_eq!(cfg, back);
        let _ = std::fs::remove_file(&path);
    }

    /// 契约：clear_user_data 清空条目（含凭据密文字段）与自定义模型库，
    /// 结果与出厂空配置相等；序列化后不含残留用户数据；幂等。
    #[test]
    fn clear_user_data_wipes_to_factory_state() {
        use crate::pricing::{CustomModelDef, PriceTier};
        let path = temp_path("clear-user-data");
        let mut cfg = AppConfig {
            providers: vec![ProviderEntry {
                id: "e1".into(),
                name: "DeepSeek".into(),
                kind: ProviderKind::Native {
                    provider: "deepseek".into(),
                },
                enabled: true,
                api_key_enc: Some("v1:密文占位".into()),
                api_key2_enc: None,
                base_url: None,
                pricing: None,
                plan_variant: Default::default(),
                primary_metric: Default::default(),
                prefer_antigravity_cli: false,
                use_proxy: false,
                console_url: None,
                // 头像覆盖（None = 跟随平台品牌图）
                avatar: None,
                tray_window: None,
            }],
            custom_models: std::collections::BTreeMap::from([(
                "deepseek".to_string(),
                vec![CustomModelDef {
                    id: "flash".into(),
                    display: "V4 Flash（自算）".into(),
                    peak: Some(PriceTier::full(0.11, 3.1, 9.1)),
                    ..Default::default()
                }],
            )]),
        };
        cfg.clear_user_data();
        assert_eq!(cfg, AppConfig::default(), "清空后应与出厂空配置相等");
        cfg.clear_user_data();
        assert_eq!(cfg, AppConfig::default(), "清空幂等");
        cfg.save(&path).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("密文占位"), "凭据字段不得残留");
        assert!(!raw.contains("custom_models"), "空库不落盘字段");
        let _ = std::fs::remove_file(&path);
    }

    /// 契约：自定义模型库随配置持久化（按 native id 聚类），旧文件无该字段
    /// 加载为空库；空库不落盘字段（serde skip）。
    #[test]
    fn custom_models_roundtrip_and_legacy_compat() {
        use crate::pricing::{CustomModelDef, PriceTier};
        let path = temp_path("custom-models");
        let mut cfg = AppConfig::default();
        cfg.custom_models.insert(
            "deepseek".into(),
            vec![CustomModelDef {
                id: "flash".into(),
                display: "V4 Flash（自算）".into(),
                peak: Some(PriceTier::full(0.11, 3.1, 9.1)),
                ..Default::default()
            }],
        );
        cfg.save(&path).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"custom_models\""), "库字段应落盘");
        assert!(raw.contains("V4 Flash（自算）"));
        let back = AppConfig::load(&path).unwrap();
        assert_eq!(back.custom_models, cfg.custom_models);
        let _ = std::fs::remove_file(&path);

        // 旧格式（无 custom_models 字段）加载 → 空库；空库保存不写字段
        let path = temp_path("legacy");
        std::fs::write(&path, r#"{"providers":[]}"#).unwrap();
        assert!(AppConfig::load(&path).unwrap().custom_models.is_empty());
        AppConfig::default().save(&path).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("custom_models"), "空库省略字段");
        let _ = std::fs::remove_file(&path);
    }

    /// 契约：加载不存在的文件返回空配置（首次运行不报错）。
    #[test]
    fn load_missing_file_yields_empty() {
        let path = temp_path("missing");
        let _ = std::fs::remove_file(&path);
        assert_eq!(AppConfig::load(&path).unwrap(), AppConfig::default());
    }

    /// 契约：损坏的 JSON 文件报 Parse 错误（而非静默当空配置）。
    #[test]
    fn corrupted_json_fails_with_parse_error() {
        let path = temp_path("corrupted");
        std::fs::write(&path, "{ not valid json").unwrap();
        assert!(matches!(AppConfig::load(&path), Err(ConfigError::Parse(_))));
        let _ = std::fs::remove_file(&path);
    }

    /// 契约：凭据密文落盘——配置文件中不得出现明文 API key。
    #[test]
    fn api_key_never_stored_in_plaintext() {
        let path = temp_path("plaintext");
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut entry = ProviderEntry {
            id: "p1".into(),
            name: "DeepSeek".into(),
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
        };
        entry.set_api_key(&vault, "sk-plaintext-secret").unwrap();

        let cfg = AppConfig {
            custom_models: Default::default(),
            providers: vec![entry],
        };
        cfg.save(&path).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(
            !raw.contains("sk-plaintext-secret"),
            "明文凭据泄漏进配置文件"
        );
        assert!(raw.contains("v1:"), "凭据应保存为 v1 密文");
        let _ = std::fs::remove_file(&path);
    }

    /// 契约：写入凭据后可解密取回（AAD 正确）。
    #[test]
    fn credentials_roundtrip_via_vault() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut entry = ProviderEntry {
            id: "p1".into(),
            name: "DeepSeek".into(),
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
        };
        entry.set_api_key(&vault, "sk-abc").unwrap();
        assert_eq!(
            entry.credentials(&vault).unwrap().api_key.as_str(),
            "sk-abc"
        );
    }

    /// 契约：第二凭据槽独立加密落盘 + 与主 key 一并解密取回；
    /// 未配置第二槽时 credentials().api_key2 为 None（可选语义）。
    #[test]
    fn api_key2_roundtrip_and_optional() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut entry = ProviderEntry {
            id: "p1".into(),
            name: "Relay".into(),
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
        };
        entry.set_api_key(&vault, "sys-access-token").unwrap();
        assert!(entry.credentials(&vault).unwrap().api_key2.is_none());

        entry.set_api_key2(&vault, "1024").unwrap();
        let creds = entry.credentials(&vault).unwrap();
        assert_eq!(creds.api_key.as_str(), "sys-access-token");
        assert_eq!(creds.api_key2.as_ref().unwrap().as_str(), "1024");
        assert_ne!(
            entry.api_key_enc, entry.api_key2_enc,
            "两槽密文应各自独立加密"
        );
    }

    /// 契约：旧配置 JSON（无 api_key2_enc 字段）反序列化兼容。
    #[test]
    fn api_key2_absent_in_legacy_config_is_none() {
        let json = r#"{
            "id": "p1", "name": "X",
            "kind": { "type": "native", "provider": "deepseek" },
            "enabled": true
        }"#;
        let entry: ProviderEntry = serde_json::from_str(json).unwrap();
        assert!(entry.api_key2_enc.is_none());
    }

    /// 契约：未配置凭据 → 确定性失败（不触发重试）。
    #[test]
    fn missing_credentials_is_deterministic() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let entry = ProviderEntry {
            id: "p1".into(),
            name: "X".into(),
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
        };
        let err = entry.credentials(&vault).unwrap_err();
        assert!(!err.is_transient());
    }

    /// 契约：密文挪到其他条目（id 不同 → AAD 不匹配）解密失败。
    #[test]
    fn ciphertext_is_bound_to_entry_id() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut a = ProviderEntry {
            id: "a".into(),
            name: "A".into(),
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
        };
        a.set_api_key(&vault, "sk-abc").unwrap();
        let mut b = a.clone();
        b.id = "b".into();
        let err = b.credentials(&vault).unwrap_err();
        assert!(!err.is_transient());
    }
}
