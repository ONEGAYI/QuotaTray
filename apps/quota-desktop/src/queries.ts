// 桌面窗口订阅后端共享结果；Android 前台按条目轮询（GUI-spec §3）。
import { type QueryClient, useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api } from "./api";
import type { GithubAuthStatus, UpdateStateDto } from "./types";

export const PROVIDERS_CHANGED_EVENT = "providers-changed";
/** 条目重排事件：各条目数据未变，只失效列表缓存（与后端常量成对）。 */
export const PROVIDERS_REORDERED_EVENT = "providers-reordered";
const PROVIDER_AVATAR_CHANGED_EVENT = "provider-avatar-changed";
/** 条目只读展示元数据变更事件（如托盘默认窗口）：只失效列表缓存，不触发重查。 */
export const PROVIDERS_METADATA_CHANGED_EVENT = "providers-metadata-changed";
/** 定价目录更新成功事件：失效 native-metas（模型/价格随新目录刷新）；
 * 已打开编辑页保留草稿，仅提示重新打开可用新数据（spec §7）。 */
export const CATALOG_CHANGED_EVENT = "pricing-catalog-changed";
/** GitHub 更新认证状态变更事件（设备流启动/轮询完成/失效/退出）。 */
export const GITHUB_AUTH_CHANGED_EVENT = "github-auth-changed";

type QueryInvalidator = {
  invalidateQueries: (filters: { queryKey: readonly unknown[] }) => unknown;
};

/** 标题栏主题/语言只属于显示设置，不影响任何 Provider 查询结果。 */
export function invalidateDisplaySettingsCache(qc: QueryInvalidator) {
  void qc.invalidateQueries({ queryKey: ["settings"] });
}

/** Provider 配置变化会影响两个 WebView 各自缓存的列表、查询与快照。
 * entryId 缺省时全量失效（配置导入等所有条目都可能变化的场景）；
 * 单条目变更（新增/编辑/启停/删除）只失效该条目的派生缓存，
 * 其余条目的查询继续沿用各自轮询周期，不陪查。 */
export function invalidateProviderCaches(
  qc: QueryInvalidator & Pick<QueryClient, "cancelQueries">,
  entryId?: string,
  invalidateList = () => { void qc.invalidateQueries({ queryKey: ["providers"] }); },
) {
  invalidateList();
  // 悬停面板多条目列表的整表状态：条目增删/启停/重命名会改变行集合与身份，
  // 即使余额本身未变也要重取（单条 provider-state 失效覆盖不到整表缓存）。
  void qc.invalidateQueries({ queryKey: ["provider-states"] });
  const providerKey = entryId ? ["provider", entryId] : ["provider"];
  // 首次查询尚无缓存时，单独失效会复用旧 Promise；旧配置的在途结果已无法通过后端验票。
  void qc.cancelQueries({ queryKey: providerKey, predicate: (query) => query.state.data === undefined });
  void qc.invalidateQueries({ queryKey: providerKey });
  void qc.invalidateQueries({ queryKey: entryId ? ["history", entryId] : ["history"] });
  void qc.invalidateQueries({ queryKey: ["snapshots"] });
}

export function useProviders(onListChanged?: () => void) {
  const qc = useQueryClient();
  useEffect(() => {
    const invalidateList = onListChanged ?? (() => { void qc.invalidateQueries({ queryKey: ["providers"] }); });
    const unlistenProviders = listen<string | { listOnly: true } | null>(PROVIDERS_CHANGED_EVENT, ({ payload }) => {
      if (payload && typeof payload === "object" && payload.listOnly) invalidateList();
      else invalidateProviderCaches(qc, typeof payload === "string" ? payload : undefined, invalidateList);
    });
    // 重排、头像和默认窗口只影响列表显示，不重启余额查询。
    const unlistenReordered = listen(PROVIDERS_REORDERED_EVENT, invalidateList);
    const unlistenAvatar = listen(PROVIDER_AVATAR_CHANGED_EVENT, invalidateList);
    const unlistenMetadata = listen(PROVIDERS_METADATA_CHANGED_EVENT, invalidateList);
    const unlistenImport = listen<number>("configuration-imported", () => {
      invalidateProviderCaches(qc, undefined, invalidateList);
      void qc.invalidateQueries({ queryKey: ["native-metas"] });
      void qc.invalidateQueries({ queryKey: ["settings"] });
    });
    // 目录更新成功：native-metas 重取（模型/价格刷新）；目录状态自刷新
    const unlistenCatalog = listen(CATALOG_CHANGED_EVENT, () => {
      void qc.invalidateQueries({ queryKey: ["native-metas"] });
      void qc.invalidateQueries({ queryKey: ["catalog-status"] });
    });
    return () => {
      void Promise.all([
        unlistenProviders,
        unlistenReordered,
        unlistenAvatar,
        unlistenMetadata,
        unlistenImport,
        unlistenCatalog,
      ]).then((unlisten) => {
        unlisten.forEach((fn) => fn());
      });
    };
  }, [qc, onListChanged]);
  return useQuery({
    networkMode: "always",
    queryKey: ["providers"],
    queryFn: api.listProviders,
    retry: false,
  });
}

