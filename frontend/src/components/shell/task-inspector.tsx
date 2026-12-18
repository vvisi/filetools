import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Activity, Check, Clock3, FolderOpen, Cloud, ArrowRightLeft, ListChecks, ChevronRight, Copy, CopyCheck, FileJson, FileSpreadsheet, GripVertical, LoaderCircle, CircleStop, RefreshCw, RotateCcw, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { useShellStore } from "@/app/shell-store";
import SpotlightCard from "@/components/react-bits/SpotlightCard";
import { startCheckedTask, StaleTaskRequest, taskProblem } from "@/features/tasks/start-task";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { SegmentedControl } from "@/components/ui/segmented-control";
import { EmptyState } from "@/components/ui/empty-state";
import { ErrorState, LoadingState } from "@/components/ui/status-state";
import { useToast } from "@/components/ui/toast-context";
import { taskQueryKeys, useTaskDetailQuery } from "@/features/tasks/task-queries";
import { coalesceProgressEvents } from "@/features/tasks/task-event-model";
import {
  isTransferTask,
  isLocalCopyTask,
  localStatisticsResultSchema,
  taskBytePresentation,
  taskFileProgress,
  taskOperationLabel,
  taskProgress,
  taskSourceTitle,
  taskRecordOperationLabel,
  taskSuccessCount,
  transferTaskRecordDataSchema,
  type LocalStatisticsResult,
  type TransferRecordStatus,
} from "@/features/tasks/task-result-model";
import type { Preflight, StorageLocation, TaskEvent, TaskPage, TaskRecord, TaskSummary } from "@/lib/domain";
import { normalizeClientError } from "@/lib/errors";
import { displayWindowsPath, formatBytes, formatDateTime, formatWindowsPathsInText } from "@/lib/formatters";
import { operationLabels, taskStatusLabels } from "@/lib/labels";
import { fileToolsClient } from "@/lib/tauri-client";

const PAGE_SIZE = 100;
const EXPORT_PAGE_SIZE = 500;
const TASK_LIST_QUERY_KEY = taskQueryKeys.lists;
const WIDTH_STORAGE_KEY = "filetools.task-inspector.width.v1";
const MIN_WIDTH = 400;
const MAX_WIDTH = 720;

type InspectorTab = "overview" | "results" | "activity";
type ResultsFilter = "all" | "failed";
type PageLoader<T> = (taskId: string, after: number, limit: number) => Promise<TaskPage<T>>;

interface PagedState<T extends { id: number }> {
  items: T[];
  nextAfter: number | null;
  isLoading: boolean;
  isLoadingMore: boolean;
  error: string | null;
}

const statusTone = {
  queued: "neutral",
  running: "info",
  cancelling: "warning",
  recoverable: "info",
  succeeded: "success",
  partial: "warning",
  failed: "danger",
  cancelled: "warning",
  interrupted: "warning",
} as const;

const transferStatusLabels: Record<TransferRecordStatus, string> = {
  succeeded: "成功",
  skipped: "已跳过",
  warning: "警告",
  failed: "失败",
};

const transferStatusTones = {
  succeeded: "success",
  skipped: "neutral",
  warning: "warning",
  failed: "danger",
} as const;

const tabLabels: Record<InspectorTab, string> = {
  overview: "概览",
  results: "结果",
  activity: "活动",
};

const loadEventsPage: PageLoader<TaskEvent> = (taskId, after, limit) => fileToolsClient.getTaskEvents(taskId, after, limit);

function clampWidth(width: number) {
  return Math.min(MAX_WIDTH, Math.max(MIN_WIDTH, width));
}

function readInspectorWidth(fallback: number) {
  try {
    const stored = Number(localStorage.getItem(WIDTH_STORAGE_KEY));
    return Number.isFinite(stored) && stored > 0 ? clampWidth(stored) : clampWidth(fallback);
  } catch {
    return clampWidth(fallback);
  }
}

function mergeById<T extends { id: number }>(current: T[], incoming: T[]) {
  const items = new Map(current.map((item) => [item.id, item]));
  for (const item of incoming) items.set(item.id, item);
  return [...items.values()].sort((left, right) => left.id - right.id);
}

function usePagedTaskData<T extends { id: number }>(taskId: string | null, loadPage: PageLoader<T>) {
  const [state, setState] = useState<PagedState<T>>({ items: [], nextAfter: null, isLoading: false, isLoadingMore: false, error: null });
  const generation = useRef(0);

  const reload = useCallback(async () => {
    const currentGeneration = ++generation.current;
    if (!taskId) {
      setState({ items: [], nextAfter: null, isLoading: false, isLoadingMore: false, error: null });
      return;
    }
    setState({ items: [], nextAfter: null, isLoading: true, isLoadingMore: false, error: null });
    try {
      const page = await loadPage(taskId, 0, PAGE_SIZE);
      if (generation.current !== currentGeneration) return;
      setState((current) => ({
        items: mergeById(page.items, current.items),
        nextAfter: page.next_after,
        isLoading: false,
        isLoadingMore: false,
        error: null,
      }));
    } catch (error) {
      if (generation.current !== currentGeneration) return;
      setState({ items: [], nextAfter: null, isLoading: false, isLoadingMore: false, error: normalizeClientError(error).message });
    }
  }, [loadPage, taskId]);

  useEffect(() => {
    void reload();
    return () => {
      generation.current += 1;
    };
  }, [reload]);

  const loadMore = useCallback(async () => {
    if (!taskId || state.nextAfter === null || state.isLoadingMore) return;
    const currentGeneration = generation.current;
    setState((current) => ({ ...current, isLoadingMore: true, error: null }));
    try {
      const page = await loadPage(taskId, state.nextAfter, PAGE_SIZE);
      if (generation.current !== currentGeneration) return;
      setState((current) => ({ ...current, items: mergeById(current.items, page.items), nextAfter: page.next_after, isLoadingMore: false }));
    } catch (error) {
      if (generation.current !== currentGeneration) return;
      setState((current) => ({ ...current, isLoadingMore: false, error: normalizeClientError(error).message }));
    }
  }, [loadPage, state.isLoadingMore, state.nextAfter, taskId]);

  const append = useCallback((item: T) => {
    setState((current) => ({ ...current, items: mergeById(current.items, [item]) }));
  }, []);

  return { ...state, append, loadMore, reload };
}

