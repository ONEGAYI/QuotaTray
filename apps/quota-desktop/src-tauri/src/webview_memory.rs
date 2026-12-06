//! 悬停面板在隐藏保活期内降低 WebView2 内存目标并挂起；热显示前恢复。

#[cfg(any(windows, test))]
mod policy {
    pub(super) enum Transition {
        Showing,
        BusyHidden,
        Hidden,
        Superseded,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum MemoryAction {
        SetLow,
        SetNormal,
        Suspend,
        Resume,
        ShowController,
    }

    pub(super) fn after_delay(scheduled: u64, current: u64, visible: bool) -> Transition {
        if scheduled == current && !visible {
            Transition::Hidden
        } else {
            Transition::Superseded
        }
    }

    pub(super) fn actions(transition: Transition) -> &'static [MemoryAction] {
        use MemoryAction::*;
        match transition {
            Transition::Superseded => &[],
            Transition::Hidden => &[SetLow, Suspend],
            Transition::BusyHidden => &[Resume],
            Transition::Showing => &[Resume, ShowController, SetNormal],
        }
    }
}

#[cfg(desktop)]
pub(crate) use platform::*;

#[cfg(windows)]
mod platform {
    use super::policy::{MemoryAction, Transition, actions, after_delay};
    use crate::hover_panel::{HoverPanelState, LABEL};
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use tauri::{AppHandle, Manager, WebviewWindow};
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL, COREWEBVIEW2_PROCESS_FAILED_KIND,
            COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE, ICoreWebView2,
            ICoreWebView2_3, ICoreWebView2_19, ICoreWebView2Controller,
        },
        ProcessFailedEventHandler, TrySuspendCompletedHandler,
    };
    use windows_core::Interface;

    pub(crate) fn watch_hover_process(window: &WebviewWindow, generation: u64) {
        let app = window.app_handle().clone();
        with_controller(window, move |label, controller| unsafe {
            let Some(view) = checked(label, "CoreWebView2", controller.CoreWebView2()) else {
                return;
            };
            let handler = ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                if let Some(args) = args
                    && checked(
                        LABEL,
                        "ProcessFailedKind",
                        args.ProcessFailedKind(&mut kind),
                    )
                    .is_some()
                    && matches!(
                        kind,
                        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                            | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                            | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE
                    )
                {
                    crate::hover_panel::process_failed(&app, generation);
                }
                Ok(())
            }));
            // 注册寿命与该 COM WebView 一致；闭包不持有窗口或控制器。
            let mut token = 0;
            checked(
                label,
                "add_ProcessFailed",
                view.add_ProcessFailed(&handler, &mut token),
            );
        });
    }

    pub(crate) fn on_hover_shown(window: &WebviewWindow) {
        window
            .state::<HoverPanelState>()
            .memory_generation
            .fetch_add(1, Ordering::SeqCst);
        apply(window, Transition::Showing);
    }

    pub(crate) fn on_hover_busy_hidden(window: &WebviewWindow) {
        apply(window, Transition::BusyHidden);
    }

    pub(crate) fn on_hover_hidden(app: AppHandle, delay: Duration) {
        let ticket = app
            .state::<HoverPanelState>()
            .memory_generation
            .fetch_add(1, Ordering::SeqCst)
            + 1;
        // 只持 AppHandle。短保活配置下，400 ms 到期前窗口可能已被销毁、重建。
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(delay).await;
            let handle = app.clone();
            if let Err(e) = app.run_on_main_thread(move || {
                if let Some(window) = handle.get_webview_window(LABEL)
                    && let Ok(visible) = window.is_visible()
                {
                    let current = handle
                        .state::<HoverPanelState>()
                        .memory_generation
                        .load(Ordering::SeqCst);
                    apply(&window, after_delay(ticket, current, visible));
                }
            }) {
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

    fn apply(window: &WebviewWindow, transition: Transition) {
        let plan = actions(transition);
        if plan.is_empty() {
            return;
        }
        // 所有 COM 接口只在 with_webview 的 UI 线程回调内使用，不跨线程保存。
        with_controller(window, move |label, controller| unsafe {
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
                    }
                    MemoryAction::ShowController => {
                        // 热显示才恢复控制器可见性；隐藏刷新只唤醒脚本。
                        checked(label, "SetIsVisible(true)", controller.SetIsVisible(true));
                    }
                }
            }
        });
    }
}

// 移动端没有托盘窗口；其他桌面平台沿用原显隐行为，不启动后台任务。
#[cfg(all(desktop, not(windows)))]
mod platform {
    use tauri::{AppHandle, WebviewWindow};

    pub(crate) fn on_hover_shown(_: &WebviewWindow) {}
    pub(crate) fn on_hover_hidden(_: AppHandle, _: std::time::Duration) {}
    pub(crate) fn on_hover_busy_hidden(_: &WebviewWindow) {}
}

#[cfg(test)]
mod tests {
    use super::policy::*;
    use MemoryAction::{Resume, SetLow, SetNormal, Suspend};

    #[test]
    fn hover_suspends_only_after_a_current_hidden_check() {
        assert_eq!(actions(after_delay(0, 0, false)), &[SetLow, Suspend]);
        assert_eq!(actions(after_delay(3, 3, false)), &[SetLow, Suspend]);
        assert_eq!(
            actions(Transition::BusyHidden),
            &[Resume],
            "只恢复脚本，不显示控制器"
        );
        assert_eq!(
            actions(Transition::Showing),
            &[Resume, MemoryAction::ShowController, SetNormal]
        );
        // 已重新显示、或显示后又隐藏：旧任务都不能越过新的 400ms 清理期。
        assert!(actions(after_delay(0, 1, true)).is_empty());
        assert!(actions(after_delay(1, 3, false)).is_empty());
        assert!(actions(after_delay(3, 3, true)).is_empty());
    }
}
