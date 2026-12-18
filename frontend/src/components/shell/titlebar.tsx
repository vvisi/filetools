import { UpdateIndicator } from "@/features/settings/app-updates";
import { Moon, Square, Sun, X, Minus } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";

import { useShellStore } from "@/app/shell-store";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useTasksQuery } from "@/features/tasks/task-queries";
import { activeTaskIds } from "@/features/tasks/task-event-model";
import { useToast } from "@/components/ui/toast-context";
import { normalizeClientError } from "@/lib/errors";
import { Navigation } from "./navigation";
import { fileToolsClient } from "@/lib/tauri-client";

async function currentWindow() {
  return (await import("@tauri-apps/api/window")).getCurrentWindow();
}

export function Titlebar() {
  const theme = useShellStore((state) => state.theme);
  const setTheme = useShellStore((state) => state.setTheme);
  const { toast } = useToast();
  const tasksQuery = useTasksQuery();
  const activeTaskCount = activeTaskIds(tasksQuery.data ?? []).length;
  const runningTaskCount = tasksQuery.data?.filter(task => task.status === "running").length ?? 0;
  const [closeDialogOpen, setCloseDialogOpen] = useState(false);
  const [closing, setClosing] = useState(false);
  const [closeError, setCloseError] = useState<string | null>(null);
  const [windowMenuOpen, setWindowMenuOpen] = useState(false);

  function cycleTheme() {
    setTheme(theme === "system" ? "light" : theme === "light" ? "dark" : "system");
  }

  const notifyCloseFailure = useCallback((error: unknown) => {
    const normalized = normalizeClientError(error);
    toast({ tone: "error", title: "关闭应用失败", description: normalized.message });
    return normalized.message;
  }, [toast]);

  async function handleDrag(event: React.MouseEvent<HTMLDivElement>) {
    if (event.button !== 0 || (event.target as HTMLElement).closest("[data-no-drag]")) return;
    const appWindow = await currentWindow();
    if (event.detail === 2) await appWindow.toggleMaximize();
    else await appWindow.startDragging();
  }

  const handleClose = useCallback(async () => {
    setCloseError(null);
    if (activeTaskCount === 0) {
      try {
        await (await currentWindow()).close();
      } catch (error) {
        notifyCloseFailure(error);
      }
      return;
    }

    let decision: Awaited<ReturnType<typeof fileToolsClient.requestCloseDecision>>;
    try {
      decision = await fileToolsClient.requestCloseDecision();
    } catch (error) {
      setCloseError(notifyCloseFailure(error));
      setCloseDialogOpen(true);
      return;
    }

    if (decision.hasActiveTasks) {
      setCloseDialogOpen(true);
      return;
    }

    try {
      await (await currentWindow()).close();
    } catch (error) {
      notifyCloseFailure(error);
    }
  }, [notifyCloseFailure, activeTaskCount]);

  useEffect(() => {
    function handleWindowShortcut(event: KeyboardEvent) {
      if (event.key === "Escape") setWindowMenuOpen(false);
      if (!event.altKey) return;
      if (event.key === "F4") {
        event.preventDefault();
        void handleClose();
      } else if (event.code === "Space" || event.key === " ") {
        event.preventDefault();
        setWindowMenuOpen(true);
      }
    }
    window.addEventListener("keydown", handleWindowShortcut);
    return () => window.removeEventListener("keydown", handleWindowShortcut);
  }, [handleClose]);

  useEffect(() => {
    if (!("__TAURI_INTERNALS__" in window)) return;
    let active = true;
    let unlisten: (() => void) | undefined;
    void listen("filetools://close-requested", () => {
      if (active) setCloseDialogOpen(true);
    }).then((dispose) => {
      if (active) unlisten = dispose;
      else dispose();
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  async function cancelAndExit() {
    setClosing(true);
    setCloseError(null);
    try {
      await fileToolsClient.cancelTasksAndExit();
    } catch (error) {
      setCloseError(notifyCloseFailure(error));
      setCloseDialogOpen(true);
    } finally {
      setClosing(false);
    }
  }

  const ThemeIcon = theme === "dark" ? Moon : Sun;
  const themeLabel = theme === "system" ? "主题：跟随系统" : theme === "light" ? "主题：浅色" : "主题：深色";

  return <>
    <div id="titlebar" onMouseDown={(event) => void handleDrag(event)} className="chrome relative flex shrink-0 select-none items-center">
      <div className="brand flex items-center gap-2.5">
        <img src="/filetools.svg" alt="" className="size-8" draggable={false} />
        <span className="font-semibold">FileTools</span>
      </div>
      <Navigation />
      <div data-no-drag className="window-actions ml-auto flex items-center gap-1">
        <UpdateIndicator />
        <div className="running-count" aria-label={`运行中任务 ${runningTaskCount} 个`}><i data-busy={runningTaskCount > 0} />运行中 {runningTaskCount}</div>
        <Button type="button" variant="ghost" size="icon" onClick={cycleTheme} aria-label={themeLabel} title={themeLabel}><ThemeIcon className="size-4" aria-hidden="true" /></Button>
        <button type="button" className="inline-flex h-12 w-12 items-center justify-center text-[var(--ft-muted)] hover:bg-[var(--ft-surface-muted)] hover:text-[var(--ft-text)]" aria-label="最小化" onClick={() => void currentWindow().then((window) => window.minimize())}><Minus className="size-4" aria-hidden="true" /></button>
        <button type="button" className="inline-flex h-12 w-12 items-center justify-center text-[var(--ft-muted)] hover:bg-[var(--ft-surface-muted)] hover:text-[var(--ft-text)]" aria-label="最大化或还原" onClick={() => void currentWindow().then((window) => window.toggleMaximize())}><Square className="size-3.5" aria-hidden="true" /></button>
        <button type="button" className="inline-flex h-12 w-12 items-center justify-center text-[var(--ft-muted)] hover:bg-[var(--ft-window-close)] hover:text-white" aria-label="关闭" onClick={() => void handleClose()}><X className="size-4" aria-hidden="true" /></button>
      </div>
      {windowMenuOpen ? <div data-no-drag role="menu" aria-label="窗口菜单" className="absolute right-2 top-11 w-48 rounded-lg border border-[var(--ft-border)] bg-[var(--ft-surface)] p-1 shadow-xl">
        <button type="button" role="menuitem" className="flex h-9 w-full items-center rounded-md px-3 text-sm hover:bg-[var(--ft-surface-muted)]" onClick={() => { setWindowMenuOpen(false); void currentWindow().then((window) => window.minimize()); }}>最小化</button>
        <button type="button" role="menuitem" className="flex h-9 w-full items-center rounded-md px-3 text-sm hover:bg-[var(--ft-surface-muted)]" onClick={() => { setWindowMenuOpen(false); void currentWindow().then((window) => window.toggleMaximize()); }}>最大化或还原</button>
        <button type="button" role="menuitem" className="flex h-9 w-full items-center rounded-md px-3 text-sm text-[var(--ft-danger)] hover:bg-[var(--ft-surface-muted)]" onClick={() => { setWindowMenuOpen(false); void handleClose(); }}>关闭</button>
      </div> : null}
    </div>
    <Dialog open={closeDialogOpen} onOpenChange={setCloseDialogOpen}>
      <DialogContent>
        <DialogHeader><DialogTitle>仍有任务正在运行</DialogTitle><DialogDescription>退出会停止正在进行的任务和扫描，已完成的文件会保留。</DialogDescription></DialogHeader>
        {closeError ? <p role="alert" className="rounded-lg border border-[var(--ft-danger-border)] bg-[var(--ft-danger-soft)] p-3 text-sm text-[var(--ft-danger)]">{closeError}</p> : null}
        <DialogFooter><Button type="button" onClick={() => { setCloseError(null); setCloseDialogOpen(false); }}>继续运行</Button><Button type="button" variant="danger" disabled={closing} onClick={() => void cancelAndExit()}>{closing ? "正在关闭" : "取消任务并退出"}</Button></DialogFooter>
      </DialogContent>
    </Dialog>
  </>;
}
