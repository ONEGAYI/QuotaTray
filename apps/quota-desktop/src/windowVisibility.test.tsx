// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { StrictMode, type ComponentProps, type PropsWithChildren } from "react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { useSessionMessages } from "./useSessionMessages";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import App from "./App";
import HoverPanel from "./components/HoverPanel";
import { api } from "./api";
import { zh } from "./i18n/zh";
import type { MessageCenterSnapshot } from "./api";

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
    takePendingInstanceNotice: async () => false,
    setHoverPanelBusy: vi.fn(async () => {}),
    setMainWindowTab: vi.fn(async () => {}),
    listProviders: async () => [{ id: "p", name: "账户甲", enabled: true, kind: { type: "native", provider: "deepseek" } }],
    getSettings: vi.fn(async () => ({
      language: "zh", refresh_interval_minutes: 1, usage_comparison_series: [], hover_panel_mode: "single",
    })),
    setAppForeground: vi.fn(async () => []),
    getQueryingProviders: vi.fn(async () => []),
    getMessageCenterState: vi.fn(async () => ({ messages: [], seen: [] })),
    markMessageCenterSeen: vi.fn(),
    dismissMessageCenterItem: vi.fn(),
    listNativeMetas: async () => [],
    getSnapshots: vi.fn(async () => ({ p: { at: sampleAt, data: [{ remaining: 10, unit: "CNY" }] } })),
    getProviderStates: vi.fn(async () => ({})),
    getHistory: vi.fn(async () => []),
    queryProvider: vi.fn(async () => ({ at: sampleAt, ok: true, data: [], error: null })),
  },
}));
vi.mock("./theme", () => ({ ThemeProvider: ({ children }: PropsWithChildren) => children }));
vi.mock("./components/TitleBar", async () => {
  const { MessageCenter } = await import("./components/MessageCenter");
  return { TitleBar: (p: ComponentProps<typeof import("./components/TitleBar").TitleBar>) =>
    <MessageCenter messages={p.messages} seen={p.messageSeen} onSeenAll={p.onMessagesSeen} onDismiss={p.onDismissMessage} /> };
});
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

it("Android StrictMode 两次挂载只移交一次，首次读取的两张恢复卡都可见", async () => {
  const reads = vi.mocked(api.setAppForeground);
  const notices = ["A","B"].map((id) => ({kind:"balance-recovered" as const, provider_id:id, name:id, remaining_percent:90, at:sampleAt}));
  let finish!: () => void;
  reads.mockImplementationOnce(() => new Promise(resolve => { finish = () => resolve(notices); }));
  function Inbox() {
    return <output>{useSessionMessages(false).messages.map(m => "name" in m ? m.name : "").join(",")}</output>;
  }
  render(<StrictMode><QueryClientProvider client={new QueryClient()}><Inbox /></QueryClientProvider></StrictMode>);
  await act(async () => finish());
  expect(reads).toHaveBeenCalledTimes(1);
  expect(screen.getByText("A,B")).toBeTruthy();
});

it("桌面主窗只消费共享结果；切页、收托盘、托盘刷新均不发起平台查询", async () => {
  render(<App />);
  await screen.findByText("账户甲");
  await waitFor(() => expect(api.getProviderStates).toHaveBeenCalled());
  expect(api.getQueryingProviders).toHaveBeenCalledOnce();
  expect(api.getMessageCenterState).toHaveBeenCalledOnce();
  expect(api.queryProvider).not.toHaveBeenCalled();
  const card = document.querySelector("[data-card-id='p']");
  expect(card).not.toBeNull();
  expect(api.getHistory).not.toHaveBeenCalled();
  Object.values(dialogs).forEach((dialog) => expect(dialog).not.toHaveBeenCalled());
  selectPanel("usage");
  // 等同一份懒加载模块就绪，再断言该页实际发出了 IPC；不把磁盘转译耗时算进断言超时。
  await act(async () => { await import("./components/UsageStatsPage"); });
  await waitFor(() => expect(api.getHistory).toHaveBeenCalledTimes(1));
  expect(document.querySelector("[data-card-id='p']")).toBe(card);

  changeVisibility("hidden");
  vi.mocked(api.getSnapshots).mockClear();
  await act(async () => { await vi.advanceTimersByTimeAsync(60_001); });
  await emit("provider-state-changed");
  expect(api.getHistory).toHaveBeenCalledTimes(1);
  expect(api.getSnapshots).not.toHaveBeenCalled();
  await emit("refresh-now");
  expect(api.queryProvider).not.toHaveBeenCalled();

  changeVisibility("visible");
  await waitFor(() => expect(api.getHistory).toHaveBeenCalledTimes(2));
  selectPanel("accounts");
  await emit("provider-state-changed");
  expect(api.getHistory).toHaveBeenCalledTimes(2);
  expect(document.querySelector("[data-card-id='p']")).toBe(card);
  await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
  expect(api.queryProvider).not.toHaveBeenCalled();
});

it("主窗重挂只读后端卡片与已读态，按铃和关闭分别写回会话中心", async () => {
  const item = { kind: "update-ready", version: "2.1" } as const;
  let session: MessageCenterSnapshot = { messages: [item], seen: [] };
  vi.mocked(api.getMessageCenterState).mockImplementation(async () => session);
  vi.mocked(api.markMessageCenterSeen).mockImplementation(async () => (session = { ...session, seen: ["update-ready:2.1"] }));
  vi.mocked(api.dismissMessageCenterItem).mockImplementation(async () => (session = { messages: [], seen: [] }));
  const view = render(<App />);
  await waitFor(() => expect(document.querySelector(".qt-msg-dot")).not.toBeNull());
  fireEvent.click(screen.getByRole("button", { name: zh["titlebar.messages"] }));
  expect(await screen.findByText(zh["msgCenter.updateReadyTitle"])).toBeTruthy();
  await waitFor(() => expect(document.querySelector(".qt-msg-dot")).toBeNull());
  expect(api.markMessageCenterSeen).toHaveBeenCalledOnce();
  view.unmount();
  await act(async () => { render(<App />); });
  expect(api.getMessageCenterState).toHaveBeenCalledTimes(2);
  expect(document.querySelector(".qt-msg-dot")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: zh["titlebar.messages"] }));
  fireEvent.click(await screen.findByRole("button", { name: zh["msgCenter.dismiss"] }));
  await screen.findByText(zh["msgCenter.empty"]);
  expect(api.dismissMessageCenterItem).toHaveBeenCalledWith("update-ready:2.1");
  session = { messages: [item], seen: [] };
  await emit("message-center-changed");
  await waitFor(() => expect(document.querySelector(".qt-msg-dot")).not.toBeNull());
  expect(api.queryProvider).not.toHaveBeenCalled();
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
