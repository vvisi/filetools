import { ArrowDownToLine, CloudUpload, FolderOpen, LoaderCircle, MousePointer2 } from "lucide-react";
import { useQuery } from "@tanstack/react-query";
import { useEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";

import { useShellStore } from "@/app/shell-store";
import SpotlightCard from "@/components/react-bits/SpotlightCard";
import { startCheckedTask, taskProblem } from "@/features/tasks/start-task";
import { useToast } from "@/components/ui/toast-context";
import { MAX_TASK_BATCH_ITEMS, taskRequestSchema, type ObsEntry, type ObsProfile, type TaskRequest } from "@/lib/domain";
import { normalizeProfileObsLocation, profileDefaultObsLocation } from "@/lib/obs";
import { fileToolsClient } from "@/lib/tauri-client";

type UploadSource = Awaited<ReturnType<typeof fileToolsClient.inspectUploadSources>>[number];
type Intent = "browser_upload" | "browser_download";
type Drag = { id: number; x: number; y: number; entries: ObsEntry[]; moving: boolean };

function ensureUnique(names: string[]) {
  if (!names.length || names.length > MAX_TASK_BATCH_ITEMS) throw new DropError("一次最多选择 4,096 项。可将多个文件放进同一文件夹后拖入。");
  if (new Set(names).size !== names.length) throw new DropError("存在同名目标，请分批传输或先重命名。");
}

class DropError extends Error {}

function downloadName(entry: ObsEntry, isWindows: boolean) {
  const name = entry.kind === "directory" ? entry.name.replace(/\/$/u, "") : entry.name;
  if (!name || name === "." || name === ".." || name.includes("/") || name.includes("\0")) {
    throw new DropError("名称无法作为单个文件或文件夹保存。 " + entry.name);
  }
  const reserved = /^(?:con|prn|aux|nul|com[1-9¹²³]|lpt[1-9¹²³])(?:\.|$)/iu;
  if (isWindows && (name !== name.trim() || /[<>:"/\\|?*]/u.test(name) || name.endsWith(".") || reserved.test(name))) {
    throw new DropError("名称不适用于 Windows，请先在云端重命名后再下载。 " + entry.name);
  }
  return isWindows ? name.toLowerCase() : name;
}

export function uploadRequest(sources: UploadSource[], profile: ObsProfile, location: string): TaskRequest {
  const boundary = profileDefaultObsLocation(profile);
  const directory = normalizeProfileObsLocation(location, profile);
  if (!boundary || !directory.endsWith("/")) throw new DropError("请打开目标文件夹后重新上传。");
  ensureUnique(sources.map(source => source.name));
  const items = sources.map(source => {
    if (!source.name || /[\\/]/u.test(source.name) || source.name === "." || source.name === "..") throw new DropError("文件名无效，请重新选择。");
    const target = directory + source.name + (source.directory ? "/" : "");
    if (normalizeProfileObsLocation(target, profile) !== target) throw new DropError("目标路径无效，请重新选择。");
    return {
      source: { storage: "local", location: { root: source.root, path: source.path } },
      destination: { storage: "obs", location: target, scope: { profile_id: profile.id, endpoint: profile.endpoint, boundary } },
      recursive: source.directory, options: {},
    };
  });
  return taskRequestSchema.parse({
    schema_version: 1, operation: "copy", dry_run: false,
    ...(items.length === 1 ? items[0] : { source: null, destination: null, recursive: false, batch_items: items }),
    conflict_rule: { equal_content: "skip", different_content: "overwrite" }, options: { task_intent: "browser_upload" },
  });
}

interface DropOptions {
  profile: ObsProfile | null;
  location: string | null;
  contextEpoch: number;
  selection: ObsEntry[];
  makeDownload: (entries: ObsEntry[], directory: string, platform: string) => TaskRequest;
  onCreated: (id: string, uploaded: boolean) => void;
}

export function useDropTransfers({ profile, location, contextEpoch, selection, makeDownload, onCreated }: DropOptions) {
  const active = useShellStore(state => state.activePage === "browser");
  const capabilitiesQuery = useQuery({ queryKey: ["capabilities", "browser-drop"], queryFn: () => fileToolsClient.getCapabilities() });
  const isWindows = capabilitiesQuery.data?.platform === "windows";
  const { toast } = useToast();
  const [busy, setBusy] = useState(false);
  const [incoming, setIncoming] = useState(false);
  const [outgoing, setOutgoing] = useState(0);
  const [over, setOver] = useState(false);
  const gesture = useRef<Drag | null>(null);
  const epoch = useRef(0);
  const locked = useRef(false);
  const downloadZone = useRef<HTMLButtonElement>(null);
  const dragLabel = useRef<HTMLDivElement>(null);
  const uploadZone = useRef<HTMLButtonElement>(null);
  const canTransfer = Boolean(profile && location);
  const latest = useRef({ active, busy, upload });
  latest.current = { active, busy, upload };

  useEffect(() => {
    ++epoch.current;
    locked.current = false;
    setBusy(false);
    setIncoming(false);
    gesture.current = null;
    setOutgoing(0);
    setOver(false);
    const invalidate = () => { epoch.current += 1; };
    return invalidate;
  }, [active, contextEpoch, profile?.endpoint]);

  function start() {
    if (!active || locked.current || !profile || !location) return null;
    locked.current = true;
    setBusy(true);
    return ++epoch.current;
  }

  function finish(ticket: number) {
    if (ticket !== epoch.current) return;
    setBusy(false);
    locked.current = false;
  }

  function fail(ticket: number, error: unknown) {
    if (ticket === epoch.current) toast({ tone: "error", title: "未能创建传输任务", description: error instanceof DropError ? error.message : taskProblem(error) });
  }

  async function inspect(ticket: number, request: TaskRequest, intent: Intent) {
    if (ticket !== epoch.current) return;
    const preflight = await fileToolsClient.preflightTask(request);
    const task = await startCheckedTask(preflight, () => ticket === epoch.current && latest.current.active,
      message => toast({ tone: "info", title: message }));
    if (ticket === epoch.current) onCreated(task.id, intent === "browser_upload");
  }

  async function upload(paths?: string[], pickerMode: "source" | "file" | "directory" = "source") {
    const ticket = start();
    if (ticket === null || !profile || !location) return;
    try {
      if (!paths) {
        const selected = await fileToolsClient.selectLocalPath(pickerMode);
        if (!selected || ticket !== epoch.current) return;
        paths = [selected];
      }
      if (paths.length === 0) return;
      ensureUnique(paths);
      const sources = await fileToolsClient.inspectUploadSources(paths);
      if (ticket !== epoch.current) return;
      if (sources.length !== paths.length) throw new DropError("部分来源不可用，请检查文件后重新拖入。");
      await inspect(ticket, uploadRequest(sources, profile, location), "browser_upload");
    } catch (error) { fail(ticket, error); } finally { finish(ticket); }
  }

  async function download(entries: ObsEntry[], external: boolean) {
    const ticket = start();
    if (ticket === null) return;
    try {
      if (entries.some(entry => entry.kind !== entries[0]?.kind || entry.kind === "bucket")) throw new DropError("请分开下载文件和文件夹。");
      ensureUnique(entries.map(entry => downloadName(entry, isWindows)));
      let folder = external && isWindows ? await fileToolsClient.resolveDownloadDrop() : null;
      if (ticket !== epoch.current) return;
      folder ??= await fileToolsClient.selectLocalPath("directory");
      if (!folder || ticket !== epoch.current) return;
      await inspect(ticket, makeDownload(entries, folder, capabilitiesQuery.data?.platform ?? "unknown"), "browser_download");
    } catch (error) { fail(ticket, error); } finally { finish(ticket); }
  }

  useEffect(() => {
    if (!active || !canTransfer || !("__TAURI_INTERNALS__" in window)) return;
    let disposed = false;
    let stop: (() => void) | undefined;
    void import("@tauri-apps/api/window").then(({ getCurrentWindow }) => {
      if (disposed) return;
      return getCurrentWindow().onDragDropEvent(({ payload }) => {
        if (disposed || !latest.current.active) return;
        if (payload.type === "leave") { setIncoming(false); return; }
        const element = document.elementFromPoint(payload.position.x / window.devicePixelRatio, payload.position.y / window.devicePixelRatio);
        const accepted = !latest.current.busy && Boolean(element?.closest(".browser-page")) && !document.querySelector('[role="dialog"]');
        setIncoming(accepted && payload.type !== "drop");
        if (accepted && payload.type === "drop") void latest.current.upload(payload.paths);
      });
    }).then(dispose => {
      if (disposed) dispose?.(); else stop = dispose;
    }).catch(() => {
      if (!disposed) toast({ tone: "error", title: "拖入暂不可用", description: "请使用上传按钮选择文件或文件夹。" });
    });
    return () => { disposed = true; stop?.(); };
  }, [active, canTransfer, contextEpoch, toast]);

  function cancelDrag() {
    gesture.current = null;
    setOutgoing(0);
    setOver(false);
  }

  useEffect(() => {
    if (!outgoing) return;
    const cancel = (event: KeyboardEvent) => { if (event.key === "Escape") cancelDrag(); };
    window.addEventListener("keydown", cancel);
    window.addEventListener("blur", cancelDrag);
    return () => { window.removeEventListener("keydown", cancel); window.removeEventListener("blur", cancelDrag); };
  }, [outgoing]);

  function hitZone(event: ReactPointerEvent) {
    const rect = downloadZone.current?.getBoundingClientRect();
    return Boolean(rect && event.clientX >= rect.left && event.clientX <= rect.right && event.clientY >= rect.top && event.clientY <= rect.bottom);
  }

  const preventClick = useRef(false);
  function rowDrag(entry: ObsEntry) {
    return {
      onPointerDown(event: ReactPointerEvent<HTMLTableRowElement>) {
        preventClick.current = false;
        if (event.button !== 0 || busy || entry.kind === "bucket" || (event.target as Element).closest("input,td:last-child")) return;
        const entries = selection.some(value => value.location === entry.location) ? selection : [entry];
        gesture.current = { id: event.pointerId, x: event.clientX, y: event.clientY, moving: false, entries };
        // Capture on the original target so a normal click still opens a folder.
        (event.target as Element).setPointerCapture?.(event.pointerId);
      },
      onPointerMove(event: ReactPointerEvent<HTMLTableRowElement>) {
        const drag = gesture.current;
        if (!drag || drag.id !== event.pointerId) return;
        if (!drag.moving && Math.hypot(event.clientX - drag.x, event.clientY - drag.y) < 6) return;
        drag.moving = true;
        preventClick.current = true;
        const overTarget = hitZone(event);
        const chip = dragLabel.current;
        if (chip) {
          const x = Math.max(12, Math.min(window.innerWidth - 255, event.clientX + 14));
          const below = overTarget ? (downloadZone.current?.getBoundingClientRect().bottom ?? event.clientY) + 10 : event.clientY + 18;
          const y = Math.max(12, Math.min(window.innerHeight - 72, below));
          chip.style.transform = "translate3d(" + x + "px," + y + "px,0)";
        }
        setOutgoing(drag.entries.length);
        setOver(overTarget);
      },
      onPointerUp(event: ReactPointerEvent<HTMLTableRowElement>) {
        const drag = gesture.current;
        if (!drag || drag.id !== event.pointerId) return;
        cancelDrag();
        if (!drag.moving) return;
        const external = event.clientX < 0 || event.clientX >= innerWidth || event.clientY < 0 || event.clientY >= innerHeight;
        if (external || hitZone(event)) void download(drag.entries, external);
      },
      onLostPointerCapture: cancelDrag,
      onPointerCancel: cancelDrag,
      onClickCapture(event: React.MouseEvent) {
        if (preventClick.current && event.detail) { event.preventDefault(); event.stopPropagation(); }
        preventClick.current = false;
      },
    };
  }

  return { rowDrag, download, controls: <>
    <div className="drop-ports" data-dragging={outgoing > 0} hidden={!canTransfer}>
      <SpotlightCard className="drop-port" spotlightColor="var(--ft-aqua)" intensity={0.12}>
        {isWindows ? <button ref={uploadZone} type="button" aria-label="上传文件或文件夹" onClick={() => void upload()} disabled={!canTransfer || busy}>
          <span className="port-icon"><CloudUpload /></span><span><strong>上传至当前目录</strong><small>拖入或点击选择，同名文件将被覆盖</small></span>
          <FolderOpen className="ml-auto" />
        </button> : <div className="drop-source-actions">
          <button ref={uploadZone} type="button" aria-label="选择文件上传" onClick={() => void upload(undefined, "file")} disabled={!canTransfer || busy}>
            <span className="port-icon"><CloudUpload /></span><span><strong>选择文件上传</strong><small>同名文件将被覆盖</small></span>
          </button>
          <button type="button" aria-label="选择文件夹上传" onClick={() => void upload(undefined, "directory")} disabled={!canTransfer || busy}>
            <span className="port-icon"><FolderOpen /></span><span><strong>选择文件夹上传</strong><small>包含其中的子目录和文件</small></span>
          </button>
        </div>}
      </SpotlightCard>
      <SpotlightCard className="drop-port" spotlightColor="var(--ft-violet)" intensity={0.13} data-over={over}>
        <button type="button" ref={downloadZone} aria-label="下载到本机" onClick={() => void download(selection, false)} disabled={!canTransfer || busy || (!outgoing && !selection.length)}>
          <span className="port-icon"><ArrowDownToLine /></span><span><strong>{outgoing ? "松开下载 " + outgoing + " 项" : "下载到本机"}</strong><small>{isWindows ? "拖到此处或桌面" : "选择下载目录"}，同名文件将被覆盖</small></span>
          <MousePointer2 className="ml-auto" />
        </button>
      </SpotlightCard>
    </div>
    {incoming && <div className="drop-overlay"><CloudUpload/><strong>松开上传到当前目录</strong><span>{location}</span></div>}
    <div className="drag-chip" hidden={!outgoing} ref={dragLabel}>
      <ArrowDownToLine /><span>正在拖动 {outgoing} 项，按 Esc 取消</span>
    </div>
    {busy && <div className="drag-hint" role="status"><LoaderCircle className="animate-spin" />正在启动传输…</div>}
  </> };
}
