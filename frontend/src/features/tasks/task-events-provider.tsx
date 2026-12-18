import { useCallback, useEffect, useReducer, useRef } from "react";
import { type InfiniteData, useQueryClient } from "@tanstack/react-query";

import { useToast } from "@/components/ui/toast-context";
import { latestSnapshot, taskQueryKeys, useTasksQuery } from "@/features/tasks/task-queries";
import {
  activeTaskStatuses,
  applyTaskEvent,
  isTerminalTaskEvent,
  mergeTaskEvent,
} from "@/features/tasks/task-event-model";
import type { TaskEvent, TaskSummary } from "@/lib/domain";
import { fileToolsClient } from "@/lib/tauri-client";

interface Subscription {
  cancelled: boolean;
  receivedTerminal: boolean;
  unsubscribe: () => Promise<void>;
}

export function TaskEventsProvider({ children }: React.PropsWithChildren) {
  const queryClient = useQueryClient();
  const { toast } = useToast();
  const tasksQuery = useTasksQuery();
  const [retryEpoch, reconnect] = useReducer((n: number) => n + 1, 0);
  const retryTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const subscriptions = useRef(new Map<string, Subscription>());

  const reportSubscriptionError = useCallback((title: string, error: unknown) => {
    const description = error instanceof Error ? error.message : String(error);
    toast({ tone: "error", title, description });
  }, [toast]);

  useEffect(() => {
    const tasks = new Map(tasksQuery.data?.map((task) => [task.id, task]));
    let refreshHistory = false;

    for (const [taskId, subscription] of subscriptions.current) {
      const task = tasks.get(taskId);
      if (!task || !activeTaskStatuses.has(task.status)) {
        if (task && !subscription.receivedTerminal) {
          queryClient.setQueryData<TaskSummary>(taskQueryKeys.detail(taskId), (current) =>
            current && latestSnapshot(current, task),
          );
          void queryClient.invalidateQueries({ queryKey: taskQueryKeys.detail(taskId) });
          refreshHistory = true;
        }
        subscription.cancelled = true;
        void subscription.unsubscribe().catch((error) => reportSubscriptionError("释放任务订阅失败", error));
        subscriptions.current.delete(taskId);
      }
    }
    if (refreshHistory) void queryClient.invalidateQueries({ queryKey: taskQueryKeys.history });

    for (const [taskId, task] of tasks) {
      if (!activeTaskStatuses.has(task.status) || subscriptions.current.has(taskId)) continue;
      const subscription: Subscription = {
        cancelled: false,
        receivedTerminal: false,
        unsubscribe: async () => undefined,
      };
      subscriptions.current.set(taskId, subscription);
      let lastSequence = task.next_event_sequence - 1;
      let status = task.status;
      void fileToolsClient.subscribeTaskEvents(taskId, (event) => {
        if (subscription.cancelled) return;
        queryClient.setQueryData<TaskEvent[]>(taskQueryKeys.events(taskId), (current = []) => mergeTaskEvent(current, event));
        if (event.id <= lastSequence) return;
        lastSequence = event.id;
        const statusChanged = event.status != null && event.status !== status;
        status = event.status ?? status;
        queryClient.setQueryData<TaskSummary>(taskQueryKeys.detail(taskId), (current) =>
          current ? applyTaskEvent(current, event) : current,
        );
        queryClient.setQueriesData<TaskSummary[]>({ queryKey: taskQueryKeys.lists }, (current) =>
          current?.map((task) => applyTaskEvent(task, event)),
        );
        queryClient.setQueriesData<InfiniteData<TaskSummary[]>>({ queryKey: taskQueryKeys.history }, (current) =>
          current && { ...current, pages: current.pages.map((page) =>
            page.some((item) => item.id === taskId) ? page.map((item) => applyTaskEvent(item, event)) : page,
          ) },
        );
        // Status changes can move a task into or out of a filtered history page.
        if (statusChanged || isTerminalTaskEvent(event)) {
          void queryClient.invalidateQueries({ queryKey: taskQueryKeys.history });
        }
        if (isTerminalTaskEvent(event)) {
          subscription.receivedTerminal = true;
          void queryClient.invalidateQueries({ queryKey: taskQueryKeys.lists });
          void queryClient.invalidateQueries({ queryKey: taskQueryKeys.detail(taskId) });
          void queryClient.invalidateQueries({ queryKey: taskQueryKeys.records(taskId) });
        }
      }, lastSequence).then((unsubscribe) => {
        if (subscription.cancelled) void unsubscribe().catch((error) => reportSubscriptionError("释放任务订阅失败", error));
        else {
          subscription.unsubscribe = unsubscribe;
          void queryClient.refetchQueries({ queryKey: taskQueryKeys.lists, type: "active" }, { cancelRefetch: false });
        }
      }).catch((error) => {
        if (subscription.cancelled) return;
        if (subscriptions.current.get(taskId) === subscription) subscriptions.current.delete(taskId);
        if (retryTimer.current === null) {
          retryTimer.current = setTimeout(() => {
            retryTimer.current = null;
            reconnect();
          }, 2_000);
        }

        reportSubscriptionError("任务状态订阅失败", error);
      });
    }
  }, [queryClient, reportSubscriptionError, tasksQuery.data, retryEpoch]);

  useEffect(() => () => {
    for (const subscription of subscriptions.current.values()) {
      subscription.cancelled = true;
      void subscription.unsubscribe().catch((error) => console.error("release task subscription", error));
    }
    subscriptions.current.clear();
    if (retryTimer.current !== null) clearTimeout(retryTimer.current);
  }, []);

  return children;
}
