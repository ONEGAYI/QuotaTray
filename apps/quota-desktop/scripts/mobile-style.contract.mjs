import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

const css = await readFile(new URL("../src/index.css", import.meta.url), "utf8");
const ui = await readFile(new URL("../src/components/ui.tsx", import.meta.url), "utf8");
const usageStats = await readFile(new URL("../src/components/UsageStatsPage.tsx", import.meta.url), "utf8");

test("Android 系统安全区上报为零时，顶栏与底栏也不碰系统图标和手势条", () => {
  assert.match(css, /\.qt-mobile-topbar\s*\{[^}]*padding:\s*max\(28px, env\(safe-area-inset-top\)\)/);
  assert.match(css, /\.qt-mobile-bottom-nav\s*\{[^}]*padding:\s*4px 10px max\(24px, env\(safe-area-inset-bottom\)\)/);
});

test("统计曲线色槽由明暗成对 CSS 令牌单一维护（DT-001/T-013）", () => {
  const darkRoot = css.match(/:root\.dark\s*\{(?<body>[^}]*)\}/s)?.groups?.body ?? "";
  for (let slot = 1; slot <= 4; slot += 1) {
    assert.match(css, new RegExp(`--qt-series-${slot}:`));
    assert.match(darkRoot, new RegExp(`--qt-series-${slot}:`));
    assert.match(usageStats, new RegExp(`var\\(--qt-series-${slot}\\)`));
  }
  assert.doesNotMatch(usageStats, /#df6f9f|#3d9b87|#e49537/);
});

test("Android 宽视口仍以显式详情按钮控制卡片展开", () => {
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-details-toggle\s*\{[^}]*display:\s*inline-flex;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-provider-card:not\(\.is-expanded\):hover \.qt-provider-secondary[^}]*max-height:\s*0;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-provider-card\.is-expanded \.qt-provider-secondary[^}]*max-height:\s*1400px;/s,
  );
});

test("Android 可用按钮有按压反馈，保留焦点的忙态按钮不反馈", () => {
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-btn:not\(:disabled, \[aria-disabled="true"\]\):active,[\s\S]*body\.qt-mobile-runtime \.qt-icon-btn:not\(:disabled\):active\s*\{[^}]*opacity:/,
  );
});

test("Android 控制台直达为 trailing 文字按钮且满足 44px 命中区（T-010）", () => {
  // 文字按钮：视觉小（13px 字 + 16px 图标）、命中区 ≥44px、默认无实心底
  assert.match(
    css,
    /\.qt-console-text-btn\s*\{[^}]*min-height:\s*44px;[^}]*margin-left:\s*auto;/s,
  );
  assert.match(
    css,
    /\.qt-console-text-btn:active\s*\{[^}]*background:/s,
  );
  // 所在的 route 行转 flex 使按钮 trailing 靠右，label 保持省略号
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-provider-route\s*\{[^}]*display:\s*flex;[^}]*align-items:\s*center;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-provider-route-label[^{]*\{[^}]*flex:\s*1;[^}]*min-width:\s*0;/s,
  );
});

test("分块失败的重试与重载按钮均满足 44×44px（T-010）", async () => {
  const boundary = await readFile(new URL("../src/components/ChunkErrorBoundary.tsx", import.meta.url), "utf8");
  assert.match(boundary, /qt-chunk-error/);
  const rule = css.match(/body\.qt-mobile-runtime \.qt-chunk-error button\s*\{([^}]*)\}/)?.[1] ?? "";
  assert.match(rule, /min-width:\s*44px;/);
  assert.match(rule, /min-height:\s*44px;/);
});

test("Android 更新页主行动按钮满足 44px 命中区（T-010）", () => {
  // 检测/下载/安装是更新页唯一主行动（对话框 footer 外），2026-08-29
  // 审查修复补齐；与 dialog-footer 的 44px 同口径
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-update-status \.qt-btn\s*\{[^}]*min-height:\s*44px;/s,
  );
});

test("Android 原生下拉满足 44px 命中区（T-010 全量整改）", () => {
  // #61 登记的模型选择器挂 qt-select 复合类，基类 .qt-select（源码顺序更晚）
  // 级联压过 .qt-provider-model-select 的死声明——移动端单条规则同时覆盖
  // 模型选择器与设置页语言/主题下拉（后两者本就 mobile-only 渲染）
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-select\s*\{[^}]*min-height:\s*44px;/s,
  );
});