function formatDuration(durationMs: number) {
  if (durationMs < 1_000) return `${durationMs} 毫秒`;
  const seconds = durationMs / 1_000;
  if (seconds < 60) return `${seconds.toLocaleString("zh-CN", { maximumFractionDigits: 1 })} 秒`;
  return `${Math.floor(seconds / 60)} 分 ${Math.floor(seconds % 60)} 秒`;
}

function locationLabel(location: StorageLocation | null) {
  if (!location) return "—";
  return location.storage === "obs" ? location.location : displayWindowsPath(location.location.path);
}

function objectValue(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value) ? value as Record<string, unknown> : null;
}

function firstString(value: Record<string, unknown> | null, keys: string[]) {
  for (const key of keys) {
    const candidate = value?.[key];
    if (typeof candidate === "string" && candidate.length > 0) return candidate;
  }
  return null;
}

function firstNumber(value: Record<string, unknown> | null, keys: string[]) {
  for (const key of keys) {
    const candidate = value?.[key];
    if (typeof candidate === "number" && Number.isFinite(candidate)) return candidate;
  }
  return null;
}

function legacyTransferStatus(value: string | null, task: TaskSummary): TransferRecordStatus {
  const normalized = value?.toLowerCase();
  if (normalized === "skipped" || normalized === "skip") return "skipped";
  if (normalized === "warning" || normalized === "warn") return "warning";
  if (normalized === "failed" || normalized === "failure" || normalized === "error") return "failed";
  if (normalized === "succeeded" || normalized === "success" || normalized === "copied" || normalized === "completed") return "succeeded";
  return task.status === "failed" ? "failed" : "succeeded";
}

function recordProjection(record: TaskRecord, task: TaskSummary) {
  const parsed = transferTaskRecordDataSchema.safeParse(record.data);
  if (parsed.success) {
    return {
      operation: taskRecordOperationLabel(task, parsed.data.operation),
      name: parsed.data.name,
      source: parsed.data.source,
      destination: parsed.data.destination,
      status: parsed.data.status,
      bytes: parsed.data.bytes ?? null,
      message: parsed.data.message ?? null,
      attempt: parsed.data.attempt ?? null,
      typed: true,
    };
  }
  const data = objectValue(record.data);
  const operation = firstString(data, ["operation"]);
  const status = legacyTransferStatus(firstString(data, ["status", "outcome", "result"]), task);
  return {
    operation: operation && operation in operationLabels ? operationLabels[operation as keyof typeof operationLabels] : taskOperationLabel(task),
    name: firstString(data, ["name", "path", "relative_path", "key", "object", "url", "source", "destination"]) ?? "文件记录",
    source: firstString(data, ["source"]) ?? locationLabel(task.request.source),
    destination: firstString(data, ["destination"]) ?? locationLabel(task.request.destination),
    status,
    bytes: firstNumber(data, ["bytes", "size", "size_bytes", "content_length"]),
    message: firstString(data, ["message", "error"]),
    attempt: firstNumber(data, ["attempt"]),
    typed: false,
  };
}

function transferRecordText(record: TaskRecord, task: TaskSummary) {
  const projection = recordProjection(record, task);
  const lines = [
    `文件: ${projection.name}`,
    `操作: ${projection.operation}`,
    `状态: ${transferStatusLabels[projection.status]}`,
    `完成时间: ${formatDateTime(record.timestamp)}`,
    `大小: ${formatBytes(projection.bytes)}`,
    `来源: ${formatWindowsPathsInText(projection.source)}`,
    `目标: ${formatWindowsPathsInText(projection.destination)}`,
  ];
  if (projection.attempt !== null) lines.push(`尝试次数: ${projection.attempt}`);
  if (projection.message) lines.push(`说明: ${formatWindowsPathsInText(projection.message)}`);
  return lines.join("\n");
}

function transferRecordsText(records: TaskRecord[], task: TaskSummary) {
  return records.map((record) => transferRecordText(record, task)).join("\n\n");
}

function statisticsResultText(result: LocalStatisticsResult) {
  const extensions = Object.entries(result.extensions)
    .sort(([leftExtension, left], [rightExtension, right]) => right.count - left.count || leftExtension.localeCompare(rightExtension, "zh-CN"));
  return [
    "汇总统计结果",
    `扫描目录数: ${result.scanned_roots}`,
    `文件总数: ${result.files}`,
    `目录总数: ${result.directories}`,
    `总大小: ${formatBytes(result.bytes)}`,
    `总耗时: ${formatDuration(result.duration_ms)}`,
    `访问错误: ${result.access_errors}`,
    `跳过的链接和重解析点: ${result.reparse_skips}`,
    "",
    "文件格式统计",
    ...extensions.map(([extension, value]) => `${extension}: ${value.count} 个文件，${formatBytes(value.bytes)}`),
  ].join("\n");
}

function taskResultSummaryText(task: TaskSummary) {
  const statisticsResult = localStatisticsResultSchema.safeParse(task.result);
  return statisticsResult.success ? statisticsResultText(statisticsResult.data) : summaryText(task);
}

function summaryText(task: TaskSummary) {
  const successCount = taskSuccessCount(task);
  const bytePresentation = taskBytePresentation(task);
  const outcomeSummary = successCount !== null
    ? [
      `成功: ${successCount}`,
      `失败: ${task.statistics.failed}`,
      `重试: ${task.statistics.retries}`,
      `跳过: ${task.statistics.skipped}`,
    ]
    : [
      `失败: ${task.statistics.failed}`,
      `重试: ${task.statistics.retries}`,
    ];
  return [
    `任务: ${taskSourceTitle(task).label}`,
    `操作: ${taskOperationLabel(task)}`,
    `状态: ${taskStatusLabels[task.status]}`,
    `创建时间: ${formatDateTime(task.created_at)}`,
    `开始时间: ${formatDateTime(task.started_at)}`,
    `完成时间: ${formatDateTime(task.finished_at)}`,
    `文件: ${taskFileProgress(task)}`,
    `${bytePresentation.metricLabel}: ${bytePresentation.metricValue}`,
    `耗时: ${formatDuration(task.statistics.duration_ms)}`,
    `速度: ${formatBytes(task.statistics.speed_bytes_per_second)}/秒`,
    ...outcomeSummary,
  ].join("\n");
}

