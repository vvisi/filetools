use crate::{
    domain::{OperationKind, TaskBatchItem, TaskRequest},
    error::{FileToolsError, Result},
    paths::StorageLocation,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationPolicy {
    pub operation: OperationKind,
    pub source: Option<StorageLocation>,
    pub destination: Option<StorageLocation>,
    pub dry_run: bool,
}

pub fn validate_task_request(request: &TaskRequest) -> Result<()> {
    request.validate_domain()?;
    if request.batch_manifest_id.is_some() {
        validate_manifest_task_request(request)?;
    } else if request.batch_items.is_empty() {
        validate_single_task_request(request)?;
    } else {
        validate_batch_task_request(request)?;
    }
    Ok(())
}

fn validate_manifest_task_request(request: &TaskRequest) -> Result<()> {
    if !matches!(
        request.operation,
        OperationKind::Copy | OperationKind::Move | OperationKind::Delete
    ) {
        return Err(FileToolsError::UnsupportedTransfer(
            "batch manifests support only copy, move, and delete operations".into(),
        ));
    }
    if request.source.is_some() || request.destination.is_some() || request.recursive {
        return Err(FileToolsError::BadRequest(
            "manifest tasks must not set top-level source, destination, or recursive fields".into(),
        ));
    }
    Ok(())
}

fn validate_single_task_request(request: &TaskRequest) -> Result<()> {
    validate_operation(&OperationPolicy {
        operation: request.operation,
        source: request.source.clone(),
        destination: request.destination.clone(),
        dry_run: request.dry_run,
    })?;
    validate_obs_object_mutation(request)?;
    Ok(())
}

fn validate_batch_task_request(request: &TaskRequest) -> Result<()> {
    if !matches!(
        request.operation,
        OperationKind::Copy | OperationKind::Move | OperationKind::Delete
    ) {
        return Err(FileToolsError::UnsupportedTransfer(
            "batch tasks support only copy, move, and delete operations".into(),
        ));
    }
    if request.source.is_some() || request.destination.is_some() || request.recursive {
        return Err(FileToolsError::BadRequest(
            "batch tasks must not set top-level source, destination, or recursive fields".into(),
        ));
    }

    let mut seen = std::collections::BTreeSet::new();
    for item in &request.batch_items {
        validate_batch_item(request, item)?;
        let source = serde_json::to_string(&item.source)?;
        let destination = serde_json::to_string(&item.destination)?;
        if !seen.insert((source, destination)) {
            return Err(FileToolsError::TargetConflict(
                "batch task contains duplicate source/destination descriptors".into(),
            ));
        }
    }
    Ok(())
}

fn validate_batch_item(request: &TaskRequest, item: &TaskBatchItem) -> Result<()> {
    let child = TaskRequest {
        schema_version: request.schema_version,
        operation: request.operation,
        source: Some(item.source.clone()),
        destination: item.destination.clone(),
        recursive: item.recursive,
        dry_run: request.dry_run,
        options: item.options.clone(),
        conflict_rule: request.conflict_rule.clone(),
        batch_items: Vec::new(),
        batch_manifest_id: None,
    };
    validate_operation(&OperationPolicy {
        operation: child.operation,
        source: child.source.clone(),
        destination: child.destination.clone(),
        dry_run: child.dry_run,
    })?;
    validate_obs_object_mutation(&child)
}

fn validate_obs_object_mutation(request: &TaskRequest) -> Result<()> {
    let (source, source_scope) = match request.source.as_ref() {
        Some(StorageLocation::Obs { location, scope }) => (location, scope),
        _ => return Ok(()),
    };
    let destination = match request.destination.as_ref() {
        Some(StorageLocation::Obs { location, scope }) => Some((location, scope)),
        _ => None,
    };

    match request.operation {
        OperationKind::Move => {
            let (destination, destination_scope) = destination.ok_or_else(|| {
                FileToolsError::BadRequest("OBS move requires a destination".into())
            })?;
            require_same_obs_storage(source_scope, destination_scope)?;
            if request.recursive {
                require_obs_prefix(source, "source")?;
                require_obs_prefix(destination, "destination")?;
                reject_obs_prefix_destination(source, destination)?;
            } else {
                require_exact_obs_object(source, "source")?;
                require_exact_obs_object(destination, "destination")?;
                reject_equal_obs_locations(source, destination)?;
            }
        }
        OperationKind::Rename => {
            let (destination, destination_scope) = destination.ok_or_else(|| {
                FileToolsError::BadRequest("OBS rename requires a destination".into())
            })?;
            require_exact_obs_object(source, "source")?;
            require_exact_obs_object(destination, "destination")?;
            require_same_obs_storage(source_scope, destination_scope)?;
            reject_equal_obs_locations(source, destination)?;
            if request.recursive {
                return Err(FileToolsError::ObsBoundaryConflict(
                    "exact OBS rename cannot be recursive".into(),
                ));
            }
            if obs_parent_key(source.key()) != obs_parent_key(destination.key()) {
                return Err(FileToolsError::ObsBoundaryConflict(
                    "OBS rename must stay inside the same parent prefix".into(),
                ));
            }
        }
        OperationKind::Copy | OperationKind::Sync => {
            let recursive = request.recursive || request.operation == OperationKind::Sync;
            if recursive {
                require_obs_prefix(source, "source")?;
            } else {
                require_exact_obs_object(source, "source")?;
            }
            if let Some((destination, destination_scope)) = destination {
                require_same_obs_storage(source_scope, destination_scope)?;
                if recursive {
                    require_obs_prefix(destination, "destination")?;
                    reject_obs_prefix_destination(source, destination)?;
                } else {
                    require_exact_obs_object(destination, "destination")?;
                    reject_equal_obs_locations(source, destination)?;
                }
            }
        }
        OperationKind::Delete => {
            if request.recursive {
                require_obs_prefix(source, "source")?;
            } else {
                require_exact_obs_object(source, "source")?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn require_exact_obs_object(location: &crate::paths::ObsLocation, label: &str) -> Result<()> {
    if location.is_prefix() {
        Err(FileToolsError::ObsBoundaryConflict(format!(
            "OBS {label} must identify one exact object"
        )))
    } else {
        Ok(())
    }
}

fn require_obs_prefix(location: &crate::paths::ObsLocation, label: &str) -> Result<()> {
    if location.is_prefix() && !location.key().is_empty() {
        Ok(())
    } else {
        Err(FileToolsError::ObsBoundaryConflict(format!(
            "OBS {label} must identify a non-root prefix ending with /"
        )))
    }
}

fn reject_obs_prefix_destination(
    source: &crate::paths::ObsLocation,
    destination: &crate::paths::ObsLocation,
) -> Result<()> {
    if source.contains(destination) {
        Err(FileToolsError::TargetConflict(
            "OBS prefix destination cannot equal or be inside the source prefix".into(),
        ))
    } else {
        Ok(())
    }
}

fn reject_equal_obs_locations(
    source: &crate::paths::ObsLocation,
    destination: &crate::paths::ObsLocation,
) -> Result<()> {
    if source == destination {
        Err(FileToolsError::TargetConflict(
            "OBS source and destination cannot be the same object".into(),
        ))
    } else {
        Ok(())
    }
}

fn obs_parent_key(key: &str) -> &str {
    key.rsplit_once('/').map_or("", |(parent, _)| parent)
}

pub fn validate_operation(policy: &OperationPolicy) -> Result<()> {
    use OperationKind as Op;
    match policy.operation {
        Op::Copy | Op::Sync => validate_copy_or_sync(policy),
        Op::Move | Op::Rename => validate_move_or_rename(policy),
        Op::Statistics | Op::List | Op::Read | Op::Delete | Op::Cleanup => {
            require_source(policy)?;
            if policy.destination.is_some() {
                return Err(FileToolsError::BadRequest(
                    "operation does not accept a destination".into(),
                ));
            }
            if matches!(policy.operation, Op::Read) && source(policy)?.is_obs() {
                return Err(FileToolsError::UnsupportedTransfer(
                    "direct OBS reads are not part of the core operation matrix".into(),
                ));
            }
            if matches!(policy.operation, Op::Cleanup) && !source(policy)?.is_obs() {
                return Err(FileToolsError::UnsupportedTransfer(
                    "cleanup requires an OBS scope".into(),
                ));
            }
            if let StorageLocation::Obs { location, .. } = source(policy)? {
                if matches!(policy.operation, Op::Cleanup) && !location.is_prefix() {
                    return Err(FileToolsError::BadRequest(
                        "OBS cleanup scan requires a prefix ending with /".into(),
                    ));
                }
            }
            reject_root_mutation(policy)?;
            Ok(())
        }
        Op::Mkdir => {
            require_source(policy)?;
            if source(policy)?.is_obs() {
                return Err(FileToolsError::UnsupportedTransfer(
                    "OBS mkdir is not approved in the V1 operation matrix".into(),
                ));
            }
            reject_root_mutation(policy)
        }
    }
}

fn validate_copy_or_sync(policy: &OperationPolicy) -> Result<()> {
    let source = source(policy)?;
    let destination = destination(policy)?;
    match (source, destination) {
        (
            StorageLocation::Local { location: source },
            StorageLocation::Local {
                location: destination,
            },
        ) => {
            if matches!(policy.operation, OperationKind::Sync) {
                return Err(FileToolsError::UnsupportedTransfer(
                    "local-to-local sync is not part of the V1 operation matrix".into(),
                ));
            }
            if source.is_root() || destination.is_root() {
                return Err(FileToolsError::LocalBoundaryConflict(
                    "selected local root cannot be copied or overwritten".into(),
                ));
            }
            if source.path() == destination.path() {
                return Err(FileToolsError::TargetConflict(
                    "destination cannot be the same as the source".into(),
                ));
            }
            Ok(())
        }
        (StorageLocation::Local { .. }, StorageLocation::Obs { .. })
        | (StorageLocation::Obs { .. }, StorageLocation::Local { .. }) => Ok(()),
        (
            StorageLocation::Obs {
                scope: source_scope,
                ..
            },
            StorageLocation::Obs {
                scope: destination_scope,
                ..
            },
        ) => require_same_obs_storage(source_scope, destination_scope),
    }
}

fn validate_move_or_rename(policy: &OperationPolicy) -> Result<()> {
    let source = source(policy)?;
    let destination = destination(policy)?;
    match (source, destination) {
        (
            StorageLocation::Local { location: source },
            StorageLocation::Local {
                location: destination,
            },
        ) => {
            if source.root() != destination.root() {
                return Err(FileToolsError::UnsupportedTransfer(
                    "local move/rename must stay inside one selected root".into(),
                ));
            }
            if source.is_root() || destination.is_root() {
                return Err(FileToolsError::LocalBoundaryConflict(
                    "selected local root cannot be mutated".into(),
                ));
            }
            if source.contains(destination) {
                return Err(FileToolsError::TargetConflict(
                    "destination cannot be inside the source".into(),
                ));
            }
            Ok(())
        }
        (
            StorageLocation::Obs {
                scope: source_scope,
                ..
            },
            StorageLocation::Obs {
                scope: destination_scope,
                ..
            },
        ) => require_same_obs_storage(source_scope, destination_scope),
        _ => Err(FileToolsError::UnsupportedTransfer(
            "cross-storage move is forbidden".into(),
        )),
    }
}

fn require_same_obs_storage(
    source: &crate::paths::ObsScope,
    destination: &crate::paths::ObsScope,
) -> Result<()> {
    if source.same_storage(destination) {
        Ok(())
    } else {
        Err(FileToolsError::ObsBoundaryConflict(
            "OBS operations must keep the same endpoint, profile, and full scope".into(),
        ))
    }
}

fn reject_root_mutation(policy: &OperationPolicy) -> Result<()> {
    if matches!(
        policy.operation,
        OperationKind::Delete
            | OperationKind::Move
            | OperationKind::Rename
            | OperationKind::Cleanup
            | OperationKind::Mkdir
    ) {
        match source(policy)? {
            StorageLocation::Local { location } => {
                if location.is_root() {
                    return Err(FileToolsError::LocalBoundaryConflict(
                        "selected local root cannot be mutated".into(),
                    ));
                }
            }
            StorageLocation::Obs { location, .. } => {
                if location.key().is_empty() {
                    return Err(FileToolsError::ObsBoundaryConflict(
                        "OBS bucket root cannot be mutated".into(),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn require_source(policy: &OperationPolicy) -> Result<()> {
    source(policy).map(|_| ())
}

fn source(policy: &OperationPolicy) -> Result<&StorageLocation> {
    policy
        .source
        .as_ref()
        .ok_or_else(|| FileToolsError::BadRequest("source is required".into()))
}

fn destination(policy: &OperationPolicy) -> Result<&StorageLocation> {
    policy
        .destination
        .as_ref()
        .ok_or_else(|| FileToolsError::BadRequest("destination is required".into()))
}
