import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { en } from "../i18n/en";
import { zh } from "../i18n/zh";
import type { NativeMeta, ProviderEntry, SnapshotEntry } from "../types";
import { ProviderCard } from "./ProviderCard";

// 渲染语言可切换（zh/en 成对断言用）：vi.hoisted 先于模块求值初始化
const mockLang = vi.hoisted(() => ({ current: "zh" as "zh" | "en" }));
vi.mock("../i18n", () => ({
  useLang: () => ({
    lang: mockLang.current,
    t: (key: keyof typeof zh, params?: Record<string, string | number>) =>
      Object.entries(params ?? {}).reduce(
        (text, [name, value]) => text.replaceAll(`{${name}}`, String(value)),
        (mockLang.current === "zh" ? zh : en)[key] as string,
      ),
  }),
}));
const mockProviderOutcome = vi.hoisted(() => ({ current: undefined as import("../types").QueryOutcome | undefined }));
vi.mock("../queries", () => ({
  useProviderQuery: () => ({ data: mockProviderOutcome.current, isFetching: false }),
  usePeakFlipTick: () => Date.UTC(2026, 8, 10),
}));

const meta: NativeMeta = {
  id: "deepseek", name: "DeepSeek", supports_plan_variant: false,
  uses_cli_credentials: false, uses_api_key2: false, console_url: null,
  custom_models: [], pricing_by_currency: {},
  pricing: {
    currency: "CNY", timezone_offset_minutes: 480, windows: [], default_model: "current",
    models: [
      { id: "current", display: "当前模型", plan: "pay_as_you_go", status: "active", windows: null, peak: { output: 2 }, off_peak: { output: 2 } },
      { id: "old", display: "旧模型", plan: "pay_as_you_go", status: "retired", windows: null, peak: { output: 77 }, off_peak: { output: 77 } },
    ],
  },
};

function render(model: string, suppliedMeta = meta) {
  const client = new QueryClient();
  const entry: ProviderEntry = { id: "test", name: "账户", kind: { type: "native", provider: suppliedMeta.id }, enabled: true, pricing: { model } };
  const html = renderToStaticMarkup(
    <QueryClientProvider client={client}>
      <ProviderCard entry={entry} outcome={mockProviderOutcome.current} nativeMeta={suppliedMeta} intervalMinutes={5} thresholdPercent={10} onEdit={() => {}} />
    </QueryClientProvider>,
  );
  client.clear();
  return html;
}

/** 主数值区与高亮方向（T-22 剩余口径）：经启动快照注入数据渲染，
 *  与主页真实链路同构（deriveProviderCardState 的 snapshot 分支）。
 *  primaryMetric 模拟条目级主度量偏好（T-24，缺省 = auto）。 */
function renderWithSnapshot(
  data: SnapshotEntry["data"],
  thresholdPercent: number,
  primaryMetric?: ProviderEntry["primary_metric"],
  suppliedMeta: NativeMeta = meta,
  preferAntigravityCli = false,
): string {
  const client = new QueryClient();
  const entry: ProviderEntry = {
    id: "test", name: "账户", kind: { type: "native", provider: suppliedMeta.id }, enabled: true,
    primary_metric: primaryMetric,
    prefer_antigravity_cli: preferAntigravityCli,
  };
  const html = renderToStaticMarkup(
    <QueryClientProvider client={client}>
      <ProviderCard
        entry={entry}
        outcome={mockProviderOutcome.current}
        nativeMeta={suppliedMeta}
        intervalMinutes={5}
        thresholdPercent={thresholdPercent}
        snapshot={{ data, at: Date.UTC(2026, 8, 26, 12, 0, 0) }}
        onEdit={() => {}}
      />
    </QueryClientProvider>,
  );
  client.clear();
  return html;
}

it.each(["amount", "auto"] as const)("手机脚本多窗口沿用主度量 %s 和各自阈值", (metric) => {
  const client = new QueryClient();
  const html = renderToStaticMarkup(
    <QueryClientProvider client={client}>
      <ProviderCard mobile intervalMinutes={5} thresholdPercent={20} onEdit={() => {}}
        entry={{ id: "custom", name: "用量", kind: { type: "script", code: "" }, enabled: true, primary_metric: metric }}
        snapshot={{ at: 123, data: [
          { plan_name: "five_hour", used: 7, remaining: 3, total: 10, unit: "credits" },
          { plan_name: "week", used: 85, unit: "%", reset_at: 1800000000000 },
        ] }} />
    </QueryClientProvider>,
  );
  client.clear();
  expect(html).toContain("5 小时额度");
  expect(html).toContain("每周额度");
  expect(html).toContain(metric === "amount" ? "3 credits" : "30%");
  expect(html).toContain('aria-valuenow="30"');
  expect(html).toContain('aria-valuenow="15"');
  expect(html).toMatch(/class="is-alert">15%/);
  expect(html).toContain(new Date(1800000000000).toISOString());
});

