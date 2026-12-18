use chrono::Utc;
use filetools_core::obs::parse_obsutil_progress;
use filetools_core::operation::validate_task_request;
use filetools_core::{
    confirmation_digest, ensure_obsutil_success, ensure_obsutil_task_success,
    failed_count_improved, managed_obs_plan, obsutil_confirmation_prompt_detected,
    obsutil_no_task_detected, obsutil_output_summary, parse_failed_count, parse_obs_du_bytes,
    parse_obs_list_output, parse_obs_stat_bytes, parse_obs_transfer_report, parse_skipped_count,
    parse_succeeded_count, retry, validate_operation, AwsS3CommandPlanner, AwsS3Context,
    AwsTlsConfig, CancellationFlag, CommandOutput, ConcurrencyLimits, ConcurrencyOverrides,
    ConcurrencyPolicy, ErrorCode, ErrorProjection, ExportFormat, ExportMetadata, ExportPage,
    FileToolsError, ImpactEstimate, InMemoryCommandExecutor, ManagedCredentials, NeverCancelled,
    ObsCleanupScanResult, ObsCleanupScanSnapshot, ObsCleanupScanStatus, ObsCommandPlanner,
    ObsEntry, ObsEntryKind, ObsLocation, ObsProfile, ObsScope, ObsTransferRecordStatus,
    OperationKind, OperationPolicy, ProfileKind, RetryPolicy, Sleeper, Statistics, StorageLocation,
    TaskBatchItem, TaskEvent, TaskRecord, TaskRequest, TaskStatus, TaskSummary,
    EXPORT_SCHEMA_VERSION, MAX_TASK_BATCH_ITEMS, MAX_TASK_REQUEST_BYTES,
};
use filetools_core::{CommandExecutor, CommandPlan};
use serde_json::json;
use std::{collections::BTreeSet, path::PathBuf, time::Duration};
use tempfile::tempdir;
use uuid::Uuid;

fn obs(value: &str, boundary: &str, profile_id: Uuid) -> StorageLocation {
    let scope = ObsScope::new(
        Some(profile_id),
        Some("HTTPS://OBS.EXAMPLE.TEST/".into()),
        ObsLocation::parse(boundary).unwrap(),
    )
    .unwrap();
    StorageLocation::obs(ObsLocation::parse(value).unwrap(), scope).unwrap()
}

fn local_request(operation: OperationKind, root: &std::path::Path) -> TaskRequest {
    let local_root = filetools_core::LocalRoot::new(root).unwrap();
    let mut request = TaskRequest::new(operation);
    request.source = Some(StorageLocation::local(
        local_root.resolve_existing(root).unwrap(),
    ));
    request
}

#[test]
fn stable_error_codes_preserve_existing_meanings() {
    let cases = [
        (
            FileToolsError::BadRequest("x".into()),
            ErrorCode::FtBadRequest,
        ),
        (
            FileToolsError::ConfirmationRequired("x".into()),
            ErrorCode::FtConfirmationRequired,
        ),
        (
            FileToolsError::ObsBoundaryConflict("x".into()),
            ErrorCode::FtObsBoundaryConflict,
        ),
        (
            FileToolsError::LocalBoundaryConflict("x".into()),
            ErrorCode::FtLocalBoundaryConflict,
        ),
        (
            FileToolsError::SymlinkEscape("x".into()),
            ErrorCode::FtSymlinkEscape,
        ),
        (
            FileToolsError::TargetConflict("x".into()),
            ErrorCode::FtTargetConflict,
        ),
        (
            FileToolsError::ObsAccessDenied("x".into()),
            ErrorCode::FtObsAccessDenied,
        ),
        (
            FileToolsError::ObsServiceError("x".into()),
            ErrorCode::FtObsServiceError,
        ),
    ];
    for (error, expected) in cases {
        assert_eq!(error.code(), expected);
        assert!(expected.as_str().starts_with("FT_"));
    }
}

#[test]
fn obs_normalization_and_scope_boundaries_are_strict() {
    let location = ObsLocation::parse("s3://bucket//a/b//").unwrap();
    assert_eq!(location.normalized(), "s3://bucket/a/b/");
    assert_eq!(
        ObsLocation::parse("obs://bucket/legacy item.txt")
            .unwrap()
            .normalized(),
        "s3://bucket/legacy item.txt"
    );
    assert!(ObsLocation::parse("s3://bucket/a/../b").is_err());
    assert_eq!(
        ObsLocation::parse("s3://bucket/a?query")
            .unwrap()
            .normalized(),
        "s3://bucket/a?query"
    );
    assert!(ObsLocation::parse("http://bucket/a").is_err());

    let scope = ObsScope::new(
        None,
        Some("https://OBS.EXAMPLE.TEST/".into()),
        ObsLocation::parse("s3://bucket/a/").unwrap(),
    )
    .unwrap();
    assert_eq!(scope.endpoint(), Some("https://obs.example.test"));
    assert!(ObsScope::new(
        None,
        Some("https://".into()),
        ObsLocation::parse("s3://bucket/").unwrap(),
    )
    .is_err());
    assert!(ObsScope::new(
        None,
        Some("https://obs.example.test/path".into()),
        ObsLocation::parse("s3://bucket/").unwrap(),
    )
    .is_err());
    assert!(ObsScope::new(
        None,
        Some("https://obs.example.test".into()),
        ObsLocation::parse("s3://bucket/object.txt").unwrap(),
    )
    .is_err());
    assert!(ObsScope::new(
        None,
        Some("https://user@obs.example.test".into()),
        ObsLocation::parse("s3://bucket/").unwrap(),
    )
    .is_err());
    assert!(scope
        .validate(&ObsLocation::parse("s3://bucket/a/b.txt").unwrap())
        .is_ok());
    assert!(scope
        .validate(&ObsLocation::parse("s3://bucket/ab/b.txt").unwrap())
        .is_err());

    let serialized = serde_json::to_string(&location).unwrap();
    assert_eq!(serialized, "\"s3://bucket/a/b/\"");
    assert!(serde_json::from_str::<ObsLocation>("\"s3://bucket/x/../y\"").is_err());

    let valid_storage = StorageLocation::obs(
        ObsLocation::parse("s3://bucket/a/item.txt").unwrap(),
        scope.clone(),
    )
    .unwrap();
    let serialized = serde_json::to_string(&valid_storage).unwrap();
    assert_eq!(
        serde_json::from_str::<StorageLocation>(&serialized).unwrap(),
        valid_storage
    );
    let invalid_storage = json!({
        "storage": "obs",
        "location": "s3://bucket/outside.txt",
        "scope": {
            "profile_id": null,
            "endpoint": "https://obs.example.test",
            "boundary": "s3://bucket/a/"
        }
    });
    assert!(serde_json::from_value::<StorageLocation>(invalid_storage).is_err());

    let managed_kind: ProfileKind =
        serde_json::from_value(json!({"kind": "managed_windows_secret"})).unwrap();
    assert!(matches!(
        managed_kind,
        ProfileKind::ManagedWindowsSecret { ref secret_ref } if secret_ref.is_empty()
    ));
}

#[test]
fn default_obs_bucket_names_and_legacy_profiles_are_compatible() {
    assert_eq!(
        filetools_core::normalize_obs_bucket_name("  transfer-bucket  ").unwrap(),
        Some("transfer-bucket".into())
    );
    assert_eq!(
        filetools_core::default_obs_location("transfer-bucket")
            .unwrap()
            .normalized(),
        "s3://transfer-bucket/"
    );
    for invalid in [
        "",
        "ab",
        "OBS-Bucket",
        "s3://bucket/",
        "bucket/path",
        "bucket*",
        "bucket?query",
        "bucket#fragment",
        "bucket..name",
        "bucket.-name",
        "192.0.2.1",
    ] {
        assert!(
            filetools_core::normalize_obs_bucket_name(invalid).is_err()
                || invalid.trim().is_empty()
        );
    }

    let legacy = json!({
        "id": Uuid::nil(),
        "name": "legacy",
        "kind": { "kind": "external_config", "path": "C:\\obs.cfg" },
        "endpoint": null,
        "default_args": [],
        "created_at": "1970-01-01T00:00:00Z"
    });
    let profile: ObsProfile = serde_json::from_value(legacy).unwrap();
    assert_eq!(profile.default_bucket, None);
}

#[test]
fn operation_matrix_forbids_cross_storage_moves_and_cross_scope_obs() {
    let profile = Uuid::new_v4();
    let source = obs("s3://bucket/a.txt", "s3://bucket/", profile);
    let destination = obs("s3://bucket/b.txt", "s3://bucket/", profile);
    validate_operation(&OperationPolicy {
        operation: OperationKind::Move,
        source: Some(source.clone()),
        destination: Some(destination),
        dry_run: false,
    })
    .unwrap();

    let other_bucket = obs("s3://other/b.txt", "s3://other/", profile);
    let error = validate_operation(&OperationPolicy {
        operation: OperationKind::Copy,
        source: Some(source.clone()),
        destination: Some(other_bucket),
        dry_run: false,
    })
    .unwrap_err();
    assert_eq!(error.code(), ErrorCode::FtObsBoundaryConflict);

    let root = tempdir().unwrap();
    let local_root = filetools_core::LocalRoot::new(root.path()).unwrap();
    std::fs::write(root.path().join("local.txt"), b"data").unwrap();
    let local = StorageLocation::local(
        local_root
            .resolve_existing(root.path().join("local.txt"))
            .unwrap(),
    );
    let error = validate_operation(&OperationPolicy {
        operation: OperationKind::Move,
        source: Some(local),
        destination: Some(source),
        dry_run: false,
    })
    .unwrap_err();
    assert_eq!(error.code(), ErrorCode::FtTransferUnsupported);
}

#[test]
fn task_request_batch_is_backward_compatible_and_keeps_recursive_prefixes_unexpanded() {
    let profile = Uuid::new_v4();
    let mut request = TaskRequest::new(OperationKind::Copy);
    request.batch_items.push(TaskBatchItem {
        source: obs("s3://bucket/source/", "s3://bucket/", profile),
        destination: Some(obs("s3://bucket/destination/", "s3://bucket/", profile)),
        recursive: true,
        options: [
            ("known_total_bytes".into(), json!(u64::MAX)),
            ("task_intent".into(), json!("browser_download")),
        ]
        .into_iter()
        .collect(),
    });

    validate_task_request(&request).unwrap();
    let serialized = serde_json::to_value(&request).unwrap();
    assert_eq!(serialized["batch_items"].as_array().unwrap().len(), 1);
    assert_eq!(serialized["batch_items"][0]["recursive"], json!(true));
    assert_eq!(
        serialized["batch_items"][0]["options"]["known_total_bytes"],
        json!(u64::MAX)
    );

    let legacy = json!({
        "schema_version": 1,
        "operation": "copy",
        "source": null,
        "destination": null,
        "recursive": false,
        "dry_run": false,
        "options": {},
        "conflict_rule": { "equal_content": "skip", "different_content": "overwrite" }
    });
    let legacy_request: TaskRequest = serde_json::from_value(legacy).unwrap();
    assert!(legacy_request.batch_items.is_empty());
    assert!(!serde_json::to_value(legacy_request)
        .unwrap()
        .as_object()
        .unwrap()
        .contains_key("batch_items"));
}

