import { ArrowLeftRight, History, FolderClosed, Settings } from "lucide-react";

import { pageIds, useShellStore, type PageId } from "@/app/shell-store";
import { pageLabels } from "@/lib/labels";

const pageIcons = {
  transfer: ArrowLeftRight,
  browser: FolderClosed,
  history: History,
  settings: Settings,
} satisfies Record<PageId, typeof FolderClosed>;

export function Navigation() {
  const activePage = useShellStore((state) => state.activePage);
  const setActivePage = useShellStore((state) => state.setActivePage);

  return <nav data-no-drag aria-label="主要导航" className="main-nav">
    {pageIds.map((pageId) => {
      const Icon = pageIcons[pageId];
      const active = pageId === activePage;
      return <button key={pageId} type="button" aria-current={active ? "page" : undefined} onClick={() => setActivePage(pageId)} title={pageLabels[pageId]}>
        <Icon className="size-[18px]" aria-hidden="true" />
        <span>{pageLabels[pageId]}</span>
      </button>;
    })}
  </nav>;
}
