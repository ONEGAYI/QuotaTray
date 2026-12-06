import React from "react";
import ReactDOM from "react-dom/client";
import { applyInitialThemeClass, HoverPanelSkeleton, MainWindowSkeleton, parseBootSurfaceHints } from "./components/Skeleton";
import "./index.css";

applyInitialThemeClass(window.location.search);
const bootHints = parseBootSurfaceHints(window.location.search);
const App = React.lazy(() => import("./App"));
const HoverPanel = React.lazy(() => import("./components/HoverPanel"));
const isHoverPanel = new URLSearchParams(window.location.search).get("view") === "tray-hover";
const Root = isHoverPanel ? HoverPanel : App;

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <React.Suspense fallback={isHoverPanel
      ? <HoverPanelSkeleton mode={bootHints.mode} compact={bootHints.compact} />
      : <MainWindowSkeleton tab={bootHints.tab} platform={bootHints.platform} />}>
      <Root />
    </React.Suspense>
  </React.StrictMode>,
);
