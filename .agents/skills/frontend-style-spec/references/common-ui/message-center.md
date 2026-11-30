# 消息中心（MessageCenter / 标题栏铃铛下拉 + 移动顶部应用栏入口）

> 组件粒度：`MessageCenter.tsx`，index.css 的 `qt-msg-*`。
> 索引见 [SKILL.md](../../SKILL.md)。

## T-009 消息中心（铃铛 + 红点 + 点击展开面板）

**标准样式**（2026-08-28 草案，随静默安装改造引入；2026-08-30 增移动形态
与新消息类型；2026-09-26 #132 增恢复卡片与跨重启待展示消息；
2026-09-27 增卡片级关闭与恢复消息自动退场）：

- 触发钮：复用 `qt-icon-btn`（常规 34px / sm 圆角档）+ `qt-titlebar-menu-anchor`
  锚定（与语言/主题菜单同构）；tooltip 走 `IconButton` label 机制。
- 红点：`danger` 实心圆点 8px，绝对定位于触发钮右上角（offset 7px），药丸
  直写不入圆角档位（对齐 DT-002 药丸例外）；仅在有未读消息时渲染。
- 面板：复用 `DropdownMenu`（外点关闭）+ 定制类 `qt-msg-panel`——
  `qt-dropdown` 基础上放宽至 280px；圆角 / 边框 / 阴影随 `qt-dropdown`
  （md 档，见 DT-002）不变。
- 消息卡片：面板内一条消息一块；标题行（text）+ 说明行（text-soft，
  12px）+ 动作按钮（`qt-btn secondary` 小号）+ 后果提示行（text-faint，
  12px）。卡片间距 8px，以 `border` 色分隔（不引入新色）。**卡片级关闭**
  （2026-09-27）：每张卡片右上角 × 钮（`qt-icon-btn` + `qt-msg-dismiss`
  迷你档 22px / xs 圆角，默认 text-faint 弱化、悬停提升——尺寸分档仿
  console-btn T-004 先例），所有 kind 通用；关闭只表达「本会话不再展示」，
  同 id 消息重播（update-ready 重启探测、low-balance 状态回归）照常
  重新入列并点亮红点。
- 空态：面板内居中文本（text-faint，12px），不另起空态卡（T-006 的
  empty-state 面向视图级，面板级轻量文本豁免）。
- 已读语义：打开面板即全量已读（红点消失）；消息为会话级内存态，
  不持久化——**例外（2026-09-26 #132）**：恢复消息（balance-recovered）
  有跨重启待展示通道，Android 后台 Worker 触发的恢复事件落盘
  `alert_state.json`。前端启动或恢复可见时，经 `set_app_foreground` 一次
  接管盘上恢复消息和本进程尚未送达的有效余额边沿（低额或恢复），
  按条目入列并点亮未读红点。同进程恢复及前台查询产生的余额消息，即使已发
  系统通知，也保留原序号用于替换消息中心的旧状态；迟到的移交不能覆盖较新的实时消息。
- **恢复消息自动退场**（2026-09-27）：balance-recovered 是一次性事件
  消息，不再常驻整个会话——App 层 60s tick 调 `pruneRecovered`（纯函数，
  见 `messageCenterView.ts`）按两条规则移除：其一，卡片已读且该条目快照
  `at` 晚于卡片 `at`（快照仅在成功查询时更新，即「已读 + 又一次成功
  查询」的硬证据，恢复事件本身那一轮不算）；其二，入列达到 24h TTL
  （≥，与已读无关，从不打开面板的用户同样生效）。tick 直取后端共享
  结果表现值（get_snapshots 内存读）——不走启动首屏的 ["snapshots"]
  查询缓存，其 at 恒为启动时刻，判据会恒不成立。启动补读入列时先
  淘汰 TTL 已过期的历史事件。被移除消息的已读标记由收敛 effect
  派生剔除。low-balance 是状态消息（互斥替换天然退场）、update-*
  是单例消息，均不受退场规则影响。

**消息类型**（按 kind 分支渲染，事件源头按平台分流——UI 不做平台判定）：

- `update-ready`（仅桌面产生）：安装包已下载，「现在安装」直调静默安装；
- `update-available`（仅移动产生）：检测到新版本（无自动下载），按钮
  「查看更新」跳设置·更新页（`onViewUpdates` prop，面板随跳转收起）；
