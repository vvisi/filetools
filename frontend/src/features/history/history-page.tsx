import { useInfiniteQuery } from "@tanstack/react-query";
import { CloudDownload, CloudUpload, File, Folder, FolderSync, RefreshCw, Search, X, ListFilter } from "lucide-react";
import { useEffect, useMemo, useState } from "react";

import { useShellStore } from "@/app/shell-store";
import { VirtualDataTable, type GridColumn } from "@/components/shared/virtual-data-table";
import { PageHeader } from "@/components/shell/page-header";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent } from "@/components/ui/card";
import { EmptyState } from "@/components/ui/empty-state";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input, Select } from "@/components/ui/input";
import { ErrorState, LoadingState } from "@/components/ui/status-state";
import { fileToolsClient } from "@/lib/tauri-client";
import { taskQueryKeys } from "@/features/tasks/task-queries";
import { nextHistoryCursor, taskHistoryPageSize, type TaskFilter, type TaskHistoryCursor } from "@/features/tasks/task-filter-model";
import { taskBytePresentation, taskFileProgress, taskOperationLabel, taskSourceTitle } from "@/features/tasks/task-result-model";
import type { TaskStatus, TaskSummary } from "@/lib/domain";
import { formatDateTime } from "@/lib/formatters";
import { taskStatusLabels } from "@/lib/labels";

const FILTER_STORAGE_KEY = "filetools.history.filter.v1";
const SELECTED_TASK_STORAGE_KEY = "filetools.history.selected-task.v1";
const taskStatuses = ["queued", "running", "cancelling", "recoverable", "succeeded", "partial", "failed", "cancelled", "interrupted"] as const satisfies readonly TaskStatus[];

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

function isFilterStatus(value: unknown): value is TaskFilter["status"] {
  return value === "all" || taskStatuses.some((candidate) => candidate === value);
}

function readStoredFilter(): TaskFilter {
  try {
    const stored = localStorage.getItem(FILTER_STORAGE_KEY);
    if (!stored) return { status: "all", query: "" };
    const value = JSON.parse(stored) as { status?: unknown; query?: unknown };
    const status: TaskFilter["status"] = isFilterStatus(value.status) ? value.status : "all";
    return { status, query: typeof value.query === "string" ? value.query : "" };
  } catch {
    return { status: "all", query: "" };
  }
}

function storedTaskId(): string | null {
  try {
    return localStorage.getItem(SELECTED_TASK_STORAGE_KEY);
  } catch {
    return null;
  }
}

function persistTaskId(taskId: string | null) {
  try {
    if (taskId) localStorage.setItem(SELECTED_TASK_STORAGE_KEY, taskId);
    else localStorage.removeItem(SELECTED_TASK_STORAGE_KEY);
  } catch {
    return;
  }
}

