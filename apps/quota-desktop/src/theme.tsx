// 主题上下文：settings.theme 三态（light/dark/system）解析为实际主题。
// - system 时监听 prefers-color-scheme 实时跟随；
// - 解析结果挂/摘根 <html> 的 .dark class（Tailwind 4 custom variant，见 index.css）；
// - 联动原生 titlebar：getCurrentWindow().setTheme('light'|'dark')，
//   system 传 null 跟随系统（Tauri 2 API 契约，需 capability 放行）；
// - 通过 set_resolved_theme 同步托盘配色；Windows 也会独立跟踪原生应用主题。
// - 变色均走圆形扩散动效，圆心统一取主题按钮位置（themeTriggerOrigin）：
//   用户在 TitleBar 切换与 system 跟随系统变色同源（themeTransition.ts）。
import {
  createContext,
  useContext,
  useEffect,
  useMemo,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { api } from "./api";
import { getAppearance, hoverSurfaceColors, subscribeAppearance } from "./themePreferences";
import { useSettings } from "./queries";
import { applyThemeTransition, themeTriggerOrigin } from "./themeTransition";
import { cacheThemePreference, initialSurfaceTheme } from "./components/Skeleton";

export type ResolvedTheme = "light" | "dark";

function systemTheme(): ResolvedTheme {
  return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

/** 三态解析：显式 light/dark 直取，system（及未知值）跟随系统。
 *  导出供 TitleBar 在切换前算出目标实际主题，驱动圆形扩散动效（themeTransition.ts）。 */
export function resolveSetting(setting: string): ResolvedTheme {
  if (setting === "light" || setting === "dark") return setting;
  return systemTheme();
}

const ThemeContext = createContext<ResolvedTheme>("light");

export function ThemeProvider({ children }: { children: ReactNode }) {
  const palette = useSyncExternalStore(subscribeAppearance, () => getAppearance().palette);
  const settings = useSettings();
  const setting = settings.data?.theme;
  // 另一 WebView 提交明暗设置后只重取 Settings，原生窗口/托盘跟随自己的解析结果。
  const { refetch } = settings;
  useEffect(() => {
    const sync = (event: StorageEvent) => {
      if (event.key === "quotatray.theme") void refetch();
    };
    window.addEventListener("storage", sync);
    return () => window.removeEventListener("storage", sync);
  }, [refetch]);
  const [resolved, setResolved] = useState<ResolvedTheme>(
    () => initialSurfaceTheme(window.location.search),
  );

  // 三态解析；system 时跟随系统变化（mq change）——系统变色同样从主题按钮
  // 位置圆形扩散（themeTriggerOrigin，按钮不在才回退视口中心）
  useEffect(() => {
    if (!setting) return; // 设置未到：沿用原生窗口传入的首帧主题。
    cacheThemePreference(setting);
    const apply = () => setResolved(resolveSetting(setting));
    apply();
    if (setting !== "system") return;
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = () => {
      const next = systemTheme();
      // setTheme(null) 会经 WebView2 翻转 prefers-color-scheme。若 DOM 已是
      // 目标主题，只同步 React 状态，避免为同一次变化重复启动过渡。
      const applied = document.documentElement.classList.contains("dark") ? "dark" : "light";
      if (next === applied) {
        setResolved(next);
        return;
      }
      applyThemeTransition(next, themeTriggerOrigin(), setResolved);
    };
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, [setting]);

  // 根 class + 原生 titlebar + 托盘图标主题推送（缺失通知不阻断 UI）
  useEffect(() => {
    document.documentElement.classList.toggle("dark", resolved === "dark");
    if (!setting) return;
    const win = getCurrentWindow();
    void win
      .setTheme(setting === "system" ? null : resolved)
      .catch((e) => console.error("setTheme 调用失败：", e));
  }, [resolved, setting]);

  useEffect(() => {
    if (!setting) return;
    void api.setResolvedTheme(resolved, hoverSurfaceColors(palette)).catch((e) =>
      console.error("托盘主题推送失败：", e),
    );
  }, [resolved, setting, palette]);

  const value = useMemo(() => resolved, [resolved]);
  return <ThemeContext.Provider value={value}>{children}</ThemeContext.Provider>;
}

export function useTheme(): ResolvedTheme {
  return useContext(ThemeContext);
}
