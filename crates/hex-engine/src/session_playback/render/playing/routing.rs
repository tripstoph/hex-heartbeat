//! Playing-transport scratch/scalar setup, block commit, and due-route transitions.

use super::*;

/// Invert the prepared MIDI mapping once per due boundary. Each destination
/// belongs to exactly one list, including tracks that use their own source.
/// Prepending in reverse preserves the original ascending capture order.
struct DueDestinations {
    first: [u16; MAX_TRACKS],
    next: [u16; MAX_TRACKS],
}

impl DueDestinations {
    fn new(tracks: &[crate::Track]) -> Result<Self, SessionPlaybackError> {
        const { assert!(MAX_TRACKS < u16::MAX as usize) };
        let mut lists = Self {
            first: [u16::MAX; MAX_TRACKS],
            next: [u16::MAX; MAX_TRACKS],
        };
        let heads = lists
            .first
            .get_mut(..tracks.len())
            .ok_or(SessionPlaybackError::InvalidCommand)?;
        for (destination, track) in tracks.iter().enumerate().rev() {
            let root = track.midi_source_index.unwrap_or(destination);
            let head = heads
                .get_mut(root)
                .ok_or(SessionPlaybackError::InvalidCommand)?;
            lists.next[destination] = *head;
            *head = destination as u16;
        }
        Ok(lists)
    }

    fn for_root(&self, root: usize) -> impl Iterator<Item = usize> + '_ {
        let mut current = self.first[root];
        std::iter::from_fn(move || {
            if current == u16::MAX {
                return None;
            }
            let destination = usize::from(current);
            current = self.next[destination];
            Some(destination)
        })
    }
}

pub(super) struct PlayingBlockCommit<'a, 'cap, 'p, P: MediaPages + ?Sized> {
    pub(super) output: &'a mut [Frame],
    pub(super) output_offset: usize,
    pub(super) timing_run: Option<(usize, u64)>,
    pub(super) tail_limit: usize,
    pub(super) performance_frame: u64,
    pub(super) arrangement_frame: u64,
    pub(super) arrangement_loop_pass: u64,
    pub(super) route_changed: bool,
    pub(super) capture: &'a mut Option<&'cap mut dyn CaptureSink>,
    pub(super) pages: Option<&'p mut P>,
    pub(super) daw_applied_main_gain: bool,
}

impl SessionPlayback {
    fn pad_runtime_index(&self, owner: crate::ProcessorChainOwner) -> Option<usize> {
        use crate::ProcessorChainOwner::*;
        self.revision
            .arrangement()
            .tracks()
            .iter()
            .position(|track| match owner {
                Track(id) => track.canonical_track_id().is_some_and(|t| t.value() == id),
                Source(id) => {
                    track.receives_source_audio()
                        && track.source_id().is_some_and(|source| source.value() == id)
                }
                _ => false,
            })
    }

    pub(in crate::session_playback::render) fn begin_pad_capture(
        &mut self,
        observer: Option<&crate::NodeSignalObserver<'_>>,
    ) -> Option<(usize, crate::ProcessorChainOwner)> {
        let (owner, note) = observer?.pad_target()?;
        let index = self.pad_runtime_index(owner)?;
        self.mutable_instruments
            .get_mut(index)?
            .as_mut()?
            .pad_signals()?
            .begin(Some(note));
        Some((index, owner))
    }

    pub(in crate::session_playback::render) fn finish_pad_capture(
        &mut self,
        capture: Option<(usize, crate::ProcessorChainOwner)>,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
        frames: usize,
    ) {
        let (Some((index, owner)), Some(sink)) = (capture, observer.as_mut()) else {
            return;
        };
        if let Some(signals) = self.mutable_instruments[index]
            .as_mut()
            .and_then(|r| r.pad_signals())
        {
            signals.visit(frames, |note, slot, kind, input, output| {
                let identity = crate::PostNodeIdentity::new(
                    owner,
                    hex_project::Project::pad_device_key(note, slot),
                    kind,
                );
                sink.observe_signal(identity, crate::NodeSignalPhase::Input, 0, input);
                sink.observe_signal(identity, crate::NodeSignalPhase::Output, 0, output);
            });
        }
    }