#[test]
fn task_request_batch_rejects_unsupported_shape_duplicates_secrets_and_limits() {
    let profile = Uuid::new_v4();
    let source = obs("s3://bucket/source.txt", "s3://bucket/", profile);
    let destination = obs("s3://bucket/destination.txt", "s3://bucket/", profile);
    let item = || TaskBatchItem {
        source: source.clone(),
        destination: Some(destination.clone()),
        recursive: false,
        options: Default::default(),
    };

    let mut duplicate = TaskRequest::new(OperationKind::Copy);
    duplicate.batch_items = vec![item(), item()];
    assert_eq!(
        validate_task_request(&duplicate).unwrap_err().code(),
        ErrorCode::FtTargetConflict
    );

    let mut unsupported = duplicate.clone();
    unsupported.batch_items.truncate(1);
    unsupported.operation = OperationKind::Sync;
    assert_eq!(
        validate_task_request(&unsupported).unwrap_err().code(),
        ErrorCode::FtTransferUnsupported
    );

    let mut shaped = duplicate.clone();
    shaped.batch_items.truncate(1);
    shaped.source = Some(source.clone());
    assert_eq!(
        validate_task_request(&shaped).unwrap_err().code(),
        ErrorCode::FtBadRequest
    );

    let mut secret = duplicate.clone();
    secret.batch_items.truncate(1);
    secret.batch_items[0]
        .options
        .insert("secret_key".into(), json!("must-not-persist"));
    assert_eq!(
        validate_task_request(&secret).unwrap_err().code(),
        ErrorCode::FtBadRequest
    );

    let mut too_many = TaskRequest::new(OperationKind::Copy);
    too_many.batch_items = vec![item(); MAX_TASK_BATCH_ITEMS + 1];
    assert_eq!(
        validate_task_request(&too_many).unwrap_err().code(),
        ErrorCode::FtBadRequest
    );

    let mut too_large = TaskRequest::new(OperationKind::Copy);
    too_large.batch_items.push(TaskBatchItem {
        source,
        destination: Some(destination),
        recursive: false,
        options: [("note".into(), json!("x".repeat(MAX_TASK_REQUEST_BYTES)))]
            .into_iter()
            .collect(),
    });
    assert_eq!(
        validate_task_request(&too_large).unwrap_err().code(),
        ErrorCode::FtBadRequest
    );
}

#[test]
fn task_request_batch_reuses_per_item_operation_and_obs_boundary_rules() {
    let profile = Uuid::new_v4();
    let mut delete_root = TaskRequest::new(OperationKind::Delete);
    delete_root.batch_items.push(TaskBatchItem {
        source: obs("s3://bucket/", "s3://bucket/", profile),
        destination: None,
        recursive: true,
        options: Default::default(),
    });
    assert_eq!(
        validate_task_request(&delete_root).unwrap_err().code(),
        ErrorCode::FtObsBoundaryConflict
    );

    let mut nested = TaskRequest::new(OperationKind::Move);
    nested.batch_items.push(TaskBatchItem {
        source: obs("s3://bucket/source/", "s3://bucket/", profile),
        destination: Some(obs("s3://bucket/source/nested/", "s3://bucket/", profile)),
        recursive: true,
        options: Default::default(),
    });
    assert_eq!(
        validate_task_request(&nested).unwrap_err().code(),
        ErrorCode::FtTargetConflict
    );

    let mut mismatched = TaskRequest::new(OperationKind::Copy);
    mismatched.batch_items.push(TaskBatchItem {
        source: obs("s3://bucket/source.txt", "s3://bucket/", profile),
        destination: Some(obs("s3://other/destination.txt", "s3://other/", profile)),
        recursive: false,
        options: Default::default(),
    });
    assert_eq!(
        validate_task_request(&mismatched).unwrap_err().code(),
        ErrorCode::FtObsBoundaryConflict
    );
}

#[test]
fn obs_object_and_prefix_mutations_enforce_exact_shapes_and_targets() {
    let profile = Uuid::new_v4();
    let planner = ObsCommandPlanner::new("obsutil", Duration::from_secs(10)).unwrap();

    let mut copy = TaskRequest::new(OperationKind::Copy);
    copy.source = Some(obs("s3://bucket/source.txt", "s3://bucket/", profile));
    copy.destination = Some(obs(
        "s3://bucket/archive/source.txt",
        "s3://bucket/",
        profile,
    ));
    let plan = planner.plan(&copy).unwrap();
    assert_eq!(
        &plan.args[..3],
        [
            "cp",
            "s3://bucket/source.txt",
            "s3://bucket/archive/source.txt"
        ]
    );
    assert!(!plan.args.contains(&"-r".into()));
    assert!(!plan.args.contains(&"-flat".into()));
    assert!(plan.args.contains(&"-encoding-type=url".into()));

    copy.source = Some(obs(
        "s3://bucket/source/file name.txt",
        "s3://bucket/",
        profile,
    ));
    copy.destination = Some(obs(
        "s3://bucket/archive/file name.txt",
        "s3://bucket/",
        profile,
    ));
    let spaced_plan = planner.plan(&copy).unwrap();
    assert_eq!(spaced_plan.args[1], "s3://bucket/source/file name.txt");
    assert_eq!(spaced_plan.args[2], "s3://bucket/archive/file name.txt");
    assert!(spaced_plan.args.contains(&"-encoding-type=url".into()));

    copy.destination = copy.source.clone();
    assert_eq!(
        planner.plan(&copy).unwrap_err().code(),
        ErrorCode::FtTargetConflict
    );

    copy.source = Some(obs("s3://bucket/source/", "s3://bucket/", profile));
    copy.destination = Some(obs("s3://bucket/archive/source", "s3://bucket/", profile));
    assert_eq!(
        planner.plan(&copy).unwrap_err().code(),
        ErrorCode::FtObsBoundaryConflict
    );

    copy.recursive = true;
    copy.destination = Some(obs("s3://bucket/archive/source/", "s3://bucket/", profile));
    let recursive_copy_plan = planner.plan(&copy).unwrap();
    assert_eq!(
        &recursive_copy_plan.args[..3],
        ["cp", "s3://bucket/source/", "s3://bucket/archive/source/"]
    );
    assert!(recursive_copy_plan.args.contains(&"-r".into()));
    assert!(recursive_copy_plan.args.contains(&"-flat".into()));
    assert!(recursive_copy_plan
        .args
        .contains(&"-encoding-type=url".into()));
    copy.destination = Some(obs(
        "s3://bucket/source/contained/",
        "s3://bucket/",
        profile,
    ));
    assert_eq!(
        planner.plan(&copy).unwrap_err().code(),
        ErrorCode::FtTargetConflict
    );
    copy.destination = Some(obs("s3://bucket/", "s3://bucket/", profile));
    assert_eq!(
        planner.plan(&copy).unwrap_err().code(),
        ErrorCode::FtObsBoundaryConflict
    );

    let mut sync = TaskRequest::new(OperationKind::Sync);
    sync.source = Some(obs("s3://bucket/source/", "s3://bucket/", profile));
    sync.destination = Some(obs("s3://bucket/archive/source/", "s3://bucket/", profile));
    let sync_plan = planner.plan(&sync).unwrap();
    assert_eq!(
        &sync_plan.args[..3],
        ["sync", "s3://bucket/source/", "s3://bucket/archive/source/"]
    );
    assert!(sync_plan.args.contains(&"-encoding-type=url".into()));
    sync.destination = Some(obs(
        "s3://bucket/source/contained/",
        "s3://bucket/",
        profile,
    ));
    assert_eq!(
        planner.plan(&sync).unwrap_err().code(),
        ErrorCode::FtTargetConflict
    );
    sync.destination = sync.source.clone();
    assert_eq!(
        planner.plan(&sync).unwrap_err().code(),
        ErrorCode::FtTargetConflict
    );

    let mut move_request = TaskRequest::new(OperationKind::Move);
    move_request.source = Some(obs("s3://bucket/source.txt", "s3://bucket/", profile));
    move_request.destination = Some(obs(
        "s3://bucket/archive/source.txt",
        "s3://bucket/",
        profile,
    ));
    let move_plan = planner.plan(&move_request).unwrap();
    assert_eq!(
        &move_plan.args[..3],
        [
            "mv",
            "s3://bucket/source.txt",
            "s3://bucket/archive/source.txt"
        ]
    );
    assert!(!move_plan.args.contains(&"-r".into()));
    assert!(move_plan.args.contains(&"-encoding-type=url".into()));
    move_request.recursive = true;
    assert_eq!(
        planner.plan(&move_request).unwrap_err().code(),
        ErrorCode::FtObsBoundaryConflict
    );
    move_request.source = Some(obs("s3://bucket/source/", "s3://bucket/", profile));
    move_request.destination = Some(obs("s3://bucket/archive/source/", "s3://bucket/", profile));
    let recursive_move_plan = planner.plan(&move_request).unwrap();
    assert!(recursive_move_plan.args.contains(&"-r".into()));

    let mut rename = TaskRequest::new(OperationKind::Rename);
    rename.source = Some(obs(
        "s3://bucket/archive/source.txt",
        "s3://bucket/",
        profile,
    ));
    rename.destination = Some(obs(
        "s3://bucket/archive/renamed.txt",
        "s3://bucket/",
        profile,
    ));
    let rename_plan = planner.plan(&rename).unwrap();
    assert_eq!(
        &rename_plan.args[..3],
        [
            "mv",
            "s3://bucket/archive/source.txt",
            "s3://bucket/archive/renamed.txt"
        ]
    );
    assert!(rename_plan.args.contains(&"-encoding-type=url".into()));
    rename.destination = Some(obs(
        "s3://bucket/other/renamed.txt",
        "s3://bucket/",
        profile,
    ));
    assert_eq!(
        planner.plan(&rename).unwrap_err().code(),
        ErrorCode::FtObsBoundaryConflict
    );
    rename.destination = Some(obs(
        "s3://bucket/archive/renamed.txt",
        "s3://bucket/archive/",
        profile,
    ));
    assert_eq!(
        planner.plan(&rename).unwrap_err().code(),
        ErrorCode::FtObsBoundaryConflict
    );

    let mut delete = TaskRequest::new(OperationKind::Delete);
    delete.source = Some(obs("s3://bucket/source.txt", "s3://bucket/", profile));
    let delete_plan = planner.plan(&delete).unwrap();
    assert_eq!(&delete_plan.args[..2], ["rm", "s3://bucket/source.txt"]);
    assert!(!delete_plan.args.contains(&"-r".into()));
    assert!(!delete_plan
        .args
        .iter()
        .any(|argument| argument.starts_with("-encoding-type")));
    delete.recursive = true;
    assert_eq!(
        planner.plan(&delete).unwrap_err().code(),
        ErrorCode::FtObsBoundaryConflict
    );
    delete.source = Some(obs("s3://bucket/source/", "s3://bucket/", profile));
    let recursive_delete_plan = planner.plan(&delete).unwrap();
    assert_eq!(
        &recursive_delete_plan.args[..2],
        ["rm", "s3://bucket/source/"]
    );
    assert!(recursive_delete_plan.args.contains(&"-r".into()));
    assert!(recursive_delete_plan.args.contains(&"-f".into()));
    assert!(!recursive_delete_plan
        .args
        .iter()
        .any(|argument| argument.starts_with("-encoding-type")));
    let profile_owned_delete_plan = ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
        .unwrap()
        .with_profile_defaults(vec!["-encoding-type=url".into(), "-acl=private".into()])
        .unwrap()
        .plan(&delete)
        .unwrap();
    assert!(!profile_owned_delete_plan
        .args
        .iter()
        .any(|argument| argument.starts_with("-encoding-type")));
    assert!(profile_owned_delete_plan
        .args
        .contains(&"-acl=private".into()));
    delete.source = Some(obs("s3://bucket/", "s3://bucket/", profile));
    assert_eq!(
        planner.plan(&delete).unwrap_err().code(),
        ErrorCode::FtObsBoundaryConflict
    );
    delete.recursive = false;
    delete.source = Some(obs("s3://bucket/source/", "s3://bucket/", profile));
    assert_eq!(
        planner.plan(&delete).unwrap_err().code(),
        ErrorCode::FtObsBoundaryConflict
    );
}

