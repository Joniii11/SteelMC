use std::{
    io, mem,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Weak,
        atomic::{AtomicU8, AtomicUsize, Ordering},
    },
};

use steel_utils::locks::SyncMutex;
use tokio_util::task::task_tracker::TaskTrackerToken;

use super::{ChunkGenerationTask, ChunkStatus, ChunkStepError};

const LAYER_OK: u8 = 0;
const LAYER_UNAVAILABLE: u8 = 1;
const LAYER_LOAD_ERROR: u8 = 2;

pub(super) enum DriverState {
    Pending,
    Queued(DriverWork),
    Running,
    Waiting(DriverWork),
    Finished,
}

pub(super) struct DriverWork {
    scheduled_status: Option<ChunkStatus>,
    layer: Option<Arc<GenerationLayer>>,
    // Keep shutdown waiting through all parks and until admission is released.
    tracked: Arc<TaskTrackerToken>,
}

/// One dependency registration sends at most one completion.
pub(crate) struct GenerationDependency(Weak<GenerationLayer>);

impl GenerationDependency {
    /// Checks liveness under a holder or light-gate lock without acquiring ownership.
    pub(crate) fn is_live(&self) -> bool {
        self.0.strong_count() != 0
    }

    pub(crate) fn task(&self) -> Option<Arc<ChunkGenerationTask>> {
        let task = self.0.upgrade()?.task.upgrade()?;
        (!task.is_cancelled()).then_some(task)
    }

    pub(crate) fn with_task(self, run: impl FnOnce(&Arc<ChunkGenerationTask>, Self)) {
        let Some(layer) = self.0.upgrade() else {
            return;
        };
        if let Some(task) = layer.task.upgrade()
            && !task.is_cancelled()
        {
            // Hold the admission token until the retry can transfer work to a producer.
            if catch_unwind(AssertUnwindSafe(|| run(&task, self))).is_err() {
                log::error!("Chunk generation light retry panicked at {:?}", task.pos);
                task.cancel();
            }
        }
        drop(layer);
    }

    pub(crate) fn complete(self, result: Result<(), ChunkStepError>) {
        if let Some(layer) = self.0.upgrade() {
            layer.complete(result);
        }
    }
}

pub(super) struct GenerationLayer {
    task: Weak<ChunkGenerationTask>,
    remaining: AtomicUsize,
    failure: AtomicU8,
    load_error: SyncMutex<Option<Arc<io::Error>>>,
    _tracked: Arc<TaskTrackerToken>,
}

impl GenerationLayer {
    pub(super) fn new(
        task: Weak<ChunkGenerationTask>,
        tracked: Arc<TaskTrackerToken>,
    ) -> Arc<Self> {
        Arc::new(Self {
            task,
            // Hold one count until the entire layer has registered its steps.
            remaining: AtomicUsize::new(1),
            failure: AtomicU8::new(LAYER_OK),
            load_error: SyncMutex::new(None),
            _tracked: tracked,
        })
    }

    pub(super) fn register_dependency(self: &Arc<Self>) -> GenerationDependency {
        self.remaining.fetch_add(1, Ordering::Relaxed);
        GenerationDependency(Arc::downgrade(self))
    }

    fn finish_registration(&self) {
        self.remaining.fetch_sub(1, Ordering::AcqRel);
    }

    #[cfg(test)]
    pub(super) fn has_no_dependencies(&self) -> bool {
        self.remaining.load(Ordering::Acquire) == 1
    }

    fn complete(self: &Arc<Self>, result: Result<(), ChunkStepError>) {
        let wake_early = match result {
            Ok(()) => false,
            Err(ChunkStepError::Unavailable) => {
                self.failure.fetch_max(LAYER_UNAVAILABLE, Ordering::Release);
                false
            }
            Err(ChunkStepError::Load(error)) => {
                self.load_error.lock().get_or_insert(error);
                self.failure.store(LAYER_LOAD_ERROR, Ordering::Release);
                true
            }
        };
        let completed = self.remaining.fetch_sub(1, Ordering::AcqRel) == 1;
        if (completed || wake_early)
            && let Some(task) = self.task.upgrade()
        {
            task.wake_driver(Some(self));
        }
    }

    fn is_pending(&self) -> bool {
        self.remaining.load(Ordering::Acquire) != 0
            && self.failure.load(Ordering::Acquire) != LAYER_LOAD_ERROR
    }

