import {
  activeTaskIds,
  applyTaskEvent,
  coalesceProgressEvents,
  isTerminalTaskEvent,
  mergeTaskEvent,
} from "@/features/tasks/task-event-model";
import { emptyStatistics, taskEventSchema, type TaskEvent, type TaskSummary } from "@/lib/domain";

const taskBase = {
  schema_version: 1,
  operation: "copy",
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
  error: null,
  obsutil_version: null,
  next_event_sequence: 1,
  next_record_sequence: 1,
} satisfies Omit<TaskSummary, "id" | "status">;

function event(id: number): TaskEvent {
  return {
    schema_version: 1,
    id,
    task_id: "8ab6e26d-ea2a-49f0-8a8f-8d578c83c456",
    timestamp: "2026-08-12T00:00:00Z",
    kind: "status",
    phase: null,
    message: null,
    statistics: emptyStatistics,
    error: null,
  };
}

describe("task event model", () => {
  it("classifies only terminal event kinds as terminal", () => {
    const nonTerminal = ["accepted", "started", "progress", "retrying", "cancelling", "historical"];
    for (const kind of nonTerminal) {
      expect(isTerminalTaskEvent({ ...event(1), kind })).toBe(false);
    }
    for (const kind of ["completed", "failed", "cancelled", "recoverable"]) {
      expect(isTerminalTaskEvent({ ...event(1), kind })).toBe(true);
    }
  });

  it("keeps queued, running, and cancelling subscriptions", () => {
    const tasks: TaskSummary[] = [
      { ...taskBase, id: "8ab6e26d-ea2a-49f0-8a8f-8d578c83c456", status: "queued" },
      { ...taskBase, id: "004c56dc-ffae-4fb5-a859-c035ca1d37df", status: "running" },
      { ...taskBase, id: "b72adfd1-1d2b-497c-a4b2-c2f74914a4bb", status: "cancelling" },
      { ...taskBase, id: "9ff7ba8c-7d6e-474a-b4dc-84a79739e357", status: "succeeded" },
    ];
    expect(activeTaskIds(tasks)).toEqual([
      "8ab6e26d-ea2a-49f0-8a8f-8d578c83c456",
      "004c56dc-ffae-4fb5-a859-c035ca1d37df",
      "b72adfd1-1d2b-497c-a4b2-c2f74914a4bb",
    ]);
  });

  it("deduplicates and orders replayed and live events", () => {
    const first = event(1);
    const third = event(3);
    const merged = mergeTaskEvent([third], first);
    expect(merged.map((item) => item.id)).toEqual([1, 3]);
    expect(mergeTaskEvent(merged, first)).toBe(merged);
  });

  it("projects typed event state without decreasing the record cursor", () => {
    const task: TaskSummary = {
      ...taskBase,
      id: "8ab6e26d-ea2a-49f0-8a8f-8d578c83c456",
      status: "running",
      next_record_sequence: 7,
    };
    const projected = applyTaskEvent(task, {
      ...event(4),
      status: "succeeded",
      statistics: { ...emptyStatistics, discovered: 6, processed: 6, copied: 6 },
      next_record_sequence: 5,
    });

    expect(projected).toMatchObject({
      status: "succeeded",
      next_record_sequence: 7,
      statistics: { discovered: 6, processed: 6, copied: 6 },
    });
    expect(applyTaskEvent(task, { ...event(5), task_id: "004c56dc-ffae-4fb5-a859-c035ca1d37df" })).toBe(task);
  });

  it("keeps a terminal snapshot when a delayed progress event arrives", () => {
    const task = {...taskBase,id: event(1).task_id, status:"running" as const};
    const complete = applyTaskEvent(task,{...event(8),status:"succeeded"});
    expect(complete.next_event_sequence).toBe(9);
    expect(applyTaskEvent(complete,{...event(7),status:"running"})).toBe(complete);
  });

  it("accepts typed status while keeping legacy status-less events readable", () => {
    expect(taskEventSchema.parse({ ...event(6), status: "succeeded" }).status).toBe("succeeded");
    expect(taskEventSchema.parse(event(7)).status).toBeUndefined();
  });

  it("keeps only the newest progress event while preserving terminal events", () => {
    const firstProgress = { ...event(1), kind: "progress" };
    const retrying = { ...event(2), kind: "retrying" };
    const latestProgress = { ...event(3), kind: "progress" };
    const failed = { ...event(4), kind: "failed" };

    expect(coalesceProgressEvents([latestProgress, failed, firstProgress, retrying])).toEqual([
      retrying,
      latestProgress,
      failed,
    ]);
    expect(mergeTaskEvent([firstProgress], latestProgress)).toEqual([latestProgress]);
  });
});
