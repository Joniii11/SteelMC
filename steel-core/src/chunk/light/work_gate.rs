//! Scheduling gate for light work cache windows.

use std::{fmt, mem, sync::Arc};

use steel_utils::{ChunkPos, locks::SyncMutex};
use tokio::sync::Notify;

use super::LIGHT_CACHE_RADIUS;

const LIGHT_WORK_CENTER_EXCLUSION_RADIUS: i32 = LIGHT_CACHE_RADIUS * 2;

/// Shared gate used to exclude overlapping light-engine cache windows.
///
/// Light worksets can write light data across a full 5x5 cache window. Two
/// worksets whose windows overlap must therefore not run at the same time:
/// chunk-light status work must publish `ChunkStatus::Light` before overlapping
/// work builds its light cache, and queued light updates must not interleave
/// with either operation.
#[derive(Debug)]
pub(crate) struct LightWorkWindowGate {
    state: SyncMutex<LightWorkWindowState>,
    released: Notify,
}

#[derive(Debug, Default)]
struct LightWorkWindowState {
    active_centers: Vec<ChunkPos>,
    waiting: Vec<WaitingLightWork>,
}

struct WaitingLightWork {
    center: ChunkPos,
    task: Box<dyn LightWorkWaiter>,
}

impl fmt::Debug for WaitingLightWork {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WaitingLightWork")
            .field("center", &self.center)
            .finish_non_exhaustive()
    }
}

/// Generation work that can retry acquiring a light window after release.
pub(crate) trait LightWorkWaiter: Send + 'static {
    /// Returns whether this registration still has a consumer.
    ///
    /// This check runs under the gate lock. It must not acquire locks, and
    /// a registration that becomes inactive must stay inactive.
    fn is_live(&self) -> bool;

    /// Queues a retry after the gate lock has been released.
    fn resume(self: Box<Self>);
}

/// Reservation for one light-engine cache window.
#[derive(Debug)]
pub(crate) struct LightWorkWindowReservation {
    gate: Arc<LightWorkWindowGate>,
    center: ChunkPos,
}

impl LightWorkWindowGate {
    /// Creates an empty light work gate.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            state: SyncMutex::new(LightWorkWindowState::default()),
            released: Notify::new(),
        }
    }

    /// Reserves the radius-2 light cache window centered on `center`.
    pub(crate) async fn reserve_centered(
        self: &Arc<Self>,
        center: ChunkPos,
    ) -> LightWorkWindowReservation {
        loop {
            let released = self.released.notified();
            if let Some(reservation) = self.try_reserve_centered(center) {
                return reservation;
            }
            released.await;
        }
    }

    /// Attempts to reserve the radius-2 light cache window centered on `center`.
    pub(crate) fn try_reserve_centered(
        self: &Arc<Self>,
        center: ChunkPos,
    ) -> Option<LightWorkWindowReservation> {
        self.try_reserve_locked(&mut self.state.lock(), center)
    }

    /// Reserves the window immediately or registers a retry under the same lock.
    pub(crate) fn reserve_or_register<W: LightWorkWaiter>(
        self: &Arc<Self>,
        center: ChunkPos,
        waiter: W,
    ) -> Option<(LightWorkWindowReservation, W)> {
        let mut state = self.state.lock();
        if let Some(reservation) = self.try_reserve_locked(&mut state, center) {
            return Some((reservation, waiter));
        }

        if !waiter.is_live() {
            return None;
        }

        // Reuse a canceled registration's slot if many retries queue behind a
        // single long-lived reservation. Drop the canceled task after unlocking.
        let stale_index = state
            .waiting
            .iter()
            .position(|waiting| !waiting.task.is_live());
        let waiting = WaitingLightWork {
            center,
            task: Box::new(waiter),
        };
        let replaced = if let Some(index) = stale_index {
            Some(mem::replace(&mut state.waiting[index], waiting))
        } else {
            state.waiting.push(waiting);
            None
        };
        drop(state);
        drop(replaced);
        None
    }

    #[cfg(test)]
    pub(crate) fn has_live_waiter(&self, center: ChunkPos) -> bool {
        self.state
            .lock()
            .waiting
            .iter()
            .any(|waiter| waiter.center == center && waiter.task.is_live())
    }

    fn try_reserve_locked(
        self: &Arc<Self>,
        state: &mut LightWorkWindowState,
        center: ChunkPos,
    ) -> Option<LightWorkWindowReservation> {
        if Self::has_overlap(&state.active_centers, center) {
            return None;
        }

        state.active_centers.push(center);
        Some(LightWorkWindowReservation {
            gate: Arc::clone(self),
            center,
        })
    }

    fn has_overlap(active_centers: &[ChunkPos], center: ChunkPos) -> bool {
        active_centers
            .iter()
            .any(|&active| Self::windows_overlap(center, active))
    }

    const fn windows_overlap(left: ChunkPos, right: ChunkPos) -> bool {
        let dx = left.0.x.abs_diff(right.0.x);
        let dz = left.0.y.abs_diff(right.0.y);
        dx <= LIGHT_WORK_CENTER_EXCLUSION_RADIUS as u32
            && dz <= LIGHT_WORK_CENTER_EXCLUSION_RADIUS as u32
    }
}

