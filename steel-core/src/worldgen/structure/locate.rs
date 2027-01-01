use std::{io, sync::Arc};

use tokio::sync::oneshot;

use steel_utils::{ChunkPos, Identifier};

use super::{StructureLocateCandidate, StructureLocatePlan};
use crate::{
    chunk::{chunk_holder::ChunkHolder, status::ChunkStatus},
    world::World,
    worldgen::generator::{ChunkGenerator, context::WorldGenContext},
};

pub(crate) struct StructureCandidateCheck {
    pub(crate) candidate: StructureLocateCandidate,
    pub(crate) found_structure: Option<Identifier>,
}

impl World {
    pub(crate) fn structure_start_holder(&self, pos: ChunkPos) -> Option<Arc<ChunkHolder>> {
        for chunks in [&self.chunk_map.chunks, &self.chunk_map.unloading_chunks] {
            if let Some(holder) = chunks.read_sync(&pos, |_, holder| Arc::clone(holder))
                && holder.try_chunk(ChunkStatus::StructureStarts).is_some()
            {
                return Some(holder);
            }
        }
        None
    }

    pub(crate) async fn filter_structure_candidates(
        &self,
        plan: &Arc<StructureLocatePlan>,
        candidates: Vec<StructureLocateCandidate>,
        stop_after_first_match: bool,
    ) -> io::Result<Vec<StructureCandidateCheck>> {
        let context = &self.chunk_map.world_gen_context;
        let mut checks = Vec::with_capacity(candidates.len());
        let mut has_unchecked_generation = false;
        let mut matched_placement = None;
        for candidate in candidates {
            if matched_placement == Some(candidate.scan_id()) {
                continue;
            }
            let structures = candidate_structures(plan, candidate)?;
            let pos = candidate.chunk_pos;
            let loaded_match = || self.loaded_structure_match(pos, structures);
            let (found_structure, check_generation) = match loaded_match() {
                Some(Some(found)) => (Some(found), false),
                Some(None) => continue,
                None => {
                    let saved = self
                        .chunk_map
                        .storage
                        .read_structure_info(pos, &self.chunk_map.generation_pool)
                        .await;
                    match (loaded_match(), saved) {
                        (Some(Some(found)), _) => (Some(found), false),
                        (Some(None), _) => continue,
                        (None, Ok(Some(info))) => {
                            let Some(found) =
                                structures.iter().find(|key| info.contains(key, false))
                            else {
                                continue;
                            };
                            (Some(found.clone()), false)
                        }
                        (None, Ok(None)) => {
                            if !passes_placement(context, plan, candidate)? {
                                continue;
                            }
                            (None, true)
                        }
                        (None, Err(error)) => {
                            tracing::warn!(chunk = ?pos, %error,
                                "Structure scan failed; using the normal chunk load and recovery path");
                            (None, false)
                        }
                    }
                }
            };
            has_unchecked_generation |= check_generation;
            let confirmed = found_structure.is_some();
            checks.push((
                StructureCandidateCheck {
                    candidate,
                    found_structure,
                },
                check_generation,
            ));
            if confirmed {
                if stop_after_first_match {
                    break;
                }
                // Random-spread candidates are grouped by placement. Earlier candidates
                // can still win, but later ones cannot beat this confirmed start.
                matched_placement = Some(candidate.scan_id());
            }
        }

        if !has_unchecked_generation {
            return Ok(checks.into_iter().map(|(check, _)| check).collect());
        }

        self.run_structure_probe(plan, move |context, plan, cancelled| {
            let mut retained = Vec::with_capacity(checks.len());
            for (check, check_generation) in checks {
                if cancelled() {
                    break;
                }
                if !check_generation || can_generate(context, plan, check.candidate)? {
                    retained.push(check);
                }
            }
            Ok(retained)
        })
        .await
    }

    fn loaded_structure_match(
        &self,
        pos: ChunkPos,
        structures: &[Identifier],
    ) -> Option<Option<Identifier>> {
        let holder = self.structure_start_holder(pos)?;
        let chunk = holder.try_chunk(ChunkStatus::StructureStarts)?;
        let starts = chunk.structure_starts();
        Some(
            structures
                .iter()
                .find(|key| {
                    starts
                        .get(*key)
                        .is_some_and(|start| !start.pieces.is_empty())
                })
                .cloned(),
        )
    }

    pub(crate) async fn can_generate_structure_candidate(
        &self,
        plan: &Arc<StructureLocatePlan>,
        candidate: StructureLocateCandidate,
    ) -> io::Result<bool> {
        if !passes_placement(&self.chunk_map.world_gen_context, plan, candidate)? {
            return Ok(false);
        }
        self.run_structure_probe(plan, move |context, plan, _| {
            can_generate(context, plan, candidate)
        })
        .await
    }

    async fn run_structure_probe<T: Send + 'static>(
        &self,
        plan: &Arc<StructureLocatePlan>,
        probe: impl FnOnce(&WorldGenContext, &StructureLocatePlan, &dyn Fn() -> bool) -> io::Result<T>
        + Send
        + 'static,
    ) -> io::Result<T> {
        let (sender, receiver) = oneshot::channel();
        let context = Arc::clone(&self.chunk_map.world_gen_context);
        let plan = Arc::clone(plan);
        let token = self.chunk_map.task_tracker.token();
        self.chunk_map.generation_pool.spawn(move || {
            let _token = token;
            if !sender.is_closed() {
                let result = probe(&context, &plan, &|| sender.is_closed());
                let _ = sender.send(result);
            }
        });
        receiver
            .await
            .map_err(|_| io::Error::other("structure generation probe ended without a result"))?
    }
}

fn candidate_structures(
    plan: &StructureLocatePlan,
    candidate: StructureLocateCandidate,
) -> io::Result<&[Identifier]> {
    plan.structures_for_candidate(candidate)
        .ok_or_else(|| io::Error::other("structure candidate lost its placement"))
}

fn passes_placement(
    context: &WorldGenContext,
    plan: &StructureLocatePlan,
    candidate: StructureLocateCandidate,
) -> io::Result<bool> {
    let generator = context
        .generator
        .structure_generator()
        .ok_or_else(|| io::Error::other("structure search lost its generator"))?;
    generator
        .locate_candidate_is_structure_chunk(plan, candidate)
        .ok_or_else(|| io::Error::other("structure candidate lost its placement"))
}

fn can_generate(
    context: &WorldGenContext,
    plan: &StructureLocatePlan,
    candidate: StructureLocateCandidate,
) -> io::Result<bool> {
    Ok(context.generator.can_generate_structure_for_locate(
        candidate.chunk_pos,
        context.min_y(),
        context.height(),
        candidate_structures(plan, candidate)?,
    ))
}
