import "./themePreferences.css";

/** 仅存视觉偏好。明暗模式仍由后端 Settings 管理，与原生窗口、托盘保持一致。 */
// 原稿色卡：中英名、四个光谱原色、纸色、夜色、亮底墨色。
export const palettes = {
  pine:    ["松金", "Pine gold", "#15434A", "#168679", "#85D8BC", "#E1CE7A", "#E1F1EB", "#091C21", "#005F58"],
  sage:    ["雾松", "Sage",      "#627264", "#A1CDA8", "#B5DFCA", "#C5E7E2", "#E1EEE4", "#101D18", "#36503F"],
  sand:    ["砂金", "Sand",      "#424B54", "#E1CE7A", "#EBCFB2", "#C5BAAF", "#F4EDDF", "#171C22", "#604D23"],
  glacier: ["冰川", "Glacier",   "#153266", "#2861CF", "#52ADFF", "#B8F2FD", "#E1EDFA", "#09172D", "#184999"],
  dusk:    ["陶霞", "Dusk",      "#72384D", "#C65A61", "#F49271", "#FFD0A6", "#F8E6E0", "#25161B", "#903542"],
  iris:    ["鸢尾", "Iris",      "#4538BC", "#6950ED", "#BE88FF", "#62DDFF", "#E6EBFC", "#0B1021", "#4538BC"],
  jade:    ["青翡", "Jade",      "#025C5F", "#0A989D", "#779EFA", "#64EDCB", "#E1F2F2", "#08181D", "#025C5F"],
  rose:    ["蔷薇", "Rose",      "#852878", "#C154B6", "#995DFC", "#FFB0A4", "#F2E5F8", "#1C1021", "#852878"],
} as const;

type Palette = keyof typeof palettes;
export const paletteKeys = Object.keys(palettes) as Palette[];
interface Appearance {
  palette: Palette;
  motion: "spring" | "silk" | "still";
  density: "compact" | "standard" | "wide";
  glow: number;
}
const storageKey = "quotatray.appearance";
const defaults: Appearance = { palette: "pine", motion: "spring", density: "standard", glow: 100 };
let current = defaults;
const listeners = new Set<() => void>();

function decode(raw: string | null): Appearance {
  if (!raw) return defaults;
  try {
    const { palette, motion, density, glow } = JSON.parse(raw);
    return {
      palette: paletteKeys.includes(palette) ? palette : defaults.palette,
      motion: motion === "silk" || motion === "still" ? motion : defaults.motion,
      density: density === "compact" || density === "wide" ? density : defaults.density,
      glow: Number.isFinite(glow) && glow >= 0 && glow <= 100 ? glow : defaults.glow,
    };
  } catch {
    return defaults;
  }
}

function rgb(hex: string): [number, number, number] {
  const value = parseInt(hex.slice(1), 16);
  return [value >> 16, (value >> 8) & 255, value & 255];
}

/** 原生建窗早于 WebView 读取 localStorage，镜像同一色卡的纸色和夜色。 */
export function hoverSurfaceColors(palette: Palette) {
  const [, , , , , , paper, night] = palettes[palette];
  return [rgb(paper), rgb(night)] as const;
}

function apply(value: Appearance) {
  const root = document.documentElement;
  root.dataset.qtPalette = value.palette;
  root.dataset.qtMotion = value.motion;
  root.dataset.qtDensity = value.density;
  root.style.setProperty("--qt-glow", String(value.glow / 100));
  const [, , pine, jade, mint, gold, paper, night, ink] = palettes[value.palette];
  root.style.setProperty("--qt-pine", pine);
  root.style.setProperty("--qt-jade", jade);
  root.style.setProperty("--qt-mint", mint);
  root.style.setProperty("--qt-gold", gold);
  root.style.setProperty("--qt-paper", paper);
  root.style.setProperty("--qt-night", night);
  root.style.setProperty("--qt-ink", ink);
  root.style.setProperty("--qt-ink-rgb", rgb(ink).join(" "));
  root.style.setProperty("--qt-mint-rgb", rgb(mint).join(" "));
  current = value;
  listeners.forEach(notify => notify());
}

/** main 和 tray-hover 各在挂载骨架前调用一次；storage 仅在其他同源窗口触发。 */
export function initAppearance() {
  let raw: string | null = null;
  try { raw = localStorage.getItem(storageKey); } catch { /* 存储受限时使用默认配色 */ }
  apply(decode(raw));
  const sync = (event: StorageEvent) => {
    if (event.key === storageKey || event.key === null) apply(decode(event.newValue));
  };
  window.addEventListener("storage", sync);
  return () => window.removeEventListener("storage", sync);
}

export function setAppearance(patch: Partial<Appearance>) {
  apply({ ...current, ...patch });
  try {
    localStorage.setItem(storageKey, JSON.stringify(current));
    return true;
  } catch {
    return false;
  }
}

export function subscribeAppearance(notify: () => void) {
  listeners.add(notify);
  return () => { listeners.delete(notify); };
}

export const getAppearance = () => current;
