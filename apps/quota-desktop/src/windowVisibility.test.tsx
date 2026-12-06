// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { PropsWithChildren } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import App from "./App";
import HoverPanel from "./components/HoverPanel";
import { api } from "./api";

// 让 React 在 jsdom 中与 WebView2 一样订阅标准 animationend 事件。
vi.hoisted(() => { vi.stubGlobal("AnimationEvent", Event); });
const { listeners, sampleAt } = vi.hoisted(() => ({
  listeners: new Map<string, Set<() => void>>(),
  sampleAt: Date.UTC(2026, 11, 1),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (event: string, cb: (e: { payload: string }) => void) => {
    const callbacks = listeners.get(event) ?? new Set();
    listeners.set(event, callbacks);
    const invoke = () => cb({ payload: "p" });
    callbacks.add(invoke);
    return () => callbacks.delete(invoke);
  },
}));
vi.mock("./api", () => ({
  api: {
    getBootState: async () => ({ platform: "desktop" }),
    listProviders: async () => [{ id: "p", name: "账户甲", enabled: true, kind: { type: "native", provider: "deepseek" } }],
    getSettings: vi.fn(async () => ({
      language: "zh", refresh_interval_minutes: 1, usage_comparison_series: [], hover_panel_mode: "single",
    })),
    setAppForeground: async () => [],
    listNativeMetas: async () => [],
    getSnapshots: vi.fn(async () => ({ p: { at: sampleAt, data: [{ remaining: 10, unit: "CNY" }] } })),
    getProviderStates: vi.fn(async () => ({})),
    getHistory: vi.fn(async () => []),
    queryProvider: vi.fn(async () => ({ at: sampleAt, ok: true, data: [], error: null })),
  },
}));
vi.mock("./theme", () => ({ ThemeProvider: ({ children }: PropsWithChildren) => children }));
vi.mock("./components/TitleBar", () => ({ TitleBar: () => null }));
const dialogs = vi.hoisted(() => ({
  edit: vi.fn(() => null), settings: vi.fn(() => null), avatar: vi.fn(() => null),
}));
vi.mock("./components/EditDialog", () => ({ EditDialog: dialogs.edit }));
vi.mock("./components/SettingsDialog", () => ({ SettingsDialog: dialogs.settings }));
vi.mock("./components/AvatarDialog", () => ({ AvatarDialog: dialogs.avatar }));

let visibility: DocumentVisibilityState;
function changeVisibility(state: DocumentVisibilityState) {
  visibility = state;
  fireEvent(document, new Event("visibilitychange"));
}
async function emit(event: string) {
  await act(async () => { listeners.get(event)?.forEach((cb) => cb()); });
}
function selectPanel(tab: string) {
  fireEvent.click(document.getElementById(`qt-tab-${tab}`)!);
  fireEvent.animationEnd(screen.getByRole("tabpanel"));
}

beforeEach(() => {
  visibility = "visible";
  vi.spyOn(document, "visibilityState", "get").mockImplementation(() => visibility);
  // React Query 的通知队列仍走真实微任务/超时，只推进业务周期。
  vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
  vi.setSystemTime(sampleAt);
});
afterEach(() => {
  cleanup();
  listeners.clear();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.clearAllMocks();
});

it("主窗只在可见统计页读取历史；切页和收托盘都保留账户轮询", async () => {
  render(<App />);
  await waitFor(() => expect(api.queryProvider).toHaveBeenCalledTimes(1));
  const card = document.querySelector("[data-card-id='p']");
  expect(card).not.toBeNull();
  expect(api.getHistory).not.toHaveBeenCalled();
  Object.values(dialogs).forEach((dialog) => expect(dialog).not.toHaveBeenCalled());
  selectPanel("usage");
  await waitFor(() => expect(api.getHistory).toHaveBeenCalledTimes(1));
  expect(document.querySelector("[data-card-id='p']")).toBe(card);

  changeVisibility("hidden");
  vi.mocked(api.getSnapshots).mockClear();
  await act(async () => { await vi.advanceTimersByTimeAsync(60_001); });
  await emit("provider-state-changed");
  expect(api.getHistory).toHaveBeenCalledTimes(1);
  expect(api.getSnapshots).not.toHaveBeenCalled();
  expect(api.queryProvider).toHaveBeenCalledTimes(2);

  changeVisibility("visible");
  await waitFor(() => expect(api.getHistory).toHaveBeenCalledTimes(2));
  expect(api.getSnapshots).toHaveBeenCalledTimes(1);
  selectPanel("accounts");
  await emit("provider-state-changed");
  expect(api.getHistory).toHaveBeenCalledTimes(2);
  expect(document.querySelector("[data-card-id='p']")).toBe(card);
  await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
  expect(api.getSnapshots).toHaveBeenCalledTimes(2);
});

it("悬停隐藏时不走时钟和结果事件；唤起即校时并补取整表与设置", async () => {
  render(<HoverPanel />);
  await screen.findByText("刚刚");
  await emit("hover-panel-hidden");
  vi.mocked(api.getProviderStates).mockClear();
  vi.mocked(api.getSettings).mockClear();
  vi.mocked(api.getSnapshots).mockClear();
  await act(async () => { await vi.advanceTimersByTimeAsync(120_000); });
  await emit("provider-state-changed");
  expect(api.getProviderStates).not.toHaveBeenCalled();
  expect(api.getSnapshots).not.toHaveBeenCalled();
  expect(screen.getByText("刚刚")).toBeTruthy();

  await emit("hover-panel-shown");
  expect(screen.getByText("2 分钟前")).toBeTruthy();
  expect(api.getSettings).toHaveBeenCalledTimes(1);
  expect(api.getProviderStates).toHaveBeenCalledTimes(1);
  await emit("provider-state-changed");
  expect(api.getProviderStates).toHaveBeenCalledTimes(2);
  changeVisibility("hidden");
  await emit("provider-state-changed");
  expect(api.getProviderStates).toHaveBeenCalledTimes(2);
});
