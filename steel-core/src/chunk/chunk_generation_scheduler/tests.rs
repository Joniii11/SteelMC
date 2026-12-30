use std::{
    io,
    sync::{Arc, Weak, mpsc},
    thread,
    time::Duration,
};

use glam::DVec3;

use steel_registry::init_vanilla_registry;
use steel_utils::ChunkPos;

use super::tile::{LoadFocus, LoadPriorities, chebyshev_distance};
use super::{ChunkGenerationScheduler, DispatchedJob, FinishedJob, ReadyStep};
use crate::chunk::{
    Chunk,
    chunk_holder::ChunkHolder,
    chunk_holder_cache::ChunkHolderCache,
    chunk_pyramid::GENERATION_PYRAMID,
    chunk_request::{ChunkRequestState, ChunkTicketKind},
    chunk_ticket_manager::ChunkTicketLevel,
    light::LightWorkWindowGate,
    section::{ChunkSection, Sections},
    status::ChunkStatus,
};
use crate::test_support::fresh_test_world;

impl DispatchedJob {
    pub(crate) fn pos(&self) -> ChunkPos {
        self.claim.holder().get_pos()
    }

    pub(crate) const fn status(&self) -> ChunkStatus {
        self.status
    }

    fn finish_with(self, result: Result<(), Arc<io::Error>>) -> FinishedJob {
        FinishedJob {
            claim: self.claim,
            result,
        }
    }

    fn publish_and_finish(self, scheduler: &ChunkGenerationScheduler, reached: ChunkStatus) {
        self.claim
            .holder()
            .finish_generation_status_for_test(reached);
        scheduler.state.lock().finish_job(&self.finish_with(Ok(())));
    }
}

impl ChunkGenerationScheduler {
    pub(crate) fn pop_job(&self, light_gate: &Arc<LightWorkWindowGate>) -> Option<DispatchedJob> {
        self.state.lock().pop_next_job(light_gate)
    }

    pub(crate) fn build_cache(
        &self,
        pos: ChunkPos,
        status: ChunkStatus,
        holder: &ChunkHolder,
    ) -> Option<Arc<ChunkHolderCache>> {
        self.state
            .lock()
            .tiles()
            .build_step_cache(pos, status, holder)
    }

    pub(crate) fn tile_count(&self) -> usize {
        self.state.lock().tiles().len()
    }
}

fn test_gate() -> Arc<LightWorkWindowGate> {
    Arc::new(LightWorkWindowGate::new(|| {}))
}

fn test_holder(pos: ChunkPos) -> Arc<ChunkHolder> {
    Arc::new(ChunkHolder::new(
        pos,
        ChunkTicketLevel::FULL_CHUNK,
        None,
        0,
        16,
    ))
}

fn holder_at_status(pos: ChunkPos, status: ChunkStatus) -> Arc<ChunkHolder> {
    init_vanilla_registry();
    let holder = test_holder(pos);
    let sections = Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice());
    let chunk = Chunk::new(sections, pos, 0, 16, Weak::new());
    if status == ChunkStatus::Full {
        let _ = chunk.promote_to_full();
    }

    holder.insert_chunk(chunk, status);
    holder
}

#[test]
fn ready_step_prefers_simulation_then_deeper_status_then_load_level() {
    let pos = ChunkPos::new(0, 0);
    let simulated_empty = ReadyStep::new(
        pos,
        ChunkStatus::Empty,
        Some(ChunkTicketLevel::for_full_chunk_radius(1)),
        Some(ChunkTicketLevel::for_full_chunk_radius(1)),
    );
    let non_sim_full = ReadyStep::new(
        pos,
        ChunkStatus::Full,
        Some(ChunkTicketLevel::for_full_chunk_radius(8)),
        None,
    );
    assert!(simulated_empty < non_sim_full);

    // Deeper halo status must preempt shallower target work to prevent priority inversion.
    let halo_biomes = ReadyStep::new(pos, ChunkStatus::Biomes, Some(ChunkTicketLevel::MAX), None);
    let target_empty = ReadyStep::new(
        pos,
        ChunkStatus::Empty,
        Some(ChunkTicketLevel::FULL_CHUNK),
        None,
    );
    assert!(halo_biomes < target_empty);

    let stronger_load = ReadyStep::new(
        pos,
        ChunkStatus::Terrain,
        Some(ChunkTicketLevel::for_full_chunk_radius(4)),
        None,
    );
    let weaker_load = ReadyStep::new(
        pos,
        ChunkStatus::Terrain,
        Some(ChunkTicketLevel::for_full_chunk_radius(1)),
        None,
    );
    assert!(stronger_load < weaker_load);
}

