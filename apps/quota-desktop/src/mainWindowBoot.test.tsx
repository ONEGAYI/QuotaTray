// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { StrictMode, Suspense } from "react";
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
  vi.doUnmock("./components/EditDialog");
  vi.doUnmock("./components/SettingsDialog");
  vi.doUnmock("./components/AvatarDialog");
  vi.doUnmock("react-dom/client");
  localStorage.clear();
  vi.doUnmock("./components/GuideViewer");
  vi.doUnmock("./components/UsageStatsPage");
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
  const take = vi.fn(() => false).mockReturnValueOnce(true);
  mockIPC((cmd, args) => {
    switch (cmd) {
      case "get_boot_state": return boot.promise;
      case "take_pending_instance_notice": return take();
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
  await act(async () => boot.resolve({ ready: true, platform: "desktop", instanceAlreadyRunning: false }));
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
  const immediate = vi.fn();

  const close = vi.fn();
  mockIPC((cmd, args) => {
    switch (cmd) {
      case "get_boot_state": return boot;
      case "take_pending_instance_notice": return takeNotice();
      case "get_settings": return { theme: "light", language: "zh", refresh_interval_minutes: 5, low_balance_remaining_percent: 20, balance_recovery_threshold_percent: 95, usage_comparison_series: [] };
      case "list_providers":
        if (samples.failList) throw new Error("read failed");
        return ids.map((id) => ({ id, name: id, enabled: true, kind: { type: "native", provider: "deepseek" } }));
      case "schedule_reorder_providers": {
        const { ids, baseIds, receipt } = args as {ids: string[]; baseIds: string[]; receipt: {onmessage: (saved: boolean) => void}};
        void Promise.resolve(reorder({ids, baseIds})).then(() => receipt.onmessage(true), () => receipt.onmessage(false));
        return;
      }
      case "reorder_providers": return immediate(args);
      case "plugin:window|close": return close();
      case "get_message_center_state": return { messages: [], seen: [] };
      case "webdav_status": case "webdav_sync": if (samples.failDav) throw new Error("sync unavailable"); return samples.webdav ?? { enabled:false, rows:[], error:null };
      case "get_snapshots": case "get_provider_states": return samples[cmd] ?? {};
      case "get_querying_providers": case "list_native_metas": case "set_app_foreground": case "get_history": return [];
      case "plugin:window|is_maximized": return false;
    }
  }, { shouldMockEvents: true });
  return { reorder, immediate, close };
}

it("移动端同步状态读取失败不显示首次配对，重试后才判断空态", async () => {
  history.replaceState(null,"","/index.html?platform=android");
  const samples = { failDav:true };
  mockMain(Promise.resolve({platform:"android"}),[],()=>false,samples);
  await mountWindow();
  const retry=await screen.findByRole("button",{name:zh["card.retry"]});
  expect(screen.queryByText(zh["start.mobile"])).toBeNull();
  samples.failDav=false;
  fireEvent.click(retry);
  expect(await screen.findByText(zh["start.mobile"])).toBeTruthy();
});

it("账户读取失败可直接重试加载",async()=>{
  const samples={failList:true};
  mockMain(Promise.resolve({platform:"desktop"}),["恢复账户"],()=>false,samples);
  await mountWindow();
  const retry=await screen.findByRole("button",{name:zh["card.retry"]});
  samples.failList=false;
  fireEvent.click(retry);
  expect(await screen.findByText("恢复账户")).toBeTruthy();
});

it.each([{ids: []}, {ids: ["Local"]}])("电脑快照和本机条目各自计数，本机为空不显示零账户 $ids", async ({ids}) => {
  history.replaceState(null, "", "/index.html?platform=android");
  const webdav = { enabled:true, error:null, rows:[{provider:"codex",at:Date.now(),windows:[
    {label:"week",remaining:44,unit:"%",reset_at:Date.now()+86_400_000},
  ]}] };
  mockMain(Promise.resolve({platform:"android"}), ids, () => false, { webdav });
  await mountWindow();
  const panel=await screen.findByRole("tabpanel");
  await within(panel).findByText("44%");
  expect(screen.queryByText("0 个账户")).toBeNull();
  expect(within(panel).getByRole("heading",{name:/电脑快照.*1/})).toBeTruthy();
  expect(within(panel).queryAllByRole("heading",{name:/本机账户.*1/})).toHaveLength(ids.length);
  expect(within(panel).getByText("每周额度")).toBeTruthy();
  expect(within(panel).getByRole("meter").getAttribute("aria-valuenow")).toBe("44");
  expect(screen.queryByText("week")).toBeNull();
  expect(screen.queryByText(zh["app.emptyTitle"])).toBeNull();
});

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

it("只以注册监听后的读清回执为准，不重播启动快照里的提示", async () => {
  const take = vi.fn(() => false);
  mockMain(Promise.resolve({ platform: "desktop", instanceAlreadyRunning: true }), [], take);
  await mountWindow();
  await waitFor(() => expect(take).toHaveBeenCalledOnce());
  expect(screen.queryByText(zh["app.instanceRunning"])).toBeNull();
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

it("断网冷启动仍呈现本地账户，收到变更后离线重读列表", async () => {
  const { onlineManager } = await import("@tanstack/react-query");
  const ids = ["本地甲"];
  mockMain(Promise.resolve({ platform: "desktop" }), ids);
  onlineManager.setOnline(false);
  try {
    await mountWindow();
    expect(await screen.findByText("本地甲")).toBeTruthy();
    ids.splice(0, 1, "本地乙");
    await act(async () => { await emit("providers-changed", { listOnly: true }); });
    expect(await screen.findByText("本地乙")).toBeTruthy();
    expect(screen.queryByText("本地甲")).toBeNull();
  } finally { onlineManager.setOnline(true); }
});

it.each(["编辑", "设置"])("离线保存%s仍调用本地 IPC 并关闭弹窗", async (kind) => {
  const { onlineManager } = await import("@tanstack/react-query");
  mockMain(Promise.resolve({ platform: "desktop" }), ["账户甲"]);
  const { api } = await import("./api");
  const edit = vi.spyOn(api, "upsertProvider").mockResolvedValue(undefined);
  const settings = vi.spyOn(api, "saveSettings").mockResolvedValue(undefined);
  onlineManager.setOnline(false);
  try {
    await mountWindow();
    await screen.findByText("账户甲");
    fireEvent.click(screen.getByRole("button", {name:kind === "编辑" ? zh["card.edit"] : zh["app.settings"]}));
    if (kind === "编辑") fireEvent.change(await screen.findByDisplayValue("账户甲"), {target:{value:"离线新名"}});
    const dialog = await screen.findByRole("dialog");
    fireEvent.click(await within(dialog).findByRole("button", {name:kind === "编辑" ? zh["common.save"] : zh["settings.save"]}));
    await waitFor(() => expect(kind === "编辑" ? edit : settings).toHaveBeenCalledOnce());
    if (kind === "编辑") expect(edit.mock.calls[0][0].name).toBe("离线新名");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  } finally { onlineManager.setOnline(true); }
});

it.each([
  ["EditDialog", zh["card.edit"]],
  ["SettingsDialog", zh["app.settings"]],
  ["AvatarDialog", zh["avatar.open"]],
])("%s 首次加载同步隔离遮罩，返回、就绪和 Esc 均只占一层", async (name, label) => {
  const chunk = pending<void>();
  const module = "./components/" + name;
  vi.doMock(module, async () => { await chunk.promise; return vi.importActual(module); });
  mockMain(Promise.resolve({platform:"android"}), ["甲"]);
  await mountWindow();
  const open = await screen.findByRole("button", {name:label});
  try {
    fireEvent.click(open);
    const loading = screen.getByRole("dialog");
    expect(within(loading).getByRole("status").getAttribute("aria-busy")).toBe("true");
    fireEvent.click(loading.closest(".qt-dialog-backdrop")!);
    expect(screen.getAllByRole("dialog")).toEqual([loading]);
    history.back();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    fireEvent.click(open);
    const frame = screen.getByRole("dialog");
    const layer = history.state.qtDialogId;
    const push = vi.spyOn(history, "pushState");
    await act(async () => chunk.resolve());
    await waitFor(() => expect(within(frame).queryByRole("status")).toBeNull());
    expect(screen.getByRole("dialog")).toBe(frame);
    expect(history.state.qtDialogId).toBe(layer);
    expect(push).not.toHaveBeenCalled();
    fireEvent.keyDown(frame, {key:"Escape"});
    expect(screen.queryByRole("dialog")).toBeNull();
  } finally { await act(async () => chunk.resolve()); }
});

it("指针有效松手立刻托管，落位动画结束不再提交", async () => {
  const {reorder} = mockMain(Promise.resolve({platform:"desktop"}), ["A","B"]);
  const {container} = await mountWindow();
  await screen.findByText("A");
  const [a,b] = container.querySelectorAll<HTMLElement>("[data-card-id]");
  const handle = a.querySelector<HTMLElement>(".qt-drag-handle")!;
  handle.setPointerCapture = () => {};
  [a,b].forEach((el, i) => vi.spyOn(el,"getBoundingClientRect").mockReturnValue({top:i*100,height:80} as DOMRect));
  vi.stubGlobal("PointerEvent", MouseEvent);
  let frame!: FrameRequestCallback;
  vi.stubGlobal("requestAnimationFrame", (f: FrameRequestCallback) => { frame=f; return 1; });
  fireEvent.pointerDown(handle, {button:0, clientY:0});
  fireEvent.pointerMove(window, {clientY:10});
  fireEvent.pointerMove(window, {clientY:130});
  act(() => frame(10));
  expect(reorder).not.toHaveBeenCalled();
  fireEvent.pointerUp(window, {clientY:130});
  expect(reorder).toHaveBeenCalledExactlyOnceWith({ids:["B","A"],baseIds:["A","B"]});
  expect(container.querySelector(".is-drag-active")).toBeTruthy();
  fireEvent(a, Object.assign(new Event("transitionend", {bubbles:true}), {propertyName:"transform"}));
  await waitFor(() => expect(container.querySelector(".is-drag-active")).toBeNull());
  expect(reorder).toHaveBeenCalledTimes(1);
});

it("Android 放弃草稿同时卸载编辑和确认层，只回到打开编辑器前的位置", async () => {
  const { DialogFrame } = await import("./components/ui");
  document.body.classList.add("qt-mobile-runtime");
  history.replaceState({base:"accounts"}, "");
  const close = vi.fn();
  const editor = <DialogFrame title="编辑" onClose={close}>原始内容</DialogFrame>;
  const view = render(editor);
  const editId = history.state.qtDialogId;
  try {
    view.rerender(<>{editor}<DialogFrame title="放弃" onClose={close}>确认</DialogFrame></>);
    expect(history.state.qtDialogId).not.toEqual(editId);
    view.unmount();
    await waitFor(() => expect(history.state).toEqual({base:"accounts"}));
    expect(close).not.toHaveBeenCalled();
  } finally { document.body.classList.remove("qt-mobile-runtime"); }
});

it("Android 编辑器拦截返回后继续保留编辑页历史层", async () => {
  const { DialogFrame } = await import("./components/ui");
  document.body.classList.add("qt-mobile-runtime");
  const cancel = vi.fn(() => false as const);
  try {
    render(<DialogFrame title="编辑" onClose={cancel}><p>草稿</p></DialogFrame>);
    const layer = history.state.qtDialogId;
    history.back();
    await waitFor(() => expect(cancel).toHaveBeenCalledOnce());
    expect(history.state?.qtDialogId).toBe(layer);
  } finally { document.body.classList.remove("qt-mobile-runtime"); }
});

it("StrictMode 只压入一层，重试按钮失去焦点后 Esc 仍可关闭", async () => {
  const {DialogFrame} = await import("./components/ui");
  document.body.classList.add("qt-mobile-runtime");
  const push = vi.spyOn(history, "pushState");
  const close = vi.fn();
  try {
    const frame = render(<StrictMode><DialogFrame title="账户" onClose={close}><button>重试</button></DialogFrame></StrictMode>);
    expect(push).toHaveBeenCalledTimes(1);
    const button = screen.getByRole("button", {name:"重试"});
    button.focus();
    frame.rerender(<StrictMode><DialogFrame title="账户" onClose={close}><p>加载中…</p></DialogFrame></StrictMode>);
    expect(document.activeElement).toBe(document.body);
    fireEvent.keyDown(document.activeElement!, {key:"Escape"});
    expect(close).toHaveBeenCalledOnce();
  } finally { document.body.classList.remove("qt-mobile-runtime"); }
});

it("弹窗正文重试失败不叠加 Android 返回历史，返回仍只关闭本层", async () => {
  vi.doMock("./components/EditDialog", () => { throw Error("unavailable chunk"); });
  mockMain(Promise.resolve({platform:"android"}));
  await mountWindow();
  fireEvent.click(await screen.findByRole("button", {name:zh["app.addAccount"]}));
  const frame = screen.getByRole("dialog");
  const layer = history.state.qtDialogId;
  const push = vi.spyOn(history, "pushState");
  fireEvent.click(await within(frame).findByRole("button", {name:"重新加载"}));
  expect(await within(frame).findByRole("button", {name:"重载窗口"})).toBeTruthy();
  expect(screen.getByRole("dialog")).toBe(frame);
  expect(history.state.qtDialogId).toBe(layer);
  expect(push).not.toHaveBeenCalled();
  history.back();
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

it.each([[null,"en-US","en"],["zh","en-US","zh-CN"],["system","zh-TW","zh-CN"]])("首帧语言先读偏好 %s，再按系统 %s 解析", async (setting, system, expected) => {
  if (setting) localStorage.setItem("quotatray.language", setting);
  vi.spyOn(navigator, "language", "get").mockReturnValue(system!);
  document.documentElement.lang = "initial";
  const render = vi.fn(() => expect(document.documentElement.lang).toBe(expected));
  vi.doMock("react-dom/client", () => ({default:{createRoot:() => ({render})}}));
  await import("./main");
  expect(render).toHaveBeenCalledOnce();
});

it("再次载入失败提供重载窗口与未保存草稿警告", async () => {
  const {lazyChunk} = await import("./components/ChunkErrorBoundary");
  document.documentElement.lang = "en";
  const load = vi.fn(async (): Promise<() => null> => { throw Error("load failed"); });
  const Page = lazyChunk(load);
  render(<Suspense fallback="…"><Page /></Suspense>);
  const retry = await screen.findByRole("button", {name:"Retry"});
  fireEvent.click(retry);
  expect(await screen.findByRole("button", {name:"Reload window"})).toBeTruthy();
  expect(screen.getByRole("alert").textContent).toMatch(/unsaved/i);
  expect(load).toHaveBeenCalledTimes(2);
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
  expect(reorder).toHaveBeenNthCalledWith(1, { ids: ["B", "A", "C"], baseIds: ["A", "B", "C"] });
  await waitFor(() => expect(container.querySelector("[data-card-id]")?.getAttribute("data-card-id")).toBe("B"));
  fireEvent.keyDown(handle, { key: "ArrowDown" });
  expect(reorder).toHaveBeenNthCalledWith(2, { ids: ["B", "C", "A"], baseIds: ["B", "A", "C"] });
  await act(async () => { await emit("tauri://close-requested"); });
  fireEvent(window, new Event("pagehide"));
  unmount();
  await act(async () => save.resolve());
  expect(close).not.toHaveBeenCalled();
  expect(reorder).toHaveBeenCalledTimes(2);
});

it("Android 排序立即写盘；旧失败不回滚新拖动，最新失败才回到确认序并提示", async () => {
  const { reorder, immediate } = mockMain(Promise.resolve({ platform: "android" }), ["A","B","C"]);
  let rejectFirst!: (e: Error) => void;
  let rejectLast!: (e: Error) => void;
  immediate.mockImplementationOnce(() => new Promise((_, no) => { rejectFirst = no; }))
    .mockImplementationOnce(() => new Promise((_, no) => { rejectLast = no; }));
  const { container } = await mountWindow();
  await screen.findByText("A");
  vi.stubGlobal("requestAnimationFrame", () => 0);
  const order = () => [...container.querySelectorAll("[data-card-id]")].map(n => n.getAttribute("data-card-id")).join("");
  const down = () => fireEvent.keyDown(container.querySelector("[data-card-id='A'] .qt-drag-handle")!, {key:"ArrowDown"});
  down();
  await waitFor(() => expect(order()).toBe("BAC"));
  down();
  await waitFor(() => expect(order()).toBe("BCA"));
  expect(immediate).toHaveBeenNthCalledWith(2, { ids: ["B","C","A"] });
  expect(reorder).not.toHaveBeenCalled();
  await act(async () => rejectFirst(new Error("private-path")));
  expect(order()).toBe("BCA");
  expect(screen.queryByRole("alert")).toBeNull();
  await act(async () => rejectLast(new Error("private-path")));
  await waitFor(() => expect(order()).toBe("ABC"));
  expect((await screen.findByRole("alert")).textContent).toMatch(/排序|顺序/);
  expect(container.textContent).not.toContain("private-path");
});

it("失败补读晚于下一次提交返回时，不覆盖已确认的新排序", async () => {
  const { reorder } = mockMain(Promise.resolve({ platform: "desktop" }), ["A","B","C"]);
  const { api } = await import("./api");
  const read = vi.spyOn(api, "listProviders");
  const { container } = await mountWindow();
  await screen.findByText("A");
  const obsolete = pending<Awaited<ReturnType<typeof api.listProviders>>>();
  read.mockClear().mockReturnValueOnce(obsolete.promise);
  reorder.mockRejectedValueOnce(new Error("private-path")).mockResolvedValueOnce(undefined);
  vi.stubGlobal("requestAnimationFrame", () => 0);
  const key = (id: string) => fireEvent.keyDown(container.querySelector(`[data-card-id='${id}'] .qt-drag-handle`)!, { key:"ArrowDown" });
  const order = () => [...container.querySelectorAll("[data-card-id]")].map(n => n.getAttribute("data-card-id")).join("");
  key("A");
  await screen.findByRole("alert");
  expect(read).toHaveBeenCalledOnce();
  key("B");
  await waitFor(() => expect(order()).toBe("ACB"));
  await act(async () => obsolete.resolve(["B","C","A"].map(id => ({id,name:id,enabled:true,kind:{type:"native",provider:"deepseek"}}))));
  expect(order()).toBe("ACB");
  expect(screen.queryByRole("alert")).toBeNull();
});

it("拖动期间只记补读意图，松手后才读取其他窗口删除后的列表", async () => {
  const ids = ["A", "B", "C"];
  const { reorder } = mockMain(Promise.resolve({ platform: "desktop" }), ids);
  const { api } = await import("./api");
  const reads = vi.spyOn(api, "listProviders");
  const { container } = await mountWindow();
  await screen.findByText("A");
  const handle = container.querySelector<HTMLElement>("[data-card-id='A'] .qt-drag-handle")!;
  handle.setPointerCapture = () => {};
  vi.stubGlobal("PointerEvent", MouseEvent);
  vi.stubGlobal("requestAnimationFrame", () => 0);
  vi.stubGlobal("matchMedia", () => ({ matches: true }));
  let fail!: () => void;
  reorder.mockImplementationOnce(() => new Promise((_, no) => { fail = () => no(new Error("冲突")); }));
  fireEvent.keyDown(handle, { key: "ArrowDown" });
  fireEvent.pointerDown(handle, { button: 0, clientY: 10 });
  fireEvent.pointerMove(window, { clientY: 40 });
  expect(container.querySelector(".is-drag-active")).toBeTruthy();
  reads.mockClear();
  await act(async () => { fail(); await emit("providers-changed", { listOnly: true }); });
  expect(reads).not.toHaveBeenCalled();
  ids.splice(1, 1);
  fireEvent.pointerCancel(window);
  await waitFor(() => expect(screen.queryByText("B")).toBeNull());
  expect(reads).toHaveBeenCalledOnce();
  expect(await screen.findByRole("alert")).toBeTruthy();
});

it("移动壳层接住账户与统计骨架，两页各自只在首次撤骨架时淡入", async () => {
  const chunk = pending<void>();
  vi.doMock("./components/UsageStatsPage", async () => {
    await chunk.promise;
    return { UsageStatsPage: () => <p>统计已就绪</p> };
  });
  mockMain(Promise.resolve({platform: "android"}));
  const { api } = await import("./api");
  const rows = pending<never[]>();
  vi.spyOn(api, "listProviders").mockReturnValue(rows.promise);
  const { container } = await mountWindow();
  const panel = await screen.findByRole("tabpanel");
  const skeleton = (selector: string) => panel.querySelector(selector)?.closest('[role="status"][aria-busy="true"]');
  expect(skeleton(".qt-skeleton-card")).toBeTruthy();
  const select = (name: string) => { fireEvent.click(screen.getByRole("tab", {name})); fireEvent.animationEnd(panel); };
  await act(async () => rows.resolve([]));
  const accounts = (await screen.findByText(zh["start.mobile"])).closest(".qt-panel-page")!;
  expect(accounts.classList.contains("qt-skeleton-reveal")).toBe(true);
  fireEvent.animationEnd(accounts);
  expect(accounts.classList.contains("qt-skeleton-reveal")).toBe(false);
  select(zh["app.usageStats"]);
  expect(skeleton(".qt-skeleton-plot")).toBeTruthy();
  await act(async () => chunk.resolve());
  const usage = (await screen.findByText("统计已就绪")).closest(".qt-panel-page")!;
  expect(usage.classList.contains("qt-skeleton-reveal")).toBe(true);
  fireEvent.animationEnd(usage);
  select(zh["app.accounts"]);
  select(zh["app.usageStats"]);
  expect(screen.getByText("统计已就绪")).toBeTruthy();
  expect(container.querySelector(".qt-skeleton-reveal")).toBeNull();
});

it("加载失败后原地重试重新请求模块，不卸载旁边的输入框", async () => {
  const { lazyChunk } = await import("./components/ChunkErrorBoundary");
  const load = vi.fn(async () => () => <p>已就绪</p>).mockRejectedValueOnce(new Error("chunk unavailable"));
  const Page = lazyChunk(load);
  render(<><input aria-label="草稿" defaultValue="保留" /><Suspense fallback="等待"><Page /></Suspense></>);
  const draft = screen.getByLabelText("草稿");
  const failure = await screen.findByRole("alert");
  fireEvent.click(within(failure).getByRole("button"));
  expect(await screen.findByText("已就绪")).toBeTruthy();
  expect(load).toHaveBeenCalledTimes(2);
  expect(screen.getByDisplayValue("保留")).toBe(draft);
});

it.each(["返回", "加载失败"])("Android 指引正文未就绪时%s只影响顶层，编辑草稿保持原值", async (action) => {
  const chunk = pending<void>();
  vi.doMock("./components/GuideViewer", async () => { await chunk.promise; throw new Error("chunk unavailable"); });
  mockMain(Promise.resolve({platform: "android"}));
  const { api } = await import("./api");
  vi.spyOn(api, "listProviders").mockResolvedValue([{id:"ali", name:"原名", enabled:true, kind:{type:"native", provider:"aliyun_bss"}}]);
  vi.spyOn(api, "listNativeMetas").mockResolvedValue([{id:"aliyun_bss", name:"Aliyun", uses_api_key2:true,
    uses_cli_credentials:false, supports_plan_variant:false, custom_models:[], pricing:null, pricing_by_currency:{}, console_url:null}]);
  await mountWindow();
  fireEvent.click(await screen.findByRole("button", {name: zh["card.edit"]}));
  const name = await screen.findByDisplayValue("原名");
  fireEvent.change(name, {target:{value:"未保存草稿"}});
  const editHistory = history.state.qtDialogId;
  fireEvent.click(screen.getByRole("button", {name:zh["edit.guideButton"]}));
  try {
    const guide = screen.getByRole("dialog", {name:zh["edit.guideButton"]});
    expect(history.state.qtDialogId).not.toBe(editHistory);
    if (action === "返回") history.back();
    else {
      await act(async () => chunk.resolve());
      expect(await within(guide).findByRole("alert")).toBeTruthy();
      fireEvent.click(within(guide).getByRole("button", { name: zh["titlebar.close"] }));
    }
    await waitFor(() => expect(screen.queryByRole("dialog", {name:zh["edit.guideButton"]})).toBeNull());
    expect(screen.getByDisplayValue("未保存草稿")).toBe(name);
  } finally { await act(async () => chunk.resolve()); }
});

it.each([true,false])("初始化中的重开窗口禁止操作，完成事件刷新到 ready=%s", async (success) => {
  let flags = { pendingPortableInit:false, portableInitInProgress:true, ready:false };
  mockIPC((cmd) => {
    if (cmd === "get_boot_state") return { platform:"desktop", ...flags };
    if (cmd === "get_settings") return { theme:"light", language:"zh" };
    if (cmd === "get_message_center_state") return {messages:[], seen:[]};
    if (["list_providers","list_native_metas","get_querying_providers","set_app_foreground"].includes(cmd)) return [];
    return null;
  }, { shouldMockEvents:true });
  await mountWindow();
  const button = await screen.findByRole("button", { name:/初始化中/ });
  expect((button as HTMLButtonElement).disabled).toBe(true);
  expect((screen.getByRole("button", { name:zh["portable.cancel"] }) as HTMLButtonElement).disabled).toBe(true);
  flags = { ready:success, pendingPortableInit:!success, portableInitInProgress:false };
  await act(async () => { await emit("portable-init-finished"); });
  if (success) expect(await screen.findByText(zh["app.emptyTitle"])).toBeTruthy();
  else await waitFor(() => expect((screen.getByRole("button", {name:zh["portable.cancel"]}) as HTMLButtonElement).disabled).toBe(false));
});

it("Android 缓存显式主题，静态 URL 从首帧到设置到达前都保持深色", async () => {
  mockIPC(cmd => cmd === "get_settings" ? { theme:"dark",language:"zh" } : new Promise(() => {}), { shouldMockEvents:true });
  const first = await mountWindow();
  await waitFor(() => expect(document.documentElement.classList.contains("dark")).toBe(true));
  first.unmount();
  vi.resetModules();
  document.documentElement.classList.remove("dark");
  applyInitialThemeClass("");
  expect(document.documentElement.classList.contains("dark")).toBe(true);
  applyInitialThemeClass("?theme=light");
  expect(document.documentElement.classList.contains("dark")).toBe(false);
  mockIPC(() => new Promise(() => {}), { shouldMockEvents:true });
  applyInitialThemeClass("");
  await mountWindow();
  expect(document.documentElement.classList.contains("dark")).toBe(true);
  localStorage.clear();
});
