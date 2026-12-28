use chrono::{Duration, Utc};
use filetools_core::{
    AppSettings, AwsProfileConfiguration, AwsSharedProfile, ErrorCode, ExportMetadata,
    InMemorySecretProtector, LegacyResetOutcome, LegacyResetRequest, LegacyResetService, LocalRoot,
    ObsProfile, OperationKind, ProfileKind, ProfileMigrationState, SqliteStore, Statistics,
    StorageLocation, TaskEvent, TaskRecord, TaskRequest, TaskStatus, TaskSummary, TransferEngine,
    TransferGenerationState, DATABASE_SCHEMA_VERSION,
};
use rusqlite::Connection;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};
use tempfile::tempdir;
use uuid::Uuid;

fn local_request(operation: OperationKind, root: &std::path::Path) -> TaskRequest {
    let local_root = LocalRoot::new(root).unwrap();
    let mut request = TaskRequest::new(operation);
    request.source = Some(StorageLocation::local(
        local_root.resolve_existing(root).unwrap(),
    ));
    request
}

#[test]
fn sqlite_restarts_recover_tasks_and_persist_events_records_settings_profiles() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("filetools-core.db");
    let task_id;
    {
        let store = SqliteStore::open(&database).unwrap();
        let secrets = BTreeSet::new();
        let mut task = TaskSummary::queued(
            local_request(OperationKind::List, temporary.path()),
            Utc::now(),
        )
        .unwrap();
        task.statistics.bytes = 2_000;
        task.statistics
            .set_duration(std::time::Duration::from_secs(2));
        task.statistics.record_retry();
        task_id = task.id;
        store.save_task(&task, &secrets).unwrap();
        let mut event = TaskEvent {
            schema_version: 1,
            id: 0,
            task_id,
            timestamp: Utc::now(),
            kind: "queued".into(),
            status: None,
            phase: Some("queue".into()),
            message: None,
            statistics: Statistics::default(),
            transfer: None,
            error: None,
            next_record_sequence: None,
        };
        store
            .commit_task_event(&mut task, &mut event, &secrets)
            .unwrap();
        assert_eq!(event.id, 1);
        assert_eq!(task.next_event_sequence, 2);
        assert_eq!(
            store
                .latest_event_sequence_by_kind(task_id, "queued")
                .unwrap(),
            Some(1)
        );
        assert_eq!(
            store
                .latest_event_sequence_by_kind(task_id, "progress")
                .unwrap(),
            None
        );
        let persisted = store.task(task_id).unwrap().unwrap();
        assert_eq!(persisted.next_event_sequence, 2);
        assert_eq!(persisted.statistics.duration_ms, 2_000);
        assert_eq!(persisted.statistics.speed_bytes_per_second, 1_000);
        assert_eq!(persisted.statistics.retries, 1);

        let mut records = [TaskRecord {
            schema_version: 1,
            id: 0,
            task_id,
            timestamp: Utc::now(),
            kind: "entry".into(),
            data: json!({"path": "a.txt"}),
        }];
        store
            .append_records(&mut task, &mut records, &secrets)
            .unwrap();
        assert_eq!(records[0].id, 1);
        assert_eq!(store.events_page(task_id, 0, 10).unwrap().items.len(), 1);
        assert_eq!(
            store
                .records_page(task_id, 0, 10, Some("entry"))
                .unwrap()
                .items
                .len(),
            1
        );

        let profile = ObsProfile {
            id: Uuid::new_v4(),
            name: "external".into(),
            kind: ProfileKind::ExternalConfig {
                path: temporary.path().join("obs.cfg").display().to_string(),
            },
            endpoint: Some("https://obs.example.test".into()),
            default_bucket: Some("transfer-bucket".into()),
            aws: Default::default(),
            default_args: vec!["-acl=private".into()],
            created_at: Utc::now(),
        };
        store.save_external_profile(&profile).unwrap();
        let settings = AppSettings {
            active_obs_profile_id: Some(profile.id),
            command_timeout_seconds: 15,
            max_retries: 2,
            ..AppSettings::default()
        };
        store.save_settings(&settings).unwrap();
        assert_eq!(store.settings().unwrap(), settings);
        assert_eq!(store.profile(profile.id).unwrap(), Some(profile));
        store.checkpoint_wal().unwrap();
    }

    let reopened = SqliteStore::open(&database).unwrap();
    let recovered = reopened.task(task_id).unwrap().unwrap();
    assert_eq!(recovered.status, TaskStatus::Interrupted);
    assert!(recovered.finished_at.is_some());
    assert_eq!(reopened.events_page(task_id, 0, 10).unwrap().items.len(), 1);
    drop(reopened);

    let reopened_again = SqliteStore::open(&database).unwrap();
    let recovered_again = reopened_again.task(task_id).unwrap().unwrap();
    assert_eq!(recovered_again.status, TaskStatus::Interrupted);
    assert_eq!(recovered_again.finished_at, recovered.finished_at);
}

