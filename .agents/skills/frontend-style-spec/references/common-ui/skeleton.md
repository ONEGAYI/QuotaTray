# T-019 闪光骨架屏（Shimmer Skeleton）

**状态**：草案（2026-12-06）。适用于主窗与托盘悬停窗首次等待内容时；查询已有结果时保留原内容，空列表和错误仍走 [T-006](empty-state.md)。

## 首帧与真实内容共用布局

- **多账户悬停窗**：保留品牌与两枚动作图标的位置。列表复用 `.qt-hover-row` 的三列：38px 圆角头像、名称与副标题、右对齐的两条指标。行间按真实列表分隔；紧凑态只画两行。
- **单账户悬停窗**：头部下方并排放置两个选择器；主读数与 48px 空心圆环相对，下方用细槽预留额度窗口的进度位置。紧凑态保留选择器、主读数和一条窗口进度，省去状态行。两种模式均仅在非紧凑态保留页脚。
- **主窗**：桌面沿用 45px 标题栏、页签与操作区；Android 沿用 [T-011 移动壳层](../mobile/layout.md) 的顶部应用栏与底部导航，不画桌面窗口控制和顶部页签。账户页预留三张卡片（常规主行最小高 98px），统计页预留一张曲线卡，以图头、网格与图例辨认页面，不画虚构的余额、趋势或百分比。

悬停窗收到列表且没有启用账户时直接显示空态；仅快照读取失败时，仍等账户列表返回。
账户列表或统计正文仍未就绪时，Android 在移动导航壳内沿用同款卡片或曲线骨架。每页仅在用户实际看到该页骨架后淡入一次；切回已显示的页面不再淡入。
桌面账户页已有条目时，首份本地结果表或快照返回（或读取失败）再撤掉卡片骨架，不等待平台网络查询。

## 颜色、动效与辅助技术

- 遵循 [DT-001–DT-004](../design-tokens/tokens.md)：壳层、卡面和分隔线沿用现有明暗成对的 `--qt-*` 令牌；骨架底纹与扫光用 `color-mix(in srgb, var(--qt-*) N%, transparent)` 派生，禁写固定 hex / rgba，也不借用固定品牌底色。块、控件和卡片的圆角按用途取 `--qt-radius-*` 五档；文字条、进度槽和圆环用 `999px` 药丸。
- 骨架本身首帧直接可见。扫光是独立的业务长动画（`1.35s linear infinite`），只移动高光，不改变占位尺寸。数据就绪时替换骨架，给**真实内容**挂 `.qt-skeleton-reveal`，用 `--qt-dur-2` 淡入。开启 `prefers-reduced-motion: reduce` 时移除扫光与入场动画，只留静态柔和底纹，内容直接出现。
- 容器标 `aria-busy="true"`；纯装饰骨架块标 `aria-hidden="true"`。不生成可聚焦或可点击的假控件，不使用原生 `title=`（见 [T-001](tooltip.md)）。

**代码锚点**：`apps/quota-desktop/src/components/Skeleton.tsx` 导出 `parseBootSurfaceHints`、`applyInitialThemeClass`、`HoverPanelSkeleton` 和 `MainWindowSkeleton`。首次渲染前在外部模块入口同步应用 URL 主题；无主题参数的静态窗口沿用本机缓存的显式偏好，系统档或缓存不可读时跟随系统。主题上下文以同一初始值接手；不在 `index.html` 内联脚本。样式见 `apps/quota-desktop/src/index.css` 的 `.qt-skeleton-block`、`qt-skeleton-shimmer` 与 `.qt-skeleton-reveal`。
