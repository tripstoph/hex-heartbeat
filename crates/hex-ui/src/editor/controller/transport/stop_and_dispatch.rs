//! Playback action dispatch, play-intent admission, and transport stop orchestration.
use super::*;

impl EditorView {
    pub(in super::super) fn queue_playback_action(
        &mut self,
        action: PlaybackAction,
        revision: Option<u64>,
    ) {
        let scoped = matches!(
            action,
            PlaybackAction::Session(hex_engine::SessionPlaybackCommand::LaunchSceneTracks { .. })
                | PlaybackAction::LaunchAndPlay(
                    hex_engine::SessionPlaybackCommand::LaunchSceneTracks { .. }
                )
        );
        // Never defer a performance cue behind another action. A retry could
        // silently land on a different phrase than the performer requested.
        if scoped
            && (!self.audio_pub.pending_audio_commands.is_empty()
                || self.session_grid.pending_session_ticket.is_some()
                || self.stopped_plugin_parameter_terminal_pending()
                || self.audio_pub.stopped_playback_restore.is_some())
        {
            self.error = Some("heartbeat busy · wait for audio and try again".into());
            return;
        }
        if self.session_grid.heartbeat.locked()
            && matches!(
                action,
                PlaybackAction::Transport(
                    PlaybackCommand::Seek(_)
                        | PlaybackCommand::PlayFrom(_)
                        | PlaybackCommand::PlayFromWithNoteChase { .. }
                )
            )
        {
            self.error = Some("heartbeat live lock · stop before seeking".into());
            return;
        }
        if !matches!(action, PlaybackAction::SetMetronome(_)) {
            self.settings.playback.pending = None;
        }
        self.wake_poll();
        if !matches!(action, PlaybackAction::SetMetronome(_)) {
            self.audio_pub.latency_rebuild = None;
            self.device_panel.sampler_edit_resume = None;
            self.audio_pub.deferred_record_pause = None;
            self.audio_pub.deferred_play = None;
        }
        if self.section_install_pending()
            && (intent_desired_playing(action) == Some(true)
                || matches!(action, PlaybackAction::Transport(PlaybackCommand::Seek(_))))
        {
            self.error = Some("applying edit · wait for audio".into());
            return;
        }
        if intent_desired_playing(action) == Some(true)
            && (self.audio_pub.stopped_playback_restore.is_some()
                || self.stopped_plugin_parameter_terminal_pending())
        {
            self.audio_pub.deferred_play = Some((action, revision, self.project_generation));
            let message = if self.audio_pub.stopped_playback_restore.is_some() {
                "restoring stopped playback · playback starts when ready"
            } else {
                "applying vst3 parameter · playback starts when ready"
            };
            replace_status(&mut self.status, message);
            return;
        }
        if let PlaybackAction::Transport(
            PlaybackCommand::PlayFrom(frame) | PlaybackCommand::PlayFromWithNoteChase { frame, .. },
        ) = action
            && self.recover_degraded_play_at(frame)
        {
            if matches!(
                action,
                PlaybackAction::Transport(PlaybackCommand::PlayFromWithNoteChase { .. })
            ) && self.audio_pub.recovery.generation().is_some()
            {
                // Recovery already owns this start. Keep its explicit policy
                // in the existing generation-bound deferred action slot.
                self.audio_pub.deferred_play = Some((action, revision, self.project_generation));
            }
            return;
        }
        if !matches!(action, PlaybackAction::SetMetronome(_)) {
            self.cancel_section_launch_wait();
            self.invalidate_prepared_seek();
        }
        if self.audio.is_none() {
            self.error = Some("audio output is unavailable".into());
            return;
        }
        let desired_playing = intent_desired_playing(action);
        let intent_token = match crate::editor::play_intent::prepare_admission(
            &mut self.audio_pub.play_intent,
            desired_playing,
            self.audio_pub.pending_audio_commands.len(),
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
        if matches!(
            action,
            PlaybackAction::Transport(
                PlaybackCommand::Pause | PlaybackCommand::Stop | PlaybackCommand::Seek(_)
            ) | PlaybackAction::Session(
                hex_engine::SessionPlaybackCommand::Pause
                    | hex_engine::SessionPlaybackCommand::Stop
            )
        ) {
            let _ = self.finish_automation_pass_before_stop();
        }
        let pending = PendingPlaybackAction {
            action,
            generation: self.project_generation,
            revision,
            intent_token,
        };
        if self.audio_pub.pending_audio_commands.is_empty() {
            let result = self.audio.as_mut().map(|audio| {
                if let Some(trace) = &self.diagnostics.transport_trace {
                    trace.attempt(audio, action)
                } else {
                    audio.control.action_with_ticket(action)
                }
            });
            match result {
                Some(Ok(ticket)) => {
                    if matches!(action, PlaybackAction::SetMetronome(_)) {
                        self.audio_pub.pending_metronome_ticket = Some(ticket);
                    }
                    self.admit_play_intent(pending, desired_playing, Some(ticket));
                    if desired_playing == Some(true) && self.has_live_vst3_for_restore() {
                        self.audio_pub.vst3_dsp_dirty = true;
                        self.audio_pub.vst3_pause_reset_attempted = false;
                    }
                    if let PlaybackAction::Transport(
                        command @ (PlaybackCommand::PlayFrom(frame)
                        | PlaybackCommand::PlayFromWithNoteChase { frame, .. }),
                    ) = action
                    {
                        self.audio_pub.pending_seek_ticket = Some(ticket);
                        self.record_play_start_retry(ticket, frame, command.start_fade());
                    }
                    if matches!(
                        action,
                        PlaybackAction::Session(_) | PlaybackAction::LaunchAndPlay(_)
                    ) {
                        self.session_grid.pending_session_ticket =
                            Some((ticket, self.project_generation));
                        replace_status(
                            &mut self.status,
                            "session request queued · waiting for audio callback",
                        );
                    }
                }
                Some(Err(_)) if scoped => {
                    self.error = Some("heartbeat cue refused · audio queue full".into());
                }
                Some(Err(rejected)) => {
                    if self.audio_pub.pending_audio_commands.len() < UI_REQUEST_CAPACITY {
                        self.audio_pub
                            .pending_audio_commands
                            .push_back(PendingPlaybackAction {
                                action: rejected,
                                ..pending
                            });
                        if matches!(
                            rejected,
                            PlaybackAction::Session(_) | PlaybackAction::LaunchAndPlay(_)
                        ) {
                            self.session_grid.pending_session_ticket = None;
                        }
                        self.admit_play_intent(pending, desired_playing, None);
                        if matches!(
                            rejected,
                            PlaybackAction::Transport(
                                PlaybackCommand::PlayFrom(_)
                                    | PlaybackCommand::PlayFromWithNoteChase { .. }
                            )
                        ) {
                            self.audio_pub.pending_seek_ticket = None;
                        }
                        if matches!(
                            rejected,
                            PlaybackAction::Session(_) | PlaybackAction::LaunchAndPlay(_)
                        ) {
                            replace_status(
                                &mut self.status,
                                "session request queued · waiting for audio callback",
                            );
                        }
                    } else {
                        self.error = Some("playback command queue full".into());
                    }
                }
                None => {
                    self.error = Some("audio output is unavailable".into());
                }
            }
        } else {
            self.audio_pub.pending_audio_commands.push_back(pending);
            if matches!(
                action,
                PlaybackAction::Transport(
                    PlaybackCommand::PlayFrom(_) | PlaybackCommand::PlayFromWithNoteChase { .. }
                )
            ) {
                self.audio_pub.pending_seek_ticket = None;
            }
            if matches!(
                action,
                PlaybackAction::Session(_) | PlaybackAction::LaunchAndPlay(_)
            ) {
                self.session_grid.pending_session_ticket = None;
            }
            self.admit_play_intent(pending, desired_playing, None);
            if matches!(
                action,
                PlaybackAction::Session(_) | PlaybackAction::LaunchAndPlay(_)
            ) {
                replace_status(
                    &mut self.status,
                    "session request queued · waiting for audio callback",
                );
            }
        }
    }

    pub(in super::super) fn admit_play_intent(
        &mut self,
        pending: PendingPlaybackAction,
        desired_playing: Option<bool>,
        ticket: Option<u64>,
    ) {
        if let (Some(token), Some(desired)) = (pending.intent_token, desired_playing) {
            self.audio_pub.play_intent.admit(token, desired);
            if let Some(ticket) = ticket {
                self.audio_pub.play_intent.attach_ticket(token, ticket);
            }
        }
    }

    pub(in super::super) fn report_intent_exhausted(&mut self) {
        self.error = Some("playback intent tokens exhausted · restart hex to continue".into());
    }

    pub(in crate::editor) fn stop(&mut self) {
        self.recording.capture_midi.stop_auto_play();
        self.settings.playback.pending = None;
        self.recording.mode.end_record_attempt();
        self.interaction.escape_stop_armed = false;
        if self.finish_audio_recording_before_stop() {
            return;
        }
        self.recording.native_automation.finish_plugins();
        if self.wait_for_plugin_releases(true) {
            self.tick_plugin_latches();
            return;
        }
        self.stop_transport(true);
    }

    pub(in crate::editor) fn stop_at_beginning(&mut self) {
        self.interaction.play_start_at_beginning = true;
        self.stop();
    }

    /// A user stop cuts the source first. A repeat, including one before
    /// callback feedback, takes the priority reset path. Internal stops keep
    /// their unconditional reset for recovery and document changes.
    pub(in crate::editor) fn stop_from_transport(&mut self) {
        let playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(Acquire));
        if playing
            && self.desired_playing(playing)
            && !self.has_output_fault_requiring_recovery()
            && self.audio_pub.deferred_record_pause.is_none()
        {
            self.pause_from_play_toggle();
            // Fall back to the priority path if the pause was refused.
            if self.audio_pub.deferred_record_pause.is_some() || !self.desired_playing(playing) {
                return;
            }
        }
        self.stop();
    }