#[test]
fn obs_local_recursive_copy_maps_selected_directory_contents_only() {
    let root = tempdir().unwrap();
    let local_root = filetools_core::LocalRoot::new(root.path()).unwrap();
    let source = root.path().join("source");
    std::fs::create_dir(&source).unwrap();
    let profile = Uuid::new_v4();
    let destination = obs("s3://bucket/archive/", "s3://bucket/", profile);
    let planner = ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
        .unwrap()
        .with_profile_defaults(vec![
            "-r".into(),
            "-flat".into(),
            "-disableDirObject".into(),
        ])
        .unwrap();
    let local_location = local_root.resolve_existing(&source).unwrap();
    let expected_source = filetools_core::external_obsutil_path(local_location.path());
    let local_source = StorageLocation::local(local_location);

    let mut copy = TaskRequest::new(OperationKind::Copy);
    copy.source = Some(local_source.clone());
    copy.destination = Some(destination.clone());
    copy.recursive = true;
    let plan = planner.plan(&copy).unwrap();
    assert_eq!(
        &plan.args[..3],
        ["cp", &expected_source, "s3://bucket/archive/"]
    );
    for owned_argument in ["-r", "-flat", "-disableDirObject"] {
        assert_eq!(
            plan.args
                .iter()
                .filter(|argument| argument.as_str() == owned_argument)
                .count(),
            1,
            "{owned_argument} must be operation-owned and unique"
        );
    }

    copy.recursive = false;
    let non_recursive_plan = planner.plan(&copy).unwrap();
    for recursive_argument in ["-r", "-flat", "-disableDirObject"] {
        assert!(!non_recursive_plan
            .args
            .iter()
            .any(|argument| argument == recursive_argument));
    }

    let mut sync = TaskRequest::new(OperationKind::Sync);
    sync.source = Some(local_source.clone());
    sync.destination = Some(destination.clone());
    sync.recursive = true;
    let sync_plan = planner.plan(&sync).unwrap();
    assert_eq!(
        &sync_plan.args[..3],
        ["sync", &expected_source, "s3://bucket/archive/"]
    );
    for copy_argument in ["-r", "-flat", "-disableDirObject"] {
        assert!(!sync_plan
            .args
            .iter()
            .any(|argument| argument == copy_argument));
    }

    let mut obs_copy = TaskRequest::new(OperationKind::Copy);
    obs_copy.source = Some(obs("s3://bucket/source/", "s3://bucket/", profile));
    obs_copy.destination = Some(obs("s3://bucket/archive/", "s3://bucket/", profile));
    obs_copy.recursive = true;
    let obs_copy_plan = planner.plan(&obs_copy).unwrap();
    assert!(!obs_copy_plan.args.contains(&"-disableDirObject".into()));
    assert_eq!(
        obs_copy_plan
            .args
            .iter()
            .filter(|argument| argument.as_str() == "-flat")
            .count(),
        1
    );

    let download_target = StorageLocation::local(
        local_root
            .resolve_target(root.path().join("download"))
            .unwrap(),
    );
    let mut download = TaskRequest::new(OperationKind::Copy);
    download.source = Some(obs("s3://bucket/source/", "s3://bucket/", profile));
    download.destination = Some(download_target);
    download.recursive = true;
    let download_plan = planner.plan(&download).unwrap();
    assert!(!download_plan.args.contains(&"-flat".into()));
    assert!(!download_plan.args.contains(&"-disableDirObject".into()));
}

#[test]
fn obs_planner_preserves_spaced_locations_for_move_and_download() {
    let root = tempdir().unwrap();
    let local_root = filetools_core::LocalRoot::new(root.path()).unwrap();
    let local_target = StorageLocation::local(
        local_root
            .resolve_target(root.path().join("download dir"))
            .unwrap(),
    );
    let profile = Uuid::new_v4();
    let planner = ObsCommandPlanner::new("obsutil", Duration::from_secs(10)).unwrap();
    let source = obs(
        "s3://bucket/中影/父辈 终极预告.mov",
        "s3://bucket/",
        profile,
    );

    let mut move_request = TaskRequest::new(OperationKind::Move);
    move_request.source = Some(source.clone());
    move_request.destination = Some(obs(
        "s3://bucket/archive/父辈 终极预告.mov",
        "s3://bucket/",
        profile,
    ));
    let move_plan = planner.plan(&move_request).unwrap();
    assert_eq!(move_plan.args[1], "s3://bucket/中影/父辈 终极预告.mov");
    assert_eq!(move_plan.args[2], "s3://bucket/archive/父辈 终极预告.mov");
    assert!(move_plan.args.contains(&"-encoding-type=url".into()));
    assert!(move_plan
        .args
        .iter()
        .all(|argument| !argument.contains('"')));

    let mut download_request = TaskRequest::new(OperationKind::Copy);
    download_request.source = Some(source);
    download_request.destination = Some(local_target);
    let download_plan = planner.plan(&download_request).unwrap();
    assert_eq!(download_plan.args[1], "s3://bucket/中影/父辈 终极预告.mov");
    assert!(download_plan.args.contains(&"-encoding-type=url".into()));
    assert!(download_plan
        .args
        .iter()
        .all(|argument| !argument.contains('"')));
}

#[test]
fn obs_list_parser_accepts_separated_human_readable_sizes() {
    let profile = Uuid::new_v4();
    let prefix = ObsLocation::parse("s3://bucket/prefix/").unwrap();
    let output = CommandOutput {
        exit_code: Some(0),
        stdout_tail:
            "Object list:\ns3://bucket/prefix/report.bin, 2026-08-18T10:30:00Z, 1.5 MB, STANDARD"
                .into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    };

    let result = parse_obs_list_output(profile, Some(&prefix), &output).unwrap();
    let report = result
        .entries
        .iter()
        .find(|entry| entry.location == "s3://bucket/prefix/report.bin")
        .unwrap();
    assert_eq!(report.kind, ObsEntryKind::Object);
    assert_eq!(report.bytes, Some(1_572_864));

    let output = CommandOutput {
        exit_code: Some(0),
        stdout_tail: "Object list:\ns3://bucket/prefix/without-timestamp.bin 1.5 MB".into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    };
    let result = parse_obs_list_output(profile, Some(&prefix), &output).unwrap();
    let report = result
        .entries
        .iter()
        .find(|entry| entry.location == "s3://bucket/prefix/without-timestamp.bin")
        .unwrap();
    assert_eq!(report.kind, ObsEntryKind::Object);
    assert_eq!(report.bytes, Some(1_572_864));
}

#[test]
fn obs_size_parsers_accept_aggregate_stat_and_multiline_object_metadata() {
    let aggregate = CommandOutput {
        exit_code: Some(0),
        stdout_tail: "[DU] The total size of s3://bucket/prefix/ is: 10, cost [3]".into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    };
    assert_eq!(parse_obs_du_bytes(&aggregate).unwrap(), 10);

    let stat = CommandOutput {
        exit_code: Some(0),
        stdout_tail: "Key: prefix/report.bin\nSize: 2048\nStorageClass: STANDARD".into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    };
    assert_eq!(parse_obs_stat_bytes(&stat).unwrap(), 2048);

    let profile = Uuid::new_v4();
    let prefix = ObsLocation::parse("s3://bucket/prefix/").unwrap();
    let multiline = CommandOutput {
        exit_code: Some(0),
        stdout_tail: "Object list:\ns3://bucket/prefix/very long report.bin\nModifiedTime: 2026-08-19T10:30:00Z\nStorageClass: STANDARD\nSize: 4096".into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    };
    let result = parse_obs_list_output(profile, Some(&prefix), &multiline).unwrap();
    assert_eq!(result.entries[0].bytes, Some(4096));

    let unknown = CommandOutput {
        stdout_tail: "Object list:\ns3://bucket/prefix/unknown.bin\nModifiedTime: 2026-08-19T10:30:00Z\nStorageClass: STANDARD".into(),
        ..multiline
    };
    let result = parse_obs_list_output(profile, Some(&prefix), &unknown).unwrap();
    assert_eq!(result.entries[0].bytes, None);

    let numeric_etag = CommandOutput {
        stdout_tail: "Object list:\ns3://bucket/prefix/etag-only.bin, 2026-08-19T10:30:00Z, application/octet-stream, 1234567890, STANDARD".into(),
        ..unknown
    };
    let result = parse_obs_list_output(profile, Some(&prefix), &numeric_etag).unwrap();
    assert_eq!(result.entries[0].bytes, None);
}

#[test]
fn obs_list_parser_accepts_official_wrapped_metadata_for_many_objects() {
    let profile = Uuid::new_v4();
    let prefix = ObsLocation::parse("s3://bucket/prefix/").unwrap();
    let mut stdout = String::from("Object list:\n");
    let mut expected_bytes = 0_u64;
    for index in 1_u64..=131 {
        expected_bytes += index;
        stdout.push_str(&format!(
            "s3://bucket/prefix/object-{index:03}.bin\n2026-08-19T10:30:00Z {index} application/octet-stream etag STANDARD\n"
        ));
    }
    let output = CommandOutput {
        exit_code: Some(0),
        stdout_tail: stdout,
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    };

    let result = parse_obs_list_output(profile, Some(&prefix), &output).unwrap();
    assert_eq!(result.entries.len(), 131);
    assert_eq!(
        result
            .entries
            .iter()
            .map(|entry| entry.bytes.unwrap())
            .sum::<u64>(),
        expected_bytes
    );
}

#[test]
fn obsutil_progress_parser_accepts_batch_counter_template() {
    let progress =
        parse_obsutil_progress("[=====>] 12.34% 3.00/s 1.50MB/s 123/1,000 10MB/100MB 1m2s")
            .unwrap();

    assert_eq!(progress.completed_items, Some(123));
    assert_eq!(progress.total_items, Some(1_000));
    assert_eq!(progress.transferred_bytes, Some(10 * 1024 * 1024));
    assert_eq!(progress.total_bytes, Some(100 * 1024 * 1024));
    assert_eq!(progress.percent_basis_points, Some(1_234));
    assert!(parse_obsutil_progress("Succeed count: 3").is_none());
}

