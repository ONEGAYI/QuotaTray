//! 托盘：菜单构建/重建、圆环图标渲染、悬停节流刷新。
//!
//! 展示文本生成是纯函数（本模块上半部，带 [`Lang`] 参数），由契约测试
//! 以中英双语锁定形状；Tauri 交互部分（下半部）依赖运行时，行为由烟测覆盖。
//! 前端 `src/display.ts` 是平行双实现（成对注释约定），文案语义保持成对。
//! 圆环图标本体在 [`crate::ring`]（视觉规格 docs/design/tray-ring-demo.html）。

use std::collections::{BTreeMap, HashMap};

use quota_core::pricing::{self, PeakKind};
use quota_core::{AppConfig, CustomModelDef, PlanKind, PrimaryMetric, ProviderEntry};
#[cfg(not(windows))]
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};

use crate::i18n::Lang;
use crate::ring;
use crate::settings::Settings;
use crate::state::{AppState, EntryState, now_ms};

pub const TRAY_ID: &str = "main";

/// 「图标显示」子菜单项 id：自动项固定值与条目项前缀分立，
/// 避免条目 id 恰为 "auto" 时与自动项混同。
const ICON_SRC_AUTO_ID: &str = "icon-src-auto";
const ICON_SRC_ENTRY_PREFIX: &str = "icon-src-e-";

/// 峰谷翻转广播事件（payload = 后端 epoch 毫秒）：任一条目峰/谷翻转时
/// 随托盘重建一并发给全部 WebView，前端以此为锚点重算峰谷标签。
pub const PEAK_FLIP_EVENT: &str = "peak-flip";

// ---- 展示纯函数 -----------------------------------------------------------

/// 相对时间文案（分档见 [`Lang::relative_time`]，与前端 display.ts 成对）。
pub fn relative_time(at_ms: u64, now_ms: u64, lang: Lang) -> String {
    let secs = now_ms.saturating_sub(at_ms) / 1000;
    lang.relative_time(secs)
}

/// 数值文案：余额保留两位小数，百分比取整。
fn amount_text(v: f64) -> String {
    format!("{v:.2}")
}

fn percent_text(v: f64) -> String {
    format!("{v:.0}%")
}

/// keep-last-good 窗口（GUI-spec §3）：瞬时失败后保留旧值展示的时限，
/// 超窗后按网络波动态展示（旧值过旧，不再作为展示依据）。
/// 前端同值定义在 `src/types.ts` 的 `KEEP_LAST_GOOD_MS`——两端同步修改。
pub(crate) const KEEP_LAST_GOOD_MS: u64 = 10 * 60 * 1000;

/// 统一两端分池字段空白裁剪口径（Unicode 空白含 `U+0085` + BOM `U+FEFF`，与前端 providerCardView.ts 对齐）（#12）。
fn trim_pool_field(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}')
}

/// 判断单条用量是否来自 Antigravity 分池窗口（需同时具备完整池/窗元信息或严格规范标题），
/// 避免仅凭半截 `Antigravity（` 或空 `pool_id` 误触发单窗池名拼接（#12）。
fn is_pooled_antigravity_row(d: &quota_core::UsageData) -> bool {
    let non_empty_str = |obj: &serde_json::Map<String, serde_json::Value>, key: &str| {
        obj.get(key)
            .and_then(|v| v.as_str())
            .is_some_and(|s| !trim_pool_field(s).is_empty())
    };
    if let Some(obj) = d.extra.as_ref().and_then(|v| v.as_object()) {
        if non_empty_str(obj, "pool_id")
            && non_empty_str(obj, "pool_name")
            && non_empty_str(obj, "window")
        {
            return true;
        }
        if obj.contains_key("pool_id")
            || obj.contains_key("pool_name")
            || obj.contains_key("window")
        {
            return false;
        }
    }
    let Some(plan) = d.plan_name.as_deref() else {
        return false;
    };
    let Some(inner) = plan
        .trim_end_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}')
        .strip_prefix("Antigravity（")
        .and_then(|s| s.strip_suffix('）'))
    else {
        return false;
    };
    let Some((pool_name, window)) = inner.split_once('·') else {
        return false;
    };
    let pool_ok = !trim_pool_field(pool_name).is_empty() && !pool_name.contains(['（', '）', '·']);
    let win_ok = !trim_pool_field(window).is_empty() && !window.contains(['（', '）', '·']);
    pool_ok && win_ok
}

/// 条目展示行（多窗口一窗口一行）。
///
/// 形状（GUI-spec §3；T-21 起百分比行与余额行统一剩余口径）：
/// - 成功：`名称 · 剩余 62.97 CNY · 3 分钟前` 或 `名称 · 剩余 58% · 3 分钟前`；
/// - 多窗口行带窗口名：`名称 · five_hour 剩余 58% · 3 分钟前`；
/// - 瞬时失败且旧值在 keep-last-good 窗口内：正常行尾追加 `⟳ 暂不可达`；
/// - 瞬时失败但无旧值或已超窗：`名称 · ⟳ 网络波动`；
/// - 确定性失败：`名称 · ⚠ 查询失败`（立即透出，不展示旧值）；
/// - `is_valid=false`：`名称 · ⚠ 已失效`；详细原因在主窗口的条目卡片查看。
/// - 剩余百分比 ≤ 阈值的行首加 `⚠ `（原生菜单不支持着色，符号近似）。
///
/// 主度量偏好分档（T-24，#142）：`metric` 来自条目 `primary_metric`——
/// amount 档金额行优先、auto/percent 维持推断基线（百分比优先）；指定
/// 度量某窗口算不出时逐窗口静默回退另一度量（与前端 display.ts 的
/// dataSummary 成对）。⚠ 判定不随偏好变化（阈值恒为剩余百分比口径）。
pub fn entry_lines(
    name: &str,
    state: &EntryState,
    threshold_percent: u8,
    now_ms: u64,
    lang: Lang,
    metric: PrimaryMetric,
    kind: &quota_core::ProviderKind,
) -> Vec<String> {
    let t = lang.texts();
    let warn = |line: String, over: bool| {
        if over { format!("⚠ {line}") } else { line }
    };
    let time_suffix = |line: String, at: Option<u64>| match at {
        Some(at) => format!("{line} · {}", relative_time(at, now_ms, lang)),
        None => line,
    };

    // 确定性失败立即透出（覆盖旧值展示）
    if state
        .error
        .as_ref()
        .is_some_and(|err| err.kind == "deterministic")
    {
        return vec![format!("{name} · ⚠ {}", t.query_failed)];
    }
    // 凭据/套餐失效（数据取回但 is_valid=false）
    if state
        .data
        .as_ref()
        .is_some_and(|data| data.iter().any(|d| d.is_valid == Some(false)))
    {
        return vec![format!("{name} · ⚠ {}", t.invalid)];
    }

    // 瞬时失败超窗：旧值过旧不再作为展示依据，按网络波动态展示
    if let Some(err) = &state.error
        && err.kind == "transient"
        && state
            .at
            .is_none_or(|at| now_ms.saturating_sub(at) > KEEP_LAST_GOOD_MS)
    {
        return vec![format!("{name} · ⟳ {}", t.network_fluctuation)];
    }

    let Some(data) = &state.data else {
        // 无旧值：瞬时错误或尚未查询
        return match &state.error {
            Some(err) if err.kind == "transient" => {
                vec![format!("{name} · ⟳ {}", t.network_fluctuation)]
            }
            _ => vec![format!("{name} · {}", t.no_data)],
        };
    };

    // 成功数据（瞬时失败但在窗口内 → keep-last-good 附加 ⟳）
    let transient_mark = match &state.error {
        Some(err) if err.kind == "transient" => format!(" · ⟳ {}", t.unreachable),
        _ => String::new(),
    };
    let mut lines = Vec::with_capacity(data.len().max(1));
    for (i, d) in data.iter().enumerate() {
        let is_pooled_single = data.len() == 1
            && matches!(kind, quota_core::ProviderKind::Native { provider } if provider == "antigravity")
            && is_pooled_antigravity_row(d);
        let window = if data.len() > 1 || is_pooled_single {
            format!(
                "{} ",
                d.plan_name
                    .clone()
                    .unwrap_or_else(|| lang.window_name(i + 1))
            )
        } else {
            String::new()
        };
        // 两度量各自可算才有行体；偏好只定先后（T-24，经 ring::prefer_metric
        // 骨架——PR #146 review 抽取，与 ring.rs/前端 display.ts 成对），
        // 算不出回退另一度量
        let percent_line = || {
            let pct = quota_core::remaining_percent(d)?;
            Some(format!(
                "{name} · {window}{}",
                lang.remaining_percent_text(&percent_text(pct))
            ))
        };
        let amount_line = || {
            if d.unit.as_deref() == Some("%") {
                return None;
            }
            let rem = d.remaining?;
            let unit = d.unit.as_deref().filter(|u| !u.is_empty());
            Some(format!(
                "{name} · {window}{}",
                lang.remaining_text(&amount_text(rem), unit)
            ))
        };
        let fetched_line = || format!("{name} · {window}{}", t.fetched);
        let body =
            ring::prefer_metric(metric, percent_line, amount_line).unwrap_or_else(fetched_line);
        let over =
            quota_core::remaining_percent(d).is_some_and(|p| p <= f64::from(threshold_percent));
        lines.push(warn(time_suffix(body, state.at), over) + &transient_mark);
    }
    if lines.is_empty() {
        lines.push(format!("{name} · {}", t.no_data));
    }
    lines
}

