//! A Full request decorates one X-major layer. Neighboring layers can share writers,
//! so their order must include earlier waiting layers as well as running ones.

use std::collections::BTreeSet;

use steel_utils::ChunkPos;

use super::tile::{ReadyStep, RegionTiles, chebyshev_distance};
use crate::chunk::{
    chunk_pyramid::GENERATION_PYRAMID, chunk_ticket_manager::ChunkTicketLevel, status::ChunkStatus,
};

pub(super) const MAX_FEATURE_LAYER_RADIUS: i32 = feature_radius(ChunkStatus::Full);
pub(super) const MAX_FEATURE_LAYER_CHUNKS: usize =
    (2 * MAX_FEATURE_LAYER_RADIUS + 1).pow(2) as usize;

// Entities, ticks and structure starts can be accessed beyond the block write radius.
const FEATURE_CACHE_RADIUS: i32 = GENERATION_PYRAMID
    .get_step_to(ChunkStatus::Features)
    .direct_dependencies
    .get_radius() as i32;

const fn feature_radius(target: ChunkStatus) -> i32 {
    GENERATION_PYRAMID
        .get_step_to(target)
        .get_accumulated_radius_of(ChunkStatus::Features) as i32
}

fn layer_positions(center: ChunkPos, radius: i32) -> impl Iterator<Item = ChunkPos> {
    (center.0.x - radius..=center.0.x + radius).flat_map(move |x| {
        (center.0.y - radius..=center.0.y + radius).map(move |z| ChunkPos::new(x, z))
    })
}

/// Simulation and load select among independent layers. A started layer retains
/// precedence over conflicting arrivals even when its ticket gets weaker.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct FeatureLayer {
    simulation: ChunkTicketLevel,
    level: ChunkTicketLevel,
    order: u64,
    x: i32,
    z: i32,
    radius: i32,
    continuing: bool,
}

impl FeatureLayer {
    const fn center(self) -> ChunkPos {
        ChunkPos::new(self.x, self.z)
    }

    fn precedes(self, other: Self) -> bool {
        (!self.continuing, self.level, self.order) < (!other.continuing, other.level, other.order)
    }

    const fn overlaps(self, other: Self) -> bool {
        chebyshev_distance(self.center(), other.center())
            <= self.radius + other.radius + 2 * FEATURE_CACHE_RADIUS
    }

    fn neighbors(self, tiles: &mut RegionTiles, mut visit: impl FnMut(&mut QueuedLayer)) {
        let search_radius = self.radius + MAX_FEATURE_LAYER_RADIUS + 2 * FEATURE_CACHE_RADIUS;
        tiles.for_each_layer_mut(self.center(), search_radius, |other| {
            if self.overlaps(other.layer) {
                visit(other);
            }
        });
    }
}

/// Each pair of overlapping layers contributes one predecessor to the later layer.
/// Edges are implicit in the tile positions, so no adjacency lists are needed.
pub(super) struct QueuedLayer {
    layer: FeatureLayer,
    predecessors: usize,
}

/// A claim outlives removal of both its center and its individual writer.
struct RunningLayer {
    layer: FeatureLayer,
    job_id: u64,
    cancelled: bool,
}

#[derive(Default)]
pub(super) struct FeatureLayers {
    ready: BTreeSet<FeatureLayer>,
    running: Vec<RunningLayer>,
    next_order: u64,
    pub(super) deferred: bool,
}

impl FeatureLayers {
    pub(super) const fn available(&self) -> usize {
        if self.deferred { 0 } else { self.ready.len() }
    }

    fn enqueue(&mut self, tiles: &mut RegionTiles, layer: FeatureLayer) {
        let mut predecessors = self
            .running
            .iter()
            .filter(|job| layer.overlaps(job.layer))
            .count();
        layer.neighbors(tiles, |other| {
            if other.layer.precedes(layer) {
                predecessors += 1;
            } else {
                if other.predecessors == 0 {
                    self.ready.remove(&other.layer);
                }
                other.predecessors += 1;
            }
        });
        self.queue(tiles, layer, predecessors);
    }

    fn queue(&mut self, tiles: &mut RegionTiles, layer: FeatureLayer, predecessors: usize) {
        tiles.queue_layer(
            layer.center(),
            QueuedLayer {
                layer,
                predecessors,
            },
        );
        if predecessors == 0 {
            self.ready.insert(layer);
        }
    }

    fn release(&mut self, tiles: &mut RegionTiles, layer: FeatureLayer) {
        layer.neighbors(tiles, |other| {
            if layer.precedes(other.layer) {
                other.predecessors -= 1;
                if other.predecessors == 0 {
                    self.ready.insert(other.layer);
                }
            }
        });
    }

    pub(super) fn remove(&mut self, tiles: &mut RegionTiles, queued: QueuedLayer) {
        if queued.predecessors == 0 {
            self.ready.remove(&queued.layer);
        }
        self.release(tiles, queued.layer);
    }

    pub(super) fn cancel_active(&mut self, center: ChunkPos) {
        if let Some(job) = self
            .running
            .iter_mut()
            .find(|job| job.layer.center() == center)
        {
            job.cancelled = true;
        }
    }

    pub(super) fn refresh_priority(
        &mut self,
        queued: &mut QueuedLayer,
        simulation: Option<ChunkTicketLevel>,
    ) {
        let simulation = simulation.unwrap_or(ChunkTicketLevel::MAX);
        if simulation == queued.layer.simulation {
            return;
        }
        if queued.predecessors == 0 {
            self.ready.remove(&queued.layer);
        }
        queued.layer.simulation = simulation;
        if queued.predecessors == 0 {
            self.ready.insert(queued.layer);
        }
    }

