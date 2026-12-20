// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { LangProvider } from "../i18n";
import { SettingsDialog } from "./SettingsDialog";

afterEach(async () => {
  await act(async () => cleanup());
  clearMocks();
  localStorage.clear();
});

function mount(mobile = false, initialAction?: "pair" | "import", failOnce = false) {
  const patch = vi.fn();
  const settings = {
    language: "zh", theme: "light", refresh_interval_minutes: 8,
    low_balance_remaining_percent: 15, balance_recovery_threshold_percent: 55,
    autostart: false, background_refresh_enabled: false, notifications_enabled: false,
    ring_units_per_circle: 200, hover_panel_mode: "multi",
  };
  mockWindows("main");
  mockIPC((cmd, args) => {
    switch (cmd) {
      case "get_settings":
        if (failOnce) { failOnce = false; throw new Error("settings unavailable"); }
        return { ...settings };
      case "patch_settings":
        patch(args);
        Object.assign(settings, (args as { patch: object }).patch);
        return;
      case "webdav_status": return { enabled: false, rows: [], error: null };
      case "get_update_state": return { available: null, portable: false, last_check: Date.now() };
      case "check_update_now": return new Promise(() => {});
      case "get_github_auth_status": return { state: "signed_out" };
      case "get_notification_permission": return "prompt";
      case "catalog_status": return null;
    }
  }, { shouldMockEvents: true });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(<QueryClientProvider client={client}><LangProvider>
    <SettingsDialog open mobile={mobile} onClose={() => {}}
      initialTab={initialAction === "pair" ? "network" : initialAction === "import" ? "data" : "general"}
      initialAction={initialAction} />
  </LangProvider></QueryClientProvider>);
  return patch;
}
const click = async (name: string) => fireEvent.click(await screen.findByRole("button", { name }));

it("设置首次读取失败能重试恢复，不能永远停在加载态",async()=>{
  mount(false,undefined,true);
  fireEvent.click(await screen.findByRole("button", { name: /重试|Retry/ }));
  expect(await screen.findByDisplayValue("8")).toBeTruthy();
});

it("桌面七类设置：外观即时保存但不会顺带提交或清除刷新草稿，检查更新有旋转状态", async () => {
  const patch = mount();
  const nav = within(await screen.findByRole("navigation", { name: "设置" }));
  for (const name of ["常规", "外观", "提醒", "托盘", "网络与同步", "数据管理", "更新与关于"]) {
    expect(nav.getByRole("button", { name })).toBeTruthy();
  }
  fireEvent.change(screen.getByDisplayValue("8"), { target: { value: "21" } });
  await click("外观");
  const group = within(screen.getByRole("group", {name:"主题色谱"}));
  expect(group.getAllByRole("button")).toHaveLength(8);
  await click("鸢尾");
  await click("静止");
  fireEvent.change(screen.getByRole("slider", { name: "光效强度" }), { target: { value: "35" } });
  expect(document.documentElement.dataset.qtPalette).toBe("iris");
  expect(document.documentElement.style.getPropertyValue("--qt-glow")).toBe("0.35");
  await click("暗色");
  await waitFor(() => expect(patch).toHaveBeenCalledWith({ patch: { theme: "dark" } }));
  await click("常规");
  expect(screen.getByDisplayValue("21")).toBeTruthy();
  await click("更新与关于");
  await click("立即检查");
  await waitFor(() => expect(document.querySelector('.qt-update-status[aria-busy="true"] .qt-pref-spin')).toBeTruthy());
});

it.each([false, true])("额度快照同步只出现在网络与同步，保留数据迁移入口（mobile=%s）", async mobile => {
  mount(mobile);
  await click("数据管理");
  expect(screen.getByRole("button", { name: "导入迁移包" })).toBeTruthy();
  expect(screen.queryByText("额度快照同步")).toBeNull();
  expect(screen.queryByRole("button", { name: "坚果云教程" })).toBeNull();
  if (mobile) await click("返回设置");
  await click("网络与同步");
  expect(screen.getByText("额度快照同步")).toBeTruthy();
  expect(screen.getByRole("button", { name: "配置同步" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "坚果云教程" })).toBeTruthy();
});

it("移动设置分级返回；教程入口能跨文档、按章节阅读并保留全部坚果云插图", async () => {
  mount(true);
  await click("外观");
  expect(screen.queryByRole("button", { name: "托盘" })).toBeNull();
  await click("返回设置");
  await click("配置教程");
  expect(await screen.findByText("用坚果云同步电脑额度")).toBeTruthy();
  expect(screen.getAllByRole("img")).toHaveLength(6);
  await click("下一节");
  expect(screen.getByRole("button", { name: /在坚果云客户端取得应用密码/ }).getAttribute("aria-current")).toBe("step");
  await click("切换到英文教程");
  expect(within(screen.getByRole("group", {name:"Topics"})).getByRole("button", {name:"Nutstore"}).getAttribute("aria-pressed")).toBe("true");
  await click("Switch to Chinese");
  await click("阿里云");
  expect(await screen.findByText("阿里云余额监控配置指引")).toBeTruthy();
  await click("Antigravity");
  expect(await screen.findByText("Antigravity 额度监控配置指引")).toBeTruthy();
});

it.each(["pair", "import"] as const)("首用 %s 只直达一次，关闭再切页不重开", async action => {
  mount(true, action);
  const name = action === "pair" ? "额度快照同步" : "导入迁移包";
  expect(await screen.findByRole("dialog", { name })).toBeTruthy();
  if (action === "pair") expect(screen.getByLabelText("WebDAV 账号")).toBeTruthy();
  fireEvent.keyDown(document, { key: "Escape" });
  await waitFor(() => expect(screen.queryByRole("dialog", {name})).toBeNull());
  await click("返回设置");
  await click(action === "pair" ? "网络与同步" : "数据管理");
  expect(screen.queryByRole("dialog", { name })).toBeNull();
});

it("移动分级设置取消不会连带卸载设置根页，返回重进时丢弃取消的草稿", async () => {
  mount(true);
  await click("常规");
  fireEvent.change(screen.getByDisplayValue("8"), { target: { value: "53" } });
  await click("取消");
  await click("常规");
  expect(screen.getByDisplayValue("8")).toBeTruthy();
});
