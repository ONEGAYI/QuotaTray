// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { afterEach, expect, it, vi } from "vitest";
import App from "./App";
import { applyInitialThemeClass } from "./components/Skeleton";
import { zh } from "./i18n/zh";

vi.hoisted(() => vi.stubGlobal("AnimationEvent", Event));

function pending<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

afterEach(async () => {
  await act(async () => cleanup()); // 排空异步 unlisten 后再卸载 mock。
  clearMocks();
  vi.unstubAllGlobals();
  document.documentElement.classList.remove("dark");
  history.replaceState(null, "", "/");
});

it("二次唤起从原主题和统计页骨架接到真实页；提示三秒，切页才记录", async () => {
  history.replaceState(null, "", "/index.html?theme=dark&tab=usage");
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  mockWindows("main");
  const boot = pending<object>();
  const settings = pending<object>();
  const providers = pending<never[]>();
  const writeTab = vi.fn();
  mockIPC((cmd, args) => {
    switch (cmd) {
      case "get_boot_state": return boot.promise;
      case "get_settings": return settings.promise;
      case "list_providers": return providers.promise;
      case "set_main_window_tab": return writeTab(args);
      case "get_message_center_state": return { messages: [], seen: [] };
      case "get_provider_states": return {};
      case "get_querying_providers": case "list_native_metas": case "set_app_foreground": return [];
      case "plugin:window|is_maximized": return false;
    }
  }, { shouldMockEvents: true });

  applyInitialThemeClass(location.search);
  const { container } = render(<App />);
  expect(container.querySelector(".qt-skeleton-main .qt-skeleton-plot")).not.toBeNull();
  expect(document.documentElement.classList.contains("dark")).toBe(true);
  await act(async () => boot.resolve({ ready: true, platform: "desktop", instanceAlreadyRunning: true }));
  const panel = await screen.findByRole("tabpanel");
  expect(panel.getAttribute("aria-labelledby")).toBe("qt-tab-usage");
  expect(writeTab).not.toHaveBeenCalled();
  expect(document.documentElement.classList.contains("dark")).toBe(true);
  await act(async () => settings.resolve({ theme: "dark", language: "zh" }));
  expect(await screen.findByText(zh["app.instanceRunning"])).toBeTruthy();
  fireEvent.click(document.getElementById("qt-tab-accounts")!);
  expect(writeTab).toHaveBeenCalledExactlyOnceWith({ tab: "accounts" });
  fireEvent.animationEnd(panel);
  expect(panel.querySelectorAll(".qt-skeleton-card")).toHaveLength(3);
  await act(async () => providers.resolve([]));
  expect(await screen.findByText(zh["app.emptyTitle"])).toBeTruthy();
  expect(panel.querySelector(".qt-skeleton-card")).toBeNull();
  await waitFor(() => expect(screen.queryByText(zh["app.instanceRunning"])).toBeNull(), { timeout: 4000 });
});
