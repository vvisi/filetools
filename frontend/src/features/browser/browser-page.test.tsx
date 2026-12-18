import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

const { clientMock, registerDrop } = vi.hoisted(() => ({
  registerDrop: vi.fn(),
  clientMock: {
    getSettings: vi.fn(),
    getCapabilities: vi.fn(),
    listProfiles: vi.fn(),
    listTasks: vi.fn(),
    browseLocal: vi.fn(),
    browseObs: vi.fn(),
    scanObsSplit: vi.fn(),
    getObsResourceProperties: vi.fn(),
    startObsCleanupScan: vi.fn(),
    getObsCleanupScan: vi.fn(),
    cancelObsCleanupScan: vi.fn(),
    preflightObsCleanupScanTask: vi.fn(),
    subscribeObsCleanupScan: vi.fn(),
    inspectUploadSources: vi.fn(),
    resolveDownloadDrop: vi.fn(),
    selectLocalPath: vi.fn(),
    preflightTask: vi.fn(),
    confirmPreflight: vi.fn(),
    createTask: vi.fn(),
  },
}));

vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ onDragDropEvent: registerDrop }) }));
vi.mock("@/lib/tauri-client", () => ({ fileToolsClient: clientMock }));

import { useShellStore } from "@/app/shell-store";
import { ToastProvider } from "@/components/ui/toast";
import { uploadRequest } from "@/features/browser/drop-transfers";
import { BrowserPage } from "@/features/browser/browser-page";
import { taskQueryKeys } from "@/features/tasks/task-queries";
import { emptyStatistics, type ObsBrowseResult, type ObsCleanupScanResult, type ObsCleanupScanSnapshot, type ObsEntry, type ObsProfile, type ObsSplitScanResult, type Preflight, type TaskRequest, type TaskSummary } from "@/lib/domain";

const profileId = "11111111-1111-4111-8111-111111111111";
const cleanupScanId = "77777777-7777-4777-8777-777777777777";
type CleanupCandidate = ObsCleanupScanResult["candidates"][number];
const profile: ObsProfile = {
  id: profileId,
  name: "生产 OBS",
  kind: { kind: "environment" },
  endpoint: "https://obs.example.com",
  default_bucket: "example-bucket",
  default_args: [],
  created_at: "2026-08-13T00:00:00Z",
};

const directoryEntry: ObsEntry = {
  name: "logs",
  location: "s3://example-bucket/logs/",
  kind: "directory",
  bytes: null,
  cleanup_candidate: false,
};

const objectEntry: ObsEntry = {
  name: "report.csv",
  location: "s3://example-bucket/report.csv",
  kind: "object",
  bytes: 2048,
  cleanup_candidate: false,
};

function result(location: string | null, entries: ObsEntry[], nextMarker: string | null = null): ObsBrowseResult {
  return { profile_id: profileId, location, entries, next_marker: nextMarker };
}

function runningCleanupSnapshot(location: string, revision = 1, overrides: Partial<ObsCleanupScanSnapshot> = {}): ObsCleanupScanSnapshot {
  return {
    scan_id: cleanupScanId,
    revision,
    profile_id: profileId,
    location,
    status: "running",
    pages_scanned: 1,
    entries_scanned: 1000,
    matches_seen: 2,
    candidates_retained: 2,
    elapsed_ms: 1500,
    result: null,
    error: null,
    ...overrides,
  };
}

function succeededCleanupSnapshot(location: string, candidates: CleanupCandidate[], revision = 3): ObsCleanupScanSnapshot {
  return {
    ...runningCleanupSnapshot(location, revision),
    status: "succeeded",
    pages_scanned: 3,
    entries_scanned: 2400,
    matches_seen: candidates.length,
    candidates_retained: candidates.length,
    elapsed_ms: 4200,
    result: { profile_id: profileId, location, candidates },
  };
}

let cleanupScanListener: ((snapshot: ObsCleanupScanSnapshot) => void) | null = null;

async function emitCleanupSnapshot(snapshot: ObsCleanupScanSnapshot) {
  await act(async () => {
    cleanupScanListener?.(snapshot);
    await Promise.resolve();
  });
}

function deferred<T>() {
  let resolve: ((value: T) => void) | undefined;
  const promise = new Promise<T>((complete) => { resolve = complete; });
  return { promise, resolve: (value: T) => resolve?.(value) };
}

function makePreflight(request: TaskRequest, id = "22222222-2222-4222-8222-222222222222", confirmationRequired = true): Preflight {
  const values = {
    task_slots: 4,
    filesystem_copy_workers: 4,
    filesystem_stats_workers: 4,
    hash_workers: 2,
    aws_s3_max_concurrent_requests: 8,
  };
  return {
    id,
    normalized_request: request,
    impact: { item_count: 1, byte_count: 2048, description: request.operation === "copy" ? "下载一个 OBS 对象" : "删除一个精确 OBS 对象" },
    concurrency: {
      policy_version: 2,
      cpu_threads: 8,
      mode: "auto",
      recommended: values,
      overrides: { filesystem_workers: null, aws_s3_max_concurrent_requests: null },
      resolved: values,
    },
    digest: `digest-${id}`,
    confirmation_required: confirmationRequired,
    expires_at: "2026-08-13T12:00:00Z",
  };
}

function renderPage() {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  return {
    ...render(<QueryClientProvider client={queryClient}><ToastProvider><BrowserPage /></ToastProvider></QueryClientProvider>),
    queryClient,
  };
}

async function openBucket() {
  await waitFor(() => expect(clientMock.browseObs).toHaveBeenCalledWith(profileId, "s3://example-bucket/", null, 500));
}

async function chooseObjectDownload(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByRole("button", { name: "更多操作：report.csv" }));
  const menu = await screen.findByRole("menu", { name: "report.csv 的 OBS 操作" });
  await user.click(within(menu).getByRole("menuitem", { name: "下载" }));
}