#[test]
fn sqlite_retryable_records_page_returns_only_current_effective_failures() {
    let temporary = tempdir().unwrap();
    let store = SqliteStore::open(temporary.path().join("effective.db")).unwrap();
    let mut request = TaskRequest::new(OperationKind::Copy);
    request.source = Some(StorageLocation::local(
        LocalRoot::new(temporary.path())
            .unwrap()
            .resolve_target(temporary.path().join("source"))
            .unwrap(),
    ));
    request.destination = Some(StorageLocation::local(
        LocalRoot::new(temporary.path())
            .unwrap()
            .resolve_target(temporary.path().join("destination"))
            .unwrap(),
    ));
    let mut task = TaskSummary::queued(request, Utc::now()).unwrap();
    store.save_task(&task, &BTreeSet::new()).unwrap();
    let mut records = vec![
        TaskRecord {
            schema_version: 1,
            id: 0,
            task_id: task.id,
            timestamp: Utc::now(),
            kind: "transfer_item".into(),
            data: json!({"operation":"copy","source":"C:/a","destination":"C:/b","status":"failed"}),
        },
        TaskRecord {
            schema_version: 1,
            id: 0,
            task_id: task.id,
            timestamp: Utc::now(),
            kind: "transfer_item".into(),
            data: json!({"operation":"copy","source":"C:/a","destination":"C:/b","status":"succeeded"}),
        },
        TaskRecord {
            schema_version: 1,
            id: 0,
            task_id: task.id,
            timestamp: Utc::now(),
            kind: "transfer_item".into(),
            data: json!({"operation":"copy","source":"C:/c","destination":"C:/d","status":"warning"}),
        },
        TaskRecord {
            schema_version: 1,
            id: 0,
            task_id: task.id,
            timestamp: Utc::now(),
            kind: "transfer_item".into(),
            data: json!({"operation":"copy","source":"C:/source","destination":"s3://bucket/archive/","status":"failed","recursive":true}),
        },
        TaskRecord {
            schema_version: 1,
            id: 0,
            task_id: task.id,
            timestamp: Utc::now(),
            kind: "transfer_item".into(),
            data: json!({"operation":"copy","source":"C:/e","destination":"C:/f","status":"failed"}),
        },
        TaskRecord {
            schema_version: 1,
            id: 0,
            task_id: task.id,
            timestamp: Utc::now(),
            kind: "transfer_item".into(),
            data: json!({"operation":"copy","source":"C:/e","destination":"C:/f","status":"skipped"}),
        },
        TaskRecord {
            schema_version: 1,
            id: 0,
            task_id: task.id,
            timestamp: Utc::now(),
            kind: "transfer_item".into(),
            data: json!({"operation":"copy","source":"C:/g","destination":"C:/h","status":"failed"}),
        },
    ];
    store
        .append_records(&mut task, &mut records, &BTreeSet::new())
        .unwrap();
    let page = store.current_failure_records_page(task.id, 0, 2).unwrap();
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[0].id, records[2].id);
    assert_eq!(page.items[1].id, records[3].id);
    assert_eq!(page.next_after, Some(records[3].id));
    assert_eq!(
        page.items[0]
            .data
            .get("status")
            .and_then(serde_json::Value::as_str),
        Some("warning")
    );

    let next = store
        .current_failure_records_page(task.id, page.next_after.unwrap(), 2)
        .unwrap();
    assert_eq!(next.items.len(), 1);
    assert_eq!(next.items[0].id, records[6].id);
    assert_eq!(next.next_after, None);

    let compatibility = store.retryable_records_page(task.id, 0, 10).unwrap();
    assert_eq!(
        compatibility
            .items
            .iter()
            .map(|record| record.id)
            .collect::<Vec<_>>(),
        vec![records[2].id, records[3].id, records[6].id]
    );
}

#[test]
fn sqlite_delete_batch_manifest_removes_items_idempotently() {
    let temporary = tempdir().unwrap();
    let store = SqliteStore::open(temporary.path().join("manifest-cleanup.db")).unwrap();
    let manifest_id = store.create_batch_manifest(Uuid::new_v4()).unwrap();
    let item = filetools_core::TaskBatchItem {
        source: StorageLocation::local(
            LocalRoot::new(temporary.path())
                .unwrap()
                .resolve_target(temporary.path().join("source.txt"))
                .unwrap(),
        ),
        destination: None,
        recursive: false,
        options: BTreeMap::new(),
    };
    store
        .append_batch_manifest_items(manifest_id, std::slice::from_ref(&item))
        .unwrap();
    assert_eq!(store.batch_manifest_count(manifest_id).unwrap(), 1);

    store.delete_batch_manifest(manifest_id).unwrap();
    assert_eq!(store.batch_manifest_count(manifest_id).unwrap(), 0);
    store.delete_batch_manifest(manifest_id).unwrap();
    assert!(store
        .append_batch_manifest_items(manifest_id, &[item])
        .is_err());
}

#[test]
fn sqlite_cleanup_terminal_batch_manifests_removes_recovered_task_projection() {
    let temporary = tempdir().unwrap();
    let store = SqliteStore::open(temporary.path().join("terminal-manifest.db")).unwrap();
    let manifest_id = store.create_batch_manifest(Uuid::new_v4()).unwrap();
    let mut request = TaskRequest::new(OperationKind::Copy);
    request.batch_manifest_id = Some(manifest_id);
    let mut task = TaskSummary::queued(request, Utc::now()).unwrap();
    task.status = TaskStatus::Interrupted;
    task.finished_at = Some(Utc::now());
    store.save_task(&task, &BTreeSet::new()).unwrap();

    store.cleanup_terminal_batch_manifests().unwrap();
    assert_eq!(store.batch_manifest_count(manifest_id).unwrap(), 0);
}

#[test]
fn sqlite_cleanup_terminal_batch_manifests_removes_partial_task_projection() {
    let temporary = tempdir().unwrap();
    let store = SqliteStore::open(temporary.path().join("partial-manifest.db")).unwrap();
    let manifest_id = store.create_batch_manifest(Uuid::new_v4()).unwrap();
    let mut request = TaskRequest::new(OperationKind::Copy);
    request.batch_manifest_id = Some(manifest_id);
    let mut task = TaskSummary::queued(request, Utc::now()).unwrap();
    task.status = TaskStatus::Partial;
    task.finished_at = Some(Utc::now());
    store.save_task(&task, &BTreeSet::new()).unwrap();

    store.cleanup_terminal_batch_manifests().unwrap();
    assert_eq!(store.batch_manifest_count(manifest_id).unwrap(), 0);
}