#[test]
fn obsutil_progress_parser_preserves_exact_completed_count_with_compact_total() {
    let progress =
        parse_obsutil_progress("[>-------------------] 0.23% 5/2.20K 12.00MB/2.41GB 10s").unwrap();

    assert_eq!(progress.completed_items, Some(5));
    assert_eq!(progress.total_items, None);
    assert_eq!(progress.transferred_bytes, Some(12 * 1024 * 1024));
    assert_eq!(
        progress.total_bytes,
        Some((2.41_f64 * 1024_f64.powi(3)).round() as u64)
    );
    assert_eq!(progress.percent_basis_points, Some(23));
}

#[test]
fn concurrency_cpu_vectors_and_overrides_are_deterministic() {
    let expected = [
        (1, [2, 2, 1, 1, 1]),
        (4, [2, 8, 4, 2, 4]),
        (8, [2, 16, 8, 4, 8]),
        (20, [5, 32, 20, 10, 20]),
    ];
    for (cpu_threads, values) in expected {
        let policy = ConcurrencyPolicy::new(cpu_threads, ConcurrencyLimits::default());
        let resolved = policy.recommended();
        assert_eq!(
            [
                resolved.task_slots,
                resolved.filesystem_copy_workers,
                resolved.filesystem_stats_workers,
                resolved.hash_workers,
                resolved.aws_s3_max_concurrent_requests,
            ],
            values
        );
    }

    let policy = ConcurrencyPolicy::new(20, ConcurrencyLimits::default());
    let snapshot = policy
        .snapshot(ConcurrencyOverrides {
            filesystem_workers: Some(3),
            aws_s3_max_concurrent_requests: Some(4),
        })
        .unwrap();
    assert_eq!(snapshot.mode, "bounded_override");
    assert_eq!(snapshot.resolved.filesystem_copy_workers, 3);
    assert_eq!(snapshot.resolved.filesystem_stats_workers, 3);
    assert_eq!(snapshot.resolved.aws_s3_max_concurrent_requests, 4);
    assert!(policy
        .snapshot(ConcurrencyOverrides {
            filesystem_workers: Some(33),
            ..ConcurrencyOverrides::default()
        })
        .is_err());
    assert!(policy
        .snapshot(ConcurrencyOverrides {
            aws_s3_max_concurrent_requests: Some(33),
            ..ConcurrencyOverrides::default()
        })
        .is_err());

    let clamped = ConcurrencyPolicy::new(
        20,
        ConcurrencyLimits {
            task_slots: 0,
            filesystem_workers: usize::MAX,
            hash_workers: usize::MAX,
            aws_s3_max_concurrent_requests: 0,
        },
    );
    assert_eq!(clamped.recommended().task_slots, 1);
    assert_eq!(clamped.recommended().filesystem_copy_workers, 40);
    assert_eq!(clamped.recommended().aws_s3_max_concurrent_requests, 1);
}

#[derive(Default)]
struct RecordingSleeper(std::sync::Mutex<Vec<Duration>>);

impl Sleeper for RecordingSleeper {
    fn sleep(&self, duration: Duration) {
        self.0.lock().unwrap().push(duration);
    }
}

#[test]
fn retries_timeouts_and_failed_count_progress_are_bounded() {
    let policy = RetryPolicy::new(2, Duration::from_millis(10), Duration::from_millis(15)).unwrap();
    let sleeper = RecordingSleeper::default();
    let mut attempts = 0;
    let value = retry(
        &policy,
        &sleeper,
        |_| {
            attempts += 1;
            if attempts < 3 {
                Err("retry")
            } else {
                Ok(7)
            }
        },
        |_, _| true,
    )
    .unwrap();
    assert_eq!(value, 7);
    assert_eq!(attempts, 3);
    assert_eq!(
        *sleeper.0.lock().unwrap(),
        vec![Duration::from_millis(10), Duration::from_millis(15)]
    );
    assert_eq!(parse_failed_count("Failed count: 1,234"), Some(1234));
    assert_eq!(parse_succeeded_count("Succeed count: 1,234"), Some(1234));
    assert_eq!(parse_skipped_count("Skip count: 1,200"), Some(1200));
    assert!(failed_count_improved(None, 4));
    assert!(failed_count_improved(Some(4), 3));
    assert!(!failed_count_improved(Some(4), 4));

    let timed_out = CommandOutput {
        exit_code: None,
        stdout_tail: String::new(),
        stderr_tail: String::new(),
        timed_out: true,
        cancelled: false,
    };
    assert_eq!(
        timed_out.ensure_success().unwrap_err().code(),
        ErrorCode::FtTimeout
    );
    assert!(serde_json::from_value::<RetryPolicy>(json!({
        "max_retries": 6,
        "initial_delay_ms": 1,
        "maximum_delay_ms": 1
    }))
    .is_err());
}

#[test]
fn command_executor_and_managed_environment_are_secret_safe() {
    let plan = managed_obs_plan(
        PathBuf::from("obsutil"),
        vec!["sync".into(), "s3://bucket/a/".into()],
        "https://obs.example.test",
        "access-value",
        "secret-value",
        Some("token-value"),
        Duration::from_secs(10),
    );
    assert!(!plan
        .args
        .iter()
        .any(|argument| argument.contains("secret-value")));
    assert!(!plan.forward_live_output);
    let executor = InMemoryCommandExecutor::default();
    executor.push_output(CommandOutput {
        exit_code: Some(0),
        stdout_tail: "access-value secret-value token-value".into(),
        stderr_tail: "secret-value".into(),
        timed_out: false,
        cancelled: false,
    });
    let output = executor.execute(&plan, &NeverCancelled).unwrap();
    assert_eq!(output.stdout_tail, "<redacted> <redacted> <redacted>");
    assert_eq!(output.stderr_tail, "<redacted>");
    assert_eq!(executor.plans(), vec![plan]);

    let cancelled = CancellationFlag::default();
    cancelled.cancel();
    let empty_executor = InMemoryCommandExecutor::default();
    assert_eq!(
        empty_executor
            .execute(
                &CommandPlan::new("obsutil", Duration::from_secs(1)),
                &cancelled
            )
            .unwrap_err()
            .code(),
        ErrorCode::FtCancelled
    );
}

#[test]
fn managed_aws_environment_cannot_inherit_host_region_or_ca_overrides() {
    let plan = filetools_core::managed_aws_plan(
        PathBuf::from("aws.exe"),
        vec!["s3api".into(), "head-bucket".into()],
        "access-value",
        "secret-value",
        None,
        Duration::from_secs(10),
    );
    for name in [
        "AWS_DEFAULT_REGION",
        "AWS_REGION",
        "AWS_CA_BUNDLE",
        "AWS_DATA_PATH",
        "AWS_PROFILE",
    ] {
        assert!(
            plan.environment_remove.iter().any(|value| value == name),
            "host override {name} must be removed"
        );
    }
    assert_eq!(
        plan.environment.get("AWS_ACCESS_KEY_ID"),
        Some(&"access-value".to_string())
    );
    assert_eq!(
        plan.environment.get("AWS_SECRET_ACCESS_KEY"),
        Some(&"secret-value".to_string())
    );
    assert_eq!(
        plan.environment.get("AWS_CLI_OUTPUT_ENCODING"),
        Some(&"UTF-8".to_string())
    );
    assert!(!format!("{plan:?}").contains("secret-value"));
}

#[test]
fn native_aws_transfer_plans_use_high_level_argv_and_one_request_concurrency() {
    let planner = AwsS3CommandPlanner::new(
        "aws.exe",
        Duration::from_secs(30),
        AwsS3Context {
            endpoint: "http://obs.example.com".into(),
            region: "us-east-1".into(),
            addressing_style: Default::default(),
            tls: AwsTlsConfig::default(),
            profile: Some("obs".into()),
        },
    )
    .unwrap()
    .with_max_concurrent_requests(17)
    .unwrap();
    let source = ObsLocation::parse("s3://sample-bucket/来源 目录/").unwrap();
    let destination = ObsLocation::parse("s3://sample-bucket/目标 目录/").unwrap();
    let local = PathBuf::from(r"D:\同步 目录");

    let plans = [
        planner
            .sync_local_to_obs(local.clone(), &destination)
            .unwrap(),
        planner.sync_obs_to_local(&source, local).unwrap(),
        planner
            .recursive_copy_obs_to_obs(&source, &destination)
            .unwrap(),
        planner.sync_obs_to_obs(&source, &destination).unwrap(),
        planner
            .recursive_move_obs_to_obs(&source, &destination)
            .unwrap(),
    ];

    assert_eq!(
        plans[0].args,
        [
            "--endpoint-url",
            "http://obs.example.com",
            "--region",
            "us-east-1",
            "--no-cli-pager",
            "--color",
            "off",
            "--profile",
            "obs",
            "s3",
            "sync",
            r"D:\同步 目录",
            "s3://sample-bucket/目标 目录",
            "--no-follow-symlinks",
        ]
        .map(str::to_string)
    );
    assert!(plans[1].args.windows(3).any(|arguments| {
        arguments
            == [
                "sync".to_string(),
                "s3://sample-bucket/来源 目录".to_string(),
                r"D:\同步 目录".to_string(),
            ]
    }));
    assert!(plans[2].args.ends_with(&[
        "s3".into(),
        "cp".into(),
        "s3://sample-bucket/来源 目录".into(),
        "s3://sample-bucket/目标 目录".into(),
        "--recursive".into(),
        "--copy-props".into(),
        "none".into(),
    ]));
    assert!(plans[3].args.ends_with(&[
        "s3".into(),
        "sync".into(),
        "s3://sample-bucket/来源 目录".into(),
        "s3://sample-bucket/目标 目录".into(),
        "--copy-props".into(),
        "none".into(),
    ]));
    assert!(plans[4].args.ends_with(&[
        "s3".into(),
        "mv".into(),
        "s3://sample-bucket/来源 目录".into(),
        "s3://sample-bucket/目标 目录".into(),
        "--recursive".into(),
        "--validate-same-s3-paths".into(),
        "--copy-props".into(),
        "none".into(),
    ]));
    assert!(!plans[0].args.contains(&"--copy-props".into()));
    assert!(!plans[0].args.contains(&"--checksum-algorithm".into()));
    assert_eq!(
        plans[0]
            .environment
            .get("AWS_REQUEST_CHECKSUM_CALCULATION")
            .map(String::as_str),
        Some("when_required")
    );
    assert!(!plans[1].args.contains(&"--copy-props".into()));
    for plan in &plans[2..] {
        assert!(!plan.args.contains(&"--checksum-algorithm".into()));
        assert!(plan
            .args
            .windows(2)
            .any(|arguments| { arguments == ["--copy-props".to_string(), "none".to_string()] }));
    }
    assert!(plans
        .iter()
        .all(|plan| plan.aws_s3_max_concurrent_requests == Some(17)));
    assert!(plans
        .iter()
        .flat_map(|plan| &plan.args)
        .all(|argument| !argument.contains(['\'', '"'])));
}

