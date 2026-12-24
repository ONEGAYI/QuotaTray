//! quota-desktop 桌面端（Tauri 2）：主进程入口。
//!
//! 职责（GUI-spec §1：GUI 是薄层，业务在 core）：
//! - 组装 Tauri：单实例（首位注册）、自启、托盘、悬停浮窗、窗口事件、IPC 命令；
//! - 初始化 [`AppState`]（保险库 / 引擎 / 设置 / 快照恢复）；
//! - 桌面主窗按需创建，关闭释放 WebView；托盘与后台会话继续运行。

#[cfg(target_os = "android")]
mod apk_install;
/// Android 后台刷新编排核（WorkManager Worker 经 JNI 调入；C 项）。
/// 无条件编译：决策/组装纯函数全平台参与 host 单测（内部 android mod
/// 才是 cfg android——lib 级门禁会让测试门（not android）与模块门
/// （android）交集为空，纯函数测试变死代码，审查 M2）。
mod background;
pub(crate) mod catalog_sched;

/// 低额度/恢复提醒的跨重启持久化状态（#132：低额度登记镜像 + 待展示
/// 恢复消息队列）。无条件编译：纯磁盘操作全平台参与 host 单测，
/// 前台命令路径与 Android Worker 均消费。
mod alert_state;
/// 自定义头像的上传规整（解码/缩放/重编码）；纯函数全平台参与单测。
pub(crate) mod avatar_import;
mod commands;
mod github_auth_ctl;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod hover_panel;
#[cfg(any(target_os = "android", target_os = "ios"))]
#[path = "hover_panel_mobile.rs"]
mod hover_panel;
mod i18n;
#[cfg(desktop)]
mod main_window;
mod message_center;
/// Android 系统通知设置页 JNI 桥（消息中心二阶）。
#[cfg(target_os = "android")]
mod notification_android;
mod poll_sched;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod ring;
mod settings;
mod snapshot;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod startup;
mod startup_builder;
mod state;
mod theme_watch;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod tray;
#[cfg(any(target_os = "android", target_os = "ios"))]
#[path = "tray_mobile.rs"]
mod tray;
#[cfg(windows)]
mod tray_menu;
mod update_ctl;
mod update_download;
mod webdav;
mod webview_memory;
#[cfg(desktop)]
mod window_corners;

use quota_core::{RuntimeMode, SecretStore};
use tauri::Manager;

#[cfg(desktop)]
use main_window::request_app_exit;
#[cfg(mobile)]
fn request_app_exit(app: &tauri::AppHandle) {
    app.exit(0);
}

/// 数据目录调试参数：`--data-dir <path>` 覆盖 `~/.quotatray`（烟测隔离用）。
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn parse_data_dir() -> Option<std::path::PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--data-dir" {
            return args.next().map(std::path::PathBuf::from);
        }
    }
    None
}

/// 便携显式参数：`--portable` 选择 exe 旁 `Data/`（与 `--data-dir` 同现
/// 时后者赢——烟测沙箱保持安装态，优先级契约见 core::runtime）。
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn parse_portable_flag() -> bool {
    std::env::args().skip(1).any(|arg| arg == "--portable")
}

/// 解析运行形态：exe 旁 `portable.marker` 自动检测（无显式参数时）。
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn resolve_runtime_mode() -> Result<RuntimeMode, String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .ok_or_else(|| "无法定位可执行文件所在目录".to_string())?;
    Ok(quota_core::resolve_mode(
        parse_data_dir(),
        parse_portable_flag(),
        &exe_dir,
    ))
}

fn runtime_mode_for_app(
    app: &tauri::AppHandle,
    _startup_mode: &RuntimeMode,
) -> Result<RuntimeMode, String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let root = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("无法定位应用私有数据目录：{e}"))?;
        Ok(RuntimeMode::Installed {
            data_dir: Some(root),
        })
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = app;
        Ok(_startup_mode.clone())
    }
}

