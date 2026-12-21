// @vitest-environment jsdom
// 冷启动用真实账户、设置、快照查询和可控 IPC；静态渲染契约预填相同的查询缓存。
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { renderToStaticMarkup } from "react-dom/server";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { en } from "../i18n/en";
import { zh } from "../i18n/zh";
import type { ProviderEntry, QueryOutcome, SnapshotEntry, UsageData } from "../types";
import HoverPanel from "./HoverPanel";

const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
const ipc = vi.hoisted(() => ({
  listProviders: vi.fn(),
  getSettings: vi.fn(),
  getSnapshots: vi.fn(),
  setHoverPanelBusy: vi.fn(async () => {}),
  hideHoverPanel: vi.fn(),
  setHoverPanelPointerInside: vi.fn(),
}));

// 数据经 vi.hoisted 供 mock 工厂读取（工厂先于模块求值，闭包变量会 TDZ）
const ctx = vi.hoisted(() => ({
  lang: "zh" as "zh" | "en",
  snapshots: {} as Record<string, SnapshotEntry>,
  states: {} as Record<string, QueryOutcome>,
  querying: new Set<string>(),
  providers: [] as ProviderEntry[],
  mode: "single" as "multi" | "single",
  trayIconEntryId: null as string | null,
}));

vi.mock("../i18n", () => ({
  LangProvider: ({ children }: { children: ReactNode }) => <>{children}</>,
  useLang: () => ({
    lang: ctx.lang,
    t: (key: keyof typeof zh) => (ctx.lang === "zh" ? zh : en)[key],
  }),
}));
vi.mock("../theme", () => ({
  // 面板有自己的常驻 QueryClient；用独立缓存隔开每个测试的冷、热启动。
  ThemeProvider: ({ children }: { children: ReactNode }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>,
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => {} }));
vi.mock("../api", () => ({
  api: {
    ...ipc,
    openMainWindow: vi.fn(),
    queryProvider: vi.fn(),
    patchSettings: vi.fn(),
    upsertProvider: vi.fn(),
    setProviderTrayWindow: vi.fn(),
  },
}));
vi.mock("../queries", async (importOriginal) => ({
  ...await importOriginal<typeof import("../queries")>(),
  useProviderStateEvents: () => {},
  useQueryingProviders: () => ctx.querying,
  useRefreshNow: () => {},
  useHoverPanelShown: () => {},
  useHoverPanelHidden: () => {},
  useNativeMetas: () => ({ data: undefined }),
  useProviderStates: () => ({ data: ctx.states, isFetching: false }),
  usePeakFlipTick: () => Date.UTC(2026, 8, 26),
}));

function provider(id: string, name: string, enabled = true): ProviderEntry {
  return {
    id,
    name,
    kind: { type: "native", provider: "deepseek" },
    enabled,
  } satisfies ProviderEntry;
}

beforeEach(() => {
  vi.stubGlobal("innerHeight", 520);
  ctx.lang = "zh";
  ctx.mode = "single";
  ctx.trayIconEntryId = null;
  ctx.providers = [provider("p1", "账户")];
  ctx.snapshots = {};
  ctx.states = {};
  ctx.querying.clear();
});
afterEach(() => {
  cleanup();
  client.clear();
  window.history.replaceState(null, "", "/");
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

function settingsData() {
  return {
    hover_panel_mode: ctx.mode,
    tray_icon_entry_id: ctx.trayIconEntryId,
    ring_units_per_circle: 100,
    low_balance_remaining_percent: 20,
  };
}

function renderCachedPanel(): string {
  client.setQueryData(["snapshots"], ctx.snapshots);
  client.setQueryData(["providers"], ctx.providers);
  client.setQueryData(["settings"], settingsData());
  return renderToStaticMarkup(<HoverPanel />);
}

/** 快照注入渲染：deriveProviderCardState 的 snapshot 分支（与主页真实链路同构）。 */
function renderPanel(data: UsageData[], tray_window_ids?: string[]): string {
  ctx.snapshots = {
    p1: { data, tray_window_ids, at: Date.UTC(2026, 8, 26, 12, 0, 0) },
  };
  return renderCachedPanel();
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

function mountPending(search: string) {
  window.history.replaceState(null, "", search);
  const providers = deferred<ProviderEntry[]>();
  const settings = deferred<ReturnType<typeof settingsData>>();
  const snapshots = deferred<Record<string, SnapshotEntry>>();
  ipc.listProviders.mockReturnValue(providers.promise);
  ipc.getSettings.mockReturnValue(settings.promise);
  ipc.getSnapshots.mockReturnValue(snapshots.promise);
  return { ...render(<HoverPanel />), providers, settings, snapshots };
}

describe("悬停面板冷启动", () => {
  it.each([true, false])("减少动态时结束首屏入场，恢复动效不重播（初始减少：%s）", async (initial) => {
    const media = Object.assign(new EventTarget(), { matches: initial });
    vi.stubGlobal("matchMedia", () => media);
    const { providers, container } = mountPending("?view=tray-hover");
    expect(screen.getByRole("status", { busy: true })).toBeTruthy();
    await act(async () => providers.resolve([]));
    const panel = (await screen.findByText(zh["hover.noEnabled"])).closest(".qt-hover-panel")!;
    expect(panel.classList.contains("qt-skeleton-reveal")).toBe(!initial);
    for (const matches of [true, false]) {
      act(() => {
        media.matches = matches;
        media.dispatchEvent(new Event("change"));
      });
      expect(container.querySelector(".qt-skeleton-reveal")).toBeNull();
    }
  });

  it("账户和设置先返回时保留骨架，首份快照到达后直接显示余额", async () => {
    ctx.mode = "multi";
    const { providers, settings, snapshots, rerender } = mountPending("?view=tray-hover&mode=multi");
    const skeleton = screen.getByRole("status", { busy: true });
    expect(skeleton.querySelectorAll(".qt-hover-row").length).toBeGreaterThan(1);
    expect(skeleton.closest(".qt-skeleton-reveal")).toBeNull();

    await act(async () => providers.resolve([provider("p1", "测试账户")]));
    expect(screen.getByRole("status", { busy: true })).toBe(skeleton);
    expect(screen.queryByText("测试账户")).toBeNull();
    await act(async () => settings.resolve(settingsData()));
    rerender(<HoverPanel />);
    expect(screen.getByRole("status", { busy: true })).toBe(skeleton);
    expect(screen.queryByText("测试账户")).toBeNull();
    await act(async () => snapshots.resolve({ p1: { data: [{ remaining: 62.97, unit: "CNY" }], at: Date.now() } }));
    const list = await screen.findByRole("group", { name: zh["hover.accounts"] });
    expect(within(list).getByRole("button", { name: /测试账户/ })).toBeTruthy();
    expect(list.textContent).toContain("62.97");
    expect(list.closest(".qt-skeleton-reveal")).not.toBeNull();
    expect(screen.queryByRole("status", { busy: true })).toBeNull();

    // 即使缓存被重置为「无数据、等待中」，这次挂载的首屏也已结束。
    const reload = deferred<ProviderEntry[]>();
    ipc.listProviders.mockReturnValue(reload.promise);
    await act(async () => { void client.resetQueries({ queryKey: ["providers"] }); });
    expect(await screen.findByText(zh["hover.noEnabled"])).toBeTruthy();
    expect(screen.queryByRole("status", { busy: true })).toBeNull();
  });

  it("快照慢于实时数据时直接显示目标账户；别的账户先返回不能撤掉单账户骨架", async () => {
    const outcome = { ok: true, data: [{ remaining: 31.45, unit: "CNY" }], at: Date.now(), error: null };
    ctx.states = { other: outcome };
    const { providers, settings, rerender, container } = mountPending("?view=tray-hover&mode=single");
    await act(async () => {
      providers.resolve(ctx.providers);
      settings.resolve(settingsData());
    });
    rerender(<HoverPanel />);
    expect(screen.getByRole("status", { busy: true })).toBeTruthy();
    ctx.states.p1 = outcome;
    rerender(<HoverPanel />);
    expect(screen.queryByRole("status", { busy: true })).toBeNull();
    expect(container.querySelector(".qt-hover-hero")?.textContent).toContain("31.45");
  });

  it("单账户紧凑提示在正常窗口高度也生效；等待期间指针进出与 Esc 仍通知后端", () => {
    const { container } = mountPending("?view=tray-hover&mode=single&compact=1");
    const skeleton = screen.getByRole("status", { busy: true });
    expect(skeleton.querySelector(".qt-skeleton-ring")).not.toBeNull();
    expect(skeleton.querySelectorAll(".qt-skeleton-progress")).toHaveLength(1);
    expect(skeleton.querySelector(".qt-hover-list, .qt-hover-footer")).toBeNull();

    // 骨架本身 pointer-events: none，真正命中的是覆盖整窗的外层。
    const surface = container.firstElementChild!;
    expect(surface).not.toBe(skeleton);
    fireEvent.pointerEnter(surface);
    fireEvent.pointerLeave(surface);
    expect(ipc.setHoverPanelPointerInside.mock.calls).toEqual([[true], [false]]);
    fireEvent.keyDown(window, { key: "Escape" });
    expect(ipc.hideHoverPanel).toHaveBeenCalledTimes(1);
  });

  it("首轮设置失败立即让出骨架，账户查询仍挂起也能使用常规面板", async () => {
    const { settings } = mountPending("?view=tray-hover&mode=multi");
    expect(screen.getByRole("status", { busy: true })).toBeTruthy();
    await act(async () => settings.reject(new Error("设置读取失败")));
    expect((await screen.findByRole("alert")).textContent).toBe("设置读取失败");
    expect(await screen.findByRole("button", { name: zh["hover.close"] })).toBeTruthy();
    expect(screen.queryByRole("status", { busy: true })).toBeNull();
  });

  it("缓存已就绪时后台重取保留账户，不出骨架也不播放首屏淡入", () => {
    ctx.mode = "multi";
    client.setQueryData(["providers"], [provider("p1", "已缓存账户")]);
    client.setQueryData(["snapshots"], ctx.snapshots);
    client.setQueryData(["settings"], settingsData());
    const { container } = mountPending("?view=tray-hover&mode=single");
    expect(ipc.listProviders).toHaveBeenCalledOnce();
    expect(ipc.getSettings).toHaveBeenCalledOnce();
    expect(screen.getByRole("button", { name: /已缓存账户/ })).toBeTruthy();
    expect(container.querySelector('[aria-busy="true"], .qt-skeleton-reveal')).toBeNull();
  });
});

describe("用量列表进度条方向（剩余填充，PR #146 review 修复项 1）", () => {
  it("进度条按剩余比例填充：used 42 → width 58%，与同行文案「剩余 58%」、圆环口径一致", () => {
    const html = renderPanel([{ used: 42, unit: "%", plan_name: "GLM Coding Plan（5h）" }]);
    // 同行文案剩余口径（不回归）
    expect(html).toContain("剩余 58%");
    // 填充与可访问值同为剩余：58 而非已用 42
    expect(html).toMatch(/<div class="qt-hover-progress"[^>]*aria-valuenow="58"/);
    expect(html).toContain(`style="width:58%"`);
    expect(html).not.toContain(`style="width:42%"`);
  });

  it("多窗口各按自身剩余比例填充（5h 剩 58、week 剩 20）", () => {
    const html = renderPanel([
      { used: 42, unit: "%", plan_name: "GLM Coding Plan（5h）" },
      { used: 80, unit: "%", plan_name: "GLM Coding Plan（week）" },
    ]);
    expect(html).toContain(`style="width:58%"`);
    expect(html).toContain(`style="width:20%"`);
    expect(html).not.toContain(`style="width:42%"`);
    expect(html).not.toContain(`style="width:80%"`);
  });

  it("纯金额窗口无百分比原材料，不渲染进度条", () => {
    const html = renderPanel([{ remaining: 62.97, unit: "CNY" }]);
    expect(html).not.toContain("qt-hover-progress");
  });
});

describe("hero 措辞（PR #146 review 修复项 2：en 与 Rust i18n.rs 的 Left 成对）", () => {
  it("en 单窗口 hero label 为 Left（zh 剩余额度），不残留 Remaining", () => {
    ctx.lang = "en";
    const html = renderPanel([{ used: 42, unit: "%" }]);
    expect(html).toContain("Left");
    expect(html).not.toContain("Remaining");
    ctx.lang = "zh";
    expect(renderPanel([{ used: 42, unit: "%" }])).toContain("剩余额度");
  });

  it("en 多窗口 hero label 带剩余短标注：Left 5h（zh 剩余 5h）", () => {
    ctx.lang = "en";
    const html = renderPanel([
      { used: 42, unit: "%", plan_name: "GLM Coding Plan（5h）" },
      { used: 80, unit: "%", plan_name: "GLM Coding Plan（week）" },
    ]);
    expect(html).toContain("Left 5h");
    expect(html).not.toContain("Remaining");
    ctx.lang = "zh";
    expect(renderPanel([
      { used: 42, unit: "%", plan_name: "GLM Coding Plan（5h）" },
      { used: 80, unit: "%", plan_name: "GLM Coding Plan（week）" },
    ])).toContain("剩余 5h");
  });
});

describe("多条目列表（spec #151 / T-29）", () => {
  beforeEach(() => {
    ctx.mode = "multi";
    ctx.trayIconEntryId = "p2";
    ctx.providers = [
      provider("p1", "账户甲"),
      provider("p2", "账户乙"),
      provider("p3", "已禁用", false),
    ];
    ctx.snapshots = {
      p1: { data: [{ used: 42, unit: "%", plan_name: "5h" }], at: Date.UTC(2026, 8, 26, 12, 0, 0) },
      p2: {
        data: [
          { used: 84, unit: "%", plan_name: "GLM Coding Plan（5h）" },
          { used: 1, unit: "%", plan_name: "GLM Coding Plan（MCP）" },
        ],
        at: Date.UTC(2026, 8, 26, 12, 0, 0),
      },
    };
  });

  it("只渲染启用条目，禁用条目不出现", () => {
    const html = renderCachedPanel();
    expect(html).toContain("账户甲");
    expect(html).toContain("账户乙");
    expect(html).not.toContain("已禁用");
    expect((html.match(/id="qt-hover-row-/g) ?? []).length).toBe(2);
  });

  it("显示目标无数据时仍保留头像环（只画轨道，标记身份不依赖数值）", () => {
    ctx.snapshots = {};
    const html = renderCachedPanel();
    expect((html.match(/qt-hover-avatar-ring/g) ?? []).length).toBe(1);
    expect(html).not.toContain("qt-hover-avatar-value");
  });

  it("显示目标只有一个：托盘圆环数据源那一行带头像进度环", () => {
    const html = renderCachedPanel();
    expect((html.match(/qt-hover-avatar-ring/g) ?? []).length).toBe(1);
    // 目标行（p2）同时带 is-target 修饰
    expect((html.match(/class="qt-hover-row is-target/g) ?? []).length).toBe(1);
  });

  it("多窗口条目逐窗口展示指标：剩余 5h 16% 与 剩余 MCP 99% 同屏", () => {
    const html = renderCachedPanel();
    expect(html).toContain("剩余 5h");
    expect(html).toContain("16%");
    expect(html).toContain("剩余 MCP");
    expect(html).toContain("99%");
  });

  it("低余额窗口的数值带警示类（剩余 16% ≤ 阈值 20）", () => {
    const html = renderCachedPanel();
    expect(html).toMatch(/<b class="is-alert">/);
  });

  it("多条目模式不渲染单账户的账户下拉选择器", () => {
    const html = renderCachedPanel();
    expect(html).not.toContain("qt-hover-selectors");
  });

  it("多窗口条目按 tray_window 在列表挂载同源迷你圆环，单窗口不渲染窗口锚点", () => {
    ctx.providers = [
      provider("p1", "账户甲"),
      { ...provider("p2", "账户乙"), tray_window: "glm:MCP" },
    ];
    ctx.snapshots.p2.tray_window_ids = ["glm:5h", "glm:MCP"];
    const html = renderCachedPanel();
    // p2 有 2 个窗口 → 仅选中的 MCP 指标行带 1 个迷你圆环（is-target-active）
    expect((html.match(/qt-hover-metric-ring/g) ?? []).length).toBe(1);
    expect(html).toContain("qt-hover-metric is-selected is-target-active");
    expect(html).toContain("qt-hover-metric is-secondary");
  });
});

describe("内存恢复的快照与在途刷新", () => {
  it.each(["multi", "single"] as const)("%s 保留上次数字、快照徽章和所选窗口", (mode) => {
    ctx.mode = mode;
    ctx.querying.add("p1");
    ctx.providers[0].tray_window = "week";
    ctx.states.p1 = { ok: true, from_snapshot: true, error: null, at: 42,
      data: [{ used: 10, unit: "%", plan_name: "5h" }, { used: 80, unit: "%", plan_name: "week" }],
      tray_window_ids: ["hour", "week"] };
    const html = renderCachedPanel();
    expect(html).toContain(zh["card.snapshot"]);
    expect(html).toContain("20%");
    if (mode === "single") expect(html).toContain("剩余 周限");
    else expect(html).toContain(zh["card.refreshing"]);
  });
});

describe("默认托盘窗口呈现与单选门控", () => {
  it("单窗口不渲染窗口单选组与迷你圆环，多窗口渲染 radiogroup", () => {
    const singleHtml = renderPanel([{ used: 42, unit: "%" }]);
    expect(singleHtml).not.toContain('role="radiogroup"');
    expect(singleHtml).not.toContain("qt-hover-usage-ring");

    const multiHtml = renderPanel([
      { used: 1, unit: "%", plan_name: "GLM Coding Plan（5h）" },
      { used: 2, unit: "%", plan_name: "GLM Coding Plan（MCP）" },
    ]);
    expect(multiHtml).toContain('role="radiogroup"');
    expect((multiHtml.match(/role="radio"/g) ?? []).length).toBe(2);
  });

  it("单账户模式响应 tray_window，hero 与大圆环同步切到指定窗口", () => {
    ctx.providers = [{ ...provider("p1", "账户"), tray_window: "glm:MCP" }];
    const html = renderPanel([
      { used: 1, unit: "%", plan_name: "GLM Coding Plan（5h）" },
      { used: 2, unit: "%", plan_name: "GLM Coding Plan（MCP）" },
    ], ["glm:5h", "glm:MCP"]);
    expect(html).toContain("剩余 MCP");
    expect(html).toContain("98%");
  });
});

describe("单账户回退模式（spec #151 / T-31）", () => {
  it("单账户模式保留账户/模型选择器且不渲染列表", () => {
    const html = renderPanel([{ used: 42, unit: "%" }]);
    expect(html).toContain("qt-hover-selectors");
    expect(html).not.toContain("qt-hover-list");
  });

  it("金额型多窗口 hero 仍用「可用余额」，不接窗口后缀（与升级前逐字一致）", () => {
    const html = renderPanel([
      { remaining: 62.97, unit: "CNY", plan_name: "日额度" },
      { remaining: 120, unit: "CNY", plan_name: "月额度" },
    ]);
    expect(html).toContain("可用余额");
    expect(html).not.toContain("可用余额 日额度");
  });

  it("有数据但算不出主数值时 hero 回退「尚无数据」（升级前 card.noData 口径）", () => {
    const html = renderPanel([{ unit: "CNY", plan_name: "空窗口" }]);
    expect(html).toContain("尚无数据");
    expect(html).not.toContain("已获取");
  });

  it("Round 1 #11：single 模式完整渲染 4 个及以上 Antigravity 窗口且第 4 窗口低余量同样高亮", () => {
    const html = renderPanel([
      { used: 10, unit: "%", plan_name: "Antigravity（Gemini · 5h）" },
      { used: 20, unit: "%", plan_name: "Antigravity（Gemini · week）" },
      { used: 30, unit: "%", plan_name: "Antigravity（Claude / GPT · 5h）" },
      { used: 90, unit: "%", plan_name: "Antigravity（Gemini (Argon) · week）" },
    ]);
    expect((html.match(/role="radio"/g) ?? []).length).toBe(4);
    expect(html).toContain("Antigravity（Gemini · 5h）");
    expect(html).toContain("Antigravity（Gemini · week）");
    expect(html).toContain("Antigravity（Claude / GPT · 5h）");
    expect(html).toContain("Antigravity（Gemini (Argon) · week）");
    expect(html).toContain("剩余 10%");
    expect(html).toContain('class="qt-hover-ring is-alert"');
  });
});
