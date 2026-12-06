// @vitest-environment jsdom
// 悬停面板交互回归（jsdom）：列表点击开抽屉、遮罩点击收起、Esc 两级、
// on/off 环写显示目标、批量刷新汇总、单条刷新失败可见、焦点归还。
// 渲染契约（布局/文案）留在 HoverPanel.test.tsx 的 SSR 用例里，这里只管
// 需要真实事件与焦点的行为。
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ProviderEntry, QueryOutcome, SnapshotEntry, UsageData } from "../types";
import HoverPanel from "./HoverPanel";

const ctx = vi.hoisted(() => ({
  lang: "zh" as "zh" | "en",
  mode: "multi" as "multi" | "single",
  providers: [] as ProviderEntry[],
  snapshots: {} as Record<string, SnapshotEntry>,
  states: undefined as Record<string, QueryOutcome> | undefined,
  trayIconEntryId: null as string | null,
  /** 平台查询的返回值：按 id 定制失败/成功（模拟 QueryOutcome.ok=false）。 */
  queryOutcome: null as null | ((id: string) => Promise<QueryOutcome>),
}));

const apiMock = vi.hoisted(() => ({
  hideHoverPanel: vi.fn(async () => {}),
  setHoverPanelPointerInside: vi.fn(async () => {}),
  setHoverPanelBusy: vi.fn(async (_busy: boolean) => {}),
  openMainWindow: vi.fn(async () => {}),
  queryProvider: vi.fn(async (id: string): Promise<QueryOutcome> => {
    if (ctx.queryOutcome) return ctx.queryOutcome(id);
    return { ok: true, data: [], error: null, at: Date.now() };
  }),
  patchSettings: vi.fn(async () => {}),
  upsertProvider: vi.fn(async () => {}),
  setProviderTrayWindow: vi.fn(async (_id: string, _key: string | null) => {}),
}));

vi.mock("../api", () => ({ api: apiMock }));
vi.mock("../i18n", () => ({
  LangProvider: ({ children }: { children: ReactNode }) => <>{children}</>,
  useLang: () => ({
    lang: ctx.lang,
    t: (key: string, vars?: Record<string, unknown>) => {
      const table = {
        "card.refresh": "刷新",
        "card.noData": "尚无数据",
        "card.noReason": "未返回原因",
        "card.windowN": "窗口{n}",
        "hover.detail": "详情",
        "hover.back": "返回",
        "hover.close": "关闭面板",
        "hover.accounts": "账户列表",
        "hover.model": "模型",
        "hover.targetOn": "当前显示在托盘",
        "hover.targetOff": "设为托盘显示目标",
        "hover.windowGroup": "托盘默认显示窗口",
        "hover.windowActive": "托盘圆环正在显示此窗口",
        "hover.windowDefault": "本条目默认托盘显示窗口",
        "hover.windowSelect": "设为本条目默认托盘窗口",
        "hover.windowUnavailable": "此窗口暂无可显示额度",
        "hover.openMain": "打开主窗口",
        "hover.availableBalance": "可用余额",
        "hover.remainingQuota": "剩余额度",
      } as Record<string, string>;
      const text = table[key] ?? key;
      return vars ? Object.entries(vars).reduce((acc, [k, v]) => acc.replace(`{${k}}`, String(v)), text) : text;
    },
  }),
}));
vi.mock("../theme", () => ({
  ThemeProvider: ({ children }: { children: ReactNode }) => <>{children}</>,
}));
vi.mock("../queries", () => ({
  useProviderStateEvents: () => {},
  useQueryingProviders: () => new Set<string>(),
  useRefreshNow: () => {},
  useHoverPanelShown: () => {},
  useHoverPanelHidden: () => {},
  useProviders: () => ({ data: ctx.providers }),
  useSettings: () => ({
    data: {
      hover_panel_mode: ctx.mode,
      tray_icon_entry_id: ctx.trayIconEntryId,
      ring_units_per_circle: 100,
      low_balance_remaining_percent: 20,
    },
  }),
  useSnapshots: () => ({ data: ctx.snapshots }),
  useNativeMetas: () => ({ data: undefined }),
  useProviderStates: () => ({ data: ctx.states, isFetching: false }),
  usePeakFlipTick: () => Date.UTC(2026, 9, 22),
}));

function provider(id: string, name: string, enabled = true): ProviderEntry {
  return {
    id,
    name,
    enabled,
    kind: { type: "native", provider: "deepseek" },
  } satisfies ProviderEntry;
}

const at = Date.UTC(2026, 9, 22, 12, 0, 0);

/** 两账户：甲为显示目标，乙非目标；甲乙都有可渲染的百分比窗口。 */
function seedMulti() {
  ctx.mode = "multi";
  ctx.trayIconEntryId = "a";
  ctx.providers = [provider("a", "账户甲"), provider("b", "账户乙")];
  ctx.snapshots = {
    a: { data: [{ used: 25, unit: "%", plan_name: "5h" }], at },
    b: { data: [{ used: 60, unit: "%", plan_name: "5h" }], at },
  };
}

