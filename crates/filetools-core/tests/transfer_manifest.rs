use chrono::Utc;
use filetools_core::{
    ErrorCode, LocalRoot, ManifestCursor, ManifestEntry, ManifestKind, ManifestReader,
    ManifestWriter, OperationKind, SqliteStore, Statistics, StorageLocation, TaskRequest,
    TaskStatus, TaskSummary, TransferCapacityPlan, TransferDataRoot, TransferEngine,
    DATABASE_SCHEMA_VERSION, DEFAULT_MANIFEST_SEGMENT_ENTRIES,
};
use rusqlite::Connection;
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::{Seek, SeekFrom, Write},
};
use tempfile::tempdir;
use uuid::Uuid;

fn task_for_root(root: &std::path::Path) -> TaskSummary {
    let local_root = LocalRoot::new(root).unwrap();
    let mut request = TaskRequest::new(OperationKind::List);
    request.source = Some(StorageLocation::local(
        local_root.resolve_existing(root).unwrap(),
    ));
    TaskSummary::queued(request, Utc::now()).unwrap()
}

fn succeeded_delta(entries: u64, bytes: u64) -> Statistics {
    Statistics {
        discovered: entries,
        processed: entries,
        copied: entries,
        bytes,
        ..Statistics::default()
    }
}

#[test]
fn logical_capacity_tiers_keep_the_online_row_plan_fragment_bounded() {
    let tiers = [100_000_u64, 1_000_000, 10_000_000, 100_000_000];
    let plans = tiers.map(|entries| {
        TransferCapacityPlan::for_entries(entries, DEFAULT_MANIFEST_SEGMENT_ENTRIES).unwrap()
    });
    assert_eq!(plans.map(|plan| plan.segment_count), [1, 10, 100, 1_000]);
    assert!(plans
        .iter()
        .all(|plan| plan.segment_count * plan.max_entries_per_segment >= plan.total_entries));
    assert_eq!(
        std::mem::size_of::<TransferCapacityPlan>(),
        std::mem::size_of::<[u64; 3]>()
    );
}

#[test]
fn manifest_seals_verifies_pages_and_streams_without_a_full_collection() {
    let temporary = tempdir().unwrap();
    let task_id = Uuid::new_v4();
    let task_root = TransferDataRoot::for_task(temporary.path(), task_id).unwrap();
    let generation =
        filetools_core::TransferGeneration::new(task_id, TransferEngine::Local, Utc::now());
    let mut writer = ManifestWriter::create(
        task_root.clone(),
        &generation,
        Uuid::new_v4(),
        ManifestKind::Succeeded,
        0,
        Utc::now(),
    )
    .unwrap();
    writer
        .write_entry(&ManifestEntry::new(10, "a/一.txt", 10))
        .unwrap();
    writer
        .write_entry(&ManifestEntry::new(11, "b/two.txt", 20))
        .unwrap();
    writer
        .write_entry(&ManifestEntry::new(12, "c/three.txt", 30))
        .unwrap();
    let header = writer.seal(succeeded_delta(3, 60)).unwrap();
    assert_eq!(header.entry_count, 3);
    assert_eq!(header.logical_bytes, 60);
    assert_eq!(header.sha256.len(), 64);
    assert!(!header.relative_path.contains(".partial"));

    let reader = ManifestReader::open(task_root, &header).unwrap();
    let first = reader.page(None, 2).unwrap();
    assert_eq!(first.items.len(), 2);
    assert_eq!(first.next_after, Some(11));
    let second = reader.page(first.next_after, 2).unwrap();
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].relative_path, "c/three.txt");
    assert_eq!(second.next_after, None);

    let mut exported = Vec::new();
    let bytes = reader.stream_export(&mut exported).unwrap();
    assert_eq!(bytes as usize, exported.len());
    assert_eq!(exported.iter().filter(|byte| **byte == b'\n').count(), 3);
}