function downloadBytes(bytes: Uint8Array, filename: string, contentType: string) {
  const blob = new Blob([Uint8Array.from(bytes)], { type: contentType });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  link.style.display = "none";
  document.body.append(link);
  link.click();
  link.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 0);
}

function Metric({ label, value }: { label: string; value: string | number }) {
  return <div className="rounded-lg border border-[var(--ft-border)] bg-[var(--ft-surface-muted)] p-3"><dt className="text-xs text-[var(--ft-muted)]">{label}</dt><dd className="mt-1 text-sm font-semibold tabular-nums">{value}</dd></div>;
}

function Outcomes({ task }: { task: TaskSummary }) {
  const count = taskSuccessCount(task);
  const { failed, skipped, retries } = task.statistics;
  return <div className="outcomes" aria-label="处理结果">
    {count !== null && <span>成功 <b>{count}</b></span>}
    {skipped > 0 && <span>跳过 <b>{skipped}</b></span>}
    {failed > 0 && <span className="text-[var(--ft-danger)]">失败 <b>{failed}</b></span>}
    {retries > 0 && <span>重试 <b>{retries}</b></span>}
  </div>;
}

export function TaskInspector() {
  const queryClient = useQueryClient();
  const { toast } = useToast();
  const selectedTaskId = useShellStore((state) => state.selectedTaskId);
  const selectTask = useShellStore((state) => state.selectTask);
  const inspectorOpen = useShellStore((state) => state.inspectorOpen);
  const setInspectorOpen = useShellStore((state) => state.setInspectorOpen);
  const [inspectorWidth, setInspectorWidth] = useState(() => readInspectorWidth(480));
  const [activeTab, setActiveTab] = useState<InspectorTab>("overview");
  const [resultsFilter, setResultsFilter] = useState<ResultsFilter>("all");
  const [selectedRecords, setSelectedRecords] = useState<Set<number>>(new Set());
  const selectionEpoch = useRef(0);
  const [pendingAction, setPendingAction] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const startX = useRef(0);
  const startWidth = useRef(inspectorWidth);
  const recordSequence = useRef<{ taskId: string | null; sequence: number }>({ taskId: null, sequence: 0 });
  const activeTaskId = inspectorOpen ? selectedTaskId : null;
  const taskQuery = useTaskDetailQuery(activeTaskId, inspectorOpen);
  const task = taskQuery.data;
  const loadRecordsPage = useCallback<PageLoader<TaskRecord>>(
    (taskId, after, limit) => fileToolsClient.getTaskRecords(
      taskId,
      after,
      limit,
      resultsFilter === "failed" ? { failed: true } : {},
    ),
    [resultsFilter],
  );
  const recordsPage = usePagedTaskData(activeTaskId, loadRecordsPage);
  const loadRetryableRecordsPage = useCallback<PageLoader<TaskRecord>>(
    (taskId, after, limit) => fileToolsClient.getTaskRecords(taskId, after, limit, { retryable: true }),
    [],
  );
  const retryableRecordsPage = usePagedTaskData(
    task && activeTab === "results" && isTransferTask(task) && task.status !== "queued" && task.status !== "running" && task.status !== "cancelling"
      ? activeTaskId
      : null,
    loadRetryableRecordsPage,
  );
  const eventsPage = usePagedTaskData(activeTaskId, loadEventsPage);
  const appendEvent = eventsPage.append;
  const liveEventsQuery = useQuery({
    queryKey: activeTaskId ? taskQueryKeys.events(activeTaskId) : ["tasks", "none", "events"],
    queryFn: async () => [] as TaskEvent[],
    enabled: false,
    staleTime: Infinity,
  });

  useEffect(() => {
    try {
      localStorage.setItem(WIDTH_STORAGE_KEY, String(inspectorWidth));
    } catch {
      return;
    }
  }, [inspectorWidth]);

  useEffect(() => {
    setSelectedRecords(new Set());
    setResultsFilter("all");
    setActiveTab("overview");
    setPendingAction(null);
    setActionError(null);
    const invalidate = () => { selectionEpoch.current += 1; };
    return invalidate;
  }, [activeTaskId]);

  useEffect(() => {
    setSelectedRecords(new Set());
  }, [resultsFilter]);

  useEffect(() => {
    for (const event of liveEventsQuery.data ?? []) appendEvent(event);
  }, [appendEvent, liveEventsQuery.data]);

  const reloadRecords = recordsPage.reload;
  const reloadRetryableRecords = retryableRecordsPage.reload;

  useEffect(() => {
    if (!task) {
      recordSequence.current = { taskId: null, sequence: 0 };
      return;
    }
    const previous = recordSequence.current;
    recordSequence.current = { taskId: task.id, sequence: task.next_record_sequence };
    if (previous.taskId === task.id && task.next_record_sequence > previous.sequence) {
      void reloadRecords();
      void reloadRetryableRecords();
    }
  }, [reloadRecords, reloadRetryableRecords, task]);

  const selectedRecordItems = useMemo(() => recordsPage.items.filter((record) => selectedRecords.has(record.id)), [recordsPage.items, selectedRecords]);
  const retryableRecordIds = useMemo(
    () => new Set(retryableRecordsPage.items.map((record) => record.id)),
    [retryableRecordsPage.items],
  );
  const maxVisibleRetryCandidateId = useMemo(
    () => recordsPage.items.reduce((maximum, record) => {
      const parsed = transferTaskRecordDataSchema.safeParse(record.data);
      return parsed.success && (parsed.data.status === "failed" || parsed.data.status === "warning")
        ? Math.max(maximum, record.id)
        : maximum;
    }, 0),
    [recordsPage.items],
  );
  const retryableNextAfter = retryableRecordsPage.nextAfter;
  const retryableIsLoadingMore = retryableRecordsPage.isLoadingMore;
  const retryableError = retryableRecordsPage.error;
  const loadMoreRetryableRecords = retryableRecordsPage.loadMore;

  useEffect(() => {
    if (retryableNextAfter !== null
      && retryableNextAfter < maxVisibleRetryCandidateId
      && !retryableIsLoadingMore
      && retryableError === null) {
      void loadMoreRetryableRecords();
    }
  }, [
    loadMoreRetryableRecords,
    maxVisibleRetryCandidateId,
    retryableError,
    retryableIsLoadingMore,
    retryableNextAfter,
  ]);
  const visibleEvents = useMemo(() => coalesceProgressEvents(eventsPage.items), [eventsPage.items]);
  const canCancel = task?.status === "queued" || task?.status === "running";
  const canRepeat = (task?.status === "recoverable" && task.request.options.resume_mode === "restart") || task?.status === "failed" || task?.status === "cancelled" || task?.status === "interrupted";
  const canResume = task?.status === "recoverable" && task.request.options.resume_supported === true;

  function beginResize(event: React.PointerEvent<HTMLButtonElement>) {
    event.currentTarget.setPointerCapture(event.pointerId);
    startX.current = event.clientX;
    startWidth.current = inspectorWidth;
  }

  function resize(event: React.PointerEvent<HTMLButtonElement>) {
    if (!event.currentTarget.hasPointerCapture(event.pointerId)) return;
    setInspectorWidth(clampWidth(startWidth.current + startX.current - event.clientX));
  }

  function finishResize(event: React.PointerEvent<HTMLButtonElement>) {
    if (event.currentTarget.hasPointerCapture(event.pointerId)) event.currentTarget.releasePointerCapture(event.pointerId);
  }

  async function copyText(text: string, title: string) {
    try {
      await navigator.clipboard.writeText(text);
      toast({ tone: "success", title });
    } catch (error) {
      const normalized = normalizeClientError(error);
      setActionError(normalized.message);
      toast({ tone: "error", title: "复制失败", description: normalized.message });
    }
  }

  async function cancelTask() {
    if (!task) return;
    setPendingAction("cancel");
    setActionError(null);
    try {
      const updated = await fileToolsClient.cancelTask(task.id);
      queryClient.setQueryData(taskQueryKeys.detail(task.id), updated);
      queryClient.setQueriesData<TaskSummary[]>({ queryKey: TASK_LIST_QUERY_KEY }, (current = []) => current.map((item) => item.id === updated.id ? updated : item));
    } catch (error) {
      setActionError(taskProblem(error));
    } finally {
      setPendingAction(null);
    }
  }

  async function repeat(key: string, check: () => Promise<Preflight>) {
    if (!task || pendingAction) return;
    const ticket = selectionEpoch.current;
    const current = () => ticket === selectionEpoch.current && useShellStore.getState().inspectorOpen && useShellStore.getState().selectedTaskId === task.id;
    setPendingAction(key);
    setActionError(null);
    try {
      const created = await startCheckedTask(await check(), current, title => toast({ tone: "info", title }));
      queryClient.setQueryData(taskQueryKeys.detail(created.id), created);
      queryClient.setQueriesData<TaskSummary[]>({ queryKey: TASK_LIST_QUERY_KEY }, (tasks = []) => [created, ...tasks.filter(item => item.id !== created.id)]);
      if (current()) selectTask(created.id);
    } catch (error) {
      if (current() && !(error instanceof StaleTaskRequest)) setActionError(taskProblem(error));
    } finally {
      if (current()) setPendingAction(null);
    }
  }

  async function exportPages(section: "records" | "events", format: "json" | "csv") {
    if (!task) return;
    setPendingAction(`export-${section}-${format}`);
    setActionError(null);
    try {
      let after = 0;
      let part = 1;
      let exported = 0;
      while (true) {
        const page = section === "records"
          ? await fileToolsClient.getTaskRecords(task.id, after, EXPORT_PAGE_SIZE)
          : await fileToolsClient.getTaskEvents(task.id, after, EXPORT_PAGE_SIZE);
        const bytes = await fileToolsClient.exportTask(task.id, section, format, after, EXPORT_PAGE_SIZE);
        const multipart = part > 1 || page.next_after !== null;
        const suffix = multipart ? `.part-${String(part).padStart(2, "0")}` : "";
        downloadBytes(bytes, `filetools-${task.id}-${section}${suffix}.${format}`, format === "json" ? "application/json" : "text/csv;charset=utf-8");
        exported += page.items.length;
        if (page.next_after === null) break;
        after = page.next_after;
        part += 1;
      }
      toast({ tone: "success", title: "导出已完成", description: `${exported} 条${section === "records" ? "结果" : "活动"}，${part} 个文件。` });
    } catch (error) {
      const normalized = normalizeClientError(error);
      setActionError(normalized.message);
      toast({ tone: "error", title: "导出失败", description: normalized.message });
    } finally {
      setPendingAction(null);
    }
  }

  if (!inspectorOpen) {
    return <aside className="inspector-launch"><Button type="button" variant="ghost" size="icon" aria-label="打开任务检查器" title="打开任务检查器" onClick={() => setInspectorOpen(true)}><ChevronRight className="size-4 rotate-180" aria-hidden="true" /></Button></aside>;
  }

  return <aside aria-label="任务检查器" className="inspector shrink-0 border-l border-[var(--ft-border)] bg-[var(--ft-surface)]" style={{ width: inspectorWidth }}>
    <button type="button" aria-label="调整任务检查器宽度" onPointerDown={beginResize} onPointerMove={resize} onPointerUp={finishResize} onPointerCancel={finishResize} className="absolute -left-2 top-0 flex h-full w-4 cursor-col-resize items-center justify-center text-[var(--ft-border-strong)] hover:text-[var(--ft-accent)]"><GripVertical className="size-4" aria-hidden="true" /></button>
    <div className="flex h-12 items-center justify-between border-b border-[var(--ft-border)] px-4"><h2 className="font-semibold">任务检查器</h2><Button type="button" variant="ghost" size="icon" aria-label="关闭任务检查器" title="关闭任务检查器" onClick={() => setInspectorOpen(false)}><X className="size-4" aria-hidden="true" /></Button></div>
    <div className="h-[calc(100%-3rem)] overflow-auto p-4">
      {!selectedTaskId
        ? <EmptyState title="未选择任务" description="从资源浏览器或任务历史选择一项以查看状态、结果和活动。" />
        : taskQuery.isPending
          ? <LoadingState label="正在加载任务详情" />
          : taskQuery.isError || !task
            ? <ErrorState description={taskQuery.error instanceof Error ? taskQuery.error.message : "暂时无法读取任务。"} action={<Button type="button" onClick={() => void taskQuery.refetch()}>重试</Button>} />
            : <div className="flex flex-col gap-4">
              <TaskPulse task={task}>
              {(canCancel || canRepeat || canResume) && <div role="toolbar" aria-label="任务操作" className="flex flex-wrap justify-end gap-2">
                {canCancel ? <Button type="button" variant="ghost" className="cancel-control" size="sm" disabled={pendingAction !== null} onClick={() => void cancelTask()}>{pendingAction === "cancel" ? <LoaderCircle className="size-4 animate-spin" aria-hidden="true" /> : <CircleStop className="size-4" aria-hidden="true" />}取消任务</Button> : null}
                {canRepeat ? <Button type="button" variant="secondary" size="sm" disabled={pendingAction !== null} onClick={() => void repeat("retry", () => fileToolsClient.retryTask(task.id))}>{pendingAction === "retry" ? <LoaderCircle className="size-4 animate-spin" aria-hidden="true" /> : <RotateCcw className="size-4" aria-hidden="true" />}重试任务</Button> : null}
                {canResume ? <Button type="button" variant="secondary" size="sm" disabled={pendingAction !== null} onClick={() => void repeat("resume", () => fileToolsClient.resumeTask(task.id))}>{pendingAction === "resume" ? <LoaderCircle className="size-4 animate-spin" aria-hidden="true" /> : <RefreshCw className="size-4" aria-hidden="true" />}恢复任务</Button> : null}
              </div>}
              </TaskPulse>
              {actionError ? <div role="alert" className="rounded-lg border border-[var(--ft-danger-border)] bg-[var(--ft-danger-soft)] p-3 text-sm text-[var(--ft-danger)]">{actionError}</div> : null}
              <SegmentedControl<InspectorTab>
                role="tablist"
                ariaLabel="任务详情视图"
                options={(Object.keys(tabLabels) as InspectorTab[]).map((tab) => ({ value: tab, label: tabLabels[tab], icon: { overview: ArrowRightLeft, results: ListChecks, activity: Activity }[tab] }))}
                value={activeTab}
                onChange={setActiveTab}
              />
              {activeTab === "overview" ? <OverviewTab task={task} onCopy={() => void copyText(summaryText(task), "任务摘要已复制")} /> : null}
              {activeTab === "results" ? <ResultsTab
                task={task}
                page={recordsPage}
                retryableRecordIds={retryableRecordIds}
                selectedRecords={selectedRecords}
                selectedRecordItems={selectedRecordItems}
                filter={resultsFilter}
                pendingAction={pendingAction}
                onFilterChange={setResultsFilter}
                onToggleRecord={(recordId) => setSelectedRecords((current) => {
                  const next = new Set(current);
                  if (next.has(recordId)) next.delete(recordId);
                  else next.add(recordId);
                  return next;
                })}
                onCopy={(items, title) => void copyText(transferRecordsText(items, task), title)}
                onCopyResult={() => void copyText(taskResultSummaryText(task), "任务结果摘要已复制")}
                onExport={(format) => void exportPages("records", format)}
                onRetryRecord={(record) => void repeat(`retry-record-${record.id}`, () => fileToolsClient.retryTaskRecord(task.id, record.id))}
                onRetryFailed={() => void repeat("retry-failed", () => fileToolsClient.retryFailedTaskRecords(task.id))}
              /> : null}
              {activeTab === "activity" ? <ActivityTab
                page={{ ...eventsPage, items: visibleEvents }}
                pendingAction={pendingAction}
                onCopy={() => void copyText(visibleEvents.map(event => [formatDateTime(event.timestamp), ...activityLines(event)].join("  ")).join("\n"), "可见活动已复制")}
                onExport={() => void exportPages("events", "json")}
              /> : null}
            </div>}
    </div>
  </aside>;
}

