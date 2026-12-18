import { startCheckedTask, taskProblem, StaleTaskRequest as StaleObsRequestError } from "@/features/tasks/start-task";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  ArrowDownToLine,
  ChevronRight,
  ChevronUp,
  Cloud,
  Copy,
  File,
  FileArchive,
  FileImage,
  FileSpreadsheet,
  FileVideo,
  GripVertical,
  Brush,
  FolderOpen,
  Info,
  MoreHorizontal,
  MoveRight,
  Pencil,
  RefreshCw,
  Search,
  ShieldCheck,
  Trash2,
  TriangleAlert,
  X,
} from "lucide-react";
import { lazy, Suspense, useEffect, useMemo, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type MouseEvent as ReactMouseEvent } from "react";

import { useDropTransfers } from "./drop-transfers";
import { useShellStore } from "@/app/shell-store";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent } from "@/components/ui/card";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { EmptyState } from "@/components/ui/empty-state";
import { Input } from "@/components/ui/input";
import { ErrorState, LoadingState } from "@/components/ui/status-state";
import { useToast } from "@/components/ui/toast-context";
const IntegrityScanPanel = lazy(async () => {
  const module = await import("@/features/browser/integrity-scan-panel");
  return { default: module.IntegrityScanPanel };
});
import { isActiveCleanupScanStatus, useObsCleanupScan } from "@/features/browser/use-obs-cleanup-scan";
import { isActiveIntegrityScanStatus, useObsIntegrityScan } from "@/features/browser/use-obs-integrity-scan";
import { useTasksQuery } from "@/features/tasks/task-queries";
import {
  MAX_TASK_BATCH_ITEMS,
  taskRequestSchema,
  type ObsCleanupScanResult,
  type ObsCleanupScanSnapshot,
  type ObsCleanupScanStatus,
  type ObsBrowseResult,
  type ObsEntry,
  type ObsProfile,
  type ObsResourceProperties,
  type ObsSplitScanResult,
  type TaskRequest,
} from "@/lib/domain";
import { normalizeClientError } from "@/lib/errors";
import { formatBytes } from "@/lib/formatters";
import { normalizeObsLocation, obsLocationSegments, profileDefaultObsLocation } from "@/lib/obs";
import { fileToolsClient } from "@/lib/tauri-client";

const settingsKey = ["settings"] as const;
const profilesKey = ["obs-profiles"] as const;
const tasksKey = ["tasks"] as const;
const browseLimit = 500;
const searchBrowseLimit = 1_000;
const searchDebounceMs = 300;

interface BrowserContextIdentity {
  profileId: string | null;
  location: string | null;
  contextEpoch: number;
}

interface ObsRequestIdentity {
  profileId: string;
  location: string;
  contextEpoch: number;
  requestEpoch: number;
}

interface CleanupScanConfirmation {
  identity: ObsRequestIdentity;
  profile: ObsProfile;
  scan: ObsCleanupScanResult;
  scanId: string;
  revision: number;
}

interface SplitScanDialogState {
  maxFiles: string;
  folderPrefix: string;
  scan: ObsSplitScanResult | null;
}

type ObsObjectAction = "copy" | "move" | "rename" | "delete";
type ObsBatchAction = "copy" | "move" | "delete" | "download";

interface EntryMenuState {
  entry: ObsEntry;
  left: number;
  top: number;
}

interface ObjectActionDialogState {
  action: ObsObjectAction;
  entry: ObsEntry;
  destinationPrefix: string;
  targetName: string;
  deleteConfirmation: string;
}

interface BatchActionDialogState {
  action: ObsBatchAction;
  entries: ObsEntry[];
  destinationPrefix: string;
  deleteConfirmation: string;
}



function isCurrentRequest(current: BrowserContextIdentity, identity: ObsRequestIdentity, latestRequestEpoch: number): boolean {
  return current.profileId === identity.profileId
    && current.location === identity.location
    && current.contextEpoch === identity.contextEpoch
    && latestRequestEpoch === identity.requestEpoch;
}

function isBucketRoot(value: string): boolean {
  return obsLocationSegments(value).length === 1;
}

function isCleanupPrefix(value: string | null): value is string {
  return value !== null && value.endsWith("/") && !isBucketRoot(value);
}

function parentObsLocation(value: string, defaultLocation: string): string {
  const normalized = normalizeObsLocation(value);
  if (normalized === defaultLocation) return defaultLocation;
  const [bucket = "", ...segments] = obsLocationSegments(normalized);
  if (segments.length <= 1) return defaultLocation;
  return `s3://${bucket}/${segments.slice(0, -1).join("/")}/`;
}

function localRoot(value: string, platform: string): string {
  const input = value.trim();
  const windowsPath = platform === "windows" || /^[A-Za-z]:[\\/]/u.test(input) || input.startsWith("\\\\");
  if (!windowsPath) {
    if (!input.startsWith("/")) throw new Error("下载目标必须是绝对路径");
    return input.replace(/\/+$/u, "") || "/";
  }
  const driveRoot = input.match(/^([A-Za-z]:)[\\/]*$/u)?.[1];
  if (driveRoot) return `${driveRoot}\\`;
  const normalized = input.replace(/[\\/]+$/u, "");
  if (/^\\\\[^\\/]+[\\/][^\\/]+(?:[\\/].+)?$/u.test(normalized)) return normalized;
  if (/^[A-Za-z]:[\\/].+$/u.test(normalized)) return normalized;
  throw new Error("下载目标必须是带盘符或 UNC 共享的绝对 Windows 路径");
}

function browserTaskOptions(
  entry: ObsEntry,
  taskIntent?: "browser_download" | "browser_cleanup" | "browser_split",
): TaskRequest["options"] {
  const options: TaskRequest["options"] = {};
  if (taskIntent) options.task_intent = taskIntent;
  if (entry.bytes !== null) options.known_total_bytes = entry.bytes;
  return options;
}

function buildDeleteRequest(entry: ObsEntry, profile: ObsProfile, currentLocation: string): TaskRequest {
  if (!isCleanupPrefix(currentLocation)) throw new Error("只能清理 bucket 根以下的 OBS 前缀");
  const boundary = profileDefaultObsLocation(profile);
  if (!boundary) throw new Error(`OBS 配置“${profile.name}”未设置默认桶`);
  return taskRequestSchema.parse({
    schema_version: 1,
    operation: "delete",
    source: {
      storage: "obs",
      location: normalizeObsLocation(entry.location),
      scope: { profile_id: profile.id, endpoint: profile.endpoint, boundary },
    },
    destination: null,
    recursive: entry.kind === "directory",
    dry_run: false,
    options: browserTaskOptions(entry, "browser_cleanup"),
    conflict_rule: { equal_content: "skip", different_content: "overwrite" },
  });
}

function resourceDestination(prefix: string, entry: ObsEntry, profile: ObsProfile): string {
  const defaultLocation = profileDefaultObsLocation(profile);
  if (!defaultLocation) throw new Error(`OBS 配置“${profile.name}”未设置默认桶`);
  const normalizedPrefix = normalizeObsLocation(prefix.endsWith("/") ? prefix : `${prefix}/`);
  if (normalizedPrefix === defaultLocation) throw new Error("复制或移动目标不能直接使用默认桶根目录，请选择具体前缀");
  if (!normalizedPrefix.startsWith(defaultLocation)) throw new Error(`目标前缀必须位于 ${defaultLocation} 内`);
  return normalizeObsLocation(`${normalizedPrefix}${objectName(entry.name)}${entry.kind === "directory" ? "/" : ""}`);
}

function buildBatchActionRequest(
  action: ObsBatchAction,
  entry: ObsEntry,
  profile: ObsProfile,
  currentLocation: string,
  destinationPrefix: string,
  destination: string | null,
  platform = "unknown",
): TaskRequest {
  if (entry.kind === "bucket") throw new Error("不能对 OBS 桶根执行批量变更");
  const boundary = profileDefaultObsLocation(profile);
  if (!boundary) throw new Error(`OBS 配置“${profile.name}”未设置默认桶`);
  const sourceLocation = normalizeObsLocation(entry.location);
  if (!sourceLocation.startsWith(boundary) || !normalizeObsLocation(currentLocation).startsWith(boundary)) {
    throw new Error(`资源必须位于 ${boundary} 内`);
  }
  const scope = { profile_id: profile.id, endpoint: profile.endpoint, boundary };
  const recursive = entry.kind === "directory";
  let requestDestination: TaskRequest["destination"] = null;
  if (action === "download") {
    if (!destination) throw new Error("下载目标目录不能为空");
    requestDestination = { storage: "local", location: { root: localRoot(destination, platform), path: destination } };
  } else if (action === "copy" || action === "move") {
    requestDestination = { storage: "obs", location: resourceDestination(destinationPrefix, entry, profile), scope };
  }
  return taskRequestSchema.parse({
    schema_version: 1,
    operation: action === "download" ? "copy" : action,
    source: { storage: "obs", location: sourceLocation, scope },
    destination: requestDestination,
    recursive,
    dry_run: false,
    options: browserTaskOptions(entry, action === "download" ? "browser_download" : undefined),
    conflict_rule: { equal_content: "skip", different_content: "overwrite" },
  });
}

function buildBatchRequest(requests: TaskRequest[], taskIntent?: "browser_download" | "browser_cleanup" | "browser_split"): TaskRequest {
  const first = requests[0];
  if (!first) throw new Error("批量任务至少需要一个顶层资源描述项");
  if (requests.some((request) => request.operation !== first.operation)) throw new Error("批量任务中的操作类型必须一致");
  return taskRequestSchema.parse({
    schema_version: 1,
    operation: first.operation,
    source: null,
    destination: null,
    recursive: false,
    dry_run: first.dry_run,
    options: taskIntent ? { task_intent: taskIntent } : {},
    conflict_rule: first.conflict_rule,
    batch_items: requests.map((request) => {
      const options = { ...request.options };
      if (taskIntent === "browser_split") options.task_intent = taskIntent;
      else delete options.task_intent;
      if (!request.source) throw new Error("批量任务的每个描述项都必须有来源");
      return {
        source: request.source,
        destination: request.destination,
        recursive: request.recursive,
        options,
      };
    }),
  });
}

function buildSplitTaskRequest(scan: ObsSplitScanResult, profile: ObsProfile): TaskRequest {
  if (scan.truncated || scan.mappings.length !== scan.object_count) {
    throw new Error("对象数超过当前批量任务上限，必须先缩小范围后再创建拆分任务");
  }
  const boundary = profileDefaultObsLocation(profile);
  if (!boundary) throw new Error(`OBS 配置“${profile.name}”未设置默认桶`);
  const scope = { profile_id: profile.id, endpoint: profile.endpoint, boundary };
  const requests = scan.mappings.map((mapping) => taskRequestSchema.parse({
    schema_version: 1,
    operation: "move",
    source: { storage: "obs", location: normalizeObsLocation(mapping.source), scope },
    destination: { storage: "obs", location: normalizeObsLocation(mapping.destination), scope },
    recursive: false,
    dry_run: false,
    options: mapping.bytes === null ? {} : { known_total_bytes: mapping.bytes },
    conflict_rule: { equal_content: "skip", different_content: "overwrite" },
  }));
  return buildBatchRequest(requests, "browser_split");
}

