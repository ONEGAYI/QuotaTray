//! 峰谷定价：按「周几 + 时间段」判定峰/谷，并给出三档价格
//! （输入·缓存命中 / 输入·缓存未命中 / 输出，单位：每 MTokens）。
//!
//! 时间入参一律 epoch 毫秒（纯函数，与 `update` 同约定，测试不碰真实时钟）。
//! 时区：`None` = 本地时区；`Some(分钟)` = 固定 UTC 偏移（预置 DeepSeek 为
//! UTC+8 = 480）。峰谷判定不参与查询链路，纯展示侧功能。

use chrono::{Datelike, TimeZone, Timelike};
use serde::{Deserialize, Serialize};

use crate::config::{ProviderEntry, ProviderKind};
use crate::pricing_catalog::{Catalog, ModelStatus};

/// 星期（serde lowercase：`mon`…`sun`，与 chrono 星期同序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl Weekday {
    /// 转换为 chrono 星期（判定用）。
    fn to_chrono(self) -> chrono::Weekday {
        match self {
            Weekday::Mon => chrono::Weekday::Mon,
            Weekday::Tue => chrono::Weekday::Tue,
            Weekday::Wed => chrono::Weekday::Wed,
            Weekday::Thu => chrono::Weekday::Thu,
            Weekday::Fri => chrono::Weekday::Fri,
            Weekday::Sat => chrono::Weekday::Sat,
            Weekday::Sun => chrono::Weekday::Sun,
        }
    }
}

/// 一档价格。单位：每 MTokens；字段可部分缺失（缺失侧展示 "—"）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PriceTier {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_input: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_miss_input: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<f64>,
}

impl PriceTier {
    /// 三价齐全（预置数据构造与回退判定用）。
    pub fn full(cache_hit_input: f64, cache_miss_input: f64, output: f64) -> Self {
        Self {
            cache_hit_input: Some(cache_hit_input),
            cache_miss_input: Some(cache_miss_input),
            output: Some(output),
        }
    }

    /// 全字段缺失——视为「未提供」（resolve 回退判定与 CLI 列表占位共用）。
    pub fn is_empty(&self) -> bool {
        self.cache_hit_input.is_none() && self.cache_miss_input.is_none() && self.output.is_none()
    }
}

/// 高峰时段窗口：`days` 上每天的 `[start, end)`（左闭右开，同日不跨日）。
/// `end` 额外接受 `"24:00"`（当日结束，用于表达全天窗口）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeakWindow {
    #[serde(default)]
    pub days: Vec<Weekday>,
    /// "HH:MM"（24 小时制）。
    pub start: String,
    /// "HH:MM"（24 小时制；或 "24:00" 表示到当日结束）。
    pub end: String,
}

/// 用户自定义峰谷定价（挂在 [`ProviderEntry::pricing`] 上）。
///
/// 字段级回退预置：`windows` 缺失 = 回退预置时段；显式空数组或无预置 =
/// 恒空闲（允许只配价格不分峰谷）。价格档全字段缺失同样回退预置。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PricingConfig {
    /// 预置模型选择（匹配预置模型 id，大小写不敏感）或自定义展示标签。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// UTC 偏移（分钟，东八区 = 480）；None = 本地时区。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone_offset_minutes: Option<i32>,
    /// 高峰窗口集合；None = 回退预置，Some([]) = 恒空闲。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<Vec<PeakWindow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak: Option<PriceTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off_peak: Option<PriceTier>,
    /// 计价币种（如 "CNY"；自由字符串）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
}

/// 峰谷判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeakKind {
    /// 高峰时段。
    Peak,
    /// 空闲（低谷）时段。
    OffPeak,
}

// ---- 判定（纯函数，epoch ms 入参） -----------------------------------------

/// 峰谷判定：命中任一窗口即高峰（左闭右开）；无窗口恒空闲。
/// 非法时刻串的窗口不参与判定（写入侧 `validate` 已拦截，此处防御）。
pub fn classify(
    windows: &[PeakWindow],
    timezone_offset_minutes: Option<i32>,
    now_ms: u64,
) -> PeakKind {
    let (weekday, minutes) = weekday_minutes(now_ms, timezone_offset_minutes);
    for w in windows {
        let (Some((sh, sm)), Some((eh, em))) = (parse_hhmm(&w.start), parse_hhmm(&w.end)) else {
            continue;
        };
        if !w.days.iter().any(|d| d.to_chrono() == weekday) {
            continue;
        }
        let start = sh as u32 * 60 + sm as u32;
        let end = eh as u32 * 60 + em as u32;
        if start <= minutes && minutes < end {
            return PeakKind::Peak;
        }
    }
    PeakKind::OffPeak
}

/// 下一次峰谷翻转：`(时刻 epoch ms, 翻转后类型)`。
/// 自当前起的下一整分钟向后扫 7 天（分钟粒度）；无窗口或 7 天内不翻转 → None。
pub fn next_change(
    windows: &[PeakWindow],
    timezone_offset_minutes: Option<i32>,
    now_ms: u64,
) -> Option<(u64, PeakKind)> {
    if windows.is_empty() {
        return None;
    }
    let current = classify(windows, timezone_offset_minutes, now_ms);
    let mut t = now_ms - now_ms % 60_000;
    for _ in 0..7 * 24 * 60 {
        // u64 极值附近溢出视为「找不到翻转」（理论路径，checked 保不 panic）
        t = t.checked_add(60_000)?;
        let kind = classify(windows, timezone_offset_minutes, t);
        if kind != current {
            return Some((t, kind));
        }
    }
    None
}

/// epoch 毫秒 → (时区星期, 当日分钟数)。tz None = 本地；非法偏移/超范围
/// 兜底仍基于**入参时刻**的本地时区（保持纯函数——`next_change` 的扫描
/// 依赖同一入参的可重判定），入参超出 chrono 有效范围时落到确定性
/// 兜底值，不读真实时钟、不 panic。
fn weekday_minutes(now_ms: u64, tz: Option<i32>) -> (chrono::Weekday, u32) {
    fn parts<Tz: chrono::TimeZone>(dt: chrono::DateTime<Tz>) -> (chrono::Weekday, u32) {
        (dt.weekday(), dt.hour() * 60 + dt.minute())
    }
    if let Some(minutes) = tz
        && let Some(offset) = minutes
            .checked_mul(60)
            .and_then(chrono::FixedOffset::east_opt)
        && let Some(dt) = offset.timestamp_millis_opt(now_ms as i64).single()
    {
        return parts(dt);
    } else if let Some(dt) = chrono::Local.timestamp_millis_opt(now_ms as i64).single() {
        return parts(dt);
    }
    // 兜底：入参时刻的本地时区（非法偏移 / Local 转换失败时仍基于**入参**，
    // 保持纯函数——`next_change` 的扫描依赖同一入参的可重判定）；入参超出
    // chrono 有效范围时取 epoch 0（1970-01-01 周四 00:00 UTC）这个确定性
    // 值，不读真实时钟。
    chrono::Local
        .timestamp_millis_opt(now_ms as i64)
        .single()
        .map(parts)
        .unwrap_or((chrono::Weekday::Thu, 0))
}

/// "HH:MM" 解析（24 小时制含边界）；非法 → None。峰谷特例：接受
/// `"24:00"`（仅作 end 的全天上界——classify 按 `[start, end)` 分钟
/// 比较，1440 与「当日任何分钟」天然兼容；start 处 24:00 会被
/// validate 的 start<end 检查拒绝）。
fn parse_hhmm(s: &str) -> Option<(u8, u8)> {
    if s.trim() == "24:00" {
        return Some((24, 0));
    }
    let (h, m) = s.trim().split_once(':')?;
    let h: u8 = h.trim().parse().ok()?;
    let m: u8 = m.trim().parse().ok()?;
    (h < 24 && m < 60).then_some((h, m))
}

// ---- 格式化 ----------------------------------------------------------------

/// 价格展示：最多 2 位小数去尾零（`0.30`→`0.3`、`27.00`→`27`）；
/// 小于 0.05 的非零价保留 4 位——美元档峰谷命中价（谷 0.007 / 峰 0.014）
/// 若按 2 位舍入会同显 "0.01"，两档撞车（阈值取 0.05 而非 0.01：
/// 0.014 这类值 2 位舍入同样损失信息）。
/// 非有限值（NaN/∞，未经 validate 的数据）显示 "—"。
pub fn format_price(v: f64) -> String {
    if !v.is_finite() {
        return "—".into();
    }
    if v == 0.0 {
        return "0".into(); // IEEE 相等覆盖 ±0（-0.0 不显示成 "-0"）
    }
    let s = if v.abs() < 0.05 {
        format!("{v:.4}")
    } else {
        format!("{v:.2}")
    };
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() { "0".into() } else { s.into() }
}

// ---- 校验 ------------------------------------------------------------------

/// 峰谷配置校验错误（保存时拦截，带字段定位；两端展示模式与 TemplateError 一致）。
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum PricingError {
    #[error("字段 {field}：{reason}")]
    Validation { field: String, reason: String },
}

/// 校验自定义峰谷配置：时刻格式、同日不跨日、days 非空、价格有限非负、
/// UTC 偏移 ±14h 内。预置数据不走此校验（随版本内置，正确性由测试锁定）。
pub fn validate(cfg: &PricingConfig) -> Result<(), PricingError> {
    let fail = |field: &str, reason: String| {
        Err(PricingError::Validation {
            field: field.into(),
            reason,
        })
    };
    if let Some(minutes) = cfg.timezone_offset_minutes
        && minutes.unsigned_abs() > 14 * 60
    {
        return fail(
            "timezone_offset_minutes",
            format!("UTC 偏移须在 ±{0} 分钟内，当前 {1}", 14 * 60, minutes),
        );
    }
    if let Some(windows) = cfg.windows.as_ref() {
        for (i, w) in windows.iter().enumerate() {
            let field = |name: &str| format!("windows[{i}].{name}");
            if w.days.is_empty() {
                return fail(&field("days"), "至少选择一个星期".into());
            }
            let (start, end) = match (parse_hhmm(&w.start), parse_hhmm(&w.end)) {
                (Some(s), Some(e)) => (s, e),
                _ => {
                    return fail(
                        &field("start/end"),
                        format!("时刻须为 HH:MM，当前 {} → {}", w.start, w.end),
                    );
                }
            };
            if start >= end {
                return fail(
                    &field("start/end"),
                    format!("开始须早于结束且不跨日，当前 {} → {}", w.start, w.end),
                );
            }
        }
    }
    for (name, tier) in [
        ("peak", cfg.peak.as_ref()),
        ("off_peak", cfg.off_peak.as_ref()),
    ] {
        let Some(tier) = tier else { continue };
        for (price_name, value) in [
            ("cache_hit_input", &tier.cache_hit_input),
            ("cache_miss_input", &tier.cache_miss_input),
            ("output", &tier.output),
        ] {
            if let Some(v) = value
                && !(v.is_finite() && *v >= 0.0)
            {
                return fail(
                    &format!("{name}.{price_name}"),
                    format!("价格须为非负有限数，当前 {v}"),
                );
            }
        }
    }
    Ok(())
}

/// 校验自定义模型定义：id/display 非空白；窗口/时区/价格档语义复用
/// [`validate`]（空 windows 数组 = 恒空闲，合法）；currency 自由字符串不校验。
pub fn validate_custom_model(m: &CustomModelDef) -> Result<(), PricingError> {
    if m.id.trim().is_empty() {
        return Err(PricingError::Validation {
            field: "id".into(),
            reason: "模型 id 不能为空".into(),
        });
    }
    if m.display.trim().is_empty() {
        return Err(PricingError::Validation {
            field: "display".into(),
            reason: "展示名不能为空".into(),
        });
    }
    validate(&PricingConfig {
        model: None,
        timezone_offset_minutes: m.timezone_offset_minutes,
        windows: m.windows.clone(),
        peak: m.peak.clone(),
        off_peak: m.off_peak.clone(),
        currency: None,
    })
}