impl Default for LightWorkWindowGate {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for LightWorkWindowReservation {
    fn drop(&mut self) {
        let ready = {
            let mut state = self.gate.state.lock();
            let LightWorkWindowState {
                active_centers,
                waiting,
            } = &mut *state;
            let index = active_centers
                .iter()
                .position(|&center| center == self.center);
            debug_assert!(
                index.is_some(),
                "light work reservation missing active center"
            );
            let Some(index) = index else {
                return;
            };
            active_centers.swap_remove(index);
            waiting
                .extract_if(.., |waiter| {
                    !waiter.task.is_live()
                        || !LightWorkWindowGate::has_overlap(active_centers, waiter.center)
                })
                .collect::<Vec<_>>()
        };

        self.gate.released.notify_waiters();
        for waiter in ready {
            if waiter.task.is_live() {
                waiter.task.resume();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    use super::*;

    struct Retry {
        gate: Weak<LightWorkWindowGate>,
        canceled: Arc<AtomicBool>,
        resumes: Arc<AtomicUsize>,
    }

    impl LightWorkWaiter for Retry {
        fn is_live(&self) -> bool {
            !self.canceled.load(Ordering::Relaxed)
        }

        fn resume(self: Box<Self>) {
            let gate = self.gate.upgrade().expect("test gate remains alive");
            assert!(
                gate.state.try_lock().is_some(),
                "retry runs outside the gate lock"
            );
            self.resumes.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn overlapping_windows_cannot_be_reserved_together() {
        let gate = Arc::new(LightWorkWindowGate::new());
        let _first = gate
            .try_reserve_centered(ChunkPos::new(0, 0))
            .expect("first light window should reserve");

        assert!(gate.try_reserve_centered(ChunkPos::new(1, 0)).is_none());
        assert!(gate.try_reserve_centered(ChunkPos::new(4, 4)).is_none());
    }

    #[test]
    fn non_overlapping_windows_can_be_reserved_together() {
        let gate = Arc::new(LightWorkWindowGate::new());
        let _first = gate
            .try_reserve_centered(ChunkPos::new(0, 0))
            .expect("first light window should reserve");

        assert!(gate.try_reserve_centered(ChunkPos::new(5, 0)).is_some());
        assert!(gate.try_reserve_centered(ChunkPos::new(0, 5)).is_some());
    }

    #[test]
    fn dropping_reservation_releases_window() {
        let gate = Arc::new(LightWorkWindowGate::new());
        let first = gate
            .try_reserve_centered(ChunkPos::new(0, 0))
            .expect("first light window should reserve");

        assert!(gate.try_reserve_centered(ChunkPos::new(1, 0)).is_none());

        drop(first);
        assert!(gate.try_reserve_centered(ChunkPos::new(1, 0)).is_some());
    }

    #[test]
    fn registered_light_work_retries_after_all_conflicts_release() {
        let gate = Arc::new(LightWorkWindowGate::new());
        let left = gate
            .try_reserve_centered(ChunkPos::new(-LIGHT_WORK_CENTER_EXCLUSION_RADIUS, 0))
            .expect("left light window should reserve");
        let right = gate
            .try_reserve_centered(ChunkPos::new(LIGHT_WORK_CENTER_EXCLUSION_RADIUS, 0))
            .expect("right light window should reserve");
        let register = || {
            let canceled = Arc::new(AtomicBool::new(false));
            let resumes = Arc::new(AtomicUsize::new(0));
            let waiter = Retry {
                gate: Arc::downgrade(&gate),
                canceled: Arc::clone(&canceled),
                resumes: Arc::clone(&resumes),
            };
            assert!(
                gate.reserve_or_register(ChunkPos::new(0, 0), waiter)
                    .is_none()
            );
            (canceled, resumes)
        };
        let (_live, resumes) = register();
        let (canceled, canceled_resumes) = register();
        canceled.store(true, Ordering::Relaxed);

        drop(left);
        assert_eq!(resumes.load(Ordering::Relaxed), 0);
        drop(right);
        assert_eq!(resumes.load(Ordering::Relaxed), 1);
        assert_eq!(canceled_resumes.load(Ordering::Relaxed), 0);
    }
}
