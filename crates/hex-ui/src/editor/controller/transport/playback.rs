//! Transport, session launch, metronome, and stop dispatch.
use super::*;

impl EditorView {
    pub(in crate::editor) fn queue_audio_command(&mut self, command: PlaybackCommand) {
        self.queue_playback_action(PlaybackAction::Transport(command), None);
    }

    pub(in crate::editor) fn queue_session_command(
        &mut self,
        command: hex_engine::SessionPlaybackCommand,
        revision: u64,
    ) {
        let scoped = matches!(
            command,
            hex_engine::SessionPlaybackCommand::LaunchSceneTracks { .. }
        );
        if self.session_grid.heartbeat.locked()
            && !scoped
            && !matches!(
                command,
                hex_engine::SessionPlaybackCommand::Stop
                    | hex_engine::SessionPlaybackCommand::Pause
            )
        {
            self.error = Some("heartbeat live lock · stop before changing console routes".into());
            return;
        }
        self.settings.playback.pending = None;
        let Some(audio) = self.audio.as_ref() else {
            self.error = Some("session playback requires an audio output".into());
            return;
        };
        if self.audio_pub.recovery.generation().is_some()
            || self.audio_pub.stopped_playback_restore.is_some()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.edit_pending()
        {
            self.error = Some("session playback is paused while the project is changing".into());
            return;
        }
        if self.applied_project_revision() != Some(revision) {
            self.error =
                Some("session action paused · wait for the current project audio revision".into());
            return;
        }
        if audio
            .control
            .status()
            .and_then(|status| status.session_capability())
            != Some(hex_engine::SessionCapabilityStatus::Available)
        {
            self.error = Some(
                audio
                    .control
                    .status()
                    .and_then(|status| status.session_capability())
                    .and_then(hex_engine::SessionCapabilityStatus::message)
                    .unwrap_or("session playback is unavailable for this project")
                    .to_lowercase()
                    .into(),
            );
            return;
        }
        let action = if scoped
            && !audio
                .control
                .status()
                .is_some_and(|s| s.playing.load(Acquire))
        {
            PlaybackAction::LaunchAndPlay(command)
        } else {
            PlaybackAction::Session(command)
        };
        self.queue_playback_action(action, Some(revision));
    }

    pub(in crate::editor) fn queue_session_launch_batch(
        &mut self,
        command: hex_engine::SessionPlaybackCommand,
        revision: u64,
    ) {
        self.queue_normal_start(crate::editor::playback_settings::Start::Session {
            command,
            revision,
        });
    }

    pub(in crate::editor) fn queue_session_launch_with_note_chase(
        &mut self,
        command: hex_engine::SessionPlaybackCommand,
        revision: u64,
        note_chase: hex_engine::NoteChase,
    ) {
        if self.session_grid.heartbeat.locked() {
            self.error = Some("heartbeat live lock · stop before launching from console".into());
            return;
        }
        let command = match command {
            hex_engine::SessionPlaybackCommand::LaunchClip { clip, quantization } => {
                hex_engine::SessionPlaybackCommand::LaunchClipWithNoteChase {
                    clip,
                    quantization,
                    note_chase,
                }
            }
            hex_engine::SessionPlaybackCommand::LaunchScene {
                scene,
                quantization,
            } => hex_engine::SessionPlaybackCommand::LaunchSceneWithNoteChase {
                scene,
                quantization,
                note_chase,
            },
            command => command,
        };
        self.wake_poll();
        self.invalidate_prepared_seek();
        if !matches!(
            command,
            hex_engine::SessionPlaybackCommand::LaunchClip { .. }
                | hex_engine::SessionPlaybackCommand::LaunchClipWithNoteChase { .. }
                | hex_engine::SessionPlaybackCommand::LaunchScene { .. }
                | hex_engine::SessionPlaybackCommand::LaunchSceneWithNoteChase { .. }
        ) {
            self.error = Some("only session clips and scenes can start playback".into());
            return;
        }
        let Some(audio) = self.audio.as_ref() else {
            self.error = Some("session playback requires an audio output".into());
            return;
        };
        if self.audio_pub.recovery.generation().is_some()
            || self.audio_pub.stopped_playback_restore.is_some()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.edit_pending()
        {
            self.error = Some("session playback is paused while the project is changing".into());
            return;
        }
        if self.applied_project_revision() != Some(revision) {
            self.error =
                Some("session launch paused · wait for the current project audio revision".into());
            return;
        }
        if audio
            .control
            .status()
            .and_then(|status| status.session_capability())
            != Some(hex_engine::SessionCapabilityStatus::Available)
        {
            let message = audio
                .control
                .status()
                .and_then(|status| status.session_capability())
                .and_then(hex_engine::SessionCapabilityStatus::message)
                .unwrap_or("session playback is unavailable for this project")
                .to_lowercase();
            self.error = Some(message.into());
            return;
        }
        let token = match crate::editor::play_intent::prepare_admission(
            &mut self.audio_pub.play_intent,
            Some(true),
            self.audio_pub.pending_audio_commands.len(),
            UI_REQUEST_CAPACITY,
        ) {
            Ok(Some(token)) => token,
            Ok(None) => {
                self.error = Some("session launch intent could not be prepared".into());
                return;
            }
            Err(AdmissionError::QueueFull) => {
                self.error =
                    Some("playback command queue full · session launch was not queued".into());
                return;
            }
            Err(AdmissionError::TokenExhausted) => {
                self.report_intent_exhausted();
                return;
            }
        };
        let mut pending =
            crate::editor::session_grid::launch_action(command, revision, self.project_generation);
        pending.intent_token = Some(token);
        self.audio_pub.pending_audio_commands.push_back(pending);
        self.session_grid.pending_session_ticket = None;
        self.audio_pub.play_intent.admit(token, true);
        self.status = "session launch requested · waiting for audio callback".into();
    }

