// @vitest-environment jsdom
// 统计页刷新集成契约：provider-state-changed 触发后同步刷新标签源（live states / snapshots）
// 与历史点，同一稳态 window_key 只更新曲线展示标签、绝不拆成两条曲线。
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { zh } from "../i18n/zh";
import type { HistoryPoint, ProviderEntry, QueryOutcome, Settings, SnapshotEntry } from "../types";
import { api } from "../api";
import { UsageStatsPage } from "./UsageStatsPage";
import * as chartView from "./usageChartView";

type EventCb = (event: { payload: string }) => void;

const mockState = vi.hoisted(() => ({
  listeners: new Map<string, Set<EventCb>>(),
  settings: null as Settings | null,
  snapshots: {} as Record<string, SnapshotEntry>,
  states: {} as Record<string, QueryOutcome>,
  histories: {} as Record<string, HistoryPoint[]>,
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (eventName: string, cb: EventCb) => {
    let set = mockState.listeners.get(eventName);
    if (!set) {
      set = new Set();
      mockState.listeners.set(eventName, set);
    }
    set.add(cb);
    return () => {
      set?.delete(cb);
    };
  }),
}));

vi.mock("../i18n", () => ({
  useLang: () => ({
    lang: "zh" as const,
    t: (key: keyof typeof zh, params?: Record<string, string | number>) => {
      let raw: string = zh[key];
      if (params) {
        for (const [k, v] of Object.entries(params)) {
          raw = raw.replace(`{${k}}`, String(v));
        }
      }
      return raw;
    },
  }),
}));

vi.mock("../api", () => ({
  api: {
    getSettings: vi.fn(async () => mockState.settings!),
    getSnapshots: vi.fn(async () => mockState.snapshots),
    getProviderStates: vi.fn(async () => mockState.states),
    getHistory: vi.fn(async (id: string) => mockState.histories[id] ?? []),
    patchSettings: vi.fn(async (patch: Partial<Settings>) => {
      mockState.settings = { ...mockState.settings!, ...patch };
    }),
  },
}));