- `low-balance`（两端）：某条目任一窗口已用百分比达阈值，纯展示无按钮；
- `balance-recovered`（两端，2026-09-26 #132）：先前低额度的条目所有
  百分比窗口剩余达恢复阈值，纯展示无按钮；卡片标题「额度已恢复」、
  正文写明条目名与剩余比例。
- **条目级余额组**（#132）：low-balance 与 balance-recovered 反映同一
  条目的互斥状态，同条目只保留最新一张卡片——恢复卡片替换过时的
  低额度卡片（替换后作为新消息未读，红点点亮），再入低额度时反向
  替换；两种 kind 合并计入上限 5 条（超限丢最旧），其余 kind 每类
  仅留最新一条。

**实现机制**：消息列表与已读集合由 App 级 state 持有、props 下传
`TitleBar` / `MobileTopBar` → `MessageCenter`；`update-ready` /
`update-available` / `low-balance` / `balance-recovered` 四个后端事件驱动
入列（合并语义见 `messageCenterView.ts` 的 `mergeMessage`，余额组替换
见 `balanceGroupKey`）；回前台由 `api.setAppForeground` 接管待展示的余额
消息，与实时余额事件进入同一去重入口。安装动作直调
`api.installUpdate()`——卡片文案已明示「退出并自动重启」后果，点击即
确认，不再叠加系统 confirm（与设置页安装按钮的 confirm 入口语境不同）。

**移动形态**（2026-08-30 引入，T-010/T-011 联动；同日真机截屏回归修订定位与层叠）：

- 入口挂 `MobileTopBar` 动作区（消息、设置、添加三个常显动作），
  铃铛命中区随 `.qt-mobile-topbar .qt-icon-btn` 44px 规则覆盖；
- 面板贴 44px 按钮下缘（`top: 48px`）；**右缘以 `right: -96px` 负偏移
  对齐动作区右缘**（= 铃铛右侧 gap4 + 设置钮 44 + gap4 + 加号钮 44，
  动作区按钮增减须同步此值）——铃铛是动作区最左按钮，`right: 0` 会把
  280px 面板推出屏幕左缘（2026-08-30 真机截屏实证）；宽度
  `min(280px, 100vw - 28px)` 防小屏溢出；面板内按钮 `min-height: 44px`；
  **卡片关闭钮豁免**（2026-09-27）：topbar 的 44px 规则会波及面板内
  关闭钮（DOM 面板在 topbar 内），移动端经
  `body.qt-mobile-runtime .qt-msg-panel .qt-msg-dismiss` 放大到 28px
  兼顾触摸命中区；
  红点沿用桌面样式；
- **层叠**：`.qt-mobile-topbar` 持 `position: relative; z-index: 40`
  ——topbar 的 `backdrop-filter` 使其成为层叠上下文，不显式抬升时
  面板 `z-index: 60` 被困其中，内容区 `position: relative` 的卡片会
  盖住面板（同日真机截屏实证）。**取 40 而非桌面标题栏的 60**：
  移动端全屏弹窗遮罩（`.qt-dialog-backdrop` z-50）必须盖住 topbar
  （弹窗 header 与 topbar 几何重叠，topbar 在上会劫持关闭按钮点击），
  40 > 内容卡片（auto）、< 遮罩 50；桌面标题栏 60 在遮罩之上是窗口
  控件的刻意设计，移动端无此需求（review 轮登记口径）；
- 外点关闭依赖 WebView 触摸合成 `mousedown`（模拟器已列实证项，
  契约由 `mobile-style.contract.mjs` 锁定）。

**禁止**：红点自选红色（必须 `var(--qt-danger)`）；面板宽度照抄
`qt-dropdown` 160px（消息卡片需要更宽）或擅自偏离登记宽度 280px
（调整宽度须同步修改本条目登记值；移动端 `min()` 收窄是登记宽度
的小屏下限，不算偏离）。

**例外与豁免**：无。

**代码锚点**：`MessageCenter.tsx`、`messageCenterView.ts`；
`index.css` 的 `.qt-msg-dot` / `.qt-msg-panel` / `.qt-msg-card`；
移动覆盖规则与 `mobile-style.contract.mjs`。