#[test]
fn obs_command_planner_preserves_sync_semantics_and_typed_options() {
    let root = tempdir().unwrap();
    std::fs::write(root.path().join("source.txt"), b"data").unwrap();
    let local_root = filetools_core::LocalRoot::new(root.path()).unwrap();
    let source = StorageLocation::local(
        local_root
            .resolve_existing(root.path().join("source.txt"))
            .unwrap(),
    );
    let profile = Uuid::new_v4();
    let destination = obs("s3://bucket/prefix/", "s3://bucket/", profile);
    let mut request = TaskRequest::new(OperationKind::Sync);
    request.source = Some(source);
    request.destination = Some(destination);
    request.recursive = true;
    request.dry_run = true;
    request.options.insert("task_jobs".into(), json!(4));
    request.options.insert("part_concurrency".into(), json!(2));
    let config = root.path().join("obs.cfg");
    std::fs::write(&config, "endpoint=https://obs.example.test\n").unwrap();
    let planner = ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
        .unwrap()
        .with_external_profile(
            &config,
            vec!["-j=99".into(), "-vmd5".into(), "-acl=private".into()],
        )
        .unwrap();
    let plan = planner.plan(&request).unwrap();
    assert_eq!(plan.args[0], "sync");
    #[cfg(windows)]
    assert!(!plan.args[1].starts_with(r"\\?\"));
    assert!(plan.args.contains(&"-vlength".into()));
    assert!(plan.args.contains(&"-vmd5".into()));
    assert!(plan.args.contains(&"-j=4".into()));
    assert!(plan.args.contains(&"-p=2".into()));
    assert!(plan.args.contains(&"-dryRun".into()));
    assert!(!plan.args.contains(&"-r".into()));
    assert!(plan.args.contains(&"-acl=private".into()));
    assert!(!plan.args.contains(&"-j=99".into()));
    assert_eq!(
        plan.args
            .iter()
            .filter(|value| value.as_str() == "-vmd5")
            .count(),
        1
    );

    let profile = Uuid::new_v4();
    let mut obs_to_obs = TaskRequest::new(OperationKind::Sync);
    obs_to_obs.source = Some(obs("s3://bucket/a/", "s3://bucket/", profile));
    obs_to_obs.destination = Some(obs("s3://bucket/b/", "s3://bucket/", profile));
    obs_to_obs.recursive = true;
    let obs_to_obs_plan = ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
        .unwrap()
        .plan(&obs_to_obs)
        .unwrap();
    assert_eq!(
        &obs_to_obs_plan.args[..3],
        ["sync", "s3://bucket/a/", "s3://bucket/b/"]
    );
    assert!(!obs_to_obs_plan.args.contains(&"-r".into()));
    obs_to_obs.options.insert("verify_md5".into(), json!(true));
    assert_eq!(
        ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
            .unwrap()
            .plan(&obs_to_obs)
            .unwrap_err()
            .code(),
        ErrorCode::FtObsVerifyUnsupported
    );
}

#[test]
fn obs_command_planner_rejects_shell_quotes_in_profile_defaults() {
    for argument in [r#"-o="D:\reports dir""#, "-acl='private'"] {
        let error = ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
            .unwrap()
            .with_profile_defaults(vec![argument.into()])
            .expect_err("shell quotes must be rejected");
        assert_eq!(error.code(), filetools_core::ErrorCode::FtBadRequest);
    }

    assert!(ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
        .unwrap()
        .with_profile_defaults(vec!["-o=D:\\reports dir".into()])
        .is_ok());
}

#[test]
fn obs_command_planner_reserves_checkpoint_and_recovery_flags_for_the_adapter() {
    let profile = Uuid::new_v4();
    let mut request = TaskRequest::new(OperationKind::Copy);
    request.source = Some(obs("s3://bucket/source/", "s3://bucket/", profile));
    request.destination = Some(obs("s3://bucket/target/", "s3://bucket/", profile));
    request.recursive = true;

    let plan = ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
        .unwrap()
        .with_profile_defaults(vec![
            "-cpd=D:\\forged-checkpoints".into(),
            "-recover=forged-id".into(),
            "-acl=private".into(),
        ])
        .unwrap()
        .plan(&request)
        .unwrap();

    assert!(!plan
        .args
        .iter()
        .any(|argument| { argument.starts_with("-cpd=") || argument.starts_with("-recover=") }));
    assert!(plan.args.contains(&"-acl=private".into()));
}

#[test]
fn obs_command_planner_applies_resolved_concurrency_without_mutating_request() {
    let root = tempdir().unwrap();
    std::fs::write(root.path().join("source.txt"), b"data").unwrap();
    let local_root = filetools_core::LocalRoot::new(root.path()).unwrap();
    let profile = Uuid::new_v4();
    let mut request = TaskRequest::new(OperationKind::Sync);
    request.source = Some(StorageLocation::local(
        local_root
            .resolve_existing(root.path().join("source.txt"))
            .unwrap(),
    ));
    request.destination = Some(obs("s3://bucket/prefix/", "s3://bucket/", profile));
    request.dry_run = true;
    request.options.insert("task_jobs".into(), json!(15));
    request.options.insert("part_concurrency".into(), json!(14));

    let plan = ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
        .unwrap()
        .plan_with_concurrency(&request, 3, 2)
        .unwrap();

    assert!(plan.args.contains(&"-j=3".into()));
    assert!(plan.args.contains(&"-p=2".into()));
    assert!(!plan.args.contains(&"-j=15".into()));
    assert!(!plan.args.contains(&"-p=14".into()));
    assert_eq!(request.options.get("task_jobs"), Some(&json!(15)));
    assert_eq!(request.options.get("part_concurrency"), Some(&json!(14)));

    let mut copy = TaskRequest::new(OperationKind::Copy);
    copy.source = Some(obs("s3://bucket/source/", "s3://bucket/", profile));
    copy.destination = Some(obs("s3://bucket/target/", "s3://bucket/", profile));
    copy.recursive = true;
    let copy_plan = ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
        .unwrap()
        .plan_with_concurrency(&copy, 3, 2)
        .unwrap();
    assert!(copy_plan.args.contains(&"-j=3".into()));
    assert!(copy_plan.args.contains(&"-p=2".into()));
    assert!(copy_plan.args.contains(&"-flat".into()));

    let mut move_request = TaskRequest::new(OperationKind::Move);
    move_request.source = Some(obs("s3://bucket/source/", "s3://bucket/", profile));
    move_request.destination = Some(obs("s3://bucket/target/", "s3://bucket/", profile));
    move_request.recursive = true;
    let move_plan = ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
        .unwrap()
        .plan_with_concurrency(&move_request, 3, 2)
        .unwrap();
    assert!(move_plan.args.contains(&"-j=3".into()));
    assert!(move_plan.args.contains(&"-p=2".into()));
    assert!(move_plan.args.contains(&"-flat".into()));

    let mut delete = TaskRequest::new(OperationKind::Delete);
    delete.source = Some(obs("s3://bucket/source/", "s3://bucket/", profile));
    delete.recursive = true;
    let delete_plan = ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
        .unwrap()
        .plan_with_concurrency(&delete, 3, 2)
        .unwrap();
    assert!(delete_plan.args.contains(&"-j=3".into()));
    assert!(!delete_plan
        .args
        .iter()
        .any(|argument| argument.starts_with("-p=")));
}

#[test]
fn obs_write_commands_are_non_interactive_and_prompts_are_detected() {
    let root = tempdir().unwrap();
    std::fs::write(root.path().join("source.txt"), b"data").unwrap();
    let local_root = filetools_core::LocalRoot::new(root.path()).unwrap();
    let profile = Uuid::new_v4();

    let mut copy = TaskRequest::new(OperationKind::Copy);
    copy.source = Some(StorageLocation::local(
        local_root
            .resolve_existing(root.path().join("source.txt"))
            .unwrap(),
    ));
    copy.destination = Some(obs("s3://bucket/source.txt", "s3://bucket/", profile));
    let copy_plan = ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
        .unwrap()
        .with_profile_defaults(vec!["-f".into()])
        .unwrap()
        .plan(&copy)
        .unwrap();
    assert_eq!(
        copy_plan
            .args
            .iter()
            .filter(|argument| argument.as_str() == "-f")
            .count(),
        1
    );

    let mut list = TaskRequest::new(OperationKind::List);
    list.source = Some(obs("s3://bucket/", "s3://bucket/", profile));
    let list_plan = ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
        .unwrap()
        .with_profile_defaults(vec!["-s".into(), "-format=default".into()])
        .unwrap()
        .plan(&list)
        .unwrap();
    assert!(!list_plan.args.contains(&"-f".into()));
    assert!(!list_plan.args.contains(&"-s".into()));
    assert!(!list_plan.args.contains(&"-format=default".into()));
    assert!(list_plan
        .output_capture_bytes
        .is_some_and(|bytes| bytes >= 1024 * 1024));

    let prompt = CommandOutput {
        exit_code: Some(0),
        stdout_tail: "Please input (y/n) to confirm:\nan error occurred when input, errMsg: EOF"
            .into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    };
    assert!(obsutil_confirmation_prompt_detected(&prompt));
    assert!(obsutil_no_task_detected(&CommandOutput {
        exit_code: Some(0),
        stdout_tail: "Warn: No task to run".into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    }));
    assert!(!obsutil_confirmation_prompt_detected(&CommandOutput {
        exit_code: Some(0),
        stdout_tail: "Folder list:\nObject list:".into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    }));
}

#[test]
fn obs_planner_applies_owned_flags_by_operation_and_dry_run() {
    let root = tempdir().unwrap();
    let source_path = root.path().join("source.txt");
    std::fs::write(&source_path, b"data").unwrap();
    let local_root = filetools_core::LocalRoot::new(root.path()).unwrap();
    let local_source = StorageLocation::local(local_root.resolve_existing(&source_path).unwrap());
    let profile = Uuid::new_v4();
    let source_object = obs("s3://bucket/source.txt", "s3://bucket/", profile);
    let target_object = obs("s3://bucket/target.txt", "s3://bucket/", profile);
    let planner = ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
        .unwrap()
        .with_profile_defaults(vec!["-f".into(), "-dryRun".into()])
        .unwrap();

    for operation in [
        OperationKind::Copy,
        OperationKind::Move,
        OperationKind::Rename,
        OperationKind::Delete,
    ] {
        let mut request = TaskRequest::new(operation);
        match operation {
            OperationKind::Copy => {
                request.source = Some(local_source.clone());
                request.destination = Some(target_object.clone());
            }
            OperationKind::Move | OperationKind::Rename => {
                request.source = Some(source_object.clone());
                request.destination = Some(target_object.clone());
            }
            OperationKind::Delete => request.source = Some(source_object.clone()),
            _ => unreachable!(),
        }
        let args = planner.plan(&request).unwrap().args;
        assert_eq!(
            args.iter()
                .filter(|argument| argument.as_str() == "-f")
                .count(),
            1,
            "{operation:?} must own the non-interactive flag"
        );
        assert!(!args.contains(&"-dryRun".into()));

        request.dry_run = true;
        let args = planner.plan(&request).unwrap().args;
        assert!(!args.contains(&"-f".into()));
        assert_eq!(
            args.iter()
                .filter(|argument| argument.as_str() == "-dryRun")
                .count(),
            1,
            "{operation:?} dry-run must own the dry-run flag"
        );
    }

    let mut sync = TaskRequest::new(OperationKind::Sync);
    sync.source = Some(local_source);
    sync.destination = Some(target_object.clone());
    let sync_args = planner.plan(&sync).unwrap().args;
    assert!(!sync_args.contains(&"-f".into()));
    assert!(!sync_args.contains(&"-dryRun".into()));
    sync.dry_run = true;
    let sync_dry_run_args = planner.plan(&sync).unwrap().args;
    assert!(!sync_dry_run_args.contains(&"-f".into()));
    assert_eq!(
        sync_dry_run_args
            .iter()
            .filter(|argument| argument.as_str() == "-dryRun")
            .count(),
        1
    );

    for operation in [
        OperationKind::List,
        OperationKind::Statistics,
        OperationKind::Cleanup,
    ] {
        let mut request = TaskRequest::new(operation);
        request.source = Some(if operation == OperationKind::Cleanup {
            obs("s3://bucket/prefix/", "s3://bucket/", profile)
        } else {
            target_object.clone()
        });
        let args = planner.plan(&request).unwrap().args;
        assert!(!args.contains(&"-f".into()));
        assert!(!args.contains(&"-dryRun".into()));
        if operation == OperationKind::Statistics {
            assert_eq!(args[0], "stat");
            assert!(args.contains(&"-bf=raw".into()));
            assert!(!args.iter().any(|argument| argument.starts_with("-limit=")));
        }
    }

    let mut aggregate = TaskRequest::new(OperationKind::Statistics);
    aggregate.source = Some(obs("s3://bucket/prefix/", "s3://bucket/", profile));
    aggregate.recursive = true;
    aggregate
        .options
        .insert("aggregate_size".into(), json!(true));
    let aggregate_args = planner.plan(&aggregate).unwrap().args;
    assert_eq!(aggregate_args[0], "ls");
    assert!(aggregate_args.contains(&"-du".into()));
    assert!(aggregate_args.contains(&"-bf=raw".into()));
    assert!(aggregate_args.contains(&"-limit=0".into()));
}

#[test]
fn obs_output_interpreter_rejects_pseudo_success_without_breaking_empty_reads() {
    let copy = TaskRequest::new(OperationKind::Copy);
    let mixed_eof = CommandOutput {
        exit_code: Some(0),
        stdout_tail: "Please input (y/n) to confirm:\nan error occurred when input, errMsg: EOF\nWarn: No task to run".into(),
        stderr_tail: "stderr diagnostic".into(),
        timed_out: false,
        cancelled: false,
    };
    let message = ensure_obsutil_task_success(&copy, &mixed_eof)
        .unwrap_err()
        .to_string();
    assert!(message.contains("with code 0"));
    assert!(message.contains("stderr diagnostic"));
    assert!(message.contains("EOF"));
    assert!(message.contains("No task to run"));
    let summary = obsutil_output_summary(&mixed_eof).unwrap();
    assert!(summary.starts_with("stderr diagnostic |"));

    let zero_bytes = CommandOutput {
        exit_code: Some(0),
        stdout_tail: "Succeed bytes: 0B".into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    };
    let message = ensure_obsutil_task_success(&copy, &zero_bytes)
        .unwrap_err()
        .to_string();
    assert!(message.contains("with code 0"));
    assert!(message.contains("zero successful objects"));

    let zero_byte_file = CommandOutput {
        stdout_tail: "Succeed count: 1\nSucceed bytes: 0B".into(),
        ..zero_bytes.clone()
    };
    assert_eq!(
        ensure_obsutil_task_success(&copy, &zero_byte_file).unwrap(),
        Some(1)
    );

    let mut dry_run = copy.clone();
    dry_run.dry_run = true;
    assert_eq!(
        ensure_obsutil_task_success(&dry_run, &zero_bytes).unwrap(),
        None
    );

    let list = TaskRequest::new(OperationKind::List);
    let empty_list = CommandOutput {
        exit_code: Some(0),
        stdout_tail: "Folder list:\nObject list:".into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    };
    assert_eq!(
        ensure_obsutil_task_success(&list, &empty_list).unwrap(),
        None
    );
}

#[test]
fn obs_browser_plans_current_level_pages_and_projects_typed_entries() {
    let profile = Uuid::new_v4();
    let mut request = TaskRequest::new(OperationKind::List);
    request.source = Some(obs("s3://bucket/prefix/", "s3://bucket/", profile));
    request.options.insert("current_level".into(), json!(true));
    request.options.insert("limit".into(), json!(500));
    request.options.insert("marker".into(), json!("page-1"));
    let plan = ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
        .unwrap()
        .with_profile_defaults(vec!["-d".into(), "-limit=1".into()])
        .unwrap()
        .plan(&request)
        .unwrap();
    assert_eq!(
        plan.args
            .iter()
            .filter(|value| value.as_str() == "-d")
            .count(),
        1
    );
    assert!(plan.args.contains(&"-limit=500".into()));
    assert!(!plan.args.contains(&"-limit=1".into()));
    assert!(plan.args.contains(&"-marker=page-1".into()));

    let output = CommandOutput {
        exit_code: Some(0),
        stdout_tail: "Folder list:\ns3://bucket/prefix/logs/\ns3://bucket/prefix/01 文件夹/\nObject list:\n2048 s3://bucket/prefix/report.csv\n4096 s3://bucket/prefix/季度 报告 2026.csv\ns3://bucket/prefix/path-first.bin 8192\ns3://bucket/prefix/带 空格.raw, 2026-08-18T10:30:00Z, 1.5KB, STANDARD\n0 s3://bucket/prefix/.DS_Store\nNext marker: page-2"
            .into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    };
    let result = parse_obs_list_output(
        profile,
        Some(&ObsLocation::parse("s3://bucket/prefix/").unwrap()),
        &output,
    )
    .unwrap();
    assert_eq!(result.location.as_deref(), Some("s3://bucket/prefix/"));
    assert_eq!(result.next_marker.as_deref(), Some("page-2"));
    let logs = result
        .entries
        .iter()
        .find(|entry| entry.location == "s3://bucket/prefix/logs/")
        .unwrap();
    assert_eq!(logs.kind, ObsEntryKind::Directory);
    assert_eq!(logs.name, "logs");
    let spaced_directory = result
        .entries
        .iter()
        .find(|entry| entry.location == "s3://bucket/prefix/01 文件夹/")
        .unwrap();
    assert_eq!(spaced_directory.kind, ObsEntryKind::Directory);
    assert_eq!(spaced_directory.name, "01 文件夹");
    let cleanup_candidate = result
        .entries
        .iter()
        .find(|entry| entry.location == "s3://bucket/prefix/.DS_Store")
        .unwrap();
    assert!(cleanup_candidate.cleanup_candidate);
    let report = result
        .entries
        .iter()
        .find(|entry| entry.location == "s3://bucket/prefix/report.csv")
        .unwrap();
    assert_eq!(report.bytes, Some(2048));
    let spaced_object = result
        .entries
        .iter()
        .find(|entry| entry.location == "s3://bucket/prefix/季度 报告 2026.csv")
        .unwrap();
    assert_eq!(spaced_object.kind, ObsEntryKind::Object);
    assert_eq!(spaced_object.name, "季度 报告 2026.csv");
    assert_eq!(spaced_object.bytes, Some(4096));
    let path_first = result
        .entries
        .iter()
        .find(|entry| entry.location == "s3://bucket/prefix/path-first.bin")
        .unwrap();
    assert_eq!(path_first.bytes, Some(8192));
    let path_first_spaced = result
        .entries
        .iter()
        .find(|entry| entry.location == "s3://bucket/prefix/带 空格.raw")
        .unwrap();
    assert_eq!(path_first_spaced.bytes, Some(1536));

    let root = ObsCommandPlanner::new("obsutil", Duration::from_secs(10))
        .unwrap()
        .with_profile_defaults(vec!["-s".into(), "-format=default".into()])
        .unwrap()
        .plan_root_list(100, Some("bucket-page"))
        .unwrap();
    assert_eq!(root.args[0], "ls");
    assert!(root.args.contains(&"-limit=100".into()));
    assert!(root.args.contains(&"-marker=bucket-page".into()));
    assert!(!root.args.contains(&"-s".into()));
    assert!(!root.args.contains(&"-format=default".into()));
    assert!(root
        .output_capture_bytes
        .is_some_and(|bytes| bytes >= 1024 * 1024));
}

#[test]
fn obs_cleanup_scan_is_recursive_read_only_and_delete_is_exact_only() {
    let profile = Uuid::new_v4();
    let planner = ObsCommandPlanner::new("obsutil", Duration::from_secs(10)).unwrap();

    let mut cleanup = TaskRequest::new(OperationKind::Cleanup);
    cleanup.source = Some(obs("s3://bucket/prefix/", "s3://bucket/prefix/", profile));
    cleanup.dry_run = true;
    cleanup.options.insert("limit".into(), json!(250));
    cleanup
        .options
        .insert("marker".into(), json!("cleanup-page"));
    let cleanup_plan = planner.plan(&cleanup).unwrap();
    assert_eq!(cleanup_plan.args[0], "ls");
    assert_eq!(cleanup_plan.args[1], "s3://bucket/prefix/");
    assert!(!cleanup_plan.args.contains(&"-r".into()));
    assert!(cleanup_plan.args.contains(&"-limit=250".into()));
    assert!(cleanup_plan.args.contains(&"-marker=cleanup-page".into()));
    assert!(!cleanup_plan.args.contains(&"-f".into()));
    assert!(!cleanup_plan.args.contains(&"-dryRun".into()));

    let mut delete = TaskRequest::new(OperationKind::Delete);
    delete.source = Some(obs(
        "s3://bucket/prefix/.DS_Store",
        "s3://bucket/prefix/",
        profile,
    ));
    let delete_plan = planner.plan(&delete).unwrap();
    assert_eq!(delete_plan.args[0], "rm");
    assert_eq!(delete_plan.args[1], "s3://bucket/prefix/.DS_Store");
    assert!(delete_plan.args.contains(&"-f".into()));
    assert!(!delete_plan.args.contains(&"-r".into()));

    delete.source = Some(obs(
        "s3://bucket/prefix/$RECYCLE.BIN/",
        "s3://bucket/prefix/",
        profile,
    ));
    delete.recursive = true;
    let prefix_delete_plan = planner.plan(&delete).unwrap();
    assert_eq!(
        &prefix_delete_plan.args[..2],
        ["rm", "s3://bucket/prefix/$RECYCLE.BIN/"]
    );
    assert!(prefix_delete_plan.args.contains(&"-r".into()));
    assert!(prefix_delete_plan.args.contains(&"-f".into()));

    delete.recursive = false;
    delete.source = Some(obs("s3://bucket/prefix/", "s3://bucket/prefix/", profile));
    assert_eq!(
        planner.plan(&delete).unwrap_err().code(),
        ErrorCode::FtObsBoundaryConflict
    );

    delete.source = Some(obs(
        "s3://bucket/prefix/.DS_Store",
        "s3://bucket/prefix/",
        profile,
    ));
    delete.recursive = true;
    assert_eq!(
        planner.plan(&delete).unwrap_err().code(),
        ErrorCode::FtObsBoundaryConflict
    );
}

#[test]
fn obs_transfer_reports_project_success_skip_and_failure_rows() {
    let success = parse_obs_transfer_report(
        "cp_succeed_report_20260817.txt",
        "2026-08-17T01:02:03.004ZZ 10.50MB, d7c05297450dc74ac13f4227195bcc3a, C:\\Data\\alpha.bin --> s3://bucket/archive/alpha.bin, cost [31024], status [200], success message [upload succeed], request id [request]\n2026-08-17T01:03:04.005ZZ 0B, n/a, C:\\Data\\empty.txt --> s3://bucket/archive/empty.txt, n/a, n/a, success message [skip since the source is not changed], n/a",
    );
    assert_eq!(success.len(), 2);
    assert_eq!(success[0].status, ObsTransferRecordStatus::Succeeded);
    assert_eq!(success[0].name, "alpha.bin");
    assert_eq!(success[0].bytes, Some(11_010_048));
    assert_eq!(success[1].status, ObsTransferRecordStatus::Skipped);
    assert_eq!(success[1].bytes, Some(0));

    let failed = parse_obs_transfer_report(
        "sync_failed_report_20260817.txt",
        "2026-08-17T02:03:04.005ZZ 28.25MB, C:\\Data\\beta.bin --> s3://bucket/archive/beta.bin, cost [1000], status [408], error code [RequestTimeout], error message [request timed out], request id [request]",
    );
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].status, ObsTransferRecordStatus::Failed);
    assert_eq!(failed[0].message.as_deref(), Some("request timed out"));
    assert_eq!(failed[0].source, "C:\\Data\\beta.bin");
    assert_eq!(failed[0].destination, "s3://bucket/archive/beta.bin");

    let header = parse_obs_transfer_report(
        "cp_succeed_report_20260817.txt",
        "2026-08-17T01:02:03.004ZZ Size, Source --> Destination, status [200]",
    );
    assert!(header.is_empty());
}

