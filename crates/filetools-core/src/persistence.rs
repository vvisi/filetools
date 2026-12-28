use crate::{
    aws_s3::AwsS3Context,
    domain::{
        AppSettings, ErrorProjection, ManagedCredentials, ObsProfile, TaskBatchItem, TaskEvent,
        TaskPage, TaskRecord, TaskStatus, TaskSummary,
    },
    error::{ErrorCode, FileToolsError, Result},
    execution::SecretProtector,
    obs::validate_profile_args,
    obsutil_tool::ObsutilManagerState,
    operation::validate_task_request,
    paths::normalize_obs_endpoint,
    redaction::{first_sensitive_key, redact_json},
    statistics::Statistics,
    transfer_manifest::{
        ManifestCursor, ManifestHeader, ManifestKind, ManifestReader, ReconcileDiagnostic,
        ReconcileReport, SegmentCommitOutcome, TransferCheckpoint, TransferDataRoot,
        TransferEngine, TransferGeneration, TransferGenerationState, TransferManifestPage,
        TransferStorageSnapshot, MAX_MANIFEST_PAGE_SIZE, TRANSFER_MANIFEST_SCHEMA_VERSION,
    },
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{de::DeserializeOwned, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

pub const DATABASE_SCHEMA_VERSION: i64 = 3;
const MAX_PAGE_SIZE: usize = 500;
const MAX_RECORD_BATCH: usize = 64;
const MAX_RECORD_BODY_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct RetentionResult {
    pub deleted_tasks: usize,
    pub deleted_records: usize,
    pub deleted_events: usize,
    pub profiles_preserved: usize,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct TaskListFilter {
    pub before: Option<(DateTime<Utc>, Uuid)>,
    pub status: Option<TaskStatus>,
    #[serde(default)]
    pub query: String,
}

pub struct SqliteStore {
    connection: Mutex<Connection>,
    retention: Mutex<()>,
    app_data_root: PathBuf,
}

impl SqliteStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;")?;
        migrate(&mut connection)?;
        connection.execute_batch("CREATE INDEX IF NOT EXISTS idx_core_tasks_history ON core_tasks(created_at DESC,id DESC)")?;
        let absolute_path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()?.join(path)
        };
        let app_data_root = absolute_path
            .parent()
            .ok_or_else(|| FileToolsError::BadRequest("database path has no parent".into()))?
            .to_path_buf();
        let store = Self {
            connection: Mutex::new(connection),
            retention: Mutex::new(()),
            app_data_root,
        };
        store.reconcile_all_transfer_data()?;
        store.recover_interrupted_tasks(Utc::now())?;
        store.reconcile_terminal_transfer_generations(Utc::now())?;
        Ok(store)
    }

    pub fn save_task(&self, task: &TaskSummary, secrets: &BTreeSet<String>) -> Result<()> {
        validate_task_snapshot(task)?;
        let task = redacted_projection(task, secrets)?;
        let body = encode(&task)?;
        self.connection.lock().execute(
            "INSERT INTO core_tasks(id, status, created_at, finished_at, body)
             VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET
               status=excluded.status,
               created_at=excluded.created_at,
               finished_at=excluded.finished_at,
               body=excluded.body",
            params![
                task.id.to_string(),
                status_name(task.status),
                task.created_at.to_rfc3339(),
                task.finished_at.map(|value| value.to_rfc3339()),
                body,
            ],
        )?;
        Ok(())
    }

    pub fn task(&self, id: Uuid) -> Result<Option<TaskSummary>> {
        self.connection
            .lock()
            .query_row(
                "SELECT body FROM core_tasks WHERE id=?1",
                params![id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|body| decode(&body))
            .transpose()
    }

    pub fn tasks(&self, limit: usize) -> Result<Vec<TaskSummary>> {
        let limit = checked_limit(limit)?;
        let connection = self.connection.lock();
        let mut statement = connection
            .prepare("SELECT body FROM core_tasks ORDER BY created_at DESC, id DESC LIMIT ?1")?;
        let rows = statement.query_map(params![limit as i64], |row| row.get::<_, String>(0))?;
        rows.map(|row| decode(&row?)).collect()
    }

    pub fn filtered_tasks(
        &self,
        limit: usize,
        filter: &TaskListFilter,
    ) -> Result<Vec<TaskSummary>> {
        let limit = checked_limit(limit)?;
        let query = filter.query.trim().to_lowercase();
        let before = filter
            .before
            .map(|(at, id)| (at.to_rfc3339(), id.to_string()));
        let connection = self.connection.lock();
        let mut statement = connection.prepare(
            "SELECT t.body FROM core_tasks t
             WHERE (?1 IS NULL OR (t.created_at,t.id) < (?1,?2)) AND (?3 IS NULL OR t.status=?3)
             AND (?4='' OR instr(lower(t.id || ' ' || t.status || ' ' || json_extract(t.body,'$.operation') || ' '
                || coalesce(json_extract(t.body,'$.error.code'),'') || ' ' || coalesce(json_extract(t.body,'$.error.message'),'') || ' '
                || coalesce(json_extract(t.body,'$.request.source.location.path'),json_extract(t.body,'$.request.source.location'),'') || ' '
                || coalesce(json_extract(t.body,'$.request.destination.location.path'),json_extract(t.body,'$.request.destination.location'),'') || ' '
                || CASE json_extract(t.body,'$.operation') WHEN 'copy' THEN '复制' WHEN 'sync' THEN '同步' WHEN 'move' THEN '移动' WHEN 'statistics' THEN '统计' WHEN 'delete' THEN '删除' WHEN 'mkdir' THEN '新建目录' WHEN 'rename' THEN '重命名' WHEN 'read' THEN '读取' WHEN 'cleanup' THEN '清理杂项' WHEN 'list' THEN '列出' ELSE '' END || ' '
                || CASE json_extract(t.body,'$.request.options.task_intent') WHEN 'browser_download' THEN '下载' WHEN 'browser_upload' THEN '上传' WHEN 'browser_cleanup' THEN '清理杂项' ELSE '' END), ?4)>0
                OR EXISTS (SELECT 1 FROM core_task_records r WHERE r.task_id=t.id AND r.kind='transfer_item' AND
                   (instr(lower(json_extract(r.body,'$.data.source')),?4)>0 OR instr(lower(json_extract(r.body,'$.data.destination')),?4)>0))
                OR EXISTS (SELECT 1 FROM json_each(t.body,'$.request.batch_items') b WHERE
                   instr(lower(coalesce(json_extract(b.value,'$.source.location.path'),json_extract(b.value,'$.source.location'))),?4)>0 OR
                   instr(lower(coalesce(json_extract(b.value,'$.destination.location.path'),json_extract(b.value,'$.destination.location'))),?4)>0))
             ORDER BY t.created_at DESC, t.id DESC LIMIT ?5")?;
        let rows = statement.query_map(
            params![
                before.as_ref().map(|v| &v.0),
                before.as_ref().map(|v| &v.1),
                filter.status.map(status_name),
                query,
                limit as i64
            ],
            |row| row.get::<_, String>(0),
        )?;
        rows.map(|row| decode(&row?)).collect()
    }

    pub fn has_active_tasks(&self) -> Result<bool> {
        let active: i64 = self.connection.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM core_tasks WHERE status IN ('queued', 'running', 'cancelling'))",
            [],
            |row| row.get(0),
        )?;
        Ok(active != 0)
    }

    pub fn count_active_tasks(&self) -> Result<usize> {
        let active: i64 = self.connection.lock().query_row(
            "SELECT COUNT(*) FROM core_tasks WHERE status IN ('queued', 'running', 'cancelling')",
            [],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(active).unwrap_or(usize::MAX))
    }

    pub fn count_failed_records(&self, task_id: Uuid) -> Result<u64> {
        let failed: i64 = self.connection.lock().query_row(
            "SELECT COUNT(*) FROM core_task_records
              WHERE task_id = ?1
                AND kind = 'transfer_item'
                AND json_extract(body, '$.data.status') IN ('failed', 'warning')",
            params![task_id.to_string()],
            |row| row.get(0),
        )?;
        Ok(u64::try_from(failed).unwrap_or(u64::MAX))
    }

    /// Root directory holding the database and all app-scoped data files.
    pub fn app_data_root(&self) -> &Path {
        &self.app_data_root
    }

    pub fn transfer_data_root(&self, task_id: Uuid) -> Result<TransferDataRoot> {
        TransferDataRoot::for_task(&self.app_data_root, task_id)
    }

    pub fn transfer_storage_snapshot(
        &self,
        task_id: Uuid,
    ) -> Result<Option<TransferStorageSnapshot>> {
        let connection = self.connection.lock();
        let generation_body = connection
            .query_row(
                "SELECT body FROM core_transfer_generations
                  WHERE task_id=?1
                  ORDER BY updated_at DESC, generation_id DESC LIMIT 1",
                params![task_id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let Some(generation_body) = generation_body else {
            return Ok(None);
        };
        let generation: TransferGeneration = decode(&generation_body)?;
        let checkpoint_body: String = connection.query_row(
            "SELECT body FROM core_transfer_checkpoints
              WHERE task_id=?1 AND generation_id=?2",
            params![task_id.to_string(), generation.generation_id.to_string()],
            |row| row.get(0),
        )?;
        let checkpoint = decode(&checkpoint_body)?;
        let (segments, entries, compressed, maximum_sequence, maximum_work_entries): (
            i64,
            i64,
            i64,
            i64,
            i64,
        ) = connection.query_row(
            "SELECT COUNT(*), COALESCE(SUM(entry_count), 0),
                    COALESCE(SUM(compressed_bytes), 0), COALESCE(MAX(sequence), 0),
                    COALESCE(MAX(CASE WHEN kind='work' THEN entry_count ELSE 0 END), 0)
               FROM core_transfer_segments
              WHERE task_id=?1 AND generation_id=?2",
            params![task_id.to_string(), generation.generation_id.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
        Ok(Some(TransferStorageSnapshot {
            generation,
            checkpoint,
            segment_count: i64_to_u64(segments, "segment count")?,
            manifest_entries: i64_to_u64(entries, "manifest entry count")?,
            manifest_compressed_bytes: i64_to_u64(compressed, "manifest compressed bytes")?,
            maximum_segment_sequence: i64_to_u64(maximum_sequence, "segment sequence")?,
            maximum_work_segment_entries: i64_to_u64(
                maximum_work_entries,
                "work segment entry count",
            )?,
        }))
    }

    pub fn begin_transfer_generation(
        &self,
        task_id: Uuid,
        engine: TransferEngine,
        now: DateTime<Utc>,
    ) -> Result<TransferGeneration> {
        self.begin_transfer_generation_with_aggregate(task_id, engine, Statistics::default(), now)
    }

    pub fn begin_transfer_generation_with_aggregate(
        &self,
        task_id: Uuid,
        engine: TransferEngine,
        initial_aggregate: Statistics,
        now: DateTime<Utc>,
    ) -> Result<TransferGeneration> {
        let _task_root = self.transfer_data_root(task_id)?;
        let generation = TransferGeneration::new(task_id, engine, now);
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let task_body = transaction
            .query_row(
                "SELECT body FROM core_tasks WHERE id=?1",
                params![task_id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .ok_or_else(|| FileToolsError::NotFound(task_id.to_string()))?;
        let mut task: TaskSummary = decode(&task_body)?;
        let existing: i64 = transaction.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM core_transfer_generations
                 WHERE task_id=?1 AND state IN ('active', 'recoverable')
            )",
            params![task_id.to_string()],
            |row| row.get(0),
        )?;
        if existing != 0 {
            return Err(FileToolsError::BadRequest(
                "task already has an active or recoverable transfer generation".into(),
            ));
        }
        let mut checkpoint = TransferCheckpoint::initial(task_id, generation.generation_id, now);
        checkpoint.aggregate = initial_aggregate;
        task.statistics = checkpoint.aggregate.clone();
        let task_body = encode(&task)?;
        upsert_task(&transaction, &task, &task_body)?;
        transaction.execute(
            "INSERT INTO core_transfer_generations(
                task_id, generation_id, engine, state, created_at, updated_at, body
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                task_id.to_string(),
                generation.generation_id.to_string(),
                engine_name(generation.engine),
                generation_state_name(generation.state),
                generation.created_at.to_rfc3339(),
                generation.updated_at.to_rfc3339(),
                encode(&generation)?,
            ],
        )?;
        transaction.execute(
            "INSERT INTO core_transfer_checkpoints(
                task_id, generation_id, revision, committed_segments, entry_count,
                logical_bytes, updated_at, body
             ) VALUES(?1, ?2, 0, 0, 0, 0, ?3, ?4)",
            params![
                task_id.to_string(),
                generation.generation_id.to_string(),
                checkpoint.updated_at.to_rfc3339(),
                encode(&checkpoint)?,
            ],
        )?;
        transaction.commit()?;
        Ok(generation)
    }

    pub fn transfer_generation(
        &self,
        task_id: Uuid,
        generation_id: Uuid,
    ) -> Result<Option<TransferGeneration>> {
        self.connection
            .lock()
            .query_row(
                "SELECT body FROM core_transfer_generations
                  WHERE task_id=?1 AND generation_id=?2",
                params![task_id.to_string(), generation_id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|body| decode(&body))
            .transpose()
    }

    pub fn open_transfer_generation(&self, task_id: Uuid) -> Result<Option<TransferGeneration>> {
        self.connection
            .lock()
            .query_row(
                "SELECT body FROM core_transfer_generations
                  WHERE task_id=?1 AND state IN ('active', 'recoverable')
                  ORDER BY updated_at DESC LIMIT 1",
                params![task_id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|body| decode(&body))
            .transpose()
    }

    pub fn latest_transfer_generation(&self, task_id: Uuid) -> Result<Option<TransferGeneration>> {
        self.connection
            .lock()
            .query_row(
                "SELECT body FROM core_transfer_generations
                  WHERE task_id=?1 ORDER BY updated_at DESC LIMIT 1",
                params![task_id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|body| decode(&body))
            .transpose()
    }

    pub fn set_open_transfer_generation_state(
        &self,
        task_id: Uuid,
        state: TransferGenerationState,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        if matches!(
            state,
            TransferGenerationState::Active | TransferGenerationState::Recoverable
        ) {
            return Err(FileToolsError::BadRequest(
                "open transfer generations can only be finalized".into(),
            ));
        }
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = transaction
            .query_row(
                "SELECT generation_id, body FROM core_transfer_generations
                  WHERE task_id=?1 AND state IN ('active', 'recoverable')
                  ORDER BY updated_at DESC LIMIT 1",
                params![task_id.to_string()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((generation_id, body)) = row else {
            return Ok(false);
        };
        let mut generation: TransferGeneration = decode(&body)?;
        generation.state = state;
        generation.updated_at = now;
        transaction.execute(
            "UPDATE core_transfer_generations
                SET state=?3, updated_at=?4, body=?5
              WHERE task_id=?1 AND generation_id=?2",
            params![
                task_id.to_string(),
                generation_id,
                generation_state_name(state),
                now.to_rfc3339(),
                encode(&generation)?,
            ],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    pub fn reconcile_terminal_transfer_generations(&self, now: DateTime<Utc>) -> Result<usize> {
        let tasks = {
            let connection = self.connection.lock();
            let mut statement = connection.prepare(
                "SELECT DISTINCT generation.task_id, task.status
                   FROM core_transfer_generations generation
                   JOIN core_tasks task ON task.id=generation.task_id
                  WHERE generation.state IN ('active', 'recoverable')
                    AND task.status IN ('succeeded', 'partial', 'failed', 'cancelled', 'interrupted')",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut tasks = Vec::new();
            for row in rows {
                tasks.push(row?);
            }
            tasks
        };
        let mut finalized = 0_usize;
        for (task_id, status) in tasks {
            let state = if status == "succeeded" || status == "partial" {
                TransferGenerationState::Completed
            } else {
                TransferGenerationState::Abandoned
            };
            if self.set_open_transfer_generation_state(parse_uuid(&task_id)?, state, now)? {
                finalized = finalized.saturating_add(1);
            }
        }
        Ok(finalized)
    }

    pub fn next_transfer_segment_sequence(
        &self,
        task_id: Uuid,
        generation_id: Uuid,
    ) -> Result<u64> {
        let maximum: Option<i64> = self.connection.lock().query_row(
            "SELECT MAX(sequence) FROM core_transfer_segments
              WHERE task_id=?1 AND generation_id=?2",
            params![task_id.to_string(), generation_id.to_string()],
            |row| row.get(0),
        )?;
        match maximum {
            Some(value) => i64_to_u64(value, "segment sequence")?
                .checked_add(1)
                .ok_or_else(|| FileToolsError::ManifestCorrupt("segment sequence overflow".into())),
            None => Ok(0),
        }
    }

    pub fn transfer_checkpoint(
        &self,
        task_id: Uuid,
        generation_id: Uuid,
    ) -> Result<Option<TransferCheckpoint>> {
        self.connection
            .lock()
            .query_row(
                "SELECT body FROM core_transfer_checkpoints
                  WHERE task_id=?1 AND generation_id=?2",
                params![task_id.to_string(), generation_id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|body| decode(&body))
            .transpose()
    }

    /// Replaces the observable aggregate without advancing the durable result
    /// segment revision. This keeps long-running provisional progress aligned
    /// with the task snapshot while fragment commits remain the only operation
    /// that advances the safe manifest cursor.
    pub fn replace_transfer_checkpoint_aggregate(
        &self,
        task_id: Uuid,
        generation_id: Uuid,
        aggregate: Statistics,
        now: DateTime<Utc>,
    ) -> Result<TransferCheckpoint> {
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let generation_state: String = transaction
            .query_row(
                "SELECT state FROM core_transfer_generations
                  WHERE task_id=?1 AND generation_id=?2",
                params![task_id.to_string(), generation_id.to_string()],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| FileToolsError::NotFound("transfer generation".into()))?;
        if !matches!(generation_state.as_str(), "active" | "recoverable") {
            return Err(FileToolsError::BadRequest(
                "transfer generation cannot accept progress".into(),
            ));
        }
        let checkpoint_body: String = transaction.query_row(
            "SELECT body FROM core_transfer_checkpoints
              WHERE task_id=?1 AND generation_id=?2",
            params![task_id.to_string(), generation_id.to_string()],
            |row| row.get(0),
        )?;
        let mut checkpoint: TransferCheckpoint = decode(&checkpoint_body)?;
        if checkpoint.schema_version != TRANSFER_MANIFEST_SCHEMA_VERSION
            || checkpoint.task_id != task_id
            || checkpoint.generation_id != generation_id
        {
            return Err(FileToolsError::ManifestCorrupt(
                "checkpoint identity does not match generation".into(),
            ));
        }
        checkpoint.aggregate = aggregate.clone();
        checkpoint.updated_at = now;
        let task_body: String = transaction.query_row(
            "SELECT body FROM core_tasks WHERE id=?1",
            params![task_id.to_string()],
            |row| row.get(0),
        )?;
        let mut task: TaskSummary = decode(&task_body)?;
        task.statistics = aggregate;
        transaction.execute(
            "UPDATE core_transfer_checkpoints
                SET updated_at=?3, body=?4
              WHERE task_id=?1 AND generation_id=?2",
            params![
                task_id.to_string(),
                generation_id.to_string(),
                now.to_rfc3339(),
                encode(&checkpoint)?,
            ],
        )?;
        upsert_task(&transaction, &task, &encode(&task)?)?;
        transaction.commit()?;
        Ok(checkpoint)
    }

    pub fn mark_open_transfer_generation_recoverable(
        &self,
        task_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let Some(checkpoint) = self.recoverable_checkpoint(task_id)? else {
            return Ok(false);
        };
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let body = transaction
            .query_row(
                "SELECT body FROM core_transfer_generations
                  WHERE task_id=?1 AND generation_id=?2 AND state IN ('active', 'recoverable')",
                params![task_id.to_string(), checkpoint.generation_id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let Some(body) = body else {
            return Ok(false);
        };
        let mut generation: TransferGeneration = decode(&body)?;
        generation.state = TransferGenerationState::Recoverable;
        generation.updated_at = now;
        transaction.execute(
            "UPDATE core_transfer_generations
                SET state='recoverable', updated_at=?3, body=?4
              WHERE task_id=?1 AND generation_id=?2",
            params![
                task_id.to_string(),
                checkpoint.generation_id.to_string(),
                now.to_rfc3339(),
                encode(&generation)?,
            ],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    pub fn commit_segment(&self, header: &ManifestHeader) -> Result<SegmentCommitOutcome> {
        header.validate()?;
        let task_root = self.transfer_data_root(header.task_id)?;
        ManifestReader::open(task_root, header)?;
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let generation_body = transaction
            .query_row(
                "SELECT body FROM core_transfer_generations
                  WHERE task_id=?1 AND generation_id=?2",
                params![header.task_id.to_string(), header.generation_id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .ok_or_else(|| FileToolsError::NotFound("transfer generation".into()))?;
        let generation: TransferGeneration = decode(&generation_body)?;
        if generation.schema_version != TRANSFER_MANIFEST_SCHEMA_VERSION
            || generation.task_id != header.task_id
            || generation.generation_id != header.generation_id
            || generation.engine != header.engine
            || !matches!(
                generation.state,
                TransferGenerationState::Active | TransferGenerationState::Recoverable
            )
        {
            return Err(FileToolsError::ManifestCorrupt(
                "fragment does not match an appendable generation".into(),
            ));
        }
        let existing = transaction
            .query_row(
                "SELECT body FROM core_transfer_segments
                  WHERE task_id=?1 AND generation_id=?2 AND segment_id=?3",
                params![
                    header.task_id.to_string(),
                    header.generation_id.to_string(),
                    header.segment_id.to_string(),
                ],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if let Some(body) = existing {
            let existing: ManifestHeader = decode(&body)?;
            if existing != *header {
                return Err(FileToolsError::ManifestCorrupt(
                    "segment id was reused with different content".into(),
                ));
            }
            let checkpoint_body: String = transaction.query_row(
                "SELECT body FROM core_transfer_checkpoints
                  WHERE task_id=?1 AND generation_id=?2",
                params![header.task_id.to_string(), header.generation_id.to_string()],
                |row| row.get(0),
            )?;
            return Ok(SegmentCommitOutcome {
                checkpoint: decode(&checkpoint_body)?,
                inserted: false,
            });
        }
        let conflicting = transaction
            .query_row(
                "SELECT body FROM core_transfer_segments
                  WHERE task_id=?1 AND generation_id=?2 AND kind=?3 AND sequence=?4",
                params![
                    header.task_id.to_string(),
                    header.generation_id.to_string(),
                    header.kind.as_str(),
                    u64_to_i64(header.sequence, "segment sequence")?,
                ],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if conflicting.is_some() {
            return Err(FileToolsError::ManifestCorrupt(
                "segment sequence was reused with different content".into(),
            ));
        }
        let checkpoint_body: String = transaction.query_row(
            "SELECT body FROM core_transfer_checkpoints
              WHERE task_id=?1 AND generation_id=?2",
            params![header.task_id.to_string(), header.generation_id.to_string()],
            |row| row.get(0),
        )?;
        let mut checkpoint: TransferCheckpoint = decode(&checkpoint_body)?;
        if checkpoint.schema_version != TRANSFER_MANIFEST_SCHEMA_VERSION
            || checkpoint.task_id != header.task_id
            || checkpoint.generation_id != header.generation_id
        {
            return Err(FileToolsError::ManifestCorrupt(
                "checkpoint identity does not match fragment".into(),
            ));
        }
        if header.kind == ManifestKind::Work {
            insert_transfer_segment(&transaction, header, Utc::now())?;
            transaction.commit()?;
            return Ok(SegmentCommitOutcome {
                checkpoint,
                inserted: true,
            });
        }
        checkpoint.revision = checkpoint.revision.checked_add(1).ok_or_else(|| {
            FileToolsError::ManifestCorrupt("checkpoint revision overflow".into())
        })?;
        checkpoint.committed_segments = checkpoint
            .committed_segments
            .checked_add(1)
            .ok_or_else(|| FileToolsError::ManifestCorrupt("segment count overflow".into()))?;
        checkpoint.entry_count = checkpoint
            .entry_count
            .checked_add(header.entry_count)
            .ok_or_else(|| FileToolsError::ManifestCorrupt("entry count overflow".into()))?;
        checkpoint.logical_bytes = checkpoint
            .logical_bytes
            .checked_add(header.logical_bytes)
            .ok_or_else(|| FileToolsError::ManifestCorrupt("logical byte count overflow".into()))?;
        checkpoint.aggregate.merge(&header.aggregate_delta);
        checkpoint.updated_at = Utc::now();

        let task_body: String = transaction.query_row(
            "SELECT body FROM core_tasks WHERE id=?1",
            params![header.task_id.to_string()],
            |row| row.get(0),
        )?;
        let mut task: TaskSummary = decode(&task_body)?;
        task.statistics = checkpoint.aggregate.clone();
        let encoded_task = encode(&task)?;
        insert_transfer_segment(&transaction, header, checkpoint.updated_at)?;
        transaction.execute(
            "UPDATE core_transfer_checkpoints
                SET revision=?3, committed_segments=?4, entry_count=?5,
                    logical_bytes=?6, updated_at=?7, body=?8
              WHERE task_id=?1 AND generation_id=?2",
            params![
                header.task_id.to_string(),
                header.generation_id.to_string(),
                u64_to_i64(checkpoint.revision, "checkpoint revision")?,
                u64_to_i64(checkpoint.committed_segments, "segment count")?,
                u64_to_i64(checkpoint.entry_count, "entry count")?,
                u64_to_i64(checkpoint.logical_bytes, "logical bytes")?,
                checkpoint.updated_at.to_rfc3339(),
                encode(&checkpoint)?,
            ],
        )?;
        upsert_task(&transaction, &task, &encoded_task)?;
        transaction.commit()?;
        Ok(SegmentCommitOutcome {
            checkpoint,
            inserted: true,
        })
    }

    pub fn manifest_page(
        &self,
        task_id: Uuid,
        generation_id: Uuid,
        kind: ManifestKind,
        cursor: Option<ManifestCursor>,
        limit: usize,
    ) -> Result<TransferManifestPage> {
        if !(1..=MAX_MANIFEST_PAGE_SIZE).contains(&limit) {
            return Err(FileToolsError::BadRequest(format!(
                "manifest page limit must be between 1 and {MAX_MANIFEST_PAGE_SIZE}"
            )));
        }
        let task_root = self.transfer_data_root(task_id)?;
        let mut items = Vec::with_capacity(limit);
        let mut segment_sequence = cursor.map_or(0, |value| value.segment_sequence);
        let mut entry_after = cursor.map(|value| value.entry_sequence);
        loop {
            let header =
                self.next_manifest_header(task_id, generation_id, kind, segment_sequence)?;
            let Some(header) = header else {
                return Ok(TransferManifestPage {
                    items,
                    next_cursor: None,
                });
            };
            if header.sequence != segment_sequence {
                entry_after = None;
            }
            let reader = ManifestReader::open(task_root.clone(), &header)?;
            let page = reader.page(entry_after, limit - items.len())?;
            let page_has_more = page.next_after.is_some();
            items.extend(page.items);
            if items.len() == limit {
                let entry_sequence = items
                    .last()
                    .map(|entry| entry.sequence)
                    .unwrap_or(entry_after.unwrap_or(0));
                return Ok(TransferManifestPage {
                    items,
                    next_cursor: Some(ManifestCursor {
                        segment_sequence: header.sequence,
                        entry_sequence,
                    }),
                });
            }
            if page_has_more {
                return Err(FileToolsError::Internal(
                    "manifest page cursor did not consume the requested bound".into(),
                ));
            }
            segment_sequence = header.sequence.checked_add(1).ok_or_else(|| {
                FileToolsError::ManifestCorrupt("segment sequence overflow".into())
            })?;
            entry_after = None;
        }
    }

    pub fn visit_manifest_entries(
        &self,
        task_id: Uuid,
        generation_id: Uuid,
        kind: ManifestKind,
        mut visit: impl FnMut(crate::ManifestEntry) -> Result<()>,
    ) -> Result<()> {
        let root = self.transfer_data_root(task_id)?;
        let mut sequence = 0;
        while let Some(header) =
            self.next_manifest_header(task_id, generation_id, kind, sequence)?
        {
            ManifestReader::open(root.clone(), &header)?.for_each(&mut visit)?;
            sequence = header.sequence.checked_add(1).ok_or_else(|| {
                FileToolsError::ManifestCorrupt("segment sequence overflow".into())
            })?;
        }
        Ok(())
    }

    pub fn stream_manifest_export(
        &self,
        task_id: Uuid,
        generation_id: Uuid,
        kind: ManifestKind,
        output: &mut impl Write,
    ) -> Result<u64> {
        let task_root = self.transfer_data_root(task_id)?;
        let mut sequence = 0_u64;
        let mut written = 0_u64;
        loop {
            let Some(header) = self.next_manifest_header(task_id, generation_id, kind, sequence)?
            else {
                break;
            };
            let reader = ManifestReader::open(task_root.clone(), &header)?;
            written = written.saturating_add(reader.stream_export(output)?);
            sequence = header.sequence.checked_add(1).ok_or_else(|| {
                FileToolsError::ManifestCorrupt("segment sequence overflow".into())
            })?;
        }
        Ok(written)
    }

    pub fn transfer_fragment_count(&self, task_id: Uuid) -> Result<u64> {
        let count: i64 = self.connection.lock().query_row(
            "SELECT COUNT(*) FROM core_transfer_segments WHERE task_id=?1",
            params![task_id.to_string()],
            |row| row.get(0),
        )?;
        i64_to_u64(count, "fragment count")
    }

    pub fn commit_task_event(
        &self,
        task: &mut TaskSummary,
        event: &mut TaskEvent,
        secrets: &BTreeSet<String>,
    ) -> Result<()> {
        validate_task_snapshot(task)?;
        if event.task_id != task.id {
            return Err(FileToolsError::BadRequest(
                "event task_id does not match task snapshot".into(),
            ));
        }
        let mut updated_task = task.clone();
        let mut updated_event = event.clone();
        updated_event.id = updated_task.next_event_sequence;
        updated_task.next_event_sequence = updated_task
            .next_event_sequence
            .checked_add(1)
            .ok_or_else(|| FileToolsError::BadRequest("event sequence exhausted".into()))?;
        let updated_task = redacted_projection(&updated_task, secrets)?;
        let updated_event = redacted_projection(&updated_event, secrets)?;
        let task_body = encode(&updated_task)?;
        let event_body = encode(&updated_event)?;
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        upsert_task(&transaction, &updated_task, &task_body)?;
        transaction.execute(
            "INSERT INTO core_task_events(task_id, seq, created_at, body) VALUES(?1, ?2, ?3, ?4)",
            params![
                updated_task.id.to_string(),
                updated_event.id,
                updated_event.timestamp.to_rfc3339(),
                event_body,
            ],
        )?;
        transaction.commit()?;
        *task = updated_task;
        *event = updated_event;
        Ok(())
    }

    pub fn append_records(
        &self,
        task: &mut TaskSummary,
        records: &mut [TaskRecord],
        secrets: &BTreeSet<String>,
    ) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        if records.len() > MAX_RECORD_BATCH {
            return Err(FileToolsError::BadRequest(format!(
                "record batch exceeds {MAX_RECORD_BATCH} rows"
            )));
        }
        let mut updated_task = task.clone();
        let mut updated_records = records.to_vec();
        let mut encoded = Vec::with_capacity(updated_records.len());
        for record in &mut updated_records {
            if record.task_id != task.id {
                return Err(FileToolsError::BadRequest(
                    "record task_id does not match task snapshot".into(),
                ));
            }
            record.id = updated_task.next_record_sequence;
            updated_task.next_record_sequence = updated_task
                .next_record_sequence
                .checked_add(1)
                .ok_or_else(|| FileToolsError::BadRequest("record sequence exhausted".into()))?;
            if !secrets.is_empty() || first_sensitive_key(&record.data).is_some() {
                *record = redacted_projection(record, secrets)?;
            }
            let body = encode(record)?;
            if body.len() > MAX_RECORD_BODY_BYTES {
                return Err(FileToolsError::BadRequest(format!(
                    "record body exceeds {MAX_RECORD_BODY_BYTES} bytes"
                )));
            }
            encoded.push((record.id, record.kind.clone(), record.timestamp, body));
        }
        validate_task_snapshot(&updated_task)?;
        let updated_task = redacted_projection(&updated_task, secrets)?;
        let task_body = encode(&updated_task)?;
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        upsert_task(&transaction, &updated_task, &task_body)?;
        {
            let mut statement = transaction.prepare_cached(
                "INSERT INTO core_task_records(task_id, seq, kind, created_at, body)
                 VALUES(?1, ?2, ?3, ?4, ?5)",
            )?;
            let task_id = updated_task.id.to_string();
            for (sequence, kind, created_at, body) in encoded {
                statement.execute(params![
                    task_id,
                    sequence,
                    kind,
                    created_at.to_rfc3339(),
                    body,
                ])?;
            }
        }
        transaction.commit()?;
        *task = updated_task;
        records.swap_with_slice(&mut updated_records);
        Ok(())
    }

    pub fn events_page(
        &self,
        task_id: Uuid,
        after: i64,
        limit: usize,
    ) -> Result<TaskPage<TaskEvent>> {
        query_page(
            &self.connection.lock(),
            "core_task_events",
            task_id,
            after,
            limit,
            None,
        )
    }

    pub fn latest_event_sequence_by_kind(&self, task_id: Uuid, kind: &str) -> Result<Option<i64>> {
        let connection = self.connection.lock();
        Ok(connection.query_row(
            "SELECT MAX(seq) FROM core_task_events
             WHERE task_id = ?1 AND json_extract(body, '$.kind') = ?2",
            params![task_id.to_string(), kind],
            |row| row.get(0),
        )?)
    }

    pub fn records_page(
        &self,
        task_id: Uuid,
        after: i64,
        limit: usize,
        kind: Option<&str>,
    ) -> Result<TaskPage<TaskRecord>> {
        query_page(
            &self.connection.lock(),
            "core_task_records",
            task_id,
            after,
            limit,
            kind,
        )
    }

    /// Returns the current effective failed or warning transfer outcomes
    /// without materializing the task's complete record history in memory.
    pub fn current_failure_records_page(
        &self,
        task_id: Uuid,
        after: i64,
        limit: usize,
    ) -> Result<TaskPage<TaskRecord>> {
        let limit = checked_limit(limit)?;
        let connection = self.connection.lock();
        let mut statement = connection.prepare(
            "WITH ranked AS (
               SELECT seq, body,
                      json_extract(body, '$.data.source') AS source,
                      json_extract(body, '$.data.destination') AS destination,
                      json_extract(body, '$.data.status') AS status,
                      ROW_NUMBER() OVER (
                        PARTITION BY json_extract(body, '$.data.source'), json_extract(body, '$.data.destination')
                        ORDER BY CASE json_extract(body, '$.data.status')
                          WHEN 'succeeded' THEN 3
                          WHEN 'skipped' THEN 2
                          WHEN 'failed' THEN 1
                          WHEN 'warning' THEN 0
                          ELSE -1 END DESC, seq DESC
                      ) AS rank
                 FROM core_task_records
                WHERE task_id = ?1 AND kind = 'transfer_item'
             )
             SELECT seq, body FROM ranked
              WHERE rank = 1 AND status IN ('failed', 'warning') AND seq > ?2
              ORDER BY seq LIMIT ?3",
        )?;
        let rows = statement
            .query_map(params![task_id.to_string(), after, limit as i64], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
        let mut items = Vec::new();
        let mut last = None;
        for row in rows {
            let (sequence, body) = row?;
            last = Some(sequence);
            items.push(decode(&body)?);
        }
        Ok(TaskPage {
            next_after: (items.len() == limit).then_some(last).flatten(),
            items,
        })
    }

    /// Compatibility projection used by existing retry callers. Adapter
    /// layers may apply stricter file-only eligibility rules to this page.
    pub fn retryable_records_page(
        &self,
        task_id: Uuid,
        after: i64,
        limit: usize,
    ) -> Result<TaskPage<TaskRecord>> {
        self.current_failure_records_page(task_id, after, limit)
    }

    /// Creates a durable retry manifest. Rows are appended and consumed in
    /// bounded pages so a large failed set never becomes one JSON request.
    pub fn create_batch_manifest(&self, source_task_id: Uuid) -> Result<Uuid> {
        let id = Uuid::new_v4();
        self.connection.lock().execute(
            "INSERT INTO core_batch_manifests(id, source_task_id, created_at) VALUES(?1, ?2, ?3)",
            params![
                id.to_string(),
                source_task_id.to_string(),
                Utc::now().to_rfc3339()
            ],
        )?;
        Ok(id)
    }

    /// Deletes a retry manifest and its items. The operation is idempotent so
    /// cleanup can safely run from both preflight expiry and task terminalization.
    pub fn delete_batch_manifest(&self, manifest_id: Uuid) -> Result<()> {
        self.connection.lock().execute(
            "DELETE FROM core_batch_manifests WHERE id=?1",
            params![manifest_id.to_string()],
        )?;
        Ok(())
    }

    /// Release manifests belonging to terminal tasks after a crash or restart.
    pub fn cleanup_terminal_batch_manifests(&self) -> Result<()> {
        self.connection.lock().execute(
            "DELETE FROM core_batch_manifests
              WHERE id IN (
                SELECT json_extract(body, '$.request.batch_manifest_id')
                  FROM core_tasks
                 WHERE status IN ('succeeded', 'partial', 'failed', 'cancelled', 'interrupted')
                   AND json_extract(body, '$.request.batch_manifest_id') IS NOT NULL
              )",
            [],
        )?;
        Ok(())
    }

    /// No preflight session survives startup. Its unclaimed manifest can now expire.
    pub fn cleanup_batch_manifests_on_startup(&self) -> Result<()> {
        self.cleanup_terminal_batch_manifests()?;
        self.connection.lock().execute(
            "DELETE FROM core_batch_manifests WHERE id NOT IN (
                SELECT json_extract(body, '$.request.batch_manifest_id') FROM core_tasks
                WHERE json_extract(body, '$.request.batch_manifest_id') IS NOT NULL)",
            [],
        )?;
        Ok(())
    }

    pub fn append_batch_manifest_items(
        &self,
        manifest_id: Uuid,
        items: &[TaskBatchItem],
    ) -> Result<()> {
        if items.len() > MAX_RECORD_BATCH {
            return Err(FileToolsError::BadRequest(format!(
                "manifest batch exceeds {MAX_RECORD_BATCH} rows"
            )));
        }
        if items.is_empty() {
            return Ok(());
        }
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut statement = transaction.prepare(
            "INSERT INTO core_batch_manifest_items(manifest_id, seq, body)
             VALUES(?1, (SELECT COALESCE(MAX(seq), 0) + 1 FROM core_batch_manifest_items WHERE manifest_id=?1), ?2)",
        )?;
        for item in items {
            let body = encode(item)?;
            if body.len() > MAX_RECORD_BODY_BYTES {
                return Err(FileToolsError::BadRequest(
                    "manifest item body exceeds 256 KiB".into(),
                ));
            }
            statement.execute(params![manifest_id.to_string(), body])?;
        }
        drop(statement);
        transaction.commit()?;
        Ok(())
    }

    pub fn batch_manifest_page(
        &self,
        manifest_id: Uuid,
        after: i64,
        limit: usize,
    ) -> Result<TaskPage<TaskBatchItem>> {
        let limit = checked_limit(limit)?;
        let connection = self.connection.lock();
        let mut statement = connection.prepare(
            "SELECT seq, body FROM core_batch_manifest_items
             WHERE manifest_id=?1 AND seq>?2 ORDER BY seq LIMIT ?3",
        )?;
        let rows = statement.query_map(
            params![manifest_id.to_string(), after, limit as i64],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )?;
        let mut items = Vec::new();
        let mut last = None;
        for row in rows {
            let (seq, body) = row?;
            last = Some(seq);
            items.push(decode(&body)?);
        }
        Ok(TaskPage {
            next_after: (items.len() == limit).then_some(last).flatten(),
            items,
        })
    }

    pub fn batch_manifest_count(&self, manifest_id: Uuid) -> Result<u64> {
        let count: i64 = self.connection.lock().query_row(
            "SELECT COUNT(*) FROM core_batch_manifest_items WHERE manifest_id=?1",
            params![manifest_id.to_string()],
            |row| row.get(0),
        )?;
        Ok(u64::try_from(count).unwrap_or(u64::MAX))
    }

    pub fn settings(&self) -> Result<AppSettings> {
        self.connection
            .lock()
            .query_row(
                "SELECT value FROM core_settings WHERE key='application'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|value| decode_settings(&value))
            .transpose()
            .map(|settings| settings.unwrap_or_default())
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        validate_settings(settings)?;
        self.connection.lock().execute(
            "INSERT INTO core_settings(key, value, updated_at) VALUES('application', ?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
            params![encode(settings)?, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn obsutil_manager_state(&self) -> Result<ObsutilManagerState> {
        self.connection
            .lock()
            .query_row(
                "SELECT value FROM core_settings WHERE key='obsutil_manager'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|value| decode::<ObsutilManagerState>(&value))
            .transpose()
            .and_then(|state| {
                let state = state.unwrap_or_default();
                state.validate()?;
                Ok(state)
            })
    }

    pub fn save_obsutil_manager_state(&self, state: &ObsutilManagerState) -> Result<()> {
        state.validate()?;
        self.connection.lock().execute(
            "INSERT INTO core_settings(key, value, updated_at) VALUES('obsutil_manager', ?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
            params![encode(state)?, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn save_external_profile(&self, profile: &ObsProfile) -> Result<()> {
        if !matches!(
            profile.kind,
            crate::domain::ProfileKind::ExternalConfig { .. }
        ) {
            return Err(FileToolsError::BadRequest(
                "save_external_profile requires an external profile".into(),
            ));
        }
        self.save_profile_with_ciphertext(profile, None)
    }

    pub fn save_aws_shared_profile(&self, profile: &ObsProfile) -> Result<()> {
        if !matches!(profile.kind, crate::domain::ProfileKind::AwsSharedProfile) {
            return Err(FileToolsError::BadRequest(
                "save_aws_shared_profile requires an AWS shared profile".into(),
            ));
        }
        self.save_profile_with_ciphertext(profile, None)
    }

    pub fn save_managed_profile(
        &self,
        profile: &ObsProfile,
        credentials: &ManagedCredentials,
        protector: &dyn SecretProtector,
    ) -> Result<()> {
        if !matches!(
            profile.kind,
            crate::domain::ProfileKind::ManagedWindowsSecret { .. }
                | crate::domain::ProfileKind::ManagedSecret { .. }
        ) {
            return Err(FileToolsError::BadRequest(
                "save_managed_profile requires a managed profile".into(),
            ));
        }
        validate_managed_credentials(credentials)?;
        let plaintext = serde_json::to_vec(credentials)?;
        let secret_ref = match &profile.kind {
            crate::domain::ProfileKind::ManagedWindowsSecret { secret_ref }
            | crate::domain::ProfileKind::ManagedSecret { secret_ref } => secret_ref,
            _ => unreachable!("managed profile kind was validated above"),
        };
        let ciphertext = protector.protect_for(secret_ref, &plaintext)?;
        if ciphertext.is_empty() || ciphertext == plaintext {
            return Err(FileToolsError::SecretUnavailable(
                "secret protector did not produce protected ciphertext".into(),
            ));
        }
        self.save_profile_with_ciphertext(profile, Some(&ciphertext))
    }

    fn save_profile_with_ciphertext(
        &self,
        profile: &ObsProfile,
        encrypted_secret: Option<&[u8]>,
    ) -> Result<()> {
        let mut profile = profile.clone();
        profile.default_bucket = crate::paths::normalize_obs_bucket_name(
            profile.default_bucket.as_deref().unwrap_or_default(),
        )?;
        validate_profile(&profile, encrypted_secret)?;
        let body = encode(&profile)?;
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO core_profiles(id, body) VALUES(?1, ?2)
             ON CONFLICT(id) DO UPDATE SET body=excluded.body",
            params![profile.id.to_string(), body],
        )?;
        if let Some(ciphertext) = encrypted_secret {
            transaction.execute(
                "INSERT INTO core_profile_secrets(profile_id, ciphertext) VALUES(?1, ?2)
                 ON CONFLICT(profile_id) DO UPDATE SET ciphertext=excluded.ciphertext",
                params![profile.id.to_string(), ciphertext],
            )?;
        } else {
            transaction.execute(
                "DELETE FROM core_profile_secrets WHERE profile_id=?1",
                params![profile.id.to_string()],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn profile(&self, id: Uuid) -> Result<Option<ObsProfile>> {
        self.connection
            .lock()
            .query_row(
                "SELECT body FROM core_profiles WHERE id=?1",
                params![id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|body| decode_profile(&body))
            .transpose()
    }

    pub fn profiles(&self) -> Result<Vec<ObsProfile>> {
        let connection = self.connection.lock();
        let mut statement = connection.prepare("SELECT body FROM core_profiles ORDER BY id")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        rows.map(|row| decode_profile(&row?)).collect()
    }

    pub fn encrypted_profile_secret(&self, id: Uuid) -> Result<Option<Vec<u8>>> {
        Ok(self
            .connection
            .lock()
            .query_row(
                "SELECT ciphertext FROM core_profile_secrets WHERE profile_id=?1",
                params![id.to_string()],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn managed_credentials(
        &self,
        id: Uuid,
        protector: &dyn SecretProtector,
    ) -> Result<Option<ManagedCredentials>> {
        let profile = self.profile(id)?.ok_or_else(|| {
            FileToolsError::SecretUnavailable("managed profile is missing".into())
        })?;
        let secret_ref = match profile.kind {
            crate::domain::ProfileKind::ManagedWindowsSecret { secret_ref }
                if secret_ref == format!("dpapi:{id}") =>
            {
                secret_ref
            }
            crate::domain::ProfileKind::ManagedSecret { secret_ref }
                if valid_platform_secret_ref(&secret_ref, id) =>
            {
                secret_ref
            }
            _ => {
                return Err(FileToolsError::SecretUnavailable(
                    "managed profile secret reference does not match the profile".into(),
                ))
            }
        };
        let Some(ciphertext) = self.encrypted_profile_secret(id)? else {
            return Err(FileToolsError::SecretUnavailable(
                "managed profile ciphertext is missing".into(),
            ));
        };
        let plaintext = protector.unprotect_for(&secret_ref, &ciphertext)?;
        let credentials: ManagedCredentials =
            serde_json::from_slice(&plaintext).map_err(|error| {
                FileToolsError::SecretUnavailable(format!(
                    "managed profile credentials are invalid: {error}"
                ))
            })?;
        validate_managed_credentials(&credentials)?;
        Ok(Some(credentials))
    }

    pub fn delete_profile(&self, id: Uuid) -> Result<()> {
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "DELETE FROM core_profile_secrets WHERE profile_id=?1",
            params![id.to_string()],
        )?;
        transaction.execute(
            "DELETE FROM core_profiles WHERE id=?1",
            params![id.to_string()],
        )?;
        let stored_settings = transaction
            .query_row(
                "SELECT value FROM core_settings WHERE key='application'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if let Some(value) = stored_settings {
            let mut settings: AppSettings = decode(&value)?;
            if settings.active_obs_profile_id == Some(id) {
                settings.active_obs_profile_id = None;
                transaction.execute(
                    "UPDATE core_settings SET value=?1, updated_at=?2 WHERE key='application'",
                    params![encode(&settings)?, Utc::now().to_rfc3339()],
                )?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn apply_retention(
        &self,
        settings: &AppSettings,
        now: DateTime<Utc>,
    ) -> Result<RetentionResult> {
        validate_settings(settings)?;
        let successful_cutoff =
            now - ChronoDuration::days(settings.successful_task_retention_days as i64);
        let failed_cutoff = now - ChronoDuration::days(settings.failed_task_retention_days as i64);
        let log_cutoff = now - ChronoDuration::days(settings.log_retention_days as i64);
        let _retention = self.retention.lock();
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let expired_ids = collect_expired_task_ids(&transaction, successful_cutoff, failed_cutoff)?;
        let mut deleted_records = 0;
        let mut deleted_events = transaction.execute(
            "DELETE FROM core_task_events WHERE created_at < ?1",
            params![log_cutoff.to_rfc3339()],
        )?;
        for id in &expired_ids {
            deleted_records += transaction.execute(
                "DELETE FROM core_task_records WHERE task_id=?1",
                params![id],
            )?;
            deleted_events += transaction
                .execute("DELETE FROM core_task_events WHERE task_id=?1", params![id])?;
            transaction.execute(
                "INSERT OR IGNORE INTO core_metadata(key,value) VALUES ('retention/' || ?1, ?1)",
                params![id],
            )?;
            transaction.execute("DELETE FROM core_tasks WHERE id=?1", params![id])?;
            transaction.execute(
                "DELETE FROM core_batch_manifests WHERE source_task_id=?1",
                params![id],
            )?;
        }
        let profiles_preserved: i64 =
            transaction.query_row("SELECT COUNT(*) FROM core_profiles", [], |row| row.get(0))?;
        transaction.commit()?;
        // Deletion is durably queued with the task row change. A locked file can be retried on the next retention pass.
        let mut pending = connection.prepare("SELECT value FROM core_metadata WHERE key GLOB 'retention/*' AND NOT EXISTS (SELECT 1 FROM core_tasks WHERE id=value)")?;
        let ids = pending
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(pending);
        drop(connection);
        let mut first_error = None;
        for id in ids {
            if let Err(error) = TransferDataRoot::reclaim(&self.app_data_root, parse_uuid(&id)?) {
                first_error.get_or_insert(error);
                continue;
            }
            self.connection.lock().execute(
                "DELETE FROM core_metadata WHERE key='retention/' || ?1",
                [id],
            )?;
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(RetentionResult {
            deleted_tasks: expired_ids.len(),
            deleted_records,
            deleted_events,
            profiles_preserved: profiles_preserved.try_into().unwrap_or(usize::MAX),
        })
    }

    pub fn reconcile_all_transfer_data(&self) -> Result<Vec<(Uuid, Uuid, ReconcileReport)>> {
        let generations = {
            let connection = self.connection.lock();
            let mut statement = connection.prepare(
                "SELECT task_id, generation_id FROM core_transfer_generations
                  WHERE state IN ('active', 'recoverable')
                  ORDER BY updated_at, task_id, generation_id",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut generations = Vec::new();
            for row in rows {
                let (task_id, generation_id) = row?;
                generations.push((parse_uuid(&task_id)?, parse_uuid(&generation_id)?));
            }
            generations
        };
        let mut reports = Vec::with_capacity(generations.len());
        for (task_id, generation_id) in generations {
            let report = self.reconcile_task(task_id, generation_id)?;
            reports.push((task_id, generation_id, report));
        }
        Ok(reports)
    }

    pub fn reconcile_task(&self, task_id: Uuid, generation_id: Uuid) -> Result<ReconcileReport> {
        let generation = self
            .transfer_generation(task_id, generation_id)?
            .ok_or_else(|| FileToolsError::NotFound("transfer generation".into()))?;
        let task_root = self.transfer_data_root(task_id)?;
        let directory = task_root.generation_directory(generation_id)?;
        if !directory.exists() {
            return Ok(ReconcileReport::default());
        }
        let mut report = ReconcileReport::default();
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let metadata = fs::symlink_metadata(&path)?;
            if is_transfer_partial(&name) {
                match task_root.quarantine(&path) {
                    Ok(relative_path) => {
                        report.quarantined_partial = report.quarantined_partial.saturating_add(1);
                        push_reconcile_diagnostic(
                            &mut report,
                            relative_path,
                            "unsealed partial fragment",
                        );
                    }
                    Err(error) => push_reconcile_diagnostic(
                        &mut report,
                        task_root
                            .relative_path(&path)
                            .unwrap_or_else(|_| name.clone()),
                        &format!(
                            "partial fragment could not be isolated: {}",
                            error.code().as_str()
                        ),
                    ),
                }
                continue;
            }
            if !metadata.is_file() || crate::paths::is_reparse_or_symlink(&metadata) {
                push_reconcile_diagnostic(
                    &mut report,
                    task_root.relative_path(&path).unwrap_or(name),
                    "non-regular fragment rejected",
                );
                continue;
            }
            let reader = ManifestReader::inspect(task_root.clone(), &path);
            let reader = match reader {
                Ok(reader)
                    if reader.header().generation_id == generation_id
                        && reader.header().engine == generation.engine =>
                {
                    reader
                }
                Ok(_) => {
                    let relative = task_root.quarantine(&path)?;
                    report.quarantined_corrupt = report.quarantined_corrupt.saturating_add(1);
                    push_reconcile_diagnostic(
                        &mut report,
                        relative,
                        "fragment generation identity mismatch",
                    );
                    continue;
                }
                Err(error) => {
                    let relative = task_root.quarantine(&path)?;
                    report.quarantined_corrupt = report.quarantined_corrupt.saturating_add(1);
                    push_reconcile_diagnostic(
                        &mut report,
                        relative,
                        &format!("corrupt fragment rejected: {}", error.code().as_str()),
                    );
                    continue;
                }
            };
            match self.commit_segment(reader.header()) {
                Ok(outcome) if outcome.inserted => {
                    report.imported = report.imported.saturating_add(1);
                }
                Ok(_) => {
                    report.already_indexed = report.already_indexed.saturating_add(1);
                }
                Err(error) => {
                    let relative = task_root.quarantine(&path)?;
                    report.quarantined_corrupt = report.quarantined_corrupt.saturating_add(1);
                    push_reconcile_diagnostic(
                        &mut report,
                        relative,
                        &format!("fragment index conflict: {}", error.code().as_str()),
                    );
                }
            }
        }
        Ok(report)
    }

    pub fn transfer_checkpoint_is_valid(&self, task_id: Uuid, generation_id: Uuid) -> Result<bool> {
        let task = match self.task(task_id)? {
            Some(task) => task,
            None => return Ok(false),
        };
        let checkpoint = match self.transfer_checkpoint(task_id, generation_id)? {
            Some(checkpoint) => checkpoint,
            None => return Ok(false),
        };
        if checkpoint.schema_version != TRANSFER_MANIFEST_SCHEMA_VERSION
            || checkpoint.task_id != task_id
            || checkpoint.generation_id != generation_id
            || checkpoint.committed_segments != checkpoint.revision
            || checkpoint.aggregate != task.statistics
        {
            return Ok(false);
        }
        let headers = {
            let connection = self.connection.lock();
            let (segments, entries, logical_bytes): (i64, i64, i64) = connection.query_row(
                "SELECT COUNT(*), COALESCE(SUM(entry_count), 0), COALESCE(SUM(logical_bytes), 0)
                   FROM core_transfer_segments
                  WHERE task_id=?1 AND generation_id=?2 AND kind<>'work'",
                params![task_id.to_string(), generation_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            if i64_to_u64(segments, "segment count")? != checkpoint.committed_segments
                || i64_to_u64(entries, "entry count")? != checkpoint.entry_count
                || i64_to_u64(logical_bytes, "logical bytes")? != checkpoint.logical_bytes
            {
                return Ok(false);
            }
            let mut statement = connection.prepare(
                "SELECT body FROM core_transfer_segments
                  WHERE task_id=?1 AND generation_id=?2
                  ORDER BY kind, sequence",
            )?;
            let rows = statement.query_map(
                params![task_id.to_string(), generation_id.to_string()],
                |row| row.get::<_, String>(0),
            )?;
            let mut headers = Vec::new();
            for row in rows {
                headers.push(decode::<ManifestHeader>(&row?)?);
            }
            headers
        };
        let task_root = self.transfer_data_root(task_id)?;
        for header in headers {
            if ManifestReader::open(task_root.clone(), &header).is_err() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub fn recoverable_checkpoint(&self, task_id: Uuid) -> Result<Option<TransferCheckpoint>> {
        let generations = {
            let connection = self.connection.lock();
            let mut statement = connection.prepare(
                "SELECT generation_id FROM core_transfer_generations
                  WHERE task_id=?1 AND state IN ('active', 'recoverable')
                  ORDER BY updated_at DESC",
            )?;
            let rows =
                statement.query_map(params![task_id.to_string()], |row| row.get::<_, String>(0))?;
            let mut generations = Vec::new();
            for row in rows {
                generations.push(parse_uuid(&row?)?);
            }
            generations
        };
        for generation_id in generations {
            if self.transfer_checkpoint_is_valid(task_id, generation_id)? {
                return self.transfer_checkpoint(task_id, generation_id);
            }
        }
        Ok(None)
    }

    fn next_manifest_header(
        &self,
        task_id: Uuid,
        generation_id: Uuid,
        kind: ManifestKind,
        minimum_sequence: u64,
    ) -> Result<Option<ManifestHeader>> {
        self.connection
            .lock()
            .query_row(
                "SELECT body FROM core_transfer_segments
                  WHERE task_id=?1 AND generation_id=?2 AND kind=?3 AND sequence>=?4
                  ORDER BY sequence LIMIT 1",
                params![
                    task_id.to_string(),
                    generation_id.to_string(),
                    kind.as_str(),
                    u64_to_i64(minimum_sequence, "segment sequence")?,
                ],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|body| decode(&body))
            .transpose()
    }

    pub fn recover_interrupted_tasks(&self, now: DateTime<Utc>) -> Result<usize> {
        let active = {
            let connection = self.connection.lock();
            let mut statement = connection.prepare(
                "SELECT id, body FROM core_tasks
                  WHERE status IN ('queued', 'running', 'cancelling')",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut active = Vec::new();
            for row in rows {
                let (id, body) = row?;
                active.push((id, decode::<TaskSummary>(&body)?));
            }
            active
        };
        let mut recovered = Vec::with_capacity(active.len());
        for (id, mut task) in active {
            let checkpoint = self.recoverable_checkpoint(task.id)?;
            if let Some(checkpoint) = checkpoint {
                task.status = TaskStatus::Recoverable;
                task.finished_at = None;
                task.error = None;
                recovered.push((id, task, Some(checkpoint.generation_id)));
            } else {
                task.status = TaskStatus::Interrupted;
                task.finished_at = Some(now);
                task.error = Some(ErrorProjection {
                    code: ErrorCode::FtShuttingDown.as_str().into(),
                    message: "task was interrupted by a previous process exit".into(),
                });
                recovered.push((id, task, None));
            }
        }
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (id, task, generation_id) in &recovered {
            transaction.execute(
                "UPDATE core_tasks SET status=?2, finished_at=?3, body=?4 WHERE id=?1",
                params![
                    id,
                    status_name(task.status),
                    task.finished_at.map(|value| value.to_rfc3339()),
                    encode(task)?,
                ],
            )?;
            if let Some(generation_id) = generation_id {
                let body: String = transaction.query_row(
                    "SELECT body FROM core_transfer_generations
                      WHERE task_id=?1 AND generation_id=?2",
                    params![id, generation_id.to_string()],
                    |row| row.get(0),
                )?;
                let mut generation: TransferGeneration = decode(&body)?;
                generation.state = TransferGenerationState::Recoverable;
                generation.updated_at = now;
                transaction.execute(
                    "UPDATE core_transfer_generations
                        SET state='recoverable', updated_at=?3, body=?4
                      WHERE task_id=?1 AND generation_id=?2",
                    params![
                        id,
                        generation_id.to_string(),
                        now.to_rfc3339(),
                        encode(&generation)?,
                    ],
                )?;
            }
        }
        transaction.commit()?;
        Ok(recovered.len())
    }

    pub fn checkpoint_wal(&self) -> Result<()> {
        self.connection
            .lock()
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }
}

fn migrate(connection: &mut Connection) -> Result<()> {
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > DATABASE_SCHEMA_VERSION {
        return Err(FileToolsError::Internal(format!(
            "database schema version {version} is newer than supported version {DATABASE_SCHEMA_VERSION}"
        )));
    }
    if version < 1 {
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute_batch(
            "CREATE TABLE core_tasks (
                id TEXT PRIMARY KEY,
                status TEXT NOT NULL,
                created_at TEXT NOT NULL,
                finished_at TEXT,
                body TEXT NOT NULL
             );
             CREATE INDEX idx_core_tasks_status_created ON core_tasks(status, created_at);
             CREATE TABLE core_task_events (
                task_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                body TEXT NOT NULL,
                PRIMARY KEY(task_id, seq)
             );
             CREATE INDEX idx_core_task_events_created ON core_task_events(created_at);
             CREATE TABLE core_task_records (
                task_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                kind TEXT NOT NULL,
                created_at TEXT NOT NULL,
                body TEXT NOT NULL,
                PRIMARY KEY(task_id, seq)
             );
             CREATE INDEX idx_core_task_records_kind_seq ON core_task_records(task_id, kind, seq);
             CREATE TABLE core_profiles (id TEXT PRIMARY KEY, body TEXT NOT NULL);
             CREATE TABLE core_profile_secrets (profile_id TEXT PRIMARY KEY, ciphertext BLOB NOT NULL);
             CREATE TABLE core_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT NOT NULL);
             CREATE TABLE core_metadata (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )?;
        transaction.execute(
            "INSERT INTO core_metadata(key, value) VALUES('generation', 'tauri2-core-v1')",
            [],
        )?;
        transaction.pragma_update(None, "user_version", 1_i64)?;
        transaction.commit()?;
    }
    if version < 2 {
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute_batch(
            "CREATE TABLE IF NOT EXISTS core_batch_manifests (
                id TEXT PRIMARY KEY,
                source_task_id TEXT NOT NULL,
                created_at TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_core_batch_manifests_source
                 ON core_batch_manifests(source_task_id);
             CREATE TABLE IF NOT EXISTS core_batch_manifest_items (
                manifest_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                body TEXT NOT NULL,
                PRIMARY KEY(manifest_id, seq),
                FOREIGN KEY(manifest_id) REFERENCES core_batch_manifests(id) ON DELETE CASCADE
             );
             CREATE INDEX IF NOT EXISTS idx_core_batch_manifest_items_seq
                 ON core_batch_manifest_items(manifest_id, seq);

             CREATE TABLE IF NOT EXISTS core_transfer_generations (
                task_id TEXT NOT NULL,
                generation_id TEXT NOT NULL,
                engine TEXT NOT NULL,
                state TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                body TEXT NOT NULL,
                PRIMARY KEY(task_id, generation_id),
                FOREIGN KEY(task_id) REFERENCES core_tasks(id) ON DELETE CASCADE
             );
             CREATE UNIQUE INDEX IF NOT EXISTS idx_core_transfer_generation_open
                 ON core_transfer_generations(task_id)
                 WHERE state IN ('active', 'recoverable');
             CREATE INDEX IF NOT EXISTS idx_core_transfer_generation_state
                 ON core_transfer_generations(state, updated_at);

             CREATE TABLE IF NOT EXISTS core_transfer_segments (
                task_id TEXT NOT NULL,
                generation_id TEXT NOT NULL,
                segment_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                sequence INTEGER NOT NULL CHECK(sequence >= 0),
                relative_path TEXT NOT NULL,
                entry_count INTEGER NOT NULL CHECK(entry_count >= 0),
                logical_bytes INTEGER NOT NULL CHECK(logical_bytes >= 0),
                uncompressed_bytes INTEGER NOT NULL CHECK(uncompressed_bytes >= 0),
                compressed_bytes INTEGER NOT NULL CHECK(compressed_bytes > 0),
                sha256 TEXT NOT NULL,
                created_at TEXT NOT NULL,
                committed_at TEXT NOT NULL,
                body TEXT NOT NULL,
                PRIMARY KEY(task_id, generation_id, segment_id),
                UNIQUE(task_id, generation_id, kind, sequence),
                FOREIGN KEY(task_id, generation_id)
                    REFERENCES core_transfer_generations(task_id, generation_id)
                    ON DELETE CASCADE
             );
             CREATE INDEX IF NOT EXISTS idx_core_transfer_segments_page
                 ON core_transfer_segments(task_id, generation_id, kind, sequence);

             CREATE TABLE IF NOT EXISTS core_transfer_checkpoints (
                task_id TEXT NOT NULL,
                generation_id TEXT NOT NULL,
                revision INTEGER NOT NULL CHECK(revision >= 0),
                committed_segments INTEGER NOT NULL CHECK(committed_segments >= 0),
                entry_count INTEGER NOT NULL CHECK(entry_count >= 0),
                logical_bytes INTEGER NOT NULL CHECK(logical_bytes >= 0),
                updated_at TEXT NOT NULL,
                body TEXT NOT NULL,
                PRIMARY KEY(task_id, generation_id),
                FOREIGN KEY(task_id, generation_id)
                    REFERENCES core_transfer_generations(task_id, generation_id)
                    ON DELETE CASCADE
             );",
        )?;
        transaction.pragma_update(None, "user_version", 2_i64)?;
        transaction.commit()?;
    }
    if version < 3 {
        migrate_to_schema_v3(connection)?;
    }

    // Older clients persisted the one-hour default when saving unrelated settings.
    // Mark fresh databases too, so selecting one hour later survives a restart.
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let first_open = transaction.execute(
        "INSERT OR IGNORE INTO core_metadata(key, value) VALUES('settings/seven_day_timeout', '1')",
        [],
    )? == 1;
    if first_open {
        let seconds = u64_to_i64(AppSettings::MAX_COMMAND_TIMEOUT_SECONDS, "command timeout")?;
        transaction.execute(
            "UPDATE core_settings
             SET value=json_set(value, '$.command_timeout_seconds', ?1), updated_at=?2
             WHERE key='application' AND json_valid(value)
               AND json_extract(value, '$.command_timeout_seconds')=3600",
            params![seconds, Utc::now().to_rfc3339()],
        )?;
    }
    transaction.commit()?;
    Ok(())
}

fn migrate_to_schema_v3(connection: &mut Connection) -> Result<()> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = Utc::now();

    if let Some(settings) = transaction
        .query_row(
            "SELECT value FROM core_settings WHERE key='application'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    {
        let migrated = migrate_settings_value_to_v3(&settings)?;
        transaction.execute(
            "UPDATE core_settings SET value=?1, updated_at=?2 WHERE key='application'",
            params![migrated, now.to_rfc3339()],
        )?;
    }

    let profiles = {
        let mut statement =
            transaction.prepare("SELECT id, body FROM core_profiles ORDER BY id")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut profiles = Vec::new();
        for row in rows {
            profiles.push(row?);
        }
        profiles
    };
    for (id, body) in profiles {
        transaction.execute(
            "UPDATE core_profiles SET body=?2 WHERE id=?1",
            params![id, migrate_profile_value_to_v3(&body)?],
        )?;
    }

    let legacy_generations = {
        let mut statement = transaction.prepare(
            "SELECT task_id, generation_id, body FROM core_transfer_generations
              WHERE engine='obsutil' AND state IN ('active', 'recoverable')
              ORDER BY task_id, generation_id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut generations = Vec::new();
        for row in rows {
            generations.push(row?);
        }
        generations
    };
    let mut affected_tasks = BTreeSet::new();
    for (task_id, generation_id, body) in legacy_generations {
        let mut generation: TransferGeneration = decode(&body)?;
        if generation.engine != TransferEngine::Obsutil {
            return Err(FileToolsError::ManifestCorrupt(
                "legacy generation engine column does not match its body".into(),
            ));
        }
        generation.state = TransferGenerationState::Abandoned;
        generation.updated_at = now;
        transaction.execute(
            "UPDATE core_transfer_generations
                SET state='abandoned', updated_at=?3, body=?4
              WHERE task_id=?1 AND generation_id=?2",
            params![
                task_id,
                generation_id,
                now.to_rfc3339(),
                encode(&generation)?,
            ],
        )?;
        affected_tasks.insert(task_id);
    }

    for task_id in affected_tasks {
        let body: String = transaction.query_row(
            "SELECT body FROM core_tasks WHERE id=?1",
            params![task_id],
            |row| row.get(0),
        )?;
        let mut task: TaskSummary = decode(&body)?;
        if matches!(
            task.status,
            TaskStatus::Queued
                | TaskStatus::Running
                | TaskStatus::Cancelling
                | TaskStatus::Recoverable
        ) {
            task.status = TaskStatus::Interrupted;
            task.finished_at = Some(now);
            task.error = Some(ErrorProjection {
                code: ErrorCode::FtAwsCliIncompatible.as_str().into(),
                message: "legacy obsutil generation cannot be resumed by AWS CLI".into(),
            });
            transaction.execute(
                "UPDATE core_tasks SET status='interrupted', finished_at=?2, body=?3 WHERE id=?1",
                params![task_id, now.to_rfc3339(), encode(&task)?],
            )?;
        }
    }

    transaction.pragma_update(None, "user_version", 3_i64)?;
    transaction.commit()?;
    Ok(())
}

fn migrate_settings_value_to_v3(value: &str) -> Result<String> {
    let mut value: serde_json::Value = serde_json::from_str(value)?;
    let object = value.as_object_mut().ok_or_else(|| {
        FileToolsError::BadRequest("application settings must be a JSON object".into())
    })?;
    let legacy_path = object
        .remove("obsutil_path")
        .and_then(|value| value.as_str().map(str::to_owned))
        .filter(|path| !path.trim().is_empty());
    object.remove("obsutil_source");
    if !object.contains_key("aws_cli_source") {
        object.insert("aws_cli_source".into(), "managed_installer".into());
    }
    if !object.contains_key("aws_cli_path") {
        object.insert("aws_cli_path".into(), serde_json::Value::Null);
    }
    if !object.contains_key("legacy_obsutil_path") {
        if let Some(path) = legacy_path {
            object.insert("legacy_obsutil_path".into(), path.into());
        }
    }
    let settings: AppSettings = serde_json::from_value(value)?;
    validate_settings(&settings)?;
    encode(&settings)
}

fn migrate_profile_value_to_v3(value: &str) -> Result<String> {
    let mut value: serde_json::Value = serde_json::from_str(value)?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| FileToolsError::BadRequest("OBS profile must be a JSON object".into()))?;
    if !object.contains_key("legacy_default_args") {
        let legacy_args = object
            .remove("default_args")
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        object.insert("legacy_default_args".into(), legacy_args);
    } else {
        object.remove("default_args");
    }

    let legacy_config_path = object
        .get("kind")
        .and_then(serde_json::Value::as_object)
        .filter(|kind| {
            kind.get("kind").and_then(serde_json::Value::as_str) == Some("external_config")
        })
        .and_then(|kind| kind.get("path"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    if let Some(path) = legacy_config_path {
        object.insert(
            "kind".into(),
            serde_json::json!({
                "kind": "legacy_profile_selection_required",
                "legacy_config_path": path,
            }),
        );
    }

    let selection_required = object
        .get("kind")
        .and_then(serde_json::Value::as_object)
        .and_then(|kind| kind.get("kind"))
        .and_then(serde_json::Value::as_str)
        == Some("legacy_profile_selection_required");
    let aws = object
        .entry("aws")
        .or_insert_with(|| serde_json::Value::Object(Default::default()))
        .as_object_mut()
        .ok_or_else(|| {
            FileToolsError::BadRequest("profile AWS settings must be an object".into())
        })?;
    aws.entry("region").or_insert_with(|| "us-east-1".into());
    aws.entry("addressing_style")
        .or_insert_with(|| "path".into());
    aws.entry("tls")
        .or_insert_with(|| serde_json::json!({ "verify": true }));
    aws.insert(
        "migration_state".into(),
        if selection_required {
            "select_aws_profile".into()
        } else {
            "ready".into()
        },
    );

    let profile: ObsProfile = serde_json::from_value(value)?;
    validate_profile_shape(&profile)?;
    encode(&profile)
}

fn upsert_task(transaction: &Transaction<'_>, task: &TaskSummary, body: &str) -> Result<()> {
    transaction.execute(
        "INSERT INTO core_tasks(id, status, created_at, finished_at, body)
         VALUES(?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(id) DO UPDATE SET
           status=excluded.status,
           created_at=excluded.created_at,
           finished_at=excluded.finished_at,
           body=excluded.body",
        params![
            task.id.to_string(),
            status_name(task.status),
            task.created_at.to_rfc3339(),
            task.finished_at.map(|value| value.to_rfc3339()),
            body,
        ],
    )?;
    Ok(())
}

fn insert_transfer_segment(
    transaction: &Transaction<'_>,
    header: &ManifestHeader,
    committed_at: DateTime<Utc>,
) -> Result<()> {
    transaction.execute(
        "INSERT INTO core_transfer_segments(
            task_id, generation_id, segment_id, kind, sequence, relative_path,
            entry_count, logical_bytes, uncompressed_bytes, compressed_bytes,
            sha256, created_at, committed_at, body
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            header.task_id.to_string(),
            header.generation_id.to_string(),
            header.segment_id.to_string(),
            header.kind.as_str(),
            u64_to_i64(header.sequence, "segment sequence")?,
            header.relative_path,
            u64_to_i64(header.entry_count, "entry count")?,
            u64_to_i64(header.logical_bytes, "logical bytes")?,
            u64_to_i64(header.uncompressed_bytes, "uncompressed bytes")?,
            u64_to_i64(header.compressed_bytes, "compressed bytes")?,
            header.sha256,
            header.created_at.to_rfc3339(),
            committed_at.to_rfc3339(),
            encode(header)?,
        ],
    )?;
    Ok(())
}

fn query_page<T: DeserializeOwned>(
    connection: &Connection,
    table: &str,
    task_id: Uuid,
    after: i64,
    limit: usize,
    kind: Option<&str>,
) -> Result<TaskPage<T>> {
    let limit = checked_limit(limit)?;
    let sql = if kind.is_some() {
        format!("SELECT seq, body FROM {table} WHERE task_id=?1 AND seq>?2 AND kind=?3 ORDER BY seq LIMIT ?4")
    } else {
        format!("SELECT seq, body FROM {table} WHERE task_id=?1 AND seq>?2 ORDER BY seq LIMIT ?3")
    };
    let mut statement = connection.prepare(&sql)?;
    let mut items = Vec::new();
    let mut last = None;
    if let Some(kind) = kind {
        let rows = statement.query_map(
            params![task_id.to_string(), after, kind, limit as i64],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )?;
        for row in rows {
            let (sequence, body) = row?;
            last = Some(sequence);
            items.push(decode(&body)?);
        }
    } else {
        let rows = statement
            .query_map(params![task_id.to_string(), after, limit as i64], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
        for row in rows {
            let (sequence, body) = row?;
            last = Some(sequence);
            items.push(decode(&body)?);
        }
    }
    Ok(TaskPage {
        next_after: (items.len() == limit).then_some(last).flatten(),
        items,
    })
}

fn collect_expired_task_ids(
    transaction: &Transaction<'_>,
    successful_cutoff: DateTime<Utc>,
    failed_cutoff: DateTime<Utc>,
) -> Result<Vec<String>> {
    let mut statement = transaction.prepare(
        "WITH RECURSIVE expired(id) AS (
             SELECT id FROM core_tasks WHERE finished_at IS NOT NULL AND
               ((status='succeeded' AND finished_at < ?1) OR (status IN ('partial','failed','cancelled','interrupted') AND finished_at < ?2))
         ), protected(id) AS (
             SELECT id FROM core_tasks WHERE id NOT IN expired
             UNION SELECT source_task_id FROM core_batch_manifests WHERE id NOT IN (
                 SELECT json_extract(body,'$.request.batch_manifest_id') FROM core_tasks
                 WHERE json_extract(body,'$.request.batch_manifest_id') IS NOT NULL)
             UNION SELECT json_extract(t.body,'$.request.options.resume_parent_task_id') FROM core_tasks t JOIN protected p ON t.id=p.id
             UNION SELECT b.source_task_id FROM core_tasks t JOIN protected p ON p.id=t.id JOIN core_batch_manifests b ON b.id=json_extract(t.body,'$.request.batch_manifest_id')
         ) SELECT id FROM expired EXCEPT SELECT id FROM protected",
    )?;
    let rows = statement.query_map(
        params![successful_cutoff.to_rfc3339(), failed_cutoff.to_rfc3339()],
        |row| row.get(0),
    )?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

fn validate_task_snapshot(task: &TaskSummary) -> Result<()> {
    if task.schema_version != crate::domain::DOMAIN_SCHEMA_VERSION
        || task.request.schema_version != crate::domain::DOMAIN_SCHEMA_VERSION
        || task.operation != task.request.operation
        || task.next_event_sequence < 1
        || task.next_record_sequence < 1
    {
        return Err(FileToolsError::BadRequest(
            "task snapshot contains inconsistent or unsupported domain fields".into(),
        ));
    }
    validate_task_request(&task.request)
}

fn redacted_projection<T>(value: &T, secrets: &BTreeSet<String>) -> Result<T>
where
    T: Serialize + DeserializeOwned,
{
    let value = serde_json::to_value(value)?;
    Ok(serde_json::from_value(redact_json(&value, secrets))?)
}

fn validate_settings(settings: &AppSettings) -> Result<()> {
    match settings.aws_cli_source {
        crate::domain::AwsCliSourceMode::Managed | crate::domain::AwsCliSourceMode::Automatic => {
            if settings
                .aws_cli_path
                .as_deref()
                .is_some_and(|path| !path.trim().is_empty())
            {
                return Err(FileToolsError::BadRequest(
                    "managed or automatic AWS CLI source cannot store a custom path".into(),
                ));
            }
        }
        crate::domain::AwsCliSourceMode::Custom => {
            if settings
                .aws_cli_path
                .as_deref()
                .is_none_or(|path| path.trim().is_empty())
            {
                return Err(FileToolsError::BadRequest(
                    "custom AWS CLI source requires an executable path".into(),
                ));
            }
        }
    }
    for (name, value) in [
        (
            "successful_task_retention_days",
            settings.successful_task_retention_days,
        ),
        (
            "failed_task_retention_days",
            settings.failed_task_retention_days,
        ),
        ("log_retention_days", settings.log_retention_days),
    ] {
        if !(1..=3650).contains(&value) {
            return Err(FileToolsError::BadRequest(format!(
                "{name} must be between 1 and 3650"
            )));
        }
    }
    if !(1..=AppSettings::MAX_COMMAND_TIMEOUT_SECONDS).contains(&settings.command_timeout_seconds) {
        return Err(FileToolsError::BadRequest(format!(
            "command_timeout_seconds must be between 1 and {}",
            AppSettings::MAX_COMMAND_TIMEOUT_SECONDS
        )));
    }
    if settings.max_retries > 5 {
        return Err(FileToolsError::BadRequest(
            "max_retries must be between 0 and 5".into(),
        ));
    }
    Ok(())
}

fn decode_settings(value: &str) -> Result<AppSettings> {
    let mut value: serde_json::Value = serde_json::from_str(value)?;
    let object = value.as_object_mut().ok_or_else(|| {
        FileToolsError::BadRequest("application settings must be a JSON object".into())
    })?;
    if !object.contains_key("aws_cli_source") && !object.contains_key("obsutil_source") {
        let source = if object
            .get("aws_cli_path")
            .or_else(|| object.get("obsutil_path"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|path| !path.trim().is_empty())
        {
            "custom"
        } else {
            "managed_installer"
        };
        object.insert("aws_cli_source".into(), source.into());
    }
    let settings: AppSettings = serde_json::from_value(value)?;
    validate_settings(&settings)?;
    Ok(settings)
}

fn validate_profile(profile: &ObsProfile, encrypted_secret: Option<&[u8]>) -> Result<()> {
    validate_profile_shape(profile)?;
    match &profile.kind {
        crate::domain::ProfileKind::ExternalConfig { path } => {
            if !Path::new(path).is_absolute() || encrypted_secret.is_some() {
                return Err(FileToolsError::BadRequest(
                    "external profiles require an absolute config and no stored secret".into(),
                ));
            }
        }
        crate::domain::ProfileKind::AwsSharedProfile => {
            if encrypted_secret.is_some()
                || profile.aws.shared_profile.is_none()
                || profile.aws.migration_state != crate::domain::ProfileMigrationState::Ready
            {
                return Err(FileToolsError::BadRequest(
                    "AWS shared profiles require non-secret ready profile metadata".into(),
                ));
            }
        }
        crate::domain::ProfileKind::LegacyProfileSelectionRequired { legacy_config_path } => {
            if !Path::new(legacy_config_path).is_absolute()
                || encrypted_secret.is_some()
                || profile.aws.shared_profile.is_some()
                || profile.aws.migration_state
                    != crate::domain::ProfileMigrationState::SelectAwsProfile
            {
                return Err(FileToolsError::BadRequest(
                    "legacy profiles must remain blocked until an AWS profile is selected".into(),
                ));
            }
        }
        crate::domain::ProfileKind::ManagedWindowsSecret { secret_ref } => {
            let expected = format!("dpapi:{}", profile.id);
            if secret_ref != &expected || profile.endpoint.as_deref().unwrap_or_default().is_empty()
            {
                return Err(FileToolsError::BadRequest(
                    "managed profile secret reference or endpoint is invalid".into(),
                ));
            }
            if encrypted_secret.is_none_or(|ciphertext| ciphertext.is_empty()) {
                return Err(FileToolsError::BadRequest(
                    "managed profile ciphertext is required".into(),
                ));
            }
        }
        crate::domain::ProfileKind::ManagedSecret { secret_ref } => {
            if !valid_platform_secret_ref(secret_ref, profile.id)
                || profile.endpoint.as_deref().unwrap_or_default().is_empty()
            {
                return Err(FileToolsError::BadRequest(
                    "managed profile secret reference or endpoint is invalid".into(),
                ));
            }
            if encrypted_secret.is_none_or(|ciphertext| ciphertext.is_empty()) {
                return Err(FileToolsError::BadRequest(
                    "managed profile ciphertext is required".into(),
                ));
            }
        }
        crate::domain::ProfileKind::Environment => {
            return Err(FileToolsError::BadRequest(
                "environment profiles are read-only and cannot be persisted".into(),
            ));
        }
    }
    Ok(())
}

fn valid_platform_secret_ref(secret_ref: &str, profile_id: Uuid) -> bool {
    [
        "windows-dpapi-v1:",
        "macos-keychain-v1:",
        "linux-secret-service-v1:",
    ]
    .iter()
    .any(|prefix| secret_ref == format!("{prefix}{profile_id}"))
}

fn validate_profile_shape(profile: &ObsProfile) -> Result<()> {
    if profile.name.trim().is_empty() || profile.name.len() > 128 {
        return Err(FileToolsError::BadRequest(
            "profile name must contain 1..=128 bytes".into(),
        ));
    }
    validate_profile_args(&profile.default_args)?;
    let profile_name = profile
        .aws
        .shared_profile
        .as_ref()
        .map(|shared| shared.name.clone());
    if let Some(endpoint) = profile.endpoint.as_deref() {
        AwsS3Context {
            endpoint: normalize_obs_endpoint(endpoint)?,
            region: profile.aws.region.clone(),
            addressing_style: profile.aws.addressing_style,
            tls: profile.aws.tls.clone(),
            profile: profile_name,
        }
        .validate()?;
    } else if profile.aws.region.trim().is_empty()
        || profile.aws.region.len() > 128
        || profile.aws.region.chars().any(char::is_control)
    {
        return Err(FileToolsError::BadRequest(
            "AWS signing region must be non-empty and bounded".into(),
        ));
    }
    if let Some(shared) = &profile.aws.shared_profile {
        if shared.name.trim().is_empty()
            || shared.name.len() > 128
            || shared.name.chars().any(char::is_control)
        {
            return Err(FileToolsError::BadRequest(
                "AWS shared profile name is invalid".into(),
            ));
        }
        for (name, path) in [
            ("AWS config path", shared.config_path.as_deref()),
            (
                "AWS shared credentials path",
                shared.credentials_path.as_deref(),
            ),
        ] {
            if path.is_some_and(|path| !Path::new(path).is_absolute()) {
                return Err(FileToolsError::BadRequest(format!(
                    "{name} must be absolute when configured"
                )));
            }
        }
    }
    if let Some(default_bucket) = profile.default_bucket.as_deref() {
        crate::paths::validate_obs_bucket_name(default_bucket)?;
    }
    Ok(())
}

fn decode_profile(value: &str) -> Result<ObsProfile> {
    let mut profile: ObsProfile = decode(value)?;
    profile.default_bucket = crate::paths::normalize_obs_bucket_name(
        profile.default_bucket.as_deref().unwrap_or_default(),
    )?;
    validate_profile_shape(&profile)?;
    Ok(profile)
}

fn validate_managed_credentials(credentials: &ManagedCredentials) -> Result<()> {
    for (name, value, maximum) in [
        ("access_key", credentials.access_key.as_str(), 4096_usize),
        ("secret_key", credentials.secret_key.as_str(), 4096_usize),
    ] {
        if value.is_empty() || value.len() > maximum || value.chars().any(char::is_control) {
            return Err(FileToolsError::BadRequest(format!(
                "{name} must contain 1..={maximum} non-control bytes"
            )));
        }
    }
    if credentials.security_token.as_ref().is_some_and(|value| {
        value.is_empty() || value.len() > 8192 || value.chars().any(char::is_control)
    }) {
        return Err(FileToolsError::BadRequest(
            "security_token must contain 1..=8192 non-control bytes when present".into(),
        ));
    }
    Ok(())
}

fn checked_limit(limit: usize) -> Result<usize> {
    if !(1..=MAX_PAGE_SIZE).contains(&limit) {
        Err(FileToolsError::BadRequest(format!(
            "page limit must be between 1 and {MAX_PAGE_SIZE}"
        )))
    } else {
        Ok(limit)
    }
}

fn u64_to_i64(value: u64, field: &str) -> Result<i64> {
    i64::try_from(value)
        .map_err(|_| FileToolsError::BadRequest(format!("{field} exceeds SQLite range")))
}

fn i64_to_u64(value: i64, field: &str) -> Result<u64> {
    u64::try_from(value).map_err(|_| FileToolsError::ManifestCorrupt(format!("negative {field}")))
}

fn parse_uuid(value: &str) -> Result<Uuid> {
    Uuid::parse_str(value)
        .map_err(|_| FileToolsError::ManifestCorrupt("invalid transfer identity".into()))
}

const fn engine_name(engine: TransferEngine) -> &'static str {
    match engine {
        TransferEngine::Local => "local",
        TransferEngine::AwsCli => "aws_cli",
        TransferEngine::Obsutil => "obsutil",
    }
}

const fn generation_state_name(state: TransferGenerationState) -> &'static str {
    match state {
        TransferGenerationState::Active => "active",
        TransferGenerationState::Recoverable => "recoverable",
        TransferGenerationState::Completed => "completed",
        TransferGenerationState::Abandoned => "abandoned",
    }
}

fn is_transfer_partial(name: &str) -> bool {
    name.ends_with(".partial")
}

fn push_reconcile_diagnostic(report: &mut ReconcileReport, relative_path: String, reason: &str) {
    const MAX_RECONCILE_DIAGNOSTICS: usize = 100;
    if report.diagnostics.len() < MAX_RECONCILE_DIAGNOSTICS {
        report.diagnostics.push(ReconcileDiagnostic {
            relative_path,
            reason: reason.chars().take(256).collect(),
        });
    }
}

fn encode(value: &impl Serialize) -> Result<String> {
    Ok(serde_json::to_string(value)?)
}

fn decode<T: DeserializeOwned>(value: &str) -> Result<T> {
    Ok(serde_json::from_str(value)?)
}

const fn status_name(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Queued => "queued",
        TaskStatus::Running => "running",
        TaskStatus::Cancelling => "cancelling",
        TaskStatus::Recoverable => "recoverable",
        TaskStatus::Succeeded => "succeeded",
        TaskStatus::Partial => "partial",
        TaskStatus::Failed => "failed",
        TaskStatus::Cancelled => "cancelled",
        TaskStatus::Interrupted => "interrupted",
    }
}
