import { describe, expect, it } from "vitest";
import type { ProviderEntry, Settings } from "../types";
import {
  batchFailureForRow,
  hoverPanelMode,
  hoverPrimaryLabelKind,
  hoverRingView,
  hoverRows,
  hoverTargetHintKey,
  hoverWindowHintKey,
  isCompactViewport,
  refreshSequentially,
  resolveHoverProvider,
  resolveTrayWindow,
  resolveValidWindows,
  shouldShowHoverSkeleton,
} from "./hoverPanelView";

function provider(id: string, enabled = true): ProviderEntry {
  return {
    id,
    name: id,
    enabled,
    kind: { type: "native", provider: "deepseek" },
  };
}

describe("resolveHoverProvider", () => {
  it("优先选择设置指定的启用条目，失效时回退第一个启用条目", () => {
    const providers = [provider("disabled", false), provider("first"), provider("chosen")];
    expect(resolveHoverProvider(providers, "chosen")?.id).toBe("chosen");
    expect(resolveHoverProvider(providers, "disabled")?.id).toBe("first");
    expect(resolveHoverProvider(providers, "missing")?.id).toBe("first");
  });
});

describe("hoverRingView", () => {
  it("与托盘圆环保持余额分层及百分比剩余语义", () => {
    expect(hoverRingView({ remaining: 180 }, 100)).toEqual({ fillPercent: 80, center: "180" });
    expect(hoverRingView({ unit: "%", used: 42 }, 100)).toEqual({ fillPercent: 58, center: "58%" });
    expect(hoverRingView({ remaining: 1_250 }, 100)).toEqual({ fillPercent: 100, center: "1250" });
    expect(hoverRingView(undefined, 100)).toBeNull();
  });

  it("主度量偏好分档（T-24）：amount 档余额环优先、auto/percent 百分比优先，互为回退", () => {
    // 两者皆可的形态：used/total 可换算百分比 + remaining 有值
    const both = { used: 30, total: 200, remaining: 170 };
    expect(hoverRingView(both, 100, "auto")).toEqual({ fillPercent: 85, center: "85%" });
    expect(hoverRingView(both, 100, "percent")).toEqual({ fillPercent: 85, center: "85%" });
    // amount 档：余额环走每圈单位机制（170/100 = 1 满圈 + 0.7 顶层弧）
    expect(hoverRingView(both, 100, "amount")).toEqual({ fillPercent: 70, center: "170" });
    // 指定度量算不出时静默回退另一度量
    expect(hoverRingView({ unit: "%", used: 42 }, 100, "amount")).toEqual({ fillPercent: 58, center: "58%" });
    expect(hoverRingView({ unit: "%", used: 15, remaining: 85 }, 100, "amount")).toEqual({ fillPercent: 85, center: "85%" });
    expect(hoverRingView({ remaining: 180 }, 100, "percent")).toEqual({ fillPercent: 80, center: "180" });
  });
});

describe("isCompactViewport", () => {
  it("完整高度（520）为否，压缩高度（260）为是，阈值边界为否", () => {
    expect(isCompactViewport(520)).toBe(false);
    expect(isCompactViewport(400)).toBe(false);
    expect(isCompactViewport(399)).toBe(true);
    expect(isCompactViewport(260)).toBe(true);
    expect(isCompactViewport(Number.NaN)).toBe(false);
  });
});