    pub(in crate::editor) fn metronome_enabled(&self) -> bool {
        self.audio_status()
            .is_some_and(|status| status.metronome_enabled.load(Acquire))
    }

    pub(in crate::editor) fn metronome_pending(&self) -> bool {
        self.audio_pub
            .pending_metronome_ticket
            .is_some_and(|ticket| {
                if self
                    .audio
                    .as_ref()
                    .is_some_and(|audio| audio.control.has_action_outcomes())
                {
                    return true;
                }
                self.audio_status().is_some_and(|status| {
                    audio_command_prefix(status, self.audio_pub.document_audio_mode) < ticket
                })
            })
            || self
                .audio_pub
                .pending_audio_commands
                .iter()
                .any(|pending| matches!(pending.action, PlaybackAction::SetMetronome(_)))
    }

    pub(in crate::editor) fn toggle_metronome(&mut self) {
        if !self.metronome_pending() {
            let target = !self.metronome_enabled();
            if self.audio.is_some() {
                self.audio_pub.desired_metronome = Some(target);
            }
            self.queue_playback_action(PlaybackAction::SetMetronome(target), None);
        }
    }

    /// Re-apply the user's explicit metronome toggle if a fresh runtime
    /// replacement, priority stop, or output recovery brought the audio output
    /// up with a different metronome state.
    pub(in crate::editor) fn tick_desired_metronome(&mut self) -> bool {
        let Some(desired) = self.audio_pub.desired_metronome else {
            return false;
        };
        if self.metronome_enabled() == desired
            || self.metronome_pending()
            || self.audio.is_none()
            || self.audio_publication_pending()
            || self.audio_pub.stopped_playback_restore.is_some()
            || self.audio_pub.recovery.generation().is_some()
            || !self.audio_pub.pending_audio_commands.is_empty()
            || self.section_install_pending()
            || self.audio_status().is_none_or(|status| {
                status.applied_revision.load(Acquire) == 0
                    || status.device_fault.load(Acquire)
                    || status.render_fault.load(Acquire)
                    || status.shutdown_complete.load(Acquire)
            })
        {
            return false;
        }
        self.queue_playback_action(PlaybackAction::SetMetronome(desired), None);
        true
    }

    /// Starts only on the source that actually accepted this committed copy.
    /// A full UI or audio queue refuses visibly rather than dropping the fence.
    pub(in crate::editor) fn queue_section_copy_play(
        &mut self,
        frame: u64,
        source: hex_audio::prepared::AppliedAudioSource,
    ) {
        self.queue_normal_start(crate::editor::playback_settings::Start::Source {
            frame,
            source,
            allow_playing: false,
            fade: hex_engine::PlaybackStartFade::PreserveOnset,
        });
    }

