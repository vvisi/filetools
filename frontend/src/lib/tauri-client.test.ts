import { beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock, channelMocks } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  channelMocks: [] as Array<{ onmessage?: (message: unknown) => void }>,
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
  Channel: class<T> {
    onmessage?: (message: T) => void;
    constructor() {
      channelMocks.push(this as unknown as { onmessage?: (message: unknown) => void });
    }
  },
}));

import { fileToolsClient, resetSessionForTests } from "@/lib/tauri-client";

const settings = {
  aws_cli_source: "managed_installer" as const,
  aws_cli_path: null,
  active_obs_profile_id: null,
  successful_task_retention_days: 30,
  failed_task_retention_days: 90,
  log_retention_days: 7,
  command_timeout_seconds: 3600,
  max_retries: 5,
};

const awsCliStatus = {
  sourceMode: "managed_installer" as const,
  resolvedSource: "current_user" as const,
  executablePath: "C:\\Program Files\\Amazon\\AWSCLIV2\\aws.exe",
  version: "2.36.34",
  compatibility: "compatible" as const,
  signatureVerified: true,
  ready: true,
  installerVersion: "2.36.34",
  message: "ready",
};

describe("Tauri client", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    channelMocks.splice(0);
    resetSessionForTests();
  });

  it("bootstraps once and attaches the nonce to direct and payload commands", async () => {
    invokeMock.mockImplementation((command: string) => {
      if (command === "bootstrap_session") return Promise.resolve({ sessionNonce: "nonce-1", schemaVersion: 1 });
      if (command === "get_settings") return Promise.resolve(settings);
      if (command === "list_tasks") return Promise.resolve([]);
      return Promise.reject(new Error(`unexpected ${command}`));
    });

    await fileToolsClient.getSettings();
    await fileToolsClient.listTasks(250);

    expect(invokeMock).toHaveBeenCalledWith("get_settings", { session: { sessionNonce: "nonce-1" } });
    expect(invokeMock).toHaveBeenCalledWith("list_tasks", { payload: { session: { sessionNonce: "nonce-1" }, limit: 250 } });
    expect(invokeMock.mock.calls.filter(([command]) => command === "bootstrap_session")).toHaveLength(1);
  });

  it("echoes validated settings after a void save command", async () => {
    invokeMock.mockImplementation((command: string) => {
      if (command === "bootstrap_session") return Promise.resolve({ sessionNonce: "nonce-2", schemaVersion: 1 });
      if (command === "save_settings") return Promise.resolve(null);
      return Promise.reject(new Error(`unexpected ${command}`));
    });
    await expect(fileToolsClient.saveSettings(settings)).resolves.toEqual(settings);
    expect(invokeMock).toHaveBeenCalledWith("save_settings", { payload: { session: { sessionNonce: "nonce-2" }, settings } });
  });

  it("authenticates native path selection and preserves cancellation", async () => {
    invokeMock.mockImplementation((command: string) => {
      if (command === "bootstrap_session") return Promise.resolve({ sessionNonce: "nonce-3", schemaVersion: 1 });
      if (command === "select_local_path") return Promise.resolve(null);
      return Promise.reject(new Error(`unexpected ${command}`));
    });

    for (const mode of ["directory", "file", "source"] as const) {
      await expect(fileToolsClient.selectLocalPath(mode)).resolves.toBeNull();
      expect(invokeMock).toHaveBeenCalledWith("select_local_path", {
        payload: { session: { sessionNonce: "nonce-3" }, mode },
      });
    }
  });

  it("sends distinct current-failure and retryable record page filters", async () => {
    invokeMock.mockImplementation((command: string) => {
      if (command === "bootstrap_session") return Promise.resolve({ sessionNonce: "nonce-records", schemaVersion: 1 });
      if (command === "get_task_records") return Promise.resolve({ items: [], next_after: null });
      return Promise.reject(new Error(`unexpected ${command}`));
    });

    await fileToolsClient.getTaskRecords("8ab6e26d-ea2a-49f0-8a8f-8d578c83c456");
    await fileToolsClient.getTaskRecords("8ab6e26d-ea2a-49f0-8a8f-8d578c83c456", 4, 25, { failed: true });
    await fileToolsClient.getTaskRecords("8ab6e26d-ea2a-49f0-8a8f-8d578c83c456", 9, 10, { retryable: true });

    expect(invokeMock).toHaveBeenCalledWith("get_task_records", {
      payload: {
        session: { sessionNonce: "nonce-records" },
        taskId: "8ab6e26d-ea2a-49f0-8a8f-8d578c83c456",
        after: 0,
        limit: 100,
        kind: null,
        failed: false,
        retryable: false,
      },
    });
    expect(invokeMock).toHaveBeenCalledWith("get_task_records", {
      payload: {
        session: { sessionNonce: "nonce-records" },
        taskId: "8ab6e26d-ea2a-49f0-8a8f-8d578c83c456",
        after: 4,
        limit: 25,
        kind: null,
        failed: true,
        retryable: false,
      },
    });
    expect(invokeMock).toHaveBeenCalledWith("get_task_records", {
      payload: {
        session: { sessionNonce: "nonce-records" },
        taskId: "8ab6e26d-ea2a-49f0-8a8f-8d578c83c456",
        after: 9,
        limit: 10,
        kind: null,
        failed: false,
        retryable: true,
      },
    });
  });

  it("sends fixed AWS CLI management and read-only validation commands", async () => {
    const profileId = "11111111-1111-4111-8111-111111111111";
    invokeMock.mockImplementation((command: string) => {
      if (command === "bootstrap_session") return Promise.resolve({ sessionNonce: "nonce-tools", schemaVersion: 1 });
      if (["get_aws_cli_status", "ensure_aws_cli_ready"].includes(command)) return Promise.resolve(awsCliStatus);
      if (command === "validate_obs_profile_readonly") return Promise.resolve({
        profileId,
        toolVersion: "5.8.3",
        compatibility: "compatible",
        defaultBucket: "example-bucket",
        configurationValid: true,
        bucketAccessible: true,
        message: "ok",
      });
      if (command === "list_aws_shared_profiles") return Promise.resolve(["default", "obs"]);
      return Promise.reject(new Error(`unexpected ${command}`));
    });

    await fileToolsClient.getAwsCliStatus();
    await fileToolsClient.ensureAwsCliReady();
    await fileToolsClient.validateObsProfileReadonly(profileId);
    await expect(fileToolsClient.listAwsSharedProfiles(null, null)).resolves.toEqual(["default", "obs"]);

    expect(invokeMock).toHaveBeenCalledWith("get_aws_cli_status", { session: { sessionNonce: "nonce-tools" } });
    expect(invokeMock).toHaveBeenCalledWith("ensure_aws_cli_ready", { session: { sessionNonce: "nonce-tools" } });
    expect(invokeMock).toHaveBeenCalledWith("validate_obs_profile_readonly", {
      payload: { session: { sessionNonce: "nonce-tools" }, profileId },
    });
    expect(invokeMock).toHaveBeenCalledWith("list_aws_shared_profiles", {
      payload: { session: { sessionNonce: "nonce-tools" }, configPath: null, credentialsPath: null },
    });
  });

  it("unsubscribes the exact native event handle only once", async () => {
    const taskId = "8ab6e26d-ea2a-49f0-8a8f-8d578c83c456";
    const subscriptionId = "004c56dc-ffae-4fb5-a859-c035ca1d37df";
    invokeMock.mockImplementation((command: string) => {
      if (command === "bootstrap_session") return Promise.resolve({ sessionNonce: "nonce-events", schemaVersion: 1 });
      if (command === "subscribe_task_events") return Promise.resolve({ taskId, subscriptionId });
      if (command === "unsubscribe_task_events") return Promise.resolve(null);
      return Promise.reject(new Error(`unexpected ${command}`));
    });

    const dispose = await fileToolsClient.subscribeTaskEvents(taskId, vi.fn());
    await dispose();
    await dispose();

    expect(invokeMock).toHaveBeenCalledWith("unsubscribe_task_events", {
      payload: { session: { sessionNonce: "nonce-events" }, taskId, subscriptionId },
    });
    expect(invokeMock.mock.calls.filter(([command]) => command === "unsubscribe_task_events")).toHaveLength(1);
  });

  it("sends typed OBS browse and asynchronous cleanup scan payloads", async () => {
    const profileId = "11111111-1111-4111-8111-111111111111";
    const scanId = "22222222-2222-4222-8222-222222222222";
    const subscriptionId = "33333333-3333-4333-8333-333333333333";
    const runningSnapshot = {
      scan_id: scanId,
      revision: 1,
      profile_id: profileId,
      location: "s3://example-bucket/logs/",
      status: "running",
      pages_scanned: 1,
      entries_scanned: 1000,
      matches_seen: 2,
      candidates_retained: 2,
      elapsed_ms: 1500,
      result: null,
      error: null,
    };
    const candidates = [{
      name: ".DS_Store",
      location: "s3://example-bucket/logs/.DS_Store",
      kind: "object",
      bytes: 64,
      cleanup_candidate: true,
    }, {
      name: "$RECYCLE.BIN",
      location: "s3://example-bucket/logs/$RECYCLE.BIN/",
      kind: "directory",
      bytes: null,
      cleanup_candidate: true,
    }];
    const succeededSnapshot = {
      ...runningSnapshot,
      revision: 3,
      status: "succeeded",
      pages_scanned: 3,
      entries_scanned: 2400,
      elapsed_ms: 4200,
      result: {
        profile_id: profileId,
        location: "s3://example-bucket/logs/",
        candidates,
      },
    };
    invokeMock.mockImplementation((command: string) => {
      if (command === "bootstrap_session") return Promise.resolve({ sessionNonce: "nonce-obs", schemaVersion: 1 });
      if (command === "browse_obs") return Promise.resolve({
        profile_id: profileId,
        location: "s3://example-bucket/logs/",
        entries: [],
        next_marker: "page-2",
      });
      if (command === "start_obs_cleanup_scan" || command === "get_obs_cleanup_scan") return Promise.resolve(runningSnapshot);
      if (command === "cancel_obs_cleanup_scan") return Promise.resolve({ ...runningSnapshot, revision: 2, status: "cancelling" });
      if (command === "subscribe_obs_cleanup_scan") return Promise.resolve({ scanId, subscriptionId });
      if (command === "unsubscribe_obs_cleanup_scan") return Promise.resolve(null);
      return Promise.reject(new Error(`unexpected ${command}`));
    });

    await expect(fileToolsClient.browseObs(profileId, "s3://example-bucket/logs/", "page-1", 250)).resolves.toMatchObject({ next_marker: "page-2" });
    await expect(fileToolsClient.startObsCleanupScan(profileId, "s3://example-bucket/logs/")).resolves.toMatchObject({ scan_id: scanId, status: "running" });
    await expect(fileToolsClient.getObsCleanupScan(scanId)).resolves.toMatchObject({ revision: 1 });
    await expect(fileToolsClient.cancelObsCleanupScan(scanId)).resolves.toMatchObject({ revision: 2, status: "cancelling" });
    const onEvent = vi.fn();
    const dispose = await fileToolsClient.subscribeObsCleanupScan(scanId, onEvent);
    channelMocks[0]?.onmessage?.(succeededSnapshot);
    expect(onEvent).toHaveBeenCalledWith(expect.objectContaining({ revision: 3, status: "succeeded", result: expect.objectContaining({ candidates }) }));
    await dispose();
    await dispose();

    expect(invokeMock).toHaveBeenCalledWith("browse_obs", {
      payload: { session: { sessionNonce: "nonce-obs" }, profileId, location: "s3://example-bucket/logs/", marker: "page-1", limit: 250 },
    });
    expect(invokeMock).toHaveBeenCalledWith("start_obs_cleanup_scan", {
      payload: { session: { sessionNonce: "nonce-obs" }, profileId, location: "s3://example-bucket/logs/" },
    });
    expect(invokeMock).toHaveBeenCalledWith("get_obs_cleanup_scan", {
      payload: { session: { sessionNonce: "nonce-obs" }, scanId },
    });
    expect(invokeMock).toHaveBeenCalledWith("cancel_obs_cleanup_scan", {
      payload: { session: { sessionNonce: "nonce-obs" }, scanId },
    });
    expect(invokeMock).toHaveBeenCalledWith("subscribe_obs_cleanup_scan", {
      payload: { session: { sessionNonce: "nonce-obs" }, scanId },
      onEvent: expect.any(Object),
    });
    expect(invokeMock).toHaveBeenCalledWith("unsubscribe_obs_cleanup_scan", {
      payload: { session: { sessionNonce: "nonce-obs" }, scanId, subscriptionId },
    });
    expect(invokeMock.mock.calls.filter(([command]) => command === "unsubscribe_obs_cleanup_scan")).toHaveLength(1);
  });

  it("rejects malformed cleanup scan channel events before invoking consumers", async () => {
    const scanId = "22222222-2222-4222-8222-222222222222";
    invokeMock.mockImplementation((command: string) => {
      if (command === "bootstrap_session") return Promise.resolve({ sessionNonce: "nonce-malformed", schemaVersion: 1 });
      if (command === "subscribe_obs_cleanup_scan") return Promise.resolve({
        scanId,
        subscriptionId: "33333333-3333-4333-8333-333333333333",
      });
      if (command === "unsubscribe_obs_cleanup_scan") return Promise.resolve(null);
      return Promise.reject(new Error(`unexpected ${command}`));
    });
    const onEvent = vi.fn();
    const dispose = await fileToolsClient.subscribeObsCleanupScan(scanId, onEvent);

    expect(() => channelMocks[0]?.onmessage?.({ scan_id: scanId, status: "running" })).toThrow();
    expect(onEvent).not.toHaveBeenCalled();
    await dispose();
  });

  it("sends typed OBS integrity scan payloads and parses snapshots", async () => {
    const profileId = "11111111-1111-4111-8111-111111111111";
    const scanId = "44444444-4444-4444-8444-444444444444";
    const subscriptionId = "55555555-5555-4555-8555-555555555555";
    const runningSnapshot = {
      scan_id: scanId,
      revision: 1,
      profile_id: profileId,
      location: "s3://example-bucket/photos/",
      status: "running",
      resumed: false,
      shards_total: 2,
      shards_done: 1,
      pages_listed: 1,
      objects_listed: 100,
      objects_matched: 40,
      objects_checked: 12,
      problems_found: 2,
      problems_retained: 0,
      probe_bytes_read: 4096,
      elapsed_ms: 1500,
      result: null,
      error: null,
    };
    const counts = {
      ok: 38,
      zero_byte: 1,
      too_small: 0,
      not_image: 0,
      truncated: 0,
      suspected_truncated: 1,
      unsupported: 0,
      check_failed: 0,
    };
    const problems = [
      {
        key: "photos/cut.jpg",
        size: 1000,
        etag: "\"etag-1\"",
        format: "jpeg",
        verdict: "suspected_truncated",
        detail: "JPEG EOI marker FF D9 not found in the final 4096 bytes",
      },
      {
        key: "photos/empty.jpg",
        size: 0,
        etag: null,
        format: "jpeg",
        verdict: "zero_byte",
        detail: "object size is zero",
      },
    ];
    const succeededSnapshot = {
      ...runningSnapshot,
      revision: 3,
      status: "succeeded",
      objects_checked: 40,
      problems_found: 2,
      problems_retained: 2,
      probe_bytes_read: 90_000,
      elapsed_ms: 4200,
      result: {
        profile_id: profileId,
        location: "s3://example-bucket/photos/",
        objects_listed: 100,
        objects_matched: 40,
        objects_skipped_extension: 60,
        probe_bytes_read: 90_000,
        counts,
        problems,
        problems_truncated: 0,
      },
    };
    invokeMock.mockImplementation((command: string) => {
      if (command === "bootstrap_session") return Promise.resolve({ sessionNonce: "nonce-integrity", schemaVersion: 1 });
      if (command === "start_obs_integrity_scan" || command === "get_obs_integrity_scan") return Promise.resolve(runningSnapshot);
      if (command === "cancel_obs_integrity_scan") return Promise.resolve({ ...runningSnapshot, revision: 2, status: "cancelling" });
      if (command === "subscribe_obs_integrity_scan") return Promise.resolve({ scanId, subscriptionId });
      if (command === "unsubscribe_obs_integrity_scan") return Promise.resolve(null);
      if (command === "export_obs_integrity_scan") return Promise.resolve([104, 105]);
      return Promise.reject(new Error(`unexpected ${command}`));
    });

    await expect(fileToolsClient.startObsIntegrityScan(profileId, "s3://example-bucket/photos/")).resolves.toMatchObject({ scan_id: scanId, status: "running" });
    await expect(fileToolsClient.getObsIntegrityScan(scanId)).resolves.toMatchObject({ revision: 1 });
    await expect(fileToolsClient.cancelObsIntegrityScan(scanId)).resolves.toMatchObject({ revision: 2, status: "cancelling" });
    await expect(fileToolsClient.exportObsIntegrityScan(scanId, "csv")).resolves.toEqual(new Uint8Array([104, 105]));
    const onEvent = vi.fn();
    const dispose = await fileToolsClient.subscribeObsIntegrityScan(scanId, onEvent);
    channelMocks[0]?.onmessage?.(succeededSnapshot);
    expect(onEvent).toHaveBeenCalledWith(expect.objectContaining({
      revision: 3,
      status: "succeeded",
      result: expect.objectContaining({ problems }),
    }));
    expect(() => channelMocks[0]?.onmessage?.({ scan_id: scanId, status: "running", problems_found: 5 })).toThrow();
    expect(onEvent).toHaveBeenCalledTimes(1);
    await dispose();
    await dispose();

    expect(invokeMock).toHaveBeenCalledWith("start_obs_integrity_scan", {
      payload: { session: { sessionNonce: "nonce-integrity" }, profileId, location: "s3://example-bucket/photos/", force: false },
    });
    expect(invokeMock).toHaveBeenCalledWith("export_obs_integrity_scan", {
      payload: { session: { sessionNonce: "nonce-integrity" }, scanId, format: "csv" },
    });
    expect(invokeMock).toHaveBeenCalledWith("subscribe_obs_integrity_scan", {
      payload: { session: { sessionNonce: "nonce-integrity" }, scanId },
      onEvent: expect.any(Object),
    });
    expect(invokeMock).toHaveBeenCalledWith("unsubscribe_obs_integrity_scan", {
      payload: { session: { sessionNonce: "nonce-integrity" }, scanId, subscriptionId },
    });
    expect(invokeMock.mock.calls.filter(([command]) => command === "unsubscribe_obs_integrity_scan")).toHaveLength(1);
  });

  it("sends typed concurrency overrides beside the request", async () => {
    const request = {
      schema_version: 1,
      operation: "copy" as const,
      source: { storage: "local" as const, location: { root: "C:\\Data", path: "C:\\Data\\Source" } },
      destination: { storage: "local" as const, location: { root: "D:\\Archive", path: "D:\\Archive" } },
      recursive: true,
      dry_run: false,
      options: {},
      conflict_rule: { equal_content: "skip", different_content: "overwrite" },
    };
    const concurrency = {
      filesystem_workers: 12,
      aws_s3_max_concurrent_requests: null,
    };
    const values = {
      task_slots: 4,
      filesystem_copy_workers: 12,
      filesystem_stats_workers: 8,
      hash_workers: 4,
      aws_s3_max_concurrent_requests: 8,
    };
    invokeMock.mockImplementation((command: string) => {
      if (command === "bootstrap_session") return Promise.resolve({ sessionNonce: "nonce-4", schemaVersion: 1 });
      if (command === "preflight_task" || command === "retry_task_record" || command === "retry_failed_task_records") return Promise.resolve({
        id: "22222222-2222-4222-8222-222222222222",
        normalized_request: request,
        impact: { item_count: 1, byte_count: 1, description: "复制" },
        concurrency: { policy_version: 2, cpu_threads: 8, mode: "manual", recommended: values, overrides: concurrency, resolved: values },
        digest: "digest",
        confirmation_required: true,
        expires_at: "2026-08-13T08:00:00Z",
      });
      return Promise.reject(new Error(`unexpected ${command}`));
    });

    await fileToolsClient.preflightTask(request, concurrency);
    await fileToolsClient.retryTaskRecord("8ab6e26d-ea2a-49f0-8a8f-8d578c83c456", 17);
    await fileToolsClient.retryFailedTaskRecords("8ab6e26d-ea2a-49f0-8a8f-8d578c83c456");

    expect(invokeMock).toHaveBeenCalledWith("preflight_task", {
      payload: { session: { sessionNonce: "nonce-4" }, request, concurrency },
    });
    expect(invokeMock).toHaveBeenCalledWith("retry_task_record", {
      payload: {
        session: { sessionNonce: "nonce-4" },
        taskId: "8ab6e26d-ea2a-49f0-8a8f-8d578c83c456",
        recordId: 17,
      },
    });
    expect(invokeMock).toHaveBeenCalledWith("retry_failed_task_records", {
      payload: {
        session: { sessionNonce: "nonce-4" },
        taskId: "8ab6e26d-ea2a-49f0-8a8f-8d578c83c456",
      },
    });
    expect(request.options).toEqual({});
  });
});
