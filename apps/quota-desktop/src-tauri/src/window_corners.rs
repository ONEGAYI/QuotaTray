//! 桌面无边框窗口的原生轮廓。
#[cfg(windows)]
use windows_version::OsVersion;

#[derive(Clone, Copy)]
pub(crate) enum Surface {
    Main,
    Hover,
    #[cfg(windows)]
    TrayMenu,
}

impl Surface {
    pub(crate) fn build(
        self,
        builder: tauri::WebviewWindowBuilder<'_, tauri::Wry, tauri::AppHandle>,
    ) -> tauri::Result<tauri::WebviewWindow> {
        #[cfg(windows)]
        if let Some(radius) = self.current_radius() {
            // Tao 的无装饰阴影会留出一圈矩形非客户区。只在自绘外框时关闭。
            let window = builder.shadow(false).build()?;
            if let (Ok(hwnd), Ok(scale)) = (window.hwnd(), window.scale_factor()) {
                native::attach(hwnd.0, radius, scale);
            } else {
                log::warn!("无法读取原生窗口或缩放，保留矩形外框");
            }
            return Ok(window);
        }
        builder.build()
    }

    // 矩形初筛后传入相对外框左上角的物理坐标。未裁切时沿用原有命中规则。
    pub(crate) fn permits_hit(self, window: &tauri::WebviewWindow, x: i32, y: i32) -> bool {
        #[cfg(windows)]
        if self.current_radius().is_some()
            && let Ok(hwnd) = window.hwnd()
        {
            return native::permits_hit(hwnd.0, x, y);
        }
        #[cfg(not(windows))]
        let _ = (window, x, y);
        true
    }

    #[cfg(windows)]
    fn current_radius(self) -> Option<i32> {
        // 悬停检查每 100ms 运行一次，系统版本只需读取一次。
        static OS: std::sync::LazyLock<(OsVersion, bool)> =
            std::sync::LazyLock::new(|| (OsVersion::current(), windows_version::is_server()));
        self.win10_radius(OS.0, OS.1)
    }

    #[cfg(windows)]
    fn win10_radius(self, os: OsVersion, server: bool) -> Option<i32> {
        if server || (os.major, os.minor) != (10, 0) || !(10240..22000).contains(&os.build) {
            return None;
        }
        Some(match self {
            Self::Main => 8,
            Self::Hover => 18,
            Self::TrayMenu => 14,
        })
    }
}

