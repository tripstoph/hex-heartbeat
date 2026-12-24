//! Per-track route transition validation, shared-source capacity checks, and staging.
use super::*;

struct RouteTransitionPlan {
    index: usize,
    target: RouteTarget,
    scene: Option<hex_project::SceneId>,
    owner: RouteOwner,
    next_owner: RouteOwner,
    moment: TransitionMoment,
    has_clip_volume: bool,
    proven_current: bool,
    has_origin_override: bool,
    current_reservation: Option<CurrentRouteReservation>,
}

impl SessionPlayback {
    /// A MIDI contributor borrows its source's sole receiver runtime. Returning
    /// an index does not transfer its DSP or resource lease to the contributor.
    pub(in crate::session_playback) fn shared_source_runtime_index(
        &self,
        contributor: usize,
    ) -> Option<usize> {
        let routing = self.revision.source_routing();
        let receiver = routing.receiver_index(contributor)?;
        self.mutable_instruments
            .get(receiver)
            .and_then(Option::as_ref)
            .filter(|runtime| routing.is_shared(contributor) || runtime.is_source_owner())
            .map(|_| receiver)
    }

    /// Reserve authored and live source ledgers plus every prospective contributor's
    /// full admitted voice envelope. Released voices stay charged through their
    /// quiet deadline. Silence is always allowed to release notes, even when a
    /// new launch would exceed the source's capacity.
    pub(in crate::session_playback) fn check_shared_transition_capacity(
        &self,
        root: usize,
        next_owner: RouteOwner,
        frame: u64,
        speculative: bool,
    ) -> Result<(), SessionPlaybackError> {
        if matches!(
            next_owner,
            RouteOwner::Silence | RouteOwner::SessionAudio { .. }
        ) {
            return Ok(());
        }
        let routing = self.revision.source_routing();
        for receiver in 0..self.scratch.routes.len() {
            let Some(runtime) = self.mutable_instruments[receiver].as_ref() else {
                continue;
            };
            if !routing.is_shared(receiver) || routing.receiver_index(receiver) != Some(receiver) {
                continue;
            }
            let contributors = routing.contributors(receiver);
            let affected = contributors.iter().any(|&index| {
                let index = usize::from(index);
                self.revision.arrangement().tracks()[index]
                    .midi_source_index
                    .unwrap_or(index)
                    == root
            });
            if !affected {
                continue;
            }
            let mut charge = runtime
                .transition_proofs(speculative)
                .iter()
                .filter(|occurrence| occurrence.quiet_deadline_frame > frame)
                .count()
                .checked_add(runtime.transition_live_count(speculative))
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            for &contributor in contributors {
                let index = usize::from(contributor);
                let track = &self.revision.arrangement().tracks()[index];
                if !track.source_input_enabled() {
                    continue;
                }
                let owner = if track.midi_source_index.unwrap_or(index) == root {
                    next_owner
                } else {
                    effective_midi_route(&self.revision, &self.scratch.routes, index)?.owner
                };
                if matches!(owner, RouteOwner::Arrangement | RouteOwner::Session { .. }) {
                    charge = charge
                        .checked_add(self.source_voice_envelope(index))
                        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                }
            }
            if charge
                > runtime
                    .max_active_occurrences()
                    .min(runtime.transition_proof_capacity())
            {
                return Err(SessionPlaybackError::SharedSourceVoiceCapacity);
            }
        }
        Ok(())
    }