#[test]
fn full_generation_request_drives_all_stages_and_reclaims_tiles_on_unload() {
    let fixture = fresh_test_world("dag_full_generation_roundtrip");
    let world = &fixture.world;
    let map = &world.chunk_map;

    let mut request = map.request_square(
        ChunkPos::new(0, 0),
        2,
        ChunkStatus::Full,
        ChunkTicketKind::Pregen,
    );

    let mut ready = false;
    for _ in 0..10_000 {
        map.advance_scheduling();
        if request
            .poll_incrementally()
            .expect("full generation must not fail with load error")
            == ChunkRequestState::Ready
        {
            ready = true;
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(ready, "5x5 Full square must complete via the DAG scheduler");
    assert!(map.generation_scheduler.tile_count() > 0);

    request.cancel();
    map.advance_scheduling();
    assert_eq!(
        map.generation_scheduler.tile_count(),
        0,
        "unloading all requested chunks must reclaim every RegionTile"
    );

    map.stop_generation_scheduler();
    map.task_tracker.close();
    map.chunk_runtime.block_on(map.task_tracker.wait());
}

/// The generation pool also serves other worlds and one-off scans, so a map with queued work
/// must not keep its threads until that work runs out.
#[test]
fn busy_workers_hand_their_thread_to_other_pool_users() {
    let fixture = fresh_test_world("dag_worker_slice");
    let map = &fixture.world.chunk_map;

    // Park every thread so the workers and the probe queue in a known order.
    let (parked_sender, parked) = mpsc::channel();
    let mut worker_blocks = Vec::new();
    for _ in 0..map.generation_pool.current_num_threads() {
        let (release, unblocked) = mpsc::channel::<()>();
        let parked_sender = parked_sender.clone();
        map.generation_pool.spawn(move || {
            let _ = parked_sender.send(());
            let _ = unblocked.recv();
        });
        worker_blocks.push(release);
    }
    for _ in 0..worker_blocks.len() {
        parked.recv().expect("every pool thread should park");
    }

    let request = map.request_square(
        ChunkPos::new(0, 0),
        2,
        ChunkStatus::Full,
        ChunkTicketKind::Pregen,
    );
    map.advance_scheduling();
    let (probe_sender, probe) = mpsc::channel();
    let probed_map = Arc::clone(map);
    map.generation_pool.spawn(move || {
        let _ = probe_sender.send(
            probed_map
                .generation_scheduler
                .state
                .lock()
                .has_available_work(),
        );
    });

    drop(worker_blocks.pop());
    let had_queued_work = probe.recv().expect("probe should run");
    drop(worker_blocks);
    map.stop_generation_scheduler();
    drop(request);
    map.task_tracker.close();
    map.chunk_runtime.block_on(map.task_tracker.wait());

    assert!(
        had_queued_work,
        "another pool user must run before the map drains its queue"
    );
}

#[test]
fn revived_holder_keeps_in_flight_job_and_stale_completion_ignores_replacement() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    let pos = ChunkPos::new(0, 0);

    let original = test_holder(pos);
    scheduler.register_or_update_chunk(pos, &original, ChunkStatus::Full);
    let stale_job = scheduler
        .pop_job(&gate)
        .expect("initial Empty job should pop");
    assert_eq!(stale_job.status(), ChunkStatus::Empty);

    // Unregister and revive the same holder while its job is still in flight.
    scheduler.unregister_chunk(pos);
    scheduler.register_or_update_chunk(pos, &original, ChunkStatus::Full);
    assert!(
        scheduler.pop_job(&gate).is_none(),
        "reviving a holder with an in-flight job must not schedule a duplicate worker"
    );

    // Replace it with a new holder before the job completes.
    scheduler.unregister_chunk(pos);
    let replacement = test_holder(pos);
    scheduler.register_or_update_chunk(pos, &replacement, ChunkStatus::Full);
    let replacement_job = scheduler
        .pop_job(&gate)
        .expect("replacement holder must run its own Empty step");
    assert!(Arc::ptr_eq(replacement_job.claim.holder(), &replacement));

    scheduler
        .state
        .lock()
        .finish_job(&stale_job.finish_with(Ok(())));
    assert!(
        scheduler.pop_job(&gate).is_none(),
        "a stale completion must not release the replacement's job"
    );
}

#[test]
fn reserved_workers_account_for_in_flight_jobs_alongside_queued_work() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    for x in 0..4 {
        let pos = ChunkPos::new(x, 0);
        scheduler.register_or_update_chunk(pos, &test_holder(pos), ChunkStatus::Full);
    }

    let _running = [scheduler.pop_job(&gate), scheduler.pop_job(&gate)];
    let mut state = scheduler.state.lock();
    state.active_workers = 2;
    // The two busy workers cannot also take the two queued steps.
    assert_eq!(state.reserve_workers(8), 2);
}

