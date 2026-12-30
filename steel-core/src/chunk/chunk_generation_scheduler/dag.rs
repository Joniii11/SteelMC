use std::{collections::BTreeSet, io, mem, sync::Arc};

use smallvec::SmallVec;

use steel_utils::ChunkPos;

use super::features::{FeatureLayers, MAX_FEATURE_LAYER_CHUNKS, MAX_FEATURE_LAYER_RADIUS};
use super::tile::{
    ChunkNode, LoadFocus, LoadPriorities, MAX_DEPENDENCY_RADIUS, ReadyStep, RegionTile,
    RegionTiles, Ring, chebyshev_distance, dependency_radius, local_index,
};
use crate::chunk::{
    chunk_holder::{ChunkHolder, ChunkSaveDependency},
    chunk_holder_cache::ChunkHolderCache,
    light::{LightWorkWindowGate, LightWorkWindowReservation},
    status::ChunkStatus,
};

/// Ties a running job to the node it was claimed for and keeps its holder pinned.
pub(super) struct JobClaim {
    id: u64,
    dependency: ChunkSaveDependency,
}

impl JobClaim {
    pub(super) const fn holder(&self) -> &Arc<ChunkHolder> {
        self.dependency.holder()
    }
}

/// One generation step with everything a worker needs to run it.
pub(crate) struct DispatchedJob {
    pub(super) claim: JobClaim,
    pub(super) status: ChunkStatus,
    pub(super) target_status: ChunkStatus,
    pub(super) cache: Arc<ChunkHolderCache>,
    pub(super) light_reservation: Option<LightWorkWindowReservation>,
}

/// A job that ran, whether or not it advanced its chunk.
///
/// The holder's published status is the record of progress; only load failures need reporting.
pub(super) struct FinishedJob {
    pub(super) claim: JobClaim,
    pub(super) result: Result<(), Arc<io::Error>>,
}

/// Steps whose dependencies are complete.
///
/// Light steps queue separately because they also need the light work-window gate.
#[derive(Default)]
struct ReadyQueues {
    steps: BTreeSet<ReadyStep>,
    load_priorities: LoadPriorities,
    changed_loads: Vec<ReadyStep>,
    light: BTreeSet<ReadyStep>,
    /// Every queued Light step overlaps an active window, so workers need not retry yet.
    light_blocked: bool,
}

impl ReadyQueues {
    fn step(&self, pos: ChunkPos, status: ChunkStatus, holder: &ChunkHolder) -> ReadyStep {
        ReadyStep::new(pos, status, holder.load_level(), holder.simulation_level())
            .with_load_priority(&self.load_priorities)
    }

    /// Returns whether a Features step just became ready.
    fn enqueue_if_ready(&mut self, tile: &mut RegionTile, pos: ChunkPos) -> bool {
        let index = local_index(pos);
        let Some(status) = tile.node(index).and_then(ChunkNode::next_runnable_status) else {
            return false;
        };

        if !tile.dependencies_satisfied(index, status) {
            return false;
        }

        let Some(node) = tile.node_mut(index) else {
            return false;
        };

        if node.queued.is_some() {
            return false;
        }

        let step = self.step(pos, status, &node.holder);
        if status == ChunkStatus::Light {
            self.light.insert(step);
            self.light_blocked = false;
        } else if status != ChunkStatus::Features {
            self.steps.insert(step);
        }

        node.queued = Some(step);
        status == ChunkStatus::Features
    }

    fn dequeue(&mut self, node: &mut ChunkNode) {
        let Some(step) = node.queued.take() else {
            return;
        };
        if step.status() == ChunkStatus::Light {
            self.light.remove(&step);
        } else if step.status() != ChunkStatus::Features {
            self.steps.remove(&step);
        }
    }

    const fn available(&self) -> usize {
        let light = if self.light_blocked {
            0
        } else {
            self.light.len()
        };
        self.steps.len() + light
    }
}