    pub(super) fn refresh_around(&mut self, tiles: &mut RegionTiles, pos: ChunkPos) {
        for center in layer_positions(pos, MAX_FEATURE_LAYER_RADIUS) {
            self.refresh(tiles, center);
        }
    }

    fn refresh(&mut self, tiles: &mut RegionTiles, center: ChunkPos) {
        if self.running.iter().any(|job| job.layer.center() == center) {
            return;
        }

        let candidate = self.candidate(tiles, center);
        let Some(node) = tiles.node_mut(center) else {
            return;
        };
        if candidate.is_none() && node.queued_feature_layer.is_none() {
            return;
        }
        if let Some(previous) = &mut node.queued_feature_layer
            && let Some((level, radius, _)) = candidate
            && previous.layer.radius == radius
        {
            if previous.layer.level == level {
                return;
            }
            if previous.layer.continuing {
                debug_assert_eq!(previous.predecessors, 0);
                self.ready.remove(&previous.layer);
                previous.layer.level = level;
                self.ready.insert(previous.layer);
                return;
            }
        }

        let simulation = node.holder.simulation_level();
        if let Some(previous) = tiles.take_layer(center) {
            self.remove(tiles, previous);
        }
        let Some((level, radius, _)) = candidate else {
            return;
        };

        let layer = FeatureLayer {
            simulation: simulation.unwrap_or(ChunkTicketLevel::MAX),
            continuing: false,
            level,
            order: self.next_order,
            x: center.0.x,
            z: center.0.y,
            radius,
        };
        self.next_order += 1;
        self.enqueue(tiles, layer);
    }

    fn candidate(
        &self,
        tiles: &RegionTiles,
        center: ChunkPos,
    ) -> Option<(ChunkTicketLevel, i32, ChunkPos)> {
        let node = tiles.node(center)?;
        // Every layer includes its own center, even if a neighbor owns the first writer.
        if node.target_status < ChunkStatus::Features
            || node.published_status < Some(ChunkStatus::Terrain)
            || !node.has_unfinished_work()
        {
            return None;
        }
        let radius = feature_radius(node.target_status);
        if radius == 0 {
            node.queued
                .filter(|step| step.status() == ChunkStatus::Features)?;
            if tiles
                .nodes_within(center, MAX_FEATURE_LAYER_RADIUS)
                .any(|(pos, owner)| {
                    let owner_radius = feature_radius(owner.target_status);
                    owner_radius > 0
                        && chebyshev_distance(center, pos) <= owner_radius
                        && owner.has_unfinished_work()
                        && owner.holder.generation_load_error().is_none()
                })
            {
                return None;
            }
            return Some((node.holder.load_level()?, radius, center));
        }

        let mut first = None;
        for pos in layer_positions(center, radius) {
            let member = tiles.node(pos)?;
            if member.published_status >= Some(ChunkStatus::Features) {
                continue;
            }
            // A shared writer taken by an earlier layer is still a valid prerequisite.
            // Dropping this layer now would let a later conflict overtake it.
            let waiting = member
                .queued
                .is_some_and(|step| step.status() == ChunkStatus::Features);
            let claimed = member
                .in_flight_job
                .is_some_and(|id| self.running.iter().any(|job| job.job_id == id));
            if !waiting && !claimed {
                return None;
            }
            first.get_or_insert(pos);
        }
        Some((node.holder.load_level()?, radius, first?))
    }

    /// The center competes with ordinary jobs, but the worker runs its first open origin.
    pub(super) fn peek(&mut self, tiles: &mut RegionTiles) -> Option<(ReadyStep, ReadyStep)> {
        if self.deferred {
            return None;
        }
        while let Some(&layer) = self.ready.first() {
            let center = layer.center();
            if let Some((level, radius, pos)) = self.candidate(tiles, center)
                && radius == layer.radius
                && level == layer.level
                && let Some(step) = tiles.node(pos)?.queued
            {
                let priority = ReadyStep::new(
                    center,
                    ChunkStatus::Features,
                    Some(level),
                    tiles.node(center)?.holder.simulation_level(),
                );
                return Some((priority, step));
            }
            self.refresh(tiles, center);
        }
        None
    }

    pub(super) fn claim(&mut self, tiles: &mut RegionTiles, job_id: u64) {
        let Some(mut layer) = self.ready.pop_first() else {
            unreachable!("claimed a feature job without a ready layer");
        };
        let queued = tiles.take_layer(layer.center());
        debug_assert!(queued.is_some_and(|entry| entry.layer == layer && entry.predecessors == 0));
        // It already precedes every overlapping layer. Keep its outgoing edges until
        // all of its writers finish, including when a stronger ticket arrives.
        layer.continuing = true;
        self.running.push(RunningLayer {
            layer,
            job_id,
            cancelled: false,
        });
    }

    pub(super) fn finish(&mut self, tiles: &mut RegionTiles, job_id: u64) {
        let Some(index) = self.running.iter().position(|job| job.job_id == job_id) else {
            return;
        };
        let RunningLayer {
            mut layer,
            cancelled,
            ..
        } = self.running.swap_remove(index);
        let center = layer.center();
        if !cancelled
            && let Some((level, radius, _)) = self.candidate(tiles, center)
            && radius == layer.radius
            && let Some(node) = tiles.node(center)
        {
            layer.level = level;
            layer.simulation = node
                .holder
                .simulation_level()
                .unwrap_or(ChunkTicketLevel::MAX);
            self.queue(tiles, layer, 0);
        } else {
            self.release(tiles, layer);
            self.refresh(tiles, center);
        }
    }
}
