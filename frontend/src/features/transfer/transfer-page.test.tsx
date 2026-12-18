import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

const { clientMock } = vi.hoisted(() => ({
  clientMock: {
    listTasks: vi.fn().mockResolvedValue([]),
    getSettings: vi.fn(),
    getCapabilities: vi.fn(),
    listProfiles: vi.fn(),
    selectLocalPath: vi.fn(),
    preflightTask: vi.fn(),
    confirmPreflight: vi.fn(),
    createTask: vi.fn(),
  },
}));

vi.mock("@/lib/tauri-client", () => ({
  defaultConcurrencyOverrides: { filesystem_workers: null, aws_s3_max_concurrent_requests: null },
  fileToolsClient: clientMock,
}));

vi.mock("@tauri-apps/api/path", () => ({ desktopDir: vi.fn().mockResolvedValue("C:\\Users\\tester\\Desktop") }));

import { initialTransferDraft, useDraftStore } from "@/app/draft-store";
import { ToastProvider } from "@/components/ui/toast";
import { type ConcurrencyOverrides, type Preflight, type TaskRequest } from "@/lib/domain";
import { TransferPage } from "@/features/transfer/transfer-page";

const profileId = "11111111-1111-4111-8111-111111111111";
const preflightId = "22222222-2222-4222-8222-222222222222";

function makePreflight(request: TaskRequest, overrides: ConcurrencyOverrides = { filesystem_workers: null, aws_s3_max_concurrent_requests: null }): Preflight {
  const concurrencyValues = {
    task_slots: 4,
    filesystem_copy_workers: 4,
    filesystem_stats_workers: 4,
    hash_workers: 2,
    aws_s3_max_concurrent_requests: 8,
  };
  return {
    id: preflightId,
    normalized_request: request,
    impact: {
      item_count: 8,
      byte_count: 4096,
      description: request.operation === "sync"
        ? "同步；AWS CLI 按对象 key、大小和最后修改时间比较，目标不存在、大小不同或来源较新时传输，其余项跳过"
        : "复制；相同内容跳过，不同内容覆盖",
    },
    concurrency: { policy_version: 2, cpu_threads: 8, mode: overrides.filesystem_workers === null && overrides.aws_s3_max_concurrent_requests === null ? "auto" : "manual", recommended: concurrencyValues, overrides, resolved: { ...concurrencyValues, filesystem_copy_workers: overrides.filesystem_workers ?? concurrencyValues.filesystem_copy_workers, aws_s3_max_concurrent_requests: overrides.aws_s3_max_concurrent_requests ?? concurrencyValues.aws_s3_max_concurrent_requests } },
    digest: "digest",
    confirmation_required: true,
    expires_at: "2026-08-12T08:00:00Z",
  };
}

function renderPage() {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  return {
    ...render(<QueryClientProvider client={queryClient}><ToastProvider><TransferPage /></ToastProvider></QueryClientProvider>),
    queryClient,
  };
}

function deferred<T>() {
  let resolve: ((value: T) => void) | undefined;
  const promise = new Promise<T>((complete) => { resolve = complete; });
  return { promise, resolve: (value: T) => resolve?.(value) };
}