function TaskPulse({ task, children }: React.PropsWithChildren<{ task: TaskSummary }>) {
  const stats = task.statistics;
  const { active, done, percent, detail } = taskProgress(task);
  const name = taskSourceTitle(task).label;
  const transfer = isTransferTask(task);
  return <SpotlightCard className="task-pulse" spotlightColor="#4dbbff" spotlightSize={235} intensity={0.28}>
    <div className="pulse-main">
      <div className="pulse-dial" role="progressbar" aria-label="文件处理进度" aria-valuenow={percent ?? undefined} aria-valuetext={detail}>
        <svg viewBox="0 0 88 88" aria-hidden="true" className={active && percent === null ? "pulse-sweep" : undefined}>
          <defs><linearGradient id="spectrum" x1="0" x2="1" y1="0" y2="1"><stop stopColor="#3af3e1"/><stop offset=".48" stopColor="#4ca0ff"/><stop offset="1" stopColor="#a376ff"/></linearGradient></defs>
          <circle cx="44" cy="44" r="41" fill="none" stroke="currentColor" strokeOpacity=".38" strokeDasharray="1 4.37" />
          <circle cx="44" cy="44" r="35" fill="none" stroke="currentColor" strokeOpacity=".14" strokeWidth="5" />
          <circle cx="44" cy="44" r="35" fill="none" stroke="url(#spectrum)" strokeWidth="5" strokeLinecap="round" pathLength="100" strokeDasharray="100" strokeDashoffset={100 - (percent ?? (active ? 32 : 0))} />
        </svg>
        {done ? <Check className="size-7" /> : percent === null ? <Activity className="size-6" /> : <b>{percent}%</b>}
      </div>
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center justify-between gap-1">
          <div className="flex items-center gap-2 text-xs font-semibold"><Badge tone={statusTone[task.status]}>{taskStatusLabels[task.status]}</Badge>{taskOperationLabel(task)}</div>
          {children}
        </div>
        <h3 title={name}>{name}</h3>
        <p>{detail}</p>
      </div>
    </div>
    <dl className="pulse-stats" aria-label={isLocalCopyTask(task) ? "本地复制进度" : "任务统计"}>
      {transfer && <div><dt>已传输</dt><dd>{formatBytes(stats.bytes)}</dd></div>}
      {transfer && stats.speed_bytes_per_second > 0 && <div><dt>平均速度</dt><dd>{formatBytes(stats.speed_bytes_per_second)}/秒</dd></div>}
      {task.operation === "statistics" && <div><dt>总大小</dt><dd>{formatBytes(Math.max(stats.bytes, stats.total_bytes))}</dd></div>}
      <div><dt>耗时</dt><dd>{formatDuration(stats.duration_ms)}</dd></div>
    </dl>
  </SpotlightCard>;
}