test("Android 分段控件按钮满足 44px×44px 命中区（T-010/T-002 联动）", () => {
  // 2026-08-29 所有者定案：移动端直接加高（视觉即热区），compact 仅收紧
  // 字号/边距、不豁免命中区；2026-11-29 补齐 min-width: 44px 防止短池名
  // 模型池按钮过窄；类名级视觉实例由单条规则全覆盖
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-segmented button\s*\{[^}]*min-height:\s*44px;[^}]*min-width:\s*44px;/s,
  );
});

test("Android 模板预设钮与帮助折叠钮满足 44px 命中区（T-010 全量整改）", () => {
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-template-presets button\s*\{[^}]*min-height:\s*44px;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-template-help-toggle\s*\{[^}]*min-height:\s*44px;/s,
  );
});

test("Android 试查回退 toast 关闭钮满足 44px 命中区（T-010；#137 T-23 新增交互面）", () => {
  // 移动端直接加高（视觉即热区，分段控件定案同款）——toast 不自动消失，
  // 关闭是唯一出口，命中区不得小于触摸规范
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-fallback-toast-close\s*\{[^}]*width:\s*44px;[^}]*height:\s*44px;/s,
  );
});

test("Android 更新页行内链接按语境分治满足 44px 命中区（T-010）", () => {
  // 2026-08-29 所有者定案，分而治之：句中行内链接（qt-inline-link）保持
  // 行内排版、透明伪元素外扩热区（先例 .qt-page-tabs::before 的负 inset）；
  // 独立成行链接（qt-settings-manual-link）直接撑到 44px
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-settings-manual-link\s*\{[^}]*min-height:\s*44px;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-inline-link\s*\{[^}]*position:\s*relative;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-inline-link::before\s*\{[^}]*position:\s*absolute;[^}]*inset:\s*-15px -8px;/s,
  );
});

test("Android 更新错误详情图标为可点 disclosure 且满足 44px 命中区（T-010）", () => {
  // 悬停气泡被移动端全局禁用（body.qt-mobile-runtime [data-tooltip]::after
  // display:none），错误详情（如 403 的 GitHub message）唯一通路是点击
  // 展开收起——图标按钮化 + 触摸目标 44px + 按压反馈；桌面仍走悬停气泡
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-error-detail-toggle\s*\{[^}]*min-height:\s*44px;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-error-detail-toggle\s*\{[^}]*min-width:\s*44px;/s,
  );
  assert.match(
    css,
    /\.qt-error-detail-toggle:active\s*\{[^}]*background:/s,
  );
  // 展开态的视觉确认：收起态压暗与桌面悬停图标同口径，展开时全亮
  assert.match(
    css,
    /\.qt-error-detail-toggle\[aria-expanded="true"\]\s*\{[^}]*opacity:\s*1;/s,
  );
  // 展开的详情正文：块级次级小字，长 message 任意断行不撑破错误卡片
  assert.match(
    css,
    /\.qt-error-detail-body\s*\{[^}]*display:\s*block;[^}]*overflow-wrap:\s*anywhere;/s,
  );
});

test("Android 统计页与正文主按钮满足 44px 命中区（T-010 审查轮补齐）", () => {
  // 统计页工具栏组合按钮与重置钮、设置迁移区/模板试查区正文按钮
  // 均需覆盖 qt-btn 基类的 36px 高度。
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-usage-comparison-actions \.qt-btn\s*\{[^}]*min-height:\s*44px;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-usage-reset\s*\{[^}]*min-height:\s*44px;/s,
  );
  // 卡头按钮组（定位线开关 + 重置）按组覆盖（2026-09-05 定位线）
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-usage-head-actions \.qt-btn\s*\{[^}]*min-height:\s*44px;/s,
  );
  // 定位线手柄命中圆是 SVG 属性（CSS 正则锁不到），按 TSX 源码锁取值：
  // 移动端 r=22（viewBox 360 近 1:1 渲染，直径 ≈44px 触达）
  assert.match(
    usageStats,
    /className="qt-usage-marker-hit"[^>]*r=\{mobile \? 22 : 18\}/,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-settings-content \.qt-btn\s*\{[^}]*min-height:\s*44px;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-template-actions \.qt-btn\s*\{[^}]*min-height:\s*44px;/s,
  );
  // 范围切换容器是纯布局钩子（T-002）：分段视觉一律走全局 qt-segmented，
  // 移动端 44px 命中区由 .qt-segmented button 单条规则覆盖
  assert.match(
    css,
    /\.qt-usage-range-switch\s*\{\s*flex:\s*none;\s*\}/,
  );
});

