// @vitest-environment jsdom
import { focusManager, onlineManager, QueryClient, QueryClientProvider, QueryObserver } from "@tanstack/react-query";
import { listen } from "@tauri-apps/api/event";
import { act, renderHook, waitFor } from "@testing-library/react";
import { createElement, type PropsWithChildren } from "react";
import { describe, expect, it, vi } from "vitest";
import { api } from "./api";
import {
  GITHUB_AUTH_CHANGED_EVENT,
  PROVIDERS_CHANGED_EVENT,
  PROVIDERS_METADATA_CHANGED_EVENT,
  historyFromNow,
  invalidateDisplaySettingsCache,
  invalidateHoverPanelCaches,
  invalidateProviderCaches,
  useGithubAuthStatus,
  useHistories,
  useHistory,
  useProviderQuery,
  useProviderStateEvents,
  useProviderStates,
  useQueryingProviders,
  useProviders,
} from "./queries";
import type { GithubAuthStatus, QueryOutcome } from "./types";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("./api", () => ({
  api: { listProviders: vi.fn(), queryProvider: vi.fn(), getProviderStates: vi.fn(), getQueryingProviders: vi.fn(), getGithubAuthStatus: vi.fn(), getHistory: vi.fn() },
}));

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

  it.each([
    ["provider-avatar-changed", "p1"],
    ["providers-changed", { listOnly: true }],
  ] as const)("%s 展示变更只刷新列表，不动快照和额度查询", async (name, payload) => {
    const qc = new QueryClient();
    const queryProvider = vi.fn(() => new Promise<number>(() => {}));
    const observer = new QueryObserver(qc, { queryKey: ["provider", "p1"], queryFn: queryProvider });
    const unsubscribe = observer.subscribe(() => {});
    let notifyAvatarChanged = () => {};
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      if (event === name) {
        notifyAvatarChanged = () => handler({ event, id: 1, payload });
      }
      return () => {};
    });
    vi.mocked(api.listProviders).mockClear().mockResolvedValue([]);
    const invalidate = vi.spyOn(qc, "invalidateQueries");
    const { result, unmount } = renderHook(() => useProviders(), {
      wrapper: ({ children }: PropsWithChildren) => createElement(QueryClientProvider, { client: qc }, children),
    });

    try {
      await waitFor(() => expect(result.current.isSuccess).toBe(true));
      act(notifyAvatarChanged);
      expect(invalidate.mock.calls.map(([filter]) => filter?.queryKey)).toEqual([["providers"]]);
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
  it.each(["单账户", "比较页"])("%s 首读期间只收到一次变更，迟到的空历史不能覆盖新点", async (mode) => {
    const client = new QueryClient();
    const ids = ["p"];
    let notify!: () => void;
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      notify = () => handler({ event, id: 1, payload: "p" });
      return () => {};
    });
    let finishOld!: () => void;
    const fresh = [{ window_key: "new", sampled_at: Date.now(), used: 20, unit: "%" }];
    vi.mocked(api.getHistory).mockClear()
      .mockImplementationOnce(() => new Promise((resolve) => { finishOld = () => resolve([]); }))
      .mockResolvedValue(fresh);
    const useSingle = () => useHistory("p", 1000);
    const useComparison = () => useHistories(ids, 1000)[0];
    const view = renderHook(mode === "单账户" ? useSingle : useComparison, {
      wrapper: ({ children }: PropsWithChildren) => createElement(QueryClientProvider, { client }, children),
    });
    try {
      await waitFor(() => expect(finishOld).toBeDefined());
      await act(async () => { notify(); finishOld(); });
      expect(api.getHistory).toHaveBeenCalledTimes(2);
      await waitFor(() => expect(view.result.current.data).toEqual(fresh));
    } finally {
      view.unmount();
      client.clear();
    }
  });

  it("整页历史卸载后保留一分钟，随即回收", async () => {
    vi.useFakeTimers();
    const qc = new QueryClient();
    const ids = ["p1"];
    const span = 30 * 86_400_000;
    const key = ["history", ids[0], span];
    vi.mocked(listen).mockResolvedValue(() => {});
    vi.mocked(api.getHistory).mockResolvedValue([]);
    const view = renderHook(() => useHistories(ids, span), {
      wrapper: ({ children }: PropsWithChildren) => createElement(QueryClientProvider, { client: qc }, children),
    });
    try {
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      view.unmount();
      await vi.advanceTimersByTimeAsync(59_999);
      expect(qc.getQueryData(key)).toEqual([]);
      await vi.advanceTimersByTimeAsync(1);
      expect(qc.getQueryState(key)).toBeUndefined();
    } finally {
      qc.clear();
      vi.useRealTimers();
    }
  });

  it("每次查询都按当下时刻计算范围下界", () => {
    expect(historyFromNow(7_000, 20_000)).toBe(13_000);
    expect(historyFromNow(7_000, 5_000)).toBe(0);
  });
});