describe("shouldShowHoverSkeleton（首轮账户、设置与快照）", () => {
  const pending = { data: undefined, isPending: true, isError: false };
  const providers = { data: [provider("active")], isPending: false, isError: false };
  const settings = { data: { hover_panel_mode: "multi" }, isPending: false, isError: false };
  const failed = { data: undefined, isPending: false, isError: true };
  const snapshots = { data: {}, isPending: false, isError: false };

  it("首次缺少任一项均等待；可显示的实时结果可代替尚未返回的快照", () => {
    expect(shouldShowHoverSkeleton(pending, pending, pending)).toBe(true);
    expect(shouldShowHoverSkeleton(providers, pending, snapshots)).toBe(true);
    expect(shouldShowHoverSkeleton(pending, settings, snapshots)).toBe(true);
    expect(shouldShowHoverSkeleton(providers, settings, pending)).toBe(true);
    expect(shouldShowHoverSkeleton(providers, settings, pending, true)).toBe(false);
  });

  it("空账户列表也是已到达的数据，后台刷新不覆盖内容", () => {
    const refetching = { ...providers, isFetching: true };
    for (const data of [[], [provider("off", false)]]) {
      expect(shouldShowHoverSkeleton({ ...providers, data }, pending, pending)).toBe(false);
    }
    expect(shouldShowHoverSkeleton(providers, settings, snapshots)).toBe(false);
    expect(shouldShowHoverSkeleton(refetching, settings, { ...snapshots, isPending: true })).toBe(false);
    expect(shouldShowHoverSkeleton({ ...pending, isPending: false }, settings, snapshots)).toBe(false);
  });

  it("配置错误可直接显示；仅快照出错时先等账户列表", () => {
    expect(shouldShowHoverSkeleton(failed, pending, pending)).toBe(false);
    expect(shouldShowHoverSkeleton(pending, failed, pending)).toBe(false);
    expect(shouldShowHoverSkeleton(pending, settings, failed)).toBe(true);
    expect(shouldShowHoverSkeleton(providers, settings, failed)).toBe(false);
  });
});

describe("hoverPanelMode（spec #151：内容模式）", () => {
  it("single 原样返回；缺省与未知值回退 multi（与后端 sanitize 同向）", () => {
    expect(hoverPanelMode("single")).toBe("single");
    expect(hoverPanelMode("multi")).toBe("multi");
    expect(hoverPanelMode(undefined)).toBe("multi");
    expect(hoverPanelMode(null)).toBe("multi");
    expect(hoverPanelMode("list")).toBe("multi");
  });
});