#[test]
fn manifest_rejects_escape_owner_mismatch_and_checksum_corruption() {
    let temporary = tempdir().unwrap();
    let task_id = Uuid::new_v4();
    let task_root = TransferDataRoot::for_task(temporary.path(), task_id).unwrap();
    assert_eq!(
        task_root.resolve_relative("../escape").unwrap_err().code(),
        ErrorCode::FtBadRequest
    );
    assert_eq!(
        task_root
            .resolve_relative(temporary.path().join("absolute"))
            .unwrap_err()
            .code(),
        ErrorCode::FtBadRequest
    );

    let generation =
        filetools_core::TransferGeneration::new(task_id, TransferEngine::Local, Utc::now());
    let mut writer = ManifestWriter::create(
        task_root.clone(),
        &generation,
        Uuid::new_v4(),
        ManifestKind::Succeeded,
        0,
        Utc::now(),
    )
    .unwrap();
    writer
        .write_entry(&ManifestEntry::new(1, "source.txt", 4))
        .unwrap();
    let header = writer.seal(succeeded_delta(1, 4)).unwrap();
    let path = task_root.resolve_relative(&header.relative_path).unwrap();
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    file.seek(SeekFrom::End(-1)).unwrap();
    file.write_all(&[0xFF]).unwrap();
    file.sync_all().unwrap();
    assert_eq!(
        ManifestReader::open(task_root.clone(), &header)
            .unwrap_err()
            .code(),
        ErrorCode::FtManifestCorrupt
    );

    let other_root = TransferDataRoot::for_task(temporary.path(), Uuid::new_v4()).unwrap();
    assert_eq!(
        ManifestReader::open(other_root, &header)
            .unwrap_err()
            .code(),
        ErrorCode::FtBadRequest
    );
}

#[test]
fn transfer_data_root_refuses_to_claim_an_unowned_existing_task_directory() {
    let temporary = tempdir().unwrap();
    let task_id = Uuid::new_v4();
    fs::create_dir_all(
        temporary
            .path()
            .join("transfer-data")
            .join(task_id.to_string()),
    )
    .unwrap();
    let error = TransferDataRoot::for_task(temporary.path(), task_id).unwrap_err();
    assert_eq!(error.code(), ErrorCode::FtBadRequest);
    assert!(error.to_string().contains("trusted owner"));
}

#[test]
fn sqlite_commits_segments_idempotently_and_pages_across_fragments() {
    let temporary = tempdir().unwrap();
    let store = SqliteStore::open(temporary.path().join("filetools.db")).unwrap();
    let task = task_for_root(temporary.path());
    store.save_task(&task, &BTreeSet::new()).unwrap();
    let generation = store
        .begin_transfer_generation(task.id, TransferEngine::Local, Utc::now())
        .unwrap();
    let task_root = store.transfer_data_root(task.id).unwrap();

    for segment_sequence in 0..2 {
        let mut writer = ManifestWriter::create(
            task_root.clone(),
            &generation,
            Uuid::new_v4(),
            ManifestKind::Succeeded,
            segment_sequence,
            Utc::now(),
        )
        .unwrap();
        let first_sequence = segment_sequence * 2;
        writer
            .write_entry(&ManifestEntry::new(
                first_sequence,
                format!("{first_sequence}.txt"),
                10,
            ))
            .unwrap();
        writer
            .write_entry(&ManifestEntry::new(
                first_sequence + 1,
                format!("{}.txt", first_sequence + 1),
                10,
            ))
            .unwrap();
        let header = writer.seal(succeeded_delta(2, 20)).unwrap();
        let first = store.commit_segment(&header).unwrap();
        assert!(first.inserted);
        let repeated = store.commit_segment(&header).unwrap();
        assert!(!repeated.inserted);
        assert_eq!(first.checkpoint, repeated.checkpoint);
    }

    assert_eq!(store.transfer_fragment_count(task.id).unwrap(), 2);
    let checkpoint = store
        .transfer_checkpoint(task.id, generation.generation_id)
        .unwrap()
        .unwrap();
    assert_eq!(checkpoint.revision, 2);
    assert_eq!(checkpoint.entry_count, 4);
    assert_eq!(checkpoint.aggregate.copied, 4);

    let first = store
        .manifest_page(
            task.id,
            generation.generation_id,
            ManifestKind::Succeeded,
            None,
            3,
        )
        .unwrap();
    assert_eq!(first.items.len(), 3);
    assert_eq!(first.items[0].sequence, 0);
    assert_eq!(first.items[2].sequence, 2);
    let second = store
        .manifest_page(
            task.id,
            generation.generation_id,
            ManifestKind::Succeeded,
            first.next_cursor,
            3,
        )
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].sequence, 3);
    assert_eq!(second.next_cursor, None);

    let replay = store
        .manifest_page(
            task.id,
            generation.generation_id,
            ManifestKind::Succeeded,
            Some(ManifestCursor {
                segment_sequence: 0,
                entry_sequence: 0,
            }),
            2,
        )
        .unwrap();
    assert_eq!(
        replay
            .items
            .iter()
            .map(|item| item.sequence)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
}

