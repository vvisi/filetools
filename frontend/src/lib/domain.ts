import { z } from "zod";

const s3LocationSchema = z.string().refine(
  (value) => /^(?:s3|obs):\/\//iu.test(value),
  "OBS 路径必须以 s3:// 开头",
).transform((value) => value.replace(/^obs:\/\//iu, "s3://"));

export const taskStatusSchema = z.enum([
  "queued",
  "running",
  "cancelling",
  "recoverable",
  "succeeded",
  "partial",
  "failed",
  "cancelled",
  "interrupted",
]);

export const operationKindSchema = z.enum([
  "copy",
  "sync",
  "statistics",
  "list",
  "read",
  "mkdir",
  "move",
  "rename",
  "delete",
  "cleanup",
]);

export const localLocationValueSchema = z.object({
  root: z.string().min(1),
  path: z.string().min(1),
});

export const obsScopeSchema = z.object({
  profile_id: z.string().uuid().nullable(),
  endpoint: z.string().nullable(),
  boundary: s3LocationSchema,
});

const localLocationSchema = z.object({
  storage: z.literal("local"),
  location: localLocationValueSchema,
});

const obsLocationSchema = z.object({
  storage: z.literal("obs"),
  location: s3LocationSchema,
  scope: obsScopeSchema,
});

export const storageLocationSchema = z.discriminatedUnion("storage", [
  localLocationSchema,
  obsLocationSchema,
]);

export const taskBatchItemSchema = z.object({
  source: storageLocationSchema,
  destination: storageLocationSchema.nullable().default(null),
  recursive: z.boolean().default(false),
  options: z.record(z.string(), z.unknown()).default({}),
});


/// Mirrors `MAX_TASK_BATCH_ITEMS` in `crates/filetools-core/src/domain.rs`:
/// the inline `batch_items` envelope cap. Larger reviewed sets must ride a
/// server-side batch manifest (`batch_manifest_id`) instead of the envelope.
export const MAX_TASK_BATCH_ITEMS = 4096;
export const taskRequestSchema = z.object({
  schema_version: z.number().int(),
  operation: operationKindSchema,
  source: storageLocationSchema.nullable(),
  destination: storageLocationSchema.nullable(),
  recursive: z.boolean(),
  dry_run: z.boolean(),
  options: z.record(z.string(), z.unknown()),
  conflict_rule: z.object({
    equal_content: z.string(),
    different_content: z.string(),
  }),
  batch_items: z.array(taskBatchItemSchema).max(MAX_TASK_BATCH_ITEMS).optional(),
  batch_manifest_id: z.string().uuid().optional(),
});

export const errorProjectionSchema = z.object({
  code: z.string(),
  message: z.string(),
});

export const statisticsSchema = z.object({
  discovered: z.number().int().nonnegative(),
  processed: z.number().int().nonnegative(),
  copied: z.number().int().nonnegative(),
  moved: z.number().int().nonnegative(),
  deleted: z.number().int().nonnegative(),
  skipped: z.number().int().nonnegative(),
  failed: z.number().int().nonnegative(),
  bytes: z.number().int().nonnegative(),
  total_bytes: z.number().int().nonnegative().default(0),
  duration_ms: z.number().int().nonnegative(),
  speed_bytes_per_second: z.number().int().nonnegative(),
  retries: z.number().int().nonnegative(),
  directories: z.number().int().nonnegative(),
  reparse_skips: z.number().int().nonnegative(),
  extensions: z.record(z.string(), z.number().int().nonnegative()),
});

export const transferCapacityEstimateSchema = z.object({
  schema_version: z.number().int().positive(),
  engine: z.enum(["local", "aws_cli", "obsutil"]),
  basis: z.enum(["exact_item_count", "large_scale_minimum"]),
  item_count: z.number().int().nonnegative().nullable(),
  large_mode: z.boolean(),
  estimated_peak_memory_bytes: z.number().int().nonnegative(),
  required_bytes: z.number().int().nonnegative(),
  runtime_hard_reserve_bytes: z.number().int().nonnegative(),
  available_bytes: z.number().int().nonnegative().nullable(),
  sufficient: z.boolean().nullable(),
  task_data_root: z.string(),
  destinations: z.array(z.object({ path: z.string(), required_bytes: z.number().nullable(), available_bytes: z.number().nullable() })).optional(),
  breakdown: z.object({
    manifest_bytes: z.number().int().nonnegative(),
    checkpoint_bytes: z.number().int().nonnegative(),
    sqlite_wal_bytes: z.number().int().nonnegative(),
    failure_detail_bytes: z.number().int().nonnegative(),
    obs_runtime_bytes: z.number().int().nonnegative(),
    safety_margin_bytes: z.number().int().nonnegative(),
  }),
});

export const transferObservabilitySchema = z.object({
  schema_version: z.number().int().nonnegative(),
  health: z.enum(["healthy", "attention", "recoverable", "failed", "completed"]),
  generation_id: z.string().uuid().nullable(),
  segment_sequence: z.number().int().nonnegative(),
  checkpoint_revision: z.number().int().nonnegative(),
  committed_segments: z.number().int().nonnegative(),
  manifest_entries: z.number().int().nonnegative(),
  manifest_compressed_bytes: z.number().int().nonnegative(),
  sqlite_bytes: z.number().int().nonnegative(),
  obs_checkpoint_bytes: z.number().int().nonnegative(),
  obs_report_bytes: z.number().int().nonnegative(),
  runtime_scan_truncated: z.boolean(),
  queue_high_water: z.number().int().nonnegative(),
  available_capacity_bytes: z.number().int().nonnegative().nullable(),
  required_reserve_bytes: z.number().int().nonnegative(),
  recovery_count: z.number().int().nonnegative(),
  last_progress_at: z.string().nullable(),
  sampled_at: z.string().nullable(),
});

export const preflightCheckSchema = z.object({
  key: z.string().min(1),
  label: z.string().min(1),
  status: z.enum(["pass", "warning", "fail"]),
  detail: z.string(),
});

export const localEntrySchema = z.object({
  path: z.string(),
  relative_path: z.string(),
  is_directory: z.boolean(),
  bytes: z.number().int().nonnegative(),
});

export const localOperationOutcomeSchema = z.object({
  statistics: statisticsSchema,
  entries: z.array(localEntrySchema),
  reparse_skips: z.array(z.object({ path: z.string(), reason: z.string() })),
});

export const obsEntryKindSchema = z.enum(["bucket", "directory", "object"]);

export const obsEntrySchema = z.object({
  name: z.string().min(1),
  location: s3LocationSchema,
  kind: obsEntryKindSchema,
  bytes: z.number().int().nonnegative().nullable(),
  cleanup_candidate: z.boolean(),
});

export const obsCleanupCandidateSchema = obsEntrySchema.extend({
  kind: z.enum(["directory", "object"]),
  cleanup_candidate: z.literal(true),
});

export const obsBrowseResultSchema = z.object({
  profile_id: z.string().uuid(),
  location: s3LocationSchema.nullable(),
  entries: z.array(obsEntrySchema),
  next_marker: z.string().nullable(),
});

export const obsCleanupScanResultSchema = z.object({
  profile_id: z.string().uuid(),
  location: s3LocationSchema,
  candidates: z.array(obsCleanupCandidateSchema),
});

export const obsSplitPlanItemSchema = z.object({
  source: s3LocationSchema,
  destination: s3LocationSchema,
  group: z.number().int().positive(),
  bytes: z.number().int().nonnegative().nullable(),
});

export const obsSplitScanResultSchema = z.object({
  profile_id: z.string().uuid(),
  location: s3LocationSchema,
  max_files: z.number().int().positive(),
  folder_prefix: z.string().min(1),
  object_count: z.number().int().nonnegative(),
  folder_count: z.number().int().nonnegative(),
  generated_objects_skipped: z.number().int().nonnegative(),
  mappings: z.array(obsSplitPlanItemSchema).max(4096),
  truncated: z.boolean(),
});

export const obsCleanupScanStatusSchema = z.enum([
  "running",
  "cancelling",
  "succeeded",
  "failed",
  "cancelled",
]);

export const obsCleanupScanSnapshotSchema = z.object({
  scan_id: z.string().uuid(),
  revision: z.number().int().nonnegative(),
  profile_id: z.string().uuid(),
  location: s3LocationSchema,
  status: obsCleanupScanStatusSchema,
  pages_scanned: z.number().int().nonnegative(),
  entries_scanned: z.number().int().nonnegative(),
  matches_seen: z.number().int().nonnegative(),
  candidates_retained: z.number().int().nonnegative(),
  elapsed_ms: z.number().int().nonnegative(),
  result: obsCleanupScanResultSchema.nullable(),
  error: errorProjectionSchema.nullable(),
}).superRefine((snapshot, context) => {
  if (snapshot.status === "succeeded") {
    if (snapshot.result === null) context.addIssue({ code: "custom", message: "成功扫描必须包含结果", path: ["result"] });
    if (snapshot.error !== null) context.addIssue({ code: "custom", message: "成功扫描不能包含错误", path: ["error"] });
  } else if (snapshot.status === "failed") {
    if (snapshot.result !== null) context.addIssue({ code: "custom", message: "失败扫描不能包含结果", path: ["result"] });
    if (snapshot.error === null) context.addIssue({ code: "custom", message: "失败扫描必须包含错误", path: ["error"] });
  } else {
    if (snapshot.result !== null) context.addIssue({ code: "custom", message: "非成功扫描不能包含结果", path: ["result"] });
    if (snapshot.error !== null) context.addIssue({ code: "custom", message: "非失败扫描不能包含错误", path: ["error"] });
  }
  if (snapshot.result !== null) {
    if (snapshot.result.profile_id !== snapshot.profile_id) {
      context.addIssue({ code: "custom", message: "扫描结果配置与快照不一致", path: ["result", "profile_id"] });
    }
    if (snapshot.result.location !== snapshot.location) {
      context.addIssue({ code: "custom", message: "扫描结果位置与快照不一致", path: ["result", "location"] });
    }
    if (snapshot.result.candidates.length !== snapshot.candidates_retained) {
      context.addIssue({ code: "custom", message: "扫描结果候选数与快照不一致", path: ["result", "candidates"] });
    }
  }
});

export const obsCleanupScanSubscriptionSchema = z.object({
  scanId: z.string().uuid(),
  subscriptionId: z.string().uuid(),
});


export const integrityFormatSchema = z.enum(["jpeg", "tiff"]);

export const integrityVerdictSchema = z.enum([
  "ok",
  "zero_byte",
  "too_small",
  "not_image",
  "truncated",
  "suspected_truncated",
  "unsupported",
  "check_failed",
]);

export const integrityVerdictCountsSchema = z.object({
  ok: z.number().int().nonnegative(),
  zero_byte: z.number().int().nonnegative(),
  too_small: z.number().int().nonnegative(),
  not_image: z.number().int().nonnegative(),
  truncated: z.number().int().nonnegative(),
  suspected_truncated: z.number().int().nonnegative(),
  unsupported: z.number().int().nonnegative(),
  check_failed: z.number().int().nonnegative(),
});

export const obsIntegrityScanItemSchema = z.object({
  key: z.string().min(1),
  size: z.number().int().nonnegative(),
  etag: z.string().nullable(),
  format: integrityFormatSchema,
  verdict: integrityVerdictSchema,
  detail: z.string().nullable(),
});

export const obsIntegrityScanResultSchema = z.object({
  profile_id: z.string().uuid(),
  location: s3LocationSchema,
  objects_listed: z.number().int().nonnegative(),
  objects_matched: z.number().int().nonnegative(),
  objects_skipped_extension: z.number().int().nonnegative(),
  probe_bytes_read: z.number().int().nonnegative(),
  counts: integrityVerdictCountsSchema,
  problems: z.array(obsIntegrityScanItemSchema).max(10000),
  problems_truncated: z.number().int().nonnegative(),
});

export const obsIntegrityScanStatusSchema = z.enum([
  "running",
  "cancelling",
  "succeeded",
  "failed",
  "cancelled",
]);

export const obsIntegrityScanSnapshotSchema = z.object({
  scan_id: z.string().uuid(),
  revision: z.number().int().nonnegative(),
  profile_id: z.string().uuid(),
  location: s3LocationSchema,
  status: obsIntegrityScanStatusSchema,
  resumed: z.boolean(),
  shards_total: z.number().int().nonnegative(),
  shards_done: z.number().int().nonnegative(),
  pages_listed: z.number().int().nonnegative(),
  objects_listed: z.number().int().nonnegative(),
  objects_matched: z.number().int().nonnegative(),
  objects_checked: z.number().int().nonnegative(),
  problems_found: z.number().int().nonnegative(),
  problems_retained: z.number().int().nonnegative(),
  probe_bytes_read: z.number().int().nonnegative(),
  elapsed_ms: z.number().int().nonnegative(),
  result: obsIntegrityScanResultSchema.nullable(),
  error: errorProjectionSchema.nullable(),
}).superRefine((snapshot, context) => {
  if (snapshot.status === "succeeded") {
    if (snapshot.result === null) context.addIssue({ code: "custom", message: "成功扫描必须包含结果", path: ["result"] });
    if (snapshot.error !== null) context.addIssue({ code: "custom", message: "成功扫描不能包含错误", path: ["error"] });
  } else if (snapshot.status === "failed") {
    if (snapshot.result !== null) context.addIssue({ code: "custom", message: "失败扫描不能包含结果", path: ["result"] });
    if (snapshot.error === null) context.addIssue({ code: "custom", message: "失败扫描必须包含错误", path: ["error"] });
  } else {
    if (snapshot.result !== null) context.addIssue({ code: "custom", message: "非成功扫描不能包含结果", path: ["result"] });
    if (snapshot.error !== null) context.addIssue({ code: "custom", message: "非失败扫描不能包含错误", path: ["error"] });
  }
  if (snapshot.result !== null) {
    if (snapshot.result.profile_id !== snapshot.profile_id) {
      context.addIssue({ code: "custom", message: "扫描结果配置与快照不一致", path: ["result", "profile_id"] });
    }
    if (snapshot.result.location !== snapshot.location) {
      context.addIssue({ code: "custom", message: "扫描结果位置与快照不一致", path: ["result", "location"] });
    }
    if (snapshot.result.problems.length !== snapshot.problems_retained) {
      context.addIssue({ code: "custom", message: "扫描结果问题数与快照不一致", path: ["result", "problems"] });
    }
  }
});

export const obsIntegrityScanSubscriptionSchema = z.object({
  scanId: z.string().uuid(),
  subscriptionId: z.string().uuid(),
});
export const obsResourceIdentityKindSchema = z.enum(["object", "prefix"]);

export const obsResourcePropertiesSchema = z.object({
  profile_id: z.string().uuid(),
  profile_name: z.string().min(1),
  default_bucket: z.string().min(1),
  name: z.string().min(1),
  location: s3LocationSchema,
  kind: obsResourceIdentityKindSchema,
});

export const profileKindSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("external_config"), path: z.string().min(1) }),
  z.object({ kind: z.literal("managed_windows_secret"), secret_ref: z.string() }),
  z.object({ kind: z.literal("managed_secret"), secret_ref: z.string() }),
  z.object({ kind: z.literal("aws_shared_profile") }),
  z.object({ kind: z.literal("legacy_profile_selection_required"), legacy_config_path: z.string().min(1) }),
  z.object({ kind: z.literal("environment") }),
]);