/// Scheduler state behind [`super::ChunkGenerationScheduler`]'s lock.
pub(super) struct DagState {
    tiles: RegionTiles,
    ready: ReadyQueues,
    feature_layers: FeatureLayers,
    /// Jobs whose chunk was unregistered while they ran. If the same holder is registered
    /// again it takes its job back instead of starting a second one.
    detached_jobs: Vec<(u64, Arc<ChunkHolder>)>,
    next_job_id: u64,
    pub(super) active_workers: usize,
    in_flight_jobs: usize,
    /// Number of nodes with a load error, to skip error searches in the usual case of none.
    failed_loads: usize,
    pub(super) stopped: bool,
}

impl DagState {
    pub(super) fn new() -> Self {
        Self {
            tiles: RegionTiles::default(),
            ready: ReadyQueues::default(),
            feature_layers: FeatureLayers::default(),
            detached_jobs: Vec::new(),
            next_job_id: 0,
            active_workers: 0,
            in_flight_jobs: 0,
            failed_loads: 0,
            stopped: false,
        }
    }

    /// Adds `holder` or updates its target, returning whether it still has work to do.
    pub(super) fn register(
        &mut self,
        pos: ChunkPos,
        holder: &Arc<ChunkHolder>,
        target_status: ChunkStatus,
    ) -> bool {
        let detached_job = self.reclaim_detached_job(holder);
        let tile = self.tiles.tile_or_insert(pos);
        let index = local_index(pos);
        let previous_target = if let Some(node) = tile.node_mut(index) {
            debug_assert!(
                Arc::ptr_eq(&node.holder, holder),
                "active DAG node replaced without unregistering previous holder"
            );

            // Moving a view changes levels across the whole structure-start halo.
            // A level change need not remove and reinsert an identical pending load.
            if self.failed_loads == 0
                && node.target_status == target_status
                && node.published_status == holder.published_status()
            {
                if !node.has_unfinished_work() {
                    return false;
                }
                if let Some(step) = node.queued
                    && step.status() == ChunkStatus::Empty
                    && node.next_runnable_status() == Some(ChunkStatus::Empty)
                    && step == self.ready.step(pos, ChunkStatus::Empty, holder)
                {
                    return true;
                }
            }

            self.ready.dequeue(node);

            if node.target_status != target_status {
                self.feature_layers.cancel_active(pos);
            }

            Some(mem::replace(&mut node.target_status, target_status))
        } else {
            tile.insert_node(
                index,
                ChunkNode::new(Arc::clone(holder), target_status, detached_job),
            );

            None
        };

        self.retry_failed_loads(pos, target_status);
        // An error left over from the previous target may come from outside the new radius.
        holder.clear_generation_load_error();
        let refresh_layer = target_status >= ChunkStatus::Features
            || previous_target >= Some(ChunkStatus::Features);
        self.sync_progress(pos, refresh_layer);
        self.tiles
            .node(pos)
            .is_some_and(ChunkNode::has_unfinished_work)
    }

    /// Removes a chunk and its ring contributions.
    pub(super) fn unregister(&mut self, pos: ChunkPos) {
        let Some(mut node) = self.tiles.take_node(pos) else {
            return;
        };
        self.ready.dequeue(&mut node);
        if let Some(layer) = node.queued_feature_layer.take() {
            self.feature_layers.remove(&mut self.tiles, layer);
        }
        self.feature_layers.cancel_active(pos);

        let mut changed_features = SmallVec::<[ChunkPos; MAX_FEATURE_LAYER_CHUNKS]>::new();
        for ring in Ring::ALL {
            if node.contributed_rings & ring.bit() == 0 {
                continue;
            }
            self.tiles
                .remove_ring_contribution(pos, ring, |neighbor, affected| {
                    if neighbor
                        .queued
                        .is_some_and(|step| ring.is_required_by(step.status()))
                    {
                        if neighbor
                            .queued
                            .is_some_and(|step| step.status() == ChunkStatus::Features)
                        {
                            changed_features.push(affected);
                        }

                        self.ready.dequeue(neighbor);
                    }
                });
        }

        if node.target_status >= ChunkStatus::Features {
            changed_features.push(pos);
        }

        for changed in changed_features {
            self.feature_layers.refresh_around(&mut self.tiles, changed);
        }

        if let Some(job_id) = node.in_flight_job {
            self.detached_jobs.push((job_id, node.holder));
        }
        if node.load_error.is_some() {
            self.failed_loads -= 1;
            self.refresh_dependent_load_errors(pos);
            self.refresh_feature_layers_after_load_error(pos);
        }
    }

