import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

const { clientMock } = vi.hoisted(() => ({
  clientMock: {
    listTasks: vi.fn().mockResolvedValue([]),
    getTask: vi.fn(),
    getSettings: vi.fn().mockResolvedValue({
      obsutil_path: null,
      active_obs_profile_id: null,
      successful_task_retention_days: 30,
      failed_task_retention_days: 90,
      log_retention_days: 7,
      command_timeout_seconds: 3600,
      max_retries: 5,
    }),
    saveSettings: vi.fn(),
    listProfiles: vi.fn().mockResolvedValue([]),
    browseLocal: vi.fn(),
    browseObs: vi.fn(),
    preflightTask: vi.fn(),
    applyRetention: vi.fn(),
    requestCloseDecision: vi.fn(),
    cancelTasksAndExit: vi.fn(),
  },
}));

vi.mock("@/lib/tauri-client", () => ({
  defaultConcurrencyOverrides: { filesystem_workers: null, aws_s3_max_concurrent_requests: null },
  fileToolsClient: clientMock,
}));

import { AppShell } from "@/app/app-shell";
import { useShellStore } from "@/app/shell-store";
import { ThemeProvider } from "@/app/theme-provider";
import { ToastProvider } from "@/components/ui/toast";

describe("AppShell", () => {
  beforeEach(() => {
    useShellStore.setState({ activePage: "transfer", selectedTaskId: null, inspectorOpen: false });
    clientMock.listTasks.mockClear();
    clientMock.getSettings.mockClear();
  });

  it("renders four pages and opens the transfer center by default", async () => {
    const user = userEvent.setup();
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={queryClient}>
        <ThemeProvider>
          <ToastProvider><AppShell /></ToastProvider>
        </ThemeProvider>
      </QueryClientProvider>,
    );

    expect(screen.getAllByRole("button", { name: /传输中心|资源浏览器|任务历史|设置/ })).toHaveLength(4);
    expect(screen.getByLabelText("传输中心")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "资源浏览器" }));
    expect(screen.getByLabelText("OBS 资源浏览器")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "任务历史" }));
    expect(screen.getByRole("heading", { name: "任务历史" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "资源浏览器" }));
    expect(screen.getByLabelText("OBS 资源浏览器")).toBeVisible();
  });

  it("opens the Windows-style menu with Alt+Space", async () => {
    const user = userEvent.setup();
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(<QueryClientProvider client={queryClient}><ThemeProvider><ToastProvider><AppShell /></ToastProvider></ThemeProvider></QueryClientProvider>);
    await user.keyboard("{Alt>} {/Alt}");
    expect(screen.getByRole("menu", { name: "窗口菜单" })).toBeVisible();
  });
});