// ---- 预置（官方定价，随版本内置；数据以官网为准） ---------------------------

/// 计费模式：决定展示语义——按量为「每 MTokens 三档价」，
/// 订阅为「积分/额度倍率」（价格档留空，峰谷窗口表达折扣时段）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanKind {
    /// 按量付费（pay-as-you-go），三档价格有效。
    PayAsYouGo,
    /// 订阅套餐（如 GLM Coding Plan），积分制、无每 token 价。
    Subscription,
}

/// 预置单模型价格档（owned：由定价目录种子构造，见 `pricing_catalog`）。
#[derive(Debug, Clone, PartialEq)]
pub struct PresetModel {
    /// 模型 id（自定义配置的 `model` 匹配项，如 "flash"）。
    pub id: String,
    /// 展示名（如 "V4 Flash"）。
    pub display: String,
    /// 计费模式（订阅项价格档留空、窗口表达折扣时段）。
    pub plan: PlanKind,
    /// 生命周期：retired 模型保留最后已知价格，仅不再作默认选择。
    pub status: ModelStatus,
    /// 模型级峰谷窗口覆盖：None = 继承平台级；Some(vec![]) = 该模型恒空闲。
    /// 订阅项在此携带自己的折扣窗口（如 Coding Plan 工作日 14:00–18:00），
    /// 同平台按量模型则继承平台级（无峰谷平台即恒空闲）。
    pub windows: Option<Vec<PeakWindow>>,
    pub peak: PriceTier,
    pub off_peak: PriceTier,
}

/// 预置平台峰谷定价（owned：由定价目录种子构造，调用频率低，随取随构）。
#[derive(Debug, Clone, PartialEq)]
pub struct PresetProvider {
    pub native_id: String,
    pub currency: String,
    /// UTC 偏移（分钟）。
    pub timezone_offset_minutes: i32,
    /// 平台级高峰窗口（模型级 `windows` 为 None 时生效）。
    pub windows: Vec<PeakWindow>,
    pub models: Vec<PresetModel>,
    pub default_model: String,
}

/// 平台的默认预置币种（条目未指定时 `preset` 取这套）。
/// OpenRouter 虽无峰谷预置但按量计价为 USD，一并给出以防误兜底。
/// OpenCode 同属 USD 计价（Go $10 / Go Plus $40 月费、模型单价均以美元标价），
/// 但用量接口只回百分比窗口，故不参与预置峰谷定价。
pub fn default_currency(native_id: &str) -> &'static str {
    match native_id {
        "kimi_global" | "kimi_code_global" | "zai" | "zai_api" | "siliconflow_global"
        | "openrouter" | "novita" | "minimax_global" | "opencode_go" => "USD",
        _ => "CNY",
    }
}

/// 按币种取预置套：DeepSeek 单站双币（余额 API `currency` 字段区分账户），
/// 其余平台忽略 `currency` 返回唯一套。无预置 → None。
///
/// 数据源：内置定价目录种子（[`crate::pricing_catalog`]），
/// 选套语义由 [`crate::pricing_catalog::find_suite`] 镜像锁定。
pub fn preset_with_currency(native_id: &str, currency: &str) -> Option<PresetProvider> {
    let catalog = crate::pricing_catalog::bundled_catalog();
    let suite = crate::pricing_catalog::find_suite(catalog, native_id, Some(currency))?;
    Some(suite_to_preset(native_id, suite))
}

/// 按 native id 取预置峰谷定价；无预置 → None。
///
/// 数据源：内置定价目录种子 `data/pricing/v1/catalog.json`（随版本构建
/// 嵌入，逐项等价提取自原硬编码预置）。口径备注（URL 与核验日期见种子）：
/// - DeepSeek：CNY 档 2026-09-09 按 Flash 系列降价公告更新；USD 档因
///   官方英文定价页路由故障暂维持 8·23 旧值，待修复后核实。
/// - 智谱 GLM-5.3-Flash 为限时促销新模型，预置取促销前原价档；
///   国际站已无 GLM-5-Turbo（随官网撤除），国内 5-Turbo 为输入长度
///   阶梯价、预置取基础档（<32K）；GLM-5.4（2026-12-02 API 上线）
///   两站与 5.3 同价，为各套默认模型。Coding Plan 订阅积分制高峰 =
///   工作日 14:00–18:00，倍率口径以官网权益说明为准。
pub fn preset(native_id: &str) -> Option<PresetProvider> {
    let catalog = crate::pricing_catalog::bundled_catalog();
    let suite = crate::pricing_catalog::find_suite(catalog, native_id, None)?;
    Some(suite_to_preset(native_id, suite))
}

/// [`preset_with_currency`] 的目录参数化形态：从指定目录取套构造，
/// 供有效目录快照消费（CLI model list 与 GUI native metas 的统一入口；
/// 旧两入口等价于传入内置种子）。
pub fn preset_in_catalog(
    native_id: &str,
    currency_hint: Option<&str>,
    catalog: &Catalog,
) -> Option<PresetProvider> {
    let suite = crate::pricing_catalog::find_suite(catalog, native_id, currency_hint)?;
    Some(suite_to_preset(native_id, suite))
}

/// 目录套 → 兼容 `PresetProvider`。订阅项价格档 `null` 映射为空档；
/// 无默认模型（全 retired 套）映射为空串——现有数据不出现该形状，
/// resolve 未命中空串默认时按「无选中模型」处理。
fn suite_to_preset(
    native_id: &str,
    suite: &crate::pricing_catalog::CatalogSuite,
) -> PresetProvider {
    PresetProvider {
        native_id: native_id.into(),
        currency: suite.currency.clone(),
        timezone_offset_minutes: suite.timezone_offset_minutes,
        windows: suite.windows.clone(),
        default_model: suite.default_model.clone().unwrap_or_default(),
        models: suite
            .models
            .iter()
            .map(|m| PresetModel {
                id: m.id.clone(),
                display: m.display.clone(),
                plan: m.plan,
                status: m.status,
                windows: m.windows.clone(),
                peak: m.peak.clone().unwrap_or_default(),
                off_peak: m.off_peak.clone().unwrap_or_default(),
            })
            .collect(),
    }
}

// ---- 生效解析（自定义与预置的字段级合并） -----------------------------------

/// 生效定价的来源。
#[derive(Debug, Clone, PartialEq)]
pub enum PricingSource {
    /// 全部生效值来自预置（`model` 为生效的预置模型 id）。
    Preset { native_id: String, model: String },
    /// 任一时段/价格/币种生效值来自用户自定义。
    Custom,
}

/// 生效模型的生命周期状态（T-02 起 resolve 透出；与目录数据的
/// 二态 [`ModelStatus`] 区分——这里是解析结果视角，多出解析期状态）：
///
/// - [`ResolvedModelStatus::Active`]：命中 active 官方模型（含未指定
///   模型时的 active 默认模型选择）。
/// - [`ResolvedModelStatus::Retired`]：命中 retired 官方模型，最后已知
///   价格/窗口/计费模式照常生效，展示层据此标注「已下架」。
/// - [`ResolvedModelStatus::Missing`]：显式指定了模型但自定义库与全部
///   目录套均未命中。保留输入名称；**不借用任何其他模型的价格、
///   模型级时段或计费模式**（spec §5.2）；平台级属性仍回退。
/// - [`ResolvedModelStatus::Custom`]：命中用户自定义库模型，或无预置
///   平台的纯自定义内容（与 source=Custom 口径一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedModelStatus {
    Active,
    Retired,
    Missing,
    Custom,
}

impl ResolvedModelStatus {
    /// CLI/IPC 序列化值（保持小写下划线，与 JSON 字段口径一致）。
    pub fn as_str(self) -> &'static str {
        match self {
            ResolvedModelStatus::Active => "active",
            ResolvedModelStatus::Retired => "retired",
            ResolvedModelStatus::Missing => "missing",
            ResolvedModelStatus::Custom => "custom",
        }
    }
}

/// 条目最终生效的峰谷定价（自定义字段级覆盖预置，两端展示共用）。
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPricing {
    pub timezone_offset_minutes: Option<i32>,
    /// 生效窗口（空 = 恒空闲）。
    pub windows: Vec<PeakWindow>,
    pub peak: Option<PriceTier>,
    pub off_peak: Option<PriceTier>,
    pub currency: Option<String>,
    /// 生效模型展示标签（预置模型 display 或自定义字符串）。
    pub model_label: Option<String>,
    /// 生效计费模式（订阅项价格档为 None、窗口表达折扣时段）。
    pub plan: PlanKind,
    pub source: PricingSource,
    /// 生效模型生命周期（见 [`ResolvedModelStatus`]）。
    pub model_status: ResolvedModelStatus,
}

impl ResolvedPricing {
    /// 当前峰谷判定（便利封装）。
    pub fn kind(&self, now_ms: u64) -> PeakKind {
        classify(&self.windows, self.timezone_offset_minutes, now_ms)
    }
}

impl PricingConfig {
    /// 全字段缺省——空对象 `"pricing": {}` 等价未配置（resolve 视同 None，
    /// 避免无预置条目落进「有自定义但无任何生效值」的歧义态）。
    fn is_empty(&self) -> bool {
        self.model.is_none()
            && self.timezone_offset_minutes.is_none()
            && self.windows.is_none()
            && self.peak.is_none()
            && self.off_peak.is_none()
            && self.currency.is_none()
    }
}

/// 用户自定义模型定价（按 native id 聚类，存 `AppConfig::custom_models`）。
///
/// 与预置模型同等参与条目 `model` 匹配，**id 撞名时自定义优先**——
/// 可作为官方改价后用户自行修正预置的通道。字段缺失语义：windows/
/// timezone/currency 缺失回退平台级预置（有预置时；与条目级覆盖链一致），
/// **peak/off_peak 缺失不回退**（预置模型价格只在条目未选库模型时生效）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CustomModelDef {
    /// 模型选择键（条目 `pricing.model` 匹配项，大小写不敏感）。
    pub id: String,
    /// 展示名。
    pub display: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone_offset_minutes: Option<i32>,
    /// 高峰窗口；None = 回退平台级预置（无预置则恒空闲），Some([]) = 恒空闲。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<Vec<PeakWindow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak: Option<PriceTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off_peak: Option<PriceTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
}

/// 解析条目生效定价：无可展示内容（无预置，且自定义为空或缺失）→ None。
///
/// 合并规则：`model` 匹配预置模型 id（大小写不敏感）则选定该模型，否则
/// 仅作展示标签（价格回退默认模型）；`windows`/`peak`/`off_peak`/`currency`/
/// `timezone_offset_minutes` 自定义非空即覆盖，否则回退预置；来源以
/// 「是否有任何自定义值生效」判定（时区与 model 标签同口径）。
/// 模型级窗口：选中预置/自定义模型自带 `windows` 时优先于平台级
/// （订阅项如 Coding Plan 由此携带折扣时段）；价格档全空的模型
/// （订阅项）不回退平台价，生效为 None。
pub fn resolve(entry: &ProviderEntry) -> Option<ResolvedPricing> {
    resolve_with(entry, &Default::default())
}

/// [`resolve`] 的完整形态：额外接受按 native id 聚类的用户自定义模型库。
/// 空库时与 [`resolve`] 行为一致。
pub fn resolve_with(
    entry: &ProviderEntry,
    custom_models: &std::collections::BTreeMap<String, Vec<CustomModelDef>>,
) -> Option<ResolvedPricing> {
    resolve_impl(entry, custom_models, None, Catalog::bundled())
}

/// [`resolve_with`] 的带币种形态：`currency_hint` 参与**预置选套**——
/// DeepSeek 单站双币时按 hint（如余额 API 返回的 `currency` 或条目
/// `pricing.currency`）取 CNY/USD 套，其余平台忽略（唯一套）。
/// None = 平台默认套（同 [`resolve_with`]）。生效 `currency` 标签仍走
/// 「条目自定义 > 模型 > 预置套」链，不受 hint 强制。
pub fn resolve_in_currency(
    entry: &ProviderEntry,
    custom_models: &std::collections::BTreeMap<String, Vec<CustomModelDef>>,
    currency_hint: Option<&str>,
) -> Option<ResolvedPricing> {
    resolve_impl(entry, custom_models, currency_hint, Catalog::bundled())
}