/// 条目的峰谷信息行（最多两行，挂在「当前展示条目」名下）：
/// - 行 1：`⚡ 高峰 · V4 Flash`（当前判定 + 模型标签）；
/// - 行 2：当前档三价 `命中 0.3 · 未命中 9 · 输出 27 CNY/Mtok`
///   （缺价字段跳过；当前档整体缺失只显示行 1）。
///
/// 未配置峰谷定价（无预置且未自定义）返回空——不追加任何行。
#[cfg(test)]
pub fn pricing_lines(entry: &ProviderEntry, now_ms: u64, lang: Lang) -> Vec<String> {
    pricing_lines_with(
        quota_core::bundled_catalog(),
        entry,
        &Default::default(),
        None,
        now_ms,
        lang,
    )
}

fn pricing_lines_with(
    catalog: &quota_core::Catalog,
    entry: &ProviderEntry,
    custom_models: &BTreeMap<String, Vec<CustomModelDef>>,
    currency_hint: Option<&str>,
    now_ms: u64,
    lang: Lang,
) -> Vec<String> {
    let Some(resolved) = pricing::resolve_in_catalog(entry, custom_models, currency_hint, catalog)
    else {
        return vec![];
    };
    let kind = resolved.kind(now_ms);
    let line1 = lang.peak_status_line(kind == PeakKind::Peak, resolved.model_label.as_deref());
    if resolved.plan == PlanKind::Subscription {
        return vec![line1, lang.subscription_pricing_line().into()];
    }
    let tier = match kind {
        PeakKind::Peak => resolved.peak.as_ref(),
        PeakKind::OffPeak => resolved.off_peak.as_ref(),
    };
    let Some(tier) = tier else {
        return vec![line1];
    };
    let fmt = |v: &Option<f64>| v.map(pricing::format_price);
    let line2 = lang.peak_prices_line(
        fmt(&tier.cache_hit_input).as_deref(),
        fmt(&tier.cache_miss_input).as_deref(),
        fmt(&tier.output).as_deref(),
        resolved.currency.as_deref(),
    );
    if line2.is_empty() {
        vec![line1]
    } else {
        vec![line1, line2]
    }
}

/// 条目的旧值是否仍可作为展示依据（keep-last-good 门控，菜单行/圆环/红点
/// 三方共用同一谓词）：确定性失败立即透出错误、瞬时失败超窗后旧值被否定，
/// 两种状态都不得再驱动任何展示结论。
pub(crate) fn state_is_displayable(st: &EntryState, now: u64) -> bool {
    match st.error.as_ref().map(|e| e.kind.as_str()) {
        Some("deterministic") => false,
        Some("transient") => st
            .at
            .is_some_and(|at| now.saturating_sub(at) <= KEEP_LAST_GOOD_MS),
        _ => true,
    }
}

/// 是否有条目低于低余额阈值（圆环右上角红点的依据；T-21 剩余口径：
/// 任一窗口剩余 ≤ 阈值即告警）。
///
/// 门控与圆环/菜单行一致（`state_is_displayable`）：确定性失败或超窗瞬时
/// 失败的条目，其旧值不再作为告警依据。
pub fn any_alert(
    cfg: &AppConfig,
    results: &HashMap<String, EntryState>,
    settings: &Settings,
    now: u64,
) -> bool {
    cfg.providers
        .iter()
        .filter(|p| p.enabled)
        .filter_map(|p| results.get(&p.id))
        .filter(|st| state_is_displayable(st, now))
        .filter_map(|st| st.data.as_ref())
        .any(|data| {
            data.iter().filter(|d| d.is_valid != Some(false)).any(|d| {
                quota_core::remaining_percent(d)
                    .is_some_and(|p| p <= f64::from(settings.low_balance_remaining_percent))
            })
        })
}

// ---- Tauri 交互 -----------------------------------------------------------

/// Windows 图标像素尺寸取托盘所在屏幕的缩放；不能用主窗口屏幕，二者可能不同。
/// 图标矩形是含交互留白的区域，仅用来定位屏幕，不把矩形宽度当图标宽度。
fn icon_size(app: &AppHandle) -> u32 {
    #[cfg(windows)]
    {
        let monitor = app
            .tray_by_id(TRAY_ID)
            .and_then(|tray| tray.rect().ok().flatten())
            .and_then(|rect| {
                let pos = rect.position.to_physical::<f64>(1.0);
                let size = rect.size.to_physical::<f64>(1.0);
                app.monitor_from_point(pos.x + size.width / 2.0, pos.y + size.height / 2.0)
                    .ok()
                    .flatten()
            })
            .or_else(|| app.primary_monitor().ok().flatten());
        ring::icon_size_for_scale(monitor.map(|m| m.scale_factor()).unwrap_or(1.0))
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        ring::ICON_SIZE
    }
}

/// 创建托盘（setup 阶段调用一次）。
///
/// 首次启动配置文件不存在是正常路径（load 返回空配置，非 Err）；
/// 真正读盘失败时给诚实提示菜单而非空菜单。
pub fn create(app: &AppHandle, state: &AppState) -> tauri::Result<()> {
    let update_version = state
        .update_ctl
        .read()
        .unwrap()
        .info
        .as_ref()
        .map(|i| i.version.clone());
    let snapshot = snapshot_views(state);
    let menu = match &snapshot {
        Some((cfg, results, settings)) => menu_data(
            &state.catalog_effective().catalog,
            cfg,
            results,
            settings,
            Lang::parse(&settings.language),
            update_version.as_deref(),
            now_ms(),
        ),
        None => MenuData::empty(Lang::parse(&state.settings.read().unwrap().language)),
    };
    // 首屏图标：无数据时为灰空环（快照数据由后续 rebuild 反映）
    let dark = *state.resolved_theme.read().unwrap();
    let size = icon_size(app);
    let icon = match snapshot {
        Some((cfg, results, settings)) => {
            let alert = any_alert(&cfg, &results, &settings, now_ms());
            ring::icon_image(&cfg, &results, &settings, dark, alert, size)
        }
        None => ring::icon_image(
            &AppConfig::default(),
            &HashMap::new(),
            &Settings::default(),
            dark,
            false,
            size,
        ),
    };
    let builder = tauri::tray::TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip("QuotaTray")
        .show_menu_on_left_click(false);
    #[cfg(windows)]
    crate::tray_menu::install(app, menu);
    #[cfg(not(windows))]
    let builder = builder
        .menu(&native_menu(app, &menu)?)
        .on_menu_event(|app, event| handle_menu_event(app, event.id.as_ref()));
    builder
        .on_tray_icon_event(|tray, event| handle_tray_event(tray.app_handle(), &event))
        .build(app)?;
    Ok(())
}

