import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { useShellStore } from "@/app/shell-store";
import type { TaskSummary } from "@/lib/domain";
import { emptyStatistics } from "@/lib/domain";

const { clientMock } = vi.hoisted(() => ({
  clientMock: {
    listTasks: vi.fn(),
  },
}));

vi.mock("@/lib/tauri-client", () => ({ fileToolsClient: clientMock }));
vi.mock("@/components/shared/virtual-data-table", () => ({
  VirtualDataTable: ({ data, columns, onRowClick }: {
    data: TaskSummary[];
    columns: Array<{ cell?: unknown }>;
    onRowClick?: (task: TaskSummary) => void;
  }) => <div>{data.map((task) => <div key={task.id} data-testid={`task-row-${task.id}`}>
    <button type="button" onClick={() => onRowClick?.(task)}>{task.id}</button>
    {columns.map((column, index) => typeof column.cell === "function"
      ? <span key={index}>{column.cell({ row: { original: task } })}</span>
      : null)}
  </div>)}</div>,
}));

import { HistoryPage } from "@/features/history/history-page";

const taskBase = {
  schema_version: 1,
  created_at: "2026-08-12T00:00:00Z",
  started_at: null,
  finished_at: null,
  request: {
    schema_version: 1,
    operation: "copy",
    source: null,
    destination: null,
    recursive: false,
    dry_run: false,
    options: {},
    conflict_rule: { equal_content: "skip", different_content: "overwrite" },
  },
  concurrency: null,
  statistics: emptyStatistics,
  result: null,
  obsutil_version: null,
  next_event_sequence: 1,
  next_record_sequence: 1,
} satisfies Omit<TaskSummary, "id" | "operation" | "status" | "error">;

const failedTask: TaskSummary = {
  ...taskBase,
  id: "8ab6e26d-ea2a-49f0-8a8f-8d578c83c456",
  operation: "copy",
  status: "failed",
  error: { code: "FT_TIMEOUT", message: "timed out" },
};

const runningTask: TaskSummary = {
  ...taskBase,
  id: "004c56dc-ffae-4fb5-a859-c035ca1d37df",
  operation: "sync",
  status: "running",
  error: null,
};

const downloadTask: TaskSummary = {
  ...taskBase,
  id: "31b8a46e-a066-4db5-b43a-5183cb186106",
  operation: "copy",
  status: "succeeded",
  error: null,
  request: { ...taskBase.request, options: { task_intent: "browser_download" } },
  statistics: { ...emptyStatistics, processed: 1, discovered: 1, copied: 1, bytes: 2048, total_bytes: 4096 },
};

const cleanupTask: TaskSummary = {
  ...taskBase,
  id: "8992491a-24c0-42ca-83a2-ab4c31d9308d",
  operation: "delete",
  status: "succeeded",
  error: null,
  request: { ...taskBase.request, operation: "delete", options: { task_intent: "browser_cleanup", known_total_bytes: 128 } },
  statistics: { ...emptyStatistics, processed: 1, discovered: 1, deleted: 1, total_bytes: 128 },
};

