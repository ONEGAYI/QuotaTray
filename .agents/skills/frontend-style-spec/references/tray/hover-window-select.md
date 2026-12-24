# 托盘悬停面板多窗口直接点选（HoverPanel UsageWindows / HoverRowMetrics）

> 组件粒度：`HoverPanel.tsx` 中的 `UsageWindows`、`TrayWindowRing`、`TargetRing` 与列表指标行 `.qt-hover-metric`。
> 条目按 ID 排列；索引与维护规则见 [SKILL.md](../../SKILL.md)。

## T-017 悬停面板多窗口默认托盘取向点选

**状态**：草案（2026-11-30）。

**标准样式**（以同源圆环建立「圆环 = 托盘显示」心智模型，零说明长文）：

- **单窗口门控**：窗口数 `≤ 1` 时通常静态展示；已有选择未命中时，保留唯一剩余窗口的点选入口。
- **详情抽屉**：只在滑动期间变换；打开后 `transform: none`，不常驻 `will-change: transform`，避免分数缩放下整层文字被再次采样。抽屉标题、状态与模型字段 12px，账户名 13px；详情和单账户共用的窗口读数 12px，行内重置时间 11px。
- **抽屉 / 单账户的可选窗口行（`.qt-hover-usage.is-selectable`）**：
  - 使用 `role="radiogroup"` + `role="radio"` / `aria-checked`，圆角 `--qt-radius-sm`，内边距 `7px 9px`，焦点环遵循 T-003。
  - Tab 进入选中项；没有选中项时进入首个可选项，不触发选择。方向键循环切换，Enter / Space 确认。写入在途保留焦点、阻止重复提交。可计算额度的窗口都能点选，临时 ID 仅在本次结果中匹配。
  - 自动显示的首窗也能点选固定；只有再次点击已保存的同一窗口才不提交。
  - **已选 ID 未命中**：保留原选择，圆环仅留底槽和空值占位；列表不高亮其他窗口。原 ID 再次可用时恢复原窗口。
  - 压缩态单账户仍保留多窗口选择器，通过内容区滚动到达；峰谷卡和页脚沿用压缩态隐藏规则。
  - **激活态（`.is-selected.is-target-active`，条目为托盘目标 `on`）**：浅强调底 `color-mix(in srgb, var(--qt-accent) 9%, transparent)`、边框 `color-mix(in srgb, var(--qt-accent) 26%, transparent)`；左侧 12×12 同心迷你圆环取 `--qt-accent-strong`，进度条满饱和 `--qt-accent`。
  - **待命态（`.is-selected.is-standby`，条目非托盘目标 `off`）**：柔和底 `--qt-surface-soft`、边框 `--qt-border-strong`；迷你圆环取 `--qt-text-soft`，进度条 `color-mix(in srgb, var(--qt-accent) 72%, var(--qt-text-soft))`。
  - **未选态（`.is-dimmed`）**：透明底、进度条 `opacity: .38`（hover 时回升 `.72`）；左侧迷你圆环平时 `opacity: 0; transform: scale(.82)`，hover / focus-visible 淡入为 `opacity: .55; transform: scale(1)` 提示可点选。
- **多条目列表指标行（`.qt-hover-metric`）**：仅当该行窗口数 `> 1` 时，在默认窗口标签左侧渲染 8×8 同心迷你圆环（`on` 用 `--qt-accent`，`off` 用 `--qt-text-soft`），其余行挂 `.is-secondary` 柔和降权（保留 `.is-alert` 警示色可读性）。
- 已有读数的列表行正在刷新时，在副标题前显示「刷新中…」，保留金额、选窗与原状态徽章。
- **因果动效**：
  - `.qt-hover-ring-value` 与 `.qt-hover-target-value` 弧长变更走 `--qt-dur-3` 缓动过渡。
  - 抽屉内切窗同时触发 `TargetRing` 外扩描边脉冲 `.qt-hover-target-pulse`（`--qt-dur-4`）。
  - `prefers-reduced-motion: reduce` 统一关闭上述过渡与脉冲动画。

**Windows 右键菜单**（T-017，草案）：独立非激活窗口，与悬停面板互斥，右键再点、外部按下或 Esc 关闭。仅「打开主窗口」主动切换焦点。客户区宽 292px、操作行最小高度 38px，正文 14px、辅助 12px、图标 16px。按实际非客户区尺寸补足窗口外框，常规主菜单无需滚动；主菜单显示当前窗口的读数，其他读数和定价从摘要进入原位二级页查看，仅在二级页列表内滚动。图标显示以原位二级页选择来源，自动模式与实际供数账户分别标记。使用主题表面、强调与危险令牌；支持静止和减少动态偏好。

**实现机制**：

- Windows 10 原生圆角（2026-12-24）：悬停窗离开判定与菜单外部按下以实际裁切区域为准；透明角算外部，可见边缘算内部，托盘图标仍按原矩形判定。
- 名称截断由内层 `.qt-hover-usage-title` 承担；透明度和缩放只作用于迷你圆环的 SVG。
- 悬停迷你圆环或键盘聚焦窗口行时，按 T-001 的配色、字号与动效显示提示。气泡置于滚动区之外，左对齐、最大宽 250px、距锚点 7px；首行与贴近滚动区上缘的行有空间时向下，其余向上。滚动时跟随锚点，锚点离开可视区即隐藏。

**禁止**：

- 禁止使用原生 `title=` 属性（见 T-001）。
- 禁止写死 hex / rgba 颜色（见 DT-001）。

**代码锚点**：`apps/quota-desktop/src/components/HoverPanel.tsx`（`TrayWindowRing`、`UsageWindows`、`TargetRing`）、`apps/quota-desktop/src/index.css`（`.qt-hover-usage.is-selectable`、`.qt-hover-target-pulse`、`.qt-hover-metric-ring`）。
