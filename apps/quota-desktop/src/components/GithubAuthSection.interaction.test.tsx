// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { type TextKey } from "../i18n";
import { zh } from "../i18n/zh";
import { GithubAuthSection } from "./GithubAuthSection";
import { UpdateErrorBanner } from "./SettingsDialog";

vi.mock("../i18n", () => ({
  useLang: () => ({
    lang: "zh",
    t: (key: TextKey, params?: Record<string, string | number>) => {
      const template = zh[key];
      return params
        ? template.replace(/\{(\w+)\}/g, (m, k: string) => (k in params ? String(params[k]) : m))
        : template;
    },
  }),
}));

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("GithubAuthSection 交互契约", () => {
  it("未登录态点击「登录 GitHub」触发 onStart", () => {
    const onStart = vi.fn();
    render(
      <GithubAuthSection
        status={{ state: "signed_out" }}
        onStart={onStart}
        onCancel={vi.fn()}
        onLogout={vi.fn()}
        onOpenDeviceUrl={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: zh["settings.githubAuthSignIn"] }));
    expect(onStart).toHaveBeenCalledTimes(1);
  });

  it("授权中态：「仅复制」写入剪贴板并反馈「已复制」，「取消」触发 onCancel", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });
    const onCancel = vi.fn();
    render(
      <GithubAuthSection
        status={{
          state: "authorizing",
          user_code: "ABCD-9876",
          verification_uri: "https://github.com/login/device",
          expires_at_ms: Date.now() + 300_000,
        }}
        nowMs={Date.now()}
        onStart={vi.fn()}
        onCancel={onCancel}
        onLogout={vi.fn()}
        onOpenDeviceUrl={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: zh["settings.githubAuthCopyOnly"] }));
    expect(writeText).toHaveBeenCalledWith("ABCD-9876");
    await waitFor(() =>
      expect(screen.getByRole("button", { name: zh["settings.githubAuthCopied"] })).toBeTruthy(),
    );

    fireEvent.click(screen.getByRole("button", { name: zh["common.cancel"] }));
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it("授权中态：「复制验证码并打开 GitHub」在剪贴板失败时仍打开验证页", async () => {
    const writeText = vi.fn().mockRejectedValue(new Error("clipboard denied"));
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });
    const onOpenDeviceUrl = vi.fn().mockResolvedValue(undefined);
    render(
      <GithubAuthSection
        status={{
          state: "authorizing",
          user_code: "FAIL-CLIP",
          verification_uri: "https://github.com/login/device",
          expires_at_ms: Date.now() + 300_000,
        }}
        nowMs={Date.now()}
        onStart={vi.fn()}
        onCancel={vi.fn()}
        onLogout={vi.fn()}
        onOpenDeviceUrl={onOpenDeviceUrl}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: zh["settings.githubAuthCopyAndOpen"] }));
    await waitFor(() => expect(onOpenDeviceUrl).toHaveBeenCalledTimes(1));
    expect(writeText).toHaveBeenCalledWith("FAIL-CLIP");
  });

  it("已登录态与失效态按钮分别触发退出/重新登录/清除", () => {
    const onLogout = vi.fn();
    const { rerender } = render(
      <GithubAuthSection
        status={{ state: "signed_in", login: "octocat" }}
        onStart={vi.fn()}
        onCancel={vi.fn()}
        onLogout={onLogout}
        onOpenDeviceUrl={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: zh["settings.githubAuthSignOut"] }));
    expect(onLogout).toHaveBeenCalledTimes(1);

    const onStart = vi.fn();
    const onClear = vi.fn();
    rerender(
      <GithubAuthSection
        status={{ state: "invalid", login: "octocat" }}
        onStart={onStart}
        onCancel={vi.fn()}
        onLogout={onClear}
        onOpenDeviceUrl={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: zh["settings.githubAuthReSignIn"] }));
    expect(onStart).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole("button", { name: zh["settings.githubAuthClear"] }));
    expect(onClear).toHaveBeenCalledTimes(1);
  });

  it("匿名 403 限流引导点击触发 onRateLimitSignIn", () => {
    const onRateLimitSignIn = vi.fn();
    render(
      <UpdateErrorBanner
        operationError="网络错误：HTTP 403"
        operationErrorDetail="API rate limit exceeded"
        mobile={false}
        errorDetailOpen={false}
        errorDetailBodyId="detail-id"
        onToggleErrorDetail={vi.fn()}
        showRateLimitLoginCta={true}
        onRateLimitSignIn={onRateLimitSignIn}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: zh["settings.githubAuthRateLimitCta"] }));
    expect(onRateLimitSignIn).toHaveBeenCalledTimes(1);
  });
});
