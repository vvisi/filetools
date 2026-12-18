import { Channel, invoke } from "@tauri-apps/api/core";
import { z } from "zod";

import {
  appSettingsSchema,
  bootstrapResponseSchema,
  capabilitiesSchema,
  closeDecisionSchema,
  concurrencyOverridesSchema,
  confirmationGrantSchema,
  localOperationOutcomeSchema,
  managedCredentialsSchema,
  obsBrowseResultSchema,
  obsCleanupScanSnapshotSchema,
  obsCleanupScanSubscriptionSchema,
  obsIntegrityScanSnapshotSchema,
  obsIntegrityScanSubscriptionSchema,
  obsProfileSchema,
  obsResourcePropertiesSchema,
  obsSplitScanResultSchema,
  awsCliProfileValidationSchema,
  awsCliToolStatusSchema,
  preflightSchema,
  retentionResultSchema,
  taskEventSchema,
  taskPageSchema,
  taskRecordSchema,
  taskRequestSchema,
  taskSummarySchema,
  type AppSettings,
  type BootstrapResponse,
  type Capabilities,
  type CloseDecision,
  type ConcurrencyOverrides,
  type ConfirmationGrant,
  type LocalOperationOutcome,
  type ManagedCredentials,
  type ObsBrowseResult,
  type ObsCleanupScanSnapshot,
  type ObsCleanupScanSubscription,
  type ObsIntegrityScanSnapshot,
  type ObsIntegrityScanSubscription,
  type ObsProfile,
  type ObsResourceProperties,
  type ObsSplitScanResult,
  type AwsCliProfileValidation,
  type AwsCliToolStatus,
  type Preflight,
  type RetentionResult,
  type TaskEvent,
  type TaskPage,
  type TaskRecord,
  type TaskRequest,
  type TaskSummary,
} from "@/lib/domain";
import { normalizeClientError } from "@/lib/errors";

type CommandName =
  | "bootstrap_session"
  | "get_update_source"
  | "save_update_source"
  | "check_app_update"
  | "download_app_update"
  | "apply_app_update"
  | "discard_app_update"
  | "get_capabilities"
  | "get_settings"
  | "save_settings"
  | "get_aws_cli_status"
  | "ensure_aws_cli_ready"
  | "validate_obs_profile_readonly"
  | "list_profiles"
  | "list_aws_shared_profiles"
  | "save_profile"
  | "delete_profile"
  | "select_local_path"
  | "inspect_upload_sources"
  | "resolve_download_drop"
  | "browse_local"
  | "browse_obs"
  | "scan_obs_split"
  | "get_obs_resource_properties"
  | "start_obs_cleanup_scan"
  | "get_obs_cleanup_scan"
  | "cancel_obs_cleanup_scan"
  | "subscribe_obs_cleanup_scan"
  | "unsubscribe_obs_cleanup_scan"
  | "preflight_obs_cleanup_scan_task"
  | "start_obs_integrity_scan"
  | "get_obs_integrity_scan"
  | "cancel_obs_integrity_scan"
  | "subscribe_obs_integrity_scan"
  | "unsubscribe_obs_integrity_scan"
  | "export_obs_integrity_scan"
  | "preflight_task"
  | "confirm_preflight"
  | "create_task"
  | "cancel_task"
  | "retry_task"
  | "retry_task_record"
  | "retry_failed_task_records"
  | "resume_task"
  | "get_task"
  | "list_tasks"
  | "get_task_events"
  | "get_task_records"
  | "export_task"
  | "subscribe_task_events"
  | "unsubscribe_task_events"
  | "apply_retention"
  | "request_close_decision"
  | "cancel_tasks_and_exit";

interface SessionEnvelope {
  sessionNonce: string;
}

export interface TaskRecordPageOptions {
  failed?: boolean;
  retryable?: boolean;
}

const eventSubscriptionSchema = z.object({
  taskId: z.string().uuid(),
  subscriptionId: z.string().uuid(),
});

export const defaultConcurrencyOverrides: ConcurrencyOverrides = {
  filesystem_workers: null,
  aws_s3_max_concurrent_requests: null,
};

let bootstrapPromise: Promise<BootstrapResponse> | undefined;

async function invokeParsed<TSchema extends z.ZodType>(
  command: CommandName,
  schema: TSchema,
  args?: Record<string, unknown>,
): Promise<z.infer<TSchema>> {
  try {
    const value = await invoke<unknown>(command, args);
    return schema.parse(value);
  } catch (error) {
    throw normalizeClientError(error);
  }
}