    pub(in crate::session_playback::render) fn commit_instruments(&mut self) {
        let tracks = self.revision.arrangement().tracks();
        for (index, runtime) in self.mutable_instruments.iter_mut().enumerate() {
            if let Some(runtime) = runtime {
                let meter = tracks
                    .get(index)
                    .filter(|track| self.telemetry.device_metering && !track.instrument_bypassed)
                    .map(|track| track.instrument_meter.as_ref());
                runtime.commit_metered(meter);
            }
        }
    }

    pub(super) fn commit_playing_block<P: MediaPages + ?Sized>(
        &mut self,
        commit: PlayingBlockCommit<'_, '_, '_, P>,
    ) {
        let PlayingBlockCommit {
            output,
            output_offset,
            timing_run,
            tail_limit,
            performance_frame,
            arrangement_frame,
            arrangement_loop_pass,
            route_changed,
            capture,
            pages,
            daw_applied_main_gain,
        } = commit;
        if let Some((offset, start)) = timing_run
            && let Some(sink) = capture.as_mut()
        {
            sink.timing(
                offset,
                start,
                output_offset - offset,
                self.revision.session().timing(),
            );
        }
        self.main_chain.commit_block();
        if let Some(delay) = self.device_transitions.main_pass_delay.as_mut() {
            delay.process(output);
        }
        if !daw_applied_main_gain {
            self.revision.arrangement().master_mix().apply(output);
        }
        for chain in &mut self.device_chains {
            chain.commit_block();
        }
        for chain in self.source_effects.chains_mut() {
            chain.commit_block();
        }
        for chain in &mut self.return_chains {
            chain.commit_block();
        }
        self.return_effect_tails.commit_block();
        self.commit_instruments();
        for tail in self.tails.mutable_instruments[..tail_limit]
            .iter_mut()
            .flatten()
        {
            tail.commit_block();
        }
        for chain in self.tails.groups[..tail_limit].iter_mut().flatten() {
            chain.commit_block();
        }
        if tail_limit > 0 {
            self.tails.output_active[..tail_limit]
                .copy_from_slice(&self.tails.output_scratch[..tail_limit]);
        }
        std::mem::swap(&mut self.route_state.routes, &mut self.scratch.routes);
        self.route_state.pending_scene_follow = self.scratch.pending_scene_follow;
        std::mem::swap(&mut self.route_state.releases, &mut self.scratch.releases);
        std::mem::swap(
            &mut self.route_state.suppressions,
            &mut self.scratch.suppressions,
        );
        self.route_state.release_order = self.scratch.release_order;
        self.route_state.transitions.commit_scratch();
        self.clocks.performance_frame = performance_frame;
        self.clocks.arrangement_frame = arrangement_frame;
        self.clocks.arrangement_loop_pass = arrangement_loop_pass;
        self.clocks.interactive_start_frame = None;
        if let Some(fade) = self.device_transitions.jump_crossfade
            && !fade.active_at(performance_frame)
        {
            self.device_transitions.jump_crossfade = None;
            for route in &mut self.route_state.routes {
                route.jump_crossfade_outgoing = None;
            }
        }
        self.route_state.pending_shared_chase = None;
        self.route_state.pending_shared_live = None;
        if route_changed {
            self.advance_route_state_generation();
        }
        if let Some(pages) = pages {
            self.prefetch_upcoming_stream_pages(pages);
        }
    }

    pub(in super::super) fn with_render_scratch_and_scalar<T>(
        &mut self,
        f: impl FnOnce(
            &mut Self,
            &mut RenderScratch,
            Option<&mut crate::scalar_automation::StateSet>,
            Option<&mut crate::daw_modulation::DawModulationRuntime>,
        ) -> Result<T, SessionPlaybackError>,
    ) -> Result<T, SessionPlaybackError> {
        // Move only the existing scratch Boxes, then restore them on every result.
        // No callback allocation, new owner, or final source/graph drop occurs.
        let Some(mut render_scratch) = self.render_scratch.take() else {
            return Err(SessionPlaybackError::DeviceRuntime);
        };
        let mut scalar = self
            .native_input
            .native_parameter_state
            .as_deref_mut()
            .and_then(|state| state.scalar.take());
        let mut daw = self.daw_modulation.take();
        let result = f(
            self,
            &mut render_scratch,
            scalar.as_deref_mut(),
            daw.as_deref_mut(),
        );
        self.render_scratch = Some(render_scratch);
        if let Some(state) = self.native_input.native_parameter_state.as_deref_mut() {
            state.scalar = scalar;
        }
        self.daw_modulation = daw;
        result
    }