export const awsProfileConfigurationSchema = z.object({
  region: z.string().min(1).max(128),
  addressing_style: z.enum(["path", "virtual", "auto"]),
  tls: z.object({
    verify: z.boolean(),
    ca_bundle: z.string().nullable().optional(),
  }),
  shared_profile: z.object({
    name: z.string().min(1).max(128),
    config_path: z.string().nullable().optional(),
    credentials_path: z.string().nullable().optional(),
  }).nullable().optional(),
  migration_state: z.enum(["ready", "select_aws_profile"]),
});

export const obsProfileSchema = z.object({
  id: z.string().uuid(),
  name: z.string().min(1),
  kind: profileKindSchema,
  endpoint: z.string().nullable(),
  default_bucket: z.string().nullable(),
  aws: awsProfileConfigurationSchema.optional(),
  legacy_default_args: z.array(z.string()).optional(),
  default_args: z.array(z.string()).optional(),
  created_at: z.string(),
});

export const managedCredentialsSchema = z.object({
  access_key: z.string(),
  secret_key: z.string(),
  security_token: z.string().nullable(),
});

export const commandOutputSchema = z.object({
  exit_code: z.number().int().nullable(),
  stdout_tail: z.string(),
  stderr_tail: z.string(),
  timed_out: z.boolean(),
  cancelled: z.boolean(),
});

