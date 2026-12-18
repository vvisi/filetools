import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ToastProvider } from "@/components/ui/toast";
import { taskQueryKeys } from "@/features/tasks/task-queries";
import { emptyStatistics, type TaskEvent, type TaskSummary } from "@/lib/domain";

const { clientMock } = vi.hoisted(() => ({
  clientMock: {
    listTasks: vi.fn(),
    subscribeTaskEvents: vi.fn(),
  },
}));

vi.mock("@/lib/tauri-client", () => ({ fileToolsClient: clientMock }));

import { TaskEventsProvider } from "@/features/tasks/task-events-provider";

const activeTask: TaskSummary = {
  schema_version: 1,
  id: "8ab6e26d-ea2a-49f0-8a8f-8d578c83c456",
  operation: "copy",
  status: "running",
  created_at: "2026-08-13T00:00:00Z",
  started_at: "2026-08-13T00:00:01Z",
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
  error: null,
  obsutil_version: null,
  next_event_sequence: 1,
  next_record_sequence: 1,
};

describe("TaskEventsProvider", () => {
  beforeEach(() => {
    clientMock.listTasks.mockReset().mockResolvedValue([activeTask]);
    clientMock.subscribeTaskEvents.mockReset();
  });

  it("reconnects after registration fails even when the task list stays identical", async () => {
    const unsubscribe = vi.fn().mockResolvedValue(undefined);
    clientMock.subscribeTaskEvents.mockRejectedValueOnce(new Error("closed")).mockResolvedValueOnce(unsubscribe);
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const view = render(<QueryClientProvider client={client}><ToastProvider><TaskEventsProvider>任务</TaskEventsProvider></ToastProvider></QueryClientProvider>);
    await waitFor(() => expect(clientMock.subscribeTaskEvents).toHaveBeenCalledTimes(2), { timeout: 5_000 });
    view.unmount();
    expect(unsubscribe).toHaveBeenCalledTimes(1);
  });

  it("reconciles detail and filtered history when the final event is missed during registration", async () => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const historyKey = [...taskQueryKeys.history, "running", ""];
    client.setQueryData(historyKey, { pages: [[activeTask]], pageParams: [null] });
    client.setQueryData(taskQueryKeys.detail(activeTask.id), activeTask);
    const finished = { ...activeTask, status: "succeeded", next_event_sequence: 2 };
    clientMock.subscribeTaskEvents.mockImplementationOnce(async () => {
      clientMock.listTasks.mockResolvedValue([finished]);
      return vi.fn().mockResolvedValue(undefined);
    });
    render(<QueryClientProvider client={client}><ToastProvider><TaskEventsProvider>任务</TaskEventsProvider></ToastProvider></QueryClientProvider>);
    await waitFor(() => expect(client.getQueryData(taskQueryKeys.detail(activeTask.id))).toEqual(finished));
    expect(client.getQueryState(historyKey)?.isInvalidated).toBe(true);
  });

  it("owns one native subscription through running and cancelling states", async () => {
    const unsubscribe = vi.fn().mockResolvedValue(undefined);
    clientMock.subscribeTaskEvents.mockResolvedValue(unsubscribe);
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const view = render(
      <QueryClientProvider client={queryClient}>
        <ToastProvider><TaskEventsProvider><p>content</p></TaskEventsProvider></ToastProvider>
      </QueryClientProvider>,
    );

    await waitFor(() => expect(clientMock.subscribeTaskEvents).toHaveBeenCalledTimes(1));
    act(() => queryClient.setQueryData(taskQueryKeys.list(500), [{ ...activeTask }]));
    expect(clientMock.subscribeTaskEvents).toHaveBeenCalledTimes(1);

    act(() => queryClient.setQueryData(taskQueryKeys.list(500), [{ ...activeTask, status: "cancelling" }]));
    expect(clientMock.subscribeTaskEvents).toHaveBeenCalledTimes(1);
    expect(unsubscribe).not.toHaveBeenCalled();

    act(() => queryClient.setQueryData(taskQueryKeys.list(500), [{ ...activeTask, status: "cancelled" }]));
    await waitFor(() => expect(unsubscribe).toHaveBeenCalledTimes(1));
    view.unmount();
    expect(unsubscribe).toHaveBeenCalledTimes(1);
  });

  it("releases a delayed subscription when the task becomes terminal", async () => {
    let resolveSubscription: ((unsubscribe: () => Promise<void>) => void) | undefined;
    const unsubscribe = vi.fn().mockResolvedValue(undefined);
    clientMock.subscribeTaskEvents.mockImplementation(() => new Promise((resolve) => { resolveSubscription = resolve; }));
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={queryClient}>
        <ToastProvider><TaskEventsProvider><p>content</p></TaskEventsProvider></ToastProvider>
      </QueryClientProvider>,
    );

    await waitFor(() => expect(clientMock.subscribeTaskEvents).toHaveBeenCalledTimes(1));
    act(() => queryClient.setQueryData(taskQueryKeys.list(500), [{ ...activeTask, status: "succeeded" }]));
    resolveSubscription?.(unsubscribe);
    await waitFor(() => expect(unsubscribe).toHaveBeenCalledTimes(1));
    expect(clientMock.subscribeTaskEvents).toHaveBeenCalledTimes(1);
  });

  it("advances the record cursor from a live result event", async () => {
    let onEvent: ((event: TaskEvent) => void) | undefined;
    const unsubscribe = vi.fn().mockResolvedValue(undefined);
    clientMock.subscribeTaskEvents.mockImplementation((_taskId, callback) => {
      onEvent = callback;
      return Promise.resolve(unsubscribe);
    });
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    queryClient.setQueryData(taskQueryKeys.detail(activeTask.id), activeTask);
    render(
      <QueryClientProvider client={queryClient}>
        <ToastProvider><TaskEventsProvider><p>content</p></TaskEventsProvider></ToastProvider>
      </QueryClientProvider>,
    );

    await waitFor(() => expect(clientMock.subscribeTaskEvents).toHaveBeenCalledTimes(1));
    act(() => onEvent?.({
      schema_version: 1,
      id: 2,
      task_id: activeTask.id,
      timestamp: "2026-08-20T00:00:00Z",
      kind: "progress",
      phase: null,
      message: "传输结果已更新",
      statistics: { ...emptyStatistics, processed: 1, copied: 1 },
      error: null,
      next_record_sequence: 2,
    }));

    expect(queryClient.getQueryData<TaskSummary>(taskQueryKeys.detail(activeTask.id)))
      .toMatchObject({ next_record_sequence: 2, statistics: { processed: 1, copied: 1 } });
    expect(queryClient.getQueryData<TaskEvent[]>(taskQueryKeys.events(activeTask.id)))
      .toEqual([expect.objectContaining({ id: 2, next_record_sequence: 2 })]);
  });

  it("synchronously terminalizes detail and every loaded history cache", async () => {
    let onEvent: ((event: TaskEvent) => void) | undefined;
    const unsubscribe = vi.fn().mockResolvedValue(undefined);
    clientMock.subscribeTaskEvents.mockImplementation((_taskId, callback) => {
      onEvent = callback;
      return Promise.resolve(unsubscribe);
    });
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    queryClient.setQueryData(taskQueryKeys.detail(activeTask.id), activeTask);
    queryClient.setQueryData(taskQueryKeys.list(100), [activeTask]);
    render(
      <QueryClientProvider client={queryClient}>
        <ToastProvider><TaskEventsProvider><p>content</p></TaskEventsProvider></ToastProvider>
      </QueryClientProvider>,
    );

    await waitFor(() => expect(clientMock.subscribeTaskEvents).toHaveBeenCalledTimes(1));
    const completed = {
      ...activeTask,
      status: "succeeded" as const,
      statistics: { ...emptyStatistics, discovered: 1, processed: 1, copied: 1 },
    };
    clientMock.listTasks.mockResolvedValue([completed]);
    act(() => onEvent?.({
      schema_version: 1,
      id: 3,
      task_id: activeTask.id,
      timestamp: "2026-08-20T00:00:01Z",
      kind: "completed",
      status: "succeeded",
      phase: null,
      message: "任务已完成",
      statistics: completed.statistics,
      error: null,
      next_record_sequence: 2,
    }));

    expect(queryClient.getQueryData<TaskSummary>(taskQueryKeys.detail(activeTask.id)))
      .toMatchObject({ status: "succeeded", next_record_sequence: 2, statistics: { copied: 1 } });
    expect(queryClient.getQueryData<TaskSummary[]>(taskQueryKeys.list(100))?.[0])
      .toMatchObject({ status: "succeeded", next_record_sequence: 2, statistics: { copied: 1 } });
    expect(queryClient.getQueryData<TaskSummary[]>(taskQueryKeys.list(500))?.[0])
      .toMatchObject({ status: "succeeded", next_record_sequence: 2, statistics: { copied: 1 } });
    await waitFor(() => expect(unsubscribe).toHaveBeenCalledTimes(1));
  });

  it("skips IPC invalidation for progress events and reconciles once on terminal", async () => {
    let onEvent: ((event: TaskEvent) => void) | undefined;
    const unsubscribe = vi.fn().mockResolvedValue(undefined);
    clientMock.subscribeTaskEvents.mockImplementation((_taskId, callback) => {
      onEvent = callback;
      return Promise.resolve(unsubscribe);
    });
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    queryClient.setQueryData(taskQueryKeys.detail(activeTask.id), activeTask);
    const invalidateSpy = vi.spyOn(queryClient, "invalidateQueries");
    const view = render(
      <QueryClientProvider client={queryClient}>
        <ToastProvider><TaskEventsProvider><p>content</p></TaskEventsProvider></ToastProvider>
      </QueryClientProvider>,
    );

    await waitFor(() => expect(clientMock.subscribeTaskEvents).toHaveBeenCalledTimes(1));
    for (let id = 2; id <= 6; id += 1) {
      act(() => onEvent?.({
        schema_version: 1,
        id,
        task_id: activeTask.id,
        timestamp: "2026-08-20T00:00:00Z",
        kind: "progress",
        phase: null,
        message: null,
        statistics: { ...emptyStatistics, processed: id, copied: id },
        error: null,
        next_record_sequence: id,
      }));
    }
    // Live progress flows through cache writes only: a burst of progress
    // events must not trigger any IPC refetch.
    expect(invalidateSpy).not.toHaveBeenCalled();
    expect(queryClient.getQueryData<TaskSummary>(taskQueryKeys.detail(activeTask.id)))
      .toMatchObject({ statistics: { processed: 6, copied: 6 } });

    // The reconciliation refetch triggered below must keep seeing the
    // terminal task so the provider releases the subscription.
    clientMock.listTasks.mockResolvedValue([{ ...activeTask, status: "succeeded" }]);
    act(() => onEvent?.({
      schema_version: 1,
      id: 7,
      task_id: activeTask.id,
      timestamp: "2026-08-20T00:00:01Z",
      kind: "completed",
      status: "succeeded",
      phase: null,
      message: "任务已完成",
      statistics: { ...emptyStatistics, processed: 6, copied: 6 },
      error: null,
      next_record_sequence: 7,
    }));

    // Terminal transitions reconcile exactly the task list, the task detail,
    // and the record pages — once per task lifetime, not per event.
    await waitFor(() => expect(unsubscribe).toHaveBeenCalledTimes(1));
    expect(invalidateSpy).toHaveBeenCalledTimes(4);
    expect(invalidateSpy).toHaveBeenCalledWith({ queryKey: taskQueryKeys.history });
    expect(invalidateSpy).toHaveBeenCalledWith({ queryKey: taskQueryKeys.lists });
    expect(invalidateSpy).toHaveBeenCalledWith({ queryKey: taskQueryKeys.detail(activeTask.id) });
    expect(invalidateSpy).toHaveBeenCalledWith({ queryKey: taskQueryKeys.records(activeTask.id) });
    view.unmount();
  });
});
