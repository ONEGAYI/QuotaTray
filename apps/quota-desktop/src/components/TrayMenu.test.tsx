// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { MenuContents, type MenuData } from "./TrayMenu";

afterEach(cleanup);

it("多窗口主菜单只展示当前读数，二级页保留全部读数", () => {
  const lines = Array.from({length: 6}, (_, i) => "窗口 " + i);
  const pick = vi.fn();
  render(<MenuContents data={{...menu, lines}} choose={pick} />);
  expect(screen.getByText(lines[0])).toBeTruthy();
  expect(screen.queryByText(lines[1])).toBeNull();
  fireEvent.click(screen.getByRole("button", {name: menu.details}));
  for (const line of lines) expect(screen.getByText(line)).toBeTruthy();
  fireEvent.click(screen.getByRole("button", {name: menu.details}));
  expect(screen.getByText(menu.quit)).toBeTruthy();
  expect(pick).not.toHaveBeenCalled();
});

const menu: MenuData = {
  details: "全部读数", lines: ["Codex · 剩余 94% · 刚刚"], update: "可更新至 2.0",
  refresh: "立即刷新", source: "图标显示", show: "打开主窗口", quit: "退出",
  sources: [
    { id: "icon-src-auto", label: "自动（第一个启用条目）", selected: true, effective: false },
    { id: "icon-src-e-a", label: "Codex", selected: false, effective: true },
    { id: "icon-src-e-b", label: "Claude", selected: false, effective: false },
  ],
};

it("仅在选定动作时提交；二级页不夺焦、返回不改动自动选择", () => {
  const pick = vi.fn();
  render(<MenuContents data={menu} choose={pick} />);
  expect(screen.getByText(menu.lines[0])).toBeTruthy();
  expect(screen.getByText(menu.update!)).toBeTruthy();
  const source = screen.getByText(menu.source);
  expect(fireEvent.mouseDown(source)).toBe(false);
  fireEvent.click(source);
  expect(screen.getByRole("menuitemradio", { checked: true }).textContent).toContain("自动");
  fireEvent.click(screen.getByText(menu.source));
  expect(pick).not.toHaveBeenCalled();
  fireEvent.click(screen.getByText(menu.source));
  fireEvent.click(screen.getByText("Claude"));
  expect(pick).toHaveBeenCalledExactlyOnceWith("icon-src-e-b");
});

it.each([["立即刷新", "refresh"], ["打开主窗口", "show"], ["退出", "quit"]])("%s 只触发相应动作", (label,id) => {
  const pick = vi.fn();
  render(<MenuContents data={menu} choose={pick} />);
  fireEvent.click(screen.getByText(label));
  expect(pick).toHaveBeenCalledExactlyOnceWith(id);
});

it("配置读取失败保留打开与退出，不显示空的切换页", () => {
  render(<MenuContents data={{...menu, lines:["配置读取失败"], sources:[], update:null}} choose={vi.fn()} />);
  expect(screen.queryByText("立即刷新")).toBeNull();
  expect(screen.queryByText("图标显示")).toBeNull();
  expect(screen.getByText("打开主窗口")).toBeTruthy();
  expect(screen.getByText("退出")).toBeTruthy();
});
