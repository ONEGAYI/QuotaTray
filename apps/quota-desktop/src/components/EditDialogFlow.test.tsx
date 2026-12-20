// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { zh } from "../i18n/zh";
import { api } from "../api";
import { EditDialog } from "./EditDialog";

vi.mock("../i18n", () => ({
  useLang: () => ({ lang: "zh", t: (key: keyof typeof zh) => zh[key] }),
}));
vi.mock("../api", () => ({
  api: { validateTemplate: vi.fn(), validateScript: vi.fn(), testScript: vi.fn(), upsertProvider: vi.fn() },
  newEntryId: () => "draft",
}));
vi.mock("../queries", () => ({ useNativeMetas: () => ({ data: platforms }) }));
vi.mock("../theme", () => ({ useTheme: () => "light" }));
const platforms = [
  { id: "deepseek", name: "DeepSeek" },
  { id: "openrouter", name: "OpenRouter" },
  { id: "claude", name: "Claude", uses_cli_credentials: true },
];
afterEach(() => { cleanup(); vi.clearAllMocks(); });

function open(mobile = false) {
  const close = vi.fn();
  render(<QueryClientProvider client={new QueryClient()}>
    <EditDialog open initial={null} mobile={mobile} onClose={close} />
  </QueryClientProvider>);
  return close;
}

it("更换平台不复用已存凭据，也不携带上一个平台的临时输入", async () => {
  render(<QueryClientProvider client={new QueryClient()}>
    <EditDialog open initial={{id:"a", name:"Work", enabled:true,
      kind:{type:"native", provider:"deepseek"}, api_key_enc:"v1:configured"}} onClose={vi.fn()} />
  </QueryClientProvider>);
  fireEvent.change(screen.getByPlaceholderText(zh["edit.keyConfigured"]), {target:{value:"temporary"}});
  fireEvent.click(screen.getByRole("button", {name:"DeepSeek"}));
  fireEvent.click(screen.getByRole("button", {name:"OpenRouter"}));
  expect(screen.queryByPlaceholderText(zh["edit.keyConfigured"])).toBeNull();
  const field = screen.getByPlaceholderText(zh["edit.keyMissing"]);
  expect((field as HTMLInputElement).value).toBe("");
  fireEvent.click(screen.getByText(zh["common.save"]));
  await screen.findByRole("alert");
  expect(api.upsertProvider).not.toHaveBeenCalled();
  fireEvent.change(field,{target:{value:"replacement"}});
  fireEvent.click(screen.getByText(zh["common.save"]));
  await waitFor(()=>expect(api.upsertProvider).toHaveBeenCalledWith(
    expect.objectContaining({kind:{type:"native",provider:"openrouter"}}), "replacement", null));
});

it("新建目录按平台类型分区，移动端过滤 CLI；返回前确认丢弃草稿", () => {
  const close = open(true);
  expect(screen.queryByText("Claude")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "DeepSeek" }));
  expect(screen.getByText(zh["edit.primaryMetricAuto"]).getAttribute("aria-pressed")).toBe("true");
  const name = screen.getByDisplayValue("DeepSeek");
  fireEvent.change(name, { target: { value: "测试账户" } });
  fireEvent.click(screen.getByText(zh["common.cancel"]));
  expect(close).not.toHaveBeenCalled();
  fireEvent.click(screen.getByText("继续编辑"));
  expect(screen.getByDisplayValue("测试账户")).toBe(name);
  fireEvent.click(screen.getByText(zh["common.save"]));
  return waitFor(() => expect(api.upsertProvider).toHaveBeenCalledWith(
    expect.objectContaining({ name: "测试账户", kind: { type: "native", provider: "deepseek" } }), null, null,
  ));
});

it("脚本编辑器校验、试查使用独立的真实后端接口；更改策略使旧结论失效", async () => {
  open();
  fireEvent.click(screen.getByText(zh["edit.tabScript"]));
  fireEvent.click(screen.getByText(zh["edit.subScript"]));
  expect(screen.getByRole("button", { name: "格式化" })).toBeTruthy();
  fireEvent.click(screen.getByText(zh["edit.validate"]));
  await screen.findByText(zh["edit.validated"]);
  const config = vi.mocked(api.validateScript).mock.calls[0][0];
  expect(JSON.parse(config).code).toContain("function request()");
  vi.mocked(api.testScript).mockResolvedValue({ ok: true, data: [], error: null, at: null });
  fireEvent.click(screen.getByText(zh["edit.test"]));
  await screen.findByText(zh["edit.testOk"]);
  expect(api.testScript).toHaveBeenCalledWith(config, null, null, null);
  fireEvent.click(screen.getByLabelText(zh["edit.allowInsecure"]));
  expect(screen.queryByText(zh["edit.validated"])).toBeNull();
  expect(screen.queryByText(zh["edit.testOk"])).toBeNull();
});

it("CodeMirror 真实语法高亮、Alt+Shift+F 格式化、撤销均留在草稿，不触发网络", async () => {
  // jsdom 没有布局引擎，仅补 CodeMirror 的几何读取。
  Object.defineProperties(Range.prototype, {
    getClientRects: { configurable: true, value: () => [] },
    getBoundingClientRect: { configurable: true, value: () => new DOMRect() },
  });
  try {
    open();
    fireEvent.click(screen.getByText(zh["edit.tabScript"]));
    fireEvent.click(screen.getByText(zh["edit.subScript"]));
    const editor = await screen.findByRole("textbox", { name: zh["edit.scriptCode"] });
    const before = editor.textContent;
    expect(editor.querySelector(".cm-line span")).not.toBeNull();
    fireEvent.keyDown(editor, { code: "KeyF", key: "F", altKey: true, shiftKey: true });
    const undo = await screen.findByRole("button", { name: "撤销格式化" });
    expect(editor.textContent).not.toBe(before);
    fireEvent.click(undo);
    expect(editor.textContent).toBe(before);
    expect(api.testScript).not.toHaveBeenCalled();
    expect(api.validateScript).not.toHaveBeenCalled();
    expect(api.upsertProvider).not.toHaveBeenCalled();
  } finally {
    Reflect.deleteProperty(Range.prototype, "getClientRects");
    Reflect.deleteProperty(Range.prototype, "getBoundingClientRect");
  }
});

it("模板保存必须通过后端校验；字段错误回到源码，不写条目", async () => {
  open();
  fireEvent.click(screen.getByText(zh["edit.tabTemplate"]));
  fireEvent.change(screen.getByPlaceholderText(zh["edit.namePlaceholder"]), { target: { value: "模板账户" } });
  vi.mocked(api.validateTemplate).mockRejectedValueOnce({ field: "request", reason: "invalid" });
  fireEvent.click(screen.getByText(zh["common.save"]));
  await screen.findByRole("alert");
  expect(api.validateTemplate).toHaveBeenCalledOnce();
  expect(screen.getByText(zh["edit.subTemplate"]).getAttribute("aria-pressed")).toBe("true");
  expect(api.upsertProvider).not.toHaveBeenCalled();
});