test("Android 峰谷编辑触摸目标补齐（T-010 审查轮补齐）", () => {
  // 周几切换钮挂语义类直接 44px；行内文字钮（清除覆盖/添加时段/移除时段/
  // 重置档位）沿用分治定案——qt-touch-inline 通用热区类与 qt-inline-link
  // 的伪元素外扩同构、不带视觉样式；预置模型下拉经补挂 qt-select 覆盖
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-pricing-day-chip\s*\{[^}]*min-height:\s*44px;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-touch-inline\s*\{[^}]*position:\s*relative;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-touch-inline::before\s*\{[^}]*position:\s*absolute;[^}]*inset:\s*-15px -8px;/s,
  );
});

test("Android 消息中心入口与面板满足触摸规范（T-009/T-010/T-011）", () => {
  // 铃铛入口在 MobileTopBar 内：qt-icon-btn 44px 规则覆盖全部图标钮
  assert.match(
    css,
    /\.qt-mobile-topbar \.qt-icon-btn\s*\{[^}]*width:\s*44px;[^}]*height:\s*44px;/s,
  );
  // 下拉面板贴 44px 按钮下缘（桌面 38px 是 34px 按钮的锚定值）
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-mobile-topbar \.qt-titlebar-menu-anchor \.qt-dropdown\s*\{[^}]*top:\s*48px;/s,
  );
  // 小屏宽度收窄防溢出
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-msg-panel\s*\{[^}]*width:\s*min\(280px,\s*calc\(100vw - 28px\)\);/s,
  );
  // 面板内按钮（现在安装/查看更新）触摸目标 44px
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-msg-panel \.qt-btn\s*\{[^}]*min-height:\s*44px;/s,
  );
});

test("Android 消息面板不被内容卡片遮挡且右缘对齐 actions 组（真机截屏回归）", () => {
  // topbar 的 backdrop-filter 使其成为层叠上下文——不显式抬升 z-index 时，
  // 面板的 z-index 60 被困其中，内容区 .qt-provider-card（position: relative，
  // DOM 靠后）会绘制在 topbar 之上盖住面板（2026-08-30 真机截屏确认）。
  // 取 40：高于内容卡片与图表提示（auto/z-5），低于全屏弹窗遮罩 z-50——
  // 移动端弹窗 header 与 topbar 几何重叠，topbar 高于遮罩会劫持弹窗关闭
  // 按钮的点击（review 轮发现的回归）。断言按声明各自独立匹配（顺序无关）。
  assert.match(
    css,
    /\.qt-mobile-topbar\s*\{[^}]*position:\s*relative;/s,
  );
  assert.match(
    css,
    /\.qt-mobile-topbar\s*\{[^}]*z-index:\s*40;/s,
  );
  // 面板右缘不再对齐铃铛锚点（铃铛是 actions 组最左按钮，right:0 会把
  // 280px 面板推出屏幕左缘）——负偏移 96px = 铃铛右侧 gap4 + 设置钮44 +
  // gap4 + 加号钮44，使面板右缘对齐 actions 组右缘（距屏右 14px，与
  // topbar padding 对齐）。MobileTopBar actions 按钮增减时需同步此值。
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-mobile-topbar \.qt-titlebar-menu-anchor \.qt-dropdown\s*\{[^}]*right:\s*-96px;/s,
  );
});