#[test]
fn work_fragments_are_durable_without_advancing_the_safe_result_checkpoint() {
    let temporary = tempdir().unwrap();
    let store = SqliteStore::open(temporary.path().join("filetools.db")).unwrap();
    let task = task_for_root(temporary.path());
    store.save_task(&task, &BTreeSet::new()).unwrap();
    let generation = store
        .begin_transfer_generation(task.id, TransferEngine::Local, Utc::now())
        .unwrap();
    let task_root = store.transfer_data_root(task.id).unwrap();
    let mut writer = ManifestWriter::create(
        task_root,
        &generation,
        Uuid::new_v4(),
        ManifestKind::Work,
        0,
        Utc::now(),
    )
    .unwrap();
    writer
        .write_entry(&ManifestEntry::new(0, "pending.txt", 3))
        .unwrap();
    let header = writer.seal(Statistics::default()).unwrap();
    let committed = store.commit_segment(&header).unwrap();
    assert!(committed.inserted);
    assert_eq!(committed.checkpoint.revision, 0);
    assert_eq!(committed.checkpoint.committed_segments, 0);
    assert_eq!(committed.checkpoint.entry_count, 0);
    assert_eq!(store.transfer_fragment_count(task.id).unwrap(), 1);
    assert!(store
        .transfer_checkpoint_is_valid(task.id, generation.generation_id)
        .unwrap());
}

#[test]
fn startup_reconciles_sealed_and_partial_fragments_then_marks_only_valid_tasks_recoverable() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("filetools.db");
    let recoverable_task_id;
    let generation_id;
    let interrupted_task_id;
    {
        let store = SqliteStore::open(&database).unwrap();
        let recoverable_task = task_for_root(temporary.path());
        recoverable_task_id = recoverable_task.id;
        store
            .save_task(&recoverable_task, &BTreeSet::new())
            .unwrap();
        let generation = store
            .begin_transfer_generation(recoverable_task.id, TransferEngine::Local, Utc::now())
            .unwrap();
        generation_id = generation.generation_id;
        let task_root = store.transfer_data_root(recoverable_task.id).unwrap();
        let mut sealed = ManifestWriter::create(
            task_root.clone(),
            &generation,
            Uuid::new_v4(),
            ManifestKind::Succeeded,
            0,
            Utc::now(),
        )
        .unwrap();
        sealed
            .write_entry(&ManifestEntry::new(0, "sealed.txt", 7))
            .unwrap();
        sealed.seal(succeeded_delta(1, 7)).unwrap();

        let mut partial = ManifestWriter::create(
            task_root,
            &generation,
            Uuid::new_v4(),
            ManifestKind::Succeeded,
            1,
            Utc::now(),
        )
        .unwrap();
        partial
            .write_entry(&ManifestEntry::new(1, "partial.txt", 9))
            .unwrap();
        drop(partial);

        let interrupted_task = task_for_root(temporary.path());
        interrupted_task_id = interrupted_task.id;
        store
            .save_task(&interrupted_task, &BTreeSet::new())
            .unwrap();
    }

    let reopened = SqliteStore::open(&database).unwrap();
    assert_eq!(
        reopened
            .transfer_fragment_count(recoverable_task_id)
            .unwrap(),
        1
    );
    assert!(reopened
        .transfer_checkpoint_is_valid(recoverable_task_id, generation_id)
        .unwrap());
    assert_eq!(
        reopened.task(recoverable_task_id).unwrap().unwrap().status,
        TaskStatus::Recoverable
    );
    assert_eq!(
        reopened.task(interrupted_task_id).unwrap().unwrap().status,
        TaskStatus::Interrupted
    );
    let quarantine = temporary
        .path()
        .join("transfer-data")
        .join(recoverable_task_id.to_string())
        .join("quarantine");
    assert_eq!(fs::read_dir(quarantine).unwrap().count(), 1);
}