describe("TransferPage", () => {
  beforeEach(() => {
    useDraftStore.setState({ transfer: initialTransferDraft });
    clientMock.getCapabilities.mockReset().mockResolvedValue({ platform: "windows", windowsV1: true, supportsLocal: true, supportsObs: true, supportsCleanup: true, supportsJsonExport: true, supportsCsvExport: true });
    clientMock.getSettings.mockReset().mockResolvedValue({ aws_cli_source: "managed_installer", aws_cli_path: null, active_obs_profile_id: profileId, successful_task_retention_days: 30, failed_task_retention_days: 90, log_retention_days: 7, command_timeout_seconds: 3600, max_retries: 3 });
    clientMock.listProfiles.mockReset().mockResolvedValue([{ id: profileId, name: "生产 OBS", kind: { kind: "environment" }, endpoint: null, default_bucket: "example-bucket", default_args: [], created_at: "2026-08-12T00:00:00Z" }]);
    clientMock.selectLocalPath.mockReset().mockResolvedValue("C:\\Selected");
    clientMock.preflightTask.mockReset().mockImplementation(async (request: TaskRequest, overrides?: ConcurrencyOverrides) => makePreflight(request, overrides));
    clientMock.confirmPreflight.mockReset().mockResolvedValue({ token: "one-use-token", preflight_id: preflightId, digest: "digest", session_digest: "session", expires_at: "2026-08-12T08:01:00Z" });
    clientMock.createTask.mockReset().mockResolvedValue({ id: "33333333-3333-4333-8333-333333333333" });
  });

  it("omits the marked helper copy while preserving the main controls", () => {
    renderPage();

    expect(screen.getByLabelText("传输中心")).toBeVisible();
    expect(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u })).toBeVisible();
    expect(screen.queryByLabelText("来源 OBS 配置")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("目标 OBS 配置")).not.toBeInTheDocument();
    expect(screen.queryByText("来源")).not.toBeInTheDocument();
    expect(screen.queryByText("目标")).not.toBeInTheDocument();
    expect(screen.queryByText("配置本地复制、OBS 传输、同步或统计任务。")).not.toBeInTheDocument();
    expect(screen.queryByText("本地目录或 OBS 路径")).not.toBeInTheDocument();
    expect(screen.queryByText("OBS 路径使用已保存配置；Rust 预检负责规范化和边界验证。")).not.toBeInTheDocument();
    expect(screen.queryByText("显示当前草稿偏好；运行时以设置页保存策略为准。")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("路线摘要")).not.toBeInTheDocument();
  });

  it("keeps local-to-local preflight independent from OBS settings", async () => {
    const user = userEvent.setup();
    useDraftStore.setState({ transfer: { ...initialTransferDraft, source: "C:\\Data\\Source", destination: "D:\\Archive" } });
    renderPage();

    expect(clientMock.getSettings).not.toHaveBeenCalled();
    expect(clientMock.listProfiles).not.toHaveBeenCalled();
    expect(screen.getByLabelText("路线")).toHaveValue("local-local");
    expect(screen.getByRole("button", { name: "浏览来源本地路径" })).toHaveTextContent("浏览");
    expect(screen.getByRole("button", { name: "浏览目标本地路径" })).toHaveTextContent("浏览");
    expect(screen.getAllByRole("button", { name: /浏览.*本地路径/u })).toHaveLength(2);
    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));

    await waitFor(() => expect(clientMock.preflightTask).toHaveBeenCalledTimes(1));
    const request = clientMock.preflightTask.mock.calls[0]?.[0] as TaskRequest;
    expect(request.source?.storage).toBe("local");
    expect(request.destination?.storage).toBe("local");
  });

  it("scopes Unix source and target paths to their own parent directories", async () => {
    const user = userEvent.setup();
    clientMock.getCapabilities.mockResolvedValue({ platform: "macos" });
    useDraftStore.setState({ transfer: { ...initialTransferDraft, source: "/Users/tester/Source/", destination: "/Volumes/Work/Archive" } });
    renderPage();

    expect(await screen.findByRole("button", { name: "浏览来源文件夹" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "开始复制" }));
    await waitFor(() => expect(clientMock.preflightTask).toHaveBeenCalledTimes(1));
    expect(clientMock.preflightTask.mock.calls[0]?.[0]).toMatchObject({
      source: { location: { root: "/Users/tester", path: "/Users/tester/Source/" } },
      destination: { location: { root: "/Volumes/Work", path: "/Volumes/Work/Archive" } },
    });
  });

  it("chooses a source file or directory and a destination directory through single browse buttons", async () => {
    const user = userEvent.setup();
    useDraftStore.setState({ transfer: { ...initialTransferDraft, source: "D:\\test", destination: "D:\\test\\2" } });
    clientMock.selectLocalPath
      .mockResolvedValueOnce("D:\\test\\a.txt")
      .mockResolvedValueOnce("D:\\test\\2");
    renderPage();

    await user.click(screen.getByRole("button", { name: "浏览来源本地路径" }));
    await user.click(screen.getByRole("button", { name: "浏览目标本地路径" }));
    expect(screen.getByLabelText("来源路径")).toHaveValue("D:\\test\\a.txt");
    expect(screen.getByLabelText("目标路径")).toHaveValue("D:\\test\\2");
    expect(clientMock.selectLocalPath).toHaveBeenNthCalledWith(1, "source");
    expect(clientMock.selectLocalPath).toHaveBeenNthCalledWith(2, "directory");

    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));
    await waitFor(() => expect(clientMock.preflightTask).toHaveBeenCalledTimes(1));
    expect(clientMock.preflightTask.mock.calls[0]?.[0]).toMatchObject({
      source: { storage: "local", location: { root: "D:\\test", path: "D:\\test\\a.txt" } },
      destination: { storage: "local", location: { root: "D:\\test", path: "D:\\test\\2" } },
    });
  });

  it("keeps local path inputs unchanged when native selection is cancelled", async () => {
    const user = userEvent.setup();
    useDraftStore.setState({ transfer: { ...initialTransferDraft, source: "C:\\Data\\Source", destination: "D:\\Archive" } });
    clientMock.selectLocalPath.mockResolvedValue(null);
    renderPage();

    await user.click(screen.getByRole("button", { name: "浏览来源本地路径" }));
    await user.click(screen.getByRole("button", { name: "浏览目标本地路径" }));

    expect(clientMock.selectLocalPath).toHaveBeenNthCalledWith(1, "source");
    expect(clientMock.selectLocalPath).toHaveBeenNthCalledWith(2, "directory");
    expect(screen.getByLabelText("来源路径")).toHaveValue("C:\\Data\\Source");
    expect(screen.getByLabelText("目标路径")).toHaveValue("D:\\Archive");
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
  });

  it("keeps local-only creation independent from cached OBS changes", async () => {
    const user = userEvent.setup();
    const { queryClient } = renderPage();
    expect(await screen.findByText("默认桶：example-bucket")).toBeVisible();
    await user.selectOptions(screen.getByLabelText("路线"), "local-local");
    await user.clear(screen.getByLabelText("目标路径"));
    await user.type(screen.getByLabelText("目标路径"), "D:\\Archive");
    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();

    act(() => {
      queryClient.setQueryData(["obs-profiles"], [{ id: "44444444-4444-4444-8444-444444444444", name: "归档 OBS", kind: { kind: "environment" }, endpoint: null, default_bucket: "archive-bucket", default_args: [], created_at: "2026-08-12T00:00:00Z" }]);
      queryClient.setQueryData(["settings"], { aws_cli_source: "managed_installer", aws_cli_path: null, active_obs_profile_id: "44444444-4444-4444-8444-444444444444", successful_task_retention_days: 30, failed_task_retention_days: 90, log_retention_days: 7, command_timeout_seconds: 3600, max_retries: 3 });
    });

    expect(clientMock.createTask).toHaveBeenCalledTimes(1);
  });

  it("builds typed local and OBS locations before the confirmation-token flow", async () => {
    const user = userEvent.setup();
    renderPage();

    await waitFor(() => expect(clientMock.getSettings).toHaveBeenCalled());
    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));

    await waitFor(() => expect(clientMock.preflightTask).toHaveBeenCalledTimes(1));
    const request = clientMock.preflightTask.mock.calls[0]?.[0] as TaskRequest;
    const overrides = clientMock.preflightTask.mock.calls[0]?.[1] as ConcurrencyOverrides;
    expect(request).toMatchObject({
      schema_version: 1,
      operation: "copy",
      source: { storage: "local", location: { root: "C:\\Users\\tester", path: "C:\\Users\\tester\\Desktop" } },
      destination: { storage: "obs", location: "s3://example-bucket/", scope: { profile_id: profileId, endpoint: null, boundary: "s3://example-bucket/" } },
      conflict_rule: { equal_content: "skip", different_content: "overwrite" },
      options: {},
    });
    expect(overrides).toEqual({ filesystem_workers: null, aws_s3_max_concurrent_requests: null });

    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();

    await waitFor(() => expect(clientMock.confirmPreflight).toHaveBeenCalledWith(preflightId));
    expect(clientMock.createTask).toHaveBeenCalledWith(preflightId, "one-use-token");
  });

  it.each([0, 5])("passes the selected directory upload retry limit %i to preflight", async (retries) => {
    const user = userEvent.setup();
    useDraftStore.setState({transfer:{...initialTransferDraft,source:"D:/input",destination:"s3://example-bucket/archive/",recursive:true}});
    renderPage();
    await user.click(screen.getByRole("button", {name:"高级选项"}));
    const input = screen.getByLabelText("最大重试次数");
    await user.clear(input);
    await user.type(input,String(retries));
    await user.click(screen.getByRole("button",{name:/^开始(复制|统计|同步)$/u}));
    await waitFor(() => expect(clientMock.preflightTask).toHaveBeenCalled());
    expect(clientMock.preflightTask.mock.calls[0]?.[0].options.max_retries).toBe(retries);
  });

  it("starts immediately without exposing passing checks or workspace details", async () => {
    const user = userEvent.setup();
    clientMock.preflightTask.mockImplementation(async (request: TaskRequest, overrides?: ConcurrencyOverrides) => ({
      ...makePreflight(request, overrides),
      impact: { item_count: 100_000, byte_count: null, description: "预检扫描达到有界上限" },
      capacity: {
        schema_version: 1,
        engine: "aws_cli" as const,
        basis: "large_scale_minimum" as const,
        item_count: 100_000,
        large_mode: true,
        estimated_peak_memory_bytes: 96 * 1024 * 1024,
        required_bytes: 10 * 1024 * 1024 * 1024,
        runtime_hard_reserve_bytes: 512 * 1024 * 1024,
        available_bytes: 20 * 1024 * 1024 * 1024,
        sufficient: true,
        task_data_root: "\\\\?\\D:\\Filetools\\transfer-data",
        breakdown: {
          manifest_bytes: 20 * 1024 * 1024,
          checkpoint_bytes: 4 * 1024 * 1024,
          sqlite_wal_bytes: 16 * 1024 * 1024,
          failure_detail_bytes: 8 * 1024 * 1024,
          obs_runtime_bytes: 32 * 1024 * 1024,
          safety_margin_bytes: 9_920 * 1024 * 1024,
        },
      },
      checks: [
        { key: "task_data_root", label: "任务数据目录", status: "pass" as const, detail: "D:\\Filetools\\transfer-data" },
        { key: "capacity", label: "磁盘容量", status: "pass" as const, detail: "可用空间满足预留" },
        { key: "aws_cli", label: "AWS CLI", status: "pass" as const, detail: "版本与配置已重新校验" },
      ],
    }));
    renderPage();

    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.queryByText(/任务数据目录|transfer-data/u)).not.toBeInTheDocument();
  });

  it("shows a blocking problem inline and does not authorize a failed check", async () => {
    clientMock.preflightTask.mockImplementation(async (request: TaskRequest) => ({ ...makePreflight(request),
      checks: [{ key: "capacity", status: "fail", detail: "disk full", label: "磁盘容量" }],
    }));
    renderPage();
    await screen.findByText("默认桶：example-bucket");
    await userEvent.click(screen.getByRole("button", { name: "开始复制" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("可用空间不足");
    expect(clientMock.confirmPreflight).not.toHaveBeenCalled();
    expect(clientMock.createTask).not.toHaveBeenCalled();
  });

  it("exposes only the operation route matrix and normalizes endpoint controls", async () => {
    const user = userEvent.setup();
    renderPage();

    await waitFor(() => expect(clientMock.getSettings).toHaveBeenCalled());
    const copyRoute = screen.getByLabelText("路线");
    expect(within(copyRoute).getAllByRole("option").map((option) => option.textContent)).toEqual(["本地 → 本地", "本地 → OBS", "OBS → OBS"]);
    expect(within(copyRoute).queryByRole("option", { name: "OBS → 本地" })).not.toBeInTheDocument();
    expect(within(copyRoute).getByRole("option", { name: "OBS → OBS" })).toBeInTheDocument();
    expect(screen.queryByText(/OBS → OBS 传输待 AWS CLI 兼容性验收完成后开放/u)).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "浏览来源本地路径" })).toHaveTextContent("浏览");
    expect(screen.queryByRole("button", { name: "浏览目标本地路径" })).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "同步" }));
    const syncRoute = screen.getByLabelText("路线");
    expect(within(syncRoute).getAllByRole("option").map((option) => option.textContent)).toEqual(["本地 → OBS", "OBS → OBS"]);
    expect(within(syncRoute).queryByRole("option", { name: "本地 → 本地" })).not.toBeInTheDocument();
    expect(within(syncRoute).getByRole("option", { name: "OBS → OBS" })).toBeInTheDocument();
    expect(screen.getByLabelText("目标路径")).toHaveValue("s3://example-bucket/");
    expect(screen.getByRole("button", { name: "浏览来源本地路径" })).toHaveTextContent("浏览");

    await user.click(screen.getByRole("button", { name: "统计" }));
    expect(screen.queryByLabelText("目标路径")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("路线摘要")).not.toBeInTheDocument();
    expect(screen.queryByText("只读取并汇总来源，不创建目标写入。")).not.toBeInTheDocument();
    const statisticsSource = screen.getByLabelText("来源类型");
    expect(within(statisticsSource).getAllByRole("option").map((option) => option.textContent)).toEqual(["本地来源", "OBS 来源"]);
    await user.selectOptions(statisticsSource, "statistics-obs");
    expect(screen.getByLabelText("来源路径")).toHaveValue("s3://example-bucket/");
    expect(screen.queryByRole("button", { name: "浏览来源本地路径" })).not.toBeInTheDocument();
  });

  it("shows native AWS CLI size and mtime comparison rules for Sync", async () => {
    const user = userEvent.setup();
    renderPage();

    await waitFor(() => expect(clientMock.getSettings).toHaveBeenCalled());
    await user.click(screen.getByRole("button", { name: "同步" }));
    await user.click(screen.getByRole("button", { name: "高级选项" }));
    expect(screen.getByText("AWS CLI 按对象 key、大小和最后修改时间比较，目标不存在、大小不同或来源较新时传输，其余项跳过")).toBeVisible();
    expect(screen.queryByText("相同内容", { exact: true })).not.toBeInTheDocument();
    expect(screen.queryByText("不同内容", { exact: true })).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));

    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("preserves an older OBS-to-OBS draft inside the active default bucket", async () => {
    useDraftStore.setState({
      transfer: {
        ...initialTransferDraft,
        source: "s3://example-bucket/incoming/",
        destination: "s3://example-bucket/archive/",
      },
    });
    renderPage();

    await waitFor(() => expect(clientMock.getSettings).toHaveBeenCalled());
    expect(screen.getByLabelText("路线")).toHaveValue("obs-obs");
    await waitFor(() => expect(screen.getByLabelText("来源路径")).toHaveValue("s3://example-bucket/incoming/"));
    expect(screen.getByLabelText("目标路径")).toHaveValue("s3://example-bucket/archive/");
    expect(screen.getByRole("option", { name: "OBS → OBS" })).toBeInTheDocument();
    expect(screen.queryByRole("option", { name: "OBS → 本地" })).not.toBeInTheDocument();
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
  });

  it("rebases OBS endpoints and ignores stale preflight after an async default-bucket update", async () => {
    const user = userEvent.setup();
    const stalePreflight = deferred<Preflight>();
    clientMock.preflightTask
      .mockImplementationOnce(async () => stalePreflight.promise)
      .mockImplementation(async (request: TaskRequest, overrides?: ConcurrencyOverrides) => makePreflight(request, overrides));
    const { queryClient } = renderPage();

    expect(await screen.findByText("默认桶：example-bucket")).toBeVisible();
    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));
    await waitFor(() => expect(clientMock.preflightTask).toHaveBeenCalledTimes(1));
    const staleRequest = clientMock.preflightTask.mock.calls[0]?.[0] as TaskRequest;

    act(() => {
      queryClient.setQueryData(["obs-profiles"], [{
        id: profileId,
        name: "生产 OBS",
        kind: { kind: "environment" },
        endpoint: null,
        default_bucket: "archive-bucket",
        default_args: [],
        created_at: "2026-08-12T00:00:00Z",
      }]);
    });

    expect(screen.getByLabelText("来源路径")).toHaveValue("C:\\Users\\tester\\Desktop");
    await waitFor(() => expect(screen.getByLabelText("目标路径")).toHaveValue("s3://archive-bucket/"));
    stalePreflight.resolve(makePreflight(staleRequest));
    await waitFor(() => expect(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u })).toBeEnabled());
    expect(clientMock.createTask).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));
    await waitFor(() => expect(clientMock.preflightTask).toHaveBeenCalledTimes(2));
    expect(clientMock.preflightTask.mock.calls[1]?.[0]).toMatchObject({
      source: { storage: "local" },
      destination: { storage: "obs", location: "s3://archive-bucket/", scope: { profile_id: profileId, boundary: "s3://archive-bucket/" } },
    });
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("closes confirmation and skips task creation when the active OBS context disappears", async () => {
    const user = userEvent.setup();
    const confirmGrant = deferred<{ token: string; preflight_id: string; digest: string; session_digest: string; expires_at: string }>();
    clientMock.confirmPreflight.mockImplementation(() => confirmGrant.promise);
    const { queryClient } = renderPage();

    expect(await screen.findByText("默认桶：example-bucket")).toBeVisible();
    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));
    await waitFor(() => expect(clientMock.confirmPreflight).toHaveBeenCalledOnce());

    act(() => {
      queryClient.setQueryData(["settings"], {
        aws_cli_source: "managed_installer",
        aws_cli_path: null,
        active_obs_profile_id: null,
        successful_task_retention_days: 30,
        failed_task_retention_days: 90,
        log_retention_days: 7,
        command_timeout_seconds: 3600,
        max_retries: 3,
      });
    });
    await waitFor(() => expect(screen.queryByRole("heading", { name: "确认创建任务" })).not.toBeInTheDocument());

    confirmGrant.resolve({ token: "stale-token", preflight_id: preflightId, digest: "digest", session_digest: "session", expires_at: "2026-08-12T08:01:00Z" });
    await waitFor(() => expect(clientMock.confirmPreflight).toHaveBeenCalledTimes(1));
    expect(clientMock.createTask).not.toHaveBeenCalled();
  });

  it("blocks OBS preflight for a missing active profile, default bucket, or cross-bucket path", async () => {
    const user = userEvent.setup();
    clientMock.getSettings.mockResolvedValueOnce({ aws_cli_source: "managed_installer", aws_cli_path: null, active_obs_profile_id: null, successful_task_retention_days: 30, failed_task_retention_days: 90, log_retention_days: 7, command_timeout_seconds: 3600, max_retries: 3 });
    const missingProfileRender = renderPage();
    expect(await screen.findByRole("alert")).toHaveTextContent("尚未选择活动 OBS 配置");
    expect(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u })).toBeDisabled();
    missingProfileRender.unmount();

    clientMock.getSettings.mockResolvedValueOnce({ aws_cli_source: "managed_installer", aws_cli_path: null, active_obs_profile_id: "99999999-9999-4999-8999-999999999999", successful_task_retention_days: 30, failed_task_retention_days: 90, log_retention_days: 7, command_timeout_seconds: 3600, max_retries: 3 });
    const invalidProfileRender = renderPage();
    expect(await screen.findByRole("alert")).toHaveTextContent("活动 OBS 配置已失效");
    expect(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u })).toBeDisabled();
    invalidProfileRender.unmount();

    clientMock.listProfiles.mockResolvedValueOnce([{ id: profileId, name: "生产 OBS", kind: { kind: "environment" }, endpoint: null, default_bucket: null, default_args: [], created_at: "2026-08-12T00:00:00Z" }]);
    const firstRender = renderPage();

    await waitFor(() => expect(clientMock.getSettings).toHaveBeenCalled());
    expect(await screen.findByText(/未设置默认桶/u)).toBeVisible();
    expect(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u })).toBeDisabled();
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
    firstRender.unmount();

    useDraftStore.setState({ transfer: { ...initialTransferDraft, destination: "s3://other-bucket/archive/" } });
    renderPage();
    expect(await screen.findByText("默认桶：example-bucket")).toBeVisible();
    const destinationInput = screen.getByLabelText("目标路径");
    await user.clear(destinationInput);
    await user.type(destinationInput, "D:\\Archive");
    expect(destinationInput).toHaveValue("D:\\Archive");
    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));
    const destinationField = destinationInput.parentElement?.parentElement;
    expect(destinationField).not.toBeNull();
    expect(await within(destinationField!).findByRole("alert")).toHaveTextContent("当前路线要求 OBS 目标");
    expect(clientMock.preflightTask).not.toHaveBeenCalled();

    await user.clear(screen.getByLabelText("目标路径"));
    await user.type(screen.getByLabelText("目标路径"), "s3://other-bucket/archive/");
    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));
    expect(await screen.findByText(/必须位于配置/u)).toBeVisible();
    expect(screen.getByText(/s3:\/\/example-bucket\//u)).toBeVisible();
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
  });

  it("sends only the AWS override for a manual local-to-OBS task", async () => {
    const user = userEvent.setup();
    renderPage();

    await waitFor(() => expect(clientMock.getSettings).toHaveBeenCalled());
    await user.click(screen.getByRole("button", { name: "高级选项" }));
    await user.selectOptions(screen.getByLabelText("并发策略"), "manual");
    expect(screen.queryByLabelText("本地文件系统工作线程")).not.toBeInTheDocument();
    expect(screen.getByLabelText("AWS S3 请求并发数")).toBeVisible();
    expect(screen.queryByLabelText("OBS 进程数")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("CopyObject 并发")).not.toBeInTheDocument();
    await user.clear(screen.getByLabelText("AWS S3 请求并发数"));
    await user.type(screen.getByLabelText("AWS S3 请求并发数"), "20");
    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));

    await waitFor(() => expect(clientMock.preflightTask).toHaveBeenCalledTimes(1));
    expect(clientMock.preflightTask.mock.calls[0]?.[1]).toEqual({
      filesystem_workers: null,
      aws_s3_max_concurrent_requests: 20,
    });
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledOnce());
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(useDraftStore.getState().transfer).toMatchObject({
      concurrencyMode: "manual",
      awsS3MaxConcurrentRequests: 20,
    });
  });

  it("sends only the local override for a manual local-to-local task", async () => {
    const user = userEvent.setup();
    useDraftStore.setState({
      transfer: {
        ...initialTransferDraft,
        source: "C:\\Data\\Source",
        destination: "D:\\Archive",
      },
    });
    renderPage();

    await user.click(screen.getByRole("button", { name: "高级选项" }));
    await user.selectOptions(screen.getByLabelText("并发策略"), "manual");
    expect(screen.getByLabelText("本地文件系统工作线程")).toBeVisible();
    expect(screen.queryByLabelText("AWS S3 请求并发数")).not.toBeInTheDocument();
    await user.clear(screen.getByLabelText("本地文件系统工作线程"));
    await user.type(screen.getByLabelText("本地文件系统工作线程"), "12");
    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));

    await waitFor(() => expect(clientMock.preflightTask).toHaveBeenCalledTimes(1));
    expect(clientMock.preflightTask.mock.calls[0]?.[1]).toEqual({
      filesystem_workers: 12,
      aws_s3_max_concurrent_requests: null,
    });
    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledOnce());
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("blocks preflight when a relevant manual concurrency value is invalid", async () => {
    const user = userEvent.setup();
    renderPage();

    await waitFor(() => expect(clientMock.getSettings).toHaveBeenCalled());
    await user.click(screen.getByRole("button", { name: "高级选项" }));
    await user.selectOptions(screen.getByLabelText("并发策略"), "manual");
    await user.clear(screen.getByLabelText("AWS S3 请求并发数"));
    await user.type(screen.getByLabelText("AWS S3 请求并发数"), "0");
    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));

    expect(await screen.findByText("请输入 1 到 32")).toBeVisible();
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
  });

  it("rejects AWS S3 request concurrency above the supported maximum", async () => {
    const user = userEvent.setup();
    renderPage();

    await waitFor(() => expect(clientMock.getSettings).toHaveBeenCalled());
    await user.click(screen.getByRole("button", { name: "高级选项" }));
    await user.selectOptions(screen.getByLabelText("并发策略"), "manual");
    await user.clear(screen.getByLabelText("AWS S3 请求并发数"));
    await user.type(screen.getByLabelText("AWS S3 请求并发数"), "33");
    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));

    expect(await screen.findByText("请输入 1 到 32")).toBeVisible();
    expect(screen.getByText("限制任务同时发出的传输请求数。遇到服务端限流时可调低。", { exact: false })).toBeVisible();
    expect(clientMock.preflightTask).not.toHaveBeenCalled();
  });

  it("hides verbatim prefixes in preflight labels without changing the canonical request", async () => {
    const user = userEvent.setup();
    let returnedPreflight: Preflight | undefined;
    clientMock.preflightTask.mockImplementationOnce(async (request: TaskRequest, overrides: ConcurrencyOverrides) => {
      returnedPreflight = makePreflight({
      ...request,
      source: { storage: "local", location: { root: "\\\\?\\C:\\Data", path: "\\\\?\\C:\\Data\\Source" } },
      destination: { storage: "local", location: { root: "\\\\?\\UNC\\server\\share", path: "\\\\?\\UNC\\server\\share\\Archive" } },
      }, overrides);
      return returnedPreflight;
    });
    useDraftStore.setState({ transfer: { ...initialTransferDraft, source: "C:\\Data\\Source", destination: "D:\\Archive" } });
    renderPage();

    await user.selectOptions(screen.getByLabelText("路线"), "local-local");
    await user.clear(screen.getByLabelText("目标路径"));
    await user.type(screen.getByLabelText("目标路径"), "D:\\Archive");
    await user.click(screen.getByRole("button", { name: /^开始(复制|统计|同步)$/u }));

    await waitFor(() => expect(clientMock.createTask).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(returnedPreflight?.normalized_request.source).toEqual({ storage: "local", location: { root: "\\\\?\\C:\\Data", path: "\\\\?\\C:\\Data\\Source" } });
    const request = clientMock.preflightTask.mock.calls[0]?.[0] as TaskRequest;
    expect(request.source).toEqual({ storage: "local", location: { root: "C:\\Data", path: "C:\\Data\\Source" } });
  });
});