export function bootstrapSession(): Promise<BootstrapResponse> {
  bootstrapPromise ??= invokeParsed("bootstrap_session", bootstrapResponseSchema);
  return bootstrapPromise;
}

export function resetSessionForTests(): void {
  bootstrapPromise = undefined;
}

async function sessionEnvelope(): Promise<SessionEnvelope> {
  const session = await bootstrapSession();
  return { sessionNonce: session.sessionNonce };
}

async function invokeWithSession<TSchema extends z.ZodType>(
  command: Exclude<CommandName, "bootstrap_session">,
  schema: TSchema,
): Promise<z.infer<TSchema>> {
  return invokeParsed(command, schema, { session: await sessionEnvelope() });
}

async function invokeWithPayload<TSchema extends z.ZodType>(
  command: Exclude<CommandName, "bootstrap_session">,
  schema: TSchema,
  payload: Record<string, unknown>,
): Promise<z.infer<TSchema>> {
  return invokeParsed(command, schema, { payload: { session: await sessionEnvelope(), ...payload } });
}

const updateSourceSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("github") }),
  z.object({ kind: z.literal("gitlab"), project: z.string().url() }),
  z.object({ kind: z.literal("mirror") }),
]);
export type UpdateSource = z.infer<typeof updateSourceSchema>;

