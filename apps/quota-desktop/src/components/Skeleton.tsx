import { useLayoutEffect, useState, type ReactNode } from "react";
import type { RuntimePlatform } from "../runtimeView";

export type BootSurfaceHints = {
  platform: RuntimePlatform;
  theme: "light" | "dark" | null;
  mode: "multi" | "single";
  compact: boolean;
  tab: "accounts" | "usage";
};

export function parseBootSurfaceHints(search: string): BootSurfaceHints {
  const params = new URLSearchParams(search);
  const theme = params.get("theme");
  const compact = params.get("compact");
  const platform = params.get("platform");
  const android = platform === "android" || (platform === null && typeof navigator !== "undefined" && /Android/i.test(navigator.userAgent));
  return {
    platform: android ? "android" : "desktop",
    theme: theme === "light" || theme === "dark" ? theme : null,
    mode: params.get("mode") === "single" ? "single" : "multi",
    compact: compact === "1" || compact === "true",
    tab: params.get("tab") === "usage" ? "usage" : "accounts",
  };
}

const THEME_PREFERENCE = "quotatray.theme";

export function cacheThemePreference(setting: string) {
  if (setting !== "dark" && setting !== "light" && setting !== "system") return;
  try { window.localStorage.setItem(THEME_PREFERENCE, setting); } catch { /* 存储不可用仍遵从本次设置。 */ }
}

