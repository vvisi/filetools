use filetools_core::{ErrorCode, LocalLocation, LocalRoot};
use serde_json::json;
use std::path::Path;
use tempfile::tempdir;

#[test]
fn missing_local_root_reports_mount_visibility_guidance() {
    let temporary = tempdir().unwrap();
    let missing = temporary.path().join("missing-mount");

    let error = LocalRoot::new(&missing).unwrap_err();

    assert_eq!(error.code(), ErrorCode::FtNotFound);
    assert!(error
        .to_string()
        .contains("local path is not visible to FileTools"));
    assert!(error.to_string().contains("same user session"));
}

#[test]
fn local_path_types_decode_without_touching_the_filesystem() {
    // A persisted task can reference a drive or mount that is no longer
    // attached. Decoding must stay pure so startup recovery and history
    // listing still work; live-path validation happens at reuse time.
    let temporary = tempdir().unwrap();
    let detached_root = temporary.path().join("detached-drive");
    let detached_path = detached_root.join("child");
    drop(temporary);

    let root_payload = json!({ "canonical": detached_root });
    let decoded_root: LocalRoot = serde_json::from_value(root_payload).unwrap();
    assert_eq!(decoded_root.path(), detached_root);

    let location_payload = json!({ "root": detached_root, "path": detached_path });
    let decoded: LocalLocation = serde_json::from_value(location_payload.clone()).unwrap();
    assert_eq!(decoded.root(), detached_root);
    assert_eq!(decoded.path(), detached_path);
    assert!(!decoded.is_root());
    assert_eq!(decoded.relative_path(), Path::new("child"));
    assert_eq!(serde_json::to_value(&decoded).unwrap(), location_payload);
}