export const concurrencyValuesSchema = z.object({
  task_slots: z.number().int(),
  filesystem_copy_workers: z.number().int(),
  filesystem_stats_workers: z.number().int(),
  hash_workers: z.number().int(),
  aws_s3_max_concurrent_requests: z.number().int().min(1).max(32),
});

export const concurrencyOverridesSchema = z.object({
  filesystem_workers: z.number().int().min(1).max(32).nullable(),
  aws_s3_max_concurrent_requests: z.number().int().min(1).max(32).nullable(),
});

export const concurrencySnapshotSchema = z.object({
  policy_version: z.number().int(),
  cpu_threads: z.number().int(),
  mode: z.string(),
  recommended: concurrencyValuesSchema,
  overrides: concurrencyOverridesSchema,
  resolved: concurrencyValuesSchema,
});

export const taskSummarySchema = z.object({
  schema_version: z.number().int(),
  id: z.string().uuid(),
  operation: operationKindSchema,
  status: taskStatusSchema,
  created_at: z.string(),
  started_at: z.string().nullable(),
  finished_at: z.string().nullable(),
  request: taskRequestSchema,
  concurrency: concurrencySnapshotSchema.nullable(),
  statistics: statisticsSchema,
  capacity: transferCapacityEstimateSchema.nullable().optional(),
  transfer: transferObservabilitySchema.nullable().optional(),
  result: z.unknown().nullable(),
  error: errorProjectionSchema.nullable(),
  provider_runtime: z.object({
    kind: z.enum(["aws_cli", "obsutil"]),
    source: z.string(),
    executable_path: z.string(),
    version: z.string(),
    size: z.number().int().nonnegative(),
    sha256: z.string(),
    binding_digest: z.string().nullable().optional(),
    bound_at: z.string(),
  }).nullable().optional(),
  legacy_obsutil_version: z.string().nullable().optional(),
  obsutil_version: z.string().nullable().optional(),
  next_event_sequence: z.number().int(),
  next_record_sequence: z.number().int(),
});