export function initialSurfaceTheme(search: string): "light" | "dark" {
  const theme = new URLSearchParams(search).get("theme");
  if (theme === "light" || theme === "dark") return theme;
  if (theme === null) {
    try {
      const cached = window.localStorage.getItem(THEME_PREFERENCE);
      if (cached === "light" || cached === "dark") return cached;
    } catch { /* 无法读取时跟随系统。 */ }
  }
  return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

// 由外部模块入口在 render 前调用；主题上下文也以同一个值接手。
export function applyInitialThemeClass(search: string): void {
  document.documentElement.classList.toggle("dark", initialSurfaceTheme(search) === "dark");
}

function Block({ shape = "line" }: { shape?: string }) {
  return <span aria-hidden="true" className={`qt-skeleton-block qt-skeleton-${shape}`} />;
}

function TextPair() {
  return <><Block /><Block shape="caption" /></>;
}

function HoverRows({ compact }: { compact: boolean }) {
  return (
    <div className="qt-hover-list">
      {(compact ? [0, 1] : [0, 1, 2, 3]).map((row) => (
        <div className="qt-hover-row" key={row}>
          <Block shape="avatar" />
          <div className="qt-hover-row-id"><TextPair /></div>
          <div className="qt-hover-row-metrics"><Block shape="metric" /><Block shape="caption" /></div>
        </div>
      ))}
    </div>
  );
}

function SingleAccount({ compact }: { compact: boolean }) {
  return (
    <>
      <div className="qt-hover-selectors">
        {["account", "window"].map((slot) => (
          <div key={slot} className="qt-skeleton-stack"><Block shape="caption" /><Block shape="selector" /></div>
        ))}
      </div>
      <div className="qt-hover-content">
        <div className="qt-hover-hero">
          <div><Block shape="caption" /><Block shape="value" /></div>
          <Block shape="ring" />
        </div>
        {!compact && <div className="qt-hover-status-row"><Block shape="metric" /><Block shape="caption" /></div>}
        <div className="qt-hover-usage-list">
          {compact ? <Block shape="progress" /> : [0, 1].map((row) => (
            <div key={row} className="qt-skeleton-stack"><Block shape="caption" /><Block shape="progress" /></div>
          ))}
        </div>
      </div>
    </>
  );
}

export function HoverPanelSkeleton({
  mode = "multi", compact = false,
}: Partial<Pick<BootSurfaceHints, "mode" | "compact">>) {
  return (
    <div className="qt-skeleton-hover qt-hover-panel" role="status" aria-label="QuotaTray" aria-busy="true">
      <div className="qt-hover-header">
        <div className="qt-hover-brand"><Block shape="mark" /><div><TextPair /></div></div>
        <div className="qt-hover-actions"><Block shape="icon" /><Block shape="icon" /></div>
      </div>
      {mode === "multi" ? <HoverRows compact={compact} /> : <SingleAccount compact={compact} />}
      {!compact && <div className="qt-hover-footer"><Block shape="caption" /><Block shape="metric" /></div>}
    </div>
  );
}

export function AccountCardsSkeleton() {
  return (
    <div className="qt-provider-list">
      {[0, 1, 2].map((card) => (
        <div className="qt-skeleton-card" key={card}>
          <div className="qt-provider-primary">
            <div className="qt-provider-identity">
              <Block shape="avatar" /><div className="qt-skeleton-stack"><TextPair /></div>
            </div>
            <div className="qt-provider-balance"><Block shape="caption" /><Block shape="amount" /></div>
            <div className="qt-provider-meta"><Block shape="caption" /></div>
          </div>
        </div>
      ))}
    </div>
  );
}

export function UsageChartSkeleton() {
  return (
    <div className="qt-usage-chart-card">
      <div className="qt-usage-chart-head">
        <div className="qt-skeleton-stack"><TextPair /></div><Block shape="button" />
      </div>
      <div className="qt-skeleton-plot" aria-hidden="true" />
      <div className="qt-usage-chart-footer"><Block shape="metric" /><Block shape="caption" /></div>
    </div>
  );
}

type Panel = BootSurfaceHints["tab"];
/** 一份主窗文档共享此记录，包括入口及启动查询的 fallback。 */
export type PanelReveals = Partial<Record<Panel, "waiting" | "revealed">>;

export function PanelPage({ panel, reveals, visible = true, loading = false, children }: {
  panel: Panel; reveals: PanelReveals; visible?: boolean; loading?: boolean; children: ReactNode;
}) {
  const [animating, setAnimating] = useState(false);
  useLayoutEffect(() => {
    if (!visible || loading) {
      setAnimating(false);
      if (visible && loading) reveals[panel] ??= "waiting";
    } else if (reveals[panel] !== "revealed") {
      setAnimating(reveals[panel] === "waiting");
      reveals[panel] = "revealed";
    }
  }, [visible, loading, panel, reveals]);
  return <div hidden={!visible} className={`qt-panel-page${animating && visible && !loading ? " qt-skeleton-reveal" : ""}`}
    onAnimationEnd={(e) => { if (e.currentTarget === e.target) setAnimating(false); }}>
    {children}
  </div>;
}

export function MainWindowSkeleton({
  tab = "accounts", platform = "desktop", reveals,
}: Partial<Pick<BootSurfaceHints, "tab" | "platform">> & { reveals?: PanelReveals }) {
  useLayoutEffect(() => { if (reveals) reveals[tab] ??= "waiting"; }, [reveals, tab]);
  const mobile = platform === "android";
  return (
    <div className={`qt-skeleton-main qt-app-shell ${mobile ? "is-mobile" : "is-desktop"}`} role="status" aria-label="QuotaTray" aria-busy="true">
      {mobile ? <div className="qt-mobile-topbar">
        <div className="qt-mobile-brand"><Block shape="mark" /><Block /></div>
        <div className="qt-mobile-topbar-actions"><Block shape="icon" /><Block shape="icon" /><Block shape="icon" /></div>
      </div> : <div className="qt-titlebar">
        <div className="qt-titlebar-drag"><Block shape="mark" /><Block /></div>
        <div className="qt-titlebar-actions"><Block shape="icon" /><Block shape="icon" /><Block shape="icon" /></div>
      </div>}
      <div className="qt-main-content">
        <div className="qt-page-heading">
          <div className="qt-skeleton-stack">
            {!mobile && <div className="qt-page-tabs">
              <Block shape={tab === "accounts" ? "tab-active" : "tab"} />
              <Block shape={tab === "usage" ? "tab-active" : "tab"} />
            </div>}
            <Block shape="caption" />
          </div>
          {!mobile && <div className="qt-page-actions"><Block shape="button" /><Block shape="button" /></div>}
        </div>
        {tab === "accounts" ? <AccountCardsSkeleton /> : <UsageChartSkeleton />}
      </div>
      {mobile && <div className="qt-mobile-bottom-nav"><Block shape="tab" /><Block shape="tab" /></div>}
    </div>
  );
}
