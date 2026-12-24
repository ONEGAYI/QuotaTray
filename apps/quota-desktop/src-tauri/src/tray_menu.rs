//! Windows 托盘快捷菜单。与悬停窗分开，避免临时更改悬停窗焦点、打断它的刷新。
use crate::{
    hover_panel,
    state::AppState,
    tray::{self, MenuData},
};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::{
    AppHandle, Manager, PhysicalPosition, PhysicalSize, Rect, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};
use windows_sys::Win32::{
    Foundation::POINT,
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON,
        },
        WindowsAndMessaging::{
            GetCursorPos, HWND_TOPMOST, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
            SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos,
        },
    },
};

const LABEL: &str = "tray-menu";
const WIDTH: f64 = 292.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Bounds {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Bounds {
    fn contains(self, p: POINT) -> bool {
        (self.x..self.x + self.w).contains(&p.x) && (self.y..self.y + self.h).contains(&p.y)
    }

    fn popup(
        self,
        cursor: PhysicalPosition<i32>,
        scale: f64,
        height: u32,
        frame: PhysicalSize<u32>,
    ) -> Self {
        let px = |n: f64| (n * scale).round() as i32;
        // 前端报告客户区的逻辑高度，SetWindowPos 接受包含阴影边框的物理尺寸。
        let w = (px(WIDTH) + frame.width as i32).min(self.w);
        let h = ((f64::from(height.clamp(120, 420)) * scale).ceil() as i32 + frame.height as i32)
            .min(self.h);
        let gap = px(6.);
        let above = cursor.y.min(self.y + self.h) - gap - h;
        let y = if above >= self.y {
            above
        } else {
            cursor.y.max(self.y) + gap
        };
        Self {
            x: (cursor.x - w / 2).clamp(self.x, self.x + self.w - w),
            y: y.clamp(self.y, self.y + self.h - h),
            w,
            h,
        }
    }
}

#[derive(Clone, Copy)]
struct Session {
    cursor: PhysicalPosition<i32>,
    tray: Bounds,
    shown: Option<Bounds>,
}

struct State {
    data: MenuData,
    ticket: u64,
    session: Option<Session>,
    building: bool,
}

impl State {
    fn current(&self, ticket: u64) -> Option<Session> {
        self.session.filter(|_| self.ticket == ticket)
    }
}

pub fn install(app: &AppHandle, data: MenuData) {
    app.manage(Mutex::new(State {
        data,
        ticket: 0,
        session: None,
        building: false,
    }));
}

fn with_state<T>(app: &AppHandle, f: impl FnOnce(&mut State) -> T) -> T {
    f(&mut app.state::<Mutex<State>>().lock().unwrap())
}

pub fn update(app: &AppHandle, data: MenuData) {
    with_state(app, |s| s.data = data);
}

pub fn active(app: &AppHandle) -> bool {
    app.try_state::<Mutex<State>>()
        .is_some_and(|s| s.lock().unwrap().session.is_some())
}

pub fn toggle(app: &AppHandle, cursor: PhysicalPosition<i32>, rect: Rect) {
    if active(app) {
        dismiss(app);
        return;
    }
    let p = rect.position.to_physical::<i32>(1.);
    let size = rect.size.to_physical::<u32>(1.);
    let tray = Bounds {
        x: p.x,
        y: p.y,
        w: size.width as i32,
        h: size.height as i32,
    };
    let ticket = with_state(app, |s| {
        s.ticket += 1;
        s.session = Some(Session {
            cursor,
            tray,
            shown: None,
        });
        s.ticket
    });
    // 先撤销悬停窗的延时请求，再创建菜单。WebView2 初始化中可能重入。
    hover_panel::hide(app);
    watch(app.clone(), ticket);
    if let Err(error) = open(app) {
        log::warn!("托盘菜单创建失败：{error}");
        dismiss(app);
    }
}

fn open(app: &AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window(LABEL) {
        // 固定信号，不拼接条目或命令内容；数据经带窗口身份的 IPC 读取。
        return window.eval("window.dispatchEvent(new Event('qt-menu-open'))");
    }
    if with_state(app, |s| std::mem::replace(&mut s.building, true)) {
        return Ok(());
    }
    let builder = WebviewWindowBuilder::new(
        app,
        LABEL,
        WebviewUrl::App("index.html?view=tray-menu".into()),
    )
    .title("QuotaTray")
    .decorations(false)
    .resizable(false)
    .skip_taskbar(true)
    .inner_size(WIDTH, 340.)
    .always_on_top(true)
    .shadow(true)
    .focused(false)
    .focusable(false)
    .visible(false);
    let window = crate::window_corners::Surface::TrayMenu.build(builder);
    with_state(app, |s| s.building = false);
    window.map(|_| ())
}

// 首次和复用都显式 NOACTIVATE；不通过可能激活前台窗口的通用 show()。
fn present(window: &WebviewWindow, session: Session, height: u32) -> Option<Bounds> {
    let cursor = session.cursor;
    let monitor = window
        .app_handle()
        .monitor_from_point(cursor.x.into(), cursor.y.into())
        .ok()??;
    let area = monitor.work_area();
    let work = Bounds {
        x: area.position.x,
        y: area.position.y,
        w: area.size.width as i32,
        h: area.size.height as i32,
    };
    let scale = monitor.scale_factor();
    let hwnd = window.hwnd().ok()?;
    // 复用窗口跨 DPI 时先在隐藏态移到目标屏，再量该屏实际的非客户区。
    if window.scale_factor().ok()? != scale {
        let target = work.popup(cursor, scale, height, PhysicalSize::default());
        // SAFETY: 仅移动本窗口，不显示、不激活、不改变层级。
        if unsafe {
            SetWindowPos(
                hwnd.0,
                std::ptr::null_mut(),
                target.x,
                target.y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
            )
        } == 0
        {
            return None;
        }
    }
    let outer = window.outer_size().ok()?;
    let inner = window.inner_size().ok()?;
    let frame = PhysicalSize::new(
        outer.width.saturating_sub(inner.width),
        outer.height.saturating_sub(inner.height),
    );
    let bounds = work.popup(cursor, scale, height, frame);
    // SAFETY: 主线程操作本窗口的有效句柄；位置与尺寸为目标显示器物理像素。
    let ok = unsafe {
        SetWindowPos(
            hwnd.0,
            HWND_TOPMOST,
            bounds.x,
            bounds.y,
            bounds.w,
            bounds.h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    };
    (ok != 0).then_some(bounds)
}

pub fn dismiss(app: &AppHandle) {
    if !active(app) {
        return;
    }
    let ticket = with_state(app, |s| {
        s.session = None;
        s.ticket
    });
    if let Some(w) = app.get_webview_window(LABEL)
        && let Ok(hwnd) = w.hwnd()
    {
        // SAFETY: 只隐藏当前菜单，不改变层叠顺序和激活窗口。
        unsafe {
            SetWindowPos(
                hwnd.0,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_HIDEWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
            );
        }
    }
    // 连续右击复用；长期常驻托盘时不额外养一个空闲 WebView。
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(45)).await;
        let app = handle.clone();
        let _ = handle.run_on_main_thread(move || {
            if with_state(&app, |s| s.ticket == ticket && s.session.is_none())
                && let Some(w) = app.get_webview_window(LABEL)
            {
                let _ = w.destroy();
            }
        });
    });
}

