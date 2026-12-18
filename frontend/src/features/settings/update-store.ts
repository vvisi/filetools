import { create } from "zustand";
import { fileToolsClient, type UpdateSource } from "@/lib/tauri-client";
import { normalizeClientError } from "@/lib/errors";

const preference = "filetools.auto-update";
const readAuto = () => {
  try { return localStorage.getItem(preference) !== "off"; } catch { return false; }
};

type Phase = "idle" | "checking" | "current" | "available" | "waiting" | "downloading" | "ready" | "installing" | "portable" | "error";
interface UpdateStatus {
  source: UpdateSource | null;
  loading: boolean;
  loaded: boolean;
  saving: boolean;
  loadSource: () => Promise<void>;
  saveSource: (source: UpdateSource) => Promise<void>;
  phase: Phase;
  version: string | null;
  portableUrl: string;
  auto: boolean;
  problem: string;
  check: () => Promise<void>;
  download: () => Promise<void>;
  install: () => Promise<void>;
  toggle: (enabled: boolean) => Promise<void>;
}

export const useUpdates = create<UpdateStatus>((set, get) => {
  let generation = 0;
  function failed(error: unknown, id: number) {
    if (generation !== id) return;
    const issue = normalizeClientError(error);
    if (issue.code === "FT_APP_UPDATE_BUSY") {
      set({ phase: "ready", problem: issue.message });
      return;
    }
    set({ phase: "error", problem: issue.code === "FT_APP_UPDATE" ? issue.message : "暂时无法更新，请检查网络后重试。" });
  }
  return {
    phase: "idle", version: null, portableUrl: "", problem: "", auto: readAuto(),
    source: null, loading: false, loaded: false, saving: false,
    async loadSource() {
      if (get().loading || get().loaded || get().saving) return;
      set({ loading: true });
      try {
        const source = await fileToolsClient.getUpdateSource();
        set({ source, loaded: true, loading: false });
      } catch (error) {
        set({ loaded: true, loading: false, source: null });
        failed(error, generation);
      }
    },
    async saveSource(source) {
      if (get().phase === "installing" || get().loading || get().saving) return;
      const id = ++generation;
      set({ saving: true, phase: "idle", version: null, portableUrl: "", problem: "" });
      try {
        await fileToolsClient.saveUpdateSource(source);
        set({ source, loaded: true, saving: false });
        await get().check();
      } catch (error) {
        set({ saving: false });
        failed(error, id);
      }
    },
    async check() {
      if (get().loading || get().saving || !get().source) return;
      if (["checking", "downloading", "ready", "installing", "waiting"].includes(get().phase)) return;
      const id = ++generation;
      set({ phase: "checking", problem: "" });
      try {
        const { version, installed, portableUrl } = await fileToolsClient.checkAppUpdate();
        if (id !== generation) return;
        if (version && !installed && !portableUrl) {
          set({ phase: "error", problem: "缺少下载地址，请在所选仓库的发布页下载。" });
          return;
        }
        set({ version, portableUrl: portableUrl ?? "", phase: !version ? "current" : installed ? "available" : "portable" });
        if (version && installed && get().auto) await get().download();
      } catch (error) { failed(error, id); }
    },
    async download() {
      const { phase, version } = get();
      if (!version || (phase !== "available" && phase !== "waiting")) return;
      const id = ++generation;
      set({ phase: "downloading" });
      try {
        const ready = await fileToolsClient.downloadAppUpdate(version);
        if (id !== generation) return;
        if (!ready) { set({ phase: get().auto ? "waiting" : "available", problem: "请等任务和扫描结束后再下载。" }); return; }
        if (get().auto) await fileToolsClient.applyAppUpdate(version, true);
        if (id === generation) set({ phase: "ready", problem: "" });
      } catch (error) { failed(error, id); }
    },
    async install() {
      const { version, phase } = get();
      if (!version || phase !== "ready") return;
      const id = ++generation;
      set({ phase: "installing", problem: "" });
      try { await fileToolsClient.applyAppUpdate(version, false); }
      catch (error) { failed(error, id); }
    },
    async toggle(enabled) {
      if (get().saving || get().loading || get().phase === "installing") return;
      const id = ++generation;
      try {
        if (!enabled) await fileToolsClient.discardAppUpdate();
        if (generation !== id) return;
        try { localStorage.setItem(preference, enabled ? "on" : "off"); } catch { /* Only this session. */ }
        set({ auto: enabled, phase: "idle", version: null, portableUrl: "", problem: "" });
        if (enabled) await get().check();
      } catch (error) { failed(error, id); }
    },
  };
});