    /// Only an Escape that reaches the transport arms the next keyboard stop.
    /// Use desired state so the second stop can reset before callback feedback.
    pub(in crate::editor) fn stop_from_escape(&mut self) {
        let playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(Acquire));
        if self.interaction.escape_stop_armed && !self.desired_playing(playing) {
            self.stop_at_beginning();
        } else {
            self.stop_from_transport();
        }
        self.interaction.escape_stop_armed = true;
    }

    pub(in crate::editor) fn stop_transport(&mut self, stop_output: bool) {
        self.session_grid.heartbeat.stop();
        self.exit_comparison();
        self.exit_transition();
        self.settings.playback.pending = None;
        self.recording.mode.end_record_attempt();
        self.audio_pub.paused_republish = None;
        if !self.finish_automation_pass_before_stop() {
            self.cancel_native_automation_touch();
        }
        use crate::editor::audio_admission::LatencyRebuild;
        let native_restore = matches!(
            self.audio_pub.latency_rebuild.take(),
            Some(
                LatencyRebuild::Waiting {
                    runtime_audio: Some(_),
                    ..
                } | LatencyRebuild::Fading {
                    runtime_audio: Some(_),
                    ..
                }
            )
        );
        // Stop restores the refused revision below, or a pending edit
        // publishes it while stopped.
        self.audio_pub.latency_waiting_notified = None;
        self.clear_latency_waiting();
        self.midi_editor.step.cancel_pending();
        // The worker is preparing this document's first VST3 graph. A Stop
        // with no running or admitted Play only has editor intent to clear.
        // Sending an output-wide Stop here can revoke the staged endpoints.
        let awaiting_initial_vst3_graph = self.audio_pub.applied_project_revision.is_none()
            && self.has_resident_vst3()
            && !self.desired_playing(false)
            && self.audio.as_ref().is_some_and(|audio| {
                audio.control.worker_owns_graph_publication()
                    && audio.control.status().is_some_and(|status| {
                        !status.playing.load(Acquire)
                            && !status.device_fault.load(Acquire)
                            && !status.render_fault.load(Acquire)
                            && !status.shutdown_complete.load(Acquire)
                    })
            });
        let stop_graph = stop_output && !awaiting_initial_vst3_graph;
        // Stop explicitly discards voice histories. A previously refused edit
        // or restoration can now install the canonical sound without inheriting
        // an incompatible preview's history. Keep construction on the worker.
        let can_restore = stop_graph
            && self.audio_pub.stopped_playback_restore.is_none()
            && !self.edit_pending_for_stopped_restore()
            && self.device_panel.gesture.snapshot().is_none()
            && self.settings.tuning.client.snapshot().is_none()
            && self.audio_pub.recovery.generation().is_none();
        let restart_degraded = can_restore && self.has_output_fault_requiring_recovery();
        let restore = can_restore
            && !restart_degraded
            && self.audio.as_ref().is_some_and(|audio| {
                self.state.as_ref().is_some_and(|state| {
                    native_restore
                        // Priority Stop ends the transport epochs even when
                        // the same project revision is already audible.
                        || self.has_resident_vst3()
                        || self.has_live_vst3_for_restore()
                        || self.audio_pub.applied_project_revision != Some(state.revision)
                        || self.audio_pub.audible_playback.as_ref().is_none_or(|audible| {
                            audible.audio_revision
                                != audio
                                    .control
                                    .status()
                                    .map_or(0, |status| status.applied_revision.load(Acquire))
                                || (audible.device_preview_identity.is_some()
                                    || audible.tuning_preview_identity.is_some())
                        })
                })
            });
        self.finish_midi_recording();
        // A healthy stopped output can be renewing its VST3 epochs after
        // Stop or staging its first graph after restart. In either case a
        // priority Stop would revoke the fresh endpoints. Keep the transport
        // intent below and let the graph install before accepting Play.
        use crate::editor::audio_admission::StoppedPlaybackRestore;
        let restore_owns_stopped_output = self.audio_status().is_some_and(|status| {
            if status.playing.load(Acquire)
                || status.device_fault.load(Acquire)
                || status.render_fault.load(Acquire)
            {
                return false;
            }
            if self.audio_pub.recovery.generation().is_some() {
                return self.has_resident_vst3() && status.applied_revision.load(Acquire) == 0;
            }
            matches!(
                self.audio_pub.stopped_playback_restore,
                Some(
                    StoppedPlaybackRestore::Preparing
                        | StoppedPlaybackRestore::Ready
                        | StoppedPlaybackRestore::Published(_)
                )
            )
        });
        // Publish the MIDI finish intent before any input prefix is revoked.
        if stop_graph
            && !restore_owns_stopped_output
            && let Some(audio) = &self.audio
        {
            if let Some(trace) = &self.diagnostics.transport_trace {
                trace.stop(audio);
            }
            audio.control.stop_with_declick();
        }
        self.cancel_tuning_audition();
        self.stop_computer_keyboard();
        self.cancel_scrub();
        self.cancel_section_launch_wait();
        self.invalidate_prepared_seek();
        self.audio_pub.offline_cursor = 0;
        self.audio_pub.recovery.stop();
        self.audio_pub.pending_audio_commands.clear();
        self.audio_pub.pending_metronome_ticket = None;
        self.audio_pub.pending_seek_ticket = None;
        self.audio_pub.pending_play_start_retry = None;
        self.session_grid.pending_session_ticket = None;
        self.audio_pub.play_intent.priority_stop();
        self.audio_pub.deferred_record_pause = None;
        self.audio_pub.deferred_play = None;
        self.audio_pub.deferred_toggle_play = None;
        self.audio_pub.deferred_metadata_seek = None;
        self.status = if self.interaction.play_start_at_beginning {
            "stopped · play start at beginning"
        } else {
            "stopped"
        }
        .into();
        if restart_degraded && !self.update_preparing() {
            // A revoked worker cannot be renewed on the applied graph. Start a
            // new output from the current project, at the explicit Stop cursor.
            self.recover_audio_at(0);
        } else if restore && !self.update_preparing() {
            self.queue_stopped_playback_restore();
        } else if stop_graph
            && self.audio_pub.stopped_playback_restore.is_none()
            && self.audio_pub.recovery.generation().is_none()
            && (self.has_resident_vst3() || self.has_live_vst3_for_restore())
            && let Some(output) = self
                .audio
                .as_ref()
                .and_then(|audio| audio.control.output_identity())
        {
            // Read-only inventory and in-flight edit terminals can overlap Stop.
            // Let them drain before renewing the exact stopped document/output.
            self.audio_pub.stopped_playback_restore = Some(
                crate::editor::audio_admission::StoppedPlaybackRestore::WaitingForEdits {
                    generation: self.project_generation,
                    output,
                },
            );
        }
    }
}