it("离线历史与结果读取完成，Android 平台 HTTP 轮询仍为 paused", async () => {
  const qc = new QueryClient();
  vi.mocked(listen).mockResolvedValue(() => {});
  vi.mocked(api.getHistory).mockResolvedValue([]);
  vi.mocked(api.getProviderStates).mockResolvedValue({});
  vi.mocked(api.queryProvider).mockClear();
  onlineManager.setOnline(false);
  const ids = ["comparison"];
  const view = renderHook(() => ({
    local: [useHistory("single", 1000), ...useHistories(ids, 1000), useProviderStates()],
    remote: useProviderQuery("android", true, 5),
  }), { wrapper: ({children}: PropsWithChildren) => createElement(QueryClientProvider, {client: qc}, children) });
  try {
    await waitFor(() => expect(view.result.current.local.every(q => q.isSuccess && q.fetchStatus === "idle")).toBe(true));
    expect(view.result.current.remote.fetchStatus).toBe("paused");
    expect(api.queryProvider).not.toHaveBeenCalled();
  } finally {
    view.unmount();
    qc.clear();
    onlineManager.setOnline(true);
  }
});

describe("桌面在途集合", () => {
  it("主窗口与统计页同时订阅时，一次广播只重读一次共享状态和对应历史", async () => {
    const client = new QueryClient();
    const handlers = new Set<() => void>();
    const ids = ["p"];
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      const notify = () => handler({ event, id: 1, payload: "p" });
      handlers.add(notify);
      return () => { handlers.delete(notify); };
    });
    const states = vi.mocked(api.getProviderStates).mockClear().mockResolvedValue({});
    const history = vi.mocked(api.getHistory).mockClear().mockResolvedValue([]);
    const view = renderHook(({ enabled }) => {
      useProviderStateEvents(enabled);
      return [useProviderStates(), ...useHistories(ids, 1000)];
    }, {
      initialProps: { enabled: true },
      wrapper: ({ children }: PropsWithChildren) => createElement(QueryClientProvider, { client }, children),
    });
    try {
      await waitFor(() => expect(view.result.current.every((q) => q.isSuccess)).toBe(true));
      for (const enabled of [true, false]) {
        view.rerender({ enabled });
        await waitFor(() => expect(handlers.size).toBe(enabled ? 2 : 1));
        states.mockClear();
        history.mockClear();
        await act(async () => { handlers.forEach((notify) => notify()); });
        expect(states).toHaveBeenCalledTimes(1);
        expect(history).toHaveBeenCalledTimes(1);
      }
    } finally {
      view.unmount();
      client.clear();
    }
  });

  it("结果首读期间完成的首查不会被旧的只读回执覆盖", async () => {
    const client = new QueryClient();
    let notify!: () => void;
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      notify = () => handler({ event, id: 1, payload: "p" });
      return () => {};
    });
    let finishOld!: (v: Record<string, QueryOutcome>) => void;
    const current = { p: { ok: true, at: 10, data: [], error: null } };
    vi.mocked(api.getProviderStates).mockImplementationOnce(() => new Promise((resolve) => { finishOld = resolve; })).mockResolvedValue(current);
    const view = renderHook(() => useProviderStates(useProviderStateEvents(true)), {
      wrapper: ({ children }: PropsWithChildren) => createElement(QueryClientProvider, { client }, children),
    });
    try {
      await waitFor(() => expect(finishOld).toBeDefined());
      await act(async () => { notify(); finishOld({}); });
      await waitFor(() => expect(view.result.current.data).toEqual(current));
    } finally {
      view.unmount();
      client.clear();
    }
  });

  it("先订阅再同步，初始回执不能抹掉途中收到的开始和结束事件", async () => {
    let emit!: (id: string, querying: boolean) => void;
    const stop = vi.fn();
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      expect(event).toBe("provider-querying-changed");
      emit = (id, querying) => handler({ event, id: 1, payload: { id, querying } });
      return stop;
    });
    let resolve!: (ids: string[]) => void;
    vi.mocked(api.getQueryingProviders).mockImplementation(() => new Promise((done) => { resolve = done; }));
    const view = renderHook(({ enabled }) => useQueryingProviders(enabled), { initialProps: { enabled: false } });
    expect(api.getQueryingProviders).not.toHaveBeenCalled();
    view.rerender({ enabled: true });
    await waitFor(() => expect(api.getQueryingProviders).toHaveBeenCalledOnce());
    await act(async () => { emit("乙", true); emit("甲", false); resolve(["甲", "丙"]); });
    expect(view.result.current).toEqual(new Set(["乙", "丙"]));
    act(() => emit("乙", false));
    expect(view.result.current).toEqual(new Set(["丙"]));
    view.unmount();
    await waitFor(() => expect(stop).toHaveBeenCalledOnce());
  });
});

