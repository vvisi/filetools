import { useEffect, useState } from "react";
import { ArrowUpCircle, Copy, LoaderCircle, RefreshCw } from "lucide-react";
import { listen } from "@tauri-apps/api/event";
import { useShellStore } from "@/app/shell-store";
import { Button } from "@/components/ui/button";
import { useUpdates } from "./update-store";
import { Input, Select } from "@/components/ui/input";
import type { UpdateSource } from "@/lib/tauri-client";

export function UpdateIndicator() {
  const { phase, version, auto, check, download, source, loadSource } = useUpdates();
  useEffect(() => {
    if ("__TAURI_INTERNALS__" in window) void loadSource();
  }, [loadSource]);
  useEffect(() => {
    if (!("__TAURI_INTERNALS__" in window)) return;
    const off = listen("filetools://update-failed", () => {
      useUpdates.setState({ phase: "error", problem: "未能安装更新，已保留当前版本。请重新检查更新。" });
    });
    return () => { void off.then(dispose => dispose()); };
  }, []);
  useEffect(() => {
    if (!auto || !source || !("__TAURI_INTERNALS__" in window)) return;
    const first = window.setTimeout(() => void check(), 12000);
    const timer = window.setInterval(() => void check(), 6 * 60 * 60 * 1000);
    return () => { window.clearTimeout(first); window.clearInterval(timer); };
  }, [auto, check, source]);
  useEffect(() => {
    if (!auto || phase !== "waiting") return;
    const timer = window.setTimeout(() => void download(), 30000);
    return () => window.clearTimeout(timer);
  }, [auto, phase, download]);
  if (!version || ["error", "current", "idle", "checking"].includes(phase)) return null;
  const label = phase === "ready" ? (auto ? "退出时更新" : "更新已就绪") : phase === "downloading" ? "下载更新中" : "发现新版本";
  return <Button type="button" size="sm" variant="ghost" className="update-indicator" title={`${label} · ${version}`} onClick={() => {
    useShellStore.setState({ activePage: "settings", inspectorOpen: false, revealUpdates: true });
  }}><ArrowUpCircle aria-hidden="true" />{label}</Button>;
}

function SourcePicker({ source }: { source: UpdateSource | null }) {
  const { phase, saving, saveSource } = useUpdates();
  const [kind, setKind] = useState(source?.kind ?? "");
  const [project, setProject] = useState(source?.kind === "gitlab" ? source.project : "");
  const changed = kind !== source?.kind || (source.kind === "gitlab" && project.trim() !== source.project);
  const disabled = saving || phase === "installing";
  const canSave = changed && (kind === "github" || (kind === "gitlab" && project.trim().length > 0));
  return <div className="grid gap-2">
    <div className="flex flex-wrap items-center gap-3">
      <label htmlFor="update-kind">更新来源</label>
      <Select id="update-kind" value={kind} disabled={disabled} onChange={event => setKind(event.target.value)}>
        <option value="" disabled>请选择更新来源</option>
        <option value="github">外网 · GitHub</option>
        <option value="gitlab">内网 · GitLab</option>
        {source?.kind === "mirror" && <option value="mirror">已配置的 HTTPS 镜像</option>}
      </Select>
      {kind === "gitlab" && <Input className="min-w-60 flex-1" aria-label="GitLab 项目 API 地址" type="url" autoComplete="off" spellCheck={false}
        disabled={disabled} value={project} placeholder="https://gitlab.example.org/api/v4/projects/42" onChange={event => setProject(event.target.value)} />}
      {kind && changed && <Button type="button" variant="primary" disabled={disabled || !canSave} onClick={() => void saveSource(
        kind === "github" ? { kind } : { kind: "gitlab", project: project.trim() },
      )}>{saving ? "保存中…" : "保存并检查"}</Button>}
    </div>
    <p className="text-xs leading-5 text-[var(--ft-muted)]">
      {kind === "gitlab" ? "填写内网 GitLab 项目 API 地址，以数字项目 ID 结尾。地址只保存在本机，请勿包含账号或令牌。"
        : kind === "github" ? "从 GitHub 源码仓库 vvisi/filetools 获取更新。请安装 GitHub CLI，使用有读取权限的账号运行 gh auth login 登录。"
        : kind === "mirror" ? "使用本机环境变量指定的 HTTPS 镜像。" : "保存后只访问所选来源，连接失败时不会切换网络。"}
      {changed && source && ` 保存前仍使用${source.kind === "github" ? "外网 GitHub" : source.kind === "gitlab" ? "原内网 GitLab" : "原镜像"}。`}
    </p>
  </div>;
}

