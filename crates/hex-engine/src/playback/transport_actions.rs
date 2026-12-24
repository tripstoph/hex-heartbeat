//! Transport commands, de-clicked fades, device-insert cuts, metering, and MIDI capture on `Playback`.
use super::*;

impl Playback {
    /// Compatibility transport entry point. Callback code uses `try_apply_action`
    /// so Session query errors are reported through typed rejection telemetry.
    pub fn apply(&mut self, command: PlaybackCommand) {
        let _ = self.try_apply_action(PlaybackAction::Transport(command));
    }

    /// Apply immediately. A pending declicked Pause/Stop completes first.
    pub fn try_apply_action(&mut self, action: PlaybackAction) -> Result<(), PlaybackActionError> {
        self.admit_note_chase_action(action)?;
        self.release_device_insert_cut();
        self.complete_transport_fade();
        self.apply_now(action)
    }

    /// Apply with the transport declick described in `transport_fade`: a
    /// Pause/Stop, Seek or PlayFrom while playing is admitted now and applied
    /// after its fade, a Seek or PlayFrom then ramping in at its target.
    /// Starting from rest ramps in briefly only inside Arrangement audio.
    /// A deferred refusal falls back to Stop and is reported once by
    /// `take_transport_fade_failure`.
    pub fn try_apply_declicked_action(
        &mut self,
        action: PlaybackAction,
    ) -> Result<(), PlaybackActionError> {
        self.admit_note_chase_action(action)?;
        self.release_device_insert_cut();
        self.complete_transport_fade();
        if (transport_fade::fades_out(action) || transport_fade::seeks(action)) && self.playing() {
            self.admit_declicked_stop(action)?;
            self.transport_fade.begin_out(action);
            return Ok(());
        }
        let stopped = !self.playing();
        self.apply_now(action)?;
        if stopped
            && self.playing()
            && let Some(fade) = transport_fade::start_fade(action)
        {
            self.begin_arrangement_start(fade);
        }
        Ok(())
    }

    /// Apply the short start ramp after a stopped Arrangement transport starts,
    /// including when a streamed start has waited for its pages to commit.
    pub(crate) fn begin_arrangement_start(&mut self, fade: PlaybackStartFade) {
        if fade == PlaybackStartFade::PreserveOnset {
            self.transport_fade.begin_in(0);
            return;
        }
        let position = self.position();
        let starts_loop = self
            .arrangement_loop_state()
            .and_then(|state| state.active_region)
            .is_some_and(|(start, _)| start == position);
        let frames = if position != 0 && !starts_loop && self.cuts_arrangement_audio(position, true)
        {
            transport_fade::audition_frames(self.sample_rate())
        } else {
            0
        };
        self.transport_fade.begin_audition_in(frames);
    }

    /// Length of the output bridge for a priority Stop through Arrangement audio.
    /// The host can smooth the last emitted PCM without running the stopped graph.
    pub fn priority_stop_fade_frames(&self) -> u32 {
        if self.playing() && self.cuts_arrangement_audio(self.position(), false) {
            transport_fade::audition_frames(self.sample_rate())
        } else {
            0
        }
    }

    fn cuts_arrangement_audio(&self, position: u64, preserve_onsets: bool) -> bool {
        let mut interior = false;
        for (index, track) in self.project.tracks().iter().enumerate() {
            if !track.audio_content_enabled()
                || track.mix().muted()
                || self.session_route_status(index).is_some_and(|route| {
                    !matches!(route.owner, crate::SessionPlaybackOwner::Arrangement)
                })
            {
                continue;
            }
            let mut onset = false;
            crate::clip_index::visit_audio(
                &track.clip_index,
                &track.clips,
                position,
                position.saturating_add(1),
                false,
                |clip, position, _, _| {
                    if clip.active && position < clip.end {
                        onset |= clip.start == position;
                        interior |= clip.start < position;
                    }
                },
            );
            if preserve_onsets && onset {
                return false;
            }
        }
        interior
    }

    /// Apply a pending declicked Pause/Stop now, at the current frame, so
    /// a host can settle its own transport effects before a later action.
    pub fn finish_transport_fade(&mut self) {
        self.complete_transport_fade();
    }