#[test]
fn obs_delete_reports_project_objects_markers_and_provider_details() {
    let succeeded = parse_obs_transfer_report(
        "rm_succeed_report_20260827.txt",
        "2026-08-27T00:11:19.000ZZ Start at 2026-08-27 00:11:19 +0000 UTC\n2026-08-27T00:11:19.001ZZ [bucket name, object key, version id, cost(ms), status code, request id]\n2026-08-27T00:11:19.002ZZ Bucket [sample-bucket], key [测试 目录/中文 文件.txt], n/a, cost [12], status [200], request id [request]\n2026-08-27T00:11:19.003ZZ Bucket [sample-bucket], key [测试 目录/], n/a, cost [13], status [204], request id [request]\n2026-08-27T00:11:19.004ZZ Succeed count: 2/2\n2026-08-27T00:11:19.005ZZ End at 2026-08-27 00:11:19 +0000 UTC, cost [15]",
    );
    assert_eq!(succeeded.len(), 2);
    assert_eq!(
        succeeded[0].source,
        "s3://sample-bucket/测试 目录/中文 文件.txt"
    );
    assert_eq!(succeeded[0].destination, "");
    assert_eq!(succeeded[0].name, "中文 文件.txt");
    assert_eq!(succeeded[0].bytes, None);
    assert_eq!(succeeded[0].status, ObsTransferRecordStatus::Succeeded);
    assert_eq!(succeeded[0].message, None);
    assert_eq!(succeeded[1].source, "s3://sample-bucket/测试 目录/");
    assert_eq!(succeeded[1].name, "测试 目录");

    let failed = parse_obs_transfer_report(
        "rm_failed_report_20260827.txt",
        "2026-08-27T00:11:19.100ZZ Bucket [sample-bucket], key [test2/坏 文件.txt], n/a, cost [12], status [400], error code [MalformedXML], error message [The XML you provided was not well-formed], request id [sensitive-request]",
    );
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].status, ObsTransferRecordStatus::Failed);
    assert_eq!(
        failed[0].message.as_deref(),
        Some("MalformedXML: The XML you provided was not well-formed; status 400")
    );
    assert!(!failed[0]
        .message
        .as_deref()
        .unwrap()
        .contains("sensitive-request"));

    let warning = parse_obs_transfer_report(
        "rm_warning_report_20260827.txt",
        "2026-08-27T00:11:19.200ZZ Bucket [sample-bucket], key [test2/empty.txt], n/a, cost [12], status [n/a], error code [n/a], error message [n/a], request id [request]",
    );
    assert_eq!(warning.len(), 1);
    assert_eq!(warning[0].status, ObsTransferRecordStatus::Warning);
    assert_eq!(warning[0].message, None);
}