    /// Only changed load keys need reinserting. The tile and queue must retain
    /// the same key so promotion or removal can still dequeue the step.
    pub(super) fn set_loading_centers(&mut self, centers: &[LoadFocus], view: u8) {
        let ready = &mut self.ready;
        if !ready.load_priorities.update(centers, view) {
            return;
        }
        ready.steps.retain(|step| {
            let updated = step.with_load_priority(&ready.load_priorities);
            if updated == *step {
                return true;
            }
            if let Some(node) = self.tiles.node_mut(step.pos()) {
                node.queued = Some(updated);
                ready.changed_loads.push(updated);
            }
            false
        });
        ready.steps.extend(ready.changed_loads.drain(..));
    }

    /// Requeues a waiting step under the holder's current ticket levels.
    pub(super) fn refresh_priority(&mut self, pos: ChunkPos) {
        let Some(tile) = self.tiles.tile_mut(pos) else {
            return;
        };
        let Some(node) = tile.node_mut(local_index(pos)) else {
            return;
        };
        if let Some(layer) = &mut node.queued_feature_layer {
            self.feature_layers
                .refresh_priority(layer, node.holder.simulation_level());
        }
        if node.queued.is_some() {
            self.ready.dequeue(node);
            self.ready.enqueue_if_ready(tile, pos);
        }
    }

    pub(super) const fn set_feature_layers_deferred(&mut self, deferred: bool) {
        self.feature_layers.deferred = deferred;
    }

    /// Lets workers try queued Light steps again after a work window was released.
    pub(super) const fn unblock_light(&mut self) {
        self.ready.light_blocked = false;
    }

    /// Returns whether unfinished generation still depends on the chunk at `pos`.
    pub(super) fn is_generation_dependency(&self, pos: ChunkPos) -> bool {
        !self.stopped
            && self
                .tiles
                .nodes_within(pos, MAX_DEPENDENCY_RADIUS)
                .any(|(dependent, node)| {
                    node.has_unfinished_work()
                        && chebyshev_distance(dependent, pos)
                            <= dependency_radius(node.target_status)
                        && (self.failed_loads == 0 || node.holder.generation_load_error().is_none())
                })
    }

    /// Records what the holder has published and queues its next step if that is ready.
    fn sync_progress(&mut self, pos: ChunkPos, refresh_layer: bool) {
        let Some(node) = self.tiles.node_mut(pos) else {
            return;
        };

        let had_features = node.published_status >= Some(ChunkStatus::Features);
        let was_unfinished = node.has_unfinished_work();

        node.published_status = node.holder.published_status();

        // No adjoining origin can reach Features before this center has Terrain.
        let refresh_layer = refresh_layer && node.published_status >= Some(ChunkStatus::Terrain);
        let published_features =
            !had_features && node.published_status >= Some(ChunkStatus::Features);
        let completed_target = was_unfinished
            && !node.has_unfinished_work()
            && node.target_status >= ChunkStatus::Features;

        let added_rings = Ring::mask_for_status(node.published_status) & !node.contributed_rings;
        node.contributed_rings |= added_rings;

        let mut changed_features = SmallVec::<[ChunkPos; MAX_FEATURE_LAYER_CHUNKS]>::new();
        for ring in Ring::ALL {
            if added_rings & ring.bit() != 0 {
                self.tiles
                    .add_ring_contribution(pos, ring, |tile, completed| {
                        if self.ready.enqueue_if_ready(tile, completed) {
                            changed_features.push(completed);
                        }
                    });
            }
        }

        let ready_for_features = self
            .tiles
            .tile_mut(pos)
            .is_some_and(|tile| self.ready.enqueue_if_ready(tile, pos));

        if ready_for_features || published_features || completed_target || refresh_layer {
            changed_features.push(pos);
        }

        for changed in changed_features {
            self.feature_layers.refresh_around(&mut self.tiles, changed);
        }
    }