const LAYER_RADIUS: i32 = GENERATION_PYRAMID
    .get_step_to(ChunkStatus::Full)
    .get_accumulated_radius_of(ChunkStatus::Features) as i32;
const FEATURE_CACHE_RADIUS: i32 = GENERATION_PYRAMID
    .get_step_to(ChunkStatus::Features)
    .direct_dependencies
    .get_radius() as i32;
const TOUCHING_DISTANCE: i32 = 2 * (LAYER_RADIUS + FEATURE_CACHE_RADIUS);

const fn first_origin(center: ChunkPos) -> ChunkPos {
    ChunkPos::new(center.0.x - LAYER_RADIUS, center.0.y - LAYER_RADIUS)
}

/// Seed the union of the Full dependencies up to Terrain, sharing each holder even
/// when several centers require it. Register the centers last, in the requested order.
fn register_full_layers<const N: usize>(
    scheduler: &ChunkGenerationScheduler,
    centers: [ChunkPos; N],
) -> [Arc<ChunkHolder>; N] {
    let full = GENERATION_PYRAMID.get_step_to(ChunkStatus::Full);
    let radius = full.get_accumulated_radius_of(ChunkStatus::StructureStarts) as i32;
    let mut state = scheduler.state.lock();
    for center in centers {
        for x in center.0.x - radius..=center.0.x + radius {
            for z in center.0.y - radius..=center.0.y + radius {
                let pos = ChunkPos::new(x, z);
                if centers.contains(&pos) || state.tiles().node(pos).is_some() {
                    continue;
                }
                let distance = centers
                    .iter()
                    .map(|&owner| chebyshev_distance(owner, pos))
                    .min()
                    .expect("the current center is in the set");
                let target = full
                    .accumulated_dependencies
                    .get(distance as usize)
                    .expect("within the Full dependency radius");
                let holder = holder_at_status(pos, target.min(ChunkStatus::Terrain));
                state.register(pos, &holder, target);
            }
        }
    }
    centers.map(|center| {
        let holder = holder_at_status(center, ChunkStatus::Terrain);
        state.register(center, &holder, ChunkStatus::Full);
        holder
    })
}

#[test]
fn load_priority_tracks_turns_and_stops_without_reordering_a_remote_pregen() {
    let mut loads = LoadPriorities::default();
    let center = ChunkPos::new(-1, 0);
    let east = ChunkPos::new(1, 0);
    let west = ChunkPos::new(-3, 0);
    let remote = ChunkPos::new(1024, 1024);
    let default_priority = loads.priority(remote);
    let view = 32;
    for speed in [1.0, -1.0, 0.0] {
        let player = LoadFocus::new(center, DVec3::new(speed, 0.0, 0.0));
        assert!(loads.update(&[player], view));
        assert_eq!(
            loads.priority(west).cmp(&loads.priority(east)),
            speed.total_cmp(&0.0),
        );
        assert_eq!(loads.priority(remote), default_priority);
    }
}