beforeEach(() => {
  seedMulti();
  ctx.lang = "zh";
  ctx.queryOutcome = null;
  ctx.states = undefined;
  apiMock.hideHoverPanel.mockClear();
  apiMock.patchSettings.mockClear();
  apiMock.queryProvider.mockClear();
  apiMock.setHoverPanelBusy.mockClear();
  apiMock.setProviderTrayWindow.mockReset();
  apiMock.setProviderTrayWindow.mockResolvedValue(undefined);
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

/** 行按钮：按账户名定位（列表与抽屉都可能出现同名文本，只取列表内的按钮）。 */
function rowButton(name: string): HTMLButtonElement {
  const list = document.getElementById("qt-hover-list");
  const button = Array.from(list?.querySelectorAll<HTMLButtonElement>(".qt-hover-row") ?? []).find(
    (item) => item.textContent?.includes(name),
  );
  if (!button) throw new Error(`未找到行按钮：${name}`);
  return button;
}

function drawer(): HTMLElement {
  const node = document.getElementById("qt-hover-drawer");
  if (!node) throw new Error("抽屉节点不存在");
  return node;
}

describe("列表 → 抽屉（T-29 / T-30）", () => {
  it("点击行打开抽屉：当前行 aria-expanded、列表移出无障碍树、返回键获得焦点", async () => {
    render(<HoverPanel />);

    expect(drawer().classList.contains("is-open")).toBe(false);
    fireEvent.click(rowButton("账户乙"));

    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));
    expect(rowButton("账户乙").getAttribute("aria-expanded")).toBe("true");
    expect(rowButton("账户甲").getAttribute("aria-expanded")).toBe("false");
    expect(document.getElementById("qt-hover-list")?.getAttribute("aria-hidden")).toBe("true");
    // 抽屉内容指向点击的账户，而不是显示目标
    expect(drawer().textContent).toContain("账户乙");
    expect(document.activeElement).toBe(screen.getByLabelText("返回"));
  });

  it("抽屉打开时点击遮罩收起，并把焦点还给触发它的行", async () => {
    render(<HoverPanel />);
    fireEvent.click(rowButton("账户乙"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));

    const scrim = document.querySelector<HTMLElement>(".qt-hover-drawer-scrim");
    expect(scrim).not.toBeNull();
    fireEvent.click(scrim!);

    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(false));
    await waitFor(() => expect(document.activeElement).toBe(rowButton("账户乙")), { timeout: 1000 });
  });

  it("Esc 分两级：先收抽屉，再按一次隐藏面板", async () => {
    render(<HoverPanel />);
    fireEvent.click(rowButton("账户甲"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));

    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(false));
    expect(apiMock.hideHoverPanel).not.toHaveBeenCalled();

    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(apiMock.hideHoverPanel).toHaveBeenCalledTimes(1));
  });

  it("退场动画期间遮罩仍在：关闭瞬间的点击不会穿透到下方行再开抽屉", async () => {
    render(<HoverPanel />);
    fireEvent.click(rowButton("账户乙"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));

    fireEvent.click(document.querySelector<HTMLElement>(".qt-hover-drawer-scrim")!);
    // 关闭后立即渲染：抽屉已不是 open，但遮罩仍应存在（拦截点击）
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(false));
    expect(document.querySelector(".qt-hover-drawer-scrim")).not.toBeNull();
    expect(document.getElementById("qt-hover-list")?.getAttribute("aria-hidden")).toBe("true");

    fireEvent.click(document.querySelector<HTMLElement>(".qt-hover-drawer-scrim")!);
    expect(drawer().classList.contains("is-open")).toBe(false);
  });

  it("抽屉关闭后列表恢复可读与可聚焦", async () => {
    render(<HoverPanel />);
    fireEvent.click(rowButton("账户甲"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));
    fireEvent.keyDown(window, { key: "Escape" });

    await waitFor(() => expect(document.getElementById("qt-hover-list")?.getAttribute("aria-hidden")).toBeNull());
    await waitFor(() => expect(rowButton("账户甲").tabIndex).toBe(0));
  });

  it("抽屉展开期间条目消失：焦点回落到列表，不留在 body（P3 回归）", async () => {
    const { rerender } = render(<HoverPanel />);
    fireEvent.click(rowButton("账户乙"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));

    // 乙被禁用：行与抽屉一起消失，焦点原本在抽屉的返回键上
    ctx.providers = [provider("a", "账户甲"), provider("b", "账户乙", false)];
    rerender(<HoverPanel />);

    await waitFor(() => expect(rowButton("账户甲")).not.toBeNull());
    await waitFor(() =>
      expect(document.activeElement).toBe(document.getElementById("qt-hover-list")),
    );
    expect(document.activeElement).not.toBe(document.body);
  });
});

