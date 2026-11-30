// @vitest-environment jsdom
import { QueryClient, QueryClientProvider, QueryObserver } from "@tanstack/react-query";
import { listen } from "@tauri-apps/api/event";
import { act, renderHook, waitFor } from "@testing-library/react";
import { createElement, type PropsWithChildren } from "react";
import { describe, expect, it, vi } from "vitest";
import { api } from "./api";
import {
  PROVIDERS_CHANGED_EVENT,
  PROVIDERS_METADATA_CHANGED_EVENT,
  historyFromNow,
  invalidateDisplaySettingsCache,
  invalidateHoverPanelCaches,
  invalidateProviderCaches,
  useProviders,
} from "./queries";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("./api", () => ({ api: { listProviders: vi.fn() } }));

describe("Provider 跨窗口变更事件", () => {
  it("使用稳定事件名", () => {
    expect(PROVIDERS_CHANGED_EVENT).toBe("providers-changed");
    expect(PROVIDERS_METADATA_CHANGED_EVENT).toBe("providers-metadata-changed");
  });

  it("按条目失效：单条目变更刷新列表、整表状态、该条目查询/只读视图与快照", () => {
    const cancelQueries = vi.fn();
    const invalidateQueries = vi.fn();

    invalidateProviderCaches({ cancelQueries, invalidateQueries }, "p1");

    expect(invalidateQueries.mock.calls.map(([filter]) => filter.queryKey)).toEqual([
      ["providers"],
      // 悬停面板列表消费整表缓存：条目启停/重命名也改变行集合
      ["provider-states"],
      ["provider", "p1"],
      ["history", "p1"],
      ["snapshots"],
    ]);
  });

  it.each([
    { change: "保存编辑", entryId: "p1", peerBalance: 20 },
    { change: "配置导入", entryId: undefined, peerBalance: 30 },
  ])("$change 后不等首次旧查询返回，立即显示新配置查到的额度", async ({ entryId, peerBalance }) => {
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    let rejectObsolete!: (reason: Error) => void;
    const obsolete = new Promise<number>((_, reject) => { rejectObsolete = reject; });
    const queryProvider = vi.fn(async () => 80).mockReturnValueOnce(obsolete);
    const observer = new QueryObserver(qc, { queryKey: ["provider", "p1"], queryFn: queryProvider });
    const peer = new QueryObserver(qc, {
      queryKey: ["provider", "p2"], queryFn: async () => 30, initialData: 20, staleTime: Infinity,
    });
    const disabledQuery = vi.fn(async () => 50);
    const disabled = new QueryObserver(qc, {
      queryKey: ["provider", "p3"], queryFn: disabledQuery, initialData: 40, enabled: false,
    });
    const onResult = vi.fn();
    const unsubscribes = [observer.subscribe(onResult), peer.subscribe(() => {}), disabled.subscribe(() => {})];

    try {
      expect(observer.getCurrentResult()).toMatchObject({ data: undefined, fetchStatus: "fetching" });
      invalidateProviderCaches(qc, entryId);

      await vi.waitFor(() => {
        expect(observer.getCurrentResult()).toMatchObject({ status: "success", data: 80 });
        expect(peer.getCurrentResult().data).toBe(peerBalance);
      });

      // 后端拒收旧查询；迟到的 IPC 错误不能覆盖新额度。
      rejectObsolete(new Error("查询结果已过期"));
      await obsolete.catch(() => {});
      expect(observer.getCurrentResult()).toMatchObject({ status: "success", data: 80 });
      expect(onResult).not.toHaveBeenCalledWith(expect.objectContaining({ status: "error" }));
      expect(queryProvider).toHaveBeenCalledTimes(2);
      expect(disabled.getCurrentResult().data).toBe(40);
      expect(disabledQuery).not.toHaveBeenCalled();
    } finally {
      unsubscribes.forEach((stop) => stop());
      qc.clear();
    }
  });

  it("全量失效：配置导入等所有条目都可能变化的场景", () => {
    const cancelQueries = vi.fn();
    const invalidateQueries = vi.fn();

    invalidateProviderCaches({ cancelQueries, invalidateQueries });

    expect(invalidateQueries.mock.calls.map(([filter]) => filter.queryKey)).toEqual([
      ["providers"],
      ["provider-states"],
      ["provider"],
      ["history"],
      ["snapshots"],
    ]);
  });

  it("头像变更只刷新列表，不打断正在等待的额度查询", async () => {
    const qc = new QueryClient();
    const queryProvider = vi.fn(() => new Promise<number>(() => {}));
    const observer = new QueryObserver(qc, { queryKey: ["provider", "p1"], queryFn: queryProvider });
    const unsubscribe = observer.subscribe(() => {});
    let notifyAvatarChanged = () => {};
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      if (event === "provider-avatar-changed") {
        notifyAvatarChanged = () => handler({ event, id: 1, payload: "p1" });
      }
      return () => {};
    });
    vi.mocked(api.listProviders).mockResolvedValue([]);
    const { result, unmount } = renderHook(() => useProviders(), {
      wrapper: ({ children }: PropsWithChildren) => createElement(QueryClientProvider, { client: qc }, children),
    });

    try {
      await waitFor(() => expect(result.current.isSuccess).toBe(true));
      act(notifyAvatarChanged);
      await waitFor(() => expect(api.listProviders).toHaveBeenCalledTimes(2));
      expect(queryProvider).toHaveBeenCalledTimes(1);
    } finally {
      unmount();
      unsubscribe();
      qc.clear();
    }
  });
});

describe("悬停面板唤起时的缓存失效", () => {
  it("整表状态与设置都失效（面板常驻且非激活显示，不会 focus 重取）", () => {
    const invalidateQueries = vi.fn();

    invalidateHoverPanelCaches({ invalidateQueries });

    expect(invalidateQueries.mock.calls.map(([filter]) => filter.queryKey)).toEqual([
      ["provider-states"],
      ["settings"],
    ]);
  });
});

describe("标题栏显示设置缓存失效", () => {
  it("主题或语言保存后只刷新 settings，不触发 Provider 查询", () => {
    const invalidateQueries = vi.fn();

    invalidateDisplaySettingsCache({ invalidateQueries });

    expect(invalidateQueries.mock.calls.map(([filter]) => filter.queryKey)).toEqual([
      ["settings"],
    ]);
  });
});

describe("历史查询滚动时间窗", () => {
  it("每次查询都按当下时刻计算范围下界", () => {
    expect(historyFromNow(7_000, 20_000)).toBe(13_000);
    expect(historyFromNow(7_000, 5_000)).toBe(0);
  });
});