#[test]
fn command_timeout_defaults_to_seven_days_and_rejects_out_of_range_values() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("timeout.db");
    let store = SqliteStore::open(&database).unwrap();
    let mut settings = store.settings().unwrap();
    assert_eq!(settings.command_timeout().as_secs(), 604_800);
    store.save_settings(&settings).unwrap();
    for invalid in [0, 604_801] {
        settings.command_timeout_seconds = invalid;
        assert_eq!(
            store.save_settings(&settings).unwrap_err().code(),
            ErrorCode::FtBadRequest
        );
    }
    drop(store);
    assert_eq!(
        SqliteStore::open(&database)
            .unwrap()
            .settings()
            .unwrap()
            .command_timeout_seconds,
        604_800
    );
}

#[test]
fn command_timeout_upgrades_only_the_old_default_and_only_once() {
    for (old, expected) in [(3600, 604_800), (7200, 7200)] {
        let temporary = tempdir().unwrap();
        let database = temporary.path().join("upgrade.db");
        let mut settings = AppSettings {
            command_timeout_seconds: old,
            max_retries: 2,
            active_obs_profile_id: Some(Uuid::new_v4()),
            ..AppSettings::default()
        };
        SqliteStore::open(&database)
            .unwrap()
            .save_settings(&settings)
            .unwrap();
        // Simulate a database written before the timeout default changed.
        Connection::open(&database)
            .unwrap()
            .execute(
                "DELETE FROM core_metadata WHERE key='settings/seven_day_timeout'",
                [],
            )
            .unwrap();
        let store = SqliteStore::open(&database).unwrap();
        settings.command_timeout_seconds = expected;
        assert_eq!(store.settings().unwrap(), settings);
        settings.command_timeout_seconds = 3600;
        store.save_settings(&settings).unwrap();
        drop(store);
        assert_eq!(
            SqliteStore::open(&database).unwrap().settings().unwrap(),
            settings
        );
    }
}

#[test]
fn sqlite_reads_legacy_settings_and_clears_a_deleted_active_profile() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("legacy-settings.db");
    SqliteStore::open(&database).unwrap();
    let connection = Connection::open(&database).unwrap();
    connection
        .execute(
            "INSERT INTO core_settings(key, value, updated_at) VALUES('application', ?1, ?2)",
            rusqlite::params![
                json!({
                    "obsutil_path": null,
                    "successful_task_retention_days": 30,
                    "failed_task_retention_days": 90,
                    "log_retention_days": 7,
                    "command_timeout_seconds": 3600,
                    "max_retries": 5
                })
                .to_string(),
                Utc::now().to_rfc3339()
            ],
        )
        .unwrap();
    drop(connection);

    let store = SqliteStore::open(&database).unwrap();
    assert_eq!(store.settings().unwrap().active_obs_profile_id, None);
    assert_eq!(
        store.settings().unwrap().aws_cli_source,
        filetools_core::AwsCliSourceMode::Managed
    );
    let profile = ObsProfile {
        id: Uuid::new_v4(),
        name: "active".into(),
        kind: ProfileKind::ExternalConfig {
            path: temporary.path().join("obs.cfg").display().to_string(),
        },
        endpoint: None,
        default_bucket: None,
        aws: Default::default(),
        default_args: Vec::new(),
        created_at: Utc::now(),
    };
    store.save_external_profile(&profile).unwrap();
    store
        .save_settings(&AppSettings {
            active_obs_profile_id: Some(profile.id),
            ..AppSettings::default()
        })
        .unwrap();
    store.delete_profile(profile.id).unwrap();
    assert!(store.profile(profile.id).unwrap().is_none());
    assert_eq!(store.settings().unwrap().active_obs_profile_id, None);
}

#[test]
fn sqlite_migrates_legacy_custom_obsutil_paths() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("legacy-custom-obsutil.db");
    SqliteStore::open(&database).unwrap();
    let connection = Connection::open(&database).unwrap();
    connection
        .execute(
            "INSERT INTO core_settings(key, value, updated_at) VALUES('application', ?1, ?2)",
            rusqlite::params![
                json!({
                    "obsutil_path": "C:\\Tools\\obsutil.exe",
                    "successful_task_retention_days": 30,
                    "failed_task_retention_days": 90,
                    "log_retention_days": 7,
                    "command_timeout_seconds": 3600,
                    "max_retries": 5
                })
                .to_string(),
                Utc::now().to_rfc3339()
            ],
        )
        .unwrap();
    connection.pragma_update(None, "user_version", 2).unwrap();
    drop(connection);

    let settings = SqliteStore::open(&database).unwrap().settings().unwrap();
    assert_eq!(
        settings.aws_cli_source,
        filetools_core::AwsCliSourceMode::Managed
    );
    assert_eq!(settings.aws_cli_path, None);
    assert_eq!(
        settings.legacy_obsutil_path.as_deref(),
        Some("C:\\Tools\\obsutil.exe")
    );
}