/// 重建托盘菜单与图标（每次查询/配置/设置变更后调用）。
///
/// 重建失败不打断业务（托盘停留旧状态），但记录日志便于排查；
/// 配置读盘失败同样保留旧菜单（读盘失败 ≠ 无供应商，清空会误导）。
pub fn rebuild(app: &AppHandle, state: &AppState) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    let Some((cfg, results, settings)) = snapshot_views(state) else {
        eprintln!("配置读取失败，托盘保留既有菜单");
        return;
    };
    let lang = Lang::parse(&settings.language);
    let update_version = state
        .update_ctl
        .read()
        .unwrap()
        .info
        .as_ref()
        .map(|i| i.version.clone());
    let menu = menu_data(
        &state.catalog_effective().catalog,
        &cfg,
        &results,
        &settings,
        lang,
        update_version.as_deref(),
        now_ms(),
    );
    #[cfg(windows)]
    crate::tray_menu::update(app, menu);
    #[cfg(not(windows))]
    if let Err(e) = native_menu(app, &menu).and_then(|m| tray.set_menu(Some(m))) {
        eprintln!("托盘菜单应用失败：{e}");
    }
    let dark = *state.resolved_theme.read().unwrap();
    let alert = any_alert(&cfg, &results, &settings, now_ms());
    let icon = ring::icon_image(&cfg, &results, &settings, dark, alert, icon_size(app));
    if let Err(e) = tray.set_icon(Some(icon)) {
        eprintln!("托盘图标切换失败：{e}");
    }
}

/// 读当前 config / results / settings（重建托盘的一致性视图）。
///
/// 配置读盘失败返回 None——调用方应保留既有菜单而非构建空菜单
/// （读盘失败 ≠ 无供应商，清空会误导用户）。
fn snapshot_views(state: &AppState) -> Option<(AppConfig, HashMap<String, EntryState>, Settings)> {
    let cfg = state.load_config().ok()?;
    let results = AppState::matching_results(&cfg, &state.results.read().unwrap())
        .map(|(id, sample)| (id.clone(), sample.clone()))
        .collect();
    let settings = state.settings.read().unwrap().clone();
    Some((cfg, results, settings))
}

fn pricing_currency_hint<'a>(
    entry: &'a ProviderEntry,
    state: Option<&'a EntryState>,
) -> Option<&'a str> {
    state
        .and_then(|value| value.data.as_ref())
        .and_then(|data| data.first())
        .and_then(|data| data.unit.as_deref())
        .or_else(|| {
            entry
                .pricing
                .as_ref()
                .and_then(|pricing| pricing.currency.as_deref())
        })
}

/// 全部启用条目的峰谷判定快照（id → 峰/谷）。
/// 仅收录 resolve 出生效峰谷配置的条目——禁用或无峰谷配置的条目
/// 无标签可翻转，不参与 [`rebuild_on_peak_flip`] 的缓存比对。
fn peak_map(
    catalog: &quota_core::Catalog,
    cfg: &AppConfig,
    results: &HashMap<String, EntryState>,
    now: u64,
) -> HashMap<String, PeakKind> {
    cfg.providers
        .iter()
        .filter(|entry| entry.enabled)
        .filter_map(|entry| {
            let currency_hint = pricing_currency_hint(entry, results.get(&entry.id));
            pricing::resolve_in_catalog(entry, &cfg.custom_models, currency_hint, catalog)
                .map(|resolved| (entry.id.clone(), resolved.kind(now)))
        })
        .collect()
}

/// 每分钟调度调用：任一启用条目的峰谷状态与上次检测不一致（含首次）→
/// 重建托盘并向全部 WebView 广播 [`PEAK_FLIP_EVENT`]（payload = 后端
/// epoch 毫秒）。前端常驻面板/卡片以事件为锚点重算峰谷标签——与托盘
/// 菜单同 tick 同源，修复悬停面板标签停留在上次渲染判定的问题（#15）；
/// 读盘失败静默保留缓存（下次再比）。
pub fn rebuild_on_peak_flip(app: &AppHandle, state: &AppState) {
    let Some((cfg, results, _settings)) = snapshot_views(state) else {
        return;
    };
    let now = now_ms();
    let current = peak_map(&state.catalog_effective().catalog, &cfg, &results, now);
    let mut last = state.last_peak.write().unwrap();
    if *last == current {
        return;
    }
    *last = current;
    drop(last);
    // 广播失败不打断托盘重建（窗口退出途中无监听者是正常态）
    let _ = app.emit(PEAK_FLIP_EVENT, now);
    rebuild(app, state);
}

/// 仅包含菜单可见信息和命令标识，不把配置或原始查询结果传给 WebView。
#[derive(Clone, serde::Serialize)]
pub(crate) struct MenuData {
    lines: Vec<String>,
    #[cfg(windows)]
    details: &'static str,
    update: Option<String>,
    refresh: &'static str,
    source: &'static str,
    show: &'static str,
    quit: &'static str,
    sources: Vec<Source>,
}

#[derive(Clone, serde::Serialize)]
struct Source {
    id: String,
    label: String,
    selected: bool,
    effective: bool,
}

impl MenuData {
    fn empty(lang: Lang) -> Self {
        let t = lang.texts();
        Self {
            lines: vec![t.config_error.to_owned()],
            #[cfg(windows)]
            details: match lang {
                Lang::Zh => "全部读数",
                Lang::En => "All readings",
            },
            update: None,
            refresh: t.refresh_now,
            source: t.icon_source,
            show: t.open_main,
            quit: t.quit,
            sources: Vec::new(),
        }
    }

    #[cfg(windows)]
    pub(crate) fn allows(&self, id: &str) -> bool {
        matches!(id, "show" | "quit")
            || (!self.sources.is_empty() && id == "refresh")
            || self.sources.iter().any(|s| s.id == id)
    }
}

fn menu_data(
    catalog: &quota_core::Catalog,
    cfg: &AppConfig,
    results: &HashMap<String, EntryState>,
    settings: &Settings,
    lang: Lang,
    version: Option<&str>,
    now: u64,
) -> MenuData {
    let t = lang.texts();
    let mut menu = MenuData::empty(lang);
    let current = ring::icon_entry(cfg, settings);
    menu.lines = if let Some(entry) = current {
        let state = results.get(&entry.id);
        let mut lines = match state {
            Some(st) => entry_lines(
                &entry.name,
                st,
                settings.low_balance_remaining_percent,
                now,
                lang,
                entry.primary_metric,
                &entry.kind,
            ),
            None => vec![format!("{} · {}", entry.name, t.no_data)],
        };
        #[cfg(windows)]
        if let Some(st) = state
            && let Some(data) = &st.data
            && state_is_displayable(st, now)
            && !data.is_empty()
            && lines.len() == data.len()
        {
            if let Some(index) = ring::display_window_index(
                data,
                &st.tray_window_ids,
                entry.primary_metric,
                entry.tray_window.as_deref(),
            ) {
                lines[..=index].rotate_right(1);
            } else if entry
                .tray_window
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty())
            {
                lines.insert(0, format!("{} · {}", entry.name, t.no_data));
            }
        }
        lines.extend(pricing_lines_with(
            catalog,
            entry,
            &cfg.custom_models,
            pricing_currency_hint(entry, state),
            now,
            lang,
        ));
        lines
    } else {
        vec![t.no_enabled_providers.to_owned()]
    };
    menu.update = version.map(|v| lang.update_available(v));
    // 已保存项失效时回到自动；当前实际供数的账户与选中的模式分别标记。
    let effective = current.map(|e| e.id.as_str());
    let pinned = settings
        .tray_icon_entry_id
        .as_deref()
        .filter(|id| Some(*id) == effective);
    menu.sources.push(Source {
        id: ICON_SRC_AUTO_ID.into(),
        label: t.icon_source_auto.into(),
        selected: pinned.is_none(),
        effective: false,
    });
    for entry in cfg.providers.iter().filter(|p| p.enabled) {
        menu.sources.push(Source {
            id: format!("{ICON_SRC_ENTRY_PREFIX}{}", entry.id),
            label: entry.name.clone(),
            selected: pinned == Some(entry.id.as_str()),
            effective: effective == Some(entry.id.as_str()),
        });
    }
    menu
}

