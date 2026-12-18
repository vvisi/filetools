import type { TaskEvent, TaskSummary } from "@/lib/domain";

export const activeTaskStatuses = new Set<TaskSummary["status"]>(["queued", "running", "cancelling"]);

const terminalTaskEventKinds = new Set<TaskEvent["kind"]>([
  "completed",
  "failed",
  "cancelled",
  "recoverable",
]);

export function isTerminalTaskEvent(event: TaskEvent): boolean {
  return terminalTaskEventKinds.has(event.kind);
}

export function activeTaskIds(tasks: TaskSummary[]): string[] {
  return tasks.filter((task) => activeTaskStatuses.has(task.status)).map((task) => task.id);
}

export function applyTaskEvent(task: TaskSummary, event: TaskEvent): TaskSummary {
  if (task.id !== event.task_id || event.id < task.next_event_sequence) return task;
  return {
    ...task,
    next_event_sequence: event.id + 1,
    status: event.status ?? task.status,
    statistics: event.statistics,
    transfer: event.transfer ?? task.transfer,
    error: event.error,
    next_record_sequence: Math.max(task.next_record_sequence, event.next_record_sequence ?? 0),
  };
}

export function coalesceProgressEvents(events: TaskEvent[]): TaskEvent[] {
  const latestProgressId = events.reduce<number | null>((latest, event) => {
    if (event.kind !== "progress") return latest;
    return latest === null || event.id > latest ? event.id : latest;
  }, null);
  return [...events]
    .filter((event) => event.kind !== "progress" || event.id === latestProgressId)
    .sort((left, right) => left.id - right.id);
}

export function mergeTaskEvent(events: TaskEvent[], event: TaskEvent): TaskEvent[] {
  if (events.some((current) => current.id === event.id)) return events;
  return coalesceProgressEvents([...events, event]);
}
