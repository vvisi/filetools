import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { useShellStore } from "@/app/shell-store";
import { ToastProvider } from "@/components/ui/toast";
import { taskQueryKeys } from "@/features/tasks/task-queries";
import { emptyStatistics, type Preflight, type TaskEvent, type TaskRecord, type TaskSummary } from "@/lib/domain";
import { formatDateTime } from "@/lib/formatters";

const { clientMock } = vi.hoisted(() => ({
  clientMock: {
    getTask: vi.fn(),
    getTaskRecords: vi.fn(),
    getTaskEvents: vi.fn(),
    cancelTask: vi.fn(),
    retryTask: vi.fn(),
    retryTaskRecord: vi.fn(),
    retryFailedTaskRecords: vi.fn(),
    resumeTask: vi.fn(),
    confirmPreflight: vi.fn(),
    createTask: vi.fn(),
    exportTask: vi.fn(),
  },
}));

vi.mock("@/lib/tauri-client", () => ({ fileToolsClient: clientMock }));

import { TaskInspector } from "@/components/shell/task-inspector";

const taskRequest = {
  schema_version: 1,
  operation: "copy" as const,
  source: { storage: "local" as const, location: { root: "C:\\Data", path: "C:\\Data\\source" } },
  destination: { storage: "obs" as const, location: "s3://bucket/target", scope: { profile_id: null, endpoint: null, boundary: "s3://bucket/" } },
  recursive: true,
  dry_run: false,
  options: { resume_supported: true },
  conflict_rule: { equal_content: "skip", different_content: "overwrite" },
};

const runningTask: TaskSummary = {
  schema_version: 1,
  id: "8ab6e26d-ea2a-49f0-8a8f-8d578c83c456",
  operation: "copy",
  status: "running",
  created_at: "2026-08-12T00:00:00Z",
  started_at: "2026-08-12T00:00:01Z",
  finished_at: null,
  request: taskRequest,
  concurrency: null,
  statistics: { ...emptyStatistics, discovered: 8, processed: 3, bytes: 4096, duration_ms: 2000, speed_bytes_per_second: 2048, failed: 1, retries: 2 },
  result: null,
  error: null,
  obsutil_version: "5.0.5",
  next_event_sequence: 3,
  next_record_sequence: 3,
};

const failedTask: TaskSummary = {
  ...runningTask,
  status: "failed",
  finished_at: "2026-08-12T00:02:00Z",
  error: { code: "FT_TIMEOUT", message: "operation timed out at \\\\?\\C:\\Data\\source" },
};

const syncTask: TaskSummary = {
  ...runningTask,
  operation: "sync",
  status: "succeeded",
  finished_at: "2026-08-12T00:02:00Z",
  request: { ...taskRequest, operation: "sync" },
  statistics: {
    ...emptyStatistics,
    discovered: 9,
    processed: 7,
    copied: 4,
    skipped: 3,
    failed: 2,
    retries: 1,
    bytes: 4096,
    total_bytes: 8192,
    duration_ms: 2000,
    speed_bytes_per_second: 2048,
  },
};

const downloadTask: TaskSummary = {
  ...runningTask,
  id: "31b8a46e-a066-4db5-b43a-5183cb186106",
  status: "succeeded",
  finished_at: "2026-08-12T00:02:00Z",
  request: {
    ...taskRequest,
    source: { storage: "obs", location: "s3://bucket/report.csv", scope: { profile_id: null, endpoint: null, boundary: "s3://bucket/" } },
    destination: { storage: "local", location: { root: "C:\\Downloads", path: "C:\\Downloads" } },
    recursive: false,
    options: { task_intent: "browser_download", known_total_bytes: 2048 },
  },
  statistics: { ...emptyStatistics, discovered: 1, processed: 1, copied: 1, bytes: 2048, total_bytes: 2048 },
};

const moveTask: TaskSummary = {
  ...runningTask,
  id: "7ed20e38-20ed-4df7-a17d-a73863a45548",
  operation: "move",
  status: "succeeded",
  finished_at: "2026-08-12T00:02:00Z",
  request: { ...taskRequest, operation: "move", options: { known_total_bytes: 4096 } },
  statistics: { ...emptyStatistics, discovered: 1, processed: 1, moved: 1, bytes: 3072, total_bytes: 4096 },
};

const cleanupTask: TaskSummary = {
  ...runningTask,
  id: "8992491a-24c0-42ca-83a2-ab4c31d9308d",
  operation: "delete",
  status: "succeeded",
  finished_at: "2026-08-12T00:02:00Z",
  request: {
    ...taskRequest,
    operation: "delete",
    destination: null,
    recursive: false,
    options: { task_intent: "browser_cleanup", known_total_bytes: 128 },
  },
  statistics: { ...emptyStatistics, discovered: 1, processed: 1, deleted: 1, total_bytes: 128 },
};

const firstRecord: TaskRecord = {
  schema_version: 1,
  id: 1,
  task_id: runningTask.id,
  timestamp: "2026-08-12T00:00:10Z",
  kind: "transfer_item",
  data: {
    operation: "copy",
    source: "C:\\Data\\source\\a.txt",
    destination: "s3://bucket/target/a.txt",
    name: "a.txt",
    status: "succeeded",
    bytes: 1024,
    message: "upload succeed",
    attempt: 1,
  },
};