// Linux / macOS 仍使用系统菜单。Windows 即使只挂一个空菜单也会激活隐藏窗口。
#[cfg(not(windows))]
fn native_menu(app: &AppHandle, data: &MenuData) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::new(app)?;
    for (i, line) in data.lines.iter().enumerate() {
        menu.append(&MenuItem::with_id(
            app,
            format!("info-{i}"),
            line,
            false,
            None::<&str>,
        )?)?;
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    if let Some(version) = &data.update {
        menu.append(&MenuItem::with_id(
            app,
            "info-update",
            version,
            false,
            None::<&str>,
        )?)?;
        menu.append(&PredefinedMenuItem::separator(app)?)?;
    }
    if !data.sources.is_empty() {
        menu.append(&MenuItem::with_id(
            app,
            "refresh",
            data.refresh,
            true,
            None::<&str>,
        )?)?;
        let submenu = Submenu::with_id(app, "icon-source", data.source, true)?;
        for (i, src) in data.sources.iter().enumerate() {
            if i == 1 {
                submenu.append(&PredefinedMenuItem::separator(app)?)?;
            }
            submenu.append(&CheckMenuItem::with_id(
                app,
                src.id.clone(),
                &src.label,
                true,
                src.selected || src.effective,
                None::<&str>,
            )?)?;
        }
        menu.append(&submenu)?;
    }
    menu.append(&MenuItem::with_id(
        app,
        "show",
        data.show,
        true,
        None::<&str>,
    )?)?;
    menu.append(&MenuItem::with_id(
        app,
        "quit",
        data.quit,
        true,
        None::<&str>,
    )?)?;
    Ok(menu)
}

/// 切换图标数据源：先落盘成功再写回内存并重建托盘（磁盘权威，
/// 与 `commands::save_settings` 同一顺序——落盘失败时内存不动，
/// 磁盘/内存/UI 三方不分裂）。
fn set_icon_entry(app: &AppHandle, id: Option<String>) {
    let state = app.state::<AppState>();
    if let Err(e) = state
        .settings
        .write()
        .unwrap()
        .save_tray_target(&state.paths.settings(), id)
    {
        eprintln!("图标显示设置写入失败：{e}");
        return;
    }
    rebuild(app, &state);
}

pub(crate) fn handle_menu_event(app: &AppHandle, id: &str) {
    match id {
        "refresh" => emit_refresh(app),
        "show" => show_main(app),
        "quit" => {
            if let Some(tray) = app.tray_by_id(TRAY_ID) {
                let _ = tray.set_visible(false);
            }
            crate::main_window::request_app_exit(app);
        }
        _ => {
            if id == ICON_SRC_AUTO_ID {
                set_icon_entry(app, None);
            } else if let Some(entry) = id.strip_prefix(ICON_SRC_ENTRY_PREFIX)
                && !entry.is_empty()
            {
                set_icon_entry(app, Some(entry.to_string()));
            }
        }
    }
}

fn handle_tray_event(app: &AppHandle, event: &TrayIconEvent) {
    match event {
        #[cfg(windows)]
        TrayIconEvent::Click {
            button: MouseButton::Right,
            button_state: MouseButtonState::Up,
            position,
            rect,
            ..
        } => crate::tray_menu::toggle(app, position.cast(), *rect),
        // 左键单击：打开主窗口（Windows 惯例；菜单由右键出）
        TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } => show_main(app),
        // 悬停：仅显示详情浮层。数据新鲜度由后台轮询与面板手动刷新按钮
        // 兜底——悬停是纯显示操作，不触发任何 Provider 查询。
        TrayIconEvent::Enter { rect, .. } => {
            crate::hover_panel::tray_enter(app, *rect);
        }
        TrayIconEvent::Leave { .. } => crate::hover_panel::tray_leave(app),
        // Windows 上游偶发漏发 Leave 后，下一次经过图标只会收到 Move；
        // 本地状态已隐藏/离开时将其作为恢复性 Enter（同样只管浮层）。
        TrayIconEvent::Move { rect, .. } => crate::hover_panel::tray_move(app, *rect),
        _ => {}
    }
}

fn emit_refresh(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::poll_sched::sync_disk(&app, true);
        let _ = app.emit("refresh-now", ());
    });
}

/// 显示并聚焦主窗口（托盘左键 / 单实例回调 / 菜单项共用）。
pub fn show_main(app: &AppHandle) {
    #[cfg(windows)]
    crate::tray_menu::dismiss(app);
    crate::hover_panel::hide(app);
    if let Err(e) = crate::main_window::ensure_main_window(app) {
        log::warn!("打开主窗口失败：{e}");
    }
}