    fn result(&self) -> Option<Result<(), ChunkStepError>> {
        let remaining = self.remaining.load(Ordering::Acquire);
        match self.failure.load(Ordering::Acquire) {
            LAYER_LOAD_ERROR => {
                let error = self.load_error.lock();
                let Some(error) = &*error else {
                    unreachable!("a failed load must record its error before notification");
                };
                Some(Err(ChunkStepError::Load(Arc::clone(error))))
            }
            _ if remaining != 0 => None,
            LAYER_UNAVAILABLE => Some(Err(ChunkStepError::Unavailable)),
            _ => Some(Ok(())),
        }
    }
}

impl ChunkGenerationTask {
    /// Installs the tracker token before the first job is visible to a worker.
    pub(crate) fn admit(&self, tracker: TaskTrackerToken) {
        let mut state = self.driver.lock();
        debug_assert!(matches!(*state, DriverState::Pending));
        *state = DriverState::Queued(DriverWork {
            scheduled_status: None,
            layer: None,
            tracked: Arc::new(tracker),
        });
    }

    pub(crate) fn enqueue_driver(self: &Arc<Self>) {
        let task = Arc::clone(self);
        self.thread_pool.spawn_fifo(move || task.run_ready());
    }

    pub(super) fn wake_driver(self: &Arc<Self>, completed_layer: Option<&Arc<GenerationLayer>>) {
        {
            let mut state = self.driver.lock();
            let DriverState::Waiting(work) = &*state else {
                return;
            };
            if completed_layer.is_some_and(|completed| {
                work.layer
                    .as_ref()
                    .is_none_or(|waiting| !Arc::ptr_eq(waiting, completed))
            }) {
                return;
            }
            let DriverState::Waiting(work) = mem::replace(&mut *state, DriverState::Running) else {
                unreachable!("waiting state was checked under the driver lock");
            };
            *state = DriverState::Queued(work);
        }
        self.enqueue_driver();
    }

    fn run_ready(self: Arc<Self>) {
        let DriverState::Queued(mut work) =
            mem::replace(&mut *self.driver.lock(), DriverState::Running)
        else {
            unreachable!("only a queued driver can run");
        };

        loop {
            match catch_unwind(AssertUnwindSafe(|| self.run_until_wait(&mut work))) {
                Ok(true) => {
                    let mut state = self.driver.lock();
                    // A completion or cancellation can arrive before we park.
                    // Both update their state before taking this same lock to wake us.
                    if self.is_cancelled()
                        || work.layer.as_ref().is_none_or(|layer| !layer.is_pending())
                    {
                        continue;
                    }
                    *state = DriverState::Waiting(work);
                    return;
                }
                Ok(false) => break,
                Err(_) => {
                    log::error!("Chunk generation driver panicked at {:?}", self.pos);
                    break;
                }
            }
        }

        *self.driver.lock() = DriverState::Finished;
        self.chunk_map.finish_generation_task(&self);
        drop(work.layer.take());
        drop(self);
        drop(work);
    }

    /// Advances every immediately runnable layer and reports whether to park.
    fn run_until_wait(self: &Arc<Self>, work: &mut DriverWork) -> bool {
        while !self.is_cancelled() {
            if let Some(layer) = &work.layer {
                match layer.result() {
                    None => return true,
                    Some(Err(ChunkStepError::Load(error))) => {
                        self.center_holder.record_generation_load_error(self, error);
                        return false;
                    }
                    Some(Err(ChunkStepError::Unavailable)) => {
                        self.cancel();
                        return false;
                    }
                    Some(Ok(())) => work.layer = None,
                }
            }

            if work.scheduled_status == Some(self.target_status) {
                return false;
            }

            let layer = GenerationLayer::new(Arc::downgrade(self), Arc::clone(&work.tracked));
            work.scheduled_status = Some(self.schedule_next_layer(work.scheduled_status, &layer));
            layer.finish_registration();
            work.layer = Some(layer);
        }

        false
    }
}

#[cfg(test)]
mod tests {
    use tokio_util::task::TaskTracker;

    use super::*;

    #[test]
    fn a_completion_during_registration_does_not_finish_the_layer() {
        let layer = GenerationLayer::new(Weak::new(), Arc::new(TaskTracker::new().token()));
        layer.register_dependency().complete(Ok(()));
        assert!(layer.result().is_none());

        let last = layer.register_dependency();
        layer.finish_registration();
        assert!(layer.result().is_none());
        last.complete(Ok(()));
        assert!(matches!(layer.result(), Some(Ok(()))));
    }
}