#[test]
fn player_motion_updates_queued_loads_without_changing_ticket_levels() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    let west = ChunkPos::new(-8, 0);
    let east = ChunkPos::new(8, 0);
    let north = ChunkPos::new(0, -9);
    let west_holder = test_holder(west);
    let east_holder = test_holder(east);
    let stationary = |pos| LoadFocus::new(pos, DVec3::ZERO);
    scheduler
        .state
        .lock()
        .set_loading_centers(&[stationary(west)], 32);
    scheduler.register_or_update_chunk(west, &west_holder, ChunkStatus::Empty);
    scheduler.register_or_update_chunk(east, &east_holder, ChunkStatus::Empty);
    scheduler.register_or_update_chunk(north, &test_holder(north), ChunkStatus::Empty);

    scheduler
        .state
        .lock()
        .set_loading_centers(&[stationary(east), stationary(north)], 32);
    scheduler.unregister_chunk(north);
    let first = scheduler.pop_job(&gate).expect("nearest remaining load");
    assert_eq!(first.pos(), east);
    scheduler.state.lock().set_loading_centers(&[], 32);
    scheduler.unregister_chunk(west);
    assert!(!scheduler.state.lock().has_available_work());
    assert_eq!(west_holder.load_level(), east_holder.load_level());
}

#[test]
fn empty_dependencies_compete_with_full_targets_but_yield_to_player_loads() {
    let remote = ChunkPos::new(1, 0);
    let edge = ReadyStep::new(
        ChunkPos::new(0, 0),
        ChunkStatus::Empty,
        Some(ChunkTicketLevel::MAX),
        None,
    );
    let interior = ReadyStep::new(
        remote,
        ChunkStatus::Empty,
        Some(ChunkTicketLevel::FULL_CHUNK),
        None,
    );
    let player = ReadyStep::new(
        remote,
        ChunkStatus::Empty,
        Some(ChunkTicketLevel::ENTITY_TICKING_CHUNK),
        None,
    );
    assert!(player < edge && edge < interior);

    let mut loads = LoadPriorities::default();
    loads.update(&[LoadFocus::new(edge.pos(), DVec3::ZERO)], 32);
    let nearby = edge.with_load_priority(&loads);
    assert!(nearby < player.with_load_priority(&loads));
    loads.update(&[], 32);
    assert_eq!(
        nearby.with_load_priority(&loads),
        edge.with_load_priority(&loads)
    );
    assert!(player.with_load_priority(&loads) < nearby.with_load_priority(&loads));
}

#[test]
fn unchanged_halo_load_can_still_be_promoted_or_removed() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    let west = ChunkPos::new(-1, 0);
    let east = ChunkPos::new(1, 0);
    let east_holder = test_holder(east);
    let _ = east_holder.swap_load_level(ChunkTicketLevel::MAX);
    scheduler.register_or_update_chunk(west, &test_holder(west), ChunkStatus::StructureStarts);
    for level in [
        ChunkTicketLevel::MAX,
        ChunkTicketLevel::FULL_CHUNK,
        ChunkTicketLevel::STRONGEST,
    ] {
        let _ = east_holder.swap_load_level(level);
        assert!(scheduler.register_or_update_chunk(
            east,
            &east_holder,
            ChunkStatus::StructureStarts
        ));
    }
    let job = scheduler.pop_job(&gate).expect("promoted east load");
    assert_eq!(job.pos(), east);
    scheduler.unregister_chunk(west);
    assert!(scheduler.pop_job(&gate).is_none());
}