describe("BrowserPage", () => {
  beforeEach(() => {
    useShellStore.setState({ activePage: "browser", selectedTaskId: null, inspectorOpen: false });
    clientMock.getCapabilities.mockReset().mockResolvedValue({ platform: "windows", windowsV1: true, supportsLocal: true, supportsObs: true, supportsCleanup: true, supportsJsonExport: true, supportsCsvExport: true });
    clientMock.getSettings.mockReset().mockResolvedValue({
      obsutil_path: null,
      active_obs_profile_id: profileId,
      successful_task_retention_days: 30,
      failed_task_retention_days: 90,
      log_retention_days: 7,
      command_timeout_seconds: 3600,
      max_retries: 3,
    });
    clientMock.listProfiles.mockReset().mockResolvedValue([profile]);
    clientMock.listTasks.mockReset().mockResolvedValue([]);
    clientMock.browseLocal.mockReset();
    clientMock.browseObs.mockReset().mockImplementation(async (_profileId: string, location: string) => {
      if (location === "s3://example-bucket/") return result(location, [directoryEntry, objectEntry]);
      return result(location, []);
    });
    clientMock.scanObsSplit.mockReset();
    clientMock.getObsResourceProperties.mockReset().mockImplementation(async (_profileId: string, location: string) => ({
      profile_id: profileId,
      profile_name: profile.name,
      default_bucket: profile.default_bucket,
      name: location.endsWith("/") ? location.split("/").filter(Boolean).at(-1) ?? profile.default_bucket : location.split("/").at(-1) ?? location,
      location,
      kind: location.endsWith("/") ? "prefix" : "object",
    }));
    cleanupScanListener = null;
    clientMock.startObsCleanupScan.mockReset();
    clientMock.getObsCleanupScan.mockReset();
    clientMock.cancelObsCleanupScan.mockReset();
    clientMock.preflightObsCleanupScanTask.mockReset();
    clientMock.subscribeObsCleanupScan.mockReset().mockImplementation(async (_scanId: string, listener: (snapshot: ObsCleanupScanSnapshot) => void) => {
      cleanupScanListener = listener;
      return async () => {
        if (cleanupScanListener === listener) cleanupScanListener = null;
      };
    });
    clientMock.inspectUploadSources.mockReset();
    clientMock.resolveDownloadDrop.mockReset().mockResolvedValue(null);
    registerDrop.mockReset();
    clientMock.selectLocalPath.mockReset().mockResolvedValue("C:\\Downloads");
    clientMock.preflightTask.mockReset().mockImplementation(async (request: TaskRequest) => makePreflight(request));
    clientMock.confirmPreflight.mockReset().mockResolvedValue({
      token: "one-use-token",
      preflight_id: "22222222-2222-4222-8222-222222222222",
      digest: "digest",
      session_digest: "session",
      expires_at: "2026-08-13T12:00:00Z",
    });
    clientMock.createTask.mockReset().mockResolvedValue({ id: "33333333-3333-4333-8333-333333333333" });
  });

  const file = { root: "C:\\设计", path: "C:\\设计\\说明书", directory: false, name: "说明书" };
  const folder = { root: file.root, path: "C:\\设计\\版本.2", directory: true, name: "版本.2" };

  it("maps a dropped mixed batch to the current directory, preserving names and obtaining a single grant without a dialog", async () => {
    const stop = vi.fn();
    registerDrop.mockResolvedValue(stop);
    const paths = [file.path, folder.path];
    clientMock.inspectUploadSources.mockResolvedValue([file, folder]);
    const point = vi.fn(() => screen.getByLabelText("OBS 资源浏览器"));
    Object.defineProperty(document, "elementFromPoint", { configurable: true, value: point });
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    try {
      const user = userEvent.setup();
      const { unmount } = renderPage();
      await user.click(await screen.findByRole("button", { name: "目录 logs" }, { timeout: 3500 }));
      await screen.findByText("当前 OBS 目录为空");
      await waitFor(() => expect(registerDrop).toHaveBeenCalled());
      const send = registerDrop.mock.calls.at(-1)![0];
      const position = { x: 120, y: 245 };
      act(() => send({ payload: { type: "enter", paths, position } }));
      expect(screen.getByText("松开上传到当前目录")).toBeVisible();
      act(() => send({ payload: { type: "drop", paths, position } }));
      await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
      expect(clientMock.inspectUploadSources).toHaveBeenCalledWith(paths);
      expect(clientMock.preflightTask).toHaveBeenCalledWith(expect.objectContaining({
        source: null, destination: null, operation: "copy", options: { task_intent: "browser_upload" },
        batch_items: [
          expect.objectContaining({ recursive: false, destination: expect.objectContaining({ location: directoryEntry.location + file.name }) }),
          expect.objectContaining({ recursive: true, destination: expect.objectContaining({ location: directoryEntry.location + folder.name + "/" }) }),
        ],
      }));
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      expect(clientMock.confirmPreflight).toHaveBeenCalledOnce();
      const grant = await clientMock.confirmPreflight.mock.results[0]!.value;
      expect(clientMock.createTask).toHaveBeenCalledWith(grant.preflight_id, grant.token);
      expect(useShellStore.getState().inspectorOpen).toBe(true);
      unmount();
      expect(stop).toHaveBeenCalled();
    } finally {
      Reflect.deleteProperty(document, "elementFromPoint");
      Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
    }
  });

  it("rejects colliding uploads, escaped names and a different bucket", () => {
    expect(() => uploadRequest([file, file], profile, directoryEntry.location)).toThrow("同名目标");
    expect(() => uploadRequest([{ ...file, name: "..\\other" }], profile, directoryEntry.location)).toThrow("文件名无效");
    expect(() => uploadRequest([file], profile, "s3://outside/logs/")).toThrow("边界");
  });

  it("ignores a late upload picker result when the user changes directories", async () => {
    const picker = deferred<string>();
    clientMock.selectLocalPath.mockReturnValue(picker.promise);
    const user = userEvent.setup();
    renderPage();
    await screen.findByText("report.csv");
    await user.click(screen.getByRole("button", { name: "上传文件或文件夹" }));
    expect(clientMock.selectLocalPath).toHaveBeenCalledWith("source");
    await user.click(screen.getByRole("button", { name: "目录 logs" }));
    await screen.findByText("当前 OBS 目录为空");
    await act(async () => picker.resolve(file.path));
    expect(clientMock.inspectUploadSources).not.toHaveBeenCalled();
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
  });

  it("uses separate native file and folder pickers for Linux browser uploads", async () => {
    clientMock.getCapabilities.mockResolvedValue({
      platform: "linux",
      windowsV1: false,
      supportsLocal: true,
      supportsObs: true,
      supportsCleanup: true,
      supportsJsonExport: true,
      supportsCsvExport: true,
    });
    clientMock.inspectUploadSources.mockImplementation(async (paths: string[]) => paths.map(path => ({
      root: "/tmp/source",
      path,
      directory: path.endsWith("folder"),
      name: path.split("/").at(-1) ?? "",
    })));
    renderPage();

    await screen.findByText("report.csv");
    expect(screen.getByRole("button", { name: "选择文件上传" })).toBeVisible();
    expect(screen.getByRole("button", { name: "选择文件夹上传" })).toBeVisible();
    expect(screen.queryByRole("button", { name: "上传文件或文件夹" })).not.toBeInTheDocument();

    clientMock.selectLocalPath.mockResolvedValueOnce("/tmp/source/file.txt");
    await userEvent.click(screen.getByRole("button", { name: "选择文件上传" }));
    await waitFor(() => expect(clientMock.selectLocalPath).toHaveBeenLastCalledWith("file"));

    clientMock.selectLocalPath.mockResolvedValueOnce("/tmp/source/folder");
    await userEvent.click(screen.getByRole("button", { name: "选择文件夹上传" }));
    await waitFor(() => expect(clientMock.selectLocalPath).toHaveBeenLastCalledWith("directory"));
  });

  it("cancels a drag with Escape and keeps the folder name on a subsequent Explorer drop", async () => {
    clientMock.resolveDownloadDrop.mockResolvedValue("D:\\资料");
    renderPage();
    const button = await screen.findByRole("button", { name: "目录 logs" });
    const pointer = (kind: string, clientX: number) => fireEvent(button, new MouseEvent(kind, { bubbles: true, button: 0, clientX, clientY: 20 }));
    pointer("pointerdown", 32);
    pointer("pointermove", -5);
    expect(screen.getByText(/正在拖动 1 项/u)).toBeVisible();
    fireEvent.keyDown(window, { key: "Escape" });
    pointer("pointerup", -5);
    expect(clientMock.resolveDownloadDrop).not.toHaveBeenCalled();
    pointer("pointerdown", 32);
    pointer("pointermove", -5);
    pointer("pointerup", -5);
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    expect(clientMock.selectLocalPath).not.toHaveBeenCalled();
    expect(clientMock.preflightTask).toHaveBeenCalledWith(expect.objectContaining({
      recursive: true, options: { task_intent: "browser_download" },
      destination: { storage: "local", location: { root: "D:\\资料", path: "D:\\资料\\logs" } },
    }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("falls back to the folder picker over an unknown target and discards a cancelled choice", async () => {
    clientMock.selectLocalPath.mockResolvedValue(null);
    renderPage();
    const label = await screen.findByText("report.csv");
    for (const [type, clientX] of [["pointerdown", 25], ["pointermove", -10], ["pointerup", -10]] as const) {
      fireEvent(label, new MouseEvent(type, { bubbles: true, button: 0, clientX }));
    }
    await waitFor(() => expect(clientMock.selectLocalPath).toHaveBeenCalledWith("directory"));
    expect(clientMock.resolveDownloadDrop).toHaveBeenCalledOnce();
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
  });

  it("loads the active profile default bucket directly and never calls or renders local browsing", async () => {
    renderPage();

    expect(await screen.findByText("report.csv")).toBeVisible();
    expect(clientMock.browseObs).toHaveBeenCalledWith(profileId, "s3://example-bucket/", null, 500);
    expect(screen.getByLabelText("OBS 资源浏览器")).toBeVisible();
    expect(screen.queryByRole("heading", { name: "资源浏览器" })).not.toBeInTheDocument();
    expect(screen.queryByText("OBS 资源")).not.toBeInTheDocument();
    expect(screen.getByRole("navigation", { name: "OBS 路径" })).toBeVisible();
    expect(screen.getByRole("button", { name: "example-bucket" })).toHaveAttribute("aria-current", "page");
    expect(screen.getByLabelText("对象 report.csv").closest("tr")).not.toHaveAttribute("tabindex");
    expect(clientMock.browseLocal).not.toHaveBeenCalled();
    expect(screen.queryByLabelText("本地根目录")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("本地路径")).not.toBeInTheDocument();
    expect(screen.queryByText("浏览本地边界")).not.toBeInTheDocument();
  });

  it("searches every current-directory page by name and globally sorts deduplicated matches", async () => {
    const archiveObject: ObsEntry = { ...objectEntry, name: "Archive.csv", location: "s3://example-bucket/Archive.csv" };
    const archiveDirectory: ObsEntry = { ...directoryEntry, name: "archive-folder", location: "s3://example-bucket/archive-folder/" };
    const ignoredObject: ObsEntry = { ...objectEntry, name: "notes.txt", location: "s3://example-bucket/notes.txt" };
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string, marker: string | null) => {
      if (marker === null) return result(location, [objectEntry], "page-2");
      if (marker === "page-2") return result(location, [archiveObject, ignoredObject], "page-3");
      return result(location, [archiveDirectory, archiveObject]);
    });
    const user = userEvent.setup();
    renderPage();
    await openBucket();

    expect(await screen.findByRole("button", { name: "加载更多" })).toBeVisible();
    await user.type(screen.getByRole("searchbox", { name: "按名称搜索当前目录" }), "ARCHIVE");

    expect(await screen.findByText("正在搜索当前目录的全部资源")).toBeVisible();
    expect(await screen.findByText("archive-folder", {}, { timeout: 2_000 })).toBeVisible();
    expect(screen.getByText("Archive.csv")).toBeVisible();
    expect(screen.getAllByText("Archive.csv")).toHaveLength(1);
    expect(screen.queryByText("report.csv")).not.toBeInTheDocument();
    expect(screen.queryByText("notes.txt")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "加载更多" })).not.toBeInTheDocument();
    expect(screen.getByText("2 项结果")).toBeVisible();
    expect(clientMock.browseObs).toHaveBeenCalledWith(profileId, "s3://example-bucket/", "page-2", 1_000);
    expect(clientMock.browseObs).toHaveBeenCalledWith(profileId, "s3://example-bucket/", "page-3", 1_000);
    expect(clientMock.browseObs.mock.calls.filter((call) => call[1] === "s3://example-bucket/" && call[2] === null)).toHaveLength(1);
    expect(screen.getAllByRole("row").slice(1).map((row) => row.textContent)).toEqual([
      expect.stringContaining("archive-folder"),
      expect.stringContaining("Archive.csv"),
    ]);
  });

  it("clears hidden selection and restores the normal paged view when search is cleared", async () => {
    const laterObject: ObsEntry = { ...objectEntry, name: "late-report.csv", location: "s3://example-bucket/late-report.csv" };
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string, marker: string | null) => marker === null
      ? result(location, [directoryEntry, objectEntry], "page-2")
      : result(location, [laterObject]));
    const user = userEvent.setup();
    renderPage();
    await openBucket();

    const search = screen.getByRole("searchbox", { name: "按名称搜索当前目录" });
    await user.type(search, "late");
    await user.click(await screen.findByLabelText("选择对象 late-report.csv", {}, { timeout: 2_000 }));
    expect(screen.getByText("已选 1 项")).toBeVisible();

    await user.click(screen.getByRole("button", { name: "清除名称搜索" }));
    expect(search).toHaveValue("");
    expect(await screen.findByText("report.csv")).toBeVisible();
    expect(screen.queryByText("已选 1 项")).not.toBeInTheDocument();
    expect(screen.queryByText("late-report.csv")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "加载更多" })).toBeVisible();
  });

  it("shows an empty state only after all search pages have completed", async () => {
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string, marker: string | null) => marker === null
      ? result(location, [directoryEntry], "page-2")
      : result(location, [objectEntry]));
    const user = userEvent.setup();
    renderPage();
    await openBucket();

    await user.type(screen.getByRole("searchbox", { name: "按名称搜索当前目录" }), "missing");

    expect(await screen.findByText("未找到匹配资源", {}, { timeout: 2_000 })).toBeVisible();
    expect(clientMock.browseObs).toHaveBeenCalledWith(profileId, "s3://example-bucket/", "page-2", 1_000);
    expect(screen.getByText("0 项结果")).toBeVisible();
  });

  it("normalizes complete-search failures and retries without clearing the query", async () => {
    let rootCalls = 0;
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string, marker: string | null) => {
      if (marker === null) return result(location, [objectEntry], "page-2");
      rootCalls += 1;
      if (rootCalls === 1) throw { code: "FT_OBS_ACCESS_DENIED", message: "secret provider output" };
      return result(location, []);
    });
    const user = userEvent.setup();
    renderPage();
    await openBucket();

    const search = screen.getByRole("searchbox", { name: "按名称搜索当前目录" });
    await user.type(search, "report");
    const error = await screen.findByRole("alert", {}, { timeout: 2_000 });
    expect(error).toHaveTextContent("当前 OBS 凭据或桶权限不足");
    expect(error).not.toHaveTextContent("secret provider output");
    expect(search).toHaveValue("report");

    await user.click(within(error).getByRole("button", { name: "重试" }));
    expect(await screen.findByText("report.csv")).toBeVisible();
    expect(rootCalls).toBe(2);
  });

  it("clears an in-flight search on profile change and drops its stale result", async () => {
    const stalePage = deferred<ObsBrowseResult>();
    const staleObject: ObsEntry = { ...objectEntry, name: "stale-report.csv", location: "s3://example-bucket/stale-report.csv" };
    const nextProfile = {
      ...profile,
      id: "44444444-4444-4444-8444-444444444444",
      name: "归档 OBS",
      default_bucket: "archive-bucket",
    } satisfies ObsProfile;
    const nextObject: ObsEntry = { ...objectEntry, name: "current.txt", location: "s3://archive-bucket/current.txt" };
    clientMock.browseObs.mockImplementation(async (requestedProfileId: string, location: string, marker: string | null) => {
      if (requestedProfileId === nextProfile.id) {
        return { ...result(location, [nextObject]), profile_id: nextProfile.id };
      }
      if (marker === "page-2") return stalePage.promise;
      return result(location, [directoryEntry], "page-2");
    });
    const user = userEvent.setup();
    const { queryClient } = renderPage();
    await openBucket();

    const search = screen.getByRole("searchbox", { name: "按名称搜索当前目录" });
    await user.type(search, "stale");
    await waitFor(() => expect(clientMock.browseObs).toHaveBeenCalledWith(profileId, "s3://example-bucket/", "page-2", 1_000), { timeout: 2_000 });
    act(() => {
      queryClient.setQueryData(["obs-profiles"], [profile, nextProfile]);
      queryClient.setQueryData(["settings"], {
        obsutil_path: null,
        active_obs_profile_id: nextProfile.id,
        successful_task_retention_days: 30,
        failed_task_retention_days: 90,
        log_retention_days: 7,
        command_timeout_seconds: 3600,
        max_retries: 3,
      });
    });

    expect(await screen.findByText("current.txt")).toBeVisible();
    expect(search).toHaveValue("");
    stalePage.resolve(result("s3://example-bucket/", [staleObject]));
    await waitFor(() => expect(screen.queryByText("stale-report.csv")).not.toBeInTheDocument());
  });

  it("fails closed when an OBS search repeats an opaque pagination marker", async () => {
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string) => result(location, [objectEntry], "same-page"));
    const user = userEvent.setup();
    renderPage();
    await openBucket();

    await user.type(screen.getByRole("searchbox", { name: "按名称搜索当前目录" }), "report");

    expect(await screen.findByRole("alert", {}, { timeout: 2_000 })).toHaveTextContent("重复分页标记");
    expect(clientMock.browseObs.mock.calls.filter((call) => call[2] === "same-page")).toHaveLength(1);
  });

  it("waits for the new default root before browsing after the active profile changes", async () => {
    const user = userEvent.setup();
    const { queryClient } = renderPage();
    await openBucket();
    await user.click(screen.getByLabelText("目录 logs"));
    await user.keyboard("{Enter}");
    await waitFor(() => expect(clientMock.browseObs).toHaveBeenCalledWith(profileId, "s3://example-bucket/logs/", null, 500));

    const nextProfile = {
      ...profile,
      id: "44444444-4444-4444-8444-444444444444",
      name: "归档 OBS",
      default_bucket: "archive-bucket",
    } satisfies ObsProfile;
    clientMock.browseObs.mockClear();
    act(() => {
      queryClient.setQueryData(["obs-profiles"], [profile, nextProfile]);
      queryClient.setQueryData(["settings"], {
        obsutil_path: null,
        active_obs_profile_id: nextProfile.id,
        successful_task_retention_days: 30,
        failed_task_retention_days: 90,
        log_retention_days: 7,
        command_timeout_seconds: 3600,
        max_retries: 3,
      });
    });

    await waitFor(() => expect(clientMock.browseObs).toHaveBeenCalledWith(nextProfile.id, "s3://archive-bucket/", null, 500));
    expect(clientMock.browseObs).not.toHaveBeenCalledWith(nextProfile.id, "s3://example-bucket/logs/", null, 500);
  });

  it("enters directories with one pointer click or keyboard activation and stays inside the bucket", async () => {
    const user = userEvent.setup();
    renderPage();
    await openBucket();

    expect(await screen.findByText("report.csv")).toBeVisible();
    await user.click(screen.getByLabelText("目录 logs"));
    await waitFor(() => expect(clientMock.browseObs).toHaveBeenCalledWith(profileId, "s3://example-bucket/logs/", null, 500));
    expect(await screen.findByText("当前 OBS 目录为空")).toBeVisible();

    await user.click(screen.getByRole("button", { name: "返回" }));
    expect(await screen.findByText("report.csv")).toBeVisible();
    screen.getByLabelText("目录 logs").focus();
    await user.keyboard("{Enter}");
    expect(await screen.findByText("当前 OBS 目录为空")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "返回" }));
    expect(await screen.findByText("report.csv")).toBeVisible();
    expect(screen.getByRole("button", { name: "返回" })).toBeDisabled();
  });

  it("keeps the integrity scan entry disabled at the bucket root and enabled inside a subfolder", async () => {
    const user = userEvent.setup();
    renderPage();
    await openBucket();

    expect(await screen.findByText("report.csv")).toBeVisible();
    const rootButton = screen.getByRole("button", { name: "完整性扫描" });
    expect(rootButton).toBeDisabled();

    await user.click(screen.getByLabelText("目录 logs"));
    await waitFor(() => expect(clientMock.browseObs).toHaveBeenCalledWith(profileId, "s3://example-bucket/logs/", null, 500));
    expect(await screen.findByText("当前 OBS 目录为空")).toBeVisible();
    expect(screen.getByRole("button", { name: "完整性扫描" })).toBeEnabled();
  });

  it("scans a non-root prefix and creates one exact browser split Move batch", async () => {
    const splitScan: ObsSplitScanResult = {
      profile_id: profileId,
      location: directoryEntry.location,
      max_files: 2,
      folder_prefix: "logs",
      object_count: 2,
      folder_count: 1,
      generated_objects_skipped: 0,
      mappings: [
        { source: "s3://example-bucket/logs/a.txt", destination: "s3://example-bucket/logs/logs1/a.txt", group: 1, bytes: 12 },
        { source: "s3://example-bucket/logs/b.txt", destination: "s3://example-bucket/logs/logs1/b.txt", group: 1, bytes: 24 },
      ],
      truncated: false,
    };
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string) => location === "s3://example-bucket/" ? result(location, [directoryEntry]) : result(location, []));
    clientMock.scanObsSplit.mockResolvedValue(splitScan);
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    expect(screen.getByRole("button", { name: "拆分当前文件夹" })).toBeDisabled();
    await user.click(screen.getByLabelText("目录 logs"));
    await waitFor(() => expect(clientMock.browseObs).toHaveBeenCalledWith(profileId, directoryEntry.location, null, 500));
    await user.click(screen.getByRole("button", { name: "拆分当前文件夹" }));
    const dialog = (await screen.findByRole("heading", { name: "拆分当前文件夹" })).closest<HTMLElement>('[role="dialog"]');
    await user.click(within(dialog!).getByRole("button", { name: "预览分组" }));
    await waitFor(() => expect(clientMock.scanObsSplit).toHaveBeenCalledWith(profileId, directoryEntry.location, 100, "logs"));
    expect(within(dialog!).getByText(/s3:\/\/example-bucket\/logs\/logs1\/a\.txt/)).toBeVisible();
    await user.click(within(dialog!).getByRole("button", { name: "确认拆分" }));
    await waitFor(() => expect(clientMock.preflightTask).toHaveBeenCalledTimes(1));
    const request = clientMock.preflightTask.mock.calls[0]![0] as TaskRequest;
    expect(request).toMatchObject({ operation: "move", source: null, destination: null, options: { task_intent: "browser_split" } });
    expect(request.batch_items?.map((item) => item.options)).toEqual([{ known_total_bytes: 12, task_intent: "browser_split" }, { known_total_bytes: 24, task_intent: "browser_split" }]);
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
  });

  it("does not allow creating a split task from a truncated preview", async () => {
    const splitScan: ObsSplitScanResult = {
      profile_id: profileId,
      location: directoryEntry.location,
      max_files: 2,
      folder_prefix: "logs",
      object_count: 4097,
      folder_count: 2049,
      generated_objects_skipped: 0,
      mappings: [],
      truncated: true,
    };
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string) => location === "s3://example-bucket/" ? result(location, [directoryEntry]) : result(location, []));
    clientMock.scanObsSplit.mockResolvedValue(splitScan);
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await user.click(screen.getByLabelText("目录 logs"));
    await user.click(screen.getByRole("button", { name: "拆分当前文件夹" }));
    const dialog = (await screen.findByRole("heading", { name: "拆分当前文件夹" })).closest<HTMLElement>('[role="dialog"]');
    await user.click(within(dialog!).getByRole("button", { name: "预览分组" }));
    await waitFor(() => expect(within(dialog!).getByText(/本次拆分超过 4,096 项/)).toBeVisible());
    expect(within(dialog!).getByText("至少 4,097")).toBeVisible();
    expect(within(dialog!).getByText("至少 2,049")).toBeVisible();
    expect(within(dialog!).getByRole("button", { name: "确认拆分" })).toBeDisabled();
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
    expect(clientMock.createTask).not.toHaveBeenCalled();
  });

  it("keeps object-name clicks non-destructive and downloads only from the explicit action", async () => {
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await screen.findByText("report.csv");

    await user.click(screen.getByLabelText("对象 report.csv"));
    expect(clientMock.selectLocalPath).not.toHaveBeenCalled();
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
    await chooseObjectDownload(user);
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    const request = clientMock.preflightTask.mock.calls[0]?.[0] as TaskRequest;
    expect(request).toMatchObject({
      operation: "copy",
      recursive: false,
      dry_run: false,
      source: {
        storage: "obs",
        location: "s3://example-bucket/report.csv",
        scope: { profile_id: profileId, endpoint: profile.endpoint, boundary: "s3://example-bucket/" },
      },
      destination: { storage: "local", location: { root: "C:\\Downloads", path: "C:\\Downloads" } },
      options: { task_intent: "browser_download", known_total_bytes: 2048 },
    });

    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    await waitFor(() => expect(clientMock.confirmPreflight).toHaveBeenCalledWith("22222222-2222-4222-8222-222222222222"));
    expect(clientMock.createTask).toHaveBeenCalledWith("22222222-2222-4222-8222-222222222222", "one-use-token");
    expect(useShellStore.getState()).toMatchObject({ selectedTaskId: "33333333-3333-4333-8333-333333333333", inspectorOpen: true });
  });

  it("opens viewport-clamped context menus from right click and keeps prefixes read-only", async () => {
    renderPage();
    await openBucket();
    await screen.findByText("report.csv");

    const objectMore = screen.getByRole("button", { name: "更多操作：report.csv" });
    expect(objectMore).toBeVisible();
    const objectRow = screen.getByLabelText("对象 report.csv").closest("tr");
    expect(objectRow).not.toBeNull();
    fireEvent.contextMenu(objectRow!, { clientX: window.innerWidth + 500, clientY: window.innerHeight + 500 });

    const objectMenu = await screen.findByRole("menu", { name: "report.csv 的 OBS 操作" });
    expect(objectMenu).toHaveClass("z-50");
    expect(objectMenu).toHaveStyle({ left: `${window.innerWidth - 200}px`, top: `${window.innerHeight - 240}px` });
    expect(within(objectMenu).getAllByRole("menuitem").map((item) => item.textContent)).toEqual(["属性", "下载", "复制", "移动", "重命名", "删除"]);
    expect(within(objectMenu).getByRole("menuitem", { name: "复制" })).toBeEnabled();
    expect(within(objectMenu).getByRole("menuitem", { name: "移动" })).toBeEnabled();
    expect(objectMenu.previousElementSibling).toHaveClass("z-40");

    fireEvent.keyDown(objectMenu, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("menu")).not.toBeInTheDocument());

    const directoryRow = screen.getByLabelText("目录 logs").closest("tr");
    expect(directoryRow).not.toBeNull();
    fireEvent.contextMenu(directoryRow!, { clientX: 32, clientY: 32 });
    const directoryMenu = await screen.findByRole("menu", { name: "logs 的 OBS 操作" });
    expect(within(directoryMenu).getAllByRole("menuitem").map((item) => item.textContent)).toEqual(["属性"]);
    expect(within(directoryMenu).queryByRole("menuitem", { name: /复制|移动|重命名|删除/u })).not.toBeInTheDocument();
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
  });

  it("supports Shift+F10 and Menu, then restores focus after Escape", async () => {
    renderPage();
    await openBucket();
    const trigger = await screen.findByRole("button", { name: "更多操作：report.csv" });
    trigger.focus();

    fireEvent.keyDown(trigger, { key: "F10", shiftKey: true });
    const firstMenu = await screen.findByRole("menu", { name: "report.csv 的 OBS 操作" });
    await waitFor(() => expect(within(firstMenu).getByRole("menuitem", { name: "属性" })).toHaveFocus());
    fireEvent.keyDown(firstMenu, { key: "Escape" });
    await waitFor(() => expect(trigger).toHaveFocus());

    fireEvent.keyDown(trigger, { key: "ContextMenu" });
    const secondMenu = await screen.findByRole("menu", { name: "report.csv 的 OBS 操作" });
    await waitFor(() => expect(within(secondMenu).getByRole("menuitem", { name: "属性" })).toHaveFocus());
    fireEvent.keyDown(secondMenu, { key: "Escape" });
    await waitFor(() => expect(trigger).toHaveFocus());
  });

  it("shows typed properties above the table and restores the invoking More button", async () => {
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    const trigger = await screen.findByRole("button", { name: "更多操作：logs" });

    await user.click(trigger);
    await user.click(await screen.findByRole("menuitem", { name: "属性" }));
    const dialog = (await screen.findByRole("heading", { name: "OBS 资源属性" })).closest<HTMLElement>('[role="dialog"]');
    expect(dialog).not.toBeNull();
    expect(dialog).toHaveClass("z-[60]");
    expect(document.querySelector<HTMLElement>(".fixed.inset-0.z-50")).not.toBeNull();
    expect(clientMock.getObsResourceProperties).toHaveBeenCalledWith(profileId, "s3://example-bucket/logs/");
    expect(within(dialog!).getByText("合成目录前缀")).toBeVisible();
    expect(within(dialog!).getByText("目录未执行聚合扫描")).toBeVisible();

    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("heading", { name: "OBS 资源属性" })).not.toBeInTheDocument());
    await waitFor(() => expect(trigger).toHaveFocus());
  });

  it("allows exact-object copy and move while keeping same-parent rename available", async () => {
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await screen.findByText("report.csv");
    const expectedScope = { profile_id: profileId, endpoint: profile.endpoint, boundary: "s3://example-bucket/" };

    await user.click(screen.getByRole("button", { name: "更多操作：report.csv" }));
    const menu = await screen.findByRole("menu", { name: "report.csv 的 OBS 操作" });
    expect(within(menu).getByRole("menuitem", { name: "复制" })).toBeEnabled();
    expect(within(menu).getByRole("menuitem", { name: "移动" })).toBeEnabled();
    await user.click(within(menu).getByRole("menuitem", { name: "重命名" }));
    await user.clear(screen.getByLabelText("新名称"));
    await user.type(screen.getByLabelText("新名称"), "renamed.csv");
    await user.click(screen.getByRole("button", { name: "确认重命名" }));
    await waitFor(() => expect(clientMock.preflightTask).toHaveBeenCalledTimes(1));
    expect(clientMock.preflightTask.mock.calls[0]?.[0]).toMatchObject({
      operation: "rename",
      source: { storage: "obs", location: objectEntry.location, scope: expectedScope },
      destination: { storage: "obs", location: "s3://example-bucket/renamed.csv", scope: expectedScope },
      recursive: false,
      options: { known_total_bytes: 2048 },
    });
  });

  it("blocks illegal rename names before preflight", async () => {
    const user = userEvent.setup();
    renderPage();
    await openBucket();

    await user.click(await screen.findByRole("button", { name: "更多操作：report.csv" }));
    await user.click(await screen.findByRole("menuitem", { name: "重命名" }));
    await user.clear(screen.getByLabelText("新名称"));
    await user.type(screen.getByLabelText("新名称"), "../escape.csv");

    expect(screen.getByRole("alert")).toHaveTextContent("对象名称不能包含斜杠、点段或控制字符");
    expect(screen.getByRole("button", { name: "确认重命名" })).toBeDisabled();
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
  });

  it("requires the exact object name and one explicit confirmation before delete creation", async () => {
    const user = userEvent.setup();
    renderPage();
    await openBucket();

    const trigger = await screen.findByRole("button", { name: "更多操作：report.csv" });
    await user.click(trigger);
    await user.click(await screen.findByRole("menuitem", { name: "删除" }));
    const confirmName = screen.getByLabelText("输入对象名称确认删除");
    expect(screen.getByRole("button", { name: "确认删除" })).toBeDisabled();
    await user.type(confirmName, "wrong.csv");
    expect(screen.getByRole("alert")).toHaveTextContent("请输入对象名称“report.csv”以确认删除");
    expect(clientMock.preflightTask).not.toHaveBeenCalled();

    await user.clear(confirmName);
    await user.type(confirmName, "report.csv");
    await user.click(screen.getByRole("button", { name: "确认删除" }));
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    expect(clientMock.preflightTask.mock.calls[0]?.[0]).toMatchObject({
      operation: "delete",
      source: {
        storage: "obs",
        location: objectEntry.location,
        scope: { profile_id: profileId, endpoint: profile.endpoint, boundary: "s3://example-bucket/" },
      },
      destination: null,
      recursive: false,
      dry_run: false,
      options: { known_total_bytes: 2048 },
    });
    await waitFor(() => expect(clientMock.confirmPreflight).toHaveBeenCalledTimes(1));
    expect(clientMock.createTask).toHaveBeenCalledWith("22222222-2222-4222-8222-222222222222", "one-use-token");
    await waitFor(() => expect(screen.queryByRole("heading", { name: "删除文件" })).not.toBeInTheDocument());
    await waitFor(() => expect(trigger).toHaveFocus());
  });

  it("drops stale object-action preflight after the current location changes", async () => {
    const miscDirectory: ObsEntry = { ...directoryEntry, name: "misc", location: "s3://example-bucket/misc/" };
    const nestedObject: ObsEntry = { ...objectEntry, location: "s3://example-bucket/misc/report.csv" };
    const stalePreflight = deferred<Preflight>();
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string) => location === "s3://example-bucket/" ? result(location, [miscDirectory]) : result(location, [nestedObject]));
    clientMock.preflightTask.mockImplementation(() => stalePreflight.promise);
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await user.click(await screen.findByLabelText("目录 misc"));
    await screen.findByText("report.csv");
    const rootBreadcrumb = screen.getByTitle("example-bucket");

    await user.click(screen.getByRole("button", { name: "更多操作：report.csv" }));
    await user.click(await screen.findByRole("menuitem", { name: "重命名" }));
    await user.clear(screen.getByLabelText("新名称"));
    await user.type(screen.getByLabelText("新名称"), "renamed.csv");
    await user.click(screen.getByRole("button", { name: "确认重命名" }));
    fireEvent.click(rootBreadcrumb);
    await waitFor(() => expect(clientMock.browseObs).toHaveBeenLastCalledWith(profileId, "s3://example-bucket/", null, 500));

    stalePreflight.resolve(makePreflight(clientMock.preflightTask.mock.calls[0]?.[0] as TaskRequest));
    await waitFor(() => expect(screen.queryByRole("heading", { name: "重命名文件" })).not.toBeInTheDocument());
    expect(clientMock.confirmPreflight).not.toHaveBeenCalled();
    expect(clientMock.createTask).not.toHaveBeenCalled();
  });

  it("does not create an object task when the active configuration changes during confirmation", async () => {
    const confirmGrant = deferred<{ token: string; preflight_id: string; digest: string; session_digest: string; expires_at: string }>();
    clientMock.confirmPreflight.mockImplementation(() => confirmGrant.promise);
    const user = userEvent.setup();
    const { queryClient } = renderPage();
    await openBucket();

    await user.click(await screen.findByRole("button", { name: "更多操作：report.csv" }));
    await user.click(await screen.findByRole("menuitem", { name: "删除" }));
    await user.type(screen.getByLabelText("输入对象名称确认删除"), "report.csv");
    await user.click(screen.getByRole("button", { name: "确认删除" }));
    await waitFor(() => expect(clientMock.confirmPreflight).toHaveBeenCalledOnce());

    const nextProfile = { ...profile, id: "44444444-4444-4444-8444-444444444444", name: "归档 OBS", default_bucket: "archive-bucket" } satisfies ObsProfile;
    act(() => {
      queryClient.setQueryData(["obs-profiles"], [profile, nextProfile]);
      queryClient.setQueryData(["settings"], {
        obsutil_path: null,
        active_obs_profile_id: nextProfile.id,
        successful_task_retention_days: 30,
        failed_task_retention_days: 90,
        log_retention_days: 7,
        command_timeout_seconds: 3600,
        max_retries: 3,
      });
    });
    await waitFor(() => expect(clientMock.browseObs).toHaveBeenCalledWith(nextProfile.id, "s3://archive-bucket/", null, 500));
    confirmGrant.resolve({ token: "stale-token", preflight_id: "22222222-2222-4222-8222-222222222222", digest: "digest", session_digest: "session", expires_at: "2026-08-13T12:00:00Z" });

    await waitFor(() => expect(screen.queryByRole("heading", { name: "删除文件" })).not.toBeInTheDocument());
    expect(clientMock.createTask).not.toHaveBeenCalled();
  });

  it("renders and opens a directory name containing spaces without truncating its location", async () => {
    const spacedDirectory: ObsEntry = { ...directoryEntry, name: "01 文件夹", location: "s3://example-bucket/01 文件夹/" };
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string) => {
      if (location === "s3://example-bucket/") return result(location, [spacedDirectory]);
      return result(location, []);
    });
    const user = userEvent.setup();
    renderPage();
    await openBucket();

    expect(await screen.findByText("01 文件夹")).toBeVisible();
    await user.click(screen.getByLabelText("目录 01 文件夹"));
    await waitFor(() => expect(clientMock.browseObs).toHaveBeenCalledWith(profileId, "s3://example-bucket/01 文件夹/", null, 500));
  });

  it("guides an empty active profile to settings without auto-selecting another profile", async () => {
    clientMock.getSettings.mockResolvedValueOnce({
      obsutil_path: null,
      active_obs_profile_id: null,
      successful_task_retention_days: 30,
      failed_task_retention_days: 90,
      log_retention_days: 7,
      command_timeout_seconds: 3600,
      max_retries: 3,
    });
    const user = userEvent.setup();
    renderPage();

    expect(await screen.findByText("尚未选择 OBS 配置")).toBeVisible();
    expect(clientMock.browseObs).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "前往设置" }));
    expect(useShellStore.getState().activePage).toBe("settings");
  });

  it("blocks browsing when the saved active profile no longer exists", async () => {
    clientMock.getSettings.mockResolvedValueOnce({
      obsutil_path: null,
      active_obs_profile_id: "99999999-9999-4999-8999-999999999999",
      successful_task_retention_days: 30,
      failed_task_retention_days: 90,
      log_retention_days: 7,
      command_timeout_seconds: 3600,
      max_retries: 3,
    });
    renderPage();

    expect(await screen.findByText("活动 OBS 配置已失效")).toBeVisible();
    expect(clientMock.browseObs).not.toHaveBeenCalled();
  });

  it("does not browse all buckets when the active profile has no default bucket", async () => {
    const user = userEvent.setup();
    clientMock.listProfiles.mockResolvedValueOnce([{ ...profile, default_bucket: null }]);
    renderPage();

    expect(await screen.findByText("活动配置未设置默认桶")).toBeVisible();
    expect(screen.getByRole("button", { name: "刷新" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "刷新" }));
    expect(clientMock.browseObs).not.toHaveBeenCalled();
  });

  it("blocks browsing and routes to settings when the active default bucket is invalid", async () => {
    const user = userEvent.setup();
    clientMock.listProfiles.mockResolvedValueOnce([{ ...profile, default_bucket: "Invalid_Bucket" }]);
    renderPage();

    expect(await screen.findByText("活动配置默认桶无效")).toBeVisible();
    expect(clientMock.browseObs).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "检查设置" }));
    expect(useShellStore.getState().activePage).toBe("settings");
  });

  it("shows a sanitized browse error and retries the same OBS location", async () => {
    clientMock.browseObs.mockRejectedValueOnce({ code: "FT_UNKNOWN", message: "403 AccessDenied" }).mockResolvedValueOnce(result("s3://example-bucket/", [directoryEntry, objectEntry]));
    const user = userEvent.setup();
    renderPage();

    expect(await screen.findByRole("alert")).toHaveTextContent("默认桶的权限不足");
    await user.click(screen.getByRole("button", { name: "重试" }));
    expect(await screen.findByText("report.csv")).toBeVisible();
    expect(clientMock.browseObs).toHaveBeenCalledTimes(2);
    expect(clientMock.browseObs).toHaveBeenLastCalledWith(profileId, "s3://example-bucket/", null, 500);
  });

  it("drops stale load-more results after an A-to-B-to-A navigation cycle", async () => {
    const stalePage = deferred<ObsBrowseResult>();
    const staleObject: ObsEntry = { ...objectEntry, name: "stale.csv", location: "s3://example-bucket/stale.csv" };
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string, marker: string | null) => {
      if (location === "s3://example-bucket/" && marker === null) return result(location, [directoryEntry], "page-2");
      if (location === "s3://example-bucket/" && marker === "page-2") return stalePage.promise;
      return result(location, []);
    });
    const user = userEvent.setup();
    renderPage();
    await openBucket();

    await user.click(await screen.findByRole("button", { name: "加载更多" }));
    await user.click(screen.getByLabelText("目录 logs"));
    expect(await screen.findByText("当前 OBS 目录为空")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "example-bucket" }));
    expect(await screen.findByText("logs")).toBeVisible();

    stalePage.resolve(result("s3://example-bucket/", [staleObject]));
    await waitFor(() => expect(screen.queryByText("stale.csv")).not.toBeInTheDocument());
  });

  it("drops stale download preflight but keeps a background cleanup result until returning to its source", async () => {
    const stalePreflight = deferred<Preflight>();
    const miscDirectory: ObsEntry = { ...directoryEntry, name: "misc", location: "s3://example-bucket/misc/" };
    const cleanupCandidate: CleanupCandidate = { name: ".DS_Store", location: "s3://example-bucket/misc/.DS_Store", kind: "object", bytes: 64, cleanup_candidate: true };
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string) => {
      if (location === "s3://example-bucket/") return result(location, [miscDirectory, objectEntry]);
      return result(location, [cleanupCandidate]);
    });
    clientMock.preflightTask.mockImplementation(() => stalePreflight.promise);
    clientMock.startObsCleanupScan.mockResolvedValue(runningCleanupSnapshot(miscDirectory.location));
    const user = userEvent.setup();
    renderPage();
    await openBucket();

    await chooseObjectDownload(user);
    await waitFor(() => expect(clientMock.preflightTask).toHaveBeenCalledTimes(1));
    fireEvent.click(screen.getByLabelText("目录 misc"));
    await waitFor(() => expect(clientMock.browseObs).toHaveBeenCalledWith(profileId, "s3://example-bucket/misc/", null, 500));
    fireEvent.click(screen.getByRole("button", { name: "example-bucket", hidden: true }));
    expect(await screen.findByText("report.csv")).toBeVisible();
    stalePreflight.resolve(makePreflight(clientMock.preflightTask.mock.calls[0]?.[0] as TaskRequest));
    await waitFor(() => expect(screen.queryByRole("heading", { name: "确认创建下载任务" })).not.toBeInTheDocument());

    await user.click(await screen.findByLabelText("目录 misc"));
    await user.click(screen.getByRole("button", { name: "清理杂项" }));
    await waitFor(() => expect(clientMock.subscribeObsCleanupScan).toHaveBeenCalledWith(cleanupScanId, expect.any(Function)));
    await user.click(screen.getByRole("button", { name: "example-bucket" }));
    await emitCleanupSnapshot(succeededCleanupSnapshot(miscDirectory.location, [cleanupCandidate]));

    expect(screen.queryByRole("heading", { name: "确认清理杂项" })).not.toBeInTheDocument();
    expect(screen.getByRole("region", { name: "后台清理扫描" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "返回查看结果" }));
    expect(await screen.findByRole("region", { name: "清理杂项扫描状态" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "审核候选" }));
    expect(await screen.findByRole("heading", { name: "确认清理杂项" })).toBeVisible();
  });

  it("revalidates the download epoch after confirmation before creating a task", async () => {
    const confirmation = deferred<{ token: string; preflight_id: string; digest: string; session_digest: string; expires_at: string }>();
    clientMock.confirmPreflight.mockImplementation(() => confirmation.promise);
    const user = userEvent.setup();
    renderPage();
    await openBucket();

    await chooseObjectDownload(user);
    await waitFor(() => expect(clientMock.confirmPreflight).toHaveBeenCalledTimes(1));

    fireEvent.click(screen.getByLabelText("目录 logs"));
    await screen.findByText("当前 OBS 目录为空");
    fireEvent.click(screen.getByRole("button", { name: "example-bucket", hidden: true }));
    expect(await screen.findByText("report.csv")).toBeVisible();
    await act(async () => {
      confirmation.resolve({
        token: "stale-token",
        preflight_id: "22222222-2222-4222-8222-222222222222",
        digest: "digest",
        session_digest: "session",
        expires_at: "2026-08-13T12:00:00Z",
      });
      await new Promise((resolve) => setTimeout(resolve, 0));
    });

    expect(clientMock.createTask).not.toHaveBeenCalled();
    expect(useShellStore.getState().selectedTaskId).toBeNull();
  });

  it("revalidates the cleanup epoch after confirmation before creating delete tasks", async () => {
    const miscDirectory: ObsEntry = { ...directoryEntry, name: "misc", location: "s3://example-bucket/misc/" };
    const cleanupCandidate: CleanupCandidate = { name: ".DS_Store", location: "s3://example-bucket/misc/.DS_Store", kind: "object", bytes: 64, cleanup_candidate: true };
    const confirmation = deferred<{ token: string; preflight_id: string; digest: string; session_digest: string; expires_at: string }>();
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string) => {
      if (location === "s3://example-bucket/") return result(location, [miscDirectory]);
      return result(location, [cleanupCandidate]);
    });
    clientMock.startObsCleanupScan.mockResolvedValue(runningCleanupSnapshot(miscDirectory.location));
    clientMock.confirmPreflight.mockImplementation(() => confirmation.promise);
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await user.click(await screen.findByLabelText("目录 misc"));
    await user.click(screen.getByRole("button", { name: "清理杂项" }));
    await waitFor(() => expect(cleanupScanListener).not.toBeNull());
    await emitCleanupSnapshot(succeededCleanupSnapshot(miscDirectory.location, [cleanupCandidate]));
    await user.click(await screen.findByRole("button", { name: "审核候选" }));
    await user.click(await screen.findByRole("button", { name: "确认删除 1 个对象" }));
    await waitFor(() => expect(clientMock.confirmPreflight).toHaveBeenCalledTimes(1));

    fireEvent.click(screen.getByRole("button", { name: "example-bucket", hidden: true }));
    await user.click(await screen.findByLabelText("目录 misc"));
    expect(await screen.findByText(".DS_Store")).toBeVisible();
    await act(async () => {
      confirmation.resolve({
        token: "stale-token",
        preflight_id: "22222222-2222-4222-8222-222222222222",
        digest: "digest",
        session_digest: "session",
        expires_at: "2026-08-13T12:00:00Z",
      });
      await new Promise((resolve) => setTimeout(resolve, 0));
    });

    expect(clientMock.createTask).not.toHaveBeenCalled();
    expect(useShellStore.getState().selectedTaskId).toBeNull();
  });

  it("ignores folder selection resolved after changing the OBS location", async () => {
    const folderSelection = deferred<string>();
    clientMock.selectLocalPath.mockReturnValue(folderSelection.promise);
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await chooseObjectDownload(user);
    await waitFor(() => expect(clientMock.selectLocalPath).toHaveBeenCalled());

    fireEvent.click(screen.getByLabelText("目录 logs"));
    await screen.findByText("当前 OBS 目录为空");
    await act(async () => folderSelection.resolve("D:\\target"));
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
    expect(clientMock.createTask).not.toHaveBeenCalled();
  });

  it("keeps cleanup disabled at bucket root", async () => {
    renderPage();
    await openBucket();

    expect(screen.getByRole("button", { name: "清理杂项" })).toBeDisabled();
    expect(clientMock.startObsCleanupScan).not.toHaveBeenCalled();
  });

  it("shows indeterminate progress, ignores stale revisions, and cancels without opening review", async () => {
    const miscDirectory: ObsEntry = { ...directoryEntry, name: "misc", location: "s3://example-bucket/misc/" };
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string) => {
      if (location === "s3://example-bucket/") return result(location, [miscDirectory]);
      return result(location, []);
    });
    clientMock.startObsCleanupScan.mockResolvedValue(runningCleanupSnapshot(miscDirectory.location));
    clientMock.cancelObsCleanupScan.mockResolvedValue(runningCleanupSnapshot(miscDirectory.location, 4, { status: "cancelling", pages_scanned: 3, entries_scanned: 3000, matches_seen: 7, candidates_retained: 5 }));
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await user.click(await screen.findByLabelText("目录 misc"));
    await user.click(screen.getByRole("button", { name: "清理杂项" }));

    const progress = await screen.findByRole("progressbar", { name: "清理杂项扫描进度" });
    expect(progress).not.toHaveAttribute("aria-valuenow");
    expect(progress).toHaveAttribute("aria-valuetext", expect.stringContaining("已扫描 1 页"));
    await emitCleanupSnapshot(runningCleanupSnapshot(miscDirectory.location, 3, { pages_scanned: 3, entries_scanned: 3000, matches_seen: 7, candidates_retained: 5 }));
    await emitCleanupSnapshot(runningCleanupSnapshot(miscDirectory.location, 2, { pages_scanned: 2, entries_scanned: 2000, matches_seen: 4, candidates_retained: 3 }));
    expect(screen.getByText("3,000")).toBeVisible();
    expect(screen.queryByText("2,000")).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "取消扫描" }));
    await waitFor(() => expect(clientMock.cancelObsCleanupScan).toHaveBeenCalledWith(cleanupScanId));
    expect(screen.getAllByText("正在取消").length).toBeGreaterThan(0);
    await emitCleanupSnapshot(runningCleanupSnapshot(miscDirectory.location, 5, { status: "cancelled", pages_scanned: 3, entries_scanned: 3000, matches_seen: 7, candidates_retained: 5 }));
    expect(await screen.findByText("扫描已停止，未删除任何文件。")).toBeVisible();
    expect(screen.queryByRole("heading", { name: "确认清理杂项" })).not.toBeInTheDocument();
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
  });

  it("shows terminal scan errors without enabling candidate review", async () => {
    const miscDirectory: ObsEntry = { ...directoryEntry, name: "misc", location: "s3://example-bucket/misc/" };
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string) => {
      if (location === "s3://example-bucket/") return result(location, [miscDirectory]);
      return result(location, []);
    });
    clientMock.startObsCleanupScan.mockResolvedValue(runningCleanupSnapshot(miscDirectory.location));
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await user.click(await screen.findByLabelText("目录 misc"));
    await user.click(screen.getByRole("button", { name: "清理杂项" }));
    await waitFor(() => expect(cleanupScanListener).not.toBeNull());
    await emitCleanupSnapshot(runningCleanupSnapshot(miscDirectory.location, 2, {
      status: "failed",
      error: { code: "FT_OBS_SERVICE_ERROR", message: "OBS 分页扫描失败" },
    }));

    expect(await screen.findByText("OBS 分页扫描失败")).toBeVisible();
    expect(screen.queryByRole("button", { name: "审核候选" })).not.toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: "确认清理杂项" })).not.toBeInTheDocument();
  });

  it("enables batch OBS copy and move and waits for explicit preflight", async () => {
    const archiveEntry: ObsEntry = { ...directoryEntry, name: "archive", location: "s3://example-bucket/archive/" };
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string) => {
      if (location === "s3://example-bucket/") return result(location, [directoryEntry, archiveEntry]);
      return result(location, []);
    });
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await user.click(screen.getByLabelText("选择目录 logs"));
    await user.click(screen.getByLabelText("选择目录 archive"));
    expect(screen.getByRole("button", { name: "批量复制" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "批量移动" })).toBeEnabled();
    expect(screen.getByText("复制和移动仅在活动配置的默认桶边界内执行。")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "批量复制" }));
    expect(await screen.findByRole("heading", { name: "批量复制 2 项" })).toBeVisible();
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
  });

  it("moves a selected OBS prefix under the destination without flattening its directory", async () => {
    const user = userEvent.setup();
    renderPage();
    await openBucket();

    await user.click(screen.getByLabelText("选择目录 logs"));
    await user.click(screen.getByRole("button", { name: "批量移动" }));
    const dialog = (await screen.findByRole("heading", { name: "批量移动 1 项" })).closest<HTMLElement>('[role="dialog"]');
    const destination = within(dialog!).getByLabelText("目标前缀");
    await user.clear(destination);
    await user.type(destination, "s3://example-bucket/archive/");
    await user.click(within(dialog!).getByRole("button", { name: "确认移动" }));
    await waitFor(() => expect(clientMock.preflightTask).toHaveBeenCalledTimes(1));

    const request = clientMock.preflightTask.mock.calls[0]![0] as TaskRequest;
    expect(request).toMatchObject({ operation: "move", source: null, destination: null, recursive: false });
    expect(request.batch_items).toHaveLength(1);
    expect(request.batch_items?.[0]).toMatchObject({
      source: { storage: "obs", location: "s3://example-bucket/logs/" },
      destination: { storage: "obs", location: "s3://example-bucket/archive/logs/" },
      recursive: true,
    });
  });

  it("builds recursive delete requests for a selected OBS prefix", async () => {
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await user.click(screen.getByLabelText("选择目录 logs"));
    await user.click(screen.getByRole("button", { name: "批量删除" }));
    const dialog = (await screen.findByRole("heading", { name: "批量删除 1 项" })).closest<HTMLElement>('[role="dialog"]');
    expect(dialog).toHaveAccessibleDescription("文件夹中的内容也会被删除，可能无法恢复。");
    expect(within(dialog!).queryByText("批量操作只接受同类对象或同类前缀，所有项目都必须位于活动配置的默认桶边界内。")).not.toBeInTheDocument();
    expect(within(dialog!).queryByText("删除对象不可恢复；删除前缀会递归删除该前缀下的对象。任务成功状态才证明实际删除完成。")).not.toBeInTheDocument();
    await user.type(within(dialog!).getByLabelText("输入“确认删除”继续"), "确认删除");
    await user.click(within(dialog!).getByRole("button", { name: "确认删除" }));
    await waitFor(() => expect(clientMock.preflightTask).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    const request = clientMock.preflightTask.mock.calls[0]![0] as TaskRequest;
    expect(request).toMatchObject({ operation: "delete", recursive: false, source: null, destination: null });
    expect(request.batch_items?.[0]).toMatchObject({ recursive: true, destination: null });
  });

  it("builds recursive download requests for a selected OBS prefix", async () => {
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await user.click(screen.getByLabelText("选择目录 logs"));
    await user.click(screen.getByRole("button", { name: "批量下载" }));
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    const request = clientMock.preflightTask.mock.calls[0]![0] as TaskRequest;
    expect(request).toMatchObject({ operation: "copy", recursive: true, options: { task_intent: "browser_download" },
      destination: { storage: "local", location: { path: "C:\\Downloads\\logs" } } });
  });

  it("uses native absolute paths and separators for Linux OBS downloads", async () => {
    clientMock.getCapabilities.mockResolvedValue({ platform: "linux", windowsV1: false, supportsLocal: true, supportsObs: true, supportsCleanup: true, supportsJsonExport: true, supportsCsvExport: true });
    clientMock.selectLocalPath.mockResolvedValue("/tmp/Downloads");
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await user.click(screen.getByLabelText("选择目录 logs"));
    await user.click(screen.getByRole("button", { name: "批量下载" }));
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    const request = clientMock.preflightTask.mock.calls[0]![0] as TaskRequest;
    expect(request).toMatchObject({ operation: "copy", recursive: true, options: { task_intent: "browser_download" },
      destination: { storage: "local", location: { root: "/tmp/Downloads", path: "/tmp/Downloads/logs" } } });
  });

  it("restores focus to the batch action trigger after cancelling the dialog", async () => {
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await user.click(screen.getByLabelText("选择目录 logs"));
    const trigger = screen.getByRole("button", { name: "批量删除" });
    await user.click(trigger);
    const dialog = (await screen.findByRole("heading", { name: "批量删除 1 项" })).closest<HTMLElement>('[role="dialog"]');
    await user.click(within(dialog!).getByRole("button", { name: "取消" }));
    await waitFor(() => expect(trigger).toHaveFocus());
  });

  it("creates recursive cleanup tasks only for reviewed Windows prefixes", async () => {
    const miscDirectory: ObsEntry = { ...directoryEntry, name: "misc", location: "s3://example-bucket/misc/" };
    const recycle: CleanupCandidate = { name: "$RECYCLE.BIN", location: "s3://example-bucket/misc/$RECYCLE.BIN/", kind: "directory", bytes: null, cleanup_candidate: true };
    const desktop: CleanupCandidate = { name: "desktop.ini", location: "s3://example-bucket/misc/desktop.ini", kind: "object", bytes: 12, cleanup_candidate: true };
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string) => {
      if (location === "s3://example-bucket/") return result(location, [miscDirectory]);
      return result(location, [recycle, desktop]);
    });
    clientMock.startObsCleanupScan.mockResolvedValue(runningCleanupSnapshot(miscDirectory.location));
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await user.click(screen.getByLabelText("目录 misc"));
    await waitFor(() => expect(clientMock.browseObs).toHaveBeenCalledWith(profileId, miscDirectory.location, null, 500));
    await user.click(screen.getByRole("button", { name: "清理杂项" }));
    await waitFor(() => expect(clientMock.subscribeObsCleanupScan).toHaveBeenCalledWith(cleanupScanId, expect.any(Function)));
    await emitCleanupSnapshot(succeededCleanupSnapshot(miscDirectory.location, [recycle, desktop]));
    await user.click(screen.getByRole("button", { name: "审核候选" }));
    const dialog = (await screen.findByRole("heading", { name: "确认清理杂项" })).closest<HTMLElement>('[role="dialog"]');
    expect(within(dialog!).getByRole("button", { name: "确认删除 2 项" })).toBeVisible();
    await user.click(within(dialog!).getByRole("button", { name: "确认删除 2 项" }));
    await waitFor(() => expect(clientMock.preflightTask).toHaveBeenCalledTimes(1));
    const request = clientMock.preflightTask.mock.calls[0]![0] as TaskRequest;
    expect(request).toMatchObject({ operation: "delete", source: null, destination: null, recursive: false, options: { task_intent: "browser_cleanup" } });
    expect(request.batch_items?.map((item) => item.recursive)).toEqual([true, false]);
    expect(request.batch_items?.map((item) => item.options)).toEqual([{}, { known_total_bytes: 12 }]);
    expect(request.batch_items?.map((item) => item.source.storage === "obs" ? item.source.location : null)).toEqual([
      recycle.location,
      desktop.location,
    ]);
  });

  it("copies the current and selected OBS paths without exposing any profile credentials", async () => {
    const writeText = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);
    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await user.click(screen.getByLabelText("选择目录 logs"));
    await user.click(screen.getByLabelText("选择对象 report.csv"));
    expect(screen.getByRole("button", { name: "批量复制" })).toBeDisabled();
    expect(screen.getByText("批量删除或下载需要只选择对象或只选择前缀，不能混选。")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "复制所选路径" }));
    expect(writeText).toHaveBeenCalledWith("s3://example-bucket/logs/\r\ns3://example-bucket/report.csv");
    await user.click(screen.getByRole("button", { name: "复制路径" }));
    expect(writeText).toHaveBeenCalledWith("s3://example-bucket/");
  });

  it("scans first, displays exact candidates, then creates one confirmed batch delete task", async () => {
    const miscDirectory: ObsEntry = { ...directoryEntry, name: "misc", location: "s3://example-bucket/misc/" };
    const firstCandidate: CleanupCandidate = { name: ".DS_Store", location: "s3://example-bucket/misc/.DS_Store", kind: "object", bytes: 64, cleanup_candidate: true };
    const secondCandidate: CleanupCandidate = { name: "draft.tmp", location: "s3://example-bucket/misc/draft.tmp", kind: "object", bytes: 128, cleanup_candidate: true };
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string) => {
      if (location === "s3://example-bucket/") return result(location, [miscDirectory]);
      return result(location, [firstCandidate, secondCandidate]);
    });
    clientMock.startObsCleanupScan.mockResolvedValue(runningCleanupSnapshot(miscDirectory.location));
    clientMock.preflightTask.mockImplementation(async (request: TaskRequest) => {
      const suffix = request.source?.storage === "obs" && request.source.location.endsWith("draft.tmp") ? "44444444-4444-4444-8444-444444444444" : "22222222-2222-4222-8222-222222222222";
      return makePreflight(request, suffix, true);
    });
    clientMock.confirmPreflight.mockImplementation(async (preflightId: string) => ({ token: `token-${preflightId}`, preflight_id: preflightId, digest: "digest", session_digest: "session", expires_at: "2026-08-13T12:00:00Z" }));
    clientMock.createTask.mockImplementation(async (preflightId: string) => ({ id: preflightId === "22222222-2222-4222-8222-222222222222" ? "55555555-5555-4555-8555-555555555555" : "66666666-6666-4666-8666-666666666666" }));

    const user = userEvent.setup();
    const { queryClient } = renderPage();
    await openBucket();
    await user.click(await screen.findByLabelText("目录 misc"));
    await waitFor(() => expect(clientMock.browseObs).toHaveBeenCalledWith(profileId, "s3://example-bucket/misc/", null, 500));
    await user.click(screen.getByRole("button", { name: "清理杂项" }));
    await waitFor(() => expect(clientMock.subscribeObsCleanupScan).toHaveBeenCalledWith(cleanupScanId, expect.any(Function)));
    await emitCleanupSnapshot(succeededCleanupSnapshot(miscDirectory.location, [firstCandidate, secondCandidate]));
    await user.click(screen.getByRole("button", { name: "审核候选" }));

    const dialog = (await screen.findByRole("heading", { name: "确认清理杂项" })).closest<HTMLElement>('[role="dialog"]');
    expect(dialog).not.toBeNull();
    expect(within(dialog!).getByText("s3://example-bucket/misc/.DS_Store")).toBeVisible();
    expect(within(dialog!).getByText("s3://example-bucket/misc/draft.tmp")).toBeVisible();
    expect(clientMock.preflightTask).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: "确认删除 2 个对象" }));
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    const requests = clientMock.preflightTask.mock.calls.map((call) => call[0] as TaskRequest);
    expect(requests).toHaveLength(1);
    expect(requests[0]).toMatchObject({ operation: "delete", source: null, destination: null, recursive: false, dry_run: false, options: { task_intent: "browser_cleanup" } });
    expect(requests[0]?.batch_items?.map((item) => item.options)).toEqual([
      { known_total_bytes: 64 },
      { known_total_bytes: 128 },
    ]);
    expect(requests[0]?.batch_items?.map((item) => item.source.storage === "obs" ? item.source.location : null)).toEqual([
      "s3://example-bucket/misc/.DS_Store",
      "s3://example-bucket/misc/draft.tmp",
    ]);
    expect(clientMock.confirmPreflight).toHaveBeenCalledTimes(1);
    expect(useShellStore.getState().selectedTaskId).toBe("55555555-5555-4555-8555-555555555555");
    const callsBeforeCompletion = clientMock.browseObs.mock.calls.length;
    const completedTasks = clientMock.preflightTask.mock.calls.map((call) => {
      const request = call[0] as TaskRequest;
      return {
        schema_version: 1,
        id: "55555555-5555-4555-8555-555555555555",
        operation: "delete",
        status: "succeeded",
        created_at: "2026-08-13T08:00:00Z",
        started_at: "2026-08-13T08:00:01Z",
        finished_at: "2026-08-13T08:00:02Z",
        request,
        concurrency: makePreflight(request).concurrency,
        statistics: { ...emptyStatistics, deleted: 1, processed: 1 },
        result: null,
        error: null,
        obsutil_version: "5.5.12",
        next_event_sequence: 10,
        next_record_sequence: 1,
      } satisfies TaskSummary;
    });
    queryClient.setQueryData(taskQueryKeys.list(500), completedTasks);
    await waitFor(() => expect(clientMock.browseObs.mock.calls.length).toBeGreaterThan(callsBeforeCompletion));
  });

  it("routes cleanup confirmations beyond the inline batch cap through the scan manifest preflight", async () => {
    const miscDirectory: ObsEntry = { ...directoryEntry, name: "misc", location: "s3://example-bucket/misc/" };
    const manyCandidates: CleanupCandidate[] = Array.from({ length: 4097 }, (_, index) => ({
      name: `.DS_Store-${index}`,
      location: `s3://example-bucket/misc/folder-${Math.floor(index / 100)}/.DS_Store-${index}`,
      kind: "object" as const,
      bytes: 64,
      cleanup_candidate: true as const,
    }));
    clientMock.browseObs.mockImplementation(async (_profileId: string, location: string) => {
      if (location === "s3://example-bucket/") return result(location, [miscDirectory]);
      return result(location, []);
    });
    clientMock.startObsCleanupScan.mockResolvedValue(runningCleanupSnapshot(miscDirectory.location));
    const manifestRequest: TaskRequest = {
      schema_version: 1,
      operation: "delete",
      source: null,
      destination: null,
      recursive: false,
      dry_run: false,
      options: { task_intent: "browser_cleanup" },
      conflict_rule: { equal_content: "skip", different_content: "overwrite" },
      batch_manifest_id: "88888888-8888-4888-8888-888888888888",
    };
    clientMock.preflightObsCleanupScanTask.mockResolvedValue(makePreflight(manifestRequest, "33333333-3333-4333-8333-333333333333", true));
    clientMock.confirmPreflight.mockImplementation(async (preflightId: string) => ({ token: `token-${preflightId}`, preflight_id: preflightId, digest: "digest", session_digest: "session", expires_at: "2026-08-13T12:00:00Z" }));
    clientMock.createTask.mockResolvedValue({
      id: "99999999-9999-4999-8999-999999999999",
      schema_version: 1,
      operation: "delete",
      status: "queued",
      created_at: "2026-08-13T08:00:00Z",
      started_at: null,
      finished_at: null,
      request: manifestRequest,
      concurrency: makePreflight(manifestRequest).concurrency,
      statistics: emptyStatistics,
      result: null,
      error: null,
      obsutil_version: "5.5.12",
      next_event_sequence: 1,
      next_record_sequence: 1,
    } satisfies TaskSummary);

    const user = userEvent.setup();
    renderPage();
    await openBucket();
    await user.click(await screen.findByLabelText("目录 misc"));
    await waitFor(() => expect(clientMock.browseObs).toHaveBeenCalledWith(profileId, "s3://example-bucket/misc/", null, 500));
    await user.click(screen.getByRole("button", { name: "清理杂项" }));
    await waitFor(() => expect(clientMock.subscribeObsCleanupScan).toHaveBeenCalledWith(cleanupScanId, expect.any(Function)));
    await emitCleanupSnapshot(succeededCleanupSnapshot(miscDirectory.location, manyCandidates));
    await user.click(screen.getByRole("button", { name: "审核候选" }));

    const dialog = (await screen.findByRole("heading", { name: "确认清理杂项" })).closest<HTMLElement>('[role="dialog"]');
    expect(dialog).not.toBeNull();
    expect(within(dialog!).getByRole("button", { name: "确认删除 4097 个对象" })).toBeVisible();

    await user.click(within(dialog!).getByRole("button", { name: "确认删除 4097 个对象" }));
    await waitFor(() => expect(clientMock.preflightObsCleanupScanTask).toHaveBeenCalledTimes(1));
    expect(clientMock.preflightObsCleanupScanTask).toHaveBeenCalledWith(cleanupScanId);
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledWith("33333333-3333-4333-8333-333333333333", "token-33333333-3333-4333-8333-333333333333"));
    expect(useShellStore.getState().selectedTaskId).toBe("99999999-9999-4999-8999-999999999999");
  });
});