describe("主窗定价的实际渲染", () => {
  it("桌面卡片从共享结果显示实际额度，不依赖轮询缓存", () => {
    const client = new QueryClient();
    const html = renderToStaticMarkup(
      <QueryClientProvider client={client}>
        <ProviderCard entry={{ id: "p", name: "共享账户", enabled: true, kind: { type: "native", provider: "deepseek" } }}
          intervalMinutes={5} thresholdPercent={20} onEdit={() => {}}
          outcome={{ ok: true, data: [{ remaining: 37.25, unit: "CNY" }], error: null, at: 1 }} backendFetching />
      </QueryClientProvider>,
    );
    client.clear();
    expect(html).toContain("37.25");
    expect(html).toContain(zh["card.refreshing"]);
  });
  it("后端只恢复了磁盘数据时仍标为启动快照，不冒充成功首查", () => {
    mockProviderOutcome.current = { ok: true, data: [{ remaining: 18 }], at: 1, error: null, from_snapshot: true };
    try {
      expect(render("current")).toContain(zh["card.snapshot"]);
    } finally {
      mockProviderOutcome.current = undefined;
    }
  });
  it("可展开查看官方来源和真实核验日期", () => {
    const withSource: NativeMeta = {
      ...meta, pricing: { ...meta.pricing!, models: meta.pricing!.models.map((m) => ({ ...m, source_urls: ["https://example.com/pricing"], verified_at: "2026-09-09" })) },
    };
    const html = render("current", withSource);
    expect(html).toContain("官方模型资料");
    expect(html).toContain("https://example.com/pricing");
    expect(html).toContain("2026-09-09");
    expect(html).toMatch(/<button[^>]*type="button"[^>]*>https:\/\/example\.com\/pricing<\/button>/);
  });
  it("没有核验日期时明确显示未知", () => {
    expect(render("current")).toContain("核验时间未知");
  });
  it("下架模型保留原价并常显下架状态", () => {
    const html = render("old");
    expect(html).toContain("已下架");
    expect(html).toContain("77");
  });
  it("缺失模型明确显示价格未知", () => {
    expect(render("missing-A")).toContain("价格未知");
  });
});

describe("主数值区与高亮方向（T-22 剩余口径）", () => {
  it("百分比主数值翻转为剩余：label「剩余额度」，值 58%（used 42）", () => {
    const html = renderWithSnapshot([{ used: 42, unit: "%" }], 20);
    expect(html).toContain("剩余额度");
    expect(html).toContain("58%");
    // 已用措辞不得残留于主数值区
    expect(html).not.toContain("已用");
  });

  it("多窗口 label 带剩余短标签：「剩余 5h」/「剩余 周限」", () => {
    const html = renderWithSnapshot(
      [
        { used: 42, unit: "%", plan_name: "GLM Coding Plan（5h）" },
        { used: 80, unit: "%", plan_name: "GLM Coding Plan（week）" },
      ],
      20,
    );
    expect(html).toContain("剩余 5h");
    expect(html).toContain("剩余 周限");
    expect(html).toContain("58%");
    expect(html).toContain("20%");
  });

  it("金额分支保留「可用余额」label（值本就是 remaining，无方向可翻）", () => {
    const html = renderWithSnapshot([{ remaining: 62.97, unit: "CNY" }], 20);
    expect(html).toContain("可用余额");
    expect(html).toContain("62.97");
  });

  it("红色高亮方向翻转：剩余 ≤ 阈值触发（与后端 breach 同时机）", () => {
    // used 42 → 剩余 58：阈值 60 触发、50 不触发、58 恰等触发、57 不触发
    expect(renderWithSnapshot([{ used: 42, unit: "%" }], 60)).toContain("has-balance-alert");
    expect(renderWithSnapshot([{ used: 42, unit: "%" }], 50)).not.toContain("has-balance-alert");
    expect(renderWithSnapshot([{ used: 42, unit: "%" }], 58)).toContain("is-alert");
    expect(renderWithSnapshot([{ used: 42, unit: "%" }], 57)).not.toContain("is-alert");
  });

  it("多窗口任一窗口剩余达标即高亮；百分比数据缺失不触发", () => {
    // 5h 剩余 58 不达标、week 剩余 20 ≤ 30 → 卡片高亮
    expect(
      renderWithSnapshot(
        [
          { used: 42, unit: "%", plan_name: "GLM Coding Plan（5h）" },
          { used: 80, unit: "%", plan_name: "GLM Coding Plan（week）" },
        ],
        30,
      ),
    ).toContain("has-balance-alert");
    // 金额窗口算不出剩余百分比：即使余额很低也不走高亮路径（与后端 breach 仅 % 口径一致）
    expect(renderWithSnapshot([{ remaining: 1.5, unit: "CNY" }], 20)).not.toContain("has-balance-alert");
  });
});