    pub(super) fn pop_next_job(
        &mut self,
        light_gate: &Arc<LightWorkWindowGate>,
    ) -> Option<DispatchedJob> {
        if self.stopped {
            return None;
        }
        if let Some(job) = self.pop_light_job(light_gate) {
            return Some(job);
        }

        loop {
            let feature = self.feature_layers.peek(&mut self.tiles);
            if let Some((priority, step)) = feature
                && self
                    .ready
                    .steps
                    .first()
                    .is_none_or(|normal| priority < *normal)
            {
                if let Some(job) = self.claim_job(step, None) {
                    self.feature_layers.claim(&mut self.tiles, job.claim.id);
                    return Some(job);
                }

                self.feature_layers
                    .refresh_around(&mut self.tiles, step.pos());
            } else {
                let step = self.ready.steps.pop_first()?;
                if let Some(job) = self.claim_job(step, None) {
                    return Some(job);
                }
            }
        }
    }

    fn pop_light_job(&mut self, light_gate: &Arc<LightWorkWindowGate>) -> Option<DispatchedJob> {
        while !self.ready.light_blocked && !self.ready.light.is_empty() {
            let candidates = self.ready.light.iter().map(|step| (step.pos(), *step));
            let Some((reservation, step)) = light_gate.try_reserve_first(candidates) else {
                self.ready.light_blocked = true;
                return None;
            };
            self.ready.light.remove(&step);
            if let Some(job) = self.claim_job(step, Some(reservation)) {
                return Some(job);
            }
        }
        None
    }

    /// Turns a step taken from the queue into a job, or drops it if it is no longer runnable.
    ///
    /// Ticket changes lower a holder's allowed status before they reach the scheduler, so a
    /// queued step can be stale. Registering the holder queues it again when needed.
    fn claim_job(
        &mut self,
        step: ReadyStep,
        light_reservation: Option<LightWorkWindowReservation>,
    ) -> Option<DispatchedJob> {
        let pos = step.pos();
        let status = step.status();
        let node = self.tiles.node_mut(pos)?;
        node.queued = None;
        if node.next_runnable_status() != Some(status) {
            return None;
        }
        let dependency = node.holder.add_save_dependency();
        let target_status = node.target_status;
        let cache = self
            .tiles
            .build_step_cache(pos, status, dependency.holder())?;

        let id = self.next_job_id;
        self.next_job_id += 1;
        self.tiles.node_mut(pos)?.in_flight_job = Some(id);
        self.in_flight_jobs += 1;

        Some(DispatchedJob {
            claim: JobClaim { id, dependency },
            status,
            target_status,
            cache,
            light_reservation,
        })
    }

    /// Records a finished job and queues whatever its progress made runnable.
    pub(super) fn finish_job(&mut self, job: &FinishedJob) {
        self.in_flight_jobs -= 1;

        let holder = job.claim.holder();
        let pos = holder.get_pos();
        let Some(node) = self
            .tiles
            .node_mut(pos)
            .filter(|node| node.in_flight_job == Some(job.claim.id))
        else {
            self.detached_jobs.retain(|(id, _)| *id != job.claim.id);
            self.feature_layers.finish(&mut self.tiles, job.claim.id);
            return;
        };
        node.in_flight_job = None;

        match &job.result {
            Ok(()) => self.sync_progress(pos, false),
            Err(error) => {
                node.load_error = Some(Arc::clone(error));
                holder.record_generation_load_error(Arc::clone(error));
                self.failed_loads += 1;
                self.propagate_load_error(pos, error);
                self.refresh_feature_layers_after_load_error(pos);
            }
        }
        self.feature_layers.finish(&mut self.tiles, job.claim.id);
    }

