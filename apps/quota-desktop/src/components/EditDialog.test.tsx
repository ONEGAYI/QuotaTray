// T-23 编辑对话框主度量偏好三段控件契约（spec #137 / issue #141）：
// 控件位于凭据与查询配置之后的展示相关区，三段（自动/百分比/金额），
// 值随条目 primary_metric 载入（缺省 auto）——aria-pressed 锁定选中段。
// native 分支静态渲染（CodeMirror 只在 template/script 分支挂载，
// 顶层 import 于 Node 环境安全）；useLang/api/queries/theme 按先例 mock。
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderToStaticMarkup } from "react-dom/server";
import type { ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import { zh } from "../i18n/zh";
import type { NativeMeta, ProviderEntry } from "../types";
import { EditDialog } from "./EditDialog";

vi.mock("../i18n", () => ({
  useLang: () => ({
    lang: "zh",
    t: (key: keyof typeof zh) => zh[key],
  }),
}));
vi.mock("../api", () => ({
  api: {
    validateTemplate: vi.fn(),
    validateScript: vi.fn(),
    upsertProvider: vi.fn(),
  },
  newEntryId: () => "new-id",
}));
const agMeta: NativeMeta = {
  id: "antigravity",
  name: "Antigravity",
  pricing: null,
  pricing_by_currency: {},
  custom_models: [],
  supports_plan_variant: false,
  uses_cli_credentials: true,
  uses_api_key2: false,
  console_url: "https://antigravity.google",
};

const mockNativesState = vi.hoisted(() => ({
  pending: false,
}));

vi.mock("../queries", () => ({
  useNativeMetas: () => ({ data: mockNativesState.pending ? undefined : [meta, agMeta] }),
}));
vi.mock("../theme", () => ({ useTheme: () => "light" }));
// DialogShell 经 createPortal 挂 document.body（Node 环境无 document），
// 替换为透传容器；SegmentedControl 走真实实现（aria-pressed 是被测契约）。
vi.mock("./ui", async () => {
  const actual = await vi.importActual<typeof import("./ui")>("./ui");
  return {
    ...actual,
    DialogShell: ({ children, footer }: { children: ReactNode; footer?: ReactNode }) => (
      <div>
        {children}
        {footer}
      </div>
    ),
  };
});

const meta: NativeMeta = {
  id: "deepseek",
  name: "DeepSeek",
  pricing: null,
  pricing_by_currency: {},
  custom_models: [],
  supports_plan_variant: false,
  uses_cli_credentials: false,
  uses_api_key2: false,
  console_url: null,
};

function renderDialog(initial: ProviderEntry | null): string {
  const client = new QueryClient();
  const html = renderToStaticMarkup(
    <QueryClientProvider client={client}>
      <EditDialog open initial={initial} onClose={() => {}} />
    </QueryClientProvider>,
  );
  client.clear();
  return html;
}

/** 提取某段的 aria-pressed 值（SegmentedControl 无 name，按按钮文案定位）。 */
function pressedOf(html: string, label: string): string | undefined {
  const match = html.match(new RegExp(`aria-pressed="(true|false)">(${label})<`));
  return match?.[1];
}

describe("主度量偏好三段控件（T-23）", () => {
  const base: ProviderEntry = {
    id: "p1",
    name: "账户",
    kind: { type: "native", provider: "deepseek" },
    enabled: true,
  };

  it("三段齐备（自动/百分比/金额），缺省载入 auto 段", () => {
    const html = renderDialog({ ...base });
    expect(html).toContain(zh["edit.primaryMetric"]);
    expect(html).toContain(zh["edit.primaryMetricAuto"]);
    expect(html).toContain(zh["edit.primaryMetricPercent"]);
    expect(html).toContain(zh["edit.primaryMetricAmount"]);
    expect(pressedOf(html, zh["edit.primaryMetricAuto"])).toBe("true");
    expect(pressedOf(html, zh["edit.primaryMetricPercent"])).toBe("false");
  });

  it("值随条目 primary_metric 载入：percent 偏好选中百分比段", () => {
    const html = renderDialog({ ...base, primary_metric: "percent" });
    expect(pressedOf(html, zh["edit.primaryMetricPercent"])).toBe("true");
    expect(pressedOf(html, zh["edit.primaryMetricAuto"])).toBe("false");
  });

  it("新增条目（initial=null）同样缺省 auto", () => {
    const html = renderDialog(null);
    expect(pressedOf(html, zh["edit.primaryMetricAuto"])).toBe("true");
  });
});

describe("Antigravity 配置页指引与凭据提示", () => {
  it("允许在同一 Antigravity 条目选官方 CLI，旧条目默认保留桌面查询", () => {
    const entry: ProviderEntry = {
      id: "ag1",
      name: "Antigravity",
      kind: { type: "native", provider: "antigravity" },
      enabled: true,
    };
    const existing = renderDialog(entry);
    expect(existing).toContain("额度来源");
    expect(existing).toMatch(/<option value="desktop" selected="">桌面客户端/);
    expect(existing).toContain("优先使用官方 CLI");
    const optedIn = { ...entry, prefer_antigravity_cli: true };
    expect(renderDialog(optedIn)).toMatch(/<option value="cli" selected="">优先使用官方 CLI/);
    expect(renderDialog({ ...entry, kind: { type: "native", provider: "deepseek" } }))
      .not.toContain("优先使用官方 CLI");
  });

  it("选择 Antigravity 时隐藏 API key 输入框并展示配置指引按钮", () => {
    const html = renderDialog({
      id: "ag1",
      name: "Antigravity",
      kind: { type: "native", provider: "antigravity" },
      enabled: true,
    });
    expect(html).toContain(zh["edit.antigravityCredentialHint"]);
    expect(html).toContain(zh["edit.guideButton"]);
    expect(html).not.toContain('type="password"');
  });

  it("Round 1 #14：Android 端在 natives 元数据未就绪前，桌面专属 provider 立即禁保存且不露出密码框", () => {
    const client = new QueryClient();
    mockNativesState.pending = true;
    try {
      const agHtml = renderToStaticMarkup(
        <QueryClientProvider client={client}>
          <EditDialog
            open
            mobile
            initial={{
              id: "ag1",
              name: "Antigravity",
              kind: { type: "native", provider: "antigravity" },
              enabled: true,
            }}
            onClose={() => {}}
          />
        </QueryClientProvider>,
      );
      expect(agHtml).toContain(zh["edit.mobileClientUnsupported"]);
      expect(agHtml).not.toContain('type="password"');
      expect(agHtml).toMatch(/<button[^>]*type="submit"[^>]*disabled/);

      const deepseekHtml = renderToStaticMarkup(
        <QueryClientProvider client={client}>
          <EditDialog
            open
            mobile
            initial={{
              id: "ds1",
              name: "DeepSeek",
              kind: { type: "native", provider: "deepseek" },
              enabled: true,
            }}
            onClose={() => {}}
          />
        </QueryClientProvider>,
      );
      expect(deepseekHtml).toContain(zh["edit.mobilePolicyLoading"]);
      expect(deepseekHtml).not.toContain('type="password"');
      expect(deepseekHtml).toMatch(/<button[^>]*type="submit"[^>]*disabled/);
    } finally {
      mockNativesState.pending = false;
      client.clear();
    }
  });

  it("Round 2 #17：Antigravity 在桌面端显示配置指引，在移动端隐藏桌面指引", () => {
    const agEntry: ProviderEntry = {
      id: "ag-guide",
      name: "Antigravity",
      kind: { type: "native", provider: "antigravity" },
      enabled: true,
    };
    const desktopHtml = renderDialog(agEntry);
    expect(desktopHtml).toContain(zh["edit.guideButton"]);

    const client = new QueryClient();
    const mobileHtml = renderToStaticMarkup(
      <QueryClientProvider client={client}>
        <EditDialog open mobile initial={agEntry} onClose={() => {}} />
      </QueryClientProvider>,
    );
    client.clear();
    expect(mobileHtml).toContain(zh["edit.mobileClientUnsupported"]);
    expect(mobileHtml).not.toContain(zh["edit.guideButton"]);
  });
});
