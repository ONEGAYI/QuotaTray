//! 托盘悬停面板：位置计算、显隐调度与窗口命令。

use std::sync::Mutex;
#[cfg(windows)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::time::Instant;

use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, Rect, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, window::Color,
};

pub const LABEL: &str = "tray-hover";
const PANEL_WIDTH: f64 = 374.0;
const PANEL_HEIGHT: f64 = 520.0;
/// 压缩版高度：垂直空间不足时的紧凑布局（头部 + 双选择器 + 余额圆环
/// + 错误行，前端裁掉状态行/用量列表/峰谷/页脚，见 hoverPanelView）。
const PANEL_HEIGHT_COMPACT: f64 = 260.0;
const PANEL_GAP: i32 = 8;
const HIDE_DELAY_MS: u64 = 250;
const POINTER_WATCH_INTERVAL_MS: u64 = 100;
const COLD_START_DEBOUNCE_MS: u64 = 120;
const DEFAULT_IDLE_DESTROY_DELAY_MS: u64 = 5 * 60 * 1000;

fn parse_idle_destroy_delay(value: Option<&str>) -> Duration {
    Duration::from_millis(
        value
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&ms| ms > 0)
            .unwrap_or(DEFAULT_IDLE_DESTROY_DELAY_MS),
    )
}

fn idle_destroy_delay() -> Duration {
    parse_idle_destroy_delay(std::env::var("QUOTA_HOVER_IDLE_DESTROY_MS").ok().as_deref())
}

#[derive(Default)]
pub struct HoverPanelState {
    life: Mutex<HoverLifecycle>,
    // 显隐、刷新与销毁边沿可取消挂起；普通指针进出不作废挂起任务。
    #[cfg(windows)]
    pub(super) memory_generation: AtomicU64,
}

// 锁只保护状态转移；不带锁调用 Tauri。尤其不能在 WebView2 建窗泵消息时持锁。
fn with_life<T>(app: &AppHandle, f: impl FnOnce(&mut HoverLifecycle) -> T) -> T {
    f(&mut app.state::<HoverPanelState>().life.lock().unwrap())
}

struct Timer {
    generation: u64,
    start: Instant,
    delay: Duration,
}

impl Timer {
    fn new(generation: u64, delay: Duration) -> Self {
        Self {
            generation,
            start: Instant::now(),
            delay,
        }
    }

    async fn wait(self) -> u64 {
        let remaining = self.delay.saturating_sub(self.start.elapsed());
        if !remaining.is_zero() {
            tokio::time::sleep(remaining).await;
        }
        self.generation
    }
}

/// 截止时间从事件到达算起。线程池只等待，状态复核与窗口操作在同一次主线程回调完成。
fn after(app: &AppHandle, timer: Timer, f: impl FnOnce(&AppHandle, u64) + Send + 'static) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let generation = timer.wait().await;
        let handle = app.clone();
        if let Err(e) = app.run_on_main_thread(move || f(&handle, generation)) {
            log::warn!("无法调度悬停面板任务：{e}");
        }
    });
}

#[derive(Clone, Copy)]
struct HoverAnchor {
    tray: PhysicalBox,
    enter_cursor: Option<PhysicalPosition<i32>>,
}

struct ColdRequest {
    anchor: HoverAnchor,
    due: bool,
}

enum EnterAction {
    Debounce(Timer),
    Show,
    Pending,
}

#[derive(Debug, PartialEq, Eq)]
enum HideAction {
    AlreadyHidden,
    Hide,
    HideAndKeepAlive,
}

#[derive(Default)]
struct HoverLifecycle {
    tray_inside: bool,
    panel_inside: bool,
    generation: u64,
    pointer_watch_generation: u64,
    idle_destroy_generation: u64,
    hidden_since: Option<Instant>,
    last_tray_surface: Option<PhysicalBox>,
    #[cfg(windows)]
    window_generation: u64,
    cold: Option<ColdRequest>,
    // 请求可以取消，已经开始的原生 build 不可取消；两者的寿命不同。
    building: bool,
    // destroy 已投递但 Destroyed 尚未到达，旧 label 仍可能查得到。
    destroying: bool,
    // 前端串行全刷 / 单刷未结束；隐藏不能中断剩余 IPC。
    busy: bool,
}

impl HoverLifecycle {
    fn enter(&mut self, anchor: HoverAnchor, window_exists: bool) -> EnterAction {
        self.tray_inside = true;
        self.idle_destroy_generation += 1;
        if let Some(cold) = &mut self.cold {
            cold.anchor.tray = anchor.tray;
            return EnterAction::Pending;
        }
        self.generation += 1;
        if window_exists && !self.building && !self.destroying {
            return EnterAction::Show;
        }
        self.cold = Some(ColdRequest { anchor, due: false });
        EnterAction::Debounce(Timer::new(
            self.generation,
            Duration::from_millis(COLD_START_DEBOUNCE_MS),
        ))
    }

    fn move_needs_recovery(&mut self, tray: PhysicalBox, visible: bool) -> bool {
        if let Some(cold) = &mut self.cold {
            cold.anchor.tray = tray;
            return false;
        }
        !self.tray_inside || !visible
    }

    fn cold_due(&mut self, ticket: u64) {
        if ticket == self.generation
            && let Some(cold) = &mut self.cold
        {
            cold.due = true;
        }
    }

    fn claim_cold(&mut self) -> Option<(u64, HoverAnchor)> {
        let cold = self.cold.as_ref()?;
        if self.building || self.destroying || !self.tray_inside || !cold.due {
            return None;
        }
        self.building = true;
        Some((self.generation, cold.anchor))
    }

    fn cold_still_wanted(
        &mut self,
        ticket: u64,
        surface: PhysicalBox,
        cursor: Option<PhysicalPosition<i32>>,
    ) -> bool {
        if self.generation != ticket || !(self.tray_inside || self.panel_inside) {
            return false;
        }
        // 冷窗在 show 前不可见；迟到的面板 Enter 不能盖过真实光标位置。
        if cursor.is_some_and(|p| !surface.contains(p)) {
            self.hidden();
            return false;
        }
        true
    }

    fn finish_cold(&mut self, ticket: u64) {
        self.building = false;
        if self.generation == ticket {
            self.cold = None;
        }
    }

    fn leave(&mut self) -> u64 {
        self.tray_inside = false;
        self.cold = None;
        self.generation += 1;
        self.generation
    }

    fn hidden(&mut self) {
        self.leave();
        self.panel_inside = false;
        self.pointer_watch_generation += 1;
    }

    fn request_hide(&mut self, visible: bool) -> HideAction {
        self.hidden();
        if !visible {
            HideAction::AlreadyHidden
        } else if self.can_reclaim() {
            HideAction::HideAndKeepAlive
        } else {
            HideAction::Hide
        }
    }

    fn can_reclaim(&self) -> bool {
        !self.busy && !self.destroying
    }

    fn mark_hidden(&mut self) {
        self.hidden_since.get_or_insert_with(Instant::now);
    }

    fn shown(&mut self, tray_surface: PhysicalBox) {
        self.hidden_since = None;
        self.last_tray_surface = Some(tray_surface);
    }

    fn hide_due(
        &self,
        ticket: u64,
        cursor: Option<PhysicalPosition<i32>>,
        panel: Option<PhysicalBox>,
    ) -> bool {
        should_hide(ticket, self.generation, self.tray_inside, self.panel_inside)
            && !cursor.is_some_and(|p| pointer_over_surfaces(p, self.last_tray_surface, panel))
    }