    pub(in crate::editor) fn queue_applied_source_play(
        &mut self,
        frame: u64,
        source: hex_audio::prepared::AppliedAudioSource,
        allow_playing: bool,
    ) {
        self.queue_normal_start(crate::editor::playback_settings::Start::Source {
            frame,
            source,
            allow_playing,
            fade: hex_engine::PlaybackStartFade::Audition,
        });
    }

    pub(in crate::editor) fn needs_vst3_buffer_reset_before_play(&self) -> bool {
        self.audio_pub.vst3_dsp_dirty
            && self.has_live_vst3_for_restore()
            && self.audio_pub.stopped_playback_restore.is_none()
            && self.audio_pub.recovery.generation().is_none()
            && !self.edit_pending_for_stopped_restore()
            && self.device_panel.gesture.snapshot().is_none()
            && self.settings.tuning.client.snapshot().is_none()
            && !self.update_preparing()
    }

    /// Proactively flush dirty VST3 DSP buffers as soon as playback settles
    /// into a paused/stopped state, so the next Spacebar Play starts
    /// immediately instead of blocking behind `RestoreStoppedPlayback`.
    pub(in crate::editor) fn tick_paused_vst3_buffer_reset(
        &mut self,
        frame: Option<&crate::editor::refresh::AudioFrame>,
    ) -> bool {
        let Some(frame) = frame else {
            return false;
        };
        if frame.playing
            || self.audio_pub.vst3_pause_reset_attempted
            || self.desired_playing(false)
            || !self.audio_pub.pending_audio_commands.is_empty()
            || self.audio_pub.deferred_play.is_some()
            || self.audio_pub.deferred_toggle_play.is_some()
            || self.settings.playback.pending.is_some()
            || self.audio_pub.latency_rebuild.is_some()
            || self.audio_pub.paused_republish.is_some()
            || self.device_panel.sampler_edit_resume.is_some()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.any_recording_blocks_edits()
            || self.normal_start_source().is_none()
            || !self.needs_vst3_buffer_reset_before_play()
        {
            return false;
        }
        if !self.enqueue(Request::RestoreStoppedPlayback) {
            return false;
        }
        self.audio_pub.vst3_pause_reset_attempted = true;
        self.audio_pub.stopped_playback_restore =
            Some(crate::editor::audio_admission::StoppedPlaybackRestore::Preparing);
        crate::editor::device_panel::vst3_parameters::refresh(self);
        self.wake_poll();
        true
    }

    pub(in crate::editor) fn defer_play_with_vst3_buffer_reset(
        &mut self,
        frame: u64,
        note_chase: hex_engine::NoteChase,
        fade: hex_engine::PlaybackStartFade,
    ) -> bool {
        if !self.needs_vst3_buffer_reset_before_play() {
            return false;
        }
        if self.audio.is_none() || !self.enqueue(Request::RestoreStoppedPlayback) {
            return false;
        }
        if let Some(audio) = self.audio.as_ref() {
            if let Some(trace) = &self.diagnostics.transport_trace {
                trace.stop(audio);
            }
            audio.control.stop();
        }
        self.audio_pub.latency_rebuild = None;
        self.device_panel.sampler_edit_resume = None;
        self.audio_pub.deferred_toggle_play = None;
        self.audio_pub.deferred_metadata_seek = None;
        self.cancel_section_launch_wait();
        self.invalidate_prepared_seek();
        self.audio_pub.play_intent.priority_stop();
        self.audio_pub.stopped_playback_restore =
            Some(crate::editor::audio_admission::StoppedPlaybackRestore::Preparing);
        self.audio_pub.deferred_play = Some((
            PlaybackAction::Transport(PlaybackCommand::PlayFromWithNoteChase {
                frame,
                note_chase,
                fade,
            }),
            None,
            self.project_generation,
        ));
        crate::editor::device_panel::vst3_parameters::refresh(self);
        self.status = "resetting vst3 buffers · playback starts when ready".into();
        clear_stale_playback_unavailable_error(&mut self.error);
        self.wake_poll();
        true
    }