export const taskEventSchema = z.object({
  schema_version: z.number().int(),
  id: z.number().int(),
  task_id: z.string().uuid(),
  timestamp: z.string(),
  kind: z.string(),
  status: taskStatusSchema.optional(),
  phase: z.string().nullable(),
  message: z.string().nullable(),
  statistics: statisticsSchema,
  transfer: transferObservabilitySchema.nullable().optional(),
  error: errorProjectionSchema.nullable(),
  next_record_sequence: z.number().int().nullable().optional(),
});

export const taskRecordSchema = z.object({
  schema_version: z.number().int(),
  id: z.number().int(),
  task_id: z.string().uuid(),
  timestamp: z.string(),
  kind: z.string(),
  data: z.unknown(),
});

export const MAX_COMMAND_TIMEOUT_SECONDS = 7 * 24 * 60 * 60;

export const appSettingsSchema = z.object({
  aws_cli_source: z.enum(["managed_installer", "custom", "automatic"]).optional(),
  aws_cli_path: z.string().nullable().optional(),
  obsutil_source: z.enum(["managed", "custom", "automatic"]).optional(),
  obsutil_path: z.string().nullable().optional(),
  legacy_obsutil_path: z.string().nullable().optional(),
  active_obs_profile_id: z.string().uuid().nullable(),
  successful_task_retention_days: z.number().int().min(1).max(3650),
  failed_task_retention_days: z.number().int().min(1).max(3650),
  log_retention_days: z.number().int().min(1).max(3650),
  command_timeout_seconds: z.number().int().min(1).max(MAX_COMMAND_TIMEOUT_SECONDS),
  max_retries: z.number().int().min(0).max(5),
}).superRefine((settings, context) => {
  const source = settings.aws_cli_source ?? (settings.obsutil_source === "managed" ? "managed_installer" : settings.obsutil_source);
  const path = (settings.aws_cli_path ?? settings.obsutil_path)?.trim() ?? "";
  if (source === "custom" && path.length === 0) {
    context.addIssue({ code: "custom", path: ["aws_cli_path"], message: "用户指定来源必须选择 AWS CLI 可执行文件。" });
  }
  if (source !== "custom" && path.length > 0) {
    context.addIssue({ code: "custom", path: ["aws_cli_path"], message: "仅用户指定来源可以保存 AWS CLI 路径。" });
  }
});