describe("hoverRows（spec #151 / T-29：列表行派生）", () => {
  const settings = (over: Partial<Settings> = {}) =>
    ({
      tray_icon_entry_id: null,
      ring_units_per_circle: 100,
      low_balance_remaining_percent: 20,
      ...over,
    }) as Settings;

  const at = Date.UTC(2026, 9, 22, 12, 0, 0);

  it("只产出启用条目且保持存储顺序", () => {
    const rows = hoverRows({
      providers: [provider("a"), provider("b", false), provider("c")],
      states: undefined,
      snapshots: undefined,
      settings: settings(),
      lang: "zh",
    });
    expect(rows.map((row) => row.id)).toEqual(["a", "c"]);
  });

  it("显示目标落在 tray_icon_entry_id；指定条目失效时回退第一个启用条目", () => {
    const providers = [provider("a"), provider("b")];
    const targeted = hoverRows({
      providers,
      states: undefined,
      snapshots: undefined,
      settings: settings({ tray_icon_entry_id: "b" }),
      lang: "zh",
    });
    expect(targeted.filter((row) => row.isTarget).map((row) => row.id)).toEqual(["b"]);

    const fallback = hoverRows({
      providers,
      states: undefined,
      snapshots: undefined,
      settings: settings({ tray_icon_entry_id: "gone" }),
      lang: "zh",
    });
    expect(fallback.filter((row) => row.isTarget).map((row) => row.id)).toEqual(["a"]);
  });

  it("每个窗口一行指标，多窗口带窗口短标签；低余额窗口置警示", () => {
    const rows = hoverRows({
      providers: [provider("a")],
      states: undefined,
      snapshots: {
        a: {
          data: [
            { used: 84, unit: "%", plan_name: "GLM Coding Plan（5h）" },
            { used: 1, unit: "%", plan_name: "GLM Coding Plan（MCP）" },
          ],
          at,
        },
      },
      settings: settings(),
      lang: "zh",
      nowMs: at,
    });
    expect(rows[0].metrics.map((metric) => metric.label)).toEqual(["剩余 5h", "剩余 MCP"]);
    expect(rows[0].metrics.map((metric) => metric.value)).toEqual(["16%", "99%"]);
    expect(rows[0].metrics.map((metric) => metric.alert)).toEqual([true, false]);
    expect(rows[0].kind).toBe("snapshot");
  });

  it("单窗口不附加窗口短标签，金额窗口用可用余额措辞", () => {
    const rows = hoverRows({
      providers: [provider("a")],
      states: undefined,
      snapshots: { a: { data: [{ remaining: 62.97, unit: "CNY" }], at } },
      settings: settings(),
      lang: "zh",
      nowMs: at,
    });
    expect(rows[0].metrics).toHaveLength(1);
    expect(rows[0].metrics[0].label).toBe("可用余额");
    expect(rows[0].metrics[0].value).toBe("62.97");
    expect(rows[0].metrics[0].unit).toBe("CNY");
  });

  it("目标环进度与 hoverRingView 同源（百分比剩余 / 余额顶层小数弧）", () => {
    const percentRows = hoverRows({
      providers: [provider("a")],
      states: undefined,
      snapshots: { a: { data: [{ used: 42, unit: "%" }], at } },
      settings: settings(),
      lang: "zh",
      nowMs: at,
    });
    expect(percentRows[0].ringFill).toBe(58);

    const amountRows = hoverRows({
      providers: [provider("b")],
      states: undefined,
      snapshots: { b: { data: [{ remaining: 180 }], at } },
      settings: settings({ ring_units_per_circle: 100 }),
      lang: "zh",
      nowMs: at,
    });
    expect(amountRows[0].ringFill).toBe(80);
  });

  it("无任何数据时指标为空、目标环进度为 null", () => {
    const rows = hoverRows({
      providers: [provider("a")],
      states: undefined,
      snapshots: undefined,
      settings: settings(),
      lang: "zh",
    });
    expect(rows[0].metrics).toEqual([]);
    expect(rows[0].ringFill).toBeNull();
    expect(rows[0].kind).toBe("empty");
  });

  it("live 结果优先于启动快照；错误态直接透传", () => {
    const liveRows = hoverRows({
      providers: [provider("a")],
      states: {
        a: { ok: true, data: [{ used: 20, unit: "%" }], error: null, at: at + 1 },
      },
      snapshots: { a: { data: [{ used: 90, unit: "%" }], at } },
      settings: settings(),
      lang: "zh",
      nowMs: at + 1,
    });
    expect(liveRows[0].kind).toBe("normal");
    expect(liveRows[0].windows.map(({ item }) => item)).toEqual([{ used: 20, unit: "%" }]);
    expect(liveRows[0].metrics[0].value).toBe("80%");

    const failedRows = hoverRows({
      providers: [provider("b")],
      states: {
        b: {
          ok: false,
          data: null,
          error: { kind: "deterministic", message: "bad key", detail: null },
          at,
        },
      },
      snapshots: undefined,
      settings: settings(),
      lang: "zh",
      nowMs: at,
    });
    expect(failedRows[0].kind).toBe("deterministic");
    expect(failedRows[0].errorMessage).toBe("bad key");
    expect(failedRows[0].metrics).toEqual([]);
  });

  it("目标环取首个能算出弧长的窗口（与 ring.rs 跳过空输入的规则一致）", () => {
    const rows = hoverRows({
      providers: [provider("a")],
      states: undefined,
      snapshots: {
        a: {
          data: [
            // 首窗口只有单位，算不出百分比也拿不到余额
            { unit: "%", plan_name: "空窗口" },
            { used: 20, unit: "%", plan_name: "有效窗口" },
          ],
          at,
        },
      },
      settings: settings(),
      lang: "zh",
      nowMs: at,
    });
    expect(rows[0].ringFill).toBe(80);
  });
});

describe("hoverPrimaryLabelKind（single 模式文案档位）", () => {
  it("按主度量偏好分档并回退：percent / amount / empty", () => {
    expect(hoverPrimaryLabelKind({ used: 42, unit: "%" }, "auto")).toBe("percent");
    expect(hoverPrimaryLabelKind({ used: 15, remaining: 85, unit: "%" }, "amount")).toBe("percent");
    expect(hoverPrimaryLabelKind({ remaining: 62.97 }, "amount")).toBe("amount");
    expect(hoverPrimaryLabelKind({ remaining: 62.97 }, "percent")).toBe("amount");
    expect(hoverPrimaryLabelKind({ unit: "CNY" }, "auto")).toBe("empty");
    expect(hoverPrimaryLabelKind(undefined, "auto")).toBe("empty");
  });
});

