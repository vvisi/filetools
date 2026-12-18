import type { TaskSummary } from "@/lib/domain";
import { emptyStatistics } from "@/lib/domain";

import { taskProgress, taskBytePresentation, taskFileProgress } from "@/features/tasks/task-result-model";

const baseTask: TaskSummary = {
  schema_version: 1,
  id: "8ab6e26d-ea2a-49f0-8a8f-8d578c83c456",
  operation: "sync",
  status: "running",
  created_at: "2026-08-28T00:00:00Z",
  started_at: "2026-08-28T00:00:01Z",
  finished_at: null,
  request: {
    schema_version: 1,
    operation: "sync",
    source: null,
    destination: null,
    recursive: true,
    dry_run: false,
    options: {},
    conflict_rule: { equal_content: "skip", different_content: "overwrite" },
  },
  concurrency: null,
  statistics: emptyStatistics,
  result: null,
  error: null,
  obsutil_version: "5.8.3",
  next_event_sequence: 1,
  next_record_sequence: 1,
};

describe("task result presentation", () => {
  it("does not present a sampled byte total as full progress", () => {
    const task: TaskSummary = {
      ...baseTask,
      capacity: { basis: "large_scale_minimum" } as TaskSummary["capacity"],
      statistics: { ...emptyStatistics, discovered: 10, processed: 10, bytes: 4096, total_bytes: 4096 },
    };
    expect(taskBytePresentation(task).metricValue).toBe("4 KB / 总大小待统计");
    expect(taskProgress(task).percent).toBeNull();
    expect(taskProgress(task).detail).toContain("已发现 10 项");
    expect(taskBytePresentation({ ...task, status: "failed" }).metricValue).toBe("4 KB / 总大小待统计");
    expect(taskBytePresentation({ ...task, status: "succeeded" }).metricValue).toBe("4 KB / 4 KB");
  });

  it("counts skipped files as handled and waits for terminal success before 100 percent", () => {
    const task: TaskSummary = {
      ...baseTask,
      capacity: { basis: "exact_item_count", item_count: 10 } as TaskSummary["capacity"],
      statistics: { ...emptyStatistics, discovered: 10, processed: 10, copied: 4, skipped: 6 },
    };
    expect(taskProgress(task).percent).toBe(99);
    expect(taskProgress(task).detail).toBe("10 / 10 项");
    expect(taskProgress({ ...task, statistics: { ...task.statistics, discovered: 11 } }).percent).toBeNull();
    expect(taskProgress({ ...task, status: "succeeded" }).percent).toBe(100);
    expect(taskProgress({ ...task, status: "cancelled" }).percent).toBeNull();
    expect(taskProgress({ ...task, status: "cancelling" }).percent).toBeNull();
    expect(taskProgress({ ...task, status: "queued" }).percent).toBeNull();
  });
  it("distinguishes an exact total, an unknown running total, and a terminal empty result", () => {
    const exactTask = { ...baseTask, statistics: { ...emptyStatistics, discovered: 1_897 } };
    expect(taskFileProgress(exactTask)).toBe("0/1897");
    expect(taskFileProgress(exactTask, { ...emptyStatistics, processed: 5, discovered: 2_073 })).toBe("5/1897");
    expect(taskFileProgress(baseTask)).toBe("0/未知");
    expect(taskFileProgress({ ...baseTask, status: "succeeded" })).toBe("0/0");
    expect(taskFileProgress({ ...baseTask, status: "failed" })).toBe("0/未知");
    expect(taskFileProgress({ ...baseTask, status: "cancelled" })).toBe("0/未知");
  });

  it("preserves an exact preflight zero from capacity metadata", () => {
    const task = {
      ...baseTask,
      capacity: {
        schema_version: 1,
        engine: "obsutil" as const,
        basis: "exact_item_count" as const,
        item_count: 0,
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
      },
    };
    expect(taskFileProgress(task)).toBe("0/0");
  });

  it("uses terminal discovered evidence for a completed large-scale task", () => {
    const task = {
      ...baseTask,
      status: "succeeded" as const,
      capacity: {
        schema_version: 1,
        engine: "aws_cli" as const,
        basis: "large_scale_minimum" as const,
        item_count: null,
        large_mode: true,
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
      },
    };

    expect(taskFileProgress(task)).toBe("0/0");
    expect(taskFileProgress({ ...task, statistics: { ...emptyStatistics, discovered: 7, processed: 7 } })).toBe("7/7");
  });

  it("uses reconciled terminal file totals instead of a selected-prefix count", () => {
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
    const downloaded = {
      ...baseTask,
      operation: "copy" as const,
      status: "succeeded" as const,
      statistics: { ...emptyStatistics, discovered: 13, processed: 13, copied: 13 },
      capacity: selectedPrefixCapacity,
    };
    const moved = {
      ...baseTask,
      operation: "move" as const,
      status: "succeeded" as const,
      statistics: { ...emptyStatistics, discovered: 1_966, processed: 1_966, moved: 1_966 },
      capacity: selectedPrefixCapacity,
    };

    expect(taskFileProgress(downloaded)).toBe("13/13");
    expect(taskFileProgress(moved)).toBe("1966/1966");
  });

  it("prefers the exact preflight total over a historical provider work total", () => {
    const task = {
      ...baseTask,
      statistics: { ...emptyStatistics, discovered: 2_073, processed: 1_897 },
      capacity: {
        schema_version: 1,
        engine: "obsutil" as const,
        basis: "exact_item_count" as const,
        item_count: 1_897,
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
      },
    };

    expect(taskFileProgress(task)).toBe("1897/1897");
  });

  it("adds byte percentage only while a transfer is nonterminal", () => {
    const statistics = { ...emptyStatistics, bytes: 3_072, total_bytes: 4_096 };
    expect(taskBytePresentation(baseTask, statistics).metricValue).toBe("3 KB / 4 KB（字节 75%）");
    expect(taskBytePresentation({ ...baseTask, status: "succeeded" }, statistics).metricValue).toBe("3 KB / 4 KB");
  });
});