    pub(super) fn fill_scalar_automation_window<P: MediaPages + ?Sized>(
        &self,
        scalar: &mut Option<&mut crate::scalar_automation::StateSet>,
        pages: &mut Option<&mut P>,
        arrangement_frame: u64,
        frame_count: usize,
        output_offset: usize,
    ) -> Result<(), SessionPlaybackError> {
        let Some(scalar) = scalar.as_deref_mut() else {
            return Ok(());
        };
        let bindings = self
            .revision
            .scalar_automation
            .as_deref()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let endpoint = pages
            .as_deref_mut()
            .ok_or(SessionPlaybackError::MediaPagesUnavailable)?;
        let history = self.compensation.as_ref().map(|runtime| &runtime.delays);
        let origin = |source_offset| {
            arrangement_frame
                .checked_add(source_offset)
                .map(Some)
                .ok_or(crate::Invalid("scalar automation origin overflow"))
        };
        scalar
            .fill(
                bindings,
                endpoint,
                frame_count,
                output_offset,
                |delay, index| {
                    if delay == 0 {
                        origin(index as u64)
                    } else {
                        crate::compensation::CompensationRuntime::preview_stage_frame(
                            history,
                            delay,
                            index as u64,
                            origin,
                        )
                    }
                },
            )
            .map_err(|_| SessionPlaybackError::MediaPagesUnavailable)
    }

    /// Reconsider block routing as soon as the scalar preroll has supplied
    /// the missing running stamps, for both upstream and Main-only effects.
    pub(super) fn span_before_block_routing(&self, frames: usize) -> usize {
        let Some(runtime) = &self.compensation else {
            return frames;
        };
        match runtime
            .horizon()
            .saturating_sub(runtime.delays.running_stamp_streak())
        {
            0 => frames,
            missing => frames.min(missing as usize),
        }
    }

    pub(in crate::session_playback) fn retained_scene_follow(
        &self,
        pending: Option<PendingSceneFollow>,
    ) -> Option<PendingSceneFollow> {
        pending.filter(|follow| {
            matches!(
                self.revision
                    .session()
                    .scene_follow_action(follow.source_scene),
                Some(hex_project::SceneFollowAction::NextScene { .. })
            ) && self
                .revision
                .session()
                .scene_cell_range(follow.next_scene)
                .is_some()
        })
    }

    pub(in crate::session_playback) fn scene_follow_cell_target(
        &self,
        cell: crate::PreparedSessionCell,
    ) -> Option<RouteTarget> {
        match cell.content {
            crate::PreparedSessionCellContent::Stop => Some(RouteTarget::Silence),
            crate::PreparedSessionCellContent::Midi(clip) => {
                crate::session_inventory::EffectiveSessionMidi::new(
                    self.revision.session(),
                    self.midi_admission.as_ref(),
                )
                .midi_clip(clip)
                .is_some_and(|prepared| prepared.track == cell.track)
                .then_some(RouteTarget::Session(clip))
            }
            crate::PreparedSessionCellContent::Audio(clip) => self
                .revision
                .session()
                .audio_clip(clip)
                .is_some_and(|prepared| prepared.track == cell.track)
                .then_some(RouteTarget::Session(clip)),
        }
    }

    pub(in crate::session_playback) fn scene_follow_target_for_track(
        &self,
        follow: PendingSceneFollow,
        track: TrackId,
    ) -> Option<RouteTarget> {
        let (start, end) = self
            .revision
            .session()
            .scene_cell_range(follow.next_scene)?;
        for scene_position in start..end {
            let cell_index = self.revision.session().scene_cell_index(scene_position)?;
            let cell = self.revision.session().cells().get(cell_index).copied()?;
            if cell.track == track {
                return self.scene_follow_cell_target(cell);
            }
        }
        None
    }