#[cfg(windows)]
mod native {
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            CreateRectRgn, CreateRoundRectRgn, DeleteObject, GetWindowRgn, PtInRegion, RGN_ERROR,
            SetWindowRgn,
        },
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                GetWindowRect, IsIconic, IsZoomed, SIZE_MAXIMIZED, SIZE_RESTORED, WM_DPICHANGED,
                WM_NCDESTROY, WM_SIZE,
            },
        },
    };

    // 三种窗口都在 UI 线程隐藏创建。用逻辑半径标识本回调，附带当前物理直径，
    // 不持有窗口对象或堆指针。同步处理也覆盖菜单首次 SetWindowPos + SHOWWINDOW。
    pub(super) fn attach(hwnd: HWND, radius: i32, scale: f64) {
        let diameter = (2.0 * f64::from(radius) * scale).round() as usize;
        // SAFETY: 仅子类化当前线程刚建好的本应用顶层窗口。
        if unsafe { SetWindowSubclass(hwnd, Some(on_message), radius as usize, diameter) } == 0 {
            log::warn!("未能监听窗口尺寸，保留矩形外框");
            return;
        }
        round(hwnd, diameter);
    }

    unsafe extern "system" fn on_message(
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        radius: usize,
        diameter: usize,
    ) -> LRESULT {
        // SAFETY: 参数来自当前窗口的同步子类回调。继续把所有消息交给原窗口过程，
        // 不改变焦点、窗口位置或 Tauri 的缩放和调整大小行为。
        unsafe {
            match msg {
                WM_SIZE if wp == SIZE_MAXIMIZED as usize => {
                    SetWindowRgn(hwnd, null_mut(), 1);
                }
                WM_SIZE if wp == SIZE_RESTORED as usize => round(hwnd, diameter),
                WM_DPICHANGED => {
                    let dpi = wp & 0xffff;
                    const BASE_DPI: usize = 96;
                    let next = (2 * radius * dpi + BASE_DPI / 2) / BASE_DPI;
                    // 先更新回调数据，Tao 处理 DPI 时可能同步触发下一次 WM_SIZE。
                    if SetWindowSubclass(hwnd, Some(on_message), radius, next) == 0 {
                        log::warn!("未能更新窗口圆角的缩放比例");
                    }
                    if IsZoomed(hwnd) == 0 && IsIconic(hwnd) == 0 {
                        round(hwnd, next);
                    }
                }
                WM_NCDESTROY => {
                    RemoveWindowSubclass(hwnd, Some(on_message), radius);
                }
                _ => {}
            }
            DefSubclassProc(hwnd, msg, wp, lp)
        }
    }

    pub(super) fn permits_hit(hwnd: HWND, x: i32, y: i32) -> bool {
        // SAFETY: 只读当前窗口的区域副本，绝不释放窗口持有的 HRGN。
        // 未设置区域或查询失败时保留矩形命中，与裁切失败时的显示一致。
        unsafe {
            let copy = CreateRectRgn(0, 0, 0, 0);
            if copy.is_null() {
                return true;
            }
            let inside = GetWindowRgn(hwnd, copy) == RGN_ERROR || PtInRegion(copy, x, y) != 0;
            DeleteObject(copy);
            inside
        }
    }

    fn round(hwnd: HWND, diameter: usize) {
        // SAFETY: 用外框而非 WM_SIZE 的 16 位客户区尺寸。GDI 圆角区域的右下边界
        // 需多给一个像素，保证区域覆盖到窗口最后一行和最后一列。
        unsafe {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect) == 0 {
                return;
            }
            let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
            if w <= 0 || h <= 0 {
                return;
            }
            let d = diameter as i32;
            let region = CreateRoundRectRgn(0, 0, w + 1, h + 1, d, d);
            if !region.is_null() {
                if SetWindowRgn(hwnd, region, 1) != 0 {
                    return; // 成功后区域归系统所有。
                }
                DeleteObject(region);
            }
            // 尺寸变大时不能让旧裁切遮住新内容。
            SetWindowRgn(hwnd, null_mut(), 1);
            log::warn!("窗口圆角设置失败，已尝试恢复矩形外框");
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::{HWND, RECT},
        Graphics::Gdi::{
            COMPLEXREGION, CreateRectRgn, CreateRoundRectRgn, DeleteObject, EqualRgn, GetRgnBox,
            GetWindowRgn, GetWindowRgnBox, RGN_ERROR,
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SIZE_MAXIMIZED, SIZE_RESTORED, SWP_NOACTIVATE,
            SWP_NOZORDER, SendMessageW, SetWindowPos, WM_DPICHANGED, WM_SIZE, WS_POPUP,
        },
    };

    struct HiddenWindow(HWND);

    impl Drop for HiddenWindow {
        fn drop(&mut self) {
            // SAFETY: 窗口在当前测试线程创建，未转交其他所有者。
            unsafe {
                DestroyWindow(self.0);
            }
        }
    }

    impl HiddenWindow {
        fn new(surface: Surface, scale: f64) -> Self {
            // SAFETY: 创建本线程私有的不可见窗口，退出测试时由 Drop 销毁。
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    windows_sys::core::w!("STATIC"),
                    null(),
                    WS_POPUP,
                    0,
                    0,
                    320,
                    240,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null(),
                )
            };
            assert!(!hwnd.is_null());
            let window = Self(hwnd);
            let radius = surface
                .win10_radius(OsVersion::new(10, 0, 0, 19045), false)
                .unwrap();
            native::attach(hwnd, radius, scale);
            window
        }

        fn resize(&self, w: i32, h: i32) {
            // SAFETY: 在所属线程调整本测试窗口，不显示或激活。
            assert_ne!(
                unsafe {
                    SetWindowPos(
                        self.0,
                        null_mut(),
                        0,
                        0,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    )
                },
                0
            );
        }

        fn check(&self, w: i32, h: i32, diameter: i32) {
            // SAFETY: 仅释放测试自有的区域和副本，不接管已传给系统的区域。
            unsafe {
                let copy = CreateRectRgn(0, 0, 0, 0);
                let expected = CreateRoundRectRgn(0, 0, w + 1, h + 1, diameter, diameter);
                let kind = GetWindowRgn(self.0, copy);
                let mut bounds = RECT::default();
                GetRgnBox(copy, &mut bounds);
                let equal = EqualRgn(copy, expected);
                DeleteObject(copy);
                DeleteObject(expected);
                assert_eq!(kind, COMPLEXREGION);
                // 独立核对实际像素边界，尤其不能漏掉右边和底边。
                assert_eq!(
                    (bounds.left, bounds.top, bounds.right, bounds.bottom),
                    (0, 0, w, h)
                );
                assert_ne!(equal, 0, "期望直径 {diameter}px");
            }
        }
    }

    #[test]
    fn native_region_tracks_real_resize_dpi_and_maximize_restore() {
        let main = HiddenWindow::new(Surface::Main, 1.0);
        main.check(320, 240, 16);
        main.resize(411, 273);
        main.check(411, 273, 16);
        // SAFETY: 测试窗口同步处理消息，建议矩形在调用期间有效。
        unsafe {
            let hwnd = main.0;
            let rect = RECT {
                left: 0,
                top: 0,
                right: 411,
                bottom: 273,
            };
            SendMessageW(
                hwnd,
                WM_DPICHANGED,
                144 | (144 << 16),
                (&raw const rect) as isize,
            );
            main.check(411, 273, 24);
            SendMessageW(hwnd, WM_SIZE, SIZE_MAXIMIZED as usize, 0);
            assert_eq!(GetWindowRgnBox(hwnd, &mut RECT::default()), RGN_ERROR);
            assert!(native::permits_hit(hwnd, 1, 1));
            SendMessageW(hwnd, WM_SIZE, SIZE_RESTORED as usize, 411 | (273 << 16));
            main.check(411, 273, 24);
        }
    }

    #[test]
    fn reused_tray_windows_fit_fractional_dpi_and_changing_content() {
        let hover = HiddenWindow::new(Surface::Hover, 1.5);
        hover.resize(561, 780);
        hover.check(561, 780, 54);
        hover.resize(561, 390);
        hover.check(561, 390, 54);

        let menu = HiddenWindow::new(Surface::TrayMenu, 1.25);
        menu.resize(365, 280);
        menu.check(365, 280, 35);
        menu.resize(365, 401);
        menu.check(365, 401, 35);
    }

    #[test]
    fn clipped_corners_do_not_keep_tray_windows_open() {
        for surface in [Surface::Hover, Surface::TrayMenu] {
            let window = HiddenWindow::new(surface, 1.5);
            window.resize(403, 271);
            for (x, y) in [(1, 1), (401, 1), (1, 269), (401, 269)] {
                assert!(!native::permits_hit(window.0, x, y), "透明角 ({x}, {y})");
            }
            for (x, y) in [(0, 135), (402, 135), (201, 0), (201, 270)] {
                assert!(native::permits_hit(window.0, x, y), "可见边缘 ({x}, {y})");
            }
        }
    }

    #[test]
    fn native_tray_radii_match_shell_tokens() {
        let css = include_str!("../../src/shell.css");
        let win10 = OsVersion::new(10, 0, 0, 19045);
        for (surface, token) in [
            (Surface::Hover, "--qt-radius-lg"),
            (Surface::TrayMenu, "--qt-radius-md"),
        ] {
            let px = surface.win10_radius(win10, false).unwrap();
            assert!(
                css.contains(&format!("{token}: {px}px;")),
                "{token} 与原生圆角不一致"
            );
        }
    }

    #[test]
    fn only_windows_10_clients_get_custom_window_corners() {
        for (surface, radius) in [
            (Surface::Main, 8),
            (Surface::Hover, 18),
            (Surface::TrayMenu, 14),
        ] {
            for build in [10240, 19045] {
                let win10 = OsVersion::new(10, 0, 0, build);
                assert_eq!(surface.win10_radius(win10, false), Some(radius));
                assert_eq!(surface.win10_radius(win10, true), None);
            }
            for build in [22000, 22631, 26200] {
                assert_eq!(
                    surface.win10_radius(OsVersion::new(10, 0, 0, build), false),
                    None
                );
            }
            assert_eq!(
                surface.win10_radius(OsVersion::new(6, 3, 0, 9600), false),
                None
            );
        }
    }
}