describe("主数值区主度量偏好分档（T-24）", () => {
  it("amount 档主数值优先金额：label「可用余额」，即使可算百分比", () => {
    // used/total 可换算 85% + remaining 有值 → auto 显示百分比、amount 显示金额
    const html = renderWithSnapshot(
      [{ used: 30, total: 200, remaining: 62.97, unit: "CNY" }],
      20,
      "amount",
    );
    expect(html).toContain("可用余额");
    expect(html).toContain("62.97");
    expect(html).not.toContain("剩余额度");
  });

  it("amount 档混合窗口逐窗口回退：金额窗口用金额、纯百分比窗口回退百分比", () => {
    const html = renderWithSnapshot(
      [
        { used: 30, total: 200, remaining: 62.97, unit: "CNY", plan_name: "GLM Coding Plan（MCP）" },
        { used: 42, unit: "%", plan_name: "GLM Coding Plan（5h）" },
      ],
      20,
      "amount",
    );
    // MCP 窗口有金额 → 金额值（多窗口金额档 label 带窗口名）
    expect(html).toContain("62.97");
    // 5h 窗口无 remaining → 静默回退百分比「剩余 5h」族
    expect(html).toContain("剩余 5h");
    expect(html).toContain("58%");
  });

  it("percent/auto 档维持推断基线：可算百分比优先（不回归）", () => {
    const both = [{ used: 30, total: 200, remaining: 62.97, unit: "CNY" }];
    expect(renderWithSnapshot(both, 20)).toContain("剩余额度");
    expect(renderWithSnapshot(both, 20, "auto")).toContain("85%");
    expect(renderWithSnapshot(both, 20, "percent")).toContain("85%");
  });
});

describe("主数值区英文措辞（PR #146 review：与 Rust i18n.rs 的 Left 成对）", () => {
  afterEach(() => {
    mockLang.current = "zh";
  });

  it("en 百分比 label 为 Left（单窗口），不残留 Remaining", () => {
    mockLang.current = "en";
    const html = renderWithSnapshot([{ used: 42, unit: "%" }], 20);
    expect(html).toContain("Left");
    expect(html).not.toContain("Remaining");
    expect(html).toContain("58%");
  });

  it("en 多窗口 label 带剩余短标注：Left 5h / Left weekly（与 zh 剩余 5h 成对）", () => {
    mockLang.current = "en";
    const html = renderWithSnapshot(
      [
        { used: 42, unit: "%", plan_name: "GLM Coding Plan（5h）" },
        { used: 80, unit: "%", plan_name: "GLM Coding Plan（week）" },
      ],
      20,
    );
    expect(html).toContain("Left 5h");
    expect(html).toContain("Left weekly");
    expect(html).not.toContain("Remaining");
  });
});

