import { Activity, ArrowRight, ChevronRight, CircleDashed, CloudDownload, CloudUpload, FolderSync, Gauge, Layers3, ListTodo, Radar } from "lucide-react";

import { useShellStore } from "@/app/shell-store";
import ShinyText from "@/components/react-bits/ShinyText";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { activeTaskStatuses } from "@/features/tasks/task-event-model";
import { useTasksQuery } from "@/features/tasks/task-queries";
import { isTransferTask, taskBytePresentation, taskFileProgress, taskOperationLabel, taskProgress, taskSourceTitle } from "@/features/tasks/task-result-model";
import type { StorageLocation, TaskSummary } from "@/lib/domain";
import { displayWindowsPath, formatBytes, formatDateTime } from "@/lib/formatters";
import { taskStatusLabels } from "@/lib/labels";
import { TransferCore } from "./transfer-core";

export function TransferHeader() {
  const { data } = useTasksQuery();
  const running = data?.filter((task) => task.status === "running");
  const queued = data?.filter((task) => task.status === "queued");
  const speed = running?.reduce((rate, task) => rate + (isTransferTask(task) ? task.statistics.speed_bytes_per_second : 0), 0);
  const [amount, unit] = formatBytes(speed).split(" ");
  return <header className="transfer-hero">
    <TransferCore moving={Boolean(running?.length)} />
    <div className="hero-content">
      <h1><ShinyText text="传输中心" color="var(--ft-text)" shineColor="var(--ft-aqua)" speed={1.8} delay={5} /></h1>
      <dl className="telemetry">
        <div title="运行中传输任务的平均速度之和"><dt><Gauge />传输速度</dt><dd>{amount} <small>{unit && unit + '/s'}</small></dd></div>
        <div><dt><Activity />运行中</dt><dd>{running?.length ?? '—'}</dd></div>
        <div><dt><ListTodo />排队中</dt><dd>{queued?.length ?? '—'}</dd></div>
      </dl>
    </div>
  </header>;
}

function locationText(value: StorageLocation | null | undefined) {
  return !value ? "" : value.storage === "obs" ? value.location : displayWindowsPath(value.location.path);
}

function QueueRow({ task }: { task: TaskSummary }) {
  const select = useShellStore((s) => s.selectTask);
  const batch = task.request.batch_items;
  const item = batch?.[0] ?? task.request;
  const { path, label } = taskSourceTitle(task);
  const destination = locationText(item.destination);
  const action = taskOperationLabel(task);
  const Icon = item.source?.storage === "obs" && item.destination?.storage === "local" ? CloudDownload : task.operation === "sync" ? FolderSync : item.destination?.storage === "obs" ? CloudUpload : Layers3;
  const { percent: ratio } = taskProgress(task);
  const active = activeTaskStatuses.has(task.status);
  const bytes = taskBytePresentation(task).tableValue;
  const tone = task.status === "succeeded" ? "success" : active ? "info" : task.status === "failed" ? "danger" : "warning";
  return <button type="button" className="queue-row" onClick={() => select(task.id)}>
    <span className="queue-icon"><Icon /></span>
    <span className="min-w-0"><strong className="block truncate" title={path}>{label}</strong>
      <span className="queue-caption"><span>{action}</span>{destination && <><ArrowRight/><span className="truncate" title={destination}>{destination}</span></>}</span>
    </span>
    <span className="min-w-0"><span className="block truncate" title={bytes}>{bytes.split("（")[0]}</span><span className="queue-caption">{taskFileProgress(task)}</span></span>
    <span>{active ? <><span>{task.status === "running" && isTransferTask(task) ? formatBytes(task.statistics.speed_bytes_per_second) + '/s' : taskStatusLabels[task.status]}</span>
      <span className="progress-track" title={ratio === null ? "总量待统计" : ratio + "%"}><i style={ratio === null ? undefined : { width: ratio + '%' }} data-unknown={ratio === null}/></span></> : <span className="queue-caption">{formatDateTime(task.created_at)}</span>}</span>
    <Badge tone={tone}>{taskStatusLabels[task.status]}</Badge><ChevronRight aria-hidden="true" />
  </button>;
}

export function TransferQueue() {
  const { data, isPending, isError, refetch } = useTasksQuery();
  const navigate = useShellStore((s) => s.setActivePage);
  const active = data?.filter((task) => activeTaskStatuses.has(task.status)) ?? [];
  const recent = data?.filter((task) => !activeTaskStatuses.has(task.status)) ?? [];
  const rows = [...active, ...recent].slice(0, 6);
  return <section className="queue" aria-label="最近任务">
    <div className="queue-title"><h2><Radar />{active.length ? "传输队列" : "最近任务"}</h2>
      <Button variant="ghost" size="sm" onClick={() => navigate("history")}>查看全部<ChevronRight data-icon="inline-end" /></Button></div>
    {isPending ? <Skeleton className="h-24" /> : isError ? <div className="queue-empty">无法加载任务<Button size="sm" onClick={() => void refetch()}>重试</Button></div> : rows.length ? rows.map(task => <QueueRow key={task.id} task={task} />) :
      <div className="queue-empty"><span className="orbit"><CircleDashed /><Layers3 /></span><div><strong>暂无传输任务</strong><p>创建任务后，可在这里跟踪进度、速度和传输结果。</p></div>
        <Button size="sm" onClick={() => navigate("browser")}><CloudDownload data-icon="inline-start" />浏览云端文件</Button></div>}
  </section>;
}
