import { Download, FileSearch, RefreshCw, ShieldCheck, TriangleAlert } from "lucide-react";
import { useMemo, useState } from "react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent } from "@/components/ui/card";
import {
  isActiveIntegrityScanStatus,
  type ObsIntegrityScanController,
} from "@/features/browser/use-obs-integrity-scan";
import { taskProblem } from "@/features/tasks/start-task";
import { downloadBytes, exportMimeType } from "@/lib/export";
import { formatBytes } from "@/lib/formatters";
import { fileToolsClient } from "@/lib/tauri-client";
import type {
  IntegrityVerdict,
  IntegrityVerdictCounts,
  ObsIntegrityScanSnapshot,
  ObsIntegrityScanStatus,
} from "@/lib/domain";

function formatElapsedTime(elapsedMs: number): string {
  const totalSeconds = Math.floor(elapsedMs / 1000);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) return `${hours}:${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
  return `${minutes}:${String(seconds).padStart(2, "0")}`;
}

function integrityScanStatusLabel(status: ObsIntegrityScanStatus): string {
  switch (status) {
    case "running": return "扫描中";
    case "cancelling": return "正在取消";
    case "succeeded": return "扫描完成";
    case "failed": return "扫描失败";
    case "cancelled": return "已取消";
  }
}

function integrityScanStatusTone(status: ObsIntegrityScanStatus): "info" | "success" | "warning" | "danger" {
  switch (status) {
    case "running": return "info";
    case "cancelling": return "warning";
    case "succeeded": return "success";
    case "failed": return "danger";
    case "cancelled": return "warning";
  }
}

const VERDICT_LABELS: Record<IntegrityVerdict, string> = {
  ok: "正常",
  zero_byte: "零字节",
  too_small: "过小",
  not_image: "非图片",
  truncated: "截断",
  suspected_truncated: "疑似截断",
  unsupported: "不支持校验",
  check_failed: "读取失败",
};

const VERDICT_TONES: Record<IntegrityVerdict, "success" | "danger" | "warning" | "info"> = {
  ok: "success",
  zero_byte: "danger",
  too_small: "danger",
  not_image: "danger",
  truncated: "danger",
  suspected_truncated: "warning",
  unsupported: "warning",
  check_failed: "warning",
};

const VERDICT_ORDER: IntegrityVerdict[] = [
  "truncated",
  "suspected_truncated",
  "zero_byte",
  "too_small",
  "not_image",
  "check_failed",
  "unsupported",
  "ok",
];

function verdictCountsEntries(counts: IntegrityVerdictCounts): Array<[IntegrityVerdict, number]> {
  return VERDICT_ORDER.map((verdict) => [verdict, counts[verdict]] as const)
    .map(([verdict, count]) => [verdict, count] as [IntegrityVerdict, number])
    .filter(([, count]) => count > 0);
}

function integrityProgressText(
  snapshot: ObsIntegrityScanSnapshot,
  elapsedMs: number,
): string {
  return `已检查 ${snapshot.objects_checked.toLocaleString("zh-CN")} 张 · 发现 ${snapshot.problems_found.toLocaleString("zh-CN")} 个问题 · ${formatElapsedTime(elapsedMs)}`;
}

interface IntegrityScanPanelProps {
  controller: ObsIntegrityScanController;
  contextMatches: boolean;
  profileMatches: boolean;
  onNavigateBack: () => void;
  onGoToSettings: () => void;
  onRescan: () => void;
  rescanDisabled: boolean;
}

export function IntegrityScanPanel({
  controller,
  contextMatches,
  profileMatches,
  onNavigateBack,
  onGoToSettings,
  onRescan,
  rescanDisabled,
}: IntegrityScanPanelProps) {
  const snapshot = controller.snapshot;
  const status = controller.status;
  const [exporting, setExporting] = useState(false);
  const [verdictFilter, setVerdictFilter] = useState<IntegrityVerdict | "all">("all");
  const [exportError, setExportError] = useState<string | null>(null);

  const problems = useMemo(() => {
    const items = snapshot?.result?.problems ?? [];
    if (verdictFilter === "all") return items;
    return items.filter((item) => item.verdict === verdictFilter);
  }, [snapshot?.result?.problems, verdictFilter]);

  if (snapshot === null || status === null) {
    if (controller.starting) return <p role="status" className="p-3 text-sm">正在启动完整性扫描…</p>;
    if (!controller.error) return null;
    return <div className="flex items-center justify-between gap-2 p-3 text-sm" role="alert">
      {taskProblem(controller.error)}<Button size="sm" onClick={controller.clear}>关闭</Button>
    </div>;
  }

  const active = isActiveIntegrityScanStatus(status);
  const progress = integrityProgressText(snapshot, controller.elapsedMs);

  async function exportResult(format: "json" | "csv") {
    if (snapshot === null || exporting) return;
    setExporting(true);
    setExportError(null);
    try {
      const bytes = await fileToolsClient.exportObsIntegrityScan(snapshot.scan_id, format);
      downloadBytes(bytes, `integrity-scan-${snapshot.scan_id.slice(0, 8)}.${format}`, exportMimeType(format));
    } catch (error) {
      setExportError(error instanceof Error ? error.message : "导出失败");
    } finally {
      setExporting(false);
    }
  }

  if (!contextMatches || !controller.detailsOpen) {
    return <section aria-label="后台完整性扫描" className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-[var(--ft-border)] bg-[var(--ft-surface)] px-4 py-3 shadow-[var(--ft-shadow)]">
      <div className="min-w-0">
        <div className="flex flex-wrap items-center gap-2"><Badge tone={integrityScanStatusTone(status)}>{integrityScanStatusLabel(status)}</Badge>{snapshot.resumed ? <Badge tone="info">续扫</Badge> : null}<span className="text-sm font-semibold">图片完整性扫描</span></div>
        <p className="mt-1 break-all font-mono text-xs text-[var(--ft-muted)]">{snapshot.location}</p>
        <p className="mt-1 text-xs text-[var(--ft-muted)]" aria-live="polite">{progress}</p>
      </div>
      <div className="flex flex-wrap gap-2" role="toolbar" aria-label="后台完整性扫描操作">
        {profileMatches && !contextMatches ? <Button type="button" size="sm" onClick={onNavigateBack}>{status === "succeeded" ? "返回查看结果" : "返回扫描目录"}</Button> : null}
        {contextMatches && !controller.detailsOpen ? <Button type="button" size="sm" onClick={controller.openDetails}>查看扫描</Button> : null}
        {!profileMatches ? <Button type="button" size="sm" onClick={onGoToSettings}>前往设置</Button> : null}
        {controller.error && <p role="alert">{taskProblem(controller.error)}</p>}
        {!active && <Button size="sm" onClick={controller.clear}>关闭</Button>}
        {active ? <Button type="button" size="sm" variant="danger" onClick={() => void controller.cancel()} disabled={controller.cancelling}>{controller.cancelling ? "正在取消" : "取消扫描"}</Button> : null}
      </div>
    </section>;
  }

  const result = snapshot.result;

  return <Card aria-label="图片完整性扫描状态" className="overflow-hidden shadow-none">
    <div className="flex flex-wrap items-start justify-between gap-3 border-b border-[var(--ft-border)] bg-[var(--ft-surface-muted)] px-5 py-4">
      <div className="min-w-0">
        <h2 className="flex items-center gap-2 font-semibold"><ShieldCheck className="size-5 text-[var(--ft-aqua)]"/>图片完整性扫描</h2>
        <p className="mt-1 break-all font-mono text-xs text-[var(--ft-muted)]">{snapshot.location}</p>
        <p className="mt-1 text-xs text-[var(--ft-muted)]">{progress}</p>
      </div>
      <div className="flex flex-wrap items-center gap-2">{snapshot.resumed && <Badge tone="info">续扫</Badge>}
        <Badge tone={integrityScanStatusTone(status)}>{integrityScanStatusLabel(status)}</Badge>
        {active && <>
          <Button type="button" size="sm" onClick={controller.closeDetails}>后台运行</Button>
          <Button type="button" size="sm" variant="danger" onClick={() => void controller.cancel()} disabled={controller.cancelling}>{controller.cancelling ? "正在取消…" : "取消扫描"}</Button>
        </>}
      </div>
    </div>
    <CardContent className={active ? "space-y-2 py-2" : "space-y-4"}>
      {active ? <div role="progressbar" aria-label="完整性扫描进度" aria-valuetext={progress} className="space-y-2">
        <div className="scan-track"><i /></div>
      </div> : null}
      {result ? <div className="flex flex-wrap gap-2" aria-label="判定分布">
        {verdictCountsEntries(result.counts).map(([verdict, count]) => (
          <button
            key={verdict}
            type="button"
            className="rounded-full transition-opacity focus-visible:outline focus-visible:outline-2 focus-visible:outline-[var(--ft-accent)]"
            style={{ opacity: verdictFilter === verdict ? 1 : 0.65 }}
            aria-pressed={verdictFilter === verdict}
            onClick={() => setVerdictFilter(verdictFilter === verdict ? "all" : verdict)}
          >
            <Badge tone={VERDICT_TONES[verdict]}>{`${VERDICT_LABELS[verdict]} ${count.toLocaleString("zh-CN")}`}</Badge>
          </button>
        ))}
      </div> : null}
      {result && result.problems_truncated > 0 ? <div className="flex items-start gap-2 rounded-lg border border-[var(--ft-warning-border)] bg-[var(--ft-warning-soft)] p-3 text-sm text-[var(--ft-warning)]">
        <TriangleAlert className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
        <span>{`问题项超过保留上限，仅保留前 ${result.problems.length.toLocaleString("zh-CN")} 条，另有 ${result.problems_truncated.toLocaleString("zh-CN")} 条未在列表中显示，完整统计见导出说明。`}</span>
      </div> : null}
      {status === "succeeded" && result ? (result.problems.length === 0
        ? <div className="flex items-start gap-2 rounded-lg border border-[var(--ft-success-border)] bg-[var(--ft-success-soft)] p-3 text-sm text-[var(--ft-success)]">
            <ShieldCheck className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
            <span>{`${result.objects_matched.toLocaleString("zh-CN")} 张图片未发现截断或结构损坏。`}</span>
          </div>
        : <div className="overflow-hidden rounded-lg border border-[var(--ft-border)]" role="region" aria-label="问题对象列表">
            <table className="w-full text-left text-sm">
              <thead className="bg-[var(--ft-surface-muted)] text-xs text-[var(--ft-muted)]">
                <tr>
                  <th scope="col" className="px-3 py-2 font-medium">文件位置</th>
                  <th scope="col" className="px-3 py-2 font-medium">大小</th>
                  <th scope="col" className="px-3 py-2 font-medium">格式</th>
                  <th scope="col" className="px-3 py-2 font-medium">判定</th>
                </tr>
              </thead>
              <tbody>
                {problems.map((item) => <tr key={item.key} className="border-t border-[var(--ft-border)]">
                  <td className="max-w-96 break-all px-3 py-2 font-mono text-xs">{item.key}</td>
                  <td className="whitespace-nowrap px-3 py-2 tabular-nums">{formatBytes(item.size)}</td>
                  <td className="whitespace-nowrap px-3 py-2">{item.format === "jpeg" ? "JPEG" : "TIFF"}</td>
                  <td className="whitespace-nowrap px-3 py-2"><Badge tone={VERDICT_TONES[item.verdict]}>{VERDICT_LABELS[item.verdict]}</Badge></td>
                </tr>)}
              </tbody>
            </table>
          </div>) : null}
      {status === "failed" && snapshot.error ? <div className="flex items-start gap-2 rounded-lg border border-[var(--ft-danger-border)] bg-[var(--ft-danger-soft)] p-3 text-sm text-[var(--ft-danger)]"><TriangleAlert className="mt-0.5 size-4 shrink-0" aria-hidden="true" /><span>{taskProblem(snapshot.error)}</span></div> : null}
      {status === "cancelled" ? <div className="flex items-start gap-2 rounded-lg border border-[var(--ft-warning-border)] bg-[var(--ft-warning-soft)] p-3 text-sm text-[var(--ft-warning)]"><TriangleAlert className="mt-0.5 size-4 shrink-0" aria-hidden="true" /><span>扫描已停止。继续时会优先使用已保存的进度。</span></div> : null}
      {controller.error ? <div className="flex items-start gap-2 rounded-lg border border-[var(--ft-warning-border)] bg-[var(--ft-warning-soft)] p-3 text-sm text-[var(--ft-warning)]"><TriangleAlert className="mt-0.5 size-4 shrink-0" aria-hidden="true" /><span>{taskProblem(controller.error)}</span></div> : null}
      {exportError ? <div className="flex items-start gap-2 rounded-lg border border-[var(--ft-warning-border)] bg-[var(--ft-warning-soft)] p-3 text-sm text-[var(--ft-warning)]"><TriangleAlert className="mt-0.5 size-4 shrink-0" aria-hidden="true" /><span>{exportError}</span></div> : null}
      <div className="flex flex-wrap justify-end gap-2 empty:hidden" role="toolbar" aria-label="完整性扫描操作">
        {controller.error && active ? <Button type="button" size="sm" onClick={() => void controller.refresh()}><RefreshCw className="size-4" aria-hidden="true" />刷新状态</Button> : null}
        {!active && <>
          <Button type="button" size="sm" onClick={controller.clear}>关闭面板</Button>
          <Button type="button" size="sm" onClick={onRescan} disabled={rescanDisabled}><FileSearch className="size-4" aria-hidden="true" />{status === "cancelled" ? "继续扫描" : "重新扫描"}</Button>
          {status === "succeeded" && result ? <>
            <Button type="button" size="sm" onClick={() => void exportResult("csv")} disabled={exporting}><Download className="size-4" aria-hidden="true" />导出 CSV</Button>
            <Button type="button" size="sm" variant="primary" onClick={() => void exportResult("json")} disabled={exporting}><Download className="size-4" aria-hidden="true" />导出 JSON</Button>
          </> : null}
        </>}
      </div>
    </CardContent>
  </Card>;
}
