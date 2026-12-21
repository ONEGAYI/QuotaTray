// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { initAppearance, setAppearance, hoverSurfaceColors, paletteKeys, palettes } from "./themePreferences";
import { applyThemeTransition } from "./themeTransition";

afterEach(() => {
  localStorage.clear();
  vi.restoreAllMocks();
});

it.each(paletteKeys)("原生悬停窗 %s 的亮暗底色与页面首帧一致", palette => {
  const stop = initAppearance();
  setAppearance({ palette });
  const style = document.documentElement.style;
  const colors = hoverSurfaceColors(palette);
  expect(colors.map(rgb => "#" + rgb.map(n => n.toString(16).padStart(2, "0")).join("").toUpperCase()))
    .toEqual([style.getPropertyValue("--qt-paper"), style.getPropertyValue("--qt-night")]);
  if (palette === "pine") expect(palettes.pine.slice(6, 8)).toEqual(["#E1F1EB", "#091C21"]);
  stop();
});

it("首帧恢复色谱与光强，跨窗口更新不会回写，静止模式跳过扩散", () => {
  const root = document.documentElement;
  const dispose = initAppearance();
  expect(root.dataset.qtPalette).toBe("pine");
  expect(root.style.getPropertyValue("--qt-jade")).toBe("#168679");
  setAppearance({ palette: "rose", motion: "still", density: "compact", glow: 0 });
  dispose();
  const stop = initAppearance();
  expect(root.dataset.qtPalette).toBe("rose");
  expect(root.dataset.qtMotion).toBe("still");
  expect(root.dataset.qtDensity).toBe("compact");
  expect(root.style.getPropertyValue("--qt-glow")).toBe("0");
  const transition = vi.fn();
  Object.defineProperty(document, "startViewTransition", { value: transition, configurable: true });
  const commit = vi.fn();
  applyThemeTransition("dark", {x: 2,y: 4}, commit);
  expect(transition).not.toHaveBeenCalled();
  expect(commit).toHaveBeenCalledWith("dark");
  const write = vi.spyOn(Storage.prototype, "setItem");
  window.dispatchEvent(new StorageEvent("storage", {
    key: "quotatray.appearance",
    newValue: JSON.stringify({ palette: "glacier", motion: "silk", glow: 45 }),
  }));
  expect(root.dataset.qtPalette).toBe("glacier");
  expect(root.dataset.qtMotion).toBe("silk");
  expect(root.style.getPropertyValue("--qt-glow")).toBe("0.45");
  expect(write).not.toHaveBeenCalled();
  stop();
});

it.each(["{", "null", '{"palette":"toString","motion":"warp","glow":-1}'])("损坏偏好 %s 不影响启动", value => {
  localStorage.setItem("quotatray.appearance", value);
  const stop = initAppearance();
  expect(document.documentElement.dataset.qtPalette).toBe("pine");
  expect(document.documentElement.dataset.qtMotion).toBe("spring");
  expect(document.documentElement.style.getPropertyValue("--qt-glow")).toBe("1");
  stop();
});
