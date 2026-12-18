import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { useShellStore } from "@/app/shell-store";
import { ThemeProvider } from "@/app/theme-provider";
import { ToastProvider } from "@/components/ui/toast";
import { emptyStatistics, type TaskSummary } from "@/lib/domain";

const { clientMock, windowMock } = vi.hoisted(() => ({
  clientMock: {
    listTasks: vi.fn(),
    requestCloseDecision: vi.fn(),
    cancelTasksAndExit: vi.fn(),
  },
  windowMock: {
    close: vi.fn(),
    minimize: vi.fn(),
    startDragging: vi.fn(),
    toggleMaximize: vi.fn(),
  },
}));

vi.mock("@/lib/tauri-client", () => ({ fileToolsClient: clientMock }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => windowMock,
}));

import { Titlebar } from "@/components/shell/titlebar";

const runningTask: TaskSummary = {
  schema_version: 1,
  id: "8ab6e26d-ea2a-49f0-8a8f-8d578c83c456",
  operation: "copy",
  status: "running",
  created_at: "2026-08-13T00:00:00Z",
  started_at: "2026-08-13T00:00:01Z",
  finished_at: null,
  request: { schema_version: 1, operation: "copy", source: null, destination: null, recursive: false, dry_run: false, options: {}, conflict_rule: { equal_content: "skip", different_content: "overwrite" } },
  concurrency: null,
  statistics: emptyStatistics,
  result: null,
  error: null,
  obsutil_version: null,
  next_event_sequence: 1,
  next_record_sequence: 1,
};

describe("Titlebar", () => {
  beforeEach(() => {
    useShellStore.setState({ activePage: "browser", theme: "system" });
    clientMock.listTasks.mockReset().mockResolvedValue([runningTask]);
    clientMock.requestCloseDecision.mockReset().mockResolvedValue({ hasActiveTasks: true });
    clientMock.cancelTasksAndExit.mockReset();
    windowMock.close.mockReset().mockResolvedValue(undefined);
    windowMock.minimize.mockReset().mockResolvedValue(undefined);
    windowMock.startDragging.mockReset().mockResolvedValue(undefined);
    windowMock.toggleMaximize.mockReset().mockResolvedValue(undefined);
  });

  it("shows normalized feedback when closing without active tasks fails", async () => {
    clientMock.listTasks.mockResolvedValue([]);
    windowMock.close.mockRejectedValue({ code: "FT_TIMEOUT", message: "window close timed out" });
    const user = userEvent.setup();
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(<QueryClientProvider client={queryClient}><ThemeProvider><ToastProvider><Titlebar /></ToastProvider></ThemeProvider></QueryClientProvider>);

    await waitFor(() => expect(screen.getByLabelText("运行中任务 0 个")).toBeVisible());
    await user.click(screen.getByRole("button", { name: "关闭" }));

    await waitFor(() => expect(windowMock.close).toHaveBeenCalledOnce());
    expect(clientMock.requestCloseDecision).not.toHaveBeenCalled();
    expect(await screen.findByText("关闭应用失败")).toBeVisible();
    expect(screen.getByText("window close timed out")).toBeVisible();
    expect(screen.getByRole("button", { name: "关闭" })).toBeEnabled();
  });

  it("shows normalized dialog and toast feedback when the close decision fails", async () => {
    clientMock.requestCloseDecision.mockRejectedValue({ code: "FT_TIMEOUT", message: "close decision timed out" });
    const user = userEvent.setup();
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(<QueryClientProvider client={queryClient}><ThemeProvider><ToastProvider><Titlebar /></ToastProvider></ThemeProvider></QueryClientProvider>);

    await waitFor(() => expect(screen.getByLabelText("运行中任务 1 个")).toBeVisible());
    await user.click(screen.getByRole("button", { name: "关闭" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("close decision timed out");
    expect(screen.getByText("关闭应用失败")).toBeVisible();
    expect(screen.getAllByText("close decision timed out")).toHaveLength(2);
    expect(screen.getByRole("button", { name: "取消任务并退出" })).toBeEnabled();
    expect(windowMock.close).not.toHaveBeenCalled();
  });

  it("restores the close action and shows feedback when cancel-and-exit fails", async () => {
    clientMock.cancelTasksAndExit.mockRejectedValue({ code: "FT_TIMEOUT", message: "shutdown timed out" });
    const user = userEvent.setup();
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(<QueryClientProvider client={queryClient}><ThemeProvider><ToastProvider><Titlebar /></ToastProvider></ThemeProvider></QueryClientProvider>);

    await waitFor(() => expect(screen.getByLabelText("运行中任务 1 个")).toBeVisible());
    await user.click(screen.getByRole("button", { name: "关闭" }));
    await user.click(await screen.findByRole("button", { name: "取消任务并退出" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("shutdown timed out");
    expect(screen.getByRole("button", { name: "取消任务并退出" })).toBeEnabled();
    expect(screen.getByText("关闭应用失败")).toBeVisible();
  });
});
