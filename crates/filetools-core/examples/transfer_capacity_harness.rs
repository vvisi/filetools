use std::{env, error::Error, fmt::Write as _, process::ExitCode};

use filetools_core::{
    LocalCopyCapacityPlan, LocalCopyPipelineLimits, TransferCapacityBreakdown,
    TransferCapacityEngine, TransferCapacityEstimate,
};
use serde::Serialize;

const LOGICAL_TIERS: [u64; 4] = [100_000, 1_000_000, 10_000_000, 100_000_000];
const AVERAGE_PATH_BYTES: usize = 260;
const COPY_WORKERS: usize = 32;
const OBS_MANIFEST_SEGMENT_ENTRIES: u64 = 100_000;

#[derive(Debug, Serialize)]
struct HarnessReport {
    schema_version: u32,
    logical_workload: bool,
    materialized_files: u64,
    network_requests: u64,
    build: BuildIdentity,
    machine: MachineIdentity,
    measurement_boundary: MeasurementBoundary,
    parameters: HarnessParameters,
    tiers: Vec<TierProjection>,
}

#[derive(Debug, Serialize)]
struct BuildIdentity {
    package: &'static str,
    version: &'static str,
    harness: &'static str,
}

#[derive(Debug, Serialize)]
struct MachineIdentity {
    target_os: &'static str,
    target_arch: &'static str,
}

#[derive(Debug, Serialize)]
struct MeasurementBoundary {
    rss: &'static str,
    event_count: &'static str,
    transaction_count: &'static str,
    resume_time: &'static str,
    retry_time: &'static str,
}

#[derive(Debug, Serialize)]
struct HarnessParameters {
    average_path_bytes: usize,
    copy_workers: usize,
    local_segment_entries: usize,
    obs_manifest_segment_entries: u64,
}

#[derive(Debug, Serialize)]
struct TierProjection {
    items: u64,
    local: EngineProjection,
    aws_cli: EngineProjection,
}

#[derive(Debug, Serialize)]
struct EngineProjection {
    capacity: TransferCapacityEstimate,
    rss: ModeledBytes,
    queue: QueueProjection,
    segment: SegmentProjection,
    stores: TransferCapacityBreakdown,
    event_count: &'static str,
    transaction_count: &'static str,
    resume_time: &'static str,
    retry_time: &'static str,
}

#[derive(Debug, Serialize)]
struct ModeledBytes {
    evidence: &'static str,
    bytes: u64,
}

#[derive(Debug, Serialize)]
struct QueueProjection {
    strategy: &'static str,
    bound_entries: u64,
}

