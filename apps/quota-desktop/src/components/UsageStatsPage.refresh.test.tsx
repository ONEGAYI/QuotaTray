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
    fireEvent.focus(await screen.findByRole("button", { name: zh["usage.legendTrigger"] }));
    const legend = await screen.findByRole("dialog", { name: zh["usage.legendTrigger"] });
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

    fireEvent.focus(await screen.findByRole("button", { name: zh["usage.legendTrigger"] }));
    const legend = await screen.findByRole("dialog", { name: zh["usage.legendTrigger"] });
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
    fireEvent.focus(container.querySelector(".qt-usage-legend-trigger")!);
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
    fireEvent.focus(container.querySelector(".qt-usage-legend-trigger")!);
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
});