    fn validate_route_destinations(
        &mut self,
        plan: &RouteTransitionPlan,
        destinations: std::ops::Range<usize>,
    ) -> Result<(), SessionPlaybackError> {
        for destination in destinations {
            let track = &self.revision.arrangement().tracks()[destination];
            if track.midi_source_index.unwrap_or(destination) != plan.index {
                continue;
            }
            if plan.has_clip_volume
                && track
                    .foreign_instrument
                    .as_ref()
                    .is_some_and(|node| !node.bypassed)
            {
                return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                    "console clip volume is unavailable for vst3 instruments",
                ));
            }
            if !plan.proven_current
                && self.shared_source_runtime_index(destination).is_none()
                && self
                    .mutable_instruments
                    .get(destination)
                    .and_then(Option::as_ref)
                    .is_some()
                && (plan.next_owner != plan.owner || plan.has_origin_override)
            {
                if plan.moment.target_frame > self.clocks.performance_frame && self.clocks.playing {
                    return Err(SessionPlaybackError::MutableInstrumentRouteBoundary);
                }
                if self.mutable_instruments[destination]
                    .as_ref()
                    .is_some_and(|runtime| !runtime.committed_is_quiescent())
                {
                    return Err(SessionPlaybackError::MutableInstrumentActive);
                }
                if matches!(plan.next_owner, RouteOwner::Arrangement)
                    && self.mutable_destination_has_active_occurrence(
                        destination,
                        plan.next_owner,
                        plan.moment.source_frame,
                    )?
                {
                    return Err(SessionPlaybackError::MutableInstrumentChase);
                }
            }
        }
        Ok(())
    }

    fn apply_immediate_route_transition(
        &mut self,
        plan: &RouteTransitionPlan,
        destinations: std::ops::Range<usize>,
    ) -> Result<(), SessionPlaybackError> {
        let fade = self.audio_release_fade();
        if !plan.proven_current && transition_captures(plan.owner, plan.target) {
            for destination in destinations.clone() {
                if self.revision.arrangement().tracks()[destination]
                    .midi_source_index
                    .unwrap_or(destination)
                    == plan.index
                {
                    if self.shared_source_runtime_index(destination).is_some() {
                        self.scratch.routes[destination].current_incarnation = self.scratch.routes
                            [destination]
                            .current_incarnation
                            .checked_add(1)
                            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                    } else {
                        self.capture_outgoing(
                            destination,
                            plan.owner,
                            plan.moment.source_frame,
                            plan.moment.performance_frame,
                            self.interactive_note_onset_floor(),
                        )?;
                    }
                }
            }
        }
        let route = self
            .scratch
            .routes
            .get_mut(plan.index)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        let track_id = route.id;
        route.pending = None;
        route.owner = plan.next_owner;
        if self.clocks.playing {
            audio_release::begin(route, plan.owner, plan.moment.performance_frame, fade)?;
        }
        if let Some(reservation) = plan.current_reservation {
            route.current_incarnation = reservation.incarnation;
            route.current_first_frame = true;
        }
        if plan.owner != plan.next_owner || matches!(plan.target, RouteTarget::Session(_)) {
            self.route_state
                .transitions
                .stage(route_transitions::AppliedSessionRouteTransition {
                    track: track_id,
                    scene: plan.scene,
                    previous: plan.owner.into(),
                    target: plan.next_owner.into(),
                    performance_frame: plan.moment.performance_frame,
                    content_frame: plan.moment.source_frame,
                    loop_pass: self.clocks.arrangement_loop_pass,
                    beat: plan.moment.target_beat,
                });
        }
        for destination in destinations {
            if self.scratch.suppressions.is_empty() {
                break;
            }
            if self.revision.arrangement().tracks()[destination]
                .midi_source_index
                .unwrap_or(destination)
                == plan.index
            {
                let id = self.scratch.routes[destination].id;
                self.scratch.suppressions.retain(|entry| entry.track != id);
            }
        }
        Ok(())
    }

    pub(super) fn set_route(
        &mut self,
        index: usize,
        target: RouteTarget,
        scene: Option<hex_project::SceneId>,
        moment: TransitionMoment,
        origin_override: Option<SessionMidiOrigin>,
        note_chase: crate::NoteChase,
    ) -> Result<(), SessionPlaybackError> {
        let route = self
            .scratch
            .routes
            .get(index)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        if route.pending.is_some_and(|pending| pending.committed) {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        let owner = route.owner;
        let next_owner = match (
            self.owner_for_target(
                target,
                moment.target_beat,
                moment.performance_frame,
                note_chase,
            )?,
            origin_override,
        ) {
            (RouteOwner::Session { clip, .. }, Some(origin)) => RouteOwner::Session {
                clip,
                origin,
                note_chase,
            },
            (owner, None) => owner,
            _ => return Err(SessionPlaybackError::InvalidCommand),
        };
        let has_clip_volume = match next_owner {
            RouteOwner::Session { clip, .. } => self
                .revision
                .session()
                .midi_clip(clip)
                .is_some_and(|clip| clip.volume_program().is_some()),
            _ => false,
        };
        if next_owner != owner || matches!(target, RouteTarget::Session(_)) {
            self.check_shared_transition_capacity(index, next_owner, moment.target_frame, false)?;
        }
        let proven_current = self.current_sampler_route_track(index);
        let current_reservation = if proven_current
            && (next_owner != owner || matches!(target, RouteTarget::Session(_)))
        {
            let delta = moment
                .target_frame
                .checked_sub(moment.performance_frame)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            let arrangement_cut = moment
                .source_frame
                .checked_add(delta)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            Some(self.current_route_reservation(
                index,
                next_owner,
                moment.performance_frame,
                moment.target_frame,
                arrangement_cut,
                false,
            )?)
        } else {
            None
        };
        let destinations = if moment.midi_fanout[index / 64] & (1 << (index % 64)) != 0 {
            0..self.scratch.routes.len()
        } else {
            index..index + 1
        };
        let plan = RouteTransitionPlan {
            index,
            target,
            scene,
            owner,
            next_owner,
            moment,
            has_clip_volume,
            proven_current,
            has_origin_override: origin_override.is_some(),
            current_reservation,
        };
        self.validate_route_destinations(&plan, destinations.clone())?;
        if moment.immediate {
            self.apply_immediate_route_transition(&plan, destinations)?;
        } else {
            let route = self
                .scratch
                .routes
                .get_mut(index)
                .ok_or(SessionPlaybackError::UnknownTrack)?;
            if next_owner != owner && audio_release::conflicts(route, moment.target_frame) {
                return Err(SessionPlaybackError::ReleaseBankFull);
            }
            route.pending = Some(PendingRoute {
                committed: false,
                note_chase,
                frame: moment.target_frame,
                beat: moment.target_beat,
                target,
                scene,
                current_reservation,
            });
        }
        Ok(())
    }
}

pub(in crate::session_playback) fn transition_captures(
    owner: RouteOwner,
    target: RouteTarget,
) -> bool {
    !matches!(
        (owner, target),
        (RouteOwner::Arrangement, RouteTarget::Arrangement)
            | (RouteOwner::Silence, RouteTarget::Silence)
    )
}