    /// Stage a due deterministic next-scene follow action into `self.route_scratch`
    /// right before `apply_due_routes` executes, performing zero heap allocations.
    pub(in crate::session_playback) fn stage_due_scene_follow(&mut self, performance_frame: u64) {
        let Some(follow) = self.scratch.pending_scene_follow else {
            return;
        };
        if follow.trigger_frame > performance_frame {
            return;
        }
        self.scratch.pending_scene_follow = None;
        let Some((start, end)) = self.revision.session().scene_cell_range(follow.next_scene) else {
            return;
        };
        for scene_position in start..end {
            let Some(cell_index) = self.revision.session().scene_cell_index(scene_position) else {
                continue;
            };
            let Some(cell) = self.revision.session().cells().get(cell_index).copied() else {
                continue;
            };
            let Some(target) = self.scene_follow_cell_target(cell) else {
                continue;
            };
            let Some(track_index) = self
                .scratch
                .routes
                .iter()
                .position(|route| route.id == cell.track)
            else {
                continue;
            };
            if self.scratch.routes[track_index]
                .pending
                .is_none_or(|existing| existing.frame > performance_frame)
            {
                self.scratch.routes[track_index].pending = Some(PendingRoute {
                    committed: false,
                    note_chase: follow.note_chase,
                    frame: performance_frame,
                    beat: follow.trigger_beat,
                    target,
                    scene: Some(follow.next_scene),
                    current_reservation: None,
                });
            }
        }
        self.scratch.pending_scene_follow =
            self.plan_scene_follow(follow.next_scene, follow.trigger_beat, follow.note_chase);
    }