    /// The Pause/Stop whose fade is in progress, if any.
    pub fn pending_transport_fade(&self) -> Option<PlaybackAction> {
        self.transport_fade.pending()
    }

    /// Begin an output fade for a confirmed graph insert on a playing Session
    /// runtime. The callback owns the decision and must install or release the
    /// cut. Ordinary transport actions and priority Stop supersede it.
    pub fn begin_device_insert_cut(&mut self) -> bool {
        self.runtime
            .session()
            .is_some_and(crate::SessionPlayback::playing)
            && self.transport_fade.begin_device_insert_cut()
    }

    /// Frames to the cut if a fresh insert fade starts on this callback.
    pub fn device_insert_fade_frames(&self) -> u32 {
        transport_fade::fade_frames(self.sample_rate())
    }

    /// Rate-scaled transport declick ramp length `F` in frames.
    pub fn transport_fade_frames(&self) -> u32 {
        transport_fade::fade_frames(self.sample_rate())
    }

    /// Ramp the project mix up over `frames` (clamped to `F`) so a streamed
    /// seek transition resumes smoothly after its fade-out or cancellation.
    pub fn begin_transport_fade_in(&mut self, frames: u32) {
        let limit = transport_fade::fade_frames(self.sample_rate());
        self.transport_fade.begin_in(frames.min(limit));
    }

    pub(crate) fn preview_stream_device_insert(
        &mut self,
        previous: &mut Self,
        fade_remaining: u32,
        maximum_frames: usize,
        ordinary: bool,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<crate::StreamChunkWindow, PlaybackHandoffError> {
        let unavailable = PlaybackHandoffError::RuntimeFenceChanged;
        if previous.device_insert_held() != (fade_remaining == 0) {
            return Err(unavailable);
        }
        let next = self.runtime.session_mut().ok_or(unavailable)?;
        let previous = previous.runtime.session_mut().ok_or(unavailable)?;
        next.preview_stream_device_insert(previous, fade_remaining, maximum_frames, ordinary, visit)
            .map_err(PlaybackHandoffError::Session)
    }

    /// The output is silent and the Session clock is frozen at the fade end.
    pub fn device_insert_held(&self) -> bool {
        self.transport_fade.device_insert_held()
    }

    /// The callback still owns a fade out or a silent cut for this insert.
    pub fn device_insert_cut_pending(&self) -> bool {
        self.transport_fade.device_insert_cut_pending()
    }

    /// Exact worker bindings displaced by an approved cut. Read on control
    /// from the returned old graph before releasing it.
    pub fn retired_foreign_instruments(
        &self,
    ) -> impl Iterator<Item = hex_lattice_contract::ForeignProcessorBinding> + '_ {
        self.runtime
            .session()
            .into_iter()
            .flat_map(|runtime| runtime.retired_foreign_instruments())
    }

    /// Restore the predecessor after a refusal, or resume the successor after
    /// it has inherited the silent cut. The full output ramps up from the
    /// current gain, without issuing a transport command or resetting history.
    pub fn release_device_insert_cut(&mut self) {
        let frames = transport_fade::fade_frames(self.sample_rate());
        if self.transport_fade.release_device_insert_cut(frames)
            && let Some(runtime) = self.runtime.session_mut()
        {
            runtime.set_playing_at_device_insert_cut(true);
        }
    }

    /// One deferred Pause/Stop refusal recorded at its fade end.
    pub fn take_transport_fade_failure(&mut self) -> Option<PlaybackActionRejection> {
        self.transport_fade.take_failure()
    }

    /// The latest deferred Pause/Stop completion and its audible end frame,
    /// reported once. Stop resets the transport position to zero, so this is
    /// the only place its audible end is observable.
    pub fn take_transport_fade_completion(&mut self) -> Option<TransportFadeCompletion> {
        self.transport_fade.take_completion()
    }