function PathLine({ label, location }: { label: string; location: StorageLocation | null }) {
  if (!location) return null;
  const Icon = location.storage === "obs" ? Cloud : FolderOpen;
  return <div className="route-line"><span><Icon aria-hidden="true" /></span>
    <div className="min-w-0"><p>{label}</p><div className="break-all">{locationLabel(location)}</div></div>
  </div>;
}

function OverviewTab({ task, onCopy }: { task: TaskSummary; onCopy: () => void }) {
  const batch = task.request.batch_items ?? [];
  const first = batch[0] ?? task.request;
  const [limit, setLimit] = useState(10);
  return <div role="tabpanel" className="flex flex-col gap-4">
    {task.error && task.status !== "cancelled" && <div role="alert" className="rounded-lg border border-[var(--ft-danger-border)] bg-[var(--ft-danger-soft)] p-3 text-sm text-[var(--ft-danger)]">{taskProblem(task.error)}</div>}
    {(task.status !== "running" || task.statistics.skipped + task.statistics.failed + task.statistics.retries > 0) && <Outcomes task={task} />}
    <div className="task-route">
      <PathLine label="来源" location={first.source} />
      <PathLine label="目标" location={first.destination} />
    </div>
    {batch.length > 1 && <details className="text-sm"><summary className="cursor-pointer text-[var(--ft-accent)]">其余 {batch.length - 1} 项</summary>
      {batch.slice(1, limit).map((item, i) => <div key={i} className="task-route mt-3">
        <PathLine label="来源" location={item.source} /><PathLine label="目标" location={item.destination} />
      </div>)}
      {batch.length > limit && <Button size="sm" onClick={() => setLimit(limit + 20)}>显示更多</Button>}
    </details>}
    <div className="flex flex-wrap items-center justify-between gap-1 border-t border-[var(--ft-border)] pt-3 text-xs text-[var(--ft-muted)]">
      <span className="flex items-center gap-2"><Clock3 aria-hidden="true" className="size-4"/>{task.finished_at ? "完成于" : task.started_at ? "开始于" : "创建于"} {formatDateTime(task.finished_at ?? task.started_at ?? task.created_at)}</span>
      <Button type="button" size="sm" variant="ghost" onClick={onCopy}><Copy className="size-4" aria-hidden="true" />复制摘要</Button>
    </div>
  </div>;
}