export function HistoryPage({ active = true }: { active?: boolean }) {
  const [filter, setFilter] = useState<TaskFilter>(readStoredFilter);
  const [query, setQuery] = useState(filter.query.trim());
  useEffect(() => {
    const timer = setTimeout(() => setQuery(filter.query.trim()), 200);
    return () => clearTimeout(timer);
  }, [filter.query]);
  const tasksQuery = useInfiniteQuery({
    queryKey: [...taskQueryKeys.history, filter.status, query],
    enabled: active,
    initialPageParam: null as TaskHistoryCursor | null,
    queryFn: ({ pageParam }) => fileToolsClient.listTasks(taskHistoryPageSize, {
      before: pageParam,
      status: filter.status === "all" ? null : filter.status,
      query,
    }),
    getNextPageParam: nextHistoryCursor,
  });
  const tasks = useMemo(() => tasksQuery.data?.pages.flat() ?? [], [tasksQuery.data]);
  const selectedTaskId = useShellStore((state) => state.selectedTaskId);
  const selectTask = useShellStore((state) => state.selectTask);

  useEffect(() => {
    try {
      localStorage.setItem(FILTER_STORAGE_KEY, JSON.stringify(filter));
    } catch {
      return;
    }
  }, [filter]);

  useEffect(() => {
    if (!active) return;
    if (!tasksQuery.data) return;
    if (selectedTaskId) {
      if (tasks.some((task) => task.id === selectedTaskId)) persistTaskId(selectedTaskId);
      return;
    }
    const taskId = storedTaskId();
    if (taskId && tasks.some((task) => task.id === taskId)) selectTask(taskId);
  }, [active, selectTask, selectedTaskId, tasks, tasksQuery.data]);

  const columns = useMemo<GridColumn<TaskSummary>[]>(() => [
    { id: "name", header: "文件或目录", cell: ({ row }) => {
      const { request } = row.original;
      const { source, destination, recursive } = request.batch_items?.[0] ?? request;
      const Icon = request.operation === "sync" ? FolderSync : source?.storage === "obs" && destination?.storage === "local"
        ? CloudDownload : source?.storage === "local" && destination?.storage === "obs" ? CloudUpload : recursive ? Folder : File;
      const { label, path } = taskSourceTitle(row.original);
      return <span className="task-name"><Icon aria-hidden="true"/><strong className="truncate" title={path}>{label}</strong></span>;
    } },
    { accessorKey: "operation", header: "操作", cell: ({ row }) => taskOperationLabel(row.original) },
    { accessorKey: "status", header: "状态", cell: ({ row }) => <Badge tone={statusTone[row.original.status]}>{taskStatusLabels[row.original.status]}</Badge> },
    { id: "progress", header: "文件", cell: ({ row }) => <span className="tabular-nums" data-active={row.original.status === "running" ? "" : undefined}>{taskFileProgress(row.original)}</span> },
    { id: "bytes", header: "实际传输量 / 总大小", cell: ({ row }) => <span className="tabular-nums">{taskBytePresentation(row.original).tableValue}</span> },
    { accessorKey: "created_at", header: "创建时间", cell: ({ row }) => formatDateTime(row.original.created_at) },
  ], []);
  function handleSelectTask(task: TaskSummary) {
    persistTaskId(task.id);
    selectTask(task.id);
  }

  const errorDescription = tasksQuery.error instanceof Error ? tasksQuery.error.message : "请检查应用状态后重试。";

  return <div className="history-page flex flex-col gap-5">
    <PageHeader
      title="任务历史"
      actions={<Button type="button" onClick={() => void tasksQuery.refetch()} disabled={tasksQuery.isFetching}><RefreshCw className={tasksQuery.isFetching ? "size-4 animate-spin" : "size-4"} aria-hidden="true" />刷新</Button>}
    />
    <FieldGroup className="history-filters">
      <Field>
        <FieldLabel htmlFor="historyStatus"><ListFilter aria-hidden="true" />状态</FieldLabel>
        <Select id="historyStatus" value={filter.status} onChange={(event) => setFilter((current) => ({ ...current, status: event.target.value as TaskFilter["status"] }))}>
          <option value="all">全部</option>
          <option value="queued">排队中</option>
          <option value="running">运行中</option>
          <option value="cancelling">取消中</option>
          <option value="recoverable">可恢复</option>
          <option value="succeeded">已完成</option>
          <option value="partial">部分完成</option>
          <option value="failed">失败</option>
          <option value="cancelled">已取消</option>
          <option value="interrupted">已中断</option>
        </Select>
      </Field>
      <Field className="relative">
        <FieldLabel htmlFor="historySearch"><Search aria-hidden="true" />搜索</FieldLabel>
        <Input id="historySearch" value={filter.query} onChange={(event) => setFilter((current) => ({ ...current, query: event.target.value }))} placeholder="搜索文件名、路径、操作或错误" />
        {filter.query && <Button type="button" size="icon-sm" variant="ghost" aria-label="清除搜索" title="清除搜索" onClick={() => setFilter(current => ({ ...current, query: "" }))}><X /></Button>}
      </Field>
    </FieldGroup>
    <Card className="history-results">
      <CardContent className="p-0">
        {tasksQuery.isPending
          ? <LoadingState label="正在加载任务历史" />
          : tasksQuery.isError
            ? <ErrorState description={errorDescription} action={<Button type="button" onClick={() => void tasksQuery.refetch()}>重试</Button>} />
            : tasks.length === 0 && !query && filter.status === "all"
              ? <div className="p-5"><EmptyState title="暂无任务" description="开始传输或统计后，可在这里查看记录。" /></div>
              : tasks.length === 0
                ? <div className="p-5"><EmptyState title="没有匹配任务" description="调整状态或搜索条件后重试。" /></div>
                : <VirtualDataTable columns={columns} data={tasks} getRowId={(task) => task.id} selectedRowId={selectedTaskId} onRowClick={handleSelectTask} height={Math.min(440, Math.max(44, tasks.length * 44))} />}
      </CardContent>
    </Card>
    {tasksQuery.isSuccess ? <div className="flex items-center justify-between gap-3 text-sm text-[var(--ft-muted)]">
      <p>已加载 {tasks.length} 个任务。</p>
      {tasksQuery.hasNextPage ? <Button type="button" disabled={tasksQuery.isFetchingNextPage} onClick={() => void tasksQuery.fetchNextPage()}>{tasksQuery.isFetchingNextPage ? "加载中" : "加载更多历史"}</Button> : null}
    </div> : null}
  </div>;
}