const secondRecord: TaskRecord = {
  ...firstRecord,
  id: 2,
  timestamp: "2026-08-12T00:00:11Z",
  data: {
    operation: "copy",
    source: "C:\\Data\\source\\b.txt",
    destination: "s3://bucket/target/b.txt",
    name: "b.txt",
    status: "skipped",
    bytes: 2048,
    message: "same content",
    attempt: 1,
  },
};

const failedRecord: TaskRecord = {
  ...firstRecord,
  id: 3,
  timestamp: "2026-08-12T00:00:12Z",
  data: {
    operation: "copy",
    source: "C:\\Data\\source\\c.txt",
    destination: "s3://bucket/target/c.txt",
    name: "c.txt",
    status: "failed",
    bytes: 512,
    message: "request timed out",
    attempt: 2,
  },
};

const requestFailureRecord: TaskRecord = {
  ...failedRecord,
  id: 4,
  timestamp: "2026-08-12T00:00:13Z",
  data: {
    operation: "copy",
    source: "C:\\Data\\source",
    destination: "s3://bucket/target/",
    name: "source",
    status: "failed",
    bytes: null,
    message: "AWS CLI emitted an invalid S3 item location",
    attempt: 1,
    recursive: true,
  },
};

const legacyFailedRecord: TaskRecord = {
  ...failedRecord,
  id: 5,
  timestamp: "2026-08-12T00:00:14Z",
  data: {
    source: "C:\\Data\\source\\legacy.txt",
    destination: "s3://bucket/target/legacy.txt",
    status: "failed",
    error: "legacy failure",
  },
};

const statisticsTask: TaskSummary = {
  ...runningTask,
  operation: "statistics",
  status: "succeeded",
  finished_at: "2026-08-12T00:00:03Z",
  request: {
    ...taskRequest,
    operation: "statistics",
    destination: null,
  },
  statistics: { ...emptyStatistics, discovered: 5, processed: 5, bytes: 7168, duration_ms: 1250 },
  result: {
    path: "C:\\Data\\source",
    scanned_roots: 1,
    files: 5,
    directories: 2,
    bytes: 7168,
    duration_ms: 1250,
    access_errors: 1,
    reparse_skips: 2,
    extensions: {
      ".txt": { count: 3, bytes: 3072 },
      ".log": { count: 1, bytes: 4096 },
      "（无扩展名）": { count: 1, bytes: 0 },
    },
  },
};

const firstEvent: TaskEvent = {
  schema_version: 1,
  id: 1,
  task_id: runningTask.id,
  timestamp: "2026-08-12T00:00:02Z",
  kind: "progress",
  phase: "copying",
  message: "copy started from \\\\?\\C:\\Data\\source",
  statistics: runningTask.statistics,
  error: { code: "FT_TARGET_CONFLICT", message: "cannot write \\\\?\\UNC\\server\\share\\target" },
};

const liveEvent: TaskEvent = {
  ...firstEvent,
  id: 2,
  timestamp: "2026-08-12T00:00:12Z",
  message: "copy continued",
};

const preflight: Preflight = {
  id: "b72adfd1-1d2b-497c-a4b2-c2f74914a4bb",
  normalized_request: taskRequest,
  impact: { item_count: 8, byte_count: 4096, description: "Retry 8 files" },
  concurrency: {
    policy_version: 2,
    cpu_threads: 8,
    mode: "automatic",
    recommended: { task_slots: 1, filesystem_copy_workers: 4, filesystem_stats_workers: 4, hash_workers: 2, aws_s3_max_concurrent_requests: 8 },
    overrides: { filesystem_workers: null, aws_s3_max_concurrent_requests: null },
    resolved: { task_slots: 1, filesystem_copy_workers: 4, filesystem_stats_workers: 4, hash_workers: 2, aws_s3_max_concurrent_requests: 8 },
  },
  digest: "digest",
  confirmation_required: true,
  expires_at: "2026-08-12T00:05:00Z",
};

const capacity = {
  schema_version: 1,
  engine: "local" as const,
  basis: "large_scale_minimum" as const,
  item_count: 100_000,
  large_mode: true,
  estimated_peak_memory_bytes: 64 * 1024 * 1024,
  required_bytes: 10 * 1024 * 1024 * 1024,
  runtime_hard_reserve_bytes: 512 * 1024 * 1024,
  available_bytes: 20 * 1024 * 1024 * 1024,
  sufficient: true,
  task_data_root: "\\\\?\\D:\\Filetools\\transfer-data",
  breakdown: {
    manifest_bytes: 20 * 1024 * 1024,
    checkpoint_bytes: 4 * 1024 * 1024,
    sqlite_wal_bytes: 16 * 1024 * 1024,
    failure_detail_bytes: 8 * 1024 * 1024,
    obs_runtime_bytes: 0,
    safety_margin_bytes: 9_952 * 1024 * 1024,
  },
};

