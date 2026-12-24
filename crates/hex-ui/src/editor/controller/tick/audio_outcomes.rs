//! Queued audio command dispatch, action outcome receipt reconciliation, and fault/route handling.

use super::*;

impl EditorView {
    pub(in crate::editor) fn reconcile_audio_outcomes_for_tick(
        &mut self,
        project_edit_pending: bool,
        retired_action_message: Option<String>,
        reliable_outcomes: bool,
        outcome_batch: [Option<hex_audio::prepared::ActionOutcomeReceipt>;
            hex_audio::prepared::ACTION_OUTCOME_CAPACITY],
        outcome_failure: Option<hex_audio::prepared::ActionOutcomeFailure>,
    ) -> (bool, String) {
        let Some(audio) = self.audio.as_mut() else {
            return (false, String::new());
        };
        let mut visible_change = false;
        if outcome_failure.is_some() {
            self.session_grid.heartbeat.stop();
            audio.control.stop();
            self.audio_pub.pending_audio_commands.clear();
            self.audio_pub.pending_seek_ticket = None;
            self.audio_pub.pending_play_start_retry = None;
            self.audio_pub.pending_metronome_ticket = None;
            self.session_grid.pending_session_ticket = None;
            self.audio_pub.play_intent.clear();
            self.audio_pub.pending_recovery_generation = None;
            visible_change |= replace_error(
                &mut self.error,
                "audio command outcomes unavailable · restart audio",
            );
        }
        while outcome_failure.is_none() {
            let Some(pending) = self.audio_pub.pending_audio_commands.pop_front() else {
                break;
            };
            let action_is_current = queued_action_is_current(
                pending,
                project_edit_pending,
                self.project_generation,
                self.state.as_ref().map(|state| state.project.as_ref()),
                self.state.as_ref().map(|state| state.revision),
            );
            if !action_is_current {
                if let Some(token) = pending.intent_token {
                    self.audio_pub.play_intent.clear_if_current(token);
                }
                if matches!(
                    pending.action,
                    PlaybackAction::Session(_) | PlaybackAction::LaunchAndPlay(_)
                ) {
                    replace_status(&mut self.status, "session request cancelled");
                }
                visible_change |= replace_error(
                    &mut self.error,
                    "session action became stale · select the cell and try again",
                );
                continue;
            }
            match if let Some(trace) = &self.diagnostics.transport_trace {
                trace.attempt(audio, pending.action)
            } else {
                audio.control.action_with_ticket(pending.action)
            } {
                Ok(ticket) => {
                    if matches!(pending.action, PlaybackAction::SetMetronome(_)) {
                        self.audio_pub.pending_metronome_ticket = Some(ticket);
                    }
                    match pending.action {
                        PlaybackAction::Transport(
                            command @ (PlaybackCommand::PlayFrom(frame)
                            | PlaybackCommand::PlayFromWithNoteChase { frame, .. }),
                        ) => {
                            self.audio_pub.pending_seek_ticket = Some(ticket);
                            self.audio_pub.record_play_start_retry(
                                ticket,
                                self.project_generation,
                                frame,
                                command.start_fade(),
                            );
                        }
                        PlaybackAction::Transport(PlaybackCommand::Seek(_)) => {
                            self.audio_pub.pending_seek_ticket = Some(ticket);
                            self.audio_pub.pending_play_start_retry = None;
                        }
                        _ => {}
                    }
                    if matches!(
                        pending.action,
                        PlaybackAction::Session(_) | PlaybackAction::LaunchAndPlay(_)
                    ) {
                        self.session_grid.pending_session_ticket =
                            Some((ticket, pending.generation));
                    }
                    if let Some(token) = pending.intent_token {
                        self.audio_pub.play_intent.attach_ticket(token, ticket);
                    }
                }
                Err(action) => {
                    self.audio_pub
                        .pending_audio_commands
                        .push_front(PendingPlaybackAction { action, ..pending });
                    break;
                }
            }
        }
        let consumed_command = audio.control.status().map_or(0, |status| {
            audio_command_prefix(status, self.audio_pub.document_audio_mode)
        });
        let actual_playing = audio
            .control
            .status()
            .is_some_and(|status| status.playing.load(Acquire));
        let mut action_errors = retired_action_message.unwrap_or_default();
        if reliable_outcomes {
            self.audio_pub.play_intent.reconcile_actual(actual_playing);
            for receipt in outcome_batch.into_iter().flatten() {
                self.audio_pub.play_intent.reconcile_receipt(
                    receipt.ticket,
                    actual_playing,
                    matches!(receipt.outcome, hex_audio::prepared::ActionOutcome::Applied),
                );
                self.audio_pub.recovery.observe_receipt(receipt);
                if matches!(
                    self.audio_pub.latency_rebuild,
                    Some(crate::editor::audio_admission::LatencyRebuild::Fading { ticket, .. })
                        if ticket == receipt.ticket
                ) && !matches!(receipt.outcome, hex_audio::prepared::ActionOutcome::Applied)
                {
                    self.audio_pub.latency_rebuild = None;
                    visible_change |=
                        replace_status(&mut self.status, "latency rebuild stop was interrupted");
                }
                if self.audio_pub.pending_metronome_ticket == Some(receipt.ticket) {
                    self.audio_pub.pending_metronome_ticket = None;
                    if matches!(
                        receipt.outcome,
                        hex_audio::prepared::ActionOutcome::Rejected(
                            hex_engine::PlaybackActionRejection::MetronomeUnavailable
                        )
                    ) {
                        self.audio_pub.desired_metronome = None;
                    }
                    visible_change = true;
                }
                let mut retried_busy_play = false;
                if self.audio_pub.pending_seek_ticket == Some(receipt.ticket) {
                    self.audio_pub.pending_seek_ticket = None;
                    let retry_candidate =
                        self.audio_pub
                            .pending_play_start_retry
                            .take()
                            .filter(|retry| {
                                retry.ticket == receipt.ticket
                                    && retry.generation == self.project_generation
                                    && retry.retries_remaining > 0
                            });
                    visible_change = true;
                    match receipt.outcome {
                        hex_audio::prepared::ActionOutcome::Applied => {
                            replace_status(&mut self.status, "cursor ready");
                            clear_stale_playback_unavailable_error(&mut self.error);
                        }
                        hex_audio::prepared::ActionOutcome::Rejected(
                            hex_engine::PlaybackActionRejection::StreamActionCancelled,
                        ) => {}
                        hex_audio::prepared::ActionOutcome::Rejected(
                            hex_engine::PlaybackActionRejection::StreamActionBusy,
                        ) if retry_candidate.is_some()
                            && !actual_playing
                            && !self.persistence.opening_project
                            && !self.persistence.close_prompt_open =>
                        {
                            if let Some(retry) = retry_candidate {
                                self.defer_toggle_play_with_retries(
                                    retry.frame,
                                    crate::editor::TogglePlayTarget::Publication,
                                    retry.retries_remaining - 1,
                                    retry.fade,
                                );
                                retried_busy_play = true;
                            }
                        }
                        _ => {
                            replace_status(&mut self.status, "seek was not applied");
                        }
                    }
                    if !retried_busy_play && retry_candidate.is_some() {
                        visible_change |= self.pump_device_gesture();
                    }
                } else if self
                    .audio_pub
                    .pending_play_start_retry
                    .is_some_and(|retry| retry.ticket == receipt.ticket)
                {
                    self.audio_pub.pending_play_start_retry = None;
                    visible_change |= self.pump_device_gesture();
                }
                let (pending, result) = reconcile_session_receipt(
                    self.session_grid.pending_session_ticket,
                    self.project_generation,
                    receipt,
                );
                self.session_grid.pending_session_ticket = pending;
                if let Some(outcome) = result {
                    self.session_grid
                        .heartbeat
                        .finish_request(outcome == SessionTicketOutcome::Consumed);
                }
                match result {
                    Some(SessionTicketOutcome::Consumed) => {
                        visible_change |=
                            replace_status(&mut self.status, "session request consumed");
                    }
                    Some(SessionTicketOutcome::Rejected) => {
                        visible_change |=
                            replace_status(&mut self.status, "session request rejected");
                    }
                    Some(SessionTicketOutcome::Superseded) => {
                        visible_change |=
                            replace_status(&mut self.status, "session request superseded");
                    }
                    Some(SessionTicketOutcome::Interrupted) => {
                        visible_change |=
                            replace_status(&mut self.status, "session request interrupted");
                    }
                    None => {}
                }
                if !retried_busy_play {
                    match receipt.outcome {
                        hex_audio::prepared::ActionOutcome::Rejected(
                            hex_engine::PlaybackActionRejection::StreamActionCancelled,
                        ) => {}
                        hex_audio::prepared::ActionOutcome::Rejected(reason) => {
                            if !action_errors.is_empty() {
                                action_errors.push_str(" · ");
                            }
                            action_errors.push_str(reason.message());
                        }
                        hex_audio::prepared::ActionOutcome::Interrupted => {
                            if !action_errors.is_empty() {
                                action_errors.push_str(" · ");
                            }
                            action_errors.push_str("audio action interrupted");
                        }
                        _ => {}
                    }
                }
            }
            if outcome_failure.is_some() {
                if matches!(
                    self.audio_pub.latency_rebuild,
                    Some(crate::editor::audio_admission::LatencyRebuild::Fading { .. })
                ) {
                    self.audio_pub.latency_rebuild = None;
                }
                if !action_errors.is_empty() {
                    action_errors.push_str(" · ");
                }
                action_errors.push_str("audio command outcomes unavailable · restart audio");
            }
            if !action_errors.is_empty() {
                visible_change |= replace_error(&mut self.error, &action_errors);
            }
        } else {
            if self
                .audio_pub
                .pending_metronome_ticket
                .is_some_and(|ticket| consumed_command >= ticket)
            {
                let rejected = audio
                    .control
                    .status()
                    .and_then(|status| status.rejected_action())
                    .filter(|(ticket, _)| self.audio_pub.pending_metronome_ticket == Some(*ticket))
                    .map(|(_, reason)| reason);
                self.audio_pub.pending_metronome_ticket = None;
                visible_change = true;
                if let Some(reason) = rejected {
                    if reason == hex_engine::PlaybackActionRejection::MetronomeUnavailable {
                        self.audio_pub.desired_metronome = None;
                    }
                    replace_error(&mut self.error, "metronome request rejected · try again");
                }
            }
            let rejected_action_ticket = audio
                .control
                .status()
                .and_then(|status| status.rejected_action())
                .map(|(ticket, _)| ticket);
            self.audio_pub.play_intent.reconcile(
                consumed_command,
                actual_playing,
                rejected_action_ticket,
            );
            let (pending_session_ticket, session_outcome) = reconcile_session_ticket(
                self.session_grid.pending_session_ticket,
                self.project_generation,
                consumed_command,
                rejected_action_ticket,
            );
            self.session_grid.pending_session_ticket = pending_session_ticket;
            if let Some(outcome) = session_outcome {
                self.session_grid
                    .heartbeat
                    .finish_request(outcome == SessionTicketOutcome::Consumed);
            }
            match session_outcome {
                Some(SessionTicketOutcome::Consumed) => {
                    visible_change |= replace_status(&mut self.status, "session request consumed");
                }
                Some(SessionTicketOutcome::Rejected) => {
                    visible_change |= replace_status(&mut self.status, "session request rejected");
                }
                Some(SessionTicketOutcome::Superseded) => {
                    visible_change |=
                        replace_status(&mut self.status, "session request superseded");
                }
                Some(SessionTicketOutcome::Interrupted) => {
                    visible_change |=
                        replace_status(&mut self.status, "session request interrupted");
                }
                None => {}
            }
            if self
                .audio_pub
                .pending_seek_ticket
                .is_some_and(|ticket| consumed_command >= ticket)
            {
                self.audio_pub.pending_seek_ticket = None;
                visible_change = true;
                replace_status(&mut self.status, "cursor ready");
                clear_stale_playback_unavailable_error(&mut self.error);
            }
            if self
                .audio_pub
                .pending_play_start_retry
                .is_some_and(|retry| consumed_command >= retry.ticket)
            {
                self.audio_pub.pending_play_start_retry = None;
            }
        }
        (visible_change, action_errors)
    }