#[test]
fn sqlite_schema_v3_migrates_profiles_and_abandons_open_obsutil_generations_atomically() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("schema-v3.db");
    let task_id;
    let generation_id;
    let managed_profile_id = Uuid::new_v4();
    let external_profile_id = Uuid::new_v4();
    let ciphertext = vec![7_u8, 1, 9, 3, 5, 11];
    {
        let store = SqliteStore::open(&database).unwrap();
        let mut task = TaskSummary::queued(
            local_request(OperationKind::List, temporary.path()),
            Utc::now(),
        )
        .unwrap();
        task.status = TaskStatus::Running;
        task_id = task.id;
        store.save_task(&task, &BTreeSet::new()).unwrap();
        generation_id = store
            .begin_transfer_generation(task.id, TransferEngine::Obsutil, Utc::now())
            .unwrap()
            .generation_id;
    }

    let connection = Connection::open(&database).unwrap();
    let now = Utc::now();
    connection
        .execute(
            "INSERT INTO core_settings(key, value, updated_at) VALUES('application', ?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
            rusqlite::params![
                json!({
                    "obsutil_source": "custom",
                    "obsutil_path": "C:\\Tools\\obsutil.exe",
                    "active_obs_profile_id": external_profile_id,
                    "successful_task_retention_days": 30,
                    "failed_task_retention_days": 90,
                    "log_retention_days": 7,
                    "command_timeout_seconds": 3600,
                    "max_retries": 5
                })
                .to_string(),
                now.to_rfc3339()
            ],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO core_settings(key, value, updated_at) VALUES('obsutil_manager', ?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
            rusqlite::params![r#"{"active_version":"5.8.3"}"#, now.to_rfc3339()],
        )
        .unwrap();
    for (id, body) in [
        (
            managed_profile_id,
            json!({
                "id": managed_profile_id,
                "name": "managed",
                "kind": { "kind": "managed_windows_secret", "secret_ref": format!("dpapi:{managed_profile_id}") },
                "endpoint": "https://obs.example.test",
                "default_bucket": "managed-bucket",
                "default_args": ["-acl=private"],
                "created_at": now
            }),
        ),
        (
            external_profile_id,
            json!({
                "id": external_profile_id,
                "name": "legacy external",
                "kind": { "kind": "external_config", "path": temporary.path().join(".obsutilconfig") },
                "endpoint": "http://obs.example.com",
                "default_bucket": "legacy-bucket",
                "default_args": ["-crr", "-o=C:\\reports"],
                "created_at": now
            }),
        ),
    ] {
        connection
            .execute(
                "INSERT INTO core_profiles(id, body) VALUES(?1, ?2)",
                rusqlite::params![id.to_string(), body.to_string()],
            )
            .unwrap();
    }
    connection
        .execute(
            "INSERT INTO core_profile_secrets(profile_id, ciphertext) VALUES(?1, ?2)",
            rusqlite::params![managed_profile_id.to_string(), ciphertext],
        )
        .unwrap();
    connection.pragma_update(None, "user_version", 2).unwrap();
    drop(connection);

    let store = SqliteStore::open(&database).unwrap();
    let settings = store.settings().unwrap();
    assert_eq!(
        settings.aws_cli_source,
        filetools_core::AwsCliSourceMode::Managed
    );
    assert_eq!(settings.aws_cli_path, None);
    assert_eq!(
        settings.legacy_obsutil_path.as_deref(),
        Some("C:\\Tools\\obsutil.exe")
    );

    let managed = store.profile(managed_profile_id).unwrap().unwrap();
    assert!(matches!(
        managed.kind,
        ProfileKind::ManagedWindowsSecret { .. }
    ));
    assert_eq!(managed.aws.region, "us-east-1");
    assert_eq!(managed.aws.migration_state, ProfileMigrationState::Ready);
    assert_eq!(managed.default_args, vec!["-acl=private"]);
    assert_eq!(
        store.encrypted_profile_secret(managed_profile_id).unwrap(),
        Some(vec![7_u8, 1, 9, 3, 5, 11])
    );

    let external = store.profile(external_profile_id).unwrap().unwrap();
    assert!(matches!(
        external.kind,
        ProfileKind::LegacyProfileSelectionRequired { .. }
    ));
    assert_eq!(
        external.aws.migration_state,
        ProfileMigrationState::SelectAwsProfile
    );
    assert_eq!(external.default_args, vec!["-crr", "-o=C:\\reports"]);
    assert_eq!(external.aws.shared_profile, None);

    let generation = store
        .transfer_generation(task_id, generation_id)
        .unwrap()
        .unwrap();
    assert_eq!(generation.engine, TransferEngine::Obsutil);
    assert_eq!(generation.state, TransferGenerationState::Abandoned);
    let task = store.task(task_id).unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Interrupted);
    assert_eq!(
        task.error.as_ref().map(|error| error.code.as_str()),
        Some("FT_AWS_CLI_INCOMPATIBLE")
    );
    drop(store);

    let connection = Connection::open(&database).unwrap();
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, DATABASE_SCHEMA_VERSION);
    let settings_body: String = connection
        .query_row(
            "SELECT value FROM core_settings WHERE key='application'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let settings_json: serde_json::Value = serde_json::from_str(&settings_body).unwrap();
    let settings_object = settings_json.as_object().unwrap();
    assert!(!settings_object.contains_key("obsutil_source"));
    assert!(!settings_object.contains_key("obsutil_path"));
    let manager_body: String = connection
        .query_row(
            "SELECT value FROM core_settings WHERE key='obsutil_manager'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(manager_body, r#"{"active_version":"5.8.3"}"#);
    drop(connection);

    let reopened = SqliteStore::open(&database).unwrap();
    assert_eq!(
        reopened
            .transfer_generation(task_id, generation_id)
            .unwrap()
            .unwrap()
            .state,
        TransferGenerationState::Abandoned
    );
    assert_eq!(
        reopened.task(task_id).unwrap().unwrap().status,
        TaskStatus::Interrupted
    );
}

#[test]
fn sqlite_persists_non_secret_aws_shared_profile_metadata() {
    let temporary = tempdir().unwrap();
    let store = SqliteStore::open(temporary.path().join("aws-shared-profile.db")).unwrap();
    let profile = ObsProfile {
        id: Uuid::new_v4(),
        name: "OBS shared profile".into(),
        kind: ProfileKind::AwsSharedProfile,
        endpoint: Some("https://obs.example.com".into()),
        default_bucket: Some("sample-bucket".into()),
        aws: AwsProfileConfiguration {
            shared_profile: Some(AwsSharedProfile {
                name: "obs".into(),
                config_path: Some(temporary.path().join("config").display().to_string()),
                credentials_path: Some(temporary.path().join("credentials").display().to_string()),
            }),
            ..AwsProfileConfiguration::default()
        },
        default_args: Vec::new(),
        created_at: Utc::now(),
    };
    let profile_id = profile.id;
    store.save_aws_shared_profile(&profile).unwrap();
    assert_eq!(store.profile(profile_id).unwrap(), Some(profile));
    assert_eq!(store.encrypted_profile_secret(profile_id).unwrap(), None);
}

#[test]
fn sqlite_new_settings_writes_use_only_aws_cli_keys() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("aws-settings.db");
    let store = SqliteStore::open(&database).unwrap();
    store.save_settings(&AppSettings::default()).unwrap();
    drop(store);

    let connection = Connection::open(database).unwrap();
    let body: String = connection
        .query_row(
            "SELECT value FROM core_settings WHERE key='application'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["aws_cli_source"], "managed_installer");
    assert!(value.get("aws_cli_path").is_some());
    assert!(value.get("obsutil_source").is_none());
    assert!(value.get("obsutil_path").is_none());
}

#[test]
fn sqlite_round_trips_obsutil_manager_state() {
    let temporary = tempdir().unwrap();
    let store = SqliteStore::open(temporary.path().join("obsutil-manager.db")).unwrap();
    let state = filetools_core::ObsutilManagerState {
        active_version: Some("5.8.3".into()),
        previous_version: Some("5.7.9".into()),
        previous_was_bundled: false,
    };
    store.save_obsutil_manager_state(&state).unwrap();
    assert_eq!(store.obsutil_manager_state().unwrap(), state);
}

#[test]
fn sqlite_profile_reads_normalize_legacy_buckets_and_reject_invalid_values() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("profile-validation.db");
    SqliteStore::open(&database).unwrap();
    let legacy_id = Uuid::new_v4();
    let invalid_id = Uuid::new_v4();
    let connection = Connection::open(&database).unwrap();
    for (id, default_bucket) in [(legacy_id, None), (invalid_id, Some("s3://bucket/"))] {
        connection
            .execute(
                "INSERT INTO core_profiles(id, body) VALUES(?1, ?2)",
                rusqlite::params![
                    id.to_string(),
                    json!({
                        "id": id,
                        "name": "external",
                        "kind": {
                            "kind": "external_config",
                            "path": temporary.path().join("obs.cfg").display().to_string()
                        },
                        "endpoint": null,
                        "default_bucket": default_bucket,
                        "default_args": [],
                        "created_at": Utc::now()
                    })
                    .to_string()
                ],
            )
            .unwrap();
    }
    drop(connection);

    let store = SqliteStore::open(&database).unwrap();
    assert_eq!(
        store.profile(legacy_id).unwrap().unwrap().default_bucket,
        None
    );
    assert_eq!(
        store.profile(invalid_id).unwrap_err().code(),
        ErrorCode::FtBadRequest
    );
    assert_eq!(
        store.profiles().unwrap_err().code(),
        ErrorCode::FtBadRequest
    );
}

