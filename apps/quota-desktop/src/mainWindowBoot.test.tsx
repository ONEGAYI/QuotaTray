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

function mockMain(boot: Promise<object>, ids: string[] = [], takeNotice = () => false, samples: Record<string, unknown> = {}) {
  const reorder = vi.fn();
  const close = vi.fn();
  mockIPC((cmd, args) => {
    switch (cmd) {
      case "get_boot_state": return boot;
      case "take_pending_instance_notice": return takeNotice();
      case "get_settings": return { theme: "light", language: "zh", usage_comparison_series: [] };
      case "list_providers": return ids.map((id) => ({ id, name: id, enabled: true, kind: { type: "native", provider: "deepseek" } }));
      case "schedule_reorder_providers": return reorder(args);
      case "plugin:window|close": return close();
      case "get_message_center_state": return { messages: [], seen: [] };
      case "get_snapshots": case "get_provider_states": return samples[cmd] ?? {};
      case "get_querying_providers": case "list_native_metas": case "set_app_foreground": case "get_history": return [];
      case "plugin:window|is_maximized": return false;
    }
  }, { shouldMockEvents: true });
  return { reorder, close };
}

it.each(["get_snapshots", "get_provider_states"])("账户已返回时仍显示骨架，首份 %s 读数到达立即显示", async (first) => {
  const ipc = pending<object>();
  const samples = { get_provider_states: pending<object>().promise, get_snapshots: pending<object>().promise, [first]: ipc.promise };
  mockMain(Promise.resolve({ platform: "desktop" }), ["A"], () => false, samples);
  const { container } = await mountWindow();
  await screen.findByText("1 个账户");
  expect(container.querySelector(".qt-skeleton-card")).not.toBeNull();
  expect(container.querySelector("[data-card-id]")).toBeNull();
  await act(async () => ipc.resolve({ A: { ok: true, from_snapshot: true, data: [{ remaining: 71.25 }], at: 10, error: null } }));
  expect(await screen.findByText("71.25")).toBeTruthy();
  expect(container.querySelector(".qt-skeleton-card")).toBeNull();
});

it("主窗启动状态已读后到达的单实例通知，经已注册监听补取且只消费一次", async () => {
  let queued = true;
  const take = vi.fn(() => { const value = queued; queued = false; return value; });
  mockMain(Promise.resolve({ platform: "desktop", instanceAlreadyRunning: false }), [], take);
  await mountWindow();
  expect(await screen.findByText(zh["app.instanceRunning"])).toBeTruthy();
  await act(async () => { await emit("instance-already-running"); });
  expect(take.mock.results.map(r => r.value)).toEqual([true, false]);
  expect(screen.getAllByText(zh["app.instanceRunning"])).toHaveLength(1);
});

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

it("每次键盘重排立即托管给 Rust，关闭、F5 卸载都不补写或重发关窗", async () => {
  const { reorder, close } = mockMain(Promise.resolve({ platform: "desktop" }), ["A", "B", "C"]);
  const save = pending<void>();
  reorder.mockReturnValue(save.promise);
  const { container, unmount } = await mountWindow();
  await screen.findByText("A");
  const handle = container.querySelector("[data-card-id='A'] .qt-drag-handle")!;
  vi.stubGlobal("requestAnimationFrame", () => 0);
  fireEvent.keyDown(handle, { key: "ArrowDown" });
  expect(reorder).toHaveBeenNthCalledWith(1, { ids: ["B", "A", "C"] });
  await waitFor(() => expect(container.querySelector("[data-card-id]")?.getAttribute("data-card-id")).toBe("B"));
  fireEvent.keyDown(handle, { key: "ArrowDown" });
  expect(reorder).toHaveBeenNthCalledWith(2, { ids: ["B", "C", "A"] });
  await act(async () => { await emit("tauri://close-requested"); });
  fireEvent(window, new Event("pagehide"));
  unmount();
  await act(async () => save.resolve());
  expect(close).not.toHaveBeenCalled();
  expect(reorder).toHaveBeenCalledTimes(2);
});
