import { useLayoutEffect, useRef } from "react";

import { useShellStore } from "@/app/shell-store";
import { TaskInspector } from "@/components/shell/task-inspector";
import { Titlebar } from "@/components/shell/titlebar";
import { BrowserPage } from "@/features/browser/browser-page";
import { HistoryPage } from "@/features/history/history-page";
import { SettingsPage } from "@/features/settings/settings-page";
import { TransferPage } from "@/features/transfer/transfer-page";

export function AppShell() {
  const activePage = useShellStore((state) => state.activePage);
  const stage = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    if (stage.current) stage.current.scrollTop = 0;
  }, [activePage]);

  return <div className="desktop flex h-full flex-col overflow-hidden">
    <Titlebar />
    <div className="relative flex min-h-0 flex-1">
      <main ref={stage} className="stage min-w-0 flex-1 overflow-auto p-6">
        <PagePanel active={activePage === "transfer"}><TransferPage /></PagePanel>
        <PagePanel active={activePage === "browser"}><BrowserPage /></PagePanel>
        <PagePanel active={activePage === "history"}><HistoryPage active={activePage === "history"} /></PagePanel>
        <PagePanel active={activePage === "settings"}><SettingsPage /></PagePanel>
      </main>
      <TaskInspector />
    </div>
  </div>;
}

function PagePanel({ active, children }: React.PropsWithChildren<{ active: boolean }>) {
  return <section className="workspace" hidden={!active} aria-hidden={!active}>{children}</section>;
}