test("Android 使用统计组合为居中 82dvh 浮窗并虚化背景（T-013）", () => {
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-dialog-backdrop\.qt-usage-dialog-backdrop\s*\{[^}]*place-items:\s*center;[^}]*backdrop-filter:\s*blur\(10px\);/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-dialog\.qt-dialog-usage-comparison\s*\{[^}]*width:\s*calc\(100% - 20px\);[^}]*height:\s*min\(82dvh,\s*680px\);[^}]*border-radius:\s*var\(--qt-radius-xl\);/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-dialog-usage-comparison \.qt-select,[\s\S]*body\.qt-mobile-runtime \.qt-dialog-usage-comparison \.qt-btn\s*\{[^}]*min-height:\s*44px;/s,
  );
});

test("聚焦组合入口全平台统一药丸：桌面悬停驱动开合，移动端点击开合模态窗（T-013/T-010）", () => {
  // 2026-09-16 所有者裁决：移动端 chips 路径退役，与桌面统一药丸样式
  assert.doesNotMatch(usageStats, /qt-usage-mobile-focus/);
  assert.doesNotMatch(css, /qt-usage-mobile-focus/);
  // 2026-09-19 所有者修订：桌面开合改回悬停驱动（09-16「点击唯一路径」口径推翻），
  // enter/leave 与 focus/blur（键盘可达）四类处理器回归；悬停处理器必须经 mobile
  // 条件不绑定——移动端触摸合成 mouseenter 会抢在 click 前展开，与点击 toggle 抵消。
  // 2026-09-21 宽限收起：打开统一经 openLegend（cancelClose + setLegendOpen(true)），
  // 显式打开意图作废挂起的收起倒计时
  assert.match(usageStats, /onMouseEnter=\{mobile \? undefined : openLegend\}/);
  assert.match(usageStats, /onMouseLeave=\{mobile \? undefined : \(event\) =>/);
  assert.match(usageStats, /onFocus=\{mobile \? undefined : openLegend\}/);
  assert.match(usageStats, /onBlur=\{mobile \? undefined : \(event\) =>/);
  // 键盘路径：Enter/Space 触发的 click（detail 0）才 toggle；鼠标点击不 toggle——
  // 悬停已展开，再 toggle 会在鼠标仍悬停按钮上时立刻收起引发闪烁
  assert.match(usageStats, /event\.detail === 0/);
  // outside-tap 关闭随点击开合适配退役：桌面由 mouseleave/blur 收起，Esc 兜底
  assert.doesNotMatch(usageStats, /onDocMouseDown/);
  // 移动端开合保持点击 toggle；关闭必须走 closeLegend（复位 armed 删除态与陈旧
  // 错误，不能只翻 legendOpen）；打开经 openLegend 作废宽限收起（移动端无挂起
  // 调度，其中 cancelClose 恒 no-op）
  assert.match(usageStats, /if \(mobile\) \{ if \(legendOpen\) closeLegend\(\); else openLegend\(\); return; \}/);
  // 移动端聚焦组合为 DialogShell 模态窗（返回键/Esc/遮罩关闭走既有机制）
  assert.match(usageStats, /qt-dialog-usage-legend/);
  // 模态/浮层共用行满足 44px 触控行；行尾删除钮图标 22px 视觉直接加高命中
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-usage-legend-row\s*\{[^}]*min-height:\s*44px;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-usage-legend-remove\s*\{[^}]*min-height:\s*44px;/s,
  );
});

test("统计页工具栏移动端两行收拢：时间尺度并入添加行靠右，药丸独占次行（T-013）", () => {
  // 2026-09-17 所有者反馈：窄屏列排三行占高，时间尺度上提到添加组合同一行；
  // comparison-actions 以 display: contents 把三控件交给工具栏统一 wrap 排版
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-usage-toolbar\s*\{[^}]*flex-flow:\s*row wrap;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-usage-comparison-actions\s*\{[^}]*display:\s*contents;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-usage-range-switch\s*\{[^}]*order:\s*1;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-usage-legend\s*\{[^}]*order:\s*2;/s,
  );
});

