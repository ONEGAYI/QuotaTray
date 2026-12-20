// @vitest-environment jsdom
// ProviderCard 交互契约（jsdom）：模型池 Tab 切换更新展示窗口、错误配置指引入口点击打开与关闭。
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { api } from "../api";
import { useProviderQuery } from "../queries";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { zh } from "../i18n/zh";
import type { NativeMeta, ProviderEntry, QueryOutcome } from "../types";
import { HomeDeck } from "./HomeDeck";
import { ProviderCard } from "./ProviderCard";

const mockState = vi.hoisted(() => ({
  outcome: undefined as QueryOutcome | undefined,
}));

vi.mock("../i18n", () => ({
  useLang: () => ({
    lang: "zh",
    t: (key: keyof typeof zh, params?: Record<string, string | number>) =>
      Object.entries(params ?? {}).reduce(
        (text, [name, value]) => text.replaceAll(`{${name}}`, String(value)),
        zh[key] as string,
      ),
  }),
}));

vi.mock("../queries", () => ({
  useProviderQuery: vi.fn(() => ({ data: mockState.outcome, isFetching: false })),
  usePeakFlipTick: () => Date.UTC(2026, 8, 26),
}));

vi.mock("./guideDocs", () => ({
  GUIDE_DOCS: {
    zh: {
      "antigravity-setup-guide.md": "# Antigravity 配置指引\n\n启用 `--remote-debugging-port=0`",
    },
    en: {
      "antigravity-setup-guide.md": "# Antigravity Setup Guide",
    },
  },
  BUNDLE_ASSETS: {},
  GUIDE_FOR_PROVIDER: {
    aliyun_bss: "aliyun-balance-setup-guide.md",
    antigravity: "antigravity-setup-guide.md",
  },
  resolveGuideDoc: (providerId: string, lang: "zh" | "en") =>
    providerId === "antigravity"
      ? { lang, key: "antigravity-setup-guide.md" }
      : null,
  bundleImageSrc: () => null,
}));

const agMeta: NativeMeta = {
  id: "antigravity",
  name: "Antigravity",
  supports_plan_variant: false,
  uses_cli_credentials: true,
  uses_api_key2: false,
  console_url: "https://antigravity.google",
  custom_models: [],
  pricing_by_currency: {},
  pricing: null,
};

const agEntry: ProviderEntry = {
  id: "ag-test",
  name: "Antigravity",
  kind: { type: "native", provider: "antigravity" },
  enabled: true,
};

function renderCard(entry = agEntry, mobile = false) {
  const client = new QueryClient();
  const result = render(
    <QueryClientProvider client={client}>
      <ProviderCard
        entry={entry}
        mobile={mobile}
        backendPolling={!mobile}
        outcome={mobile ? undefined : mockState.outcome}
        nativeMeta={entry.kind.type === "native" ? agMeta : undefined}
        intervalMinutes={5}
        thresholdPercent={20}
        onEdit={() => {}}
      />
    </QueryClientProvider>,
  );
  return { client, ...result };
}

