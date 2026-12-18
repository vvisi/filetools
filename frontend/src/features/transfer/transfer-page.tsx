import { zodResolver } from "@hookform/resolvers/zod";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ArrowRight, ChartNoAxesColumn, Cloud, Copy, FolderOpen, HardDrive, RefreshCw, Play, LoaderCircle, Settings2, SlidersHorizontal, TriangleAlert } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useForm } from "react-hook-form";
import { z } from "zod";
import { desktopDir } from "@tauri-apps/api/path";

import { initialTransferDraft, useDraftStore } from "@/app/draft-store";
import { useShellStore } from "@/app/shell-store";
import { startCheckedTask, StaleTaskRequest, taskProblem } from "@/features/tasks/start-task";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import SpotlightCard from "@/components/react-bits/SpotlightCard";
import { SegmentedControl } from "@/components/ui/segmented-control";
import { TransferHeader, TransferQueue } from "./transfer-monitor";
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input, Select } from "@/components/ui/input";
import { useToast } from "@/components/ui/toast-context";
import { concurrencyOverridesSchema, taskRequestSchema, type ConcurrencyOverrides, type ObsProfile, type StorageLocation, type TaskRequest } from "@/lib/domain";
import { normalizeClientError } from "@/lib/errors";
import { normalizeProfileObsLocation, profileDefaultObsLocation } from "@/lib/obs";
import { defaultConcurrencyOverrides, fileToolsClient } from "@/lib/tauri-client";

const profilesKey = ["obs-profiles"] as const;
const settingsKey = ["settings"] as const;
const tasksKey = ["tasks"] as const;
const obsCopyRule = "同名目标会重新传输并覆盖";
const nativeSyncRule = "AWS CLI 按对象 key、大小和最后修改时间比较，目标不存在、大小不同或来源较新时传输，其余项跳过";

const transferRouteSchema = z.enum(["local-local", "local-obs", "obs-obs", "statistics-local", "statistics-obs"]);

type TransferRoute = z.infer<typeof transferRouteSchema>;
type StorageKind = "local" | "obs";

interface TransferRouteDefinition {
  label: string;
  source: StorageKind;
  destination: StorageKind | null;
}

interface TransferPreflightInput {
  draft: TransferDraft;
  profile: ObsProfile | null;
  platform: string;
  ticket: number;
}


function routeUsesObs(route: TransferRouteDefinition): boolean {
  return route.source === "obs" || route.destination === "obs";
}

function routeUsesLocalWorkers(route: TransferRouteDefinition): boolean {
  return route.source === "local" && route.destination === "local";
}

const transferRouteDefinitions: Record<TransferRoute, TransferRouteDefinition> = {
  "local-local": { label: "本地 → 本地", source: "local", destination: "local" },
  "local-obs": { label: "本地 → OBS", source: "local", destination: "obs" },
  "obs-obs": { label: "OBS → OBS", source: "obs", destination: "obs" },
  "statistics-local": { label: "本地来源", source: "local", destination: null },
  "statistics-obs": { label: "OBS 来源", source: "obs", destination: null },
};

const operationRoutes = {
  copy: ["local-local", "local-obs", "obs-obs"],
  sync: ["local-obs", "obs-obs"],
  statistics: ["statistics-local", "statistics-obs"],
} as const satisfies Record<"copy" | "sync" | "statistics", readonly TransferRoute[]>;