    pub(super) fn apply_due_routes(
        &mut self,
        performance_frame: u64,
        arrangement_frame: u64,
        arrangement_loop_pass: u64,
        interactive_onset_floor: Option<crate::midi_compile::InteractiveOnsetFloor>,
    ) -> Result<(bool, bool), SessionPlaybackError> {
        let mut captured_release = false;
        let mut applied_route = false;
        self.preflight_current_due_routes(performance_frame, arrangement_frame)?;
        self.preflight_shared_due_routes(performance_frame)?;
        let destinations = DueDestinations::new(self.revision.arrangement().tracks())?;
        // Validate every shared restart identity before cutting any speculative
        // gate. Selected MIDI roots may own several independent destinations.
        for (index, route) in self.scratch.routes.iter().enumerate() {
            if route
                .pending
                .is_none_or(|pending| pending.frame > performance_frame)
            {
                continue;
            }
            for destination in destinations.for_root(index) {
                if self.revision.source_routing().is_shared(destination)
                    || self.shared_source_runtime_index(destination).is_some()
                {
                    self.scratch.routes[destination]
                        .current_incarnation
                        .checked_add(1)
                        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                }
            }
        }

        for index in 0..self.scratch.routes.len() {
            let Some(pending) = self.scratch.routes[index]
                .pending
                .filter(|pending| pending.frame <= performance_frame)
            else {
                continue;
            };
            let owner = self.scratch.routes[index].owner;
            let current_plan = self
                .scratch
                .current_route_cut
                .get_mut(index)
                .and_then(Option::take);
            if self.current_sampler_route_track(index) {
                let plan = current_plan.ok_or(SessionPlaybackError::InvalidCommand)?;
                if plan.current_sampler_cut {
                    self.mutable_instruments
                        .get_mut(index)
                        .and_then(Option::as_mut)
                        .ok_or(SessionPlaybackError::MutableInstrumentRuntime)?
                        .cut_speculative_gate_deadlines_at(plan.frame);
                    self.scratch.routes[index].current_incarnation = plan.incarnation;
                    self.scratch.routes[index].current_first_frame = true;
                }
                self.scratch.routes[index].owner = plan.owner;
                self.scratch.routes[index].pending = None;
                let fade = self.audio_release_fade();
                super::audio_release::begin(
                    &mut self.scratch.routes[index],
                    owner,
                    performance_frame,
                    fade,
                )?;
                let track = self.scratch.routes[index].id;
                let applied_beat = timing_view_for(
                    self.revision.session(),
                    self.periodic_tempo(),
                    self.clocks.anchor,
                )
                .frame_to_beat(performance_frame)
                .unwrap_or(pending.beat);
                if owner != plan.owner || matches!(pending.target, RouteTarget::Session(_)) {
                    self.route_state.transitions.stage(
                        route_transitions::AppliedSessionRouteTransition {
                            track,
                            scene: pending.scene,
                            previous: owner.into(),
                            target: plan.owner.into(),
                            performance_frame,
                            content_frame: arrangement_frame,
                            loop_pass: arrangement_loop_pass,
                            beat: applied_beat,
                        },
                    );
                }
                self.scratch.suppressions.retain(|e| e.track != track);
                applied_route = true;
                continue;
            }
            for destination in destinations.for_root(index) {
                // Match command admission even for a sole source owner. Its
                // sounding voices must receive the same cut as an immediate stop.
                let receiver = self.shared_source_runtime_index(destination);
                if receiver.is_some() || self.revision.source_routing().is_shared(destination) {
                    self.scratch.routes[destination].current_incarnation = self.scratch.routes
                        [destination]
                        .current_incarnation
                        .checked_add(1)
                        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                    if let Some(receiver) = receiver
                        && let Some(runtime) = self
                            .mutable_instruments
                            .get_mut(receiver)
                            .and_then(Option::as_mut)
                    {
                        runtime.cut_contributor_speculative_at(
                            self.scratch.routes[destination].id,
                            performance_frame,
                        );
                        continue;
                    }
                }
                if self
                    .mutable_instruments
                    .get(destination)
                    .and_then(Option::as_ref)
                    .is_some_and(|runtime| !runtime.speculative_is_quiescent())
                {
                    return Err(SessionPlaybackError::MutableInstrumentActive);
                }
                if transition_captures(owner, pending.target) {
                    self.capture_outgoing(
                        destination,
                        owner,
                        arrangement_frame,
                        performance_frame,
                        interactive_onset_floor,
                    )?;
                    captured_release = true;
                }
            }
            let is_audio = matches!(pending.target, RouteTarget::Session(clip) if self.revision.session().audio_clip(clip).is_some());
            let target_beat = if matches!(pending.target, RouteTarget::Session(_)) && !is_audio {
                timing_view_for(
                    self.revision.session(),
                    self.periodic_tempo(),
                    self.clocks.anchor,
                )
                .frame_to_beat(performance_frame)
                .map_err(|_| SessionPlaybackError::TempoConversion)?
            } else {
                pending.beat
            };
            let next_owner = if let Some(plan) = current_plan {
                plan.owner
            } else {
                self.owner_for_target(
                    pending.target,
                    target_beat,
                    performance_frame,
                    pending.note_chase,
                )?
            };
            self.scratch.routes[index].owner = next_owner;
            self.scratch.routes[index].pending = None;
            let fade = self.audio_release_fade();
            super::audio_release::begin(
                &mut self.scratch.routes[index],
                owner,
                performance_frame,
                fade,
            )?;
            let applied_beat = if matches!(pending.target, RouteTarget::Session(_)) && !is_audio {
                target_beat
            } else {
                timing_view_for(
                    self.revision.session(),
                    self.periodic_tempo(),
                    self.clocks.anchor,
                )
                .frame_to_beat(performance_frame)
                .unwrap_or(pending.beat)
            };
            if owner != next_owner || matches!(pending.target, RouteTarget::Session(_)) {
                self.route_state.transitions.stage(
                    route_transitions::AppliedSessionRouteTransition {
                        track: self.scratch.routes[index].id,
                        scene: pending.scene,
                        previous: owner.into(),
                        target: next_owner.into(),
                        performance_frame,
                        content_frame: arrangement_frame,
                        loop_pass: arrangement_loop_pass,
                        beat: applied_beat,
                    },
                );
            }
            applied_route = true;
            if !self.scratch.suppressions.is_empty() && transition_captures(owner, pending.target) {
                for destination in destinations.for_root(index) {
                    let track = self.scratch.routes[destination].id;
                    self.scratch
                        .suppressions
                        .retain(|entry| entry.track != track);
                }
            }
        }
        Ok((captured_release, applied_route))
    }
}
