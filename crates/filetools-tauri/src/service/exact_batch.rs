//! Schedule explicitly reviewed, independent object transfers in idle task
//! slots. Recursive operations and Sync retain their single native transfer.
use super::*;
use filetools_core::{OperationKind, Statistics};

// A command can own a multipart queue and two pipe readers. Keep spare capacity
// for interactive tasks on large machines, even for very large manifests.
const MAX_BATCH_WIDTH: usize = 4;

pub(super) fn independent(request: &TaskRequest, concurrency: &ConcurrencySnapshot) -> bool {
    if request.dry_run
        || request.batch_items.len() < 2
        || concurrency.resolved.task_slots < 2
        || concurrency.resolved.aws_s3_max_concurrent_requests < 2
        || !matches!(
            request.operation,
            OperationKind::Copy | OperationKind::Move | OperationKind::Delete
        )
    {
        return false;
    }
    // Reject any dependency, including a rename chain or two writers to one
    // key. Never infer independence from the sampled preflight inventory.
    let mut keys = HashSet::new();
    for item in &request.batch_items {
        if item.recursive {
            return false;
        }
        match &item.source {
            StorageLocation::Obs { location, .. } => {
                if location.is_prefix() || !keys.insert((location.bucket(), location.key())) {
                    return false;
                }
            }
            StorageLocation::Local { .. } if request.operation == OperationKind::Copy => {}
            _ => return false,
        }
        match &item.destination {
            Some(StorageLocation::Obs { location, .. })
                if request.operation != OperationKind::Delete =>
            {
                if location.is_prefix() || !keys.insert((location.bucket(), location.key())) {
                    return false;
                }
            }
            None if request.operation == OperationKind::Delete => {}
            // Local destinations may alias through Windows path rules.
            _ => return false,
        }
    }
    true
}

struct SpareSlots<'a> {
    service: &'a AdapterService,
    workers: Vec<Uuid>,
}

impl Drop for SpareSlots<'_> {
    fn drop(&mut self) {
        if !self.workers.is_empty() {
            let mut state = self.service.lifecycle.lock();
            for id in &self.workers {
                state.workers.remove(id);
            }
            self.service.workers_idle.notify_all();
        }
    }
}