export const awsCliToolStatusSchema = z.object({
  sourceMode: z.enum(["managed_installer", "custom", "automatic"]),
  resolvedSource: z.enum(["managed_installer", "custom", "environment", "current_user", "all_users", "path"]).nullable(),
  executablePath: z.string().nullable(),
  version: z.string().nullable(),
  compatibility: z.enum(["compatible", "incompatible"]).nullable(),
  signatureVerified: z.boolean(),
  ready: z.boolean(),
  installerVersion: z.string(),
  message: z.string(),
});

export const awsCliProfileValidationSchema = z.object({
  profileId: z.string().uuid(),
  toolVersion: z.string().nullable(),
  compatibility: z.enum(["compatible", "warning", "incompatible"]),
  defaultBucket: z.string(),
  configurationValid: z.boolean(),
  bucketAccessible: z.boolean(),
  message: z.string(),
});

export const bootstrapResponseSchema = z.object({
  sessionNonce: z.string().min(1),
  schemaVersion: z.number().int(),
});

export const capabilitiesSchema = z.object({
  platform: z.string(),
  windowsV1: z.boolean(),
  supportsLocal: z.boolean(),
  supportsObs: z.boolean(),
  supportsCleanup: z.boolean(),
  supportsJsonExport: z.boolean(),
  supportsCsvExport: z.boolean(),
});

