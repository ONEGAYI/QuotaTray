//! IPC 命令层：core API 的薄封装 + 托盘/快照副作用。
//!
//! 安全约定（红线 3）：`upsert_provider` 忽略前端传入的密文字段，
//! key 只走「写入专用」通道——`new_api_key` 非空加密落盘，空/缺省保留旧密文，
//! 明文 key 永不回传前端。

use std::collections::BTreeMap;

use quota_core::script::ScriptConfig;
use quota_core::template::{TemplateConfig, TemplateError};
use quota_core::{AppConfig, PlanVariant, ProviderEntry, ProviderKind, Vault};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::alert_state::{BalanceNotice, BalanceNoticeKind};
use crate::i18n::Lang;
use crate::settings::Settings;
use crate::snapshot::{SnapshotEntry, Snapshots};
use crate::state::{
    AppState, CommitTarget, DataDirCommitGuard, DataPaths, EntryState, ErrorInfo,
    PendingBalanceAlert, QueryOutcome, QueryTicket, now_ms,
};
use crate::tray;

/// 模板试查临时条目 id（AAD 绑定值，试查不落任何持久状态）。
const TEMPLATE_TEST_ID: &str = "template-test";
/// Provider 配置跨 WebView 失效事件（与前端 queries.ts 同名常量成对）。
const PROVIDERS_CHANGED_EVENT: &str = "providers-changed";
/// 头像只改变列表显示，不影响正在查询或已有的额度数据。
const PROVIDER_AVATAR_CHANGED_EVENT: &str = "provider-avatar-changed";
/// 条目重排事件（与前端 queries.ts 同名常量成对）：只失效列表缓存——
/// 各条目数据未变，派生缓存（查询/状态/历史/快照）不陪查。
/// 定价目录更新成功（revision 升级）事件：前端失效 native-metas、
/// 编辑页保留草稿仅提示；托盘在命令内直接重建。
pub const CATALOG_CHANGED_EVENT: &str = "pricing-catalog-changed";

const PROVIDERS_REORDERED_EVENT: &str = "providers-reordered";
/// 条目只读展示元数据变更事件（如托盘默认窗口）：只失效前端 `providers` 列表缓存，
/// 绝不触发 `["provider", id]` 网络重查。
const PROVIDERS_METADATA_CHANGED_EVENT: &str = "providers-metadata-changed";

/// 校验错误的定位信息（前端按字段高亮展示）。
#[derive(Debug, Clone, Serialize)]
pub struct TemplateErrorDto {
    pub field: String,
    pub reason: String,
}

/// 预置平台元信息（core 的 NativeMeta 未实现 Serialize，此处转 Dto）。
#[derive(Debug, Clone, Serialize)]
pub struct NativeMetaDto {
    pub id: String,
    pub name: String,
    /// 峰谷定价预置（平台无预置则 None；前端用于展示与一键填充）。
    pub pricing: Option<PresetPricingDto>,
    /// 按余额币种选择的预置套（当前仅 DeepSeek 同时提供 CNY/USD）。
    pub pricing_by_currency: BTreeMap<String, PresetPricingDto>,
    /// 是否支持套餐变体声明（智谱系订阅套餐：v1 无周限 / v2+ 有周限），
    /// 编辑表单据此决定是否展示变体选择。
    pub supports_plan_variant: bool,
    /// CLI 凭据型平台（订阅四家）：凭据在查询时从本机官方 CLI 的
    /// 登录文件只读获取——编辑表单隐藏 key 输入框并展示提示卡。
    pub uses_cli_credentials: bool,
    /// 双凭据 native 平台（当前仅阿里云余额）：api_key=AccessKey ID、
    /// api_key2=AccessKey Secret——编辑表单渲染必填语义的第二凭据槽。
    pub uses_api_key2: bool,
    /// 控制台直达预置 URL（条目自定义覆盖优先；None = 该平台无预置）。
    pub console_url: Option<String>,
    /// 配置文件中归属该 native id 的用户自定义模型库（只读透出）。
    pub custom_models: Vec<quota_core::CustomModelDef>,
}

/// 峰谷定价预置的 IPC 形状（core `PresetProvider` 的可序列化镜像）。
#[derive(Debug, Clone, Serialize)]
pub struct PresetPricingDto {
    pub currency: String,
    pub timezone_offset_minutes: i32,
    pub windows: Vec<quota_core::PeakWindow>,
    pub default_model: String,
    pub models: Vec<PresetModelDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PresetModelDto {
    pub source_urls: Vec<String>,
    pub verified_at: Option<String>,
    pub id: String,
    pub display: String,
    /// 计费模式（订阅项无三档价、窗口表达折扣时段，前端据此切换文案）。
    pub plan: quota_core::PlanKind,
    /// 生命周期（"active"/"retired"）：retired 保留最后已知价格，
    /// 前端据此标注已下架（T-02；展示行为由 T-05 接入）。
    pub status: quota_core::ModelStatus,
    /// 模型级窗口覆盖（None = 继承平台级）。
    pub windows: Option<Vec<quota_core::PeakWindow>>,
    pub peak: quota_core::PriceTier,
    pub off_peak: quota_core::PriceTier,
}

impl PresetPricingDto {
    fn from_preset(p: &quota_core::pricing::PresetProvider, catalog: &quota_core::Catalog) -> Self {
        let suite =
            quota_core::pricing_catalog::find_suite(catalog, &p.native_id, Some(&p.currency));
        Self {
            currency: p.currency.clone(),
            timezone_offset_minutes: p.timezone_offset_minutes,
            windows: p.windows.clone(),
            default_model: p.default_model.clone(),
            models: p
                .models
                .iter()
                .map(|m| PresetModelDto {
                    source_urls: suite
                        .and_then(|s| s.models.iter().find(|model| model.id == m.id))
                        .map(|model| model.source_urls.clone())
                        .unwrap_or_default(),
                    verified_at: suite
                        .and_then(|s| s.models.iter().find(|model| model.id == m.id))
                        .and_then(|model| model.verified_at.clone()),
                    id: m.id.clone(),
                    display: m.display.clone(),
                    plan: m.plan,
                    status: m.status,
                    windows: m.windows.clone(),
                    peak: m.peak.clone(),
                    off_peak: m.off_peak.clone(),
                })
                .collect(),
        }
    }
}

// ---- 纯逻辑（可单测） -----------------------------------------------------

/// 凭据仅在同一预置平台或同一自定义查询类型内沿用。条目 ID 本身不代表平台。
fn same_credential_scope(old: &ProviderEntry, new: &ProviderEntry) -> bool {
    match (&old.kind, &new.kind) {
        (ProviderKind::Native { provider: a }, ProviderKind::Native { provider: b }) => a == b,
        (ProviderKind::Template(_), ProviderKind::Template(_))
        | (ProviderKind::Script(_), ProviderKind::Script(_)) => true,
        _ => false,
    }
}

/// 写入保护（安全收口）：
/// - CLI / 本机客户端型 native 平台永不接收或保存明文 API key（即使 UI 未等及元数据）；
/// - Android 目标禁止新增（或切换为）依赖桌面文件/本机客户端的平台条目，同时放行既有迁移条目的启停与管理。
pub(crate) fn enforce_provider_write_policy(
    target_os: &str,
    entry: &ProviderEntry,
    existing: Option<&ProviderEntry>,
    new_api_key: Option<&str>,
    new_api_key2: Option<&str>,
    lang: Lang,
) -> Result<(), String> {
    if let ProviderKind::Native { provider } = &entry.kind
        && quota_core::provider::uses_cli_credentials(provider)
    {
        let has_key = [new_api_key, new_api_key2]
            .into_iter()
            .flatten()
            .any(|k| !k.trim().is_empty());
        if has_key {
            return Err(lang.err_cli_provider_key_forbidden());
        }
        if mobile_cli_provider_blocked(target_os, provider) {
            let same_existing = existing.is_some_and(|prev| {
                matches!(&prev.kind, ProviderKind::Native { provider: old } if old == provider)
            });
            if !same_existing {
                return Err(lang.err_mobile_provider_credentials(provider));
            }
        }
    }
    if existing.is_some_and(|prev| !same_credential_scope(prev, entry)) {
        let (primary, secondary) = match &entry.kind {
            ProviderKind::Native { provider } => (
                !quota_core::provider::uses_cli_credentials(provider),
                quota_core::provider::uses_api_key2(provider),
            ),
            ProviderKind::Template(t) => (template_needs_api_key(t), template_needs_api_key2(t)),
            ProviderKind::Script(s) => (
                quota_core::script::uses_api_key(s),
                quota_core::script::uses_api_key2(s),
            ),
        };
        if (primary && new_api_key.is_none_or(|key| key.trim().is_empty()))
            || (secondary && new_api_key2.is_none_or(|key| key.trim().is_empty()))
        {
            return Err(match lang {
                Lang::Zh => "更换平台或查询方式后，请重新填写所需凭据。",
                Lang::En => "Enter the required credentials after changing provider or query type.",
            }
            .to_owned());
        }
    }
    Ok(())
}

/// key 写入策略：`new_api_key` 非空 → vault 加密写入；
/// 同平台空/缺省 → 保留既有密文（红线 3 的「空值 = 保持不变」在 Rust 侧强制）。
/// 无论何种情况，前端传入的 `entry.api_key_enc` 都被忽略（防伪造/错位密文）。
pub fn apply_key_policy(
    entry: &mut ProviderEntry,
    existing: Option<&ProviderEntry>,
    new_api_key: Option<&str>,
    vault: &Vault,
    lang: Lang,
) -> Result<(), String> {
    let trimmed = new_api_key.map(str::trim).filter(|s| !s.is_empty());
    match trimmed {
        Some(key) => entry
            .set_api_key(vault, key)
            .map_err(|e| lang.err_encrypt_failed(&e)),
        None => {
            entry.api_key_enc = existing
                .filter(|prev| same_credential_scope(prev, entry))
                .and_then(|e| e.api_key_enc.clone());
            Ok(())
        }
    }
}

/// 第二凭据槽（{{apiKey2}}）的同款写入策略：非空加密写入，空/缺省保留
/// 既有密文；前端传入的 `api_key2_enc` 同样被忽略。
pub fn apply_key2_policy(
    entry: &mut ProviderEntry,
    existing: Option<&ProviderEntry>,
    new_api_key2: Option<&str>,
    vault: &Vault,
    lang: Lang,
) -> Result<(), String> {
    let trimmed = new_api_key2.map(str::trim).filter(|s| !s.is_empty());
    match trimmed {
        Some(key) => entry
            .set_api_key2(vault, key)
            .map_err(|e| lang.err_encrypt_failed(&e)),
        None => {
            entry.api_key2_enc = existing
                .filter(|prev| same_credential_scope(prev, entry))
                .and_then(|e| e.api_key2_enc.clone());
            Ok(())
        }
    }
}

/// 当前界面语言（按 settings.language 解析，system 折叠为具体语言）。
fn lang_of(state: &AppState) -> Lang {
    Lang::parse(&state.settings.read().unwrap().language)
}

/// 模板是否引用了 `{{apiKey}}`（决定试查时 key 是否必填）。
///
/// 委托 core `uses_api_key`——变量解析（含带空格写法）与 validate/执行期
/// 同一语义，避免本地字面量扫描漂移。
pub fn template_needs_api_key(config: &TemplateConfig) -> bool {
    quota_core::template::uses_api_key(config)
}

/// 模板是否引用了 `{{apiKey2}}`（决定试查时第二凭据是否必填）。
pub fn template_needs_api_key2(config: &TemplateConfig) -> bool {
    quota_core::template::uses_api_key2(config)
}

/// 结果表 → 快照（仅保留有成功数据的条目）。
fn snapshots_from_results<'a>(
    results: impl IntoIterator<Item = (&'a String, &'a EntryState)>,
) -> Snapshots {
    let entries = results
        .into_iter()
        .filter_map(|(id, st)| {
            st.data.as_ref().map(|data| {
                (
                    id.clone(),
                    SnapshotEntry {
                        data: data.clone(),
                        at: st.at.unwrap_or_default(),
                        source_hash: st.source_hash.clone(),
                    },
                )
            })
        })
        .collect();
    Snapshots { entries }
}

/// 状态变更后的统一收尾：快照落盘 + 托盘重建。
///
/// 快照写盘前按当前 config 过滤：删除/编辑条目时在途查询的迟到结果
/// 不会以孤儿或错误来源落入 cache.json；无法核实配置时保留原快照。
/// 串行读取内存结果表并原子落盘快照，防止高并发收尾后发先至覆盖新值（L4）。
pub(crate) fn save_snapshots_serialized(state: &AppState) {
    if let Err(e) = write_snapshots_serialized(state) {
        log::warn!("快照写入失败：{e}");
    }
}

fn write_snapshots_serialized(state: &AppState) -> Result<(), String> {
    let _snap_guard = state
        .commit_guard
        .snapshot_lock
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let Some(cfg) = state.config_for_snapshots()? else {
        return Ok(());
    };
    let snaps = {
        let results = state.results.read().unwrap();
        snapshots_from_results(AppState::matching_results(&cfg, &results))
    };
    snaps
        .save(&state.paths.snapshot())
        .map_err(|e| e.to_string())
}

pub(crate) fn after_state_change(app: &AppHandle, state: &AppState) {
    save_snapshots_serialized(state);
    tray::rebuild(app, state);
}

/// 广播单条目配置变更（payload 为条目 id）：前端按条目失效派生缓存，
/// 不再全量失效——其余条目的查询继续沿用各自轮询周期。
fn emit_providers_changed(app: &AppHandle, entry_id: &str) {
    if let Err(e) = app.emit(PROVIDERS_CHANGED_EVENT, entry_id) {
        eprintln!("Provider 变更事件发送失败：{e}");
    }
}

/// CLI 只改展示字段或排序冲突：让打开的窗口读回列表，不让快照和远端查询陪刷。
pub(crate) fn emit_provider_list_changed(app: &AppHandle) {
    let _ = app.emit(
        PROVIDERS_CHANGED_EVENT,
        serde_json::json!({ "listOnly": true }),
    );
}

/// 保存前统一校验（upsert 用，纯函数可测）：id/name 非空、模板静态校验、
/// native id 存在性、峰谷定价配置校验（core validate，带字段定位）。
pub fn validate_entry(entry: &ProviderEntry, lang: Lang) -> Result<(), String> {
    if entry.id.trim().is_empty() || entry.name.trim().is_empty() {
        return Err(lang.err_id_name_empty());
    }
    match &entry.kind {
        ProviderKind::Template(t) => {
            quota_core::template::validate(t).map_err(|e| e.to_string())?;
        }
        ProviderKind::Script(s) => {
            quota_core::script::validate(s).map_err(|e| e.to_string())?;
        }
        ProviderKind::Native { provider } => {
            if quota_core::provider::find(provider).is_none() {
                return Err(lang.err_unknown_native(provider));
            }
        }
    }
    if let Some(p) = &entry.pricing {
        quota_core::pricing::validate(p).map_err(|e| lang.err_pricing_invalid(&e))?;
    }
    Ok(())
}

// ---- 命令 -----------------------------------------------------------------

/// 迁移命令的降级明细（#130）：尽力而为数据（历史/比较组合）写失败时随
/// 命令返回的用户可见反馈。kind 为 snake_case 数据类名；reason 为 core
/// 错误文本（技术性内容不翻译，与 CLI 降级文案括号内 reason 同口径）。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TransferDegraded {
    History { reason: String },
    UsageComparison { reason: String },
}

/// `import_configuration` 的 IPC 返回（#130）：生效计数 + 降级明细。
#[derive(Debug, serde::Serialize)]
pub struct ImportOutcome {
    pub counts: quota_core::ImportCounts,
    pub degraded: Vec<TransferDegraded>,
}

/// `export_configuration` 的 IPC 返回（#130）：降级明细（空 = 完整导出；
/// 导出侧比较组合取自内存 settings，无失败路径）。
#[derive(Debug, serde::Serialize)]
pub struct ExportOutcome {
    pub degraded: Vec<TransferDegraded>,
}

fn export_configuration_at(
    config_path: &std::path::Path,
    export_path: &std::path::Path,
    vault: &Vault,
    history: Option<&[quota_core::HistoryExportRow]>,
    usage_comparison_series: Option<&[quota_core::UsageComparisonSeries]>,
    options: &quota_core::ExportOptions,
) -> Result<(), String> {
    let config = AppConfig::load(config_path).map_err(|e| e.to_string())?;
    quota_core::export_config_to_path_with_options(
        &config,
        vault,
        history,
        usage_comparison_series,
        options,
        export_path,
    )
    .map_err(|e| e.to_string())
}

fn import_configuration_at(
    export_path: &std::path::Path,
    config_path: &std::path::Path,
    vault: &Vault,
    options: &quota_core::ImportOptions,
) -> Result<quota_core::TransferBundle, String> {
    // 读取前按元数据预拒超限（误选大文件不必先整读进内存才报 TooLarge）
    quota_core::precheck_transfer_file_size(export_path).map_err(|e| e.to_string())?;
    quota_core::import_config_to_path_with_options(export_path, vault, options, config_path)
        .map_err(|e| e.to_string())
}

/// 只读识别迁移容器头部（不解密、不验证密码），供导入模态的文件信息卡
/// 在用户输入口令前展示版本与档位；错误透传 core 中文文案。
fn inspect_transfer_package_at(
    path: &std::path::Path,
) -> Result<quota_core::TransferContainerInfo, String> {
    quota_core::precheck_transfer_file_size(path).map_err(|e| e.to_string())?;
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    quota_core::inspect_transfer_container(&bytes).map_err(|e| e.to_string())
}

/// 按导入策略把迁移包携带的历史行写入历史库（IPC 导入接线的策略段）：
/// 合并 = 幂等合并（不丢本机任何数据；空/缺失载荷不动本机）；覆盖 =
/// 清空本机后重插备份行（与 CLI `apply_history_by_strategy` 同口径：
/// 备份未携带历史字段（`None`，仅 v1 老包；v2/v3 恒携带）时不清空本机
/// ——「备份没有这部分数据」不等于「备份断言历史为空」，`Some([])`
/// 是备份明确断言空历史，照常清空重插）。空/缺失载荷视为无事发生返回
/// Ok；写失败以 Err 透出（调用方转降级反馈，#130），不再静默吞成日志。
fn apply_history_import(
    store: &quota_core::HistoryStore,
    history: Option<&[quota_core::HistoryExportRow]>,
    strategy: quota_core::ImportStrategy,
) -> Result<(), String> {
    match strategy {
        quota_core::ImportStrategy::Merge => match history {
            Some(rows) if !rows.is_empty() => store.merge_rows(rows),
            _ => return Ok(()),
        },
        quota_core::ImportStrategy::Overwrite => {
            let Some(rows) = history else {
                return Ok(());
            };
            store.replace_rows(rows)
        }
    }
    .map_err(|e| e.to_string())
}

/// 导入策略对比较组合的写入决策：Unchanged = 不动本机（合并模导入
/// 不携带组合的旧包）；Replace = 整体写入给定值（None = 清空）。
enum SeriesImportDecision {
    Unchanged,
    Replace(Option<Vec<quota_core::UsageComparisonSeries>>),
}

/// 按导入策略计算比较组合的落盘值与 series 维度计数：合并 = 本机与
/// 备份并集（同键本机为准，见 core `merge_usage_comparison_series`），
/// 计数由并集结果填充；覆盖 = 备份整体替换（计数已由 core 写入层按
/// 包内生效量填充，原样保留）。
fn resolve_imported_series(
    local: &[quota_core::UsageComparisonSeries],
    incoming: Option<&[quota_core::UsageComparisonSeries]>,
    strategy: quota_core::ImportStrategy,
    counts: &mut quota_core::ImportCounts,
) -> SeriesImportDecision {
    match strategy {
        quota_core::ImportStrategy::Merge => match incoming {
            Some(incoming) => {
                let (merged, series_counts) =
                    quota_core::merge_usage_comparison_series(local, incoming);
                counts.series_added = series_counts.series_added;
                counts.series_skipped = series_counts.series_skipped;
                SeriesImportDecision::Replace(Some(merged))
            }
            None => SeriesImportDecision::Unchanged,
        },
        quota_core::ImportStrategy::Overwrite => {
            SeriesImportDecision::Replace(incoming.map(|rows| rows.to_vec()))
        }
    }
}

#[cfg(any(target_os = "android", test))]
fn is_android_document_uri(path: &str) -> bool {
    path.starts_with("content://")
}

#[cfg(target_os = "android")]
fn android_transfer_temp(app: &AppHandle, operation: &str) -> Result<std::path::PathBuf, String> {
    let dir = app
        .path()
        .app_cache_dir()
        .map_err(|e| format!("无法定位迁移缓存目录：{e}"))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建迁移缓存目录失败：{e}"))?;
    Ok(dir.join(format!(
        "transfer-{operation}-{}-{}.qtray-export",
        std::process::id(),
        now_ms()
    )))
}

#[cfg(target_os = "android")]
fn export_configuration_to_uri(
    app: &AppHandle,
    state: &AppState,
    uri: &str,
    history: Option<&[quota_core::HistoryExportRow]>,
    usage_comparison_series: Option<&[quota_core::UsageComparisonSeries]>,
    options: &quota_core::ExportOptions,
) -> Result<(), String> {
    use std::io::Write;
    use tauri_plugin_fs::FsExt;

    let temp = android_transfer_temp(app, "export")?;
    let result = (|| {
        export_configuration_at(
            &state.paths.config(),
            &temp,
            &state.vault,
            history,
            usage_comparison_series,
            options,
        )?;
        let bytes = std::fs::read(&temp).map_err(|e| format!("读取迁移缓存失败：{e}"))?;
        let path = match uri.parse::<tauri_plugin_fs::FilePath>() {
            Ok(path) => path,
            Err(never) => match never {},
        };
        let mut options = tauri_plugin_fs::OpenOptions::new();
        options.write(true).truncate(true).create(true);
        let mut target = app
            .fs()
            .open(path, options)
            .map_err(|e| format!("打开 Android 导出文档失败：{e}"))?;
        target
            .write_all(&bytes)
            .and_then(|_| target.sync_all())
            .map_err(|e| format!("写入 Android 导出文档失败：{e}"))
    })();
    let _ = std::fs::remove_file(temp);
    result
}

/// 经 SAF 读取 content:// 文档的全部字节（迁移导入与容器 inspect 共用）。
#[cfg(target_os = "android")]
fn read_android_transfer_document(app: &AppHandle, uri: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    use tauri_plugin_fs::FsExt;

    let path = match uri.parse::<tauri_plugin_fs::FilePath>() {
        Ok(path) => path,
        Err(never) => match never {},
    };
    let mut options = tauri_plugin_fs::OpenOptions::new();
    options.read(true);
    let source = app
        .fs()
        .open(path, options)
        .map_err(|e| format!("打开 Android 导入文档失败：{e}"))?;
    let mut bytes = Vec::new();
    // SAF 流按 16 MiB 上限截断读取：超限在此拒绝，不把超大文档整读进内存
    //（content:// 无元数据预检通道，读侧限流是唯一防线）
    source
        .take(quota_core::MAX_EXPORT_SIZE as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读取 Android 导入文档失败：{e}"))?;
    if bytes.len() > quota_core::MAX_EXPORT_SIZE {
        return Err("迁移包超过 16 MiB 上限".into());
    }
    Ok(bytes)
}

/// 导出完整配置（含查询历史）到用户通过系统对话框选定的路径。
///
/// `options` 选择导出档位（密码档/便捷档）；缺省视为便捷档，与既有
/// 调用方兼容。保存路径为空（用户在系统保存框取消）由前端拦截，不会
/// 到达本命令。命令声明为 async：密码档含 Argon2id 派生与整体加解密
/// 的重操作，经 tauri 线程池执行，不冻结 UI 主线程（同步命令在
/// WebView2 事件线程内联执行）。
#[tauri::command]
pub async fn export_configuration(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    options: Option<quota_core::ExportOptions>,
) -> Result<ExportOutcome, String> {
    let options = options.unwrap_or(quota_core::ExportOptions::Convenient);
    // 历史读取失败降级为不带历史，导出主任务继续；失败明细随返回值
    // 透出给前端（#130），告警同步落 JSONL 滚动日志
    let mut degraded = Vec::new();
    let history = match state.history.lock().unwrap().export_rows() {
        Ok(rows) => Some(rows),
        Err(e) => {
            log::warn!("导出携带历史失败（将不含历史数据）：{e}");
            degraded.push(TransferDegraded::History {
                reason: e.to_string(),
            });
            None
        }
    };
    let usage_comparison_series = state
        .settings
        .read()
        .unwrap()
        .usage_comparison_series
        .clone();
    #[cfg(target_os = "android")]
    if is_android_document_uri(&path) {
        export_configuration_to_uri(
            &app,
            &state,
            &path,
            history.as_deref(),
            usage_comparison_series.as_deref(),
            &options,
        )?;
        return Ok(ExportOutcome { degraded });
    }
    let _ = app;
    export_configuration_at(
        &state.paths.config(),
        std::path::Path::new(&path),
        &state.vault,
        history.as_deref(),
        usage_comparison_series.as_deref(),
        &options,
    )?;
    Ok(ExportOutcome { degraded })
}

/// 只读识别迁移包容器（版本 + 档位），不解密、不验证密码：供导入模态
/// 的文件信息卡在用户输入口令前展示。async 使文件读取离主线程（与
/// 导入/导出同口径）。
#[tauri::command]
pub async fn inspect_transfer_package(
    app: AppHandle,
    path: String,
) -> Result<quota_core::TransferContainerInfo, String> {
    #[cfg(target_os = "android")]
    if is_android_document_uri(&path) {
        let bytes = read_android_transfer_document(&app, &path)?;
        return quota_core::inspect_transfer_container(&bytes).map_err(|e| e.to_string());
    }
    let _ = app;
    inspect_transfer_package_at(std::path::Path::new(&path))
}

/// 导入迁移包并按策略应用到本机，清除旧查询快照并通知所有窗口刷新。
///
/// `options` 携带密码档口令与导入策略（合并/覆盖）；缺省维持既有调用方
/// 的「整体替换」现状语义（覆盖 + 无口令）。策略接线：core 写入层只管
/// config.json，历史库与 settings.json 的比较组合在此按 strategy 分叉
/// （合并 = 幂等合并/并集，覆盖 = 整库替换/整体替换）。返回生效计数。
/// 命令声明为 async：密码档含 Argon2id 派生（输错口令重试亦全量重派生）
/// 与整体解密，经 tauri 线程池执行，不冻结 UI 主线程。
fn finalize_import_bundle_locked(
    state: &AppState,
    before_cfg: Option<&AppConfig>,
    bundle: &quota_core::TransferBundle,
    strategy: quota_core::ImportStrategy,
) -> ImportOutcome {
    // 调用端策略接线：历史库与比较组合按 strategy 写入；失败降级为
    // 明细透出（配置已导入成功，两者属尽力而为数据，#130），告警同步
    // 落 JSONL 滚动日志
    discard_pending_order(state);
    let mut degraded = Vec::new();
    if let Err(e) = apply_history_import(
        &state.history.lock().unwrap(),
        bundle.history.as_deref(),
        strategy,
    ) {
        log::warn!("导入历史写入失败：{e}");
        degraded.push(TransferDegraded::History { reason: e });
    }
    let mut counts = bundle.counts;
    if bundle.usage_comparison_series.is_some()
        || matches!(strategy, quota_core::ImportStrategy::Overwrite)
    {
        let mut merged_counts = counts;
        let result = if matches!(strategy, quota_core::ImportStrategy::Overwrite) {
            state
                .settings
                .write()
                .unwrap()
                .replace_comparison_series(
                    &state.paths.settings(),
                    bundle.usage_comparison_series.clone(),
                )
                .map_err(|e| e.to_string())
        } else {
            persist_usage_comparison_settings(state, |local| {
                match resolve_imported_series(
                    local.as_deref().unwrap_or_default(),
                    bundle.usage_comparison_series.as_deref(),
                    strategy,
                    &mut merged_counts,
                ) {
                    SeriesImportDecision::Replace(next) => next,
                    SeriesImportDecision::Unchanged => local,
                }
            })
        };
        match result {
            Ok(()) => counts = merged_counts,
            Err(e) => {
                log::warn!("导入使用统计比较组合失败（配置已导入）：{e}");
                degraded.push(TransferDegraded::UsageComparison { reason: e });
            }
        }
    }
    // 合并包中的同 ID 条目可能已被跳过；只比较提交前后的本机生效配置。
    let effective = state.load_config().ok();
    let unchanged: std::collections::HashSet<_> = before_cfg
        .into_iter()
        .flat_map(|c| &c.providers)
        .filter(|old| {
            effective.as_ref().is_some_and(|cfg| {
                cfg.providers
                    .iter()
                    .any(|new| new.id == old.id && !query_source_changed(old, new))
            })
        })
        .map(|p| p.id.as_str())
        .collect();
    state
        .message_center
        .lock()
        .unwrap()
        .retain_balance_groups(|id| unchanged.contains(id));
    match strategy {
        quota_core::ImportStrategy::Overwrite => {
            state.commit_guard.tracker.bump_all();
            let mut scoped_ids: Vec<String> = bundle
                .config
                .providers
                .iter()
                .map(|p| p.id.clone())
                .collect();
            if let Some(prev) = before_cfg {
                scoped_ids.extend(prev.providers.iter().map(|p| p.id.clone()));
            }
            scoped_ids.extend(state.results.read().unwrap().keys().cloned());
            if let Err(e) = clear_all_balance_alerts_scoped(&state.paths.alert_state(), &scoped_ids)
            {
                log::warn!("导入后清空提醒状态失败：{e}");
            }
        }
        quota_core::ImportStrategy::Merge => {
            // 合并保留所有本机条目，同 ID 的备份条目会被跳过。
            // bundle.config 是导入载荷，不是生效配置；不能用它判定本机查询源变化。
            state
                .commit_guard
                .tracker
                .bump_all_preserving_pending(|id| {
                    unchanged.contains(id)
                        && effective.as_ref().is_some_and(|cfg| {
                            cfg.providers.iter().any(|p| p.id == id && p.enabled)
                        })
                });
        }
    }
    state.results.write().unwrap().clear();
    ImportOutcome { counts, degraded }
}

#[cfg(test)]
pub(crate) fn apply_import_at_with_barrier(
    state: &AppState,
    path: &std::path::Path,
    options: &quota_core::ImportOptions,
) -> Result<ImportOutcome, String> {
    let _barrier = state
        .commit_guard
        .barrier
        .write()
        .unwrap_or_else(|p| p.into_inner());
    let before_cfg = state.load_config().ok();
    let bundle = import_configuration_at(path, &state.paths.config(), &state.vault, options)?;
    Ok(finalize_import_bundle_locked(
        state,
        before_cfg.as_ref(),
        &bundle,
        options.strategy,
    ))
}

#[tauri::command]
pub async fn import_configuration(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    options: Option<quota_core::ImportOptions>,
) -> Result<ImportOutcome, String> {
    // 缺省维持既有「整体替换」现状语义（显式 Overwrite + 无口令）
    let options = options.unwrap_or(quota_core::ImportOptions {
        password: None,
        strategy: quota_core::ImportStrategy::Overwrite,
    });
    // SAF 插件会同步等 Android UI 回调；不能持写屏障等待，主线程的编辑 /
    // 前后台同步也需要这把锁。只预读外部容器，实际配置读改写仍在屏障内。
    #[cfg(target_os = "android")]
    let saf_bytes = is_android_document_uri(&path)
        .then(|| read_android_transfer_document(&app, &path))
        .transpose()?;
    let (outcome, provider_count) = {
        // 排他写屏障覆盖配置/历史/告警/结果表/全局纪元递增，杜绝已验票旧查询穿过导入落库（M7）
        let _barrier = state
            .commit_guard
            .barrier
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let before_cfg = state.load_config().ok();
        #[cfg(target_os = "android")]
        let bundle = if let Some(bytes) = saf_bytes {
            quota_core::import_config_bytes_to_path_with_options(
                &bytes,
                &state.vault,
                &options,
                &state.paths.config(),
            )
            .map_err(|e| e.to_string())?
        } else {
            import_configuration_at(
                std::path::Path::new(&path),
                &state.paths.config(),
                &state.vault,
                &options,
            )?
        };
        #[cfg(not(target_os = "android"))]
        let bundle = import_configuration_at(
            std::path::Path::new(&path),
            &state.paths.config(),
            &state.vault,
            &options,
        )?;
        let outcome =
            finalize_import_bundle_locked(&state, before_cfg.as_ref(), &bundle, options.strategy);
        #[cfg(desktop)]
        crate::poll_sched::reload(&app, &state);
        (outcome, bundle.config.providers.len())
    };
    #[cfg(desktop)]
    if matches!(options.strategy, quota_core::ImportStrategy::Merge) {
        redispatch_pending_alerts(&app, &state, None);
    }
    after_state_change(&app, &state);
    crate::message_center::changed(&app);
    if let Err(e) = app.emit("configuration-imported", provider_count) {
        log::warn!("配置导入事件发送失败：{e}");
    }
    Ok(outcome)
}

#[tauri::command]
pub fn list_providers(state: State<'_, AppState>) -> Result<Vec<ProviderEntry>, String> {
    state.load_config().map(|cfg| cfg.providers)
}

#[tauri::command]
pub fn upsert_provider(
    app: AppHandle,
    state: State<'_, AppState>,
    entry: ProviderEntry,
    new_api_key: Option<String>,
    new_api_key2: Option<String>,
) -> Result<(), String> {
    let lang = lang_of(&state);
    validate_entry(&entry, lang)?;
    // 编辑保位 / 新增追加（entry 随后 move 进配置，id 先行拷出）
    let entry_id = entry.id.clone();
    let (invalidate_ticket, source_changed) =
        state
            .commit_guard
            .with_config_write(|| -> Result<_, String> {
                let entry_lock = state.commit_guard.tracker.entry_lock(&entry_id);
                let _entry_guard = entry_lock.lock().unwrap_or_else(|p| p.into_inner());
                let mut cfg = state.load_config()?;
                let existing = cfg.providers.iter().find(|p| p.id == entry.id).cloned();
                // 头像和托盘默认窗口走独立写入；编辑或切模型不能抹掉已存偏好。
                let mut entry = preserve_avatar_on_upsert(entry, existing.as_ref());
                entry = preserve_tray_window_on_upsert(entry, existing.as_ref());
                enforce_provider_write_policy(
                    std::env::consts::OS,
                    &entry,
                    existing.as_ref(),
                    new_api_key.as_deref(),
                    new_api_key2.as_deref(),
                    lang,
                )?;
                apply_key_policy(
                    &mut entry,
                    existing.as_ref(),
                    new_api_key.as_deref(),
                    &state.vault,
                    lang,
                )?;
                apply_key2_policy(
                    &mut entry,
                    existing.as_ref(),
                    new_api_key2.as_deref(),
                    &state.vault,
                    lang,
                )?;

                let fingerprint = source_fingerprint(&entry);
                #[cfg(desktop)]
                let planned = state.poll_scheduler.source(&entry_id);
                let source_changed = existing
                    .as_ref()
                    .is_some_and(|old| query_source_changed(old, &entry));
                #[cfg(desktop)]
                let source_changed = source_changed
                    || planned
                        .as_ref()
                        .is_some_and(|old| old.account != fingerprint.account);
                let preserve_pending = !source_changed
                    && entry.enabled
                    && existing.as_ref().is_some_and(|old| old.enabled);

                // 桌面纯展示编辑保留结果、票据和定时器。代理改变仍作废旧路由的票据。
                let invalidate_ticket = existing
                    .as_ref()
                    .is_none_or(|old| source_fingerprint(old) != fingerprint);
                #[cfg(desktop)]
                let invalidate_ticket =
                    invalidate_ticket || planned.is_some_and(|old| *old != fingerprint);
                let index = cfg
                    .providers
                    .iter()
                    .position(|p| p.id == entry.id)
                    .unwrap_or(cfg.providers.len());
                if let Some(slot) = cfg.providers.get_mut(index) {
                    *slot = entry;
                } else {
                    cfg.providers.push(entry);
                }
                cfg.save(&state.paths.config()).map_err(|e| e.to_string())?;

                discard_pending_order(&state);
                // 查询来源、启用状态或路由变化才拒收在途查询。
                if invalidate_ticket {
                    if preserve_pending {
                        state.commit_guard.tracker.bump_route(&cfg.providers[index]);
                    } else {
                        state.commit_guard.tracker.bump_entry_rev(&entry_id, false);
                    }
                    state.results.write().unwrap().remove(&entry_id);
                }
                if source_changed {
                    // 查询源/账号凭据发生语义变更时清掉旧源遗留的告警跟踪窗口，避免新源永久沉默或误报恢复（#11）
                    clear_balance_alerts_for_entries(&state.paths.alert_state(), &[&entry_id]);
                    state
                        .message_center
                        .lock()
                        .unwrap()
                        .retain_balance_groups(|id| id != entry_id);
                }
                #[cfg(desktop)]
                crate::poll_sched::sync_entry(
                    &app,
                    &state,
                    &cfg.providers[index],
                    invalidate_ticket,
                );
                Ok((invalidate_ticket, source_changed))
            })?;
    #[cfg(desktop)]
    redispatch_pending_alerts(&app, &state, Some(&entry_id));
    if source_changed {
        crate::message_center::changed(&app);
    }
    if invalidate_ticket {
        after_state_change(&app, &state);
        emit_providers_changed(&app, &entry_id);
    } else {
        tray::rebuild(&app, &state);
        let _ = app.emit(PROVIDERS_METADATA_CHANGED_EVENT, ());
    }
    Ok(())
}

/// 设置条目头像（`brand:<slug>` 或已规整的 data URL；空串 = 恢复平台默认）。
///
/// 独立命令而非走 `upsert_provider`：头像与条目其余字段的写入时机不同
/// （悬浮齿轮入口随时可改，不经过编辑弹窗），拆开后既避免「整条覆盖」
/// 抹掉头像，也避免「改头像」触发一次与查询无关的整条 upsert。
///
/// 前端传入的取值由 [`crate::avatar_import::normalize`] 产出；这里再跑一次
/// core 校验，挡住绕过前端的调用（命令层是唯一落盘入口）。
#[tauri::command]
pub fn set_provider_avatar(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    avatar: String,
) -> Result<(), String> {
    let lang = lang_of(&state);
    let next =
        resolve_avatar_request(&avatar).map_err(|e| lang.err_avatar_invalid(&e.to_string()))?;
    let changed = state.commit_guard.with_config_write(|| {
        let mut cfg = state.load_config()?;
        let entry = cfg
            .providers
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| lang.err_entry_not_found(&id))?;
        if entry.avatar == next {
            return Ok(false);
        }
        entry.avatar = next;
        cfg.save(&state.paths.config()).map_err(|e| e.to_string())?;
        discard_pending_order(&state);
        Ok::<_, String>(true)
    })?;
    if !changed {
        return Ok(());
    }

    // 头像不影响查询结果：不失效 results、不触发重查，只重建托盘图标
    // （显示目标条目的头像不参与托盘绘制）与广播列表变更让卡片重渲染。
    after_state_change(&app, &state);
    if let Err(e) = app.emit(PROVIDER_AVATAR_CHANGED_EVENT, &id) {
        eprintln!("Provider 头像变更事件发送失败：{e}");
    }
    Ok(())
}

/// 把 IPC 传入的头像取值折成落盘形态（纯函数，供命令与测试共用）。
///
/// 空串/纯空白 = 请求清除自定义头像（回到平台品牌图），返回 `None`；
/// 其余取值跑一次 core 校验后规范化（去掉首尾空白）。
fn resolve_avatar_request(value: &str) -> Result<Option<String>, quota_core::avatar::AvatarError> {
    if crate::avatar_import::is_clear_request(value) {
        return Ok(None);
    }
    let trimmed = value.trim();
    quota_core::avatar::validate(trimmed)?;
    Ok(Some(trimmed.to_string()))
}

/// upsert 落地前的头像取舍（纯函数）。
///
/// 头像只经 `set_provider_avatar` 写入，因此这里无条件采用**已存值**：
/// 前端传入的 `avatar` 一律丢弃。新条目（无既有记录）没有已存值，
/// 结果是 `None`（跟随平台品牌图）——新建时本来也不该带自定义头像。
fn preserve_avatar_on_upsert(
    mut incoming: ProviderEntry,
    existing: Option<&ProviderEntry>,
) -> ProviderEntry {
    incoming.avatar = existing.and_then(|e| e.avatar.clone());
    incoming
}

/// 设置条目托盘默认显示窗口 ID（沿用 IPC 参数名 windowKey）。
/// None 或空白串是显式清空偏好、恢复自动。刷新不改写偏好。
///
/// 独立命令而非走 `upsert_provider`：悬停面板点选窗口是高频轻量元数据切换，
/// 不应触发整条 upsert、不清空既有查询结果、也不触发平台网络重查。
#[tauri::command]
pub fn set_provider_tray_window(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    window_key: Option<String>,
) -> Result<(), String> {
    let lang = lang_of(&state);
    let next = resolve_tray_window_request(window_key);
    let changed = state.commit_guard.with_config_write(|| {
        let mut cfg = state.load_config()?;
        let entry = cfg
            .providers
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| lang.err_entry_not_found(&id))?;
        if entry.tray_window == next {
            return Ok(false);
        }
        entry.tray_window = next;
        cfg.save(&state.paths.config()).map_err(|e| e.to_string())?;
        discard_pending_order(&state);
        Ok::<_, String>(true)
    })?;
    if !changed {
        return Ok(());
    }

    // 这里只改展示元数据，不改结果表或查询快照。
    tray::rebuild(&app, &state);
    if let Err(e) = app.emit(PROVIDERS_METADATA_CHANGED_EVENT, ()) {
        eprintln!("Provider 元数据变更事件发送失败：{e}");
    }
    Ok(())
}

/// 规整 IPC 传入的托盘窗口 ID：trim 首尾空白，空串/None 折为 `None`。
fn resolve_tray_window_request(window_key: Option<String>) -> Option<String> {
    window_key
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// upsert 落地前的托盘默认窗口取舍（纯函数）：无条件沿用已存值，新建条目为 `None`。
fn preserve_tray_window_on_upsert(
    mut incoming: ProviderEntry,
    existing: Option<&ProviderEntry>,
) -> ProviderEntry {
    incoming.tray_window = existing.and_then(|e| e.tray_window.clone());
    incoming
}

/// 读取用户选中的头像文件并规整成可落盘的取值。
///
/// 文件选择由前端 dialog 插件完成（桌面返回普通路径，Android 返回
/// `content://` URI），本命令只负责读字节 + 规整：桌面直读文件系统；
/// Android 走 SAF 流式读取（复用迁移导入的既有通路）。
///
/// 返回规整后的头像字符串，调用方确认后再交给 `set_provider_avatar`
/// 落盘——两侧分开是为了让用户在模态窗里先看到预览再决定。
#[tauri::command]
pub async fn prepare_provider_avatar(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<String, String> {
    let lang = lang_of(&state);
    let bytes = read_avatar_source(&app, &path).map_err(|e| lang.err_avatar_read(&e))?;
    crate::avatar_import::normalize(&bytes).map_err(|e| lang.err_avatar_invalid(&e.to_string()))
}

/// 读取头像源文件字节：桌面临时路径直读，Android `content://` 走 SAF。
#[cfg(not(target_os = "android"))]
fn read_avatar_source(_app: &AppHandle, path: &str) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > crate::avatar_import::AVATAR_MAX_SOURCE_BYTES as u64 {
        return Err(format!(
            "文件过大：{} 字节，上限 {} 字节",
            meta.len(),
            crate::avatar_import::AVATAR_MAX_SOURCE_BYTES
        ));
    }
    std::fs::read(path).map_err(|e| e.to_string())
}

#[cfg(target_os = "android")]
fn read_avatar_source(app: &AppHandle, path: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    use tauri_plugin_fs::FsExt;

    if !is_android_document_uri(path) {
        // Android 上 dialog 返回的是 SAF URI；普通路径不在授权范围内，
        // 直接给出可读错误而不是让底层权限报错穿到界面
        return Err(format!("不支持的路径形态：{path}"));
    }
    let file_path = match path.parse::<tauri_plugin_fs::FilePath>() {
        Ok(p) => p,
        Err(never) => match never {},
    };
    let mut options = tauri_plugin_fs::OpenOptions::new();
    options.read(true);
    let source = app
        .fs()
        .open(file_path, options)
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    // 与迁移导入同口径：读侧限流是 content:// 唯一的体积防线
    source
        .take(crate::avatar_import::AVATAR_MAX_SOURCE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > crate::avatar_import::AVATAR_MAX_SOURCE_BYTES {
        return Err("文件超过头像源体积上限".into());
    }
    Ok(bytes)
}

#[tauri::command]
pub fn remove_provider(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    remove_provider_from_config(&state, &id)?;
    crate::message_center::changed(&app);
    after_state_change(&app, &state);
    emit_providers_changed(&app, &id);
    Ok(())
}

fn remove_provider_from_config(state: &AppState, id: &str) -> Result<(), String> {
    let lang = lang_of(state);
    state
        .commit_guard
        .with_config_write(|| -> Result<(), String> {
            let entry_lock = state.commit_guard.tracker.entry_lock(id);
            let _entry_guard = entry_lock.lock().unwrap_or_else(|p| p.into_inner());
            let mut cfg = state.load_config()?;
            let before = cfg.providers.len();
            cfg.providers.retain(|p| p.id != id);
            if cfg.providers.len() == before {
                return Err(lang.err_entry_not_found(id));
            }
            cfg.save(&state.paths.config()).map_err(|e| e.to_string())?;
            discard_pending_order(state);
            state.commit_guard.tracker.bump_entry_rev(id, false);
            #[cfg(desktop)]
            state.poll_scheduler.remove(id);
            // 条目已删，历史随删（与快照孤儿过滤语义对齐）；失败仅告警
            if let Err(e) = state.history.lock().unwrap().clear(Some(id)) {
                eprintln!("清除条目历史失败：{e}");
            }
            clear_balance_alerts_for_entries(&state.paths.alert_state(), &[id]);
            state
                .message_center
                .lock()
                .unwrap()
                .retain_balance_groups(|group| group != id);
            state.results.write().unwrap().remove(id);
            if let Err(e) = persist_usage_comparison_settings(state, |disk| {
                prune_usage_comparisons_for_provider(disk, id)
            }) {
                eprintln!("清理已删除 Provider 的统计比较组合失败：{e}");
            }
            Ok(())
        })
}

fn prune_usage_comparisons_for_provider(
    value: Option<Vec<quota_core::UsageComparisonSeries>>,
    provider_id: &str,
) -> Option<Vec<quota_core::UsageComparisonSeries>> {
    value.map(|mut items| {
        items.retain(|item| item.provider_id != provider_id);
        items
    })
}

/// 清空全部用户数据（持有全库提交写屏障，阻止在途查询穿过清空重新写入历史或告警）（M7）。
pub(crate) fn clear_all_data_with_barrier(state: &AppState) -> Result<(), String> {
    let _barrier = state
        .commit_guard
        .barrier
        .write()
        .unwrap_or_else(|p| p.into_inner());
    let mut cfg = state.load_config()?;
    let mut scoped_ids: Vec<String> = cfg.providers.iter().map(|p| p.id.clone()).collect();
    for k in state.results.read().unwrap().keys() {
        scoped_ids.push(k.clone());
    }
    discard_pending_order(state);
    cfg.clear_user_data();
    cfg.save(&state.paths.config()).map_err(|e| e.to_string())?;
    #[cfg(desktop)]
    state.poll_scheduler.clear();
    let mut failures = Vec::new();
    if let Err(e) = state
        .settings
        .write()
        .unwrap()
        .replace_comparison_series(&state.paths.settings(), Some(vec![]))
    {
        failures.push(format!("清空统计比较组合失败：{e}"));
    }
    // 历史是用户显式要求删除的一部分。直接对磁盘库执行，同时同步清理托管实例以一致覆盖内存退化库
    let history_err = quota_core::HistoryStore::open(&state.paths.history())
        .and_then(|store| store.clear(None))
        .err()
        .map(|e| format!("查询历史清空失败：{e}"));
    failures.extend(history_err);
    if let Err(e) = state.history.lock().unwrap().clear(None) {
        failures.push(format!("本次运行的查询历史清空失败：{e}"));
    }
    // 同步中止任何在途 GitHub 授权并清空持久化凭据与 ETag 缓存
    if crate::webdav::clear(state).is_err() {
        failures.push("清空 WebDAV 配对和快照失败".into());
    }
    state.github_auth.cancel_active();
    let github_auth_err = quota_core::github_auth::clear_github_auth(state.paths.root())
        .err()
        .map(|e| format!("GitHub 授权清空失败：{e}"));
    failures.extend(github_auth_err);
    if let Err(e) = quota_core::update::clear_update_etag_cache(state.paths.root()) {
        failures.push(format!("清空更新 ETag 缓存失败：{e}"));
    }
    state.commit_guard.tracker.bump_all();
    if let Err(e) = clear_all_balance_alerts_scoped(&state.paths.alert_state(), &scoped_ids) {
        failures.push(format!("清空提醒状态失败：{e}"));
    }
    state.results.write().unwrap().clear();
    state
        .message_center
        .lock()
        .unwrap()
        .retain_balance_groups(|_| false);
    state.last_peak.write().unwrap().clear();
    if let Err(e) = write_snapshots_serialized(state) {
        failures.push(format!("清空快照失败：{e}"));
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("；"))
    }
}

/// 清空全部用户数据：供应商条目（含凭据密文）、峰谷定价、自定义模型
/// 库、查询历史与本机 GitHub 更新授权。GUI 已在二级确认弹窗（5 秒倒数）
/// 取得显式确认；settings 设备偏好与主密钥保留；统计比较组合随 Provider 一并清空。
#[tauri::command]
pub fn clear_all_data(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let res = clear_all_data_with_barrier(&state);
    crate::message_center::changed(&app);
    tray::rebuild(&app, &state);
    // 同步广播真实 GitHub 授权状态（若删除失败则如实反映磁盘态，不伪造 SignedOut）
    crate::github_auth_ctl::emit_auth_changed(
        &app,
        &state.github_auth.current_status(state.paths.root()),
    );
    // 广播配置级变更（与导入同语义）：主窗与悬停面板各自全量失效
    if let Err(e) = app.emit("configuration-imported", 0) {
        eprintln!("清空事件发送失败：{e}");
    }
    res
}

/// 重排校验（纯函数可测）：ids 必须与现有条目集合完全一致且无重复——
/// 拖拽期间的并发增删会让集合失配，此时拒绝落盘，由前端 refetch 恢复。
fn validate_reorder_ids(existing_ids: &[&str], ids: &[String]) -> bool {
    let mut seen = std::collections::HashSet::new();
    ids.iter().all(|id| seen.insert(id.as_str()))
        && seen.len() == existing_ids.len()
        && existing_ids.iter().all(|id| seen.contains(id))
}

/// 按传入 id 顺序原地重排（纯函数可测；调用方已通过校验）。
/// sort_by_key 稳定排序，等价于把每个条目挪到其 id 在 ids 中的位次。
fn reorder_providers_in_place(providers: &mut [ProviderEntry], ids: &[String]) {
    providers.sort_by_key(|p| ids.iter().position(|id| *id == p.id));
}

#[derive(Debug)]
enum ReorderBase {
    /// 新调用方传入起拖时的顺序；其他元数据取最终写盘时的现值。
    Drag(Vec<String>),
    /// 没有起拖基线的旧调用方仍以接单时的完整条目为准。
    AtAdmission(Vec<ProviderEntry>),
}

impl ReorderBase {
    fn matches(&self, providers: &[ProviderEntry]) -> bool {
        match self {
            Self::Drag(ids) => providers.iter().map(|p| &p.id).eq(ids),
            Self::AtAdmission(original) => providers == original,
        }
    }
}

#[derive(Debug)]
pub(crate) struct PendingReorder {
    ids: Vec<String>,
    base: ReorderBase,
    due: tokio::time::Instant,
    saved: tokio::sync::oneshot::Sender<Result<(), String>>,
}

struct ScheduledOrder {
    due: tokio::time::Instant,
    saved: tokio::sync::oneshot::Receiver<Result<(), String>>,
}

fn schedule_order(
    state: &AppState,
    ids: Vec<String>,
    base_ids: Option<Vec<String>>,
) -> Result<ScheduledOrder, String> {
    state.commit_guard.with_config_write(|| {
        let mut pending = state.commit_guard.pending_reorder.lock().unwrap();
        let due = tokio::time::Instant::now() + std::time::Duration::from_millis(300);
        let (tx, saved) = tokio::sync::oneshot::channel();
        if let Some(prev) = pending.as_mut() {
            // 上一拖的乐观序不是磁盘基线：连续拖动共同验第一拖的基线。
            if let Some(base) = base_ids
                && base != prev.ids
            {
                prev.base = ReorderBase::Drag(base);
            }
            prev.ids = ids;
            prev.due = due;
            prev.saved = tx;
        } else {
            let base = match base_ids {
                Some(ids) => ReorderBase::Drag(ids),
                None => ReorderBase::AtAdmission(state.load_config()?.providers),
            };
            *pending = Some(PendingReorder {
                ids,
                base,
                due,
                saved: tx,
            });
        }
        Ok(ScheduledOrder { due, saved })
    })
}

// 调用者持配置写锁或导入/清空的排他屏障。
fn discard_pending_order(state: &AppState) {
    state.commit_guard.pending_reorder.lock().unwrap().take();
}

fn write_order(state: &AppState, mut cfg: AppConfig, ids: &[String]) -> Result<(), String> {
    let existing: Vec<_> = cfg.providers.iter().map(|p| p.id.as_str()).collect();
    if !validate_reorder_ids(&existing, ids) {
        return Err(lang_of(state).err_reorder_mismatch());
    }
    reorder_providers_in_place(&mut cfg.providers, ids);
    cfg.save(&state.paths.config()).map_err(|e| e.to_string())
}

// 即使定时器已到期，导入与显式退出也不能穿过半次写入。
fn drain_order(state: &AppState, force: bool) -> Result<bool, String> {
    // 普通关窗不等导入。检查后释放队列锁，再按配置屏障 → 队列的既有锁序取出。
    if state.commit_guard.pending_reorder.lock().unwrap().is_none() {
        return Ok(false);
    }
    state.commit_guard.with_config_write(|| {
        let order = state
            .commit_guard
            .pending_reorder
            .lock()
            .unwrap()
            .take_if(|o| force || o.due <= tokio::time::Instant::now());
        let Some(order) = order else { return Ok(false) };
        let result = (|| {
            let cfg = state.load_config()?;
            if !order.base.matches(&cfg.providers) {
                return Err(lang_of(state).err_reorder_mismatch());
            }
            write_order(state, cfg, &order.ids)
        })();
        let _ = order.saved.send(result.clone());
        result.map(|()| true)
    })
}

fn notify_reordered(app: &AppHandle) {
    if let Err(e) = app.emit(PROVIDERS_REORDERED_EVENT, ()) {
        log::warn!("Provider 重排事件发送失败：{e}");
    }
}

fn finish_pending_order(app: &AppHandle, state: &AppState, force: bool) {
    match drain_order(state, force) {
        Ok(false) => return,
        Ok(true) => after_state_change(app, state),
        Err(e) => {
            log::warn!("卡片排序未保存：{e}");
            emit_provider_list_changed(app);
            return;
        }
    }
    notify_reordered(app);
}

#[cfg(desktop)]
pub(crate) fn flush_pending_reorder(app: &AppHandle, state: &AppState) {
    finish_pending_order(app, state, true);
}

#[tauri::command]
pub fn schedule_reorder_providers(
    webview: tauri::Webview,
    state: State<'_, AppState>,
    ids: Vec<String>,
    base_ids: Option<Vec<String>>,
    receipt: Option<tauri::ipc::JavaScriptChannelId>,
) -> Result<(), String> {
    let app = webview.app_handle().clone();
    let receipt = receipt.map(|id| id.channel_on(webview));
    // 必须在同步 IPC 栈内入队：紧随这条命令的关窗或退出才能看见待写顺序。
    let ScheduledOrder { due, mut saved } = schedule_order(&state, ids, base_ids)?;
    tauri::async_runtime::spawn(async move {
        let result = tokio::select! {
            result = &mut saved => result, // 已被更新的拖动代替，或已在关窗时排空
            () = tokio::time::sleep_until(due) => {
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    finish_pending_order(&app, &app.state::<AppState>(), false)
                }).await;
                saved.await
            }
        };
        if let Some(receipt) = receipt {
            let _ = receipt.send(matches!(result, Ok(Ok(()))));
        }
    });
    Ok(())
}

/// 按前端给定的完整 id 顺序重排条目（卡片拖拽排序落库）。
/// 顺序影响托盘图标回退（未指定图标时取第一个启用条目）与图标子菜单序，
/// 必须走 after_state_change 重建托盘；各条目数据未变，不动 results/历史。
///
/// 集合校验与读改写都在共享的配置写临界区内，避免并发增删/导入被旧列表盖回。
#[tauri::command]
pub fn reorder_providers(
    app: AppHandle,
    state: State<'_, AppState>,
    ids: Vec<String>,
) -> Result<(), String> {
    state.commit_guard.with_config_write(|| {
        discard_pending_order(&state);
        let cfg = state.load_config()?;
        write_order(&state, cfg, &ids)
    })?;
    after_state_change(&app, &state);
    notify_reordered(&app);
    Ok(())
}

fn native_meta_dtos(cfg: &AppConfig, catalog: &quota_core::Catalog) -> Vec<NativeMetaDto> {
    quota_core::provider::metas()
        .into_iter()
        .map(|m| {
            let pricing = quota_core::pricing::preset_in_catalog(m.id, None, catalog)
                .map(|p| PresetPricingDto::from_preset(&p, catalog));
            // 币种套全量透出（目录化前仅 deepseek 双键；单套平台带单键
            // 同样兼容前端 presetForCurrency 的查找回退链）
            let pricing_by_currency: BTreeMap<String, PresetPricingDto> = catalog
                .providers
                .iter()
                .find(|p| p.native_id == m.id)
                .map(|p| {
                    p.suites
                        .iter()
                        .filter_map(|suite| {
                            quota_core::pricing::preset_in_catalog(
                                m.id,
                                Some(&suite.currency),
                                catalog,
                            )
                            .map(|preset| {
                                (
                                    suite.currency.clone(),
                                    PresetPricingDto::from_preset(&preset, catalog),
                                )
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            NativeMetaDto {
                id: m.id.into(),
                name: m.name.into(),
                supports_plan_variant: quota_core::provider::supports_plan_variant(m.id),
                uses_cli_credentials: quota_core::provider::uses_cli_credentials(m.id),
                uses_api_key2: quota_core::provider::uses_api_key2(m.id),
                console_url: m.console_url.map(str::to_string),
                pricing,
                pricing_by_currency,
                custom_models: cfg.custom_models.get(m.id).cloned().unwrap_or_default(),
            }
        })
        .collect()
}

#[tauri::command]
pub fn list_native_metas(state: State<'_, AppState>) -> Result<Vec<NativeMetaDto>, String> {
    let catalog = state.catalog_effective().catalog;
    state
        .load_config()
        .map(|cfg| native_meta_dtos(&cfg, &catalog))
}

// ---- 定价目录状态与手动更新（T-05） ------------------------------------------

/// 目录状态 DTO（设置页展示：来源/版本/检查时间/错误）。
#[derive(Debug, Clone, Serialize)]
pub struct CatalogStatusDto {
    pub revision: u64,
    /// "bundled" | "cached"
    pub origin: &'static str,
    /// "no_cache" | "corrupted_cache" | "incompatible_cache" | "stale_cache" | null
    pub fallback_reason: Option<&'static str>,
    pub last_attempt_ms: Option<u64>,
    pub last_success_ms: Option<u64>,
    pub last_error: Option<String>,
}

/// 目录更新结果 DTO（result 与 core CatalogUpdateOutcome 同名小写）。
#[derive(Debug, Clone, Serialize)]
pub struct CatalogUpdateResultDto {
    /// "updated" | "unchanged" | "busy" | "failed"
    pub result: &'static str,
    pub revision: Option<u64>,
    pub error: Option<String>,
}

/// 目录更新在途门的 RAII 复位（原子引用，await 安全）。
struct CatalogGateGuard<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for CatalogGateGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// 读取目录状态：内存有效快照 + 磁盘信封同步元数据拼合（零网络）。
#[tauri::command]
pub fn catalog_status(state: State<'_, AppState>) -> CatalogStatusDto {
    let effective = state.catalog_effective();
    let meta = read_catalog_envelope_meta(state.paths.root());
    CatalogStatusDto {
        revision: effective.catalog.revision,
        origin: match effective.origin {
            quota_core::CatalogOrigin::Bundled => "bundled",
            quota_core::CatalogOrigin::Cached => "cached",
        },
        fallback_reason: effective.fallback_reason.as_ref().map(|r| match r {
            quota_core::FallbackReason::NoCache => "no_cache",
            quota_core::FallbackReason::CorruptedCache => "corrupted_cache",
            quota_core::FallbackReason::IncompatibleCache => "incompatible_cache",
            quota_core::FallbackReason::StaleCache => "stale_cache",
        }),
        last_attempt_ms: meta.0,
        last_success_ms: meta.1,
        last_error: meta.2,
    }
}

/// 读磁盘缓存信封的同步元数据（缺失/损坏 → 全空）。
pub(crate) fn read_catalog_envelope_meta(
    data_root: &std::path::Path,
) -> (Option<u64>, Option<u64>, Option<String>) {
    match std::fs::read_to_string(data_root.join(quota_core::CATALOG_CACHE_FILE)) {
        Ok(text) => serde_json::from_str::<quota_core::CatalogCacheEnvelope>(&text)
            .map(|e| (e.last_attempt_ms, e.last_success_ms, e.last_error))
            .unwrap_or((None, None, None)),
        Err(_) => (None, None, None),
    }
}

/// 手动更新目录：显式联网（settings 代理双通道）；成功升级后重载内存
/// 快照、广播目录变更事件并重建托盘定价。失败不清空已展示价格。
#[tauri::command]
pub async fn catalog_update(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<CatalogUpdateResultDto, String> {
    run_catalog_update(&app, &state).await
}

/// 目录更新执行体（手动命令与自动调度共用；T-06 公共化）：
/// 在途门 → settings 代理双通道 → CatalogSync.update → Updated 才
/// 重载快照、广播事件并重建托盘。
pub(crate) async fn run_catalog_update(
    app: &AppHandle,
    state: &AppState,
) -> Result<CatalogUpdateResultDto, String> {
    use std::sync::atomic::Ordering;
    if state.catalog_updating.swap(true, Ordering::AcqRel) {
        return Ok(CatalogUpdateResultDto {
            result: "busy",
            revision: Some(state.catalog_effective().catalog.revision),
            error: None,
        });
    }
    let _gate = CatalogGateGuard(&state.catalog_updating);

    let (proxy_host, proxy_port) = {
        let settings = state.settings.read().unwrap();
        (
            settings.update_proxy_host.clone(),
            settings.update_proxy_port,
        )
    };
    let proxy = quota_core::update::proxy_url_of_host(proxy_host.as_deref(), proxy_port);
    let clients = quota_core::update::build_dual_http_clients(
        std::time::Duration::from_secs(10),
        proxy.as_deref(),
    )
    .map_err(|e| format!("目录更新客户端构造失败：{e}"))?;

    let sync = quota_core::CatalogSync::new(
        state.paths.root().to_path_buf(),
        Box::new(clients.direct.clone()),
        clients
            .proxied
            .clone()
            .map(|c| Box::new(c) as Box<dyn quota_core::http::HttpClient>),
        Box::new(crate::state::now_ms),
    );
    let outcome = sync.update().await;
    let dto = match &outcome {
        quota_core::CatalogUpdateOutcome::Updated { catalog } => CatalogUpdateResultDto {
            result: "updated",
            revision: Some(catalog.revision),
            error: None,
        },
        quota_core::CatalogUpdateOutcome::Unchanged { revision } => CatalogUpdateResultDto {
            result: "unchanged",
            revision: Some(*revision),
            error: None,
        },
        quota_core::CatalogUpdateOutcome::Busy => CatalogUpdateResultDto {
            result: "busy",
            revision: Some(state.catalog_effective().catalog.revision),
            error: None,
        },
        quota_core::CatalogUpdateOutcome::Failed(e) => CatalogUpdateResultDto {
            result: "failed",
            revision: Some(state.catalog_effective().catalog.revision),
            error: Some(e.to_string()),
        },
    };
    // Updated 才重载快照与广播（unchanged/busy/failed 不触发变更信号）
    if matches!(outcome, quota_core::CatalogUpdateOutcome::Updated { .. })
        && state.catalog_reload_if_newer()
    {
        if let Err(e) = app.emit(CATALOG_CHANGED_EVENT, ()) {
            eprintln!("目录变更事件发送失败：{e}");
        }
        after_state_change(app, state);
    }
    Ok(dto)
}

/// 静态校验模板 JSON 文本（结构错误与校验错误统一为字段定位 Dto）。
#[tauri::command]
pub fn validate_template(config_json: String) -> Result<(), TemplateErrorDto> {
    let config: TemplateConfig =
        serde_json::from_str(&config_json).map_err(|e| TemplateErrorDto {
            field: "(json)".into(),
            reason: e.to_string(),
        })?;
    quota_core::template::validate(&config).map_err(|e| match e {
        TemplateError::Validation { field, reason } => TemplateErrorDto { field, reason },
    })
}

/// 模板试查：真实走一次完整查询链路（vault 加密 → 引擎 → HTTP），不落持久状态。
#[tauri::command]
pub async fn test_template(
    state: State<'_, AppState>,
    config_json: String,
    api_key: Option<String>,
    api_key2: Option<String>,
    base_url: Option<String>,
) -> Result<QueryOutcome, String> {
    let lang = lang_of(&state);
    let config: TemplateConfig =
        serde_json::from_str(&config_json).map_err(|e| lang.err_template_json(&e))?;
    let key = match api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(k) => k.to_string(),
        None if template_needs_api_key(&config) => {
            return Ok(QueryOutcome {
                ok: false,
                data: None,
                error: Some(ErrorInfo {
                    kind: "deterministic".into(),
                    message: lang.err_template_needs_key(),
                    detail: None,
                }),
                at: None,
                ..Default::default()
            });
        }
        None => "-".into(),
    };
    // 第二凭据槽：引用 {{apiKey2}} 而未填 → 同款确定性引导（缺省占位 "-"
    // 长度 < 4 不进脱敏收集，与主 key 一致）
    let key2 = match api_key2.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(k) => Some(k.to_string()),
        None if template_needs_api_key2(&config) => {
            return Ok(QueryOutcome {
                ok: false,
                data: None,
                error: Some(ErrorInfo {
                    kind: "deterministic".into(),
                    message: lang.err_template_needs_key2(),
                    detail: None,
                }),
                at: None,
                ..Default::default()
            });
        }
        None => None,
    };

    let mut entry = ProviderEntry {
        id: TEMPLATE_TEST_ID.into(),
        name: "模板试查".into(),
        kind: ProviderKind::Template(Box::new(config)),
        enabled: true,
        api_key_enc: None,
        api_key2_enc: None,
        base_url,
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
    entry
        .set_api_key(&state.vault, &key)
        .map_err(|e| lang.err_encrypt_failed(&e))?;
    if let Some(k2) = key2 {
        entry
            .set_api_key2(&state.vault, &k2)
            .map_err(|e| lang.err_encrypt_failed(&e))?;
    }
    entry.base_url = entry.base_url.filter(|u| !u.trim().is_empty());

    // clone（Arc 浅拷贝）后立即释放读锁，避免 guard 跨 await 破坏 Send
    let engine = state.engine.read().unwrap().clone();
    let outcome = match engine.query(&state.vault, &entry).await {
        Ok(data) => QueryOutcome {
            ok: true,
            data: Some(data),
            error: None,
            at: Some(now_ms()),
            ..Default::default()
        },
        Err(e) => QueryOutcome {
            ok: false,
            data: None,
            error: Some(ErrorInfo::from_query_error(&e)),
            at: None,
            ..Default::default()
        },
    };
    Ok(outcome)
}

/// 脚本试查用临时条目 id（不落盘，仅构造引擎入参）。
const SCRIPT_TEST_ID: &str = "script-test";

/// 静态校验脚本配置 JSON（干跑：假变量替换 + request() 产物形状）。
#[tauri::command]
pub fn validate_script(config_json: String) -> Result<(), TemplateErrorDto> {
    let config: ScriptConfig =
        serde_json::from_str(&config_json).map_err(|e| TemplateErrorDto {
            field: "(json)".into(),
            reason: e.to_string(),
        })?;
    quota_core::script::validate(&config).map_err(|e| TemplateErrorDto {
        field: e.field,
        reason: e.reason,
    })
}

/// 脚本试查：真实走一次完整查询链路（vault 加密 → 沙箱 → 引擎 → HTTP），
/// 不落持久状态。镜像 test_template 的 key 缺省语义。
#[tauri::command]
pub async fn test_script(
    state: State<'_, AppState>,
    config_json: String,
    api_key: Option<String>,
    api_key2: Option<String>,
    base_url: Option<String>,
) -> Result<QueryOutcome, String> {
    let lang = lang_of(&state);
    let config: ScriptConfig =
        serde_json::from_str(&config_json).map_err(|e| lang.err_template_json(&e))?;
    let key = match api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(k) => k.to_string(),
        None if quota_core::script::uses_api_key(&config) => {
            return Ok(QueryOutcome {
                ok: false,
                data: None,
                error: Some(ErrorInfo {
                    kind: "deterministic".into(),
                    message: lang.err_template_needs_key(),
                    detail: None,
                }),
                at: None,
                ..Default::default()
            });
        }
        None => "-".into(),
    };
    let key2 = match api_key2.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(k) => Some(k.to_string()),
        None if quota_core::script::uses_api_key2(&config) => {
            return Ok(QueryOutcome {
                ok: false,
                data: None,
                error: Some(ErrorInfo {
                    kind: "deterministic".into(),
                    message: lang.err_template_needs_key2(),
                    detail: None,
                }),
                at: None,
                ..Default::default()
            });
        }
        None => None,
    };

    let mut entry = ProviderEntry {
        id: SCRIPT_TEST_ID.into(),
        name: "脚本试查".into(),
        kind: ProviderKind::Script(Box::new(config)),
        enabled: true,
        api_key_enc: None,
        api_key2_enc: None,
        base_url,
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
    entry
        .set_api_key(&state.vault, &key)
        .map_err(|e| lang.err_encrypt_failed(&e))?;
    if let Some(k2) = key2 {
        entry
            .set_api_key2(&state.vault, &k2)
            .map_err(|e| lang.err_encrypt_failed(&e))?;
    }
    entry.base_url = entry.base_url.filter(|u| !u.trim().is_empty());

    // clone（Arc 浅拷贝）后立即释放读锁，避免 guard 跨 await 破坏 Send
    let engine = state.engine.read().unwrap().clone();
    let outcome = match engine.query(&state.vault, &entry).await {
        Ok(data) => QueryOutcome {
            ok: true,
            data: Some(data),
            error: None,
            at: Some(now_ms()),
            ..Default::default()
        },
        Err(e) => QueryOutcome {
            ok: false,
            data: None,
            error: Some(ErrorInfo::from_query_error(&e)),
            at: None,
            ..Default::default()
        },
    };
    Ok(outcome)
}

/// 低余额判定（纯函数，T-21 剩余口径）：任一窗口剩余百分比 ≤ 阈值时
/// 返回 `Some(最低达标剩余)`（最紧急窗口），否则 None。百分比语义统一
/// 走 core [`quota_core::remaining_percent`]（`display.ts
/// remainingPercent` 的镜像），禁止局部反向换算。
fn is_ephemeral_identity_row(item: &quota_core::UsageData) -> bool {
    item.ephemeral_identity == Some(true)
}

pub(crate) fn low_balance_breach(
    data: &[quota_core::UsageData],
    threshold_percent: u8,
) -> Option<f64> {
    data.iter()
        .filter(|d| !is_ephemeral_identity_row(d))
        .filter_map(quota_core::remaining_percent)
        .filter(|p| *p <= f64::from(threshold_percent))
        .fold(None::<f64>, |acc, p| Some(acc.map_or(p, |m| m.min(p))))
}

/// 恢复判定（纯函数，#132）：仅 `unit == "%"` 且 `used` 为有限值的窗口
/// 参与（金额或可换算百分比的窗口既不参与也不阻断）；所有相关窗口
/// 剩余百分比均 ≥ 阈值时返回 `Some(最低剩余)`，否则 None。无有效
/// % 窗口返回 None——窗口缺失/数据无效不推断恢复。与
/// [`low_balance_breach`] 的 any-of（含换算）相对，这里是 % 窗口
/// all-of（不含换算），票面口径。剩余换算统一走 core
/// [`quota_core::remaining_percent`]（对 % 窗口即 `100 − used`；
/// spec 禁局部反向换算，T-21 收敛）。
pub(crate) fn balance_recovery_reached(
    data: &[quota_core::UsageData],
    recovery_threshold_percent: u8,
) -> Option<f64> {
    let threshold = f64::from(recovery_threshold_percent);
    let mut min_remaining: Option<f64> = None;
    for remaining in data
        .iter()
        .filter(|d| !is_ephemeral_identity_row(d))
        .filter(|d| d.unit.as_deref() == Some("%"))
        .filter_map(quota_core::remaining_percent)
        .filter(|remaining| remaining.is_finite())
    {
        if remaining < threshold {
            return None;
        }
        min_remaining = Some(min_remaining.map_or(remaining, |m: f64| m.min(remaining)));
    }
    min_remaining
}

/// 条目级提醒裁决（纯函数，#132）：低额度与恢复共用一个状态机——
/// 条目登记（低额度已通知）为唯一状态位，恢复是「登记态 + 回落到
/// 恢复线以上」的清除方式之一。合法阈值组合下 breach 与 reached
/// 互斥（见 `settings::threshold_combination_valid`）；两者并集为空
/// 数据（breach=None 且 reached=None，如纯金额条目回落）时沿用既有
/// Reset 语义（清登记不广播）。磁盘手改非法组合使两者并存时 breach
/// 分支优先（低额度语义优先，不做双重广播）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum BalanceAlertAction {
    /// 首次低额度达标（剩余 ≤ 阈值）：广播 low-balance + 按平台补发
    /// 系统通知 + 登记。
    LowNotify { remaining_percent: f64 },
    /// 持续低额度、持续高额度或无登记无变化：不打扰。
    Silent,
    /// 曾低额度现回升但未达恢复线（或数据不足）：清除登记，不广播。
    LowReset,
    /// 先前低额度且所有 % 窗口剩余达恢复阈值：广播恢复事件 + 清除
    /// 登记（再入低额度后可重新触发）。
    Recovered { remaining_percent: f64 },
}

pub(crate) fn balance_alert_edge(
    previously_low: bool,
    breach: Option<f64>,
    reached: Option<f64>,
) -> BalanceAlertAction {
    if let Some(remaining_percent) = breach {
        if previously_low {
            return BalanceAlertAction::Silent;
        }
        return BalanceAlertAction::LowNotify { remaining_percent };
    }
    match (previously_low, reached) {
        (true, Some(remaining_percent)) => BalanceAlertAction::Recovered { remaining_percent },
        (true, None) => BalanceAlertAction::LowReset,
        (false, _) => BalanceAlertAction::Silent,
    }
}

fn has_incomplete_flag(new_data: &[quota_core::UsageData]) -> bool {
    new_data.iter().any(|d| {
        d.extra
            .as_ref()
            .and_then(|e| e.get("incomplete"))
            .and_then(serde_json::Value::as_bool)
            == Some(true)
    })
}

fn collect_disabled_from_data(
    data: &[quota_core::UsageData],
) -> (
    std::collections::HashSet<String>,
    std::collections::HashSet<String>,
) {
    let mut pools = std::collections::HashSet::new();
    let mut keys = std::collections::HashSet::new();
    for d in data {
        let Some(obj) = d.extra.as_ref().and_then(|e| e.as_object()) else {
            continue;
        };
        if let Some(arr) = obj.get("disabled_pool_ids").and_then(|v| v.as_array()) {
            for p in arr.iter().filter_map(|v| v.as_str()) {
                let trimmed = p.trim();
                if !trimmed.is_empty() {
                    pools.insert(trimmed.to_string());
                }
            }
        }
        if let Some(arr) = obj.get("disabled_window_keys").and_then(|v| v.as_array()) {
            for k in arr.iter().filter_map(|v| v.as_str()) {
                let trimmed = k.trim();
                if !trimmed.is_empty() {
                    keys.insert(trimmed.to_string());
                }
            }
        }
    }
    (pools, keys)
}

fn is_disabled_window_key(
    key: &str,
    disabled_pools: &std::collections::HashSet<String>,
    disabled_keys: &std::collections::HashSet<String>,
) -> bool {
    if disabled_keys.contains(key) {
        return true;
    }
    key.strip_prefix("Antigravity::")
        .and_then(|rest| rest.rsplit_once("::").map(|(pool_id, _)| pool_id))
        .is_some_and(|pool_id| disabled_pools.contains(pool_id))
}

fn has_missing_tracked_windows(
    tracked_windows: &std::collections::BTreeSet<String>,
    prev_data: Option<&[quota_core::UsageData]>,
    new_data: &[quota_core::UsageData],
    recovery_threshold_percent: u8,
    disabled_pools: &std::collections::HashSet<String>,
    disabled_keys: &std::collections::HashSet<String>,
) -> bool {
    let present_keys: std::collections::BTreeSet<String> = new_data
        .iter()
        .enumerate()
        .filter(|(_, d)| {
            !is_ephemeral_identity_row(d)
                && d.is_valid != Some(false)
                && quota_core::remaining_percent(d).is_some_and(f64::is_finite)
        })
        .map(|(ord, d)| quota_core::window_key(d, ord))
        .collect();
    if tracked_windows.iter().any(|k| !present_keys.contains(k)) {
        return true;
    }
    // 兼容仅传入 prev_data、尚未持久化 tracked_windows 的纯调用方
    if tracked_windows.is_empty()
        && let Some(prev) = prev_data
    {
        let rec_thr = f64::from(recovery_threshold_percent);
        for (ord, old) in prev.iter().enumerate() {
            let was_below_recovery = !is_ephemeral_identity_row(old)
                && old.is_valid != Some(false)
                && quota_core::remaining_percent(old)
                    .is_some_and(|pct| pct.is_finite() && pct < rec_thr);
            let old_key = quota_core::window_key(old, ord);
            if was_below_recovery
                && !is_disabled_window_key(&old_key, disabled_pools, disabled_keys)
                && !present_keys.contains(&old_key)
            {
                return true;
            }
        }
    }
    false
}

/// 基于持久化窗口键集合的恢复/低额度边沿裁决：
/// - 每当存在低额度达标或处于低额度跟踪周期时，维护当前尚未观测到完整恢复的窗口键集合；
/// - 某扇窗口必须真实出现在本轮非残缺结果中且剩余百分比 `>= recovery_threshold` 才会移出跟踪集；
/// - 若上轮被跟踪窗口在本轮确认被上游显式停用（`disabled_pool_ids` / `disabled_window_keys`），
///   可解除该窗口的跟踪以免条目永久锁死已告警态，但仅靠停用解除跟踪时退回 `LowReset` 而不发虚假恢复通知；
/// - 只要仍有未停用且未恢复窗口在本轮结果中缺失，即便连续多轮缺窗或跨重启，也保持 `Silent` 不误报恢复。
pub(crate) fn resolve_balance_alert_with_tracked(
    previously_low: bool,
    tracked_windows: &std::collections::BTreeSet<String>,
    prev_data: Option<&[quota_core::UsageData]>,
    new_data: &[quota_core::UsageData],
    low_threshold_percent: u8,
    recovery_threshold_percent: u8,
    kind: &ProviderKind,
) -> (BalanceAlertAction, std::collections::BTreeSet<String>) {
    // 窗口状态由预置采集器给出，不把脚本的同名元数据当成告警指令。
    let antigravity =
        matches!(kind, ProviderKind::Native { provider } if provider == "antigravity");
    let incomplete = antigravity && has_incomplete_flag(new_data);
    let low_thr = f64::from(low_threshold_percent);
    let rec_thr = f64::from(recovery_threshold_percent);
    let (disabled_pools, disabled_keys) = if antigravity {
        collect_disabled_from_data(new_data)
    } else {
        Default::default()
    };
    let mut next_tracked = tracked_windows.clone();

    let mut disabled_cleared_any = false;
    if (previously_low || low_balance_breach(new_data, low_threshold_percent).is_some())
        && next_tracked.is_empty()
        && let Some(prev) = prev_data
    {
        for (ord, old) in prev.iter().enumerate() {
            if !is_ephemeral_identity_row(old)
                && old.is_valid != Some(false)
                && quota_core::remaining_percent(old)
                    .is_some_and(|pct| pct.is_finite() && pct < rec_thr)
            {
                let old_key = quota_core::window_key(old, ord);
                if is_disabled_window_key(&old_key, &disabled_pools, &disabled_keys) {
                    disabled_cleared_any = true;
                } else {
                    next_tracked.insert(old_key);
                }
            }
        }
    }

    next_tracked.retain(|k| {
        let disabled = is_disabled_window_key(k, &disabled_pools, &disabled_keys);
        if disabled {
            disabled_cleared_any = true;
        }
        !disabled
    });

    let mut active_tracked_recovered = false;
    for (ord, d) in new_data.iter().enumerate() {
        if is_ephemeral_identity_row(d) || d.is_valid == Some(false) {
            continue;
        }
        let Some(pct) = quota_core::remaining_percent(d).filter(|p| p.is_finite()) else {
            continue;
        };
        let key = quota_core::window_key(d, ord);
        if !incomplete && pct >= rec_thr {
            if next_tracked.remove(&key) {
                active_tracked_recovered = true;
            }
        } else if pct <= low_thr || (previously_low && pct < rec_thr) {
            next_tracked.insert(key);
        }
    }

    let breach = low_balance_breach(new_data, low_threshold_percent);
    if breach.is_some() {
        return (
            balance_alert_edge(previously_low, breach, None),
            next_tracked,
        );
    }
    if previously_low
        && disabled_cleared_any
        && next_tracked.is_empty()
        && !active_tracked_recovered
    {
        // 所有受跟踪低额窗口均已因显式停用移出（即便同轮伴随残缺数据或全停用无活跃行），立即静默复位避免下轮误报恢复（#9）
        return (
            BalanceAlertAction::LowReset,
            std::collections::BTreeSet::new(),
        );
    }
    if previously_low
        && (incomplete
            || has_missing_tracked_windows(
                &next_tracked,
                prev_data,
                new_data,
                recovery_threshold_percent,
                &disabled_pools,
                &disabled_keys,
            ))
    {
        return (BalanceAlertAction::Silent, next_tracked);
    }
    let reached = balance_recovery_reached(new_data, recovery_threshold_percent);
    let mut action = balance_alert_edge(previously_low, None, reached);
    if matches!(action, BalanceAlertAction::Recovered { .. })
        && disabled_cleared_any
        && !active_tracked_recovered
    {
        // 受跟踪的低额窗口是因明确停用而非恢复达到阈值移出跟踪：静默复位告警态，不触发恢复通知（#9）
        action = BalanceAlertAction::LowReset;
    }
    if matches!(
        action,
        BalanceAlertAction::Recovered { .. } | BalanceAlertAction::LowReset
    ) {
        next_tracked.clear();
    }
    (action, next_tracked)
}

/// 综合部分缺失防线与边沿状态机：部分结果上仍先检查是否有窗口触发新低额度；
/// 否则当先前低额度窗口缺失或数据不完整时保持 `Silent`，防止误报已恢复。
#[cfg(test)]
pub(crate) fn resolve_balance_alert_action(
    previously_low: bool,
    prev_data: Option<&[quota_core::UsageData]>,
    new_data: &[quota_core::UsageData],
    low_threshold_percent: u8,
    recovery_threshold_percent: u8,
) -> BalanceAlertAction {
    let empty_tracked = std::collections::BTreeSet::new();
    resolve_balance_alert_with_tracked(
        previously_low,
        &empty_tracked,
        prev_data,
        new_data,
        low_threshold_percent,
        recovery_threshold_percent,
        &ProviderKind::Native {
            provider: "antigravity".into(),
        },
    )
    .0
}

/// 进程内共享锁裁决与跟踪窗口集合更新。
pub(crate) fn evaluate_and_record_balance_alert(
    entry: &ProviderEntry,
    prev_data: Option<&[quota_core::UsageData]>,
    new_data: &[quota_core::UsageData],
    low_threshold_percent: u8,
    recovery_threshold_percent: u8,
) -> (BalanceAlertAction, std::collections::BTreeSet<String>, bool) {
    let id = entry.id.as_str();
    let mut notified = crate::state::LOW_BALANCE_NOTIFIED.lock().unwrap();
    let mut windows_map = crate::state::LOW_BALANCE_WINDOWS.lock().unwrap();
    let previously_low = notified.contains(id);
    let prev_tracked = windows_map.get(id).cloned().unwrap_or_default();
    let (action, next_tracked) = resolve_balance_alert_with_tracked(
        previously_low,
        &prev_tracked,
        prev_data,
        new_data,
        low_threshold_percent,
        recovery_threshold_percent,
        &entry.kind,
    );
    match action {
        BalanceAlertAction::LowNotify { .. } => {
            notified.insert(id.to_string());
        }
        BalanceAlertAction::Recovered { .. } | BalanceAlertAction::LowReset => {
            notified.remove(id);
        }
        BalanceAlertAction::Silent => {}
    }
    let windows_changed = next_tracked != prev_tracked;
    if next_tracked.is_empty() {
        windows_map.remove(id);
    } else {
        windows_map.insert(id.to_string(), next_tracked.clone());
    }
    (action, next_tracked, windows_changed)
}

/// 在单一 `alert_state::transact` 边界内串行执行边沿裁决与 `alert_state.json` 读写合并（#9），
/// 防止多条目并发刷新、Silent 窗口变更及消息读取之间互相覆盖。
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_and_commit_balance_alert(
    alert_state_path: &std::path::Path,
    log_source: &str,
    entry: &ProviderEntry,
    recovery_meta: Option<(&str, u64)>,
    prev_data: Option<&[quota_core::UsageData]>,
    new_data: &[quota_core::UsageData],
    low_threshold_percent: u8,
    recovery_threshold_percent: u8,
) -> BalanceAlertAction {
    let id = entry.id.as_str();
    crate::alert_state::transact(|tx| {
        let (action, tracked_windows, windows_changed) = evaluate_and_record_balance_alert(
            entry,
            prev_data,
            new_data,
            low_threshold_percent,
            recovery_threshold_percent,
        );
        match &action {
            BalanceAlertAction::LowNotify { .. } => {
                tx.commit_alert_edge_with_windows_quietly(
                    alert_state_path,
                    log_source,
                    &[id],
                    &[],
                    Some((id, &tracked_windows)),
                    None,
                );
            }
            BalanceAlertAction::Recovered { remaining_percent } => {
                let notice = recovery_meta.map(|(name, at)| crate::alert_state::RecoveryNotice {
                    provider_id: id.to_string(),
                    name: name.to_string(),
                    remaining_percent: *remaining_percent,
                    at,
                });
                tx.commit_alert_edge_with_windows_quietly(
                    alert_state_path,
                    log_source,
                    &[],
                    &[id],
                    None,
                    notice,
                );
            }
            BalanceAlertAction::LowReset => {
                tx.commit_alert_edge_with_windows_quietly(
                    alert_state_path,
                    log_source,
                    &[],
                    &[id],
                    None,
                    None,
                );
            }
            BalanceAlertAction::Silent => {
                if windows_changed {
                    tx.commit_alert_edge_with_windows_quietly(
                        alert_state_path,
                        log_source,
                        &[],
                        &[],
                        Some((id, &tracked_windows)),
                        None,
                    );
                }
            }
        }
        action
    })
}

/// 更新本条目尚待送达的余额边沿。无边沿的较新采样不能把已有待发消息吞掉。
pub(crate) fn remember_balance_alert(
    guard: &DataDirCommitGuard,
    entry: &ProviderEntry,
    ticket: QueryTicket,
    action: BalanceAlertAction,
    at: u64,
) -> bool {
    let id = entry.id.as_str();
    let (kind, remaining_percent) = match action {
        BalanceAlertAction::LowNotify { remaining_percent } => {
            (BalanceNoticeKind::LowBalance, remaining_percent)
        }
        BalanceAlertAction::Recovered { remaining_percent } => {
            (BalanceNoticeKind::BalanceRecovered, remaining_percent)
        }
        BalanceAlertAction::LowReset => {
            guard.tracker.replace_pending_alert(id, None);
            return false;
        }
        BalanceAlertAction::Silent => return false,
    };
    guard.tracker.replace_pending_alert(
        id,
        Some(PendingBalanceAlert {
            source: std::sync::Arc::new(source_fingerprint(entry)),
            ticket,
            kind,
            remaining_percent,
            at,
            system_delivered: false,
        }),
    );
    true
}

fn pending_balance_notice(entry: &ProviderEntry, alert: &PendingBalanceAlert) -> BalanceNotice {
    BalanceNotice {
        kind: alert.kind,
        provider_id: entry.id.clone(),
        name: entry.name.clone(),
        remaining_percent: alert.remaining_percent,
        at: alert.at,
        seq: Some(alert.ticket.seq),
    }
}

pub(crate) enum BalanceDelivery {
    NotDelivered,
    MessageCenter,
    SystemNotification { handoff_to_message_center: bool },
}

/// 验票与同步送达在同一个提交临界区：配置写入/导入或回前台移交要么先完成，
/// 要么等送达先完成。适配器不可排队后才调用系统，也不可重入本守卫。
pub(crate) fn deliver_pending_balance_alert(
    guard: &DataDirCommitGuard,
    paths: &DataPaths,
    id: &str,
    ticket: QueryTicket,
    deliver: impl FnOnce(&BalanceNotice) -> BalanceDelivery,
) -> bool {
    let _barrier = guard.barrier.read().unwrap_or_else(|p| p.into_inner());
    let entry_lock = guard.tracker.entry_lock(id);
    let _entry = entry_lock.lock().unwrap_or_else(|p| p.into_inner());
    let Some(pending) = guard.tracker.pending_alert(id, ticket) else {
        return false;
    };
    if pending.system_delivered {
        return false;
    }
    let Ok(cfg) = AppConfig::load(&paths.config()) else {
        return false;
    };
    let Some(entry) = cfg.providers.iter().find(|p| p.id == id && p.enabled) else {
        return false;
    };
    if *pending.source != source_fingerprint(entry) {
        if !pending.source.same_account(entry) {
            guard.tracker.replace_pending_alert(id, None);
            clear_balance_alerts_for_entries(&paths.alert_state(), &[id]);
        }
        return false;
    }
    if pending.kind == BalanceNoticeKind::BalanceRecovered
        && crate::state::now_ms().saturating_sub(pending.at)
            >= crate::message_center::RECOVERED_TTL_MS
    {
        guard.tracker.replace_pending_alert(id, None);
        crate::alert_state::discard_pending_recovery(&paths.alert_state(), id, pending.at);
        return false;
    }
    match deliver(&pending_balance_notice(entry, &pending)) {
        BalanceDelivery::NotDelivered => false,
        BalanceDelivery::SystemNotification {
            handoff_to_message_center,
        } if handoff_to_message_center || pending.kind == BalanceNoticeKind::BalanceRecovered => {
            // 系统通知不替代消息中心里的恢复卡片，也不替代前台查询产生的消息。
            // 保留原序号替换旧状态，同时避免重发系统通知。
            guard.tracker.replace_pending_alert(
                id,
                Some(PendingBalanceAlert {
                    system_delivered: true,
                    ..pending
                }),
            );
            true
        }
        BalanceDelivery::MessageCenter | BalanceDelivery::SystemNotification { .. } => {
            guard.tracker.replace_pending_alert(id, None);
            true
        }
    }
}

/// 必须持目录写屏障：前台移交与实际送达互斥。已系统送达的恢复消息仍按 #132
/// 进入消息中心：优先保留进程内票据，仅跨进程时回退盘上记录。
pub(crate) fn take_balance_alerts_locked(
    guard: &DataDirCommitGuard,
    paths: &DataPaths,
) -> Vec<BalanceNotice> {
    let Ok(cfg) = AppConfig::load(&paths.config()) else {
        return Vec::new();
    };
    let mut notices: BTreeMap<_, _> =
        crate::alert_state::take_pending_recovery(&paths.alert_state())
            .into_iter()
            .filter(|notice| {
                cfg.providers
                    .iter()
                    .any(|p| p.id == notice.provider_id && p.enabled)
            })
            .map(|n| {
                (
                    n.provider_id.clone(),
                    BalanceNotice {
                        kind: BalanceNoticeKind::BalanceRecovered,
                        provider_id: n.provider_id,
                        name: n.name,
                        remaining_percent: n.remaining_percent,
                        at: n.at,
                        seq: None,
                    },
                )
            })
            .collect();
    for (id, pending) in guard.tracker.take_pending_alerts() {
        if let Some(entry) = cfg.providers.iter().find(|p| p.id == id && p.enabled) {
            if *pending.source == source_fingerprint(entry) {
                notices.insert(id, pending_balance_notice(entry, &pending));
            } else {
                notices.remove(&id); // 同一次恢复可能还有无票据的磁盘副本
            }
        }
    }
    let mut notices: Vec<_> = notices.into_values().collect();
    // 老进程落盘恢复先按时刻；本进程边沿只按单调票据，不受系统时钟回拨影响。
    notices.sort_by_key(|notice| (notice.seq, notice.seq.is_none().then_some(notice.at)));
    notices
}

#[cfg(not(target_os = "ios"))]
pub(crate) fn balance_notification_text(notice: &BalanceNotice, lang: Lang) -> (String, String) {
    let remaining = notice.remaining_percent.round() as u32;
    match notice.kind {
        BalanceNoticeKind::LowBalance => (
            lang.low_balance_notify_title(),
            lang.low_balance_notify_body(&notice.name, remaining),
        ),
        BalanceNoticeKind::BalanceRecovered => (
            lang.balance_recovered_notify_title(),
            lang.balance_recovered_notify_body(&notice.name, remaining),
        ),
    }
}

/// 配置写入保留下来的边沿可能已换发票据。离开配置锁再派发，沿用逐条验票与一次送达。
pub(crate) fn redispatch_pending_alerts(app: &AppHandle, state: &AppState, id: Option<&str>) {
    for (id, ticket) in state.commit_guard.tracker.pending_deliveries(id) {
        dispatch_foreground_balance_alert(app, &id, ticket);
    }
}

fn dispatch_foreground_balance_alert(app: &AppHandle, id: &str, ticket: QueryTicket) {
    // 先入主线程再上提交锁：桌面查询窗口可见性不能一边持条目锁、一边等待主线程；
    // Android 系统通知经同步 JNI sink，不走等待 UI 线程的插件调用。
    let handle = app.clone();
    let id = id.to_string();
    if let Err(e) = app.run_on_main_thread(move || {
        let state = handle.state::<AppState>();
        deliver_pending_balance_alert(&state.commit_guard, &state.paths, &id, ticket, |notice| {
            #[cfg(target_os = "android")]
            if !crate::state::APP_FOREGROUND.load(std::sync::atomic::Ordering::Relaxed) {
                let enabled = state.settings.read().unwrap().notifications_enabled;
                let (title, body) = balance_notification_text(notice, lang_of(&state));
                return if enabled
                    && crate::notification_android::post_balance_notification(&title, &body)
                {
                    BalanceDelivery::SystemNotification {
                        handoff_to_message_center: true,
                    }
                } else {
                    BalanceDelivery::NotDelivered
                };
            }
            let event = match notice.kind {
                BalanceNoticeKind::LowBalance => "low-balance",
                BalanceNoticeKind::BalanceRecovered => "balance-recovered",
            };
            #[cfg(desktop)]
            {
                crate::message_center::record_balance(&handle, &state, notice);
                let _ = handle.emit(event, notice);
                let (title, body) = balance_notification_text(notice, lang_of(&state));
                crate::update_ctl::notify_desktop(&handle, &state, &title, &body);
                BalanceDelivery::MessageCenter
            }
            #[cfg(mobile)]
            {
                if handle.emit(event, notice).is_ok() {
                    BalanceDelivery::MessageCenter
                } else {
                    BalanceDelivery::NotDelivered
                }
            }
        });
    }) {
        log::warn!("额度消息派发失败：{e}");
    }
}

// 告警按账户保留；调度和查询提交还须区分启停与路由。计价模型仅用于展示。
// 按字段精确比较（含完整模板/脚本），不依赖哈希或展示元数据，不写日志。
#[derive(PartialEq, Serialize)]
struct AccountSource {
    kind: ProviderKind,
    plan: PlanVariant,
    prefer_cli: bool,
    base_url: Option<String>,
    key: Option<String>,
    key2: Option<String>,
}

fn account_source(p: &ProviderEntry) -> AccountSource {
    AccountSource {
        kind: p.kind.clone(),
        plan: p.plan_variant,
        prefer_cli: p.prefer_antigravity_cli
            && matches!(&p.kind, ProviderKind::Native { provider } if provider == "antigravity"),
        base_url: p.base_url.clone(),
        key: p.api_key_enc.clone(),
        key2: p.api_key2_enc.clone(),
    }
}

pub(crate) fn query_source_changed(old: &ProviderEntry, new: &ProviderEntry) -> bool {
    account_source(old) != account_source(new)
}

#[derive(PartialEq, Serialize)]
pub(crate) struct SourceFingerprint {
    account: AccountSource,
    enabled: bool,
    use_proxy: bool,
}

// EntryState 可用于调试，但指纹中的密文字段、模板及脚本不能出现在调试输出。
impl std::fmt::Debug for SourceFingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SourceFingerprint")
    }
}

impl SourceFingerprint {
    pub(crate) fn digest(&self) -> String {
        // 模板可能包含 JSON 对象；规范键序避免同源跨进程误判。中间值不输出。
        let mut value = serde_json::to_value(self).expect("查询源由 JSON 配置构成");
        value.sort_all_objects();
        crate::snapshot::sha256_hex(value.to_string().as_bytes())
    }

    pub(crate) fn same_account(&self, entry: &ProviderEntry) -> bool {
        self.account == account_source(entry)
    }
}

pub(crate) fn source_fingerprint(p: &ProviderEntry) -> SourceFingerprint {
    SourceFingerprint {
        account: account_source(p),
        enabled: p.enabled,
        use_proxy: p.use_proxy,
    }
}

fn query_source_live(state: &AppState, entry: &ProviderEntry) -> bool {
    state.load_config().is_ok_and(|cfg| {
        cfg.providers
            .iter()
            .find(|p| p.id == entry.id)
            .is_some_and(|p| p.enabled && source_fingerprint(p) == source_fingerprint(entry))
    })
}

/// 清理指定条目在内存与 `alert_state.json` 上的低额登记与跟踪窗口集合（同一事务串行）。
pub(crate) fn clear_balance_alerts_for_entries(alert_state_path: &std::path::Path, ids: &[&str]) {
    if ids.is_empty() {
        return;
    }
    crate::alert_state::transact(|tx| {
        {
            let mut notified = crate::state::LOW_BALANCE_NOTIFIED.lock().unwrap();
            let mut windows = crate::state::LOW_BALANCE_WINDOWS.lock().unwrap();
            for id in ids {
                notified.remove(*id);
                windows.remove(*id);
            }
        }
        tx.clear_provider_entries_quietly(alert_state_path, "", ids);
    });
}

/// 清空全部条目的内存与磁盘提醒登记（全库变更路径按编译模式区分测试并发隔离）。
pub(crate) fn clear_all_balance_alerts_scoped(
    alert_state_path: &std::path::Path,
    scoped_ids: &[String],
) -> std::io::Result<()> {
    crate::alert_state::transact(|tx| {
        #[cfg(not(test))]
        {
            let _ = scoped_ids;
            crate::state::LOW_BALANCE_NOTIFIED.lock().unwrap().clear();
            crate::state::LOW_BALANCE_WINDOWS.lock().unwrap().clear();
        }
        #[cfg(test)]
        {
            let disk = crate::alert_state::AlertState::load(alert_state_path);
            let mut to_remove: std::collections::HashSet<&str> =
                scoped_ids.iter().map(String::as_str).collect();
            for id in &disk.low_balance {
                to_remove.insert(id.as_str());
            }
            for id in disk.low_windows.keys() {
                to_remove.insert(id.as_str());
            }
            for id in disk.pending_recovery.keys() {
                to_remove.insert(id.as_str());
            }
            {
                let mut notified = crate::state::LOW_BALANCE_NOTIFIED.lock().unwrap();
                let mut windows = crate::state::LOW_BALANCE_WINDOWS.lock().unwrap();
                for id in &to_remove {
                    notified.remove(*id);
                    windows.remove(*id);
                }
            }
        }
        tx.clear_all_entries(alert_state_path)
    })
}

/// 在全库读屏障与条目 `entry_lock` 临界区内按票据校验配置版本与采样序数，原子执行「结果表 + 历史 + 告警边沿」提交（M7）。
pub(crate) fn commit_refetch_result_with_live_check<F>(
    state: &AppState,
    entry: &ProviderEntry,
    result: Result<Vec<quota_core::UsageData>, quota_core::QueryError>,
    ticket: QueryTicket,
    still_live_fn: F,
) -> Result<(QueryOutcome, Option<BalanceAlertAction>), String>
where
    F: FnOnce() -> bool,
{
    commit_refetch_result_with_hook(state, entry, result, ticket, still_live_fn, || {})
}

pub(crate) fn commit_refetch_result_with_hook<F, H>(
    state: &AppState,
    entry: &ProviderEntry,
    result: Result<Vec<quota_core::UsageData>, quota_core::QueryError>,
    ticket: QueryTicket,
    still_live_fn: F,
    after_ticket_hook: H,
) -> Result<(QueryOutcome, Option<BalanceAlertAction>), String>
where
    F: FnOnce() -> bool,
    H: FnOnce(),
{
    let id = entry.id.as_str();
    let _barrier = state
        .commit_guard
        .barrier
        .read()
        .unwrap_or_else(|p| p.into_inner());
    let entry_lock = state.commit_guard.tracker.entry_lock(id);
    let _entry_guard = entry_lock.lock().unwrap_or_else(|p| p.into_inner());
    if !still_live_fn() {
        return Err(format!("条目已删除、禁用或更换查询源，查询结果丢弃：{id}"));
    }
    if !state
        .commit_guard
        .tracker
        .accept_and_commit(id, ticket, CommitTarget::VisibleResult)
    {
        return Err(format!("查询结果已过期（配置已变更或被新采样超越）：{id}"));
    }
    after_ticket_hook();
    let (outcome, prev_data) = {
        let mut results = state.results.write().unwrap();
        let source = std::sync::Arc::new(source_fingerprint(entry));
        if results
            .get(id)
            .and_then(|st| st.source.as_ref())
            .is_some_and(|old| old != &source)
        {
            results.remove(id);
        }
        let prev_data = results.get(id).and_then(|st| st.data.clone());
        match result {
            Ok(data) => {
                let sample = EntryState {
                    source_hash: Some(source.digest()),
                    source: Some(source),
                    ..EntryState::from_sample(data, now_ms(), Some(&entry.kind))
                };
                let outcome = sample.outcome();
                results.insert(id.to_string(), sample);
                (outcome, prev_data)
            }
            Err(e) => {
                let st = results.entry(id.to_string()).or_default();
                st.source = Some(source);
                st.error = Some(ErrorInfo::from_query_error(&e));
                (st.outcome(), prev_data)
            }
        }
    };
    if outcome.ok
        && let (Some(data), Some(at)) = (outcome.data.as_ref(), outcome.at)
        && state
            .commit_guard
            .tracker
            .accept_and_commit(id, ticket, CommitTarget::History)
        && let Err(e) = state.history.lock().unwrap().record(id, data, at)
    {
        log::warn!("历史记录写入失败：{e}");
    }
    let action = if outcome.ok
        && let Some(data) = outcome.data.as_ref()
        && state
            .commit_guard
            .tracker
            .accept_and_commit(id, ticket, CommitTarget::Alert)
    {
        let (low_threshold, recovery_threshold) = {
            let s = state.settings.read().unwrap();
            (
                s.low_balance_remaining_percent,
                s.balance_recovery_threshold_percent,
            )
        };
        let action = evaluate_and_commit_balance_alert(
            &state.paths.alert_state(),
            "",
            entry,
            None,
            prev_data.as_deref(),
            data,
            low_threshold,
            recovery_threshold,
        );
        if let Some(at) = outcome.at {
            remember_balance_alert(&state.commit_guard, entry, ticket, action, at);
        }
        Some(action)
    } else {
        None
    };
    Ok((outcome, action))
}

/// 查询单条目并落入共享结果表：成功更新结果与快照并重建托盘；失败按
/// 双轨分类透出，结果表保留最后一次成功数据（keep-last-good 数据源）。
/// 完成后广播 provider-state-changed（悬停面板等只读视图回流）。
pub(crate) async fn refetch_and_store(app: &AppHandle, id: String) -> Result<QueryOutcome, String> {
    refetch_for_source(app, id, None).await
}

pub(crate) async fn refetch_for_source(
    app: &AppHandle,
    id: String,
    expected: Option<&SourceFingerprint>,
) -> Result<QueryOutcome, String> {
    let state = app.state::<AppState>();
    let lang = lang_of(&state);
    #[cfg(desktop)]
    let mut manual_plan = None;
    let (entry, ticket, retired) = prepare_refetch(&state, &id, expected, |_entry| {
        #[cfg(desktop)]
        {
            crate::poll_sched::adopt_manual(app, &state, _entry);
            manual_plan = state.poll_scheduler.completion(&id);
        }
    })?;
    if retired {
        crate::message_center::changed(app);
        after_state_change(app, &state);
        let _ = app.emit("provider-state-changed", &id);
    }
    #[cfg(desktop)]
    let _activity = state.querying.enter(&id, |id, querying| {
        let _ = app.emit(
            "provider-querying-changed",
            serde_json::json!({ "id": id, "querying": querying }),
        );
    });

    if let ProviderKind::Native { provider } = &entry.kind
        && mobile_cli_provider_blocked(std::env::consts::OS, provider)
    {
        let info = ErrorInfo {
            kind: "deterministic".into(),
            message: lang.err_mobile_provider_credentials(provider),
            detail: None,
        };
        let _barrier = state
            .commit_guard
            .barrier
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let entry_lock = state.commit_guard.tracker.entry_lock(&id);
        let outcome = {
            let _entry_guard = entry_lock.lock().unwrap_or_else(|p| p.into_inner());
            if !query_source_live(&state, &entry)
                || !state.commit_guard.tracker.accept_and_commit(
                    &id,
                    ticket,
                    CommitTarget::VisibleResult,
                )
            {
                return Err(format!("查询结果已过期（配置已变更或被新采样超越）：{id}"));
            }
            let mut results = state.results.write().unwrap();
            let stored = results.entry(id.clone()).or_default();
            stored.source = Some(std::sync::Arc::new(source_fingerprint(&entry)));
            stored.error = Some(info);
            stored.outcome()
        };
        after_state_change(app, &state);
        let _ = app.emit("provider-state-changed", &id);
        return Ok(outcome);
    }

    // 代理端口对账自愈：条目开代理而运行态端口丢失（启动加载抖动回退
    // 默认值等）时从磁盘恢复，避免"未配置代理端口"引导错误假阳性。
    // 正常态（内存有端口）仅一次读锁即返回，无磁盘开销。
    if entry.use_proxy {
        crate::state::reconcile_proxy_from_disk(&state);
    }

    let result = query_and_commit(&state, &entry, ticket).await;
    #[cfg(desktop)]
    if let Some(plan) = manual_plan {
        plan.finish();
    }
    // 各触发者都要完成自己的调度回执；一份已提交的采样只需一次落盘、托盘重建与广播。
    // 失败也有状态要发布，不能用是否有提醒动作判断。
    let (outcome, publication) = result?;
    let QueryPublication::Publish(maybe_action) = publication else {
        return Ok(outcome);
    };
    #[cfg(desktop)]
    if outcome.ok {
        // 原生、模板、脚本共享同一条成功提交链；同步只读取已通过来源校验的额度投影。
        state.webdav.changed.notify_one();
        crate::message_center::prune(app, &state);
    }

    if matches!(
        maybe_action,
        Some(BalanceAlertAction::LowNotify { .. } | BalanceAlertAction::Recovered { .. })
    ) {
        dispatch_foreground_balance_alert(app, &id, ticket);
    }
    after_state_change(app, &state);
    let _ = app.emit("provider-state-changed", &id);
    Ok(outcome)
}

/// 在配置屏障内核对身份、退役旧状态，再为当前源领票。网络 I/O 不持锁。
fn prepare_refetch(
    state: &AppState,
    id: &str,
    expected: Option<&SourceFingerprint>,
    adopt_manual: impl FnOnce(&ProviderEntry),
) -> Result<(ProviderEntry, QueryTicket, bool), String> {
    state.commit_guard.with_config_write(|| {
        let cfg = state.load_config()?;
        let entry = cfg
            .providers
            .into_iter()
            .find(|p| p.id == id && p.enabled)
            .ok_or_else(|| lang_of(state).err_entry_not_enabled(id))?;
        let source = source_fingerprint(&entry);
        if expected.is_some_and(|plan| plan != &source) {
            return Err(format!("查询计划来源已改变：{id}"));
        }
        let stored = state
            .results
            .read()
            .unwrap()
            .get(id)
            .and_then(|st| st.source.clone());
        #[cfg(desktop)]
        let known = [stored, state.poll_scheduler.source(id)];
        #[cfg(not(desktop))]
        let known = [stored];
        let changed = known.iter().flatten().any(|old| **old != source);
        if changed {
            let same = known.iter().flatten().all(|old| old.same_account(&entry));
            retire_poll_source(state, id, same.then_some(&entry));
        }
        if expected.is_none() {
            adopt_manual(&entry);
        }
        Ok((entry, state.commit_guard.tracker.issue_ticket(id), changed))
    })
}

#[derive(Debug)]
enum QueryPublication {
    Joined,
    Publish(Option<BalanceAlertAction>),
}

/// 引擎查询 + 票据校验提交，返回本次结果与发布责任。
/// 并入者只消费同一份结果，提醒及其他收尾统一由实际完成提交的先行者负责。
///
/// 经条目在途查询单飞闸门（[`crate::state::QuerySingleFlight`]）：同一条目
/// 同一配置代次至多一个在途查询，在途期间到达的触发并入在途那次；先行者
/// 未能提交（票据被拒收等）时并入者得到它的错误；配置变更后的触发不并入
/// 旧代次。
async fn query_and_commit(
    state: &AppState,
    entry: &ProviderEntry,
    ticket: QueryTicket,
) -> Result<(QueryOutcome, QueryPublication), String> {
    let generation = crate::state::ConfigGeneration::of(ticket);
    let flight = state
        .commit_guard
        .query_flights
        .acquire(&entry.id, generation);
    // 先装箱再交给单飞闸门：OnceCell 的嵌套 Future 会放大内联查询状态，
    // 使 Windows 发布版在主线程分派 query_provider 时就耗尽栈。
    let run = Box::pin(run_query_and_commit(state, entry, ticket));
    let ((outcome, action), leader) = flight.run_or_join(run).await?;
    let publication = if leader {
        QueryPublication::Publish(action)
    } else {
        QueryPublication::Joined
    };
    Ok((outcome, publication))
}

/// 真正发起一次引擎查询并按票据提交（单飞闸门保护的「查询」段——必须把
/// 提交也包在内，并入者被唤醒时结果才已落到共享结果表）。
async fn run_query_and_commit(
    state: &AppState,
    entry: &ProviderEntry,
    ticket: QueryTicket,
) -> Result<(QueryOutcome, Option<BalanceAlertAction>), String> {
    // clone（Arc 浅拷贝）后立即释放读锁，避免 guard 跨 await 破坏 Send
    let engine = state.engine.read().unwrap().clone();
    let result = engine.query(&state.vault, entry).await;
    // 在途查询迟到复核：同时核验条目仍在启用且配置版本/采样序数未被超越（#11）
    commit_refetch_result_with_live_check(state, entry, result, ticket, || {
        query_source_live(state, entry)
    })
}

/// 查询单条目（IPC 命令入口）：实现在 [`refetch_and_store`]。
#[tauri::command]
pub async fn query_provider(app: AppHandle, id: String) -> Result<QueryOutcome, String> {
    refetch_and_store(&app, id).await
}

#[tauri::command]
pub fn get_querying_providers(state: State<'_, AppState>) -> Vec<String> {
    state.querying.ids()
}

/// 读取与磁盘配置同源的条目状态，不发起网络请求。
/// 悬停面板多条目列表一次消费，避免按 id 逐个 IPC。
#[tauri::command]
pub fn get_provider_states(
    state: State<'_, AppState>,
) -> std::collections::HashMap<String, QueryOutcome> {
    visible_provider_states(&state)
}

fn visible_provider_states(state: &AppState) -> std::collections::HashMap<String, QueryOutcome> {
    let Ok(cfg) = state.load_config() else {
        return Default::default();
    };
    states_from_results(AppState::matching_results(
        &cfg,
        &state.results.read().unwrap(),
    ))
}

/// 结果表 → 全部条目的 IPC 形状（纯函数，供批量命令与单测共用）。
fn states_from_results<'a>(
    results: impl IntoIterator<Item = (&'a String, &'a EntryState)>,
) -> std::collections::HashMap<String, QueryOutcome> {
    results
        .into_iter()
        .map(|(id, entry)| (id.clone(), entry.outcome()))
        .collect()
}

/// 读取结果表中的单条当前状态，不发起网络请求。
/// 悬停面板与主窗口共享后端结果，避免两个 WebView 对同一平台重复查询。
#[tauri::command]
pub fn get_provider_state(state: State<'_, AppState>, id: String) -> QueryOutcome {
    let cfg = state.load_config().ok();
    let results = state.results.read().unwrap();
    cfg.as_ref()
        .and_then(|cfg| cfg.providers.iter().find(|p| p.id == id))
        .and_then(|p| {
            results
                .get(&id)
                .filter(|sample| sample.source.as_deref() == Some(&source_fingerprint(p)))
        })
        .map(EntryState::outcome)
        .unwrap_or_else(|| QueryOutcome {
            ok: true,
            ..Default::default()
        })
}

fn get_history_from_store(
    store: &quota_core::HistoryStore,
    id: &str,
    from_ms: u64,
) -> Result<Vec<quota_core::HistoryPoint>, String> {
    store.range(id, from_ms).map_err(|e| e.to_string())
}

/// 读取单条 Provider 自指定时刻起的全部历史窗口，不触发平台查询。
#[tauri::command]
pub fn get_history(
    state: State<'_, AppState>,
    id: String,
    from_ms: u64,
) -> Result<Vec<quota_core::HistoryPoint>, String> {
    get_history_from_store(&state.history.lock().unwrap(), &id, from_ms)
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Settings {
    state.settings.read().unwrap().clone()
}

/// 设置局部更新的 IPC 形状：仅覆盖提交的字段（外层 Some），其余保持
/// 后端现值。供标题栏快切主题/语言、悬停面板切换图标源等单字段入口
/// 使用——前端不再基于可能陈旧的缓存做全量提交（历史 bug：陈旧缓存
/// 把代理端口等设置整体抹回默认值）。
///
/// `tray_icon_entry_id` / `update_proxy_port` / `update_proxy_host` 为
/// 双层 Option：外层 Some 内层 None = 显式清空（恢复自动/不代理）；
/// 字段缺省 = 不动。三者标注 `double_option`——serde 对
/// `Option<Option<T>>` 的默认行为会把 JSON null 也折叠为外层 None
/// （清空与不动不可区分）。
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct SettingsPatch {
    pub refresh_interval_minutes: Option<u32>,
    pub low_balance_remaining_percent: Option<u8>,
    pub balance_recovery_threshold_percent: Option<u8>,
    pub autostart: Option<bool>,
    pub language: Option<String>,
    pub theme: Option<String>,
    pub ring_units_per_circle: Option<f64>,
    #[serde(default, with = "double_option")]
    pub tray_icon_entry_id: Option<Option<String>>,
    pub hover_panel_mode: Option<String>,
    pub update_check_enabled: Option<bool>,
    #[serde(default, with = "double_option")]
    pub update_proxy_port: Option<Option<u16>>,
    #[serde(default, with = "double_option")]
    pub update_proxy_host: Option<Option<String>>,
    pub update_auto_download: Option<bool>,
    pub auto_update_pricing_catalog: Option<bool>,
    pub notifications_enabled: Option<bool>,
    pub background_refresh_enabled: Option<bool>,
    pub background_refresh_interval_minutes: Option<u32>,
    pub usage_comparison_series: Option<Vec<quota_core::UsageComparisonSeries>>,
    /// 单层 Option（清空 = Some([])，与 usage_comparison_series 同模式）：
    /// 定位线只有「设置新列表」一种写路径，无「恢复未初始化」语义。
    pub usage_marker_lines: Option<Vec<u64>>,
}

/// 双层 Option 反序列化：委托内层 `Option<T>` 的标准反序列化——
/// JSON null 得内层 None（显式清空），有值得内层 Some，类型错误正常
/// 透出；外层再包 Some。字段缺省不进此函数（serde default 路径）。
mod double_option {
    pub fn deserialize<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
    where
        T: serde::Deserialize<'de>,
        D: serde::Deserializer<'de>,
    {
        <Option<T> as serde::Deserialize>::deserialize(deserializer).map(Some)
    }
}

/// 应用 patch 到现值：None 字段不动，Some 覆盖（纯函数，可单测）。
pub fn apply_settings_patch(base: &mut Settings, patch: &SettingsPatch) {
    if let Some(v) = patch.refresh_interval_minutes {
        base.refresh_interval_minutes = v;
    }
    if let Some(v) = patch.low_balance_remaining_percent {
        base.low_balance_remaining_percent = v;
    }
    if let Some(v) = patch.balance_recovery_threshold_percent {
        base.balance_recovery_threshold_percent = v;
    }
    if let Some(v) = patch.autostart {
        base.autostart = v;
    }
    if let Some(v) = patch.language.clone() {
        base.language = v;
    }
    if let Some(v) = patch.theme.clone() {
        base.theme = v;
    }
    if let Some(v) = patch.ring_units_per_circle {
        base.ring_units_per_circle = v;
    }
    if let Some(v) = patch.tray_icon_entry_id.clone() {
        base.tray_icon_entry_id = v;
    }
    if let Some(v) = patch.hover_panel_mode.clone() {
        base.hover_panel_mode = v;
    }
    if let Some(v) = patch.update_check_enabled {
        base.update_check_enabled = v;
    }
    if let Some(v) = patch.update_proxy_port {
        base.update_proxy_port = v;
    }
    if let Some(v) = patch.update_proxy_host.clone() {
        base.update_proxy_host = v;
    }
    if let Some(v) = patch.update_auto_download {
        base.update_auto_download = v;
    }
    if let Some(v) = patch.auto_update_pricing_catalog {
        base.auto_update_pricing_catalog = v;
    }
    if let Some(v) = patch.notifications_enabled {
        base.notifications_enabled = v;
    }
    if let Some(v) = patch.background_refresh_enabled {
        base.background_refresh_enabled = v;
    }
    if let Some(v) = patch.background_refresh_interval_minutes {
        base.background_refresh_interval_minutes = v;
    }
    if let Some(v) = patch.usage_comparison_series.clone() {
        base.usage_comparison_series = Some(v);
    }
    if let Some(v) = patch.usage_marker_lines.clone() {
        base.usage_marker_lines = Some(v);
    }
}

fn persist_usage_comparison_settings(
    state: &AppState,
    edit: impl FnOnce(
        Option<Vec<quota_core::UsageComparisonSeries>>,
    ) -> Option<Vec<quota_core::UsageComparisonSeries>>,
) -> Result<(), String> {
    let mut current = state.settings.write().unwrap();
    let lang = Lang::parse(&current.language);
    current
        .update_comparison_series(&state.paths.settings(), edit)
        .map_err(|e| lang.err_settings_save(&e))
}

/// 调用者已持配置屏障。账户变更清除身份相关状态；同账户换路由只重绑待发边沿。
pub(crate) fn retire_poll_source(state: &AppState, id: &str, same_account: Option<&ProviderEntry>) {
    let lock = state.commit_guard.tracker.entry_lock(id);
    let _entry = lock.lock().unwrap_or_else(|p| p.into_inner());
    state.results.write().unwrap().remove(id);
    if let Some(entry) = same_account {
        state.commit_guard.tracker.bump_route(entry);
    } else {
        state.commit_guard.tracker.bump_entry_rev(id, false);
        clear_balance_alerts_for_entries(&state.paths.alert_state(), &[id]);
        state
            .message_center
            .lock()
            .unwrap()
            .retain_balance_groups(|group| group != id);
    }
}

struct SettingsCommit {
    settings: Settings,
    old_autostart: bool,
    routed: Vec<String>,
    sources_changed: bool,
}

enum SettingsChange<'a> {
    Form(&'a Settings),
    Patch(&'a SettingsPatch),
}

fn commit_settings(
    state: &AppState,
    edit: SettingsChange<'_>,
    mut refresh: impl FnMut(&ProviderEntry),
) -> Result<SettingsCommit, String> {
    // 锁顺序与查询/CLI 对账一致：目录屏障 → 设置。Worker 不可能在换引擎与换票之间领票。
    let _barrier = state.commit_guard.barrier.write().unwrap();
    let mut current = state.settings.write().unwrap();
    let replaces_series =
        matches!(edit, SettingsChange::Patch(p) if p.usage_comparison_series.is_some());
    let (mut settings, disk) = current
        .for_edit(&state.paths.settings(), replaces_series)
        .map_err(|e| Lang::parse(&current.language).err_settings_save(&e))?;
    match edit {
        SettingsChange::Form(form) => {
            let mut next = form.clone();
            preserve_non_form_settings(&mut next, &settings);
            settings = next;
        }
        SettingsChange::Patch(patch) => apply_settings_patch(&mut settings, patch),
    }
    let lang = Lang::parse(&settings.language);
    settings.sanitize();
    // 阈值组合硬门禁（#132）：非法组合阻止落盘（前端已就地拦截，此处
    // 兜底 patch 路径与直连 IPC）。不静默改写——改写会让用户看不到
    // 实际生效值。阈值变更本身不触碰提醒判定状态（恢复只在成功查询
    // 中判定，票面口径）。
    if !crate::settings::threshold_combination_valid(
        settings.low_balance_remaining_percent,
        settings.balance_recovery_threshold_percent,
    ) {
        return Err(lang.err_recovery_threshold_conflict());
    }
    let old_autostart = current.autostart;
    let candidate = if current.proxy_route() != settings.proxy_route() {
        let cfg = state.load_config()?;
        let (host, port) = settings.proxy_route();
        let engine = crate::state::build_engine(host, port).map_err(|e| e.to_string())?;
        Some((cfg, engine))
    } else {
        None
    };
    settings
        .save_merged(&state.paths.settings(), disk)
        .map_err(|e| lang.err_settings_save(&e))?;
    #[cfg(desktop)]
    if current.refresh_interval_minutes != settings.refresh_interval_minutes {
        state
            .poll_scheduler
            .set_interval(settings.refresh_interval_minutes);
    }
    let routed_config = candidate.map(|(cfg, engine)| {
        crate::state::install_engine(state, &settings, engine, "settings_change");
        cfg
    });
    *current = settings.clone();
    drop(current);
    let mut routed = Vec::new();
    let mut sources_changed = false;
    if let Some(cfg) = routed_config {
        for entry in cfg.providers.iter().filter(|p| p.enabled && p.use_proxy) {
            #[cfg(desktop)]
            let prior = state.poll_scheduler.source(&entry.id);
            #[cfg(mobile)]
            let prior = state
                .results
                .read()
                .unwrap()
                .get(&entry.id)
                .and_then(|s| s.source.clone());
            if let Some(old) = prior.filter(|fp| **fp != source_fingerprint(entry)) {
                retire_poll_source(state, &entry.id, old.same_account(entry).then_some(entry));
                sources_changed = true;
            } else {
                state.commit_guard.tracker.bump_route(entry);
            }
            refresh(entry);
            routed.push(entry.id.clone());
        }
    }
    Ok(SettingsCommit {
        settings,
        old_autostart,
        routed,
        sources_changed,
    })
}

/// 先提交本地设置和查询路由，再同步平台托盘、后台调度与自启动。
fn persist_settings(
    app: &AppHandle,
    state: &AppState,
    edit: SettingsChange<'_>,
) -> Result<(), String> {
    let SettingsCommit {
        settings,
        old_autostart,
        routed,
        sources_changed,
    } = commit_settings(state, edit, |_entry| {
        #[cfg(desktop)]
        crate::poll_sched::sync_entry(app, state, _entry, true);
    })?;
    let lang = Lang::parse(&settings.language);
    // Android：后台刷新调度随设置落盘即时同步（开关/周期变更生效，
    // UPDATE 策略见 background.rs；失败仅日志，不影响保存结果）。
    // 置于 autostart 分支之前——其失败路径 return Err 提前退出，后置
    // 会让已落盘的后台刷新开关等下次保存/冷启动才同步调度
    #[cfg(target_os = "android")]
    crate::background::schedule_background_work(state);
    if !crate::theme_watch::sync_resolved_theme(app, state) {
        tray::rebuild(app, state); // 主题未变也要应用新的阈值、语言与每圈单位
    }
    if sources_changed {
        save_snapshots_serialized(state);
        crate::message_center::changed(app);
        #[cfg(desktop)]
        let _ = app.emit(PROVIDERS_CHANGED_EVENT, ());
    }
    for id in routed {
        #[cfg(mobile)]
        emit_providers_changed(app, &id);
        redispatch_pending_alerts(app, state, Some(&id));
    }

    // 便携形态禁止自启动：执行项指向介质路径会在移除后失效。
    // 保持跨端守卫，移动端的运行形态固定为 Installed。
    if settings.autostart && state.mode.is_portable() {
        return Err(lang.err_autostart_portable());
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let autostart_result =
        crate::startup::sync_autostart(old_autostart, settings.autostart, |action| match action {
            crate::startup::AutostartAction::Refresh => crate::startup::restore_autostart(app)
                .map_err(|e| lang.err_autostart_toggle(true, &e)),
            crate::startup::AutostartAction::Enable => apply_autostart(app, true, lang),
            crate::startup::AutostartAction::Disable => apply_autostart(app, false, lang),
        });
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let autostart_result = if old_autostart != settings.autostart {
        apply_autostart(app, settings.autostart, lang)
    } else {
        Ok(())
    };
    if let Err(e) = autostart_result {
        // 回滚 autostart 意图（磁盘 + 内存）：保持「重按保存即重试」语义
        let mut current = state.settings.write().unwrap();
        if let Err(io) = current.rollback_autostart(&state.paths.settings(), old_autostart) {
            eprintln!("自启失败后回滚 settings.json 失败：{io}");
        }
        return Err(lang.err_autostart_apply(&e));
    }
    Ok(())
}

/// 表单不拥有这些字段：CLI、托盘、主窗生命周期均可独立更新。
fn preserve_non_form_settings(incoming: &mut Settings, disk: &Settings) {
    incoming.update_last_check = disk.update_last_check;
    incoming.usage_comparison_series = disk.usage_comparison_series.clone();
    incoming.tray_icon_entry_id = disk.tray_icon_entry_id.clone();
    incoming.main_window_state = disk.main_window_state.clone();
}

/// 全量保存设置（设置对话框「保存」按钮）。
#[tauri::command]
pub fn save_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: Settings,
) -> Result<(), String> {
    persist_settings(&app, &state, SettingsChange::Form(&settings))
}

/// 局部更新设置：后端读现值 → 应用 patch → 走统一的落盘副作用。
#[tauri::command]
pub fn patch_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    patch: SettingsPatch,
) -> Result<(), String> {
    // 磁盘是跨进程权威状态：CLI 可能在 GUI 常驻期间更新比较组合或节流时间戳。
    persist_settings(&app, &state, SettingsChange::Patch(&patch))
}

/// 前端推送解析后的实际主题（theme context 解析三态的结果）。
///
/// Windows 以保存的设置和原生主题为准，迟到的窗口推送不能覆盖它；
/// 其他平台沿用 matchMedia 的解析值。
#[tauri::command]
pub fn set_resolved_theme(
    app: AppHandle,
    state: State<'_, AppState>,
    theme: String,
    hover_colors: Option<[[u8; 3]; 2]>,
) -> Result<(), String> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if let Some(colors) = hover_colors {
        crate::hover_panel::cache_surface_colors(state.paths.root(), colors);
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let _ = hover_colors;
    #[cfg(windows)]
    {
        if matches!(theme.as_str(), "dark" | "light") {
            crate::theme_watch::sync_with_fallback(&app, &state, theme == "dark");
        }
    }
    #[cfg(not(windows))]
    {
        let dark = match theme.as_str() {
            "dark" => true,
            "light" => false,
            _ => return Ok(()), // 未知值忽略（前端契约内不出现）
        };
        let changed = {
            let mut guard = state.resolved_theme.write().unwrap();
            let changed = *guard != dark;
            *guard = dark;
            changed
        }; // 写锁先释放——rebuild 内部要读同字段
        if changed {
            tray::rebuild(&app, &state);
        }
    }
    Ok(())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn apply_autostart(app: &AppHandle, enable: bool, lang: Lang) -> Result<(), String> {
    use tauri_plugin_autostart::ManagerExt;
    let autolaunch = app.autolaunch();
    if enable {
        autolaunch
            .enable()
            .map_err(|e| lang.err_autostart_toggle(true, &e))
    } else {
        crate::startup::disable_autostart(app).map_err(|e| lang.err_autostart_toggle(false, &e))
    }
}

/// 启动渲染用快照：选窗 ID 与内存结果表共用，cache.json 保持原有形状。
#[derive(Serialize)]
pub struct SnapshotView {
    #[serde(flatten)]
    snapshot: SnapshotEntry,
    tray_window_ids: Vec<String>,
}

#[tauri::command]
pub fn get_snapshots(state: State<'_, AppState>) -> Result<BTreeMap<String, SnapshotView>, String> {
    let cfg = state.load_config()?;
    let results = state.results.read().unwrap();
    Ok(
        snapshots_from_results(AppState::matching_results(&cfg, &results))
            .entries
            .into_iter()
            .map(|(id, snapshot)| {
                let tray_window_ids = results[&id].tray_window_ids.clone();
                (
                    id,
                    SnapshotView {
                        snapshot,
                        tray_window_ids,
                    },
                )
            })
            .collect(),
    )
}

// ---- 便携启动门控（BootGate） ----------------------------------------------

/// 启动状态：前端首屏查询——ready=false 时渲染便携首启安全确认页。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootStateDto {
    pub ready: bool,
    pub instance_already_running: bool,
    /// 待用户确认与已认领初始化互斥。
    pub pending_portable_init: bool,
    pub portable_init_in_progress: bool,
    /// 前端壳层平台；Android 必须使用触摸优先交互，不能依赖 hover。
    pub platform: &'static str,
}

fn runtime_platform_for(target_os: &str) -> &'static str {
    if target_os == "android" {
        "android"
    } else {
        "desktop"
    }
}

pub(crate) fn mobile_cli_provider_blocked(target_os: &str, provider_id: &str) -> bool {
    target_os == "android" && quota_core::provider::uses_cli_credentials(provider_id)
}

/// 目标平台是否为桌面形态（Windows/macOS/Linux）——桌面专属命令的
/// 通用判定：更新安装/打开目录（永久桌面）与资源管理器入口共用。
fn is_desktop_platform(target_os: &str) -> bool {
    !matches!(target_os, "android" | "ios")
}

/// 更新「检测」命令的支持面：桌面全家 + Android（2026-08-29 手动检测
/// 口径——进更新页自动检一次 + 手动按钮，无调度器）。与
/// [`is_desktop_platform`]（安装/打开目录等桌面专属命令，永久桌面）分层。
fn update_check_supported(target_os: &str) -> bool {
    target_os != "ios"
}

fn ensure_desktop_update_commands(lang: Lang) -> Result<(), String> {
    if is_desktop_platform(std::env::consts::OS) {
        Ok(())
    } else {
        Err(lang.err_mobile_update_unsupported())
    }
}

fn ensure_update_check_supported(lang: Lang) -> Result<(), String> {
    if update_check_supported(std::env::consts::OS) {
        Ok(())
    } else {
        Err(lang.err_mobile_update_unsupported())
    }
}

/// 资源管理器目录入口（数据/日志目录）的桌面门控：Android 无文件
/// 管理器语义，前端不渲染入口，此处为命令层兜底。判定复用
/// [`is_desktop_platform`]，文案分层（与更新流程无关）。
fn ensure_desktop_only(lang: Lang) -> Result<(), String> {
    if is_desktop_platform(std::env::consts::OS) {
        Ok(())
    } else {
        Err(lang.err_mobile_desktop_only())
    }
}

#[tauri::command]
pub fn get_boot_state(app: AppHandle) -> BootStateDto {
    boot_snapshot(
        app.try_state::<crate::state::BootGate>().as_deref(),
        app.try_state::<AppState>().is_some(),
    )
}

fn boot_snapshot(gate: Option<&crate::state::BootGate>, backend_ready: bool) -> BootStateDto {
    let (pending, initializing) = gate.map(|g| g.portable_flags()).unwrap_or_default();
    let ready = !pending && !initializing && backend_ready;
    BootStateDto {
        ready,
        instance_already_running: false, // 兼容旧字段；提示只由监听就绪后的专用命令读清。
        pending_portable_init: pending,
        portable_init_in_progress: initializing,
        platform: runtime_platform_for(std::env::consts::OS),
    }
}

#[tauri::command]
pub fn take_pending_instance_notice(app: AppHandle) -> bool {
    #[cfg(desktop)]
    {
        app.state::<crate::main_window::MainWindowLifecycle>()
            .take_pending_instance_notice()
    }
    #[cfg(mobile)]
    {
        let _ = app;
        false
    }
}

#[tauri::command]
pub fn set_main_window_tab(app: AppHandle, tab: String) {
    #[cfg(desktop)]
    app.state::<crate::main_window::MainWindowLifecycle>()
        .set_tab(tab);
    #[cfg(mobile)]
    let _ = (app, tab);
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn apply_autostart(_app: &AppHandle, _enable: bool, lang: Lang) -> Result<(), String> {
    Err(lang.err_mobile_autostart_unsupported())
}

/// 便携首启确认：创建主密钥（用户已在 Web 确认页显式接受固定安全
/// 提示）→ 补齐 AppState、托盘与后台调度器。
///
/// 只有认领门控的调用负责初始化；待托盘装配完成才报告就绪。
#[tauri::command]
pub async fn confirm_portable_init(app: AppHandle) -> Result<(), String> {
    if app.try_state::<crate::state::AppState>().is_some() {
        return Ok(());
    }
    let gate = app
        .try_state::<crate::state::BootGate>()
        .ok_or("启动门控不存在：非便携首启场景")?;
    let Some(mode) = gate.claim() else {
        return Ok(());
    };
    let result = confirm_portable_init_claimed(&app, &mode).await;
    let exit = finish_portable_gate(&gate, mode, result.is_ok(), |event| {
        let _ = app.emit_to("main", event, ());
    });
    if exit {
        crate::request_app_exit(&app);
    } else if let Err(e) = &result
        && app.try_state::<AppState>().is_some()
    {
        // 密钥和状态已建立，原生托盘装配失败不可原地重试。保留诊断，退出后可正常重启。
        use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
        let handle = app.clone();
        app.dialog()
            .message(format!("QuotaTray 初始化失败：\n{e}"))
            .kind(MessageDialogKind::Error)
            .title("QuotaTray")
            .show(move |_| crate::request_app_exit(&handle));
    }
    result
}

fn finish_portable_gate(
    gate: &crate::state::BootGate,
    mode: quota_core::RuntimeMode,
    success: bool,
    notify_main: impl FnOnce(&'static str),
) -> bool {
    let exit = gate.finish(mode, success);
    notify_main("portable-init-finished");
    exit
}

/// 认领后的确认主体（命令线程池初始化，在主线程装配托盘）。失败路径
/// 回滚本次新建的 key 与 marker——门控期 key 必然不存在，删除安全；
/// marker 仅回滚本次新建的（便携 zip 自带的 marker 不动）——维持
/// 「确认失败不残留敏感/形态文件」，用户重试或取消都回到干净态。
async fn confirm_portable_init_claimed(
    app: &AppHandle,
    mode: &quota_core::RuntimeMode,
) -> Result<(), String> {
    let quota_core::RuntimeMode::Portable { root } = mode else {
        return Err("门控内形态非便携：状态异常".into());
    };
    // 确认后落 marker（包内未带或显式 --portable 首次进入）：
    // 形态选择持久化，后续无参数启动不再询问
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .ok_or("无法定位可执行文件所在目录")?;
    let marker_created = if !quota_core::has_portable_marker(&exe_dir) {
        std::fs::write(exe_dir.join(quota_core::PORTABLE_MARKER), "")
            .map_err(|e| format!("便携标记写入失败：{e}"))?;
        true
    } else {
        false
    };
    let key_path = quota_core::portable_key_path(root);
    let init = || -> Result<(), String> {
        // 建钥（此时才产生敏感文件）：Vault::open 生成并落盘
        // （create_new 防覆盖；非 rename 原子，存在短暂的 0 字节窗口）
        quota_core::Vault::open(&quota_core::FileStore::new(key_path.clone()))
            .map_err(|e| format!("便携主密钥创建失败：{e}"))?;
        let state = crate::state::AppState::init(mode.clone())?;
        app.manage(state);
        Ok(())
    }();
    if init.is_err() {
        let _ = std::fs::remove_file(&key_path);
        if marker_created {
            let _ = std::fs::remove_file(exe_dir.join(quota_core::PORTABLE_MARKER));
        }
        return init;
    }
    let handle = app.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(crate::setup_surfaces(&handle));
    })
    .map_err(|e| e.to_string())?;
    rx.await.map_err(|e| e.to_string())?
}

/// 便携首启取消：只清理本会话产生的 WebView2 缓存并退出。**不删整个
/// Data**——门控再现时 Data 内可能仍有既有 config.json/history.db
/// （如用户按密钥损坏指引删 key 重来、跨机拷贝漏拷 key），整删会连带
/// 销毁密文配置与历史，超出「取消则不写入任何敏感文件」的授权。
///
/// 并发取舍：与 confirm（池线程）并发的窄窗口内，confirm 可能已写入
/// key/marker 后本命令才执行——此时仅清 WebView2 退出，key 保留
/// （用户确已点击过确认，下次启动直接进入已初始化态属合理结果）；
/// 正常 UI 两按钮共用 busy 互斥，该窗口仅 devtools 注入可达。
#[tauri::command]
pub fn cancel_portable_init(app: AppHandle) -> Result<(), String> {
    if let Some(gate) = app.try_state::<crate::state::BootGate>()
        && let Some(quota_core::RuntimeMode::Portable { root }) = gate.pending_mode()
    {
        // WebView2 进程存活期间句柄锁定，删除尽力而为
        let _ = std::fs::remove_dir_all(root.join("WebView2"));
    }
    crate::request_app_exit(&app);
    Ok(())
}

/// 打开更新下载目录（zip 形态手动更新引导：下载后由用户
/// 退出应用解压覆盖，不提供自动安装）。走 opener 插件而非裸进程名，
/// 避免 CreateProcess 搜索序歧义。
#[tauri::command]
pub fn open_update_dir(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    ensure_desktop_update_commands(lang_of(&state))?;
    use tauri_plugin_opener::OpenerExt;
    let dir = crate::update_ctl::installer_dir();
    app.opener()
        .open_path(dir.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| format!("打开下载目录失败：{e}"))
}

/// 打开控制台直达 URL（余额卡片「访问控制台」）。scheme 校验在 Rust 侧
/// 收口（仅 http/https）；走 Rust 侧 opener 而非前端插件直调——capability
/// 的 opener scope 锁定 GitHub 仓库单 URL，且模板条目的自定义 URL 是
/// 任意域名无法枚举白名单，自定义 command 不受前端 capability 约束。
#[tauri::command]
pub fn open_console_url(app: AppHandle, url: String) -> Result<(), String> {
    if let Some(reason) = console_url_rejected_reason(&url) {
        return Err(reason.into());
    }
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| format!("打开控制台失败：{e}"))
}

/// 在资源管理器打开当前运行模式的数据目录（安装版 `~/.quotatray`、
/// 便携版 exe 旁 `Data/`）。路径源是 [`crate::state::AppState::paths`]
/// （模式感知，init 时与运行形态一次性绑定），绝不重算派生。目录按需
/// 补建：桌面启动装配已创建数据根（日志目录滚动装配链路），此处
/// create_dir_all 兜底装配失败（如日志初始化未遂）与首启竞态，
/// 与 init_logging 的按需创建同口径；失败时错误信息带真实原因。
#[tauri::command]
pub fn open_data_dir(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    ensure_desktop_only(lang_of(&state))?;
    use tauri_plugin_opener::OpenerExt;
    let dir = state.paths.root().to_path_buf();
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建数据目录失败：{e}"))?;
    app.opener()
        .open_path(dir.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| format!("打开数据目录失败：{e}"))
}

/// 在资源管理器打开滚动日志目录（`<数据根>/logs`，JSONL，7 天保留）。
/// 路径与补建口径同 [`open_data_dir`]。
#[tauri::command]
pub fn open_logs_dir(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    ensure_desktop_only(lang_of(&state))?;
    use tauri_plugin_opener::OpenerExt;
    let dir = state.paths.logs();
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建日志目录失败：{e}"))?;
    app.opener()
        .open_path(dir.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| format!("打开日志目录失败：{e}"))
}

/// 控制台 URL 安全校验：仅放行 `http(s)://` 形态（scheme 大小写不敏感，
/// RFC 3986；拒绝 file:/javascript:/裸 scheme/单斜杠畸形等），先 trim——
/// 与前端 isValidConsoleUrlInput 同口径。
fn console_url_rejected_reason(url: &str) -> Option<&'static str> {
    if let Some((scheme, _)) = url.trim().split_once("://")
        && matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
    {
        None
    } else {
        Some("控制台地址仅支持 http/https 链接")
    }
}

// ---- 更新检测（core::update 的薄封装） -------------------------------------

/// 当前更新状态（版本 / 上次检测 / 新版本信息 / 最近错误）。
#[tauri::command]
pub fn get_update_state(
    state: State<'_, AppState>,
) -> Result<crate::update_ctl::UpdateStateDto, String> {
    Ok(crate::update_ctl::dto_of(
        &state.update_ctl.read().unwrap(),
        state.mode.is_portable(),
    ))
}

/// 手动检测（设置页「立即检查」）：不受节流限制，检测后重建托盘菜单
/// （新版本信息行即时出现；移动端 no-op）。Android 放行——资产选择由
/// core `flavor_for` 编译期分流至 APK，无 WoA 误匹配；自动下载/就绪
/// 广播联动仅桌面（移动端手动检测口径，无调度器）。
#[tauri::command]
pub async fn check_update_now(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<crate::update_ctl::UpdateStateDto, String> {
    let lang = lang_of(&state);
    ensure_update_check_supported(lang)?;
    let proxy = crate::update_ctl::proxy_url(&state);
    let clients = quota_core::update::build_dual_http_clients(
        std::time::Duration::from_secs(10),
        proxy.as_deref(),
    )
    .map_err(|e| lang.err_update_client(&e))?;
    let (direct, proxied) = clients.as_dyn();
    let outcome = crate::update_ctl::run_check(&state, direct, proxied).await;
    if outcome.auth_invalidated {
        crate::github_auth_ctl::emit_auth_changed(
            &app,
            &state.github_auth.current_status(state.paths.root()),
        );
    }
    tray::rebuild(&app, &state);
    // 检测后联动：探测恢复广播 + 自动下载（后台执行，不阻塞本命令返回）；
    // 两者均为桌面语义（托盘消息、NSIS 自动安装链），移动端不编译
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    crate::update_ctl::post_check(&app, &state);
    // 移动端联动：发现新版本且本会话未广播过时推送 update-available
    // （前端消息中心红点/卡片）；同版本重复检测由后端登记短路。
    // iOS 无通知链（notify_available_once 为 android-only）
    #[cfg(target_os = "android")]
    crate::update_ctl::notify_available_once(&app, &state);
    Ok(crate::update_ctl::dto_of(
        &outcome.state,
        state.mode.is_portable(),
    ))
}

// ---- GitHub OAuth 更新认证（桌面与 Android 通用） --------------------------

/// 查询当前 GitHub 更新认证状态（若存在在途授权会话优先返回 Authorizing）。
#[tauri::command]
pub fn get_github_auth_status(
    state: State<'_, AppState>,
) -> Result<crate::github_auth_ctl::GithubAuthStatusDto, String> {
    Ok(state.github_auth.current_status(state.paths.root()))
}

/// 发起 GitHub OAuth Device Flow 授权并在后台轮询。
#[tauri::command]
pub async fn start_github_oauth(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<crate::github_auth_ctl::GithubAuthStatusDto, String> {
    let lang = lang_of(&state);
    crate::github_auth_ctl::start_oauth(&app, &state, lang).await
}

/// 取消在途 GitHub OAuth 轮询并恢复磁盘态。
#[tauri::command]
pub fn cancel_github_oauth(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<crate::github_auth_ctl::GithubAuthStatusDto, String> {
    Ok(crate::github_auth_ctl::cancel_oauth(&app, &state))
}

/// 退出 GitHub 更新认证：中止在途轮询并删除加密凭据记录。
#[tauri::command]
pub fn logout_github_oauth(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<crate::github_auth_ctl::GithubAuthStatusDto, String> {
    let lang = lang_of(&state);
    crate::github_auth_ctl::logout_oauth(&app, &state, lang)
}

/// 在系统浏览器打开固定白名单 GitHub Device Flow 验证地址。
#[tauri::command]
pub fn open_github_device_url(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let lang = lang_of(&state);
    crate::github_auth_ctl::open_device_url(&app, lang)
}

/// 下载安装包到 %TEMP%/QuotaTray/Downloads 并记录进状态表，返回完整路径。
#[tauri::command]
pub async fn download_update(
    app: AppHandle,
    state: State<'_, AppState>,
    progress: tauri::ipc::Channel<quota_core::update::DownloadProgress>,
) -> Result<String, String> {
    let lang = lang_of(&state);
    ensure_desktop_update_commands(lang)?;
    crate::update_ctl::download_installer(&app, &state, lang, move |snapshot| {
        let _ = progress.send(snapshot);
    })
    .await
}

/// 运行已下载的安装包（NSIS 向导由用户交互完成）。启动成功后应用自动
/// 退出——覆盖安装需先解锁自身文件；留 400ms 让 IPC 响应送达前端。
/// zip 形态拒绝：普通 ARM64 Preview 与 Portable 都走手动覆盖引导。
#[tauri::command]
pub fn install_update(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let lang = lang_of(&state);
    ensure_desktop_update_commands(lang)?;
    let selector = quota_core::AssetSelector::for_runtime(
        quota_core::update::arch_label(),
        state.mode.is_portable(),
    );
    if selector.requires_manual_update() {
        return Err(lang.err_update_install_portable());
    }
    crate::update_ctl::run_installer(&state, lang)?;
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(400));
        crate::request_app_exit(&app);
    });
    Ok(())
}

/// Android 下载入口：下载 APK 更新包并写入用户经系统文档选择器
/// （SAF）选定的 `content://` 位置。语义与桌面 [`download_update`]
/// （落盘 %TEMP% 返回路径）分流——移动端无应用外可写的固定目录，
/// 保存位置由用户选定；进度事件复用 `update-download-progress`。
/// content URI 不入状态表：SAF 授权随会话，离开更新页重下即可（约 18MB）。
#[tauri::command]
pub async fn download_update_to_uri(
    app: AppHandle,
    state: State<'_, AppState>,
    // 参数名 path 与 export_configuration 同惯例（前端统一传文档位置）
    path: String,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        download_apk_to_uri(&app, &state, &path).await
    }
    #[cfg(not(target_os = "android"))]
    {
        // 桌面编译目标无 SAF 写入；该入口仅移动端前端渲染，防御性拒绝
        let lang = lang_of(&state);
        let _ = (app, path);
        Err(lang.err_android_only_update_download())
    }
}

/// Android 安装入口：以系统安装器打开已保存的 APK（`content://` URI，
/// 通常来自 [`download_update_to_uri`] 的前端留存）。
/// `Ok(false)` 语义见 [`open_apk_impl`]——前端据此降级为手动安装引导。
#[tauri::command]
pub fn open_downloaded_apk(path: String, state: State<'_, AppState>) -> Result<bool, String> {
    #[cfg(target_os = "android")]
    {
        let lang = lang_of(&state);
        open_apk_impl(&path, &lang)
    }
    #[cfg(not(target_os = "android"))]
    {
        let lang = lang_of(&state);
        let _ = path;
        Err(lang.err_android_only_update_download())
    }
}

/// Android 拉起安装器的实现（`open_downloaded_apk` 的 cfg 内核）。
/// `Ok(false)` = 系统无安装器可处理（裁剪 ROM），非桥故障——前端据此
/// 降级为手动安装引导。
#[cfg(target_os = "android")]
fn open_apk_impl(uri: &str, lang: &Lang) -> Result<bool, String> {
    if !is_android_document_uri(uri) {
        return Err(lang.err_update_uri_invalid());
    }
    crate::apk_install::open_apk(uri)
}

/// Android：打开本应用的「允许安装未知应用」系统授权页（更新页提示行
/// 的次出路——Android 8~15 上授权放行安装；API 36 实证未声明自安装权限
/// 时该页开关置灰，主出路为文件管理器打开已保存 APK）。
/// `Ok(false)` = API 26 以下系统无此页面，前端降级为纯文案引导。
#[tauri::command]
pub fn open_install_consent(state: State<'_, AppState>) -> Result<bool, String> {
    #[cfg(target_os = "android")]
    {
        let _ = &state;
        crate::apk_install::open_install_consent()
    }
    #[cfg(not(target_os = "android"))]
    {
        let lang = lang_of(&state);
        let _ = state;
        Err(lang.err_android_only_update_download())
    }
}

/// Android SAF 下载写入的实现（`download_update_to_uri` 的 cfg 内核）。
#[cfg(target_os = "android")]
async fn download_apk_to_uri(
    app: &AppHandle,
    state: &State<'_, AppState>,
    uri: &str,
) -> Result<(), String> {
    // download_with_progress 是 trait 方法，android cfg 分支需显式引入
    use quota_core::update::AssetDownloader as _;

    let lang = lang_of(state);
    if !is_android_document_uri(uri) {
        return Err(lang.err_update_uri_invalid());
    }
    let info = state.update_ctl.read().unwrap().info.clone();
    let Some(info) = info else {
        return Err(lang.err_update_not_checked());
    };
    let Some(url) = info.asset_url else {
        return Err(lang.err_update_no_asset());
    };
    // asset_name 与 asset_url 同源（downloadable 判定），None 属防御分支
    let Some(name) = info.asset_name else {
        return Err(lang.err_update_no_asset());
    };
    if !crate::update_ctl::validate_asset_name(&name) {
        return Err(lang.err_update_bad_asset());
    }
    let reporter = crate::update_ctl::TauriProgressReporter { app };
    let downloader = quota_core::update::ReqwestAssetDownloader::try_with_proxy(
        crate::update_ctl::proxy_url(state).as_deref(),
    )
    .map_err(|e| lang.err_update_client(&e))?;
    let bytes = downloader
        .download_with_progress(&url, &reporter)
        .await
        .map_err(|e| lang.err_update_download(&e))?;
    write_apk_to_uri(app, uri, &bytes, &lang)
}

/// APK 字节写入 SAF 文档 URI（模式同 `export_configuration_to_uri`：
/// 字节不回传 WebView，Rust 侧直接落盘用户选定位置）。
#[cfg(target_os = "android")]
fn write_apk_to_uri(app: &AppHandle, uri: &str, bytes: &[u8], lang: &Lang) -> Result<(), String> {
    use std::io::Write;
    use tauri_plugin_fs::FsExt;

    let path = match uri.parse::<tauri_plugin_fs::FilePath>() {
        Ok(path) => path,
        Err(never) => match never {},
    };
    let mut options = tauri_plugin_fs::OpenOptions::new();
    options.write(true).truncate(true).create(true);
    let mut target = app
        .fs()
        .open(path, options)
        .map_err(|e| lang.err_update_write_uri(&e))?;
    target
        .write_all(bytes)
        .and_then(|_| target.sync_all())
        .map_err(|e| lang.err_update_write_uri(&e))
}

// ---- 系统通知（消息中心二阶：权限 / 前后台 / 渠道） -------------------------

/// 通知权限状态查询：Android 13+ 的 POST_NOTIFICATIONS 运行时权限
/// （serde 小写串 "granted"/"denied"/"prompt"）；桌面无运行时权限概念恒 granted。
#[tauri::command]
pub fn get_notification_permission(app: AppHandle) -> String {
    #[cfg(target_os = "android")]
    {
        use tauri_plugin_notification::NotificationExt;
        app.notification()
            .permission_state()
            .map(|s| s.to_string())
            // 桥故障按未授权处理（保守：通知不发，设置页仍可引导授权）
            .unwrap_or_else(|e| {
                eprintln!("通知权限状态查询失败：{e}");
                "denied".into()
            })
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        "granted".into()
    }
}

/// 请求通知运行时权限（Android 13+ 弹系统对话框；用户曾拒绝后系统不再
/// 弹、直接返回 denied——前端据此改为引导跳系统设置页）。桌面恒 granted。
#[tauri::command]
pub fn request_notification_permission(app: AppHandle) -> String {
    #[cfg(target_os = "android")]
    {
        use tauri_plugin_notification::NotificationExt;
        app.notification()
            .request_permission()
            .map(|s| s.to_string())
            .unwrap_or_else(|e| {
                eprintln!("通知权限请求失败：{e}");
                "denied".into()
            })
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        "granted".into()
    }
}

/// 跳系统「应用通知设置」页（Android 13+ 拒绝过权限后的唯一出路）。
/// `Ok(true)` = 已发起跳转；桌面确定性拒绝。
#[tauri::command]
pub fn open_notification_settings(state: State<'_, AppState>) -> Result<bool, String> {
    #[cfg(target_os = "android")]
    {
        let _ = &state;
        crate::notification_android::open_notification_settings()
    }
    #[cfg(not(target_os = "android"))]
    {
        let lang = lang_of(&state);
        Err(lang.err_android_only_notification())
    }
}

/// 回前台时把尚未送达的有效余额边沿和跨重启恢复消息一次性交给前端。
/// 写屏障与 Worker 实际发送互斥，避免同一待发边沿既被取走又发系统通知。
#[tauri::command]
pub fn set_app_foreground(
    foreground: bool,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Vec<BalanceNotice> {
    let notices = {
        let _barrier = state
            .commit_guard
            .barrier
            .write()
            .unwrap_or_else(|p| p.into_inner());
        crate::state::APP_FOREGROUND.store(foreground, std::sync::atomic::Ordering::Relaxed);
        crate::state::APP_FOREGROUND_CALIBRATED.store(true, std::sync::atomic::Ordering::Relaxed);
        // 桌面实时边沿由派发者交给会话中心和系统通知，窗口唤起不抢先取走。
        #[cfg(desktop)]
        let notices = Vec::new();
        #[cfg(mobile)]
        let notices = if foreground {
            take_balance_alerts_locked(&state.commit_guard, &state.paths)
        } else {
            Vec::new()
        };
        notices
    };
    // 回前台补检（T-06）：磁盘重载（接收 CLI 写入）+ 到期网络检查；
    // 后台任务不阻塞命令返回。退后台不触发。
    if foreground {
        crate::catalog_sched::on_foreground(app);
    }
    notices
}

// ---- 契约测试 -------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_same_source_edit_keeps_a_pending_alert_for_foreground() {
        let id = "review-same-source";
        let paths = crate::state::DataPaths::new(Some(
            transfer_path("review-same-source", "config.json")
                .parent()
                .unwrap()
                .to_path_buf(),
        ))
        .unwrap();
        let guard = DataDirCommitGuard::default();
        let original = entry(id);
        let mut cfg = AppConfig {
            providers: vec![original.clone()],
            ..Default::default()
        };
        cfg.save(&paths.config()).unwrap();
        let ticket = guard.tracker.issue_ticket(id);
        assert!(
            guard
                .tracker
                .accept_and_commit(id, ticket, CommitTarget::Alert)
        );
        assert!(remember_balance_alert(
            &guard,
            &original,
            ticket,
            BalanceAlertAction::LowNotify {
                remaining_percent: 8.0
            },
            42,
        ));

        guard.with_config_write(|| {
            let lock = guard.tracker.entry_lock(id);
            let _entry = lock.lock().unwrap();
            let edited = &mut cfg.providers[0];
            edited.name = "改名后".into();
            assert!(!query_source_changed(&original, edited));
            cfg.save(&paths.config()).unwrap();
            guard.tracker.bump_entry_rev(id, true);
        });
        assert!(
            guard.tracker.pending_alert(id, ticket).is_none(),
            "旧的送达票据必须失效"
        );
        #[cfg(desktop)]
        {
            let rebound = guard.tracker.pending_deliveries(Some(id));
            assert_eq!(rebound.len(), 1, "桌面调度器应能在无窗口时补送重绑的边沿");
            assert_ne!(rebound[0].1, ticket);
            assert_eq!(rebound[0].1.seq, ticket.seq);
            assert!(guard.tracker.pending_alert(id, rebound[0].1).is_some());
        }
        let _barrier = guard.barrier.write().unwrap();
        let notices = take_balance_alerts_locked(&guard, &paths);
        assert_eq!(notices.len(), 1, "同源改名不得吞掉待发低额");
        assert_eq!(notices[0].name, "改名后");
        assert_eq!(notices[0].seq, Some(ticket.seq));
    }

    #[test]
    fn review_r2_foreground_low_sent_to_android_system_still_replaces_old_app_card() {
        let id = "review-r2-crossing-low";
        let paths = crate::state::DataPaths::new(Some(
            transfer_path(id, "config.json")
                .parent()
                .unwrap()
                .to_path_buf(),
        ))
        .unwrap();
        AppConfig {
            providers: vec![entry(id)],
            ..Default::default()
        }
        .save(&paths.config())
        .unwrap();
        let guard = DataDirCommitGuard::default();
        let previous_card_ticket = guard.tracker.issue_ticket(id);
        let low_ticket = guard.tracker.issue_ticket(id);
        assert!(
            guard
                .tracker
                .accept_and_commit(id, low_ticket, CommitTarget::Alert)
        );
        assert!(remember_balance_alert(
            &guard,
            &entry(id),
            low_ticket,
            BalanceAlertAction::LowNotify {
                remaining_percent: 8.0
            },
            42,
        ));
        assert!(deliver_pending_balance_alert(
            &guard,
            &paths,
            id,
            low_ticket,
            |_| {
                BalanceDelivery::SystemNotification {
                    handoff_to_message_center: true,
                }
            }
        ));
        assert!(!deliver_pending_balance_alert(
            &guard,
            &paths,
            id,
            low_ticket,
            |_| { panic!("已经送达，不重复发系统通知") }
        ));
        let _barrier = guard.barrier.write().unwrap();
        let notices = take_balance_alerts_locked(&guard, &paths);
        assert_eq!(notices.len(), 1, "前台发起的查询应把最新状态交给消息中心");
        assert!(notices[0].seq > Some(previous_card_ticket.seq));
        assert_eq!(notices[0].kind, BalanceNoticeKind::LowBalance);
        assert!(take_balance_alerts_locked(&guard, &paths).is_empty());
    }

    #[test]
    fn review_script_metadata_cannot_suppress_recovery_or_the_next_low_edge() {
        for (id, extras) in [
            (
                "review-script-incomplete",
                serde_json::json!({"incomplete": true}),
            ),
            (
                "review-script-inactive",
                serde_json::json!({"disabled_window_keys":["ScriptWindow"]}),
            ),
        ] {
            let path = transfer_path(id, "alert_state.json");
            let run_sample = |used: u32| {
                let cfg = quota_core::script::ScriptConfig {
                    code: format!(
                        r#"
                        function request() {{ return {{ url: "https://example.invalid/quota" }}; }}
                        function extract() {{ return {{
                            plan_name: "ScriptWindow", unit: "%", used: {used}, extra: {extras}
                        }}; }}
                    "#
                    ),
                    allow_insecure: false,
                };
                let data = quota_core::script::simulate(&cfg, &serde_json::Value::Null).unwrap();
                assert_eq!(data[0].extra.as_ref(), Some(&extras));
                let script_entry = ProviderEntry {
                    kind: ProviderKind::Script(Box::new(cfg)),
                    ..entry(id)
                };
                evaluate_and_commit_balance_alert(
                    &path,
                    "",
                    &script_entry,
                    None,
                    None,
                    &data,
                    20,
                    95,
                )
            };
            assert_eq!(
                run_sample(92),
                BalanceAlertAction::LowNotify {
                    remaining_percent: 8.0
                }
            );
            assert_eq!(
                run_sample(2),
                BalanceAlertAction::Recovered {
                    remaining_percent: 98.0
                }
            );
            assert_eq!(
                run_sample(92),
                BalanceAlertAction::LowNotify {
                    remaining_percent: 8.0
                }
            );
            clear_balance_alerts_for_entries(&path, &[id]);
        }
    }

    #[test]
    fn script_extra_flag_does_not_suppress_balance_alerts() {
        let script_row = |used| UsageData {
            used: Some(used),
            unit: Some("%".into()),
            extra: Some(serde_json::json!({ "ephemeral_identity": true })),
            ..Default::default()
        };
        assert_eq!(low_balance_breach(&[script_row(90.0)], 20), Some(10.0));
        assert_eq!(balance_recovery_reached(&[script_row(2.0)], 95), Some(98.0));
    }

    #[test]
    fn android_document_uri_is_distinguished_from_desktop_path() {
        assert!(is_android_document_uri(
            "content://com.android.providers.documents/document/1"
        ));
        assert!(!is_android_document_uri(
            "C:\\Users\\demo\\backup.qtray-export"
        ));
        assert!(!is_android_document_uri("/tmp/backup.qtray-export"));
    }

    #[test]
    fn round2_portable_finished_reports_committed_phase_on_success_and_failure() {
        let gate = crate::state::BootGate::new(quota_core::RuntimeMode::Portable {
            root: "unused".into(),
        });
        for success in [false, true] {
            let mode = gate.claim().unwrap();
            let mut received = None;
            assert!(!finish_portable_gate(&gate, mode, success, |event| {
                received = Some((event, gate.portable_flags()));
            }));
            assert_eq!(
                received,
                Some(("portable-init-finished", (!success, false)))
            );
        }
    }

    #[test]
    fn boot_platform_only_marks_android_as_mobile_shell() {
        assert_eq!(runtime_platform_for("android"), "android");
        assert_eq!(runtime_platform_for("windows"), "desktop");
        assert_eq!(runtime_platform_for("linux"), "desktop");
    }

    /// 契约：低余额判定（T-21 剩余口径）——百分比语义与前端展示共用
    /// core [`quota_core::remaining_percent`]（`display.ts
    /// remainingPercent` 的镜像），剩余 ≤ 阈值时触发（边界含 =），
    /// 多窗口任一达标即触发、返回最低达标剩余（最紧急窗口），
    /// 数据不足不触发。
    #[test]
    fn low_balance_breach_contract() {
        let window =
            |used: Option<f64>, total: Option<f64>, unit: Option<&str>| quota_core::UsageData {
                used,
                total,
                unit: unit.map(Into::into),
                ..Default::default()
            };
        // 剩余高于阈值不触发（used 50/100 → 剩余 50 > 20）
        let healthy = vec![window(Some(50.0), Some(100.0), None)];
        assert_eq!(low_balance_breach(&healthy, 20), None);
        // 剩余恰达阈值触发（边界 = 阈值也算；used 80/100 → 剩余 20）
        let edge = vec![window(Some(80.0), Some(100.0), None)];
        assert_eq!(low_balance_breach(&edge, 20), Some(20.0));
        // 多窗口：任一达标即触发，返回最低达标剩余（最紧急窗口）
        let multi = vec![
            window(Some(50.0), Some(100.0), None),
            window(Some(92.0), None, Some("%")),
        ];
        assert_eq!(low_balance_breach(&multi, 20), Some(8.0));
        // 多窗口全部达标：仍取最低剩余（而非最高）
        let all_over = vec![
            window(Some(90.0), None, Some("%")),
            window(Some(95.0), None, Some("%")),
        ];
        assert_eq!(low_balance_breach(&all_over, 20), Some(5.0));
        // 余额型（无 total、非 %）数据不足 → 不触发
        let balance_only = vec![window(Some(3.0), None, Some("CNY"))];
        assert_eq!(low_balance_breach(&balance_only, 20), None);
        // 空数据不触发
        assert_eq!(low_balance_breach(&[], 20), None);
    }

    /// 契约：恢复判定——仅 `unit == "%"` 且 used 有限的窗口参与（金额或
    /// 可换算百分比的窗口既不参与也不阻断）；all-of 语义（所有相关窗口
    /// 剩余均 ≥ 阈值才恢复），返回最低剩余百分比（最保守的展示值）；
    /// 边界含等号（剩余恰达阈值算恢复）；无有效 % 窗口返回 None
    /// （不推断恢复）。
    #[test]
    fn balance_recovery_reached_contract() {
        let window =
            |used: Option<f64>, total: Option<f64>, unit: Option<&str>| quota_core::UsageData {
                used,
                total,
                unit: unit.map(Into::into),
                ..Default::default()
            };
        // 单窗口：剩余恰达阈值（边界 =，已用 95 → 剩余 5 ≥ 5）→ Some(5)
        let edge = vec![window(Some(95.0), None, Some("%"))];
        assert_eq!(balance_recovery_reached(&edge, 5), Some(5.0));
        // 剩余低于阈值（已用 95.5 → 剩余 4.5 < 5）→ 不恢复
        let below = vec![window(Some(95.5), None, Some("%"))];
        assert_eq!(balance_recovery_reached(&below, 5), None);
        // 多窗口 all-of：任一 % 窗口不达标即整体不恢复
        let mixed_windows = vec![
            window(Some(2.0), None, Some("%")),
            window(Some(50.0), None, Some("%")),
        ];
        assert_eq!(balance_recovery_reached(&mixed_windows, 95), None);
        // 全部达标返回最低剩余（5 → 剩余 95）
        let all_high = vec![
            window(Some(2.0), None, Some("%")),
            window(Some(5.0), None, Some("%")),
        ];
        assert_eq!(balance_recovery_reached(&all_high, 95), Some(95.0));
        // 金额窗口不参与也不阻断：% 窗口达标即恢复（金额任意，即使换算
        // 出已用 99% 也不影响恢复判定）
        let with_money = vec![
            window(Some(1.0), None, Some("%")),
            window(Some(99.0), Some(100.0), Some("CNY")),
        ];
        assert_eq!(balance_recovery_reached(&with_money, 95), Some(99.0));
        // 纯金额（可换算百分比）不参与 → None
        let money_only = vec![window(Some(1.0), Some(100.0), Some("CNY"))];
        assert_eq!(balance_recovery_reached(&money_only, 95), None);
        // 非 % 窗口的 used/total 换算值（unit None）同样不参与 → None
        let derived = vec![window(Some(1.0), Some(100.0), None)];
        assert_eq!(balance_recovery_reached(&derived, 95), None);
        // % 窗口但 used 缺失 → 无有效窗口 → None（数据无效不推断恢复）
        let no_used = vec![window(None, None, Some("%"))];
        assert_eq!(balance_recovery_reached(&no_used, 95), None);
        // % 窗口 used 缺失与有效窗口并存：仅有效窗口参与
        let partial_valid = vec![
            window(None, None, Some("%")),
            window(Some(3.0), None, Some("%")),
        ];
        assert_eq!(balance_recovery_reached(&partial_valid, 95), Some(97.0));
        // 空数据 → None
        assert_eq!(balance_recovery_reached(&[], 95), None);
        // used 超界（>100，超卖形态）：有限值参与判定，剩余为负自然不达标
        let oversold = vec![window(Some(120.0), None, Some("%"))];
        assert_eq!(balance_recovery_reached(&oversold, 95), None);
    }

    /// 契约：条目级提醒裁决——低额度（any-of，含换算，剩余口径）与恢复
    /// （% 窗口 all-of）互斥分派；合法阈值组合下 breach 与 reached 不可能
    /// 同时成立，breach 分支优先兜底（磁盘手改非法组合时低额度语义优先）；
    /// 恢复仅在「先前低额度 + 当前无 breach + 恢复达标」三条件齐备时
    /// 产生；持续高额度（从未低过）静默。LowNotify 携带最低达标剩余
    /// （T-21 翻转后与 Recovered 的 remaining_percent 同语义）。
    #[test]
    fn balance_alert_edge_contract() {
        use BalanceAlertAction::{LowNotify, LowReset, Recovered, Silent};
        // 首次低额度达标（剩余 15 ≤ 阈值）→ 通知（携带剩余值）
        assert!(matches!(
            balance_alert_edge(false, Some(15.0), None),
            LowNotify { remaining_percent } if remaining_percent == 15.0
        ));
        // 持续低额度静默（含换算窗口维持 breach）
        assert!(matches!(balance_alert_edge(true, Some(9.0), None), Silent));
        // 从未低额度的高额度（含恢复达标）静默——持续高额度不重复提醒
        assert!(matches!(
            balance_alert_edge(false, None, Some(96.0)),
            Silent
        ));
        // 先前低额度 + 回落至恢复线以上 → 恢复事件（携带最低剩余）
        assert!(matches!(
            balance_alert_edge(true, None, Some(96.0)),
            Recovered { remaining_percent } if remaining_percent == 96.0
        ));
        // 先前低额度 + 回落但未达恢复线（reached=None，如纯金额条目）→
        // 清除登记（与现有 Reset 语义一致），不广播恢复
        assert!(matches!(balance_alert_edge(true, None, None), LowReset));
        // 无低额度史 + 数据不足 → 不动
        assert!(matches!(balance_alert_edge(false, None, None), Silent));
        // 非法组合兜底：breach 与 reached 并存（磁盘手改阈值绕过校验）
        // → 低额度分支优先
        assert!(matches!(
            balance_alert_edge(false, Some(15.0), Some(10.0)),
            LowNotify { .. }
        ));
    }

    /// 契约：生命周期序列（低→高→低→高防重）——一次低额度只对应一次
    /// 恢复事件；持续高额度不重复；再入低额度后恢复可重新触发；设置
    /// 阈值变更不参与判定（裁决只在成功查询路径调用）。取值均为剩余
    /// 口径（T-21）。
    #[test]
    fn balance_alert_lifecycle_prevents_duplicate_recovery() {
        use BalanceAlertAction::{LowNotify, LowReset, Recovered, Silent};
        // 模拟条目登记状态在动作间的迁移（LowNotify/Recovered/LowReset
        // 之后由调用方更新登记，与 refetch_and_store 接线一致）
        let mut previously_low = false;
        // 高额度起步（从未低过）：恢复判定达标也静默
        assert!(matches!(
            balance_alert_edge(previously_low, None, Some(96.0)),
            Silent
        ));
        // 低（剩余 15）：首次达标 → 通知 + 登记
        match balance_alert_edge(previously_low, Some(15.0), None) {
            LowNotify { .. } => previously_low = true,
            other => panic!("首次达标应通知，实际 {other:?}"),
        }
        // 持续低（剩余 10）：静默
        assert!(matches!(
            balance_alert_edge(previously_low, Some(10.0), None),
            Silent
        ));
        // 高（剩余 96）：恢复事件一次 + 清登记
        match balance_alert_edge(previously_low, None, Some(96.0)) {
            Recovered { .. } => previously_low = false,
            other => panic!("恢复应产生事件，实际 {other:?}"),
        }
        // 持续高：不重复提醒
        assert!(matches!(
            balance_alert_edge(previously_low, None, Some(97.0)),
            Silent
        ));
        // 再低（剩余 12）：重新通知 + 登记
        match balance_alert_edge(previously_low, Some(12.0), None) {
            LowNotify { .. } => previously_low = true,
            other => panic!("再入低额度应重新通知，实际 {other:?}"),
        }
        // 再高：恢复可重新触发（低→高→低→高防重不误伤第二次恢复）
        assert!(matches!(
            balance_alert_edge(previously_low, None, Some(95.0)),
            Recovered { .. }
        ));
        // 数据不足回落：清登记不广播（下次达标重新走通知）
        previously_low = true;
        assert!(matches!(
            balance_alert_edge(previously_low, None, None),
            LowReset
        ));
    }

    #[test]
    fn android_blocks_native_providers_that_require_desktop_cli_files() {
        assert!(mobile_cli_provider_blocked("android", "claude"));
        assert!(mobile_cli_provider_blocked("android", "codex"));
        assert!(mobile_cli_provider_blocked("android", "antigravity"));
        assert!(!mobile_cli_provider_blocked("android", "deepseek"));
        assert!(!mobile_cli_provider_blocked("windows", "claude"));
        assert!(!mobile_cli_provider_blocked("windows", "antigravity"));

        assert!(
            Lang::Zh
                .err_mobile_provider_credentials("antigravity")
                .contains("桌面客户端")
        );
        assert!(
            Lang::En
                .err_mobile_provider_credentials("antigravity")
                .contains("desktop client")
        );
        assert!(
            Lang::Zh
                .err_mobile_provider_credentials("claude")
                .contains("CLI")
        );
    }

    /// 契约：写入收口——桌面客户端/CLI 平台绝不保存明文 API key，Android 拒绝新建受限平台并放行既有条目的管理。
    #[test]
    fn write_policy_rejects_cli_keys_and_android_creation() {
        let mut ag = entry("ag1");
        ag.kind = ProviderKind::Native {
            provider: "antigravity".into(),
        };
        assert!(
            enforce_provider_write_policy("windows", &ag, None, Some("sk-bad"), None, Lang::Zh)
                .is_err()
        );
        assert!(
            enforce_provider_write_policy("windows", &ag, None, None, Some("sec2"), Lang::Zh)
                .is_err()
        );
        assert!(enforce_provider_write_policy("windows", &ag, None, None, None, Lang::Zh).is_ok());

        // Android 禁止新建，但放行存量同款条目启停/维护（无 key）
        assert!(enforce_provider_write_policy("android", &ag, None, None, None, Lang::Zh).is_err());
        assert!(
            enforce_provider_write_policy("android", &ag, Some(&ag), None, None, Lang::Zh).is_ok()
        );
        assert!(
            enforce_provider_write_policy(
                "android",
                &ag,
                Some(&ag),
                Some("sk-bad"),
                None,
                Lang::Zh
            )
            .is_err()
        );
    }

    /// 契约：多池部分结果（`incomplete: true` 或先前低于恢复阈值的有名窗口消失）禁止误报恢复或提前清掉登记。
    #[test]
    fn incomplete_or_missing_breached_window_blocks_false_recovery() {
        let win_ok = |name: &str, used: f64| UsageData {
            plan_name: Some(name.into()),
            used: Some(used),
            unit: Some("%".into()),
            ..Default::default()
        };
        let win_low = |name: &str, used: f64| win_ok(name, used);

        // 先前：Gemini 80% 剩余，Claude / GPT 10% 剩余（曾触低额度）
        let prev = vec![
            win_ok("Antigravity（Gemini · 5h）", 20.0),
            win_low("Antigravity（Claude / GPT · 5h）", 90.0),
        ];
        // 新一轮只返回 Gemini（95% 剩余），Claude / GPT 缺失 → 必须保持 Silent，不误报恢复
        let next_missing = vec![win_ok("Antigravity（Gemini · 5h）", 5.0)];
        assert!(matches!(
            resolve_balance_alert_action(true, Some(&prev), &next_missing, 20, 90),
            BalanceAlertAction::Silent
        ));

        // 显式携带 incomplete: true 时即便当前没缺已知名字也不触发恢复
        let mut incomplete_row = win_ok("Antigravity（Gemini · 5h）", 5.0);
        incomplete_row.extra = Some(serde_json::json!({ "incomplete": true }));
        assert!(matches!(
            resolve_balance_alert_action(true, None, &[incomplete_row], 20, 90),
            BalanceAlertAction::Silent
        ));

        // 完整返回且全部 ≥ 恢复线 → 正常触发 Recovered
        let full_ok = vec![
            win_ok("Antigravity（Gemini · 5h）", 5.0),
            win_ok("Antigravity（Claude / GPT · 5h）", 8.0),
        ];
        assert!(matches!(
            resolve_balance_alert_action(true, Some(&prev), &full_ok, 20, 90),
            BalanceAlertAction::Recovered { .. }
        ));

        // Round 2 #9：同一窗口连续多轮缺失（覆盖 prev_data 后 + 后台传 prev_data=None）仍禁止误报恢复，
        // 直到受监控窗口实际以 ≥ 恢复阈值重新出现
        let tracker_id = "ag-consec-missing-test";
        let tracker_entry = antigravity_entry(tracker_id);
        {
            crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .remove(tracker_id);
            crate::state::LOW_BALANCE_WINDOWS
                .lock()
                .unwrap()
                .remove(tracker_id);
        }
        let mut ag_gemini = win_ok("Antigravity（Gemini · 5h）", 20.0);
        ag_gemini.extra = Some(serde_json::json!({
            "window_key_contract": "quota-core/v1",
            "window_key": "Antigravity::gemini::5h"
        }));
        let mut ag_claude_low = win_low("Antigravity（Claude / GPT · 5h）", 90.0);
        ag_claude_low.extra = Some(serde_json::json!({
            "window_key_contract": "quota-core/v1",
            "window_key": "Antigravity::claude::5h"
        }));
        // 第 0 轮：触发低额度，记录受监控窗口 Antigravity::claude::5h
        let (a0, tracked0, _) = evaluate_and_record_balance_alert(
            &tracker_entry,
            None,
            &[ag_gemini.clone(), ag_claude_low],
            20,
            90,
        );
        assert!(matches!(a0, BalanceAlertAction::LowNotify { .. }));
        assert!(tracked0.contains("Antigravity::claude::5h"));

        // 第 1 轮（缺 Claude，且新快照覆盖了 prev_data）：必须 Silent，并保留跟踪窗口
        let mut ag_gemini_hi = ag_gemini.clone();
        ag_gemini_hi.used = Some(5.0);
        let (a1, tracked1, _) = evaluate_and_record_balance_alert(
            &tracker_entry,
            None,
            std::slice::from_ref(&ag_gemini_hi),
            20,
            90,
        );
        assert!(matches!(a1, BalanceAlertAction::Silent));
        assert!(tracked1.contains("Antigravity::claude::5h"));

        // 第 2 轮（连续第二次仍缺 Claude，prev_data 为只剩 Gemini 的上一轮结果；以及后台 prev=None）：仍必须 Silent
        let (a2, tracked2, _) = evaluate_and_record_balance_alert(
            &tracker_entry,
            Some(std::slice::from_ref(&ag_gemini_hi)),
            std::slice::from_ref(&ag_gemini_hi),
            20,
            90,
        );
        assert!(matches!(a2, BalanceAlertAction::Silent));
        assert!(tracked2.contains("Antigravity::claude::5h"));

        // 模拟跨进程持久化往返：落盘后清空内存再 hydrate，后台 Worker（prev=None）仍保留跟踪窗口并阻止误恢复
        let tmp_alert =
            std::env::temp_dir().join(format!("qt-alert-consec-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&tmp_alert);
        crate::alert_state::commit_low_edge_with_windows(
            &tmp_alert,
            &[tracker_id],
            &[],
            Some((tracker_id, &tracked2)),
            None,
        )
        .unwrap();
        {
            crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .remove(tracker_id);
            crate::state::LOW_BALANCE_WINDOWS
                .lock()
                .unwrap()
                .remove(tracker_id);
        }
        crate::alert_state::hydrate_low_balance_notified(&tmp_alert);
        let _ = std::fs::remove_file(&tmp_alert);

        let (a3, _, _) = evaluate_and_record_balance_alert(
            &tracker_entry,
            None,
            std::slice::from_ref(&ag_gemini_hi),
            20,
            90,
        );
        assert!(matches!(a3, BalanceAlertAction::Silent));

        // 第 4 轮：Claude 实际返回并 ≥ 恢复线 → 此时才合法触发 Recovered 并清空跟踪集
        let mut ag_claude_ok = win_ok("Antigravity（Claude / GPT · 5h）", 5.0);
        ag_claude_ok.extra = Some(serde_json::json!({
            "window_key_contract": "quota-core/v1",
            "window_key": "Antigravity::claude::5h"
        }));
        let (a4, tracked4, _) = evaluate_and_record_balance_alert(
            &tracker_entry,
            Some(std::slice::from_ref(&ag_gemini_hi)),
            &[ag_gemini_hi.clone(), ag_claude_ok],
            20,
            90,
        );
        assert!(matches!(a4, BalanceAlertAction::Recovered { .. }));
        assert!(tracked4.is_empty());

        // Round 3 #9（显式停用窗口解除跟踪，但不发虚假恢复通知）：
        let dis_id = "ag-disabled-window-test";
        let dis_provider = antigravity_entry(dis_id);
        {
            crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .remove(dis_id);
            crate::state::LOW_BALANCE_WINDOWS
                .lock()
                .unwrap()
                .remove(dis_id);
        }
        let mut ag_claude_low2 = win_low("Antigravity（Claude / GPT · 5h）", 90.0);
        ag_claude_low2.extra = Some(serde_json::json!({
            "window_key_contract": "quota-core/v1",
            "window_key": "Antigravity::claude::5h"
        }));
        let tmp_dis =
            std::env::temp_dir().join(format!("qt-alert-disabled-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&tmp_dis);
        let d0 = evaluate_and_commit_balance_alert(
            &tmp_dis,
            "",
            &dis_provider,
            None,
            None,
            &[ag_gemini_hi.clone(), ag_claude_low2],
            20,
            90,
        );
        assert!(matches!(d0, BalanceAlertAction::LowNotify { .. }));
        // 上游显式停用 claude 池（仅返回健康 gemini + disabled_pool_ids: ["claude"]）→ 静默 LowReset 而非 Recovered
        let mut ag_gemini_with_disabled = ag_gemini_hi.clone();
        ag_gemini_with_disabled.extra = Some(serde_json::json!({
            "window_key_contract": "quota-core/v1",
            "window_key": "Antigravity::gemini::5h",
            "disabled_pool_ids": ["claude"]
        }));
        let d1 = evaluate_and_commit_balance_alert(
            &tmp_dis,
            "",
            &dis_provider,
            None,
            Some(&[ag_gemini_hi.clone()]),
            std::slice::from_ref(&ag_gemini_with_disabled),
            20,
            90,
        );
        assert!(
            matches!(d1, BalanceAlertAction::LowReset),
            "停用原低额窗口不得发 Recovered，且应退出永久锁死：{d1:?}"
        );
        assert!(
            !crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .contains(dis_id)
        );
        // 之后若 gemini 真低额，可正常重新触发 LowNotify
        let mut ag_gemini_drop = win_low("Antigravity（Gemini · 5h）", 90.0);
        ag_gemini_drop.extra = Some(serde_json::json!({
            "window_key_contract": "quota-core/v1",
            "window_key": "Antigravity::gemini::5h"
        }));
        let d2 = evaluate_and_commit_balance_alert(
            &tmp_dis,
            "",
            &dis_provider,
            None,
            Some(std::slice::from_ref(&ag_gemini_with_disabled)),
            std::slice::from_ref(&ag_gemini_drop),
            20,
            90,
        );
        assert!(matches!(d2, BalanceAlertAction::LowNotify { .. }));
        // Round 4 #9：停用清掉最后一个跟踪键且同轮伴随 incomplete: true 时，必须立即静默 LowReset，不得遗留低额态导致下一轮误报恢复
        let mut ag_other_healthy = win_low("Antigravity（Other · 5h）", 2.0);
        ag_other_healthy.extra = Some(serde_json::json!({
            "window_key_contract": "quota-core/v1",
            "window_key": "Antigravity::other::5h",
            "incomplete": true,
            "disabled_pool_ids": ["gemini"]
        }));
        let d3 = evaluate_and_commit_balance_alert(
            &tmp_dis,
            "",
            &dis_provider,
            None,
            Some(std::slice::from_ref(&ag_gemini_drop)),
            std::slice::from_ref(&ag_other_healthy),
            20,
            90,
        );
        assert!(
            matches!(d3, BalanceAlertAction::LowReset),
            "停用清掉唯一跟踪键即便同轮有 incomplete 也不得锁死低额态：{d3:?}"
        );
        assert!(
            !crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .contains(dis_id)
        );
        // 下一轮恢复健康也不得误发 Recovered
        let d4 = evaluate_and_commit_balance_alert(
            &tmp_dis,
            "",
            &dis_provider,
            None,
            Some(std::slice::from_ref(&ag_other_healthy)),
            std::slice::from_ref(&ag_gemini_hi),
            20,
            90,
        );
        assert!(
            matches!(d4, BalanceAlertAction::Silent),
            "停用复位后的健康轮不得误报 Recovered：{d4:?}"
        );

        // 全停用哨兵行（is_valid: Some(false) + disabled_pool_ids）到达成功通路同样执行静默 LowReset
        let _d5 = evaluate_and_commit_balance_alert(
            &tmp_dis,
            "",
            &dis_provider,
            None,
            None,
            std::slice::from_ref(&ag_gemini_drop),
            20,
            90,
        );
        let all_disabled_sentinel = quota_core::UsageData {
            plan_name: Some("Antigravity".into()),
            is_valid: Some(false),
            invalid_message: Some("额度窗口已停用".into()),
            extra: Some(serde_json::json!({
                "disabled_only": true,
                "disabled_pool_ids": ["gemini"],
            })),
            ..Default::default()
        };
        let d6 = evaluate_and_commit_balance_alert(
            &tmp_dis,
            "",
            &dis_provider,
            None,
            Some(std::slice::from_ref(&ag_gemini_drop)),
            &[all_disabled_sentinel],
            20,
            90,
        );
        assert!(
            matches!(d6, BalanceAlertAction::LowReset),
            "全停用哨兵行必须静默复位低额态：{d6:?}"
        );
        let d7 = evaluate_and_commit_balance_alert(
            &tmp_dis,
            "",
            &dis_provider,
            None,
            None,
            std::slice::from_ref(&ag_gemini_hi),
            20,
            90,
        );
        assert!(
            matches!(d7, BalanceAlertAction::Silent),
            "全停用复位后的下一轮健康恢复不得误发通知：{d7:?}"
        );
        {
            crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .remove(dis_id);
            crate::state::LOW_BALANCE_WINDOWS
                .lock()
                .unwrap()
                .remove(dis_id);
        }
        let _ = std::fs::remove_file(&tmp_dis);

        // Round 3 #9（并发落盘串行化）：多线程并发写入同一 alert_state.json 不得丢掉任一条目的 low_windows
        let tmp_conc =
            std::env::temp_dir().join(format!("qt-alert-conc-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&tmp_conc);
        let ids = ["ag-conc-1", "ag-conc-2", "ag-conc-3", "ag-conc-4"];
        for cid in ids {
            crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .remove(cid);
            crate::state::LOW_BALANCE_WINDOWS
                .lock()
                .unwrap()
                .remove(cid);
        }
        std::thread::scope(|scope| {
            for cid in ids {
                let path = tmp_conc.clone();
                scope.spawn(move || {
                    let mut low_w = win_low("Antigravity（Claude / GPT · week）", 92.0);
                    low_w.extra = Some(serde_json::json!({
                        "window_key_contract": "quota-core/v1",
                        "window_key": format!("Antigravity::{cid}::week")
                    }));
                    let action = evaluate_and_commit_balance_alert(
                        &path,
                        "",
                        &entry(cid),
                        None,
                        None,
                        &[low_w],
                        20,
                        90,
                    );
                    assert!(matches!(action, BalanceAlertAction::LowNotify { .. }));
                });
            }
        });
        // 清理内存后再从盘灌入：全部 4 条目的登记与各自低额度窗口必须完整保留
        for cid in ids {
            crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .remove(cid);
            crate::state::LOW_BALANCE_WINDOWS
                .lock()
                .unwrap()
                .remove(cid);
        }
        crate::alert_state::hydrate_low_balance_notified(&tmp_conc);
        {
            let notified = crate::state::LOW_BALANCE_NOTIFIED.lock().unwrap();
            let wins = crate::state::LOW_BALANCE_WINDOWS.lock().unwrap();
            for cid in ids {
                assert!(notified.contains(cid), "{cid} 登记在并发落盘后丢失");
                assert!(
                    wins.get(cid)
                        .is_some_and(|s| s.contains(&format!("Antigravity::{cid}::week"))),
                    "{cid} 的受监控窗口在并发落盘后丢失"
                );
            }
        }
        for cid in ids {
            crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .remove(cid);
            crate::state::LOW_BALANCE_WINDOWS
                .lock()
                .unwrap()
                .remove(cid);
        }
        let _ = std::fs::remove_file(&tmp_conc);
    }

    #[test]
    fn desktop_only_commands_are_blocked_on_mobile_targets() {
        assert!(!is_desktop_platform("android"));
        assert!(!is_desktop_platform("ios"));
        assert!(is_desktop_platform("windows"));
        assert!(is_desktop_platform("linux"));
    }

    /// 契约：守卫分层——更新「检测」对 Android 放行（2026-08-29 手动检测
    /// 口径），安装/打开目录仍永久桌面（Play 红线的代码面表达）。
    #[test]
    fn update_check_guard_is_looser_than_install_guard_on_android() {
        assert!(update_check_supported("android"));
        assert!(!update_check_supported("ios"));
        assert!(update_check_supported("windows"));
        assert!(update_check_supported("linux"));
        // 分层差异本身即契约：检测放行 ≠ 桌面专属命令放行
        assert_ne!(
            update_check_supported("android"),
            is_desktop_platform("android")
        );
    }
    use quota_core::{InMemoryStore, UsageData};

    fn entry(id: &str) -> ProviderEntry {
        ProviderEntry {
            id: id.into(),
            name: "测试".into(),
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

    fn antigravity_entry(id: &str) -> ProviderEntry {
        ProviderEntry {
            kind: ProviderKind::Native {
                provider: "antigravity".into(),
            },
            ..entry(id)
        }
    }

    fn transfer_path(tag: &str, name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "quota-desktop-transfer-{tag}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    /// 既有无 options 导入入口的等价选项：整体替换 + 无口令（旧调用方
    /// 兼容语义，见 import_configuration 命令的缺省分支）。
    fn legacy_overwrite_options() -> quota_core::ImportOptions {
        quota_core::ImportOptions {
            password: None,
            strategy: quota_core::ImportStrategy::Overwrite,
        }
    }

    /// AI 调试契约：返回真实存在的 CLI 绝对路径；开发同目录优先，安装包资源兜底。
    /// 文件名按平台拼接 EXE_SUFFIX（Linux 无后缀），保证跨矩阵确定性。
    #[test]
    fn resolves_existing_quota_cli_path() {
        let cli_name = format!("quota{}", std::env::consts::EXE_SUFFIX);
        let current_exe = transfer_path(
            "assist-cli",
            &format!("app/quota-desktop{}", std::env::consts::EXE_SUFFIX),
        );
        let dev_cli = current_exe.with_file_name(&cli_name);
        std::fs::create_dir_all(current_exe.parent().unwrap()).unwrap();
        std::fs::write(&dev_cli, b"dev-cli").unwrap();

        let resource_dir = transfer_path("assist-cli", "resources");
        let bundled_cli = resource_dir.join("bin").join(&cli_name);
        std::fs::create_dir_all(bundled_cli.parent().unwrap()).unwrap();
        std::fs::write(&bundled_cli, b"bundled-cli").unwrap();

        assert_eq!(
            resolve_quota_cli_path_from(&current_exe, Some(&resource_dir)).unwrap(),
            dev_cli.canonicalize().unwrap()
        );
        std::fs::remove_file(&dev_cli).unwrap();
        assert_eq!(
            resolve_quota_cli_path_from(&current_exe, Some(&resource_dir)).unwrap(),
            bundled_cli.canonicalize().unwrap()
        );
    }

    /// 契约：PATH 回退排除 Windows 系统目录（System32 自带同名 NTFS 配额
    /// 工具 quota.exe，不得被当作本软件 CLI 拼进 Agent 提示词）。
    #[test]
    #[cfg(windows)]
    fn system_dirs_are_excluded_from_path_fallback() {
        assert!(is_system_dir(std::path::Path::new("C:\\Windows\\System32")));
        assert!(is_system_dir(std::path::Path::new("C:\\WINDOWS\\SYSWOW64")));
        assert!(!is_system_dir(std::path::Path::new("D:\\Tools\\bin")));
        assert!(!is_system_dir(std::path::Path::new(
            "D:\\Apps\\System32Tools"
        )));
    }

    /// 重排校验契约：ids 与现有条目集合一致且无重复才放行——并发增删、
    /// 缺项/多项/重复/空表一律拒绝，由前端 refetch 恢复真实状态。
    #[test]
    fn validate_reorder_ids_accepts_exact_match_only() {
        let existing = ["a", "b", "c"];
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(validate_reorder_ids(&existing, &ids(&["c", "a", "b"])));
        assert!(validate_reorder_ids(&existing, &ids(&["a", "b", "c"])));
        assert!(!validate_reorder_ids(&existing, &ids(&["a", "b"])));
        assert!(!validate_reorder_ids(
            &existing,
            &ids(&["a", "b", "c", "d"])
        ));
        assert!(!validate_reorder_ids(&existing, &ids(&["a", "b", "d"])));
        assert!(!validate_reorder_ids(&existing, &ids(&["a", "a", "b"])));
        assert!(!validate_reorder_ids(&[], &ids(&["a"])));
        assert!(validate_reorder_ids(&[], &ids(&[])));
    }

    /// 重排契约：每个条目挪到其 id 在 ids 中的位次（稳定、全量、可逆）。
    #[test]
    fn reorder_providers_in_place_moves_entries_to_given_order() {
        let mut providers = vec![entry("a"), entry("b"), entry("c")];
        let ids = vec!["c".to_string(), "a".to_string(), "b".to_string()];
        reorder_providers_in_place(&mut providers, &ids);
        let order: Vec<&str> = providers.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(order, ["c", "a", "b"]);

        // 同序重排幂等（no-op）；随后的显式逆置换才恢复原序
        reorder_providers_in_place(&mut providers, &ids);
        let order: Vec<&str> = providers.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(order, ["c", "a", "b"]);
        let back = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        reorder_providers_in_place(&mut providers, &back);
        let order: Vec<&str> = providers.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(order, ["a", "b", "c"]);
    }

    #[tokio::test(start_paused = true)]
    async fn pending_order_coalesces_300ms_and_close_or_exit_drains_once() {
        let path = transfer_path("trailing-order", "backup.qtray-export");
        let _sandbox = SandboxDir(path.parent().unwrap().to_owned());
        let state = make_sandbox_state(path.parent().unwrap());
        let cfg = AppConfig {
            providers: vec![entry("a"), entry("b"), entry("c")],
            ..Default::default()
        };
        cfg.save(&state.paths.config()).unwrap();
        let schedule = |order: [&str; 3]| {
            schedule_order(&state, order.map(str::to_owned).to_vec(), None).unwrap()
        };
        let ids = || {
            AppConfig::load(&state.paths.config())
                .unwrap()
                .providers
                .into_iter()
                .map(|p| p.id)
                .collect::<Vec<_>>()
        };
        schedule(["b", "a", "c"]);
        tokio::time::advance(std::time::Duration::from_millis(299)).await;
        schedule(["b", "c", "a"]);
        tokio::time::advance(std::time::Duration::from_millis(299)).await;
        assert!(!drain_order(&state, false).unwrap());
        assert_eq!(ids(), ["a", "b", "c"]);
        tokio::time::advance(std::time::Duration::from_millis(1)).await;
        assert!(drain_order(&state, false).unwrap());
        assert_eq!(ids(), ["b", "c", "a"]);
        schedule(["c", "a", "b"]);
        assert!(
            drain_order(&state, true).unwrap(),
            "关窗或显式退出不等待定时器"
        );
        assert!(!drain_order(&state, true).unwrap(), "退出跟随关窗时不重写");
        assert_eq!(ids(), ["c", "a", "b"]);

        quota_core::export_config_to_path_with_options(
            &cfg,
            &state.vault,
            None,
            None,
            &quota_core::ExportOptions::Convenient,
            &path,
        )
        .unwrap();
        schedule(["b", "a", "c"]);
        apply_import_at_with_barrier(
            &state,
            &path,
            &quota_core::ImportOptions {
                strategy: quota_core::ImportStrategy::Overwrite,
                password: None,
            },
        )
        .unwrap();
        assert!(!drain_order(&state, true).unwrap());
        assert_eq!(ids(), ["a", "b", "c"], "同 ID 的覆盖导入也废弃旧序");
        schedule(["c", "b", "a"]);
        let mut edited = cfg;
        edited.providers.swap(0, 1);
        edited.save(&state.paths.config()).unwrap();
        assert!(drain_order(&state, true).is_err());
        assert_eq!(ids(), ["b", "a", "c"], "不覆盖外部 CLI 的改动");
        // 未提供起拖基线的旧调用方：保留接单时的配置快照校验，同 ID 换账户也拒写。
        schedule(["a", "c", "b"]);
        edited.providers[0].base_url = Some("https://new-source.invalid".into());
        edited.save(&state.paths.config()).unwrap();
        assert!(
            drain_order(&state, true).is_err(),
            "旧调用不能重排已换源条目"
        );
        assert_eq!(
            AppConfig::load(&state.paths.config()).unwrap().providers,
            edited.providers
        );
    }

    /// 单条目重排为恒等操作（卡片数为 1 时前端不会发起，防御性契约）。
    #[test]
    fn round2_empty_order_skips_barrier_and_drag_base_precedes_ipc() {
        let path = transfer_path("round2-order", "config.json");
        let _dir = SandboxDir(path.parent().unwrap().into());
        let state = make_sandbox_state(&_dir.0);
        let held = state.commit_guard.barrier.write().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let other = state.clone();
        let thread = std::thread::spawn(move || tx.send(drain_order(&other, true)).ok());
        let drained = rx.recv_timeout(std::time::Duration::from_secs(2));
        drop(held);
        thread.join().unwrap();
        assert_eq!(drained.unwrap(), Ok(false));
        let cfg = AppConfig {
            providers: ["b", "a", "c"].map(entry).to_vec(),
            ..Default::default()
        };
        cfg.save(&path).unwrap();
        let ids = |a: [&str; 3]| a.map(str::to_owned).to_vec();
        let scheduled = schedule_order(&state, ids(["c", "b", "a"]), Some(ids(["a", "b", "c"])));
        assert!(scheduled.is_err() || drain_order(&state, true).is_err());
        assert_eq!(AppConfig::load(&path).unwrap().providers, cfg.providers);
    }

    #[test]
    fn reorder_providers_in_place_single_entry_is_noop() {
        let mut providers = vec![entry("only")];
        reorder_providers_in_place(&mut providers, &["only".to_string()]);
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].id, "only");
    }

    #[test]
    fn history_query_helper_filters_provider_and_start_time() {
        let store = quota_core::HistoryStore::open_in_memory().unwrap();
        store
            .merge_rows(&[
                quota_core::HistoryExportRow {
                    provider_id: "p1".into(),
                    window_key: "five_hour".into(),
                    sampled_at: 1_000,
                    used: Some(10.0),
                    remaining: Some(90.0),
                    total: Some(100.0),
                    unit: Some("%".into()),
                },
                quota_core::HistoryExportRow {
                    provider_id: "p1".into(),
                    window_key: "five_hour".into(),
                    sampled_at: 2_000,
                    used: Some(20.0),
                    remaining: Some(80.0),
                    total: Some(100.0),
                    unit: Some("%".into()),
                },
                quota_core::HistoryExportRow {
                    provider_id: "p2".into(),
                    window_key: "balance".into(),
                    sampled_at: 3_000,
                    used: None,
                    remaining: Some(42.0),
                    total: None,
                    unit: Some("CNY".into()),
                },
            ])
            .unwrap();

        let points = get_history_from_store(&store, "p1", 1_500).unwrap();
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].sampled_at, 2_000);
        assert_eq!(points[0].window_key, "five_hour");
    }

    #[test]
    fn transfer_helpers_rewrap_credentials_for_destination_vault() {
        let source_vault = Vault::open(&InMemoryStore::new()).unwrap();
        let target_vault = Vault::open(&InMemoryStore::new()).unwrap();
        let source_path = transfer_path("roundtrip", "source.json");
        let target_path = transfer_path("roundtrip", "target.json");
        let bundle = transfer_path("roundtrip", "backup.qtray-export");
        let mut source_entry = entry("p1");
        source_entry.tray_window = Some("quota#2".into());
        source_entry
            .set_api_key(&source_vault, "sk-desktop-transfer")
            .unwrap();
        AppConfig {
            providers: vec![source_entry],
            custom_models: Default::default(),
        }
        .save(&source_path)
        .unwrap();

        let comparison = vec![quota_core::UsageComparisonSeries {
            provider_id: "p1".into(),
            window_key: "w0".into(),
            color_slot: 0,
            metric: None,
        }];
        export_configuration_at(
            &source_path,
            &bundle,
            &source_vault,
            None,
            Some(&comparison),
            &quota_core::ExportOptions::Convenient,
        )
        .unwrap();
        let imported = import_configuration_at(
            &bundle,
            &target_path,
            &target_vault,
            &legacy_overwrite_options(),
        )
        .unwrap();
        assert_eq!(imported.config.providers.len(), 1);
        assert_eq!(
            imported.config.providers[0].tray_window.as_deref(),
            Some("quota#2")
        );
        assert_eq!(imported.usage_comparison_series, Some(comparison));
        assert_eq!(
            imported.config.providers[0]
                .credentials(&target_vault)
                .unwrap()
                .api_key
                .as_str(),
            "sk-desktop-transfer"
        );
        assert_eq!(AppConfig::load(&target_path).unwrap(), imported.config);
        let _ = std::fs::remove_dir_all(source_path.parent().unwrap());
    }

    /// 契约：迁移包携带历史行（v2 信封），导出→导入后由调用方合并进
    /// 目标库（IPC 层 import_configuration 接线）。
    #[test]
    fn transfer_helpers_carry_history_rows() {
        let source_vault = Vault::open(&InMemoryStore::new()).unwrap();
        let target_vault = Vault::open(&InMemoryStore::new()).unwrap();
        let source_path = transfer_path("history", "source.json");
        let target_path = transfer_path("history", "target.json");
        let bundle = transfer_path("history", "backup.qtray-export");
        AppConfig {
            providers: vec![entry("p1")],
            custom_models: Default::default(),
        }
        .save(&source_path)
        .unwrap();

        let rows = vec![quota_core::HistoryExportRow {
            provider_id: "p1".into(),
            window_key: "five_hour".into(),
            sampled_at: 1_700_000_000_000,
            used: Some(10.0),
            remaining: Some(90.0),
            total: Some(100.0),
            unit: Some("%".into()),
        }];
        export_configuration_at(
            &source_path,
            &bundle,
            &source_vault,
            Some(&rows),
            None,
            &quota_core::ExportOptions::Convenient,
        )
        .unwrap();
        let imported = import_configuration_at(
            &bundle,
            &target_path,
            &target_vault,
            &legacy_overwrite_options(),
        )
        .unwrap();
        assert_eq!(imported.history.as_deref(), Some(rows.as_slice()));

        // 模拟 IPC 层合并：临时历史库 merge 后可查
        let db = transfer_path("history", "history.db");
        let store = quota_core::HistoryStore::open(&db).unwrap();
        store
            .merge_rows(imported.history.as_deref().unwrap())
            .unwrap();
        assert_eq!(store.range("p1", 0).unwrap().len(), 1);
        // Windows 上句柄存活时删除会失败，先释放再清理
        drop(store);
        let _ = std::fs::remove_dir_all(source_path.parent().unwrap());
        let _ = std::fs::remove_dir_all(target_path.parent().unwrap());
    }

    /// 契约（T-16）：IPC 层透传导出档位——密码档包不带口令无法按便捷档
    /// 导入（确定性错误、不落配置），带口令可完整往返；短口令在导出侧
    /// 即被确定性拒绝（前端校验之外的兜底防线）。
    #[test]
    fn transfer_helpers_password_mode_roundtrip() {
        let source_vault = Vault::open(&InMemoryStore::new()).unwrap();
        let target_vault = Vault::open(&InMemoryStore::new()).unwrap();
        let source_path = transfer_path("password-mode", "source.json");
        let target_path = transfer_path("password-mode-target", "target.json");
        let bundle = transfer_path("password-mode", "backup.qtray-export");
        let mut source_entry = entry("p1");
        source_entry
            .set_api_key(&source_vault, "sk-password-export")
            .unwrap();
        AppConfig {
            providers: vec![source_entry],
            custom_models: Default::default(),
        }
        .save(&source_path)
        .unwrap();

        let short = quota_core::ExportOptions::Password {
            password: "1234567".into(),
        };
        let err = export_configuration_at(&source_path, &bundle, &source_vault, None, None, &short)
            .unwrap_err();
        assert_eq!(err, "备份密码至少需要 8 个字符");

        let options = quota_core::ExportOptions::Password {
            password: "12345678".into(),
        };
        export_configuration_at(&source_path, &bundle, &source_vault, None, None, &options)
            .unwrap();

        // 密码档包不带口令导入：确定性拒绝（导入 options 接线属导入模态
        // 工单，此处经 core options API 验证容器确按密码档编码）
        let err = import_configuration_at(
            &bundle,
            &target_path,
            &target_vault,
            &legacy_overwrite_options(),
        )
        .unwrap_err();
        assert_eq!(
            err,
            quota_core::ConfigTransferError::PasswordRequired.to_string()
        );
        assert!(!target_path.exists());

        let imported = quota_core::import_config_to_path_with_options(
            &bundle,
            &target_vault,
            &quota_core::ImportOptions {
                password: Some("12345678".into()),
                strategy: quota_core::ImportStrategy::Overwrite,
            },
            &target_path,
        )
        .unwrap();
        assert_eq!(imported.config.providers.len(), 1);
        assert_eq!(
            imported.config.providers[0]
                .credentials(&target_vault)
                .unwrap()
                .api_key
                .as_str(),
            "sk-password-export"
        );
        let _ = std::fs::remove_dir_all(source_path.parent().unwrap());
        let _ = std::fs::remove_dir_all(target_path.parent().unwrap());
    }

    #[test]
    fn transfer_helper_failure_preserves_existing_configuration() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let config_path = transfer_path("failure", "config.json");
        let bundle = transfer_path("failure", "bad.qtray-export");
        let existing = AppConfig {
            providers: vec![entry("keep")],
            custom_models: Default::default(),
        };
        existing.save(&config_path).unwrap();
        std::fs::write(&bundle, b"not a transfer package").unwrap();

        assert!(
            import_configuration_at(&bundle, &config_path, &vault, &legacy_overwrite_options())
                .is_err()
        );
        assert_eq!(AppConfig::load(&config_path).unwrap(), existing);
        let _ = std::fs::remove_dir_all(config_path.parent().unwrap());
    }

    /// 契约（T-17）：inspect 只读识别三代容器与档位（导入模态文件信息卡
    /// 的数据源）——v3 两档经真实导出产物识别，v1/v2 经手工头部识别
    /// （inspect 不解密，头部自足）；坏文件透传 core 中文错误文案。
    #[test]
    fn transfer_helpers_inspect_identifies_generations_and_modes() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let config_path = transfer_path("inspect", "config.json");
        AppConfig::default().save(&config_path).unwrap();
        let convenient = transfer_path("inspect", "convenient.qtray-export");
        let password = transfer_path("inspect", "password.qtray-export");
        export_configuration_at(
            &config_path,
            &convenient,
            &vault,
            None,
            None,
            &quota_core::ExportOptions::Convenient,
        )
        .unwrap();
        export_configuration_at(
            &config_path,
            &password,
            &vault,
            None,
            None,
            &quota_core::ExportOptions::Password {
                password: "12345678".into(),
            },
        )
        .unwrap();
        assert_eq!(
            inspect_transfer_package_at(&convenient).unwrap(),
            quota_core::TransferContainerInfo {
                version: 3,
                mode: quota_core::TransferMode::Convenient,
            }
        );
        assert_eq!(
            inspect_transfer_package_at(&password).unwrap(),
            quota_core::TransferContainerInfo {
                version: 3,
                mode: quota_core::TransferMode::Password,
            }
        );

        // v1/v2 手工容器（魔数+版本+32B 密钥+载荷长度+载荷）：恒报便捷档
        let legacy = transfer_path("inspect", "legacy.qtray-export");
        for version in [1_u16, 2] {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(b"QTRAYCFG");
            bytes.extend_from_slice(&version.to_be_bytes());
            bytes.extend_from_slice(&[7_u8; 32]);
            bytes.extend_from_slice(&8_u32.to_be_bytes());
            bytes.extend_from_slice(b"payload!");
            std::fs::write(&legacy, bytes).unwrap();
            assert_eq!(
                inspect_transfer_package_at(&legacy).unwrap(),
                quota_core::TransferContainerInfo {
                    version,
                    mode: quota_core::TransferMode::Convenient,
                }
            );
        }

        let bad = transfer_path("inspect", "bad.qtray-export");
        std::fs::write(&bad, b"not a package").unwrap();
        assert!(!inspect_transfer_package_at(&bad).unwrap_err().is_empty());
        assert!(
            inspect_transfer_package_at(&transfer_path("inspect", "missing.qtray-export")).is_err()
        );
        let _ = std::fs::remove_dir_all(config_path.parent().unwrap());
    }

    /// 契约（T-17）：历史策略接线——合并保留本机行并幂等并入备份行；
    /// 覆盖清空本机后库 = 备份行；未携带历史字段的包（None，仅 v1 老包）
    /// 覆盖导入不清空本机（格式缺失 ≠ 断言历史为空），明确携带空历史
    /// （`Some([])`）的包覆盖导入照常清空。
    #[test]
    fn transfer_helpers_history_strategy_merge_keeps_local_overwrite_replaces() {
        let local_row = |at: u64| quota_core::HistoryExportRow {
            provider_id: "local".into(),
            window_key: "w0".into(),
            sampled_at: at,
            used: None,
            remaining: Some(1.0),
            total: None,
            unit: None,
        };
        let backup_row = |at: u64| quota_core::HistoryExportRow {
            provider_id: "backup".into(),
            window_key: "w0".into(),
            sampled_at: at,
            used: None,
            remaining: Some(2.0),
            total: None,
            unit: None,
        };
        let backup = vec![backup_row(10), backup_row(20)];

        let store = quota_core::HistoryStore::open_in_memory().unwrap();
        store.merge_rows(&[local_row(1)]).unwrap();
        apply_history_import(&store, Some(&backup), quota_core::ImportStrategy::Merge).unwrap();
        assert_eq!(
            store.range("local", 0).unwrap().len(),
            1,
            "合并不清本机历史"
        );
        assert_eq!(
            store.range("backup", 0).unwrap().len(),
            2,
            "备份行并入本机库"
        );
        // 合并 + 空/缺失载荷：不动本机
        apply_history_import(&store, Some(&[]), quota_core::ImportStrategy::Merge).unwrap();
        apply_history_import(&store, None, quota_core::ImportStrategy::Merge).unwrap();
        assert_eq!(store.export_rows().unwrap().len(), 3);

        apply_history_import(&store, Some(&backup), quota_core::ImportStrategy::Overwrite).unwrap();
        let rows = store.export_rows().unwrap();
        assert_eq!(rows.len(), 2, "覆盖后库 = 备份内容");
        assert!(rows.iter().all(|row| row.provider_id == "backup"));
        apply_history_import(&store, None, quota_core::ImportStrategy::Overwrite).unwrap();
        assert_eq!(
            store.export_rows().unwrap().len(),
            2,
            "覆盖导入未携带历史字段的包（v1 老包）不清空本机"
        );
        apply_history_import(&store, Some(&[]), quota_core::ImportStrategy::Overwrite).unwrap();
        assert_eq!(
            store.export_rows().unwrap().len(),
            0,
            "覆盖导入明确携带空历史的包清空本机"
        );
    }

    /// 契约（T-17）：比较组合策略接线——合并按 (provider_id, window_key)
    /// 并集（同键本机为准）并填充 series 计数；覆盖整体替换（None = 清空）
    /// 且不改写 core 写入层已填的计数（包内即生效量）。
    #[test]
    fn transfer_helpers_series_strategy_merge_unions_overwrite_replaces() {
        let series = |provider: &str, slot: u8| quota_core::UsageComparisonSeries {
            provider_id: provider.into(),
            window_key: "w0".into(),
            color_slot: slot,
            metric: None,
        };
        let local = vec![series("p1", 0)];
        let incoming = vec![series("p1", 1), series("p2", 2)];

        let mut counts = quota_core::ImportCounts::default();
        match resolve_imported_series(
            &local,
            Some(&incoming),
            quota_core::ImportStrategy::Merge,
            &mut counts,
        ) {
            SeriesImportDecision::Replace(Some(merged)) => {
                assert_eq!(merged.len(), 2, "并集去重");
                assert_eq!(merged[0], series("p1", 0), "同键冲突本机为准");
            }
            _ => panic!("合并模应产生写入值"),
        }
        assert_eq!((counts.series_added, counts.series_skipped), (1, 1));

        // 合并 + 旧包不携带组合：不动本机、计数为零
        let mut counts = quota_core::ImportCounts::default();
        assert!(matches!(
            resolve_imported_series(&local, None, quota_core::ImportStrategy::Merge, &mut counts),
            SeriesImportDecision::Unchanged
        ));
        assert_eq!((counts.series_added, counts.series_skipped), (0, 0));

        // 覆盖：整体替换（None = 清空）；计数保留调用方已填值
        let mut counts = quota_core::ImportCounts {
            providers_added: 2,
            providers_skipped: 0,
            series_added: 1,
            series_skipped: 0,
        };
        match resolve_imported_series(
            &local,
            Some(&incoming),
            quota_core::ImportStrategy::Overwrite,
            &mut counts,
        ) {
            SeriesImportDecision::Replace(value) => {
                assert_eq!(value.as_deref(), Some(incoming.as_slice()));
            }
            _ => panic!("覆盖模应整体替换"),
        }
        assert_eq!(
            (counts.series_added, counts.series_skipped),
            (1, 0),
            "覆盖模不改写 core 写入层计数"
        );
        assert!(matches!(
            resolve_imported_series(
                &local,
                None,
                quota_core::ImportStrategy::Overwrite,
                &mut counts
            ),
            SeriesImportDecision::Replace(None)
        ));
    }

    /// 契约（#130）：历史写入失败必须以 Err 透出（调用方转降级反馈，
    /// 不再静默吞成日志）——并发独占连接真实复现「库被占用」场景，
    /// busy_timeout 耗尽后写事务失败。成功路径的 Ok 语义由下方
    /// 策略接线测试的 unwrap 断言覆盖。
    #[test]
    fn apply_history_import_reports_write_failure() {
        let db = transfer_path("history-busy", "history.db");
        let _ = std::fs::remove_file(&db);
        let store = quota_core::HistoryStore::open(&db).unwrap();
        // 独占连接持写锁（BEGIN IMMEDIATE 事务内真实写入才持锁），
        // store 的写事务在 3s busy_timeout 后失败
        let blocker = rusqlite::Connection::open(&db).unwrap();
        blocker
            .execute_batch("BEGIN IMMEDIATE; CREATE TABLE _block(x);")
            .unwrap();
        let row = quota_core::HistoryExportRow {
            provider_id: "p".into(),
            window_key: "w0".into(),
            sampled_at: 1,
            used: None,
            remaining: Some(1.0),
            total: None,
            unit: None,
        };
        let result =
            apply_history_import(&store, Some(&[row]), quota_core::ImportStrategy::Overwrite);
        assert!(result.is_err(), "库被占用时写入失败必须透出");
        assert!(
            !result.unwrap_err().is_empty(),
            "Err 携带错误文本（降级 reason）"
        );
    }

    /// 契约（#130）：降级明细的 IPC 形状——kind tag 为 snake_case 数据类
    /// 名、reason 为字符串；空明细序列化为空数组（前端据此免渲染）。
    #[test]
    fn transfer_outcome_degraded_serialization_shape() {
        let outcome = ImportOutcome {
            counts: quota_core::ImportCounts::default(),
            degraded: vec![
                TransferDegraded::History {
                    reason: "历史库读写失败：locked".into(),
                },
                TransferDegraded::UsageComparison {
                    reason: "设置写入失败：disk full".into(),
                },
            ],
        };
        let json = serde_json::to_value(&outcome).unwrap();
        assert_eq!(json["counts"]["providers_added"], 0);
        assert_eq!(json["degraded"][0]["kind"], "history");
        assert_eq!(json["degraded"][0]["reason"], "历史库读写失败：locked");
        assert_eq!(json["degraded"][1]["kind"], "usage_comparison");
        let export = serde_json::to_value(ExportOutcome { degraded: vec![] }).unwrap();
        assert_eq!(json_array_len(&export["degraded"]), Some(0));
    }

    fn json_array_len(value: &serde_json::Value) -> Option<usize> {
        value.as_array().map(Vec::len)
    }

    /// 契约（T-17）：合并/覆盖两模端到端（写入层 options 透传）——合并
    /// 同 id 本机为准、本机条目保位、备份新条目追加并给出计数；覆盖后
    /// 配置 = 备份内容。
    #[test]
    fn transfer_helpers_import_strategy_end_to_end() {
        let source_vault = Vault::open(&InMemoryStore::new()).unwrap();
        let target_vault = Vault::open(&InMemoryStore::new()).unwrap();
        let source_path = transfer_path("strategy", "source.json");
        let bundle = transfer_path("strategy", "backup.qtray-export");
        let config_path = transfer_path("strategy-target", "config.json");
        AppConfig {
            providers: vec![entry("shared"), entry("fresh")],
            custom_models: Default::default(),
        }
        .save(&source_path)
        .unwrap();
        export_configuration_at(
            &source_path,
            &bundle,
            &source_vault,
            None,
            None,
            &quota_core::ExportOptions::Convenient,
        )
        .unwrap();
        // 本机已有同 id 条目 shared 与本机独有条目 kept
        AppConfig {
            providers: vec![entry("shared"), entry("kept")],
            custom_models: Default::default(),
        }
        .save(&config_path)
        .unwrap();

        let merged = import_configuration_at(
            &bundle,
            &config_path,
            &target_vault,
            &quota_core::ImportOptions {
                password: None,
                strategy: quota_core::ImportStrategy::Merge,
            },
        )
        .unwrap();
        let ids: Vec<String> = AppConfig::load(&config_path)
            .unwrap()
            .providers
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(
            ids,
            ["shared", "kept", "fresh"],
            "合并同 id 本机为准、本机条目保位、备份新条目追加"
        );
        assert_eq!(
            (
                merged.counts.providers_added,
                merged.counts.providers_skipped
            ),
            (1, 1)
        );

        let replaced = import_configuration_at(
            &bundle,
            &config_path,
            &target_vault,
            &quota_core::ImportOptions {
                password: None,
                strategy: quota_core::ImportStrategy::Overwrite,
            },
        )
        .unwrap();
        let ids: Vec<String> = AppConfig::load(&config_path)
            .unwrap()
            .providers
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids, ["shared", "fresh"], "覆盖后配置 = 备份内容");
        assert_eq!(
            (
                replaced.counts.providers_added,
                replaced.counts.providers_skipped
            ),
            (2, 0)
        );
        let _ = std::fs::remove_dir_all(source_path.parent().unwrap());
        let _ = std::fs::remove_dir_all(config_path.parent().unwrap());
    }

    /// 契约（T-17）：密码档包错误口令确定性拒绝（GCM 认证失败文案如实：
    /// 密码错误或包已损坏）且配置不被写入——错误字符串透传给导入模态
    /// 就地展示，弹窗不关。
    #[test]
    fn transfer_helpers_wrong_password_is_deterministic_and_preserves_config() {
        let source_vault = Vault::open(&InMemoryStore::new()).unwrap();
        let target_vault = Vault::open(&InMemoryStore::new()).unwrap();
        let source_path = transfer_path("wrong-password", "source.json");
        let bundle = transfer_path("wrong-password", "backup.qtray-export");
        let config_path = transfer_path("wrong-password-target", "config.json");
        AppConfig {
            providers: vec![entry("p1")],
            custom_models: Default::default(),
        }
        .save(&source_path)
        .unwrap();
        export_configuration_at(
            &source_path,
            &bundle,
            &source_vault,
            None,
            None,
            &quota_core::ExportOptions::Password {
                password: "12345678".into(),
            },
        )
        .unwrap();
        let existing = AppConfig {
            providers: vec![entry("keep")],
            custom_models: Default::default(),
        };
        existing.save(&config_path).unwrap();

        let err = import_configuration_at(
            &bundle,
            &config_path,
            &target_vault,
            &quota_core::ImportOptions {
                password: Some("wrong-password".into()),
                strategy: quota_core::ImportStrategy::Merge,
            },
        )
        .unwrap_err();
        assert_eq!(
            err,
            quota_core::ConfigTransferError::PasswordAuthFailed.to_string()
        );
        assert_eq!(AppConfig::load(&config_path).unwrap(), existing);
        let _ = std::fs::remove_dir_all(source_path.parent().unwrap());
        let _ = std::fs::remove_dir_all(config_path.parent().unwrap());
    }

    /// 契约：新 key 加密写入；密文非明文且以 v1: 开头。
    #[test]
    fn key_policy_replaces_with_ciphertext() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut e = entry("p1");
        let existing = None;
        apply_key_policy(&mut e, existing, Some("sk-plain"), &vault, Lang::Zh).unwrap();
        let enc = e.api_key_enc.expect("应有密文");
        assert!(enc.starts_with("v1:"));
        assert!(!enc.contains("sk-plain"), "密文不得含明文");
        assert_eq!(vault.decrypt(&enc, "p1").unwrap(), "sk-plain");
    }

    #[test]
    fn key_policy_never_carries_either_slot_to_another_provider() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut old = entry("p");
        old.api_key_enc = Some("old-primary".into());
        old.api_key2_enc = Some("old-secondary".into());
        for provider in ["openrouter", "aliyun_bss", "codex"] {
            let mut e = old.clone();
            e.kind = ProviderKind::Native {
                provider: provider.into(),
            };
            let valid = |a, b| {
                enforce_provider_write_policy("windows", &e, Some(&old), a, b, Lang::Zh).is_ok()
            };
            assert_eq!(valid(None, None), provider == "codex");
            assert_eq!(valid(Some("replacement"), None), provider == "openrouter");
            assert_eq!(valid(Some("first"), Some("second")), provider != "codex");
            apply_key_policy(&mut e, Some(&old), None, &vault, Lang::Zh).unwrap();
            apply_key2_policy(&mut e, Some(&old), None, &vault, Lang::Zh).unwrap();
            assert!(e.api_key_enc.is_none() && e.api_key2_enc.is_none());
        }
    }

    /// 契约：空 key / 缺省 key → 保留旧密文不变；前端传入的 api_key_enc 被忽略。
    #[test]
    fn key_policy_empty_keeps_existing_and_ignores_frontend_ciphertext() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut old = entry("p1");
        old.set_api_key(&vault, "sk-old").unwrap();
        let old_enc = old.api_key_enc.clone();

        let mut e = entry("p1");
        e.api_key_enc = Some("v1:forged-by-frontend".into()); // 伪造密文应被忽略
        apply_key_policy(&mut e, Some(&old), Some("   "), &vault, Lang::Zh).unwrap();
        assert_eq!(e.api_key_enc, old_enc, "空 key 应保留旧密文");

        apply_key_policy(&mut e, Some(&old), None, &vault, Lang::Zh).unwrap();
        assert_eq!(e.api_key_enc, old_enc, "缺省 key 应保留旧密文");
    }

    /// 契约：新条目 + 空 key → 无密文（后续查询报"未配置 API key"确定性错误）。
    #[test]
    fn key_policy_new_entry_without_key_is_none() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut e = entry("new");
        e.api_key_enc = Some("v1:forged".into());
        apply_key_policy(&mut e, None, Some(""), &vault, Lang::Zh).unwrap();
        assert!(e.api_key_enc.is_none());
    }

    /// 契约：第二凭据槽与主 key 同策略——非空写入、空/缺省保留、
    /// 前端伪造 api_key2_enc 被忽略。
    #[test]
    fn key2_policy_mirrors_primary_key_policy() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let mut old = entry("p1");
        old.set_api_key2(&vault, "1024").unwrap();
        let old_enc2 = old.api_key2_enc.clone();

        let mut e = entry("p1");
        e.api_key2_enc = Some("v1:forged-2".into());
        apply_key2_policy(&mut e, Some(&old), Some("  "), &vault, Lang::Zh).unwrap();
        assert_eq!(e.api_key2_enc, old_enc2, "空第二凭据应保留旧密文");

        apply_key2_policy(&mut e, Some(&old), None, &vault, Lang::Zh).unwrap();
        assert_eq!(e.api_key2_enc, old_enc2, "缺省第二凭据应保留旧密文");

        apply_key2_policy(&mut e, None, Some("2048"), &vault, Lang::Zh).unwrap();
        assert_ne!(e.api_key2_enc, old_enc2, "非空第二凭据应加密写入");
        assert!(
            e.credentials(&vault).is_err(),
            "未配主 key 时解密仍应失败（主 key 必填语义不变）"
        );
    }

    /// 契约：头像从上传规整到落盘、再到导出包往返的完整链路——覆盖
    /// 「用户传图 → data URL → config.json → .qtray-export → 另一台机器」，
    /// 中间不经过任何前端组装逻辑。
    #[test]
    fn avatar_flows_from_upload_through_export() {
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        let dir = std::env::temp_dir().join(format!("qt-avatar-e2e-{}", std::process::id()));
        let source_cfg = dir.join("source").join("config.json");
        let bundle = dir.join("backup.qtray-export");
        std::fs::create_dir_all(source_cfg.parent().unwrap()).unwrap();

        // 1. 用户上传一张 PNG：规整成可落盘的 data URL
        let png = make_test_png(600, 300);
        let normalized = crate::avatar_import::normalize(&png).unwrap();
        assert!(normalized.starts_with("data:image/png;base64,"));

        // 2. 走命令层的取值解析后落进配置
        let next = resolve_avatar_request(&normalized).unwrap();
        assert_eq!(
            next.as_deref(),
            Some(normalized.as_str()),
            "合法取值应原样保留"
        );
        let mut config = AppConfig {
            providers: vec![ProviderEntry {
                avatar: next,
                ..entry("p1")
            }],
            custom_models: Default::default(),
        };
        config.save(&source_cfg).unwrap();

        // 3. 重读配置：头像落盘保真
        let reloaded = AppConfig::load(&source_cfg).unwrap();
        assert_eq!(
            reloaded.providers[0].avatar.as_deref(),
            Some(normalized.as_str())
        );

        // 4. 导出 → 换一把主密钥导入：头像随迁移包完整往返
        export_configuration_at(
            &source_cfg,
            &bundle,
            &vault,
            None,
            None,
            &quota_core::ExportOptions::Convenient,
        )
        .unwrap();
        let target_vault = Vault::open(&InMemoryStore::new()).unwrap();
        let target_cfg = dir.join("target").join("config.json");
        std::fs::create_dir_all(target_cfg.parent().unwrap()).unwrap();
        quota_core::import_config_to_path_with_options(
            &bundle,
            &target_vault,
            &legacy_overwrite_options(),
            &target_cfg,
        )
        .unwrap();
        let migrated = AppConfig::load(&target_cfg).unwrap();
        assert_eq!(
            migrated.providers[0].avatar.as_deref(),
            Some(normalized.as_str()),
            "头像应随迁移包到达新机器"
        );

        // 5. 清除后回到「跟随平台」
        assert_eq!(resolve_avatar_request("").unwrap(), None);
        config.providers[0].avatar = None;
        config.save(&source_cfg).unwrap();
        assert!(
            AppConfig::load(&source_cfg).unwrap().providers[0]
                .avatar
                .is_none()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 测试助手：生成纯色 PNG 字节。
    fn make_test_png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([90, 40, 200, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    /// 契约：头像写入的取值解析——空白是「恢复默认」语义而非错误，
    /// 合法取值去首尾空白后落盘，非法取值带 core 的错误文案拒绝。
    #[test]
    fn avatar_request_resolves_clear_and_values() {
        assert_eq!(resolve_avatar_request("").unwrap(), None);
        assert_eq!(resolve_avatar_request("   ").unwrap(), None);
        assert_eq!(
            resolve_avatar_request("  brand:openai  ").unwrap(),
            Some("brand:openai".into())
        );
        // lib: 是预留形态，当前版本按非法拒绝（不让半实现状态落盘）
        assert!(resolve_avatar_request("lib:mine").is_err());
        assert!(resolve_avatar_request("https://example.com/a.png").is_err());
        assert!(resolve_avatar_request("brand:BadCase").is_err());
    }

    /// 契约：upsert_provider 整条覆盖时必须沿用已存头像——EditDialog
    /// 不组装该字段，若照单全收前端传值，编辑一次就会把用户头像抹掉
    /// （与 use_proxy 同源的坑）。
    #[test]
    fn upsert_preserves_existing_avatar() {
        let stored = ProviderEntry {
            avatar: Some("brand:kimi".into()),
            ..entry("p1")
        };
        // 编辑链路送来的条目没有头像字段
        let incoming = entry("p1");
        assert_eq!(incoming.avatar, None);

        let merged = preserve_avatar_on_upsert(incoming, Some(&stored));
        assert_eq!(
            merged.avatar.as_deref(),
            Some("brand:kimi"),
            "已存头像必须沿用，不能被整条覆盖抹掉"
        );

        // 新增条目（无既有记录）无已存值可取，结果为 None
        let fresh = preserve_avatar_on_upsert(entry("p2"), None);
        assert_eq!(fresh.avatar, None);
    }

    /// 契约：resolve_tray_window_request 空白/None 折叠为 None，非空 trim。
    #[test]
    fn resolve_tray_window_request_trims_and_collapses_blank() {
        assert_eq!(resolve_tray_window_request(None), None);
        assert_eq!(resolve_tray_window_request(Some("   ".into())), None);
        assert_eq!(
            resolve_tray_window_request(Some("  GLM Coding Plan（MCP）  ".into())),
            Some("GLM Coding Plan（MCP）".into())
        );
    }

    /// 契约：upsert_provider 整条覆盖时必须沿用已存 tray_window——编辑弹窗或
    /// 切换模型/启停开关不组装该字段，不能把悬停面板选定的窗口偏好抹掉。
    #[test]
    fn upsert_preserves_existing_tray_window() {
        let stored = ProviderEntry {
            tray_window: Some("GLM Coding Plan（MCP）".into()),
            ..entry("p1")
        };
        let incoming = entry("p1");
        assert_eq!(incoming.tray_window, None);

        let merged = preserve_tray_window_on_upsert(incoming, Some(&stored));
        assert_eq!(
            merged.tray_window.as_deref(),
            Some("GLM Coding Plan（MCP）")
        );

        let fresh = preserve_tray_window_on_upsert(entry("p2"), None);
        assert_eq!(fresh.tray_window, None);
    }

    /// 契约：validate_entry——合法条目通过；未知 native、非法峰谷逐一拦截（双语前缀）。
    #[test]
    fn validate_entry_checks_native_and_pricing() {
        assert!(validate_entry(&entry("p1"), Lang::Zh).is_ok());

        let mut unknown = entry("p1");
        unknown.kind = ProviderKind::Native {
            provider: "nope".into(),
        };
        let err = validate_entry(&unknown, Lang::Zh).unwrap_err();
        assert!(err.contains("未知的预置平台"), "{err}");

        // 跨日窗口被拒，错误文案带峰谷前缀与字段定位
        let mut bad_pricing = entry("p1");
        bad_pricing.pricing = Some(quota_core::PricingConfig {
            windows: Some(vec![quota_core::PeakWindow {
                days: vec![quota_core::pricing::Weekday::Mon],
                start: "22:00".into(),
                end: "06:00".into(),
            }]),
            ..Default::default()
        });
        for lang in [Lang::Zh, Lang::En] {
            let err = validate_entry(&bad_pricing, lang).unwrap_err();
            let prefix = match lang {
                Lang::Zh => "峰谷定价配置无效",
                Lang::En => "Invalid peak pricing",
            };
            assert!(err.starts_with(prefix), "{lang:?}: {err}");
            assert!(err.contains("windows[0].start/end"), "{lang:?}: {err}");
        }

        // 合法峰谷配置通过（起止改为同日 09:00–12:00）
        let mut ok_pricing = bad_pricing;
        if let Some(w) = ok_pricing.pricing.as_mut().unwrap().windows.as_mut() {
            w[0].start = "09:00".into();
            w[0].end = "12:00".into();
        }
        assert!(validate_entry(&ok_pricing, Lang::Zh).is_ok());
    }

    /// 契约：native 元信息 DTO 携带控制台直达 URL（双站域名分立），
    /// 前端据此渲染「访问控制台」入口。
    #[test]
    fn native_metas_carry_console_url() {
        let metas = native_meta_dtos(&AppConfig::default(), quota_core::bundled_catalog());
        let find = |id: &str| metas.iter().find(|m| m.id == id).unwrap();
        assert_eq!(
            find("siliconflow").console_url.as_deref(),
            Some("https://cloud.siliconflow.cn/")
        );
        assert_eq!(
            find("siliconflow_global").console_url.as_deref(),
            Some("https://cloud.siliconflow.com/")
        );
        assert!(metas.iter().all(|m| m.console_url.is_some()));
    }

    #[test]
    fn native_metas_preserve_official_model_provenance() {
        let mut catalog = quota_core::bundled_catalog().clone();
        let provider = catalog
            .providers
            .iter_mut()
            .find(|p| p.native_id == "deepseek")
            .unwrap();
        let suite = provider
            .suites
            .iter_mut()
            .find(|s| s.currency == "CNY")
            .unwrap();
        let model = suite.models.iter_mut().find(|m| m.id == "flash").unwrap();
        model.source_urls = vec!["https://example.com/official-pricing".into()];
        model.verified_at = Some("2026-09-10T00:00:00Z".into());
        let metas = native_meta_dtos(&AppConfig::default(), &catalog);
        let meta = metas.iter().find(|m| m.id == "deepseek").unwrap();
        let json = serde_json::to_value(meta).unwrap();
        let model = json["pricing"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == "flash")
            .unwrap();
        assert_eq!(
            model["source_urls"][0],
            "https://example.com/official-pricing"
        );
        assert_eq!(model["verified_at"], "2026-09-10T00:00:00Z");
    }

    /// 契约：open_console_url 的 scheme 白名单——仅 http/https 放行
    /// （大小写不敏感、容忍首尾空白，与前端校验同口径），
    /// file:/javascript:/无 scheme 一律拒绝（防借应用拉起本地程序）。
    #[test]
    fn console_url_scheme_whitelist() {
        assert!(console_url_rejected_reason("https://cloud.siliconflow.cn/").is_none());
        assert!(console_url_rejected_reason("http://example.com/console").is_none());
        assert!(console_url_rejected_reason("HTTPS://EXAMPLE.COM").is_none());
        assert!(console_url_rejected_reason("  https://example.com  ").is_none());
        assert!(console_url_rejected_reason("file:///C:/Windows/system.ini").is_some());
        assert!(console_url_rejected_reason("javascript:alert(1)").is_some());
        assert!(console_url_rejected_reason("cloud.siliconflow.cn").is_some());
        assert!(console_url_rejected_reason("").is_some());
        // 裸 scheme（无 ://）与单斜杠畸形形态拒绝
        assert!(console_url_rejected_reason("https").is_some());
        assert!(console_url_rejected_reason("https:/example.com").is_some());
    }

    /// 契约（T-05）：native metas 走有效目录——注入 rev2 目录后透出
    /// 新价与 retired 状态；单套平台的 by_currency 亦带单键（全量套透出）。
    #[test]
    fn native_metas_from_effective_catalog() {
        let mut catalog = quota_core::bundled_catalog().clone();
        catalog.revision = 2;
        for provider in &mut catalog.providers {
            for suite in &mut provider.suites {
                for model in &mut suite.models {
                    if model.id == "flash" {
                        model.peak = Some(quota_core::PriceTier::full(0.99, 0.99, 0.99));
                    }
                }
                // deepseek 追加 retired 模型（保留最后已知价）
                if provider.native_id == "deepseek" && suite.currency == "CNY" {
                    suite.models.push(quota_core::CatalogModel {
                        id: "old".into(),
                        display: "V3 Old".into(),
                        plan: quota_core::PlanKind::PayAsYouGo,
                        windows: None,
                        peak: Some(quota_core::PriceTier::full(1.0, 2.0, 3.0)),
                        off_peak: None,
                        status: quota_core::ModelStatus::Retired,
                        source_urls: vec![],
                        verified_at: None,
                        retired_at: Some("2026-09-05".into()),
                    });
                }
            }
        }
        let metas = native_meta_dtos(&AppConfig::default(), &catalog);
        let ds = metas.iter().find(|m| m.id == "deepseek").unwrap();
        let flash = ds
            .pricing
            .as_ref()
            .unwrap()
            .models
            .iter()
            .find(|m| m.id == "flash")
            .unwrap();
        assert_eq!(flash.peak.cache_hit_input, Some(0.99), "目录新价透出");
        let old = ds
            .pricing
            .as_ref()
            .unwrap()
            .models
            .iter()
            .find(|m| m.id == "old")
            .unwrap();
        assert_eq!(old.status, quota_core::ModelStatus::Retired, "retired 透出");
        assert_eq!(old.peak.output, Some(3.0), "最后已知价保留");
        assert_eq!(ds.pricing_by_currency.len(), 2, "双币全量");
        let kimi = metas.iter().find(|m| m.id == "kimi_cn").unwrap();
        assert!(
            kimi.pricing_by_currency.contains_key("CNY"),
            "单套平台带单键（全量套透出）"
        );
    }

    /// 契约：list_native_metas 携带峰谷预置——deepseek 有（三模型/默认 flash/
    /// UTC+8 双窗口），Kimi 开放平台、Kimi Code 与智谱系各站有预置，
    /// 聚合与无预置平台为 None；
    /// 订阅项 DTO 带 plan/windows 字段（前端类型镜像依据）。
    #[test]
    fn native_metas_carry_pricing_preset() {
        let mut cfg = AppConfig::default();
        cfg.custom_models.insert(
            "deepseek".into(),
            vec![quota_core::CustomModelDef {
                id: "flash".into(),
                display: "V4 Flash（自算）".into(),
                peak: Some(quota_core::PriceTier {
                    output: Some(9.1),
                    ..Default::default()
                }),
                ..Default::default()
            }],
        );
        let metas = native_meta_dtos(&cfg, quota_core::bundled_catalog());
        let ds = metas.iter().find(|m| m.id == "deepseek").unwrap();
        let p = ds.pricing.as_ref().expect("deepseek 应有峰谷预置");
        assert_eq!(p.currency, "CNY");
        assert_eq!(p.timezone_offset_minutes, 480);
        assert_eq!(p.default_model, "flash");
        assert_eq!(p.models.len(), 3);
        assert_eq!(p.windows.len(), 2);
        // 序列化形状（前端 types.ts 镜像的依据）
        let j = serde_json::to_value(p).unwrap();
        assert_eq!(j["models"][0]["id"], "flash");
        assert_eq!(j["models"][0]["peak"]["cache_hit_input"], 0.04);
        assert_eq!(j["models"][0]["plan"], "pay_as_you_go");
        assert_eq!(ds.pricing_by_currency["CNY"].currency, "CNY");
        assert_eq!(ds.pricing_by_currency["USD"].currency, "USD");
        assert_eq!(ds.custom_models.len(), 1);
        assert_eq!(ds.custom_models[0].display, "V4 Flash（自算）");

        // 有预置的平台（新批次）
        for id in [
            "kimi_cn",
            "kimi_global",
            "kimi_code_cn",
            "kimi_code_global",
            "zhipu_api",
            "zai_api",
            "zhipu",
            "zai",
        ] {
            let m = metas.iter().find(|m| m.id == id).unwrap();
            assert!(m.pricing.is_some(), "{id} 应有预置");
        }
        // 智谱/Z.ai 通用 API：默认模型为按量计费，不混入订阅项，
        // 也不展示 Coding Plan 套餐变体。
        for id in ["zhipu_api", "zai_api"] {
            let m = metas.iter().find(|m| m.id == id).unwrap();
            let p = m.pricing.as_ref().unwrap();
            assert_eq!(p.default_model, "glm-5.4");
            assert!(
                p.models.iter().all(|model| {
                    serde_json::to_value(model).unwrap()["plan"] == "pay_as_you_go"
                })
            );
            assert!(!m.supports_plan_variant);
        }
        // Kimi Code 是独立订阅 Provider：默认模型即订阅额度，且不展示
        // 智谱专属的套餐变体选择。
        for id in ["kimi_code_cn", "kimi_code_global"] {
            let m = metas.iter().find(|m| m.id == id).unwrap();
            let p = m.pricing.as_ref().unwrap();
            assert_eq!(p.default_model, "coding-plan");
            assert_eq!(
                serde_json::to_value(&p.models[0]).unwrap()["plan"],
                "subscription"
            );
            assert!(!m.supports_plan_variant);
        }
        // 智谱订阅项：plan=subscription、模型级窗口
        let zhipu = metas.iter().find(|m| m.id == "zhipu").unwrap();
        let p = zhipu.pricing.as_ref().unwrap();
        let coding = p
            .models
            .iter()
            .find(|m| m.id == "coding-plan")
            .expect("智谱应含 Coding Plan 订阅项");
        assert_eq!(
            serde_json::to_value(coding).unwrap()["plan"],
            "subscription"
        );
        assert_eq!(coding.windows.as_ref().map(Vec::len), Some(1));

        // 套餐变体支持标记：仅智谱系
        assert!(!ds.supports_plan_variant);
        let zai = metas.iter().find(|m| m.id == "zai").unwrap();
        assert!(zai.supports_plan_variant);
        assert!(
            !metas
                .iter()
                .find(|m| m.id == "openrouter")
                .unwrap()
                .supports_plan_variant
        );

        // 聚合平台与无预置平台为 None
        for other in metas.iter().filter(|m| {
            ![
                "deepseek",
                "kimi_cn",
                "kimi_global",
                "kimi_code_cn",
                "kimi_code_global",
                "zhipu_api",
                "zai_api",
                "zhipu",
                "zai",
            ]
            .contains(&m.id.as_str())
        }) {
            assert!(other.pricing.is_none(), "{} 不应有预置", other.id);
        }
    }

    /// 契约：{{apiKey}} 出现在 url/headers/body 任一处即需要 key。
    #[test]
    fn template_needs_api_key_detection() {
        let base = r#"{"request":{"url":"https://a.com"},"extract":{"remaining":"$.a"}}"#;
        let no_need: TemplateConfig = serde_json::from_str(base).unwrap();
        assert!(!template_needs_api_key(&no_need));

        let in_url: TemplateConfig = serde_json::from_str(
            r#"{"request":{"url":"https://a.com?k={{apiKey}}"},"extract":{"remaining":"$.a"}}"#,
        )
        .unwrap();
        assert!(template_needs_api_key(&in_url));

        let in_header: TemplateConfig = serde_json::from_str(
            r#"{"request":{"url":"https://a.com","headers":{"Authorization":"Bearer {{apiKey}}"}},"extract":{"remaining":"$.a"}}"#,
        )
        .unwrap();
        assert!(template_needs_api_key(&in_header));

        // 带空格写法与执行期同语义（第 2 轮审查 P2 的回归锁定）
        let spaced: TemplateConfig = serde_json::from_str(
            r#"{"request":{"url":"https://a.com","headers":{"Authorization":"Bearer {{ apiKey }}"}},"extract":{"remaining":"$.a"}}"#,
        )
        .unwrap();
        assert!(template_needs_api_key(&spaced), "带空格写法应识别");
    }

    /// 契约：批量状态映射含结果表全部条目——失败条目也返回（ok=false），
    /// 未查询过的条目不凭空出现。
    #[test]
    fn states_from_results_maps_every_entry() {
        let mut results = std::collections::HashMap::new();
        results.insert(
            "ok".to_string(),
            EntryState::from_sample(vec![UsageData::default()], 7, None),
        );
        results.insert(
            "failed".to_string(),
            EntryState {
                error: Some(ErrorInfo {
                    kind: "transient".into(),
                    message: "x".into(),
                    detail: None,
                }),
                ..Default::default()
            },
        );

        let states = states_from_results(&results);

        assert_eq!(states.len(), 2);
        assert!(states["ok"].ok);
        assert_eq!(states["ok"].at, Some(7));
        assert_eq!(states["ok"].tray_window_ids.len(), 1);
        assert_eq!(states["ok"].tray_window_ids, results["ok"].tray_window_ids);
        assert!(!states["failed"].ok);
        assert_eq!(states["failed"].at, None);
        assert!(states["failed"].error.is_some());
        assert!(states["failed"].tray_window_ids.is_empty());

        // 空结果表 → 空映射（前端据此整体回退启动快照）
        assert!(states_from_results(&std::collections::HashMap::new()).is_empty());

        // 单条防御性映射：空态 EntryState（生产中未查询条目不在表内，
        // 此处只锁映射公式——ok 由 error 是否为空推导）
        let single = states_from_results(&std::collections::HashMap::from([(
            "fresh".to_string(),
            EntryState::default(),
        )]));
        assert_eq!(single.len(), 1);
        assert!(single["fresh"].ok, "无错误即视为 ok");
        assert!(single["fresh"].data.is_none());
        assert_eq!(single["fresh"].at, None);
    }

    /// 契约：结果表 → 快照只含有成功数据的条目（错误态不进快照）。
    #[test]
    fn snapshots_keep_only_successful_entries() {
        let mut results = std::collections::HashMap::new();
        results.insert(
            "ok".into(),
            EntryState {
                data: Some(vec![UsageData {
                    remaining: Some(1.0),
                    ..Default::default()
                }]),
                at: Some(42),
                ..Default::default()
            },
        );
        results.insert(
            "failed".into(),
            EntryState {
                data: Some(vec![UsageData::default()]),
                at: Some(1),
                error: Some(ErrorInfo {
                    kind: "transient".into(),
                    message: "x".into(),
                    detail: None,
                }),
                ..Default::default()
            },
        );
        results.insert(
            "never".into(),
            EntryState {
                error: Some(ErrorInfo {
                    kind: "deterministic".into(),
                    message: "y".into(),
                    detail: None,
                }),
                ..Default::default()
            },
        );
        let snaps = snapshots_from_results(&results);
        // "failed" 仍有成功数据（keep-last-good）→ 保留；"never" 无数据 → 丢弃
        assert!(snaps.entries.contains_key("ok"));
        assert!(snaps.entries.contains_key("failed"));
        assert!(!snaps.entries.contains_key("never"));
        assert_eq!(snaps.entries["ok"].at, 42);
    }

    /// 契约：patch 只覆盖提交的字段，其余保持现值——单字段快切入口
    /// 不得把未提交的设置（代理端口等）抹回默认。
    #[test]
    fn settings_patch_overrides_only_submitted_fields() {
        let mut base = Settings {
            update_proxy_port: Some(7897),
            update_proxy_host: Some("192.168.1.5".into()),
            theme: "light".into(),
            language: "zh".into(),
            tray_icon_entry_id: Some("A1B2C3".into()),
            ring_units_per_circle: 500.0,
            usage_marker_lines: Some(vec![100, 200]),
            ..Settings::default()
        };
        // 仅提交主题，其余字段缺省
        apply_settings_patch(
            &mut base,
            &SettingsPatch {
                theme: Some("dark".into()),
                ..SettingsPatch::default()
            },
        );
        assert_eq!(base.theme, "dark", "提交字段被覆盖");
        assert_eq!(base.update_proxy_port, Some(7897), "未提交字段保持现值");
        assert_eq!(
            base.update_proxy_host,
            Some("192.168.1.5".into()),
            "未提交字段保持现值"
        );
        assert_eq!(base.language, "zh");
        assert_eq!(base.tray_icon_entry_id, Some("A1B2C3".into()));
        assert_eq!(base.ring_units_per_circle, 500.0);
        assert_eq!(
            base.usage_marker_lines,
            Some(vec![100, 200]),
            "未提交字段保持现值"
        );

        // 双层 Option：显式清空（Some(None)）与不动（缺省）可区分
        apply_settings_patch(
            &mut base,
            &SettingsPatch {
                tray_icon_entry_id: Some(None),
                update_proxy_port: Some(None),
                update_proxy_host: Some(None),
                ..SettingsPatch::default()
            },
        );
        assert_eq!(base.tray_icon_entry_id, None, "Some(None) 显式清空");
        assert_eq!(base.update_proxy_port, None, "Some(None) 显式清空");
        assert_eq!(base.update_proxy_host, None, "Some(None) 显式清空");
        assert_eq!(base.theme, "dark", "其余字段仍不动");

        // host 覆盖提交（Android 指向电脑代理的主路径）
        apply_settings_patch(
            &mut base,
            &SettingsPatch {
                update_proxy_host: Some(Some("10.0.0.2".into())),
                usage_marker_lines: Some(vec![300]),
                ..SettingsPatch::default()
            },
        );
        assert_eq!(base.update_proxy_host, Some("10.0.0.2".into()));
        assert_eq!(base.usage_marker_lines, Some(vec![300]), "定位线覆盖提交");
        apply_settings_patch(
            &mut base,
            &SettingsPatch {
                usage_marker_lines: Some(Vec::new()),
                ..SettingsPatch::default()
            },
        );
        assert_eq!(
            base.usage_marker_lines,
            Some(Vec::new()),
            "Some([]) 显式清空定位线"
        );
    }

    /// 契约：serde 边界上 JSON null → Some(None)（显式清空）、字段缺省 →
    /// 外层 None（不动）、类型错误正常透出——裸 `Option<Option<T>>` 的
    /// serde 默认行为会把 null 也折叠为外层 None，两者不可区分，故双层
    /// 字段必须走 double_option。
    #[test]
    fn settings_patch_serde_boundary() {
        let p: SettingsPatch = serde_json::from_str(
            r#"{"update_proxy_port": 7897, "update_proxy_host": "192.168.1.5", "tray_icon_entry_id": null}"#,
        )
        .unwrap();
        assert_eq!(p.update_proxy_port, Some(Some(7897)), "有值 → 覆盖");
        assert_eq!(
            p.update_proxy_host,
            Some(Some("192.168.1.5".into())),
            "有值 → 覆盖"
        );
        assert_eq!(p.tray_icon_entry_id, Some(None), "JSON null → 显式清空");

        let p: SettingsPatch = serde_json::from_str(r#"{"theme":"dark"}"#).unwrap();
        assert_eq!(p.theme, Some("dark".into()));
        assert_eq!(p.tray_icon_entry_id, None, "字段缺省 → 不动");
        assert_eq!(p.update_proxy_port, None, "字段缺省 → 不动");
        assert_eq!(p.update_proxy_host, None, "字段缺省 → 不动");

        let p: SettingsPatch = serde_json::from_str(r#"{"update_proxy_host": null}"#).unwrap();
        assert_eq!(p.update_proxy_host, Some(None), "JSON null → 显式清空");

        assert!(
            serde_json::from_str::<SettingsPatch>(r#"{"update_proxy_port": "abc"}"#).is_err(),
            "类型错误透出而非静默清空"
        );
        assert!(
            serde_json::from_str::<SettingsPatch>(r#"{"update_proxy_host": 123}"#).is_err(),
            "类型错误透出而非静默清空"
        );
    }

    /// 契约：notifications_enabled 可经 patch 提交（与前端 SettingsPatch
    /// 类型字段集镜像，缺省字段静默丢弃的回归防线）。
    #[test]
    fn settings_patch_notifications_enabled() {
        let mut base = Settings::default();
        assert!(base.notifications_enabled, "默认开启");
        apply_settings_patch(
            &mut base,
            &SettingsPatch {
                notifications_enabled: Some(false),
                ..SettingsPatch::default()
            },
        );
        assert!(!base.notifications_enabled, "提交 false → 关闭");

        let p: SettingsPatch = serde_json::from_str(r#"{"notifications_enabled": true}"#).unwrap();
        assert_eq!(p.notifications_enabled, Some(true));
    }

    #[test]
    fn settings_patch_usage_comparison_replaces_with_explicit_empty_or_values() {
        let mut base = Settings::default();
        apply_settings_patch(
            &mut base,
            &SettingsPatch {
                usage_comparison_series: Some(vec![quota_core::UsageComparisonSeries {
                    provider_id: "p1".into(),
                    window_key: "w1".into(),
                    color_slot: 0,
                    metric: None,
                }]),
                ..SettingsPatch::default()
            },
        );
        assert_eq!(base.usage_comparison_series.as_ref().unwrap().len(), 1);

        let patch: SettingsPatch =
            serde_json::from_str(r#"{"usage_comparison_series":[]}"#).unwrap();
        apply_settings_patch(&mut base, &patch);
        assert_eq!(base.usage_comparison_series, Some(Vec::new()));
    }

    #[test]
    fn full_settings_save_preserves_cli_owned_disk_fields() {
        let mut incoming = Settings {
            update_last_check: Some(10),
            usage_comparison_series: Some(Vec::new()),
            theme: "dark".into(),
            ..Settings::default()
        };
        let disk = Settings {
            update_last_check: Some(20),
            usage_comparison_series: Some(vec![quota_core::UsageComparisonSeries {
                provider_id: "p1".into(),
                window_key: "w1".into(),
                color_slot: 2,
                metric: None,
            }]),
            // 设置对话框打开期间由托盘/on-off 环改写的显示目标
            tray_icon_entry_id: Some("TARGET".into()),
            main_window_state: Some(crate::settings::MainWindowState {
                last_tab: "usage".into(),
                ..Default::default()
            }),
            ..Settings::default()
        };

        preserve_non_form_settings(&mut incoming, &disk);

        assert_eq!(
            incoming.main_window_state, disk.main_window_state,
            "旧表单不能覆盖本机窗口记忆"
        );
        assert_eq!(incoming.update_last_check, Some(20));
        assert_eq!(
            incoming.usage_comparison_series,
            disk.usage_comparison_series
        );
        assert_eq!(
            incoming.tray_icon_entry_id,
            Some("TARGET".into()),
            "显示目标以磁盘为准，全量保存不回滚"
        );
        assert_eq!(incoming.theme, "dark", "GUI 表单拥有的字段保持提交值");
    }

    #[cfg(desktop)]
    #[test]
    fn main_window_close_merges_disk_fields_and_keeps_session_state_on_io_error() {
        let path = transfer_path("main-window-merge", "settings.json");
        let mut stale = Settings::default();
        let saved = crate::settings::MainWindowState {
            last_tab: "usage".into(),
            ..Default::default()
        };
        std::fs::write(
            &path,
            r#"{"update_last_check":12345,"theme":"dark","other_version":17}"#,
        )
        .unwrap();
        stale.remember_main_window(&path, saved.clone()).unwrap();
        let disk: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(disk["main_window_state"]["last_tab"], "usage");
        assert_eq!(disk["update_last_check"], 12345);
        assert_eq!(disk["theme"], "dark");
        assert_eq!(disk["other_version"], 17);

        std::fs::write(&path, b"{broken").unwrap();
        let latest = crate::settings::MainWindowState::default();
        assert!(stale.remember_main_window(&path, latest.clone()).is_err());
        assert_eq!(stale.main_window_state, Some(latest));
        assert_eq!(std::fs::read(&path).unwrap(), b"{broken");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn configuration_export_excludes_local_main_window_state() {
        let config = transfer_path("local-window", "config.json");
        let dir = config.parent().unwrap();
        let bundle = dir.join("backup.qtray-export");
        let settings_path = dir.join("settings.json");
        let vault = Vault::open(&InMemoryStore::new()).unwrap();
        AppConfig::default().save(&config).unwrap();
        let mut settings = Settings {
            usage_comparison_series: Some(Vec::new()),
            ..Settings::default()
        };
        let export = |settings: &Settings| {
            settings.save(&settings_path).unwrap();
            export_configuration_at(
                &config,
                &bundle,
                &vault,
                None,
                settings.usage_comparison_series.as_deref(),
                &quota_core::ExportOptions::Convenient,
            )
            .unwrap();
            std::fs::metadata(&bundle).unwrap().len()
        };
        let without_window = export(&settings);
        settings.main_window_state = Some(crate::settings::MainWindowState {
            x: Some(-1200),
            y: Some(48),
            width: Some(900),
            height: Some(640),
            maximized: true,
            last_tab: "usage".into(),
        });
        // 密文内容随机，长度不随机：不能在密文里 grep 字段名来断言未导出。
        assert_eq!(export(&settings), without_window);
        assert_eq!(
            Settings::load(&settings_path).main_window_state,
            settings.main_window_state
        );
        let imported = import_configuration_at(
            &bundle,
            &dir.join("imported.json"),
            &vault,
            &legacy_overwrite_options(),
        )
        .unwrap();
        assert_eq!(imported.usage_comparison_series, Some(Vec::new()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_patch_applies_hover_panel_mode() {
        let mut base = Settings::default();
        assert_eq!(base.hover_panel_mode, "multi");

        apply_settings_patch(
            &mut base,
            &SettingsPatch {
                hover_panel_mode: Some("single".into()),
                ..SettingsPatch::default()
            },
        );
        assert_eq!(base.hover_panel_mode, "single");

        // 未提交时保持现值（patch 语义：不重置为默认）
        apply_settings_patch(
            &mut base,
            &SettingsPatch {
                theme: Some("dark".into()),
                ..SettingsPatch::default()
            },
        );
        assert_eq!(base.hover_panel_mode, "single");
    }

    #[test]
    fn removing_provider_prunes_only_its_usage_comparisons() {
        let items = Some(vec![
            quota_core::UsageComparisonSeries {
                provider_id: "p1".into(),
                window_key: "w1".into(),
                color_slot: 0,
                metric: None,
            },
            quota_core::UsageComparisonSeries {
                provider_id: "p2".into(),
                window_key: "w2".into(),
                color_slot: 1,
                metric: None,
            },
        ]);

        let pruned = prune_usage_comparisons_for_provider(items, "p1").unwrap();
        assert_eq!(pruned.len(), 1);
        assert_eq!(pruned[0].provider_id, "p2");
        assert_eq!(prune_usage_comparisons_for_provider(None, "p1"), None);
    }

    /// 契约：后台刷新设置可经 patch 提交（C 项设置页保存路径）。
    #[test]
    fn settings_patch_background_refresh() {
        let mut base = Settings::default();
        assert!(!base.background_refresh_enabled, "默认关闭");
        apply_settings_patch(
            &mut base,
            &SettingsPatch {
                background_refresh_enabled: Some(true),
                background_refresh_interval_minutes: Some(60),
                ..SettingsPatch::default()
            },
        );
        assert!(base.background_refresh_enabled);
        assert_eq!(base.background_refresh_interval_minutes, 60);

        let p: SettingsPatch = serde_json::from_str(
            r#"{"background_refresh_enabled": true, "background_refresh_interval_minutes": 120}"#,
        )
        .unwrap();
        assert_eq!(p.background_refresh_enabled, Some(true));
        assert_eq!(p.background_refresh_interval_minutes, Some(120));
    }

    #[test]
    fn round5_m11_alert_cleanup_revision_and_seq_ordering() {
        // 1) query_source_changed：展示/代理/定价等非源变更返回 false；源/凭据/套餐变体/base_url 变更返回 true
        let base = entry("r5-m11-src");
        let mut cosmetic = base.clone();
        cosmetic.name = "改名".into();
        cosmetic.enabled = false;
        cosmetic.use_proxy = true;
        cosmetic.console_url = Some("https://example.com/console".into());
        cosmetic.primary_metric = quota_core::PrimaryMetric::Amount;
        cosmetic.avatar = Some("claude".into());
        assert!(!query_source_changed(&base, &cosmetic));

        let mut diff_kind = base.clone();
        diff_kind.kind = ProviderKind::Native {
            provider: "kimi".into(),
        };
        assert!(query_source_changed(&base, &diff_kind));

        let mut diff_variant = base.clone();
        diff_variant.plan_variant = PlanVariant::Weekly;
        assert!(query_source_changed(&base, &diff_variant));

        let mut agy = base.clone();
        agy.kind = ProviderKind::Native {
            provider: "antigravity".into(),
        };
        let mut agy_cli = agy.clone();
        agy_cli.prefer_antigravity_cli = true;
        assert!(query_source_changed(&agy, &agy_cli));

        let mut diff_url = base.clone();
        diff_url.base_url = Some("https://api.example.com".into());
        assert!(query_source_changed(&base, &diff_url));

        let mut diff_key1 = base.clone();
        diff_key1.api_key_enc = Some("v1:aaa".into());
        assert!(query_source_changed(&base, &diff_key1));

        let mut diff_key2 = base.clone();
        diff_key2.api_key2_enc = Some("v1:bbb".into());
        assert!(query_source_changed(&base, &diff_key2));

        // 2) clear_balance_alerts_for_entries 仅清理指定条目，clear_all_entries 清空磁盘全局状态
        let dir = std::env::temp_dir().join(format!("qt-r5-m11-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let alert_path = dir.join("alert_state.json");
        let id_target = "r5-m11-clear-target";
        let id_keep = "r5-m11-clear-keep";

        for pid in [id_target, id_keep] {
            crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .remove(pid);
            crate::state::LOW_BALANCE_WINDOWS
                .lock()
                .unwrap()
                .remove(pid);
            let mut low_w = UsageData {
                used: Some(92.0),
                total: None,
                unit: Some("%".into()),
                plan_name: Some("Antigravity（Claude · week）".into()),
                ..Default::default()
            };
            low_w.extra = Some(serde_json::json!({
                "window_key_contract": "quota-core/v1",
                "window_key": format!("Antigravity::{pid}::week"),
            }));
            let action = evaluate_and_commit_balance_alert(
                &alert_path,
                "",
                &entry(pid),
                None,
                None,
                &[low_w],
                20,
                90,
            );
            assert!(matches!(action, BalanceAlertAction::LowNotify { .. }));
        }

        clear_balance_alerts_for_entries(&alert_path, &[id_target]);
        assert!(
            !crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .contains(id_target)
        );
        assert!(
            !crate::state::LOW_BALANCE_WINDOWS
                .lock()
                .unwrap()
                .contains_key(id_target)
        );
        assert!(
            crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .contains(id_keep)
        );
        let after_partial = crate::alert_state::AlertState::load(&alert_path);
        assert!(!after_partial.low_balance.contains(id_target));
        assert!(!after_partial.low_windows.contains_key(id_target));
        assert!(after_partial.low_balance.contains(id_keep));

        clear_balance_alerts_for_entries(&alert_path, &[id_keep]);

        let all_alert_path = dir.join("alert_state_all.json");
        let mut seeded_all = crate::alert_state::AlertState::default();
        seeded_all.low_balance.insert("r5-m11-all-1".into());
        seeded_all
            .low_windows
            .entry("r5-m11-all-1".into())
            .or_default()
            .insert("w0".into());
        seeded_all.save(&all_alert_path).unwrap();
        crate::alert_state::transact(|tx| tx.clear_all_entries(&all_alert_path)).unwrap();
        let wiped = crate::alert_state::AlertState::load(&all_alert_path);
        assert!(wiped.low_balance.is_empty());
        assert!(wiped.low_windows.is_empty());
        assert!(wiped.pending_recovery.is_empty());

        // 3) commit_refetch_result_with_live_check：revision 递增 / bump_all / 非 live / 旧序号乱序提交均拒绝且零副作用
        let commit_dir = dir.join("commit-sandbox");
        let paths = crate::state::DataPaths::new(Some(commit_dir.clone())).unwrap();
        let commit_guard = crate::state::commit_guard_for_path(paths.root());
        let catalog = quota_core::load_effective(paths.root());
        let vault = quota_core::Vault::open(&InMemoryStore::new()).unwrap();
        let engine = quota_core::QueryEngine::with_default_client().unwrap();
        let state = AppState {
            mode: quota_core::RuntimeMode::Installed {
                data_dir: Some(commit_dir),
            },
            engine: std::sync::RwLock::new(engine),
            vault,
            paths,
            settings: std::sync::RwLock::new(crate::settings::Settings::default()),
            results: std::sync::RwLock::new(std::collections::HashMap::new()),
            snapshots_pending: false.into(),
            commit_guard,
            #[cfg(desktop)]
            poll_scheduler: Default::default(),
            querying: Default::default(),
            message_center: Default::default(),
            resolved_theme: std::sync::RwLock::new(false),
            update_ctl: std::sync::RwLock::new(crate::update_ctl::UpdateCtlState::default()),
            installer_downloads: Default::default(),
            webdav: Default::default(),
            github_auth: crate::github_auth_ctl::GithubAuthCtl::default(),
            last_peak: std::sync::RwLock::new(std::collections::HashMap::new()),
            catalog: std::sync::RwLock::new(catalog),
            catalog_updating: std::sync::atomic::AtomicBool::new(false),
            history: std::sync::Mutex::new(quota_core::HistoryStore::open_in_memory().unwrap()),
        };

        let pid = "r5-m11-commit-p";
        crate::state::LOW_BALANCE_NOTIFIED
            .lock()
            .unwrap()
            .remove(pid);
        crate::state::LOW_BALANCE_WINDOWS
            .lock()
            .unwrap()
            .remove(pid);
        let low_row = UsageData {
            used: Some(92.0),
            total: None,
            unit: Some("%".into()),
            plan_name: Some("Antigravity".into()),
            extra: Some(serde_json::json!({
                "window_key_contract": "quota-core/v1",
                "window_key": format!("Antigravity::{pid}::week"),
            })),
            ..Default::default()
        };

        // 3a) bump_entry_rev 使旧 ticket 失效
        let stale_ticket = state.commit_guard.tracker.issue_ticket(pid);
        state.commit_guard.tracker.bump_entry_rev(pid, false);
        assert!(
            commit_refetch_result_with_live_check(
                &state,
                &entry(pid),
                Ok(vec![low_row.clone()]),
                stale_ticket,
                || true,
            )
            .is_err()
        );

        // 3b) bump_all 使所有未提交 ticket 失效
        let bumped_all_ticket = state.commit_guard.tracker.issue_ticket(pid);
        state.commit_guard.tracker.bump_all();
        assert!(
            commit_refetch_result_with_live_check(
                &state,
                &entry(pid),
                Ok(vec![low_row.clone()]),
                bumped_all_ticket,
                || true,
            )
            .is_err()
        );

        // 3c) 条目已被删除（still_live_fn 返回 false）
        let dead_ticket = state.commit_guard.tracker.issue_ticket(pid);
        assert!(
            commit_refetch_result_with_live_check(
                &state,
                &entry(pid),
                Ok(vec![low_row.clone()]),
                dead_ticket,
                || false,
            )
            .is_err()
        );
        assert!(state.results.read().unwrap().is_empty());
        assert!(
            state
                .history
                .lock()
                .unwrap()
                .export_rows()
                .unwrap()
                .is_empty()
        );
        assert!(
            !crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .contains(pid)
        );
        assert!(
            crate::alert_state::AlertState::load(&state.paths.alert_state())
                .low_balance
                .is_empty()
        );

        // 3d) 并发乱序：ticket_new 先提交健康数据后，迟到的 ticket_old 不得覆盖结果、写历史或触发告警
        let ticket_old = state.commit_guard.tracker.issue_ticket(pid);
        let ticket_new = state.commit_guard.tracker.issue_ticket(pid);
        let healthy_row = UsageData {
            used: Some(30.0),
            total: Some(100.0),
            unit: Some("%".into()),
            plan_name: Some("Antigravity".into()),
            ..Default::default()
        };
        let (outcome_new, action_new) = commit_refetch_result_with_live_check(
            &state,
            &entry(pid),
            Ok(vec![healthy_row]),
            ticket_new,
            || true,
        )
        .expect("新序号应成功提交");
        assert!(outcome_new.ok);
        assert!(matches!(
            action_new,
            None | Some(BalanceAlertAction::Silent)
        ));

        assert!(
            commit_refetch_result_with_live_check(
                &state,
                &entry(pid),
                Ok(vec![low_row]),
                ticket_old,
                || true,
            )
            .is_err(),
            "迟到旧序号不得反超已提交的新结果"
        );
        let persisted = state.results.read().unwrap().get(pid).cloned().unwrap();
        assert_eq!(persisted.data.unwrap()[0].used, Some(30.0));
        assert_eq!(
            state.history.lock().unwrap().export_rows().unwrap().len(),
            1
        );
        assert!(
            !crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .contains(pid)
        );
        assert!(
            crate::state::LOW_BALANCE_WINDOWS
                .lock()
                .unwrap()
                .get(pid)
                .is_none()
        );
        assert!(
            crate::alert_state::AlertState::load(&state.paths.alert_state())
                .low_balance
                .is_empty()
        );

        clear_balance_alerts_for_entries(&state.paths.alert_state(), &[pid]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn make_sandbox_state(root: &std::path::Path) -> std::sync::Arc<AppState> {
        let paths = crate::state::DataPaths::new(Some(root.to_path_buf())).unwrap();
        let commit_guard = crate::state::commit_guard_for_path(paths.root());
        let catalog = quota_core::load_effective(paths.root());
        let vault = quota_core::Vault::open(&InMemoryStore::new()).unwrap();
        let engine = quota_core::QueryEngine::with_default_client().unwrap();
        std::sync::Arc::new(AppState {
            mode: quota_core::RuntimeMode::Installed {
                data_dir: Some(root.to_path_buf()),
            },
            engine: std::sync::RwLock::new(engine),
            vault,
            paths,
            settings: std::sync::RwLock::new(crate::settings::Settings::default()),
            results: std::sync::RwLock::new(std::collections::HashMap::new()),
            snapshots_pending: false.into(),
            commit_guard,
            #[cfg(desktop)]
            poll_scheduler: Default::default(),
            querying: Default::default(),
            message_center: Default::default(),
            resolved_theme: std::sync::RwLock::new(false),
            update_ctl: std::sync::RwLock::new(crate::update_ctl::UpdateCtlState::default()),
            installer_downloads: Default::default(),
            webdav: Default::default(),
            github_auth: crate::github_auth_ctl::GithubAuthCtl::default(),
            last_peak: std::sync::RwLock::new(std::collections::HashMap::new()),
            catalog: std::sync::RwLock::new(catalog),
            catalog_updating: std::sync::atomic::AtomicBool::new(false),
            history: std::sync::Mutex::new(quota_core::HistoryStore::open_in_memory().unwrap()),
        })
    }

    // ---- 条目查询单飞 ------------------------------------------------------

    /// Windows 发布版主线程栈为 1 MiB。IPC 分派和任务入队会同时保留多份
    /// 命令状态，给内联 Future 留 16 KiB 预算，不依赖调试版的额外装箱。
    #[test]
    fn query_provider_future_stays_within_ipc_stack_budget() {
        fn future_size<F>(_: fn(AppHandle, String) -> F) -> usize {
            size_of::<F>()
        }

        let bytes = future_size(query_provider);
        assert!(
            bytes <= 16 * 1024,
            "query_provider 的 Future 占 {bytes} 字节，超出手动刷新 IPC 的栈预算"
        );
    }

    const DEEPSEEK_BALANCE_BODY: &str =
        r#"{"is_available":true,"balance_infos":[{"currency":"CNY","total_balance":"88.00"}]}"#;

    /// 慢响应 mock：每次请求挂起 `delay` 后返回 `body`（`fail` 为真则超时）；
    /// 统计总次数与并发峰值。
    struct SlowHttp {
        delay: std::time::Duration,
        fail: bool,
        calls: std::sync::atomic::AtomicUsize,
        in_flight: std::sync::atomic::AtomicUsize,
        peak_in_flight: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl quota_core::http::HttpClient for SlowHttp {
        async fn execute(
            &self,
            _req: quota_core::http::HttpRequest,
        ) -> Result<quota_core::http::HttpResponse, quota_core::http::HttpError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let now = self
                .in_flight
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            self.peak_in_flight
                .fetch_max(now, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            self.in_flight
                .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail {
                return Err(quota_core::http::HttpError::Timeout);
            }
            Ok(quota_core::http::HttpResponse {
                status: 200,
                body: DEEPSEEK_BALANCE_BODY.to_string(),
                raw: DEEPSEEK_BALANCE_BODY.as_bytes().to_vec(),
            })
        }
    }

    /// 沙箱目录守卫：测试结束（含 panic 提前返回）时删除目录，不在系统临时
    /// 目录留残留。
    struct SandboxDir(std::path::PathBuf);

    impl Drop for SandboxDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 沙箱状态 + 慢响应引擎 + 已落盘的启用条目。
    fn sandbox_with_slow_http(
        tag: &str,
        delay: std::time::Duration,
        fail: bool,
    ) -> (
        std::sync::Arc<AppState>,
        std::sync::Arc<SlowHttp>,
        ProviderEntry,
        SandboxDir,
    ) {
        let root = transfer_path(tag, "unused.json")
            .parent()
            .unwrap()
            .to_path_buf();
        let state = make_sandbox_state(&root);
        let http = std::sync::Arc::new(SlowHttp {
            delay,
            fail,
            calls: Default::default(),
            in_flight: Default::default(),
            peak_in_flight: Default::default(),
        });
        *state.engine.write().unwrap() =
            quota_core::QueryEngine::new(http.clone(), quota_core::DEFAULT_TIMEOUT);
        let mut e = entry(&format!("{tag}-deepseek"));
        e.set_api_key(&state.vault, "sk-k").unwrap();
        AppConfig {
            providers: vec![e.clone()],
            ..Default::default()
        }
        .save(&state.paths.config())
        .unwrap();
        (state, http, e, SandboxDir(root))
    }

    #[tokio::test(start_paused = true)]
    async fn round4_join_delivers_the_committed_sample_even_after_deletion() {
        let (state, http, entry, _dir) =
            sandbox_with_slow_http("r4-join", std::time::Duration::from_secs(1), false);
        let ticket = || state.commit_guard.tracker.issue_ticket(&entry.id);
        let (leader, joined) = tokio::join!(biased;
            async {
                let result = query_and_commit(&state, &entry, ticket()).await.unwrap();
                remove_provider_from_config(&state, &entry.id).unwrap();
                result
            },
            query_and_commit(&state, &entry, ticket()),
        );
        let (outcome, publication) = joined.unwrap();
        assert_eq!(http.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(outcome.ok);
        assert_eq!(outcome.at, leader.0.at);
        assert_eq!(outcome.data, leader.0.data);
        assert!(matches!(publication, QueryPublication::Joined));
    }

    #[test]
    fn round4_read_and_manual_admission_reject_a_cli_replaced_source() {
        let path = transfer_path("r4-source", "config.json");
        let dir = SandboxDir(path.parent().unwrap().into());
        let state = make_sandbox_state(&dir.0);
        let id = "r4-manual";
        let old = entry(id);
        let source = std::sync::Arc::new(source_fingerprint(&old));
        state.results.write().unwrap().insert(
            id.into(),
            EntryState {
                source: Some(source),
                ..EntryState::from_sample(vec![UsageData::default()], 17, Some(&old.kind))
            },
        );
        let cfg = |p: ProviderEntry| {
            AppConfig {
                providers: vec![p],
                ..Default::default()
            }
            .save(&path)
            .unwrap()
        };
        cfg(old.clone());
        assert_eq!(visible_provider_states(&state)[id].at, Some(17));
        let ticket = state.commit_guard.tracker.issue_ticket(id);
        crate::alert_state::commit_low_edge(&state.paths.alert_state(), &[id], &[], None).unwrap();
        crate::alert_state::hydrate_low_balance_notified(&state.paths.alert_state());
        let notice = BalanceNotice {
            kind: BalanceNoticeKind::LowBalance,
            provider_id: id.into(),
            name: id.into(),
            remaining_percent: 1.,
            at: 1,
            seq: Some(9),
        };
        state
            .message_center
            .lock()
            .unwrap()
            .accept_balance_notices([&notice], 1);
        cfg(ProviderEntry {
            base_url: Some("https://changed.invalid".into()),
            ..old
        });
        assert!(!visible_provider_states(&state).contains_key(id));
        let (_, next, _) = prepare_refetch(&state, id, None, |_| {}).unwrap();
        assert_ne!(next.rev, ticket.rev);
        assert!(!state.results.read().unwrap().contains_key(id));
        assert!(
            !crate::alert_state::AlertState::load(&state.paths.alert_state())
                .low_balance
                .contains(id)
        );
        assert!(
            !crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .contains(id)
        );
        assert!(state.message_center.lock().unwrap().accept_balance_notices(
            [&BalanceNotice {
                seq: Some(1),
                ..notice
            }],
            2
        ));
    }

    #[test]
    fn round4_snapshot_waits_for_config_recovery_before_first_write() {
        for original in [Some("{broken"), None] {
            let path = transfer_path("r4-boot-cache", "config.json");
            let dir = SandboxDir(path.parent().unwrap().into());
            quota_core::Vault::open(&quota_core::FileStore::new(quota_core::portable_key_path(
                &dir.0,
            )))
            .unwrap();
            let keep = entry("r4-keep");
            let swap = entry("r4-swap");
            let snapshot = |p: &ProviderEntry| SnapshotEntry {
                data: vec![UsageData::default()],
                at: 42,
                source_hash: Some(source_fingerprint(p).digest()),
            };
            let cache = dir.0.join("cache.json");
            Snapshots {
                entries: [
                    (keep.id.clone(), snapshot(&keep)),
                    (swap.id.clone(), snapshot(&swap)),
                ]
                .into(),
            }
            .save(&cache)
            .unwrap();
            if let Some(text) = original {
                std::fs::write(&path, text).unwrap();
            }
            let state = AppState::init(quota_core::RuntimeMode::Portable {
                root: dir.0.clone(),
            })
            .unwrap();
            save_snapshots_serialized(&state);
            assert_eq!(
                Snapshots::load(&cache).entries.len(),
                2,
                "尚未读到配置文件，不能清空缓存"
            );
            let cfg = AppConfig {
                providers: vec![
                    keep.clone(),
                    ProviderEntry {
                        base_url: Some("https://changed.invalid".into()),
                        ..swap
                    },
                ],
                ..Default::default()
            };
            cfg.save(&path).unwrap();
            save_snapshots_serialized(&state);
            assert_eq!(Snapshots::load(&cache).entries.len(), 1);
            assert_eq!(state.results.read().unwrap()[&keep.id].at, Some(42));
            assert!(!state.results.read().unwrap().contains_key("r4-swap"));
        }
    }

    #[test]
    fn round4_patch_replaces_bad_series_without_resetting_neighbours() {
        let path = transfer_path("r4-series-patch", "settings.json");
        let dir = SandboxDir(path.parent().unwrap().into());
        let state = make_sandbox_state(&dir.0);
        std::fs::write(
            &path,
            r#"{"theme":"dark","future":7,"usage_comparison_series":"bad"}"#,
        )
        .unwrap();
        let patch = SettingsPatch {
            usage_comparison_series: Some(vec![]),
            ..Default::default()
        };
        commit_settings(&state, SettingsChange::Patch(&patch), |_| {}).unwrap();
        let disk: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(disk["theme"], "dark");
        assert_eq!(disk["future"], 7);
        assert_eq!(disk["usage_comparison_series"], serde_json::json!([]));
    }

    #[test]
    fn round4_clear_reports_blocked_alert_file() {
        let path = transfer_path("r4-alert-clear", "alert_state.json");
        let dir = SandboxDir(path.parent().unwrap().into());
        let state = make_sandbox_state(&dir.0);
        std::fs::create_dir(&path).unwrap();
        assert!(clear_all_data_with_barrier(&state).is_err());
    }

    #[test]
    fn round4_clear_replaces_bad_series_but_reports_an_unwritable_settings_file() {
        let path = transfer_path("r4-clear", "settings.json");
        let dir = SandboxDir(path.parent().unwrap().into());
        let state = make_sandbox_state(&dir.0);
        std::fs::write(&path, r#"{"usage_comparison_series":"invalid","future":9}"#).unwrap();
        clear_all_data_with_barrier(&state).unwrap();
        let disk: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            disk,
            serde_json::json!({"usage_comparison_series":[],"future":9})
        );
        std::fs::write(&path, "not JSON").unwrap();
        assert!(clear_all_data_with_barrier(&state).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not JSON");
    }

    /// 契约：同一条目任一时刻至多一个在途查询——在途期间到达的触发（轮询
    /// 到点、手动刷新、悬停面板刷新）并入在途那次、拿到同一份结果，不叠加
    /// 第二个在途请求；上一次查询结束后到点的触发才发起新查询。
    #[tokio::test(start_paused = true)]
    async fn concurrent_triggers_for_one_entry_share_a_single_inflight_query() {
        use std::sync::atomic::Ordering;
        // 10 秒的慢响应：落在非 CLI 路径 15 秒上限内，一次查询即成功（不走重试）
        let (state, http, entry, _sandbox) =
            sandbox_with_slow_http("single-flight", std::time::Duration::from_secs(10), false);
        let ticket = || state.commit_guard.tracker.issue_ticket(&entry.id);
        let (first, second, third) = tokio::join!(
            query_and_commit(&state, &entry, ticket()),
            query_and_commit(&state, &entry, ticket()),
            query_and_commit(&state, &entry, ticket()),
        );
        assert_eq!(
            http.calls.load(Ordering::SeqCst),
            1,
            "同一条目应只有一个在途查询"
        );
        assert_eq!(http.peak_in_flight.load(Ordering::SeqCst), 1);
        let commits = [first.unwrap(), second.unwrap(), third.unwrap()];
        assert_eq!(
            commits
                .iter()
                .filter(|(_, role)| matches!(role, QueryPublication::Publish(_)))
                .count(),
            1,
            "一份在途结果只应触发一次快照落盘、托盘重建与广播"
        );
        for (outcome, publication) in commits {
            assert!(outcome.ok);
            assert_eq!(outcome.data.unwrap()[0].remaining, Some(88.0));
            assert!(
                matches!(
                    publication,
                    QueryPublication::Joined
                        | QueryPublication::Publish(None | Some(BalanceAlertAction::Silent))
                ),
                "并入的触发不重复派发提醒：{publication:?}"
            );
        }
        // 并入的触发不重复提交：历史只落一份
        assert_eq!(
            state.history.lock().unwrap().export_rows().unwrap().len(),
            1
        );

        // 上一次查询已结束：下一次到点的触发照常发起新查询
        let (next, role) = query_and_commit(&state, &entry, ticket()).await.unwrap();
        assert!(matches!(role, QueryPublication::Publish(_)));
        assert!(next.ok);
        assert_eq!(http.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn disk_key_change_rejects_inflight_sample_even_before_scheduler_sync() {
        let (state, _http, entry, _sandbox) =
            sandbox_with_slow_http("disk-key-change", std::time::Duration::from_secs(5), false);
        let ticket = state.commit_guard.tracker.issue_ticket(&entry.id);
        let request = {
            let state = state.clone();
            let entry = entry.clone();
            tokio::spawn(async move { query_and_commit(&state, &entry, ticket).await })
        };
        tokio::task::yield_now().await;
        let mut cfg = AppConfig::load(&state.paths.config()).unwrap();
        cfg.providers[0]
            .set_api_key(&state.vault, "test-replacement")
            .unwrap();
        cfg.save(&state.paths.config()).unwrap();
        assert!(
            request.await.unwrap().is_err(),
            "磁盘换源后，旧票据即使尚未递增也不能提交"
        );
        assert!(state.results.read().unwrap().is_empty());
        assert!(
            state
                .history
                .lock()
                .unwrap()
                .export_rows()
                .unwrap()
                .is_empty()
        );
        save_snapshots_serialized(&state);
        assert!(Snapshots::load(&state.paths.snapshot()).entries.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn round2_snapshot_restart_checks_hash_keeps_legacy_and_never_serializes_keys() {
        let (state, _, entry, dir) =
            sandbox_with_slow_http("round2-cache", std::time::Duration::from_secs(1), false);
        let ticket = state.commit_guard.tracker.issue_ticket(&entry.id);
        query_and_commit(&state, &entry, ticket).await.unwrap();
        save_snapshots_serialized(&state);
        let raw = std::fs::read_to_string(state.paths.snapshot()).unwrap();
        let mut json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(json[&entry.id]["source_hash"].as_str().unwrap().len(), 64);
        assert!(!raw.contains(entry.api_key_enc.as_ref().unwrap()));
        assert!(!raw.contains("sk-k"), "测试查询使用的明文凭据不得进入缓存");
        let load = || {
            crate::state::restore_snapshots(
                &state.paths,
                &AppConfig::load(&state.paths.config()).unwrap(),
            )
        };
        let mut cfg = AppConfig::load(&state.paths.config()).unwrap();
        cfg.providers[0].pricing = Some(quota_core::PricingConfig {
            model: Some("other-price".into()),
            ..Default::default()
        });
        cfg.save(&state.paths.config()).unwrap();
        assert!(load().contains_key(&entry.id), "换计价展示仍是同一来源");
        cfg.providers[0]
            .set_api_key(&state.vault, "new-test-account")
            .unwrap();
        cfg.save(&state.paths.config()).unwrap();
        assert!(!load().contains_key(&entry.id));
        json[&entry.id]
            .as_object_mut()
            .unwrap()
            .remove("source_hash");
        std::fs::write(state.paths.snapshot(), json.to_string()).unwrap();
        assert!(load()[&entry.id].from_snapshot);
        drop(dir);
    }

    #[tokio::test(start_paused = true)]
    async fn snapshot_writer_rechecks_source_after_result_commit() {
        let (state, _, entry, _sandbox) =
            sandbox_with_slow_http("snapshot-origin", std::time::Duration::from_secs(1), false);
        let ticket = state.commit_guard.tracker.issue_ticket(&entry.id);
        query_and_commit(&state, &entry, ticket).await.unwrap();
        let mut cfg = AppConfig::load(&state.paths.config()).unwrap();
        cfg.providers[0].name = "改名".into();
        cfg.save(&state.paths.config()).unwrap();
        save_snapshots_serialized(&state);
        assert!(
            Snapshots::load(&state.paths.snapshot())
                .entries
                .contains_key(&entry.id)
        );
        cfg.providers[0].use_proxy = true;
        cfg.save(&state.paths.config()).unwrap();
        save_snapshots_serialized(&state);
        assert!(
            Snapshots::load(&state.paths.snapshot()).entries.is_empty(),
            "不把上个来源的成功值写成新来源快照"
        );
    }

    /// 契约：在途查询失败（含超时）同样算「走完」——并入者拿到同一份失败
    /// 结果，之后的触发照常发起新查询，闸门不因失败而卡死或积压排队。
    #[tokio::test(start_paused = true)]
    async fn failed_inflight_query_also_releases_the_flight_for_later_triggers() {
        use std::sync::atomic::Ordering;
        let (state, http, entry, _sandbox) = sandbox_with_slow_http(
            "single-flight-fail",
            std::time::Duration::from_secs(30),
            true,
        );
        let started = tokio::time::Instant::now();
        let ticket = || state.commit_guard.tracker.issue_ticket(&entry.id);
        let (first, second) = tokio::join!(
            query_and_commit(&state, &entry, ticket()),
            query_and_commit(&state, &entry, ticket()),
        );
        let commits = [first.unwrap(), second.unwrap()];
        assert_eq!(
            commits
                .iter()
                .filter(|(_, role)| matches!(role, QueryPublication::Publish(_)))
                .count(),
            1,
            "失败结果也只收尾一次"
        );
        for (outcome, _) in commits {
            assert!(!outcome.ok);
            assert_eq!(
                outcome.error.map(|e| e.kind).as_deref(),
                Some("transient"),
                "并入者应拿到与在途那次相同的失败结果"
            );
        }
        // 非 CLI 路径一次查询含一次重试：15s 超时 + 2.5s + 15s 超时；
        // 并入者等待但不再追加
        assert_eq!(http.calls.load(Ordering::SeqCst), 2);
        assert_eq!(started.elapsed(), std::time::Duration::from_millis(32_500));
        let (after, role) = query_and_commit(&state, &entry, ticket()).await.unwrap();
        assert!(matches!(role, QueryPublication::Publish(_)));
        assert!(!after.ok);
        assert_eq!(
            http.calls.load(Ordering::SeqCst),
            4,
            "失败后的新触发应重新发起查询"
        );
    }

    /// 契约：配置变更后的触发不并入旧代次的在途查询——旧结果本就会被票据
    /// 拒收，新配置必须立即用自己的查询拿到结果。
    #[tokio::test(start_paused = true)]
    async fn trigger_after_config_change_does_not_join_the_stale_inflight_query() {
        use std::sync::atomic::Ordering;
        let (state, http, entry, _sandbox) = sandbox_with_slow_http(
            "single-flight-gen",
            std::time::Duration::from_secs(10),
            false,
        );
        let stale_ticket = state.commit_guard.tracker.issue_ticket(&entry.id);
        let stale_state = std::sync::Arc::clone(&state);
        let stale_entry = entry.clone();
        let stale = tokio::spawn(async move {
            query_and_commit(&stale_state, &stale_entry, stale_ticket).await
        });
        tokio::task::yield_now().await; // 旧代次查询已进入在途

        state.commit_guard.tracker.bump_entry_rev(&entry.id, false);
        let (stale, current) = tokio::join!(
            stale,
            query_and_commit(
                &state,
                &entry,
                state.commit_guard.tracker.issue_ticket(&entry.id)
            )
        );
        assert!(stale.unwrap().is_err(), "旧代次的迟到结果应被票据拒收");
        let (outcome, _) = current.unwrap();
        assert!(outcome.ok);
        assert_eq!(
            http.calls.load(Ordering::SeqCst),
            2,
            "配置变更后的触发应立即发起自己的查询"
        );
    }

    /// 契约：并入的触发不拿旧值充数——在途期间发生配置变更，先行者的结果被
    /// 票据拒收时，并入者得到同一个过期错误，而不是结果表里的陈旧结果或凭空
    /// 的默认值。
    #[tokio::test(start_paused = true)]
    async fn joined_trigger_reports_the_rejected_flight_instead_of_a_stale_outcome() {
        use std::sync::atomic::Ordering;
        let (state, http, entry, _sandbox) = sandbox_with_slow_http(
            "single-flight-voided",
            std::time::Duration::from_secs(10),
            false,
        );
        let leader_ticket = state.commit_guard.tracker.issue_ticket(&entry.id);
        let leader_state = std::sync::Arc::clone(&state);
        let leader_entry = entry.clone();
        let leader = tokio::spawn(async move {
            query_and_commit(&leader_state, &leader_entry, leader_ticket).await
        });
        tokio::task::yield_now().await; // 先行者已进入在途

        let joiner_ticket = state.commit_guard.tracker.issue_ticket(&entry.id);
        let joiner_state = std::sync::Arc::clone(&state);
        let joiner_entry = entry.clone();
        let joiner = tokio::spawn(async move {
            query_and_commit(&joiner_state, &joiner_entry, joiner_ticket).await
        });
        tokio::task::yield_now().await; // 并入者已排在在途查询之后
        state.commit_guard.tracker.bump_entry_rev(&entry.id, false);

        let (leader, joiner) = tokio::join!(leader, joiner);
        let leader_err = leader.unwrap().unwrap_err();
        let joiner_err = joiner
            .unwrap()
            .expect_err("并入者不得拿结果表里的旧值或默认值充数");
        assert_eq!(joiner_err, leader_err);
        assert!(joiner_err.contains("已过期"), "{joiner_err}");
        assert!(
            state.results.read().unwrap().get(&entry.id).is_none(),
            "被拒收的结果谁都不得提交"
        );
        assert_eq!(http.calls.load(Ordering::SeqCst), 1, "并入者不追加查询");
    }

    #[test]
    fn round2_config_commits_retire_only_affected_balance_groups() {
        let path = transfer_path("round2-cards", "accounts.qtray-export");
        let _dir = SandboxDir(path.parent().unwrap().into());
        let state = make_sandbox_state(&_dir.0);
        let cfg = AppConfig {
            providers: ["keep", "drop", "swap"].map(entry).to_vec(),
            ..Default::default()
        };
        cfg.save(&state.paths.config()).unwrap();
        let notice = |id: &str, seq| BalanceNotice {
            kind: if id == "drop" {
                BalanceNoticeKind::BalanceRecovered
            } else {
                BalanceNoticeKind::LowBalance
            },
            provider_id: id.into(),
            name: id.into(),
            remaining_percent: 10.0,
            at: 100,
            seq: Some(seq),
        };
        let seed = |id, seq| {
            state
                .message_center
                .lock()
                .unwrap()
                .accept_balance_notices([&notice(id, seq)], 100)
        };
        for id in ["keep", "drop", "swap"] {
            assert!(seed(id, 42));
        }
        remove_provider_from_config(&state, "drop").unwrap();
        assert!(seed("drop", 1), "删除须连同旧卡和序号一起清理");
        let replacement = ProviderEntry {
            base_url: Some("https://other.invalid".into()),
            ..entry("swap")
        };
        quota_core::export_config_to_path_with_options(
            &AppConfig {
                providers: vec![entry("keep"), replacement],
                ..Default::default()
            },
            &state.vault,
            None,
            None,
            &quota_core::ExportOptions::Convenient,
            &path,
        )
        .unwrap();
        apply_import_at_with_barrier(&state, &path, &quota_core::ImportOptions::default()).unwrap();
        assert!(!seed("swap", 1), "合并冲突跳过导入项，不能清掉保留账户的卡");
        apply_import_at_with_barrier(&state, &path, &legacy_overwrite_options()).unwrap();
        assert!(seed("swap", 1));
        assert!(seed("drop", 1), "新配置不再包含该账户");
        assert!(!seed("keep", 1));
        clear_all_data_with_barrier(&state).unwrap();
        assert!(seed("keep", 1));
    }

    #[test]
    fn round3_boot_refetch_is_read_only_across_portable_initialization() {
        let gate = crate::state::BootGate::new(quota_core::RuntimeMode::Portable {
            root: "unused".into(),
        });
        for _ in 0..2 {
            let boot = boot_snapshot(Some(&gate), false);
            assert!(boot.pending_portable_init && !boot.ready && !boot.instance_already_running);
        }
        let mode = gate.claim().unwrap();
        assert!(boot_snapshot(Some(&gate), true).portable_init_in_progress);
        gate.finish(mode, true);
        for snapshot in [boot_snapshot(Some(&gate), true), boot_snapshot(None, true)] {
            assert!(snapshot.ready && !snapshot.instance_already_running);
        }
    }

    #[test]
    fn round3_series_operations_use_disk_and_remove_uninitialized_key() {
        let archive = transfer_path("round3-series", "backup.qtray-export");
        let dir = SandboxDir(archive.parent().unwrap().into());
        let state = make_sandbox_state(&dir.0);
        let cfg = AppConfig {
            providers: vec![entry("local"), entry("imported")],
            ..Default::default()
        };
        cfg.save(&state.paths.config()).unwrap();
        let row = |id: &str| quota_core::UsageComparisonSeries {
            provider_id: id.into(),
            window_key: "daily".into(),
            color_slot: 0,
            metric: None,
        };
        let settings = state.paths.settings();
        let write_disk = |rows| {
            std::fs::write(
                &settings,
                serde_json::json!({
                    "future": 42, "usage_comparison_series": rows,
                })
                .to_string(),
            )
            .unwrap()
        };
        let read_disk = || {
            serde_json::from_slice::<serde_json::Value>(&std::fs::read(&settings).unwrap()).unwrap()
        };
        let export = |rows: Option<&[quota_core::UsageComparisonSeries]>| {
            export_configuration_at(
                &state.paths.config(),
                &archive,
                &state.vault,
                None,
                rows,
                &quota_core::ExportOptions::Convenient,
            )
            .unwrap();
        };
        write_disk(vec![row("local")]);
        export(Some(&[row("local"), row("imported")]));
        let merged =
            apply_import_at_with_barrier(&state, &archive, &quota_core::ImportOptions::default())
                .unwrap();
        assert!(merged.degraded.is_empty());
        assert_eq!(
            (merged.counts.series_added, merged.counts.series_skipped),
            (1, 1)
        );
        assert_eq!(
            read_disk()["usage_comparison_series"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        write_disk(vec![row("cli-later"), row("imported")]);
        remove_provider_from_config(&state, "imported").unwrap();
        assert_eq!(
            read_disk()["usage_comparison_series"],
            serde_json::json!([row("cli-later")])
        );
        assert_eq!(
            state.settings.read().unwrap().usage_comparison_series,
            Some(vec![row("cli-later")])
        );
        let corrupt_series = || {
            std::fs::write(
                &settings,
                r#"{"future":42,"usage_comparison_series":"bad"}"#,
            )
            .unwrap()
        };
        corrupt_series();
        export(Some(&[row("imported")]));
        let replaced =
            apply_import_at_with_barrier(&state, &archive, &legacy_overwrite_options()).unwrap();
        assert!(replaced.degraded.is_empty());
        assert_eq!(
            read_disk()["usage_comparison_series"],
            serde_json::json!([row("imported")])
        );
        corrupt_series();
        export(None);
        let overwritten =
            apply_import_at_with_barrier(&state, &archive, &legacy_overwrite_options()).unwrap();
        assert!(overwritten.degraded.is_empty());
        assert!(read_disk().get("usage_comparison_series").is_none());
        assert_eq!(read_disk()["future"], 42);
    }

    #[test]
    fn round3_expired_recovery_is_consumed_without_calling_delivery_sink() {
        let path = transfer_path("round3-ttl", "config.json");
        let dir = SandboxDir(path.parent().unwrap().into());
        let state = make_sandbox_state(&dir.0);
        let p = entry("round3-ttl");
        AppConfig {
            providers: vec![p.clone()],
            ..Default::default()
        }
        .save(&path)
        .unwrap();
        let guard = &state.commit_guard;
        for (action, at, expected) in [
            (
                BalanceAlertAction::Recovered {
                    remaining_percent: 98.,
                },
                1,
                false,
            ),
            (
                BalanceAlertAction::Recovered {
                    remaining_percent: 98.,
                },
                crate::state::now_ms(),
                true,
            ),
            (
                BalanceAlertAction::LowNotify {
                    remaining_percent: 2.,
                },
                1,
                true,
            ),
        ] {
            let ticket = guard.tracker.issue_ticket(&p.id);
            remember_balance_alert(guard, &p, ticket, action, at);
            let mut sent = false;
            deliver_pending_balance_alert(guard, &state.paths, &p.id, ticket, |_| {
                sent = true;
                BalanceDelivery::MessageCenter
            });
            assert_eq!(sent, expected);
            assert!(guard.tracker.pending_alert(&p.id, ticket).is_none());
        }
    }

    #[test]
    fn round2_comparison_write_preserves_local_json_and_rejects_unreadable_input() {
        let path = transfer_path("round2-series", "settings.json");
        let _dir = SandboxDir(path.parent().unwrap().into());
        let state = make_sandbox_state(&_dir.0);
        let disk = serde_json::json!({"theme":"dark","future":1,"main_window_state":{"width":900,"height":700,"last_tab":"usage"}});
        std::fs::write(&path, disk.to_string()).unwrap();
        persist_usage_comparison_settings(&state, |_| Some(vec![])).unwrap();
        let after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for key in ["theme", "future", "main_window_state"] {
            assert_eq!(after[key], disk[key]);
        }
        assert_eq!(after["usage_comparison_series"], serde_json::json!([]));
        for bytes in ["{broken", "null"] {
            std::fs::write(&path, bytes).unwrap();
            assert!(persist_usage_comparison_settings(&state, |_| None).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bytes);
            assert_eq!(
                state.settings.read().unwrap().usage_comparison_series,
                Some(vec![])
            );
        }
    }

    #[test]
    fn round3_proxy_config_error_leaves_disk_and_live_route_retryable() {
        let path = transfer_path("round3-proxy-commit", "config.json");
        let dir = SandboxDir(path.parent().unwrap().into());
        let state = make_sandbox_state(&dir.0);
        state
            .settings
            .read()
            .unwrap()
            .save(&state.paths.settings())
            .unwrap();
        let disk = std::fs::read(state.paths.settings()).unwrap();
        let mut p = entry("route");
        p.use_proxy = true;
        let ticket = state.commit_guard.tracker.issue_ticket(&p.id);
        let switch = SettingsPatch {
            update_proxy_port: Some(Some(8111)),
            ..Default::default()
        };
        std::fs::write(&path, "{broken").unwrap();
        assert!(
            commit_settings(&state, SettingsChange::Patch(&switch), |_| panic!(
                "坏配置不能换计划"
            ))
            .is_err()
        );
        assert_eq!(std::fs::read(state.paths.settings()).unwrap(), disk);
        assert!(state.settings.read().unwrap().update_proxy_port.is_none());
        assert!(state.commit_guard.tracker.is_config_current(&p.id, ticket));
        AppConfig {
            providers: vec![p.clone()],
            ..Default::default()
        }
        .save(&path)
        .unwrap();
        let saved = commit_settings(&state, SettingsChange::Patch(&switch), |_| {}).unwrap();
        assert_eq!(saved.routed, [p.id.clone()]);
        assert_eq!(
            Settings::load(&state.paths.settings()).update_proxy_port,
            Some(8111)
        );
        assert!(!state.commit_guard.tracker.is_config_current(&p.id, ticket));
    }

    #[cfg(desktop)]
    #[test]
    fn round3_proxy_change_retires_all_state_of_cli_replaced_account() {
        let path = transfer_path("round3-proxy-source", "config.json");
        let dir = SandboxDir(path.parent().unwrap().into());
        let state = make_sandbox_state(&dir.0);
        let id = "round3-replaced";
        let mut p = entry(id);
        p.use_proxy = true;
        state.poll_scheduler.seed_plan(&p);
        let ticket = state.commit_guard.tracker.issue_ticket(id);
        state
            .results
            .write()
            .unwrap()
            .insert(id.into(), EntryState::default());
        crate::alert_state::commit_low_edge(&state.paths.alert_state(), &[id], &[], None).unwrap();
        crate::alert_state::hydrate_low_balance_notified(&state.paths.alert_state());
        remember_balance_alert(
            &state.commit_guard,
            &p,
            ticket,
            BalanceAlertAction::LowNotify {
                remaining_percent: 4.,
            },
            1,
        );
        let mut notice = BalanceNotice {
            kind: BalanceNoticeKind::LowBalance,
            provider_id: id.into(),
            name: p.name.clone(),
            remaining_percent: 4.,
            at: 1,
            seq: Some(42),
        };
        state
            .message_center
            .lock()
            .unwrap()
            .accept_balance_notices([&notice], 1);
        p.api_key_enc = Some("changed-fixture".into());
        AppConfig {
            providers: vec![p],
            ..Default::default()
        }
        .save(&path)
        .unwrap();
        commit_settings(
            &state,
            SettingsChange::Patch(&SettingsPatch {
                update_proxy_port: Some(Some(8112)),
                ..Default::default()
            }),
            |_| {
                assert!(
                    !state.results.read().unwrap().contains_key(id),
                    "先清旧结果，再启用新计划"
                );
            },
        )
        .unwrap();
        assert!(
            state
                .commit_guard
                .tracker
                .pending_deliveries(Some(id))
                .is_empty()
        );
        assert!(
            !crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .contains(id)
        );
        assert!(
            !crate::alert_state::AlertState::load(&state.paths.alert_state())
                .low_balance
                .contains(id)
        );
        notice.seq = Some(1);
        assert!(
            state
                .message_center
                .lock()
                .unwrap()
                .accept_balance_notices([&notice], 2)
        );
    }

    #[test]
    fn round2_proxy_rebuild_retires_only_enabled_routed_tickets_and_rechecks_alert_source() {
        let path = transfer_path("round2-proxy", "config.json");
        let _dir = SandboxDir(path.parent().unwrap().into());
        let state = make_sandbox_state(&_dir.0);
        let mut cfg = AppConfig {
            providers: ["route", "direct", "off"].map(entry).to_vec(),
            ..Default::default()
        };
        cfg.providers[0].use_proxy = true;
        cfg.providers[2].use_proxy = true;
        cfg.providers[2].enabled = false;
        cfg.save(&path).unwrap();
        let old = cfg
            .providers
            .iter()
            .map(|p| state.commit_guard.tracker.issue_ticket(&p.id))
            .collect::<Vec<_>>();
        let alert = BalanceAlertAction::LowNotify {
            remaining_percent: 5.,
        };
        remember_balance_alert(&state.commit_guard, &cfg.providers[0], old[0], alert, 12);
        let mut refreshed = Vec::new();
        commit_settings(
            &state,
            SettingsChange::Patch(&SettingsPatch {
                update_proxy_port: Some(Some(8113)),
                ..Default::default()
            }),
            |p| refreshed.push(p.id.clone()),
        )
        .unwrap();
        assert_eq!(refreshed, ["route"]);
        for (i, p) in cfg.providers.iter().enumerate() {
            assert_eq!(
                state.commit_guard.tracker.is_config_current(&p.id, old[i]),
                i != 0
            );
        }
        let rebound = QueryTicket {
            rev: old[0].rev + 1,
            ..old[0]
        };
        assert!(deliver_pending_balance_alert(
            &state.commit_guard,
            &state.paths,
            "route",
            rebound,
            |_| BalanceDelivery::MessageCenter
        ));
        let ticket = state.commit_guard.tracker.issue_ticket("route");
        remember_balance_alert(&state.commit_guard, &cfg.providers[0], ticket, alert, 13);
        cfg.providers[0].api_key_enc = Some("different-account".into());
        cfg.save(&path).unwrap();
        assert!(!deliver_pending_balance_alert(
            &state.commit_guard,
            &state.paths,
            "route",
            ticket,
            |_| panic!("不同源不能送达")
        ));
        assert!(take_balance_alerts_locked(&state.commit_guard, &state.paths).is_empty());
    }

    #[test]
    fn merge_import_keeps_the_pending_low_edge_for_the_local_source() {
        let id = "merge-pending-low";
        let bundle_path = transfer_path(id, "merge.qtray-export");
        let root = bundle_path.parent().unwrap();
        let state = make_sandbox_state(root);
        let local = antigravity_entry(id);
        AppConfig {
            providers: vec![local.clone()],
            ..Default::default()
        }
        .save(&state.paths.config())
        .unwrap();

        let mut archived = local.clone();
        archived.prefer_antigravity_cli = true;
        quota_core::export_config_to_path_with_options(
            &AppConfig {
                providers: vec![archived, entry("merge-pending-low-added")],
                ..Default::default()
            },
            &state.vault,
            None,
            None,
            &quota_core::ExportOptions::Convenient,
            &bundle_path,
        )
        .unwrap();

        let low_row = UsageData {
            used: Some(92.0),
            unit: Some("%".into()),
            plan_name: Some("Antigravity（Claude · week）".into()),
            extra: Some(serde_json::json!({
                "window_key_contract": "quota-core/v1",
                "window_key": "Antigravity::merge-pending-low::week",
            })),
            ..Default::default()
        };
        let sample = |ticket| {
            commit_refetch_result_with_live_check(
                &state,
                &local,
                Ok(vec![low_row.clone()]),
                ticket,
                || true,
            )
        };
        let ticket = state.commit_guard.tracker.issue_ticket(id);
        assert_eq!(
            sample(ticket).unwrap().1,
            Some(BalanceAlertAction::LowNotify {
                remaining_percent: 8.0
            }),
        );

        apply_import_at_with_barrier(&state, &bundle_path, &quota_core::ImportOptions::default())
            .unwrap();
        let after = AppConfig::load(&state.paths.config()).unwrap();
        assert_eq!(after.providers.len(), 2);
        assert_eq!(after.providers[0], local, "合并冲突以本机来源为准");
        assert!(sample(ticket).is_err(), "导入仍使旧查询票据失效");
        assert!(!deliver_pending_balance_alert(
            &state.commit_guard,
            &state.paths,
            id,
            ticket,
            |_| panic!("导入前的送达票据已作废"),
        ));
        {
            let _barrier = state.commit_guard.barrier.write().unwrap();
            let notices = take_balance_alerts_locked(&state.commit_guard, &state.paths);
            assert_eq!(notices.len(), 1, "合并不能吞掉本机已记录的待发低额");
            assert_eq!(notices[0].provider_id, id);
            assert_eq!(notices[0].kind, BalanceNoticeKind::LowBalance);
            assert_eq!(notices[0].seq, Some(ticket.seq));
            assert!(take_balance_alerts_locked(&state.commit_guard, &state.paths).is_empty());
        }
        assert_eq!(
            sample(state.commit_guard.tracker.issue_ticket(id))
                .unwrap()
                .1,
            Some(BalanceAlertAction::Silent),
            "本机源未变，下一次低额不能重复通知",
        );

        clear_balance_alerts_for_entries(&state.paths.alert_state(), &[id]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn round6_barrier_after_ticket_clear_and_overwrite_import_serialized() {
        use std::sync::{
            Arc, Barrier,
            atomic::{AtomicBool, Ordering},
        };

        let dir = std::env::temp_dir().join(format!("qt-r6-barrier-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // A) clear_all_data_with_barrier 与刚过 accept_and_commit 的在途提交通过 barrier 严格串行，且后清空不留残片
        let clear_dir = dir.join("clear-barrier");
        let state_a = make_sandbox_state(&clear_dir);
        let pid_a = "r6-m7-clear-a";
        let low_row_a = UsageData {
            used: Some(93.0),
            total: None,
            unit: Some("%".into()),
            plan_name: Some("Antigravity（Claude · week）".into()),
            extra: Some(serde_json::json!({
                "window_key_contract": "quota-core/v1",
                "window_key": format!("Antigravity::{pid_a}::week"),
            })),
            ..Default::default()
        };
        AppConfig {
            providers: vec![entry(pid_a)],
            custom_models: Default::default(),
        }
        .save(&state_a.paths.config())
        .unwrap();
        clear_balance_alerts_for_entries(&state_a.paths.alert_state(), &[pid_a]);

        let ticket_a = state_a.commit_guard.tracker.issue_ticket(pid_a);
        let entered_a = Arc::new(Barrier::new(2));
        let release_a = Arc::new(Barrier::new(2));
        let clear_done_a = Arc::new(AtomicBool::new(false));
        let (commit_res_a, clear_res_a) = std::thread::scope(|s| {
            let st1 = Arc::clone(&state_a);
            let e1 = Arc::clone(&entered_a);
            let r1 = Arc::clone(&release_a);
            let row1 = low_row_a.clone();
            let t1 = s.spawn(move || {
                commit_refetch_result_with_hook(
                    &st1,
                    &entry(pid_a),
                    Ok(vec![row1]),
                    ticket_a,
                    || true,
                    || {
                        e1.wait();
                        r1.wait();
                    },
                )
            });

            entered_a.wait();
            let st2 = Arc::clone(&state_a);
            let cd = Arc::clone(&clear_done_a);
            let t2 = s.spawn(move || {
                let res = clear_all_data_with_barrier(&st2);
                cd.store(true, Ordering::SeqCst);
                res
            });

            std::thread::sleep(std::time::Duration::from_millis(30));
            assert!(
                !clear_done_a.load(Ordering::SeqCst),
                "在途提交持 barrier.read 期间 clear_all_data 必须阻塞排队"
            );
            release_a.wait();
            (t1.join().unwrap(), t2.join().unwrap())
        });
        assert!(commit_res_a.is_ok());
        assert!(clear_res_a.is_ok());
        assert!(state_a.results.read().unwrap().is_empty());
        assert!(
            state_a
                .history
                .lock()
                .unwrap()
                .export_rows()
                .unwrap()
                .is_empty()
        );
        assert!(
            AppConfig::load(&state_a.paths.config())
                .unwrap()
                .providers
                .is_empty()
        );
        assert!(
            !crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .contains(pid_a)
        );
        assert!(
            crate::alert_state::AlertState::load(&state_a.paths.alert_state())
                .low_balance
                .is_empty()
        );

        // 反向先后：先 clear 后到达的旧票据必须被 epoch 拒绝且零副作用
        let stale_after_clear = state_a.commit_guard.tracker.issue_ticket(pid_a);
        clear_all_data_with_barrier(&state_a).unwrap();
        assert!(
            commit_refetch_result_with_live_check(
                &state_a,
                &entry(pid_a),
                Ok(vec![low_row_a]),
                stale_after_clear,
                || true,
            )
            .is_err()
        );
        assert!(state_a.results.read().unwrap().is_empty());

        // B) Overwrite 导入持 barrier.write 与刚过 accept_and_commit 的在途提交严格串行，导入后无幽灵告警与残留结果
        let import_dir = dir.join("overwrite-barrier");
        let state_b = make_sandbox_state(&import_dir);
        let pid_old = "r6-m7-old";
        let pid_imported = "r6-m7-imported";
        let bundle_path = dir.join("overwrite.qtray-export");
        let import_cfg = AppConfig {
            providers: vec![entry(pid_imported)],
            custom_models: Default::default(),
        };
        quota_core::export_config_to_path_with_options(
            &import_cfg,
            &state_b.vault,
            Some(&[]),
            None,
            &quota_core::ExportOptions::Convenient,
            &bundle_path,
        )
        .unwrap();
        AppConfig {
            providers: vec![entry(pid_old)],
            custom_models: Default::default(),
        }
        .save(&state_b.paths.config())
        .unwrap();
        clear_balance_alerts_for_entries(&state_b.paths.alert_state(), &[pid_old, pid_imported]);

        let low_row_old = UsageData {
            used: Some(94.0),
            total: None,
            unit: Some("%".into()),
            plan_name: Some("Antigravity（Claude · week）".into()),
            extra: Some(serde_json::json!({
                "window_key_contract": "quota-core/v1",
                "window_key": format!("Antigravity::{pid_old}::week"),
            })),
            ..Default::default()
        };
        let ticket_old = state_b.commit_guard.tracker.issue_ticket(pid_old);
        let entered_b = Arc::new(Barrier::new(2));
        let release_b = Arc::new(Barrier::new(2));
        let import_done_b = Arc::new(AtomicBool::new(false));
        let overwrite_opts = quota_core::ImportOptions {
            password: None,
            strategy: quota_core::ImportStrategy::Overwrite,
        };
        let (commit_res_b, import_res_b) = std::thread::scope(|s| {
            let st1 = Arc::clone(&state_b);
            let e1 = Arc::clone(&entered_b);
            let r1 = Arc::clone(&release_b);
            let row1 = low_row_old.clone();
            let t1 = s.spawn(move || {
                commit_refetch_result_with_hook(
                    &st1,
                    &entry(pid_old),
                    Ok(vec![row1]),
                    ticket_old,
                    || true,
                    || {
                        e1.wait();
                        r1.wait();
                    },
                )
            });

            entered_b.wait();
            let st2 = Arc::clone(&state_b);
            let bp = &bundle_path;
            let opts = &overwrite_opts;
            let id_flag = Arc::clone(&import_done_b);
            let t2 = s.spawn(move || {
                let res = apply_import_at_with_barrier(&st2, bp, opts);
                id_flag.store(true, Ordering::SeqCst);
                res
            });

            std::thread::sleep(std::time::Duration::from_millis(30));
            assert!(
                !import_done_b.load(Ordering::SeqCst),
                "在途提交持 barrier.read 期间 Overwrite 导入必须阻塞排队"
            );
            release_b.wait();
            (t1.join().unwrap(), t2.join().unwrap())
        });
        assert!(commit_res_b.is_ok());
        assert!(import_res_b.is_ok());
        let cfg_after_import = AppConfig::load(&state_b.paths.config()).unwrap();
        assert_eq!(cfg_after_import.providers.len(), 1);
        assert_eq!(cfg_after_import.providers[0].id, pid_imported);
        assert!(state_b.results.read().unwrap().is_empty());
        assert!(
            state_b
                .history
                .lock()
                .unwrap()
                .export_rows()
                .unwrap()
                .is_empty()
        );
        assert!(
            !crate::state::LOW_BALANCE_NOTIFIED
                .lock()
                .unwrap()
                .contains(pid_old)
        );
        assert!(
            crate::alert_state::AlertState::load(&state_b.paths.alert_state())
                .low_balance
                .is_empty()
        );

        // C) save_snapshots_serialized：读 results 与写盘同受 snapshot_lock 串行保护，并发递增写入不回退，孤儿条目不落盘
        let snap_dir = dir.join("snap-lock");
        let state_c = make_sandbox_state(&snap_dir);
        let pid_snap = "r6-l4-snap";
        let pid_orphan = "r6-l4-orphan";
        AppConfig {
            providers: vec![entry(pid_snap)],
            custom_models: Default::default(),
        }
        .save(&state_c.paths.config())
        .unwrap();
        {
            let snap_hold = state_c
                .commit_guard
                .snapshot_lock
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            {
                let mut res = state_c.results.write().unwrap();
                res.insert(
                    pid_snap.into(),
                    EntryState {
                        source: Some(Arc::new(source_fingerprint(&entry(pid_snap)))),
                        data: Some(vec![UsageData {
                            used: Some(10.0),
                            unit: Some("%".into()),
                            ..Default::default()
                        }]),
                        at: Some(1_000),
                        ..Default::default()
                    },
                );
                res.insert(
                    pid_orphan.into(),
                    EntryState {
                        data: Some(vec![UsageData {
                            used: Some(50.0),
                            unit: Some("%".into()),
                            ..Default::default()
                        }]),
                        at: Some(1_000),
                        ..Default::default()
                    },
                );
            }
            std::thread::scope(|s| {
                let st_bg = Arc::clone(&state_c);
                let writer = s.spawn(move || save_snapshots_serialized(&st_bg));
                std::thread::sleep(std::time::Duration::from_millis(25));
                // 在持 snapshot_lock 期间 results 单调推进到 v2，释放锁后排队写盘应直接写最新 v2
                state_c.results.write().unwrap().insert(
                    pid_snap.into(),
                    EntryState {
                        source: Some(Arc::new(source_fingerprint(&entry(pid_snap)))),
                        data: Some(vec![UsageData {
                            used: Some(20.0),
                            unit: Some("%".into()),
                            ..Default::default()
                        }]),
                        at: Some(2_000),
                        ..Default::default()
                    },
                );
                drop(snap_hold);
                writer.join().unwrap();
            });
        }
        let persisted_snaps = crate::snapshot::Snapshots::load(&state_c.paths.snapshot());
        assert_eq!(persisted_snaps.entries.len(), 1);
        let snap_entry = persisted_snaps.entries.get(pid_snap).unwrap();
        assert_eq!(snap_entry.at, 2_000);
        assert_eq!(snap_entry.data[0].used, Some(20.0));
        assert!(!persisted_snaps.entries.contains_key(pid_orphan));

        // D) M6：ephemeral_identity: true 的临时无名行不进入低额/恢复/tracked 告警状态机
        let ephem_low = UsageData {
            used: Some(98.0),
            total: None,
            unit: Some("%".into()),
            plan_name: Some("Antigravity（anon-0 · week）".into()),
            ephemeral_identity: Some(true),
            ..Default::default()
        };
        let ephem_high = UsageData {
            used: Some(1.0),
            total: None,
            unit: Some("%".into()),
            plan_name: Some("Antigravity（anon-1 · week）".into()),
            ephemeral_identity: Some(true),
            ..Default::default()
        };
        assert!(low_balance_breach(std::slice::from_ref(&ephem_low), 20).is_none());
        assert!(balance_recovery_reached(std::slice::from_ref(&ephem_high), 80).is_none());
        let tracked = std::collections::BTreeSet::from(["Antigravity::claude::week".to_string()]);
        let (act_ephem, next_ephem) = resolve_balance_alert_with_tracked(
            true,
            &tracked,
            None,
            &[ephem_low, ephem_high],
            20,
            95,
            &antigravity_entry("fixture").kind,
        );
        assert_eq!(act_ephem, BalanceAlertAction::Silent);
        assert_eq!(next_ephem, tracked);
        let recovered_real = UsageData {
            used: Some(2.0),
            total: None,
            unit: Some("%".into()),
            plan_name: Some("Antigravity（Claude · week）".into()),
            extra: Some(serde_json::json!({
                "window_key_contract": "quota-core/v1",
                "window_key": "Antigravity::claude::week",
            })),
            ..Default::default()
        };
        let (act_rec, next_rec) = resolve_balance_alert_with_tracked(
            true,
            &tracked,
            None,
            &[recovered_real],
            20,
            95,
            &antigravity_entry("fixture").kind,
        );
        assert!(matches!(act_rec, BalanceAlertAction::Recovered { .. }));
        assert!(next_rec.is_empty());

        // Worker 的较新成功采样只写历史，不能吃掉较早发出的唯一可见结果。
        let source = entry("r7-worker-history-only");
        AppConfig {
            providers: vec![source.clone()],
            ..Default::default()
        }
        .save(&state_c.paths.config())
        .unwrap();
        let id = &source.id;
        let foreground = state_c.commit_guard.tracker.issue_ticket(id);
        let worker = state_c.commit_guard.tracker.issue_ticket(id);
        let worker_rows = [UsageData {
            used: Some(55.0),
            unit: Some("%".into()),
            ..Default::default()
        }];
        let mut fresh = Vec::new();
        {
            let history = state_c.history.lock().unwrap();
            assert_eq!(
                crate::background::commit_background_entry_result(
                    crate::background::BackgroundCommitJob {
                        guard: &state_c.commit_guard,
                        paths: &state_c.paths,
                        history: &history,
                        baseline_entry: &source,
                        ticket: worker,
                        data: &worker_rows,
                        at: 1_760_000_000_000,
                    },
                    || true,
                    &mut fresh
                ),
                crate::background::BackgroundCommitOutcome::Committed {
                    alert_evaluated: false,
                }
            );
        }
        let (displayed, action) = commit_refetch_result_with_live_check(
            &state_c,
            &source,
            Ok(vec![UsageData {
                used: Some(90.0),
                unit: Some("%".into()),
                ..Default::default()
            }]),
            foreground,
            || true,
        )
        .expect("后台历史提交不应拒绝前台可见结果");
        assert_eq!(displayed.data.unwrap()[0].used, Some(90.0));
        assert_eq!(
            action,
            Some(BalanceAlertAction::LowNotify {
                remaining_percent: 10.0,
            })
        );
        let history = state_c.history.lock().unwrap().export_rows().unwrap();
        assert_eq!(history.len(), 1, "前台旧样本不能覆盖 Worker 历史");
        assert_eq!(history[0].used, Some(55.0));
        clear_balance_alerts_for_entries(&state_c.paths.alert_state(), &[id]);

        clear_balance_alerts_for_entries(&state_a.paths.alert_state(), &[pid_a]);
        clear_balance_alerts_for_entries(&state_b.paths.alert_state(), &[pid_old, pid_imported]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 契约：清空全部用户数据同步中止在途 GitHub OAuth 会话，并清除磁盘上的
    /// `github_auth.json` 与 `update_cache.json`。
    #[test]
    fn clear_all_data_cancels_github_oauth_and_removes_auth_and_etag_cache() {
        let dir = std::env::temp_dir().join(format!(
            "qt-clear-gh-auth-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let state = make_sandbox_state(&dir);

        // 1) 落盘加密 GitHub 授权 + ETag 缓存
        quota_core::github_auth::save_github_auth(
            state.paths.root(),
            &state.vault,
            "gho_token_cleared_on_wipe",
            Some("octocat".into()),
        )
        .unwrap();
        quota_core::update::save_update_etag_cache(
            state.paths.root(),
            &quota_core::update::UpdateEtagCache {
                etag: r#"W/"etag-1""#.into(),
                tag_name: "v9.9.9".into(),
                html_url: "https://example.com".into(),
                notes: None,
                assets: Vec::new(),
            },
        )
        .unwrap();

        // 2) 同时挂起一个在途授权会话
        let (sid, _) = state.github_auth.reserve_session();
        let cancel = state
            .github_auth
            .activate_session(
                sid,
                "WIPE-1234".into(),
                quota_core::github_auth::GITHUB_DEVICE_VERIFICATION_URI.into(),
                9_999_999,
            )
            .unwrap();
        let aborted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let aborted_clone = std::sync::Arc::clone(&aborted);
        state.github_auth.attach_abort(
            sid,
            Box::new(move || aborted_clone.store(true, std::sync::atomic::Ordering::SeqCst)),
        );

        clear_all_data_with_barrier(&state).unwrap();

        assert!(cancel.is_cancelled(), "清空配置必须取消在途 GitHub 授权");
        assert!(
            aborted.load(std::sync::atomic::Ordering::SeqCst),
            "清空配置必须触发在途轮询的 abort 句柄"
        );
        assert_eq!(
            state.github_auth.current_status(state.paths.root()),
            crate::github_auth_ctl::GithubAuthStatusDto::SignedOut { last_error: None },
            "清空后状态必须回归 SignedOut 且无残留错误"
        );
        assert!(
            !quota_core::github_auth::github_auth_path(state.paths.root()).exists(),
            "github_auth.json 必须删除"
        );
        assert!(
            !quota_core::update::update_cache_path(state.paths.root()).exists(),
            "update_cache.json 必须删除"
        );

        // 3) 若 github_auth.json 无法删除（模拟路径被占用/目录阻塞），clear 返回 Err 且
        //    current_status 如实反映非 SignedOut 磁盘态（广播不再伪造 SignedOut）
        let blocker = quota_core::github_auth::github_auth_path(state.paths.root());
        std::fs::create_dir_all(&blocker).unwrap();
        std::fs::write(blocker.join("lock"), b"x").unwrap();
        assert!(
            clear_all_data_with_barrier(&state).is_err(),
            "github_auth 删除失败应报错"
        );
        assert!(
            matches!(
                state.github_auth.current_status(state.paths.root()),
                crate::github_auth_ctl::GithubAuthStatusDto::Invalid {
                    login: None,
                    last_error: None,
                }
            ),
            "删除失败时 current_status 不得伪造 SignedOut"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
/// 将用户预览过的无凭据 AI 诊断包原子写入保存对话框选定路径。
#[tauri::command]
pub fn write_assist_package(path: String, contents: String) -> Result<(), String> {
    quota_core::update::write_atomic_bytes(std::path::Path::new(&path), contents.as_bytes())
        .map_err(|e| format!("写入 AI 诊断包失败：{e}"))
}

fn resolve_quota_cli_path_from(
    current_exe: &std::path::Path,
    resource_dir: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, String> {
    let file_name = format!("quota{}", std::env::consts::EXE_SUFFIX);
    let mut candidates = vec![current_exe.with_file_name(&file_name)];
    if let Some(resources) = resource_dir {
        candidates.push(resources.join("bin").join(&file_name));
        candidates.push(resources.join(&file_name));
    }
    if let Some(path_value) = std::env::var_os("PATH") {
        candidates.extend(
            std::env::split_paths(&path_value)
                // Windows 系统目录自带同名 quota.exe（NTFS 配额工具），
                // 与本项目 CLI 无关且会拼进外部 Agent 的 PowerShell 提示词，排除
                .filter(|dir| !is_system_dir(dir))
                .map(|dir| dir.join(&file_name)),
        );
    }
    for candidate in &candidates {
        if candidate.is_file() {
            return candidate
                .canonicalize()
                .map_err(|e| format!("解析 quota CLI 路径失败：{e}"));
        }
    }
    Err(format!(
        "未找到 quota CLI 可执行文件；已检查：{}",
        candidates
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join("；")
    ))
}

/// PATH 条目是否为 Windows 系统目录（System32/SysWOW64，大小写不敏感）。
fn is_system_dir(dir: &std::path::Path) -> bool {
    #[cfg(windows)]
    {
        let text = dir.to_string_lossy().to_ascii_lowercase();
        text.ends_with("\\system32") || text.ends_with("\\syswow64")
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        false
    }
}

/// 返回当前开发版或安装包内真实存在的 quota CLI 绝对路径。
#[tauri::command]
pub fn resolve_quota_cli_path(app: AppHandle) -> Result<String, String> {
    let current_exe = std::env::current_exe().map_err(|e| format!("读取当前程序路径失败：{e}"))?;
    let resource_dir = app.path().resource_dir().ok();
    resolve_quota_cli_path_from(&current_exe, resource_dir.as_deref())
        .map(|path| path.to_string_lossy().into_owned())
}