/// [`resolve_in_currency`] 的目录参数化形态：显式传入定价目录，
/// 供有效目录快照（T-03 缓存）与含 retired 模型的测试目录注入；
/// 三个旧入口等价于传入内置种子。
pub fn resolve_in_catalog(
    entry: &ProviderEntry,
    custom_models: &std::collections::BTreeMap<String, Vec<CustomModelDef>>,
    currency_hint: Option<&str>,
    catalog: &Catalog,
) -> Option<ResolvedPricing> {
    resolve_impl(entry, custom_models, currency_hint, catalog)
}

impl Catalog {
    /// 内置种子目录的便捷引用（等价 [`crate::pricing_catalog::bundled_catalog`]）。
    fn bundled() -> &'static Catalog {
        crate::pricing_catalog::bundled_catalog()
    }
}

fn resolve_impl(
    entry: &ProviderEntry,
    custom_models: &std::collections::BTreeMap<String, Vec<CustomModelDef>>,
    currency_hint: Option<&str>,
    catalog: &Catalog,
) -> Option<ResolvedPricing> {
    let native_id = match &entry.kind {
        ProviderKind::Native { provider } => Some(provider.as_str()),
        _ => None,
    };
    let preset = native_id.and_then(|id| {
        let currency = currency_hint.unwrap_or_else(|| default_currency(id));
        crate::pricing_catalog::find_suite(catalog, id, Some(currency))
            .map(|suite| suite_to_preset(id, suite))
    });
    let lib = native_id.and_then(|id| custom_models.get(id));
    let custom = entry.pricing.as_ref();
    // 无预置平台的「有内容」判定是条目级：条目自定义非空，或条目 model
    // 命中库（库的存在本身不算——同平台其他条目未引用时保持 None，
    // 维持「未配置峰谷定价返回空」的托盘契约）。
    let lib_hit = |id: &str| lib.is_some_and(|l| l.iter().any(|m| m.id.eq_ignore_ascii_case(id)));
    let entry_has_content = custom.is_some_and(|c| !c.is_empty())
        || custom.is_some_and(|c| c.model.as_deref().is_some_and(lib_hit));
    if preset.is_none() && !entry_has_content {
        return None;
    }

    // 模型选择（T-02 语义，spec §5.2）：条目 model 显式指定时依次匹配
    // 自定义库（撞名优先）→ active 官方 → retired 官方（最后已知数据
    // 照常生效）；全部未命中 = missing——保留输入名称、不借用默认模型
    // 或任何其他模型的价格/模型级时段/计费模式（平台级属性仍回退）。
    // 只有配置未指定模型时才使用 active 默认模型。
    // 选中模型统一为中间形态：字段缺失处由调用链回退（预置→平台级）。
    struct Selected {
        id: Option<String>,
        label: String,
        plan: PlanKind,
        status: ResolvedModelStatus,
        windows: Option<Vec<PeakWindow>>,
        timezone: Option<i32>,
        peak: Option<PriceTier>,
        off_peak: Option<PriceTier>,
        currency: Option<String>,
    }
    let non_empty = |t: &PriceTier| (!t.is_empty()).then(|| t.clone());
    // 自定义模型暂只有按量语义（CustomModelDef 无 plan 字段，订阅项
    // 只能来自官方预置；放开属后续能力）
    let from_lib_model = |m: &CustomModelDef| Selected {
        id: Some(m.id.clone()),
        label: m.display.clone(),
        plan: PlanKind::PayAsYouGo,
        status: ResolvedModelStatus::Custom,
        windows: m.windows.clone(),
        timezone: m.timezone_offset_minutes,
        peak: m.peak.as_ref().and_then(non_empty),
        off_peak: m.off_peak.as_ref().and_then(non_empty),
        currency: m.currency.clone(),
    };
    let from_preset_model = |m: &PresetModel, p: &PresetProvider| Selected {
        id: Some(m.id.clone()),
        label: m.display.clone(),
        plan: m.plan,
        status: match m.status {
            ModelStatus::Active => ResolvedModelStatus::Active,
            ModelStatus::Retired => ResolvedModelStatus::Retired,
        },
        windows: m.windows.clone(),
        timezone: Some(p.timezone_offset_minutes),
        peak: non_empty(&m.peak),
        off_peak: non_empty(&m.off_peak),
        currency: None,
    };

    let (model, model_label, model_status) =
        match (&preset, &lib, custom.and_then(|c| c.model.as_deref())) {
            (Some(p), _, Some(id)) => {
                let lib_hit = lib
                    .and_then(|l| l.iter().find(|m| m.id.eq_ignore_ascii_case(id)))
                    .map(from_lib_model);
                let model_hit = p.models.iter().find(|m| m.id.eq_ignore_ascii_case(id));
                let active_hit = model_hit
                    .filter(|m| m.status == ModelStatus::Active)
                    .map(|m| from_preset_model(m, p));
                let retired_hit = model_hit
                    .filter(|m| m.status == ModelStatus::Retired)
                    .map(|m| from_preset_model(m, p));
                match lib_hit.or(active_hit).or(retired_hit) {
                    Some(m) => {
                        let label = m.label.clone();
                        let status = m.status;
                        (Some(m), label, status)
                    }
                    // missing：不回退默认模型（修正 T-01 前的旧行为）
                    None => (None, id.into(), ResolvedModelStatus::Missing),
                }
            }
            (Some(p), _, None) => {
                // 未指定模型：active 默认模型（目录校验保证默认非 retired）
                let default = p
                    .models
                    .iter()
                    .find(|m| m.id == p.default_model)
                    .map(|m| from_preset_model(m, p));
                let label = default.as_ref().map(|m| m.label.clone());
                (
                    default,
                    label.unwrap_or_default(),
                    ResolvedModelStatus::Active,
                )
            }
            (None, Some(l), Some(id)) => {
                let hit = l
                    .iter()
                    .find(|m| m.id.eq_ignore_ascii_case(id))
                    .map(from_lib_model);
                match hit {
                    Some(m) => {
                        let label = m.label.clone();
                        (Some(m), label, ResolvedModelStatus::Custom)
                    }
                    // 无预置平台：库未命中 → missing（价格未知，仅保留标签）
                    None => (None, id.into(), ResolvedModelStatus::Missing),
                }
            }
            (None, _, Some(id)) => (None, id.into(), ResolvedModelStatus::Missing),
            (None, _, None) => (None, String::new(), ResolvedModelStatus::Custom),
        };

    // 生效值：条目显式 > 选中模型（含其模型级窗口）> 平台级（仅预置）。
    // 自定义库模型缺失 windows/timezone/currency 时回退平台级预置
    // （有预置时；与 CustomModelDef 文档约定一致），平台无预置则无值。
    let tier_or = |custom_tier: Option<&PriceTier>, model_tier: Option<PriceTier>| {
        custom_tier
            .filter(|t| !t.is_empty())
            .cloned()
            .or(model_tier)
    };
    let model_windows = model.as_ref().and_then(|m| m.windows.clone());
    let windows = custom
        .and_then(|c| c.windows.clone())
        .or(model_windows)
        .or_else(|| preset.as_ref().map(|p| p.windows.clone()))
        .unwrap_or_default();
    let peak = tier_or(
        custom.and_then(|c| c.peak.as_ref()),
        model.as_ref().and_then(|m| m.peak.clone()),
    );
    let off_peak = tier_or(
        custom.and_then(|c| c.off_peak.as_ref()),
        model.as_ref().and_then(|m| m.off_peak.clone()),
    );
    let currency = custom
        .and_then(|c| c.currency.clone())
        .or_else(|| model.as_ref().and_then(|m| m.currency.clone()))
        .or_else(|| preset.as_ref().map(|p| p.currency.clone()));

    let any_custom = custom.is_some_and(|c| {
        c.windows.is_some()
            || c.timezone_offset_minutes.is_some()
            || c.peak.as_ref().is_some_and(|t| !t.is_empty())
            || c.off_peak.as_ref().is_some_and(|t| !t.is_empty())
            || c.currency.is_some()
            // Custom = 库模型；Missing = 显式指定但未命中（模型标签仍是
            // 用户输入，与旧口径一致计入自定义来源）
            || matches!(
                model_status,
                ResolvedModelStatus::Custom | ResolvedModelStatus::Missing
            )
    });
    let source = match (any_custom, preset.as_ref()) {
        (false, Some(p)) => PricingSource::Preset {
            native_id: p.native_id.clone(),
            model: model
                .as_ref()
                .and_then(|m| m.id.clone())
                .unwrap_or_else(|| p.default_model.clone()),
        },
        // 有自定义生效 / 无预置但自定义非空（is_empty 已在入口拦截空对象）
        _ => PricingSource::Custom,
    };

    Some(ResolvedPricing {
        timezone_offset_minutes: custom
            .and_then(|c| c.timezone_offset_minutes)
            .or_else(|| model.as_ref().and_then(|m| m.timezone))
            .or_else(|| preset.as_ref().map(|p| p.timezone_offset_minutes)),
        windows,
        peak,
        off_peak,
        currency,
        model_label: (!model_label.is_empty()).then_some(model_label),
        plan: model.as_ref().map_or(PlanKind::PayAsYouGo, |m| m.plan),
        source,
        model_status,
    })
}

