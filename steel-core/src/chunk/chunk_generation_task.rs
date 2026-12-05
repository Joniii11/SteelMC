//! `ChunkGenerationTask` handles the generation process for chunks.
use std::{
    cmp::max,
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use rayon::ThreadPool;
use steel_utils::{ChunkPos, locks::SyncMutex};

use crate::chunk::{
    chunk_holder::ChunkHolder,
    chunk_map::ChunkMap,
    chunk_pyramid::{GENERATION_PYRAMID, LOADING_PYRAMID},
    status::ChunkStatus,
};

mod driver;

pub(crate) use driver::GenerationDependency;
use driver::{DriverState, GenerationLayer};

/// A pre-filled 2D cache of elements.
pub struct StaticCache2D<T> {
    min_x: i32,
    min_z: i32,
    size: i32,
    /// Cache stored in row-major order (Z-then-X).
    cache: Vec<T>,
    /// Releases the save pins through the existing entries before they are dropped.
    release_save_dependencies: Option<fn(&[T])>,
}

impl<T> StaticCache2D<T> {
    /// Creates a `StaticCache2D` by populating it via a factory.
    pub fn create<F>(center_x: i32, center_z: i32, radius: i32, factory: F) -> Self
    where
        F: Fn(i32, i32) -> T,
    {
        let size = radius * 2 + 1;
        let min_x = center_x - radius;
        let min_z = center_z - radius;
        let cap = (size * size) as usize;
        let size_usize = size as usize;

        let cache: Vec<T> = (0..cap)
            .map(|index| {
                let x_offset = (index % size_usize) as i32;
                let z_offset = (index / size_usize) as i32;
                factory(min_x + x_offset, min_z + z_offset)
            })
            .collect();

        Self {
            min_x,
            min_z,
            size,
            cache,
            release_save_dependencies: None,
        }
    }

    /// Gets a reference to an element by world coordinates.
    ///
    /// # Panics
    /// Panics if coordinates are out of bounds.
    #[must_use]
    pub fn get(&self, x: i32, z: i32) -> &T {
        let Some(value) = self.try_get(x, z) else {
            panic!(
                "Out of bounds: ({x}, {z}) vs [({}, {}) to ({}, {})]",
                self.min_x,
                self.min_z,
                self.min_x + self.size - 1,
                self.min_z + self.size - 1
            );
        };
        value
    }

    /// Gets a reference to an element by world coordinates.
    #[must_use]
    pub fn try_get(&self, x: i32, z: i32) -> Option<&T> {
        let rel_x = x - self.min_x;
        let rel_z = z - self.min_z;

        if rel_x >= 0 && rel_x < self.size && rel_z >= 0 && rel_z < self.size {
            let index = (rel_z * self.size + rel_x) as usize;
            self.cache.get(index)
        } else {
            None
        }
    }
}

impl<T> Drop for StaticCache2D<T> {
    fn drop(&mut self) {
        if let Some(release) = self.release_save_dependencies {
            release(&self.cache);
        }
    }
}

impl StaticCache2D<Arc<ChunkHolder>> {
    fn create_for_generation(
        center_x: i32,
        center_z: i32,
        radius: i32,
        factory: impl Fn(i32, i32) -> Arc<ChunkHolder>,
    ) -> Self {
        let mut cache = Self::create(center_x, center_z, radius, factory);
        for holder in &cache.cache {
            holder.retain_save_dependency();
        }
        cache.release_save_dependencies = Some(|holders| {
            for holder in holders {
                holder.release_save_dependency();
            }
        });
        cache
    }
}

/// Why a scheduled chunk step did not complete.
#[derive(Debug, thiserror::Error)]
pub enum ChunkStepError {
    /// The step was cancelled or its status could not be reached.
    #[error("chunk step unavailable")]
    Unavailable,
    /// Loading the chunk from storage failed.
    #[error(transparent)]
    Load(Arc<io::Error>),
}

/// A pinned future representing a neighbor's readiness.
pub type NeighborReady = Pin<Box<dyn Future<Output = Result<(), ChunkStepError>> + Send + Sync>>;

/// A task responsible for driving a chunk to a target status.
///
/// It works in form of layers. Imagine a pyramid, to get to the top you first need to generate the base layer. And so on.
/// This works in the same way but with chunk dependencies.
///
/// This is achieved using the Generation Pyramid and Loading Pyramid.
///
/// To make sure a chunk is only put through a stage once it uses an atomic with a CAS operation. Loading Pyramid must also be advanced with noop functions so this atomic can be driven forward.
pub struct ChunkGenerationTask {
    /// The chunk map associated with this task.
    pub chunk_map: Arc<ChunkMap>,
    /// The chunk position.
    pub pos: ChunkPos,
    /// The target generation status.
    pub target_status: ChunkStatus,
    /// Cheap cancellation flag for scheduler-side filtering.
    cancelled: AtomicBool,
    driver: SyncMutex<DriverState>,
    /// Cache of required chunks.
    pub cache: Arc<StaticCache2D<Arc<ChunkHolder>>>,
    /// Holder for the chunk this task is targeting.
    pub center_holder: Arc<ChunkHolder>,
    /// Whether generation is required for this task.
    pub needs_generation: AtomicBool,
    /// The thread pool to use for generation.
    pub thread_pool: Arc<ThreadPool>,
}

impl ChunkGenerationTask {
    /// Creates a new generation task.
    #[must_use]
    #[inline]
    #[expect(
        clippy::missing_panics_doc,
        reason = "panic is unreachable: ThreadPoolBuilder::build only fails on OS thread errors"
    )]
    pub fn new(
        pos: ChunkPos,
        target_status: ChunkStatus,
        chunk_map: Arc<ChunkMap>,
        thread_pool: Arc<ThreadPool>,
    ) -> Self {
        let worst_case_radius = GENERATION_PYRAMID
            .get_step_to(target_status)
            .accumulated_dependencies
            .get_radius_of(ChunkStatus::Empty) as i32;

        let cache =
            StaticCache2D::create_for_generation(pos.0.x, pos.0.y, worst_case_radius, |x, y| {
                chunk_map
                    .chunks
                    .read_sync(&ChunkPos::new(x, y), |_, chunk_holder| {
                        Arc::clone(chunk_holder)
                    })
                    .expect(
                        "update_chunk_level installs a holder for every position granted a \
                     loading level before its neighbors can be scheduled",
                    )
            });
        let center_holder = Arc::clone(cache.get(pos.0.x, pos.0.y));

        Self {
            chunk_map,
            pos,
            target_status,
            cancelled: AtomicBool::new(false),
            driver: SyncMutex::new(DriverState::Pending),
            cache: Arc::new(cache),
            center_holder,
            needs_generation: AtomicBool::new(true),
            thread_pool,
        }
    }

    /// Marks the task cancelled and wakes it if it is waiting on a layer.
    pub fn cancel(self: &Arc<Self>) {
        if !self.cancelled.swap(true, Ordering::AcqRel) {
            self.wake_driver(None);
        }
    }

    /// Returns whether this task has been explicitly cancelled.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Returns the holder for the chunk this task is targeting.
    pub(crate) const fn center_holder(&self) -> &Arc<ChunkHolder> {
        &self.center_holder
    }

    fn schedule_layer(
        self: &Arc<Self>,
        status: ChunkStatus,
        needs_generation: bool,
        layer: &Arc<GenerationLayer>,
    ) {
        let radius = self.get_radius_for_layer(status, needs_generation);
        let skip_published = !matches!(status, ChunkStatus::Light | ChunkStatus::Full);
        // This for loop is inclusive, so if the radius is 0, we will only schedule the center chunk.
        for x in (self.pos.0.x - radius)..=(self.pos.0.x + radius) {
            for y in (self.pos.0.y - radius)..=(self.pos.0.y + radius) {
                if self.is_cancelled() {
                    return;
                }

                let chunk_holder = self.cache.get(x, y);
                let pyramid = if chunk_holder.has_published_status(status) {
                    if skip_published {
                        if chunk_holder.is_status_disallowed(status) {
                            self.cancel();
                            return;
                        }
                        continue;
                    }
                    LOADING_PYRAMID
                } else {
                    assert!(
                        needs_generation,
                        "Generation required but not expected for chunk load"
                    );
                    GENERATION_PYRAMID
                };

                if !chunk_holder.apply_generation_step(
                    pyramid.get_step_to(status),
                    self,
                    layer.register_dependency(),
                ) {
                    self.cancel();
                    return;
                }
            }
        }
    }

    const fn get_radius_for_layer(&self, status: ChunkStatus, needs_generation: bool) -> i32 {
        let pyramid = if needs_generation {
            &GENERATION_PYRAMID
        } else {
            &LOADING_PYRAMID
        };

        pyramid
            .get_step_to(self.target_status)
            .get_accumulated_radius_of(status) as i32
    }

    /// Schedules the next layer of generation dependencies.
    ///
    /// # Panics
    /// Panics if the schedule is invalid.
    fn schedule_next_layer(
        self: &Arc<Self>,
        scheduled_status: Option<ChunkStatus>,
        layer: &Arc<GenerationLayer>,
    ) -> ChunkStatus {
        let status_to_schedule = match scheduled_status {
            None => ChunkStatus::Empty,
            Some(ChunkStatus::Empty)
                if !self.needs_generation.load(Ordering::Relaxed)
                    && !self.can_load_without_generation() =>
            {
                self.needs_generation.store(true, Ordering::Relaxed);
                ChunkStatus::Empty
            }
            Some(status) => {
                let Some(next) = status.next() else {
                    panic!("No next generation status after {status:?}");
                };

                next
            }
        };

        self.schedule_layer(
            status_to_schedule,
            self.needs_generation.load(Ordering::Relaxed),
            layer,
        );
        status_to_schedule
    }

    fn can_load_without_generation(&self) -> bool {
        if self.target_status == ChunkStatus::Empty {
            return true;
        }
        let center = self.cache.get(self.pos.0.x, self.pos.0.y);
        let highest_generated_status = center.published_status();

        if let Some(highest_status) = highest_generated_status {
            if highest_status < self.target_status {
                return false;
            }

            let dependencies = &LOADING_PYRAMID
                .get_step_to(self.target_status)
                .accumulated_dependencies;
            let range = dependencies.get_radius() as i32;

            for x in (self.pos.0.x - range)..=(self.pos.0.x + range) {
                for z in (self.pos.0.y - range)..=(self.pos.0.y + range) {
                    let distance = max((self.pos.0.x - x).abs(), (self.pos.0.y - z).abs()) as usize;
                    if let Some(required_status) = dependencies.get(distance) {
                        let neighbor = self.cache.get(x, z);
                        let published = neighbor.published_status();
                        if published < Some(required_status) {
                            return false;
                        }
                    }
                }
            }
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{ChunkGenerationTask, ChunkPos, ChunkStatus, GenerationLayer};
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};

    #[test]
    fn published_dependency_observes_ticket_permission() {
        let fixture = fresh_test_world("published_generation_dependency");
        let chunk_map = &fixture.world.chunk_map;
        chunk_map.stop_generation_refill_loop();
        let pos = ChunkPos::new(0, 0);
        let holder = insert_ready_full_chunk(&fixture.world, pos);
        let task = Arc::new(ChunkGenerationTask::new(
            pos,
            ChunkStatus::Empty,
            Arc::clone(chunk_map),
            Arc::clone(&chunk_map.generation_pool),
        ));
        let layer = GenerationLayer::new(
            Arc::downgrade(&task),
            Arc::new(chunk_map.task_tracker.token()),
        );
        task.schedule_layer(ChunkStatus::Empty, true, &layer);
        assert!(
            layer.has_no_dependencies(),
            "published status needs no waiter"
        );
        assert!(!task.is_cancelled());

        holder.update_highest_allowed_status(None);
        task.schedule_layer(ChunkStatus::Empty, true, &layer);
        assert!(
            task.is_cancelled(),
            "revoked dependency must cancel the task"
        );
        assert!(layer.has_no_dependencies());

        drop(layer);
        chunk_map.stop_generation_refill_loop();
        chunk_map.task_tracker.close();
        chunk_map
            .chunk_runtime
            .block_on(chunk_map.task_tracker.wait());
    }
}