describe("Android 单条目轮询的计时语义", () => {
  const MINUTE = 60_000;
  const okOutcome: QueryOutcome = {
    ok: true,
    data: [{ plan_name: "余额", remaining: 42, unit: "CNY" }],
    error: null,
    at: 1,
  };
  const businessFailure: QueryOutcome = {
    ok: false,
    data: null,
    error: { kind: "transient", message: "查询超时（15 秒）" },
    at: null,
  };
  /** 结束在途的首查；测试在指定时刻调用，模拟查询成功/失败/超时走完。 */
  let finishFirstQuery: () => void = () => {};

  type Ending = "成功" | "业务失败" | "IPC 拒绝（超时）";
  const firstQueryEndingWith = (ending: Ending) => () =>
    new Promise<QueryOutcome>((resolve, reject) => {
      finishFirstQuery = () => {
        if (ending === "IPC 拒绝（超时）") reject(new Error("查询超时"));
        else resolve(ending === "成功" ? okOutcome : businessFailure);
      };
    });

  /** 按 `useProviderQuery` 的真实配置挂载；`calledAt` 记录每次 IPC 相对挂载时刻的虚拟毫秒。
   *  首查在挂载时同步发起，故首查的响应须在挂载前给定。 */
  function mountProviderQuery(
    intervalMinutes: number,
    firstResponse: () => Promise<QueryOutcome> = async () => okOutcome,
  ) {
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const mountedAt = Date.now();
    const calledAt: number[] = [];
    const nextResponses: Array<() => Promise<QueryOutcome>> = [firstResponse];
    vi.mocked(api.queryProvider).mockReset();
    vi.mocked(api.queryProvider).mockImplementation(() => {
      calledAt.push(Date.now() - mountedAt);
      return (nextResponses.shift() ?? (async () => okOutcome))();
    });
    const view = renderHook(() => useProviderQuery("p1", true, intervalMinutes), {
      wrapper: ({ children }: PropsWithChildren) =>
        createElement(QueryClientProvider, { client: qc }, children),
    });
    return { qc, calledAt, nextResponses, ...view };
  }

  const advance = async (ms: number) => {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(ms);
    });
  };

  it("Android 隐藏后不再发起卡片轮询，回到前台才补查", async () => {
    vi.useFakeTimers();
    const mounted = mountProviderQuery(1);
    try {
      await advance(0);
      act(() => focusManager.setFocused(false));
      await advance(3 * MINUTE);
      expect(mounted.calledAt).toEqual([0]);
      await act(async () => focusManager.setFocused(true));
      expect(mounted.calledAt).toEqual([0, 3 * MINUTE]);
    } finally {
      mounted.unmount(); mounted.qc.clear(); focusManager.setFocused(undefined); vi.useRealTimers();
    }
  });

  it.each(["成功", "业务失败", "IPC 拒绝（超时）"] as const)(
    "上一次查询以「%s」结束后才重新计时；在途期间到点的轮询并入在途查询",
    async (ending) => {
      vi.useFakeTimers();
      const mounted = mountProviderQuery(1, firstQueryEndingWith(ending));
      try {
        await advance(0);
        expect(mounted.calledAt).toEqual([0]);

        // 在途 2.5 分钟：跨过第 1、2 分钟两个轮询点，不发起第二次请求
        await advance(2.5 * MINUTE);
        expect(mounted.calledAt).toEqual([0]);

        // 在途那次在第 2.5 分钟走完——不在固定节拍点上
        await act(async () => {
          finishFirstQuery();
        });

        // 固定节拍会在第 3 分钟到点；「结束后重新计时」要到第 3.5 分钟
        await advance(0.5 * MINUTE);
        expect(mounted.calledAt).toEqual([0]);
        await advance(0.5 * MINUTE);
        expect(mounted.calledAt).toEqual([0, 3.5 * MINUTE]);
      } finally {
        mounted.unmount();
        mounted.qc.clear();
        vi.useRealTimers();
      }
    },
  );
});

