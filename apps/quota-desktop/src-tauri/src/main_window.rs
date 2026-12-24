//! 桌面主窗独立于后台会话：按需创建，记住正常态外框，关闭即释放 WebView。
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use tauri::{
    AppHandle, Manager, Monitor, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder,
    Window, window::Color,
};

use crate::settings::{
    MainWindowState,
    window_geometry::{
        MIN_LOGICAL_SIZE, WorkArea, capture_window_geometry, resolve_main_window_placement,
    },
};
use crate::state::AppState;

pub(crate) const LABEL: &str = "main";

#[derive(Default)]
struct CloseCycle {
    closing: bool,
    reopen_requested: bool,
}

#[derive(Default)]
pub(crate) struct MainWindowLifecycle {
    allow_exit: AtomicBool,
    close_cycle: Mutex<CloseCycle>,
    pending_instance_notice: AtomicBool,
    last_normal_state: Mutex<Option<MainWindowState>>,
}

impl MainWindowLifecycle {
    fn begin_close(&self) -> bool {
        !std::mem::replace(&mut self.close_cycle.lock().unwrap().closing, true)
    }

    fn defer_open(&self) -> bool {
        let mut cycle = self.close_cycle.lock().unwrap();
        if cycle.closing {
            cycle.reopen_requested = true;
        }
        cycle.closing
    }

    fn finish_destroy(&self) -> bool {
        std::mem::take(&mut *self.close_cycle.lock().unwrap()).reopen_requested
            && !self.exit_allowed()
    }

    fn request_exit(&self, exit: impl FnOnce()) {
        self.allow_exit.store(true, Ordering::Release);
        exit();
    }

    fn exit_allowed(&self) -> bool {
        self.allow_exit.load(Ordering::Acquire)
    }

    pub(crate) fn queue_instance_notice(&self) {
        self.pending_instance_notice.store(true, Ordering::Release);
    }

    pub(crate) fn take_pending_instance_notice(&self) -> bool {
        !self.close_cycle.lock().unwrap().closing
            && self.pending_instance_notice.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn set_tab(&self, tab: String) {
        if matches!(tab.as_str(), "accounts" | "usage") {
            self.last_normal_state
                .lock()
                .unwrap()
                .get_or_insert_with(Default::default)
                .last_tab = tab;
        }
    }
}

pub(crate) fn exit_allowed(app: &AppHandle) -> bool {
    app.state::<MainWindowLifecycle>().exit_allowed()
}

pub(crate) fn request_app_exit(app: &AppHandle) {
    app.state::<MainWindowLifecycle>()
        .request_exit(|| app.exit(0));
}

fn main_surface(dark: bool, tab: &str) -> (String, Color) {
    let (theme, shade) = if dark { ("dark", 13) } else { ("light", 248) };
    let tab = if tab == "usage" { "usage" } else { "accounts" };
    (
        format!("index.html?theme={theme}&tab={tab}"),
        Color(shade, shade, shade, 255),
    )
}

fn work_area(monitor: &Monitor) -> WorkArea {
    let area = monitor.work_area();
    WorkArea {
        x: area.position.x,
        y: area.position.y,
        width: area.size.width,
        height: area.size.height,
        scale_factor: monitor.scale_factor(),
    }
}

// Win32 无装饰窗口默认仍有 DWM 阴影。set_size 接收客户区，按目标屏的实测边缘换算外框。
fn client_size_for_outer(
    target: PhysicalSize<u32>,
    outer: PhysicalSize<u32>,
    inner: PhysicalSize<u32>,
) -> PhysicalSize<u32> {
    PhysicalSize::new(
        target
            .width
            .saturating_sub(outer.width.saturating_sub(inner.width))
            .max(1),
        target
            .height
            .saturating_sub(outer.height.saturating_sub(inner.height))
            .max(1),
    )
}

/// 只从主线程的普通任务或 setup 调用，不在同步 WebView2 IPC 栈内建窗。
pub(crate) fn ensure_main_window(app: &AppHandle) -> tauri::Result<()> {
    if app.state::<MainWindowLifecycle>().defer_open() || exit_allowed(app) {
        return Ok(());
    }
    if let Some(window) = app.get_webview_window(LABEL) {
        window.show()?;
        window.unminimize()?;
        window.set_focus()?;
        return Ok(());
    }

    let (dark, saved) = match app.try_state::<AppState>() {
        Some(state) => {
            let saved = state.settings.read().unwrap().main_window_state.clone();
            let dark = *state.resolved_theme.read().unwrap();
            (dark, saved)
        }
        None => (crate::theme_watch::resolve_current_dark("system"), None),
    };
    let (url, background) = main_surface(dark, saved.as_ref().map_or("accounts", |s| &s.last_tab));
    let monitors = app
        .available_monitors()
        .unwrap_or_default()
        .iter()
        .map(work_area)
        .collect::<Vec<_>>();
    let primary = app.primary_monitor().ok().flatten().as_ref().map(work_area);
    let placement = resolve_main_window_placement(saved.as_ref(), &monitors, primary);
    *app.state::<MainWindowLifecycle>()
        .last_normal_state
        .lock()
        .unwrap() = saved;

    let builder = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App(url.into()))
        .title("QuotaTray")
        .decorations(false)
        .resizable(true)
        .min_inner_size(MIN_LOGICAL_SIZE.0, MIN_LOGICAL_SIZE.1)
        .background_color(background)
        .visible(false);
    let window = crate::window_corners::Surface::Main.build(builder)?;
    let size = PhysicalSize::new(placement.width, placement.height);
    window.set_size(size)?;
    if let Some((x, y)) = placement.x.zip(placement.y) {
        window.set_position(PhysicalPosition::new(x, y))?;
    }
    // 跨 DPI 移屏后才核对真实外框，避免每次重开都把阴影尺寸再加一遍。
    let outer = window.outer_size()?;
    if outer != size {
        window.set_size(client_size_for_outer(size, outer, window.inner_size()?))?;
    }
    if placement.center_on_primary {
        window.center()?;
    }
    track_geometry(&window.as_ref().window());
    if placement.maximized {
        window.maximize()?;
    }
    window.show()?;
    window.set_focus()?;
    if let Some(gate) = app.try_state::<crate::state::BootGate>() {
        gate.on_open();
    }
    Ok(())
}