// ---- 测试 ------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PlanVariant;

    /// 北京时间 2026-08-19（周三）09:30 = UTC 01:30。
    const WED_0930_BJ_MS: u64 = 1_787_103_000_000;
    /// 北京时间 2026-08-19（周三）04:30 = UTC 前一日（周二）20:30。
    const WED_0430_BJ_MS: u64 = 1_787_085_000_000;
    /// 北京时间 2026-08-22（周六）08:40 = UTC 00:40。
    const SAT_0840_BJ_MS: u64 = 1_787_359_200_000;

    /// UTC+8 偏移。
    const BJ: Option<i32> = Some(480);

    /// 工作日高峰窗口构造（快照与合并测试共用）。
    fn peak_window_workday(start: &str, end: &str) -> PeakWindow {
        PeakWindow {
            days: vec![
                Weekday::Mon,
                Weekday::Tue,
                Weekday::Wed,
                Weekday::Thu,
                Weekday::Fri,
            ],
            start: start.into(),
            end: end.into(),
        }
    }

    fn deepseek_windows() -> Vec<PeakWindow> {
        preset("deepseek").unwrap().windows
    }

    fn parts_ms(weekday: chrono::Weekday, hour: u32, minute: u32) -> u64 {
        // 以 2026-08-17（周一）为基准周构造 UTC 时刻，再按需用偏移判定
        let base_mon_utc = 1_786_924_800_000u64; // 2026-08-17 00:00 UTC
        let day_idx = match weekday {
            chrono::Weekday::Mon => 0,
            chrono::Weekday::Tue => 1,
            chrono::Weekday::Wed => 2,
            chrono::Weekday::Thu => 3,
            chrono::Weekday::Fri => 4,
            chrono::Weekday::Sat => 5,
            chrono::Weekday::Sun => 6,
        };
        base_mon_utc + day_idx as u64 * 86_400_000 + (hour as u64 * 60 + minute as u64) * 60_000
    }

    // ---- classify ----

    /// 契约：DeepSeek 预置时段——工作日窗口边界左闭右开。
    #[test]
    fn classify_deepseek_windows_boundaries() {
        let w = deepseek_windows();
        // 09:00（含）→ 峰
        assert_eq!(
            classify(&w, BJ, parts_ms(chrono::Weekday::Wed, 1, 0)),
            PeakKind::Peak
        );
        // 12:00（排）→ 谷
        assert_eq!(
            classify(&w, BJ, parts_ms(chrono::Weekday::Wed, 4, 0)),
            PeakKind::OffPeak
        );
        // 13:59 → 谷（午间）；14:00 → 峰
        assert_eq!(
            classify(&w, BJ, parts_ms(chrono::Weekday::Wed, 5, 59)),
            PeakKind::OffPeak
        );
        assert_eq!(
            classify(&w, BJ, parts_ms(chrono::Weekday::Wed, 6, 0)),
            PeakKind::Peak
        );
        // 18:00（排）→ 谷
        assert_eq!(
            classify(&w, BJ, parts_ms(chrono::Weekday::Wed, 10, 0)),
            PeakKind::OffPeak
        );
    }

    /// 契约：周末全天、工作日夜间均为空闲。
    #[test]
    fn classify_weekend_and_night_off_peak() {
        let w = deepseek_windows();
        // 周六 UTC 02:00 = 北京 10:00
        assert_eq!(
            classify(&w, BJ, parts_ms(chrono::Weekday::Sat, 2, 0)),
            PeakKind::OffPeak
        );
        // 周三 21:00 BJ = UTC 13:00 → 夜间谷
        assert_eq!(
            classify(&w, BJ, parts_ms(chrono::Weekday::Wed, 13, 0)),
            PeakKind::OffPeak
        );
        // 周五 11:30 BJ（UTC 03:30）→ 峰；同 UTC 时刻的周六 → 谷
        assert_eq!(
            classify(&w, BJ, parts_ms(chrono::Weekday::Fri, 3, 30)),
            PeakKind::Peak
        );
        assert_eq!(
            classify(&w, BJ, parts_ms(chrono::Weekday::Sat, 3, 30)),
            PeakKind::OffPeak
        );
    }

    /// 契约：UTC 偏移参与换算（官网英文页：UTC 01:00–04:00 峰）。
    #[test]
    fn classify_explicit_offset_matches_utc_page() {
        let w = deepseek_windows();
        // 周三 UTC 01:30 = 北京 09:30 → 峰（预置真实锚点交叉验证）
        assert_eq!(classify(&w, BJ, WED_0930_BJ_MS), PeakKind::Peak);
        // 北京周三 04:30（夜间）→ 谷
        assert_eq!(classify(&w, BJ, WED_0430_BJ_MS), PeakKind::OffPeak);
        // 周六 UTC 00:40 → 谷
        assert_eq!(classify(&w, BJ, SAT_0840_BJ_MS), PeakKind::OffPeak);
    }

    /// 契约：无窗口恒空闲；非法时刻窗口不参与判定（防御）。
    #[test]
    fn classify_empty_windows_and_invalid_defense() {
        assert_eq!(classify(&[], BJ, WED_0930_BJ_MS), PeakKind::OffPeak);
        let bad = vec![PeakWindow {
            days: vec![Weekday::Mon],
            start: "9点".into(),
            end: "12:00".into(),
        }];
        assert_eq!(classify(&bad, BJ, WED_0930_BJ_MS), PeakKind::OffPeak);
    }

    /// 契约：偏移为 None 时用本地时区判定（北京机器上同一时刻两种入法等价）。
    #[test]
    fn classify_local_timezone_default() {
        let w = deepseek_windows();
        let now_ms = WED_0930_BJ_MS;
        // 偏移取**入参时刻**的本地偏移（而非运行"此刻"）——DST 时区的
        // 冬夏偏移不同，用"此刻"会在冬季跑出 flaky
        let offset = chrono::Local
            .timestamp_millis_opt(now_ms as i64)
            .single()
            .map(|dt| dt.offset().local_minus_utc())
            .expect("入参在 chrono 有效范围内");
        assert_eq!(
            classify(&w, None, now_ms),
            classify(&w, Some(offset), now_ms),
            "tz=None 应等价于入参时刻的本地偏移"
        );
    }

    /// 契约：非法偏移不 panic，且等价于**入参时刻**的本地时区判定（保持
    /// 纯函数——兜底若换成"此刻"，next_change 扫描会恒等于 current 而
    /// 静默返回 None）。
    #[test]
    fn classify_invalid_offset_falls_back() {
        let w = deepseek_windows();
        let now = WED_0930_BJ_MS;
        // 入参时刻的本地偏移（同上，避免 DST 冬季 flaky）
        let local_offset = chrono::Local
            .timestamp_millis_opt(now as i64)
            .single()
            .map(|dt| dt.offset().local_minus_utc())
            .expect("入参在 chrono 有效范围内");
        assert_eq!(
            classify(&w, Some(i32::MAX), now),
            classify(&w, Some(local_offset), now),
            "非法偏移应按入参时刻的本地时区判定"
        );
        // 非法偏移下 next_change 仍能找到翻转（而非静默 None）。
        // 翻转方向动态推导（与当前态相反）——不依赖运行机器时区：
        // 入参时刻的本地判定在 UTC 机器上是谷，固定断言 OffPeak 会红 CI。
        let cur = classify(&w, Some(i32::MAX), now);
        let (t, kind) = next_change(&w, Some(i32::MAX), now).expect("应找到翻转");
        assert_ne!(kind, cur);
        assert!(t > now);
    }

    // ---- next_change ----

    /// 契约：峰内可找到翻转点（11:30 → 12:00 转谷）；谷内找到下一窗口开启。
    #[test]
    fn next_change_finds_flip() {
        let w = deepseek_windows();
        // 周三 09:30（峰）→ 12:00 转谷
        let (t, kind) = next_change(&w, BJ, parts_ms(chrono::Weekday::Wed, 1, 30)).unwrap();
        assert_eq!(kind, PeakKind::OffPeak);
        assert_eq!(t, parts_ms(chrono::Weekday::Wed, 4, 0));
        // 周三 13:00（谷）→ 14:00 转峰
        let (t, kind) = next_change(&w, BJ, parts_ms(chrono::Weekday::Wed, 5, 0)).unwrap();
        assert_eq!(kind, PeakKind::Peak);
        assert_eq!(t, parts_ms(chrono::Weekday::Wed, 6, 0));
        // 周六 10:00（谷）→ 周一 09:00 转峰（跨周末）
        let (t, kind) = next_change(&w, BJ, parts_ms(chrono::Weekday::Sat, 2, 0)).unwrap();
        assert_eq!(kind, PeakKind::Peak);
        assert_eq!(t, parts_ms(chrono::Weekday::Mon, 1, 0) + 7 * 86_400_000);
    }

    /// 契约：无窗口 → 无翻转。
    #[test]
    fn next_change_none_without_windows() {
        assert_eq!(next_change(&[], BJ, WED_0930_BJ_MS), None);
    }

    /// 契约：非空窗口但 7 天内不翻转（全周 00:00–24:00 恒峰）→ None。
    #[test]
    fn next_change_none_when_never_flips() {
        let always_peak = vec![PeakWindow {
            days: vec![
                Weekday::Mon,
                Weekday::Tue,
                Weekday::Wed,
                Weekday::Thu,
                Weekday::Fri,
                Weekday::Sat,
                Weekday::Sun,
            ],
            start: "00:00".into(),
            end: "24:00".into(),
        }];
        assert_eq!(next_change(&always_peak, BJ, WED_0930_BJ_MS), None);
    }

    // ---- format_price ----

    /// 契约：最多 2 位小数去尾零；非有限值显示 "—"。
    #[test]
    fn format_price_trims_zeros() {
        assert_eq!(format_price(0.30), "0.3");
        assert_eq!(format_price(27.0), "27");
        assert_eq!(format_price(1.5), "1.5");
        assert_eq!(format_price(0.05), "0.05");
        assert_eq!(format_price(0.0), "0");
        assert_eq!(
            format_price(-0.0),
            "0",
            "负零不显示成 -0（validate 放行 -0.0）"
        );
        assert_eq!(format_price(f64::NAN), "—");
        assert_eq!(format_price(f64::INFINITY), "—");
    }

    /// 契约：小于 0.05 的非零价保留 4 位小数——美元档峰谷命中价
    /// （谷 0.007 / 峰 0.014）不得都舍入成 "0.01"（两档显示撞车）。
    #[test]
    fn format_price_keeps_sub_cents_distinct() {
        assert_eq!(format_price(0.007), "0.007");
        assert_eq!(format_price(0.014), "0.014");
        assert_eq!(format_price(0.0001), "0.0001");
        assert_ne!(
            format_price(0.007),
            format_price(0.014),
            "美元档峰谷命中价不得显示相同"
        );
    }

    // ---- validate ----

    fn valid_cfg() -> PricingConfig {
        PricingConfig {
            model: None,
            timezone_offset_minutes: Some(480),
            windows: Some(vec![PeakWindow {
                days: vec![Weekday::Mon, Weekday::Fri],
                start: "09:00".into(),
                end: "12:00".into(),
            }]),
            peak: Some(PriceTier::full(0.3, 9.0, 27.0)),
            off_peak: Some(PriceTier::full(0.15, 4.5, 13.5)),
            currency: Some("CNY".into()),
        }
    }

    /// 契约：合法配置通过。
    #[test]
    fn validate_accepts_valid() {
        assert_eq!(validate(&valid_cfg()), Ok(()));
        // 全空配置也合法（恒空闲 + 无价格，展示层自然处理）
        assert_eq!(validate(&PricingConfig::default()), Ok(()));
    }

    /// 契约：跨日窗口、非法时刻、空 days、负价、越界偏移逐一拦截并带字段定位。
    #[test]
    fn validate_rejects_bad_configs() {
        let mut cfg = valid_cfg();
        cfg.windows.as_mut().unwrap()[0].start = "22:00".into();
        cfg.windows.as_mut().unwrap()[0].end = "06:00".into();
        let err = validate(&cfg).unwrap_err();
        assert!(err.to_string().contains("不跨日"), "{err}");
        assert!(
            matches!(err, PricingError::Validation { field, .. } if field == "windows[0].start/end")
        );

        let mut cfg = valid_cfg();
        cfg.windows.as_mut().unwrap()[0].start = "25:00".into();
        assert!(validate(&cfg).unwrap_err().to_string().contains("HH:MM"));

        let mut cfg = valid_cfg();
        cfg.windows.as_mut().unwrap()[0].days = vec![];
        assert!(validate(&cfg).unwrap_err().to_string().contains("星期"));

        let mut cfg = valid_cfg();
        cfg.peak.as_mut().unwrap().output = Some(-1.0);
        let err = validate(&cfg).unwrap_err();
        assert!(matches!(err, PricingError::Validation { field, .. } if field == "peak.output"));

        let mut cfg = valid_cfg();
        cfg.timezone_offset_minutes = Some(900);
        assert!(validate(&cfg).unwrap_err().to_string().contains("偏移"));
    }

    // ---- serde ----

    /// 契约：PricingConfig JSON roundtrip（snake_case、Option 字段缺省）。
    #[test]
    fn pricing_config_serde_roundtrip() {
        let json = r#"{
            "model": "pro",
            "timezone_offset_minutes": 480,
            "windows": [
                {"days": ["mon","tue","wed","thu","fri"], "start": "09:00", "end": "12:00"}
            ],
            "peak": {"cache_hit_input": 0.3, "cache_miss_input": 9.0, "output": 27.0},
            "currency": "CNY"
        }"#;
        let cfg: PricingConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.model.as_deref(), Some("pro"));
        assert_eq!(cfg.off_peak, None);
        assert_eq!(cfg.windows.as_ref().unwrap().len(), 1);
        assert_eq!(
            cfg.windows.as_ref().unwrap()[0].days,
            vec![
                Weekday::Mon,
                Weekday::Tue,
                Weekday::Wed,
                Weekday::Thu,
                Weekday::Fri
            ]
        );
        let back = serde_json::to_string(&cfg).unwrap();
        let cfg2: PricingConfig = serde_json::from_str(&back).unwrap();
        assert_eq!(cfg, cfg2);
        // 空对象 = 全默认（恒空闲 + 无价格）
        let empty: PricingConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, PricingConfig::default());
    }

    // ---- 预置数据快照 ----

    /// 契约：DeepSeek 预置数据逐字锁定（官网 2026-09-10 抓取，改价须核对官网）。
    #[test]
    fn deepseek_preset_snapshot() {
        let p = preset("deepseek").unwrap();
        assert_eq!(p.currency, "CNY");
        assert_eq!(p.timezone_offset_minutes, 480);
        assert_eq!(p.default_model, "flash");
        assert_eq!(p.models.len(), 3);
        let flash = &p.models[0];
        let pro = &p.models[1];
        let vision = &p.models[2];
        assert_eq!(flash.id, "flash");
        assert_eq!(flash.display, "V4.1-Flash");
        assert_eq!(flash.status, ModelStatus::Active);
        assert_eq!(flash.peak, PriceTier::full(0.04, 2.0, 8.0));
        assert_eq!(flash.off_peak, PriceTier::full(0.02, 1.0, 4.0));
        assert_eq!(pro.id, "pro");
        assert_eq!(pro.peak, PriceTier::full(0.30, 9.0, 27.0));
        assert_eq!(pro.off_peak, PriceTier::full(0.15, 4.5, 13.5));
        // vision 已于 2026-09-10 下架：CNY 回写保留最后已知价（USD 侧同源保留）
        assert_eq!(vision.id, "vision");
        assert_eq!(vision.display, "V4 Flash Vision Exp");
        assert_eq!(vision.status, ModelStatus::Retired);
        assert_eq!(vision.peak, PriceTier::full(0.1, 3.0, 9.0));
        assert_eq!(vision.off_peak, PriceTier::full(0.05, 1.5, 4.5));
        // 空闲价 = 高峰一半（官网规则自检；retired 保留价同样满足）
        for m in &p.models {
            for (a, b) in [
                (m.peak.cache_hit_input, m.off_peak.cache_hit_input),
                (m.peak.cache_miss_input, m.off_peak.cache_miss_input),
                (m.peak.output, m.off_peak.output),
            ] {
                assert!((b.unwrap() * 2.0 - a.unwrap()).abs() < 1e-9);
            }
        }
        assert_eq!(
            p.windows,
            vec![
                peak_window_workday("09:00", "12:00"),
                peak_window_workday("14:00", "18:00"),
            ]
        );
    }

    /// 契约：无预置的 native id 与 template 条目返回 None。
    #[test]
    fn preset_absent_for_others() {
        assert!(preset("siliconflow").is_none());
        assert!(preset("openrouter").is_none());
        assert!(preset("nope").is_none());
    }

    // ---- resolve 合并回退链 ----

    /// 无峰谷平台的按量模型构造（两档同价，active）。
    fn flat_payg(id: &'static str, display: &'static str, t: (f64, f64, f64)) -> PresetModel {
        PresetModel {
            id: id.into(),
            display: display.into(),
            plan: PlanKind::PayAsYouGo,
            status: ModelStatus::Active,
            windows: None,
            peak: PriceTier::full(t.0, t.1, t.2),
            off_peak: PriceTier::full(t.0, t.1, t.2),
        }
    }

    /// 契约：新平台预置数据逐字锁定（官网 2026-08-23 抓取，改价须核对官网）。
    /// Kimi 定价页 platform.kimi.com（CNY）/ platform.kimi.ai（USD）；
    /// 智谱 docs.bigmodel.cn 定价页（CNY，GLM-5.4 于 2026-12-02 核对）/
    /// docs.z.ai（USD）。
    /// 整 Vec 对比：任何模型/字段的手滑都会击穿本测试。
    #[test]
    fn new_provider_presets_snapshot() {
        // Kimi 国内：K3 与 K2.7-Code，无峰谷（两档同价）
        let p = preset("kimi_cn").unwrap();
        assert_eq!(p.currency, "CNY");
        assert_eq!(p.timezone_offset_minutes, 480);
        assert!(p.windows.is_empty(), "Kimi 无峰谷");
        assert_eq!(p.default_model, "k3");
        assert_eq!(
            p.models,
            vec![
                flat_payg("k3", "Kimi K3", (2.0, 20.0, 100.0)),
                flat_payg("k27-code", "Kimi K2.7 Code", (1.3, 6.5, 27.0)),
            ]
        );

        // Kimi 国际：K3 与 K2.6 美元价
        let p = preset("kimi_global").unwrap();
        assert_eq!(p.currency, "USD");
        assert_eq!(p.timezone_offset_minutes, 480);
        assert!(p.windows.is_empty());
        assert_eq!(p.default_model, "k3");
        assert_eq!(
            p.models,
            vec![
                flat_payg("k3", "Kimi K3", (0.30, 3.00, 15.00)),
                flat_payg("k26", "Kimi K2.6", (0.16, 0.95, 4.00)),
            ]
        );

        // 智谱国内：GLM-5.4 / 5.3 / 5.3-Flash（原价档）/ 5.2 / 5-Turbo（基础档）
        // + Coding Plan 订阅项
        let p = preset("zhipu").unwrap();
        assert_eq!(p.currency, "CNY");
        assert_eq!(p.timezone_offset_minutes, 480);
        assert!(p.windows.is_empty(), "智谱按量无峰谷（平台级恒空闲）");
        assert_eq!(p.default_model, "glm-5.4");
        assert_eq!(
            p.models[..5],
            [
                flat_payg("glm-5.4", "GLM-5.4", (2.0, 8.0, 28.0)),
                flat_payg("glm-5.3", "GLM-5.3", (2.0, 8.0, 28.0)),
                flat_payg("glm-5.3-flash", "GLM-5.3-Flash", (0.23, 0.8, 2.8)),
                flat_payg("glm-5.2", "GLM-5.2", (2.0, 8.0, 28.0)),
                flat_payg("glm-5-turbo", "GLM-5-Turbo", (1.2, 5.0, 22.0)),
            ]
        );
        let coding = &p.models[5];
        assert_eq!(coding.id, "coding-plan");
        assert_eq!(coding.display, "GLM Coding Plan（订阅积分）");
        assert_eq!(coding.plan, PlanKind::Subscription);
        assert!(
            coding.peak.is_empty() && coding.off_peak.is_empty(),
            "订阅项无三档价"
        );
        assert_eq!(
            coding.windows.as_deref(),
            Some(&[peak_window_workday("14:00", "18:00")][..]),
            "Coding Plan 高峰 = 工作日 14:00–18:00"
        );
        assert_eq!(p.models.len(), 6, "不应有第 7 个模型");

        // Z.ai：美元价（5.4、5.3 与 5.2 同价，5.3-Flash 取原价档）+ 同款订阅项；
        // GLM-5-Turbo 已随国际站下架撤除（2026-09-09 核实）
        let p = preset("zai").unwrap();
        assert_eq!(p.currency, "USD");
        assert_eq!(p.timezone_offset_minutes, 480);
        assert_eq!(p.default_model, "glm-5.4");
        assert_eq!(
            p.models[..4],
            [
                flat_payg("glm-5.4", "GLM-5.4", (0.26, 1.4, 4.4)),
                flat_payg("glm-5.3", "GLM-5.3", (0.26, 1.4, 4.4)),
                flat_payg("glm-5.3-flash", "GLM-5.3-Flash", (0.03, 0.15, 0.50)),
                flat_payg("glm-5.2", "GLM-5.2", (0.26, 1.4, 4.4)),
            ]
        );
        assert!(!p.models.iter().any(|m| m.id == "glm-5-turbo"));
        assert_eq!(p.models[4].plan, PlanKind::Subscription);
        assert_eq!(
            p.models[4].windows,
            Some(vec![peak_window_workday("14:00", "18:00")])
        );
        assert_eq!(p.models.len(), 5);

        // 无峰谷预置的平台
        assert!(preset("siliconflow").is_none());
        assert!(preset("siliconflow_global").is_none());
        assert!(preset("openrouter").is_none());
    }

    /// 契约：Kimi Code 是独立订阅 Provider，不复用开放平台按量模型；
    /// 国内/国际仅币种不同，订阅模型无三档价、无折扣窗口。
    #[test]
    fn kimi_code_subscription_presets_snapshot() {
        for (id, currency) in [("kimi_code_cn", "CNY"), ("kimi_code_global", "USD")] {
            let p = preset(id).unwrap();
            assert_eq!(p.native_id, id);
            assert_eq!(p.currency, currency);
            assert_eq!(p.default_model, "coding-plan");
            assert!(p.windows.is_empty());
            assert_eq!(p.models.len(), 1);
            let model = &p.models[0];
            assert_eq!(model.id, "coding-plan");
            assert_eq!(model.display, "Kimi Code（订阅额度）");
            assert_eq!(model.plan, PlanKind::Subscription);
            assert_eq!(model.windows, Some(vec![]));
            assert!(model.peak.is_empty() && model.off_peak.is_empty());
        }
    }

    /// 契约：智谱/Z.ai 通用 API Provider 只提供按量模型，不混入
    /// Coding Plan 订阅项；两站分别使用 CNY/USD。国内含 5.4 共
    /// 5 档，国际撤 5-Turbo 后含 5.4 共 4 档。
    #[test]
    fn zhipu_metered_presets_only_contain_payg_models() {
        for (id, currency, expect_len) in [("zhipu_api", "CNY", 5usize), ("zai_api", "USD", 4)] {
            let p = preset(id).unwrap();
            assert_eq!(p.native_id, id);
            assert_eq!(p.currency, currency);
            assert_eq!(p.default_model, "glm-5.4");
            assert_eq!(p.models.len(), expect_len);
            assert!(
                p.models
                    .iter()
                    .all(|model| model.plan == PlanKind::PayAsYouGo)
            );
            assert!(p.models.iter().all(|model| model.windows.is_none()));
        }
        // 国际站已撤 GLM-5-Turbo（国内保留）；两站均有 5.3-Flash 原价档
        let zhipu = preset("zhipu_api").unwrap();
        let zai = preset("zai_api").unwrap();
        assert!(zhipu.models.iter().any(|m| m.id == "glm-5-turbo"));
        assert!(!zai.models.iter().any(|m| m.id == "glm-5-turbo"));
        assert!(zhipu.models.iter().any(|m| m.id == "glm-5.3-flash"));
        assert!(zai.models.iter().any(|m| m.id == "glm-5.3-flash"));
    }

    /// 契约：智谱两站四套的 GLM-5.4 档——2026-12-02 API 上线当天登记，
    /// 三价与 GLM-5.3 相同（按量无峰谷）、作套内默认模型，并带官方定价页
    /// 来源与核验日期（国内档核验自文档站定价页，SPA 主 bundle 已无价格块）。
    #[test]
    fn zhipu_glm_54_entries_carry_sources_and_verification() {
        use crate::pricing_catalog::{ModelStatus, bundled_catalog, find_suite};

        let cat = bundled_catalog();
        for (native_id, currency, prices, source) in [
            (
                "zhipu",
                "CNY",
                (2.0, 8.0, 28.0),
                "https://docs.bigmodel.cn/cn/guide/start/pricing",
            ),
            (
                "zhipu_api",
                "CNY",
                (2.0, 8.0, 28.0),
                "https://docs.bigmodel.cn/cn/guide/start/pricing",
            ),
            (
                "zai",
                "USD",
                (0.26, 1.4, 4.4),
                "https://docs.z.ai/guides/overview/pricing",
            ),
            (
                "zai_api",
                "USD",
                (0.26, 1.4, 4.4),
                "https://docs.z.ai/guides/overview/pricing",
            ),
        ] {
            let suite = find_suite(cat, native_id, Some(currency)).unwrap();
            let model = suite
                .models
                .iter()
                .find(|m| m.id == "glm-5.4")
                .unwrap_or_else(|| panic!("{native_id} 应含 GLM-5.4"));
            assert_eq!(model.display, "GLM-5.4");
            assert_eq!(model.plan, PlanKind::PayAsYouGo);
            assert_eq!(model.status, ModelStatus::Active);
            let expect = (Some(prices.0), Some(prices.1), Some(prices.2));
            for tier in [model.peak.as_ref(), model.off_peak.as_ref()]
                .into_iter()
                .flatten()
            {
                assert_eq!(
                    (tier.cache_hit_input, tier.cache_miss_input, tier.output),
                    expect,
                    "{native_id} GLM-5.4 三价与 GLM-5.3 相同且无峰谷"
                );
            }
            assert_eq!(
                suite.default_model.as_deref(),
                Some("glm-5.4"),
                "{native_id} 默认模型跟随新旗舰"
            );
            assert_eq!(model.verified_at.as_deref(), Some("2026-12-02"));
            assert_eq!(model.source_urls, vec![source.to_string()]);
        }
    }

    /// 契约：DeepSeek 单站双币——余额 API 的 currency 决定取哪套预置；
    /// USD 套同样满足「空闲 = 高峰减半」。
    #[test]
    fn deepseek_currency_variants() {
        let cny = preset_with_currency("deepseek", "CNY").unwrap();
        let usd = preset_with_currency("deepseek", "USD").unwrap();
        assert_eq!(cny.currency, "CNY");
        assert_eq!(usd.currency, "USD");
        // USD 套三模型逐字锁定（Flash 为 V4.1 新价；Vision 已退役、
        // 保留最后已知价 = 原 V4 Flash 价）
        assert_eq!(
            usd.models,
            vec![
                PresetModel {
                    id: "flash".into(),
                    display: "V4.1-Flash".into(),
                    plan: PlanKind::PayAsYouGo,
                    status: ModelStatus::Active,
                    windows: None,
                    peak: PriceTier::full(0.006, 0.3, 1.2),
                    off_peak: PriceTier::full(0.003, 0.15, 0.6),
                },
                PresetModel {
                    id: "pro".into(),
                    display: "V4 Pro".into(),
                    plan: PlanKind::PayAsYouGo,
                    status: ModelStatus::Active,
                    windows: None,
                    peak: PriceTier::full(0.044, 1.32, 3.96),
                    off_peak: PriceTier::full(0.022, 0.66, 1.98),
                },
                PresetModel {
                    id: "vision".into(),
                    display: "V4 Flash Vision Exp".into(),
                    plan: PlanKind::PayAsYouGo,
                    status: ModelStatus::Retired,
                    windows: None,
                    peak: PriceTier::full(0.014, 0.44, 1.32),
                    off_peak: PriceTier::full(0.007, 0.22, 0.66),
                },
            ]
        );
        // 减半自检（与 CNY 套的 deepseek_preset_snapshot 同口径）
        for m in &usd.models {
            for (peak_v, off_v) in [
                (m.peak.cache_hit_input, m.off_peak.cache_hit_input),
                (m.peak.cache_miss_input, m.off_peak.cache_miss_input),
                (m.peak.output, m.off_peak.output),
            ] {
                assert_eq!(off_v.unwrap(), peak_v.unwrap() / 2.0);
            }
        }
        // 窗口与 CNY 套一致（同一峰谷时段，仅价格币种不同）
        assert_eq!(cny.windows, usd.windows);
        // 大小写不敏感；其余平台忽略币种返回唯一套
        assert_eq!(
            preset_with_currency("deepseek", "usd").unwrap().currency,
            "USD"
        );
        assert_eq!(
            preset_with_currency("kimi_cn", "USD").unwrap().currency,
            "CNY",
            "Kimi 国内无美元套，忽略币种"
        );
        // 默认币种表与注册表对齐（openrouter 按量为 USD，防误兜底）；
        // 遍历注册表防新增平台漏配清单
        for (id, expect) in [
            ("deepseek", "CNY"),
            ("siliconflow", "CNY"),
            ("siliconflow_global", "USD"),
            ("openrouter", "USD"),
            ("opencode_go", "USD"),
            ("kimi_cn", "CNY"),
            ("kimi_global", "USD"),
            ("kimi_code_cn", "CNY"),
            ("kimi_code_global", "USD"),
            ("zhipu_api", "CNY"),
            ("zai_api", "USD"),
            ("zhipu", "CNY"),
            ("zai", "USD"),
            ("stepfun", "CNY"),
            ("novita", "USD"),
            ("minimax", "CNY"),
            ("minimax_global", "USD"),
            ("aliyun_bss", "CNY"),
            ("claude", "CNY"),
            ("codex", "CNY"),
            ("gemini", "CNY"),
            ("antigravity", "CNY"),
            ("grok", "CNY"),
        ] {
            assert_eq!(default_currency(id), expect, "{id}");
        }
        let known: std::collections::HashSet<&str> = [
            "deepseek",
            "siliconflow",
            "siliconflow_global",
            "openrouter",
            "opencode_go",
            "kimi_cn",
            "kimi_global",
            "kimi_code_cn",
            "kimi_code_global",
            "zhipu_api",
            "zai_api",
            "zhipu",
            "zai",
            "stepfun",
            "novita",
            "minimax",
            "minimax_global",
            "aliyun_bss",
            "claude",
            "codex",
            "gemini",
            "antigravity",
            "grok",
        ]
        .into_iter()
        .collect();
        for meta in crate::provider::metas() {
            assert!(
                known.contains(meta.id),
                "default_currency 测试清单缺少注册表平台 {}，请补断言",
                meta.id
            );
        }
    }

    fn native_entry(provider: &str) -> ProviderEntry {
        ProviderEntry {
            id: "e1".into(),
            name: provider.into(),
            kind: ProviderKind::Native {
                provider: provider.into(),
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

    /// 契约：订阅项 resolve——Coding Plan 窗口生效、三档价为 None、
    /// 计费模式透出 Subscription（GUI 依此切换"积分倍率"文案）。
    #[test]
    fn subscription_model_resolution() {
        let mut entry = native_entry("zhipu");
        entry.pricing = Some(PricingConfig {
            model: Some("coding-plan".into()),
            ..Default::default()
        });
        let r = resolve(&entry).unwrap();
        assert_eq!(r.plan, PlanKind::Subscription);
        assert!(r.peak.is_none() && r.off_peak.is_none(), "订阅项无价格档");
        assert_eq!(r.windows, vec![peak_window_workday("14:00", "18:00")]);
        assert_eq!(
            r.model_label.as_deref(),
            Some("GLM Coding Plan（订阅积分）")
        );
        // 峰谷判定与下次翻转对订阅窗口照常生效：
        // 工作日 15:00（北京）= UTC 07:00 高峰；周六恒空闲
        assert_eq!(r.kind(parts_ms(chrono::Weekday::Wed, 7, 0)), PeakKind::Peak);
        assert_eq!(r.kind(SAT_0840_BJ_MS), PeakKind::OffPeak);

        // 按量模型：恒空闲（无峰谷）、三档价生效、模式 PayAsYouGo
        let mut entry = native_entry("zhipu");
        entry.pricing = Some(PricingConfig {
            model: Some("glm-5.3".into()),
            ..Default::default()
        });
        let r = resolve(&entry).unwrap();
        assert_eq!(r.plan, PlanKind::PayAsYouGo);
        assert!(r.windows.is_empty());
        assert_eq!(r.peak.as_ref().unwrap().output, Some(28.0));
    }

    /// 契约：自定义模型库——id 撞名时自定义优先（官方改价修正通道），
    /// 未撞名时按 id 正常匹配，条目字段仍可覆盖模型值。
    #[test]
    fn resolve_with_custom_library() {
        let lib = |models: Vec<CustomModelDef>| {
            let mut m = std::collections::BTreeMap::new();
            m.insert("deepseek".to_string(), models);
            m
        };

        // 撞名覆盖：用户自建的 "flash" 价格优先于官方预置；
        // 缺失的 windows/timezone/currency 回退平台级预置
        // （「撞名只改价、保留官方窗口」主用例），仅价格档缺失不回退
        let custom_flash = CustomModelDef {
            id: "flash".into(),
            display: "V4 Flash（自算）".into(),
            peak: Some(PriceTier::full(0.11, 3.1, 9.1)),
            off_peak: None,
            currency: None,
            ..Default::default()
        };
        let mut entry = deepseek_entry(None);
        entry.pricing = Some(PricingConfig {
            model: Some("FLASH".into()),
            ..Default::default()
        });
        let r = resolve_with(&entry, &lib(vec![custom_flash])).unwrap();
        assert_eq!(r.model_label.as_deref(), Some("V4 Flash（自算）"));
        assert_eq!(r.peak.as_ref().unwrap().cache_hit_input, Some(0.11));
        assert_eq!(r.off_peak, None, "自定义模型缺失档不回退预置");
        assert_eq!(r.windows, deepseek_windows(), "缺失窗口回退平台级预置");
        assert_eq!(r.timezone_offset_minutes, BJ, "缺失时区回退平台级预置");
        assert_eq!(r.currency.as_deref(), Some("CNY"), "缺失币种回退平台级预置");
        assert!(matches!(r.source, PricingSource::Custom));

        // 未撞名的库模型：windows/tz/currency 全量来自模型定义
        // （currency/tz 故意取与平台预置不同的值，正向锁定模型级优先链）
        let night = CustomModelDef {
            id: "night-only".into(),
            display: "夜间特惠档".into(),
            windows: Some(vec![peak_window_workday("09:00", "12:00")]),
            timezone_offset_minutes: Some(0),
            peak: Some(PriceTier::full(1.0, 2.0, 3.0)),
            off_peak: Some(PriceTier::full(0.5, 1.0, 1.5)),
            currency: Some("USD".into()),
        };
        let mut entry = deepseek_entry(None);
        entry.pricing = Some(PricingConfig {
            model: Some("night-only".into()),
            ..Default::default()
        });
        let r = resolve_with(&entry, &lib(vec![night.clone()])).unwrap();
        assert_eq!(r.windows, night.windows.clone().unwrap());
        assert_eq!(r.peak.as_ref().unwrap().output, Some(3.0));
        assert_eq!(
            r.currency.as_deref(),
            Some("USD"),
            "模型级币种优先于平台预置（CNY）"
        );
        assert_eq!(
            r.timezone_offset_minutes,
            Some(0),
            "模型级时区优先于平台预置（480）"
        );

        // 条目显式字段仍可覆盖库模型（条目 > 模型 > 平台级）：
        // 价格与窗口两条链各自独立覆盖
        let mut entry = deepseek_entry(None);
        entry.pricing = Some(PricingConfig {
            model: Some("night-only".into()),
            peak: Some(PriceTier::full(9.0, 9.0, 9.0)),
            windows: Some(vec![]),
            ..Default::default()
        });
        let r = resolve_with(&entry, &lib(vec![night])).unwrap();
        assert_eq!(r.peak.as_ref().unwrap().output, Some(9.0), "价格链覆盖");
        assert!(r.windows.is_empty(), "条目显式空窗口覆盖库模型窗口");

        // 空库 = 现有 resolve 行为（逐字段等价）
        let entry = deepseek_entry(None);
        assert_eq!(resolve_with(&entry, &Default::default()), resolve(&entry));
    }

    /// 契约：自定义库对无预置平台同样生效（如 siliconflow），
    /// 库未命中时 model 仍是纯标签（现状语义不变）。
    #[test]
    fn library_on_presetless_provider() {
        let mut m = std::collections::BTreeMap::new();
        m.insert(
            "siliconflow".to_string(),
            vec![CustomModelDef {
                id: "glm-5.2".into(),
                display: "GLM-5.2 转售价".into(),
                peak: Some(PriceTier::full(1.0, 4.0, 2.0)),
                currency: Some("CNY".into()),
                ..Default::default()
            }],
        );
        let mut entry = native_entry("siliconflow");
        entry.pricing = Some(PricingConfig {
            model: Some("GLM-5.2".into()),
            ..Default::default()
        });
        let r = resolve_with(&entry, &m).unwrap();
        assert_eq!(r.model_label.as_deref(), Some("GLM-5.2 转售价"));
        assert_eq!(r.peak.as_ref().unwrap().cache_miss_input, Some(4.0));
        assert_eq!(r.plan, PlanKind::PayAsYouGo);

        // 库的存在是平台级、生效是条目级：同平台未引用库/未自定义的
        // 条目保持 None（「未配置峰谷定价返回空」的托盘契约不被打破）
        assert_eq!(
            resolve_with(&native_entry("siliconflow"), &m),
            None,
            "未引用库的条目不应凭库存在而获得定价"
        );
    }

    /// 契约：带币种 resolve——hint 选 DeepSeek USD 套（数字与标签一起切），
    /// None 同默认套，非双币平台忽略 hint；自定义 currency 标签仍最高优先。
    #[test]
    fn resolve_in_currency_selects_preset_variant() {
        let entry = deepseek_entry(None);
        // 默认（无 hint）：CNY 套
        let r = resolve_in_currency(&entry, &Default::default(), None).unwrap();
        assert_eq!(r.currency.as_deref(), Some("CNY"));
        assert_eq!(r.peak.as_ref().unwrap().cache_hit_input, Some(0.04));
        // USD hint：数字与标签同时切到 USD 套
        let r = resolve_in_currency(&entry, &Default::default(), Some("USD")).unwrap();
        assert_eq!(r.currency.as_deref(), Some("USD"));
        assert_eq!(r.peak.as_ref().unwrap().cache_hit_input, Some(0.006));
        assert_eq!(r.peak.as_ref().unwrap().output, Some(1.2));
        // 非双币平台忽略 hint（zhipu 唯一 CNY 套）
        let zhipu = native_entry("zhipu");
        let r = resolve_in_currency(&zhipu, &Default::default(), Some("USD")).unwrap();
        assert_eq!(r.currency.as_deref(), Some("CNY"));
        // 条目显式 currency 优先于 hint 选套的标签（用户强制声明）
        let entry = deepseek_entry(Some(PricingConfig {
            currency: Some("CNY".into()),
            ..Default::default()
        }));
        let r = resolve_in_currency(&entry, &Default::default(), Some("USD")).unwrap();
        assert_eq!(
            r.currency.as_deref(),
            Some("CNY"),
            "条目 currency 标签优先（hint 只选套不强制标签）"
        );
    }

    /// 契约：自定义模型校验——id/display 空白拦截；窗口/时区/价格语义
    /// 复用 validate（跨日窗口、负价格拦截）；合法定义通过。
    #[test]
    fn validate_custom_model_contract() {
        let ok = CustomModelDef {
            id: "glm-5.5".into(),
            display: "GLM-5.5".into(),
            windows: Some(vec![peak_window_workday("09:00", "12:00")]),
            peak: Some(PriceTier::full(1.0, 2.0, 3.0)),
            ..Default::default()
        };
        assert!(validate_custom_model(&ok).is_ok());
        // 空 windows 数组 = 恒空闲，合法
        let flat = CustomModelDef {
            windows: Some(vec![]),
            ..ok.clone()
        };
        assert!(validate_custom_model(&flat).is_ok());

        for (bad, field) in [
            (
                CustomModelDef {
                    id: "  ".into(),
                    ..ok.clone()
                },
                "id",
            ),
            (
                CustomModelDef {
                    display: String::new(),
                    ..ok.clone()
                },
                "display",
            ),
            (
                CustomModelDef {
                    windows: Some(vec![PeakWindow {
                        days: vec![Weekday::Mon],
                        start: "22:00".into(),
                        end: "06:00".into(),
                    }]),
                    ..ok.clone()
                },
                "windows[0].start/end",
            ),
            (
                CustomModelDef {
                    peak: Some(PriceTier {
                        cache_miss_input: Some(-1.0),
                        ..Default::default()
                    }),
                    ..ok
                },
                "peak.cache_miss_input",
            ),
        ] {
            let err = validate_custom_model(&bad).unwrap_err();
            assert!(
                err.to_string().contains(field),
                "{field} 应被点名，实际：{err}"
            );
        }
    }

    fn deepseek_entry(pricing: Option<PricingConfig>) -> ProviderEntry {
        ProviderEntry {
            id: "p1".into(),
            name: "DeepSeek".into(),
            kind: ProviderKind::Native {
                provider: "deepseek".into(),
            },
            enabled: true,
            api_key_enc: None,
            api_key2_enc: None,
            base_url: None,
            pricing,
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

    fn template_entry(pricing: Option<PricingConfig>) -> ProviderEntry {
        use crate::template::{TemplateConfig, TemplateRequest};
        ProviderEntry {
            id: "t1".into(),
            name: "自建".into(),
            kind: ProviderKind::Template(Box::new(TemplateConfig {
                request: TemplateRequest {
                    method: Default::default(),
                    url: "https://x/api".into(),
                    headers: Default::default(),
                    body: None,
                },
                extract: Default::default(),
                transforms: vec![],
                windows_from: None,
                windows: vec![],
                allow_insecure: false,
            })),
            enabled: true,
            api_key_enc: None,
            api_key2_enc: None,
            base_url: None,
            pricing,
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

    /// 契约：无自定义的 DeepSeek 条目 → 预置 flash 全套。
    #[test]
    fn resolve_defaults_to_preset_flash() {
        let r = resolve(&deepseek_entry(None)).unwrap();
        assert_eq!(
            r.source,
            PricingSource::Preset {
                native_id: "deepseek".into(),
                model: "flash".into()
            }
        );
        assert_eq!(r.model_label.as_deref(), Some("V4.1-Flash"));
        assert_eq!(r.timezone_offset_minutes, Some(480));
        assert_eq!(r.windows.len(), 2);
        assert_eq!(r.peak, Some(PriceTier::full(0.04, 2.0, 8.0)));
        assert_eq!(r.currency.as_deref(), Some("CNY"));
    }

    /// 契约：model 选择（大小写不敏感）切换预置价格档；来源仍为预置。
    #[test]
    fn resolve_model_selection_switches_preset_tier() {
        let cfg = PricingConfig {
            model: Some("PRO".into()),
            ..Default::default()
        };
        let r = resolve(&deepseek_entry(Some(cfg))).unwrap();
        assert_eq!(
            r.source,
            PricingSource::Preset {
                native_id: "deepseek".into(),
                model: "pro".into()
            }
        );
        assert_eq!(r.model_label.as_deref(), Some("V4 Pro"));
        assert_eq!(r.peak, Some(PriceTier::full(0.30, 9.0, 27.0)));
    }

    /// 契约：仅自定义时段 → 价格回退预置默认模型，来源 Custom。
    #[test]
    fn resolve_custom_windows_keep_preset_prices() {
        let cfg = PricingConfig {
            windows: Some(vec![peak_window_workday("10:00", "11:00")]),
            ..Default::default()
        };
        let r = resolve(&deepseek_entry(Some(cfg))).unwrap();
        assert_eq!(r.source, PricingSource::Custom);
        assert_eq!(r.windows.len(), 1);
        assert_eq!(r.windows[0].start, "10:00");
        assert_eq!(
            r.peak,
            Some(PriceTier::full(0.04, 2.0, 8.0)),
            "价格回退预置 flash"
        );
    }

    /// 契约：全字段自定义完全覆盖；model 不匹配预置集时仅作标签。
    #[test]
    fn resolve_full_custom_overrides_everything() {
        let cfg = PricingConfig {
            model: Some("我的定制档".into()),
            timezone_offset_minutes: Some(0),
            windows: Some(vec![]),
            peak: Some(PriceTier::full(1.0, 2.0, 3.0)),
            off_peak: Some(PriceTier::full(0.5, 1.0, 1.5)),
            currency: Some("USD".into()),
        };
        let r = resolve(&deepseek_entry(Some(cfg))).unwrap();
        assert_eq!(r.source, PricingSource::Custom);
        assert_eq!(r.model_label.as_deref(), Some("我的定制档"));
        assert_eq!(r.timezone_offset_minutes, Some(0));
        assert!(r.windows.is_empty(), "显式空窗口 = 恒空闲");
        assert_eq!(r.peak, Some(PriceTier::full(1.0, 2.0, 3.0)));
        assert_eq!(r.currency.as_deref(), Some("USD"));
    }

    /// 契约：全空价格档回退预置（GUI 空表单序列化不破坏回退）。
    #[test]
    fn resolve_empty_tier_falls_back_to_preset() {
        let cfg = PricingConfig {
            peak: Some(PriceTier::default()),
            ..Default::default()
        };
        let r = resolve(&deepseek_entry(Some(cfg))).unwrap();
        assert_eq!(r.peak, Some(PriceTier::full(0.04, 2.0, 8.0)));
        assert!(
            matches!(r.source, PricingSource::Preset { .. }),
            "全空档视为未提供"
        );
    }

    /// 契约：template 条目无自定义 → None；自定义后生效（无预置回退）。
    #[test]
    fn resolve_template_entry() {
        assert_eq!(resolve(&template_entry(None)), None);
        let cfg = PricingConfig {
            windows: Some(vec![PeakWindow {
                days: vec![Weekday::Sun],
                start: "00:00".into(),
                end: "23:59".into(),
            }]),
            peak: Some(PriceTier::full(1.0, 2.0, 3.0)),
            ..Default::default()
        };
        let r = resolve(&template_entry(Some(cfg))).unwrap();
        assert_eq!(r.source, PricingSource::Custom);
        assert_eq!(
            r.timezone_offset_minutes, None,
            "无预置 → 回退 None（本地时区）"
        );
        assert_eq!(r.windows.len(), 1);
        assert_eq!(r.currency, None);
        // 判定用固定偏移 0（tz=None 走本地时区，UTC+12+ 的高偏移时区
        // 会把 UTC 周日正午翻到周一导致断言不可移植）
        let sunday = parts_ms(chrono::Weekday::Sun, 12, 0);
        assert_eq!(
            classify(&r.windows, Some(0), sunday),
            PeakKind::Peak,
            "窗口覆盖周日全天，UTC 周日正午必为峰"
        );
    }

    /// 契约：空对象 `"pricing": {}`（= 全字段缺省）视同未配置 → None
    /// （回归：曾在此组合 panic——无预置条目 + Some(PricingConfig::default())
    /// 落进 `preset.expect`）。
    #[test]
    fn resolve_empty_custom_is_none() {
        assert_eq!(
            resolve(&template_entry(Some(PricingConfig::default()))),
            None
        );
        assert_eq!(
            resolve(&deepseek_entry(Some(PricingConfig::default())))
                .unwrap()
                .source,
            PricingSource::Preset {
                native_id: "deepseek".into(),
                model: "flash".into(),
            },
            "有预置时空自定义仍按预置生效"
        );
    }

    /// 契约：旧 config.json（无 pricing 字段）反序列化兼容。
    #[test]
    fn legacy_config_without_pricing_field_parses() {
        let json = r#"[{
            "id": "p1", "name": "DeepSeek",
            "kind": {"type": "native", "provider": "deepseek"},
            "enabled": true
        }]"#;
        let providers: Vec<ProviderEntry> = serde_json::from_str(json).unwrap();
        assert_eq!(providers.len(), 1);
        assert!(providers[0].pricing.is_none());
        assert!(resolve(&providers[0]).is_some(), "预置仍生效");
    }

    /// 契约：仅自定义时区也算 Custom（生效时区是用户值，与 model 标签口径一致）。
    #[test]
    fn resolve_tz_only_counts_as_custom() {
        let cfg = PricingConfig {
            timezone_offset_minutes: Some(0),
            ..Default::default()
        };
        let r = resolve(&deepseek_entry(Some(cfg))).unwrap();
        assert_eq!(r.source, PricingSource::Custom);
        assert_eq!(r.timezone_offset_minutes, Some(0));
        // 价格/时段仍回退预置
        assert_eq!(r.windows.len(), 2);
        assert_eq!(r.peak, Some(PriceTier::full(0.04, 2.0, 8.0)));
    }

    /// 契约：HH:MM 解析基础边界（实现自 update.rs 迁入后由本模块锁定）。
    #[test]
    fn parse_hhmm_bounds() {
        assert_eq!(parse_hhmm("09:00"), Some((9, 0)));
        assert_eq!(parse_hhmm("23:59"), Some((23, 59)));
        assert_eq!(parse_hhmm("0:00"), Some((0, 0)));
        assert_eq!(parse_hhmm("24:00"), Some((24, 0)), "峰谷特例：end 全天上界");
        assert_eq!(parse_hhmm("25:00"), None);
        assert_eq!(parse_hhmm("09:60"), None);
        assert_eq!(parse_hhmm("9"), None);
        assert_eq!(parse_hhmm("ab:cd"), None);
        assert_eq!(parse_hhmm(" 09:00 "), Some((9, 0)), "容忍空白");
        assert_eq!(parse_hhmm(" 24:00 "), Some((24, 0)), "特例容忍空白");
    }

    /// 契约：end="24:00" 表达全天窗口——validate 接受、classify 全天命中、
    /// start 处 24:00 被拒。
    #[test]
    fn full_day_window_via_24_00() {
        let all_day = PeakWindow {
            days: vec![
                Weekday::Mon,
                Weekday::Tue,
                Weekday::Wed,
                Weekday::Thu,
                Weekday::Fri,
                Weekday::Sat,
                Weekday::Sun,
            ],
            start: "00:00".into(),
            end: "24:00".into(),
        };
        let cfg = PricingConfig {
            windows: Some(vec![all_day]),
            peak: Some(PriceTier::full(1.0, 2.0, 3.0)),
            ..Default::default()
        };
        assert!(validate(&cfg).is_ok(), "24:00 作为 end 应被接受");
        // 任意时刻命中（含 23:59 与 00:00 边界）
        for now in [WED_0930_BJ_MS, WED_0430_BJ_MS, SAT_0840_BJ_MS] {
            assert_eq!(
                classify(cfg.windows.as_ref().unwrap(), None, now),
                PeakKind::Peak,
                "全天窗口应恒峰"
            );
        }
        // start 处 24:00 被拒（start 须早于 end）
        let mut bad = cfg.clone();
        bad.windows.as_mut().unwrap()[0].start = "24:00".into();
        assert!(validate(&bad).is_err());
    }

    /// 契约：ResolvedPricing::kind 便利封装与 classify 一致。
    #[test]
    fn resolved_kind_helper() {
        let r = resolve(&deepseek_entry(None)).unwrap();
        assert_eq!(r.kind(WED_0930_BJ_MS), PeakKind::Peak);
        assert_eq!(r.kind(WED_0430_BJ_MS), PeakKind::OffPeak);
    }

    // ---- 模型生命周期（T-02，spec §5.2 / V-02 / V-03 / V-12） ------------------

    /// 注入用测试目录：deepseek CNY 套含 active flash 与 retired old
    /// （old 携带模型级窗口 20:00–22:00、部分未知价格档、retired_at）。
    fn lifecycle_test_catalog() -> crate::pricing_catalog::Catalog {
        use crate::pricing_catalog::{Catalog, CatalogModel, CatalogProvider, CatalogSuite};
        let model = |id: &str,
                     display: &str,
                     status: crate::pricing_catalog::ModelStatus,
                     windows: Option<Vec<PeakWindow>>,
                     peak: Option<PriceTier>,
                     off_peak: Option<PriceTier>,
                     retired_at: Option<&str>| CatalogModel {
            id: id.into(),
            display: display.into(),
            plan: PlanKind::PayAsYouGo,
            status,
            windows,
            peak,
            off_peak,
            source_urls: vec![],
            verified_at: None,
            retired_at: retired_at.map(str::to_string),
        };
        Catalog {
            schema_version: 1,
            revision: 2,
            published_at: None,
            providers: vec![CatalogProvider {
                native_id: "deepseek".into(),
                default_currency: "CNY".into(),
                suites: vec![CatalogSuite {
                    currency: "CNY".into(),
                    timezone_offset_minutes: 480,
                    windows: vec![peak_window_workday("09:00", "12:00")],
                    default_model: Some("flash".into()),
                    models: vec![
                        model(
                            "flash",
                            "V4 Flash",
                            crate::pricing_catalog::ModelStatus::Active,
                            None,
                            Some(PriceTier::full(0.04, 2.0, 8.0)),
                            Some(PriceTier::full(0.02, 1.0, 4.0)),
                            None,
                        ),
                        model(
                            "old",
                            "V3 Old",
                            crate::pricing_catalog::ModelStatus::Retired,
                            Some(vec![peak_window_workday("20:00", "22:00")]),
                            Some(PriceTier::full(1.0, 2.0, 3.0)),
                            None,
                            Some("2026-09-05"),
                        ),
                    ],
                }],
            }],
        }
    }

    /// 契约（V-02）：显式指定未命中模型 → missing——保留输入名称、
    /// 价格未知，不借默认模型的价格/模型级时段/计费模式；
    /// 平台级属性（窗口/时区/币种）仍回退。
    #[test]
    fn resolve_missing_model_keeps_name_and_unknown_prices() {
        let mut entry = deepseek_entry(None);
        entry.pricing = Some(PricingConfig {
            model: Some("ghost".into()),
            ..Default::default()
        });
        let r = resolve(&entry).unwrap();
        assert_eq!(r.model_status, ResolvedModelStatus::Missing);
        assert_eq!(r.model_label.as_deref(), Some("ghost"), "保留输入名称");
        assert!(
            r.peak.is_none() && r.off_peak.is_none(),
            "价格未知，不借默认 flash 价"
        );
        assert_eq!(r.plan, PlanKind::PayAsYouGo, "不冒充订阅优惠");
        assert_eq!(
            r.windows.len(),
            2,
            "平台级窗口保留；若错借任一模型的模型级窗口则非 2"
        );
        assert_eq!(r.timezone_offset_minutes, BJ);
        assert_eq!(r.currency.as_deref(), Some("CNY"));
        assert!(
            matches!(r.source, PricingSource::Custom),
            "模型标签是用户输入，来源计自定义"
        );
    }

    /// 契约（V-02）：默认模型为订阅项的平台（kimi_code），missing 不得
    /// 冒充默认模型的订阅计费模式（价格档与模型级时段同理不借）。
    #[test]
    fn resolve_missing_not_borrows_subscription_default() {
        let mut entry = native_entry("kimi_code_cn");
        entry.pricing = Some(PricingConfig {
            model: Some("ghost".into()),
            ..Default::default()
        });
        let r = resolve(&entry).unwrap();
        assert_eq!(r.model_status, ResolvedModelStatus::Missing);
        assert_eq!(
            r.plan,
            PlanKind::PayAsYouGo,
            "不得借用默认 coding-plan 的订阅计费"
        );
        assert!(r.peak.is_none() && r.off_peak.is_none());
        assert!(r.windows.is_empty());
    }

    /// 契约（V-02/V-03）：missing 模型的手填价格照常生效（整档覆盖），
    /// 未填档保持未知。
    #[test]
    fn resolve_missing_model_manual_tier_wins() {
        let mut entry = deepseek_entry(None);
        entry.pricing = Some(PricingConfig {
            model: Some("ghost".into()),
            peak: Some(PriceTier::full(9.0, 9.0, 9.0)),
            ..Default::default()
        });
        let r = resolve(&entry).unwrap();
        assert_eq!(r.model_status, ResolvedModelStatus::Missing);
        assert_eq!(r.peak, Some(PriceTier::full(9.0, 9.0, 9.0)));
        assert_eq!(r.off_peak, None, "未填档保持未知");
    }

    /// 契约（V-02/V-12）：retired 模型保留最后已知数据——价格（含部分
    /// 未知档）、模型级窗口照常生效并透出 Retired；来源仍为预置。
    #[test]
    fn resolve_retired_model_keeps_last_known() {
        let cat = lifecycle_test_catalog();
        let mut entry = deepseek_entry(None);
        entry.pricing = Some(PricingConfig {
            model: Some("old".into()),
            ..Default::default()
        });
        let r = resolve_in_catalog(&entry, &Default::default(), None, &cat).unwrap();
        assert_eq!(r.model_status, ResolvedModelStatus::Retired);
        assert_eq!(r.model_label.as_deref(), Some("V3 Old"));
        assert_eq!(r.peak, Some(PriceTier::full(1.0, 2.0, 3.0)), "最后已知价格");
        assert_eq!(r.off_peak, None, "未知档不虚构");
        assert_eq!(
            r.windows,
            vec![peak_window_workday("20:00", "22:00")],
            "模型级窗口保留"
        );
        assert_eq!(
            r.source,
            PricingSource::Preset {
                native_id: "deepseek".into(),
                model: "old".into(),
            }
        );
    }

    /// 契约：未指定模型使用 active 默认模型（Active 状态）；显式选择
    /// 大小写变体同样命中 retired。
    #[test]
    fn resolve_unspecified_uses_active_default() {
        let cat = lifecycle_test_catalog();
        let entry = deepseek_entry(None);
        let r = resolve_in_catalog(&entry, &Default::default(), None, &cat).unwrap();
        assert_eq!(r.model_status, ResolvedModelStatus::Active);
        assert_eq!(r.model_label.as_deref(), Some("V4 Flash"));
        assert_eq!(r.peak.as_ref().unwrap().cache_hit_input, Some(0.04));

        let mut entry = deepseek_entry(None);
        entry.pricing = Some(PricingConfig {
            model: Some("OLD".into()),
            ..Default::default()
        });
        let r = resolve_in_catalog(&entry, &Default::default(), None, &cat).unwrap();
        assert_eq!(
            r.model_status,
            ResolvedModelStatus::Retired,
            "大小写不敏感命中 retired"
        );
    }

    /// 契约（V-03）：自定义库撞名优先于 retired 官方（官方下架不推翻
    /// 用户自建的同名模型），且库模型缺价档仍不回退官方。
    #[test]
    fn resolve_custom_shadows_retired_official() {
        let cat = lifecycle_test_catalog();
        let mut lib = std::collections::BTreeMap::new();
        lib.insert(
            "deepseek".to_string(),
            vec![CustomModelDef {
                id: "old".into(),
                display: "V3 Old（自算）".into(),
                peak: Some(PriceTier::full(7.0, 7.0, 7.0)),
                ..Default::default()
            }],
        );
        let mut entry = deepseek_entry(None);
        entry.pricing = Some(PricingConfig {
            model: Some("old".into()),
            ..Default::default()
        });
        let r = resolve_in_catalog(&entry, &lib, None, &cat).unwrap();
        assert_eq!(r.model_status, ResolvedModelStatus::Custom);
        assert_eq!(r.model_label.as_deref(), Some("V3 Old（自算）"));
        assert_eq!(r.peak.as_ref().unwrap().output, Some(7.0));
        assert_eq!(r.off_peak, None, "库模型缺价不回退官方 retired 价");
    }

    /// 契约：无预置平台显式指定未命中库的模型 → missing（价格未知、
    /// 纯标签保留），状态不再与普通自定义内容混淆。
    #[test]
    fn resolve_presetless_missing_is_explicit() {
        let mut m = std::collections::BTreeMap::new();
        m.insert(
            "siliconflow".to_string(),
            vec![CustomModelDef {
                id: "glm-5.2".into(),
                display: "GLM-5.2 转售价".into(),
                peak: Some(PriceTier::full(1.0, 4.0, 2.0)),
                ..Default::default()
            }],
        );
        let mut entry = native_entry("siliconflow");
        entry.pricing = Some(PricingConfig {
            model: Some("whatever".into()),
            ..Default::default()
        });
        let r = resolve_with(&entry, &m).unwrap();
        assert_eq!(r.model_status, ResolvedModelStatus::Missing);
        assert_eq!(r.model_label.as_deref(), Some("whatever"));
        assert!(r.peak.is_none() && r.off_peak.is_none());
    }

    /// 契约：目录参数化入口与旧入口在种子目录上逐字段等价（兼容口径）。
    #[test]
    fn resolve_in_catalog_matches_legacy_on_seed() {
        let entry = deepseek_entry(None);
        assert_eq!(
            resolve_in_catalog(&entry, &Default::default(), None, Catalog::bundled()),
            resolve(&entry)
        );
    }
}