describe("显示目标切换（on/off 环）", () => {
  it("off 环点击后写入 tray_icon_entry_id；on 环点击不写（单选语义不可取消）", async () => {
    render(<HoverPanel />);
    fireEvent.click(rowButton("账户乙"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));

    const ring = screen.getByLabelText("设为托盘显示目标");
    fireEvent.click(ring);
    await waitFor(() => expect(apiMock.patchSettings).toHaveBeenCalledTimes(1));
    expect(apiMock.patchSettings).toHaveBeenCalledWith({ tray_icon_entry_id: "b" });

    // 抽屉里当前账户（乙）此刻仍是 off：目标仍是甲。切到甲后其环为 on，
    // 再点不应再发请求。这里直接验证 on 态文案与禁用行为。
    fireEvent.click(screen.getByLabelText("返回"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(false));
    fireEvent.click(rowButton("账户甲"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));

    apiMock.patchSettings.mockClear();
    const onRing = screen.getByLabelText("当前显示在托盘");
    fireEvent.click(onRing);
    expect(apiMock.patchSettings).not.toHaveBeenCalled();
  });
});

describe("刷新（T-31）", () => {
  it("空闲新文档主动复位；刷新中离开文档也通知原生清忙", async () => {
    let finish!: () => void;
    ctx.queryOutcome = () => new Promise(resolve => { finish = () => resolve({ ok: true, data: [], error: null, at }); });
    let view = render(<HoverPanel />);
    await waitFor(() => expect(apiMock.setHoverPanelBusy).toHaveBeenLastCalledWith(false));
    view.unmount();
    apiMock.setHoverPanelBusy.mockClear();
    view = render(<HoverPanel />);
    await waitFor(() => expect(apiMock.setHoverPanelBusy).toHaveBeenCalledExactlyOnceWith(false));
    fireEvent.click(rowButton("账户乙"));
    fireEvent.click(within(drawer()).getByLabelText("刷新"));
    await waitFor(() => expect(finish).toBeTypeOf("function"));
    fireEvent(window, new Event("beforeunload"));
    expect(apiMock.setHoverPanelBusy).toHaveBeenLastCalledWith(false);
    await act(async () => finish());
    view.unmount();
  });

  it.each(["全部", "单条"])("%s刷新：最后一个 IPC 完成前一直通知后端保活", async (scope) => {
    const replies: (() => void)[] = [];
    ctx.queryOutcome = () => new Promise((resolve) => {
      replies.push(() => resolve({ ok: true, data: [], error: null, at }));
    });
    render(<HoverPanel />);
    if (scope === "单条") {
      fireEvent.click(rowButton("账户乙"));
      fireEvent.click(within(drawer()).getByLabelText("刷新"));
    } else {
      fireEvent.click(screen.getByLabelText("刷新"));
    }
    await waitFor(() => expect(apiMock.setHoverPanelBusy).toHaveBeenLastCalledWith(true));
    const busyCalls = apiMock.setHoverPanelBusy.mock.calls.length;
    await act(async () => replies.shift()!());
    if (scope === "全部") {
      await waitFor(() => expect(apiMock.queryProvider).toHaveBeenCalledTimes(2));
      expect(apiMock.setHoverPanelBusy).toHaveBeenCalledTimes(busyCalls);
      await act(async () => replies.shift()!());
    }
    await waitFor(() => expect(apiMock.setHoverPanelBusy).toHaveBeenLastCalledWith(false));
  });

  it("重叠的全刷和单刷共享忙态回执，最后一个查询结束才释放", async () => {
    let ready!: () => void;
    const replies: (() => void)[] = [];
    ctx.queryOutcome = () => new Promise(resolve => replies.push(() => resolve({ok:true, data:[], at, error:null})));
    render(<HoverPanel />);
    await waitFor(() => expect(apiMock.setHoverPanelBusy).toHaveBeenCalledWith(false));
    apiMock.setHoverPanelBusy.mockClear().mockImplementationOnce(() => new Promise(resolve => { ready = resolve; }));
    fireEvent.click(rowButton("账户乙"));
    const all = document.querySelector<HTMLButtonElement>(".qt-hover-actions button")!;
    const one = within(drawer()).getByLabelText("刷新");
    act(() => { all.click(); one.click(); });
    await waitFor(() => expect(apiMock.setHoverPanelBusy).toHaveBeenCalledWith(true));
    expect(apiMock.queryProvider).not.toHaveBeenCalled();
    await act(async () => ready());
    await waitFor(() => expect(replies).toHaveLength(2));
    await act(async () => replies[1]());
    expect(apiMock.setHoverPanelBusy.mock.calls).toEqual([[true]]);
    await act(async () => replies[0]());
    await waitFor(() => expect(replies).toHaveLength(3));
    await act(async () => replies[2]());
    await waitFor(() => expect(apiMock.setHoverPanelBusy.mock.calls).toEqual([[true],[false]]));
  });

  it("头部全量刷新串行调用全部启用条目，失败汇总带账户名", async () => {
    ctx.queryOutcome = async (id) =>
      id === "b"
        ? { ok: false, data: [], error: { kind: "deterministic", message: "key 无效" }, at: null }
        : { ok: true, data: [], error: null, at: Date.now() };
    render(<HoverPanel />);

    fireEvent.click(screen.getByLabelText("刷新"));

    await waitFor(() => expect(apiMock.queryProvider).toHaveBeenCalledTimes(2));
    expect(apiMock.queryProvider.mock.calls.map(([id]) => id)).toEqual(["a", "b"]);
    const banner = await screen.findByRole("alert");
    expect(banner.textContent).toContain("账户乙");
    expect(banner.textContent).toContain("key 无效");
  });

  it("抽屉内单条刷新平台失败时，错误展示在抽屉里", async () => {
    ctx.queryOutcome = async () => ({ ok: false, data: [], error: { kind: "deterministic", message: "平台拒绝" }, at: null });
    render(<HoverPanel />);
    fireEvent.click(rowButton("账户乙"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));

    // 抽屉头部与页面头部各有一个「刷新」按钮：取抽屉内的那个
    fireEvent.click(within(drawer()).getByLabelText("刷新"));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("平台拒绝");
    expect(alert.closest("#qt-hover-drawer")).not.toBeNull();
  });

  it("甲的刷新命令迟到 reject，不会串进乙的详情（#159-001）", async () => {
    // 甲的请求挂起，稍后 reject；期间切换到乙
    let rejectA: ((error: Error) => void) | null = null;
    ctx.queryOutcome = (id) => {
      if (id === "a") {
        return new Promise<QueryOutcome>((_resolve, reject) => {
          rejectA = reject;
        });
      }
      return Promise.resolve({ ok: true, data: [], error: null, at: Date.now() });
    };
    render(<HoverPanel />);

    fireEvent.click(rowButton("账户甲"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));
    fireEvent.click(within(drawer()).getByLabelText("刷新"));
    await waitFor(() => expect(rejectA).not.toBeNull());

    // 切到乙抽屉，此时甲的 Promise 才 reject
    fireEvent.click(screen.getByLabelText("返回"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(false));
    fireEvent.click(rowButton("账户乙"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));

    rejectA!(new Error("A-only transport failure"));
    await waitFor(() => expect(screen.getAllByRole("alert").length).toBeGreaterThan(0));

    // 乙的详情里不能出现甲的错误；错误应挂在列表横幅并带甲的身份
    expect(within(drawer()).queryByRole("alert")).toBeNull();
    const banner = document.querySelector(".qt-hover-error-banner");
    expect(banner?.textContent).toContain("A-only transport failure");
    expect(banner?.textContent).toContain("账户甲");
  });

  it("甲乙同时失败时，乙详情只含乙自己的错误（#159-002）", async () => {
    ctx.queryOutcome = async (id) => ({
      ok: false,
      data: [],
      error: {
        kind: "deterministic",
        message: id === "a" ? "A-only failure" : "B-only failure",
      },
      at: null,
    });
    render(<HoverPanel />);

    fireEvent.click(screen.getByLabelText("刷新"));
    // 列表横幅聚合两条
    await waitFor(() => {
      const banner = document.querySelector(".qt-hover-error-banner");
      expect(banner?.textContent).toContain("A-only failure");
      expect(banner?.textContent).toContain("B-only failure");
    });

    fireEvent.click(rowButton("账户乙"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));
    const alert = await waitFor(() => within(drawer()).getByRole("alert"));
    expect(alert.textContent).toContain("B-only failure");
    // 甲的错误不能因为"同批有乙失败"就透传进来
    expect(alert.textContent).not.toContain("A-only failure");
  });

  it("抽屉关闭后单条刷新失败不会无声消失：改挂列表横幅（P3 回归）", async () => {
    ctx.queryOutcome = async () => ({ ok: false, data: [], error: { kind: "deterministic", message: "平台拒绝" }, at: null });
    render(<HoverPanel />);
    fireEvent.click(rowButton("账户乙"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));

    fireEvent.click(within(drawer()).getByLabelText("刷新"));
    // 请求在途时收起抽屉：失败回调到达时抽屉已关闭
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(false));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("平台拒绝");
    // 横幅在列表视图，而不是留在已关闭的抽屉里
    expect(alert.classList.contains("qt-hover-error-banner")).toBe(true);
  });

  it("抽屉只展示与当前账户相关的批次错误（P3 回归）", async () => {
    // 全量刷新中只有甲失败；随后打开乙的抽屉，不应看到甲的错误
    ctx.queryOutcome = async (id) =>
      id === "a"
        ? { ok: false, data: [], error: { kind: "deterministic", message: "甲的平台错误" }, at: null }
        : { ok: true, data: [], error: null, at: Date.now() };
    render(<HoverPanel />);

    fireEvent.click(screen.getByLabelText("刷新"));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("甲的平台错误"));

    fireEvent.click(rowButton("账户乙"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));
    // 无关账户的错误不塞进乙的详情；横幅让位给抽屉（收起后回来）
    expect(within(drawer()).queryByRole("alert")).toBeNull();

    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(false));
    // 错误没有丢：抽屉收起后横幅重新可见
    await waitFor(() =>
      expect(screen.getByRole("alert").textContent).toContain("甲的平台错误"),
    );
  });

  it("抽屉展示当前账户自己的批次错误（与当前账户相关时进入详情）", async () => {
    ctx.queryOutcome = async (id) =>
      id === "b"
        ? { ok: false, data: [], error: { kind: "deterministic", message: "乙的平台错误" }, at: null }
        : { ok: true, data: [], error: null, at: Date.now() };
    render(<HoverPanel />);

    fireEvent.click(screen.getByLabelText("刷新"));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("乙的平台错误"));

    fireEvent.click(rowButton("账户乙"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));
    const alert = await waitFor(() => within(drawer()).getByRole("alert"));
    expect(alert.textContent).toContain("乙的平台错误");
  });
});