function StatisticsResultView({ result, onCopy }: { result: LocalStatisticsResult; onCopy: () => void }) {
  const extensions = Object.entries(result.extensions)
    .sort(([leftExtension, left], [rightExtension, right]) => right.count - left.count || leftExtension.localeCompare(rightExtension, "zh-CN"));

  return <div role="tabpanel" className="flex flex-col gap-4">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <div>
        <h3 className="text-sm font-semibold">汇总统计结果</h3>
        <p className="mt-1 break-all text-xs text-[var(--ft-muted)]">{displayWindowsPath(result.path)}</p>
      </div>
      <Button type="button" size="sm" onClick={onCopy}><Copy className="size-4" aria-hidden="true" />复制统计摘要</Button>
    </div>
    <dl className="grid grid-cols-2 gap-3">
      <Metric label="扫描目录数" value={result.scanned_roots} />
      <Metric label="文件总数" value={result.files} />
      <Metric label="目录总数" value={result.directories} />
      <Metric label="总大小" value={formatBytes(result.bytes)} />
      <Metric label="总耗时" value={formatDuration(result.duration_ms)} />
      <Metric label="访问错误" value={result.access_errors} />
      <div className="col-span-2"><Metric label="跳过的链接和重解析点" value={result.reparse_skips} /></div>
    </dl>
    <div>
      <h3 className="mb-2 text-sm font-semibold">文件格式统计</h3>
      {extensions.length === 0
        ? <p className="rounded-lg border border-[var(--ft-border)] p-3 text-sm text-[var(--ft-muted)]">未发现可统计的文件格式。</p>
        : <div className="overflow-auto rounded-lg border border-[var(--ft-border)]">
          <table className="w-full text-left text-xs">
            <thead className="bg-[var(--ft-surface-muted)] text-[var(--ft-muted)]"><tr><th scope="col" className="px-3 py-2">扩展名</th><th scope="col" className="px-3 py-2 text-right">文件数</th><th scope="col" className="px-3 py-2 text-right">总大小</th></tr></thead>
            <tbody>{extensions.map(([extension, value]) => <tr key={extension} className="border-t border-[var(--ft-border)]"><td className="px-3 py-2 font-mono">{extension || "（无扩展名）"}</td><td className="px-3 py-2 text-right tabular-nums">{value.count}</td><td className="px-3 py-2 text-right tabular-nums">{formatBytes(value.bytes)}</td></tr>)}</tbody>
          </table>
        </div>}
    </div>
  </div>;
}