const recoverableTask: TaskSummary = {
  ...failedTask,
  status: "recoverable",
  capacity,
  transfer: {
    schema_version: 1,
    health: "recoverable",
    generation_id: "99999999-9999-4999-8999-999999999999",
    segment_sequence: 7,
    checkpoint_revision: 3,
    committed_segments: 2,
    manifest_entries: 100_000,
    manifest_compressed_bytes: 20 * 1024 * 1024,
    sqlite_bytes: 16 * 1024 * 1024,
    obs_checkpoint_bytes: 0,
    obs_report_bytes: 0,
    runtime_scan_truncated: false,
    queue_high_water: 64,
    available_capacity_bytes: 20 * 1024 * 1024 * 1024,
    required_reserve_bytes: 512 * 1024 * 1024,
    recovery_count: 2,
    last_progress_at: "2026-08-12T00:01:59Z",
    sampled_at: "2026-08-12T00:02:00Z",
  },
};

const resumePreflight: Preflight = {
  ...preflight,
  id: "77777777-7777-4777-8777-777777777777",
  impact: { item_count: 100_000, byte_count: null, description: "从安全 checkpoint 继续传输" },
  capacity,
  checks: [
    { key: "task_data_root", label: "任务数据目录", status: "pass", detail: "D:\\Filetools\\transfer-data" },
    { key: "capacity", label: "磁盘容量", status: "pass", detail: "满足任务预留与运行时硬保留" },
    { key: "checkpoint", label: "Checkpoint 有效性", status: "pass", detail: "revision 3 与请求摘要匹配" },
  ],
};