/// 主线程装配原生托盘和后台调度；桌面窗口只由各自的打开请求创建。
fn setup_surfaces(app: &tauri::AppHandle) -> Result<(), String> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        // 托盘首屏即渲染快照（消除重启空窗）
        let state = app.state::<state::AppState>();
        tray::create(app, &state).map_err(|e| format!("托盘初始化失败：{e}"))?;
        state
            .commit_guard
            .with_config_write(|| poll_sched::reload(app, &state));
        theme_watch::spawn(app.clone());
        webdav::spawn(app.clone());
        // 更新检测轮询调度：spawn 后立即首次判定，「启动时检测」由首判覆盖
        update_ctl::spawn_scheduler(app.clone());
    }
    // 定价目录跨端共用周期入口；移动端在后台不执行 tick。
    catalog_sched::spawn(app.clone());
    // Android：创建系统通知渠道（消息中心二阶）。渠道名用户可见（系统
    // 设置里展示），按当前语言取文案；创建幂等（Android 同 id 渠道
    // 重复创建即更新名称）。语言后续变更不改已建渠道名（重建需卸载重装，
    // 不值得——渠道名非关键信息）。
    #[cfg(target_os = "android")]
    {
        use crate::update_ctl::MESSAGES_CHANNEL_ID;
        use tauri_plugin_notification::{Channel, Importance, NotificationExt};
        let lang = {
            let state = app.state::<state::AppState>();
            crate::i18n::Lang::parse(&state.settings.read().unwrap().language)
        };
        let channel = Channel::builder(MESSAGES_CHANNEL_ID, lang.notification_channel_name())
            .importance(Importance::Default)
            .build();
        if let Err(e) = app.notification().create_channel(channel) {
            // 非关键：渠道创建失败仅表现为通知走默认渠道或缺声光效果
            log::warn!("通知渠道创建失败：{e}");
        }
        // 后台刷新调度同步（C 项）：应用启动时按当前设置注册/取消
        // WorkManager 周期任务——安装后开开关即生效、升级后注册不丢；
        // 设置变更路径由 persist_settings 同步。失败仅日志。
        crate::background::schedule_background_work(&app.state::<state::AppState>());
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let _ = app;
    Ok(())
}