describe("refreshSequentially（多条目头部刷新）", () => {
  it("严格串行且单条失败不中断后续", async () => {
    const started: string[] = [];
    let active = 0;
    let maxActive = 0;
    const run = async (id: string) => {
      active += 1;
      maxActive = Math.max(maxActive, active);
      started.push(id);
      await new Promise((resolve) => setTimeout(resolve, 1));
      active -= 1;
      if (id === "b") throw new Error("boom");
      return id;
    };

    const result = await refreshSequentially(["a", "b", "c"], run);

    // 按输入顺序逐个执行，且没有并发
    expect(started).toEqual(["a", "b", "c"]);
    expect(maxActive).toBe(1);
    expect(result.ok).toEqual(["a", "c"]);
    expect(result.failed).toHaveLength(1);
    expect(result.failed[0].id).toBe("b");
    expect(result.failed[0].error).toContain("boom");
  });

  it("平台查询失败以 ok=false 正常返回时也计入失败清单", async () => {
    const result = await refreshSequentially(
      ["a", "b"],
      async (id) => ({ ok: id !== "b", error: id === "b" ? { message: "bad key" } : null }),
      (outcome) => (outcome.ok ? null : outcome.error?.message ?? "query failed"),
    );

    expect(result.ok).toEqual(["a"]);
    expect(result.failed).toEqual([{ id: "b", error: "bad key" }]);
  });
});

describe("hoverTargetHintKey（on/off 环悬停提示）", () => {
  it("按目标状态区分提示文案", () => {
    expect(hoverTargetHintKey(true)).toBe("hover.targetOn");
    expect(hoverTargetHintKey(false)).toBe("hover.targetOff");
  });
});

describe("batchFailureForRow（批次失败归属）", () => {
  it("只返回本账户那条原文，不因同批其他账户失败而透传聚合文本（#159-002）", () => {
    // 甲乙同时失败：聚合 message 里两行都在
    const failure = {
      message: "账户甲: A-only failure\n账户乙: B-only failure",
      byId: { a: "A-only failure", b: "B-only failure" },
      global: null,
    };
    // 乙只看到自己的问题，不包含甲的文字
    expect(batchFailureForRow(failure, "b")).toBe("B-only failure");
    expect(batchFailureForRow(failure, "b")).not.toContain("A-only");
    expect(batchFailureForRow(failure, "a")).toBe("A-only failure");
  });

  it("未参与本批失败的账户返回 null；全局失败对所有账户可见", () => {
    const partial = { message: "账户乙: boom", byId: { b: "boom" }, global: null };
    expect(batchFailureForRow(partial, "c")).toBeNull();
    const global = { message: "IPC 失败", byId: {}, global: "IPC 失败" };
    expect(batchFailureForRow(global, "a")).toBe("IPC 失败");
    expect(batchFailureForRow(null, "a")).toBeNull();
    expect(batchFailureForRow(undefined, "a")).toBeNull();
  });
});

describe("hoverRows 时间派生（#159-003：倒计时随时钟推进）", () => {
  const settings = {
    tray_icon_entry_id: null,
    ring_units_per_circle: 100,
    low_balance_remaining_percent: 20,
  } as Settings;
  const resetAt = Date.UTC(2026, 9, 22, 12, 2, 0);

  function rowsAt(nowMs: number) {
    return hoverRows({
      providers: [provider("a")],
      states: undefined,
      snapshots: { a: { data: [{ used: 42, unit: "%", reset_at: resetAt }], at: nowMs } },
      settings,
      lang: "zh",
      nowMs,
    });
  }

  it("相同数据引用下，nowMs 前进一分钟倒计时从 2m 变 1m", () => {
    expect(rowsAt(resetAt - 120_000)[0].metrics[0].reset).toBe("2m");
    expect(rowsAt(resetAt - 60_000)[0].metrics[0].reset).toBe("1m");
  });

  it("Round 2 #13：amount 偏好下仅填 remaining + unit:% 仍展示剩余百分比", () => {
    const rows = hoverRows({
      providers: [{ ...provider("tpl"), primary_metric: "amount" }],
      states: undefined,
      snapshots: { tpl: { data: [{ remaining: 62, unit: "%" }], at: 1_000 } },
      settings,
      lang: "zh",
      nowMs: 2_000,
    });
    expect(rows[0].metrics[0]).toMatchObject({
      label: "剩余额度",
      value: "62%",
      unit: "",
    });
    expect(rows[0].ringFill).toBe(62);
  });
});