#[test]
fn schema_migrates_v1_rejects_newer_and_rolls_back_a_failed_v2_step() {
    let temporary = tempdir().unwrap();
    let legacy = temporary.path().join("legacy.db");
    let connection = Connection::open(&legacy).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE core_tasks (
                id TEXT PRIMARY KEY, status TEXT NOT NULL, created_at TEXT NOT NULL,
                finished_at TEXT, body TEXT NOT NULL
             );
             CREATE TABLE core_task_events (
                task_id TEXT NOT NULL, seq INTEGER NOT NULL, created_at TEXT NOT NULL,
                body TEXT NOT NULL, PRIMARY KEY(task_id, seq)
             );
             CREATE TABLE core_task_records (
                task_id TEXT NOT NULL, seq INTEGER NOT NULL, kind TEXT NOT NULL,
                created_at TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY(task_id, seq)
             );
             CREATE TABLE core_profiles (id TEXT PRIMARY KEY, body TEXT NOT NULL);
             CREATE TABLE core_profile_secrets (
                profile_id TEXT PRIMARY KEY, ciphertext BLOB NOT NULL
             );
             CREATE TABLE core_settings (
                key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE core_metadata (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             PRAGMA user_version=1;",
        )
        .unwrap();
    drop(connection);
    SqliteStore::open(&legacy).unwrap();
    let connection = Connection::open(&legacy).unwrap();
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    let table_count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
              WHERE type='table' AND name IN (
                'core_transfer_generations', 'core_transfer_segments',
                'core_transfer_checkpoints'
              )",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(table_count, 3);
    drop(connection);

    let newer = temporary.path().join("newer.db");
    let connection = Connection::open(&newer).unwrap();
    connection
        .pragma_update(None, "user_version", DATABASE_SCHEMA_VERSION + 1)
        .unwrap();
    drop(connection);
    let newer_error = match SqliteStore::open(newer) {
        Ok(_) => panic!("newer database schema must be rejected"),
        Err(error) => error,
    };
    assert!(newer_error.to_string().contains("newer than supported"));

    let broken = temporary.path().join("broken.db");
    let connection = Connection::open(&broken).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE core_tasks (
                id TEXT PRIMARY KEY, status TEXT NOT NULL, created_at TEXT NOT NULL,
                finished_at TEXT, body TEXT NOT NULL
             );
             CREATE TABLE core_transfer_generations(task_id TEXT NOT NULL);
             PRAGMA user_version=1;",
        )
        .unwrap();
    drop(connection);
    assert!(SqliteStore::open(&broken).is_err());
    let connection = Connection::open(&broken).unwrap();
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 1);
    let checkpoint_table: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
              WHERE type='table' AND name='core_transfer_checkpoints'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(checkpoint_table, 0);
}
