# GitHub 更新授权区块（GithubAuthSection）

> 组件粒度：`GithubAuthSection.tsx`、`SettingsDialog.tsx`（更新页与 403 限流直达引导）与
> `index.css` 的 `qt-github-*` / `qt-setting-title-row` / `qt-rate-limit-cta` 类族。
> 按钮、徽章、行内提示块走既有通用组件与 T-004 / T-007，本条目只登记 GitHub 设备授权
> 卡片与区块特有类族。索引见 [SKILL.md](../../SKILL.md)。

## T-018 GitHub 设备授权区块（github-auth）

**状态**：草案（2026-12-05 随 GitHub OAuth Device Flow 更新认证功能引入）。

**覆盖代码**：`qt-setting-title-row`、`qt-github-auth`、`qt-github-auth-row`、
`qt-github-auth-actions`、`qt-github-auth-error`、`qt-github-device-card`、
`qt-github-device-head`、`qt-github-device-countdown`、`qt-github-device-code-row`、
`qt-github-device-code`、`qt-github-copy-btn`、`qt-github-device-open-btn`、
`qt-github-device-footer`、`qt-github-polling-indicator`、`qt-github-polling-dot`、
`qt-rate-limit-cta`。

**区块骨架与分隔**：

- `.qt-github-auth` 承担底部分隔线（`1px solid var(--qt-border)`），内部首行
  `.qt-github-auth-row` 复用 `SettingRow` 并关闭自身底边（`border-bottom: 0`），
  右侧操作区 `grid-template-columns: minmax(0, 1fr) auto`，适配单钮与双钮
  （「重新登录」+「清除」）。
- 展开态（`.qt-github-auth.is-expanded`：授权中卡片、失效警告或操作错误存在）
  将首行下边距收至 `12px`，整块补 `padding-bottom: 15px`，确保卡片与警告归属同一区块。
- 标题与状态徽章（`qt-badge-accent` / `qt-badge-success` / `qt-badge-warning`）
  由 `.qt-setting-title-row`（`flex; flex-wrap: wrap; align-items: center; gap: 8px`）同行排布。

**设备授权卡片（`.qt-github-device-card`）**：

| 元素 | 关键取值与令牌 |
| --- | --- |
| 卡片容器 | `display: grid; gap: 12px; padding: 13px`；`--qt-radius-md`（DT-002）；边框 `color-mix(in srgb, var(--qt-accent) 26%, var(--qt-border))`；底色 `color-mix(in srgb, var(--qt-accent) 5%, var(--qt-surface-soft))` |
| 顶行（步骤 + 倒计时） | `font-size: 12px`；步骤文案 `--qt-text-soft`；倒计时 `tabular-nums`、`font-weight: 600`、`--qt-accent-strong` |
| 验证码框（`.qt-github-device-code`） | `--qt-radius-sm`（相对卡片 md 内缩 2px，符合 DT-002）；`padding: 10px 14px`；`--qt-surface` 底 + `--qt-border-strong` 边 + `--qt-text` 字；等宽字族、`font-size: 20px; font-weight: 700; letter-spacing: 0.14em; tabular-nums; user-select: all` |
| 「仅复制」按钮（`.qt-github-copy-btn`） | 复用 `Button` secondary（T-004）；桌面 `min-height: 34px; padding: 6px 10px; font-size: 12px` |
| 卡片打开钮（`.qt-github-device-open-btn`） | 复用 `Button`（T-004）；`width: 100%; justify-content: center`；默认 `primary`，当顶部更新状态卡已存在 `primary` 行动钮（下载/安装，`hasPrimaryUpdateAction = true`）时自动让位降为 `secondary`，保证视图内至多一个内容主钮 |
| 底行（轮询指示 + 权限说明） | `font-size: 11px`；权限说明 `--qt-text-faint`；轮询圆点 `7px` 圆形、`--qt-accent`，`qt-github-pulse` 1.4s 业务循环动画（DT-003 业务专用，全局 `prefers-reduced-motion` 自动降级） |

**按钮层级与失效态 / 操作错误**：

- 未登录态「登录 GitHub」、已登录态「退出登录」与失效态「重新登录」均使用 `secondary`
  变体（失效态「清除」与授权中「取消」使用 `ghost`），不与顶部更新状态卡争夺主钮权重（T-004）。
- 授权失效说明直接复用 T-007 行内档 `.qt-inline-warning`；本地调用失败与后端轮询异常终止
  （超时/拒绝/网络或保存失败回退 `signed_out`/`invalid` 时携带的 `status.last_error`）
  去重合并后复用 `.qt-inline-error`（附 `.qt-github-auth-error` 上边距 `10px` 与 `12px` 字号），不另造提示块。

**403 限流直达引导与移动端触控（T-010 联动）**：

- 桌面端 `.qt-rate-limit-cta` 为行内容器，内嵌 `.qt-inline-link` 紧跟更新错误文案末尾。
- Android（`body.qt-mobile-runtime`）下：
  - `.qt-github-auth-row` 叠排为单列（`grid-template-columns: 1fr; gap: 8px`），
    `.qt-github-auth-actions` 左对齐。
  - `.qt-github-device-card .qt-btn` 与 `.qt-settings-content .qt-btn` 均满足
    `min-height: 44px` 命中区。
  - `.qt-rate-limit-cta` 转为块级独立行（`display: block; margin-top: 6px`），内部
    `.qt-inline-link` 直接撑高 `min-height: 44px` 并关闭伪元素外扩（`::before { content: none }`），
    避免与同错误块内的 `.qt-error-detail-toggle` 44px 命中区重叠（同 `.qt-card-guide-btn` 先例）。