function renderInspector(task: TaskSummary) {
  clientMock.getTask.mockResolvedValue(task);
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  useShellStore.setState({ selectedTaskId: task.id, inspectorOpen: true });
  return {
    queryClient,
    ...render(<QueryClientProvider client={queryClient}><ToastProvider><TaskInspector /></ToastProvider></QueryClientProvider>),
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((promiseResolve) => {
    resolve = promiseResolve;
  });
  return { promise, resolve };
}

describe("TaskInspector", () => {
  it("shows indeterminate local progress and keeps it visible on the results tab", async () => {
    const user = userEvent.setup();
    renderInspector({
      ...runningTask,
      capacity,
      request: { ...taskRequest, destination: { storage: "local", location: { root: "D:\\Copy", path: "D:\\Copy\\target" } } },
    });
    const panel = await screen.findByRole("progressbar");
    expect(panel).not.toHaveAttribute("aria-valuenow");
    expect(screen.getByText(/已发现 8 项/u)).toBeVisible();
    expect(screen.queryByText(/预检容量|数据目录/u)).not.toBeInTheDocument();
    await user.click(screen.getByRole("tab", { name: "结果" }));
    expect(panel).toBeVisible();
  });

  beforeEach(() => {
    localStorage.clear();
    for (const mock of Object.values(clientMock)) mock.mockReset();
    clientMock.getTaskRecords.mockImplementation((_taskId: string, after: number) => Promise.resolve(after === 0 ? { items: [firstRecord], next_after: 1 } : { items: [secondRecord], next_after: null }));
    clientMock.getTaskEvents.mockResolvedValue({ items: [firstEvent], next_after: null });
    clientMock.cancelTask.mockResolvedValue({ ...runningTask, status: "cancelled" });
  });

  it("shows live metrics, pages results, merges live activity, and cancels active tasks", async () => {
    const user = userEvent.setup();
    const writeText = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);
    const { queryClient } = renderInspector(runningTask);
    act(() => {
      queryClient.setQueryData(taskQueryKeys.list(10), [runningTask, failedTask]);
      queryClient.setQueryData(taskQueryKeys.list(500), [failedTask, runningTask]);
    });

    expect(await screen.findByText(/已处理 3 项/u)).toBeVisible();
    expect(screen.queryByText(runningTask.id)).not.toBeInTheDocument();
    await user.click(screen.getByRole("tab", { name: "结果" }));
    const firstRow = (await screen.findByText("a.txt")).closest("li");
    expect(firstRow).not.toBeNull();
    await user.click(within(firstRow!).getByText(/文件详情/u));
    expect(screen.getByText("C:\\Data\\source\\a.txt")).toBeVisible();
    expect(screen.getByText("s3://bucket/target/a.txt")).toBeVisible();
    expect(screen.getByText(formatDateTime(firstRecord.timestamp))).toBeVisible();
    expect(within(firstRow!).getByText("成功")).toBeVisible();
    expect(within(firstRow!).getByText(/1 KB/u)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "加载更多结果" }));
    expect(await screen.findByText("b.txt")).toBeVisible();
    expect(screen.getByText("已跳过")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "复制全部可见" }));
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining("文件: b.txt"));
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining("状态: 已跳过"));
    expect(writeText).not.toHaveBeenCalledWith(expect.stringContaining('"destination"'));

    await user.click(screen.getByRole("tab", { name: "活动" }));
    expect(await screen.findByText("正在复制")).toBeVisible();
    expect(screen.getByRole("tabpanel")).not.toHaveTextContent(/[a-z]/iu);
    act(() => queryClient.setQueryData(["tasks", runningTask.id, "events"], [liveEvent]));
    expect(await screen.findByText(formatDateTime(liveEvent.timestamp))).toBeVisible();
    await user.click(screen.getByRole("button", { name: "复制可见活动" }));
    const copiedActivity = writeText.mock.calls.at(-1)?.[0] ?? "";
    expect(copiedActivity).toContain("正在复制");
    expect(copiedActivity).toContain(formatDateTime(liveEvent.timestamp));
    expect(copiedActivity).not.toMatch(/[a-z]/iu);

    await user.click(screen.getByRole("button", { name: "取消任务" }));
    await waitFor(() => expect(clientMock.cancelTask).toHaveBeenCalledWith(runningTask.id));
    await waitFor(() => {
      expect(queryClient.getQueryData<TaskSummary[]>(taskQueryKeys.list(10))?.find((item) => item.id === runningTask.id)?.status).toBe("cancelled");
      expect(queryClient.getQueryData<TaskSummary[]>(taskQueryKeys.list(500))?.find((item) => item.id === runningTask.id)?.status).toBe("cancelled");
      expect(queryClient.getQueryData<TaskSummary>(taskQueryKeys.detail(runningTask.id))?.status).toBe("cancelled");
    });
    expect(queryClient.getQueryState(taskQueryKeys.all)).toBeUndefined();
  });

  it("keeps live activity received before the initial history page resolves", async () => {
    const eventsPage = deferred<{ items: TaskEvent[]; next_after: number | null }>();
    clientMock.getTaskEvents.mockReturnValue(eventsPage.promise);
    const user = userEvent.setup();
    const { queryClient } = renderInspector(runningTask);

    await waitFor(() => expect(clientMock.getTaskEvents).toHaveBeenCalledWith(runningTask.id, 0, 100));
    act(() => {
      queryClient.setQueryData(taskQueryKeys.events(runningTask.id), [liveEvent]);
    });
    await user.click(await screen.findByRole("tab", { name: "活动" }));
    expect(screen.getByText("正在加载任务活动")).toBeVisible();

    await act(async () => {
      eventsPage.resolve({ items: [firstEvent], next_after: null });
      await eventsPage.promise;
    });

    expect(await screen.findByText(formatDateTime(liveEvent.timestamp))).toBeVisible();
    expect(screen.queryByText(formatDateTime(firstEvent.timestamp))).not.toBeInTheDocument();
  });

  it("does not load details while collapsed and disables repeat cancellation while cancelling", async () => {
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    useShellStore.setState({ selectedTaskId: runningTask.id, inspectorOpen: false });
    const view = render(<QueryClientProvider client={queryClient}><ToastProvider><TaskInspector /></ToastProvider></QueryClientProvider>);

    await act(async () => undefined);
    expect(clientMock.getTask).not.toHaveBeenCalled();
    expect(clientMock.getTaskRecords).not.toHaveBeenCalled();
    expect(clientMock.getTaskEvents).not.toHaveBeenCalled();

    clientMock.getTask.mockResolvedValue({ ...runningTask, status: "cancelling" });
    act(() => useShellStore.getState().setInspectorOpen(true));
    expect(await screen.findByText("取消中")).toBeVisible();
    expect(screen.queryByRole("button", { name: "取消任务" })).not.toBeInTheDocument();
    view.unmount();
  });

  it("creates retries only after a fresh preflight and one-time confirmation", async () => {
    const user = userEvent.setup();
    const createdTask = { ...runningTask, id: "43b2bf3c-005d-4c10-bdf1-41c5da0b5ba8", status: "queued" as const };
    clientMock.retryTask.mockResolvedValue(preflight);
    clientMock.confirmPreflight.mockResolvedValue({ token: "one-time", preflight_id: preflight.id, digest: preflight.digest, session_digest: "session", expires_at: preflight.expires_at });
    clientMock.createTask.mockResolvedValue(createdTask);
    const { queryClient } = renderInspector(failedTask);
    clientMock.getTask.mockImplementation((taskId: string) => Promise.resolve(taskId === createdTask.id ? createdTask : failedTask));
    act(() => {
      queryClient.setQueryData(taskQueryKeys.list(25), [failedTask]);
      queryClient.setQueryData(taskQueryKeys.list(500), [runningTask, failedTask]);
    });

    expect(await screen.findByText(/连接超时/u)).toBeVisible();
    await user.click(await screen.findByRole("button", { name: "重试任务" }));
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();

    await waitFor(() => expect(clientMock.retryTask).toHaveBeenCalledWith(failedTask.id));
    expect(clientMock.confirmPreflight).toHaveBeenCalledWith(preflight.id);
    expect(clientMock.createTask).toHaveBeenCalledWith(preflight.id, "one-time");
    await waitFor(() => expect(useShellStore.getState().selectedTaskId).toBe(createdTask.id));
    expect(queryClient.getQueryData<TaskSummary[]>(taskQueryKeys.list(25))?.map((item) => item.id)).toEqual([createdTask.id, failedTask.id]);
    expect(queryClient.getQueryData<TaskSummary[]>(taskQueryKeys.list(500))?.map((item) => item.id)).toEqual([createdTask.id, runningTask.id, failedTask.id]);
    expect(queryClient.getQueryData<TaskSummary>(taskQueryKeys.detail(createdTask.id))).toEqual(createdTask);
    expect(queryClient.getQueryState(taskQueryKeys.all)).toBeUndefined();
  });

  it("uses the task total for overview, health, activity, and copied live progress", async () => {
    const user = userEvent.setup();
    const writeText = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);
    const exactTask: TaskSummary = {
      ...runningTask,
      statistics: {
        ...emptyStatistics,
        discovered: 1_897,
        bytes: 3_072,
        total_bytes: 4_096,
      },
      capacity: {
        ...capacity,
        basis: "exact_item_count",
        item_count: 1_897,
        large_mode: false,
      },
      transfer: recoverableTask.transfer,
    };
    clientMock.getTaskEvents.mockResolvedValue({
      items: [{
        ...firstEvent,
        error: null,
        statistics: {
          ...exactTask.statistics,
          discovered: 2_073,
          processed: 5,
        },
      }],
      next_after: null,
    });
    renderInspector(exactTask);

    const overview = await screen.findByLabelText("任务统计");
    expect(screen.getByText("0 / 1897 项")).toBeVisible();
    expect(within(overview).getByText("3 KB")).toBeVisible();
    expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuenow", "0");
    expect(screen.queryByRole("region", { name: "传输健康与容量" })).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "复制摘要" }));
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining("文件: 0/1897"));
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining("字节 75%"));

    await user.click(screen.getByRole("tab", { name: "活动" }));
    expect(await screen.findByText(/已处理 5 项/u)).toBeVisible();
    expect(screen.getByRole("tabpanel")).not.toHaveTextContent("2073");
  });

  it("shows bounded transfer health and resumes only after backend checks and confirmation", async () => {
    const user = userEvent.setup();
    const resumedTask = {
      ...runningTask,
      id: "66666666-6666-4666-8666-666666666666",
      status: "queued" as const,
      capacity,
    };
    clientMock.resumeTask.mockResolvedValue(resumePreflight);
    clientMock.confirmPreflight.mockResolvedValue({
      token: "resume-once",
      preflight_id: resumePreflight.id,
      digest: resumePreflight.digest,
      session_digest: "session",
      expires_at: resumePreflight.expires_at,
    });
    clientMock.createTask.mockResolvedValue(resumedTask);
    renderInspector(recoverableTask);

    expect(await screen.findByText("可恢复")).toBeVisible();
    expect(screen.getByLabelText("任务检查器")).not.toHaveTextContent(/transfer-data|任务数据目录|预检容量|99999999-|运行时/u);
    expect(screen.queryByRole("button", { name: "重试任务" })).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "恢复任务" }));
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();

    expect(clientMock.resumeTask).toHaveBeenCalledWith(recoverableTask.id);
    expect(clientMock.confirmPreflight).toHaveBeenCalledWith(resumePreflight.id);
    expect(clientMock.createTask).toHaveBeenCalledWith(resumePreflight.id, "resume-once");
  });

  it("retries one failed result through a fresh preflight without retrying the whole task", async () => {
    const user = userEvent.setup();
    const singlePreflight: Preflight = {
      ...preflight,
      id: "4a8be419-f3ee-43ae-93af-d7623603899e",
      normalized_request: {
        ...taskRequest,
        source: { storage: "local", location: { root: "C:\\Data", path: "C:\\Data\\source\\c.txt" } },
        destination: { storage: "obs", location: "s3://bucket/target/c.txt", scope: taskRequest.destination.scope },
        recursive: false,
        options: { retry_parent_task_id: failedTask.id, retry_record_id: failedRecord.id },
      },
      impact: { item_count: 1, byte_count: null, description: "复制一个失败文件" },
    };
    const createdTask = {
      ...runningTask,
      id: "ac09cafb-d6ee-49cc-9b78-2401589248ed",
      status: "queued" as const,
      request: singlePreflight.normalized_request,
    };
    clientMock.getTaskRecords.mockResolvedValue({ items: [firstRecord, failedRecord], next_after: null });
    clientMock.retryTaskRecord.mockResolvedValue(singlePreflight);
    clientMock.confirmPreflight.mockResolvedValue({ token: "one-file", preflight_id: singlePreflight.id, digest: singlePreflight.digest, session_digest: "session", expires_at: singlePreflight.expires_at });
    clientMock.createTask.mockResolvedValue(createdTask);
    renderInspector(failedTask);

    await user.click(await screen.findByRole("tab", { name: "结果" }));
    expect(screen.queryByRole("button", { name: "重试此文件 a.txt" })).not.toBeInTheDocument();
    await user.click(await screen.findByRole("button", { name: "重试此文件 c.txt" }));
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();

    expect(clientMock.retryTaskRecord).toHaveBeenCalledWith(failedTask.id, failedRecord.id);
    expect(clientMock.retryTask).not.toHaveBeenCalled();
    expect(clientMock.confirmPreflight).toHaveBeenCalledWith(singlePreflight.id);
    expect(clientMock.createTask).toHaveBeenCalledWith(singlePreflight.id, "one-file");
    await waitFor(() => expect(useShellStore.getState().selectedTaskId).toBe(createdTask.id));
  });

  it("shows a localized hint for known error codes in the failure banner", async () => {
    const ioTask: TaskSummary = {
      ...failedTask,
      error: { code: "FT_IO_ERROR", message: "数据错误(循环冗余检查)。 (os error 23)" },
    };
    renderInspector(ioTask);

    expect(await screen.findByRole("alert")).toHaveTextContent(/循环冗余检查/u);
    expect(screen.queryByText("FT_IO_ERROR")).not.toBeInTheDocument();
  });

  it("renders the failure banner without a hint for unknown error codes", async () => {
    renderInspector(failedTask);

    expect(await screen.findByText(/连接超时/u)).toBeVisible();
    expect(screen.queryByText(/chkdsk/)).not.toBeInTheDocument();
    expect(screen.queryByText(/operation timed out/)).not.toBeInTheDocument();
  });

  it("loads effective failures from the backend and retries them with only the task id", async () => {
    const user = userEvent.setup();
    const failedPreflight: Preflight = {
      ...preflight,
      id: "8d7719d2-54db-4478-a60b-56ec9393fc59",
      normalized_request: {
        ...taskRequest,
        source: null,
        destination: null,
        recursive: false,
        options: { retry_parent_task_id: failedTask.id },
        batch_items: [{
          source: { storage: "local", location: { root: "C:\\Data", path: "C:\\Data\\source\\c.txt" } },
          destination: { storage: "obs", location: "s3://bucket/target/c.txt", scope: taskRequest.destination.scope },
          recursive: false,
          options: {},
        }],
      },
      impact: { item_count: 1, byte_count: null, description: "重试 1 个当前失败项" },
    };
    const createdTask = { ...runningTask, id: "c14990b0-d078-4dc8-b3d1-70922d4f1f0e", status: "queued" as const, request: failedPreflight.normalized_request };
    clientMock.getTaskRecords.mockImplementation((_taskId: string, _after: number, _limit: number, options?: { failed?: boolean; retryable?: boolean }) => Promise.resolve({
      items: options?.retryable
        ? [failedRecord, legacyFailedRecord]
        : options?.failed
          ? [failedRecord, requestFailureRecord, legacyFailedRecord]
          : [firstRecord, failedRecord],
      next_after: null,
    }));
    clientMock.retryFailedTaskRecords.mockResolvedValue(failedPreflight);
    clientMock.confirmPreflight.mockResolvedValue({ token: "failed-items", preflight_id: failedPreflight.id, digest: failedPreflight.digest, session_digest: "session", expires_at: failedPreflight.expires_at });
    clientMock.createTask.mockResolvedValue(createdTask);
    renderInspector(failedTask);

    await user.click(await screen.findByRole("tab", { name: "结果" }));
    await user.click(await screen.findByRole("button", { name: "失败" }));
    await waitFor(() => expect(clientMock.getTaskRecords).toHaveBeenCalledWith(failedTask.id, 0, 100, { failed: true }));
    expect(clientMock.getTaskRecords).toHaveBeenCalledWith(failedTask.id, 0, 100, { retryable: true });
    expect(screen.queryByText("a.txt")).not.toBeInTheDocument();
    expect(await screen.findByText("c.txt")).toBeVisible();
    expect(screen.queryByText(/AWS CLI emitted/u)).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "重试此文件 source" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "重试此文件 C:\\Data\\source\\legacy.txt" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "重试此文件 c.txt" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "重试失败项" }));
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();

    expect(clientMock.retryFailedTaskRecords).toHaveBeenCalledWith(failedTask.id);
    expect(clientMock.retryTaskRecord).not.toHaveBeenCalled();
    expect(clientMock.confirmPreflight).toHaveBeenCalledWith(failedPreflight.id);
    expect(clientMock.createTask).toHaveBeenCalledWith(failedPreflight.id, "failed-items");
  });

  it("pages retryable authority until every visible failure candidate is covered", async () => {
    const visibleFailure = { ...failedRecord, id: 301 };
    const firstRetryable = { ...failedRecord, id: 101 };
    const secondRetryable = { ...failedRecord, id: 201 };
    clientMock.getTaskRecords.mockImplementation((_taskId: string, after: number, _limit: number, options?: { retryable?: boolean }) => {
      if (!options?.retryable) return Promise.resolve({ items: [visibleFailure], next_after: null });
      if (after === 0) return Promise.resolve({ items: [firstRetryable], next_after: 101 });
      if (after === 101) return Promise.resolve({ items: [secondRetryable], next_after: 201 });
      if (after === 201) return Promise.resolve({ items: [visibleFailure], next_after: null });
      return Promise.reject(new Error(`unexpected retryable cursor ${after}`));
    });
    const user = userEvent.setup();
    renderInspector(failedTask);

    await user.click(await screen.findByRole("tab", { name: "结果" }));
    expect(await screen.findByRole("button", { name: "重试此文件 c.txt" })).toBeVisible();
    await waitFor(() => {
      const cursors = clientMock.getTaskRecords.mock.calls
        .filter((call) => call[3]?.retryable === true)
        .map((call) => call[1]);
      expect(cursors).toEqual([0, 101, 201]);
    });
  });

  it("does not query retryable authority while item retry is disabled", async () => {
    clientMock.getTaskRecords.mockResolvedValue({ items: [failedRecord], next_after: 3 });
    const user = userEvent.setup();
    renderInspector(runningTask);

    await user.click(await screen.findByRole("tab", { name: "结果" }));
    expect(await screen.findByText("c.txt")).toBeVisible();
    expect(clientMock.getTaskRecords.mock.calls.some((call) => call[3]?.retryable === true)).toBe(false);
    expect(screen.queryByRole("button", { name: "重试此文件 c.txt" })).not.toBeInTheDocument();
  });

  it("does not offer bulk retry when historical failures are superseded", async () => {
    const user = userEvent.setup();
    const supersededTask: TaskSummary = {
      ...failedTask,
      status: "succeeded",
      statistics: { ...failedTask.statistics, failed: 1 },
    };
    const laterSuccess: TaskRecord = {
      ...failedRecord,
      id: 4,
      timestamp: "2026-08-12T00:00:13Z",
      data: {
        operation: "copy",
        source: "C:\\Data\\source\\c.txt",
        destination: "s3://bucket/target/c.txt",
        name: "c.txt",
        status: "succeeded",
        bytes: 512,
        message: "request timed out",
        attempt: 2,
      },
    };
    clientMock.getTaskRecords.mockImplementation((_taskId: string, _after: number, _limit: number, options?: { retryable?: boolean }) => Promise.resolve({
      items: options?.retryable ? [] : [failedRecord, laterSuccess],
      next_after: null,
    }));
    renderInspector(supersededTask);

    await user.click(await screen.findByRole("tab", { name: "结果" }));
    await waitFor(() => expect(clientMock.getTaskRecords).toHaveBeenCalledWith(supersededTask.id, 0, 100, { retryable: true }));
    expect(screen.queryByRole("button", { name: "重试失败项" })).not.toBeInTheDocument();
  });

  it("renders FileStats-compatible statistics without raw JSON", async () => {
    const user = userEvent.setup();
    const writeText = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);
    clientMock.getTaskRecords.mockResolvedValue({ items: [], next_after: null });
    const view = renderInspector(statisticsTask);

    await user.click(await screen.findByRole("tab", { name: "结果" }));
    expect(await screen.findByText("汇总统计结果")).toBeVisible();
    expect(screen.getByText("扫描目录数")).toBeVisible();
    expect(screen.getByText("文件总数")).toBeVisible();
    expect(screen.getByText("目录总数")).toBeVisible();
    expect(screen.getAllByText("总大小")).toHaveLength(3);
    expect(screen.getByText("总耗时")).toBeVisible();
    expect(screen.getByText("访问错误")).toBeVisible();
    expect(screen.getByText("跳过的链接和重解析点")).toBeVisible();
    expect(screen.getByText("文件格式统计")).toBeVisible();
    expect(screen.getByText(".txt")).toBeVisible();
    expect(screen.getByText("（无扩展名）")).toBeVisible();
    expect(view.container.querySelector("pre")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "复制统计摘要" }));
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining("扫描目录数: 1"));
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining(".txt: 3 个文件"));
  });

  it("shows sync success failure retry and skipped counts in overview and results", async () => {
    const user = userEvent.setup();
    const writeText = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);
    clientMock.getTaskRecords.mockResolvedValue({
      items: [{
        ...firstRecord,
        data: {
          operation: "sync",
          source: "C:\\Data\\source\\a.txt",
          destination: "s3://bucket/target/a.txt",
          name: "a.txt",
          status: "succeeded",
          bytes: 1024,
          message: "upload succeed",
          attempt: 1,
        },
      }],
      next_after: null,
    });
    renderInspector(syncTask);

    const overview = await screen.findByLabelText("处理结果");
    expect(within(overview).getByText("成功")).toBeVisible();
    expect(within(overview).getByText("4")).toBeVisible();
    expect(within(overview).getByText("失败")).toBeVisible();
    expect(within(overview).getByText("2")).toBeVisible();
    expect(within(overview).getByText("重试")).toBeVisible();
    expect(within(overview).getByText("1")).toBeVisible();
    expect(within(overview).getByText("跳过")).toBeVisible();
    expect(within(overview).getByText("3")).toBeVisible();
    expect(screen.getByText("4 KB")).toBeVisible();

    await user.click(screen.getByRole("button", { name: "复制摘要" }));
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining("成功: 4"));
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining("跳过: 3"));

    await user.click(screen.getByRole("tab", { name: "结果" }));
    const resultSummary = await screen.findByLabelText("处理结果");
    expect(within(resultSummary).getByText("成功")).toBeVisible();
    expect(within(resultSummary).getByText("失败")).toBeVisible();
    expect(within(resultSummary).getByText("重试")).toBeVisible();
    expect(within(resultSummary).getByText("跳过")).toBeVisible();
  });

  it("shows download and move transfer bytes while cleanup suppresses transferred bytes", async () => {
    const user = userEvent.setup();
    clientMock.getTaskRecords.mockResolvedValue({
      items: [{
        ...firstRecord,
        task_id: downloadTask.id,
        data: {
          operation: "copy",
          source: "s3://bucket/report.csv",
          destination: "C:\\Downloads\\report.csv",
          name: "report.csv",
          status: "succeeded",
          bytes: 2048,
          attempt: 1,
        },
      }],
      next_after: null,
    });
    const downloadView = renderInspector(downloadTask);
    expect(await screen.findByText("下载")).toBeVisible();
    const downloadOverview = screen.getByLabelText("任务统计");
    expect(within(downloadOverview).getByText("2 KB")).toBeVisible();
    await user.click(screen.getByRole("tab", { name: "结果" }));
    expect(await screen.findByText("下载 · 第 1 次尝试")).toBeVisible();
    downloadView.unmount();

    clientMock.getTaskRecords.mockResolvedValue({
      items: [{
        ...firstRecord,
        task_id: moveTask.id,
        data: {
          operation: "move",
          source: "s3://bucket/source.bin",
          destination: "s3://bucket/archive/source.bin",
          name: "source.bin",
          status: "succeeded",
          bytes: 3072,
          attempt: 1,
        },
      }],
      next_after: null,
    });
    const moveView = renderInspector(moveTask);
    expect(await screen.findByText("移动")).toBeVisible();
    expect(within(screen.getByLabelText("任务统计")).getByText("3 KB")).toBeVisible();
    await user.click(screen.getByRole("tab", { name: "结果" }));
    expect(await screen.findByLabelText("处理结果")).toBeVisible();
    moveView.unmount();

    clientMock.getTaskRecords.mockResolvedValue({
      items: [{
        ...firstRecord,
        task_id: cleanupTask.id,
        data: {
          operation: "delete",
          source: "s3://bucket/.DS_Store",
          destination: "—",
          name: ".DS_Store",
          status: "succeeded",
          bytes: null,
          attempt: 1,
        },
      }],
      next_after: null,
    });
    renderInspector(cleanupTask);
    expect(await screen.findByText("清理杂项")).toBeVisible();
    const cleanupOverview = screen.getByLabelText("任务统计");
    expect(within(cleanupOverview).queryByText("已传输")).not.toBeInTheDocument();
    await user.click(screen.getByRole("tab", { name: "结果" }));
    expect(await screen.findByText("清理杂项 · 第 1 次尝试")).toBeVisible();
    expect(screen.getByLabelText("处理结果")).toBeVisible();
  });

  it("renders failed transfer rows with the persisted attempt and message", async () => {
    const user = userEvent.setup();
    clientMock.getTaskRecords.mockResolvedValue({ items: [failedRecord], next_after: null });
    renderInspector(failedTask);

    await user.click(await screen.findByRole("tab", { name: "结果" }));
    const row = (await screen.findByText("c.txt")).closest("li");
    expect(row).not.toBeNull();
    expect(within(row!).getByText("失败")).toBeVisible();
    expect(within(row!).getByText("复制 · 第 2 次尝试")).toBeVisible();
    expect(within(row!).getByText(/连接超时/u)).toBeVisible();
  });

  it("summarizes legacy results without exposing JSON or raw obsutil tails", async () => {
    const user = userEvent.setup();
    const writeText = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);
    clientMock.getTaskRecords.mockResolvedValue({ items: [], next_after: null });
    const view = renderInspector({
      ...failedTask,
      result: { exit_code: 3, stdout_tail: "Warn: No task to run", stderr_tail: "obsutil usage" },
    });

    await user.click(await screen.findByRole("tab", { name: "结果" }));
    expect(await screen.findByText("任务结果摘要")).toBeVisible();
    expect(screen.getByLabelText("处理结果")).toBeVisible();
    expect(screen.queryByText(/退出码/u)).not.toBeInTheDocument();
    expect(screen.queryByText(/No task to run/)).not.toBeInTheDocument();
    expect(screen.queryByText(/obsutil usage/)).not.toBeInTheDocument();
    expect(view.container.querySelector("pre")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "复制结果摘要" }));
    expect(writeText).not.toHaveBeenCalledWith(expect.stringContaining("退出码"));
    expect(writeText).not.toHaveBeenCalledWith(expect.stringContaining("stdout_tail"));
  });

  it("shows aggregate statistics for a completed legacy cleanup without per-item records", async () => {
    const user = userEvent.setup();
    const writeText = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);
    clientMock.getTaskRecords.mockResolvedValue({ items: [], next_after: null });
    renderInspector({ ...cleanupTask, result: null });

    await user.click(await screen.findByRole("tab", { name: "结果" }));
    const aggregate = await screen.findByLabelText("处理结果");
    expect(screen.getByText("1 / 1 项")).toBeVisible();
    expect(within(aggregate).getByText("成功")).toBeVisible();
    expect(screen.queryByText("暂无结果记录")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "复制结果摘要" }));
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining("文件: 1/1"));
  });

  it("reloads per-item records when the task record sequence advances", async () => {
    const user = userEvent.setup();
    clientMock.getTaskRecords.mockResolvedValue({ items: [], next_after: null });
    const { queryClient } = renderInspector(runningTask);

    await user.click(await screen.findByRole("tab", { name: "结果" }));
    expect(await screen.findByText("暂无结果记录")).toBeVisible();
    clientMock.getTaskRecords.mockResolvedValue({ items: [firstRecord], next_after: null });
    act(() => queryClient.setQueryData(taskQueryKeys.detail(runningTask.id), { ...runningTask, next_record_sequence: 4 }));

    expect(await screen.findByText("a.txt")).toBeVisible();
    expect(clientMock.getTaskRecords).toHaveBeenCalledTimes(2);
  });
});