    fn admit_note_chase_action(&self, action: PlaybackAction) -> Result<(), PlaybackActionError> {
        if let PlaybackAction::Transport(PlaybackCommand::PlayFromWithNoteChase {
            note_chase: NoteChase::Off,
            ..
        }) = action
        {
            match &self.runtime {
                PlaybackRuntime::Session(runtime) => runtime
                    .admits_note_chase(NoteChase::Off)
                    .map_err(PlaybackActionError::Session)?,
                PlaybackRuntime::Unavailable(error) => {
                    return Err(PlaybackActionError::SessionUnavailable(*error));
                }
            }
        }
        Ok(())
    }

    fn admit_declicked_stop(&self, action: PlaybackAction) -> Result<(), PlaybackActionError> {
        if let PlaybackAction::Transport(
            PlaybackCommand::PlayFrom(frame) | PlaybackCommand::PlayFromWithNoteChase { frame, .. },
        ) = action
        {
            return match &self.runtime {
                PlaybackRuntime::Session(runtime) => runtime
                    .admits_play_from(frame)
                    .map_err(PlaybackActionError::Session),
                PlaybackRuntime::Unavailable(_) => Ok(()),
            };
        }
        let command = match action {
            PlaybackAction::Transport(PlaybackCommand::Pause) => {
                crate::SessionPlaybackCommand::Pause
            }
            PlaybackAction::Transport(PlaybackCommand::Stop) => crate::SessionPlaybackCommand::Stop,
            PlaybackAction::Transport(PlaybackCommand::Seek(frame)) => {
                crate::SessionPlaybackCommand::Seek(frame)
            }
            PlaybackAction::Session(command) => command,
            _ => {
                return Err(PlaybackActionError::Session(
                    crate::SessionPlaybackError::InvalidCommand,
                ));
            }
        };
        match &self.runtime {
            PlaybackRuntime::Session(runtime) => runtime
                .admits_transport(&command)
                .map_err(PlaybackActionError::Session),
            PlaybackRuntime::Unavailable(error) if matches!(action, PlaybackAction::Session(_)) => {
                Err(PlaybackActionError::SessionUnavailable(*error))
            }
            PlaybackRuntime::Unavailable(_) => Ok(()),
        }
    }

    /// Apply a pending declicked Pause/Stop now, at the current frame.
    pub(super) fn complete_transport_fade(&mut self) {
        let Some(action) = self.transport_fade.take_pending() else {
            return;
        };
        let audible_end_frame = self.position();
        let result = self.apply_now(action);
        if result.is_ok()
            && matches!(action, PlaybackAction::Transport(PlaybackCommand::Pause))
            && let Some(runtime) = self.runtime.session_mut()
        {
            runtime.monitor_paused_effects();
        }
        self.transport_fade
            .record_completion(TransportFadeCompletion {
                action,
                audible_end_frame,
                applied: result.is_ok(),
            });
        match result {
            // Paused tails and monitoring, and the seek target, return
            // without a step.
            Ok(()) if transport_fade::pauses(action) || transport_fade::seeks(action) => self
                .transport_fade
                .begin_in(transport_fade::fade_frames(self.sample_rate())),
            Ok(()) => {}
            Err(error) => {
                self.transport_fade
                    .record_failure(error.telemetry_rejection());
                // The output is already silent; never leave it playing unheard.
                let _ = self.apply_now(PlaybackAction::Transport(PlaybackCommand::Stop));
            }
        }
    }

    pub(super) fn apply_now(&mut self, action: PlaybackAction) -> Result<(), PlaybackActionError> {
        let result = self.apply_action_inner(action, None);
        if result.is_ok()
            && matches!(
                action,
                PlaybackAction::Transport(
                    PlaybackCommand::Stop
                        | PlaybackCommand::Pause
                        | PlaybackCommand::Seek(_)
                        | PlaybackCommand::PlayFrom(_)
                        | PlaybackCommand::PlayFromWithNoteChase { .. }
                ) | PlaybackAction::Session(
                    crate::SessionPlaybackCommand::Stop
                        | crate::SessionPlaybackCommand::Pause
                        | crate::SessionPlaybackCommand::Seek(_)
                )
            )
        {
            self.reset_metronome();
        }
        result
    }