    fn reclaim_detached_job(&mut self, holder: &Arc<ChunkHolder>) -> Option<u64> {
        let index = self
            .detached_jobs
            .iter()
            .position(|(_, detached)| Arc::ptr_eq(detached, holder))?;
        Some(self.detached_jobs.swap_remove(index).0)
    }

    /// Gives failed loads that `target_status` at `pos` depends on another attempt.
    pub(super) fn retry_failed_loads(&mut self, pos: ChunkPos, target_status: ChunkStatus) {
        if self.failed_loads == 0 {
            return;
        }
        let failed = self
            .tiles
            .nodes_within(pos, dependency_radius(target_status))
            .filter(|(_, node)| node.load_error.is_some())
            .map(|(failed, _)| failed)
            .collect::<Vec<_>>();
        self.failed_loads -= failed.len();
        for &failed_pos in &failed {
            if let Some(node) = self.tiles.node_mut(failed_pos) {
                node.load_error = None;
            }
        }
        for failed_pos in failed {
            self.refresh_dependent_load_errors(failed_pos);
            self.sync_progress(failed_pos, false);
            self.refresh_feature_layers_after_load_error(failed_pos);
        }
    }

    fn refresh_feature_layers_after_load_error(&mut self, pos: ChunkPos) {
        let affected = self
            .tiles
            .nodes_within(pos, MAX_DEPENDENCY_RADIUS + MAX_FEATURE_LAYER_RADIUS)
            .filter(|(_, node)| node.target_status >= ChunkStatus::Features)
            .map(|(pos, _)| pos)
            .collect::<Vec<_>>();

        for affected in affected {
            self.feature_layers
                .refresh_around(&mut self.tiles, affected);
        }
    }

    /// Reports a failed load to every chunk that cannot finish without it.
    fn propagate_load_error(&self, failed_pos: ChunkPos, error: &Arc<io::Error>) {
        for (pos, node) in self.tiles.nodes_within(failed_pos, MAX_DEPENDENCY_RADIUS) {
            if node.has_unfinished_work()
                && chebyshev_distance(pos, failed_pos) <= dependency_radius(node.target_status)
            {
                node.holder.record_generation_load_error(Arc::clone(error));
            }
        }
    }

    /// Recomputes the reported error of chunks that depended on the no longer failed `pos`.
    fn refresh_dependent_load_errors(&self, pos: ChunkPos) {
        for (dependent, node) in self.tiles.nodes_within(pos, MAX_DEPENDENCY_RADIUS) {
            if node.load_error.is_some() {
                continue;
            }
            let remaining = (self.failed_loads > 0 && node.has_unfinished_work())
                .then(|| self.find_load_error(dependent, node.target_status))
                .flatten();
            if let Some(error) = remaining {
                node.holder.record_generation_load_error(error);
            } else {
                node.holder.clear_generation_load_error();
            }
        }
    }

    fn find_load_error(&self, pos: ChunkPos, target: ChunkStatus) -> Option<Arc<io::Error>> {
        self.tiles
            .nodes_within(pos, dependency_radius(target))
            .find_map(|(_, node)| node.load_error.as_ref().map(Arc::clone))
    }

    /// Returns whether a worker could currently claim a job.
    pub(super) const fn has_available_work(&self) -> bool {
        !self.stopped && (self.ready.available() > 0 || self.feature_layers.available() > 0)
    }

    /// Reserves worker slots for available work and returns how many workers to spawn.
    pub(super) fn reserve_workers(&mut self, max_workers: usize) -> usize {
        if !self.has_available_work() {
            return 0;
        }

        let features = self.feature_layers.available();
        let wanted = (self.in_flight_jobs + self.ready.available() + features).min(max_workers);
        let added = wanted.saturating_sub(self.active_workers);

        self.active_workers += added;
        added
    }

    #[cfg(test)]
    pub(super) const fn tiles(&self) -> &RegionTiles {
        &self.tiles
    }
}