export function UpdateControls({ windows }: { windows: boolean }) {
  const { phase, version, portableUrl, auto, problem, check, download, install, toggle, source, loadSource, loaded, saving } = useUpdates();
  useEffect(() => { void loadSource(); }, [loadSource]);
  const reveal = useShellStore(state => state.revealUpdates);
  const [copyLabel, setCopyLabel] = useState("复制下载地址");
  useEffect(() => {
    if (!reveal) return;
    const frame = requestAnimationFrame(() => {
      const section = document.getElementById("settings-about");
      section?.scrollIntoView({ block: "start", behavior: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? "instant" : "smooth" });
      section?.focus({ preventScroll: true });
      useShellStore.setState({ revealUpdates: false });
    });
    return () => cancelAnimationFrame(frame);
  }, [reveal]);
  async function copyReleasePage() {
    try {
      await navigator.clipboard.writeText(portableUrl);
      setCopyLabel("已复制下载地址");
    } catch { setCopyLabel("请手动复制下方链接"); }
  }
  const busy = saving || ["checking", "downloading", "installing", "waiting"].includes(phase);
  const messages: Record<typeof phase, string> = {
    idle: !loaded ? "正在读取更新设置…" : !source ? "请先选择并保存更新来源。" : !auto ? "自动检查已关闭，可随时手动检查。"
      : windows ? "安装版会在空闲时下载，退出时升级。便携版仅提示新版本。" : "发现新版本后会提示下载，需手动安装。",
    checking: "正在检查新版本…", current: "已是最新版本。",
    available: `发现新版本 ${version}`, waiting: "任务结束后将自动下载更新。",
    downloading: `正在下载并验证版本 ${version}…`,
    ready: auto ? `版本 ${version} 已就绪，任务结束后退出即可更新。` : `版本 ${version} 已就绪。`,
    installing: "正在启动安装程序…", portable: `发现版本 ${version}。请复制地址后在浏览器中下载并手动安装。`, error: problem,
  };
  return <div className="update-controls" data-phase={phase}>
    {loaded && <SourcePicker key={JSON.stringify(source)} source={source} />}
    <label><input type="checkbox" checked={auto} disabled={!loaded || saving || phase === "installing"} onChange={event => void toggle(event.target.checked)} />{windows ? "自动检查并更新" : "自动检查新版本"}</label>
    <div className="flex flex-wrap items-center justify-between gap-3">
      <p role="status" className="text-sm text-[var(--ft-muted)]">{(phase === "available" || phase === "ready") && problem ? problem : messages[phase]}</p>
      {phase === "ready" ? <Button type="button" variant="primary" onClick={() => void install()}><ArrowUpCircle className="size-4" />安装并重启</Button>
        : phase === "portable" ? <Button type="button" onClick={() => void copyReleasePage()}><Copy className="size-4" />{copyLabel}</Button>
        : phase === "available" ? <Button type="button" variant="primary" onClick={() => void download()}>下载更新</Button>
        : <Button type="button" onClick={() => void check()} disabled={busy || !source}>{busy ? <LoaderCircle className="animate-spin" /> : <RefreshCw />}检查更新</Button>}
    </div>
    {phase === "portable" && copyLabel === "请手动复制下方链接" && <p className="select-text break-all text-xs">{portableUrl}</p>}
  </div>;
}