describe("Antigravity 多模型池 Tab 与主页报错配置指引入口", () => {
  afterEach(() => {
    mockProviderOutcome.current = undefined;
    mockLang.current = "zh";
  });

  it("根据实际查询来源显示 CLI 或桌面，不把 CLI 优先配置误当作结果来源", () => {
    const agMeta: NativeMeta = {
      ...meta, id: "antigravity", name: "Antigravity", uses_cli_credentials: true, pricing: null,
    };
    const sourceData = (source: string) => [
      { used: 20, unit: "%", extra: { antigravity_source: source, antigravity_cli_path: "C:\\Apps\\agy.exe" } },
    ];
    const cli = renderWithSnapshot(sourceData("cli"), 20, undefined, agMeta);
    expect(cli).toContain('data-antigravity-source="cli"');
    expect(cli).toContain('data-tooltip="上次额度查询来自于 CLI（C:\\Apps\\agy.exe）"');
    expect(cli).toContain("通过官方 CLI 查询");
    expect(cli).not.toContain("直连本机客户端");
    const desktop = renderWithSnapshot(sourceData("desktop"), 20, undefined, agMeta, true);
    expect(desktop).toContain('data-antigravity-source="desktop"');
    expect(desktop).toContain('data-tooltip="上次额度查询来自于桌面客户端"');
    expect(desktop).toContain("直连本机客户端");
    expect(desktop).not.toContain('data-antigravity-source="cli"');
    expect(renderWithSnapshot([
      { used: 20, unit: "%", extra: { antigravity_source: "cli" } },
    ], 20, undefined, agMeta)).toContain('data-tooltip="上次额度查询来自于 CLI"');
    expect(renderWithSnapshot([
      { used: 20, unit: "%", extra: { antigravity_source: "cli", antigravity_cli_path: "C:\\Apps\\agy.exe" } },
      { used: 40, unit: "%", extra: { antigravity_source: "cli", antigravity_cli_path: "D:\\Other\\agy.exe" } },
    ], 20, undefined, agMeta)).toContain('data-tooltip="上次额度查询来自于 CLI"');
    expect(renderWithSnapshot(sourceData("unknown"), 20, undefined, agMeta))
      .not.toContain("data-antigravity-source=");
    expect(renderWithSnapshot([
      { used: 20, unit: "%", extra: { antigravity_source: "cli" } },
      { used: 40, unit: "%", extra: { antigravity_source: "desktop" } },
    ], 20, undefined, agMeta)).not.toContain("data-antigravity-source=");
    expect(renderWithSnapshot(sourceData("cli"), 20, undefined, meta))
      .not.toContain("data-antigravity-source=");
    mockLang.current = "en";
    expect(renderWithSnapshot(sourceData("desktop"), 20, undefined, agMeta))
      .toContain("Last quota fetched from the desktop client");
  });

  it("多模型池数据渲染卡片内紧凑分段切换 Tab 并展示首池窗口", () => {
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
    const client = new QueryClient();
    const entry: ProviderEntry = {
      id: "ag1",
      name: "Antigravity",
      kind: { type: "native", provider: "antigravity" },
      enabled: true,
    };
    const html = renderToStaticMarkup(
      <QueryClientProvider client={client}>
        <ProviderCard
          entry={entry}
          nativeMeta={agMeta}
          intervalMinutes={5}
          thresholdPercent={20}
          snapshot={{
            at: Date.UTC(2026, 10, 29, 12, 0, 0),
            data: [
              {
                plan_name: "Antigravity（Gemini · 5h）",
                used: 15,
                unit: "%",
                extra: { pool_id: "gemini", pool_name: "Gemini", window: "5h" },
              },
              {
                plan_name: "Antigravity（Gemini · week）",
                used: 38,
                unit: "%",
                extra: { pool_id: "gemini", pool_name: "Gemini", window: "weekly" },
              },
              {
                plan_name: "Antigravity（Claude / GPT · 5h）",
                used: 60,
                unit: "%",
                extra: { pool_id: "claude", pool_name: "Claude / GPT", window: "5h" },
              },
            ],
          }}
          onEdit={() => {}}
        />
      </QueryClientProvider>,
    );
    client.clear();
    expect(html).toContain("qt-provider-pool-tabs");
    expect(html).toContain(">Gemini<");
    expect(html).toContain(">Claude / GPT<");
    expect(html).toContain("剩余 5h");
    expect(html).toContain("剩余 周限");
    expect(html).toContain("85%");
    expect(html).toContain("62%");
  });

  it("登记过指引的平台报错时渲染配置方法按钮，无指引平台不渲染", () => {
    mockProviderOutcome.current = {
      ok: false,
      data: null,
      error: { kind: "deterministic", message: "未检测到调试端口 --remote-debugging-port=0" },
      at: Date.UTC(2026, 10, 29, 12, 0, 0),
    };
    const agHtml = render("current", {
      ...meta,
      id: "antigravity",
      name: "Antigravity",
      uses_cli_credentials: true,
      pricing: null,
    });
    expect(agHtml).toContain(zh["card.setupGuideShort"]);
    expect(agHtml).toContain(zh["card.viewSetupGuide"]);

    const aliyunHtml = render("current", { ...meta, id: "aliyun_bss", name: "阿里云", pricing: null });
    expect(aliyunHtml).toContain(zh["card.viewSetupGuide"]);

    const deepseekHtml = render("current", { ...meta, id: "deepseek", pricing: null });
    expect(deepseekHtml).not.toContain(zh["card.viewSetupGuide"]);
  });

  it("Round 1 #12：分池卡片内只有单个窗口时仍保留窗口标签，不退化为无窗口标签的「剩余额度」", () => {
    const agMeta: NativeMeta = {
      ...meta,
      id: "antigravity",
      name: "Antigravity",
      uses_cli_credentials: true,
      pricing: null,
    };
    const singlePoolHtml = renderWithSnapshot(
      [
        {
          used: 30,
          remaining: 70,
          unit: "%",
          plan_name: "Antigravity（Claude / GPT · week）",
          extra: {
            pool_id: "claude",
            pool_name: "Claude / GPT",
            window: "weekly",
          },
        },
      ],
      20,
      undefined,
      agMeta,
    );
    expect(singlePoolHtml).toContain("剩余 Claude / GPT · 周限");
    expect(singlePoolHtml).not.toContain("剩余额度");

    const multiPoolSingleWinHtml = renderWithSnapshot(
      [
        {
          used: 30,
          remaining: 70,
          unit: "%",
          plan_name: "Antigravity（Claude / GPT · week）",
          extra: {
            pool_id: "claude",
            pool_name: "Claude / GPT",
            window: "weekly",
          },
        },
        {
          used: 15,
          remaining: 85,
          unit: "%",
          plan_name: "Antigravity（Gemini · 5h）",
          extra: {
            pool_id: "gemini",
            pool_name: "Gemini",
            window: "5h",
          },
        },
      ],
      20,
      undefined,
      agMeta,
    );
    expect(multiPoolSingleWinHtml).toContain("剩余 周限");
    expect(multiPoolSingleWinHtml).not.toContain("剩余额度");
  });

  it("Round 1 #15：超过 5 个模型池时降级为下拉选择器避免横排分段拥挤溢出", () => {
    const agMeta: NativeMeta = {
      ...meta,
      id: "antigravity",
      name: "Antigravity",
      uses_cli_credentials: true,
      pricing: null,
    };
    const sixPools = Array.from({ length: 6 }, (_, i) => ({
      used: 10 + i,
      remaining: 90 - i,
      unit: "%",
      plan_name: `Antigravity（Pool ${i + 1} · 5h）`,
      extra: {
        pool_id: `pool-${i + 1}`,
        pool_name: `Pool ${i + 1}`,
        window: "5h",
      },
    }));
    const html = renderWithSnapshot(sixPools, 20, undefined, agMeta);
    expect(html).toContain("qt-provider-pool-select");
    expect(html).not.toContain("qt-provider-pool-tabs");
  });

  it("Round 2：Antigravity 隐藏代理开关；移动端隐藏桌面报错指引；畸形前缀维持剩余额度标签", () => {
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
      id: "ag-card-test",
      name: "AGY",
      kind: { type: "native", provider: "antigravity" },
      enabled: true,
    };
    const normalEntry: ProviderEntry = {
      id: "ds-card-test",
      name: "DeepSeek",
      kind: { type: "native", provider: "deepseek" },
      enabled: true,
    };
    mockProviderOutcome.current = {
      ok: false,
      data: null,
      error: { kind: "deterministic", message: "未检测到调试端口" },
      at: Date.UTC(2026, 10, 29, 12, 0, 0),
    };
    const client = new QueryClient();
    try {
      const agMobileHtml = renderToStaticMarkup(
        <QueryClientProvider client={client}>
          <ProviderCard
            entry={agEntry}
            nativeMeta={agMeta}
            intervalMinutes={5}
            thresholdPercent={20}
            mobile
            onEdit={() => {}}
          />
        </QueryClientProvider>,
      );
      expect(agMobileHtml).not.toContain(zh["card.proxyOff"]);
      expect(agMobileHtml).not.toContain(zh["card.proxyOn"]);
      expect(agMobileHtml).not.toContain(zh["card.setupGuideShort"]);
      expect(agMobileHtml).not.toContain(zh["card.viewSetupGuide"]);

      const agDesktopHtml = renderToStaticMarkup(
        <QueryClientProvider client={client}>
          <ProviderCard
            entry={agEntry}
            outcome={mockProviderOutcome.current}
            nativeMeta={agMeta}
            intervalMinutes={5}
            thresholdPercent={20}
            onEdit={() => {}}
          />
        </QueryClientProvider>,
      );
      expect(agDesktopHtml).not.toContain(zh["card.proxyOff"]);
      expect(agDesktopHtml).toContain(zh["card.setupGuideShort"]);
      expect(agDesktopHtml).toContain(zh["card.viewSetupGuide"]);

      const deepseekHtml = renderToStaticMarkup(
        <QueryClientProvider client={client}>
          <ProviderCard
            entry={normalEntry}
            nativeMeta={meta}
            intervalMinutes={5}
            thresholdPercent={20}
            onEdit={() => {}}
          />
        </QueryClientProvider>,
      );
      expect(deepseekHtml).toContain(zh["card.proxyOff"]);
    } finally {
      mockProviderOutcome.current = undefined;
      client.clear();
    }

    const bogusHtml = renderWithSnapshot(
      [
        {
          plan_name: "Antigravity（半截",
          used: 30,
          unit: "%",
          extra: { pool_id: "x" },
        },
      ],
      20,
    );
    expect(bogusHtml).toContain("剩余额度");
  });

  it("Round 3 #15：移动端长短池名混合与多窗口在可折行容器内完整渲染", () => {
    const client = new QueryClient();
    const agEntry: ProviderEntry = {
      id: "ag-long-pool",
      name: "Antigravity",
      kind: { type: "native", provider: "antigravity" },
      enabled: true,
    };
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
    const html = renderToStaticMarkup(
      <QueryClientProvider client={client}>
        <ProviderCard
          entry={agEntry}
          nativeMeta={agMeta}
          intervalMinutes={5}
          thresholdPercent={20}
          mobile
          snapshot={{
            at: Date.UTC(2026, 10, 29, 12, 0, 0),
            data: [
              {
                plan_name: "Antigravity（Enterprise_Ultra_Long_Workspace_Quota_Pool_Alpha · 5h）",
                used: 20,
                unit: "%",
                extra: {
                  pool_id: "ent-alpha",
                  pool_name: "Enterprise_Ultra_Long_Workspace_Quota_Pool_Alpha",
                  window: "5h",
                },
              },
              {
                plan_name: "Antigravity（Enterprise_Ultra_Long_Workspace_Quota_Pool_Alpha · week）",
                used: 35,
                unit: "%",
                extra: {
                  pool_id: "ent-alpha",
                  pool_name: "Enterprise_Ultra_Long_Workspace_Quota_Pool_Alpha",
                  window: "weekly",
                },
              },
              {
                plan_name: "Antigravity（A · 5h）",
                used: 10,
                unit: "%",
                extra: { pool_id: "a", pool_name: "A", window: "5h" },
              },
            ],
          }}
          onEdit={() => {}}
        />
      </QueryClientProvider>,
    );
    client.clear();
    expect(html).toContain("qt-provider-balance-col");
    expect(html).toContain("qt-provider-pool-tabs");
    expect(html).toContain("qt-provider-balance is-multi");
    expect(html).toContain("Enterprise_Ultra_Long_Workspace_Quota_Pool_Alpha");
    expect(html).toContain(">A<");
  });

  it("Round 4 #15：单池单窗带超长无空格池名在桌面端与移动端均渲染入受约束单窗列内", () => {
    const agEntry: ProviderEntry = {
      id: "ag-single-long-pool",
      name: "Antigravity",
      kind: { type: "native", provider: "antigravity" },
      enabled: true,
    };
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
    const longPoolName = "EnterpriseUltraLongWorkspacePoolWithoutAnySpaces2026";
    const snap = {
      at: Date.UTC(2026, 10, 29, 12, 0, 0),
      data: [
        {
          plan_name: `Antigravity（${longPoolName} · 5h）`,
          used: 20,
          unit: "%",
          extra: {
            pool_id: "ent-single-long",
            pool_name: longPoolName,
            window: "5h",
          },
        },
      ],
    };
    for (const mobile of [false, true]) {
      const client = new QueryClient();
      const html = renderToStaticMarkup(
        <QueryClientProvider client={client}>
          <ProviderCard
            entry={agEntry}
            nativeMeta={agMeta}
            intervalMinutes={5}
            thresholdPercent={20}
            mobile={mobile}
            snapshot={snap}
            onEdit={() => {}}
          />
        </QueryClientProvider>,
      );
      client.clear();
      expect(html).not.toContain("qt-provider-pool-tabs");
      expect(html).toContain("class=\"qt-provider-balance \"");
      expect(html).not.toContain("qt-provider-balance is-multi");
      expect(html).toContain(longPoolName);
    }
  });
});