describe("GitHub 更新认证状态 hook（useGithubAuthStatus）", () => {
  it("监听 github-auth-changed：写入缓存，且仅在 signed_in / invalid 时失效 update-state", async () => {
    expect(GITHUB_AUTH_CHANGED_EVENT).toBe("github-auth-changed");
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const invalidateSpy = vi.spyOn(qc, "invalidateQueries");
    let emitAuthChanged: (payload: GithubAuthStatus) => void = () => {};
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      if (event === GITHUB_AUTH_CHANGED_EVENT) {
        emitAuthChanged = (payload) => handler({ event, id: 1, payload });
      }
      return () => {};
    });
    vi.mocked(api.getGithubAuthStatus).mockResolvedValue({ state: "signed_out" });

    const { result, unmount } = renderHook(() => useGithubAuthStatus(), {
      wrapper: ({ children }: PropsWithChildren) =>
        createElement(QueryClientProvider, { client: qc }, children),
    });

    try {
      await waitFor(() => expect(result.current.data).toEqual({ state: "signed_out" }));

      act(() => {
        emitAuthChanged({
          state: "authorizing",
          user_code: "ABCD-1234",
          verification_uri: "https://github.com/login/device",
          expires_at_ms: Date.now() + 600_000,
        });
      });
      expect(qc.getQueryData(["github-auth-status"])).toMatchObject({
        state: "authorizing",
        user_code: "ABCD-1234",
      });
      expect(invalidateSpy).not.toHaveBeenCalled();

      act(() => {
        emitAuthChanged({ state: "signed_in", login: "octocat" });
      });
      expect(qc.getQueryData(["github-auth-status"])).toEqual({
        state: "signed_in",
        login: "octocat",
      });
      expect(invalidateSpy).toHaveBeenCalledWith({ queryKey: ["update-state"] });

      invalidateSpy.mockClear();
      act(() => {
        emitAuthChanged({ state: "invalid", login: "octocat" });
      });
      expect(qc.getQueryData(["github-auth-status"])).toEqual({
        state: "invalid",
        login: "octocat",
      });
      expect(invalidateSpy).toHaveBeenCalledWith({ queryKey: ["update-state"] });

      invalidateSpy.mockClear();
      act(() => {
        emitAuthChanged({ state: "signed_out" });
      });
      expect(qc.getQueryData(["github-auth-status"])).toEqual({ state: "signed_out" });
      expect(invalidateSpy).not.toHaveBeenCalled();
    } finally {
      unmount();
      qc.clear();
    }
  });
});
