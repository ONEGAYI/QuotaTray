//! 桌面窗口显隐与 WebView2 内存策略。

#[cfg_attr(
    not(any(windows, test)),
    allow(dead_code, reason = "非 Windows 不执行 COM，决策仍参与各平台单测")
)]
mod policy {
    #[derive(Clone, Copy)]
    pub(super) enum WindowRole {
        Main,
        Hover,
    }

    pub(super) enum Transition {
        Showing,
        Hidden,
        Superseded,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum MemoryAction {
        None,
        SetLow,
        SetNormal,
        Suspend,
        Resume,
    }

    pub(super) fn after_delay(scheduled: u64, current: u64, visible: bool) -> Transition {
        if scheduled == current && !visible {
            Transition::Hidden
        } else {
            Transition::Superseded
        }
    }

    pub(super) fn actions(role: WindowRole, transition: Transition) -> &'static [MemoryAction] {
        use MemoryAction::*;
        match (role, transition) {
            (_, Transition::Superseded) => &[None],
            (WindowRole::Main, Transition::Hidden) => &[SetLow],
            (WindowRole::Main, Transition::Showing) => &[SetNormal],
            (WindowRole::Hover, Transition::Hidden) => &[SetLow, Suspend],
            (WindowRole::Hover, Transition::Showing) => &[Resume, SetNormal],
        }
    }
}

#[cfg(desktop)]
pub(crate) use platform::*;

#[cfg(windows)]
mod platform {
    use super::policy::{MemoryAction, Transition, WindowRole, actions, after_delay};
    use crate::hover_panel::{HoverPanelState, LABEL};
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use tauri::{AppHandle, Manager, WebviewWindow};
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL, ICoreWebView2, ICoreWebView2_3,
            ICoreWebView2_19, ICoreWebView2Controller,
        },
        TrySuspendCompletedHandler,
    };
    use windows_core::Interface;

    pub(crate) fn on_main_hidden(window: &WebviewWindow) {
        apply(window, WindowRole::Main, Transition::Hidden);
    }

    pub(crate) fn on_main_shown(window: &WebviewWindow) {
        apply(window, WindowRole::Main, Transition::Showing);
    }

    pub(crate) fn on_main_started_hidden(window: WebviewWindow) {
        // Win32 父窗初始不可见时，控制器仍可能报告可见；先同步 DOM，首轮查询后再降内存。
        hide_initial_controller(&window);
        after(window, Duration::from_secs(8), |window| {
            if matches!(window.is_visible(), Ok(false)) {
                on_main_hidden(window);
            }
        });
    }

    pub(crate) fn on_hover_created(window: WebviewWindow) {
        hide_initial_controller(&window);
        // 第零代只属于从未显示过的悬停窗。
        schedule_hover_check(window, 0, Duration::from_secs(3));
    }

    pub(crate) fn on_hover_shown(window: &WebviewWindow) {
        window
            .state::<HoverPanelState>()
            .memory_generation
            .fetch_add(1, Ordering::SeqCst);
        apply(window, WindowRole::Hover, Transition::Showing);
    }

    pub(crate) fn on_hover_hidden(app: AppHandle) {
        if let Some(window) = app.get_webview_window(LABEL) {
            let ticket = app
                .state::<HoverPanelState>()
                .memory_generation
                .fetch_add(1, Ordering::SeqCst)
                + 1;
            schedule_hover_check(window, ticket, Duration::from_millis(400));
        }
    }

    fn schedule_hover_check(window: WebviewWindow, ticket: u64, delay: Duration) {
        after(window, delay, move |window| {
            if let Ok(visible) = window.is_visible() {
                let current = window
                    .state::<HoverPanelState>()
                    .memory_generation
                    .load(Ordering::SeqCst);
                apply(
                    window,
                    WindowRole::Hover,
                    after_delay(ticket, current, visible),
                );
            }
        });
    }

    /// 等待不占 UI 线程；回到 UI 线程才核对显隐和代次，检查与 COM 操作之间不再排队。
    fn after(
        window: WebviewWindow,
        delay: Duration,
        f: impl FnOnce(&WebviewWindow) + Send + 'static,
    ) {
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(delay).await;
            let app = window.app_handle().clone();
            if let Err(e) = app.run_on_main_thread(move || f(&window)) {
                log::warn!("无法调度 WebView2 隐藏态检查：{e}");
            }
        });
    }

    fn checked<T>(label: &str, op: &str, result: windows_core::Result<T>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(e) => {
                log::warn!("WebView2 {label} {op} 失败：{e}");
                None
            }
        }
    }

    fn with_controller(
        window: &WebviewWindow,
        f: impl FnOnce(&str, &ICoreWebView2Controller) + Send + 'static,
    ) {
        let label = window.label().to_owned();
        if let Err(e) = window.with_webview(move |wv| f(&label, &wv.controller())) {
            log::warn!("无法访问窗口 {} 的 WebView2：{e}", window.label());
        }
    }

    fn hide_initial_controller(window: &WebviewWindow) {
        with_controller(window, |label, controller| {
            checked(label, "SetIsVisible(false)", unsafe {
                controller.SetIsVisible(false)
            });
        });
    }

    fn suspend(
        controller: &ICoreWebView2Controller,
        view: &ICoreWebView2,
    ) -> windows_core::Result<()> {
        let suspendable = view.cast::<ICoreWebView2_3>()?;
        let completed = TrySuspendCompletedHandler::create(Box::new(|result, suspended| {
            match result {
                Err(e) => log::warn!("WebView2 悬停窗异步挂起失败：{e}"),
                Ok(()) if !suspended => log::warn!("WebView2 悬停窗未进入挂起态"),
                Ok(()) => {}
            }
            Ok(())
        }));
        unsafe {
            controller.SetIsVisible(false)?;
            suspendable.TrySuspend(&completed)
        }
    }

    fn apply(window: &WebviewWindow, role: WindowRole, transition: Transition) {
        let showing = matches!(transition, Transition::Showing);
        let plan = actions(role, transition);
        if plan == [MemoryAction::None] {
            return;
        }
        // 所有 COM 接口只在 with_webview 的 UI 线程回调内使用，不跨线程保存。
        with_controller(window, move |label, controller| unsafe {
            if matches!(role, WindowRole::Main) {
                // 仅隐藏 Win32 父窗不会改变 document.visibilityState。同步控制器才能让
                // 统计页退场；与 TrySuspend 不同，主窗的账户轮询继续运行。
                checked(label, "SetIsVisible", controller.SetIsVisible(showing));
            }
            let webview = checked(label, "CoreWebView2", controller.CoreWebView2());
            for action in plan {
                match action {
                    MemoryAction::SetLow | MemoryAction::SetNormal => {
                        let level = if *action == MemoryAction::SetLow {
                            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
                        } else {
                            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
                        };
                        if let Some(view) = &webview {
                            checked(
                                label,
                                "SetMemoryUsageTargetLevel",
                                view.cast::<ICoreWebView2_19>()
                                    .and_then(|v| v.SetMemoryUsageTargetLevel(level)),
                            );
                        }
                    }
                    MemoryAction::Suspend => {
                        if let Some(view) = &webview {
                            checked(label, "TrySuspend", suspend(controller, view));
                        }
                    }
                    MemoryAction::Resume => {
                        if let Some(view) = &webview {
                            checked(
                                label,
                                "Resume",
                                view.cast::<ICoreWebView2_3>().and_then(|v| v.Resume()),
                            );
                        }
                        // 即使旧运行时不支持 Resume，也要恢复控制器可见性。
                        checked(label, "SetIsVisible(true)", controller.SetIsVisible(true));
                    }
                    MemoryAction::None => {}
                }
            }
        });
    }
}