// 非激活窗收不到失焦事件。只在菜单打开时检查 Esc 与外部按下，不注册全局钩子。
// 图标上的再次右键由 tray 的 Up 统一切换，不能在 Down 提前关闭再被 Up 重开。
fn outside(
    session: Session,
    p: POINT,
    right: bool,
    in_region: impl FnOnce(i32, i32) -> bool,
) -> bool {
    !(right && session.tray.contains(p)
        || session
            .shown
            .is_some_and(|b| b.contains(p) && in_region(p.x - b.x, p.y - b.y)))
}

fn watch(app: AppHandle, ticket: u64) {
    tauri::async_runtime::spawn(async move {
        let start = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(24)).await;
            let Some(session) = with_state(&app, |s| s.current(ticket)) else {
                break;
            };
            // SAFETY: 只读取按键当前按下位与屏幕坐标，不截获、不注入事件。
            let dismiss_now = unsafe {
                let down = |key: u16| GetAsyncKeyState(key.into()) < 0;
                let right = down(VK_RBUTTON);
                let mut point = POINT::default();
                down(VK_ESCAPE)
                    || ((right || down(VK_LBUTTON) || down(VK_MBUTTON))
                        && GetCursorPos(&mut point) != 0
                        && outside(session, point, right, |x, y| {
                            app.get_webview_window(LABEL).is_none_or(|window| {
                                crate::window_corners::Surface::TrayMenu.permits_hit(&window, x, y)
                            })
                        }))
            };
            if dismiss_now || (session.shown.is_none() && start.elapsed() > Duration::from_secs(8))
            {
                let handle = app.clone();
                let _ = app.run_on_main_thread(move || {
                    if with_state(&handle, |s| s.current(ticket).is_some()) {
                        dismiss(&handle);
                    }
                });
                break;
            }
        }
    });
}

