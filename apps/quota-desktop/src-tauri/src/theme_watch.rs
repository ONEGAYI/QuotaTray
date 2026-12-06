//! 托盘主题不依赖主窗：Windows 冷启动读取应用主题，并在注册表变化时重算。
use crate::state::AppState;
use tauri::AppHandle;

pub(crate) fn resolve_theme_dark(theme_setting: &str, system_dark: bool) -> bool {
    match theme_setting {
        "dark" => true,
        "light" => false,
        _ => system_dark,
    }
}

#[cfg(any(windows, test))]
fn apps_use_light_theme_to_dark(dword: Option<u32>) -> bool {
    dword == Some(0)
}

#[cfg(windows)]
const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

#[cfg(windows)]
fn open_personalize() -> std::io::Result<winreg::RegKey> {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).open_subkey(PERSONALIZE)
}

pub(crate) fn resolve_current_dark(setting: &str) -> bool {
    resolve_with_fallback(setting, false)
}

fn resolve_with_fallback(setting: &str, fallback: bool) -> bool {
    // 显式档无需访问注册表。旧窗口的有效推送在系统值不可读时仍可补位。
    #[cfg(windows)]
    let fallback = match setting {
        "dark" | "light" => fallback,
        _ => open_personalize()
            .ok()
            .and_then(|key| key.get_value("AppsUseLightTheme").ok())
            .map_or(fallback, |dword| apps_use_light_theme_to_dark(Some(dword))),
    };
    resolve_theme_dark(setting, fallback)
}

/// 非 Windows 继续接收窗口推送；没有系统监听或额外的托盘副作用。
#[cfg(not(windows))]
pub(crate) fn sync_resolved_theme(_app: &AppHandle, _state: &AppState) -> bool {
    false
}

#[cfg(windows)]
pub(crate) fn sync_resolved_theme(app: &AppHandle, state: &AppState) -> bool {
    sync_with_fallback(app, state, false)
}

#[cfg(windows)]
pub(crate) fn sync_with_fallback(app: &AppHandle, state: &AppState, fallback: bool) -> bool {
    let changed = {
        let settings = state.settings.read().unwrap();
        let mut current = state.resolved_theme.write().unwrap();
        let dark = resolve_with_fallback(&settings.theme, fallback);
        std::mem::replace(&mut *current, dark) != dark
    };
    if changed {
        crate::tray::rebuild(app, state);
    }
    changed
}

#[cfg(not(windows))]
#[cfg_attr(mobile, allow(dead_code))]
pub(crate) fn spawn(_app: AppHandle) {}

#[cfg(any(windows, test))]
fn retry_delay(attempt: usize) -> std::time::Duration {
    std::time::Duration::from_secs(match attempt {
        0 => 5,
        1 => 15,
        _ => 60,
    })
}

#[cfg(windows)]
pub(crate) fn spawn(app: AppHandle) {
    if let Err(e) = std::thread::Builder::new()
        .name("tray-theme".into())
        .spawn(move || {
            let mut attempt = 0usize;
            while let Err(e) = watch(&app, || attempt = 0) {
                let delay = retry_delay(attempt);
                log::warn!(
                    "Windows 系统主题监听暂不可用，{} 秒后重试：{e}",
                    delay.as_secs()
                );
                std::thread::sleep(delay);
                attempt = attempt.saturating_add(1);
            }
        })
    {
        log::warn!("无法启动系统主题监听：{e}");
    }
}

#[cfg(windows)]
fn watch(app: &AppHandle, mut registered: impl FnMut()) -> std::io::Result<()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use tauri::Manager;
    use windows_sys::Win32::{
        Foundation::{ERROR_SUCCESS, WAIT_OBJECT_0},
        System::{
            Registry::{REG_NOTIFY_CHANGE_LAST_SET, RegNotifyChangeKeyValue},
            Threading::{CreateEventW, INFINITE, WaitForSingleObject},
        },
    };

    let key = open_personalize()?;
    // 自动复位事件。先挂下一次通知再读取现值，覆盖启动和两次通知之间的变更。
    let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if event.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // 安全性：非空句柄由 CreateEventW 新建，仅由 OwnedHandle 关闭一次。
    let event = unsafe { OwnedHandle::from_raw_handle(event) };
    let state = app.state::<AppState>();
    loop {
        // 安全性：注册键与事件句柄在本次注册、休眠和重装期间均存活。
        let err = unsafe {
            RegNotifyChangeKeyValue(
                key.raw_handle(),
                0,
                REG_NOTIFY_CHANGE_LAST_SET,
                event.as_raw_handle(),
                1,
            )
        };
        if err != ERROR_SUCCESS {
            return Err(std::io::Error::from_raw_os_error(err as i32));
        }
        registered();
        if state.settings.read().unwrap().theme == "system" {
            sync_resolved_theme(app, &state);
        }
        if unsafe { WaitForSingleObject(event.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
            return Err(std::io::Error::last_os_error());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 显式设置优先；系统档和未知值都跟随原生深浅色。
    #[test]
    fn round2_registry_retry_is_bounded_and_never_spins() {
        let delays = [0, 1, 2, 3, usize::MAX].map(|attempt| retry_delay(attempt).as_secs());
        assert_eq!(delays, [5, 15, 60, 60, 60]);
    }

    #[test]
    fn explicit_theme_overrides_system_and_unknown_follows_it() {
        for system in [false, true] {
            assert!(resolve_theme_dark("dark", system));
            assert!(!resolve_theme_dark("light", system));
            assert_eq!(resolve_theme_dark("system", system), system);
            assert_eq!(resolve_theme_dark("", system), system);
        }
        assert!(apps_use_light_theme_to_dark(Some(0)));
        for value in [Some(1), Some(7), None] {
            assert!(!apps_use_light_theme_to_dark(value));
        }
    }
}