export const fileToolsClient = {
  bootstrapSession,
  getUpdateSource() {
    return invokeWithSession("get_update_source", updateSourceSchema.nullable());
  },
  saveUpdateSource(source: UpdateSource) {
    return invokeWithPayload("save_update_source", z.null(), { source });
  },
  checkAppUpdate() {
    return invokeWithSession("check_app_update", z.object({ version: z.string().nullable(), installed: z.boolean(), portableUrl: z.string().url().nullish() }));
  },
  downloadAppUpdate(version: string) {
    return invokeWithPayload("download_app_update", z.boolean(), { version });
  },
  applyAppUpdate(version: string, onExit: boolean) {
    return invokeWithPayload("apply_app_update", z.null(), { version, onExit });
  },
  discardAppUpdate() {
    return invokeWithSession("discard_app_update", z.null());
  },
  getCapabilities(): Promise<Capabilities> {
    return invokeWithSession("get_capabilities", capabilitiesSchema);
  },
  getSettings(): Promise<AppSettings> {
    return invokeWithSession("get_settings", appSettingsSchema);
  },
  async saveSettings(settings: AppSettings): Promise<AppSettings> {
    const validated = appSettingsSchema.parse(settings);
    await invokeWithPayload("save_settings", z.null(), { settings: validated });
    return validated;
  },
  getAwsCliStatus(): Promise<AwsCliToolStatus> {
    return invokeWithSession("get_aws_cli_status", awsCliToolStatusSchema);
  },
  ensureAwsCliReady(): Promise<AwsCliToolStatus> {
    return invokeWithSession("ensure_aws_cli_ready", awsCliToolStatusSchema);
  },
  validateObsProfileReadonly(profileId: string): Promise<AwsCliProfileValidation> {
    return invokeWithPayload("validate_obs_profile_readonly", awsCliProfileValidationSchema, { profileId });
  },
  listProfiles(): Promise<ObsProfile[]> {
    return invokeWithSession("list_profiles", obsProfileSchema.array());
  },
  listAwsSharedProfiles(configPath: string | null, credentialsPath: string | null): Promise<string[]> {
    return invokeWithPayload("list_aws_shared_profiles", z.string().array(), {
      configPath,
      credentialsPath,
    });
  },
  saveProfile(profile: ObsProfile, credentials: ManagedCredentials | null): Promise<void> {
    return invokeWithPayload("save_profile", z.null().transform(() => undefined), {
      profile: obsProfileSchema.parse(profile),
      credentials: credentials === null ? null : managedCredentialsSchema.parse(credentials),
    });
  },
  deleteProfile(profileId: string): Promise<void> {
    return invokeWithPayload("delete_profile", z.null().transform(() => undefined), { profileId });
  },
  inspectUploadSources(paths: string[]) {
    return invokeWithPayload("inspect_upload_sources", z.array(z.object({
      root: z.string().min(1), path: z.string().min(1), name: z.string().min(1), directory: z.boolean(),
    })).min(1), { paths });
  },
  resolveDownloadDrop(): Promise<string | null> {
    return invokeWithSession("resolve_download_drop", z.string().min(1).nullable());
  },
  selectLocalPath(mode: "directory" | "file" | "source"): Promise<string | null> {
    return invokeWithPayload("select_local_path", z.string().nullable(), { mode });
  },
  browseLocal(root: string, path: string, recursive = false, limit = 500): Promise<LocalOperationOutcome> {
    return invokeWithPayload("browse_local", localOperationOutcomeSchema, { root, path, recursive, limit });
  },
  browseObs(profileId: string, location: string, marker: string | null = null, limit = 500): Promise<ObsBrowseResult> {
    return invokeWithPayload("browse_obs", obsBrowseResultSchema, { profileId, location, marker, limit });
  },
  scanObsSplit(profileId: string, location: string, maxFiles: number, folderPrefix: string | null = null): Promise<ObsSplitScanResult> {
    return invokeWithPayload("scan_obs_split", obsSplitScanResultSchema, { profileId, location, maxFiles, folderPrefix });
  },
  getObsResourceProperties(profileId: string, location: string): Promise<ObsResourceProperties> {
    return invokeWithPayload("get_obs_resource_properties", obsResourcePropertiesSchema, { profileId, location });
  },
  startObsCleanupScan(profileId: string, location: string): Promise<ObsCleanupScanSnapshot> {
    return invokeWithPayload("start_obs_cleanup_scan", obsCleanupScanSnapshotSchema, { profileId, location });
  },
  getObsCleanupScan(scanId: string): Promise<ObsCleanupScanSnapshot> {
    return invokeWithPayload("get_obs_cleanup_scan", obsCleanupScanSnapshotSchema, { scanId });
  },
  cancelObsCleanupScan(scanId: string): Promise<ObsCleanupScanSnapshot> {
    return invokeWithPayload("cancel_obs_cleanup_scan", obsCleanupScanSnapshotSchema, { scanId });
  },
  preflightObsCleanupScanTask(scanId: string): Promise<Preflight> {
    return invokeWithPayload("preflight_obs_cleanup_scan_task", preflightSchema, { scanId });
  },
  async subscribeObsCleanupScan(scanId: string, onEvent: (snapshot: ObsCleanupScanSnapshot) => void): Promise<() => Promise<void>> {
    const channel = new Channel<unknown>();
    let active = true;
    let disposed = false;
    channel.onmessage = (value) => {
      if (active) onEvent(obsCleanupScanSnapshotSchema.parse(value));
    };
    let subscription: ObsCleanupScanSubscription;
    try {
      subscription = obsCleanupScanSubscriptionSchema.parse(await invoke("subscribe_obs_cleanup_scan", {
        payload: { session: await sessionEnvelope(), scanId },
        onEvent: channel,
      }));
    } catch (error) {
      throw normalizeClientError(error);
    }
    return async () => {
      if (disposed) return;
      disposed = true;
      active = false;
      channel.onmessage = () => undefined;
      await invokeWithPayload("unsubscribe_obs_cleanup_scan", z.null().transform(() => undefined), subscription);
    };
  },
  startObsIntegrityScan(profileId: string, location: string, force = false): Promise<ObsIntegrityScanSnapshot> {
    return invokeWithPayload("start_obs_integrity_scan", obsIntegrityScanSnapshotSchema, { profileId, location, force });
  },
  getObsIntegrityScan(scanId: string): Promise<ObsIntegrityScanSnapshot> {
    return invokeWithPayload("get_obs_integrity_scan", obsIntegrityScanSnapshotSchema, { scanId });
  },
  cancelObsIntegrityScan(scanId: string): Promise<ObsIntegrityScanSnapshot> {
    return invokeWithPayload("cancel_obs_integrity_scan", obsIntegrityScanSnapshotSchema, { scanId });
  },
  exportObsIntegrityScan(scanId: string, format: "json" | "csv"): Promise<Uint8Array> {
    return invokeWithPayload("export_obs_integrity_scan", z.array(z.number().int().min(0).max(255)).transform((bytes) => Uint8Array.from(bytes)), {
      scanId,
      format,
    });
  },
  async subscribeObsIntegrityScan(scanId: string, onEvent: (snapshot: ObsIntegrityScanSnapshot) => void): Promise<() => Promise<void>> {
    const channel = new Channel<unknown>();
    let active = true;
    let disposed = false;
    channel.onmessage = (value) => {
      if (active) onEvent(obsIntegrityScanSnapshotSchema.parse(value));
    };
    let subscription: ObsIntegrityScanSubscription;
    try {
      subscription = obsIntegrityScanSubscriptionSchema.parse(await invoke("subscribe_obs_integrity_scan", {
        payload: { session: await sessionEnvelope(), scanId },
        onEvent: channel,
      }));
    } catch (error) {
      throw normalizeClientError(error);
    }
    return async () => {
      if (disposed) return;
      disposed = true;
      active = false;
      channel.onmessage = () => undefined;
      await invokeWithPayload("unsubscribe_obs_integrity_scan", z.null().transform(() => undefined), subscription);
    };
  },
  preflightTask(request: TaskRequest, concurrency: ConcurrencyOverrides = defaultConcurrencyOverrides): Promise<Preflight> {
    return invokeWithPayload("preflight_task", preflightSchema, {
      request: taskRequestSchema.parse(request),
      concurrency: concurrencyOverridesSchema.parse(concurrency),
    });
  },
  confirmPreflight(preflightId: string): Promise<ConfirmationGrant> {
    return invokeWithPayload("confirm_preflight", confirmationGrantSchema, { preflightId });
  },
  createTask(preflightId: string, confirmationToken: string | null): Promise<TaskSummary> {
    return invokeWithPayload("create_task", taskSummarySchema, { preflightId, confirmationToken });
  },
  cancelTask(taskId: string): Promise<TaskSummary> {
    return invokeWithPayload("cancel_task", taskSummarySchema, { taskId });
  },
  retryTask(taskId: string): Promise<Preflight> {
    return invokeWithPayload("retry_task", preflightSchema, { taskId });
  },
  retryTaskRecord(taskId: string, recordId: number): Promise<Preflight> {
    return invokeWithPayload("retry_task_record", preflightSchema, { taskId, recordId });
  },
  retryFailedTaskRecords(taskId: string): Promise<Preflight> {
    return invokeWithPayload("retry_failed_task_records", preflightSchema, { taskId });
  },
  resumeTask(taskId: string): Promise<Preflight> {
    return invokeWithPayload("resume_task", preflightSchema, { taskId });
  },
  getTask(taskId: string): Promise<TaskSummary> {
    return invokeWithPayload("get_task", taskSummarySchema, { taskId });
  },
  listTasks(limit = 500, filter?: { before: readonly [string, string] | null; status: TaskSummary["status"] | null; query: string }): Promise<TaskSummary[]> {
    return invokeWithPayload("list_tasks", taskSummarySchema.array(), { limit, filter });
  },
  getTaskEvents(taskId: string, after = 0, limit = 100): Promise<TaskPage<TaskEvent>> {
    return invokeWithPayload("get_task_events", taskPageSchema(taskEventSchema), { taskId, after, limit, kind: null });
  },
  getTaskRecords(taskId: string, after = 0, limit = 100, options: TaskRecordPageOptions = {}): Promise<TaskPage<TaskRecord>> {
    return invokeWithPayload("get_task_records", taskPageSchema(taskRecordSchema), {
      taskId,
      after,
      limit,
      kind: null,
      failed: options.failed ?? false,
      retryable: options.retryable ?? false,
    });
  },
  exportTask(taskId: string, section: "records" | "events", format: "json" | "csv", after = 0, limit = 500): Promise<Uint8Array> {
    return invokeWithPayload("export_task", z.array(z.number().int().min(0).max(255)).transform((bytes) => Uint8Array.from(bytes)), {
      taskId,
      section,
      format,
      after,
      limit,
    });
  },
  async subscribeTaskEvents(taskId: string, onEvent: (event: TaskEvent) => void, after = 0): Promise<() => Promise<void>> {
    const channel = new Channel<unknown>();
    let active = true;
    let disposed = false;
    channel.onmessage = (value) => {
      if (active) onEvent(taskEventSchema.parse(value));
    };
    let subscription: z.infer<typeof eventSubscriptionSchema>;
    try {
      subscription = eventSubscriptionSchema.parse(await invoke("subscribe_task_events", {
        payload: { session: await sessionEnvelope(), taskId, after, limit: 100, kind: null },
        onEvent: channel,
      }));
    } catch (error) {
      throw normalizeClientError(error);
    }
    return async () => {
      if (disposed) return;
      disposed = true;
      active = false;
      channel.onmessage = () => undefined;
      await invokeWithPayload("unsubscribe_task_events", z.null().transform(() => undefined), subscription);
    };
  },
  applyRetention(): Promise<RetentionResult> {
    return invokeWithSession("apply_retention", retentionResultSchema);
  },
  requestCloseDecision(): Promise<CloseDecision> {
    return invokeWithSession("request_close_decision", closeDecisionSchema);
  },
  cancelTasksAndExit(): Promise<void> {
    return invokeWithSession("cancel_tasks_and_exit", z.null().transform(() => undefined));
  },
};