#[test]
fn sqlite_reads_legacy_statistics_without_new_summary_fields() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("filetools-core.db");
    let task_id;
    {
        let store = SqliteStore::open(&database).unwrap();
        let mut task = TaskSummary::queued(
            local_request(OperationKind::List, temporary.path()),
            Utc::now(),
        )
        .unwrap();
        task.status = TaskStatus::Succeeded;
        task.finished_at = Some(Utc::now());
        task.statistics.processed = 1;
        task.statistics.bytes = 512;
        task_id = task.id;
        store.save_task(&task, &BTreeSet::new()).unwrap();
    }

    let connection = Connection::open(&database).unwrap();
    let body: String = connection
        .query_row(
            "SELECT body FROM core_tasks WHERE id=?1",
            [task_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let mut legacy: serde_json::Value = serde_json::from_str(&body).unwrap();
    let statistics = legacy["statistics"].as_object_mut().unwrap();
    statistics.remove("duration_ms");
    statistics.remove("speed_bytes_per_second");
    statistics.remove("retries");
    connection
        .execute(
            "UPDATE core_tasks SET body=?1 WHERE id=?2",
            [serde_json::to_string(&legacy).unwrap(), task_id.to_string()],
        )
        .unwrap();
    drop(connection);

    let store = SqliteStore::open(&database).unwrap();
    let task = store.task(task_id).unwrap().unwrap();
    assert_eq!(task.statistics.processed, 1);
    assert_eq!(task.statistics.bytes, 512);
    assert_eq!(task.statistics.duration_ms, 0);
    assert_eq!(task.statistics.speed_bytes_per_second, 0);
    assert_eq!(task.statistics.retries, 0);
}

#[test]
fn sqlite_rejects_plaintext_secret_fields_and_stores_only_ciphertext() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("filetools-core.db");
    let store = SqliteStore::open(&database).unwrap();

    let mut unsafe_request = TaskRequest::new(OperationKind::List);
    unsafe_request
        .options
        .insert("access_key".into(), json!("access-value"));
    assert_eq!(
        TaskSummary::queued(unsafe_request, Utc::now())
            .unwrap_err()
            .code(),
        ErrorCode::FtBadRequest
    );

    let secrets = BTreeSet::from(["access-value".to_string(), "secret-value".to_string()]);
    let mut safe_task = TaskSummary::queued(
        local_request(OperationKind::List, temporary.path()),
        Utc::now(),
    )
    .unwrap();
    safe_task.result = Some(json!({"diagnostic": "access-value"}));
    store.save_task(&safe_task, &secrets).unwrap();
    let stored_task = store.task(safe_task.id).unwrap().unwrap();
    assert_eq!(
        stored_task.result,
        Some(json!({"diagnostic": "<redacted>"}))
    );

    let mut event = TaskEvent {
        schema_version: 1,
        id: 0,
        task_id: safe_task.id,
        timestamp: Utc::now(),
        kind: "diagnostic".into(),
        status: None,
        phase: None,
        message: Some("secret-value".into()),
        statistics: Statistics::default(),
        transfer: None,
        error: None,
        next_record_sequence: None,
    };
    store
        .commit_task_event(&mut safe_task, &mut event, &secrets)
        .unwrap();
    assert_eq!(event.message.as_deref(), Some("<redacted>"));

    let mut records = [TaskRecord {
        schema_version: 1,
        id: 0,
        task_id: safe_task.id,
        timestamp: Utc::now(),
        kind: "diagnostic".into(),
        data: json!({"secret_key": "secret-value", "note": "access-value"}),
    }];
    store
        .append_records(&mut safe_task, &mut records, &secrets)
        .unwrap();
    assert_eq!(
        records[0].data,
        json!({"secret_key": "<redacted>", "note": "<redacted>"})
    );

    let protector = InMemorySecretProtector::new("test-key").unwrap();
    let credentials = filetools_core::ManagedCredentials {
        access_key: "access-value".into(),
        secret_key: "secret-value".into(),
        security_token: None,
    };
    let id = Uuid::new_v4();
    let profile = ObsProfile {
        id,
        name: "managed".into(),
        kind: ProfileKind::ManagedWindowsSecret {
            secret_ref: format!("dpapi:{id}"),
        },
        endpoint: Some("https://obs.example.test".into()),
        default_bucket: Some("managed-bucket".into()),
        aws: Default::default(),
        default_args: Vec::new(),
        created_at: Utc::now(),
    };
    store
        .save_managed_profile(&profile, &credentials, &protector)
        .unwrap();
    assert_eq!(
        store.managed_credentials(id, &protector).unwrap(),
        Some(credentials)
    );
    store.checkpoint_wal().unwrap();
    drop(store);

    let database_bytes = fs::read(&database).unwrap();
    let database_text = String::from_utf8_lossy(&database_bytes);
    assert!(!database_text.contains("access-value"));
    assert!(!database_text.contains("secret-value"));
}

