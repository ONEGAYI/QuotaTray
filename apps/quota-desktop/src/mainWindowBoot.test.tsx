// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { applyInitialThemeClass } from "./components/Skeleton";
import { zh } from "./i18n/zh";

vi.hoisted(() => vi.stubGlobal("AnimationEvent", Event));

function pending<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

afterEach(async () => {
  await act(async () => cleanup()); // 排空异步 unlisten 后再卸载 mock。
  clearMocks();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  document.documentElement.classList.remove("dark");
  history.replaceState(null, "", "/");
});

beforeEach(() => {
  // 每次模拟一个新 WebView：App 的模块级 QueryClient 不能沿用前一窗的 boot-state。
  vi.resetModules();
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  mockWindows("main");
});

async function mountWindow() {
  const { default: App } = await import("./App");
  return render(<App />);
}

it("二次唤起从原主题和统计页骨架接到真实页；提示三秒，切页才记录", async () => {
  history.replaceState(null, "", "/index.html?theme=dark&tab=usage");
  const boot = pending<object>();
  const settings = pending<object>();
  const providers = pending<never[]>();
  const writeTab = vi.fn();
  mockIPC((cmd, args) => {
    switch (cmd) {
      case "get_boot_state": return boot.promise;
      case "get_settings": return settings.promise;
      case "list_providers": return providers.promise;
      case "set_main_window_tab": return writeTab(args);
      case "get_message_center_state": return { messages: [], seen: [] };
      case "get_provider_states": return {};
      case "get_querying_providers": case "list_native_metas": case "set_app_foreground": return [];
      case "plugin:window|is_maximized": return false;
    }
  }, { shouldMockEvents: true });

  applyInitialThemeClass(location.search);
  const { container } = await mountWindow();
  expect(container.querySelector(".qt-skeleton-main .qt-skeleton-plot")).not.toBeNull();
  expect(document.documentElement.classList.contains("dark")).toBe(true);
  await act(async () => boot.resolve({ ready: true, platform: "desktop", instanceAlreadyRunning: true }));
  const panel = await screen.findByRole("tabpanel");
  expect(panel.getAttribute("aria-labelledby")).toBe("qt-tab-usage");
  expect(writeTab).not.toHaveBeenCalled();
  expect(document.documentElement.classList.contains("dark")).toBe(true);
  await act(async () => settings.resolve({ theme: "dark", language: "zh" }));
  expect(await screen.findByText(zh["app.instanceRunning"])).toBeTruthy();
  fireEvent.click(document.getElementById("qt-tab-accounts")!);
  expect(writeTab).toHaveBeenCalledExactlyOnceWith({ tab: "accounts" });
  fireEvent.animationEnd(panel);
  expect(panel.querySelectorAll(".qt-skeleton-card")).toHaveLength(3);
  expect(panel.querySelector(".qt-skeleton-card")!.closest(".qt-skeleton-reveal")).toBeNull();
  await act(async () => providers.resolve([]));
  expect((await screen.findByText(zh["app.emptyTitle"])).closest(".qt-skeleton-reveal")).not.toBeNull();
  expect(panel.querySelector(".qt-skeleton-card")).toBeNull();
  await waitFor(() => expect(screen.queryByText(zh["app.instanceRunning"])).toBeNull(), { timeout: 4000 });
});

function mockMain(boot: Promise<object>, ids: string[] = []) {
  const reorder = vi.fn();
  const close = vi.fn();
  mockIPC((cmd, args) => {
    switch (cmd) {
      case "get_boot_state": return boot;
      case "get_settings": return { theme: "light", language: "zh", usage_comparison_series: [] };
      case "list_providers": return ids.map((id) => ({ id, name: id, enabled: true, kind: { type: "native", provider: "deepseek" } }));
      case "reorder_providers": return reorder(args);
      case "plugin:window|close": return close();
      case "get_message_center_state": return { messages: [], seen: [] };
      case "get_snapshots": case "get_provider_states": return {};
      case "get_querying_providers": case "list_native_metas": case "set_app_foreground": case "get_history": return [];
      case "plugin:window|is_maximized": return false;
    }
  }, { shouldMockEvents: true });
  return { reorder, close };
}