    pub(in crate::editor) fn queue_applied_source_play_with_note_chase(
        &mut self,
        frame: u64,
        source: hex_audio::prepared::AppliedAudioSource,
        allow_playing: bool,
        note_chase: hex_engine::NoteChase,
        fade: hex_engine::PlaybackStartFade,
    ) {
        self.wake_poll();
        let playing = self
            .audio
            .as_ref()
            .and_then(|audio| audio.control.status())
            .is_some_and(|status| status.playing.load(Acquire));
        if (!allow_playing && self.desired_playing(playing))
            || (allow_playing && self.desired_playing(playing) != playing)
            || !self.audio_pub.pending_audio_commands.is_empty()
            || self.audio_pub.stopped_playback_restore.is_some()
        {
            self.error = Some("applying edit · wait for audio".into());
            return;
        }
        if self.defer_play_with_vst3_buffer_reset(frame, note_chase, fade) {
            return;
        }
        let token = match crate::editor::play_intent::prepare_admission(
            &mut self.audio_pub.play_intent,
            Some(true),
            0,
            UI_REQUEST_CAPACITY,
        ) {
            Ok(token) => token,
            Err(AdmissionError::QueueFull) => {
                self.error = Some("playback command queue full".into());
                return;
            }
            Err(AdmissionError::TokenExhausted) => {
                self.report_intent_exhausted();
                return;
            }
        };
        self.audio_pub.latency_rebuild = None;
        self.device_panel.sampler_edit_resume = None;
        self.audio_pub.deferred_play = None;
        self.audio_pub.deferred_toggle_play = None;
        self.audio_pub.deferred_metadata_seek = None;
        self.cancel_section_launch_wait();
        self.invalidate_prepared_seek();
        let Some(ticket) = self.audio.as_mut().and_then(|audio| {
            audio
                .control
                .start_from_source_with_ticket(frame, note_chase, fade, source)
                .ok()
        }) else {
            self.error = Some("playback unavailable · retry".into());
            return;
        };
        let command = PlaybackCommand::PlayFromWithNoteChase {
            frame,
            note_chase,
            fade,
        };
        self.admit_play_intent(
            PendingPlaybackAction {
                action: PlaybackAction::Transport(command),
                generation: self.project_generation,
                revision: None,
                intent_token: token,
            },
            Some(true),
            Some(ticket),
        );
        self.audio_pub.pending_seek_ticket = Some(ticket);
        self.record_play_start_retry(ticket, frame, fade);
        if self.has_live_vst3_for_restore() {
            self.audio_pub.vst3_dsp_dirty = true;
            self.audio_pub.vst3_pause_reset_attempted = false;
        }
        clear_stale_playback_unavailable_error(&mut self.error);
        #[cfg(test)]
        {
            self.test_probes.last_transport_command = Some(command);
        }
    }

    /// Seek only if the callback still owns the observed source. Never place a
    /// rejected fenced action on the ordinary, generation-only UI queue.
    pub(in crate::editor) fn queue_applied_source_seek(
        &mut self,
        frame: u64,
        source: hex_audio::prepared::AppliedAudioSource,
    ) {
        self.settings.playback.pending = None;
        self.wake_poll();
        if !self.audio_pub.pending_audio_commands.is_empty()
            || self.audio_pub.stopped_playback_restore.is_some()
            || self.seek_pending()
        {
            self.error = Some("applying edit · wait for audio".into());
            return;
        }
        self.audio_pub.latency_rebuild = None;
        self.device_panel.sampler_edit_resume = None;
        self.audio_pub.deferred_play = None;
        self.audio_pub.deferred_toggle_play = None;
        self.audio_pub.deferred_metadata_seek = None;
        self.cancel_section_launch_wait();
        self.invalidate_prepared_seek();
        let Some(ticket) = self.audio.as_mut().and_then(|audio| {
            audio
                .control
                .seek_from_source_with_ticket(frame, source)
                .ok()
        }) else {
            self.error = Some("playback unavailable · retry".into());
            return;
        };
        self.audio_pub.pending_seek_ticket = Some(ticket);
        self.audio_pub.pending_play_start_retry = None;
        clear_stale_playback_unavailable_error(&mut self.error);
        #[cfg(test)]
        {
            self.test_probes.last_transport_command = Some(PlaybackCommand::Seek(frame));
        }
    }
}