/// setup 完成段：正常启动路径（setup 回调内、已在主线程）同步装配。
fn finish_setup(
    app: &tauri::AppHandle,
    state: state::AppState,
) -> Result<(), Box<dyn std::error::Error>> {
    app.manage(state);
    setup_surfaces(app).map_err(Into::into)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn activate_main(app: &tauri::AppHandle) {
    app.state::<main_window::MainWindowLifecycle>()
        .queue_instance_notice();
    let exists = app.get_webview_window(main_window::LABEL).is_some();
    tray::show_main(app);
    if exists {
        let _ = tauri::Emitter::emit_to(app, main_window::LABEL, "instance-already-running", ());
    }
}

#[cfg(desktop)]
fn open_startup_window(app: &tauri::AppHandle, requires_confirmation: bool) -> tauri::Result<()> {
    let activated = app.state::<startup::StartupActivation>().mark_ready();
    if activated {
        app.state::<main_window::MainWindowLifecycle>()
            .queue_instance_notice();
    }
    if activated
        || startup::should_open_main_on_startup(std::env::args().skip(1), requires_confirmation)
    {
        main_window::ensure_main_window(app)?;
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let mode = match resolve_runtime_mode() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let mode = RuntimeMode::Installed { data_dir: None };
    // 滚动 JSONL 日志（非关键基础设施）：目录跟随数据根（安装态
    // `~/.quotatray/logs`、便携态 `Data/logs`）；失败仅告警继续启动。
    // 便携首启门控之前也要装——确认页阶段的异常同样值得留痕，且
    // Data/ 目录此刻可能不存在，由 init_logging 按需创建。已知副作用：
    // 用户在确认页选择退出（拒绝便携初始化）时 `Data/logs` 与空日志
    // 文件残留（几 KB，不含凭据），视为可接受取舍
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if let Ok(paths) = state::DataPaths::new(match &mode {
        RuntimeMode::Portable { root } => Some(root.clone()),
        RuntimeMode::Installed { data_dir } => data_dir.clone(),
    }) && let Err(e) = quota_core::logging::rolling::init_logging(
        &paths.logs(),
        quota_core::logging::rolling::LOG_BASENAME_DESKTOP,
    ) {
        eprintln!("日志初始化失败（继续运行，本进程不留痕）：{e}");
    }
    // 便携形态：WebView2 用户数据（缓存/DOM Storage）定向到 Data/WebView2，
    // 主窗与悬停窗共用——进程级环境变量必须在任何 WebView 创建前设置，
    // 否则数据落到 %LOCALAPPDATA%（便携数据外溢）。目录创建失败仍设置
    // 变量（WebView2 可能自建成功）；若 WebView2 环境最终无法在该目录
    // 创建（如只读介质），窗口创建失败、启动失败——fail-fast 优于把
    // 便携数据静默外溢到系统目录
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if let RuntimeMode::Portable { root } = &mode {
        let webview_dir = root.join("WebView2");
        if let Err(e) = std::fs::create_dir_all(&webview_dir) {
            log::warn!("WebView2 数据目录创建失败（将由运行时自建或回退系统默认）：{e}");
        }
        // 安全性：此刻位于 run() 最开头、Builder 构造之前，Tauri 运行时
        // 尚未 spawn 任何线程，进程内无并发读环境变量者——set_var 的
        // 唯一调用窗口，且必须先于任何 WebView 创建
        unsafe {
            std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", &webview_dir);
        }
    }
    // 便携首启门控：密钥缺失（未初始化）时延后全部状态初始化，
    // 前端确认页通过 confirm_portable_init 补齐；密钥损坏（Err）不进
    // 门控，走正常 init 把带处置指引的错误透给用户
    let pending_portable_init = match &mode {
        RuntimeMode::Portable { root } => {
            quota_core::FileStore::new(quota_core::portable_key_path(root))
                .get()
                .map(|key| key.is_none())
                .unwrap_or(false)
        }
        RuntimeMode::Installed { .. } => false,
    };
    let gate_mode = if pending_portable_init {
        Some(mode.clone())
    } else {
        None
    };
    let context = tauri::generate_context!();
    let builder = startup_builder::prepare(
        tauri::Builder::default(),
        hover_panel::HoverPanelState::default(),
    );
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let builder = builder
        .manage(startup::StartupActivation::default())
        .manage(main_window::MainWindowLifecycle::default())
        // 单实例必须首位注册：第二实例启动即回调后退出。
        // 取舍：插件 Windows 实现是会话命名空间 mutex（{identifier}-sim），
        // 非 spec 提及的 Global\ 跨会话形态——同机同用户单 GUI 的目标场景下
        // 语义等价（官方跨平台实现，D4 决策），跨登录会话双开不在防御范围。
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            startup::activate_existing(argv.iter().skip(1), || {
                // 主窗口可能尚未创建；早到的手动请求等 setup 完成后补发。
                if app.state::<startup::StartupActivation>().request_manual() {
                    // Windows 插件在同步 WM_COPYDATA 栈上回调。先退栈，
                    // 再从线程池投递 UI 任务；各平台都只在主线程查找/建窗。
                    let handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let app = handle.clone();
                        if let Err(e) = handle.run_on_main_thread(move || activate_main(&app)) {
                            log::warn!("无法调度单实例唤起：{e}");
                        }
                    });
                }
            });
        }))
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .arg(startup::AUTOSTART_ARG)
                .build(),
        );
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let builder = builder.plugin(tauri_plugin_fs::init());
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .setup(move |app| {
            let mode = runtime_mode_for_app(app.handle(), &mode)?;
            // Android 数据目录依赖 AppHandle（桌面端已在 run() 顶部装好，
            // init_logging 进程级幂等，此处对桌面是 no-op）
            #[cfg(any(target_os = "android", target_os = "ios"))]
            if let RuntimeMode::Installed {
                data_dir: Some(root),
            } = &mode
                && let Ok(paths) = state::DataPaths::new(Some(root.clone()))
                && let Err(e) = quota_core::logging::rolling::init_logging(
                    &paths.logs(),
                    quota_core::logging::rolling::LOG_BASENAME_DESKTOP,
                )
            {
                log::warn!("日志初始化失败（继续运行，本进程不留痕）：{e}");
            }
            if let Some(mode) = gate_mode {
                // 便携首启：仅托管门控，AppState/托盘/调度器待确认后补齐。
                // HoverPanelState 已由 startup_builder 提前托管，确认页或
                // 普通初始化期间的单实例回调都能安全隐藏悬停窗。
                app.manage(state::BootGate::new(mode));
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                open_startup_window(app.handle(), true)?;
                return Ok(());
            }
            let state = match state::AppState::init(mode.clone()) {
                Ok(state) => state,
                Err(e) => {
                    // release 无控制台，eprintln 用户不可见：致命错误弹窗
                    // 透出（密钥损坏等场景的处置指引写在 FileStore 文案里）
                    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
                    app.dialog()
                        .message(format!(
                            "QuotaTray 启动失败：
{e}"
                        ))
                        .kind(MessageDialogKind::Error)
                        .title("QuotaTray")
                        .blocking_show();
                    return Err(e.into());
                }
            };
            finish_setup(app.handle(), state)?;
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            open_startup_window(app.handle(), false)?;
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            if !tauri::is_dev() && matches!(mode, RuntimeMode::Installed { data_dir: None }) {
                // 安装/升级可能删除执行项；配置中的开启意图不能只靠开关
                // 变化触发。开发宿主、--data-dir 沙箱与便携版不注册自启。
                let enabled = app
                    .state::<state::AppState>()
                    .settings
                    .read()
                    .unwrap()
                    .autostart;
                if let Err(e) = startup::sync_autostart(enabled, enabled, |_| {
                    startup::restore_autostart(app.handle())
                }) {
                    log::warn!("恢复开机自启执行项失败（继续启动）：{e}");
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            #[cfg(desktop)]
            if window.label() == main_window::LABEL {
                match event {
                    tauri::WindowEvent::Moved(_) | tauri::WindowEvent::Resized(_) => {
                        main_window::track_geometry(window)
                    }
                    tauri::WindowEvent::CloseRequested { .. } => {
                        let exit = window
                            .try_state::<state::BootGate>()
                            .is_some_and(|gate| gate.on_close());
                        main_window::save_on_close(window);
                        if exit {
                            main_window::request_app_exit(window.app_handle());
                        }
                        // 不拦截关闭；Tauri 销毁 main，下次按同一 label 重建。
                    }
                    _ => {}
                }
            } else if window.label() == hover_panel::LABEL {
                match event {
                    tauri::WindowEvent::CloseRequested { .. } => {
                        hover_panel::closing(window.app_handle())
                    }
                    tauri::WindowEvent::Destroyed => hover_panel::destroyed(window.app_handle()),
                    _ => {}
                }
            }
            #[cfg(any(target_os = "android", target_os = "ios"))]
            let _ = (window, event);
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_providers,
            commands::write_assist_package,
            commands::resolve_quota_cli_path,
            commands::export_configuration,
            commands::import_configuration,
            commands::inspect_transfer_package,
            commands::upsert_provider,
            commands::set_provider_avatar,
            commands::set_provider_tray_window,
            commands::prepare_provider_avatar,
            commands::remove_provider,
            commands::reorder_providers,
            commands::schedule_reorder_providers,
            commands::clear_all_data,
            commands::list_native_metas,
            commands::catalog_status,
            commands::catalog_update,
            commands::validate_template,
            commands::test_template,
            commands::validate_script,
            commands::test_script,
            webdav::webdav_status,
            webdav::webdav_configure,
            webdav::webdav_disable,
            webdav::webdav_sync,
            commands::query_provider,
            commands::get_provider_state,
            commands::get_provider_states,
            commands::get_querying_providers,
            message_center::get_message_center_state,
            message_center::mark_message_center_seen,
            message_center::dismiss_message_center_item,
            commands::get_history,
            commands::get_settings,
            commands::save_settings,
            commands::patch_settings,
            commands::set_resolved_theme,
            commands::get_snapshots,
            commands::get_boot_state,
            commands::take_pending_instance_notice,
            commands::set_main_window_tab,
            commands::confirm_portable_init,
            commands::cancel_portable_init,
            commands::open_update_dir,
            commands::open_data_dir,
            commands::open_logs_dir,
            commands::open_console_url,
            commands::get_update_state,
            commands::check_update_now,
            commands::download_update,
            commands::install_update,
            commands::download_update_to_uri,
            commands::open_downloaded_apk,
            commands::open_install_consent,
            commands::get_github_auth_status,
            commands::start_github_oauth,
            commands::cancel_github_oauth,
            commands::logout_github_oauth,
            commands::open_github_device_url,
            commands::get_notification_permission,
            commands::request_notification_permission,
            commands::open_notification_settings,
            commands::set_app_foreground,
            hover_panel::set_hover_panel_pointer_inside,
            hover_panel::set_hover_panel_busy,
            hover_panel::hide_hover_panel,
            hover_panel::open_main_window,
            #[cfg(windows)]
            tray_menu::tray_menu_snapshot,
            #[cfg(windows)]
            tray_menu::tray_menu_action,
        ])
        .build(context)
        .expect("QuotaTray 启动失败");
    app.run(|app, event| {
        #[cfg(desktop)]
        if let tauri::RunEvent::WindowEvent {
            label,
            event: tauri::WindowEvent::Destroyed,
            ..
        } = &event
            && label == main_window::LABEL
        {
            main_window::destroyed(app);
        }
        #[cfg(desktop)]
        if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
            if code.is_none() && !main_window::exit_allowed(app) {
                api.prevent_exit();
            } else if let Some(main) = app.get_webview_window(main_window::LABEL) {
                // 托盘退出/启动安装包不会先派发主窗 CloseRequested。
                main_window::save_on_close(&main.as_ref().window());
            } else if let Some(state) = app.try_state::<state::AppState>() {
                commands::flush_pending_reorder(app, &state);
            }
        }
        #[cfg(mobile)]
        let _ = (app, event);
    });
}