impl AdapterService {
    // Never wait while holding a parent slot. Yield to queued tasks at every
    // wave, including when several batches start simultaneously.
    fn borrow_batch_slots(&self, wanted: usize) -> SpareSlots<'_> {
        let mut state = self.lifecycle.lock();
        let mut workers = Vec::with_capacity(wanted);
        let capacity = self.concurrency.recommended().task_slots;
        // Leave an interactive slot on larger systems. Each auxiliary transfer
        // has a distinct worker lease, one process at a time and the same
        // cancellation source as its parent. Never create new persisted tasks.
        let ceiling = capacity - usize::from(capacity > 2);
        if state.waiting_workers == 0 {
            while workers.len() < wanted && state.workers.len() < ceiling {
                let id = Uuid::new_v4();
                if self.reserve_worker_locked(&mut state, id).is_err() {
                    break;
                }
                workers.push(id);
            }
        }
        SpareSlots {
            service: self,
            workers,
        }
    }

    pub(super) fn execute_exact_batch(
        &self,
        request: &TaskRequest,
        context: &mut TaskExecutionContext<'_>,
        concurrency: &ConcurrencySnapshot,
        initial: &mut Statistics,
        accumulate_known_bytes: bool,
    ) -> Result<(serde_json::Value, Statistics, Option<String>)> {
        let started = Instant::now();
        let elapsed = || Duration::from_millis(initial.duration_ms) + started.elapsed();
        let budget = concurrency.resolved.aws_s3_max_concurrent_requests;
        let limit = MAX_BATCH_WIDTH
            .min(concurrency.resolved.task_slots)
            .min(budget);
        let floor = initial.total_bytes;
        let mut completed = initial.clone();
        if !accumulate_known_bytes {
            completed.total_bytes = 0;
        }
        let mut results = Vec::with_capacity(request.batch_items.len());
        let mut failures = Vec::new();
        let mut remaining = request.batch_items.as_slice();
        let (task_id, executor, protector, cancellation) = (
            context.task_id,
            context.executor,
            context.protector,
            context.cancellation,
        );
        let records = Mutex::new(&mut *context.on_records);
        let statistics = Mutex::new(&mut *context.on_statistics);
        let retry = Mutex::new(&mut *context.on_retry);
        while !remaining.is_empty() {
            cancellation.check()?;
            let slots = self.borrow_batch_slots(limit.min(remaining.len()) - 1);
            let width = slots.workers.len() + 1;
            let (group, rest) = remaining.split_at(width);
            remaining = rest;
            let live = Mutex::new(vec![Statistics::default(); width]);
            let report = |index: usize, child: &Statistics, retrying: bool| {
                let mut live = live.lock();
                live[index] = child.clone();
                let mut aggregate = completed.clone();
                for snapshot in live.iter() {
                    aggregate.merge(snapshot);
                }
                aggregate.total_bytes = aggregate.total_bytes.max(floor);
                aggregate.set_duration(elapsed());
                if retrying {
                    retry.lock()(&aggregate)
                } else {
                    statistics.lock()(&aggregate)
                }
            };
            let run = |(index, item): (usize, &TaskBatchItem)| -> Result<_> {
                cancellation.check()?;
                let mut child = batch_child_request(request, item);
                if let Some(retries) = request.options.get("max_retries") {
                    child.options.insert("max_retries".into(), retries.clone());
                }
                let mut share = concurrency.clone();
                share.resolved.aws_s3_max_concurrent_requests =
                    budget / width + usize::from(index < budget % width);
                let mut failure_recorded = false;
                let outcome = self.execute_aws(
                    &child,
                    &mut TaskExecutionContext {
                        task_id,
                        concurrency: Some(&share),
                        aws_cli: context.aws_cli.clone(),
                        initial_statistics: Some(Statistics::default()),
                        cancellation,
                        executor,
                        protector,
                        on_statistics: &mut |stats| report(index, stats, false),
                        on_retry: &mut |stats| report(index, stats, true),
                        on_records: &mut |batch| {
                            failure_recorded |=
                                batch.iter().any(PendingTaskRecord::is_failed_transfer);
                            records.lock()(batch)
                        },
                        #[cfg(test)]
                        obsutil: None,
                        #[cfg(test)]
                        on_obs_report_batch: &mut |_| unreachable!(),
                    },
                );
                match outcome {
                    Ok((result, mut stats, _)) => {
                        ensure_obs_batch_child_statistics(&mut stats, &child);
                        report(index, &stats, false)?;
                        Ok(Ok(serde_json::json!({
                            "source": storage_location_text(&item.source),
                            "destination": item.destination.as_ref().map(storage_location_text),
                            "result": result,
                        })))
                    }
                    Err(FileToolsError::Cancelled) => Err(FileToolsError::Cancelled),
                    Err(error) => {
                        if !failure_recorded {
                            records.lock()(vec![PendingTaskRecord::from_request_failure(
                                &child,
                                self.clock.now(),
                                1,
                                &error,
                            )?])?;
                        }
                        let mut stats = live.lock()[index].clone();
                        stats.failed = stats.failed.max(1);
                        report(index, &stats, false)?;
                        Ok(Err(error.to_string()))
                    }
                }
            };
            // The parent executes one transfer itself. Join all siblings before
            // releasing slots or publishing terminal state. Results are ordered
            // by the review, while individual records persist on completion.
            std::thread::scope(|scope| -> Result<()> {
                let mut handles = Vec::with_capacity(slots.workers.len());
                for pair in group.iter().enumerate().skip(1) {
                    let run = &run;
                    handles
                        .push(std::thread::Builder::new().spawn_scoped(scope, move || run(pair))?);
                }
                let mut outcomes = vec![run((0, &group[0]))];
                for handle in handles {
                    outcomes.push(
                        handle.join().map_err(|_| {
                            FileToolsError::Internal("batch worker panicked".into())
                        })?,
                    );
                }
                for outcome in outcomes {
                    match outcome? {
                        Ok(value) => results.push(value),
                        Err(message) => failures.push(message),
                    }
                }
                Ok(())
            })?;
            for stats in live.into_inner() {
                completed.merge(&stats);
            }
        }
        completed.total_bytes = completed.total_bytes.max(floor);
        completed.set_duration(elapsed());
        initial.clone_from(&completed);
        statistics.lock()(&completed)?;
        if !failures.is_empty() {
            return Err(FileToolsError::Internal(format!(
                "batch task completed with {} failed item(s): {}",
                failures.len(),
                failures.into_iter().take(3).collect::<Vec<_>>().join("; ")
            )));
        }
        Ok((serde_json::json!({"items": results}), completed, None))
    }
}