const transferDraftSchema = z.object({
  operation: z.enum(["copy", "sync", "statistics"]),
  route: transferRouteSchema,
  source: z.string().trim().min(1, "请选择来源路径"),
  destination: z.string().trim(),
  maxRetries: z.number().int().min(0).max(5).nullable(),
  recursive: z.boolean(),
  concurrencyMode: z.enum(["auto", "manual"]),
  filesystemWorkers: z.number().int().nullable(),
  awsS3MaxConcurrentRequests: z.number().int().nullable(),
}).superRefine((value, context) => {
  if (!operationRoutes[value.operation].some((route) => route === value.route)) {
    context.addIssue({ code: "custom", path: ["route"], message: "请选择当前操作支持的路线" });
    return;
  }
  const route = transferRouteDefinitions[value.route];
  if (value.operation !== "statistics" && value.destination === "") {
    context.addIssue({ code: "custom", path: ["destination"], message: "复制或同步需要目标路径" });
  }
  if (value.source !== "" && isObsPath(value.source) !== (route.source === "obs")) {
    context.addIssue({
      code: "custom",
      path: ["source"],
      message: route.source === "obs" ? "当前路线要求 OBS 来源，请输入活动默认桶内的 s3:// 路径" : "当前路线要求本地来源，请选择本地目录或切换路线",
    });
  }
  if (route.destination !== null && value.destination !== "" && isObsPath(value.destination) !== (route.destination === "obs")) {
    context.addIssue({
      code: "custom",
      path: ["destination"],
      message: route.destination === "obs" ? "当前路线要求 OBS 目标，请输入活动默认桶内的 s3:// 路径" : "当前路线要求本地目标，请选择本地目录或切换路线",
    });
  }
  if (value.concurrencyMode === "manual") {
    const usesObs = routeUsesObs(route);
    const usesLocalWorkers = routeUsesLocalWorkers(route);
    if (usesLocalWorkers && (value.filesystemWorkers === null || value.filesystemWorkers < 1 || value.filesystemWorkers > 32)) {
      context.addIssue({ code: "custom", path: ["filesystemWorkers"], message: "请输入 1 到 32" });
    }
    if (usesObs) {
      if (value.awsS3MaxConcurrentRequests === null || value.awsS3MaxConcurrentRequests < 1 || value.awsS3MaxConcurrentRequests > 32) context.addIssue({ code: "custom", path: ["awsS3MaxConcurrentRequests"], message: "请输入 1 到 32" });
    }
  }
});

type TransferDraft = z.infer<typeof transferDraftSchema>;

function deriveRoute(operation: TransferDraft["operation"], source: string, destination: string): TransferRoute {
  if (operation === "statistics") return isObsPath(source) ? "statistics-obs" : "statistics-local";
  if (isObsPath(source) && isObsPath(destination)) return "obs-obs";
  if (operation === "sync" || isObsPath(destination) || destination.trim() === "") return "local-obs";
  return "local-local";
}

function routePathValue(value: string, kind: StorageKind, defaultLocation: string | null, localDefaultLocation: string | null): string {
  if (kind === "obs") return isObsPath(value) ? value : defaultLocation ?? "";
  return isObsPath(value) || value.trim() === "" ? localDefaultLocation ?? "" : value;
}

function isObsPath(value: string): boolean {
  return /^(?:s3|obs):\/\//iu.test(value.trim());
}

function localRoot(value: string, platform: string): string {
  const input = value.trim();
  if (platform !== "windows") {
    if (!input.startsWith("/")) throw new Error("本地路径必须是绝对路径");
    const normalized = input.replace(/\/+$/u, "");
    return normalized.slice(0, normalized.lastIndexOf("/")) || "/";
  }
  const driveRoot = input.match(/^([A-Za-z]:)[\\/]*$/u)?.[1];
  if (driveRoot) return `${driveRoot}\\`;
  const normalized = input.replace(/[\\/]+$/u, "");
  const unc = normalized.match(/^(\\\\[^\\/]+[\\/][^\\/]+)/u)?.[1];
  if (unc) {
    const separator = Math.max(normalized.lastIndexOf("\\"), normalized.lastIndexOf("/"));
    return separator > unc.length ? normalized.slice(0, separator) : unc;
  }
  const drive = normalized.match(/^([A-Za-z]:)[\\/]/u)?.[1];
  if (drive) {
    const separator = Math.max(normalized.lastIndexOf("\\"), normalized.lastIndexOf("/"));
    return separator > drive.length ? normalized.slice(0, separator) : `${drive}\\`;
  }
  throw new Error("本地路径必须是带盘符或 UNC 共享的绝对 Windows 路径");
}