// ---- 契约测试（中英双语参数化） -------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use quota_core::PlanVariant;
    use quota_core::UsageData;

    fn data(remaining: Option<f64>, unit: Option<&str>) -> UsageData {
        UsageData {
            remaining,
            unit: unit.map(String::from),
            ..Default::default()
        }
    }

    fn percent_data(used: Option<f64>) -> UsageData {
        UsageData {
            used,
            unit: Some("%".into()),
            ..Default::default()
        }
    }

    fn ok_state(data: Vec<UsageData>, at: u64) -> EntryState {
        EntryState {
            data: Some(data),
            at: Some(at),
            ..Default::default()
        }
    }

    const NOW: u64 = 1_755_000_000_000;

    /// 双语断言辅助：同一状态在 zh/en 下各自匹配期望行（阈值硬编码 20，
    /// 与新默认同值——剩余口径）。
    fn assert_both(name: &str, st: &EntryState, zh: Vec<&str>, en: Vec<&str>) {
        assert_both_metric(name, st, quota_core::PrimaryMetric::Auto, zh, en);
    }

    /// 双语断言辅助（带主度量偏好，T-24）：同一状态在 zh/en 下各自匹配
    /// 期望行（阈值硬编码 20，与 assert_both 同源）。
    fn assert_both_metric(
        name: &str,
        st: &EntryState,
        metric: quota_core::PrimaryMetric,
        zh: Vec<&str>,
        en: Vec<&str>,
    ) {
        let antigravity = quota_core::ProviderKind::Native {
            provider: "antigravity".into(),
        };
        assert_eq!(
            entry_lines(name, st, 20, NOW, Lang::Zh, metric, &antigravity),
            zh.into_iter().map(String::from).collect::<Vec<_>>()
        );
        assert_eq!(
            entry_lines(name, st, 20, NOW, Lang::En, metric, &antigravity),
            en.into_iter().map(String::from).collect::<Vec<_>>()
        );
    }

    /// 契约：余额型行——`名称 · 剩余 62.97 CNY · 3 分钟前`。
    #[test]
    fn balance_line_shape() {
        let st = ok_state(vec![data(Some(62.97), Some("CNY"))], NOW - 180_000);
        assert_both(
            "DeepSeek",
            &st,
            vec!["DeepSeek · 剩余 62.97 CNY · 3 分钟前"],
            vec!["DeepSeek · Left 62.97 CNY · 3m ago"],
        );
    }

    #[test]
    fn tray_prices_and_peak_map_use_effective_catalog() {
        let mut catalog = quota_core::bundled_catalog().clone();
        let suite = &mut catalog
            .providers
            .iter_mut()
            .find(|p| p.native_id == "deepseek")
            .unwrap()
            .suites[0];
        suite.windows.clear();
        for model in &mut suite.models {
            model.windows = Some(vec![]);
            model.off_peak = Some(quota_core::PriceTier::full(1.0, 2.0, 77.0));
        }
        let e = entry_with(None);
        let lines = pricing_lines_with(&catalog, &e, &Default::default(), None, PEAK_NOW, Lang::Zh);
        assert!(lines.iter().any(|line| line.contains("77")), "{lines:?}");
        let mut cfg = AppConfig::default();
        cfg.providers.push(e);
        let peaks = peak_map(&catalog, &cfg, &HashMap::new(), PEAK_NOW);
        assert_eq!(peaks["p1"], PeakKind::OffPeak);
    }

    // ---- 峰谷信息行（与 core pricing 测试同款时间锚点） ----

    /// 北京时间 2026-08-19（周三）09:30（DeepSeek 高峰内）。
    const PEAK_NOW: u64 = 1_787_103_000_000;
    /// 北京时间 2026-08-19（周三）04:30（夜间空闲）。
    const OFF_NOW: u64 = 1_787_085_000_000;

    #[cfg(windows)]
    #[test]
    fn popup_summary_follows_the_selected_window() {
        let mut entry = entry_with(None);
        entry.tray_window = Some("weekly".into());
        let mut state = ok_state(
            vec![data(Some(17.0), Some("USD")), data(Some(83.0), Some("USD"))],
            NOW,
        );
        state.tray_window_ids = vec!["hour".into(), "weekly".into()];
        let results = HashMap::from([(entry.id.clone(), state)]);
        let cfg = AppConfig {
            providers: vec![entry],
            ..Default::default()
        };
        let menu = menu_data(
            quota_core::bundled_catalog(),
            &cfg,
            &results,
            &Settings::default(),
            Lang::Zh,
            None,
            NOW,
        );
        assert!(menu.lines[0].contains("83"));
        assert!(menu.lines[1].contains("17"));
    }

    #[test]
    fn popup_snapshot_uses_effective_source_but_checks_only_the_saved_mode() {
        let first = entry_with(None);
        let mut disabled = first.clone();
        disabled.id = "disabled".into();
        disabled.enabled = false;
        let mut second = first.clone();
        second.id = "auto".into();
        second.name = "第二个".into();
        let mut cfg = AppConfig::default();
        cfg.providers.extend([first, disabled, second]);
        let mut settings = Settings {
            tray_icon_entry_id: Some("disabled".into()),
            ..Default::default()
        };
        let build = |s: &Settings| {
            menu_data(
                quota_core::bundled_catalog(),
                &cfg,
                &HashMap::new(),
                s,
                Lang::Zh,
                Some("9.0"),
                NOW,
            )
        };
        let menu = build(&settings);
        assert_eq!(menu.sources.len(), 3);
        #[cfg(windows)]
        {
            assert!(menu.allows("refresh"));
            assert!(menu.allows(ICON_SRC_AUTO_ID));
            assert!(!menu.allows("icon-src-e-disabled"));
            assert!(!menu.allows("icon-src-e-unknown"));
            let failed = MenuData::empty(Lang::Zh);
            assert!(!failed.allows("refresh"));
            assert!(failed.allows("show") && failed.allows("quit"));
        }
        assert!(menu.sources[0].selected && menu.sources[1].effective);
        assert_eq!(menu.sources.iter().filter(|s| s.selected).count(), 1);
        assert!(menu.lines[0].contains("DeepSeek"));
        assert!(menu.update.unwrap().contains("9.0"));
        settings.tray_icon_entry_id = Some("auto".into());
        let pinned = build(&settings);
        assert!(pinned.sources[2].selected && pinned.sources[2].effective);
        assert_ne!(pinned.sources[2].id, ICON_SRC_AUTO_ID);
        assert!(pinned.lines[0].contains("第二个"));
    }

    fn entry_with(pricing: Option<quota_core::PricingConfig>) -> ProviderEntry {
        ProviderEntry {
            id: "p1".into(),
            name: "DeepSeek".into(),
            kind: quota_core::ProviderKind::Native {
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

    /// 契约：预置 DeepSeek——峰内两行（类型+模型 / 当前档三价），双语。
    #[test]
    fn pricing_lines_preset_peak() {
        let e = entry_with(None);
        assert_eq!(
            pricing_lines(&e, PEAK_NOW, Lang::Zh),
            vec![
                "⚡ 高峰 · V4.1-Flash",
                "命中 0.04 · 未命中 2 · 输出 8 CNY/Mtok"
            ]
        );
        assert_eq!(
            pricing_lines(&e, PEAK_NOW, Lang::En),
            vec!["⚡ Peak · V4.1-Flash", "Hit 0.04 · Miss 2 · Out 8 CNY/Mtok"]
        );
    }

    /// 契约：谷内显示空闲档价（空闲 = 高峰一半）。
    #[test]
    fn pricing_lines_preset_off_peak() {
        let e = entry_with(None);
        assert_eq!(
            pricing_lines(&e, OFF_NOW, Lang::Zh),
            vec![
                "空闲 · V4.1-Flash",
                "命中 0.02 · 未命中 1 · 输出 4 CNY/Mtok"
            ]
        );
    }

    /// 契约：model 选择切换价格档（预置 pro）。
    #[test]
    fn pricing_lines_model_selection() {
        let e = entry_with(Some(quota_core::PricingConfig {
            model: Some("pro".into()),
            ..Default::default()
        }));
        assert_eq!(
            pricing_lines(&e, PEAK_NOW, Lang::Zh),
            vec!["⚡ 高峰 · V4 Pro", "命中 0.3 · 未命中 9 · 输出 27 CNY/Mtok"]
        );
    }

    #[test]
    fn pricing_lines_follow_currency_and_custom_model_library() {
        let e = entry_with(None);
        assert_eq!(
            pricing_lines_with(
                quota_core::bundled_catalog(),
                &e,
                &Default::default(),
                Some("USD"),
                OFF_NOW,
                Lang::Zh
            ),
            vec![
                "空闲 · V4.1-Flash",
                "命中 0.003 · 未命中 0.15 · 输出 0.6 USD/Mtok"
            ]
        );

        let mut models = std::collections::BTreeMap::new();
        models.insert(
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
        let e = entry_with(Some(quota_core::PricingConfig {
            model: Some("flash".into()),
            ..Default::default()
        }));
        assert_eq!(
            pricing_lines_with(
                quota_core::bundled_catalog(),
                &e,
                &models,
                None,
                PEAK_NOW,
                Lang::Zh
            ),
            vec!["⚡ 高峰 · V4 Flash（自算）", "输出 9.1 CNY/Mtok"]
        );
    }

    #[test]
    fn pricing_currency_hint_prefers_query_unit_then_entry_override() {
        let e = entry_with(Some(quota_core::PricingConfig {
            currency: Some("CNY".into()),
            ..Default::default()
        }));
        let state = ok_state(vec![data(Some(8.0), Some("USD"))], NOW);
        assert_eq!(pricing_currency_hint(&e, Some(&state)), Some("USD"));
        assert_eq!(pricing_currency_hint(&e, None), Some("CNY"));
    }

    #[test]
    fn pricing_lines_describe_subscription_plan() {
        let mut e = entry_with(Some(quota_core::PricingConfig {
            model: Some("coding-plan".into()),
            ..Default::default()
        }));
        e.kind = quota_core::ProviderKind::Native {
            provider: "zhipu".into(),
        };
        let wed_1500_bj = 1_787_122_800_000;
        assert_eq!(
            pricing_lines_with(
                quota_core::bundled_catalog(),
                &e,
                &Default::default(),
                Some("%"),
                wed_1500_bj,
                Lang::Zh,
            ),
            vec!["⚡ 高峰 · GLM Coding Plan（订阅积分）", "订阅积分制"]
        );
    }

    /// 契约：无峰谷配置的条目不追加任何行。
    #[test]
    fn pricing_lines_absent_without_config() {
        let mut e = entry_with(None);
        e.kind = quota_core::ProviderKind::Native {
            provider: "siliconflow".into(),
        };
        assert_eq!(pricing_lines(&e, PEAK_NOW, Lang::Zh), Vec::<String>::new());
        assert_eq!(pricing_lines(&e, PEAK_NOW, Lang::En), Vec::<String>::new());
    }

    /// 契约：翻转检测的判定快照 peak_map 只收「启用且 resolve 出生效峰谷
    /// 配置」的条目（id → 峰/谷）——禁用或无峰谷配置的条目不参与，
    /// 锚点时刻跨过翻转边界时判定随之时变（rebuild_on_peak_flip 与
    /// last_peak 缓存比对的数据源）。
    #[test]
    fn peak_map_tracks_enabled_priced_entries_only() {
        let mut plain = entry_with(None);
        plain.id = "p2".into();
        plain.kind = quota_core::ProviderKind::Native {
            provider: "siliconflow".into(),
        };
        let mut disabled = entry_with(None);
        disabled.id = "p3".into();
        disabled.enabled = false;
        let cfg = AppConfig {
            providers: vec![entry_with(None), plain, disabled],
            ..Default::default()
        };

        let map = peak_map(
            quota_core::bundled_catalog(),
            &cfg,
            &HashMap::new(),
            PEAK_NOW,
        );
        assert_eq!(map.len(), 1, "只有带峰谷配置的启用条目参与（p1）：{map:?}");
        assert_eq!(map.get("p1"), Some(&PeakKind::Peak));

        // 同一条目跨过翻转边界 → 判定翻转（调用方据比对结果广播+重建）
        let map_off = peak_map(
            quota_core::bundled_catalog(),
            &cfg,
            &HashMap::new(),
            OFF_NOW,
        );
        assert_eq!(map_off.get("p1"), Some(&PeakKind::OffPeak));

        // 条目清空 → 空 map（条目增删触发一次比对差异，无害）
        let empty = AppConfig {
            providers: vec![],
            ..Default::default()
        };
        assert!(
            peak_map(
                quota_core::bundled_catalog(),
                &empty,
                &HashMap::new(),
                PEAK_NOW
            )
            .is_empty()
        );
    }

    /// 契约：当前档价格全缺时只显示类型行；部分缺价跳过该字段。
    #[test]
    fn pricing_lines_partial_tier() {
        let e = entry_with(Some(quota_core::PricingConfig {
            model: Some("pro".into()),
            peak: Some(quota_core::PriceTier {
                cache_hit_input: Some(0.3),
                ..Default::default()
            }),
            ..Default::default()
        }));
        // 峰内且自定义 peak 只给命中价 → 只显示命中；谷价回退预置 pro 全档
        assert_eq!(
            pricing_lines(&e, PEAK_NOW, Lang::Zh),
            vec!["⚡ 高峰 · V4 Pro", "命中 0.3 CNY/Mtok"]
        );
        assert_eq!(
            pricing_lines(&e, OFF_NOW, Lang::Zh),
            vec![
                "空闲 · V4 Pro",
                "命中 0.15 · 未命中 4.5 · 输出 13.5 CNY/Mtok"
            ]
        );
    }

    /// 契约：百分比型行（T-21 剩余口径）——unit="%" 时按 `100−used`
    /// 展示剩余百分比（core remaining_percent）。
    #[test]
    fn percent_line_shape() {
        let st = ok_state(vec![percent_data(Some(42.0))], NOW - 180_000);
        assert_both(
            "GLM",
            &st,
            vec!["GLM · 剩余 58% · 3 分钟前"],
            vec!["GLM · Left 58% · 3m ago"],
        );
        // 金额窗口（used/total 可换算，非 %）同样走剩余百分比换算
        let amount = UsageData {
            used: Some(30.0),
            total: Some(200.0),
            ..Default::default()
        };
        let st = ok_state(vec![amount], NOW - 180_000);
        assert_both(
            "GLM",
            &st,
            vec!["GLM · 剩余 85% · 3 分钟前"],
            vec!["GLM · Left 85% · 3m ago"],
        );
    }

    /// 契约：主度量偏好分档（T-24）——amount 档金额行优先（即使可算
    /// 百分比），auto/percent 维持推断基线（百分比优先）；指定度量算不出
    /// 时静默回退另一度量（与前端 display.ts dataSummary 成对）。
    #[test]
    fn primary_metric_preference_branching() {
        use quota_core::PrimaryMetric;
        // 两者皆可的形态：used/total 可换算百分比 + remaining 有值
        let both = UsageData {
            used: Some(30.0),
            total: Some(200.0),
            remaining: Some(62.97),
            unit: Some("CNY".into()),
            ..Default::default()
        };
        let st = ok_state(vec![both], NOW);
        assert_both_metric(
            "X",
            &st,
            PrimaryMetric::Auto,
            vec!["X · 剩余 85% · 刚刚"],
            vec!["X · Left 85% · just now"],
        );
        assert_both_metric(
            "X",
            &st,
            PrimaryMetric::Percent,
            vec!["X · 剩余 85% · 刚刚"],
            vec!["X · Left 85% · just now"],
        );
        assert_both_metric(
            "X",
            &st,
            PrimaryMetric::Amount,
            vec!["X · 剩余 62.97 CNY · 刚刚"],
            vec!["X · Left 62.97 CNY · just now"],
        );

        // 回退：amount 档无 remaining → 剩余百分比
        let st = ok_state(vec![percent_data(Some(42.0))], NOW);
        assert_both_metric(
            "X",
            &st,
            PrimaryMetric::Amount,
            vec!["X · 剩余 58% · 刚刚"],
            vec!["X · Left 58% · just now"],
        );
        // 回退：percent 档算不出百分比 → 剩余金额
        let st = ok_state(vec![data(Some(62.97), Some("CNY"))], NOW);
        assert_both_metric(
            "X",
            &st,
            PrimaryMetric::Percent,
            vec!["X · 剩余 62.97 CNY · 刚刚"],
            vec!["X · Left 62.97 CNY · just now"],
        );
    }

    /// 契约：amount 档混合窗口逐窗口回退——金额窗口（有 remaining）用
    /// 金额行，纯百分比窗口静默回退百分比行；金额单位为空串时不带单位。
    #[test]
    fn amount_preference_per_window_fallback() {
        use quota_core::PrimaryMetric;
        let mcp = UsageData {
            plan_name: Some("mcp".into()),
            used: Some(30.0),
            total: Some(200.0),
            remaining: Some(62.97),
            unit: Some("CNY".into()),
            ..Default::default()
        };
        let five_hour = UsageData {
            plan_name: Some("five_hour".into()),
            used: Some(42.0),
            unit: Some("%".into()),
            ..Default::default()
        };
        let st = ok_state(vec![mcp, five_hour], NOW);
        assert_both_metric(
            "GLM",
            &st,
            PrimaryMetric::Amount,
            vec![
                "GLM · mcp 剩余 62.97 CNY · 刚刚",
                "GLM · five_hour 剩余 58% · 刚刚",
            ],
            vec![
                "GLM · mcp Left 62.97 CNY · just now",
                "GLM · five_hour Left 58% · just now",
            ],
        );
        // 金额单位缺失/空串：金额行不带单位后缀（现状分支语义保持）
        let no_unit = UsageData {
            plan_name: None,
            remaining: Some(5.0),
            ..Default::default()
        };
        let st = ok_state(vec![no_unit], NOW);
        assert_both_metric(
            "X",
            &st,
            PrimaryMetric::Amount,
            vec!["X · 剩余 5.00 · 刚刚"],
            vec!["X · Left 5.00 · just now"],
        );
    }

    /// 契约：多窗口一窗口一行，窗口名取 planName，缺省回退「窗口N」
    /// （百分比行剩余口径）。
    #[test]
    fn multi_window_lines() {
        let d1 = UsageData {
            plan_name: Some("five_hour".into()),
            used: Some(42.0),
            unit: Some("%".into()),
            ..Default::default()
        };
        let d2 = UsageData {
            plan_name: None,
            used: Some(10.0),
            unit: Some("%".into()),
            ..Default::default()
        };
        let st = ok_state(vec![d1, d2], NOW - 300_000);
        assert_both(
            "GLM",
            &st,
            vec![
                "GLM · five_hour 剩余 58% · 5 分钟前",
                "GLM · 窗口2 剩余 90% · 5 分钟前",
            ],
            vec![
                "GLM · five_hour Left 58% · 5m ago",
                "GLM · Window 2 Left 90% · 5m ago",
            ],
        );
    }

    /// 契约：瞬时失败 + 旧值 → 旧值行尾附加 ⟳（keep-last-good）。
    #[test]
    fn transient_error_keeps_last_good() {
        let st = EntryState {
            data: Some(vec![data(Some(88.0), Some("CNY"))]),
            at: Some(NOW - 120_000),
            error: Some(crate::state::ErrorInfo {
                kind: "transient".into(),
                message: "timeout".into(),
                detail: None,
            }),
            ..Default::default()
        };
        assert_both(
            "X",
            &st,
            vec!["X · 剩余 88.00 CNY · 2 分钟前 · ⟳ 暂不可达"],
            vec!["X · Left 88.00 CNY · 2m ago · ⟳ Unreachable"],
        );
    }

    /// 契约：瞬时失败超过 keep-last-good 窗口（10 分钟）→ 旧值不再展示，
    /// 按网络波动态显示（GUI-spec §3 的窗口语义）；恰 10 分钟仍在窗口内
    /// （Rust `>` 与前端 `<=` 的边界对称由本断言锁定）。
    #[test]
    fn transient_error_beyond_window_drops_stale_data() {
        let in_window = NOW - 9 * 60 * 1000;
        let exactly = NOW - 600_000; // 恰 10 分钟：窗口内
        let beyond = NOW - 11 * 60 * 1000;
        let st = |at: u64| EntryState {
            data: Some(vec![data(Some(88.0), Some("CNY"))]),
            at: Some(at),
            error: Some(crate::state::ErrorInfo {
                kind: "transient".into(),
                message: "timeout".into(),
                detail: None,
            }),
            ..Default::default()
        };
        assert_both(
            "X",
            &st(in_window),
            vec!["X · 剩余 88.00 CNY · 9 分钟前 · ⟳ 暂不可达"],
            vec!["X · Left 88.00 CNY · 9m ago · ⟳ Unreachable"],
        );
        assert_both(
            "X",
            &st(exactly),
            vec!["X · 剩余 88.00 CNY · 10 分钟前 · ⟳ 暂不可达"],
            vec!["X · Left 88.00 CNY · 10m ago · ⟳ Unreachable"],
        );
        assert_both(
            "X",
            &st(beyond),
            vec!["X · ⟳ 网络波动"],
            vec!["X · ⟳ Network issue"],
        );
    }

    /// 契约：原生菜单不承载排错文案，避免按错误长度扩宽。
    #[test]
    fn native_menu_summarizes_long_error_without_using_its_message() {
        let st = EntryState {
            error: Some(crate::state::ErrorInfo {
                kind: "deterministic".into(),
                message: "检测到 Antigravity 正在运行，但无法直连本地服务。".repeat(10),
                detail: Some("详细排错说明".repeat(10)),
            }),
            ..Default::default()
        };
        assert_both(
            "AGY",
            &st,
            vec!["AGY · ⚠ 查询失败"],
            vec!["AGY · ⚠ Query failed"],
        );
    }

    /// 契约：瞬时失败无旧值 → ⟳ 网络波动；确定性失败 → ⚠ 立即透出（覆盖旧值）。
    #[test]
    fn error_without_data_and_deterministic() {
        let transient = EntryState {
            error: Some(crate::state::ErrorInfo {
                kind: "transient".into(),
                message: "网络中断".into(),
                detail: None,
            }),
            ..Default::default()
        };
        assert_both(
            "X",
            &transient,
            vec!["X · ⟳ 网络波动"],
            vec!["X · ⟳ Network issue"],
        );

        let deterministic = EntryState {
            data: Some(vec![data(Some(5.0), Some("CNY"))]),
            at: Some(NOW),
            error: Some(crate::state::ErrorInfo {
                kind: "deterministic".into(),
                message: "HTTP 401: Unauthorized".into(),
                detail: None,
            }),
            ..Default::default()
        };
        assert_both(
            "X",
            &deterministic,
            vec!["X · ⚠ 查询失败"],
            vec!["X · ⚠ Query failed"],
        );
    }

    /// 契约：is_valid=false → 失效行（额度告警不触发）。
    #[test]
    fn invalid_credentials_line() {
        let d = UsageData {
            is_valid: Some(false),
            invalid_message: Some("凭据已过期，请在主窗口重新设置。".repeat(10)),
            ..Default::default()
        };
        let st = ok_state(vec![d], NOW);
        assert_both("X", &st, vec!["X · ⚠ 已失效"], vec!["X · ⚠ Invalid"]);
    }

    /// 契约：剩余百分比 ≤ 阈值的行首加 ⚠（T-21 方向翻转；恰等于阈值
    /// 触发）。
    #[test]
    fn threshold_adds_warning_prefix() {
        // used 80 → 剩余 20 = 阈值 20：恰达阈值触发
        let st = ok_state(vec![percent_data(Some(80.0))], NOW);
        assert_both(
            "X",
            &st,
            vec!["⚠ X · 剩余 20% · 刚刚"],
            vec!["⚠ X · Left 20% · just now"],
        );
        // used 79 → 剩余 21 > 20：不触发
        let below = ok_state(vec![percent_data(Some(79.0))], NOW);
        assert_both(
            "X",
            &below,
            vec!["X · 剩余 21% · 刚刚"],
            vec!["X · Left 21% · just now"],
        );
    }

    /// 契约：相对时间分档（双语委托 i18n，此处锁端到端形状）。
    #[test]
    fn relative_time_buckets() {
        assert_eq!(relative_time(NOW - 5_000, NOW, Lang::Zh), "刚刚");
        assert_eq!(relative_time(NOW - 30_000, NOW, Lang::Zh), "30 秒前");
        assert_eq!(relative_time(NOW - 180_000, NOW, Lang::Zh), "3 分钟前");
        assert_eq!(relative_time(NOW - 7_200_000, NOW, Lang::Zh), "2 小时前");
        assert_eq!(relative_time(NOW - 172_800_000, NOW, Lang::Zh), "2 天前");
        assert_eq!(relative_time(NOW - 5_000, NOW, Lang::En), "just now");
        assert_eq!(relative_time(NOW - 30_000, NOW, Lang::En), "30s ago");
        assert_eq!(relative_time(NOW - 180_000, NOW, Lang::En), "3m ago");
        assert_eq!(relative_time(NOW - 7_200_000, NOW, Lang::En), "2h ago");
        assert_eq!(relative_time(NOW - 172_800_000, NOW, Lang::En), "2d ago");
    }

    /// 契约：any_alert——enabled + 剩余 ≤ 阈值才触发；disabled / 失效
    /// 条目不触发（T-21 剩余口径：used 85 → 剩余 15 ≤ 默认阈值 20）。
    #[test]
    fn any_alert_rules() {
        use quota_core::{ProviderEntry, ProviderKind};
        let entry = |id: &str, enabled: bool| ProviderEntry {
            id: id.into(),
            name: id.into(),
            kind: ProviderKind::Native {
                provider: "deepseek".into(),
            },
            enabled,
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
        let cfg = AppConfig {
            custom_models: Default::default(),
            providers: vec![entry("a", true), entry("b", false)],
        };
        let settings = Settings::default(); // 剩余阈值 20

        let mut results = HashMap::new();
        results.insert("a".into(), ok_state(vec![percent_data(Some(85.0))], NOW));
        results.insert("b".into(), ok_state(vec![percent_data(Some(95.0))], NOW));
        assert!(
            any_alert(&cfg, &results, &settings, NOW),
            "enabled 条目超阈值应告警"
        );

        results.insert("a".into(), ok_state(vec![percent_data(Some(50.0))], NOW));
        assert!(
            !any_alert(&cfg, &results, &settings, NOW),
            "disabled 条目超阈值不告警"
        );

        let invalid = UsageData {
            used: Some(99.0),
            unit: Some("%".into()),
            is_valid: Some(false),
            ..Default::default()
        };
        results.insert("a".into(), ok_state(vec![invalid], NOW));
        assert!(
            !any_alert(&cfg, &results, &settings, NOW),
            "失效条目不触发额度告警"
        );
    }

    /// 契约：any_alert 与菜单行/圆环同一 keep-last-good 门控——
    /// 确定性失败、超窗瞬时失败的旧值不再驱动红点；窗口内瞬时仍触发。
    #[test]
    fn any_alert_respects_keep_last_good_gating() {
        use quota_core::{ProviderEntry, ProviderKind};
        let entry = |id: &str| ProviderEntry {
            id: id.into(),
            name: id.into(),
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
        let cfg = AppConfig {
            custom_models: Default::default(),
            providers: vec![entry("a")],
        };
        let settings = Settings::default(); // 剩余阈值 20

        let over = ok_state(vec![percent_data(Some(85.0))], NOW);
        let mut results = HashMap::new();

        // 确定性失败：错误立即覆盖旧值展示语义，旧值不得再驱动红点
        let mut deterministic = over.clone();
        deterministic.error = Some(crate::state::ErrorInfo {
            kind: "deterministic".into(),
            message: "401".into(),
            detail: None,
        });
        results.insert("a".into(), deterministic);
        assert!(
            !any_alert(&cfg, &results, &settings, NOW),
            "确定性失败条目不应触发红点"
        );

        // 瞬时失败：窗口内（含恰 10 分钟）旧值仍是展示依据 → 红点保留
        let mut transient = over.clone();
        transient.error = Some(crate::state::ErrorInfo {
            kind: "transient".into(),
            message: "timeout".into(),
            detail: None,
        });
        transient.at = Some(NOW - 600_000); // 恰 10 分钟：窗口内
        results.insert("a".into(), transient.clone());
        assert!(
            any_alert(&cfg, &results, &settings, NOW),
            "窗口内瞬时失败的旧值仍应驱动红点"
        );

        // 超窗（>10 分钟）：旧值被否定 → 红点不触发
        let mut stale = transient;
        stale.at = Some(NOW - 601_000);
        results.insert("a".into(), stale);
        assert!(
            !any_alert(&cfg, &results, &settings, NOW),
            "超窗瞬时失败的旧值不应再驱动红点"
        );
    }

    /// 契约：带有模型池信息的单窗数据在托盘行仍保留池/周期，且 `%` 在 Amount 偏好下回退百分比。
    #[test]
    fn pooled_single_window_keeps_label_and_percent_rejects_amount() {
        let pooled = UsageData {
            plan_name: Some("Antigravity（Claude / GPT · week）".into()),
            used: Some(38.0),
            remaining: Some(62.0),
            unit: Some("%".into()),
            extra: Some(serde_json::json!({
                "pool_id": "claude",
                "pool_name": "Claude / GPT",
                "window": "weekly"
            })),
            ..Default::default()
        };
        let st = ok_state(vec![pooled], NOW);
        let script = quota_core::ProviderKind::Script(Box::new(quota_core::script::ScriptConfig {
            code: String::new(),
            allow_insecure: false,
        }));
        assert_eq!(
            entry_lines("脚本", &st, 20, NOW, Lang::Zh, PrimaryMetric::Auto, &script),
            ["脚本 · 剩余 62% · 刚刚"],
            "脚本同名字段不应触发 Antigravity 的单窗口标题"
        );
        assert_both_metric(
            "AGY",
            &st,
            quota_core::PrimaryMetric::Amount,
            vec!["AGY · Antigravity（Claude / GPT · week） 剩余 62% · 刚刚"],
            vec!["AGY · Antigravity（Claude / GPT · week） Left 62% · just now"],
        );

        // 与前端 providerCardView.hasPooledWindowMeta 共守边界样例（#12）：
        // 含任一分池字段但三字段不全、空 pool_id、多余 `·`、缺少 `·` 或半截标题，均不得触发单窗池名拼接
        for (plan, extra) in [
            (
                "Antigravity（自定义未闭合",
                Some(serde_json::json!({ "pool_id": "" })),
            ),
            (
                "Antigravity（Claude · 5h）",
                Some(serde_json::json!({ "pool_id": "claude", "pool_name": "Claude" })),
            ),
            (
                "Antigravity（Claude · 5h）",
                Some(serde_json::json!({ "pool_id": "", "pool_name": "Claude", "window": "5h" })),
            ),
            ("Antigravity（Foo · Bar · 5h）", None),
            ("Antigravity（只一面）", None),
            ("Antigravity（自定义未闭合", None),
            ("Custom（A · 5h）", None),
            // Round 4 #12：两端统一空白定义，纯 U+0085 / U+FEFF 空白同样拒收
            ("Antigravity（\u{0085} · 5h）", None),
            ("Antigravity（Claude · \u{FEFF}）", None),
            (
                "Antigravity（Claude · 5h）",
                Some(
                    serde_json::json!({ "pool_id": "\u{0085}\u{FEFF}", "pool_name": "Claude", "window": "5h" }),
                ),
            ),
            (
                "Antigravity（Claude · 5h）",
                Some(
                    serde_json::json!({ "pool_id": "claude", "pool_name": "\u{FEFF}", "window": "5h" }),
                ),
            ),
        ] {
            let bogus = UsageData {
                plan_name: Some(plan.into()),
                used: Some(30.0),
                unit: Some("%".into()),
                extra,
                ..Default::default()
            };
            let st_bogus = ok_state(vec![bogus], NOW);
            assert_both_metric(
                "Custom",
                &st_bogus,
                quota_core::PrimaryMetric::Auto,
                vec!["Custom · 剩余 70% · 刚刚"],
                vec!["Custom · Left 70% · just now"],
            );
        }
        // 两端对带前后 U+0085/U+FEFF 的合法非空字段同步放行
        let trimmed_valid = UsageData {
            plan_name: Some("Antigravity（\u{FEFF}Argon\u{0085} · 5h）\u{0085}\u{FEFF}".into()),
            used: Some(25.0),
            unit: Some("%".into()),
            ..Default::default()
        };
        let st_trimmed = ok_state(vec![trimmed_valid], NOW);
        assert_both_metric(
            "AGY",
            &st_trimmed,
            quota_core::PrimaryMetric::Auto,
            vec!["AGY · Antigravity（\u{FEFF}Argon\u{0085} · 5h）\u{0085}\u{FEFF} 剩余 75% · 刚刚"],
            vec![
                "AGY · Antigravity（\u{FEFF}Argon\u{0085} · 5h）\u{0085}\u{FEFF} Left 75% · just now",
            ],
        );
        // 合法含 ASCII 内嵌括号的历史规范标题（无 extra）双方仍应识别
        let legacy_valid = UsageData {
            plan_name: Some("Antigravity（Gemini (Argon) · week）".into()),
            used: Some(25.0),
            unit: Some("%".into()),
            ..Default::default()
        };
        let st_legacy = ok_state(vec![legacy_valid], NOW);
        assert_both_metric(
            "AGY",
            &st_legacy,
            quota_core::PrimaryMetric::Auto,
            vec!["AGY · Antigravity（Gemini (Argon) · week） 剩余 75% · 刚刚"],
            vec!["AGY · Antigravity（Gemini (Argon) · week） Left 75% · just now"],
        );

        // 兼容仅填写 remaining + unit:"%" 的模板/脚本产物（即使主度量为 Amount 仍保持 62%）
        let template_cfg: quota_core::TemplateConfig = serde_json::from_str(
            r#"{
                "request": { "url": "https://api.example.com/quota" },
                "extract": { "remaining": "$.left", "unit": { "const": "%" } }
            }"#,
        )
        .unwrap();
        let extracted =
            quota_core::template::simulate(&template_cfg, &serde_json::json!({"left": 62}))
                .unwrap();
        let st_tpl = ok_state(extracted, NOW);
        assert_both_metric(
            "Tpl",
            &st_tpl,
            quota_core::PrimaryMetric::Amount,
            vec!["Tpl · 剩余 62% · 刚刚"],
            vec!["Tpl · Left 62% · just now"],
        );
    }
}