describe("单账户模式不受多条目交互影响（T-31）", () => {
  it("single 模式不渲染列表与抽屉，头部刷新只查显示目标", async () => {
    ctx.mode = "single";
    render(<HoverPanel />);

    expect(document.getElementById("qt-hover-list")).toBeNull();
    expect(document.querySelector(".qt-hover-drawer")).toBeNull();

    fireEvent.click(screen.getByLabelText("刷新"));
    await waitFor(() => expect(apiMock.queryProvider).toHaveBeenCalledWith("a"));
    expect(apiMock.queryProvider).toHaveBeenCalledTimes(1);
  });

  it("模式切到 single 时收起抽屉，切回 multi 不自动重开（残留 openId 回归）", async () => {
    const { rerender } = render(<HoverPanel />);
    fireEvent.click(rowButton("账户乙"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));

    ctx.mode = "single";
    rerender(<HoverPanel />);
    await waitFor(() => expect(document.getElementById("qt-hover-list")).toBeNull());

    ctx.mode = "multi";
    rerender(<HoverPanel />);
    await waitFor(() => expect(document.getElementById("qt-hover-list")).not.toBeNull());
    // 切回后仍是列表，不应自动弹出上次查看的账户
    expect(drawer().classList.contains("is-open")).toBe(false);
  });
});