    /// 隐藏中结束刷新才恢复回收，不从刷新结束时重新计时。
    fn set_busy(&mut self, busy: bool, hidden: bool) -> bool {
        if self.destroying {
            return false;
        }
        let was_busy = self.busy;
        self.busy = busy;
        was_busy && self.can_reclaim() && hidden
    }

    #[cfg(windows)]
    fn begin_process_failure(&mut self, generation: u64) -> bool {
        if self.window_generation != generation || self.destroying {
            return false;
        }
        self.busy = false;
        self.closing();
        true
    }

    fn closing(&mut self) {
        if !self.destroying {
            self.destroying = true;
            self.hidden();
            self.idle_destroy_generation += 1;
        }
    }

    fn end_destroy(&mut self) -> Option<u64> {
        self.destroying = false;
        self.cold
            .as_ref()
            .filter(|cold| cold.due)
            .map(|_| self.generation)
    }

    fn panel_pointer(&mut self, inside: bool, visible: bool) -> Option<u64> {
        if !visible || self.destroying {
            return None;
        }
        self.panel_inside = inside;
        if inside {
            self.idle_destroy_generation += 1;
        }
        // 旧面板迟到的指针通知不能取消新一轮托盘冷启动。
        if self.cold.is_some() {
            return None;
        }
        self.generation += 1;
        (!inside).then_some(self.generation)
    }

    fn remaining_hidden(&self, delay: Duration) -> Duration {
        self.hidden_since
            .map_or(delay, |since| delay.saturating_sub(since.elapsed()))
    }

    fn arm_idle(&mut self, delay: Duration) -> Timer {
        self.idle_destroy_generation += 1;
        self.mark_hidden();
        Timer::new(self.idle_destroy_generation, self.remaining_hidden(delay))
    }

