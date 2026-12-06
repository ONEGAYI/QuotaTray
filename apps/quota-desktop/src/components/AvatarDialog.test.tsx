// 懒加载正文仅在弹窗打开时渲染头像预览与选择器。
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { zh } from "../i18n/zh";
import { AvatarDialog } from "./AvatarDialog";

vi.mock("../i18n", () => ({
  useLang: () => ({ lang: "zh", t: (key: keyof typeof zh) => zh[key] }),
}));
vi.mock("../api", () => ({
  api: { setProviderAvatar: vi.fn(), prepareProviderAvatar: vi.fn() },
}));

function render(open: boolean) {
  const qc = new QueryClient();
  return renderToStaticMarkup(
    <QueryClientProvider client={qc}>
      <AvatarDialog
        open={open}
        busy={false}
        setBusy={() => {}}
        entryId="p1"
        entryName="测试条目"
        nativeId="deepseek"
        currentAvatar={undefined}
        onClose={() => {}}
      />
    </QueryClientProvider>,
  );
}

describe("AvatarDialog 关闭态", () => {
  it("open=false 时一个节点都不渲染", () => {
    expect(render(false)).toBe("");
  });

  it("open=true 时渲染弹窗内容", () => {
    const html = render(true);
    expect(html).toContain("qt-avatar-preview");
    expect(html).toContain("qt-avatar-grid");
  });

  it("关闭态不泄漏条目名与内置图标网格", () => {
    const html = render(false);
    expect(html).not.toContain("测试条目");
    expect(html).not.toContain("qt-avatar-grid");
  });
});
