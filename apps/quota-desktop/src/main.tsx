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
const isHoverPanel = new URLSearchParams(window.location.search).get("view") === "tray-hover";
const reveals: PanelReveals = {};

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <React.Suspense fallback={isHoverPanel
      ? <HoverPanelSkeleton mode={bootHints.mode} compact={bootHints.compact} />
      : <MainWindowSkeleton tab={bootHints.tab} platform={bootHints.platform} reveals={reveals} />}>
      {isHoverPanel ? <HoverPanel /> : <App reveals={reveals} />}
    </React.Suspense>
  </React.StrictMode>,
);