function objectActionLabel(action: ObsObjectAction): string {
  if (action === "copy") return "复制";
  if (action === "move") return "移动";
  if (action === "rename") return "重命名";
  return "删除";
}

function batchActionLabel(action: ObsBatchAction): string {
  if (action === "copy") return "复制";
  if (action === "move") return "移动";
  if (action === "delete") return "删除";
  return "下载";
}

function FileGlyph({ name }: { name: string }) {
  const extension = name.split(".").pop()?.toLowerCase() ?? "";
  const [Icon, type] = /^(jpg|jpeg|png|webp|svg|gif|psd|tiff)$/u.test(extension) ? [FileImage, "image"] as const
    : /^(xlsx?|csv|ods)$/u.test(extension) ? [FileSpreadsheet, "sheet"] as const
    : /^(mp4|mov|mkv|avi|wmv)$/u.test(extension) ? [FileVideo, "video"] as const
    : /^(zip|7z|rar|tar|gz)$/u.test(extension) ? [FileArchive, "archive"] as const
    : [File, "document"] as const;
  return <Icon className="file-glyph" aria-hidden="true" data-kind={type} />;
}

function objectName(value: string): string {
  const name = value.trim();
  if (name === "") throw new Error("对象名称不能为空");
  if (name === "." || name === ".." || /[\\/]/u.test(name) || Array.from(name).some((character) => {
    const codePoint = character.codePointAt(0) ?? 0;
    return codePoint < 32 || codePoint === 127;
  })) {
    throw new Error("对象名称不能包含斜杠、点段或控制字符");
  }
  return name;
}

function copyName(name: string): string {
  const separator = name.lastIndexOf(".");
  return separator > 0
    ? `${name.slice(0, separator)} - 副本${name.slice(separator)}`
    : `${name} - 副本`;
}

function objectDestination(prefix: string, name: string, profile: ObsProfile): string {
  const defaultLocation = profileDefaultObsLocation(profile);
  if (!defaultLocation) throw new Error(`OBS 配置“${profile.name}”未设置默认桶`);
  const normalizedPrefix = normalizeObsLocation(prefix.endsWith("/") ? prefix : `${prefix}/`);
  if (normalizedPrefix === defaultLocation) throw new Error("复制或移动目标不能直接使用默认桶根目录，请选择具体前缀");
  if (!normalizedPrefix.startsWith(defaultLocation)) throw new Error(`目标前缀必须位于 ${defaultLocation} 内`);
  return normalizeObsLocation(`${normalizedPrefix}${objectName(name)}`);
}

function objectParentLocation(entry: ObsEntry): string {
  const normalized = normalizeObsLocation(entry.location);
  const [bucket = "", ...segments] = obsLocationSegments(normalized);
  return segments.length <= 1 ? `s3://${bucket}/` : `s3://${bucket}/${segments.slice(0, -1).join("/")}/`;
}

function buildObjectActionRequest(
  state: ObjectActionDialogState,
  profile: ObsProfile,
): TaskRequest {
  if (state.entry.kind !== "object") throw new Error("目录/前缀首期仅提供只读属性，不支持变更操作");
  const boundary = profileDefaultObsLocation(profile);
  if (!boundary) throw new Error(`OBS 配置“${profile.name}”未设置默认桶`);
  const sourceLocation = normalizeObsLocation(state.entry.location);
  const scope = { profile_id: profile.id, endpoint: profile.endpoint, boundary };
  let destination: TaskRequest["destination"] = null;
  if (state.action === "rename") {
    destination = {
      storage: "obs",
      location: normalizeObsLocation(`${objectParentLocation(state.entry)}${objectName(state.targetName)}`),
      scope,
    };
  } else if (state.action === "copy" || state.action === "move") {
    destination = {
      storage: "obs",
      location: objectDestination(state.destinationPrefix, state.targetName, profile),
      scope,
    };
  }
  if (destination?.storage === "obs" && destination.location === sourceLocation) {
    throw new Error("目标对象不能与来源对象相同");
  }
  if (state.action === "delete" && state.deleteConfirmation !== state.entry.name) {
    throw new Error(`请输入对象名称“${state.entry.name}”以确认删除`);
  }
  return taskRequestSchema.parse({
    schema_version: 1,
    operation: state.action,
    source: { storage: "obs", location: sourceLocation, scope },
    destination,
    recursive: false,
    dry_run: false,
    options: browserTaskOptions(state.entry),
    conflict_rule: { equal_content: "skip", different_content: "overwrite" },
  });
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : normalizeClientError(error).message;
}

function browserErrorMessage(error: unknown): string {
  const normalized = normalizeClientError(error);
  if (/\b403\b|AccessDenied/iu.test(normalized.message)) {
    return "当前配置对默认桶的权限不足，或默认桶配置错误。请在设置中核对桶名和访问权限。";
  }
  return normalized.message;
}

function breadcrumbItems(location: string | null, defaultLocation: string | null): Array<{ label: string; location: string }> {
  if (location === null || defaultLocation === null) return [];
  const normalized = normalizeObsLocation(location);
  const [bucket = "", ...segments] = obsLocationSegments(normalized);
  const items = [{ label: bucket, location: defaultLocation }];
  segments.forEach((segment, index) => {
    items.push({ label: segment, location: `s3://${bucket}/${segments.slice(0, index + 1).join("/")}/` });
  });
  return items;
}

function entryKindLabel(entry: ObsEntry): string {
  if (entry.kind === "bucket") return "桶";
  if (entry.kind === "directory") return "目录";
  return "对象";
}

function obsEntryRank(entry: ObsEntry): number {
  if (entry.kind === "bucket") return 0;
  if (entry.kind === "directory") return 1;
  return 2;
}

function sortObsEntries(entries: Iterable<ObsEntry>): ObsEntry[] {
  return Array.from(entries).sort((left, right) => obsEntryRank(left) - obsEntryRank(right)
    || left.name.localeCompare(right.name, "zh-CN", { sensitivity: "base" })
    || left.location.localeCompare(right.location));
}

async function searchObsDirectory(
  profileId: string,
  location: string,
  query: string,
  signal: AbortSignal,
  initialPage?: ObsBrowseResult,
): Promise<ObsEntry[]> {
  const normalizedQuery = query.toLocaleLowerCase("zh-CN");
  const matches = new Map<string, ObsEntry>();
  const seenMarkers = new Set<string>();
  let marker: string | null = null;
  let page = initialPage;

  while (true) {
    if (signal.aborted) throw new DOMException("OBS 目录搜索已取消", "AbortError");
    page ??= await fileToolsClient.browseObs(profileId, location, marker, searchBrowseLimit);
    if (signal.aborted) throw new DOMException("OBS 目录搜索已取消", "AbortError");
    for (const entry of page.entries) {
      if (entry.name.toLocaleLowerCase("zh-CN").includes(normalizedQuery)) {
        matches.set(entry.location, entry);
      }
    }
    const nextMarker = page.next_marker;
    page = undefined;
    if (nextMarker === null) break;
    if (seenMarkers.has(nextMarker)) {
      throw new Error("OBS 目录返回了重复分页标记，无法完成完整搜索。");
    }
    seenMarkers.add(nextMarker);
    marker = nextMarker;
  }

  return sortObsEntries(matches.values());
}

function cleanupScanStatusLabel(status: ObsCleanupScanStatus): string {
  if (status === "running") return "扫描中";
  if (status === "cancelling") return "正在取消";
  if (status === "succeeded") return "扫描完成";
  if (status === "failed") return "扫描失败";
  return "已取消";
}

function cleanupScanStatusTone(status: ObsCleanupScanStatus): "info" | "success" | "warning" | "danger" {
  if (status === "running") return "info";
  if (status === "succeeded") return "success";
  if (status === "failed") return "danger";
  return "warning";
}

function formatElapsedTime(elapsedMs: number): string {
  const totalSeconds = Math.max(0, Math.floor(elapsedMs / 1000));
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) return `${hours} 小时 ${minutes} 分 ${seconds} 秒`;
  if (minutes > 0) return `${minutes} 分 ${seconds} 秒`;
  return `${seconds} 秒`;
}

function cleanupProgressText(snapshot: ObsCleanupScanSnapshot, status: ObsCleanupScanStatus, elapsedMs: number): string {
  return `${cleanupScanStatusLabel(status)}，已扫描 ${snapshot.pages_scanned.toLocaleString("zh-CN")} 页，检查 ${snapshot.entries_scanned.toLocaleString("zh-CN")} 项，匹配 ${snapshot.matches_seen.toLocaleString("zh-CN")} 项，保留 ${snapshot.candidates_retained.toLocaleString("zh-CN")} 项，已运行 ${formatElapsedTime(elapsedMs)}`;
}

