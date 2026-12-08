// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { Channel } from "@tauri-apps/api/core";
import { emit } from "@tauri-apps/api/event";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { LangProvider } from "../i18n";
import { zh } from "../i18n/zh";
import type { DownloadProgress, Settings, UpdateStateDto } from "../types";
import { SettingsDialog } from "./SettingsDialog";

afterEach(async () => {
  await act(async () => cleanup());
  clearMocks();
  localStorage.clear();
});

it("桌面手动加入下载时从已有进度开始，只跟随本次调用的进度", async () => {
  const settings: Settings = {
    language: "zh",
    theme: "light",
    refresh_interval_minutes: 5,
    low_balance_remaining_percent: 20,
    balance_recovery_threshold_percent: 30,
    autostart: false,
    ring_units_per_circle: 100,
    tray_icon_entry_id: null,
    hover_panel_mode: "multi",
    update_check_enabled: true,
    update_last_check: null,
    update_proxy_port: null,
    update_proxy_host: null,
    update_auto_download: true,
    notifications_enabled: true,
    background_refresh_enabled: false,
    background_refresh_interval_minutes: 15,
    usage_comparison_series: null,
    usage_marker_lines: null,
    auto_update_pricing_catalog: true,
  };
  const asset = "QuotaTray_9.8.7_x64-setup.exe";
  const update: UpdateStateDto = {
    current_version: "0.22.2",
    platform: "x64",
    portable: false,
    manual_update: false,
    last_check: null,
    available: {
      version: "9.8.7",
      html_url: "https://example.invalid/release",
      notes: null,
      asset_name: asset,
      asset_size: 100,
      downloadable: true,
      asset_url: "https://example.invalid/installer",
    },
    last_error: null,
    last_error_detail: null,
    downloaded_path: null,
  };
  let complete!: (path: string) => void;
  const result = new Promise<string>((resolve) => { complete = resolve; });
  let progress: Channel<DownloadProgress> | undefined;
  mockWindows("main");
  mockIPC((cmd, args) => {
    switch (cmd) {
      case "get_settings": return settings;
      case "get_update_state": return { ...update };
      case "get_github_auth_status": return { state: "signed_out" };
      case "catalog_status": return null;
      case "download_update":
        progress = (args as { progress: Channel<DownloadProgress> }).progress;
        return result;
    }
  }, { shouldMockEvents: true });

  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <LangProvider>
        <SettingsDialog open initialTab="update" onClose={() => {}} />
      </LangProvider>
    </QueryClientProvider>,
  );
  fireEvent.click(await screen.findByRole("button", { name: zh["settings.download"] }));
  await waitFor(() => expect(progress).toBeDefined());
  expect(screen.queryByRole("progressbar")).toBeNull();

  const sample = (downloaded_bytes: number): DownloadProgress =>
    ({ downloaded_bytes, total_bytes: 100, bytes_per_second: 10 });
  act(() => progress!.onmessage(sample(60)));
  const bar = screen.getByRole("progressbar");
  expect(bar.getAttribute("aria-valuenow")).toBe("60");
  expect(bar.querySelector("span")?.style.width).toBe("60%");

  await act(async () => { await emit("update-download-progress", sample(0)); });
  expect(bar.getAttribute("aria-valuenow")).toBe("60");
  act(() => progress!.onmessage(sample(80)));
  expect(bar.getAttribute("aria-valuenow")).toBe("80");

  update.downloaded_path = `C:/test/Downloads/${asset}`;
  await act(async () => complete(update.downloaded_path!));
  expect(await screen.findByRole("button", { name: zh["settings.install"] })).toBeTruthy();
  expect(screen.queryByRole("progressbar")).toBeNull();
});