export const preflightSchema = z.object({
  id: z.string().uuid(),
  normalized_request: taskRequestSchema,
  impact: z.object({
    item_count: z.number().int().nullable(),
    byte_count: z.number().int().nullable(),
    description: z.string(),
  }),
  concurrency: concurrencySnapshotSchema,
  capacity: transferCapacityEstimateSchema.nullable().optional(),
  checks: z.array(preflightCheckSchema).max(16).optional(),
  digest: z.string(),
  confirmation_required: z.boolean(),
  expires_at: z.string(),
});

export const confirmationGrantSchema = z.object({
  token: z.string(),
  preflight_id: z.string().uuid(),
  digest: z.string(),
  session_digest: z.string(),
  expires_at: z.string(),
});

export const retentionResultSchema = z.object({
  deleted_tasks: z.number().int(),
  deleted_records: z.number().int(),
  deleted_events: z.number().int(),
  profiles_preserved: z.number().int(),
});

export const closeDecisionSchema = z.object({
  hasActiveTasks: z.boolean(),
});

export type AppSettings = z.infer<typeof appSettingsSchema>;
export type AwsCliToolStatus = z.infer<typeof awsCliToolStatusSchema>;
export type AwsCliProfileValidation = z.infer<typeof awsCliProfileValidationSchema>;
export type BootstrapResponse = z.infer<typeof bootstrapResponseSchema>;
export type Capabilities = z.infer<typeof capabilitiesSchema>;
export type CloseDecision = z.infer<typeof closeDecisionSchema>;
export type ConcurrencyOverrides = z.infer<typeof concurrencyOverridesSchema>;
export type ConfirmationGrant = z.infer<typeof confirmationGrantSchema>;
export type LocalEntry = z.infer<typeof localEntrySchema>;
export type LocalOperationOutcome = z.infer<typeof localOperationOutcomeSchema>;
export type ManagedCredentials = z.infer<typeof managedCredentialsSchema>;
export type ObsBrowseResult = z.infer<typeof obsBrowseResultSchema>;
export type ObsCleanupCandidate = z.infer<typeof obsCleanupCandidateSchema>;
export type ObsCleanupScanResult = z.infer<typeof obsCleanupScanResultSchema>;
export type ObsSplitPlanItem = z.infer<typeof obsSplitPlanItemSchema>;
export type ObsSplitScanResult = z.infer<typeof obsSplitScanResultSchema>;
export type ObsCleanupScanSnapshot = z.infer<typeof obsCleanupScanSnapshotSchema>;
export type ObsCleanupScanStatus = z.infer<typeof obsCleanupScanStatusSchema>;
export type ObsCleanupScanSubscription = z.infer<typeof obsCleanupScanSubscriptionSchema>;
export type IntegrityFormat = z.infer<typeof integrityFormatSchema>;
export type IntegrityVerdict = z.infer<typeof integrityVerdictSchema>;
export type IntegrityVerdictCounts = z.infer<typeof integrityVerdictCountsSchema>;
export type ObsIntegrityScanItem = z.infer<typeof obsIntegrityScanItemSchema>;
export type ObsIntegrityScanResult = z.infer<typeof obsIntegrityScanResultSchema>;
export type ObsIntegrityScanSnapshot = z.infer<typeof obsIntegrityScanSnapshotSchema>;
export type ObsIntegrityScanStatus = z.infer<typeof obsIntegrityScanStatusSchema>;
export type ObsIntegrityScanSubscription = z.infer<typeof obsIntegrityScanSubscriptionSchema>;
export type ObsEntry = z.infer<typeof obsEntrySchema>;
export type ObsEntryKind = z.infer<typeof obsEntryKindSchema>;
export type ObsProfile = z.infer<typeof obsProfileSchema>;
export type ObsResourceProperties = z.infer<typeof obsResourcePropertiesSchema>;
export type Preflight = z.infer<typeof preflightSchema>;
export type RetentionResult = z.infer<typeof retentionResultSchema>;
export type TaskEvent = z.infer<typeof taskEventSchema>;
export type TaskRecord = z.infer<typeof taskRecordSchema>;
export type TaskRequest = z.infer<typeof taskRequestSchema>;
export type TaskBatchItem = z.infer<typeof taskBatchItemSchema>;
export type TaskStatus = z.infer<typeof taskStatusSchema>;
export type TaskSummary = z.infer<typeof taskSummarySchema>;
export type StorageLocation = z.infer<typeof storageLocationSchema>;
export type Statistics = z.infer<typeof statisticsSchema>;

export const emptyStatistics: Statistics = {
  discovered: 0,
  processed: 0,
  copied: 0,
  moved: 0,
  deleted: 0,
  skipped: 0,
  failed: 0,
  bytes: 0,
  total_bytes: 0,
  duration_ms: 0,
  speed_bytes_per_second: 0,
  retries: 0,
  directories: 0,
  reparse_skips: 0,
  extensions: {},
};

export interface TaskPage<T> {
  items: T[];
  next_after: number | null;
}

export const taskPageSchema = <T extends z.ZodType>(itemSchema: T) =>
  z.object({
    items: z.array(itemSchema),
    next_after: z.number().int().nullable(),
  });