    pub(super) fn reconcile_audio_faults_and_routes_for_tick(
        &mut self,
        action_errors: &str,
    ) -> bool {
        let Some(audio) = self.audio.as_mut() else {
            return false;
        };
        let mut visible_change = false;
        if audio
            .control
            .status()
            .is_some_and(|status| status.device_fault.load(Relaxed))
        {
            self.session_grid.routes.clear();
            self.session_grid.heartbeat.stop();
            self.audio_pub.pending_audio_commands.clear();
            self.audio_pub.pending_metronome_ticket = None;
            self.session_grid.pending_session_ticket = None;
            self.audio_pub.pending_seek_ticket = None;
            self.audio_pub.pending_play_start_retry = None;
            self.audio_pub.deferred_toggle_play = None;
            self.audio_pub.deferred_metadata_seek = None;
            self.audio_pub.play_intent.clear();
            visible_change |= replace_status(&mut self.status, "audio device unavailable");
            let diagnostic = "audio device failed · restart audio to restore playback";
            let message = fault_with_action_errors(&self.error, diagnostic, action_errors);
            visible_change |= replace_error(&mut self.error, &message);
        } else if audio
            .control
            .status()
            .is_some_and(|status| status.render_fault.load(Relaxed))
        {
            self.session_grid.routes.clear();
            self.session_grid.heartbeat.stop();
            self.audio_pub.pending_audio_commands.clear();
            self.audio_pub.pending_metronome_ticket = None;
            self.audio_pub.pending_seek_ticket = None;
            self.audio_pub.pending_play_start_retry = None;
            self.session_grid.pending_session_ticket = None;
            self.audio_pub.deferred_toggle_play = None;
            self.audio_pub.deferred_metadata_seek = None;
            self.audio_pub.play_intent.clear();
            visible_change |= replace_status(&mut self.status, "audio render fault · stopped");
            let diagnostic = audio
                .control
                .status()
                .and_then(|status| status.render_fault_snapshot())
                .map_or_else(
                    || "audio render fault · stopped · edit or undo to recover".to_owned(),
                    |fault| {
                        format!(
                            "audio stopped · {}{} · frame {} · audio rev {} · edit or undo to recover",
                            fault.message,
                            if fault.truncated { " [truncated]" } else { "" },
                            fault.frame,
                            fault.audio_revision
                        )
                    },
                );
            let message = fault_with_action_errors(&self.error, &diagnostic, action_errors);
            visible_change |= replace_error(&mut self.error, &message);
        } else if audio
            .control
            .status()
            .is_some_and(|status| status.stream_source_changed.load(Acquire))
        {
            self.diagnostics.stream_source_warning = true;
            visible_change |= replace_status(&mut self.status, "streamed media unavailable");
            let diagnostic = "original media changed · reopen or relink it";
            let message = fault_with_action_errors(&self.error, diagnostic, action_errors);
            visible_change |= replace_error(&mut self.error, &message);
        } else if audio
            .control
            .status()
            .is_some_and(|status| status.take_stream_read_failure())
        {
            visible_change |= replace_status(&mut self.status, "streamed media read failed");
            let diagnostic = "streamed media read failed · check original media and retry playback";
            let message = fault_with_action_errors(&self.error, diagnostic, action_errors);
            visible_change |= replace_error(&mut self.error, &message);
        } else if self.diagnostics.stream_source_warning {
            self.diagnostics.stream_source_warning = false;
            if self.status == "streamed media unavailable" {
                visible_change |= replace_status(&mut self.status, "audio ready");
            }
            if self.error.as_deref() == Some("original media changed · reopen or relink it") {
                self.error = None;
                visible_change = true;
            }
        }
        if audio.control.status().is_some_and(|status| {
            !status.device_fault.load(Relaxed)
                && !status.render_fault.load(Relaxed)
                && !status.shutdown_complete.load(Acquire)
        }) {
            if let Some(identity) = audio.control.output_identity()
                && let Some(status) = audio.control.status()
            {
                visible_change |= self.session_grid.routes.poll(identity, status);
            }
        } else {
            self.session_grid.routes.clear();
            self.session_grid.heartbeat.stop();
        }
        visible_change
    }
}
