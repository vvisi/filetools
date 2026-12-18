import { replaceEqualDeep, useQuery } from "@tanstack/react-query";

import { fileToolsClient } from "@/lib/tauri-client";

import { activeTaskStatuses } from "@/features/tasks/task-event-model";
import type { TaskSummary } from "@/lib/domain";

export const taskQueryKeys = {
  all: ["tasks"] as const,
  history: ["tasks", "history-pages"] as const,
  lists: ["tasks", "list"] as const,
  list: (limit: number) => ["tasks", "list", limit] as const,
  detail: (taskId: string) => ["tasks", taskId] as const,
  events: (taskId: string) => ["tasks", taskId, "events"] as const,
  records: (taskId: string) => ["tasks", taskId, "records"] as const,
};

export function latestSnapshot(current: TaskSummary | undefined, incoming: TaskSummary): TaskSummary {
  if (current && (current.next_event_sequence > incoming.next_event_sequence ||
      (!activeTaskStatuses.has(current.status) && activeTaskStatuses.has(incoming.status)))) {
    return current;
  }
  return incoming;
}

export function useTasksQuery(limit = 500) {
  return useQuery({
    queryKey: taskQueryKeys.list(limit),
    queryFn: () => fileToolsClient.listTasks(limit),
    refetchInterval: (query) => query.state.data?.some((task) => activeTaskStatuses.has(task.status)) ? 15_000 : false,
    structuralSharing: (previous, next) => {
      const known = new Map((previous as TaskSummary[] | undefined)?.map((task) => [task.id, task]));
      return replaceEqualDeep(previous, (next as TaskSummary[]).map((task) => latestSnapshot(known.get(task.id), task)));
    },
  });
}

export function useTaskDetailQuery(taskId: string | null, enabled = true) {
  return useQuery({
    queryKey: taskId ? taskQueryKeys.detail(taskId) : ["tasks", "none"],
    queryFn: () => fileToolsClient.getTask(taskId ?? ""),
    enabled: enabled && taskId !== null,
    structuralSharing: (previous, next) => replaceEqualDeep(previous, latestSnapshot(previous as TaskSummary | undefined, next as TaskSummary)),
  });
}