#[test]
fn obs_cleanup_candidates_include_exact_objects_and_windows_prefixes() {
    let profile = Uuid::new_v4();
    let prefix = ObsLocation::parse("s3://bucket/prefix/").unwrap();
    let output = CommandOutput {
        exit_code: Some(0),
        stdout_tail: "Folder list:\ns3://bucket/prefix/.DS_Store/\ns3://bucket/prefix/._folder/\ns3://bucket/prefix/$RECYCLE.BIN/\ns3://bucket/prefix/system volume INFORMATION/\nObject list:\n0 s3://bucket/prefix/.DS_Store\n0 s3://bucket/prefix/Thumbs.db\n0 s3://bucket/prefix/desktop.ini\n1 s3://bucket/prefix/~$draft.docx\n1 s3://bucket/prefix/._metadata\n1 s3://bucket/prefix/._Budget 2026.xlsx\n1 s3://bucket/prefix/report._metadata\n1 s3://bucket/prefix/cache.tmp\n1 s3://bucket/prefix/upload.part\n1 s3://bucket/prefix/swap.filetools.tmp\n1 s3://bucket/prefix/report.csv\n1 s3://bucket/prefix/almost.tmp.txt"
            .into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    };
    let result = parse_obs_list_output(profile, Some(&prefix), &output).unwrap();
    let candidates = result
        .entries
        .iter()
        .filter(|entry| entry.cleanup_candidate)
        .map(|entry| entry.location.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        candidates,
        BTreeSet::from([
            "s3://bucket/prefix/$RECYCLE.BIN/",
            "s3://bucket/prefix/.DS_Store",
            "s3://bucket/prefix/._Budget 2026.xlsx",
            "s3://bucket/prefix/._metadata",
            "s3://bucket/prefix/Thumbs.db",
            "s3://bucket/prefix/cache.tmp",
            "s3://bucket/prefix/desktop.ini",
            "s3://bucket/prefix/swap.filetools.tmp",
            "s3://bucket/prefix/upload.part",
            "s3://bucket/prefix/system volume INFORMATION/",
            "s3://bucket/prefix/~$draft.docx",
        ])
    );
    assert!(result
        .entries
        .iter()
        .all(|entry| { !entry.cleanup_candidate || entry.kind != ObsEntryKind::Bucket }));
    assert!(
        !result
            .entries
            .iter()
            .find(|entry| entry.location == "s3://bucket/prefix/.DS_Store/")
            .unwrap()
            .cleanup_candidate
    );
    assert!(
        !result
            .entries
            .iter()
            .find(|entry| entry.location == "s3://bucket/prefix/._folder/")
            .unwrap()
            .cleanup_candidate
    );
    assert!(
        !result
            .entries
            .iter()
            .find(|entry| entry.location == "s3://bucket/prefix/report._metadata")
            .unwrap()
            .cleanup_candidate
    );
}

#[test]
fn obs_cleanup_prefix_derivation_is_exact_normalized_and_boundary_scoped() {
    let boundary = ObsLocation::parse("s3://bucket/prefix/").unwrap();

    let recycle = filetools_core::obs::derive_obs_cleanup_prefix_candidate(
        &boundary,
        "s3://bucket/prefix//nested/$recycle.bin/S-1-5-21/desktop.ini",
    )
    .unwrap()
    .unwrap();
    assert_eq!(recycle.name, "$recycle.bin");
    assert_eq!(recycle.location, "s3://bucket/prefix/nested/$recycle.bin/");
    assert_eq!(recycle.kind, ObsEntryKind::Directory);
    assert_eq!(recycle.bytes, None);
    assert!(recycle.cleanup_candidate);

    let system_volume = filetools_core::obs::derive_obs_cleanup_prefix_candidate(
        &boundary,
        "s3://bucket/prefix/a/sYsTeM VoLuMe InFoRmAtIoN/tracking.log",
    )
    .unwrap()
    .unwrap();
    assert_eq!(system_volume.name, "sYsTeM VoLuMe InFoRmAtIoN");
    assert_eq!(
        system_volume.location,
        "s3://bucket/prefix/a/sYsTeM VoLuMe InFoRmAtIoN/"
    );

    for location in [
        "s3://bucket/prefix/$RECYCLE.BIN-backup/file.bin",
        "s3://bucket/prefix/not-System Volume Information/file.bin",
        "s3://bucket/prefix/System Volume Information-old/file.bin",
        "s3://bucket/prefix/ordinary/file.bin",
    ] {
        assert!(
            filetools_core::obs::derive_obs_cleanup_prefix_candidate(&boundary, location)
                .unwrap()
                .is_none()
        );
    }

    let outside = filetools_core::obs::derive_obs_cleanup_prefix_candidate(
        &boundary,
        "s3://bucket/other/$RECYCLE.BIN/file.bin",
    )
    .unwrap_err();
    assert_eq!(outside.code(), ErrorCode::FtObsBoundaryConflict);

    let root = ObsLocation::parse("s3://bucket/").unwrap();
    let root_error = filetools_core::obs::derive_obs_cleanup_prefix_candidate(
        &root,
        "s3://bucket/$RECYCLE.BIN/file.bin",
    )
    .unwrap_err();
    assert_eq!(root_error.code(), ErrorCode::FtObsBoundaryConflict);

    let nested_boundary = ObsLocation::parse("s3://bucket/$RECYCLE.BIN/reviewed-subtree/").unwrap();
    assert!(filetools_core::obs::derive_obs_cleanup_prefix_candidate(
        &nested_boundary,
        "s3://bucket/$RECYCLE.BIN/reviewed-subtree/file.bin",
    )
    .unwrap()
    .is_none());

    let nested_candidate = filetools_core::obs::derive_obs_cleanup_prefix_candidate(
        &nested_boundary,
        "s3://bucket/$RECYCLE.BIN/reviewed-subtree/a/System Volume Information/desktop.ini",
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        nested_candidate.location,
        "s3://bucket/$RECYCLE.BIN/reviewed-subtree/a/System Volume Information/"
    );
}

