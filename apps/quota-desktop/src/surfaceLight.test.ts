// @vitest-environment jsdom
import { expect, it, vi } from "vitest";
import { installSurfaceLight } from "./surfaceLight";

it("按下有反馈，停用、静止或卸载后不创建波纹", () => {
  const btn = document.createElement("button");
  document.body.append(btn);
  const motion = vi.fn().mockReturnValue({finished:Promise.resolve()});
  vi.stubGlobal("matchMedia", () => ({matches:false}));
  const old = HTMLElement.prototype.animate;
  HTMLElement.prototype.animate = motion;
  const down = () => btn.dispatchEvent(new MouseEvent("pointerdown", { bubbles: true, clientX: 2, clientY: 4 }));
  const stop = installSurfaceLight();
  try {
    down();
    expect(motion).toHaveBeenCalledOnce();
    btn.disabled = true;
    down();
    btn.disabled = false;
    document.documentElement.dataset.qtMotion = "still";
    down();
    delete document.documentElement.dataset.qtMotion;
    stop();
    down();
    expect(motion).toHaveBeenCalledOnce();
  } finally {
    stop();
    btn.remove();
    HTMLElement.prototype.animate = old;
    vi.unstubAllGlobals();
  }
});