#[test]
fn schema_v3_preserves_legacy_dpapi_profile_rows_and_ciphertext() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("schema-v3-legacy-profile.db");
    let store = SqliteStore::open(&database).unwrap();
    let protector = InMemorySecretProtector::new("legacy-profile-fixture").unwrap();
    let credentials = filetools_core::ManagedCredentials {
        access_key: "legacy-access".into(),
        secret_key: "legacy-secret".into(),
        security_token: None,
    };
    let id = Uuid::new_v4();
    let profile = ObsProfile {
        id,
        name: "legacy Windows profile".into(),
        kind: ProfileKind::ManagedWindowsSecret {
            secret_ref: format!("dpapi:{id}"),
        },
        endpoint: Some("https://obs.example.test".into()),
        default_bucket: Some("legacy-bucket".into()),
        aws: Default::default(),
        default_args: Vec::new(),
        created_at: Utc::now(),
    };
    store
        .save_managed_profile(&profile, &credentials, &protector)
        .unwrap();
    let original_ciphertext = store.encrypted_profile_secret(id).unwrap().unwrap();
    drop(store);

    let reopened = SqliteStore::open(&database).unwrap();
    assert_eq!(reopened.profile(id).unwrap(), Some(profile));
    assert_eq!(
        reopened.encrypted_profile_secret(id).unwrap(),
        Some(original_ciphertext)
    );
    assert_eq!(
        reopened.managed_credentials(id, &protector).unwrap(),
        Some(credentials)
    );
    drop(reopened);

    let connection = Connection::open(&database).unwrap();
    let schema_version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(schema_version, 3);
}

#[test]
fn schema_v3_round_trips_new_platform_managed_profiles() {
    let temporary = tempdir().unwrap();
    let database = temporary.path().join("schema-v3-platform-profile.db");
    let store = SqliteStore::open(&database).unwrap();
    let protector = InMemorySecretProtector::new("platform-profile-fixture").unwrap();
    let credentials = filetools_core::ManagedCredentials {
        access_key: "platform-access".into(),
        secret_key: "platform-secret".into(),
        security_token: Some("platform-token".into()),
    };
    let id = Uuid::new_v4();
    let prefix = ["linux", "secret-service-v1"].join("-");
    let profile = ObsProfile {
        id,
        name: "platform-secure profile".into(),
        kind: ProfileKind::ManagedSecret {
            secret_ref: format!("{prefix}:{id}"),
        },
        endpoint: Some("https://obs.example.test".into()),
        default_bucket: Some("platform-bucket".into()),
        aws: Default::default(),
        default_args: Vec::new(),
        created_at: Utc::now(),
    };
    store
        .save_managed_profile(&profile, &credentials, &protector)
        .unwrap();

    assert_eq!(store.profile(id).unwrap(), Some(profile));
    assert_eq!(
        store.managed_credentials(id, &protector).unwrap(),
        Some(credentials)
    );
    let schema_version: i64 = Connection::open(&database)
        .unwrap()
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(schema_version, 3);
}