#[test]
fn full_feature_layer_waits_for_terrain_and_decorates_in_x_then_z_order() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    let center = ChunkPos::new(0, 0);
    register_full_layers(&scheduler, [center]);

    // Only the last writer needs this corner. The first writer must still wait.
    let terrain_radius = GENERATION_PYRAMID
        .get_step_to(ChunkStatus::Full)
        .get_accumulated_radius_of(ChunkStatus::Terrain) as i32;
    let corner = ChunkPos::new(terrain_radius, terrain_radius);
    scheduler.unregister_chunk(corner);
    let holder = holder_at_status(corner, ChunkStatus::Biomes);
    scheduler.register_or_update_chunk(corner, &holder, ChunkStatus::Terrain);
    let terrain = scheduler.pop_job(&gate).expect("missing Terrain");
    assert_eq!(
        (terrain.pos(), terrain.status()),
        (corner, ChunkStatus::Terrain)
    );
    assert!(scheduler.pop_job(&gate).is_none());
    terrain.publish_and_finish(&scheduler, ChunkStatus::Terrain);

    assert!(scheduler.state.lock().has_available_work());
    scheduler.unregister_chunk(corner);
    assert!(scheduler.pop_job(&gate).is_none());
    scheduler.register_or_update_chunk(corner, &holder, ChunkStatus::Terrain);

    for x in -LAYER_RADIUS..=LAYER_RADIUS {
        for z in -LAYER_RADIUS..=LAYER_RADIUS {
            let expected = ChunkPos::new(x, z);
            let job = scheduler.pop_job(&gate).expect("next Features step");
            assert_eq!((job.pos(), job.status()), (expected, ChunkStatus::Features));
            if expected == first_origin(center) {
                scheduler.unregister_chunk(expected);
                scheduler.register_or_update_chunk(
                    expected,
                    job.claim.holder(),
                    ChunkStatus::InitializeLight,
                );
            }
            assert!(scheduler.pop_job(&gate).is_none());
            job.publish_and_finish(&scheduler, ChunkStatus::InitializeLight);
        }
    }
    let light = scheduler.pop_job(&gate).expect("Light after Features");
    assert_eq!((light.pos(), light.status()), (center, ChunkStatus::Light));
}

#[test]
fn revived_feature_layer_center_competes_again_after_running_writer_finishes() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    let west = ChunkPos::new(0, 0);
    let east = ChunkPos::new(1, 0);
    let [west_holder, east_holder] = register_full_layers(&scheduler, [west, east]);
    let running = scheduler.pop_job(&gate).expect("west layer should start");
    assert_eq!(running.pos(), first_origin(west));

    assert_eq!(
        east_holder.swap_load_level(ChunkTicketLevel::STRONGEST),
        Some(ChunkTicketLevel::FULL_CHUNK)
    );
    scheduler.register_or_update_chunk(east, &east_holder, ChunkStatus::Full);
    scheduler.unregister_chunk(west);
    scheduler.register_or_update_chunk(west, &west_holder, ChunkStatus::Full);
    assert!(scheduler.pop_job(&gate).is_none());

    running.publish_and_finish(&scheduler, ChunkStatus::InitializeLight);
    let next = scheduler
        .pop_job(&gate)
        .expect("east should win readmission");
    assert_eq!(
        (next.pos(), next.status()),
        (first_origin(east), ChunkStatus::Features)
    );
}

#[test]
fn detached_writer_excludes_its_replacement_until_the_old_job_finishes() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    let center = ChunkPos::new(0, 0);
    register_full_layers(&scheduler, [center]);
    let running = scheduler.pop_job(&gate).expect("first writer");
    let origin = running.pos();
    scheduler.unregister_chunk(origin);
    let replacement = holder_at_status(origin, ChunkStatus::Terrain);
    scheduler.register_or_update_chunk(origin, &replacement, ChunkStatus::InitializeLight);
    assert!(scheduler.pop_job(&gate).is_none());

    running.publish_and_finish(&scheduler, ChunkStatus::InitializeLight);
    let next = scheduler.pop_job(&gate).expect("replacement writer");
    assert_eq!(next.status(), ChunkStatus::Features);
    assert!(Arc::ptr_eq(next.claim.holder(), &replacement));
}

