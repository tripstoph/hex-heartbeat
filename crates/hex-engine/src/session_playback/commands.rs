use super::*;

mod outgoing_capture;
mod pause_analytic;
mod route_plan;
mod route_transition;
mod transport;

pub(super) use route_transition::transition_captures;

impl SessionPlayback {
    pub fn apply(&mut self, command: SessionPlaybackCommand) -> Result<(), SessionPlaybackError> {
        self.admits_transport(&command)?;
        self.handoff_policy.candidate_admission_open = false;
        if self.handoff_policy.linear_arrangement_export
            && matches!(
                command,
                SessionPlaybackCommand::LaunchClip { .. }
                    | SessionPlaybackCommand::LaunchClipWithNoteChase { .. }
                    | SessionPlaybackCommand::CueMidiClip { .. }
                    | SessionPlaybackCommand::LaunchScene { .. }
                    | SessionPlaybackCommand::LaunchSceneWithNoteChase { .. }
                    | SessionPlaybackCommand::LaunchSceneTracks { .. }
                    | SessionPlaybackCommand::StopTrack { .. }
                    | SessionPlaybackCommand::StopAllClips { .. }
                    | SessionPlaybackCommand::BackToArrangement { .. }
                    | SessionPlaybackCommand::CancelPending { .. }
            )
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        self.apply_admitted(command)
    }