describe("时间派生随钟表推进（#159-003）", () => {
  const resetAt = Date.UTC(2026, 9, 22, 12, 2, 0);

  beforeEach(() => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.setSystemTime(resetAt - 120_000);
    ctx.mode = "multi";
    ctx.trayIconEntryId = "a";
    ctx.providers = [provider("a", "账户甲"), provider("b", "账户乙")];
    ctx.snapshots = {
      a: { data: [{ used: 42, unit: "%", reset_at: resetAt }], at: resetAt - 120_000 },
      b: { data: [{ used: 60, unit: "%", reset_at: resetAt }], at: resetAt - 120_000 },
    };
  });

  it("数据引用不变时，时钟前进一分钟后倒计时从 2m 变 1m", async () => {
    render(<HoverPanel />);
    const list = document.getElementById("qt-hover-list")!;
    await waitFor(() => expect(list.textContent).toContain("2m"));

    // 只推进时钟，数据对象引用保持不变（模拟 React Query 结构共享）
    await act(async () => {
      vi.advanceTimersByTime(60_000);
    });

    await waitFor(() => expect(list.textContent).toContain("1m"));
  });
});

describe("多窗口直接点选默认托盘窗口", () => {
  const multiAt = Date.UTC(2026, 9, 22, 12, 0, 0);

  beforeEach(() => {
    ctx.mode = "multi";
    ctx.trayIconEntryId = "a";
    ctx.providers = [provider("a", "账户甲"), provider("b", "账户乙")];
    ctx.snapshots = {
      a: {
        data: [
          { used: 25, unit: "%", plan_name: "Codex（5h）" },
          { used: 40, unit: "%", plan_name: "Codex（week）" },
        ],
        at: multiAt,
        tray_window_ids: ["codex:primary_window:18000", "codex:secondary_window:604800"],
      },
      b: {
        data: [
          { used: 1, unit: "%", plan_name: "GLM Coding Plan（5h）" },
          { used: 2, unit: "%", plan_name: "GLM Coding Plan（MCP）" },
        ],
        at: multiAt,
        tray_window_ids: ["glm:5h", "glm:MCP"],
      },
    };
  });

  it.each(["multi", "single"] as const)("%s 模式按所选 ID 跨刷新取窗，缺失时留空，恢复后仍选原窗", async (mode) => {
    const quota = (id: string, remaining: number) => ({
      id,
      item: { plan_name: "Quota", unit: "%", remaining },
    });
    const first = quota("quota:a", 80);
    const chosen = quota("quota:b", 30);
    const last = quota("quota:c", 55);
    const publish = (windows: { id: string; item: UsageData }[]) => {
      ctx.states = {
        a: {
          ok: true,
          data: windows.map((window) => window.item),
          tray_window_ids: windows.map((window) => window.id),
          at: multiAt,
          error: null,
        },
      };
    };
    ctx.mode = mode;
    ctx.providers = [provider("a", "账户甲")];
    ctx.snapshots = {};
    publish([first, chosen, last]);
    const { rerender } = render(<HoverPanel />);
    apiMock.setProviderTrayWindow.mockImplementation(async (_id, key) => {
      ctx.providers = [{ ...ctx.providers[0], tray_window: key ?? undefined }];
      rerender(<HoverPanel />);
    });
    if (mode === "multi") fireEvent.click(rowButton("账户甲"));
    const panel = () => mode === "multi" ? within(drawer()) : screen;
    const ring = () => document.querySelector(".qt-hover-hero .qt-hover-ring");
    const expectChosen = () => {
      expect(ring()?.textContent).toBe("30%");
      expect(within(panel().getByRole("radio", { checked: true })).getByRole("progressbar")
        .getAttribute("aria-valuenow")).toBe("30");
    };
    fireEvent.click(panel().getAllByRole("radio")[1]);
    await waitFor(expectChosen);

    const invalidFirst = { ...first, item: { ...first.item, is_valid: false } };
    for (const data of [[invalidFirst, chosen, last], [first, last, chosen]]) {
      publish(data);
      rerender(<HoverPanel />);
      expectChosen();
    }

    publish([first, last]);
    rerender(<HoverPanel />);
    expect(ring()?.textContent).toBe("—");
    expect(ring()?.querySelector(".qt-hover-ring-value")).toBeNull();
    expect(panel().queryByRole("radio", { checked: true })).toBeNull();
    expect(panel().getAllByRole("radio").map((radio) => radio.tabIndex)).toEqual([0, -1]);

    publish([last]);
    rerender(<HoverPanel />);
    expect(ring()?.textContent).toBe("—");
    expect(panel().getByRole("radio", { checked: false }).tabIndex).toBe(0);

    publish([last, chosen, first]);
    rerender(<HoverPanel />);
    expectChosen();
    expect(apiMock.setProviderTrayWindow).toHaveBeenCalledExactlyOnceWith("a", "quota:b");
  });

  it("旧的同名编号不能在刷新后匹配到其他窗口", () => {
    ctx.mode = "single";
    ctx.providers = [{ ...provider("a", "账户甲"), tray_window: "Quota#2" }];
    ctx.snapshots.a = {
      at: multiAt,
      data: [30, 55].map((remaining) => ({ plan_name: "Quota", unit: "%", remaining })),
      tray_window_ids: ["tray:snapshot:new:0", "tray:snapshot:new:1"],
    };
    render(<HoverPanel />);
    expect(document.querySelector(".qt-hover-hero .qt-hover-ring")?.textContent).toBe("—");
    expect(screen.queryByRole("radio", { checked: true })).toBeNull();
  });

  it("混合有效性查询仅跳过失效项，列表、抽屉和单账户保留原始窗口序号", async () => {
    ctx.providers = [{ ...provider("a", "账户甲"), tray_window: "tray:snapshot:mixed:2" }];
    ctx.states = {
      a: {
        ok: true,
        data: [
          { is_valid: false, invalid_message: "首窗未授权" },
          { used: 25, unit: "%" },
          { plan_name: "  ", used: 40, unit: "%" },
        ],
        tray_window_ids: ["invalid", "tray:snapshot:mixed:1", "tray:snapshot:mixed:2"],
        at: multiAt,
        error: null,
      },
    };
    const { rerender } = render(<HoverPanel />);
    expect(within(rowButton("账户甲")).getByText("剩余 窗口 3")).toBeTruthy();

    fireEvent.click(rowButton("账户甲"));
    const selected = within(drawer()).getByRole("radio", { checked: true });
    expect(within(selected).getByText("窗口3")).toBeTruthy();
    expect(within(drawer()).getByText("剩余 窗口 3")).toBeTruthy();
    expect(within(drawer()).getByRole("alert").textContent).toBe("首窗未授权");

    ctx.mode = "single";
    rerender(<HoverPanel />);
    expect(screen.getByRole("radio", { checked: true }).textContent).toContain("窗口3");
    expect(screen.getByText("剩余 窗口 3")).toBeTruthy();
  });

  it("恢复混合快照时命中改名后的稳定池，临时匿名窗口可选但不跨快照套用", async () => {
    const windowKey = "Antigravity::gemini::week";
    ctx.providers = [{ ...provider("a", "账户甲"), tray_window: windowKey }];
    const sample = {
      at: multiAt,
      tray_window_ids: ["invalid", "tray:snapshot:old:1", windowKey, "stable:5h"],
      data: [
        { is_valid: false, invalid_message: "首窗未授权" },
        { plan_name: "临时匿名窗口", ephemeral_identity: true, used: 25, unit: "%" },
        { plan_name: "Antigravity（新池名 · week）", used: 40, unit: "%",
          extra: { window_key_contract: "quota-core/v1", window_key: windowKey } },
        { plan_name: "5h", used: 12, unit: "%" },
      ],
    };
    ctx.snapshots.a = sample;
    const { rerender } = render(<HoverPanel />);
    apiMock.setProviderTrayWindow.mockImplementation(async (_id, key) => {
      ctx.providers = [{ ...ctx.providers[0], tray_window: key ?? undefined }];
      rerender(<HoverPanel />);
    });
    fireEvent.click(rowButton("账户甲"));
    const panel = within(drawer());
    const anonymous = panel.getByRole("radio", { name: /临时匿名窗口/ });
    expect(anonymous.getAttribute("aria-disabled")).toBeNull();
    expect(panel.getByRole("radio", { checked: true }).textContent).toContain("新池名");
    fireEvent.click(anonymous);
    await waitFor(() => expect(drawer().querySelector(".qt-hover-ring")?.textContent).toBe("75%"));

    ctx.snapshots = { a: { ...sample, tray_window_ids: ["invalid", "tray:snapshot:new:1", windowKey, "stable:5h"] } };
    rerender(<HoverPanel />);
    expect(drawer().querySelector(".qt-hover-ring")?.textContent).toBe("—");
    expect(panel.queryByRole("radio", { checked: true })).toBeNull();
    expect(apiMock.setProviderTrayWindow).toHaveBeenCalledExactlyOnceWith("a", "tray:snapshot:old:1");
  });

  it("在 off 态条目抽屉点选另一窗口仅更新该条目窗口偏好，不抢走当前托盘目标（ADR 0021）", async () => {
    const { rerender } = render(<HoverPanel />);
    apiMock.setProviderTrayWindow.mockImplementation(async (id: string, key: string | null) => {
      ctx.providers = ctx.providers.map((p) =>
        p.id === id ? { ...p, tray_window: key ?? undefined } : p,
      );
      rerender(<HoverPanel />);
    });

    fireEvent.click(rowButton("账户乙"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));

    const radios = within(drawer()).getAllByRole("radio");
    expect(radios).toHaveLength(2);
    expect(radios[0].getAttribute("aria-checked")).toBe("true");
    expect(radios[1].getAttribute("aria-checked")).toBe("false");
    expect(within(drawer()).getByText("剩余 5h")).toBeTruthy();

    fireEvent.click(radios[1]);

    await waitFor(() =>
      expect(apiMock.setProviderTrayWindow).toHaveBeenCalledWith("b", "glm:MCP"),
    );
    // 绝不改写 tray_icon_entry_id
    expect(apiMock.patchSettings).not.toHaveBeenCalled();
    await waitFor(() => {
      const updatedRadios = within(drawer()).getAllByRole("radio");
      expect(updatedRadios[1].getAttribute("aria-checked")).toBe("true");
      const hero = drawer().querySelector(".qt-hover-hero") as HTMLElement;
      expect(within(hero).getByText("剩余 MCP")).toBeTruthy();
      expect(within(hero).getAllByText("98%")).toHaveLength(2);
    });
  });

  it.each(["multi", "single"] as const)("%s 模式可以固定当前自动显示的首窗，换序后仍显示它", async (mode) => {
    ctx.mode = mode;
    const snapshot = {
      at: multiAt,
      data: [30, 55].map((remaining) => ({ plan_name: "Quota", remaining, unit: "%" })),
      tray_window_ids: ["quota:first", "quota:other"],
    };
    ctx.snapshots = { a: snapshot };
    const { rerender } = render(<HoverPanel />);
    apiMock.setProviderTrayWindow.mockImplementation(async (_id, key) => {
      ctx.providers = [{ ...ctx.providers[0], tray_window: key ?? undefined }, ctx.providers[1]];
      rerender(<HoverPanel />);
    });
    if (mode === "multi") fireEvent.click(rowButton("账户甲"));
    const panel = mode === "multi" ? within(drawer()) : screen;
    const ring = () => document.querySelector(".qt-hover-hero .qt-hover-ring");
    expect(ring()?.textContent).toBe("30%");
    expect(apiMock.setProviderTrayWindow).not.toHaveBeenCalled();

    fireEvent.click(panel.getAllByRole("radio")[0]);
    await waitFor(() => expect(apiMock.setProviderTrayWindow).toHaveBeenCalledExactlyOnceWith("a", "quota:first"));
    ctx.snapshots = { a: {
      ...snapshot,
      data: [snapshot.data[1], snapshot.data[0]],
      tray_window_ids: ["quota:other", "quota:first"],
    } };
    rerender(<HoverPanel />);
    expect(ring()?.textContent).toBe("30%");
  });

  it("在 on 态条目抽屉点击已经保存的窗口为 no-op，点击其他窗口触发切换", async () => {
    ctx.providers = [{ ...ctx.providers[0], tray_window: "codex:primary_window:18000" }, ctx.providers[1]];
    render(<HoverPanel />);
    fireEvent.click(rowButton("账户甲"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));

    const radios = within(drawer()).getAllByRole("radio");
    // 点击已保存的首窗：不重复发 IPC
    fireEvent.click(radios[0]);
    expect(apiMock.setProviderTrayWindow).not.toHaveBeenCalled();

    // 点击第二窗：写入对应窗口 ID
    fireEvent.click(radios[1]);
    await waitFor(() =>
      expect(apiMock.setProviderTrayWindow).toHaveBeenCalledWith("a", "codex:secondary_window:604800"),
    );
  });

  it("单账户模式点击窗口行同样调用 setProviderTrayWindow 并切换 Hero", async () => {
    ctx.mode = "single";
    const { rerender } = render(<HoverPanel />);
    apiMock.setProviderTrayWindow.mockImplementation(async (id: string, key: string | null) => {
      ctx.providers = ctx.providers.map((p) =>
        p.id === id ? { ...p, tray_window: key ?? undefined } : p,
      );
      rerender(<HoverPanel />);
    });

    const radios = screen.getAllByRole("radio");
    fireEvent.click(radios[1]);
    await waitFor(() =>
      expect(apiMock.setProviderTrayWindow).toHaveBeenCalledWith("a", "codex:secondary_window:604800"),
    );
    await waitFor(() => {
      const hero = document.querySelector(".qt-hover-hero") as HTMLElement;
      expect(within(hero).getByText("剩余 周限")).toBeTruthy();
      expect(within(hero).getAllByText("60%")).toHaveLength(2);
    });
  });

  it("setProviderTrayWindow 失败时在抽屉错误区展示错误", async () => {
    apiMock.setProviderTrayWindow.mockRejectedValue(new Error("写入配置失败"));
    render(<HoverPanel />);
    fireEvent.click(rowButton("账户乙"));
    await waitFor(() => expect(drawer().classList.contains("is-open")).toBe(true));

    const radios = within(drawer()).getAllByRole("radio");
    fireEvent.click(radios[1]);

    const alert = await within(drawer()).findByRole("alert");
    expect(alert.textContent).toContain("写入配置失败");
  });

  it("方向键循环选窗、写入期间保留焦点并阻止重复写入", async () => {
    let finish = () => {};
    apiMock.setProviderTrayWindow.mockImplementation(() => new Promise<void>((resolve) => {
      finish = resolve;
    }));
    render(<HoverPanel />);
    fireEvent.click(rowButton("账户甲"));
    const radios = within(drawer()).getAllByRole("radio");

    expect(radios.map((radio) => radio.tabIndex)).toEqual([0, -1]);
    radios[0].focus();
    fireEvent.keyDown(radios[0], { key: "ArrowUp" });
    await waitFor(() => expect(apiMock.setProviderTrayWindow).toHaveBeenCalledWith("a", "codex:secondary_window:604800"));
    expect(radios[1].getAttribute("aria-checked")).toBe("true");
    expect(document.activeElement).toBe(radios[1]);
    fireEvent.keyDown(radios[1], { key: "ArrowDown" });
    fireEvent.click(radios[0]);
    expect(apiMock.setProviderTrayWindow).toHaveBeenCalledTimes(1);
    await act(async () => finish());
  });

  it("关抽屉即收掉选窗脉冲，迟到失败不会进入另一账户", async () => {
    let reject = (_error: Error) => {};
    apiMock.setProviderTrayWindow.mockImplementation(() => new Promise<void>((_resolve, fail) => {
      reject = fail;
    }));
    render(<HoverPanel />);
    fireEvent.click(rowButton("账户甲"));
    fireEvent.click(within(drawer()).getAllByRole("radio")[1]);
    await waitFor(() => expect(apiMock.setProviderTrayWindow).toHaveBeenCalledTimes(1));
    expect(drawer().querySelector(".qt-hover-target-pulse")).not.toBeNull();

    fireEvent.click(screen.getByLabelText("返回"));
    expect(drawer().querySelector(".qt-hover-target-pulse")).toBeNull();
    fireEvent.click(rowButton("账户乙"));
    await act(async () => reject(new Error("甲的写入失败")));
    await waitFor(() => expect(within(drawer()).getByRole("radiogroup").getAttribute("aria-busy")).not.toBe("true"));
    expect(within(drawer()).queryByRole("alert")).toBeNull();
    expect(within(drawer()).getByRole("radio", { checked: true }).textContent).toContain("5h");
  });

  it("无可计算额度的窗口可读但不能写入，方向键跳过它", async () => {
    ctx.snapshots.a.data.splice(1, 0, { plan_name: "缺少额度" });
    ctx.snapshots.a.tray_window_ids?.splice(1, 0, "tray:snapshot:empty:1");
    render(<HoverPanel />);
    fireEvent.click(rowButton("账户甲"));
    const radios = within(drawer()).getAllByRole("radio");

    expect(radios[1].textContent).toContain("缺少额度");
    expect(radios[1].getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(radios[1]);
    expect(apiMock.setProviderTrayWindow).not.toHaveBeenCalled();
    fireEvent.keyDown(radios[0], { key: "ArrowDown" });
    await waitFor(() => expect(apiMock.setProviderTrayWindow).toHaveBeenCalledWith("a", "codex:secondary_window:604800"));
  });

  it("压缩单账户仍可切换多个窗口", async () => {
    ctx.mode = "single";
    vi.stubGlobal("innerHeight", 260);
    try {
      render(<HoverPanel />);
      fireEvent.click(screen.getAllByRole("radio")[1]);
      await waitFor(() => expect(apiMock.setProviderTrayWindow).toHaveBeenCalledWith("a", "codex:secondary_window:604800"));
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