#[derive(Debug, Serialize)]
struct SegmentProjection {
    entries: u64,
    count: u64,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("transfer capacity harness failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let format = env::args().nth(1).unwrap_or_else(|| "json".into());
    let report = build_report()?;
    match format.as_str() {
        "json" => println!("{}", serde_json::to_string_pretty(&report)?),
        "markdown" => print!("{}", render_markdown(&report)?),
        _ => return Err("format must be `json` or `markdown`".into()),
    }
    Ok(())
}

fn build_report() -> Result<HarnessReport, Box<dyn Error>> {
    let local_limits = LocalCopyPipelineLimits::default();
    let tiers = LOGICAL_TIERS
        .into_iter()
        .map(|items| {
            let local_plan = LocalCopyCapacityPlan::project(
                items,
                AVERAGE_PATH_BYTES,
                local_limits,
                COPY_WORKERS,
            )?;
            let local_capacity = TransferCapacityEstimate::project(
                Some(items),
                TransferCapacityEngine::Local,
                AVERAGE_PATH_BYTES,
                COPY_WORKERS,
            )?
            .bind_environment("<logical-task-data-root>", None);
            let obs_capacity = TransferCapacityEstimate::project(
                Some(items),
                TransferCapacityEngine::AwsCli,
                AVERAGE_PATH_BYTES,
                COPY_WORKERS,
            )?
            .bind_environment("<logical-task-data-root>", None);
            Ok(TierProjection {
                items,
                local: engine_projection(
                    local_capacity,
                    "bounded_segment_queue",
                    u64::try_from(local_plan.segment_entries)?,
                    u64::try_from(local_plan.segment_entries)?,
                    local_plan.segment_count,
                ),
                aws_cli: engine_projection(
                    obs_capacity,
                    "latest_value_progress_slot",
                    1,
                    OBS_MANIFEST_SEGMENT_ENTRIES,
                    items.div_ceil(OBS_MANIFEST_SEGMENT_ENTRIES),
                ),
            })
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;

    Ok(HarnessReport {
        schema_version: 1,
        logical_workload: true,
        materialized_files: 0,
        network_requests: 0,
        build: BuildIdentity {
            package: env!("CARGO_PKG_NAME"),
            version: env!("CARGO_PKG_VERSION"),
            harness: "transfer_capacity_harness",
        },
        machine: MachineIdentity {
            target_os: env::consts::OS,
            target_arch: env::consts::ARCH,
        },
        measurement_boundary: MeasurementBoundary {
            rss: "modeled_projection_not_measured",
            event_count: "not_measured_logical_workload",
            transaction_count: "not_measured_logical_workload",
            resume_time: "not_measured_logical_workload",
            retry_time: "not_measured_logical_workload",
        },
        parameters: HarnessParameters {
            average_path_bytes: AVERAGE_PATH_BYTES,
            copy_workers: COPY_WORKERS,
            local_segment_entries: local_limits.segment_entries,
            obs_manifest_segment_entries: OBS_MANIFEST_SEGMENT_ENTRIES,
        },
        tiers,
    })
}

fn engine_projection(
    capacity: TransferCapacityEstimate,
    queue_strategy: &'static str,
    queue_bound_entries: u64,
    segment_entries: u64,
    segment_count: u64,
) -> EngineProjection {
    EngineProjection {
        rss: ModeledBytes {
            evidence: "modeled_projection",
            bytes: capacity.estimated_peak_memory_bytes,
        },
        queue: QueueProjection {
            strategy: queue_strategy,
            bound_entries: queue_bound_entries,
        },
        segment: SegmentProjection {
            entries: segment_entries,
            count: segment_count,
        },
        stores: capacity.breakdown.clone(),
        capacity,
        event_count: "not_measured_logical_workload",
        transaction_count: "not_measured_logical_workload",
        resume_time: "not_measured_logical_workload",
        retry_time: "not_measured_logical_workload",
    }
}

fn render_markdown(report: &HarnessReport) -> Result<String, std::fmt::Error> {
    let mut output = String::new();
    writeln!(output, "# Transfer capacity logical workload")?;
    writeln!(output)?;
    writeln!(output, "- `logical_workload=true`")?;
    writeln!(output, "- `materialized_files=0`")?;
    writeln!(output, "- `network_requests=0`")?;
    writeln!(
        output,
        "- Build: `{}` `{}`; target: `{}/{}`",
        report.build.package,
        report.build.version,
        report.machine.target_os,
        report.machine.target_arch
    )?;
    writeln!(output, "- RSS: `modeled_projection_not_measured`")?;
    writeln!(
        output,
        "- Events/transactions/resume/retry: `not_measured_logical_workload`"
    )?;
    writeln!(output)?;
    writeln!(
        output,
        "| Items | Engine | Modeled RSS bytes | Queue strategy/bound | Segment entries/count | Required bytes | Manifest | Checkpoint | SQLite/WAL | Failure detail | AWS CLI runtime |"
    )?;
    writeln!(
        output,
        "| ---: | --- | ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |"
    )?;
    for tier in &report.tiers {
        for (engine, projection) in [("local", &tier.local), ("aws_cli", &tier.aws_cli)] {
            writeln!(
                output,
                "| {} | {} | {} | `{}` / {} | {} / {} | {} | {} | {} | {} | {} | {} |",
                tier.items,
                engine,
                projection.rss.bytes,
                projection.queue.strategy,
                projection.queue.bound_entries,
                projection.segment.entries,
                projection.segment.count,
                projection.capacity.required_bytes,
                projection.stores.manifest_bytes,
                projection.stores.checkpoint_bytes,
                projection.stores.sqlite_wal_bytes,
                projection.stores.failure_detail_bytes,
                projection.stores.obs_runtime_bytes,
            )?;
        }
    }
    Ok(output)
}