function storageLocation(value: string, kind: StorageKind, profile: ObsProfile | null, prefixRequired = false, platform = "windows"): StorageLocation {
  if (kind === "obs") {
    if (!isObsPath(value)) throw new Error("OBS 路径必须以 s3:// 开头");
    if (!profile) throw new Error("当前未选择活动 OBS 配置，请前往设置选择配置");
    const normalizedInput = prefixRequired && !value.trim().endsWith("/") ? `${value.trim()}/` : value;
    const location = normalizeProfileObsLocation(normalizedInput, profile);
    const boundary = profileDefaultObsLocation(profile);
    if (!boundary) throw new Error(`OBS 配置“${profile.name}”未设置默认桶`);
    return {
      storage: "obs",
      location,
      scope: { profile_id: profile.id, endpoint: profile.endpoint, boundary },
    };
  }
  if (isObsPath(value)) throw new Error("本地路径不能使用 s3:// 地址");
  const path = value.trim();
  return { storage: "local", location: { root: localRoot(path, platform), path } };
}

function buildTransferTaskRequest(draft: TransferDraft, profile: ObsProfile | null, platform = "windows"): TaskRequest {
  const route = transferRouteDefinitions[draft.route];
  const recursive = draft.operation === "sync" ? true : draft.recursive;
  const obsPrefixRequired = recursive || draft.operation === "sync";
  return taskRequestSchema.parse({
    schema_version: 1,
    operation: draft.operation,
    source: storageLocation(draft.source, route.source, profile, route.source === "obs" && obsPrefixRequired, platform),
    destination: route.destination === null ? null : storageLocation(draft.destination, route.destination, profile, route.destination === "obs" && obsPrefixRequired, platform),
    recursive,
    dry_run: false,
    options: draft.route === "local-obs" && recursive && draft.maxRetries !== null ? { max_retries: draft.maxRetries } : {},
    conflict_rule: { equal_content: "skip", different_content: "overwrite" },
  });
}

function errorMessage(error: unknown): string {
  return normalizeClientError(error).message;
}

function numberOrNull(value: string): number | null {
  return value === "" ? null : Number(value);
}

function concurrencyOverrides(draft: TransferDraft): ConcurrencyOverrides {
  if (draft.concurrencyMode === "auto") return defaultConcurrencyOverrides;
  const route = transferRouteDefinitions[draft.route];
  const usesObs = routeUsesObs(route);
  const usesLocalWorkers = routeUsesLocalWorkers(route);
  return concurrencyOverridesSchema.parse({
    filesystem_workers: usesLocalWorkers ? draft.filesystemWorkers : null,
    aws_s3_max_concurrent_requests: usesObs ? draft.awsS3MaxConcurrentRequests : null,
  });
}