    /// Consume the output's independent priority Stop after its control endpoint revoked the
    /// activation prefix. Transport and voice history reset; only an ordinary output-bound
    /// keyboard root survives, so a newer physical epoch needs no graph publication. Direct
    /// `apply(Stop)`, queued Stop, seeks and lifecycle cancellation remain terminal.
    pub fn apply_priority_stop(
        &mut self,
        clock: &crate::live_keyboard_runtime::KeyboardActivationClock,
    ) {
        self.transport_fade.clear();
        if self
            .apply_action_inner(
                PlaybackAction::Transport(PlaybackCommand::Stop),
                Some(clock),
            )
            .is_ok()
        {
            self.reset_metronome();
        }
    }

    fn apply_action_inner(
        &mut self,
        action: PlaybackAction,
        priority_stop: Option<&crate::live_keyboard_runtime::KeyboardActivationClock>,
    ) -> Result<(), PlaybackActionError> {
        if matches!(
            action,
            PlaybackAction::Transport(
                PlaybackCommand::Stop
                    | PlaybackCommand::Seek(_)
                    | PlaybackCommand::PlayFrom(_)
                    | PlaybackCommand::PlayFromWithNoteChase { .. }
            ) | PlaybackAction::Session(
                crate::SessionPlaybackCommand::Stop | crate::SessionPlaybackCommand::Seek(_)
            )
        ) {
            if let Some(clock) = priority_stop {
                if let Some(runtime) = self.runtime.session_mut() {
                    runtime.cancel_current_sampler_keyboard();
                    runtime.cancel_foreign_keyboard(Some(clock));
                    if let Some(keyboard) = runtime.live_input.computer_keyboard.as_mut() {
                        keyboard.priority_stop(clock);
                    }
                }
            } else {
                self.cancel_computer_keyboard();
            }
            self.cancel_tuning_audition();
        }
        match action {
            PlaybackAction::SetMetronome(enabled) => {
                if enabled && !self.metronome_supported() {
                    return Err(PlaybackActionError::MetronomeUnavailable);
                }
                if let Some(metronome) = self.metronome.as_mut() {
                    metronome.set_enabled(enabled);
                }
                Ok(())
            }
            PlaybackAction::Transport(command) => match &mut self.runtime {
                PlaybackRuntime::Session(runtime) => {
                    let command = match command {
                        PlaybackCommand::Play => crate::SessionPlaybackCommand::Play,
                        PlaybackCommand::PlayFrom(frame) => {
                            return runtime
                                .play_from(frame)
                                .map_err(PlaybackActionError::Session);
                        }
                        PlaybackCommand::PlayFromWithNoteChase {
                            frame, note_chase, ..
                        } => {
                            return runtime
                                .play_from_with_note_chase(frame, note_chase)
                                .map_err(PlaybackActionError::Session);
                        }
                        PlaybackCommand::Pause => crate::SessionPlaybackCommand::Pause,
                        PlaybackCommand::Stop => crate::SessionPlaybackCommand::Stop,
                        PlaybackCommand::Seek(frame) => crate::SessionPlaybackCommand::Seek(frame),
                    };
                    runtime.apply(command).map_err(PlaybackActionError::Session)
                }
                PlaybackRuntime::Unavailable(_) => {
                    match command {
                        PlaybackCommand::Play => self.playing = true,
                        PlaybackCommand::PlayFrom(frame)
                        | PlaybackCommand::PlayFromWithNoteChase { frame, .. } => {
                            self.position = frame;
                            self.performance_frame = frame;
                            self.performance_clock_exhausted = false;
                            self.playing = true;
                        }
                        PlaybackCommand::Pause => self.playing = false,
                        PlaybackCommand::Stop => {
                            self.playing = false;
                            self.position = 0;
                            self.performance_frame = 0;
                            self.performance_clock_exhausted = false;
                        }
                        PlaybackCommand::Seek(frame) => {
                            self.position = frame;
                            self.performance_frame = frame;
                            self.performance_clock_exhausted = false;
                        }
                    }
                    Ok(())
                }
            },
            PlaybackAction::Session(command) => match &mut self.runtime {
                PlaybackRuntime::Session(runtime) => {
                    runtime.apply(command).map_err(PlaybackActionError::Session)
                }
                PlaybackRuntime::Unavailable(error) => {
                    Err(PlaybackActionError::SessionUnavailable(*error))
                }
            },
            PlaybackAction::LaunchAndPlay(command) => {
                let runtime = match &mut self.runtime {
                    PlaybackRuntime::Session(runtime) => runtime,
                    PlaybackRuntime::Unavailable(error) => {
                        return Err(PlaybackActionError::SessionUnavailable(*error));
                    }
                };
                if !matches!(
                    command,
                    crate::SessionPlaybackCommand::LaunchClip { .. }
                        | crate::SessionPlaybackCommand::LaunchClipWithNoteChase { .. }
                        | crate::SessionPlaybackCommand::LaunchScene { .. }
                        | crate::SessionPlaybackCommand::LaunchSceneWithNoteChase { .. }
                        | crate::SessionPlaybackCommand::LaunchSceneTracks { .. }
                ) {
                    return Err(PlaybackActionError::Session(
                        crate::SessionPlaybackError::InvalidCommand,
                    ));
                }
                runtime
                    .apply(command)
                    .map_err(PlaybackActionError::Session)?;
                runtime
                    .apply(crate::SessionPlaybackCommand::Play)
                    .map_err(PlaybackActionError::Session)
            }
        }
    }