describe("UsageStatsPage 刷新同步契约", () => {
  beforeEach(() => {
    mockState.listeners.clear();
    const t0 = Date.now() - 3_600_000;
    const windowKey = "Antigravity::team-a::week";
    mockState.settings = {
      refresh_interval_minutes: 5,
      low_balance_remaining_percent: 20,
      balance_recovery_threshold_percent: 90,
      autostart: false,
      theme: "system",
      language: "zh",
      ring_units_per_circle: 100,
      tray_icon_entry_id: null,
      hover_panel_mode: "multi",
      update_check_enabled: false,
      update_last_check: null,
      update_proxy_port: null,
      update_proxy_host: null,
      update_auto_download: false,
      notifications_enabled: false,
      usage_comparison_series: [
        { provider_id: "ag", window_key: windowKey, metric: "percent", color_slot: 0 },
      ],
      usage_marker_lines: [],
      background_refresh_enabled: false,
      background_refresh_interval_minutes: 15,
      auto_update_pricing_catalog: false,
    };
    mockState.snapshots = {
      ag: {
        at: t0,
        data: [
          {
            plan_name: "Antigravity（旧池名称 · week）",
            used: 20,
            unit: "%",
            extra: { pool_id: "team-a", pool_name: "旧池名称", window: "weekly", window_key_contract: "quota-core/v1", window_key: windowKey },
          },
        ],
      },
    };
    mockState.states = {
      ag: {
        ok: true,
        at: t0,
        error: null,
        data: mockState.snapshots.ag.data,
      },
    };
    mockState.histories = {
      ag: [
        { window_key: windowKey, sampled_at: t0, used: 20, total: 100, unit: "%" },
      ],
    };
  });

  afterEach(() => {
    cleanup();
  });

  it("没有实时快照时，两个历史池键仍能在图例区分", async () => {
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const ag: ProviderEntry = {
      id: "ag", name: "AG", kind: { type: "native", provider: "antigravity" }, enabled: true,
    };
    const keys = ["Antigravity::inferred-gemini::5h", "Antigravity::exp-gemini::5h"];
    mockState.states = {};
    mockState.snapshots = {};
    mockState.histories = {
      ag: keys.map((window_key, i) => ({
        window_key, sampled_at: Date.now() - 3_600_000, used: 20 + i * 10, unit: "%",
      })),
    };
    mockState.settings = {
      ...mockState.settings!,
      usage_comparison_series: keys.map((window_key, color_slot) => ({
        provider_id: "ag", window_key, metric: "percent", color_slot,
      })),
    };
    const { container } = render(
      <QueryClientProvider client={qc}>
        <UsageStatsPage providers={[ag]} providersLoading={false} />
      </QueryClientProvider>,
    );
    fireEvent.click(await screen.findByRole("button", { name: "组合管理" }));
    const legend = await screen.findByRole("dialog", { name: "组合管理" });
    expect(legend.textContent).toContain("AG · Gemini · 5h (1)");
    expect(legend.textContent).toContain("AG · Gemini · 5h (2)");
    expect(container.querySelectorAll("circle.qt-usage-endpoint")).toHaveLength(2);
    qc.clear();
  });

  it.each([
    { scenario: "顶层临时身份标记使统计标签回退到窗口键", coreFlag: true, extraFlag: false, pool: "team-a" },
    { scenario: "extra 同名字段不屏蔽新的稳定标签", coreFlag: false, extraFlag: true, pool: "新池名称" },
  ])("$scenario，保留已存历史曲线", async ({ coreFlag, extraFlag, pool }) => {
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const ag: ProviderEntry = {
      id: "ag",
      name: "AG",
      kind: { type: "native", provider: "antigravity" },
      enabled: true,
    };
    const { container } = render(
      <QueryClientProvider client={qc}>
        <UsageStatsPage providers={[ag]} providersLoading={false} />
      </QueryClientProvider>,
    );

    fireEvent.click(await screen.findByRole("button", { name: "组合管理" }));
    const legend = await screen.findByRole("dialog", { name: "组合管理" });
    await waitFor(() => {
      expect(legend.textContent).toContain("AG · 旧池名称 · 周限");
    });

    mockState.states = {
      ag: {
        ...mockState.states.ag,
        data: [{
          plan_name: "Antigravity（新池名称 · week）",
          used: 25,
          unit: "%",
          ephemeral_identity: coreFlag,
          extra: {
            pool_name: "新池名称",
            window: "weekly",
            window_key_contract: "quota-core/v1",
            window_key: "Antigravity::team-a::week",
            ephemeral_identity: extraFlag,
          },
        }],
      },
    };
    await act(async () => {
      for (const cb of mockState.listeners.get("provider-state-changed") ?? []) {
        cb({ payload: "ag" });
      }
    });

    await waitFor(() => {
      expect(legend.textContent).toContain(`AG · ${pool} · 周限`);
    });
    expect(container.querySelectorAll("circle.qt-usage-endpoint")).toHaveLength(1);
    qc.clear();
  });

  it("provider-state-changed 到达后刷新池展示名且保持同一条历史曲线", async () => {
    const qc = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    const agEntry: ProviderEntry = {
      id: "ag",
      name: "AG",
      kind: { type: "native", provider: "antigravity" },
      enabled: true,
    };
    const { container } = render(
      <QueryClientProvider client={qc}>
        <UsageStatsPage providers={[agEntry]} providersLoading={false} />
      </QueryClientProvider>,
    );

    await waitFor(() => {
      expect(container.querySelector(".qt-usage-legend-trigger")).not.toBeNull();
    });
    fireEvent.click(container.querySelector(".qt-usage-legend-trigger")!);
    await waitFor(() => {
      expect(container.textContent).toContain("AG · 旧池名称 · 周限");
    });
    expect(container.querySelectorAll("circle.qt-usage-endpoint")).toHaveLength(1);
    expect(container.querySelectorAll("path.qt-usage-series")).toHaveLength(0);

    // 后端完成一次刷新：同一稳态 window_key 落库第二个点，同时新池名仅先更新在实时结果与新快照中
    const windowKey = "Antigravity::team-a::week";
    const t1 = Date.now() - 60_000;
    mockState.histories = {
      ag: [
        ...mockState.histories.ag,
        { window_key: windowKey, sampled_at: t1, used: 45, total: 100, unit: "%" },
      ],
    };
    mockState.states = {
      ag: {
        ok: true,
        at: t1,
        error: null,
        data: [
          {
            plan_name: "Antigravity（新池名称 · week）",
            used: 45,
            unit: "%",
            extra: { pool_id: "team-a", pool_name: "新池名称", window: "weekly", window_key_contract: "quota-core/v1", window_key: windowKey },
          },
        ],
      },
    };
    mockState.snapshots = {
      ag: {
        at: t1,
        data: mockState.states.ag.data!,
      },
    };

    await act(async () => {
      for (const cb of mockState.listeners.get("provider-state-changed") ?? []) {
        cb({ payload: "ag" });
      }
    });

    await waitFor(() => {
      expect(container.textContent).toContain("AG · 新池名称 · 周限");
    });
    expect(container.textContent).not.toContain("AG · 旧池名称 · 周限");
    // 两期样本归属同一 window_key，合并成 1 条连续曲线而非拆出第 2 条
    expect(container.querySelectorAll("path.qt-usage-series")).toHaveLength(1);
    expect(container.querySelectorAll("circle.qt-usage-endpoint")).toHaveLength(0);
    qc.clear();
  });

  it("Round 6 L3：单一权威标签源在系统时钟回拨或同毫秒更新时仍采用新状态，且不拆裂全角括号池名", async () => {
    const t0 = Date.now() - 3_600_000;
    const windowKey = "Antigravity::team-a::week";
    mockState.states = {
      ag: {
        ok: true,
        at: t0,
        error: null,
        data: [
          {
            plan_name: "Antigravity（陈旧实时名 · week）",
            used: 20,
            unit: "%",
            extra: {
              pool_id: "team-a",
              pool_name: "陈旧实时名",
              window: "weekly",
              window_key_contract: "quota-core/v1",
              window_key: windowKey,
            },
          },
        ],
      },
    };
    mockState.snapshots = {
      ag: {
        at: t0,
        data: mockState.states.ag.data!,
      },
    };

    const qc = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    const agEntry: ProviderEntry = {
      id: "ag",
      name: "AG",
      kind: { type: "native", provider: "antigravity" },
      enabled: true,
    };
    const { container } = render(
      <QueryClientProvider client={qc}>
        <UsageStatsPage providers={[agEntry]} providersLoading={false} />
      </QueryClientProvider>,
    );

    await waitFor(() => {
      expect(container.querySelector(".qt-usage-legend-trigger")).not.toBeNull();
    });
    fireEvent.click(container.querySelector(".qt-usage-legend-trigger")!);
    await waitFor(() => {
      expect(container.textContent).toContain("AG · 陈旧实时名 · 周限");
    });

    // 即使下一次查询恰逢系统时钟回拨（tRollback < t0）且中间曾经历过单次 IPC 瞬时失败，恢复刷新后仍直接呈现新提交状态
    const tRollback = t0 - 600_000;
    vi.mocked(api.getProviderStates).mockRejectedValueOnce(new Error("ipc busy"));
    await act(async () => {
      for (const cb of mockState.listeners.get("provider-state-changed") ?? []) {
        cb({ payload: "ag" });
      }
    });

    const t1 = Date.now() - 60_000;
    mockState.histories = {
      ag: [
        ...mockState.histories.ag,
        { window_key: windowKey, sampled_at: t1, used: 42, total: 100, unit: "%" },
      ],
    };
    mockState.states = {
      ag: {
        ok: true,
        at: tRollback,
        error: null,
        data: [
          {
            plan_name: "Antigravity（Gemini（团队） · week）",
            used: 42,
            unit: "%",
            extra: {
              pool_id: "team-a",
              pool_name: "Gemini（团队）",
              window: "weekly",
              window_key_contract: "quota-core/v1",
              window_key: windowKey,
            },
          },
        ],
      },
    };

    await act(async () => {
      for (const cb of mockState.listeners.get("provider-state-changed") ?? []) {
        cb({ payload: "ag" });
      }
    });

    await waitFor(() => {
      expect(container.textContent).toContain("AG · Gemini（团队） · 周限");
    });
    expect(container.textContent).not.toContain("陈旧实时名");
    expect(container.querySelectorAll("path.qt-usage-series")).toHaveLength(1);
    qc.clear();
  });
  function mountChart(mobile = false, providers: ProviderEntry[] = [{ id: "ag", name: "AG", kind: { type: "native", provider: "antigravity" }, enabled: true }], initialProviderId?: string, initialWindow?: {windowKey:string;metric:"absolute"|"percent"}) {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const onAddProvider = vi.fn();
    const view = render(
      <QueryClientProvider client={client}>
        <UsageStatsPage providers={providers} providersLoading={false} mobile={mobile} initialProviderId={initialProviderId} initialWindow={initialWindow} onAddProvider={onAddProvider} />
      </QueryClientProvider>,
    );
    return { ...view, onAddProvider };
  }

  function withIntervals() {
    const last = mockState.histories.ag[0];
    mockState.histories.ag = [20, 50, 40].map((used, i) => ({ ...last, used, sampled_at: last.sampled_at - (2 - i) * 3_600_000 }));
    return mockState.histories.ag.map((point) => point.sampled_at);
  }

  it("窗口恰好触及下界时保留样本，下一分钟才让该桶过期", async () => {
    vi.useFakeTimers();
    const build = vi.spyOn(chartView, "buildHistorySeries");
    try {
      const now = Date.now();
      const recent = mockState.histories.ag[0];
      const edge = now - 7 * 86_400_000 + 60_000;
      mockState.histories.ag = [{ ...recent, sampled_at: edge }, recent];
      const { container } = mountChart();
      const tick = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
      await tick(10);
      expect(container.querySelectorAll(".qt-usage-endpoint")).toHaveLength(2);
      build.mockClear();
      await tick(60_000);
      expect(container.querySelectorAll(".qt-usage-endpoint")).toHaveLength(2);
      expect(build).not.toHaveBeenCalled();
      await tick(60_000);
      expect(container.querySelectorAll(".qt-usage-endpoint")).toHaveLength(1);
      expect(build).toHaveBeenCalledTimes(1);
    } finally {
      build.mockRestore();
      cleanup();
      vi.useRealTimers();
    }
  });

  it("首读包含较新的时刻时，先推进七天窗口再自动保存组合", async () => {
    const now = Date.now();
    const sample = mockState.histories.ag[0];
    mockState.histories.ag = [
      { ...sample, window_key: "old", sampled_at: now - 7 * 86_400_000 + 10_000 },
      { ...sample, window_key: "new", sampled_at: now + 20_000 },
    ];
    mockState.settings!.usage_comparison_series = null;
    mountChart();
    await waitFor(() => expect(mockState.settings!.usage_comparison_series?.[0]?.window_key).toBe("new"));
  });

  it("首次选择跳过七天内已无采样的窗口", async () => {
    const recent = mockState.histories.ag[0];
    mockState.histories.ag = [{ ...recent, window_key: "expired", sampled_at: Date.now() - 8 * 86_400_000 }, recent];
    mockState.settings!.usage_comparison_series = null;
    mountChart();
    await waitFor(() => expect(mockState.settings!.usage_comparison_series?.[0]?.window_key).toBe(recent.window_key));
  });

  it("24 小时视图中其他账户刷新不重新分桶当前曲线", async () => {
    withIntervals();
    const providers: ProviderEntry[] = ["ag", "other"].map((id) => ({
      id, name: id, enabled: true, kind: { type: "native", provider: "antigravity" },
    }));
    const { container } = mountChart(false, providers);
    await waitFor(() => expect(container.querySelectorAll(".qt-usage-series")).toHaveLength(1));
    fireEvent.click(screen.getByText(zh["usage.range24h"]));
    const build = vi.spyOn(chartView, "buildHistorySeries");
    try {
      mockState.histories.other = [{ ...mockState.histories.ag[0], window_key: "other" }];
      await act(async () => {
        for (const cb of mockState.listeners.get("provider-state-changed") ?? []) cb({ payload: "other" });
      });
      await waitFor(() => expect(build.mock.calls.some(([points]) => points[0]?.window_key === "other")).toBe(true));
      expect(build.mock.calls.filter(([points]) => points.length === 3)).toHaveLength(0);
    } finally { build.mockRestore(); }
  });

  function withFourWindows() {
    const keys = ["alpha", "beta", "gamma", "delta"];
    const last = Date.now() - 60_000;
    mockState.settings!.usage_comparison_series = keys.map((window_key, color_slot) => ({
      provider_id: "ag", window_key, metric: "percent", color_slot,
    }));
    mockState.histories.ag = Array.from({ length: 2016 }, (_, i) => keys.map((window_key) => ({
      window_key, sampled_at: last - (2015 - i) * 300_000, used: i % 100, unit: "%",
    }))).flat();
  }

  it("同账户四条曲线共享七天候选分桶，切到 24 小时仅按新范围分桶一次", async () => {
    withFourWindows();
    const build = vi.spyOn(chartView, "buildHistorySeries");
    try {
      const { container } = mountChart();
      await waitFor(() => expect(container.querySelectorAll(".qt-usage-series")).toHaveLength(4));
      const sizes = () => build.mock.calls.map(([points]) => points.length).filter(Boolean);
      const weekly = sizes();
      build.mockClear();
      fireEvent.click(screen.getByText(zh["usage.range24h"]));
      expect(container.querySelectorAll(".qt-usage-series")).toHaveLength(4);
      expect([weekly, sizes()]).toEqual([[2016 * 4], [288 * 4]]);
    } finally { build.mockRestore(); }
  });

  it("移动游标更新读数，不重算四条曲线路径；缩放时重算", async () => {
    withFourWindows();
    const { container } = mountChart();
    const cursor = await screen.findByRole("slider", { name: /游标/ });
    const path = () => container.querySelector(".qt-usage-series")!.getAttribute("d");
    const before = path();
    const geometry = vi.spyOn(chartView, "buildLineGeometry");
    try {
      fireEvent.keyDown(cursor, { key: "Home" });
      const first = cursor.getAttribute("aria-valuenow");
      fireEvent.keyDown(cursor, { key: "End" });
      expect(cursor.getAttribute("aria-valuenow")).not.toBe(first);
      expect(container.querySelector(".qt-usage-reading strong")?.textContent).toBe("85%");
      expect(path()).toBe(before);
      expect(geometry).not.toHaveBeenCalled();
      fireEvent.click(screen.getByRole("button", { name: "放大" }));
      expect(path()).not.toBe(before);
      expect(geometry).toHaveBeenCalled();
    } finally { geometry.mockRestore(); }
  });

  it("七天缓存有过期点时先按时间裁剪，不把过期样本绘制为断线端点", async () => {
    const recent = mockState.histories.ag[0];
    mockState.histories.ag = [recent, { ...recent, sampled_at: recent.sampled_at - 7 * 86_400_000 }];
    const { container } = mountChart();
    const cursor = await screen.findByRole("slider", { name: /游标/ });
    fireEvent.keyDown(cursor, { key: "Home" });
    expect(cursor.getAttribute("aria-valuenow")).toBe(String(recent.sampled_at));
    expect(container.querySelectorAll(".qt-usage-endpoint")).toHaveLength(1);
  });

  it("相邻定位线错开后垂直移动把手不改变时间", async () => {
    const [a,b] = withIntervals();
    mockState.settings!.usage_marker_lines = [a,b];
    mountChart(true);
    const handle = await screen.findByRole("slider",{name:/定位线 A/});
    const svg = handle.closest("svg")!;
    vi.spyOn(svg,"getBoundingClientRect").mockReturnValue(new DOMRect(0,0,320,260));
    svg.setPointerCapture = vi.fn();
    svg.hasPointerCapture = () => false;
    const clientX = Number(handle.querySelector("circle")!.getAttribute("cx"));
    vi.stubGlobal("PointerEvent",MouseEvent);
    try {
      fireEvent.pointerDown(handle,{button:0,clientX,clientY:22});
      fireEvent.pointerMove(svg,{buttons:1,clientX,clientY:80});
      expect(handle.getAttribute("aria-valuenow")).toBe(String(a));
      fireEvent.pointerUp(svg,{clientX,clientY:80});
    } finally {vi.unstubAllGlobals();}
  });

  it("旋转后按游标时间重新计算横坐标", async () => {
    let resize!: (width:number) => void;
    vi.stubGlobal("ResizeObserver",class {
      constructor(cb:ResizeObserverCallback) {
        resize = width => cb([{contentRect:new DOMRect(0,0,width,260)} as ResizeObserverEntry],this as ResizeObserver);
      }
      observe(){} unobserve(){} disconnect(){}
    });
    try {
      const {container}=mountChart(true);
      const chart = await screen.findByRole("slider", { name: /游标/ });
      fireEvent.keyDown(chart,{key:"End"});
      const x = () => Number(container.querySelector(".qt-usage-crosshair")?.getAttribute("x1"));
      expect(x()).toBeGreaterThan(0);
      const old = x();
      act(()=>resize(640));
      expect(x()).toBeGreaterThan(old+200);
    } finally {vi.unstubAllGlobals();}
  });

  it("移动端从满额添加页转管理页只使用一层历史", async () => {
    const [first]=mockState.settings!.usage_comparison_series!;
    mockState.settings!.usage_comparison_series=[first,...[1,2,3].map(i=>({...first,window_key:"other"+i,color_slot:i}))];
    document.body.classList.add("qt-mobile-runtime");
    const before = history.state;
    const push=vi.spyOn(history,"pushState");
    try {
      mountChart(true);
      const add = await screen.findByRole<HTMLButtonElement>("button",{name:"添加组合"});
      await waitFor(()=>expect(add.disabled).toBe(false));
      fireEvent.click(add);
      fireEvent.click(await screen.findByRole("button",{name:"管理组合"}));
      await screen.findByRole("dialog",{name:"组合管理"});
      expect(push).toHaveBeenCalledTimes(1);
      history.back();
      await waitFor(()=>expect(screen.queryByRole("dialog")).toBeNull());
      expect(history.state).toEqual(before);
    } finally {push.mockRestore(); document.body.classList.remove("qt-mobile-runtime");}
  });

  it("直达指定窗口及度量，不误选同账户已保存的其它曲线", async () => {
    const original=mockState.settings!.usage_comparison_series;
    const key="Antigravity::claude::week";
    mockState.histories.ag.push({...mockState.histories.ag[0],window_key:key,unit:"USD",remaining:8});
    const {container}=mountChart(false,undefined,"ag",{windowKey:key,metric:"absolute"});
    await waitFor(()=>expect(container.querySelector(".qt-usage-reading")?.textContent).toContain("Claude / GPT"));
    expect(container.querySelector(".qt-usage-reading")?.textContent).toContain("USD");
    expect(mockState.settings!.usage_comparison_series).toEqual(original);
  });

  it("连续按方向键不能反转时间索引，Home 和 End 始终命中端点", async () => {
    const last = mockState.histories.ag[0];
    const times = [4,3,2,1,0].map(n => last.sampled_at - n * 3_600_000);
    mockState.histories.ag = times.map(sampled_at => ({...last, sampled_at}));
    mountChart();
    const cursor = await screen.findByRole("slider", {name:/游标/});
    const sequence = ["End","ArrowLeft","ArrowLeft","ArrowLeft","ArrowRight","Home","End"];
    const positions = sequence.map(key => {
      fireEvent.keyDown(cursor, {key});
      return Number(cursor.getAttribute("aria-valuenow"));
    });
    expect(positions).toEqual([4,3,2,1,2,0,4].map(i => times[i]));
  });

  it("键盘定位两条线，区间对比进入聚焦，移动 A 后重算，写失败回退", async () => {
    const [start, mid, end] = withIntervals();
    const { container } = mountChart();
    const chart = await screen.findByRole("slider", { name: /游标/ });
    fireEvent.click(screen.getByRole("button", { name: /定位线 · 0/ }));
    fireEvent.keyDown(chart, { key: "Home" });
    fireEvent.keyDown(chart, { key: "Enter" });
    fireEvent.keyDown(chart, { key: "End" });
    fireEvent.keyDown(chart, { key: "Enter" });
    await waitFor(() => expect(mockState.settings?.usage_marker_lines).toEqual([start, end]));
    const analyze = screen.getByRole("button", { name: /分析 AG/ });
    expect(analyze.textContent).toContain("80% → 60%");
    fireEvent.click(analyze);
    expect(container.querySelector(".qt-usage-marker-net")?.textContent).toContain("20%");
    const a = screen.getByRole("slider", { name: "拖动定位线 A" });
    fireEvent.keyDown(a, { key: "ArrowRight" });
    await waitFor(() => expect(mockState.settings?.usage_marker_lines).toEqual([mid, end]));
    expect(container.querySelector(".qt-usage-marker-net")?.textContent).toContain("-10%");
    vi.mocked(api.patchSettings).mockRejectedValueOnce(new Error("disk"));
    fireEvent.keyDown(a, { key: "ArrowLeft" });
    expect((await screen.findByRole("alert")).textContent).toContain("定位线");
    expect(container.querySelector(".qt-usage-marker-net")?.textContent).toContain("-10%");
    expect(mockState.settings?.usage_marker_lines).toEqual([mid, end]);
  });

  it("移动端保留读数，点开净消耗分解并收起", async () => {
    const [start, , end] = withIntervals();
    mockState.settings!.usage_marker_lines = [end, start];
    const { container } = mountChart(true);
    fireEvent.click(await screen.findByRole("button", { name: /聚焦 AG/ }));
    expect(container.querySelector(".qt-usage-mobile-readout")?.textContent).toContain("60%");
    const toggle = screen.getByRole("button", { name: zh["usage.markerNetDetailToggle"] });
    fireEvent.click(toggle);
    const panel = document.getElementById(toggle.getAttribute("aria-controls")!)!;
    expect(panel.textContent).toContain("已观测累计消耗 30%");
    expect(panel.textContent).toContain("已观测累计恢复 10%");
    expect(panel.textContent).toContain("未观测净变化 0%");
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
  });

  it("满四项仍可进入管理，失效项可排序且色槽不变，移除需二次确认", async () => {
    const [first] = mockState.settings!.usage_comparison_series!;
    const others = [1, 2, 3].map((i) => ({ ...first, color_slot: i, window_key: "stale-" + i }));
    mockState.settings!.usage_comparison_series = [first, ...others];
    mountChart(true);
    const add = await screen.findByRole<HTMLButtonElement>("button", { name: "添加组合" });
    await waitFor(() => expect(add.disabled).toBe(false));
    fireEvent.click(add);
    fireEvent.click(await screen.findByRole("button", { name: "管理组合" }));
    fireEvent.click((await screen.findAllByRole("button", { name: /上移/ }))[1]);
    await waitFor(() => expect(mockState.settings?.usage_comparison_series).toEqual([others[0], first, ...others.slice(1)]));
    fireEvent.click(screen.getAllByRole("button", { name: /移除组合/ })[0]);
    expect(mockState.settings?.usage_comparison_series).toHaveLength(4);
    fireEvent.click(screen.getByRole("button", { name: "确认移除" }));
    await waitFor(() => expect(mockState.settings?.usage_comparison_series).toEqual([first, ...others.slice(1)]));
  });

  it("添加弹窗可切换度量，双度量保留原窗口键，保存失败保留选择", async () => {
    mockState.histories.ag[0] = { ...mockState.histories.ag[0], remaining: 80, unit: "USD" };
    mockState.settings!.usage_comparison_series = [];
    mountChart();
    const add = await screen.findByRole<HTMLButtonElement>("button", { name: "添加组合" });
    await waitFor(() => expect(add.disabled).toBe(false));
    fireEvent.click(add);
    const metric = await screen.findByRole("combobox", { name: "度量" });
    fireEvent.change(metric, { target: { value: "absolute" } });
    vi.mocked(api.patchSettings).mockRejectedValueOnce(new Error("disk"));
    const submit = screen.getByRole("button", { name: "加入对比" });
    fireEvent.click(submit);
    expect((await screen.findByRole("alert")).textContent).toContain("disk");
    fireEvent.click(submit);
    await waitFor(() => expect(mockState.settings?.usage_comparison_series).toEqual([
      { provider_id: "ag", window_key: "Antigravity::team-a::week", metric: "absolute", color_slot: 0 },
    ]));
  });

  it("本机无账户引导添加，不显示无效图表", async () => {
    mockState.settings!.usage_comparison_series = [];
    const { onAddProvider } = mountChart(true, []);
    fireEvent.click(await screen.findByRole("button", { name: "添加本机账户" }));
    expect(onAddProvider).toHaveBeenCalledOnce();
    expect(screen.queryByRole("slider")).toBeNull();
  });
  it("桌面路过和焦点不展开，点击和键盘可开合，外部按下收起", async () => {
    mountChart();
    const trigger = await screen.findByRole("button", { name: "组合管理" });
    fireEvent.mouseEnter(trigger);
    fireEvent.focus(trigger);
    expect(screen.queryByRole("dialog")).toBeNull();
    fireEvent.click(trigger, { detail: 1 });
    expect(trigger.getAttribute("aria-expanded")).toBe("true");
    fireEvent.click(trigger, { detail: 0 });
    expect(trigger.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(trigger, { detail: 0 });
    fireEvent.mouseDown(document.body);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("从账户直达时临时查看该账户，不覆盖原组合", async () => {
    const original = mockState.settings!.usage_comparison_series;
    mockState.histories.other = mockState.histories.ag;
    mountChart(false, ["ag", "other"].map((id) => ({ id, name: id, kind: { type: "native", provider: "antigravity" }, enabled: true })), "other");
    fireEvent.click(await screen.findByRole("button", { name: /取消聚焦 other/ }));
    expect(await screen.findByRole("button", { name: /聚焦 ag/ })).toBeTruthy();
    expect(mockState.settings!.usage_comparison_series).toEqual(original);
  });

  it("图表空格键直接开始定位，桌面点击固定净消耗详情，再点或 Esc 收起", async () => {
    const [start,,end] = withIntervals();
    const { container } = mountChart();
    const chart = await screen.findByRole("slider", { name: /游标/ });
    fireEvent.keyDown(chart, { key: "Home" });
    fireEvent.keyDown(chart, { key: " " });
    fireEvent.keyDown(chart, { key: "End" });
    fireEvent.keyDown(chart, { key: "Enter" });
    await waitFor(() => expect(mockState.settings?.usage_marker_lines).toEqual([start, end]));
    fireEvent.click(screen.getByRole("button", { name: /分析 AG/ }));
    const net = container.querySelector(".qt-usage-marker-net")!;
    fireEvent.mouseEnter(net);
    fireEvent.click(net);
    expect(screen.getByRole("tooltip").textContent).toContain("已观测累计消耗 30%");
    fireEvent.click(net);
    expect(screen.queryByRole("tooltip")).toBeNull();
    fireEvent.focus(net);
    expect(screen.getByRole("tooltip")).toBeTruthy();
    fireEvent.keyDown(net, { key: "Escape" });
    expect(screen.queryByRole("tooltip")).toBeNull();
  });

  it("重复候选与第二种绝对单位都不可保存", async () => {
    mockState.histories.ag = ["USD", "CNY"].map((unit) => ({
      window_key: unit, sampled_at: Date.now() - 3_600_000, unit, remaining: 12,
    }));
    mockState.settings!.usage_comparison_series = [{ provider_id: "ag", window_key: "USD", metric: "absolute", color_slot: 1 }];
    mountChart();
    await screen.findByRole("slider", { name: /游标/ });
    fireEvent.click(screen.getByRole("button", { name: "添加组合" }));
    const submit = screen.getByRole<HTMLButtonElement>("button", { name: "加入对比" });
    expect(submit.disabled).toBe(true);
    expect(screen.getByRole("alert").textContent).toContain("已在图中");
    const windowPicker = screen.getByRole("combobox", { name: "模型或额度窗口" });
    fireEvent.change(windowPicker, { target: { value: "CNY" } });
    expect(screen.getByRole("alert").textContent).toContain("USD");
    expect(submit.disabled).toBe(true);
  });

  it("部分失效时仍绘制可用曲线，提示可直达管理，排序失败保持顺序", async () => {
    const selected = mockState.settings!.usage_comparison_series!;
    selected.push({ ...selected[0], window_key: "stale", color_slot: 2 });
    mountChart();
    await screen.findByRole("slider", { name: /游标/ });
    fireEvent.click(screen.getByRole("button", { name: "1 个组合未显示" }));
    vi.mocked(api.patchSettings).mockRejectedValueOnce(new Error("disk"));
    fireEvent.click(screen.getAllByRole("button", { name: "下移" })[0]);
    expect((await screen.findByRole("alert")).textContent).toContain("disk");
    expect(mockState.settings!.usage_comparison_series).toEqual(selected);
    expect(screen.getAllByRole("button", { name: "上移" })[0].hasAttribute("disabled")).toBe(true);
  });
});
