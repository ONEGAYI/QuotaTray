// @vitest-environment jsdom
import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  applyInitialThemeClass,
  HoverPanelSkeleton,
  MainWindowSkeleton,
  parseBootSurfaceHints,
} from "./Skeleton";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  document.documentElement.classList.remove("dark", "keep-me");
});

describe("首帧 URL 提示", () => {
  const defaults = { theme: null, mode: "multi", compact: false, tab: "accounts", platform: "desktop" };

  it.each(["", "?view=tray-hover&theme=system&mode=unknown&compact=0&tab=settings"])(
    "缺省或未知值回退到普通多账户窗、账户页：%s",
    (search) => expect(parseBootSurfaceHints(search)).toEqual(defaults),
  );

  it.each(["1", "true"])("识别紧凑值 %s，并独立解析其余参数", (compact) => {
    expect(parseBootSurfaceHints(`?mode=single&tab=usage&compact=${compact}&theme=dark`))
      .toEqual({ theme: "dark", mode: "single", compact: true, tab: "usage", platform: "desktop" });
  });

  it("不把非空字符串当作布尔真值", () => {
    expect(parseBootSurfaceHints("?theme=light&mode=multi&compact=false&tab=accounts"))
      .toEqual({ ...defaults, theme: "light" });
  });

  it("显式平台优先；平台参数缺省时识别 Android UA，无 navigator 也可解析", () => {
    expect(parseBootSurfaceHints("?platform=android").platform).toBe("android");
    vi.stubGlobal("navigator", { userAgent: "Mozilla/5.0 (Linux; Android 14)" });
    expect(parseBootSurfaceHints("?theme=dark").platform).toBe("android");
    expect(parseBootSurfaceHints("?platform=desktop").platform).toBe("desktop");
    vi.stubGlobal("navigator", undefined);
    expect(parseBootSurfaceHints("").platform).toBe("desktop");
  });

  it("显式主题立即覆盖现有主题，不读取系统偏好，也不替换其他根类", () => {
    const media = vi.fn();
    vi.stubGlobal("matchMedia", media);
    const classes = document.documentElement.classList;
    classes.add("keep-me");
    applyInitialThemeClass("?theme=dark");
    expect(classes.contains("dark")).toBe(true);
    applyInitialThemeClass("?theme=light");
    expect(classes.contains("dark")).toBe(false);
    expect(classes.contains("keep-me")).toBe(true);
    expect(media).not.toHaveBeenCalled();
  });

  it.each([["", true], ["?theme=unknown", false]] as const)(
    "未指定有效主题时使用系统偏好：%s → dark=%s",
    (search, dark) => {
      const media = vi.fn(() => ({ matches: dark }));
      vi.stubGlobal("matchMedia", media);
      document.documentElement.classList.toggle("dark", !dark);
      applyInitialThemeClass(search);
      expect(media).toHaveBeenCalledWith("(prefers-color-scheme: dark)");
      expect(document.documentElement.classList.contains("dark")).toBe(dark);
    },
  );
});

function expectBusyDecoration(container: HTMLElement) {
  const root = container.firstElementChild!;
  expect(root.getAttribute("aria-busy")).toBe("true");
  expect(root.closest('[aria-hidden="true"]')).toBeNull();
  const leaves = [...root.querySelectorAll("*")].filter((el) => !el.childElementCount);
  expect(leaves.length).toBeGreaterThan(0);
  for (const leaf of leaves) expect(leaf.getAttribute("aria-hidden")).toBe("true");
  expect(root.querySelector("button, select, input, a[href], [tabindex], [title]")).toBeNull();
}

describe("悬停窗骨架", () => {
  it("多账户沿用三列行布局：头像、名称/副标题、右侧双指标", () => {
    const { container, rerender } = render(<HoverPanelSkeleton />);
    expectBusyDecoration(container);
    expect(container.querySelector(".qt-hover-header .qt-hover-brand")).not.toBeNull();
    expect(container.querySelector(".qt-hover-header .qt-hover-actions")).not.toBeNull();
    const rows = container.querySelectorAll(".qt-hover-row");
    expect(rows.length).toBeGreaterThan(2);
    for (const row of rows) {
      expect(row.querySelector(".qt-skeleton-avatar")).not.toBeNull();
      expect(row.querySelectorAll(".qt-hover-row-id .qt-skeleton-block")).toHaveLength(2);
      expect(row.querySelectorAll(".qt-hover-row-metrics .qt-skeleton-block")).toHaveLength(2);
    }
    expect(container.querySelector(".qt-hover-footer")).not.toBeNull();
    rerender(<HoverPanelSkeleton compact />);
    expect(container.querySelectorAll(".qt-hover-row")).toHaveLength(2);
    expect(container.querySelector(".qt-hover-footer")).toBeNull();
  });

  it("单账户保留双选择器、主读数与环；紧凑态只留一条窗口进度", () => {
    const { container, rerender } = render(<HoverPanelSkeleton mode="single" />);
    expectBusyDecoration(container);
    expect(container.querySelector(".qt-hover-header")).not.toBeNull();
    expect(container.querySelector(".qt-hover-row")).toBeNull();
    expect(container.querySelectorAll(".qt-skeleton-progress").length).toBeGreaterThan(1);
    expect(container.querySelector(".qt-hover-footer")).not.toBeNull();
    rerender(<HoverPanelSkeleton mode="single" compact />);
    expect(container.querySelectorAll(".qt-hover-selectors .qt-skeleton-selector")).toHaveLength(2);
    expect(container.querySelector(".qt-hover-hero .qt-skeleton-value")).not.toBeNull();
    expect(container.querySelector(".qt-hover-hero .qt-skeleton-ring")).not.toBeNull();
    expect(container.querySelectorAll(".qt-skeleton-progress")).toHaveLength(1);
    expect(container.querySelector(".qt-hover-usage-list .qt-skeleton-caption")).toBeNull();
    expect(container.querySelector(".qt-hover-status-row, .qt-hover-footer")).toBeNull();
  });
});

describe("主窗骨架", () => {
  it("Android 首帧用移动应用栏和底部导航占位，不渲染桌面标题栏、顶栏页签与窗口操作", () => {
    const { container } = render(<MainWindowSkeleton platform="android" />);
    expectBusyDecoration(container);
    expect(container.querySelector(".is-mobile .qt-mobile-topbar")).not.toBeNull();
    expect(container.querySelector(".qt-mobile-bottom-nav")).not.toBeNull();
    expect(container.querySelector(".qt-titlebar, .qt-page-tabs, .qt-page-actions")).toBeNull();
    expect(container.querySelectorAll(".qt-skeleton-card")).toHaveLength(3);
  });

  it("保留标题栏、页签和操作区，默认三张账户卡；统计页换成曲线卡", () => {
    const { container, rerender } = render(<MainWindowSkeleton />);
    expectBusyDecoration(container);
    expect(container.querySelector(".qt-titlebar")).not.toBeNull();
    expect(container.querySelector(".qt-page-tabs")).not.toBeNull();
    expect(container.querySelector(".qt-page-actions")).not.toBeNull();
    expect(container.querySelectorAll(".qt-skeleton-card")).toHaveLength(3);
    expect(container.querySelector(".qt-usage-chart-card")).toBeNull();
    rerender(<MainWindowSkeleton tab="usage" />);
    expectBusyDecoration(container);
    expect(container.querySelector(".qt-skeleton-card")).toBeNull();
    expect(container.querySelector(".qt-usage-chart-card .qt-skeleton-plot")).not.toBeNull();
    expect(container.querySelector(".qt-usage-chart-footer")).not.toBeNull();
  });
});