#[derive(serde::Serialize)]
pub(crate) struct Snapshot {
    ticket: u64,
    dark: bool,
    data: MenuData,
}

#[tauri::command]
pub(crate) fn tray_menu_snapshot(window: WebviewWindow) -> Option<Snapshot> {
    if window.label() != LABEL {
        return None;
    }
    let app = window.app_handle();
    let dark = *app.state::<AppState>().resolved_theme.read().unwrap();
    with_state(app, |s| {
        s.session.map(|_| Snapshot {
            ticket: s.ticket,
            dark,
            data: s.data.clone(),
        })
    })
}

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub(crate) enum Action {
    Ready { height: u32 },
    Choose { id: String },
}

#[tauri::command]
pub(crate) async fn tray_menu_action(
    window: WebviewWindow,
    ticket: u64,
    action: Action,
) -> Result<(), String> {
    if window.label() != LABEL {
        return Err("invalid window".into());
    }
    let handle = window.app_handle().clone();
    handle
        .run_on_main_thread(move || {
            let app = window.app_handle();
            let Some(session) = with_state(app, |s| s.current(ticket)) else {
                return;
            };
            match action {
                Action::Ready { height } if session.shown.is_none() => {
                    if let Some(bounds) = present(&window, session, height) {
                        with_state(app, |s| {
                            if s.ticket == ticket
                                && let Some(active) = &mut s.session
                            {
                                active.shown = Some(bounds)
                            }
                        });
                    } else {
                        dismiss(app);
                    }
                }
                Action::Choose { id } if session.shown.is_some() => {
                    let allowed = with_state(app, |s| s.data.allows(&id));
                    dismiss(app);
                    if allowed {
                        tray::handle_menu_event(app, &id);
                    }
                }
                _ => {}
            }
        })
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_reserves_client_space_inside_the_shadow_frame() {
        let work = Bounds {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        // 模拟 150% 缩放与非对称阴影：438×336 是客户区所需尺寸，不是外框尺寸。
        let frame = PhysicalSize::new(20u32, 12u32);
        let menu = work.popup(PhysicalPosition::new(1910, 1050), 1.5, 224, frame);
        assert_eq!((menu.w - 20, menu.h - 12), (438, 336));
        assert_eq!(menu.x + menu.w, 1920);
        assert_eq!(menu.y + menu.h, 1031);
        let small = Bounds {
            x: 0,
            y: 0,
            w: 400,
            h: 280,
        };
        assert_eq!(
            small.popup(PhysicalPosition::new(20, 20), 1.5, 224, frame),
            small
        );
    }

    #[test]
    fn popup_clamps_to_negative_monitor_and_fractional_scale() {
        let area = Bounds {
            x: -1920,
            y: 0,
            w: 1920,
            h: 1040,
        };
        assert_eq!(
            area.popup(
                PhysicalPosition::new(-6, 1060),
                1.5,
                300,
                Default::default()
            ),
            Bounds {
                x: -438,
                y: 581,
                w: 438,
                h: 450
            }
        );
        assert_eq!(
            area.popup(
                PhysicalPosition::new(-1910, 2),
                1.25,
                260,
                Default::default()
            ),
            Bounds {
                x: -1920,
                y: 10,
                w: 365,
                h: 325
            }
        );
    }

    #[test]
    fn tray_right_press_waits_for_toggle_and_menu_clicks_stay_inside() {
        let s = Session {
            cursor: PhysicalPosition::new(10, 110),
            tray: Bounds {
                x: 0,
                y: 100,
                w: 20,
                h: 20,
            },
            shown: Some(Bounds {
                x: 0,
                y: 0,
                w: 90,
                h: 96,
            }),
        };
        let rectangle = |_, _| true;
        assert!(!outside(s, POINT { x: 10, y: 110 }, true, rectangle));
        assert!(outside(s, POINT { x: 10, y: 110 }, false, rectangle));
        assert!(!outside(s, POINT { x: 23, y: 45 }, false, rectangle));
        assert!(outside(s, POINT { x: 90, y: 45 }, true, rectangle));

        let moved = Session {
            shown: Some(Bounds {
                x: -100,
                y: 20,
                w: 90,
                h: 96,
            }),
            ..s
        };
        let rounded = |x, y| (x, y) != (1, 1);
        assert!(outside(moved, POINT { x: -99, y: 21 }, false, rounded));
        assert!(!outside(moved, POINT { x: -55, y: 20 }, false, rounded));
    }
}