function LegacyResultView({ task, onCopy }: { task: TaskSummary; onCopy: () => void }) {
  return <div role="tabpanel" className="flex flex-col gap-3">
    <h3 className="text-sm font-semibold">任务结果摘要</h3>
    <Outcomes task={task} />
    <p className="text-sm text-[var(--ft-muted)]">这次任务没有单独的文件记录。</p>
    <Button size="sm" onClick={onCopy}><Copy aria-hidden="true" />复制结果摘要</Button>
  </div>;
}

function ResultsTab({ task, page, selectedRecords, selectedRecordItems, retryableRecordIds, filter, pendingAction, onFilterChange, onToggleRecord, onCopy, onCopyResult, onExport, onRetryRecord, onRetryFailed }: {
  task: TaskSummary;
  page: ReturnType<typeof usePagedTaskData<TaskRecord>>;
  selectedRecords: Set<number>;
  selectedRecordItems: TaskRecord[];
  retryableRecordIds: Set<number>;
  filter: ResultsFilter;
  pendingAction: string | null;
  onFilterChange: (filter: ResultsFilter) => void;
  onToggleRecord: (recordId: number) => void;
  onCopy: (records: TaskRecord[], title: string) => void;
  onCopyResult: () => void;
  onExport: (format: "json" | "csv") => void;
  onRetryRecord: (record: TaskRecord) => void;
  onRetryFailed: () => void;
}) {
  const statisticsResult = localStatisticsResultSchema.safeParse(task.result);
  if (statisticsResult.success) return <StatisticsResultView result={statisticsResult.data} onCopy={onCopyResult} />;
  if (page.isLoading) return <LoadingState label="正在加载任务结果" />;
  if (page.error && page.items.length === 0) return <ErrorState title="结果加载失败" description={page.error} action={<Button type="button" onClick={() => void page.reload()}>重试</Button>} />;
  const isTerminal = task.status === "succeeded"
    || task.status === "partial"
    || task.status === "failed"
    || task.status === "cancelled"
    || task.status === "interrupted"
    || task.status === "recoverable";
  if (page.items.length === 0 && filter === "all" && (task.result !== null || isTerminal)) {
    return <LegacyResultView task={task} onCopy={onCopyResult} />;
  }
  const canRetryRecords = task.status === "succeeded" || task.status === "partial" || task.status === "failed" || task.status === "cancelled" || task.status === "interrupted";
  const canRetryFailed = canRetryRecords && isTransferTask(task) && retryableRecordIds.size > 0;
  return <div role="tabpanel" className="flex flex-col gap-3">
    <Outcomes task={task} />
    <SegmentedControl<ResultsFilter>
      role="group"
      ariaLabel="结果筛选"
      options={[{ value: "all", label: "全部" }, { value: "failed", label: "失败" }]}
      value={filter}
      onChange={onFilterChange}
    />
    <div className="flex items-center justify-between gap-2">
      <div className="flex items-center gap-1">
        <Button type="button" variant="ghost" size="icon-sm" title="复制全部可见" aria-label="复制全部可见" onClick={() => onCopy(page.items, "可见结果已复制")}><Copy className="size-4" aria-hidden="true" /></Button>
        <Button type="button" variant="ghost" size="icon-sm" title="复制选中" aria-label="复制选中" onClick={() => onCopy(selectedRecordItems, "选中结果已复制")} disabled={selectedRecordItems.length === 0}><CopyCheck className="size-4" aria-hidden="true" /></Button>
        <Button type="button" variant="ghost" size="icon-sm" title="导出 JSON" aria-label="导出 JSON" onClick={() => onExport("json")} disabled={pendingAction !== null}><FileJson className="size-4" aria-hidden="true" /></Button>
        <Button type="button" variant="ghost" size="icon-sm" title="导出 CSV" aria-label="导出 CSV" onClick={() => onExport("csv")} disabled={pendingAction !== null}><FileSpreadsheet className="size-4" aria-hidden="true" /></Button>
      </div>
      {canRetryFailed ? <Button type="button" size="sm" variant="primary" onClick={onRetryFailed} disabled={pendingAction !== null}>{pendingAction === "retry-failed" ? <LoaderCircle className="size-4 animate-spin" aria-hidden="true" /> : <RotateCcw className="size-4" aria-hidden="true" />}重试失败项</Button> : null}
    </div>
    {page.error ? <div role="alert" className="rounded-lg border border-[var(--ft-danger-border)] bg-[var(--ft-danger-soft)] p-3 text-sm text-[var(--ft-danger)]">{page.error}</div> : null}
    {page.items.length === 0 ? <EmptyState title={filter === "failed" ? "没有当前失败记录" : "暂无结果记录"} description={filter === "failed" ? "已被后续成功或跳过结果覆盖的旧失败不会显示。" : "任务生成记录后会显示在这里。"} /> : null}
    <ol className="flex flex-col gap-2">{page.items.map((record) => {
      const projection = recordProjection(record, task);
      return <li key={record.id} className="rounded-lg border border-[var(--ft-border)] p-3 text-sm">
        <div className="flex items-start gap-3">
          <input type="checkbox" className="mt-1" aria-label={`选择结果 ${projection.name}`} checked={selectedRecords.has(record.id)} onChange={() => onToggleRecord(record.id)} />
          <div className="min-w-0 flex-1">
            <p className="truncate font-semibold" title={projection.name}>{projection.name}</p>
            <p className="mt-1 text-xs text-[var(--ft-muted)]">{projection.operation}{projection.attempt !== null ? ` · 第 ${projection.attempt} 次尝试` : ""}</p>
          </div>
          <Badge tone={transferStatusTones[projection.status]}>{transferStatusLabels[projection.status]}</Badge>
          {canRetryRecords
            && projection.typed
            && (projection.status === "failed" || projection.status === "warning")
            && retryableRecordIds.has(record.id) ? <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label={`重试此文件 ${projection.name}`}
            title="重试此文件"
            disabled={pendingAction !== null}
            onClick={() => onRetryRecord(record)}
          >{pendingAction === `retry-record-${record.id}` ? <LoaderCircle className="size-4 animate-spin" aria-hidden="true" /> : <RotateCcw className="size-4" aria-hidden="true" />}</Button> : null}
          <Button type="button" variant="ghost" size="icon-sm" aria-label={`复制结果 ${projection.name}`} title="复制结果" onClick={() => onCopy([record], "结果已复制")}><Copy className="size-4" aria-hidden="true" /></Button>
        </div>
        {projection.message && (projection.status === "warning" || projection.status === "failed") && <p className="mt-2 break-words text-xs text-[var(--ft-danger)]">{taskProblem(new Error(projection.message))}</p>}
        <details className="mt-2 text-xs"><summary className="cursor-pointer text-[var(--ft-muted)]">{formatBytes(projection.bytes)} · 文件详情</summary>
        <dl className="mt-3 grid grid-cols-2 gap-x-3 gap-y-2 text-xs">
          <div className="col-span-2"><dt className="text-[var(--ft-muted)]">来源</dt><dd className="mt-0.5 break-all">{formatWindowsPathsInText(projection.source)}</dd></div>
          <div className="col-span-2"><dt className="text-[var(--ft-muted)]">目标</dt><dd className="mt-0.5 break-all">{formatWindowsPathsInText(projection.destination)}</dd></div>
          <div><dt className="text-[var(--ft-muted)]">完成时间</dt><dd className="mt-0.5 whitespace-nowrap">{formatDateTime(record.timestamp)}</dd></div>
        </dl></details>
      </li>;
    })}</ol>
    {page.nextAfter !== null ? <Button type="button" onClick={() => void page.loadMore()} disabled={page.isLoadingMore}>{page.isLoadingMore ? <LoaderCircle className="size-4 animate-spin" aria-hidden="true" /> : null}加载更多结果</Button> : null}
  </div>;
}