#[test]
fn sqlite_rejects_invalid_profile_execution_defaults() {
    let temporary = tempdir().unwrap();
    let store = SqliteStore::open(temporary.path().join("filetools-core.db")).unwrap();
    let mut profile = ObsProfile {
        id: Uuid::new_v4(),
        name: "external".into(),
        kind: ProfileKind::ExternalConfig {
            path: temporary.path().join("obs.cfg").display().to_string(),
        },
        endpoint: Some("file://not-an-obs-endpoint".into()),
        default_bucket: Some("external-bucket".into()),
        aws: Default::default(),
        default_args: Vec::new(),
        created_at: Utc::now(),
    };
    assert_eq!(
        store.save_external_profile(&profile).unwrap_err().code(),
        ErrorCode::FtBadRequest
    );

    profile.endpoint = Some("https://obs.example.test".into());
    profile.default_args = vec!["acl=private".into()];
    assert_eq!(
        store.save_external_profile(&profile).unwrap_err().code(),
        ErrorCode::FtBadRequest
    );

    profile.default_args = vec![r#"-o="D:\reports dir""#.into()];
    assert_eq!(
        store.save_external_profile(&profile).unwrap_err().code(),
        ErrorCode::FtBadRequest
    );

    profile.default_args.clear();
    profile.default_bucket = Some("s3://external-bucket/".into());
    assert_eq!(
        store.save_external_profile(&profile).unwrap_err().code(),
        ErrorCode::FtBadRequest
    );
}

#[test]
fn sqlite_rejects_read_only_environment_profiles() {
    let temporary = tempdir().unwrap();
    let store = SqliteStore::open(temporary.path().join("environment-profile.db")).unwrap();
    let profile = ObsProfile {
        id: Uuid::new_v4(),
        name: "environment".into(),
        kind: ProfileKind::Environment,
        endpoint: Some("https://obs.example.com".into()),
        default_bucket: Some("environment-bucket".into()),
        aws: Default::default(),
        default_args: Vec::new(),
        created_at: Utc::now(),
    };
    assert_eq!(
        store.save_external_profile(&profile).unwrap_err().code(),
        ErrorCode::FtBadRequest
    );
}

#[test]
fn retention_removes_only_expired_task_data_and_preserves_profiles() {
    let temporary = tempdir().unwrap();
    let store = SqliteStore::open(temporary.path().join("filetools-core.db")).unwrap();
    let now = Utc::now();
    let secrets = BTreeSet::new();
    let mut expired = TaskSummary::queued(
        local_request(OperationKind::List, temporary.path()),
        now - Duration::days(40),
    )
    .unwrap();
    expired.status = TaskStatus::Succeeded;
    expired.finished_at = Some(now - Duration::days(40));
    store.save_task(&expired, &secrets).unwrap();
    let mut current =
        TaskSummary::queued(local_request(OperationKind::List, temporary.path()), now).unwrap();
    current.status = TaskStatus::Succeeded;
    current.finished_at = Some(now);
    store.save_task(&current, &secrets).unwrap();

    let profile = ObsProfile {
        id: Uuid::new_v4(),
        name: "external".into(),
        kind: ProfileKind::ExternalConfig {
            path: temporary.path().join("obs.cfg").display().to_string(),
        },
        endpoint: None,
        default_bucket: None,
        aws: Default::default(),
        default_args: Vec::new(),
        created_at: now,
    };
    store.save_external_profile(&profile).unwrap();

    let result = store.apply_retention(&AppSettings::default(), now).unwrap();
    assert_eq!(result.deleted_tasks, 1);
    assert_eq!(result.profiles_preserved, 1);
    assert!(store.task(expired.id).unwrap().is_none());
    assert!(store.task(current.id).unwrap().is_some());
    assert!(store.profile(profile.id).unwrap().is_some());
}

#[test]
fn guarded_legacy_reset_deletes_only_exact_verified_default_directory() {
    let temporary = tempdir().unwrap();
    let local_app_data = temporary.path().join("LocalAppData");
    let user_profile = temporary.path().join("User");
    let workspace = temporary.path().join("Workspace");
    fs::create_dir_all(&local_app_data).unwrap();
    fs::create_dir_all(&user_profile).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    let legacy = local_app_data.join("Filetools");
    create_legacy_directory(&legacy);
    fs::create_dir(legacy.join("tasks")).unwrap();
    let marker = temporary.path().join("state/reset-complete");
    let request = LegacyResetRequest {
        local_app_data: local_app_data.clone(),
        user_profile,
        workspace,
        data_dir_override: None,
        completion_marker: marker.clone(),
    };
    let outcome = LegacyResetService::execute(&request).unwrap();
    assert!(matches!(outcome, LegacyResetOutcome::Deleted { .. }));
    assert!(!legacy.exists());
    assert!(marker.exists());
    assert_eq!(
        LegacyResetService::execute(&request).unwrap(),
        LegacyResetOutcome::AlreadyCompleted
    );
    fs::write(&marker, "invalid-marker").unwrap();
    assert_eq!(
        LegacyResetService::execute(&request).unwrap_err().code(),
        ErrorCode::FtLegacyResetUnsafe
    );
}

#[test]
fn guarded_legacy_reset_refuses_overrides_protected_paths_and_unknown_markers() {
    let temporary = tempdir().unwrap();
    let local_app_data = temporary.path().join("LocalAppData");
    let user_profile = temporary.path().join("User");
    let workspace = temporary.path().join("Workspace");
    fs::create_dir_all(&local_app_data).unwrap();
    fs::create_dir_all(&user_profile).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    let legacy = local_app_data.join("Filetools");
    create_legacy_directory(&legacy);

    let override_request = LegacyResetRequest {
        local_app_data: local_app_data.clone(),
        user_profile: user_profile.clone(),
        workspace: workspace.clone(),
        data_dir_override: Some(temporary.path().join("custom")),
        completion_marker: temporary.path().join("override-marker"),
    };
    assert_eq!(
        LegacyResetService::execute(&override_request)
            .unwrap_err()
            .code(),
        ErrorCode::FtLegacyResetUnsafe
    );
    assert!(legacy.exists());

    fs::write(legacy.join("unexpected.txt"), b"do not delete").unwrap();
    let unknown_marker_request = LegacyResetRequest {
        local_app_data: local_app_data.clone(),
        user_profile: user_profile.clone(),
        workspace: workspace.clone(),
        data_dir_override: None,
        completion_marker: temporary.path().join("unknown-marker"),
    };
    assert_eq!(
        LegacyResetService::execute(&unknown_marker_request)
            .unwrap_err()
            .code(),
        ErrorCode::FtLegacyResetUnsafe
    );
    assert!(legacy.exists());
    fs::remove_file(legacy.join("unexpected.txt")).unwrap();

    let protected_request = LegacyResetRequest {
        local_app_data: local_app_data.clone(),
        user_profile,
        workspace: local_app_data,
        data_dir_override: None,
        completion_marker: temporary.path().join("protected-marker"),
    };
    assert_eq!(
        LegacyResetService::execute(&protected_request)
            .unwrap_err()
            .code(),
        ErrorCode::FtLegacyResetUnsafe
    );
    assert!(legacy.exists());
}

fn create_legacy_directory(path: &std::path::Path) {
    fs::create_dir_all(path).unwrap();
    let connection = Connection::open(path.join("filetools.db")).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE tasks(id TEXT PRIMARY KEY, body TEXT NOT NULL);
             CREATE TABLE task_events(task_id TEXT NOT NULL, seq INTEGER NOT NULL, body TEXT NOT NULL);
             CREATE TABLE profiles(id TEXT PRIMARY KEY, body TEXT NOT NULL);",
        )
        .unwrap();
}