#[test]
fn disjoint_layers_dispatch_by_current_simulation_and_release_their_own_pins() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    let west = ChunkPos::new(-1, -1);
    let east = ChunkPos::new(west.0.x + TOUCHING_DISTANCE + 1, -1);
    let [west_holder, east_holder] = register_full_layers(&scheduler, [west, east]);

    east_holder.set_simulation_level(Some(ChunkTicketLevel::ENTITY_TICKING_CHUNK));
    scheduler.refresh_priority(east);
    assert_eq!(scheduler.state.lock().reserve_workers(2), 2);
    let first = scheduler.pop_job(&gate).expect("simulated center");
    assert_eq!(first.status(), ChunkStatus::Features);
    assert_eq!(first.pos(), first_origin(east));
    assert!(!east_holder.is_ready_for_saving());
    assert!(west_holder.is_ready_for_saving());

    let second = scheduler
        .pop_job(&gate)
        .expect("independent layer must run in parallel");
    assert_eq!(second.status(), ChunkStatus::Features);
    assert_eq!(second.pos(), first_origin(west));
    assert!(!scheduler.state.lock().has_available_work());
    first.publish_and_finish(&scheduler, ChunkStatus::InitializeLight);
    assert!(east_holder.is_ready_for_saving());
    assert!(!west_holder.is_ready_for_saving());
    let next = scheduler
        .pop_job(&gate)
        .expect("east can continue while west runs");
    let start = first_origin(east);
    assert_eq!(next.pos(), ChunkPos::new(start.0.x, start.0.y + 1));
    second.publish_and_finish(&scheduler, ChunkStatus::InitializeLight);
    assert!(west_holder.is_ready_for_saving());
}

#[test]
fn queued_layer_orders_a_conflict_even_when_the_running_layer_is_disjoint() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    // A and C are disjoint, but B shares opposite cache corners with both.
    let a = ChunkPos::new(-TOUCHING_DISTANCE, -TOUCHING_DISTANCE);
    let b = ChunkPos::new(0, 0);
    let c = ChunkPos::new(TOUCHING_DISTANCE, TOUCHING_DISTANCE);
    register_full_layers(&scheduler, [a, b, c]);
    assert_eq!(scheduler.state.lock().reserve_workers(2), 1);
    for x in a.0.x - LAYER_RADIUS..=a.0.x + LAYER_RADIUS {
        for z in a.0.y - LAYER_RADIUS..=a.0.y + LAYER_RADIUS {
            let job = scheduler.pop_job(&gate).expect("earliest layer A");
            assert_eq!(job.pos(), ChunkPos::new(x, z));
            assert!(scheduler.pop_job(&gate).is_none(), "C must wait for B");
            job.publish_and_finish(&scheduler, ChunkStatus::InitializeLight);
        }
    }
    let _window = gate.try_reserve_centered(a).expect("hold A's Light step");
    let next = scheduler.pop_job(&gate).expect("finishing A unblocks B");
    assert_eq!(
        (next.pos(), next.status()),
        (first_origin(b), ChunkStatus::Features)
    );
    assert!(scheduler.pop_job(&gate).is_none());
}

#[test]
fn loaded_full_center_does_not_hold_a_standalone_features_request() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    let requested = ChunkPos::new(-1, 0);
    let loaded_center = ChunkPos::new(0, 0);
    let unready_neighbor = ChunkPos::new(1, 0);
    for dx in -FEATURE_CACHE_RADIUS..=FEATURE_CACHE_RADIUS {
        for dz in -FEATURE_CACHE_RADIUS..=FEATURE_CACHE_RADIUS {
            let pos = ChunkPos::new(requested.0.x + dx, requested.0.y + dz);
            let (published, target) = if pos == loaded_center {
                (ChunkStatus::Full, ChunkStatus::Full)
            } else if pos == requested || pos == unready_neighbor {
                (ChunkStatus::Terrain, ChunkStatus::InitializeLight)
            } else if dx.abs().max(dz.abs()) <= 1 {
                (ChunkStatus::Terrain, ChunkStatus::Terrain)
            } else {
                (ChunkStatus::StructureStarts, ChunkStatus::StructureStarts)
            };
            scheduler.register_or_update_chunk(pos, &holder_at_status(pos, published), target);
        }
    }

    let job = scheduler
        .pop_job(&gate)
        .expect("independent Features request");
    assert_eq!(
        (job.pos(), job.status()),
        (requested, ChunkStatus::Features)
    );
}

