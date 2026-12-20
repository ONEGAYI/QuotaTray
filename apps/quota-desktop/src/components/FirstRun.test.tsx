// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { PortableInitGate } from "./PortableInitGate";
import { api } from "../api";
import { CLEAR_CONFIG_COUNTDOWN_SECONDS } from "./clearConfigView";
import { FirstRun } from "./FirstRun";
import { TrayPools } from "./TrayPools";
import { resolveValidWindows } from "./hoverPanelView";

vi.mock("../api", () => ({ api: { confirmPortableInit: vi.fn(), cancelPortableInit: vi.fn() } }));
vi.mock("../i18n", () => ({ useLang: () => ({ lang: "zh", t: (key: string) => key }) }));
afterEach(() => { cleanup(); vi.useRealTimers(); vi.clearAllMocks(); });

it("首次使用：桌面迁移、手机配对，添加和设置不是同一个动作", () => {
  const onAdd = vi.fn(), onSettings = vi.fn();
  const view = render(<FirstRun mobile={false} {...{onAdd,onSettings}} />);
  fireEvent.click(screen.getByText("settings.importButton"));
  expect(onSettings).toHaveBeenCalledOnce();
  view.rerender(<FirstRun mobile {...{onAdd,onSettings}} />);
  expect(screen.queryByText("settings.importButton")).toBeNull();
  fireEvent.click(screen.getByText("start.pair"));
  fireEvent.click(screen.getByText("start.local"));
  expect(onSettings).toHaveBeenCalledTimes(2);
  expect(onAdd).toHaveBeenCalledOnce();
});

it("便携版倒计时与风险勾选缺一不可，取消勾选立即重新锁定", async () => {
  vi.useFakeTimers();
  render(<PortableInitGate inProgress={false} onDone={vi.fn()} />);
  const box = screen.getByRole("checkbox");
  fireEvent.click(box);
  expect(screen.getByText("portable.confirmCountdown").closest("button")?.disabled).toBe(true);
  fireEvent.click(box);
  for (let s=0;s<CLEAR_CONFIG_COUNTDOWN_SECONDS;s++) act(()=>{vi.advanceTimersByTime(1000)});
  const confirm = screen.getByText("portable.confirm").closest("button")!;
  fireEvent.click(confirm);
  expect(api.confirmPortableInit).not.toHaveBeenCalled();
  fireEvent.click(box);
  await act(async () => { fireEvent.click(confirm); });
  expect(api.confirmPortableInit).toHaveBeenCalledOnce();
});

it("托盘跨池同名窗口按稳定 ID 切换，优先保留原窗口周期，忙时不重复写", () => {
  const windows = resolveValidWindows(["Gemini","Gemini","Claude","Claude"].map((pool,i)=>({
    remaining:70,unit:"%",extra:{pool_id:pool,pool_name:pool,window:i%2?"week":"5h"}
  })), ["g5","gw","c5","cw"]);
  const select = vi.fn();
  const props = { windows, selectedWindow: windows[1], onSelectWindow:select, available:()=>true };
  const { rerender } = render(<TrayPools {...props} busy={false}>{items=>items.map(w=>w.windowId).join(",")}</TrayPools>);
  expect(screen.getByText("g5,gw")).toBeTruthy();
  fireEvent.click(screen.getByRole("tab",{name:"Claude"}));
  expect(select).toHaveBeenCalledWith("cw");
  rerender(<TrayPools {...props} busy>{()=>null}</TrayPools>);
  fireEvent.click(screen.getByRole("tab",{name:"Claude"}));
  expect(select).toHaveBeenCalledOnce();
});