    /// Enable live scalar observations on an already prepared runtime. The
    /// audio publication owner enables this after preparation. Preroll/seek
    /// preparation must leave it disabled: endpoints may also be retained by
    /// applied playback. Enablement grants no publication or delivery authority.
    pub fn set_device_metering(&mut self, enabled: bool) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.set_device_metering(enabled);
        }
    }

    pub fn arrangement_loop_pass(&self) -> u64 {
        self.runtime
            .session()
            .map_or(0, |runtime| runtime.arrangement_loop_pass())
    }

    /// Admit capture against the installed engine graph. The caller still owns
    /// output/source/transport authority and must confirm delivered host output.
    pub fn midi_capture_clock(
        &self,
        route: crate::midi_capture::MidiCaptureRoute,
    ) -> crate::midi_capture::MidiCaptureClock {
        self.runtime.session().map_or(
            crate::midi_capture::MidiCaptureClock {
                content_frame: self.position(),
                performance_frame: self.performance_frame(),
                loop_pass: self.arrangement_loop_pass(),
            },
            |runtime| runtime.midi_capture_clock(route),
        )
    }
    pub fn arm_midi_capture(
        &mut self,
        binding: crate::midi_capture::MidiCaptureBinding,
        clock: &crate::live_keyboard_runtime::KeyboardActivationClock,
    ) -> Result<crate::midi_capture::MidiCaptureClock, Invalid> {
        self.runtime
            .session_mut()
            .ok_or(Invalid("midi capture session runtime is unavailable"))?
            .arm_midi_capture(binding, clock)
    }
    /// Negative-only current input/fault check for ending a take before Stop
    /// resets playback. Unlike the sealed render getter, this checks live input.
    pub fn midi_capture_finish_fault(
        &self,
        take_id: u64,
    ) -> Option<crate::midi_capture::MidiCaptureFault> {
        self.runtime.session()?.midi_capture_finish_fault(take_id)
    }
    pub fn midi_capture_fault(
        &self,
        take_id: u64,
    ) -> Option<crate::midi_capture::MidiCaptureFault> {
        self.runtime.session()?.midi_capture_fault(take_id)
    }
    pub fn finish_midi_capture(
        &mut self,
        take_id: u64,
    ) -> Result<crate::midi_capture::MidiCaptureClock, Invalid> {
        self.runtime
            .session_mut()
            .ok_or(Invalid("midi capture session runtime is unavailable"))?
            .finish_midi_capture(take_id)
    }
    pub fn midi_capture_render(
        &self,
        take_id: u64,
    ) -> Result<Option<crate::midi_capture::MidiCaptureRender<'_>>, Invalid> {
        self.runtime
            .session()
            .map_or(Ok(None), |runtime| runtime.midi_capture_render(take_id))
    }
}
