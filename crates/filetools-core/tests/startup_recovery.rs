use chrono::Utc;
use filetools_core::{
    LocalRoot, OperationKind, SqliteStore, StorageLocation, TaskRequest, TaskStatus, TaskSummary,
};
use rusqlite::{params, Connection};
use std::collections::BTreeSet;
use std::path::Path;
use tempfile::tempdir;

fn local_request(root: &Path) -> TaskRequest {
    let local_root = LocalRoot::new(root).unwrap();
    let mut request = TaskRequest::new(OperationKind::List);
    request.source = Some(StorageLocation::local(
        local_root.resolve_existing(root).unwrap(),
    ));
    request
}

#[test]
fn startup_recovery_survives_tasks_on_detached_drives() {
    // A task interrupted while its source lived on a drive that has since been
    // unplugged (e.g. a removed USB disk) must not abort startup recovery when
    // its persisted body is decoded; the missing drive becomes a task-level
    // error only if the task is reused.
    let temporary = tempdir().unwrap();
    let detached_root = temporary.path().join("detached-drive");
    let detached_path = detached_root.join("child");
    let database = temporary.path().join("startup-recovery.db");

    let task_id = {
        let store = SqliteStore::open(&database).unwrap();
        let mut task = TaskSummary::queued(local_request(temporary.path()), Utc::now()).unwrap();
        task.status = TaskStatus::Running;
        let task_id = task.id;
        store.save_task(&task, &BTreeSet::new()).unwrap();

        let body: String = Connection::open(&database)
            .unwrap()
            .query_row(
                "SELECT body FROM core_tasks WHERE id=?1",
                params![task_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        let mut rewritten = serde_json::from_str::<serde_json::Value>(&body).unwrap();
        rewritten["request"]["source"]["location"]["root"] =
            serde_json::to_value(&detached_root).unwrap();
        rewritten["request"]["source"]["location"]["path"] =
            serde_json::to_value(&detached_path).unwrap();
        Connection::open(&database)
            .unwrap()
            .execute(
                "UPDATE core_tasks SET body=?2 WHERE id=?1",
                params![task_id.to_string(), rewritten.to_string()],
            )
            .unwrap();
        task_id
    };

    let store = SqliteStore::open(&database).unwrap();
    store.recover_interrupted_tasks(Utc::now()).unwrap();
    let task = store.task(task_id).unwrap().expect("task row survives");
    assert_eq!(task.status, TaskStatus::Interrupted);
    match task.request.source.expect("source survives") {
        StorageLocation::Local { location, .. } => {
            assert_eq!(location.root(), detached_root);
            assert_eq!(location.path(), detached_path);
        }
        other => panic!("expected local source, got {other:?}"),
    }
}