    fn can_destroy(&self, ticket: u64, visible: bool) -> bool {
        self.can_reclaim()
            && ticket == self.idle_destroy_generation
            && !self.tray_inside
            && !self.panel_inside
            && !visible
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PhysicalBox {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl PhysicalBox {
    fn contains(self, point: PhysicalPosition<i32>) -> bool {
        point.x >= self.x
            && point.x < self.x + self.width as i32
            && point.y >= self.y
            && point.y < self.y + self.height as i32
    }
}

fn pointer_over_surfaces(
    cursor: PhysicalPosition<i32>,
    tray: Option<PhysicalBox>,
    panel: Option<PhysicalBox>,
) -> bool {
    tray.is_some_and(|surface| surface.contains(cursor))
        || panel.is_some_and(|surface| surface.contains(cursor))
}

fn panel_position(
    tray: PhysicalBox,
    work_area: PhysicalBox,
    panel_width: u32,
    panel_height: u32,
    gap: i32,
) -> PhysicalPosition<i32> {
    #[derive(Clone, Copy)]
    enum Edge {
        Top,
        Right,
        Bottom,
        Left,
    }

    let work_right = work_area.x + work_area.width as i32;
    let work_bottom = work_area.y + work_area.height as i32;
    let tray_right = tray.x + tray.width as i32;
    let tray_bottom = tray.y + tray.height as i32;
    let tray_center_x = tray.x + tray.width as i32 / 2;
    let tray_center_y = tray.y + tray.height as i32 / 2;

    let edge = if tray_bottom <= work_area.y {
        Edge::Top
    } else if tray.y >= work_bottom {
        Edge::Bottom
    } else if tray_right <= work_area.x {
        Edge::Left
    } else if tray.x >= work_right {
        Edge::Right
    } else {
        let candidates = [
            ((tray_center_y - work_area.y).abs(), Edge::Top),
            ((work_right - tray_center_x).abs(), Edge::Right),
            ((work_bottom - tray_center_y).abs(), Edge::Bottom),
            ((tray_center_x - work_area.x).abs(), Edge::Left),
        ];
        candidates
            .into_iter()
            .min_by_key(|(distance, _)| *distance)
            .map(|(_, edge)| edge)
            .unwrap_or(Edge::Bottom)
    };

    let panel_width = panel_width as i32;
    let panel_height = panel_height as i32;
    let clamp_x = |x: i32| {
        let max = (work_right - panel_width).max(work_area.x);
        x.clamp(work_area.x, max)
    };
    let clamp_y = |y: i32| {
        let max = (work_bottom - panel_height).max(work_area.y);
        y.clamp(work_area.y, max)
    };

    let (x, y) = match edge {
        Edge::Top => (clamp_x(tray_center_x - panel_width / 2), work_area.y + gap),
        Edge::Bottom => (
            clamp_x(tray_center_x - panel_width / 2),
            work_bottom - panel_height - gap,
        ),
        Edge::Left => (work_area.x + gap, clamp_y(tray_center_y - panel_height / 2)),
        Edge::Right => (
            work_right - panel_width - gap,
            clamp_y(tray_center_y - panel_height / 2),
        ),
    };
    PhysicalPosition::new(x, y)
}

/// 面板高度决策：垂直可用空间放得下完整版（面板高 + 避让 + gap）用
/// 完整，否则退压缩版；压缩版也放不下仍用压缩（位置由 clamp 兜底，
/// 超小屏场景面板可能贴边或轻微出界，优于完全不可见）。
fn panel_height_logical(available_px: i32, extent_px: i32, scale: f64) -> i32 {
    if f64::from(available_px - extent_px - PANEL_GAP) >= PANEL_HEIGHT * scale {
        PANEL_HEIGHT as i32
    } else {
        PANEL_HEIGHT_COMPACT as i32
    }
}

/// 托盘事件 rect 是否可作为定位锚点。
///
/// 判定依据是布局事实而非 rect 数值本身（Windows 对隐藏托盘 overflow
/// 图元上报的 rect 或是任务栏 chevron、或是 flyout 内图标坐标，版本
/// 间行为不一，都不可依赖）：任务栏图标必然悬停于**工作区之外**
/// （任务栏占用的区域已从工作区扣除），而隐藏托盘 flyout 弹出在
/// **工作区内部**——光标严格落在工作区内即说明悬停的是 flyout 内
/// 图标。恰落在工作区边界按任务栏处理（DPI 取整毛刺落在边界上）。
fn rect_is_trusted(cursor: PhysicalPosition<i32>, work_area: PhysicalBox) -> bool {
    let inside = cursor.x > work_area.x
        && cursor.x < work_area.x + work_area.width as i32
        && cursor.y > work_area.y
        && cursor.y < work_area.y + work_area.height as i32;
    !inside
}

/// rect 不可信（隐藏托盘场景）的兜底定位：面板出现在光标（即 flyout 内
/// 图标）**上方**，水平以光标为中心；光标上方空间不足时回退到下方。
///
/// 垂直避让 `icon_extent`（取自 rect 高度）：光标悬停在图标内任意位置
/// 时，图标顶部最多高出光标一个图标高——面板底边与光标间垂直让开
/// `icon_extent` + gap，保证**图标整体**不被面板遮挡（仅避开光标点时
/// 图标上半截仍会被盖住）。上方放得下面板高 + 避让 + gap 就放上方
/// （y = 光标 − 避让 − 面板高 − gap），否则放下方（y = 光标 + 避让 +
/// gap）；水平垂直均 clamp 进工作区兜底。
fn cursor_anchored_position(
    cursor: PhysicalPosition<i32>,
    work_area: PhysicalBox,
    panel_width: u32,
    panel_height: u32,
    icon_extent: i32,
    gap: i32,
) -> PhysicalPosition<i32> {
    let work_right = work_area.x + work_area.width as i32;
    let work_bottom = work_area.y + work_area.height as i32;
    let panel_width = panel_width as i32;
    let panel_height = panel_height as i32;

    let x = cursor.x - panel_width / 2;
    let y = if cursor.y - work_area.y >= panel_height + icon_extent + gap {
        cursor.y - icon_extent - panel_height - gap
    } else {
        cursor.y + icon_extent + gap
    };
    let max_x = (work_right - panel_width).max(work_area.x);
    let max_y = (work_bottom - panel_height).max(work_area.y);
    PhysicalPosition::new(x.clamp(work_area.x, max_x), y.clamp(work_area.y, max_y))
}

// 只镜像纸色/夜色；WebView 尚未启动时也能按当前明暗建窗，不再维护第二套色卡。
type SurfaceColors = [[u8; 3]; 2];
const PINE: SurfaceColors = [[225, 241, 235], [9, 28, 33]];
const SURFACE_CACHE: &str = "hover-colors.json";

fn surface_colors(root: &std::path::Path) -> SurfaceColors {
    std::fs::read(root.join(SURFACE_CACHE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(PINE)
}

pub(crate) fn cache_surface_colors(root: &std::path::Path, colors: SurfaceColors) {
    if surface_colors(root) == colors {
        return;
    }
    let bytes = serde_json::to_vec(&colors).expect("RGB arrays are serializable");
    if let Err(e) = quota_core::update::write_atomic_bytes(&root.join(SURFACE_CACHE), &bytes) {
        log::warn!("缓存悬停窗底色失败：{e}");
    }
}

fn hover_surface(
    dark: bool,
    mode: &str,
    height_logical: i32,
    colors: SurfaceColors,
) -> (String, Color) {
    let theme = if dark { "dark" } else { "light" };
    let [r, g, b] = colors[usize::from(dark)];
    let mode = if mode == "single" { "single" } else { "multi" };
    let compact = u8::from(height_logical == PANEL_HEIGHT_COMPACT as i32);
    (
        format!("index.html?view=tray-hover&theme={theme}&mode={mode}&compact={compact}"),
        Color(r, g, b, 255),
    )
}

fn create(app: &AppHandle, height_logical: i32) -> tauri::Result<WebviewWindow> {
    let state = app.state::<crate::state::AppState>();
    let dark = *state.resolved_theme.read().unwrap();
    let colors = surface_colors(state.paths.root());
    let (url, background) = hover_surface(
        dark,
        &state.settings.read().unwrap().hover_panel_mode,
        height_logical,
        colors,
    );
    let builder = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App(url.into()))
        .title("QuotaTray")
        .inner_size(PANEL_WIDTH, f64::from(height_logical))
        .background_color(background)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .closable(false)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .shadow(true)
        .focused(false)
        .visible(false);
    let window = crate::window_corners::Surface::Hover.build(builder)?;
    #[cfg(windows)]
    {
        let generation = with_life(app, |life| {
            life.window_generation += 1;
            life.window_generation
        });
        crate::webview_memory::watch_hover_process(&window, generation);
    }
    Ok(window)
}

fn physical_box(rect: Rect) -> PhysicalBox {
    let position = rect.position.to_physical::<i32>(1.0);
    let size = rect.size.to_physical::<u32>(1.0);
    PhysicalBox {
        x: position.x,
        y: position.y,
        width: size.width,
        height: size.height,
    }
}

// 看门狗和延时收起共用命中判定。原生区域查询留在生命周期锁之外。
fn panel_at(window: &WebviewWindow, cursor: PhysicalPosition<i32>) -> Option<PhysicalBox> {
    let position = window.outer_position().ok()?;
    let size = window.outer_size().ok()?;
    let panel = PhysicalBox {
        x: position.x,
        y: position.y,
        width: size.width,
        height: size.height,
    };
    (panel.contains(cursor)
        && crate::window_corners::Surface::Hover.permits_hit(
            window,
            cursor.x - panel.x,
            cursor.y - panel.y,
        ))
    .then_some(panel)
}

/// 隐藏托盘 flyout 场景下，上游可能把托盘 rect 报成任务栏 chevron。
/// rect 若不含当前光标，就以首次 Enter 的光标为中心构造一块宽松的
/// 图标命中区域，供漏发 Leave 时的看门狗判断使用。
fn pointer_watch_tray_surface(
    tray: PhysicalBox,
    cursor: Option<PhysicalPosition<i32>>,
    flyout_hover: bool,
) -> PhysicalBox {
    let Some(cursor) = cursor.filter(|point| flyout_hover && !tray.contains(*point)) else {
        return tray;
    };
    let radius = (tray.height as i32).max(16);
    PhysicalBox {
        x: cursor.x - radius,
        y: cursor.y - radius,
        width: (radius * 2) as u32,
        height: (radius * 2) as u32,
    }
}

fn cursor_position(app: &AppHandle) -> Option<PhysicalPosition<i32>> {
    app.cursor_position()
        .ok()
        .map(|p| PhysicalPosition::new(p.x as i32, p.y as i32))
}

struct PanelLayout {
    height_logical: i32,
    position: Option<PhysicalPosition<i32>>,
    tray_surface: PhysicalBox,
}

impl HoverAnchor {
    fn monitor(self, app: &AppHandle) -> Option<(PhysicalBox, f64)> {
        let (x, y) = self
            .enter_cursor
            .map(|p| (f64::from(p.x), f64::from(p.y)))
            .unwrap_or_else(|| {
                (
                    f64::from(self.tray.x) + f64::from(self.tray.width) / 2.0,
                    f64::from(self.tray.y) + f64::from(self.tray.height) / 2.0,
                )
            });
        let monitor = app
            .monitor_from_point(x, y)
            .ok()
            .flatten()
            .or_else(|| app.primary_monitor().ok().flatten())?;
        let area = monitor.work_area();
        Some((
            PhysicalBox {
                x: area.position.x,
                y: area.position.y,
                width: area.size.width,
                height: area.size.height,
            },
            monitor.scale_factor(),
        ))
    }

    fn layout(
        self,
        monitor: Option<(PhysicalBox, f64)>,
        cursor: Option<PhysicalPosition<i32>>,
    ) -> PanelLayout {
        let tray = self.tray;
        let Some((work, scale)) = monitor else {
            return PanelLayout {
                height_logical: PANEL_HEIGHT as i32,
                position: None,
                tray_surface: tray,
            };
        };
        // 命中区钉在 Enter 时的光标上；若跟着当前光标移动，快速掠过永远命中。
        let flyout_hover = self.enter_cursor.is_some_and(|p| !rect_is_trusted(p, work));
        let tray_surface = pointer_watch_tray_surface(tray, self.enter_cursor, flyout_hover);
        let flyout_cursor = cursor
            .or(self.enter_cursor)
            .filter(|p| !rect_is_trusted(*p, work));
        let icon_extent = (tray.height as i32).max(16);
        let (available, extent) = flyout_cursor.map_or((work.height as i32, 0), |p| {
            (
                (p.y - work.y).max(work.y + work.height as i32 - p.y),
                icon_extent,
            )
        });
        let height_logical = panel_height_logical(available, extent, scale);
        let size = LogicalSize::new(PANEL_WIDTH, f64::from(height_logical)).to_physical(scale);
        let position = match flyout_cursor {
            Some(p) => {
                cursor_anchored_position(p, work, size.width, size.height, icon_extent, PANEL_GAP)
            }
            None => panel_position(tray, work, size.width, size.height, PANEL_GAP),
        };
        PanelLayout {
            height_logical,
            position: Some(position),
            tray_surface,
        }
    }
}

impl PanelLayout {
    fn place(&self, window: &WebviewWindow, reuse: bool) {
        if let Some(position) = self.position {
            let _ = window.set_position(position);
        }
        // 保活窗口换屏/换高度后才需要重设大小，同值 set_size 会引起重绘。
        if reuse
            && let (Ok(scale), Ok(current)) = (window.scale_factor(), window.inner_size())
            && (f64::from(current.height) / scale - f64::from(self.height_logical)).abs() > 0.5
        {
            let _ = window.set_size(LogicalSize::new(
                PANEL_WIDTH,
                f64::from(self.height_logical),
            ));
        }
    }
}

pub fn tray_enter(app: &AppHandle, rect: Rect) {
    #[cfg(windows)]
    if crate::tray_menu::active(app) {
        return;
    }
    let window = app.get_webview_window(LABEL);
    let anchor = HoverAnchor {
        tray: physical_box(rect),
        enter_cursor: cursor_position(app),
    };
    match with_life(app, |life| life.enter(anchor, window.is_some())) {
        EnterAction::Show => {
            if let Some(window) = window {
                let layout = anchor.layout(anchor.monitor(app), anchor.enter_cursor);
                layout.place(&window, true);
                show(app, &window, &layout, true);
            }
        }
        EnterAction::Debounce(timer) => after(app, timer, cold_due),
        EnterAction::Pending => {}
    }
}

fn cold_due(app: &AppHandle, ticket: u64) {
    with_life(app, |life| life.cold_due(ticket));
    // build 可能泵出另一轮 Enter/Leave 甚至已到期的新请求。只有本轮返回后才
    // 认领下一轮；届时先查同一 label，复用已建实例而非重复 build。
    while let Some((ticket, anchor)) = with_life(app, HoverLifecycle::claim_cold) {
        open_cold(app, ticket, anchor);
        with_life(app, |life| life.finish_cold(ticket));
    }
}

fn open_cold(app: &AppHandle, ticket: u64, anchor: HoverAnchor) {
    let cursor = cursor_position(app);
    let layout = anchor.layout(anchor.monitor(app), cursor);
    let existing = app.get_webview_window(LABEL);
    if !with_life(app, |life| {
        life.cold_still_wanted(ticket, layout.tray_surface, cursor)
    }) {
        if existing.is_some() {
            keep_alive(app);
        }
        return;
    }
    let reuse = existing.is_some();
    let window = match existing.map_or_else(|| create(app, layout.height_logical), Ok) {
        Ok(window) => window,
        Err(e) => {
            log::warn!("悬停面板创建失败：{e}");
            return;
        }
    };
    layout.place(&window, reuse);
    let cursor = cursor_position(app);
    if with_life(app, |life| {
        life.cold_still_wanted(ticket, layout.tray_surface, cursor)
    }) {
        show(app, &window, &layout, reuse);
    } else {
        // 窗口仍不可见；不要调用 hide 清掉建窗期间可能到达的新一轮 Enter。
        keep_alive(app);
    }
}

fn show(app: &AppHandle, window: &WebviewWindow, layout: &PanelLayout, reuse: bool) {
    // 冷建窗期间可能泵出了右键请求，最终显示前再检查一次。
    #[cfg(windows)]
    if crate::tray_menu::active(app) {
        keep_alive(app);
        return;
    }
    if reuse {
        crate::webview_memory::on_hover_shown(window);
    }
    if let Err(e) = window.show() {
        log::warn!("悬停面板显示失败：{e}");
        if window.is_visible().unwrap_or(false) {
            hide(app);
        } else {
            // 本次 Enter 已撤销旧回收票据；没有成功显示也要归还这扇窗口。
            with_life(app, HoverLifecycle::hidden);
            keep_alive(app);
        }
        return;
    }
    with_life(app, |life| life.shown(layout.tray_surface));
    // 每次唤起都通知前端重置为列表视图（规格 #151：不记忆上次账户）。
    let _ = window.emit("hover-panel-shown", ());
    raise_to_topmost(window);
    start_pointer_watch(app, layout.tray_surface);
}

/// show 后重插 topmost 组顶，避免 Explorer 的隐藏托盘 flyout 遮挡面板。
/// SWP_NOACTIVATE 防止抢走 flyout 前台使其收起。
#[cfg(windows)]
fn raise_to_topmost(window: &tauri::WebviewWindow) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    };
    if let Ok(hwnd) = window.hwnd() {
        unsafe {
            SetWindowPos(
                hwnd.0,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

#[cfg(not(windows))]
fn raise_to_topmost(_window: &tauri::WebviewWindow) {}

/// `tray-icon` 0.24.2 的 Windows 实现会在第一次 WM_MOUSEMOVE 时发出
/// Enter，但要等第二次移动才启动 Leave 检测。快速掠过图标时可能永久
/// 漏发 Leave，因此面板显示期间以真实光标位置做低频兜底核对。
fn start_pointer_watch(app: &AppHandle, tray_surface: PhysicalBox) {
    let ticket = with_life(app, |life| {
        life.pointer_watch_generation += 1;
        life.pointer_watch_generation
    });
    watch_pointer(app, ticket, tray_surface, None);
}

fn watch_pointer(
    app: &AppHandle,
    ticket: u64,
    tray_surface: PhysicalBox,
    outside_since: Option<Instant>,
) {
    let timer = Timer::new(ticket, Duration::from_millis(POINTER_WATCH_INTERVAL_MS));
    after(app, timer, move |app, ticket| {
        if !with_life(app, |life| life.pointer_watch_generation == ticket) {
            return;
        }
        let Some(window) = app.get_webview_window(LABEL) else {
            return;
        };
        if !window.is_visible().unwrap_or(false) {
            return;
        }
        let mut outside = None;
        if let Some(cursor) = cursor_position(app) {
            with_life(app, |life| life.tray_inside = tray_surface.contains(cursor));
            if !pointer_over_surfaces(cursor, Some(tray_surface), panel_at(&window, cursor)) {
                let since = outside_since.unwrap_or_else(Instant::now);
                if since.elapsed() >= Duration::from_millis(HIDE_DELAY_MS) {
                    hide(app);
                    return;
                }
                outside = Some(since);
            }
        }
        watch_pointer(app, ticket, tray_surface, outside);
    });
}

/// Move 可补回漏发的 Enter；正在防抖或建窗时只记最新 rect。
pub fn tray_move(app: &AppHandle, rect: Rect) {
    let visible = app
        .get_webview_window(LABEL)
        .is_some_and(|w| w.is_visible().unwrap_or(false));
    if with_life(app, |life| {
        life.move_needs_recovery(physical_box(rect), visible)
    }) {
        tray_enter(app, rect);
    }
}

pub fn tray_leave(app: &AppHandle) {
    let ticket = with_life(app, HoverLifecycle::leave);
    if app.get_webview_window(LABEL).is_some() {
        schedule_hide(app, ticket);
    }
}

fn schedule_hide(app: &AppHandle, ticket: u64) {
    after(
        app,
        Timer::new(ticket, Duration::from_millis(HIDE_DELAY_MS)),
        |app, ticket| {
            let Some(window) = app
                .get_webview_window(LABEL)
                .filter(|w| w.is_visible().unwrap_or(false))
            else {
                return;
            };
            let cursor = cursor_position(app);
            let panel = cursor.and_then(|p| panel_at(&window, p));
            if with_life(app, |life| life.hide_due(ticket, cursor, panel)) {
                hide(app);
            }
        },
    );
}

fn should_hide(scheduled: u64, current: u64, tray_inside: bool, panel_inside: bool) -> bool {
    scheduled == current && !tray_inside && !panel_inside
}

/// 隐藏保活使用两条独立时钟：400 ms 挂起 WebView2，空闲期满才释放窗口。
fn keep_alive(app: &AppHandle) {
    if !with_life(app, |life| life.can_reclaim()) {
        return;
    }
    let timer = with_life(app, |life| life.arm_idle(idle_destroy_delay()));
    if !timer.delay.is_zero() {
        let remaining = with_life(app, |life| {
            life.remaining_hidden(Duration::from_millis(400))
        });
        crate::webview_memory::on_hover_hidden(app.clone(), remaining);
    }
    after(app, timer, |app, ticket| {
        if let Some(window) = app.get_webview_window(LABEL) {
            let visible = window.is_visible().unwrap_or(false);
            if with_life(app, |life| life.can_destroy(ticket, visible)) {
                closing(app);
                if let Err(e) = window.destroy() {
                    log::warn!("悬停面板空闲销毁失败：{e}");
                    end_destroy(app);
                }
            }
        }
    });
}

pub fn hide(app: &AppHandle) {
    let window = app.get_webview_window(LABEL);
    let visible = window
        .as_ref()
        .is_some_and(|w| w.is_visible().unwrap_or(false));
    let action = with_life(app, |life| life.request_hide(visible));
    let Some(window) = window.filter(|_| action != HideAction::AlreadyHidden) else {
        return;
    };
    let _ = window.emit("hover-panel-hidden", ());
    if let Err(e) = window.hide() {
        log::warn!("悬停面板隐藏失败：{e}");
    } else {
        with_life(app, HoverLifecycle::mark_hidden);
        if action == HideAction::HideAndKeepAlive {
            keep_alive(app);
        }
    }
}

#[cfg(windows)]
pub(super) fn process_failed(app: &AppHandle, generation: u64) {
    // 离开 COM 回调再销毁；同 label 重建后，旧渲染器的迟到通知不能销毁新窗。
    after(
        app,
        Timer::new(generation, Duration::ZERO),
        |app, generation| {
            let Some(window) = app.get_webview_window(LABEL) else {
                return;
            };
            if !with_life(app, |life| life.begin_process_failure(generation)) {
                return;
            }
            cancel_pending_suspend(app);
            if let Err(e) = window.destroy() {
                log::warn!("销毁故障悬停面板失败：{e}");
                end_destroy(app);
            }
        },
    );
}

pub(super) fn closing(app: &AppHandle) {
    with_life(app, HoverLifecycle::closing);
    cancel_pending_suspend(app);
}

fn cancel_pending_suspend(_app: &AppHandle) {
    #[cfg(windows)]
    _app.state::<HoverPanelState>()
        .memory_generation
        .fetch_add(1, Ordering::SeqCst);
}

fn end_destroy(app: &AppHandle) {
    if let Some(ticket) = with_life(app, HoverLifecycle::end_destroy) {
        // 退出原生销毁的事件栈后再建窗；离开或更新的代次仍可取消这次认领。
        after(app, Timer::new(ticket, Duration::ZERO), cold_due);
    }
}

pub(super) fn destroyed(app: &AppHandle) {
    with_life(app, |life| {
        life.busy = false;
        life.hidden_since = None;
        life.last_tray_surface = None;
    });
    end_destroy(app);
}

#[tauri::command]
pub fn set_hover_panel_busy(app: AppHandle, busy: bool) {
    let Some(window) = app.get_webview_window(LABEL) else {
        return;
    };
    let hidden = matches!(window.is_visible(), Ok(false));
    let rearm = with_life(&app, |life| life.set_busy(busy, hidden));
    if busy {
        // 忙通知可能晚于隐藏；同时撤销已经投递的 400 ms 挂起任务。
        cancel_pending_suspend(&app);
        if hidden {
            crate::webview_memory::on_hover_busy_hidden(&window);
        }
    } else if rearm {
        keep_alive(&app);
    }
}

#[tauri::command]
pub fn set_hover_panel_pointer_inside(app: AppHandle, inside: bool) {
    let visible = app
        .get_webview_window(LABEL)
        .is_some_and(|w| w.is_visible().unwrap_or(false));
    if let Some(ticket) = with_life(&app, |life| life.panel_pointer(inside, visible)) {
        schedule_hide(&app, ticket);
    }
}

#[tauri::command]
pub fn hide_hover_panel(app: AppHandle) {
    hide(&app);
}

#[tauri::command]
pub async fn open_main_window(app: AppHandle) -> Result<(), String> {
    // 同步 IPC 栈内 run_on_main_thread 会直执并卡死 WebView2 初始化。
    // async 命令在线程池投递，原 IPC 返回消息泵后才创建主窗。
    let handle = app.clone();
    app.run_on_main_thread(move || crate::tray::show_main(&handle))
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn anchor(x: i32) -> HoverAnchor {
        HoverAnchor {
            tray: PhysicalBox {
                x,
                y: 100,
                width: 24,
                height: 24,
            },
            enter_cursor: Some(PhysicalPosition::new(x + 5, 105)),
        }
    }

    fn enter_cold(life: &mut HoverLifecycle, anchor: HoverAnchor) -> Timer {
        let EnterAction::Debounce(timer) = life.enter(anchor, false) else {
            panic!("无窗口的首次 Enter 应只排期，不建窗");
        };
        timer
    }

    #[tokio::test(start_paused = true)]
    async fn cold_moves_keep_original_deadline_and_build_once_with_latest_rect() {
        let mut life = HoverLifecycle::default();
        let first = anchor(100);
        let task = tokio::spawn(enter_cold(&mut life, first).wait());
        for x in [102, 104, 106] {
            tokio::time::advance(Duration::from_millis(39)).await;
            assert!(!life.move_needs_recovery(anchor(x).tray, false));
        }
        tokio::time::advance(Duration::from_millis(2)).await;
        assert!(!task.is_finished(), "119 ms 不得建窗");
        tokio::time::advance(Duration::from_millis(1)).await;
        tokio::task::yield_now().await;
        assert!(task.is_finished(), "Move 不得推迟 120 ms 截止点");
        let ticket = task.await.unwrap();
        life.cold_due(ticket);
        let (generation, latest) = life.claim_cold().unwrap();
        assert_eq!(generation, ticket);
        assert_eq!(latest.tray, anchor(106).tray);
        assert_eq!(latest.enter_cursor, first.enter_cursor);
        life.cold_due(ticket);
        assert!(life.claim_cold().is_none(), "同一建窗不得重入");
        life.finish_cold(ticket);
        assert!(life.claim_cold().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn leave_or_hide_before_debounce_never_creates_a_window() {
        for leave in [true, false] {
            let mut life = HoverLifecycle::default();
            let timer = enter_cold(&mut life, anchor(100));
            tokio::time::advance(Duration::from_millis(119)).await;
            if leave {
                life.leave();
            } else {
                life.hidden();
            }
            life.cold_due(timer.wait().await);
            assert!(life.claim_cold().is_none());
            assert!(life.move_needs_recovery(anchor(100).tray, false));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cold_deadline_checks_real_cursor_including_overflow_flyout() {
        let mut hover = anchor(100);
        let flyout = PhysicalPosition::new(55, 55);
        hover.enter_cursor = Some(flyout);
        let work = PhysicalBox {
            x: 0,
            y: 0,
            width: 150,
            height: 100,
        };
        let surface = hover.layout(Some((work, 1.0)), Some(flyout)).tray_surface;
        for (cursor, expect) in [
            (Some(flyout), true),
            (None, true),
            (Some(PhysicalPosition::new(1, 1)), false),
        ] {
            let mut life = HoverLifecycle::default();
            let ticket = enter_cold(&mut life, hover).wait().await;
            life.cold_due(ticket);
            life.claim_cold().unwrap();
            assert_eq!(life.cold_still_wanted(ticket, surface, cursor), expect);
            assert_eq!(life.tray_inside, expect);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn late_panel_pointer_event_cannot_authorize_a_cold_flyby() {
        let hover = anchor(100);
        let mut life = HoverLifecycle::default();
        let timer = enter_cold(&mut life, hover);
        life.panel_pointer(true, false); // 上一窗口迟到的 IPC，不是本次托盘悬停的凭据
        life.cold_due(timer.wait().await);
        let (ticket, _) = life.claim_cold().unwrap();
        assert!(!life.cold_still_wanted(ticket, hover.tray, Some(PhysicalPosition::new(0, 0))));
        assert!(!life.tray_inside && !life.panel_inside);
    }

    #[tokio::test(start_paused = true)]
    async fn leave_during_build_never_shows_stale_window_or_starts_a_second_builder() {
        let mut life = HoverLifecycle::default();
        let hover = anchor(80);
        let first = enter_cold(&mut life, hover).wait().await;
        life.cold_due(first);
        life.claim_cold().unwrap();
        life.hidden();
        let next = enter_cold(&mut life, hover).wait().await;
        life.cold_due(next);
        assert!(life.claim_cold().is_none(), "上轮还在建窗");
        assert!(!life.cold_still_wanted(first, hover.tray, hover.enter_cursor));
        life.finish_cold(first);
        assert_eq!(life.claim_cold().unwrap().0, next, "不吞掉新一轮悬停");
        // 建窗泵消息期间漏发 Leave，显示前的第二次光标复核也必须拒绝。
        assert!(!life.cold_still_wanted(next, hover.tray, Some(PhysicalPosition::new(0, 0))));
    }

    #[tokio::test(start_paused = true)]
    async fn idle_destroys_only_after_five_hidden_minutes() {
        let mut life = HoverLifecycle::default();
        life.hidden();
        let timer = life.arm_idle(parse_idle_destroy_delay(None));
        let task = tokio::spawn(timer.wait());
        tokio::time::advance(Duration::from_millis(299_999)).await;
        assert!(!task.is_finished());
        tokio::time::advance(Duration::from_millis(1)).await;
        tokio::task::yield_now().await;
        assert!(task.is_finished());
        let ticket = task.await.unwrap();
        assert!(!life.can_destroy(ticket, true));
        assert!(life.can_destroy(ticket, false));
    }

    #[tokio::test(start_paused = true)]
    async fn repeated_hide_keeps_the_original_idle_deadline_and_cancels_cold_intent() {
        let mut life = HoverLifecycle::default();
        assert_eq!(life.request_hide(true), HideAction::HideAndKeepAlive);
        let idle = life.arm_idle(Duration::from_secs(300));
        tokio::time::advance(Duration::from_secs(299)).await;
        assert_eq!(life.request_hide(false), HideAction::AlreadyHidden);
        assert_eq!(life.idle_destroy_generation, idle.generation);
        assert!(life.can_destroy(idle.wait().await, false));

        let cold = enter_cold(&mut life, anchor(100));
        assert_eq!(life.request_hide(false), HideAction::AlreadyHidden);
        life.cold_due(cold.wait().await);
        assert!(life.claim_cold().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn destroying_window_neither_shows_nor_claims_a_due_build_until_destroyed() {
        let mut life = HoverLifecycle::default();
        life.closing();
        let EnterAction::Debounce(timer) = life.enter(anchor(100), true) else {
            panic!("旧窗口仍在注册表中也不能热显示");
        };
        let ticket = timer.wait().await;
        life.cold_due(ticket);
        life.closing(); // 同一旧窗的关闭通知不能清掉排队的 Enter。
        assert!(life.claim_cold().is_none());
        assert_eq!(life.end_destroy(), Some(ticket));
        assert_eq!(life.claim_cold().unwrap().0, ticket);
        life.finish_cold(ticket);
        assert!(life.claim_cold().is_none());
    }

    #[test]
    fn destroy_completion_preserves_debounce_and_immediate_failure_allows_reuse() {
        let mut life = HoverLifecycle::default();
        life.closing();
        assert_eq!(life.end_destroy(), None); // destroy() 立即失败，旧窗仍在
        assert!(matches!(life.enter(anchor(100), true), EnterAction::Show));
        life.closing();
        let EnterAction::Debounce(timer) = life.enter(anchor(100), true) else {
            panic!()
        };
        assert_eq!(life.end_destroy(), None); // 还不到 120 ms，原定时器继续
        assert!(life.claim_cold().is_none());
        life.cold_due(timer.generation);
        assert!(life.claim_cold().is_some());
    }

    #[test]
    fn refresh_defers_both_idle_actions_until_the_hidden_panel_becomes_free() {
        let mut life = HoverLifecycle::default();
        let previous = life.arm_idle(Duration::from_secs(300));
        assert!(!life.set_busy(true, false));
        assert_eq!(life.request_hide(true), HideAction::Hide);
        assert!(!life.can_reclaim());
        assert!(!life.can_destroy(previous.generation, false));
        assert_eq!(life.request_hide(false), HideAction::AlreadyHidden);
        assert!(life.set_busy(false, true), "隐藏中结束刷新才启动两条时钟");
        assert!(life.can_reclaim());
        let next = life.arm_idle(Duration::from_secs(300));
        assert!(!life.can_destroy(previous.generation, false));
        assert!(life.can_destroy(next.generation, false));
        assert!(!life.set_busy(false, true), "重复空闲通知不能续期");
        life.set_busy(true, false);
        assert!(!life.set_busy(false, false), "可见或无窗口时不排期");
    }

    #[tokio::test(start_paused = true)]
    async fn warm_enter_is_immediate_and_stale_idle_cannot_destroy_a_new_cycle() {
        let mut life = HoverLifecycle::default();
        life.hidden();
        let delay = Duration::from_secs(300);
        let first = life.arm_idle(delay);
        tokio::time::advance(Duration::from_secs(299)).await;
        let now = tokio::time::Instant::now();
        assert!(matches!(life.enter(anchor(100), true), EnterAction::Show));
        assert_eq!(tokio::time::Instant::now(), now);
        life.leave();
        assert!(
            !life.can_destroy(first.generation, false),
            "热复用本身即须撤销旧回收票据"
        );
        life.hidden();
        let second = life.arm_idle(delay);
        assert!(!life.can_destroy(first.wait().await, false));
        assert!(life.can_destroy(second.wait().await, false));
    }

    #[tokio::test(start_paused = true)]
    async fn panel_entry_invalidates_idle_even_after_pointer_leaves_again() {
        let mut life = HoverLifecycle::default();
        life.hidden();
        let timer = life.arm_idle(Duration::from_secs(300));
        life.panel_pointer(true, true);
        let ticket = timer.wait().await;
        assert!(!life.can_destroy(ticket, false));
        life.panel_pointer(false, true);
        assert!(!life.can_destroy(ticket, false));
    }

    #[tokio::test(start_paused = true)]
    async fn hidden_pointer_and_busy_cannot_renew_the_hidden_deadline() {
        let mut life = HoverLifecycle::default();
        life.request_hide(true);
        life.mark_hidden();
        let timer = life.arm_idle(Duration::from_secs(300));
        assert!(life.panel_pointer(true, false).is_none());
        assert!(life.can_destroy(timer.generation, false));
        life.set_busy(true, true);
        tokio::time::advance(Duration::from_secs(297)).await;
        assert!(life.set_busy(false, true));
        assert_eq!(
            life.remaining_hidden(Duration::from_millis(400)),
            Duration::ZERO
        );
        assert_eq!(
            life.arm_idle(Duration::from_secs(300)).delay,
            Duration::from_secs(3)
        );
        tokio::time::advance(Duration::from_secs(4)).await;
        assert_eq!(
            life.arm_idle(Duration::from_secs(300)).delay,
            Duration::ZERO
        );
        life.shown(anchor(10).tray);
        life.mark_hidden();
        assert_eq!(
            life.arm_idle(Duration::from_secs(300)).delay,
            Duration::from_secs(300)
        );
        life.closing();
        let generation = life.idle_destroy_generation;
        assert!(life.panel_pointer(true, true).is_none());
        assert_eq!(life.idle_destroy_generation, generation);
    }

    #[cfg(windows)]
    #[test]
    fn process_failure_releases_busy_only_for_its_own_window() {
        let mut life = HoverLifecycle {
            window_generation: 2,
            busy: true,
            ..Default::default()
        };
        assert!(!life.begin_process_failure(1));
        assert!(life.busy && !life.destroying);
        assert!(life.begin_process_failure(2));
        assert!(!life.busy && life.destroying);
        assert!(!life.begin_process_failure(2));
    }

    #[test]
    fn skeleton_panel_uses_real_cursor_before_delayed_hide() {
        let mut life = HoverLifecycle::default();
        let tray = anchor(10);
        let panel = anchor(200);
        life.shown(tray.tray);
        let ticket = life.leave();
        assert!(!life.hide_due(ticket, panel.enter_cursor, Some(panel.tray)));
        assert!(!life.hide_due(ticket, tray.enter_cursor, Some(panel.tray)));
        assert!(life.hide_due(ticket, Some(PhysicalPosition::new(0, 0)), Some(panel.tray)));
        assert!(life.hide_due(ticket, None, Some(panel.tray)));
    }

    #[test]
    fn idle_override_accepts_only_positive_u64_milliseconds() {
        for input in [
            None,
            Some(""),
            Some("0"),
            Some("-5"),
            Some("abc"),
            Some("18446744073709551616"),
        ] {
            assert_eq!(
                parse_idle_destroy_delay(input),
                Duration::from_millis(300_000)
            );
        }
        for ms in [1, 2_500, u64::MAX] {
            assert_eq!(
                parse_idle_destroy_delay(Some(&ms.to_string())),
                Duration::from_millis(ms)
            );
        }
    }

    #[test]
    fn hover_url_native_background_and_css_shell_match_for_all_boot_hints() {
        let css = include_str!("../../src/themePreferences.css");
        assert!(css.contains("--qt-shell: var(--qt-paper);"));
        assert!(css.contains("--qt-shell: var(--qt-night);"));
        for (dark, theme, expected) in [
            (false, "light", Color(225, 241, 235, 255)),
            (true, "dark", Color(9, 28, 33, 255)),
        ] {
            for mode in ["multi", "single"] {
                for (height, compact) in [(520, 0), (260, 1)] {
                    let (url, color) = hover_surface(dark, mode, height, PINE);
                    assert_eq!(
                        url,
                        format!(
                            "index.html?view=tray-hover&theme={theme}&mode={mode}&compact={compact}"
                        )
                    );
                    assert_eq!(color, expected);
                }
            }
        }
    }

    #[test]
    fn cold_hover_uses_cached_pair_even_after_theme_switch_and_recovers_from_bad_cache() {
        let root = std::env::temp_dir().join(format!("qt-hover-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        assert_eq!(surface_colors(&root), PINE);
        let glacier = [[225, 237, 250], [9, 23, 45]];
        cache_surface_colors(&root, glacier);
        let colors = surface_colors(&root);
        assert_eq!(
            hover_surface(false, "multi", 520, colors).1,
            Color(225, 237, 250, 255)
        );
        assert_eq!(
            hover_surface(true, "single", 260, colors).1,
            Color(9, 23, 45, 255)
        );
        cache_surface_colors(&root, PINE);
        assert_eq!(surface_colors(&root), PINE);
        let file = root.join(SURFACE_CACHE);
        std::fs::write(&file, "[[999,0,0],[0,0,0]]").unwrap();
        assert_eq!(surface_colors(&root), PINE);
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn bottom_taskbar_places_panel_above_and_clamps_to_work_area() {
        let tray = PhysicalBox {
            x: 1870,
            y: 1040,
            width: 24,
            height: 24,
        };
        let work = PhysicalBox {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };

        assert_eq!(
            panel_position(tray, work, 374, 520, 8),
            PhysicalPosition::new(1546, 512),
        );
    }

    #[test]
    fn top_and_vertical_taskbars_use_the_available_side() {
        let top_tray = PhysicalBox {
            x: 900,
            y: 0,
            width: 24,
            height: 24,
        };
        let top_work = PhysicalBox {
            x: 0,
            y: 40,
            width: 1920,
            height: 1040,
        };
        assert_eq!(
            panel_position(top_tray, top_work, 374, 520, 8),
            PhysicalPosition::new(725, 48),
        );

        let left_tray = PhysicalBox {
            x: 0,
            y: 500,
            width: 24,
            height: 24,
        };
        let left_work = PhysicalBox {
            x: 40,
            y: 0,
            width: 1880,
            height: 1080,
        };
        assert_eq!(
            panel_position(left_tray, left_work, 374, 520, 8),
            PhysicalPosition::new(48, 252),
        );
    }

    #[test]
    fn delayed_hide_is_cancelled_by_new_hover_or_panel_entry() {
        assert!(should_hide(7, 7, false, false));
        assert!(!should_hide(7, 8, false, false));
        assert!(!should_hide(7, 7, true, false));
        assert!(!should_hide(7, 7, false, true));
    }

    /// 回归契约：Windows 托盘事件源可能在首次 Enter 后漏发 Leave。
    /// 看门狗必须以真实光标位置为准：托盘或面板任一区域内都保留，
    /// 两者之外才允许进入延迟隐藏流程。
    #[test]
    fn pointer_watch_keeps_only_tray_or_panel_surface() {
        let tray = PhysicalBox {
            x: 1800,
            y: 1040,
            width: 32,
            height: 32,
        };
        let panel = PhysicalBox {
            x: 1440,
            y: 512,
            width: 374,
            height: 520,
        };

        assert!(pointer_over_surfaces(
            PhysicalPosition::new(1810, 1050),
            Some(tray),
            Some(panel),
        ));
        assert!(pointer_over_surfaces(
            PhysicalPosition::new(1600, 700),
            Some(tray),
            Some(panel),
        ));
        assert!(!pointer_over_surfaces(
            PhysicalPosition::new(1000, 700),
            Some(tray),
            Some(panel),
        ));
    }

    /// 契约：看门狗的托盘命中区域通常沿用事件 rect；只有隐藏托盘
    /// flyout 且光标落在 rect 外（上游可能误报 chevron）时，才围绕
    /// 当前光标构造兜底区域。取不到光标时必须保守沿用 rect。
    #[test]
    fn pointer_watch_tray_surface_falls_back_only_for_untrusted_flyout_rect() {
        let tray = PhysicalBox {
            x: 1800,
            y: 1040,
            width: 32,
            height: 24,
        };
        let inside = PhysicalPosition::new(1810, 1050);
        let outside = PhysicalPosition::new(1600, 700);

        assert_eq!(pointer_watch_tray_surface(tray, None, true), tray);
        assert_eq!(pointer_watch_tray_surface(tray, Some(outside), false), tray);
        assert_eq!(pointer_watch_tray_surface(tray, Some(inside), true), tray);
        assert_eq!(
            pointer_watch_tray_surface(tray, Some(outside), true),
            PhysicalBox {
                x: 1576,
                y: 676,
                width: 48,
                height: 48,
            },
        );
    }

    /// 回归契约：上游漏发 Leave 后，再次经过图标只会收到 Move；本地
    /// 已隐藏或已判定离开时，Move 必须恢复显示，正常悬停内的 Move 则
    /// 不重复执行 show/定位。
    #[test]
    fn tray_move_recovers_only_desynchronised_hover() {
        let mut life = HoverLifecycle::default();
        let tray = anchor(100).tray;
        assert!(life.move_needs_recovery(tray, true));
        life.tray_inside = true;
        assert!(life.move_needs_recovery(tray, false));
        assert!(!life.move_needs_recovery(tray, true));
    }

    /// 契约：rect 可信判定——任务栏图标必然悬停于工作区之外（可信，
    /// 走四边定位）；隐藏托盘 flyout 弹出在工作区内部，悬停其内图标时
    /// 光标严格落在工作区内（不可信，无论 rect 报 chevron 还是 flyout
    /// 坐标都改走光标锚定）。恰落在工作区边界按任务栏处理（DPI 毛刺）。
    #[test]
    fn rect_trust_follows_cursor_work_area_containment() {
        let work = PhysicalBox {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        // 底部/顶部/左侧任务栏图标（工作区之外）
        assert!(rect_is_trusted(PhysicalPosition::new(1882, 1052), work));
        assert!(rect_is_trusted(PhysicalPosition::new(960, -12), work));
        assert!(rect_is_trusted(PhysicalPosition::new(-5, 500), work));
        // 工作区边界：按任务栏处理
        assert!(rect_is_trusted(PhysicalPosition::new(0, 500), work));
        assert!(rect_is_trusted(PhysicalPosition::new(1920, 500), work));
        // flyout 内图标 / 工作区内部任意点
        assert!(!rect_is_trusted(PhysicalPosition::new(1800, 900), work));
        assert!(!rect_is_trusted(PhysicalPosition::new(100, 100), work));
    }

    /// 契约：高度决策——垂直可用空间放得下完整版（面板高 + 避让 + gap）
    /// 用完整；放不下退压缩版；压缩版也放不下仍用压缩（clamp 兜底）。
    /// 任务栏路径（避让 0）与 flyout 路径（避让 32）各自覆盖边界。
    #[test]
    fn panel_height_decision_falls_back_to_compact() {
        // flyout 路径：1040 可用、避让 32 → 560 ≤ 1040 完整
        assert_eq!(panel_height_logical(1040, 32, 1.0), 520);
        // 500 可用：560 > 500，压缩 300 ≤ 500 → 压缩
        assert_eq!(panel_height_logical(500, 32, 1.0), 260);
        // 200 可用：压缩也放不下 → 仍压缩
        assert_eq!(panel_height_logical(200, 32, 1.0), 260);
        // 任务栏路径（避让 0）：恰 528 完整；527 压缩
        assert_eq!(panel_height_logical(528, 0, 1.0), 520);
        assert_eq!(panel_height_logical(527, 0, 1.0), 260);
        // 150% 缩放时 520 逻辑像素需要 780 物理像素。
        assert_eq!(panel_height_logical(787, 0, 1.5), 260);
        assert_eq!(panel_height_logical(788, 0, 1.5), 520);
    }

    /// 契约：光标锚定兜底定位——面板出现在光标（图标）上方、水平以光标
    /// 为中心（clamp 进工作区）；垂直让开整个图标高度（不遮挡图标本身，
    /// 光标悬停在图标内任意位置时其顶部最多高出光标一个图标高）；光标
    /// 上方空间不足回退到下方（顶边同样让开图标高度）。
    #[test]
    fn cursor_anchor_places_panel_above_icon_without_covering_it() {
        let work = PhysicalBox {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        let icon = 32; // 图标避让高度

        // 典型隐藏托盘：光标在屏幕右下的 flyout 图标上（上方空间 900 ≥
        // 520+32+8），水平 clamp 到工作区（1800-187=1613 > 1546）
        let cursor = PhysicalPosition::new(1800, 900);
        let pos = cursor_anchored_position(cursor, work, 374, 520, icon, 8);
        assert_eq!(pos, PhysicalPosition::new(1546, 900 - 32 - 520 - 8));

        // 上方恰好放得下（边界 == 面板高 + 避让 + gap）：贴工作区顶部
        let cursor = PhysicalPosition::new(960, 560);
        let pos = cursor_anchored_position(cursor, work, 374, 520, icon, 8);
        assert_eq!(pos, PhysicalPosition::new(960 - 374 / 2, 0));

        // 上方空间不足（400 < 560）：回退到图标下方（顶边让开图标高度）
        let cursor = PhysicalPosition::new(960, 400);
        let pos = cursor_anchored_position(cursor, work, 374, 520, icon, 8);
        assert_eq!(pos, PhysicalPosition::new(960 - 374 / 2, 400 + 32 + 8));

        // 各场景面板垂直范围均避开图标带（光标 ± 图标高度）
        for (cursor, pos) in [
            (
                PhysicalPosition::new(1800, 900),
                PhysicalPosition::new(1546, 340),
            ),
            (
                PhysicalPosition::new(960, 560),
                PhysicalPosition::new(773, 0),
            ),
            (
                PhysicalPosition::new(960, 400),
                PhysicalPosition::new(773, 440),
            ),
        ] {
            let panel_top = pos.y;
            let panel_bottom = pos.y + 520;
            assert!(
                panel_bottom <= cursor.y - icon || panel_top >= cursor.y + icon,
                "面板({pos:?})垂直范围 [{panel_top},{panel_bottom}] 不得覆盖图标带（光标 {cursor:?} ± {icon}）"
            );
        }
    }
}