#[test]
fn obs_cleanup_scan_snapshot_serializes_stable_status_and_terminal_payloads() {
    let scan_id = Uuid::new_v4();
    let profile_id = Uuid::new_v4();
    let result = ObsCleanupScanResult {
        profile_id,
        location: "s3://bucket/prefix/".into(),
        candidates: vec![ObsEntry {
            name: ".DS_Store".into(),
            location: "s3://bucket/prefix/.DS_Store".into(),
            kind: ObsEntryKind::Object,
            bytes: Some(64),
            cleanup_candidate: true,
        }],
    };
    let snapshot = ObsCleanupScanSnapshot {
        scan_id,
        revision: 7,
        profile_id,
        location: "s3://bucket/prefix/".into(),
        status: ObsCleanupScanStatus::Succeeded,
        pages_scanned: 3,
        entries_scanned: 2_500,
        matches_seen: 2,
        candidates_retained: 1,
        elapsed_ms: 1_250,
        result: Some(result),
        error: None,
    };

    let value = serde_json::to_value(&snapshot).unwrap();
    assert_eq!(value["status"], "succeeded");
    assert_eq!(value["revision"], 7);
    assert_eq!(value["entries_scanned"], 2_500);
    assert_eq!(value["result"]["candidates"][0]["cleanup_candidate"], true);
    assert!(snapshot.status.is_terminal());
    assert!(!ObsCleanupScanStatus::Running.is_terminal());

    let failed = ObsCleanupScanSnapshot {
        revision: snapshot.revision + 1,
        status: ObsCleanupScanStatus::Failed,
        result: None,
        error: Some(ErrorProjection {
            code: "FT_OBS_SERVICE_ERROR".into(),
            message: "scan failed".into(),
        }),
        ..snapshot
    };
    assert_eq!(
        serde_json::from_value::<ObsCleanupScanSnapshot>(serde_json::to_value(&failed).unwrap())
            .unwrap(),
        failed
    );
}

#[test]
fn obsutil_remote_statuses_map_to_stable_errors() {
    let output = |status: u16, message: &str| CommandOutput {
        exit_code: Some(6),
        stdout_tail: String::new(),
        stderr_tail: format!("HTTP status code: {status}, {message}"),
        timed_out: false,
        cancelled: false,
    };

    assert_eq!(
        ensure_obsutil_success(&output(404, "NoSuchKey"))
            .unwrap_err()
            .code(),
        ErrorCode::FtNotFound
    );
    let denied =
        ensure_obsutil_success(&output(403, "AccessDenied secret_key=secret-value")).unwrap_err();
    let unavailable = ensure_obsutil_success(&output(
        503,
        "ServiceUnavailable security_token=secret-token",
    ))
    .unwrap_err();
    assert_eq!(denied.code(), ErrorCode::FtObsAccessDenied);
    assert_eq!(unavailable.code(), ErrorCode::FtObsServiceError);
    assert!(!denied.to_string().contains("secret-value"));
    assert!(!unavailable.to_string().contains("secret-token"));

    let progress_only = CommandOutput {
        exit_code: Some(8),
        stdout_tail: "Succeed count: 36\nFailed count: 2".into(),
        stderr_tail: "[------------------------>____] 56.49% 403.25MB/713.92MB".into(),
        timed_out: false,
        cancelled: false,
    };
    assert_eq!(
        ensure_obsutil_success(&progress_only).unwrap_err().code(),
        ErrorCode::FtInternalError
    );
    let detail = ensure_obsutil_success(&CommandOutput {
        exit_code: Some(8),
        stdout_tail: "[>____] 0.43% tps:0.00 ?/s 5/2.20K 10.53MB/2.41GB ?\r[-->__] 4.66% tps:5.00 46.24MB/s 13/2.20K 115.28MB/2.41GB 50s\rFailed count: 3".into(),
        stderr_tail: String::new(),
        timed_out: false,
        cancelled: false,
    })
    .unwrap_err()
    .to_string();
    assert_eq!(
        detail,
        "internal error: obsutil exited with code 8: Failed count: 3"
    );
}

#[test]
fn obs_bucket_root_mutations_are_rejected() {
    let profile = Uuid::new_v4();
    for operation in [OperationKind::Delete, OperationKind::Cleanup] {
        let request = OperationPolicy {
            operation,
            source: Some(obs("s3://bucket/", "s3://bucket/", profile)),
            destination: None,
            dry_run: false,
        };
        assert_eq!(
            validate_operation(&request).unwrap_err().code(),
            ErrorCode::FtObsBoundaryConflict
        );
    }
}

#[test]
fn confirmation_digest_binds_session_request_and_impact() {
    let profile = Uuid::nil();
    let mut request = TaskRequest::new(OperationKind::Delete);
    request.source = Some(obs(
        "s3://bucket/prefix/a.txt",
        "s3://bucket/prefix/",
        profile,
    ));
    let impact = ImpactEstimate {
        item_count: Some(1),
        byte_count: Some(4),
        description: "delete one object".into(),
    };
    let first = confirmation_digest("session-a", &request, &impact).unwrap();
    let second = confirmation_digest("session-a", &request, &impact).unwrap();
    assert_eq!(first, second);
    assert_ne!(
        first,
        confirmation_digest("session-b", &request, &impact).unwrap()
    );
    let mut changed_impact = impact.clone();
    changed_impact.item_count = Some(2);
    assert_ne!(
        first,
        confirmation_digest("session-a", &request, &changed_impact).unwrap()
    );
    request.dry_run = true;
    assert_ne!(
        first,
        confirmation_digest("session-a", &request, &impact).unwrap()
    );
}

#[test]
fn statistics_merge_and_exports_are_bounded_redacted_projections() {
    let mut statistics = Statistics {
        copied: 2,
        bytes: 10,
        total_bytes: 20,
        duration_ms: 250,
        retries: 1,
        ..Statistics::default()
    };
    statistics.merge(&Statistics {
        copied: 1,
        skipped: 3,
        bytes: 5,
        total_bytes: 30,
        duration_ms: 250,
        retries: 2,
        ..Statistics::default()
    });
    assert_eq!(statistics.copied, 3);
    assert_eq!(statistics.skipped, 3);
    assert_eq!(statistics.bytes, 15);
    assert_eq!(statistics.total_bytes, 50);
    assert_eq!(statistics.duration_ms, 500);
    assert_eq!(statistics.speed_bytes_per_second, 30);
    assert_eq!(statistics.retries, 3);

    statistics.bytes = 1_500;
    statistics.set_duration(Duration::from_millis(500));
    assert_eq!(statistics.duration_ms, 500);
    assert_eq!(statistics.speed_bytes_per_second, 3_000);
    statistics.record_retry();
    assert_eq!(statistics.retries, 4);
    assert_eq!(Statistics::calculate_speed(10, 0), 0);
    assert_eq!(Statistics::calculate_speed(u64::MAX, 1), u64::MAX);

    let legacy: Statistics = serde_json::from_value(json!({
        "processed": 2,
        "bytes": 256
    }))
    .unwrap();
    assert_eq!(legacy.processed, 2);
    assert_eq!(legacy.bytes, 256);
    assert_eq!(legacy.total_bytes, 0);
    assert_eq!(legacy.duration_ms, 0);
    assert_eq!(legacy.speed_bytes_per_second, 0);
    assert_eq!(legacy.retries, 0);

    let root = tempdir().unwrap();
    let mut task = TaskSummary::queued(
        local_request(OperationKind::Statistics, root.path()),
        Utc::now(),
    )
    .unwrap();
    task.statistics = statistics;
    let record = TaskRecord {
        schema_version: 1,
        id: 1,
        task_id: task.id,
        timestamp: Utc::now(),
        kind: "row".into(),
        data: json!({"access_key": "access-value", "note": "token-value"}),
    };
    let page = ExportPage {
        metadata: ExportMetadata {
            schema_version: EXPORT_SCHEMA_VERSION,
            task_id: task.id,
            generated_at: Utc::now(),
            redacted: true,
        },
        task,
        records: vec![record],
        events: Vec::<TaskEvent>::new(),
        next_after: None,
    };
    let secrets = BTreeSet::from(["token-value".to_string(), "access-value".to_string()]);
    let json = String::from_utf8(page.encode(ExportFormat::Json, &secrets).unwrap()).unwrap();
    assert!(!json.contains("access-value"));
    assert!(!json.contains("token-value"));
    assert!(json.contains("<redacted>"));
    let exported: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(exported["task"]["statistics"]["duration_ms"], 500);
    assert_eq!(
        exported["task"]["statistics"]["speed_bytes_per_second"],
        3_000
    );
    assert_eq!(exported["task"]["statistics"]["retries"], 4);
    let csv = String::from_utf8(page.encode(ExportFormat::Csv, &secrets).unwrap()).unwrap();
    assert!(csv.contains("data.access_key"));
    assert!(!csv.contains("access-value"));

    let page_with_events = ExportPage {
        events: vec![TaskEvent {
            schema_version: 1,
            id: 1,
            task_id: page.metadata.task_id,
            timestamp: Utc::now(),
            kind: "progress".into(),
            status: None,
            phase: None,
            message: None,
            statistics: Statistics::default(),
            transfer: None,
            error: None,
            next_record_sequence: None,
        }],
        ..page
    };
    assert_eq!(
        page_with_events
            .encode(ExportFormat::Csv, &BTreeSet::new())
            .unwrap_err()
            .code(),
        ErrorCode::FtExportError
    );
}

#[test]
fn legacy_task_events_without_status_remain_readable() {
    let task_id = uuid::Uuid::new_v4();
    let event: TaskEvent = serde_json::from_value(json!({
        "schema_version": 1,
        "id": 1,
        "task_id": task_id,
        "timestamp": Utc::now(),
        "kind": "completed",
        "phase": null,
        "message": "done",
        "statistics": Statistics::default(),
        "error": null,
        "next_record_sequence": 2
    }))
    .unwrap();

    assert_eq!(event.status, None);
    assert!(serde_json::to_value(event).unwrap().get("status").is_none());
}

#[test]
fn managed_credentials_are_typed_but_not_required_in_task_snapshots() {
    let credentials = ManagedCredentials {
        access_key: "ak".into(),
        secret_key: "sk".into(),
        security_token: Some("token".into()),
    };
    let serialized = serde_json::to_string(&credentials).unwrap();
    assert!(serialized.contains("access_key"));
    let root = tempdir().unwrap();
    let task =
        TaskSummary::queued(local_request(OperationKind::List, root.path()), Utc::now()).unwrap();
    assert!(!serde_json::to_string(&task).unwrap().contains("access_key"));

    let mut invalid =
        serde_json::to_value(local_request(OperationKind::List, root.path())).unwrap();
    invalid["conflict_rule"]["different_content"] = json!("keep_both");
    assert!(serde_json::from_value::<TaskRequest>(invalid).is_err());
}

#[test]
fn task_status_terminal_set_includes_partial() {
    for status in [
        TaskStatus::Recoverable,
        TaskStatus::Succeeded,
        TaskStatus::Partial,
        TaskStatus::Failed,
        TaskStatus::Cancelled,
        TaskStatus::Interrupted,
    ] {
        assert!(status.is_terminal(), "{status:?} must be terminal");
    }
    for status in [
        TaskStatus::Queued,
        TaskStatus::Running,
        TaskStatus::Cancelling,
    ] {
        assert!(!status.is_terminal(), "{status:?} must not be terminal");
    }
}