// 移动端没有托盘窗口；其他桌面平台沿用原显隐行为，不启动后台任务。
#[cfg(all(desktop, not(windows)))]
mod platform {
    use tauri::{AppHandle, WebviewWindow};

    pub(crate) fn on_main_hidden(_: &WebviewWindow) {}
    pub(crate) fn on_main_shown(_: &WebviewWindow) {}
    pub(crate) fn on_main_started_hidden(_: WebviewWindow) {}
    pub(crate) fn on_hover_created(_: WebviewWindow) {}
    pub(crate) fn on_hover_shown(_: &WebviewWindow) {}
    pub(crate) fn on_hover_hidden(_: AppHandle) {}
}

#[cfg(test)]
mod tests {
    use super::policy::*;
    use MemoryAction::{None, Resume, SetLow, SetNormal, Suspend};
    use WindowRole::{Hover, Main};

    #[test]
    fn main_keeps_polling_even_when_hidden() {
        // 主窗持有账户轮询；普通收托盘与自启隐藏都不能挂起脚本。
        assert_eq!(actions(Main, Transition::Hidden), &[SetLow]);
        assert_eq!(actions(Main, Transition::Showing), &[SetNormal]);
    }

    #[test]
    fn hover_suspends_only_after_a_current_hidden_check() {
        assert_eq!(actions(Hover, after_delay(0, 0, false)), &[SetLow, Suspend]);
        assert_eq!(actions(Hover, after_delay(3, 3, false)), &[SetLow, Suspend]);
        assert_eq!(actions(Hover, Transition::Showing), &[Resume, SetNormal]);
        // 已重新显示、或显示后又隐藏：旧任务都不能越过新的 400ms 清理期。
        assert_eq!(actions(Hover, after_delay(0, 1, true)), &[None]);
        assert_eq!(actions(Hover, after_delay(1, 3, false)), &[None]);
        assert_eq!(actions(Hover, after_delay(3, 3, true)), &[None]);
    }
}