it("Android 等待启动时直接显示移动骨架；统计选 24h 后切后台再回来仍是 24h", async () => {
  history.replaceState(null, "", "/index.html?platform=android");
  const boot = pending<object>();
  mockMain(boot.promise);
  let visibility: DocumentVisibilityState = "visible";
  vi.spyOn(document, "visibilityState", "get").mockImplementation(() => visibility);
  const { container } = await mountWindow();
  expect(container.querySelector(".qt-skeleton-main .qt-mobile-topbar")).not.toBeNull();
  expect(container.querySelector(".qt-titlebar, .qt-page-tabs")).toBeNull();
  await act(async () => boot.resolve({ platform: "android" }));
  fireEvent.click(await screen.findByRole("tab", { name: zh["app.usageStats"] }));
  fireEvent.animationEnd(screen.getByRole("tabpanel"));
  const day = await screen.findByRole("button", { name: zh["usage.range24h"] });
  fireEvent.click(day);
  expect(day.getAttribute("aria-pressed")).toBe("true");
  visibility = "hidden";
  fireEvent(document, new Event("visibilitychange"));
  visibility = "visible";
  fireEvent(document, new Event("visibilitychange"));
  const restored = await screen.findByRole("button", { name: zh["usage.range24h"] });
  expect(restored).toBe(day);
  expect(restored.getAttribute("aria-pressed")).toBe("true");
});

it.each(["pagehide", "beforeunload", "unmount", "timeout"])(
  "快速连续调序后由 %s 落盘：只提交最后一次，后续关闭信号不重发",
  async (first) => {
    const { reorder } = mockMain(Promise.resolve({ platform: "desktop" }), ["A", "B", "C"]);
    const { container, unmount } = await mountWindow();
    await screen.findByText("A");
    const card = container.querySelector("[data-card-id='A']")!;
    expect(card.closest(".qt-skeleton-reveal")).not.toBeNull();
    const handle = card.querySelector(".qt-drag-handle")!;
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    vi.stubGlobal("requestAnimationFrame", () => 0);
    for (let i = 0; i < 2; i++) {
      fireEvent.keyDown(handle, { key: "ArrowDown" });
      await act(async () => { await vi.advanceTimersByTimeAsync(1); });
    }
    expect(reorder).not.toHaveBeenCalled();
    if (first === "unmount") unmount();
    else if (first === "timeout") await act(async () => { await vi.advanceTimersByTimeAsync(300); });
    else fireEvent(window, new Event(first));
    expect(reorder).toHaveBeenCalledExactlyOnceWith({ ids: ["B", "C", "A"] });
    fireEvent(window, new Event("beforeunload"));
    fireEvent(window, new Event("pagehide"));
    unmount();
    await vi.advanceTimersByTimeAsync(300);
    expect(reorder).toHaveBeenCalledOnce();
  },
);

it("原生关闭请求先结算排序，再走普通关窗；无需浏览器派发卸载事件", async () => {
  const save = pending<void>();
  const { reorder, close } = mockMain(Promise.resolve({ platform: "desktop" }), ["A", "B"]);
  reorder.mockReturnValue(save.promise);
  const { container } = await mountWindow();
  await screen.findByText("A");
  vi.stubGlobal("requestAnimationFrame", () => 0);
  fireEvent.keyDown(container.querySelector("[data-card-id='A'] .qt-drag-handle")!, { key: "ArrowDown" });
  await act(async () => { await emit("tauri://close-requested"); });
  expect(reorder).toHaveBeenCalledExactlyOnceWith({ ids: ["B", "A"] });
  await act(async () => { await emit("tauri://close-requested"); });
  expect(close).not.toHaveBeenCalled();
  await act(async () => save.resolve());
  expect(close).toHaveBeenCalledOnce();
  expect(reorder).toHaveBeenCalledOnce();
});