/** 定价目录状态（设置页目录区消费；目录变更事件自刷新）。 */
export function useCatalogStatus() {
  return useQuery({
    networkMode: "always",
    queryKey: ["catalog-status"],
    queryFn: api.catalogStatus,
    staleTime: 30_000,
  });
}

export function useSettings() {
  return useQuery({
    networkMode: "always",
    queryKey: ["settings"],
    queryFn: api.getSettings,
  });
}

/** Android 前台单条目轮询：默认 5 分钟，后台刷新由 WorkManager 负责。
 * staleTime 对齐轮询周期：周期内的重挂载、窗口恢复聚焦、网络重连
 * 都不追加查询——刷新只由首次取数、轮询到点、手动刷新与条目变更/
 * 导入失效触发；周期外的恢复聚焦由框架默认 refetchOnWindowFocus
 * 补查一次，时点已贴近下次轮询，视为轮询的提前量而非独立刷新。 */
export function useProviderQuery(id: string, enabled: boolean, intervalMinutes: number) {
  const intervalMs = intervalMinutes * 60_000;
  return useQuery({
    queryKey: ["provider", id],
    queryFn: () => api.queryProvider(id),
    enabled,
    refetchInterval: enabled ? intervalMs : false,
    refetchIntervalInBackground: false,
    staleTime: intervalMs,
    // 错误双轨已在 QueryOutcome 内表达，不启用框架层重试
    retry: false,
  });
}

/** 悬停面板唤起时需要补取的缓存：在回收宽限期内复用的窗口以
 *  非激活方式显示、不触发 focus 重取——主窗保存设置或托盘菜单切换显示
 *  目标后，只能靠每次唤起主动失效。状态整表同源。#151 双模式与显示目标
 *  标记都依赖 settings 的新鲜度。 */
export function invalidateHoverPanelCaches(qc: QueryInvalidator) {
  void qc.invalidateQueries({ queryKey: ["provider-states"] });
  void qc.invalidateQueries({ queryKey: ["settings"] });
}

/** 悬停面板每次被唤起（托盘 Enter）：用于重置列表/抽屉状态——规格 #151
 *  要求每次打开都从列表开始，不记忆上次查看的账户。 */