describe("tray_window 默认托盘窗口解析与选窗", () => {
  const settings = {
    tray_icon_entry_id: null,
    ring_units_per_circle: 100,
    low_balance_remaining_percent: 20,
  } as Settings;
  const at = Date.UTC(2026, 9, 22, 12, 0, 0);

  it("指定 tray_window 后 ringFill 与 isTrayWindow 同步切到目标窗口", () => {
    const entry: ProviderEntry = {
      ...provider("a"),
      tray_window: "glm:MCP",
    };
    const rows = hoverRows({
      providers: [entry],
      states: undefined,
      snapshots: {
        a: {
          data: [
            { used: 1, unit: "%", plan_name: "GLM Coding Plan（5h）" },
            { used: 22, unit: "%", plan_name: "GLM Coding Plan（MCP）" },
          ],
          tray_window_ids: ["glm:5h", "glm:MCP"],
          at,
        },
      },
      settings,
      lang: "zh",
      nowMs: at,
    });
    expect(rows[0].selectedWindow?.windowId).toBe("glm:MCP");
    expect(rows[0].ringFill).toBe(78);
    expect(rows[0].metrics.map((m) => m.isTrayWindow)).toEqual([false, true]);
  });

  it("失效 ID 留空；未设偏好才取首个可用窗口", () => {
    const raw = [
      { is_valid: false, used: 90, unit: "%" },
      { used: 35, unit: "%" },
      { used: 10, unit: "%", plan_name: "MCP" },
    ];
    const valid = resolveValidWindows(raw, ["invalid", "temporary", "glm:MCP"]);
    expect(valid.map((w) => w.windowId)).toEqual(["temporary", "glm:MCP"]);
    expect(resolveTrayWindow(valid, "invalid", 100)).toBeNull();
    expect(resolveTrayWindow(valid, null, 100)?.windowId).toBe("temporary");
    expect(resolveTrayWindow(valid, "glm:MCP", 100)?.windowId).toBe("glm:MCP");
  });

  it("只认采样自带的 ID，不按同名位置消歧", () => {
    const valid = resolveValidWindows([
      { used: 10, unit: "%", plan_name: "quota" },
      { used: 45, unit: "%", plan_name: "quota" },
    ], ["slot:a", "slot:b"]);
    expect(resolveTrayWindow(valid, "quota#2", 100)).toBeNull();
    expect(resolveTrayWindow(valid, "slot:b", 100)?.item.used).toBe(45);
  });

  it("Unicode 窗口键匹配旧偏好时仍保留 BOM", () => {
    const valid = resolveValidWindows([
      { used: 10, unit: "%", plan_name: "quota" },
      { used: 45, unit: "%", plan_name: "\uFEFFquota" },
    ], ["quota", "\uFEFFquota"]);
    expect(resolveTrayWindow(valid, "\u0085\uFEFFquota\u0085", 100)?.item.used).toBe(45);
  });

  it("hoverWindowHintKey 区分激活、预设与未选三种提示", () => {
    expect(hoverWindowHintKey(true, true)).toBe("hover.windowActive");
    expect(hoverWindowHintKey(true, false)).toBe("hover.windowDefault");
    expect(hoverWindowHintKey(false, true)).toBe("hover.windowSelect");
    expect(hoverWindowHintKey(false, false)).toBe("hover.windowSelect");
  });
});