export function TransferPage() {
  const queryClient = useQueryClient();
  const { toast } = useToast();
  const setActivePage = useShellStore((state) => state.setActivePage);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [localDefaultLocation, setLocalDefaultLocation] = useState<string | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const ticket = useRef(0);
  const submitting = useRef(false);
  const page = useShellStore(state => state.activePage);
  const storedDraft = useDraftStore((state) => state.transfer);
  const setStoredDraft = useDraftStore((state) => state.setTransfer);
  const form = useForm<TransferDraft>({
    resolver: zodResolver(transferDraftSchema),
    defaultValues: {
      ...storedDraft,
      route: deriveRoute(storedDraft.operation, storedDraft.source, storedDraft.destination),
    },
  });
  const operation = form.watch("operation");
  const route = form.watch("route");
  const concurrencyMode = form.watch("concurrencyMode");
  const recursive = form.watch("recursive");
  const routeDefinition = transferRouteDefinitions[route];
  const usesObs = routeUsesObs(routeDefinition);
  const usesLocalWorkers = routeUsesLocalWorkers(routeDefinition);
  const settingsQuery = useQuery({ queryKey: settingsKey, queryFn: () => fileToolsClient.getSettings(), enabled: usesObs });
  const profilesQuery = useQuery({ queryKey: profilesKey, queryFn: () => fileToolsClient.listProfiles(), enabled: usesObs });
  const capabilitiesQuery = useQuery({ queryKey: ["capabilities", "transfer"], queryFn: () => fileToolsClient.getCapabilities() });
  const platform = capabilitiesQuery.data?.platform ?? "windows";
  const activeProfileId = settingsQuery.data?.active_obs_profile_id ?? null;
  const activeProfile = profilesQuery.data?.find((profile) => profile.id === activeProfileId) ?? null;
  let defaultLocation: string | null = null;
  let defaultBucketInvalid = false;
  if (activeProfile) {
    try {
      defaultLocation = profileDefaultObsLocation(activeProfile);
    } catch {
      defaultBucketInvalid = true;
    }
  }
  const obsContextKey = usesObs && activeProfile && defaultLocation ? `${activeProfile.id}\n${activeProfile.endpoint ?? ""}\n${defaultLocation}` : null;
  useEffect(() => {
    setProblem(null);
    const invalidate = () => { ticket.current += 1; };
    return invalidate;
  }, [obsContextKey, page]);
  const previousObsContext = useRef<{ key: string; root: string } | null>(null);

  useEffect(() => {
    let mounted = true;
    void desktopDir()
      .then((path) => {
        if (mounted) setLocalDefaultLocation(path);
      })
      .catch(() => {
        // A browser-only preview can lack the Tauri path plugin. The field remains editable.
      });
    return () => {
      mounted = false;
    };
  }, []);

  async function selectLocalPath(field: "source" | "destination", mode: "directory" | "file" | "source") {
    try {
      const path = await fileToolsClient.selectLocalPath(mode);
      if (path) form.setValue(field, path, { shouldDirty: true, shouldValidate: true });
    } catch (error) {
      toast({ tone: "error", title: "选择路径失败", description: errorMessage(error) });
    }
  }

  function normalizeRouteFields(nextRoute: TransferRoute) {
    const definition = transferRouteDefinitions[nextRoute];
    const nextSource = routePathValue(form.getValues("source"), definition.source, defaultLocation, localDefaultLocation);
    if (nextSource !== form.getValues("source")) form.setValue("source", nextSource, { shouldDirty: true, shouldValidate: true });
    if (definition.destination !== null) {
      const nextDestination = routePathValue(form.getValues("destination"), definition.destination, defaultLocation, localDefaultLocation);
      if (nextDestination !== form.getValues("destination")) form.setValue("destination", nextDestination, { shouldDirty: true, shouldValidate: true });
    }
    form.clearErrors(["source", "destination", "route"]);
  }

  function changeRoute(nextRoute: TransferRoute) {
    form.setValue("route", nextRoute, { shouldDirty: true, shouldValidate: true });
    normalizeRouteFields(nextRoute);
  }

  function changeOperation(nextOperation: TransferDraft["operation"]) {
    form.setValue("operation", nextOperation, { shouldDirty: true, shouldValidate: true });
    const nextRoute = deriveRoute(nextOperation, form.getValues("source"), form.getValues("destination"));
    changeRoute(nextRoute);
  }

  useEffect(() => {
    const definition = transferRouteDefinitions[route];
    const previous = previousObsContext.current;
    const obsContextChanged = obsContextKey !== null && previous !== null && previous.key !== obsContextKey;
    const previousDefaultLocation = previous?.root ?? null;
    if (obsContextKey && defaultLocation) previousObsContext.current = { key: obsContextKey, root: defaultLocation };
    const currentSource = form.getValues("source");
    const sourceUsesAutoDefault = currentSource.trim() === "" || (previousDefaultLocation !== null && currentSource === previousDefaultLocation);
    const nextSource = definition.source === "obs" && obsContextChanged && sourceUsesAutoDefault
      ? defaultLocation ?? ""
      : routePathValue(currentSource, definition.source, defaultLocation, localDefaultLocation);
    if (nextSource !== form.getValues("source")) form.setValue("source", nextSource, { shouldDirty: true, shouldValidate: true });
    if (definition.destination !== null) {
      const currentDestination = form.getValues("destination");
      const destinationUsesAutoDefault = currentDestination.trim() === "" || (previousDefaultLocation !== null && currentDestination === previousDefaultLocation);
      const nextDestination = definition.destination === "obs" && obsContextChanged && destinationUsesAutoDefault
        ? defaultLocation ?? ""
        : routePathValue(currentDestination, definition.destination, defaultLocation, localDefaultLocation);
      if (nextDestination !== form.getValues("destination")) form.setValue("destination", nextDestination, { shouldDirty: true, shouldValidate: true });
    }
  }, [defaultLocation, form, localDefaultLocation, obsContextKey, route]);

  useEffect(() => {
    const subscription = form.watch((draft) => {
      ++ticket.current;
      setProblem(null);
      setStoredDraft({
        operation: draft.operation ?? initialTransferDraft.operation,
        source: draft.source ?? "",
        destination: draft.destination ?? "",
        maxRetries: draft.maxRetries ?? initialTransferDraft.maxRetries,
        recursive: draft.recursive ?? false,
        concurrencyMode: draft.concurrencyMode ?? initialTransferDraft.concurrencyMode,
        filesystemWorkers: draft.filesystemWorkers ?? null,
        awsS3MaxConcurrentRequests: draft.awsS3MaxConcurrentRequests ?? null,
      });
    });
    return () => subscription.unsubscribe();
  }, [form, setStoredDraft]);

  const start = useMutation({
    mutationFn: async ({ draft, profile, platform: targetPlatform, ticket: id }: TransferPreflightInput) => {
      const check = await fileToolsClient.preflightTask(buildTransferTaskRequest(draft, profile, targetPlatform), concurrencyOverrides(draft));
      return startCheckedTask(check, () => id === ticket.current, message => toast({ tone: "info", title: message }));
    },
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: tasksKey });
    },
    onError: (error, input) => {
      if (error instanceof StaleTaskRequest || input.ticket !== ticket.current) return;
      setProblem(taskProblem(error));
    },
    onSettled: () => { submitting.current = false; },
  });

  const configurationPending = settingsQuery.isPending || profilesQuery.isPending;
  const profileInvalid = activeProfileId !== null && profilesQuery.isSuccess && activeProfile === null;
  const configurationMessage = settingsQuery.isError || profilesQuery.isError
    ? "OBS 配置加载失败，请在设置中重试。"
    : activeProfileId === null
      ? "尚未选择活动 OBS 配置。请先在设置中连接云端账户并指定默认桶。"
      : profileInvalid
        ? "设置中的活动 OBS 配置已失效。"
        : defaultBucketInvalid
          ? "活动 OBS 配置的默认桶无效。"
          : defaultLocation === null
          ? "活动 OBS 配置未设置默认桶。"
          : null;
  const obsBlocked = usesObs && (configurationPending || configurationMessage !== null);
  const pending = start.isPending;

  function submitDraft(draft: TransferDraft) {
    form.clearErrors(["source", "destination"]);
    const definition = transferRouteDefinitions[draft.route];
    const fields: Array<["source" | "destination", string, StorageKind]> = definition.destination === null
      ? [["source", draft.source, definition.source]]
      : [["source", draft.source, definition.source], ["destination", draft.destination, definition.destination]];
    let valid = true;
    for (const [field, value, kind] of fields) {
      try {
        storageLocation(value, kind, activeProfile, false, platform);
      } catch (error) {
        form.setError(field, { type: "manual", message: errorMessage(error) });
        valid = false;
      }
    }
    if (!valid || submitting.current || obsBlocked) return;
    setProblem(null);
    submitting.current = true;
    start.mutate({ draft, profile: activeProfile, platform, ticket: ++ticket.current });
  }

  function endpoint(field: "source" | "destination", kind: StorageKind) {
    const isSource = field === "source";
    const local = kind === "local";
    const Icon = local ? HardDrive : Cloud;
    const error = form.formState.errors[field];
    return <Field className="endpoint" data-storage={kind} data-invalid={Boolean(error)}>
      <FieldLabel htmlFor={field}><span className="storage-icon"><Icon /></span>{isSource ? "来源路径" : "目标路径"}</FieldLabel>
      <span className="endpoint-kind">{local ? "本地" : "OBS"}</span>
      <div className="path-input">
        <Input id={field} className="min-w-0 flex-1" placeholder={local ? localDefaultLocation ?? "桌面" : defaultLocation ?? "s3://bucket/prefix/"}
          {...form.register(field)} aria-invalid={Boolean(error)} />
        {local && isSource && platform !== "windows" ? <div className="flex gap-1">
          <Button type="button" variant="ghost" size="sm" onClick={() => void selectLocalPath(field, "file")} aria-label="浏览来源文件"><FolderOpen data-icon="inline-start" />选择文件</Button>
          <Button type="button" variant="ghost" size="sm" onClick={() => void selectLocalPath(field, "directory")} aria-label="浏览来源文件夹"><FolderOpen data-icon="inline-start" />选择文件夹</Button>
        </div> : local ? <Button type="button" variant="ghost" size="sm" onClick={() => void selectLocalPath(field, isSource ? "source" : "directory")}
          aria-label={isSource ? "浏览来源本地路径" : "浏览目标本地路径"}><FolderOpen data-icon="inline-start" />浏览</Button> : null}
      </div>
      {error && <FieldError>{error.message}</FieldError>}
    </Field>;
  }

  return <div className="transfer-page">
    <TransferHeader />
    <form id="transfer-draft-form" noValidate onSubmit={form.handleSubmit(submitDraft)}>
      <SpotlightCard aria-label="传输中心" className="transfer-card" spotlightColor="var(--ft-accent)" intensity={0.11} borderGlow={0.85} spotlightSize={330}>
        <div className="composer">
          <div className="composer-tools">
            <SegmentedControl ariaLabel="操作" value={operation} onChange={changeOperation} options={[
              {value: "copy", label: "复制", icon: Copy},
              {value: "sync", label: "同步", icon: RefreshCw},
              {value: "statistics", label: "统计", icon: ChartNoAxesColumn},
            ]} />
            <div className="flex min-w-0 flex-wrap items-center justify-end gap-3">
              {usesObs && activeProfile && defaultLocation ? <div className="profile-link"><Badge tone="info"><Cloud aria-hidden="true" />{activeProfile.name}</Badge><span className="truncate" title={defaultLocation}>默认桶：{activeProfile.default_bucket}</span><Button type="button" variant="ghost" size="icon-sm" title="管理云端账户" aria-label="管理云端账户" onClick={() => setActivePage("settings")}><Settings2 /></Button></div> : null}
              <Field className="route-control"><FieldLabel htmlFor="route">{operation === "statistics" ? "来源类型" : "路线"}</FieldLabel>
                <Select id="route" aria-invalid={Boolean(form.formState.errors.route)} value={route} onChange={(event) => changeRoute(event.target.value as TransferRoute)}>{operationRoutes[operation].map((option) => <option key={option} value={option}>{transferRouteDefinitions[option].label}</option>)}</Select>
                {form.formState.errors.route ? <FieldError>{form.formState.errors.route.message}</FieldError> : null}
              </Field>
            </div>
          </div>
          {usesObs && configurationPending ? <p role="status" aria-live="polite" className="text-sm text-[var(--ft-muted)]">正在读取活动 OBS 配置…</p> : null}
          {usesObs && !configurationPending && configurationMessage ? <div role="alert" className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-[var(--ft-warning-border)] bg-[var(--ft-warning-soft)] p-3 text-sm text-[var(--ft-warning)]"><span>{configurationMessage}</span><Button type="button" variant="ghost" size="sm" onClick={() => setActivePage("settings")}>前往设置</Button></div> : null}
          <div className="endpoints" key={route}>
            {endpoint("source", routeDefinition.source)}
            {routeDefinition.destination && <>
              <span className="direction" aria-hidden="true"><ArrowRight /></span>
              {endpoint("destination", routeDefinition.destination)}
            </>}
          </div>
          <div className="composer-footer">
            {operation === "sync" ? <span>同步包含所有子目录</span> : <label className="flex items-center gap-2"><input type="checkbox" className="size-4" {...form.register("recursive")} />包含子目录</label>}
            <Button type="button" variant="ghost" aria-expanded={advancedOpen} onClick={() => setAdvancedOpen((open) => !open)}><SlidersHorizontal data-icon="inline-start" />{advancedOpen ? "收起高级选项" : "高级选项"}</Button>
            <span className="sample-note">{operation === "statistics" ? "只统计文件，不修改内容" : operation === "sync" ? "仅传输有变化的文件" : usesObs ? "同名文件将被覆盖" : "内容一致时跳过，不同时覆盖"}</span>
            <Button type="submit" size="lg" variant="primary" disabled={pending || obsBlocked}>
              {pending ? <LoaderCircle className="animate-spin"/> : <Play className="fill-current" />}
              {pending ? "正在启动…" : operation === "copy" ? "开始复制" : operation === "sync" ? "开始同步" : "开始统计"}
            </Button>
          </div>
          {problem && <div role="alert" className="launch-problem"><TriangleAlert className="size-4 shrink-0" aria-hidden="true" />{problem}</div>}
          {usesObs && activeProfile?.endpoint?.startsWith("http://") && <span className="text-xs text-[var(--ft-warning)]">当前云端连接未加密，请仅在可信网络中使用。</span>}
          {advancedOpen ? <div className="flex flex-col gap-4 border-t border-[var(--ft-border)] pt-4">
            <FieldGroup className="grid-cols-[repeat(auto-fit,minmax(220px,1fr))]">
              {route === "local-obs" && (recursive || operation === "sync") ? <Field><FieldLabel htmlFor="maxRetries">最大重试次数</FieldLabel><Input id="maxRetries" type="number" min={0} max={5} className="h-10 w-full" placeholder={"使用全局设置（" + (settingsQuery.data?.max_retries ?? "…") + "）"} {...form.register("maxRetries", { setValueAs: numberOrNull })} />{form.formState.errors.maxRetries ? <FieldError>{form.formState.errors.maxRetries.message}</FieldError> : null}<FieldDescription>每个上传失败文件的额外尝试次数，0 表示保留失败记录。</FieldDescription></Field> : null}
              {operation === "sync" ? <Field className="col-span-full"><FieldLabel>同步规则</FieldLabel><div className="flex min-h-10 items-center text-sm text-[var(--ft-text)]">{nativeSyncRule}</div></Field> : operation === "statistics" ? <p className="text-sm">{usesObs ? "按前缀分页统计" : "按目录顺序扫描"}</p> : usesObs ? <Field><FieldLabel>复制规则</FieldLabel><p className="text-sm">{obsCopyRule}</p></Field> : <>
                <Field><FieldLabel>相同内容</FieldLabel><div className="flex h-10 items-center"><Badge tone="success">跳过</Badge></div></Field>
                <Field><FieldLabel>不同内容</FieldLabel><div className="flex h-10 items-center"><Badge tone="warning">覆盖</Badge></div></Field>
              </>}
            </FieldGroup>
            {operation !== "statistics" ? <div className="border-t border-[var(--ft-border)] pt-4">
              <div className="flex flex-wrap items-start justify-between gap-4"><p className="text-sm font-medium text-[var(--ft-text)]">并发策略</p><Select aria-label="并发策略" className="h-10 w-32 shrink-0" {...form.register("concurrencyMode")}><option value="auto">自动</option><option value="manual">手动</option></Select></div>
              {concurrencyMode === "manual" ? <FieldGroup className="mt-4 grid-cols-[repeat(auto-fit,minmax(220px,1fr))]">
                {usesLocalWorkers ? <Field><FieldLabel htmlFor="filesystemWorkers">本地文件系统工作线程</FieldLabel><Input id="filesystemWorkers" type="number" min={1} max={32} className="h-10 w-full" aria-invalid={Boolean(form.formState.errors.filesystemWorkers)} {...form.register("filesystemWorkers", { setValueAs: numberOrNull })} /><FieldDescription>范围 1–32，仅用于当前任务的本地文件处理。</FieldDescription>{form.formState.errors.filesystemWorkers ? <FieldError>{form.formState.errors.filesystemWorkers.message}</FieldError> : null}</Field> : null}
                {usesObs ? <Field><FieldLabel htmlFor="awsS3MaxConcurrentRequests">AWS S3 请求并发数</FieldLabel><Input id="awsS3MaxConcurrentRequests" type="number" min={1} max={32} className="h-10 w-full" aria-invalid={Boolean(form.formState.errors.awsS3MaxConcurrentRequests)} {...form.register("awsS3MaxConcurrentRequests", { setValueAs: numberOrNull })} /><FieldDescription>范围 1–32，限制任务同时发出的传输请求数。遇到服务端限流时可调低。</FieldDescription>{form.formState.errors.awsS3MaxConcurrentRequests ? <FieldError>{form.formState.errors.awsS3MaxConcurrentRequests.message}</FieldError> : null}</Field> : null}
              </FieldGroup> : null}
            </div> : null}
          </div> : null}
        </div>
      </SpotlightCard>
    </form>
    <TransferQueue />
  </div>;
}
