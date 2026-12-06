import React from "react";
import ReactDOM from "react-dom/client";
import "./index.css";

const App = React.lazy(() => import("./App"));
const HoverPanel = React.lazy(() => import("./components/HoverPanel"));
const isHoverPanel = new URLSearchParams(window.location.search).get("view") === "tray-hover";
const Root = isHoverPanel ? HoverPanel : App;

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <React.Suspense fallback={null}>
      <Root />
    </React.Suspense>
  </React.StrictMode>,
);