export function BrowserPage() {
  const queryClient = useQueryClient();
  const { toast } = useToast();
  const cleanupController = useObsCleanupScan();
  const integrityController = useObsIntegrityScan();
  const cleanupOpenDetails = cleanupController.openDetails;
  const selectTask = useShellStore((state) => state.selectTask);
  const setActivePage = useShellStore((state) => state.setActivePage);
  const visible = useShellStore(state => state.activePage === "browser");
  const [location, setLocation] = useState<string | null>(null);
  const [locationContextKey, setLocationContextKey] = useState<string | null>(null);
  const [extraEntries, setExtraEntries] = useState<ObsEntry[]>([]);
  const [nextMarker, setNextMarker] = useState<string | null>(null);
  const [cleanupConfirmation, setCleanupConfirmation] = useState<CleanupScanConfirmation | null>(null);
  const [splitDialog, setSplitDialog] = useState<SplitScanDialogState | null>(null);
  const [refreshTaskIds, setRefreshTaskIds] = useState<Set<string>>(new Set());
  const [entryMenu, setEntryMenu] = useState<EntryMenuState | null>(null);
  const [objectActionDialog, setObjectActionDialog] = useState<ObjectActionDialogState | null>(null);
  const [batchActionDialog, setBatchActionDialog] = useState<BatchActionDialogState | null>(null);
  const [selectedLocations, setSelectedLocations] = useState<Set<string>>(new Set());
  const [propertiesEntry, setPropertiesEntry] = useState<ObsEntry | null>(null);
  const [searchInput, setSearchInput] = useState("");
  const [debouncedSearchTerm, setDebouncedSearchTerm] = useState("");
  const menuRef = useRef<HTMLDivElement | null>(null);
  const returnFocusRef = useRef<HTMLElement | null>(null);
  const batchReturnFocusRef = useRef<HTMLElement | null>(null);

  const settingsQuery = useQuery({ queryKey: settingsKey, queryFn: () => fileToolsClient.getSettings() });
  const profilesQuery = useQuery({ queryKey: profilesKey, queryFn: () => fileToolsClient.listProfiles() });
  const activeProfileId = settingsQuery.data?.active_obs_profile_id ?? null;
  const activeProfile = useMemo(
    () => profilesQuery.data?.find((profile) => profile.id === activeProfileId) ?? null,
    [activeProfileId, profilesQuery.data],
  );
  const defaultLocationState = useMemo(() => {
    if (!activeProfile) return { location: null, invalid: false };
    try {
      return { location: profileDefaultObsLocation(activeProfile), invalid: false };
    } catch {
      return { location: null, invalid: true };
    }
  }, [activeProfile]);
  const defaultLocation = defaultLocationState.location;
  const defaultBucketInvalid = defaultLocationState.invalid;
  const browserContextKey = activeProfile && defaultLocation ? `${activeProfile.id}\n${activeProfile.endpoint ?? ""}\n${defaultLocation}` : null;
  const currentLocation = locationContextKey === browserContextKey ? location : null;
  const tasksQuery = useTasksQuery();
  const currentProfileId = activeProfile?.id ?? null;
  const cleanupSnapshot = cleanupController.snapshot;
  const cleanupStatus = cleanupController.status;
  const cleanupProfileMatches = cleanupSnapshot !== null && activeProfile?.id === cleanupSnapshot.profile_id;
  const cleanupContextMatches = cleanupProfileMatches && currentLocation === cleanupSnapshot.location;
  const cleanupScanActive = cleanupStatus !== null && isActiveCleanupScanStatus(cleanupStatus);
  const integritySnapshot = integrityController.snapshot;
  const integrityStatus = integrityController.status;
  const integrityProfileMatches = integritySnapshot !== null && activeProfile?.id === integritySnapshot.profile_id;
  const integrityContextMatches = integrityProfileMatches && currentLocation === integritySnapshot.location;
  const integrityScanActive = integrityStatus !== null && isActiveIntegrityScanStatus(integrityStatus);
  const epochCounter = useRef(0);
  const requestIdentity = useRef<BrowserContextIdentity>({ profileId: currentProfileId, location: currentLocation, contextEpoch: 0 });
  if (requestIdentity.current.profileId !== currentProfileId || requestIdentity.current.location !== currentLocation) {
    requestIdentity.current = {
      profileId: currentProfileId,
      location: currentLocation,
      contextEpoch: ++epochCounter.current,
    };
  }
  const latestLoadMoreEpoch = useRef(0);
  const latestCleanupEpoch = useRef(0);
  const latestSplitEpoch = useRef(0);
  const latestObjectActionEpoch = useRef(0);
  const latestBatchActionEpoch = useRef(0);
  useEffect(() => {
    if (visible) return;
    latestCleanupEpoch.current = latestSplitEpoch.current = latestBatchActionEpoch.current = latestObjectActionEpoch.current = 0;
    setSplitDialog(null);
    setCleanupConfirmation(null);
    setBatchActionDialog(null);
    setObjectActionDialog(null);
  }, [visible]);
  const previousCleanupContextMatches = useRef(false);
  const lastCleanupError = useRef<string | null>(null);

  function beginRequest(latestEpoch: { current: number }): ObsRequestIdentity {
    const context = requestIdentity.current;
    if (!context.profileId || !context.location) throw new Error("当前 OBS 配置已失效");
    const identity = {
      profileId: context.profileId,
      location: context.location,
      contextEpoch: context.contextEpoch,
      requestEpoch: ++epochCounter.current,
    } satisfies ObsRequestIdentity;
    latestEpoch.current = identity.requestEpoch;
    return identity;
  }

  function isCurrent(identity: ObsRequestIdentity, latestEpoch: { current: number }): boolean {
    return useShellStore.getState().activePage === "browser" && isCurrentRequest(requestIdentity.current, identity, latestEpoch.current);
  }

  useEffect(() => {
    setLocation(defaultLocation);
    setLocationContextKey(browserContextKey);
    setExtraEntries([]);
    setNextMarker(null);
    setCleanupConfirmation(null);
    setSplitDialog(null);
    setRefreshTaskIds(new Set());
    setEntryMenu(null);
    setObjectActionDialog(null);
    setBatchActionDialog(null);
    setSelectedLocations(new Set());
    setPropertiesEntry(null);
    setSearchInput("");
    setDebouncedSearchTerm("");
    batchReturnFocusRef.current = null;
  }, [browserContextKey, defaultLocation]);

  useEffect(() => {
    const normalized = searchInput.trim();
    setDebouncedSearchTerm("");
    if (!normalized) return;
    const timeout = window.setTimeout(() => setDebouncedSearchTerm(normalized), searchDebounceMs);
    return () => window.clearTimeout(timeout);
  }, [searchInput]);

  useEffect(() => {
    if (refreshTaskIds.size === 0 || !tasksQuery.data) return;
    const completed = tasksQuery.data.filter(
      (task) => refreshTaskIds.has(task.id) && ["recoverable", "succeeded", "partial", "failed", "cancelled", "interrupted"].includes(task.status),
    );
    if (completed.length === 0) return;
    setRefreshTaskIds((current) => {
      const next = new Set(current);
      for (const task of completed) next.delete(task.id);
      return next;
    });
    void queryClient.invalidateQueries({ queryKey: ["obs-browser", activeProfile?.id ?? null, currentLocation] });
  }, [activeProfile?.id, currentLocation, queryClient, refreshTaskIds, tasksQuery.data]);

  const browseContext = requestIdentity.current;
  const browseQuery = useQuery({
    queryKey: ["obs-browser", browseContext.profileId, browseContext.location, browseContext.contextEpoch],
    queryFn: () => fileToolsClient.browseObs(browseContext.profileId!, browseContext.location!, null, browseLimit),
    enabled: activeProfile !== null && defaultLocation !== null && browseContext.location !== null,
  });

  const searchContext = requestIdentity.current;
  const searchResultsQuery = useQuery({
    queryKey: [
      "obs-browser",
      searchContext.profileId,
      searchContext.location,
      searchContext.contextEpoch,
      "search",
      debouncedSearchTerm.toLocaleLowerCase("zh-CN"),
      browseQuery.dataUpdatedAt,
    ],
    queryFn: ({ signal }) => searchObsDirectory(
      searchContext.profileId!,
      searchContext.location!,
      debouncedSearchTerm,
      signal,
      browseQuery.isSuccess ? browseQuery.data : undefined,
    ),
    enabled: activeProfile !== null
      && defaultLocation !== null
      && searchContext.location !== null
      && debouncedSearchTerm.length > 0,
  });

  useEffect(() => {
    setExtraEntries([]);
    setNextMarker(browseQuery.data?.next_marker ?? null);
  }, [browseQuery.data]);

  useEffect(() => {
    setCleanupConfirmation(null);
    setSplitDialog(null);
    setEntryMenu(null);
    setObjectActionDialog(null);
    setBatchActionDialog(null);
    setSelectedLocations(new Set());
    setPropertiesEntry(null);
    batchReturnFocusRef.current = null;
  }, [currentLocation]);

  useEffect(() => {
    const wasMatching = previousCleanupContextMatches.current;
    previousCleanupContextMatches.current = cleanupContextMatches;
    if (cleanupContextMatches && !wasMatching && cleanupSnapshot) cleanupOpenDetails();
  }, [cleanupContextMatches, cleanupOpenDetails, cleanupSnapshot]);

  useEffect(() => {
    if (!cleanupController.error) {
      lastCleanupError.current = null;
      return;
    }
    const key = `${cleanupController.error.code}\n${cleanupController.error.message}`;
    if (lastCleanupError.current === key) return;
    lastCleanupError.current = key;
    toast({ tone: "error", title: "杂项扫描状态更新失败", description: cleanupController.error.message });
  }, [cleanupController.error, toast]);

  useEffect(() => {
    if (cleanupStatus !== "succeeded") setCleanupConfirmation(null);
  }, [cleanupStatus]);

  useEffect(() => {
    if (!entryMenu) return;
    const frame = window.requestAnimationFrame(() => {
      menuRef.current?.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
    });
    return () => window.cancelAnimationFrame(frame);
  }, [entryMenu]);

  const propertiesQuery = useQuery({
    queryKey: ["obs-properties", activeProfile?.id ?? null, propertiesEntry?.location ?? null],
    queryFn: () => fileToolsClient.getObsResourceProperties(activeProfile!.id, propertiesEntry!.location),
    enabled: activeProfile !== null && propertiesEntry !== null,
  });

  const loadMoreMutation = useMutation({
    mutationFn: async ({ identity, marker }: { identity: ObsRequestIdentity; marker: string }) => {
      if (!isCurrent(identity, latestLoadMoreEpoch)) throw new StaleObsRequestError();
      const result = await fileToolsClient.browseObs(identity.profileId, identity.location, marker, browseLimit);
      if (!isCurrent(identity, latestLoadMoreEpoch)) throw new StaleObsRequestError();
      return { identity, result };
    },
    onSuccess: ({ identity, result }) => {
      if (!isCurrent(identity, latestLoadMoreEpoch)) return;
      setExtraEntries((entries) => [...entries, ...result.entries]);
      setNextMarker(result.next_marker);
    },
    onError: (error, variables) => {
      if (error instanceof StaleObsRequestError || !isCurrent(variables.identity, latestLoadMoreEpoch)) return;
      toast({ tone: "error", title: "加载更多失败", description: errorMessage(error) });
    },
  });

  const showWarning = (title: string) => toast({ tone: "info", title });
  function isCurrentCleanupConfirmation(value: CleanupScanConfirmation): boolean {
    return isCurrent(value.identity, latestCleanupEpoch)
      && cleanupController.isCurrentSnapshot(value.scanId, value.revision)
      && cleanupController.status === "succeeded"
      && value.profile.id === value.scan.profile_id
      && value.identity.profileId === value.scan.profile_id
      && value.identity.location === value.scan.location;
  }

  const createCleanupMutation = useMutation({
    mutationFn: async (value: CleanupScanConfirmation) => {
      if (!isCurrentCleanupConfirmation(value)) throw new StaleObsRequestError();
      const { identity, profile, scan } = value;
      // Reviewed candidate sets above the inline envelope cap ride a durable
      // server-side batch manifest; smaller sets keep the inline batch path.
      const preflight = scan.candidates.length > MAX_TASK_BATCH_ITEMS
        ? await fileToolsClient.preflightObsCleanupScanTask(value.scanId)
        : await fileToolsClient.preflightTask(buildBatchRequest(
            scan.candidates.map((candidate) => buildDeleteRequest(candidate, profile, identity.location!)),
            "browser_cleanup",
          ));
      const task = await startCheckedTask(preflight, () => isCurrentCleanupConfirmation(value), showWarning);
      return { identity, task };
    },
    onSuccess: ({ identity, task }) => {
      void queryClient.invalidateQueries({ queryKey: tasksKey });
      if (!isCurrent(identity, latestCleanupEpoch)) return;
      setCleanupConfirmation(null);
      cleanupController.clear();
      setRefreshTaskIds(current => new Set(current).add(task.id));
      selectTask(task.id);
    },
    onError: (error, value) => {
      if (error instanceof StaleObsRequestError || !isCurrentCleanupConfirmation(value)) return;
      toast({ tone: "error", title: "创建删除任务失败", description: taskProblem(error) });
    },
  });

  const splitScanMutation = useMutation({
    mutationFn: async ({ identity, maxFiles, folderPrefix }: { identity: ObsRequestIdentity; maxFiles: number; folderPrefix: string | null }) => {
      if (!isCurrent(identity, latestSplitEpoch)) throw new StaleObsRequestError();
      const scan = await fileToolsClient.scanObsSplit(identity.profileId, identity.location, maxFiles, folderPrefix);
      if (!isCurrent(identity, latestSplitEpoch)) throw new StaleObsRequestError();
      return { identity, scan };
    },
    onSuccess: ({ identity, scan }) => {
      if (!isCurrent(identity, latestSplitEpoch)) return;
      setSplitDialog((current) => current ? { ...current, scan } : current);
    },
    onError: (error, variables) => {
      if (error instanceof StaleObsRequestError || !isCurrent(variables.identity, latestSplitEpoch)) return;
      toast({ tone: "error", title: "拆分扫描失败", description: taskProblem(error) });
    },
  });

  const createSplitMutation = useMutation({
    mutationFn: async ({ state, identity, profile }: { state: SplitScanDialogState; identity: ObsRequestIdentity; profile: ObsProfile }) => {
      if (!state.scan || !isCurrent(identity, latestSplitEpoch)) throw new StaleObsRequestError();
      const preflight = await fileToolsClient.preflightTask(buildSplitTaskRequest(state.scan, profile));
      const task = await startCheckedTask(preflight, () => isCurrent(identity, latestSplitEpoch), showWarning);
      return { identity, task };
    },
    onSuccess: ({ identity, task }) => {
      void queryClient.invalidateQueries({ queryKey: tasksKey });
      if (!isCurrent(identity, latestSplitEpoch)) return;
      setSplitDialog(null);
      setRefreshTaskIds(current => new Set(current).add(task.id));
      selectTask(task.id);
    },
    onError: (error, variables) => {
      if (error instanceof StaleObsRequestError || !isCurrent(variables.identity, latestSplitEpoch)) return;
      toast({ tone: "error", title: "创建拆分任务失败", description: taskProblem(error) });
    },
  });

  const createObjectActionMutation = useMutation({
    mutationFn: async ({ state, identity, profile }: { state: ObjectActionDialogState; identity: ObsRequestIdentity; profile: ObsProfile }) => {
      if (!isCurrent(identity, latestObjectActionEpoch)) throw new StaleObsRequestError();
      const request = buildObjectActionRequest(state, profile);
      const preflight = await fileToolsClient.preflightTask(request);
      const task = await startCheckedTask(preflight, () => isCurrent(identity, latestObjectActionEpoch), showWarning);
      return { identity, task };
    },
    onSuccess: ({ identity, task }) => {
      void queryClient.invalidateQueries({ queryKey: tasksKey });
      if (!isCurrent(identity, latestObjectActionEpoch)) return;
      setObjectActionDialog(null);
      restoreEntryFocus();
      setRefreshTaskIds((current) => new Set(current).add(task.id));
      selectTask(task.id);
    },
    onError: (error, { state, identity }) => {
      if (error instanceof StaleObsRequestError || !isCurrent(identity, latestObjectActionEpoch)) return;
      toast({ tone: "error", title: `创建${objectActionLabel(state.action)}任务失败`, description: taskProblem(error) });
    },
  });

  const createBatchActionMutation = useMutation({
    mutationFn: async ({ state, identity, profile }: { state: BatchActionDialogState; identity: ObsRequestIdentity; profile: ObsProfile }) => {
      if (!isCurrent(identity, latestBatchActionEpoch)) throw new StaleObsRequestError();
      const request = buildBatchRequest(state.entries.map(entry =>
        buildBatchActionRequest(state.action, entry, profile, identity.location, state.destinationPrefix, null)));
      const preflight = await fileToolsClient.preflightTask(request);
      const task = await startCheckedTask(preflight, () => isCurrent(identity, latestBatchActionEpoch), showWarning);
      return { identity, task };
    },
    onSuccess: ({ identity, task }) => {
      void queryClient.invalidateQueries({ queryKey: tasksKey });
      if (!isCurrent(identity, latestBatchActionEpoch)) return;
      setBatchActionDialog(null);
      setSelectedLocations(new Set());
      setRefreshTaskIds(current => new Set(current).add(task.id));
      selectTask(task.id);
      restoreBatchFocus();
    },
    onError: (error, { identity }) => {
      if (error instanceof StaleObsRequestError || !isCurrent(identity, latestBatchActionEpoch)) return;
      toast({ tone: "error", title: "批量任务创建失败", description: taskProblem(error) });
    },
  });

  const entries = useMemo(() => {
    const combined = [...(browseQuery.data?.entries ?? []), ...extraEntries];
    return Array.from(new Map(combined.map((entry) => [entry.location, entry])).values());
  }, [browseQuery.data?.entries, extraEntries]);
  const normalizedSearchInput = searchInput.trim();
  const searchActive = normalizedSearchInput.length > 0;
  const searchWaiting = searchActive && debouncedSearchTerm !== normalizedSearchInput;
  const searchLoading = searchActive && (searchWaiting || searchResultsQuery.isFetching);
  const visibleEntries = useMemo(
    () => searchActive ? (searchResultsQuery.data ?? []) : entries,
    [entries, searchActive, searchResultsQuery.data],
  );
  const selectedEntries = useMemo(
    () => visibleEntries.filter((entry) => selectedLocations.has(entry.location)),
    [selectedLocations, visibleEntries],
  );
  const selectionKind = selectedEntries[0]?.kind ?? null;
  const selectionCompatible = selectedEntries.length > 0
    && selectionKind !== "bucket"
    && selectedEntries.every((entry) => entry.kind === selectionKind);
  const selectableEntries = visibleEntries.filter((entry) => entry.kind !== "bucket");
  const allSelectableSelected = selectableEntries.length > 0
    && selectableEntries.every((entry) => selectedLocations.has(entry.location));
  const breadcrumbs = useMemo(() => breadcrumbItems(currentLocation, defaultLocation), [currentLocation, defaultLocation]);
  const profileInvalid = activeProfileId !== null && profilesQuery.isSuccess && activeProfile === null;
  const loadingConfiguration = settingsQuery.isPending || profilesQuery.isPending;
  const configurationError = settingsQuery.error ?? profilesQuery.error;

  const transfers = useDropTransfers({
    profile: activeProfile, location: currentLocation, contextEpoch: requestIdentity.current.contextEpoch,
    selection: selectedEntries,
    makeDownload: (items, directory, platform) => {
      if (!activeProfile || !currentLocation) throw new StaleObsRequestError();
      const requests = items.map(entry => {
        const request = buildBatchActionRequest("download", entry, activeProfile, currentLocation, "", directory, platform);
        if (entry.kind === "directory" && request.destination?.storage === "local") {
          const name = entry.name.replace(/\/$/u, "");
          const windowsPath = platform === "windows" || /^[A-Za-z]:[\\/]/u.test(directory) || directory.startsWith("\\\\");
          const separator = windowsPath ? "\\" : "/";
          request.destination.location.path = directory.replace(/[\\/]+$/u, "") + separator + name;
        }
        return request;
      });
      return requests.length === 1 ? requests[0]! : buildBatchRequest(requests, "browser_download");
    },
    onCreated: (id, uploaded) => {
      void queryClient.invalidateQueries({ queryKey: tasksKey });
      if (uploaded) setRefreshTaskIds(current => new Set(current).add(id));
      setSelectedLocations(new Set());
      selectTask(id);
    },
  });

  function restoreEntryFocus() {
    const target = returnFocusRef.current;
    returnFocusRef.current = null;
    if (target) window.requestAnimationFrame(() => target.focus());
  }

  function clearSearch() {
    setSearchInput("");
    setDebouncedSearchTerm("");
    setSelectedLocations(new Set());
  }

  function navigateToLocation(nextLocation: string) {
    clearSearch();
    setLocation(nextLocation);
  }

  function updateSearchInput(value: string) {
    setSearchInput(value);
    setSelectedLocations(new Set());
  }

  function restoreBatchFocus() {
    const target = batchReturnFocusRef.current;
    batchReturnFocusRef.current = null;
    window.requestAnimationFrame(() => {
      if (target && !target.matches(":disabled")) target.focus();
      else document.querySelector<HTMLElement>("[data-browser-path-copy]")?.focus();
    });
  }

  function closeEntryMenu(restoreFocus: boolean) {
    setEntryMenu(null);
    if (restoreFocus) restoreEntryFocus();
  }

  function openEntryMenu(entry: ObsEntry, left: number, top: number, invoker: HTMLElement) {
    returnFocusRef.current = invoker;
    setEntryMenu({
      entry,
      left: Math.max(8, Math.min(left, window.innerWidth - 200)),
      top: Math.max(8, Math.min(top, window.innerHeight - 240)),
    });
  }

  function handleEntryContextMenu(entry: ObsEntry, event: ReactMouseEvent<HTMLElement>) {
    event.preventDefault();
    const invoker = event.target instanceof HTMLElement
      ? event.target.closest<HTMLElement>("button")
        ?? event.currentTarget.querySelector<HTMLElement>("[data-entry-menu-trigger]")
        ?? event.currentTarget
      : event.currentTarget;
    openEntryMenu(entry, event.clientX, event.clientY, invoker);
  }

  function handleEntryMenuKey(entry: ObsEntry, event: ReactKeyboardEvent<HTMLElement>) {
    if (event.key !== "ContextMenu" && !(event.shiftKey && event.key === "F10")) return;
    event.preventDefault();
    const rect = event.currentTarget.getBoundingClientRect();
    const invoker = event.target instanceof HTMLElement ? event.target : event.currentTarget;
    openEntryMenu(entry, rect.left + 24, rect.top + 24, invoker);
  }

  function handleMenuNavigation(event: ReactKeyboardEvent<HTMLDivElement>) {
    if (event.key === "Escape") {
      event.preventDefault();
      closeEntryMenu(true);
      return;
    }
    const items = Array.from(menuRef.current?.querySelectorAll<HTMLElement>('[role="menuitem"]:not(:disabled)') ?? []);
    if (items.length === 0) return;
    const currentIndex = Math.max(0, items.indexOf(document.activeElement as HTMLElement));
    let nextIndex: number | null = null;
    if (event.key === "ArrowDown" || (event.key === "Tab" && !event.shiftKey)) nextIndex = (currentIndex + 1) % items.length;
    if (event.key === "ArrowUp" || (event.key === "Tab" && event.shiftKey)) nextIndex = (currentIndex - 1 + items.length) % items.length;
    if (event.key === "Home") nextIndex = 0;
    if (event.key === "End") nextIndex = items.length - 1;
    if (nextIndex !== null) {
      event.preventDefault();
      items[nextIndex]?.focus();
    }
  }

  function openProperties(entry: ObsEntry) {
    setPropertiesEntry(entry);
    closeEntryMenu(false);
  }

  function openObjectAction(action: ObsObjectAction, entry: ObsEntry) {
    if (entry.kind !== "object" || !currentLocation) return;
    setObjectActionDialog({
      action,
      entry,
      destinationPrefix: currentLocation,
      targetName: action === "copy" ? copyName(entry.name) : entry.name,
      deleteConfirmation: "",
    });
    closeEntryMenu(false);
  }

  function openBatchAction(action: ObsBatchAction, invoker: HTMLElement) {
    if (!activeProfile || !currentLocation || !selectionCompatible) return;
    if (action === "download") {
      void transfers.download(selectedEntries, false);
      return;
    }
    batchReturnFocusRef.current = invoker;
    setBatchActionDialog({
      action,
      entries: selectedEntries,
      destinationPrefix: currentLocation,
      deleteConfirmation: "",
    });
  }

  function submitBatchAction() {
    if (!batchActionDialog || !activeProfile) return;
    if (batchActionDialog.action === "delete" && batchActionDialog.deleteConfirmation !== "确认删除") {
      toast({ tone: "error", title: "需要确认删除", description: "请输入“确认删除”后继续。" });
      return;
    }
    const identity = beginRequest(latestBatchActionEpoch);
    createBatchActionMutation.mutate({ state: batchActionDialog, identity, profile: activeProfile });
  }

  function openSplitDialog() {
    if (!activeProfile || !currentLocation || !isCleanupPrefix(currentLocation)) return;
    const segments = obsLocationSegments(currentLocation);
    const defaultPrefix = segments[segments.length - 1] ?? "part";
    setSplitDialog({ maxFiles: "100", folderPrefix: defaultPrefix, scan: null });
  }

  function submitSplitScan() {
    if (!splitDialog || !activeProfile || !currentLocation) return;
    const maxFiles = Number.parseInt(splitDialog.maxFiles, 10);
    if (!Number.isSafeInteger(maxFiles) || maxFiles < 1 || maxFiles > 1_000_000) {
      toast({ tone: "error", title: "拆分参数无效", description: "每个生成文件夹的对象数必须为 1 至 1000000。" });
      return;
    }
    const identity = beginRequest(latestSplitEpoch);
    splitScanMutation.mutate({ identity, maxFiles, folderPrefix: splitDialog.folderPrefix.trim() || null });
  }

  function submitSplit() {
    if (!splitDialog?.scan || !activeProfile) return;
    if (splitDialog.scan.truncated || splitDialog.scan.mappings.length !== splitDialog.scan.object_count) {
      toast({ tone: "error", title: "对象数超过批量上限", description: "当前最多可为 4096 个对象创建精确移动任务，请缩小当前前缀后重试。" });
      return;
    }
    const identity = beginRequest(latestSplitEpoch);
    createSplitMutation.mutate({ state: splitDialog, identity, profile: activeProfile });
  }

  function closeSplitDialog() {
    if (splitScanMutation.isPending || createSplitMutation.isPending) return;
    setSplitDialog(null);
  }

  function closeBatchActionDialog() {
    if (createBatchActionMutation.isPending) return;
    setBatchActionDialog(null);
    restoreBatchFocus();
  }

  function toggleEntrySelection(entry: ObsEntry, checked: boolean) {
    setSelectedLocations((current) => {
      const next = new Set(current);
      if (checked) next.add(entry.location);
      else next.delete(entry.location);
      return next;
    });
  }

  async function copyCurrentPath() {
    if (!currentLocation) return;
    try {
      await navigator.clipboard.writeText(currentLocation);
      toast({ tone: "success", title: "OBS 路径已复制", description: currentLocation });
    } catch (error) {
      toast({ tone: "error", title: "复制路径失败", description: errorMessage(error) });
    }
  }

  async function copySelectedPaths() {
    if (selectedEntries.length === 0) return;
    const paths = selectedEntries.map((entry) => normalizeObsLocation(entry.location)).join("\r\n");
    try {
      await navigator.clipboard.writeText(paths);
      toast({ tone: "success", title: "所选 OBS 路径已复制", description: `已复制 ${selectedEntries.length} 项路径。` });
    } catch (error) {
      toast({ tone: "error", title: "复制所选路径失败", description: errorMessage(error) });
    }
  }

  function submitObjectAction() {
    if (!objectActionDialog || !activeProfile) return;
    const identity = beginRequest(latestObjectActionEpoch);
    createObjectActionMutation.mutate({ state: objectActionDialog, identity, profile: activeProfile });
  }

  function closeObjectActionDialog() {
    if (createObjectActionMutation.isPending) return;
    setObjectActionDialog(null);
    restoreEntryFocus();
  }

  function closePropertiesDialog() {
    setPropertiesEntry(null);
    restoreEntryFocus();
  }

  let computedObjectDestination: string | null = null;
  let objectActionValidationError: string | null = null;
  if (objectActionDialog && activeProfile && objectActionDialog.action !== "delete") {
    try {
      computedObjectDestination = objectActionDialog.action === "rename"
        ? normalizeObsLocation(`${objectParentLocation(objectActionDialog.entry)}${objectName(objectActionDialog.targetName)}`)
        : objectDestination(objectActionDialog.destinationPrefix, objectActionDialog.targetName, activeProfile);
    } catch {
      computedObjectDestination = null;
    }
  }
  if (objectActionDialog && activeProfile) {
    try {
      buildObjectActionRequest(objectActionDialog, activeProfile);
    } catch (error) {
      objectActionValidationError = errorMessage(error);
    }
  }
  let batchActionValidationError: string | null = null;
  if (batchActionDialog && activeProfile) {
    try {
      if (batchActionDialog.action === "copy" || batchActionDialog.action === "move") {
        for (const entry of batchActionDialog.entries) resourceDestination(batchActionDialog.destinationPrefix, entry, activeProfile);
      }
    } catch (error) {
      batchActionValidationError = errorMessage(error);
    }
  }
  const properties: ObsResourceProperties | undefined = propertiesQuery.data;
  const cleanupActionLabel = cleanupController.starting
    ? "正在启动"
    : cleanupScanActive
      ? (cleanupContextMatches ? "查看扫描" : "返回扫描")
      : cleanupSnapshot && cleanupContextMatches
        ? (cleanupStatus === "succeeded" ? "查看扫描结果" : "查看扫描状态")
        : "清理杂项";
  const cleanupActionDisabled = cleanupController.starting || (
    !cleanupScanActive
    && !(cleanupSnapshot && cleanupContextMatches)
    && (!activeProfile || !isCleanupPrefix(currentLocation))
  );
  const splitActionDisabled = !activeProfile || !isCleanupPrefix(currentLocation) || splitScanMutation.isPending || createSplitMutation.isPending;
  const cleanupProgress = cleanupSnapshot && cleanupStatus
    ? cleanupProgressText(cleanupSnapshot, cleanupStatus, cleanupController.elapsedMs)
    : null;
  const integrityActionLabel = integrityController.starting
    ? "启动中…"
    : integrityScanActive
      ? (integrityContextMatches ? "查看扫描" : "返回扫描")
      : integritySnapshot && integrityContextMatches
        ? (integrityStatus === "succeeded" ? "查看扫描结果" : integrityStatus === "cancelled" ? "继续扫描" : "重新扫描")
        : "完整性扫描";
  const integrityAtRootPrefix = currentLocation === null || currentLocation === defaultLocation;
  const integrityActionDisabled = integrityController.starting || (
    !integrityScanActive
    && !(integritySnapshot && integrityContextMatches)
    && (!activeProfile || integrityAtRootPrefix)
  );

  function activateEntry(entry: ObsEntry) {
    if (entry.kind === "bucket" || entry.kind === "directory") {
      navigateToLocation(normalizeObsLocation(entry.location));
      return;
    }
    if (!activeProfile || currentLocation === null) return;
    void transfers.download([entry], false);
  }

  function loadMore() {
    if (!nextMarker) return;
    const identity = beginRequest(latestLoadMoreEpoch);
    loadMoreMutation.mutate({ identity, marker: nextMarker });
  }

  function focusCleanupScan() {
    if (!cleanupSnapshot) return;
    cleanupController.openDetails();
    if (activeProfile?.id === cleanupSnapshot.profile_id && currentLocation !== cleanupSnapshot.location) {
      navigateToLocation(cleanupSnapshot.location);
    }
  }

  function focusIntegrityScan() {
    if (!integritySnapshot) return;
    integrityController.openDetails();
    if (activeProfile?.id === integritySnapshot.profile_id && currentLocation !== integritySnapshot.location) {
      navigateToLocation(integritySnapshot.location);
    }
  }

  function scanIntegrity(force = false) {
    if (!activeProfile || currentLocation === null) return;
    if (integrityScanActive) {
      focusIntegrityScan();
      return;
    }
    if (!force && integrityStatus === "succeeded" && integrityContextMatches) {
      integrityController.openDetails();
      return;
    }
    void integrityController.start(activeProfile.id, currentLocation, force);
  }

  function scanCleanup(force = false) {
    if (cleanupScanActive) {
      focusCleanupScan();
      return;
    }
    if (!force && cleanupSnapshot && cleanupContextMatches) {
      cleanupController.openDetails();
      return;
    }
    if (!activeProfile || !isCleanupPrefix(currentLocation)) return;
    setCleanupConfirmation(null);
    void cleanupController.start(activeProfile.id, currentLocation);
  }

  function reviewCleanupResult() {
    if (!activeProfile || !cleanupSnapshot?.result || cleanupStatus !== "succeeded" || !cleanupContextMatches) return;
    const identity = beginRequest(latestCleanupEpoch);
    setCleanupConfirmation({
      identity,
      profile: activeProfile,
      scan: cleanupSnapshot.result,
      scanId: cleanupSnapshot.scan_id,
      revision: cleanupSnapshot.revision,
    });
  }

  function retryConfiguration() {
    void Promise.all([settingsQuery.refetch(), profilesQuery.refetch()]);
  }

  return <div className="browser-page flex flex-col gap-4">
    <header className="browser-heading"><h1>云端文件</h1>
      {activeProfile && currentLocation ? <span><Cloud />{activeProfile.name}</span> : null}
    </header>
    {transfers.controls}
    <Suspense fallback={null}>
      <IntegrityScanPanel
        controller={integrityController}
        contextMatches={integrityContextMatches}
        profileMatches={integrityProfileMatches}
        onNavigateBack={focusIntegrityScan}
        onGoToSettings={() => setActivePage("settings")}
        key={integritySnapshot?.scan_id}
        onRescan={() => scanIntegrity(integrityStatus !== "cancelled")}
        rescanDisabled={integrityScanActive || integrityController.starting}
      />
    </Suspense>

    {cleanupSnapshot && cleanupStatus && cleanupContextMatches && cleanupController.detailsOpen ? <Card aria-label="清理杂项扫描状态" className="overflow-hidden shadow-none">
      <div className="flex flex-wrap items-start justify-between gap-3 border-b border-[var(--ft-border)] bg-[var(--ft-surface-muted)] px-5 py-4">
        <div className="min-w-0">
          <h2 className="font-semibold">清理杂项扫描</h2>
          <p className="mt-1 break-all font-mono text-xs text-[var(--ft-muted)]">{cleanupSnapshot.location}</p>
        </div>
        <Badge tone={cleanupScanStatusTone(cleanupStatus)}>{cleanupScanStatusLabel(cleanupStatus)}</Badge>
      </div>
      <CardContent className="space-y-4">
        {isActiveCleanupScanStatus(cleanupStatus) ? <div
          role="progressbar"
          aria-label="清理杂项扫描进度"
          aria-valuetext={cleanupProgress ?? undefined}
          className="space-y-2"
        >
          <div className="scan-track"><i /></div>
        </div> : null}
        <div className="flex flex-wrap items-center gap-x-5 gap-y-2 text-sm text-[var(--ft-muted)]">
          <span>已检查 <b>{cleanupSnapshot.entries_scanned.toLocaleString("zh-CN")}</b> 项</span>
          <span>可清理 <b>{cleanupSnapshot.candidates_retained.toLocaleString("zh-CN")}</b> 项</span>
          <span>已用时 {formatElapsedTime(cleanupController.elapsedMs)}</span>
        </div>
        {cleanupStatus === "failed" && cleanupSnapshot.error ? <div className="flex items-start gap-2 rounded-lg border border-[var(--ft-danger-border)] bg-[var(--ft-danger-soft)] p-3 text-sm text-[var(--ft-danger)]"><TriangleAlert className="mt-0.5 size-4 shrink-0" aria-hidden="true" /><span>{cleanupSnapshot.error.message}</span></div> : null}
        {cleanupStatus === "cancelled" ? <div className="flex items-start gap-2 rounded-lg border border-[var(--ft-warning-border)] bg-[var(--ft-warning-soft)] p-3 text-sm text-[var(--ft-warning)]"><TriangleAlert className="mt-0.5 size-4 shrink-0" aria-hidden="true" /><span>扫描已停止，未删除任何文件。</span></div> : null}
        {cleanupController.error ? <div className="flex items-start gap-2 rounded-lg border border-[var(--ft-warning-border)] bg-[var(--ft-warning-soft)] p-3 text-sm text-[var(--ft-warning)]"><TriangleAlert className="mt-0.5 size-4 shrink-0" aria-hidden="true" /><span>{cleanupController.error.message}</span></div> : null}
        <div className="flex flex-wrap justify-end gap-2" role="toolbar" aria-label="清理杂项扫描操作">
          {cleanupController.error && cleanupScanActive ? <Button type="button" size="sm" onClick={() => void cleanupController.refresh()}><RefreshCw className="size-4" aria-hidden="true" />刷新状态</Button> : null}
          {cleanupScanActive ? <>
            <Button type="button" size="sm" onClick={cleanupController.closeDetails}>后台运行</Button>
            <Button type="button" size="sm" variant="danger" onClick={() => void cleanupController.cancel()} disabled={cleanupController.cancelling}>{cleanupController.cancelling ? "正在取消" : "取消扫描"}</Button>
          </> : <>
            <Button type="button" size="sm" onClick={cleanupController.clear}>关闭面板</Button>
            <Button type="button" size="sm" onClick={() => scanCleanup(true)} disabled={createCleanupMutation.isPending}>重新扫描</Button>
            {cleanupStatus === "succeeded" && cleanupSnapshot.result ? <Button type="button" size="sm" variant="primary" onClick={reviewCleanupResult} disabled={createCleanupMutation.isPending}>审核候选</Button> : null}
          </>}
        </div>
      </CardContent>
    </Card> : null}

    {cleanupSnapshot && cleanupStatus && (!cleanupContextMatches || !cleanupController.detailsOpen) ? <section aria-label="后台清理扫描" className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-[var(--ft-border)] bg-[var(--ft-surface)] px-4 py-3 shadow-[var(--ft-shadow)]">
      <div className="min-w-0">
        <div className="flex flex-wrap items-center gap-2"><Badge tone={cleanupScanStatusTone(cleanupStatus)}>{cleanupScanStatusLabel(cleanupStatus)}</Badge><span className="text-sm font-semibold">清理杂项扫描</span></div>
        <p className="mt-1 break-all font-mono text-xs text-[var(--ft-muted)]">{cleanupSnapshot.location}</p>
        <p className="mt-1 text-xs text-[var(--ft-muted)]" aria-live="polite">{cleanupProgress}</p>
      </div>
      <div className="flex flex-wrap gap-2" role="toolbar" aria-label="后台清理扫描操作">
        {cleanupProfileMatches && !cleanupContextMatches ? <Button type="button" size="sm" onClick={focusCleanupScan}>{cleanupStatus === "succeeded" ? "返回查看结果" : "返回扫描目录"}</Button> : null}
        {cleanupContextMatches && !cleanupController.detailsOpen ? <Button type="button" size="sm" onClick={cleanupController.openDetails}>查看扫描</Button> : null}
        {!cleanupProfileMatches ? <Button type="button" size="sm" onClick={() => setActivePage("settings")}>前往设置</Button> : null}
        {cleanupScanActive ? <Button type="button" size="sm" variant="danger" onClick={() => void cleanupController.cancel()} disabled={cleanupController.cancelling}>{cleanupController.cancelling ? "正在取消" : "取消扫描"}</Button> : null}
      </div>
    </section> : null}

    <Card aria-label="OBS 资源浏览器" className="overflow-hidden shadow-none">
      <div className="flex min-h-12 flex-wrap items-center justify-between gap-3 border-b border-[var(--ft-border)] bg-[var(--ft-surface-muted)] px-5 py-2 text-sm">
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
          {currentLocation ? <FolderOpen className="size-5 text-[var(--ft-accent)]" /> : <span className="text-[var(--ft-muted)]">未选择活动 OBS 配置</span>}
          <nav aria-label="OBS 路径" className="flex min-w-0 flex-1 flex-wrap items-center gap-1">
            {breadcrumbs.map((item, index) => <div key={`${item.location}-${index}`} className="flex min-w-0 items-center gap-1">
              {index > 0 ? <ChevronRight className="size-4 shrink-0 text-[var(--ft-muted)]" aria-hidden="true" /> : null}
              <button
                type="button"
                className="max-w-56 truncate rounded px-2 py-1 font-mono text-[var(--ft-muted)] transition-colors hover:bg-[var(--ft-surface)] hover:text-[var(--ft-text)] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[var(--ft-accent)]"
                onClick={() => navigateToLocation(item.location)}
                title={item.label}
                aria-current={index === breadcrumbs.length - 1 ? "page" : undefined}
              >{item.label}</button>
            </div>)}
          </nav>
        </div>
        <div className="browser-tools flex flex-wrap items-center justify-end gap-2">
          <Button type="button" size="sm" onClick={() => { if (currentLocation !== null && defaultLocation !== null) navigateToLocation(parentObsLocation(currentLocation, defaultLocation)); }} disabled={currentLocation === null || defaultLocation === null || currentLocation === defaultLocation || browseQuery.isFetching || searchLoading}>
            <ChevronUp className="size-4" aria-hidden="true" />返回
          </Button>
          <Button type="button" size="sm" onClick={() => void (searchActive ? searchResultsQuery.refetch() : browseQuery.refetch())} disabled={!activeProfile || defaultLocation === null || currentLocation === null || browseQuery.isFetching || searchLoading}>
            <RefreshCw className={`size-4 ${browseQuery.isFetching || searchLoading ? "animate-spin" : ""}`} aria-hidden="true" />刷新
          </Button>
          <Button type="button" size="sm" data-browser-path-copy onClick={() => void copyCurrentPath()} disabled={currentLocation === null}>
            <Copy className="size-4" aria-hidden="true" />复制路径
          </Button>
        </div>
      </div>

      <div className="flex min-h-12 flex-wrap items-center gap-3 border-b border-[var(--ft-border)] px-5 py-2">
        <div className="relative min-w-52 flex-1 sm:max-w-sm">
          <Search className="pointer-events-none absolute left-3 top-1/2 size-4 -translate-y-1/2 text-[var(--ft-muted)]" aria-hidden="true" />
          <Input
            type="search"
            aria-label="按名称搜索当前目录"
            placeholder="搜索名称"
            value={searchInput}
            onChange={(event) => updateSearchInput(event.target.value)}
            disabled={activeProfile === null || currentLocation === null || defaultBucketInvalid}
            className="w-full pl-9 pr-9"
          />
          {searchInput ? <Button type="button" variant="ghost" size="icon-sm" aria-label="清除名称搜索" title="清除名称搜索" onClick={clearSearch} className="absolute right-0.5 top-1/2 -translate-y-1/2">
            <X className="size-4" aria-hidden="true" />
          </Button> : null}
        </div>
        <div className="browser-tools ml-auto flex flex-wrap items-center gap-2">
          <Button type="button" size="sm" onClick={() => scanCleanup()} disabled={cleanupActionDisabled}>
            <Brush className="size-4" aria-hidden="true" />{cleanupActionLabel}
          </Button>
          <Button type="button" size="sm" data-browser-integrity-scan onClick={() => scanIntegrity()} disabled={integrityActionDisabled} title={integrityAtRootPrefix ? "进入子文件夹后可扫描图片完整性" : undefined}>
            <ShieldCheck className="size-4" aria-hidden="true" />{integrityActionLabel}
          </Button>
          <Button type="button" size="sm" onClick={openSplitDialog} disabled={splitActionDisabled}>
            <MoveRight className="size-4" aria-hidden="true" />拆分当前文件夹
          </Button>
        </div>
        {searchActive && !searchLoading && !searchResultsQuery.isError ? <span className="text-xs text-[var(--ft-muted)]">{visibleEntries.length.toLocaleString("zh-CN")} 项结果</span> : null}
      </div>

      {selectedEntries.length > 0 ? <div className="selection-menu" aria-label="OBS 批量操作">
        <span className="font-medium">已选 {selectedEntries.length} 项</span>
        <Button type="button" size="sm" variant="ghost" onClick={() => setSelectedLocations(new Set(selectableEntries.map((entry) => entry.location)))} disabled={allSelectableSelected}>全选</Button>
        <Button type="button" size="sm" variant="ghost" onClick={() => setSelectedLocations(new Set())}>清除</Button>
        <Button type="button" size="sm" variant="ghost" aria-label="复制所选路径" onClick={() => void copySelectedPaths()}><Copy className="size-4" aria-hidden="true" />复制路径</Button>
        <span className="mx-1 h-5 border-l border-[var(--ft-border)]" aria-hidden="true" />
        <Button type="button" size="sm" aria-label="批量复制" onClick={(event) => openBatchAction("copy", event.currentTarget)} disabled={!selectionCompatible}><Copy className="size-4" aria-hidden="true" />复制</Button>
        <Button type="button" size="sm" aria-label="批量移动" onClick={(event) => openBatchAction("move", event.currentTarget)} disabled={!selectionCompatible}><MoveRight className="size-4" aria-hidden="true" />移动</Button>
        <Button type="button" size="sm" aria-label="批量删除" onClick={(event) => openBatchAction("delete", event.currentTarget)} disabled={!selectionCompatible}><Trash2 className="size-4" aria-hidden="true" />删除</Button>
        <Button type="button" size="sm" aria-label="批量下载" onClick={(event) => openBatchAction("download", event.currentTarget)} disabled={!selectionCompatible}><ArrowDownToLine className="size-4" aria-hidden="true" />下载</Button>
        <span className="text-xs text-[var(--ft-muted)]">复制和移动仅在活动配置的默认桶边界内执行。</span>
        {selectedEntries.length > 0 && !selectionCompatible ? <span role="alert" className="text-xs text-[var(--ft-danger)]">批量删除或下载需要只选择对象或只选择前缀，不能混选。</span> : null}
      </div> : null}

      <CardContent className="p-0" aria-live="polite">
        {defaultBucketInvalid ? <ErrorState title="活动配置默认桶无效" description="默认桶名称不符合 OBS 规则。请在设置中修正，资源浏览器不会发起列表请求。" action={<Button type="button" variant="primary" onClick={() => setActivePage("settings")}>检查设置</Button>} /> : null}
        <div className={defaultBucketInvalid ? "hidden" : "contents"}>
        {loadingConfiguration ? <LoadingState label="正在读取活动 OBS 配置" /> : configurationError ? <ErrorState title="读取 OBS 配置失败" description={errorMessage(configurationError)} action={<Button type="button" onClick={retryConfiguration}>重试</Button>} /> : activeProfileId === null ? <div className="p-5"><EmptyState title="尚未选择 OBS 配置" description="请在设置中创建并选择唯一的活动 OBS 配置；资源浏览器不会自动切换其他配置。" action={<Button type="button" variant="primary" onClick={() => setActivePage("settings")}>前往设置</Button>} /></div> : profileInvalid ? <ErrorState title="活动 OBS 配置已失效" description="设置中记录的活动配置不存在。请重新选择或创建配置，系统不会自动切换。" action={<Button type="button" variant="primary" onClick={() => setActivePage("settings")}>检查设置</Button>} /> : defaultLocation === null ? <div className="p-5"><EmptyState title="活动配置未设置默认桶" description="请先在设置中填写默认 OBS 桶；资源浏览器不会尝试列出全部桶。" action={<Button type="button" variant="primary" onClick={() => setActivePage("settings")}>前往设置</Button>} /></div> : searchLoading ? <LoadingState label="正在搜索当前目录的全部资源" /> : searchActive && searchResultsQuery.isError ? <ErrorState title="搜索 OBS 目录失败" description={browserErrorMessage(searchResultsQuery.error)} action={<Button type="button" onClick={() => void searchResultsQuery.refetch()}>重试</Button>} /> : !searchActive && browseQuery.isPending ? <LoadingState label="正在加载 OBS 目录" /> : !searchActive && browseQuery.isError ? <ErrorState title="OBS 目录加载失败" description={browserErrorMessage(browseQuery.error)} action={<Button type="button" onClick={() => void browseQuery.refetch()}>重试</Button>} /> : visibleEntries.length === 0 ? <div className="p-5"><EmptyState title={searchActive ? "未找到匹配资源" : "当前 OBS 目录为空"} description={searchActive ? "请更换名称关键词后重试。" : "从电脑拖入文件或整个文件夹，上传到此目录。"} /></div> : <div className="overflow-auto">
          <table className="resource-list w-full table-fixed text-left text-sm">
            <thead className="sticky top-0 z-[1] bg-[var(--ft-surface-muted)] text-xs text-[var(--ft-muted)]">
              <tr><th scope="col" className="px-3 py-2"><div className="flex items-center gap-2"><input type="checkbox" checked={allSelectableSelected} onChange={(event) => setSelectedLocations(event.target.checked ? new Set(selectableEntries.map((entry) => entry.location)) : new Set())} aria-label="全选当前列表" />名称</div></th><th scope="col" className="w-36 px-3 py-2 text-right">大小</th><th scope="col" className="w-44 px-5 py-2 text-right">操作</th></tr>
            </thead>
            <tbody>{visibleEntries.map((entry) => {
              const browsable = entry.kind !== "object";
              return <tr key={entry.location} {...transfers.rowDrag(entry)} data-selected={selectedLocations.has(entry.location)} className="border-t border-[var(--ft-border)] transition-colors hover:bg-[var(--ft-surface-muted)]" onContextMenu={(event) => handleEntryContextMenu(entry, event)} onKeyDown={(event) => handleEntryMenuKey(entry, event)}>
                <td className="min-w-0 px-3 py-2"><div className="flex min-w-0 items-center gap-2"><GripVertical className="drag-handle" aria-hidden="true"/><input type="checkbox" checked={selectedLocations.has(entry.location)} onChange={(event) => toggleEntrySelection(entry, event.target.checked)} aria-label={`选择${entryKindLabel(entry)} ${entry.name}`} />{browsable ? <button type="button" className="flex min-w-0 max-w-full items-center gap-2 truncate rounded px-1 py-1 text-left font-medium transition-colors hover:text-[var(--ft-accent)] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[var(--ft-accent)]" title={entry.name} aria-label={`${entryKindLabel(entry)} ${entry.name}`} onClick={() => activateEntry(entry)}><FolderOpen className="size-4 shrink-0 text-[var(--ft-accent)]" aria-hidden="true" /><span className="truncate">{entry.name}</span></button> : <span className="flex min-w-0 max-w-full items-center gap-2 truncate px-1 py-1 font-medium" title={entry.name} aria-label={`${entryKindLabel(entry)} ${entry.name}`}><FileGlyph name={entry.name} /><span className="truncate">{entry.name}</span></span>}</div></td>
                <td className="px-3 py-2 text-right tabular-nums">{browsable ? "—" : formatBytes(entry.bytes)}</td>
                <td className="px-5 py-2"><div className="flex items-center justify-end gap-1"><Button type="button" variant="ghost" size="icon" title="下载到本机" aria-label={"下载到本机 " + entry.name} onClick={() => void transfers.download([entry], false)}><ArrowDownToLine /></Button><Button type="button" variant="ghost" size="icon" title="更多操作" data-entry-menu-trigger aria-label={`更多操作：${entry.name}`} onClick={(event) => { const rect = event.currentTarget.getBoundingClientRect(); openEntryMenu(entry, rect.right, rect.bottom, event.currentTarget); }}><MoreHorizontal className="size-4" aria-hidden="true" /></Button></div></td>
              </tr>;
            })}</tbody>
          </table>
          {!searchActive && nextMarker ? <div className="flex justify-center border-t border-[var(--ft-border)] p-4"><Button type="button" onClick={loadMore} disabled={loadMoreMutation.isPending}>{loadMoreMutation.isPending ? "正在加载" : "加载更多"}</Button></div> : null}
        </div>}
        </div>
      </CardContent>
    </Card>

    {entryMenu ? <>
      <div className="fixed inset-0 z-40" aria-hidden="true" onPointerDown={() => closeEntryMenu(true)} />
      <div ref={menuRef} role="menu" aria-label={`${entryMenu.entry.name} 的 OBS 操作`} tabIndex={-1} className="fixed z-50 min-w-48 rounded-lg border border-[var(--ft-border)] bg-[var(--ft-surface)] p-1 shadow-2xl" style={{ left: entryMenu.left, top: entryMenu.top }} onKeyDown={handleMenuNavigation}>
        <button type="button" role="menuitem" className="flex w-full items-center gap-2 rounded-md px-3 py-2 text-left text-sm hover:bg-[var(--ft-surface-muted)] focus:bg-[var(--ft-surface-muted)] focus:outline-none" onClick={() => openProperties(entryMenu.entry)}><Info className="size-4" aria-hidden="true" />属性</button>
        {entryMenu.entry.kind === "object" ? <>
          <button type="button" role="menuitem" className="flex w-full items-center gap-2 rounded-md px-3 py-2 text-left text-sm hover:bg-[var(--ft-surface-muted)] focus:bg-[var(--ft-surface-muted)] focus:outline-none" onClick={() => { const entry = entryMenu.entry; closeEntryMenu(false); activateEntry(entry); }}><ArrowDownToLine className="size-4" aria-hidden="true" />下载</button>
          <button type="button" role="menuitem" className="flex w-full items-center gap-2 rounded-md px-3 py-2 text-left text-sm hover:bg-[var(--ft-surface-muted)] focus:bg-[var(--ft-surface-muted)] focus:outline-none" onClick={() => openObjectAction("copy", entryMenu.entry)}><Copy className="size-4" aria-hidden="true" />复制</button>
          <button type="button" role="menuitem" className="flex w-full items-center gap-2 rounded-md px-3 py-2 text-left text-sm hover:bg-[var(--ft-surface-muted)] focus:bg-[var(--ft-surface-muted)] focus:outline-none" onClick={() => openObjectAction("move", entryMenu.entry)}><MoveRight className="size-4" aria-hidden="true" />移动</button>
          <button type="button" role="menuitem" className="flex w-full items-center gap-2 rounded-md px-3 py-2 text-left text-sm hover:bg-[var(--ft-surface-muted)] focus:bg-[var(--ft-surface-muted)] focus:outline-none" onClick={() => openObjectAction("rename", entryMenu.entry)}><Pencil className="size-4" aria-hidden="true" />重命名</button>
          <button type="button" role="menuitem" className="flex w-full items-center gap-2 rounded-md px-3 py-2 text-left text-sm text-[var(--ft-danger)] hover:bg-[var(--ft-danger-soft)] focus:bg-[var(--ft-danger-soft)] focus:outline-none" onClick={() => openObjectAction("delete", entryMenu.entry)}><Trash2 className="size-4" aria-hidden="true" />删除</button>
        </> : null}
      </div>
    </> : null}

    <Dialog open={propertiesEntry !== null} onOpenChange={(open) => { if (!open) closePropertiesDialog(); }}>
      {propertiesEntry ? <DialogContent onCloseAutoFocus={(event) => event.preventDefault()}>
        <DialogHeader>
          <DialogTitle>OBS 资源属性</DialogTitle>
          <DialogDescription>仅展示服务端已验证的活动配置、默认桶边界和基础资源身份；目录大小与对象数不会被推测。</DialogDescription>
        </DialogHeader>
        {propertiesQuery.isPending ? <LoadingState label="正在读取 OBS 资源属性" /> : propertiesQuery.isError ? <ErrorState title="读取属性失败" description={errorMessage(propertiesQuery.error)} action={<Button type="button" onClick={() => void propertiesQuery.refetch()}>重试</Button>} /> : properties ? <dl className="mt-4 grid grid-cols-[96px_minmax(0,1fr)] gap-x-4 gap-y-3 rounded-lg border border-[var(--ft-border)] bg-[var(--ft-surface-muted)] p-4 text-sm">
          <dt className="text-[var(--ft-muted)]">名称</dt><dd className="break-all">{properties.name}</dd>
          <dt className="text-[var(--ft-muted)]">类型</dt><dd>{properties.kind === "object" ? "对象" : "合成目录前缀"}</dd>
          <dt className="text-[var(--ft-muted)]">完整 URI</dt><dd className="break-all font-mono">{properties.location}</dd>
          <dt className="text-[var(--ft-muted)]">活动配置</dt><dd>{properties.profile_name}</dd>
          <dt className="text-[var(--ft-muted)]">默认桶</dt><dd className="font-mono">{properties.default_bucket}</dd>
          <dt className="text-[var(--ft-muted)]">列表已知大小</dt><dd>{properties.kind === "object" ? formatBytes(propertiesEntry.bytes) : "目录未执行聚合扫描"}</dd>
        </dl> : null}
        <DialogFooter><Button type="button" variant="primary" onClick={closePropertiesDialog}>关闭</Button></DialogFooter>
      </DialogContent> : null}
    </Dialog>

    <Dialog open={objectActionDialog !== null} onOpenChange={(open) => { if (!open) closeObjectActionDialog(); }}>
      {objectActionDialog ? <DialogContent className="w-[min(680px,calc(100vw-48px))]" onCloseAutoFocus={(event) => event.preventDefault()}>
        <DialogHeader>
          <DialogTitle>{objectActionLabel(objectActionDialog.action)}文件</DialogTitle>
          <DialogDescription className="break-all">{objectActionDialog.entry.location}</DialogDescription>
        </DialogHeader>
        <fieldset disabled={createObjectActionMutation.isPending} className="mt-4 flex min-w-0 flex-col gap-4">
          {objectActionDialog.action === "copy" || objectActionDialog.action === "move" ? <label className="flex flex-col gap-2 text-sm"><span className="font-medium">目标前缀</span><Input value={objectActionDialog.destinationPrefix} onChange={(event) => setObjectActionDialog((current) => current ? { ...current, destinationPrefix: event.target.value } : current)} placeholder="s3://bucket/archive/" /></label> : null}
          {objectActionDialog.action !== "delete" ? <label className="flex flex-col gap-2 text-sm"><span className="font-medium">{objectActionDialog.action === "rename" ? "新名称" : "目标对象名称"}</span><Input value={objectActionDialog.targetName} onChange={(event) => setObjectActionDialog((current) => current ? { ...current, targetName: event.target.value } : current)} /></label> : <label className="flex flex-col gap-2 text-sm"><span className="font-medium">输入对象名称确认删除</span><Input value={objectActionDialog.deleteConfirmation} onChange={(event) => setObjectActionDialog((current) => current ? { ...current, deleteConfirmation: event.target.value } : current)} placeholder={objectActionDialog.entry.name} /></label>}
          {objectActionDialog.action !== "delete" ? <div className="rounded-lg border border-[var(--ft-border)] bg-[var(--ft-surface-muted)] p-3 text-sm"><span className="text-[var(--ft-muted)]">保存到</span><span className="ml-2 break-all font-mono">{computedObjectDestination ?? "请修正目标前缀或对象名称"}</span></div> : null}
          {objectActionValidationError ? <p role="alert" className="text-sm text-[var(--ft-danger)]">{objectActionValidationError}</p> : null}
          <p className="text-xs text-[var(--ft-warning)]">{objectActionDialog.action === "delete" ? "删除后可能无法恢复。" : "目标已存在同名文件时将覆盖。"}</p>
        </fieldset>
        <DialogFooter>
          <Button type="button" onClick={closeObjectActionDialog} disabled={createObjectActionMutation.isPending}>取消</Button>
          <Button type="button" variant={objectActionDialog.action === "delete" ? "danger" : "primary"} onClick={submitObjectAction} disabled={Boolean(objectActionValidationError) || createObjectActionMutation.isPending}>
            {createObjectActionMutation.isPending ? "正在启动…" : (objectActionDialog.action === "copy" ? "开始" : "确认") + objectActionLabel(objectActionDialog.action)}
          </Button>
        </DialogFooter>
      </DialogContent> : null}
    </Dialog>

    <Dialog open={batchActionDialog !== null} onOpenChange={(open) => { if (!open) closeBatchActionDialog(); }}>
      {batchActionDialog ? <DialogContent className="w-[min(760px,calc(100vw-48px))]" onCloseAutoFocus={(event) => event.preventDefault()}>
        <DialogHeader>
          <DialogTitle>批量{batchActionLabel(batchActionDialog.action)} {batchActionDialog.entries.length} 项</DialogTitle>
          <DialogDescription>{batchActionDialog.action === "delete" ? "文件夹中的内容也会被删除，可能无法恢复。" : "目标文件夹中的同名文件将被覆盖。"}</DialogDescription>
        </DialogHeader>
        <fieldset disabled={createBatchActionMutation.isPending} className="mt-4 flex min-w-0 flex-col gap-4">
          <div className="max-h-48 overflow-auto rounded-lg border border-[var(--ft-border)] bg-[var(--ft-surface-muted)] p-3 text-sm">
            {batchActionDialog.entries.map((entry) => <div key={entry.location} className="break-all font-mono">{entry.location}</div>)}
          </div>
          {batchActionDialog.action === "copy" || batchActionDialog.action === "move" ? <label className="flex flex-col gap-2 text-sm"><span className="font-medium">目标前缀</span><Input value={batchActionDialog.destinationPrefix} onChange={(event) => setBatchActionDialog((current) => current ? { ...current, destinationPrefix: event.target.value } : current)} placeholder="s3://bucket/archive/" /></label> : null}
          {batchActionDialog.action === "delete" ? <label className="flex flex-col gap-2 text-sm"><span className="font-medium">输入“确认删除”继续</span><Input value={batchActionDialog.deleteConfirmation} onChange={(event) => setBatchActionDialog((current) => current ? { ...current, deleteConfirmation: event.target.value } : current)} placeholder="确认删除" /></label> : null}
          {batchActionValidationError ? <p role="alert" className="text-sm text-[var(--ft-danger)]">{batchActionValidationError}</p> : null}
        </fieldset>
        <DialogFooter>
          <Button type="button" onClick={closeBatchActionDialog} disabled={createBatchActionMutation.isPending}>取消</Button>
          <Button type="button" variant={batchActionDialog.action === "delete" ? "danger" : "primary"} onClick={submitBatchAction} disabled={Boolean(batchActionValidationError) || createBatchActionMutation.isPending}>
            {createBatchActionMutation.isPending ? "正在启动…" : (batchActionDialog.action === "copy" ? "开始" : "确认") + batchActionLabel(batchActionDialog.action)}
          </Button>
        </DialogFooter>
      </DialogContent> : null}
    </Dialog>

    <Dialog open={splitDialog !== null} onOpenChange={(open) => { if (!open) closeSplitDialog(); }}>
      {splitDialog ? <DialogContent className="w-[min(820px,calc(100vw-48px))]" onCloseAutoFocus={(event) => event.preventDefault()}>
        <DialogHeader>
          <DialogTitle>拆分当前文件夹</DialogTitle>
          <DialogDescription>先预览分组。确认拆分后，文件将移至对应的子文件夹。</DialogDescription>
        </DialogHeader>
        <fieldset disabled={splitScanMutation.isPending || createSplitMutation.isPending} className="mt-4 min-w-0 space-y-4">
          <div className="grid gap-3 sm:grid-cols-2">
            <label className="flex flex-col gap-2 text-sm"><span className="font-medium">每个生成文件夹的对象数</span><Input type="number" min={1} max={1_000_000} value={splitDialog.maxFiles} onChange={(event) => setSplitDialog((current) => current ? { ...current, maxFiles: event.target.value, scan: null } : current)} /></label>
            <label className="flex flex-col gap-2 text-sm"><span className="font-medium">生成文件夹名称前缀</span><Input value={splitDialog.folderPrefix} onChange={(event) => setSplitDialog((current) => current ? { ...current, folderPrefix: event.target.value, scan: null } : current)} placeholder="当前文件夹名" /></label>
          </div>
          {splitScanMutation.isPending ? <LoadingState label="正在递归扫描 OBS 对象" /> : null}
          {splitDialog.scan ? <>
            <dl className="grid gap-3 text-sm sm:grid-cols-2">
              <div className="rounded-lg border border-[var(--ft-border)] bg-[var(--ft-surface-muted)] p-3"><dt className="text-xs text-[var(--ft-muted)]">对象数</dt><dd className="mt-1 text-lg font-semibold tabular-nums">{splitDialog.scan.truncated ? "至少 " : ""}{splitDialog.scan.object_count.toLocaleString("zh-CN")}</dd></div>
              <div className="rounded-lg border border-[var(--ft-border)] bg-[var(--ft-surface-muted)] p-3"><dt className="text-xs text-[var(--ft-muted)]">生成文件夹数</dt><dd className="mt-1 text-lg font-semibold tabular-nums">{splitDialog.scan.truncated ? "至少 " : ""}{splitDialog.scan.folder_count.toLocaleString("zh-CN")}</dd></div>
              <div className="rounded-lg border border-[var(--ft-border)] bg-[var(--ft-surface-muted)] p-3"><dt className="text-xs text-[var(--ft-muted)]">跳过已生成对象</dt><dd className="mt-1 text-lg font-semibold tabular-nums">{splitDialog.scan.truncated ? "至少 " : ""}{splitDialog.scan.generated_objects_skipped.toLocaleString("zh-CN")}</dd></div>
            </dl>
            {splitDialog.scan.truncated ? <div className="flex items-start gap-2 rounded-lg border border-[var(--ft-warning-border)] bg-[var(--ft-warning-soft)] p-3 text-sm text-[var(--ft-warning)]"><TriangleAlert className="mt-0.5 size-4 shrink-0" aria-hidden="true" /><span>本次拆分超过 4,096 项，预览只显示部分文件。请选一个更小的文件夹。</span></div> : null}
            <div className="max-h-64 overflow-auto rounded-lg border border-[var(--ft-border)] text-xs">
              {splitDialog.scan.mappings.map((mapping) => <div key={mapping.source} className="border-b border-[var(--ft-border)] px-3 py-2 last:border-b-0"><div className="break-all font-mono">{mapping.source}</div><div className="mt-1 break-all font-mono text-[var(--ft-muted)]"><span aria-hidden="true">→ </span><span>{mapping.destination}</span></div></div>)}
            </div>
          </> : null}
        </fieldset>
        <DialogFooter>
          <Button type="button" onClick={closeSplitDialog} disabled={splitScanMutation.isPending || createSplitMutation.isPending}>取消</Button>
          <Button type="button" onClick={submitSplitScan} disabled={splitScanMutation.isPending || createSplitMutation.isPending}>{splitDialog.scan ? "重新扫描" : "预览分组"}</Button>
          {splitDialog.scan && <Button type="button" variant="primary" onClick={submitSplit} disabled={splitDialog.scan.truncated || !splitDialog.scan.object_count || splitDialog.scan.mappings.length !== splitDialog.scan.object_count || splitScanMutation.isPending || createSplitMutation.isPending}>{createSplitMutation.isPending ? "正在启动…" : "确认拆分"}</Button>}
        </DialogFooter>
      </DialogContent> : null}
    </Dialog>

    <Dialog open={cleanupConfirmation !== null} onOpenChange={(open) => { if (!open && !createCleanupMutation.isPending) setCleanupConfirmation(null); }}>
      {cleanupConfirmation ? <DialogContent className="w-[min(720px,calc(100vw-48px))]">
        <DialogHeader>
          <DialogTitle>确认清理杂项</DialogTitle>
          <DialogDescription>请核对下列项目。删除文件夹时也会删除其中的全部内容。</DialogDescription>
        </DialogHeader>
        <div className="mt-4 flex items-start gap-2 rounded-lg border border-[var(--ft-warning-border)] bg-[var(--ft-warning-soft)] p-3 text-sm text-[var(--ft-warning)]">
          <ShieldCheck className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
          <span>{`将删除 ${cleanupConfirmation.scan.candidates.length} 项，删除后可能无法恢复。`}</span>
        </div>
        <div className="mt-4 max-h-72 overflow-auto rounded-lg border border-[var(--ft-border)]">
          {cleanupConfirmation.scan.candidates.length === 0 ? <p className="px-4 py-8 text-center text-sm text-[var(--ft-muted)]">没有发现可清理的杂项对象。</p> : <ul className="divide-y divide-[var(--ft-border)]">{cleanupConfirmation.scan.candidates.map((candidate) => <li key={candidate.location} className="flex items-start gap-3 px-4 py-3 text-sm"><Trash2 className="mt-0.5 size-4 shrink-0 text-[var(--ft-danger)]" aria-hidden="true" /><div className="min-w-0"><p className="truncate font-medium">{candidate.name}</p><p className="break-all font-mono text-xs text-[var(--ft-muted)]">{candidate.location}</p></div></li>)}</ul>}
        </div>
        <DialogFooter><Button type="button" onClick={() => setCleanupConfirmation(null)} disabled={createCleanupMutation.isPending}>取消</Button><Button type="button" variant="danger" onClick={() => createCleanupMutation.mutate(cleanupConfirmation)} disabled={cleanupConfirmation.scan.candidates.length === 0 || createCleanupMutation.isPending}><Trash2 className="size-4" aria-hidden="true" />{createCleanupMutation.isPending ? "正在创建任务" : `确认删除 ${cleanupConfirmation.scan.candidates.length} ${cleanupConfirmation.scan.candidates.some((candidate) => candidate.kind === "directory") ? "项" : "个对象"}`}</Button></DialogFooter>
      </DialogContent> : null}
    </Dialog>
  </div>;
}