describe("HistoryPage", () => {
  beforeEach(() => {
    localStorage.clear();
    clientMock.listTasks.mockReset().mockImplementation(async (_limit, filter) =>
      [failedTask, runningTask].filter((task) => !filter?.status || task.status === filter.status),
    );
    useShellStore.setState({ selectedTaskId: null, inspectorOpen: false });
  });

  it("restores persisted filters and task selection, then persists a new selection", async () => {
    localStorage.setItem("filetools.history.filter.v1", JSON.stringify({ status: "failed", query: "timeout" }));
    localStorage.setItem("filetools.history.selected-task.v1", failedTask.id);
    const user = userEvent.setup();
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(<QueryClientProvider client={queryClient}><HistoryPage /></QueryClientProvider>);

    expect(screen.getByRole("heading", { name: "任务历史" })).toBeVisible();
    expect(screen.queryByText("查看持久化任务、结果、活动与失败信息。")).not.toBeInTheDocument();
    expect(screen.getByLabelText("状态")).toHaveValue("failed");
    expect(screen.getByLabelText("搜索")).toHaveValue("timeout");
    expect(await screen.findByRole("button", { name: failedTask.id })).toBeVisible();
    expect(clientMock.listTasks).toHaveBeenCalledWith(100, { status: "failed", query: "timeout", before: null });
    expect(screen.queryByRole("button", { name: runningTask.id })).not.toBeInTheDocument();
    await waitFor(() => expect(useShellStore.getState().selectedTaskId).toBe(failedTask.id));

    await user.selectOptions(screen.getByLabelText("状态"), "running");
    await user.clear(screen.getByLabelText("搜索"));
    await user.click(await screen.findByRole("button", { name: runningTask.id }));

    await waitFor(() => expect(localStorage.getItem("filetools.history.selected-task.v1")).toBe(runningTask.id));
    expect(JSON.parse(localStorage.getItem("filetools.history.filter.v1") ?? "{}")).toEqual({ status: "running", query: "" });
  });

  it("loads the next page using the last task's full cursor and keeps the filter", async () => {
    const user = userEvent.setup();
    const rows = Array.from({ length: 100 }, (_, index) => ({ ...failedTask, id: `task-${index}` }));
    localStorage.setItem("filetools.history.filter.v1", JSON.stringify({ status: "failed", query: "样本" }));
    clientMock.listTasks.mockResolvedValueOnce(rows).mockResolvedValueOnce([failedTask]);
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(<QueryClientProvider client={client}><HistoryPage /></QueryClientProvider>);
    await user.click(await screen.findByRole("button", { name: "加载更多历史" }));
    expect(clientMock.listTasks).toHaveBeenLastCalledWith(100, {
      before: [failedTask.created_at, "task-99"], status: "failed", query: "样本",
    });
    expect(await screen.findByText("已加载 101 个任务。")).toBeVisible();
    expect(screen.queryByRole("button", { name: "加载更多历史" })).not.toBeInTheDocument();
  });

  it("defers the history request while hidden and preserves a newer selection when opened", async () => {
    localStorage.setItem("filetools.history.selected-task.v1", failedTask.id);
    useShellStore.setState({ selectedTaskId: runningTask.id, inspectorOpen: true });
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const view = render(<QueryClientProvider client={queryClient}><HistoryPage active={false} /></QueryClientProvider>);
    expect(clientMock.listTasks).not.toHaveBeenCalled();
    expect(useShellStore.getState().selectedTaskId).toBe(runningTask.id);
    view.rerender(<QueryClientProvider client={queryClient}><HistoryPage active /></QueryClientProvider>);
    await screen.findByTestId(`task-row-${runningTask.id}`);
    expect(useShellStore.getState().selectedTaskId).toBe(runningTask.id);
    expect(localStorage.getItem("filetools.history.selected-task.v1")).toBe(runningTask.id);
  });

  it("shows browser intent labels and suppresses deletion transfer bytes", async () => {
    clientMock.listTasks.mockResolvedValue([downloadTask, cleanupTask]);
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(<QueryClientProvider client={queryClient}><HistoryPage /></QueryClientProvider>);

    const downloadRow = await screen.findByTestId(`task-row-${downloadTask.id}`);
    expect(within(downloadRow).getByText("下载")).toBeVisible();
    expect(within(downloadRow).getByText("2 KB / 4 KB")).toBeVisible();

    const cleanupRow = screen.getByTestId(`task-row-${cleanupTask.id}`);
    expect(within(cleanupRow).getByText("清理杂项")).toBeVisible();
    expect(within(cleanupRow).getByText("—")).toBeVisible();
    expect(within(cleanupRow).queryByText(/0 B/u)).not.toBeInTheDocument();
  });

  it("shows the exact accepted total and distinguishes an unknown running total", async () => {
    const exactTask: TaskSummary = {
      ...runningTask,
      id: "e5e23042-736c-49bb-a20f-d22ef5c180c6",
      statistics: { ...emptyStatistics, discovered: 1_897 },
    };
    clientMock.listTasks.mockResolvedValue([exactTask, runningTask]);
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(<QueryClientProvider client={queryClient}><HistoryPage /></QueryClientProvider>);

    const exactRow = await screen.findByTestId(`task-row-${exactTask.id}`);
    expect(within(exactRow).getByText("0/1897")).toBeVisible();
    expect(within(screen.getByTestId(`task-row-${runningTask.id}`)).getByText("0/未知")).toBeVisible();
  });

  it("shows reconciled descendant totals for completed browser download and move tasks", async () => {
    const selectedPrefixCapacity = {
      schema_version: 1,
      engine: "aws_cli" as const,
      basis: "exact_item_count" as const,
      item_count: 1,
      large_mode: false,
      estimated_peak_memory_bytes: 0,
      required_bytes: 0,
      runtime_hard_reserve_bytes: 0,
      available_bytes: 0,
      sufficient: true,
      task_data_root: "D:\\FileTools\\transfer-data",
      breakdown: {
        manifest_bytes: 0,
        checkpoint_bytes: 0,
        sqlite_wal_bytes: 0,
        failure_detail_bytes: 0,
        obs_runtime_bytes: 0,
        safety_margin_bytes: 0,
      },
    };
    const completedDownload: TaskSummary = {
      ...downloadTask,
      statistics: { ...emptyStatistics, discovered: 13, processed: 13, copied: 13 },
      capacity: selectedPrefixCapacity,
    };
    const completedMove: TaskSummary = {
      ...taskBase,
      id: "54903b99-6a53-43d9-9bfa-f03c5eebfe96",
      operation: "move",
      status: "succeeded",
      error: null,
      request: { ...taskBase.request, operation: "move", recursive: true },
      statistics: { ...emptyStatistics, discovered: 1_966, processed: 1_966, moved: 1_966 },
      capacity: selectedPrefixCapacity,
    };
    clientMock.listTasks.mockResolvedValue([completedDownload, completedMove]);
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(<QueryClientProvider client={queryClient}><HistoryPage /></QueryClientProvider>);

    const downloadRow = await screen.findByTestId(`task-row-${completedDownload.id}`);
    expect(within(downloadRow).getByText("13/13")).toBeVisible();
    expect(within(screen.getByTestId(`task-row-${completedMove.id}`)).getByText("1966/1966")).toBeVisible();
  });
});