#[test]
fn export_metadata_remains_versioned() {
    let metadata = ExportMetadata {
        schema_version: 1,
        task_id: Uuid::new_v4(),
        generated_at: Utc::now(),
        redacted: true,
    };
    assert_eq!(metadata.schema_version, 1);
}

#[test]
fn retention_preserves_referenced_ancestors_and_collects_expired_partial_artifacts() {
    let tmp = tempdir().unwrap();
    let db = SqliteStore::open(tmp.path().join("history.db")).unwrap();
    let now = Utc::now();
    let old = now - Duration::days(200);
    let mut parent =
        TaskSummary::queued(local_request(OperationKind::List, tmp.path()), old).unwrap();
    parent.status = TaskStatus::Partial;
    parent.finished_at = Some(old);
    db.save_task(&parent, &BTreeSet::new()).unwrap();
    let owned = db.transfer_data_root(parent.id).unwrap();
    let artifact = owned.resolve_relative("part").unwrap();
    fs::write(&artifact, b"saved").unwrap();
    let mut child = TaskSummary::queued(parent.request.clone(), old).unwrap();
    child
        .request
        .options
        .insert("resume_parent_task_id".into(), parent.id.to_string().into());
    db.save_task(&child, &BTreeSet::new()).unwrap();
    assert_eq!(
        db.apply_retention(&AppSettings::default(), now)
            .unwrap()
            .deleted_tasks,
        0
    );
    assert_eq!(fs::read(&artifact).unwrap(), b"saved");
    child.status = TaskStatus::Succeeded;
    child.finished_at = Some(old);
    db.save_task(&child, &BTreeSet::new()).unwrap();
    let _pending_preflight = db.create_batch_manifest(parent.id).unwrap();
    assert_eq!(
        db.apply_retention(&AppSettings::default(), now)
            .unwrap()
            .deleted_tasks,
        1
    );
    assert!(artifact.is_file());
    db.cleanup_batch_manifests_on_startup().unwrap();
    assert_eq!(
        db.apply_retention(&AppSettings::default(), now)
            .unwrap()
            .deleted_tasks,
        1
    );
    assert!(!owned.path().exists());
}

#[test]
fn retention_retries_an_empty_directory_but_preserves_unowned_files() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("history.db");
    let db = SqliteStore::open(&path).unwrap();
    let task_id = Uuid::new_v4();
    let pending = tmp.path().join("transfer-data").join(task_id.to_string());
    fs::create_dir_all(&pending).unwrap();
    Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO core_metadata(key,value) VALUES('retention/' || ?1, ?1)",
            [task_id.to_string()],
        )
        .unwrap();
    let unrelated = pending.join("external");
    fs::write(&unrelated, b"keep").unwrap();
    assert!(db
        .apply_retention(&AppSettings::default(), Utc::now())
        .is_err());
    assert_eq!(fs::read(&unrelated).unwrap(), b"keep");
    fs::remove_file(unrelated).unwrap();
    db.apply_retention(&AppSettings::default(), Utc::now())
        .unwrap();
    assert!(!pending.exists());
}

#[test]
fn history_finds_old_paths_and_pages_identical_timestamps_without_duplicates() {
    use filetools_core::persistence::TaskListFilter;
    let tmp = tempdir().unwrap();
    let db = SqliteStore::open(tmp.path().join("history.db")).unwrap();
    let time = Utc::now();
    let mut task =
        TaskSummary::queued(local_request(OperationKind::List, tmp.path()), time).unwrap();
    for _ in 0..501 {
        task.id = Uuid::new_v4();
        db.save_task(&task, &BTreeSet::new()).unwrap();
    }
    let path = tmp.path().join("old_100%_样本");
    fs::create_dir(&path).unwrap();
    task.id = Uuid::new_v4();
    task.created_at -= Duration::days(1);
    task.request.source = Some(StorageLocation::local(
        LocalRoot::new(tmp.path())
            .unwrap()
            .resolve_existing(&path)
            .unwrap(),
    ));
    task.status = TaskStatus::Failed;
    task.request
        .options
        .insert("task_intent".into(), "browser_download".into());
    db.save_task(&task, &BTreeSet::new()).unwrap();
    let filtered = db
        .filtered_tasks(
            100,
            &TaskListFilter {
                query: "100%_样本".into(),
                status: Some(TaskStatus::Failed),
                before: None,
            },
        )
        .unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id, task.id);
    assert_eq!(
        db.filtered_tasks(
            100,
            &TaskListFilter {
                query: "下载".into(),
                ..Default::default()
            }
        )
        .unwrap()[0]
            .id,
        task.id
    );
    let mut query = TaskListFilter::default();
    let mut ids = BTreeSet::new();
    loop {
        let page = db.filtered_tasks(100, &query).unwrap();
        let Some(last) = page.last() else { break };
        query.before = Some((last.created_at, last.id));
        for task in page {
            assert!(ids.insert(task.id));
        }
    }
    assert_eq!(ids.len(), 502);
}