test("统计页卡头移动端宽度不足时换行，不把标题压缩成竖排（真机排版回归）", () => {
  // 2026-09-19 真机截屏回归：卡头移动端强制不换行的 row，在「定位线 + 垃圾桶 +
  // 重置」三钮挂 44px 热区后同行放不下，标题块被 flex 收缩至 min-content，
  // CJK 逐字断行成竖排。改 row wrap（工具栏 2026-09-17 同款先例）：宽视口
  // 同行 space-between，放不下时按钮组自然换到次行；行距 8px 对齐工具栏。
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-usage-chart-head\s*\{[^}]*flex-flow:\s*row wrap;[^}]*gap:\s*8px 20px;/s,
  );
  // 禁止回归：不允许移动端再出现无 wrap 的整流 row/column 覆盖
  assert.doesNotMatch(
    css,
    /body\.qt-mobile-runtime \.qt-usage-chart-head\s*\{[^}]*flex-direction:\s*(row|column);/s,
  );
});

test("DialogShell 仅在启用时点击遮罩关闭，内部点击不关闭", () => {
  assert.match(
    ui,
    /if \(closeOnBackdrop && event\.target === event\.currentTarget\) onClose\(\);/,
  );
});

test("定位线净消耗分解：桌面悬停/键盘聚焦浮层，Android 点击 disclosure（#135，T-001/T-010/T-013）", () => {
  // 悬停处理器必须经 mobile 条件不绑定——移动端触摸合成 mouseenter 会抢在
  // click 前展开，与点击 toggle 抵消（聚焦浮层同款先例）；桌面键盘路径为
  // 净消耗 span 的 focus/blur（tabIndex 可达），Esc 分层最先收分解浮层
  assert.match(usageStats, /onMouseEnter=\{mobile \? undefined : openNetDetail\}/);
  assert.match(usageStats, /onMouseLeave=\{mobile \? undefined : \(\) => netDetailHoverRef\.current\?\.scheduleClose\(\)\}/);
  assert.match(usageStats, /className="qt-usage-marker-net"\s*\n\s*tabIndex=\{0\}/);
  assert.match(usageStats, /onFocus=\{openNetDetail\}/);
  assert.match(usageStats, /onBlur=\{closeNetDetail\}/);
  assert.match(usageStats, /if \(netDetailOpen\) closeNetDetail\(\);/);
  // Android 形态：净消耗值为行内文字钮（qt-touch-inline 外扩热区），
  // aria-expanded/aria-controls 驱动展开块；分解内容与桌面浮层同一渲染函数
  assert.match(usageStats, /className="qt-usage-marker-net qt-usage-marker-net-toggle qt-touch-inline"/);
  assert.match(usageStats, /aria-expanded=\{netDetailOpen\}/);
  assert.match(usageStats, /aria-controls=\{netDetailId\}/);
  assert.match(usageStats, /className="qt-usage-marker-net-detail is-expanded"/);
  assert.match(usageStats, /aria-label=\{t\("usage\.markerNetDetailToggle"\)\}/);
  // 桌面富内容分解卡片向上弹（读数行贴卡片底缘），非 data-tooltip 纯文字
  // 气泡（富内容豁免同 qt-usage-tooltip 先例）；移动端不渲染 popover 形态
  assert.match(css, /\.qt-usage-marker-net-detail\.is-popover\s*\{[^}]*position:\s*absolute;[^}]*bottom:\s*calc\(100% \+ 6px\);/s);
  assert.match(usageStats, /netDetailOpen && !mobile && <span className="qt-usage-marker-net-detail is-popover"/);
  // Android 展开块独占读数行一行 + toggle 按压反馈（T-010 disclosure 口径）
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-usage-marker-net-detail\.is-expanded\s*\{[^}]*flex-basis:\s*100%;/s,
  );
  assert.match(css, /\.qt-usage-marker-net-toggle:active\s*\{[^}]*background:/s);
  // 读数行高度预算（#135 净消耗加入后复核登记）：桌面 92 / 移动端 112
  assert.match(css, /\.qt-usage-marker-readout\s*\{[^}]*min-height:\s*92px;/s);
  assert.match(css, /body\.qt-mobile-runtime \.qt-usage-marker-readout\s*\{[^}]*min-height:\s*112px;/s);
});

test("主页卡片配置指引入口移动端热区≥44px 且不与详情钮重叠（T-010/T-012）", () => {
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-card-guide-btn\s*\{[^}]*min-height:\s*44px;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-card-guide-btn::before\s*\{[^}]*content:\s*none;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-provider-error-guide \.qt-btn\s*\{[^}]*min-height:\s*44px;/s,
  );
});

