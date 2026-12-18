import { z } from "zod";

import type { Statistics, TaskSummary } from "@/lib/domain";
import { displayWindowsPath, formatBytes } from "@/lib/formatters";
import { operationLabels } from "@/lib/labels";

export const transferRecordStatusSchema = z.enum(["succeeded", "skipped", "warning", "failed"]);

const normalizeLegacyObsUri = (value: string): string => value.replace(/^obs:\/\//iu, "s3://");

export const transferTaskRecordDataSchema = z.object({
  operation: z.enum(["copy", "sync", "move", "rename", "delete"]),
  source: z.string().transform(normalizeLegacyObsUri),
  destination: z.string().transform(normalizeLegacyObsUri),
  name: z.string().min(1),
  bytes: z.number().int().nonnegative().nullable().optional(),
  status: transferRecordStatusSchema,
  message: z.string().nullable().optional(),
  attempt: z.number().int().positive().optional(),
});

const extensionStatisticsSchema = z.object({
  count: z.number().int().nonnegative(),
  bytes: z.number().int().nonnegative(),
});

export const localStatisticsResultSchema = z.object({
  path: z.string(),
  scanned_roots: z.number().int().nonnegative(),
  files: z.number().int().nonnegative(),
  directories: z.number().int().nonnegative(),
  bytes: z.number().int().nonnegative(),
  duration_ms: z.number().int().nonnegative(),
  access_errors: z.number().int().nonnegative(),
  reparse_skips: z.number().int().nonnegative(),
  extensions: z.record(z.string(), extensionStatisticsSchema),
});

export type LocalStatisticsResult = z.infer<typeof localStatisticsResultSchema>;
export type TransferRecordStatus = z.infer<typeof transferRecordStatusSchema>;
export type TransferTaskRecordData = z.infer<typeof transferTaskRecordDataSchema>;

const taskIntentSchema = z.enum(["browser_download", "browser_upload", "browser_cleanup"]);

type TaskIntent = z.infer<typeof taskIntentSchema>;
type TransferRecordOperation = TransferTaskRecordData["operation"];

export interface TaskBytePresentation {
  kind: "transfer" | "statistics" | "none";
  metricLabel: string;
  metricValue: string;
  tableValue: string;
}

const terminalTaskStatuses = new Set<TaskSummary["status"]>([
  "recoverable",
  "succeeded",
  "partial",
  "failed",
  "cancelled",
  "interrupted",
]);

export function taskIntent(task: TaskSummary): TaskIntent | null {
  const parsed = taskIntentSchema.safeParse(task.request.options.task_intent);
  return parsed.success ? parsed.data : null;
}

export function taskSourceTitle(task: TaskSummary): { path: string; label: string } {
  const batch = task.request.batch_items;
  const source = task.request.source ?? batch?.[0]?.source;
  const path = !source ? "未记录来源" : source.storage === "obs" ? source.location : displayWindowsPath(source.location.path);
  const name = path.split(/[\\/]/u).filter(Boolean).at(-1) || taskOperationLabel(task);
  return { path, label: batch && batch.length > 1 ? name + " 等 " + batch.length + " 项" : name };
}

export function taskOperationLabel(task: TaskSummary): string {
  const intent = taskIntent(task);
  if (intent === "browser_upload") return "上传";
  if (intent === "browser_download") return "下载";
  if (intent === "browser_cleanup") return "清理杂项";
  return operationLabels[task.operation];
}

export function taskRecordOperationLabel(task: TaskSummary, operation: TransferRecordOperation): string {
  return taskIntent(task) === null ? operationLabels[operation] : taskOperationLabel(task);
}

export function isTransferTask(task: TaskSummary): boolean {
  return task.operation === "copy"
    || task.operation === "sync"
    || task.operation === "move"
    || task.operation === "rename";
}

export function isLocalCopyTask(task: TaskSummary): boolean {
  return task.operation === "copy"
    && task.request.source?.storage === "local"
    && task.request.destination?.storage === "local";
}

// A folder selection can expand into many files. Once the observed count
// exceeds the estimate it is no longer a reliable denominator.
export function taskProgress(task: TaskSummary) {
  const { processed, discovered } = task.statistics;
  const done = task.status === "succeeded";
  const active = task.status === "running" || task.status === "cancelling";
  const expected = task.capacity?.basis === "exact_item_count" ? task.capacity.item_count : null;
  const total = done ? discovered : expected && expected >= Math.max(processed, discovered) ? expected : null;
  const percent = done ? 100 : task.status === "running" && total ? Math.min(99, Math.floor(processed / total * 100)) : null;
  const progress = total ? `${processed} / ${total} 项` : `已处理 ${processed} 项`;
  const detail = active && !total && discovered > 0 ? `${progress} · 已发现 ${discovered} 项` : progress;
  return { active, done, percent, detail };
}

export function taskSuccessCount(task: TaskSummary, statistics: Statistics = task.statistics): number | null {
  if (task.operation === "copy" || task.operation === "sync") return statistics.copied;
  if (task.operation === "move" || task.operation === "rename") return statistics.moved;
  if (task.operation === "delete" || task.operation === "cleanup") return statistics.deleted;
  return null;
}

export function taskFileProgress(task: TaskSummary, statistics: Statistics = task.statistics): string {
  if (task.status === "succeeded") {
    return `${statistics.processed}/${task.statistics.discovered}`;
  }
  if (task.capacity?.basis === "large_scale_minimum") {
    return `${statistics.processed}/未知`;
  }
  const exactCapacityTotal = task.capacity?.basis === "exact_item_count"
    ? task.capacity.item_count
    : null;
  const exactTotal = exactCapacityTotal ?? (task.statistics.discovered > 0
    ? task.statistics.discovered
    : null);
  if (exactTotal !== null && exactTotal !== undefined) return `${statistics.processed}/${exactTotal}`;
  return `${statistics.processed}/未知`;
}

export function taskBytePresentation(
  task: TaskSummary,
  statistics: Statistics = task.statistics,
): TaskBytePresentation {
  if (isTransferTask(task)) {
    const unknownTotal = task.capacity?.basis === "large_scale_minimum" && task.status !== "succeeded";
    const total = unknownTotal ? "总大小待统计" : statistics.total_bytes > 0 ? formatBytes(statistics.total_bytes) : "—";
    const bytePercentage = !unknownTotal && statistics.total_bytes > 0 && !terminalTaskStatuses.has(task.status)
      ? `（字节 ${new Intl.NumberFormat("zh-CN", { maximumFractionDigits: 1 }).format(Math.min(100, (statistics.bytes / statistics.total_bytes) * 100))}%）`
      : "";
    const value = `${formatBytes(statistics.bytes)} / ${total}${bytePercentage}`;
    return { kind: "transfer", metricLabel: "实际传输量 / 总大小", metricValue: value, tableValue: value };
  }
  if (task.operation === "statistics") {
    const total = formatBytes(Math.max(statistics.bytes, statistics.total_bytes));
    return { kind: "statistics", metricLabel: "总大小", metricValue: total, tableValue: `— / ${total}` };
  }
  return { kind: "none", metricLabel: "字节", metricValue: "—", tableValue: "—" };
}
