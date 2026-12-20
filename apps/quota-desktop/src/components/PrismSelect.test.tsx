// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { createRef } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { PrismSelect } from "./PrismSelect";
import { DialogFrame } from "./ui";

afterEach(() => { cleanup(); document.body.className = ""; });

it("保留 label、ref、表单值和真实 change；键盘跳过禁用项，Esc 不连关对话框", () => {
  const ref = createRef<HTMLSelectElement>();
  const change = vi.fn();
  const close = vi.fn();
  render(<DialogFrame title="试验" onClose={close}>
    <form><label>模型<PrismSelect ref={ref} name="model" defaultValue="a" onChange={e => change(e.currentTarget.value)}>
      <option value="a">甲</option><option disabled value="b">乙</option>
      <option value="c">丙</option>
    </PrismSelect></label></form>
  </DialogFrame>);
  const control = screen.getByRole("combobox", { name: "模型" });
  expect(control).toBe(ref.current);
  const key = (key: string) => fireEvent.keyDown(control, { key });
  key("ArrowDown");
  expect(control.getAttribute("aria-expanded")).toBe("true");
  expect(screen.getByRole("listbox").closest("form")).toBeNull();
  key("Escape");
  expect(close).not.toHaveBeenCalled();
  expect(document.activeElement).toBe(control);
  key("Home"); key("ArrowDown"); key("Enter");
  expect(change).toHaveBeenCalledExactlyOnceWith("c");
  expect(new FormData(ref.current!.form!).get("model")).toBe("c");
  expect(screen.queryByRole("listbox")).toBeNull();
  key("Escape");
  expect(close).toHaveBeenCalledOnce();
});

it("Android 底部选择支持触控；受控值拒绝变更时不伪造选中态", () => {
  document.body.className = "qt-mobile-runtime";
  const change = vi.fn();
  render(<PrismSelect aria-label="语言" value="zh" onChange={change}>
    <option value="zh">中文</option><option value="en">English</option>
  </PrismSelect>);
  const control = screen.getByRole("combobox");
  fireEvent.click(control);
  const box = screen.getByRole("listbox");
  expect(box.closest(".qt-prism-sheet")).not.toBeNull();
  fireEvent.click(within(box).getByText("English"));
  expect(change).toHaveBeenCalledOnce();
  expect((control as HTMLSelectElement).value).toBe("zh");
  expect(screen.queryByRole("listbox")).toBeNull();
});

it("上级组件时钟重渲染不打断选择，数据源变更时关闭旧列表", () => {
  const select = (label: string) => <PrismSelect aria-label="平台" value="a" onChange={() => {}}>
    <option value="a">A</option><option value="b">{label}</option>
  </PrismSelect>;
  const { rerender } = render(select("B"));
  fireEvent.click(screen.getByRole("combobox"));
  rerender(select("B"));
  expect(screen.queryByRole("listbox")).not.toBeNull();
  rerender(select("C"));
  expect(screen.queryByRole("listbox")).toBeNull();
});