#[test]
fn blocked_light_step_runs_after_the_overlapping_window_is_released() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    let center = ChunkPos::new(0, 0);
    for x in -1..=1 {
        for z in -1..=1 {
            let pos = ChunkPos::new(x, z);
            let holder = holder_at_status(pos, ChunkStatus::InitializeLight);
            scheduler.register_or_update_chunk(pos, &holder, ChunkStatus::Full);
        }
    }

    let blocker = gate
        .try_reserve_centered(ChunkPos::new(1, 0))
        .expect("blocker window should reserve");
    assert!(scheduler.pop_job(&gate).is_none());
    assert!(
        !scheduler.state.lock().has_available_work(),
        "workers must not spin on a Light step they cannot reserve"
    );

    drop(blocker);
    scheduler.state.lock().unblock_light();
    let job = scheduler
        .pop_job(&gate)
        .expect("released window should let the Light step run");
    assert_eq!((job.pos(), job.status()), (center, ChunkStatus::Light));
}

/// Fails the Empty step of a chunk that another chunk needs, returning both holders.
fn fail_dependency_load(
    scheduler: &ChunkGenerationScheduler,
    gate: &Arc<LightWorkWindowGate>,
    failed_pos: ChunkPos,
    dependent_pos: ChunkPos,
) -> (Arc<ChunkHolder>, Arc<ChunkHolder>) {
    let failed = test_holder(failed_pos);
    let dependent = test_holder(dependent_pos);
    scheduler.register_or_update_chunk(failed_pos, &failed, ChunkStatus::Empty);
    scheduler.register_or_update_chunk(dependent_pos, &dependent, ChunkStatus::Full);

    let job = scheduler
        .pop_job(gate)
        .expect("failed chunk Empty job should pop");
    assert_eq!(job.pos(), failed_pos);
    let error = Arc::new(io::Error::other("disk failure"));
    scheduler
        .state
        .lock()
        .finish_job(&job.finish_with(Err(error)));
    assert!(
        dependent.generation_load_error().is_some(),
        "dependent holder must receive the neighbor's load error"
    );
    (failed, dependent)
}

#[test]
fn dependent_load_error_clears_when_failed_neighbor_unregisters() {
    let scheduler = ChunkGenerationScheduler::new();
    let failed_pos = ChunkPos::new(0, 0);
    let (_, dependent) =
        fail_dependency_load(&scheduler, &test_gate(), failed_pos, ChunkPos::new(1, 0));

    scheduler.unregister_chunk(failed_pos);
    assert!(dependent.generation_load_error().is_none());
}

/// A transient storage error must not block a chunk and everything around it until it unloads.
#[test]
fn updating_a_dependent_chunk_retries_the_failed_load() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    let failed_pos = ChunkPos::new(0, 0);
    let dependent_pos = ChunkPos::new(1, 0);
    let (failed, dependent) = fail_dependency_load(&scheduler, &gate, failed_pos, dependent_pos);
    let _dependent_job = scheduler.pop_job(&gate);
    assert!(
        scheduler.pop_job(&gate).is_none(),
        "a failed load must not retry on its own"
    );

    scheduler.register_or_update_chunk(dependent_pos, &dependent, ChunkStatus::Full);
    assert!(failed.generation_load_error().is_none());
    assert!(dependent.generation_load_error().is_none());
    let retried = scheduler
        .pop_job(&gate)
        .expect("the failed load should be queued again");
    assert_eq!(
        (retried.pos(), retried.status()),
        (failed_pos, ChunkStatus::Empty)
    );
}

#[test]
fn disjoint_layers_use_the_latest_load_level_between_writers() {
    let west = ChunkPos::new(-1, -1);
    let east = ChunkPos::new(west.0.x + TOUCHING_DISTANCE + 1, -1);
    for east_already_started in [false, true] {
        let scheduler = ChunkGenerationScheduler::new();
        let gate = test_gate();
        let [_, east_holder] = register_full_layers(&scheduler, [west, east]);
        let running = scheduler.pop_job(&gate).expect("west starts first");
        assert_eq!(running.pos(), first_origin(west));
        if east_already_started {
            let other = scheduler.pop_job(&gate).expect("east can run too");
            assert_eq!(other.pos(), first_origin(east));
            other.publish_and_finish(&scheduler, ChunkStatus::InitializeLight);
        }
        running.publish_and_finish(&scheduler, ChunkStatus::InitializeLight);

        assert_eq!(
            east_holder.swap_load_level(ChunkTicketLevel::STRONGEST),
            Some(ChunkTicketLevel::FULL_CHUNK)
        );
        scheduler.register_or_update_chunk(east, &east_holder, ChunkStatus::Full);
        let next = scheduler.pop_job(&gate).expect("stronger load wins");
        let origin = first_origin(east);
        assert_eq!(
            next.pos(),
            ChunkPos::new(origin.0.x, origin.0.y + i32::from(east_already_started)),
            "east_already_started={east_already_started}"
        );
    }
}