export function useHoverPanelShown(onShown: () => void) {
  const qc = useQueryClient();
  const handler = useRef(onShown);
  handler.current = onShown;
  useEffect(() => {
    const unlisten = listen("hover-panel-shown", () => {
      invalidateHoverPanelCaches(qc);
      handler.current();
    }).catch((err) => {
      console.error("hover-panel-shown 事件监听失败：", err);
      return () => {};
    });
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, [qc]);
}

/** 面板隐藏（后端在 window.hide() 前广播）：立即清掉抽屉选中态，
 *  保证下次 show 的首帧就是列表。 */
export function useHoverPanelHidden(onHidden: () => void) {
  const handler = useRef(onHidden);
  handler.current = onHidden;
  useEffect(() => {
    const unlisten = listen("hover-panel-hidden", () => handler.current()).catch((err) => {
      console.error("hover-panel-hidden 事件监听失败：", err);
      return () => {};
    });
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, []);
}

/** 全部条目的共享结果只读视图：一次 IPC 取整表，供多条目列表消费。
 *  未查询过的条目不在映射里，调用方回退到启动快照。 */
export function useProviderStates(enabled = true) {
  return useQuery({
    networkMode: "always",
    queryKey: ["provider-states"],
    queryFn: api.getProviderStates,
    enabled,
    retry: false,
  });
}

const NO_QUERIES: ReadonlySet<string> = new Set();

/** 先订阅再读取整表。读取期间收到的边沿覆盖基线，避免首查很快结束时卡住刷新态。 */
export function useQueryingProviders(enabled: boolean): ReadonlySet<string> {
  const [ids, setIds] = useState(NO_QUERIES);
  useEffect(() => {
    if (!enabled) return;
    let active = true;
    let pending: Map<string, boolean> | null = new Map();
    const stop = listen<{ id: string; querying: boolean }>("provider-querying-changed", ({ payload: { id, querying } }) => {
      if (!active) return;
      pending?.set(id, querying);
      setIds((prev) => {
        if (prev.has(id) === querying) return prev;
        const next = new Set(prev);
        if (querying) next.add(id); else next.delete(id);
        return next;
      });
    });
    void stop.then(async () => {
      if (!active) return;
      const initial = new Set(await api.getQueryingProviders());
      if (!active) return;
      pending?.forEach((querying, id) => { if (querying) initial.add(id); else initial.delete(id); });
      pending = null;
      setIds(initial);
    }).catch((err) => { pending = null; console.error("同步在途条目失败：", err); });
    return () => {
      active = false;
      void stop.then((unlisten) => unlisten(), () => {});
    };
  }, [enabled]);
  return enabled ? ids : NO_QUERIES;
}

export function historyFromNow(spanMs: number, nowMs: number = Date.now()): number {
  return Math.max(0, nowMs - spanMs);
}

// 没有缓存的首读若仍在途，单独 invalidate 会复用旧 Promise，吞掉本次落库事件。
// 只取消尚无数据的读请求；已有数据的刷新交给 invalidate 自身处理。
function refreshLocalRead(qc: QueryClient, queryKey: readonly string[]) {
  void qc.cancelQueries({ queryKey, predicate: (query) => query.state.data === undefined });
  void qc.invalidateQueries({ queryKey });
}

// 每个窗口有独立的 QueryClient。主窗口订阅成功后统一刷新标签源；移动端、
// 独立统计页或主窗口监听失败时，由统计页自己的历史监听兜底。
const stateEventOwners = new WeakSet<QueryClient>();

function refreshStateAndSnapshots(qc: QueryClient) {
  refreshLocalRead(qc, ["provider-states"]);
  refreshLocalRead(qc, ["snapshots"]);
}

/** 单条 Provider 的本地历史；成功查询事件到达后立即刷新新落库点。 */
export function useHistory(id: string, spanMs: number) {
  const qc = useQueryClient();
  useEffect(() => {
    if (!id) return;
    const unlisten = listen<string>("provider-state-changed", (event) => {
      if (event.payload === id) {
        refreshLocalRead(qc, ["history", id]);
      }
    }).catch((err) => {
      console.error("provider-state-changed 历史失效监听失败：", err);
      return () => {};
    });
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, [id, qc]);

  return useQuery({
    networkMode: "always",
    queryKey: ["history", id, spanMs],
    queryFn: () => api.getHistory(id, historyFromNow(spanMs)),
    enabled: id.length > 0,
    staleTime: 60_000,
  });
}

/** 多 Provider 本地历史；返回顺序与 ids 一致，供统计比较页聚合候选与曲线。 */
export function useHistories(ids: string[], spanMs: number) {
  const qc = useQueryClient();
  useEffect(() => {
    let active = true;
    const unlisten = listen<string>("provider-state-changed", (event) => {
      if (active && ids.includes(event.payload)) {
        refreshLocalRead(qc, ["history", event.payload]);
        if (!stateEventOwners.has(qc)) refreshStateAndSnapshots(qc);
      }
    }).catch((err) => {
      console.error("provider-state-changed 多历史失效监听失败：", err);
      return () => {};
    });
    return () => {
      active = false;
      void unlisten.then((fn) => fn());
    };
  }, [ids, qc]);

  return useQueries({
    queries: ids.map((id) => ({
      networkMode: "always" as const,
      queryKey: ["history", id, spanMs],
      queryFn: () => api.getHistory(id, historyFromNow(spanMs)),
      enabled: id.length > 0,
      staleTime: 60_000,
      gcTime: 60_000,
    })),
  });
}

/** 后端任一查询完成后刷新对应共享结果与快照标签视图。 */
export function useProviderStateEvents(enabled = true) {
  const qc = useQueryClient();
  const [ready, setReady] = useState(false);
  useEffect(() => {
    if (!enabled) { setReady(false); return; }
    let active = true;
    const unlisten = listen<string>("provider-state-changed", () => {
      if (!active) return;
      refreshStateAndSnapshots(qc);
    }).then((off) => {
      if (active) {
        stateEventOwners.add(qc);
        setReady(true);
      }
      return off;
    }).catch((err) => {
      console.error("provider-state-changed 事件监听失败：", err);
      if (active) setReady(true); // 即使无法监听，也保留只读首屏。
      return () => {};
    });
    return () => {
      active = false;
      stateEventOwners.delete(qc);
      void unlisten.then((fn) => fn());
    };
  }, [enabled, qc]);
  return enabled && ready;
}

export function useNativeMetas() {
  return useQuery({
    networkMode: "always",
    queryKey: ["native-metas"],
    queryFn: api.listNativeMetas,
    // 自定义模型库可由 CLI 修改；窗口重新聚焦后最多沿用 30 秒旧元信息。
    staleTime: 30_000,
  });
}

/** 启动快照（spec §5：首屏先渲染上次成功结果，消除重启空窗）。 */
export function useSnapshots(enabled = true) {
  return useQuery({
    networkMode: "always",
    queryKey: ["snapshots"],
    queryFn: api.getSnapshots,
    enabled,
    // 快照只在重启后有意义；条目变更时由调用方主动失效
    staleTime: Infinity,
  });
}

/** 启动状态（首屏分支：便携首启确认页；确认成功后由调用方 refetch）。 */
export function useBootState() {
  return useQuery({
    networkMode: "always",
    queryKey: ["boot-state"],
    queryFn: api.getBootState,
    staleTime: Infinity,
  });
}

/** 更新检测状态（设置页「更新」分页展示；自动调度完成后由后端事件即时推送）。 */
export function useUpdateState() {
  const qc = useQueryClient();
  useEffect(() => {
    const unlisten = listen<UpdateStateDto>("update-state-changed", (event) => {
      qc.setQueryData(["update-state"], event.payload);
    });
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, [qc]);
  return useQuery({
    networkMode: "always",
    queryKey: ["update-state"],
    queryFn: api.getUpdateState,
    staleTime: 30_000,
  });
}

/** GitHub 更新认证状态（设置页「更新」展示；后端经事件即时推送）。 */
export function useGithubAuthStatus() {
  const qc = useQueryClient();
  useEffect(() => {
    const unlisten = listen<GithubAuthStatus>(GITHUB_AUTH_CHANGED_EVENT, (event) => {
      qc.setQueryData(["github-auth-status"], event.payload);
      if (event.payload.state === "signed_in" || event.payload.state === "invalid") {
        void qc.invalidateQueries({ queryKey: ["update-state"] });
      }
    }).catch((err) => {
      console.error("github-auth-changed 事件监听失败：", err);
      return () => {};
    });
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, [qc]);
  return useQuery({
    networkMode: "always",
    queryKey: ["github-auth-status"],
    queryFn: api.getGithubAuthStatus,
    staleTime: 30_000,
  });
}

/** 桌面托盘已直接触发后端查询；窗口只同步共享结果，不再逐卡重复发请求。 */
export function useRefreshNow(backendPolling: boolean) {
  const qc = useQueryClient();
  useEffect(() => {
    const unlisten = listen("refresh-now", () => {
      if (!backendPolling) void qc.invalidateQueries({ queryKey: ["provider"] });
      // 悬停面板多条目列表消费的整表视图（无 provider 查询的窗口也要跟上）
      void qc.invalidateQueries({ queryKey: ["provider-states"] });
    }).catch((err) => {
      // capabilities 缺失时 listen 会被 ACL 拒绝——显式暴露而非静默吞掉
      console.error("refresh-now 事件监听失败：", err);
      return () => {};
    });
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, [qc, backendPolling]);
}

/** 峰谷翻转感知时刻（#15）：后端每分钟检测到任一条目峰/谷翻转时广播，
 * payload 为后端 epoch 毫秒。已挂载视图（悬停面板/主窗卡片）的峰谷
 * 标签锚定渲染时刻的 Date.now()，无重渲染即停留在旧判定——本 hook
 * 以事件驱动一次重渲染，与托盘菜单同一 tick 判定；初始值为挂载时刻。 */
export function usePeakFlipTick() {
  const [tick, setTick] = useState(() => Date.now());
  useEffect(() => {
    const unlisten = listen<number>("peak-flip", (event) => {
      setTick(event.payload);
    }).catch((err) => {
      console.error("peak-flip 事件监听失败：", err);
      return () => {};
    });
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, []);
  return tick;
}