/// 在 RunEvent::WindowEvent::Destroyed 中调用：Tauri 此时已移除旧 label。
pub(crate) fn destroyed(app: &AppHandle) {
    if app.state::<MainWindowLifecycle>().finish_destroy() {
        let handle = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let app = handle.clone();
            if let Err(e) = handle.run_on_main_thread(move || {
                if let Err(e) = ensure_main_window(&app) {
                    log::warn!("关闭后重新打开主窗口失败：{e}");
                }
            }) {
                log::warn!("调度主窗重开失败：{e}");
            }
        });
    }
}

pub(crate) fn track_geometry(window: &Window) {
    let (Ok(pos), Ok(size), Ok(maximized), Ok(minimized)) = (
        window.outer_position(),
        window.outer_size(),
        window.is_maximized(),
        window.is_minimized(),
    ) else {
        return;
    };
    let life = window.state::<MainWindowLifecycle>();
    let mut saved = life.last_normal_state.lock().unwrap();
    *saved = Some(capture_window_geometry(
        saved.as_ref(),
        (pos.x, pos.y),
        (size.width, size.height),
        maximized,
        minimized,
        saved.as_ref().map_or("accounts", |s| s.last_tab.as_str()),
    ));
}

/// 拖动和调整大小只更新内存。关闭时才合并到本机设置；磁盘出错仍释放窗口。
pub(crate) fn save_on_close(window: &Window) {
    let life = window.state::<MainWindowLifecycle>();
    let first_close = life.begin_close();
    let Some(state) = window.try_state::<AppState>() else {
        return;
    };
    // 退出可能跟在 CloseRequested 之后；两处均排空，空队列不会等配置屏障。
    crate::commands::flush_pending_reorder(window.app_handle(), &state);
    if !first_close {
        return;
    }
    track_geometry(window);
    let saved = life.last_normal_state.lock().unwrap().clone();
    if let Some(saved) = saved
        && let Err(e) = state
            .settings
            .write()
            .unwrap()
            .remember_main_window(&state.paths.settings(), saved)
    {
        log::warn!("主窗口记忆写入失败（本次会话仍可恢复）：{e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_is_only_allowed_after_an_explicit_request() {
        let life = MainWindowLifecycle::default();
        assert!(!life.exit_allowed());
        life.request_exit(|| assert!(life.exit_allowed(), "调用运行时退出前必须已放行"));
    }

    #[test]
    fn open_during_close_is_replayed_once_after_destroy() {
        let life = MainWindowLifecycle::default();
        assert!(life.begin_close());
        assert!(!life.begin_close(), "重复关闭不得再写几何");
        assert!(life.defer_open());
        assert!(life.defer_open());
        assert!(life.finish_destroy());
        assert!(!life.defer_open());
        assert!(!life.finish_destroy());
        assert!(life.begin_close());
        assert!(life.defer_open());
        life.request_exit(|| {});
        assert!(!life.finish_destroy(), "显式退出时绝不补开");
    }

    #[test]
    fn rebuilt_instance_notice_is_delivered_once() {
        let life = MainWindowLifecycle::default();
        assert!(!life.take_pending_instance_notice());
        life.queue_instance_notice();
        assert!(life.take_pending_instance_notice());
        assert!(!life.take_pending_instance_notice());
    }

    #[test]
    fn physical_client_size_restores_saved_outer_bounds_with_or_without_shadow() {
        let target = PhysicalSize::new(960, 680);
        assert_eq!(
            client_size_for_outer(target, PhysicalSize::new(982, 693), target),
            PhysicalSize::new(938, 667)
        );
        assert_eq!(client_size_for_outer(target, target, target), target);
    }

    #[test]
    fn native_shell_and_url_share_the_first_frame_theme() {
        let css = include_str!("../../src/index.css");
        for (dark, theme, rgb) in [(false, "light", 248), (true, "dark", 13)] {
            assert!(css.contains(&format!("--qt-shell: #{rgb:02x}{rgb:02x}{rgb:02x};")));
            for (input, tab) in [
                ("accounts", "accounts"),
                ("usage", "usage"),
                ("usage&extra=1", "accounts"),
            ] {
                let (url, color) = main_surface(dark, input);
                assert_eq!(color, tauri::window::Color(rgb, rgb, rgb, 255));
                assert_eq!(url, format!("index.html?theme={theme}&tab={tab}"));
            }
        }
    }
}
