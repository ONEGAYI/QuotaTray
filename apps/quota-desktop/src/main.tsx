import React from "react";
import ReactDOM from "react-dom/client";
import { applyInitialThemeClass, HoverPanelSkeleton, MainWindowSkeleton, parseBootSurfaceHints, type PanelReveals } from "./components/Skeleton";
import { lazyChunk } from "./components/ChunkErrorBoundary";
import { initialLanguage } from "./runtimeView";
import "./index.css";
import "./shell.css";
import { installSurfaceLight } from "./surfaceLight";
import { initAppearance } from "./themePreferences";

document.documentElement.lang = initialLanguage() === "zh" ? "zh-CN" : "en";
const stopAppearance = initAppearance();
applyInitialThemeClass(window.location.search);
const stopSurfaceLight = installSurfaceLight();
if (import.meta.hot) import.meta.hot.dispose(() => { stopSurfaceLight(); stopAppearance(); });
const bootHints = parseBootSurfaceHints(window.location.search);
document.body.classList.toggle("qt-mobile-runtime", bootHints.platform === "android");
const App = lazyChunk(async () => (await import("./App")).default);
const HoverPanel = lazyChunk(async () => (await import("./components/HoverPanel")).default);
const TrayMenu = React.lazy(() => import("./components/TrayMenu"));
const view = new URLSearchParams(window.location.search).get("view");
const reveals: PanelReveals = {};

function surface() {
  if (view === "tray-menu") {
    return <React.Suspense fallback={null}><TrayMenu /></React.Suspense>;
  }
  if (view === "tray-hover") {
    return <React.Suspense fallback={<HoverPanelSkeleton mode={bootHints.mode} compact={bootHints.compact} />}>
      <HoverPanel />
    </React.Suspense>;
  }
  return <React.Suspense fallback={<MainWindowSkeleton tab={bootHints.tab} platform={bootHints.platform} reveals={reveals} />}>
    <App reveals={reveals} />
  </React.Suspense>;
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>{surface()}</React.StrictMode>,
);