beforeEach(() => {
  mockState.outcome = undefined;
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("ProviderCard 交互回归", () => {
  it("桌面只在点击刷新时请求一次，并显示本地在途反馈", async () => {
    const request = vi.spyOn(api, "queryProvider").mockImplementation(() => new Promise(() => {}));
    renderCard();
    expect(useProviderQuery).toHaveBeenLastCalledWith(agEntry.id, false, 5);
    expect(request).not.toHaveBeenCalled();
    const refresh = screen.getByRole("button", { name: zh["card.refresh"] }) as HTMLButtonElement;
    refresh.focus();
    fireEvent.click(refresh);
    await waitFor(() => expect(request).toHaveBeenCalledWith(agEntry.id));
    expect(request).toHaveBeenCalledTimes(1);
    expect(await screen.findByText(zh["card.refreshing"])).toBeTruthy();
    expect(refresh.disabled).toBe(false);
    expect(refresh.getAttribute("aria-disabled")).toBe("true");
    expect(document.activeElement).toBe(refresh);
    fireEvent.click(refresh);
    expect(request).toHaveBeenCalledTimes(1);
  });

  it("Android 启用条目仍以原间隔调用前端轮询", () => {
    renderCard(agEntry, true);
    expect(useProviderQuery).toHaveBeenLastCalledWith(agEntry.id, true, 5);
  });
  it("来源随实际结果从 CLI 切换到桌面，失败时不显示上次来源", () => {
    const entry = { ...agEntry, prefer_antigravity_cli: true };
    const outcome = (source: "cli" | "desktop"): QueryOutcome => ({
      ok: true,
      at: Date.UTC(2026, 8, 26, 12, 0, 0),
      error: null,
      data: [{
        used: 20,
        unit: "%",
        extra: { antigravity_source: source, antigravity_cli_path: "C:\\Apps\\agy.exe" },
      }],
    });
    mockState.outcome = outcome("cli");
    const { client, rerender } = renderCard(entry);
    const renderUpdated = () => rerender(
      <QueryClientProvider client={client}>
        <ProviderCard entry={entry} outcome={mockState.outcome} nativeMeta={agMeta} intervalMinutes={5} thresholdPercent={20} onEdit={() => {}} />
      </QueryClientProvider>,
    );
    try {
      expect(screen.getByLabelText("本次额度查询来自于 CLI（C:\\Apps\\agy.exe）")).toBeTruthy();
      mockState.outcome = outcome("desktop");
      renderUpdated();
      expect(screen.queryByLabelText("本次额度查询来自于 CLI（C:\\Apps\\agy.exe）")).toBeNull();
      expect(screen.getByLabelText("本次额度查询来自于桌面客户端")).toBeTruthy();
      mockState.outcome = {
        ok: false,
        at: Date.UTC(2026, 8, 26, 12, 1, 0),
        data: null,
        error: { kind: "deterministic", message: "unavailable" },
      };
      renderUpdated();
      expect(screen.queryByLabelText("本次额度查询来自于桌面客户端")).toBeNull();
    } finally {
      client.clear();
    }
  });

  it("点击模型池 Tab 切换展示对应池子的百分比与窗口标签", () => {
    mockState.outcome = {
      ok: true,
      at: Date.UTC(2026, 8, 26, 12, 0, 0),
      error: null,
      data: [
        {
          used: 20,
          remaining: 80,
          unit: "%",
          plan_name: "Antigravity（Gemini · 5h）",
          extra: {
            pool_id: "gemini",
            pool_name: "Gemini",
            window: "5h",
          },
        },
        {
          used: 60,
          remaining: 40,
          unit: "%",
          plan_name: "Antigravity（Claude / GPT · week）",
          extra: {
            pool_id: "claude",
            pool_name: "Claude / GPT",
            window: "weekly",
          },
        },
      ],
    };

    const { client } = renderCard();
    try {
      const geminiTab = screen.getByRole("button", { name: "Gemini" });
      const claudeTab = screen.getByRole("button", { name: "Claude / GPT" });
      expect(geminiTab.getAttribute("aria-pressed")).toBe("true");
      expect(claudeTab.getAttribute("aria-pressed")).toBe("false");
      expect(screen.getByText("80%")).toBeTruthy();
      expect(screen.getByText("剩余 5h")).toBeTruthy();

      fireEvent.click(claudeTab);
      expect(claudeTab.getAttribute("aria-pressed")).toBe("true");
      expect(geminiTab.getAttribute("aria-pressed")).toBe("false");
      expect(screen.getByText("40%")).toBeTruthy();
      expect(screen.getByText("剩余 周限")).toBeTruthy();
    } finally {
      client.clear();
    }
  });

  it("脚本 extra 同名元数据不会生成 Antigravity 的池标签页", () => {
    mockState.outcome = {
      ok: true,
      at: Date.UTC(2026, 8, 26, 12, 0, 0),
      error: null,
      data: ["ScriptPoolA", "ScriptPoolB"].map((pool, n) => ({
        used: 20 + n * 10,
        unit: "%",
        plan_name: `脚本窗口 ${n + 1}`,
        extra: { pool_id: pool, pool_name: pool, window: "weekly" },
      })),
    };
    const { client } = renderCard({
      ...agEntry,
      kind: { type: "script", code: "fixture" },
    });
    try {
      expect(screen.getByText("80%")).toBeTruthy();
      expect(screen.queryByRole("button", { name: "ScriptPoolA" })).toBeNull();
      expect(screen.queryByRole("button", { name: "ScriptPoolB" })).toBeNull();
    } finally {
      client.clear();
    }
  });

  it("更多操作可关闭，删除需要二次确认，取消不发请求", () => {
    const remove = vi.spyOn(api, "removeProvider").mockResolvedValue(undefined);
    renderCard();
    const more = screen.getByRole("button", { name: zh["card.more"] });
    fireEvent.click(more);
    fireEvent.mouseDown(more);
    fireEvent.click(more);
    expect(more.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(more);
    fireEvent.click(screen.getByRole("button", { name: zh["card.remove"] }));
    fireEvent.click(within(screen.getByRole("dialog")).getByText(zh["common.cancel"]));
    expect(remove).not.toHaveBeenCalled();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("点击配置指引按钮可打开指引弹窗并点击关闭", async () => {
    mockState.outcome = {
      ok: false,
      at: Date.UTC(2026, 8, 26, 12, 0, 0),
      data: [],
      error: { kind: "deterministic", message: "missing port" },
    };

    const { client } = renderCard();
    try {
      expect(screen.queryByRole("dialog")).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: zh["card.viewSetupGuide"] }));
      const dialog = await screen.findByRole("dialog");
      expect(await within(dialog).findByRole("heading", { name: "Antigravity 配置指引" })).toBeTruthy();

      const closeBtns = within(dialog).getAllByRole("button", { name: zh["common.close"] });
      fireEvent.click(closeBtns[closeBtns.length - 1]);
      expect(screen.queryByRole("dialog")).toBeNull();
    } finally {
      client.clear();
    }
  });
});

describe("账户总览与聚焦", () => {
  const entry: ProviderEntry = { ...agEntry, id: "local", name: "自定义", kind: { type: "script", code: "" } };
  const other = { ...entry, name: "副账户", id: "other" };
  const paused = { ...entry, id: "off", name: "已暂停", enabled: false };
  const three = ["5h", "weekly", "monthly"].map((plan_name, n) =>
    ({ plan_name, used: [25, 56, 91][n], unit: "%" }));
  function home(rows = [entry], data = three, onUsage = vi.fn()) {
    const client = new QueryClient();
    const result = render(<QueryClientProvider client={client}>
      <HomeDeck entries={rows} onUsage={onUsage}>
        <div className="qt-provider-list">
          {rows.map(row => <ProviderCard key={row.id} entry={row} intervalMinutes={5} thresholdPercent={20}
            outcome={{ ok: true, data: row === entry ? data : three.slice(0, 2), error: null, at: 123 }}
            onEdit={() => {}} />)}
        </div>
      </HomeDeck>
    </QueryClientProvider>);
    return result;
  }

  afterEach(() => localStorage.clear());

  it("自选左右窗口、取消与跨采样持久化；不同账户互不影响", () => {
    const { unmount } = home();
    expect(screen.queryByText("9%")).toBeNull();
    const open = () => fireEvent.click(screen.getByRole("button", { name: "首页显示窗口" }));
    open();
    fireEvent.click(within(screen.getByRole("dialog")).getByText("9%"));
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    expect(screen.queryByText("9%")).toBeNull();
    open();
    fireEvent.click(within(screen.getByRole("dialog")).getByText("9%"));
    fireEvent.click(screen.getByRole("button", { name: "交换左右顺序" }));
    fireEvent.click(screen.getByRole("button", { name: "应用到首页" }));
    unmount();
    const { container } = home([entry, other], [...three].reverse());
    const cards = [...container.querySelectorAll("article")];
    expect(cards.map(card => [...card.querySelectorAll('[role="meter"]')].map(el => el.getAttribute("aria-valuenow"))))
      .toEqual([["44", "9"], ["75", "44"]]);
  });

  it("查看走势传递聚焦窗口的历史键与度量", () => {
    const go = vi.fn();
    home([entry], three, go);
    fireEvent.click(screen.getByText("44%"));
    fireEvent.click(screen.getByRole("button", {name:"查看走势"}));
    expect(go).toHaveBeenCalledWith(entry.id,{windowKey:"weekly",metric:"percent"});
  });

  it("Android 系统返回只退出聚焦，回到同一账户总览", async () => {
    document.body.classList.add("qt-mobile-runtime");
    const before = history.state;
    try {
      home();
      fireEvent.click(screen.getByText("75%"));
      expect(history.state?.qtHomeFocus).toBeTruthy();
      history.back();
      await waitFor(() => expect(screen.queryByRole("button",{name:"返回总览"})).toBeNull());
      expect(screen.getByText("75%")).toBeTruthy();
      expect(history.state).toEqual(before);
    } finally {
      document.body.classList.remove("qt-mobile-runtime");
    }
  });

  it("同一条 SVG 在总览与聚焦间往返；聚焦可选未置顶窗口", () => {
    const { container } = home();
    const path = container.querySelector("[data-home-ink]");
    expect(path?.getAttribute("d")).toBe("M0 50 H75");
    expect(path?.hasAttribute("stroke-dasharray")).toBe(false);
    fireEvent.click(screen.getByText("75%"));
    expect(container.querySelector('[data-shape="ring"] [data-home-ink]')).toBe(path);
    expect(path?.getAttribute("d")).toMatch(/^M50 9.5 A40.5 40.5 0 1 1/);
    expect(screen.getByText("9%")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "返回总览" }));
    expect(container.querySelector('[data-shape="bar"] [data-home-ink]')).toBe(path);
    expect(screen.queryByText("9%")).toBeNull();
  });

  it("未展示的低额窗口也触发需关注；过滤不影响批量刷新范围，停用条目不查", async () => {
    const request = vi.spyOn(api, "queryProvider").mockImplementation(() => new Promise(() => {}));
    home([entry, other, paused]);
    fireEvent.click(screen.getByRole("button", { name: /需关注.*1/ }));
    expect(screen.queryByRole("heading", { name: other.name })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "刷新全部账户" }));
    await waitFor(() => expect(request.mock.calls).toEqual([[entry.id], [other.id]]));
  });
});