const activityNames: Record<string, string> = {
  accepted: "已加入队列", queued: "等待开始", started: "任务开始", progress: "进度更新", retrying: "正在重试",
  cancel_requested: "正在取消", cancelling: "正在取消", cancelled: "已取消", completed: "任务完成", failed: "任务失败",
  recoverable: "任务可恢复", recovered: "已恢复", interrupted: "任务中断", warning: "需要注意", partial: "部分完成",
};
const phaseNames: Record<string, string> = {
  scanning: "正在扫描", copying: "正在复制", syncing: "正在同步", comparing: "正在比较文件", verifying: "正在校验",
  uploading: "正在上传", downloading: "正在下载", moving: "正在移动", deleting: "正在删除", transferring: "正在传输",
};

function activityLines(event: TaskEvent) {
  const headline = event.kind === "completed" && event.status === "partial" ? "部分完成"
    : (event.kind === "progress" && event.phase && phaseNames[event.phase]) || activityNames[event.kind]
      || (event.status ? taskStatusLabels[event.status] : "状态更新");
  const { processed, failed, skipped, retries } = event.statistics;
  const summary = [processed && `已处理 ${processed} 项`, skipped && `跳过 ${skipped} 项`, failed && `失败 ${failed} 项`, retries && `重试 ${retries} 次`].filter(Boolean).join(" · ");
  let note = "";
  if (event.error) {
    const problem = taskProblem(event.error);
    note = /[a-z]/iu.test(problem) ? "操作未完成，请检查文件路径、权限和网络。" : problem;
  } else if (event.kind === "progress" || event.kind === "completed") note = summary;
  else if (event.message && !/[a-z]/iu.test(event.message) && !["任务已接受", "任务已开始", headline].includes(event.message)) note = event.message;
  return [headline, note] as const;
}

function ActivityTab({ page, pendingAction, onCopy, onExport }: {
  page: ReturnType<typeof usePagedTaskData<TaskEvent>>;
  pendingAction: string | null;
  onCopy: () => void;
  onExport: () => void;
}) {
  if (page.isLoading) return <LoadingState label="正在加载任务活动" />;
  if (page.error && page.items.length === 0) return <ErrorState title="活动加载失败" description="暂时无法读取记录，请稍后重试。" action={<Button type="button" onClick={() => void page.reload()}>重试</Button>} />;
  if (page.items.length === 0) return <EmptyState title="暂无活动" description="任务事件写入后会显示在这里。" />;

  return <div role="tabpanel" className="flex flex-col gap-3">
    <div className="flex items-center gap-1">
      <span className="mr-auto text-sm font-semibold">活动记录</span>
      <Button type="button" variant="ghost" size="icon-sm" title="复制可见活动" aria-label="复制可见活动" onClick={onCopy}><Copy className="size-4" aria-hidden="true" /></Button>
      <Button type="button" variant="ghost" size="icon-sm" title="导出活动" aria-label="导出活动" onClick={onExport} disabled={pendingAction !== null}><FileJson className="size-4" aria-hidden="true" /></Button>
    </div>
    {page.error ? <div role="alert" className="rounded-lg border border-[var(--ft-danger-border)] bg-[var(--ft-danger-soft)] p-3 text-sm text-[var(--ft-danger)]">暂时无法读取更多记录。</div> : null}
    <ol className="task-timeline">{page.items.map(event => {
      const [headline, note] = activityLines(event);
      return <li key={event.id} data-tone={event.error ? "danger" : event.kind === "completed" ? "success" : "info"}>
        <div className="flex flex-wrap items-baseline justify-between gap-1"><strong>{headline}</strong><time>{formatDateTime(event.timestamp)}</time></div>
        {note && <p>{note}</p>}
      </li>;
    })}</ol>
    {page.nextAfter !== null ? <Button type="button" onClick={() => void page.loadMore()} disabled={page.isLoadingMore}>{page.isLoadingMore ? <LoaderCircle className="size-4 animate-spin" aria-hidden="true" /> : null}加载更多活动</Button> : null}
  </div>;
}