test("窄屏与移动端满足元信息换行、折叠次要区禁 Tab 及触摸按下反馈", () => {
  assert.match(
    css,
    /\.qt-provider-pool-tabs\s*\{[^}]*overflow-x:\s*auto;/s,
  );
  assert.match(css, /\.qt-provider-pool-select\s*\{[^}]*max-width:\s*100%;/s);
  assert.match(
    css,
    /@media \(max-width:\s*700px\)[\s\S]*?\.qt-provider-meta\s*\{[^}]*flex-wrap:\s*wrap;/,
  );
  assert.match(
    css,
    /@media \(max-width:\s*700px\)[\s\S]*?\.qt-provider-card:not\(\.is-expanded\) \.qt-provider-secondary\s*\{[^}]*visibility:\s*hidden;/,
  );
  assert.match(
    css,
    /@media \(max-width:\s*560px\)[\s\S]*?\.qt-provider-meta\s*\{[^}]*padding-left:\s*0;/,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-card-guide-btn:not\(:disabled\):active[\s\S]*?body\.qt-mobile-runtime \.qt-guide-link:not\(:disabled\):active[\s\S]*?body\.qt-mobile-runtime \.qt-details-toggle:not\(:disabled\):active\s*\{[^}]*opacity:\s*\.72;/,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-provider-card:not\(\.is-expanded\) \.qt-provider-secondary\s*\{[^}]*visibility:\s*hidden;/,
  );
  assert.match(
    css,
    /\.qt-provider-balance\.is-multi\s*\{[^}]*max-width:\s*100%;[^}]*flex-wrap:\s*wrap;/s,
  );
  assert.match(
    css,
    /\.qt-provider-balance\s*\{[^}]*min-width:\s*min\(138px,\s*100%\);[^}]*max-width:\s*100%;/s,
  );
  assert.match(
    css,
    /\.qt-provider-balance span\s*\{[^}]*max-width:\s*100%;[^}]*overflow-wrap:\s*anywhere;/s,
  );
  assert.match(
    css,
    /@media \(max-width:\s*560px\)[\s\S]*?\.qt-provider-primary\s*\{[^}]*grid-template-columns:\s*minmax\(0,\s*1fr\);[\s\S]*?\.qt-provider-balance\s*\{[^}]*width:\s*100%;[^}]*min-width:\s*0;[^}]*max-width:\s*100%;/s,
  );
  assert.match(
    css,
    /\.qt-provider-primary\s*\{[^}]*grid-template-columns:\s*minmax\([^)]+\)\s+fit-content\(/s,
  );
  assert.match(
    css,
    /@media \(max-width:\s*420px\)[\s\S]*?\.qt-provider-balance-col,\s*\n\s*\.qt-provider-balance\s*\{[^}]*padding-left:\s*0;/,
  );
});

test("Android GitHub 授权区块与 403 限流引导满足 44px 触控且避免热区重叠（T-010/T-018）", () => {
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-github-auth-row\s*\{[^}]*grid-template-columns:\s*1fr;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-github-device-card \.qt-btn\s*\{[^}]*min-height:\s*44px;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-rate-limit-cta\s*\{[^}]*display:\s*block;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-rate-limit-cta \.qt-inline-link\s*\{[^}]*min-height:\s*44px;/s,
  );
  assert.match(
    css,
    /body\.qt-mobile-runtime \.qt-rate-limit-cta \.qt-inline-link::before\s*\{[^}]*content:\s*none;/s,
  );
  // T-018 / DT-001：GitHub 设备授权区块严禁硬编码 hex/rgba 色值
  const ghBlockStart = css.indexOf("/* ---- 设置 · 更新：GitHub 设备授权区块（T-018） ---- */");
  const ghBlockEnd = css.indexOf(".qt-pricing-section", ghBlockStart);
  assert.ok(ghBlockStart >= 0 && ghBlockEnd > ghBlockStart, "缺少 GitHub 授权样式区块");
  const ghCss = css.slice(ghBlockStart, ghBlockEnd);
  assert.doesNotMatch(ghCss, /#[0-9a-fA-F]{3,8}\b|rgba?\(/);
});
