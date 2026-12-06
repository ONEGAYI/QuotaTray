# 桌面轮询下沉 Rust，WebView 按需创建与销毁

裁定 2026-12-06（所有者确认）。

此前桌面端启动即持有主窗口（`main`）和悬停面板（`tray-hover`）两个 WebView2 实例。
即使只用托盘，Windows 上 7 个 `msedgewebview2.exe` 进程的私有工作集也合计百余 MB。
主窗口的 React Query 负责账户轮询，销毁主窗就会停掉查询。裁定由 Rust 宿主维持桌面
会话，窗口只在需要显示时创建。

## 阶梯一：按需加载界面，隐藏时减少开销

主窗口与悬停面板按路由拆包；`UsageStatsPage` 随统计页签加载，`EditDialog`、`SettingsDialog`、`AvatarDialog` 和 `GuideViewer` 正文按需加载。普通编辑表单不加载 CodeMirror 或配置指引正文；仅代码子页加载编辑器。
隐藏时暂停界面时钟与非必要的订阅，再显示时校准。

Windows 的 `webview_memory` 用 `ICoreWebView2Controller::SetIsVisible` 同步显隐。
此时主窗还要轮询，隐藏时只降到 `LOW` 内存等级；悬停面板则在 `LOW` 下调用
`TrySuspend`，显示前先 `Resume`。后续仍为保活期的悬停面板保留这条路径。

## 阶梯二：后台会话归 Rust，关闭主窗口即释放 WebView

- **账户轮询**（`poll_sched.rs`）：每个启用条目有独立的 `tokio::sync::watch` 调度循环。
  本次查询结束才计下轮间隔；同一条目、同一代次的手动刷新与轮询共用在途查询。
  `QueryActivity` 用 RAII 守卫广播在途状态，两窗都只读共享结果与状态。
- **托盘主题**（`theme_watch.rs`）：Windows 用 `RegNotifyChangeKeyValue` 监听注册表，
  无需打开窗口，托盘圆环也能跟随系统主题重绘。
- **会话消息中心**（`message_center.rs`）：进程持有低余额、余额恢复与更新卡片；
  标记已读或忽略都在宿主生效，重开主窗仍是同一份消息列表。

桌面 `tauri.conf.json` 的静态窗口列表为空；Android 在 `tauri.android.conf.json` 中
保留静态主窗。`runtimeUiPolicy(platform).backendPolling` 仅在桌面为 `true`，
Android 仍由 React Query 做前台轮询、WorkManager 做后台刷新。

`main_window.rs` 在手动启动或便携首启待确认时创建主窗，正常 `--autostart` 不建主窗。
关闭正常主窗即释放其 WebView2；`RunEvent::ExitRequested` 拦截最后一窗关闭触发的隐式退出。
托盘「退出」和启动更新安装包走统一出口。便携首启分三态：待确认时取消或关窗即退出；
初始化中关窗只标记窗口已关，成功后驻留托盘，失败且未重开则退出；就绪后关窗只释放 WebView。
若便携主密钥与应用状态已就位、托盘却装配失败，不在原进程重试：窗口还在则提示错误后退出，已关则直接退出。

跨上下文的建窗请求（悬停面板「打开主窗口」、单实例 `WM_COPYDATA` 回调）一律异步投递到
主线程，待原回调退栈才建窗，避免在 Windows 同步 IPC 栈内创建 WebView2 时死锁。

`window_geometry.rs` 记录正常态物理外框、最大化意图和上次页签（`accounts` / `usage`）。
关闭时，`settings.rs` 将 `main_window_state` 合并写回本机 `settings.json`，不进
`.qtray-export` 配置迁移包。重开时 Windows 按目标屏的 DWM 阴影换算外框与客户区尺寸；
副屏已拔出或外框越界到标题栏不可用时，以默认尺寸在主屏居中，再恢复最大化意图。

查询仍由 core 执行。安装版主密钥只存系统凭据库与内存，机器主密钥永不导出；配置的
凭据字段只存 AES-GCM 密文，前端不接收明文凭据，编辑仍走只写通道。便携主密钥须经
首启显式确认才写入 `Data/portable.key`，整个 `Data/` 的保密等级等同明文凭据。

## 阶梯三：悬停面板按需冷启动，连续隐藏五分钟后销毁

阶梯三要求启动时不预建 `tray-hover`，由 `hover_panel.rs` 按窗口状态处理悬停。
悬停只显示面板，不触发供应商查询：

- **冷启动**：指针进入托盘区满 120 ms 后才开始建窗。若系统光标位置可读，到点时与显示前均复核光标
  是否仍在托盘区；即使 `tray-icon` 漏发 `Leave`，也能拦住已掠过图标的请求。
- **复用与回收**：Windows 隐藏满 400 ms 后调低内存目标并尝试 `TrySuspend`；连续隐藏满 5 分钟才销毁。
  面板手动刷新在途时，两项均延后。刷新结束且仍隐藏，则从原隐藏时刻补算各自剩余时间，
  已过期的立即复核执行。再次悬停取消回收并直接复用，不等冷启动防抖。
  `QUOTA_HOVER_IDLE_DESTROY_MS` 可覆盖保活时长。

Windows 托盘常驻的稳态要求：正常 `--autostart` 后尚未开窗，或主窗已关闭且悬停面板
已回收时，本应用的 `msedgewebview2.exe` 为 0 个、WebView2 私有工作集为 0 MB。
仅余的 Rust 托盘进程照常轮询，将成功结果写入历史库、保存快照，并重绘托盘圆环与数字。

两窗冷启动都不闪白：建窗时以当前主题的 `--qt-shell` 对应色设置原生底色，同时在 URL
中传入 `theme`；主窗另传 `tab`，悬停面板另传 `mode`、`compact`。外部入口 `main.tsx`
在首次渲染前同步设置 `.dark` 与页面语言，按对应布局显示
[T-019 闪光骨架屏](../../.agents/skills/frontend-style-spec/references/common-ui/skeleton.md)。
数据就绪后淡入真实内容；`prefers-reduced-motion: reduce` 下骨架静止，内容直接出现。

## Considered Options（未采纳）

- 常驻一个隐藏 WebView2，只靠 `TrySuspend`：仍有 6～7 个 Chromium 基础进程。
  阶梯二沙箱自启后第 26 秒仍有 6 个，私有工作集合计 53.01 MB（`0cccf3a`）
- 离开悬停面板立即销毁：短时间反复查看托盘，每次都要重新冷启动
- 新增「悬停窗口回收时间」设置项：回收时长是实现细节，内置 5 分钟并允许测试覆盖即可
- 将 `main_window_state` 纳入配置迁移包：分辨率、DPI 与副屏布局都依赖本机，导入会覆盖目标机布局
- 将 Android 前台轮询一并下沉 Rust：移动端已有前后台切换与 WorkManager 契约，强行统一只会增加风险
- 用原生 GDI/Win32 重写悬停面板：须维护两套多语言、主题和详情抽屉交互，成本高于按需 WebView2 加骨架屏
- 在 `index.html` 内联 `<script>` 提前切换深色：`tauri.conf.json` 的 CSP 禁止内联脚本，改由外部模块入口与原生底色协同

## 修订记录

- 2026-12-06 首裁定（前端拆包与隐藏态降耗 → 桌面后台会话下沉 Rust → 悬停面板按需创建与空闲销毁）。