#[test]
fn rejoining_middle_layer_waits_for_both_detached_claims() {
    let a = ChunkPos::new(-TOUCHING_DISTANCE, 0);
    let b = ChunkPos::new(0, 0);
    let c = ChunkPos::new(TOUCHING_DISTANCE, 0);
    for reverse_finish in [false, true] {
        let scheduler = ChunkGenerationScheduler::new();
        let gate = test_gate();
        let [left, middle, right] = register_full_layers(&scheduler, [a, b, c]);
        let first = scheduler.pop_job(&gate).expect("A starts first");
        assert_eq!(first.pos(), first_origin(a));
        right.set_simulation_level(Some(ChunkTicketLevel::ENTITY_TICKING_CHUNK));
        scheduler.refresh_priority(c);
        assert!(scheduler.pop_job(&gate).is_none(), "C still depends on B");

        scheduler.unregister_chunk(b);
        let last = scheduler.pop_job(&gate).expect("removing B releases C");
        assert_eq!(last.pos(), first_origin(c));
        scheduler.register_or_update_chunk(b, &middle, ChunkStatus::Full);
        for pos in [a, c, first.pos(), last.pos()] {
            scheduler.unregister_chunk(pos);
        }
        assert!(!left.is_ready_for_saving());
        assert!(!right.is_ready_for_saving());
        assert!(scheduler.pop_job(&gate).is_none());
        let (earlier, later) = if reverse_finish {
            (last, first)
        } else {
            (first, last)
        };
        earlier.publish_and_finish(&scheduler, ChunkStatus::InitializeLight);
        assert!(
            scheduler.pop_job(&gate).is_none(),
            "B still has one blocker"
        );
        later.publish_and_finish(&scheduler, ChunkStatus::InitializeLight);
        assert!(left.is_ready_for_saving());
        assert!(right.is_ready_for_saving());
        let next = scheduler.pop_job(&gate).expect("B can finally run");
        assert_eq!(next.pos(), first_origin(b));
    }
}

#[test]
fn retrying_a_failed_structure_start_load_restores_full_layer_order() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    let center = ChunkPos::new(0, 0);
    let [owner] = register_full_layers(&scheduler, [center]);
    // Only the first writer requires this corner of the structure cache.
    let radius = LAYER_RADIUS + FEATURE_CACHE_RADIUS;
    let corner = ChunkPos::new(-radius, -radius);
    scheduler.unregister_chunk(corner);
    let holder = test_holder(corner);
    scheduler.register_or_update_chunk(corner, &holder, ChunkStatus::StructureStarts);
    let job = scheduler.pop_job(&gate).expect("corner load");
    assert_eq!((job.pos(), job.status()), (corner, ChunkStatus::Empty));
    let error = Arc::new(io::Error::other("disk failure"));
    scheduler
        .state
        .lock()
        .finish_job(&job.finish_with(Err(error)));
    assert!(owner.generation_load_error().is_some());
    assert!(holder.is_ready_for_saving());

    scheduler
        .state
        .lock()
        .retry_failed_loads(center, ChunkStatus::Full);
    assert!(owner.generation_load_error().is_none());
    let retry = scheduler.pop_job(&gate).expect("retry corner load");
    assert_eq!((retry.pos(), retry.status()), (corner, ChunkStatus::Empty));
    assert!(
        scheduler.pop_job(&gate).is_none(),
        "the layer needs the corner"
    );
    let sections = Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice());
    holder.insert_chunk(
        Chunk::new(sections, corner, 0, 16, Weak::new()),
        ChunkStatus::StructureStarts,
    );
    scheduler
        .state
        .lock()
        .finish_job(&retry.finish_with(Ok(())));

    let next = scheduler.pop_job(&gate).expect("full layer after retry");
    assert_eq!(
        (next.pos(), next.status()),
        (first_origin(center), ChunkStatus::Features)
    );
}
