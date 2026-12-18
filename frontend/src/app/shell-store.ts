import { create } from "zustand";

export const pageIds = ["transfer", "browser", "history", "settings"] as const;
export type PageId = (typeof pageIds)[number];
export type ThemePreference = "system" | "light" | "dark";

interface ShellState {
  activePage: PageId;
  selectedTaskId: string | null;
  inspectorOpen: boolean;
  revealUpdates: boolean;
  theme: ThemePreference;
  setActivePage: (page: PageId) => void;
  selectTask: (taskId: string | null) => void;
  setInspectorOpen: (open: boolean) => void;
  setTheme: (theme: ThemePreference) => void;
}

function initialTheme(): ThemePreference {
  try {
    const stored = localStorage.getItem("filetools.theme");
    if (stored === "system" || stored === "light") return stored;
  } catch { /* Keep the desktop usable if Web Storage is disabled. */ }
  return "dark";
}

export const useShellStore = create<ShellState>((set) => ({
  activePage: "transfer",
  selectedTaskId: null,
  inspectorOpen: false,
  revealUpdates: false,
  theme: initialTheme(),
  setActivePage: (activePage) => set(state => state.activePage === activePage ? state : { activePage, inspectorOpen: false, revealUpdates: false }),
  selectTask: (selectedTaskId) => set({ selectedTaskId, inspectorOpen: selectedTaskId !== null }),
  setInspectorOpen: (inspectorOpen) => set({ inspectorOpen }),
  setTheme: (theme) => {
    try { localStorage.setItem("filetools.theme", theme); } catch { /* In-memory preference still applies. */ }
    set({ theme });
  },
}));