    /// Refusals that depend only on this runtime's prepared shape, not on its
    /// clock or voice state. A declicked Pause/Stop is checked here when it is
    /// requested, before its fade begins.
    pub(crate) fn admits_transport(
        &self,
        command: &SessionPlaybackCommand,
    ) -> Result<(), SessionPlaybackError> {
        if self.handoff_policy.stopped_input.is_some()
            && !matches!(
                command,
                SessionPlaybackCommand::Stop
                    | SessionPlaybackCommand::Pause
                    | SessionPlaybackCommand::Seek(_)
            )
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        if self.handoff_policy.current_sampler_console
            && matches!(
                command,
                SessionPlaybackCommand::Pause | SessionPlaybackCommand::Seek(1..)
            )
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        if self.revision.requires_control_sampler_sources()
            && !self.handoff_policy.current_sampler_console
            && !matches!(
                &command,
                SessionPlaybackCommand::Play
                    | SessionPlaybackCommand::Stop
                    | SessionPlaybackCommand::Seek(0)
            )
        {
            return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                "sampler supports frame-zero offline export only",
            ));
        }
        Ok(())
    }

    /// Validate PlayFrom without changing the running playback before a fade.
    pub(crate) fn admits_play_from(&self, frame: u64) -> Result<(), SessionPlaybackError> {
        if self.handoff_policy.stopped_input.is_some() {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        if self.handoff_policy.linear_arrangement_export
            || self.revision.requires_control_sampler_sources()
        {
            self.admits_transport(&SessionPlaybackCommand::Seek(frame))?;
            self.admits_transport(&SessionPlaybackCommand::Play)
        } else {
            self.play_from_coordinates(frame).map(|_| ())
        }
    }

    /// The interactive transport keeps feeding silence to effects. Internal
    /// pauses for isolated monitors and graph preparation still freeze history.
    pub(crate) fn monitor_paused_effects(&mut self) {
        self.handoff_policy.ringing_effects = self.has_active_effect_tail();
        if self.handoff_policy.ringing_effects {
            self.handoff_policy.monitor_source_releases = true;
        }
    }

    pub(crate) fn monitoring_ringing_effects(&self) -> bool {
        !self.clocks.playing && self.handoff_policy.ringing_effects
    }

    /// Audio clips can leave a ringing chain even without an instrument to
    /// release. Drain it on the zero-input monitor clock. Latency alone may
    /// hold future clip PCM and must not start monitoring.
    fn has_active_effect_tail(&self) -> bool {
        self.source_effects.has_monitor_tail()
            || self
                .device_chains
                .iter()
                .chain(&self.return_chains)
                .chain(std::iter::once(&self.main_chain))
                .any(|chain| {
                    let range = 0..chain.len();
                    !chain.committed_range_is_quiescent(range.clone())
                        && chain.output_tail_for_range(range)
                            != Some(hex_lattice::OutputTail::Finite { max_tail_frames: 0 })
                })
    }

    fn apply_admitted(
        &mut self,
        command: SessionPlaybackCommand,
    ) -> Result<(), SessionPlaybackError> {
        match command {
            SessionPlaybackCommand::Play => {
                if !self.clocks.playing {
                    self.end_paused_source_interval();
                }
                if !self.clocks.playing
                    && let Some(keyboard) = &mut self.live_input.computer_keyboard
                    && self.revision.arrangement().tracks().iter().any(|track| {
                        track.canonical_track_id() == Some(keyboard.track())
                            && track.source_input_enabled()
                    })
                {
                    keyboard.clear_committed_muted_source_onsets();
                }
                self.handoff_policy.ringing_effects = false;
                self.clocks.playing = true;
            }
            SessionPlaybackCommand::Pause => {
                self.invalidate_native_parameter_input();
                if self.clocks.playing {
                    // Pause releases every held instrument note and never
                    // re-chases it on resume; only new note-ons play (#4139).
                    // Analytic routes capture releases and suppress the held
                    // occurrences. Every instrument track binds a native
                    // source, so its mutable runtime is a source owner and is
                    // cut below and rendered while paused. Only sampler-only
                    // offline export lacks one, and it refuses Pause.
                    self.pause_analytic_sources()?;
                    self.route_state.pending_shared_chase = None;
                    self.route_state.pending_shared_live = None;
                    self.foreign_arrangement.cut();
                    if let Some(router) = self.aux_routers.processor_midi_router.as_deref_mut() {
                        router.request_release_flush();
                    }
                    // A removed receiver may already own a detached release.
                    // Only explicit discontinuities reset admitted monitoring.
                    if !self.handoff_policy.monitor_source_releases
                        && self.revision.arrangement().tracks().iter().any(|track| {
                            track.source_id().is_some() && track.receives_source_audio()
                        })
                        && !self.can_freeze_idle_latency_history()
                    {
                        self.handoff_policy.monitor_source_releases = true;
                    }
                    for runtime in self
                        .mutable_instruments
                        .iter_mut()
                        .flatten()
                        .filter(|runtime| runtime.is_source_owner())
                    {
                        runtime.cut_gate_deadlines_at(self.clocks.performance_frame);
                    }
                    for tail in self.tails.mutable_instruments.iter_mut().flatten() {
                        if !tail.is_powering_off() && tail.runtime.is_source_owner() {
                            tail.runtime
                                .cut_gate_deadlines_at(self.clocks.performance_frame);
                        }
                    }
                }
                self.clocks.playing = false;
                for route in &mut self.route_state.routes {
                    route.midi_paste = None;
                }
                self.aux_routers.browser_audition.voices = Default::default();
            }
            SessionPlaybackCommand::Stop => {
                self.route_state.pending_scene_follow = None;
                self.end_paused_source_interval();
                self.clear_gain_recording_override();
                self.invalidate_native_parameter_input();
                if self.stop_transport() {
                    self.advance_route_state_generation();
                }
            }
            SessionPlaybackCommand::Seek(frame) => {
                self.route_state.pending_scene_follow = None;
                self.seek(frame)?;
                self.clear_gain_recording_override();
                self.invalidate_native_parameter_input();
            }
            SessionPlaybackCommand::CancelPending { track } => {
                if self.route_state.routes.iter().any(|route| {
                    track.is_none_or(|id| id == route.id)
                        && route.pending.is_some_and(|pending| pending.committed)
                }) {
                    return Err(SessionPlaybackError::InvalidCommand);
                }
                let mut changed = false;
                if let Some(track) = track {
                    let index = self.route_index(track)?;
                    changed = self.route_state.routes[index].pending.take().is_some();
                } else {
                    changed |= self.route_state.pending_scene_follow.take().is_some();
                    for route in &mut self.route_state.routes {
                        changed |= route.pending.take().is_some();
                    }
                }
                if changed {
                    self.advance_route_state_generation();
                }
            }
            command => self.apply_route_command(command)?,
        }
        Ok(())
    }

    /// A stopped preroll preserves authored state until an input actually needs
    /// the source kernel. Its first live activation releases those clip gates
    /// before monitoring; subsequent input replacement preserves source age.
    pub(crate) fn activate_source_monitor_on_control(
        &mut self,
    ) -> Result<(), SessionPlaybackError> {
        if !self.clocks.playing && !self.handoff_policy.monitor_source_releases {
            self.pause_analytic_sources()?;
            for runtime in self
                .mutable_instruments
                .iter_mut()
                .flatten()
                .filter(|runtime| runtime.is_source_owner())
            {
                runtime.cut_gate_deadlines_at(self.clocks.performance_frame);
            }
            for tail in self.tails.mutable_instruments.iter_mut().flatten() {
                if !tail.is_powering_off() && tail.runtime.is_source_owner() {
                    tail.runtime
                        .cut_gate_deadlines_at(self.clocks.performance_frame);
                }
            }
        }
        self.handoff_policy.monitor_source_releases = true;
        Ok(())
    }

    fn end_paused_source_interval(&mut self) {
        if let Some(monitor) = &mut self.live_input.paused_source_monitor {
            monitor.end_resident_interval();
        }
    }

    pub(crate) fn cut_retained_foreign_gates_from(&mut self, previous: &mut Self) {
        // Exact source identity also proves the prepared generator index order.
        if Arc::ptr_eq(&self.revision, &previous.revision) {
            self.clocks.authored_epoch = previous.clocks.authored_epoch;
            self.foreign_arrangement
                .cut_retained_gates_from(&mut previous.foreign_arrangement);
        }
    }
}
