import type { TaskStatus, TaskSummary } from "@/lib/domain";

export interface TaskFilter {
  status: "all" | TaskStatus;
  query: string;
}

export type TaskHistoryCursor = readonly [createdAt: string, id: string];
export const taskHistoryPageSize = 100;

export function nextHistoryCursor(page: TaskSummary[]): TaskHistoryCursor | undefined {
  const last = page.at(-1);
  return last && page.length === taskHistoryPageSize ? [last.created_at, last.id] : undefined;
}
