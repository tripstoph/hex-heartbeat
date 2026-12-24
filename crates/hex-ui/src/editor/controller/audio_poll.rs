//! Editor audio-event polling, output rebinding, publication observation reconciliation and comparison authoring.
mod publication;
use super::*;

// A comparison may retain its exact source context while authoring advances. Normalize only
// contexts accepted by the sealed comparison binding; intermediate revisions remain stale.
pub(in crate::editor) fn publication_observation_for_view(
    generation: u64,
    view: Option<&ViewState>,
    output: Option<u64>,
    observed: hex_engine::AudioSourceContext,
    observed_output: u64,
) -> PublicationObservationDisposition {
    let authored = view.map(|view| hex_engine::AudioSourceContext {
        project_generation: generation,
        editor_revision: view.revision,
    });
    let current = view.and_then(|view| {
        let source = view.canonical_audio_source.as_ref()?.context();
        Some(
            authored
                .filter(|context| view.audio_authoring_revision(*context) == Some(view.revision))
                .unwrap_or(source),
        )
    });
    let observed = view
        .filter(|view| view.audio_authoring_revision(observed) == Some(view.revision))
        .and(authored)
        .unwrap_or(observed);
    publication_observation_disposition(
        generation,
        view.map(|view| view.revision),
        current,
        output,
        observed,
        observed_output,
    )
}

pub(super) fn relinquish_client_matches(
    generation: u64,
    revision: Option<u64>,
    output: Option<u64>,
    old_output: u64,
    target: hex_engine::AudioSourceContext,
) -> bool {
    generation == target.project_generation
        && revision.is_none_or(|r| r <= target.editor_revision)
        && output == Some(old_output)
}

impl EditorView {
    /// Consume only the worker's ordered comparison proof. Runtime/source owners,
    /// output identity, publication tickets and audio revision never change here.
    pub(super) fn reconcile_comparison_authoring(&mut self, next: &Arc<ViewState>) {
        let Some(previous) = self.state.as_ref() else {
            return;
        };
        let Some(proof) = next.comparison_audio.as_ref() else {
            return;
        };
        if !proof.follows(previous, next, self.project_generation) {
            return;
        }
        let previous_revision = previous.revision;
        let matches = |state: &Arc<ViewState>, generation: u64| {
            generation == self.project_generation
                && state.revision == previous_revision
                && state
                    .canonical_audio_source
                    .as_ref()
                    .zip(next.canonical_audio_source.as_ref())
                    .is_some_and(|(old, retained)| Arc::ptr_eq(old, retained))
        };
        let canonical = |candidate: &PlaybackCandidate| {
            candidate.seek_request_id.is_none()
                && candidate.device_preview_identity.is_none()
                && candidate.tuning_preview_identity.is_none()
                && candidate.clip_preview_identity.is_none()
        };
        let resident_applied = self.audio_pub.document_audio_mode
            == hex_session::DocumentAudioMode::Resident
            && self
                .audio_pub
                .audible_playback
                .as_ref()
                .is_some_and(|candidate| {
                    canonical(candidate)
                        && matches(&candidate.state, candidate.project_generation)
                        && self.audio.as_ref().is_some_and(|audio| {
                            audio.control.status().is_some_and(|status| {
                                status.applied_revision.load(Acquire) == candidate.audio_revision
                            })
                        })
                });
        let verified_applied = self.audio_pub.document_audio_mode
            == hex_session::DocumentAudioMode::VerifiedStreaming
            && self.audio.as_ref().is_some_and(|audio| {
                audio
                    .control
                    .status()
                    .and_then(|status| status.applied_audio_source())
                    .is_some_and(|source| {
                        audio.control.output_identity() == Some(source.output_identity)
                            && source.context.project_generation == self.project_generation
                            && previous.audio_authoring_revision(source.context)
                                == Some(previous_revision)
                    })
            });
        let applied_is_current = resident_applied || verified_applied;
        // This proof preserves the actual active provider/runtime and selected
        // stable TrackId. Advance only this input's authoring correlation; never
        // replace its lease, held notes, request identity or slot reservations.
        if self
            .recording
            .computer_keyboard
            .input
            .as_ref()
            .is_some_and(|input| !input.is_cancelled())
            && let Some((generation, revision, _)) = &mut self.recording.computer_keyboard.target
            && *generation == self.project_generation
            && *revision == previous_revision
        {
            *revision = next.revision;
        }

        if let Some(pending) = self.audio_pub.pending_playback.as_mut()
            && pending.seek_request_id.is_none()
            && pending.device_preview_identity.is_none()
            && pending.tuning_preview_identity.is_none()
            && matches(&pending.state, pending.project_generation)
        {
            pending.state = Arc::clone(next);
            pending.project_revision = next.revision;
        }
        if let Some(pending) = self.audio_pub.pending_resident_publication.as_mut()
            && pending.seek_request_id.is_none()
            && pending.device_preview_identity.is_none()
            && pending.tuning_preview_identity.is_none()
            && matches(&pending.state, pending.project_generation)
        {
            pending.state = Arc::clone(next);
            pending.project_revision = next.revision;
        }
        for candidate in &mut self.audio_pub.playback_candidates {
            if canonical(candidate) && matches(&candidate.state, candidate.project_generation) {
                candidate.state = Arc::clone(next);
            }
        }
        if let Some(candidate) = self.audio_pub.audible_playback.as_mut()
            && canonical(candidate)
            && matches(&candidate.state, candidate.project_generation)
        {
            candidate.state = Arc::clone(next);
        }
        self.audio_pub.audio_admission.comparison_revision(
            crate::editor::audio_admission::ProjectRevision {
                generation: self.project_generation,
                revision: previous_revision,
            },
            crate::editor::audio_admission::ProjectRevision {
                generation: self.project_generation,
                revision: next.revision,
            },
            applied_is_current,
        );
        if applied_is_current && self.audio_pub.applied_project_revision == Some(previous_revision)
        {
            self.audio_pub.applied_project_revision = Some(next.revision);
        }
    }

    pub(in crate::editor) fn restart_audio_for_current_document(&mut self) -> bool {
        let Some(request_id) = self.audio_pub.restart_request_id.checked_add(1) else {
            self.error = Some("audio restart request id exhausted".into());
            return false;
        };
        self.audio_pub.restart_request_id = request_id;
        let project_generation = self.project_generation;
        let request = Request::RestartAudio {
            project_generation,
            request_id,
        };
        match self.service.submit(request) {
            Ok(()) => {
                self.worker_submitted();
                self.audio_pub.pending_restart_request = Some((project_generation, request_id));
                self.status = "preparing audio output".into();
                true
            }
            Err(error) => {
                self.audio_pub.pending_restart_request = None;
                self.error = Some(
                    format!(
                        "could not restart audio · {}",
                        crate::editor::user_errors::submit(&error)
                    )
                    .into(),
                );
                self.status = "audio unavailable".into();
                false
            }
        }
    }

    pub(in crate::editor) fn retire_audio_for_future_generation(&mut self) {
        self.invalidate_prepared_seek();
        self.retire_audio_preserving_gain_take();
        self.audio_pub.prepared_seek = None;
        self.audio_pub.latched_seek_intent = None;
        self.audio_pub.pending_recovery_generation = None;
        self.clear_recovery();
        self.audio_pub.pending_playback = None;
        self.audio_pub.pending_resident_publication = None;
        self.audio_pub.pending_audio_commands.clear();
        self.audio_pub.pending_seek_ticket = None;
        self.audio_pub.pending_play_start_retry = None;
        self.audio_pub.pending_metronome_ticket = None;
        self.session_grid.pending_session_ticket = None;
        self.session_grid.heartbeat = Default::default();
        self.audio_pub.playback_candidates.clear();
        self.audio_pub.audible_playback = None;
        self.audio_pub.deferred_toggle_play = None;
        self.audio_pub.deferred_metadata_seek = None;
        self.audio_pub.audio_admission.reset_audio();
    }

    /// Whether the current endpoint may stay open across a project replacement
    /// until the worker reports `OutputRebound` or `OutputReleased`. Only an
    /// idle Resident endpoint qualifies; anything else retires as before.
    pub(super) fn hold_audio_across_replacement(&self, next_generation: u64) -> bool {
        self.audio.as_ref().is_some_and(|audio| {
            audio.mode == hex_session::DocumentAudioMode::Resident
                && audio.control.output_identity().is_some()
                && audio.control.status().is_some()
        }) && !self.recording.gain.busy()
            && self
                .audio_pub
                .pending_audio_result
                .as_ref()
                .is_none_or(|pending| {
                    matches!(pending, PendingEditorAudioResult::Rebound { .. })
                        || pending.project_generation() < next_generation
                })
    }

    /// Keep the held endpoint for the current generation when the worker kept
    /// that exact output; otherwise request a fresh one.
    pub(super) fn apply_output_rebound(&mut self, output_identity: u64) {
        if let Some(audio) = self
            .audio
            .as_mut()
            .filter(|audio| audio.control.output_identity() == Some(output_identity))
        {
            if audio.mode == hex_session::DocumentAudioMode::Resident
                && audio.control.worker_owns_graph_publication()
            {
                audio
                    .control
                    .bind_resident_transport(self.project_generation);
            }
            self.status = "audio ready".into();
            self.reconcile_publication_observation();
            return;
        }
        // The kept output has no live client here (it was already closed), so
        // retire anything stale and reopen through the ordinary restart.
        self.retire_audio_preserving_gain_take();
        self.restart_audio_for_current_document();
    }

    pub(super) fn retain_future_audio_result(&mut self, result: PendingEditorAudioResult) {
        let slot_generation = self
            .audio_pub
            .pending_audio_result
            .as_ref()
            .map(PendingEditorAudioResult::project_generation);
        if !future_audio_result_replaces(slot_generation, result.project_generation()) {
            result.close();
            return;
        }
        if let Some(previous) = self.audio_pub.pending_audio_result.take() {
            previous.close();
        }
        self.audio_pub.pending_audio_result = Some(result);
    }

    pub(in crate::editor) fn poll_editor_audio_events(&mut self, cx: &mut App) -> bool {
        let mut changed = false;
        for _ in 0..UI_EVENT_BUDGET {
            let event = match self.audio_pub.audio_events.try_recv() {
                Ok(event) => event,
                Err(std::sync::mpsc::TryRecvError::Empty)
                | Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            };
            crate::diagnostics::record_audio_backend_event(cx, &event);
            match event {
                crate::EditorAudioEvent::PluginTransportToggle { project_generation } => {
                    if project_generation == self.project_generation {
                        let _scope = crate::diagnostics::action_scope(cx, "hex_editor::TogglePlay");
                        self.toggle_play();
                        changed = true;
                    }
                }
                crate::EditorAudioEvent::PluginEditorWindows {
                    project_generation,
                    output_identity,
                    devices,
                } => {
                    if project_generation == self.project_generation
                        && self
                            .audio
                            .as_ref()
                            .and_then(|audio| audio.control.output_identity())
                            == Some(output_identity)
                    {
                        changed |= self.device_panel.plugin_editor_windows != devices;
                        self.device_panel.plugin_editor_windows = devices;
                    }
                }
                crate::EditorAudioEvent::PluginEditorInput(input) => {
                    changed |= self.observe_plugin_editor_input(input.as_deref());
                }
                crate::EditorAudioEvent::PluginParameterTouched {
                    source,
                    binding,
                    device,
                    parameter,
                    sequence,
                    value,
                } => {
                    changed |= crate::editor::device_panel::vst3_parameters::touched(
                        self, source, binding, device, parameter, sequence, value,
                    );
                }
                crate::EditorAudioEvent::RelinquishClient {
                    old_output_identity,
                    target,
                } => {
                    if target.project_generation > self.project_generation
                        && self
                            .audio
                            .as_ref()
                            .and_then(|a| a.control.output_identity())
                            == Some(old_output_identity)
                    {
                        // A replacement not yet installed here retires this
                        // output; close it now so the fresh open can proceed.
                        self.retire_audio_preserving_gain_take();
                        changed = true;
                        continue;
                    }
                    if !relinquish_client_matches(
                        self.project_generation,
                        self.state.as_ref().map(|s| s.revision),
                        self.audio
                            .as_ref()
                            .and_then(|a| a.control.output_identity()),
                        old_output_identity,
                        target,
                    ) {
                        continue;
                    }
                    if !self.retire_audio_preserving_gain_take() {
                        changed = true;
                        continue;
                    }
                    self.status = "preparing sampler audio".into();
                    changed = true;
                }
                crate::EditorAudioEvent::Opened {
                    project_generation,
                    restart_request,
                    mut audio,
                } => {
                    match audio_event_disposition(
                        self.project_generation,
                        self.audio_pub.pending_restart_request,
                        project_generation,
                        restart_request,
                    ) {
                        AudioEventDisposition::Ignore => {
                            audio.control.close();
                            continue;
                        }
                        AudioEventDisposition::Future => {
                            self.retire_audio_for_future_generation();
                            if self
                                .audio_pub
                                .pending_restart_request
                                .is_some_and(|(generation, _)| generation < project_generation)
                            {
                                self.audio_pub.pending_restart_request = None;
                            }
                            self.retain_future_audio_result(PendingEditorAudioResult::Opened {
                                project_generation,
                                restart_request,
                                audio,
                            });
                            changed = true;
                            continue;
                        }
                        AudioEventDisposition::Current => {}
                    }
                    if self
                        .audio_pub
                        .pending_audio_result
                        .as_ref()
                        .is_some_and(|pending| pending.project_generation() <= project_generation)
                        && let Some(previous) = self.audio_pub.pending_audio_result.take()
                    {
                        previous.close();
                    }
                    let new_identity = audio.control.output_identity();
                    if self
                        .audio
                        .as_ref()
                        .is_none_or(|current| current.control.output_identity() != new_identity)
                    {
                        // Audio revision numbers restart with the output. Preserve only an
                        // observation already correlated to this newly opened endpoint.
                        self.reset_output_publication_tracking(new_identity);
                    }
                    let preserve_outcome_error = self.audio_pub.retired_action_outcomes.is_some()
                        || self
                            .audio
                            .as_ref()
                            .is_some_and(|current| current.control.has_action_outcomes());
                    if !self.retire_audio_preserving_gain_take() {
                        audio.control.close();
                        changed = true;
                        continue;
                    }
                    self.audio_pub.document_audio_mode = audio.mode;
                    self.audio = Some(audio);
                    let mut recovery_status = None;
                    if restart_request.is_some()
                        && let Some(generation) = self.audio_pub.pending_recovery_generation
                    {
                        self.audio_pub.recovery.opened(generation);
                        match self.audio_pub.document_audio_mode {
                            hex_session::DocumentAudioMode::Resident => {
                                if self.enqueue(Request::RestorePlayback { generation }) {
                                    recovery_status = Some("restoring audio graph");
                                } else {
                                    self.fail_audio_recovery(
                                        "audio opened but graph restore was not admitted",
                                    );
                                }
                            }
                            hex_session::DocumentAudioMode::VerifiedStreaming => {
                                recovery_status = Some("preparing streamed audio");
                            }
                        }
                    }
                    self.audio_pub.pending_restart_request = None;
                    self.status = recovery_status.unwrap_or("audio ready").into();
                    if !preserve_outcome_error {
                        self.error = None;
                    }
                    self.reconcile_publication_observation();
                    changed = true;
                }
                crate::EditorAudioEvent::OutputRebound {
                    project_generation,
                    output_identity,
                } => {
                    match audio_event_disposition(
                        self.project_generation,
                        self.audio_pub.pending_restart_request,
                        project_generation,
                        None,
                    ) {
                        AudioEventDisposition::Ignore => continue,
                        AudioEventDisposition::Future => {
                            // Keep the held endpoint; apply with the replacement.
                            self.retain_future_audio_result(PendingEditorAudioResult::Rebound {
                                project_generation,
                                output_identity,
                            });
                            continue;
                        }
                        AudioEventDisposition::Current => {}
                    }
                    self.apply_output_rebound(output_identity);
                    changed = true;
                }
                crate::EditorAudioEvent::OutputReleased {
                    project_generation: _,
                    old_output_identity,
                } => {
                    if self
                        .audio
                        .as_ref()
                        .and_then(|a| a.control.output_identity())
                        == Some(old_output_identity)
                    {
                        self.retire_audio_preserving_gain_take();
                        if self.audio_pub.pending_restart_request.is_some() {
                            self.clear_audio_accounting();
                        }
                        self.status = "preparing audio output".into();
                        changed = true;
                    }
                }
                crate::EditorAudioEvent::Unavailable {
                    project_generation,
                    restart_request,
                    error,
                } => {
                    match audio_event_disposition(
                        self.project_generation,
                        self.audio_pub.pending_restart_request,
                        project_generation,
                        restart_request,
                    ) {
                        AudioEventDisposition::Ignore => continue,
                        AudioEventDisposition::Future => {
                            self.retire_audio_for_future_generation();
                            if self
                                .audio_pub
                                .pending_restart_request
                                .is_some_and(|(generation, _)| generation < project_generation)
                            {
                                self.audio_pub.pending_restart_request = None;
                            }
                            self.retain_future_audio_result(
                                PendingEditorAudioResult::Unavailable {
                                    project_generation,
                                    restart_request,
                                    error,
                                },
                            );
                            changed = true;
                            continue;
                        }
                        AudioEventDisposition::Current => {}
                    }
                    // OutputReleased precedes every replacement open. If the
                    // original client is still here, restart preflight failed
                    // and the worker still owns the live plug-in state.
                    if restart_request.is_some()
                        && self.audio_pub.pending_recovery_generation.is_some()
                        && self.audio.is_some()
                    {
                        self.clear_recovery();
                        self.audio_pub.pending_recovery_generation = None;
                        self.audio_pub.pending_restart_request = None;
                        self.status = "audio restart refused".into();
                        self.error = Some(error.to_string().into());
                        changed = true;
                        continue;
                    }
                    if self
                        .audio_pub
                        .pending_audio_result
                        .as_ref()
                        .is_some_and(|pending| pending.project_generation() <= project_generation)
                        && let Some(previous) = self.audio_pub.pending_audio_result.take()
                    {
                        previous.close();
                    }
                    self.retire_audio_preserving_gain_take();
                    if self
                        .audio_pub
                        .pending_publication_observation
                        .as_ref()
                        .is_some_and(|pending| {
                            pending.context.project_generation <= project_generation
                        })
                    {
                        self.audio_pub.pending_publication_observation = None;
                    }
                    if self.audio_pub.pending_recovery_generation.is_some() {
                        self.fail_audio_recovery(error);
                        changed = true;
                        continue;
                    }
                    self.audio_pub.pending_restart_request = None;
                    self.audio_pub.pending_recovery_generation = None;
                    let message = crate::editor::audio_unavailable::unavailable_message(&error);
                    self.status = message.clone();
                    self.error = Some(message.into());
                    changed = true;
                }
                crate::EditorAudioEvent::Publication {
                    context,
                    output_identity,
                    state,
                } => {
                    self.retain_publication_observation(context, output_identity, state);
                    changed = true;
                }
                crate::EditorAudioEvent::OutputRouteChanged { output_identity } => {
                    if self
                        .audio
                        .as_ref()
                        .and_then(|audio| audio.control.output_identity())
                        == Some(output_identity)
                    {
                        self.audio_pub.route_follow = Some(output_identity);
                        changed = true;
                    }
                }
                crate::EditorAudioEvent::NativeLatencyRestart { source } => {
                    if self.audio_pub.latency_rebuild.is_none()
                        && self.audio_pub.stopped_playback_restore.is_none()
                        && self.project_generation == source.context.project_generation
                        && self
                            .audio
                            .as_ref()
                            .and_then(|audio| audio.control.status())
                            .and_then(|status| status.native_effect_source())
                            == Some(source)
                        && let Some(state) = self.state.as_ref()
                        && state.audio_authoring_revision(source.context) == Some(state.revision)
                    {
                        self.audio_pub.latency_rebuild =
                            Some(crate::editor::audio_admission::LatencyRebuild::Waiting {
                                project: crate::editor::audio_admission::ProjectRevision {
                                    generation: self.project_generation,
                                    revision: state.revision,
                                },
                                output: source.output_identity,
                                runtime_audio: Some(source.audio_revision),
                            });
                        changed = true;
                    }
                }
                crate::EditorAudioEvent::PluginEditorRetirementIssue {
                    project_generation,
                    device: _,
                    issue,
                } => {
                    if project_generation == self.project_generation {
                        let (message, failed) = match issue {
                            crate::PluginEditorRetirementIssue::NeedsDisposition => ("vst3 editor changes are retained · pending project confirmation".to_owned(), true),
                            crate::PluginEditorRetirementIssue::Failure(reason) => (format!("vst3 audio needs attention · {} · recent edits may not be saved", reason.to_lowercase()), true),
                            crate::PluginEditorRetirementIssue::TailLatencyPending => ("vst3 tail latency changed · timing may be affected while the tail plays".to_owned(), false),
                        };
                        self.status = message.clone();
                        if failed {
                            self.error = Some(message.into());
                        }
                        changed = true;
                    }
                }
                crate::EditorAudioEvent::DegradedPlugins {
                    project_generation,
                    output_identity,
                    devices,
                    reasons,
                } => {
                    if project_generation == self.project_generation
                        && self
                            .audio
                            .as_ref()
                            .and_then(|audio| audio.control.output_identity())
                            == Some(output_identity)
                    {
                        self.device_panel.degraded_plugins =
                            crate::editor_backend::DegradedDevices::with_reasons(devices, reasons);
                        self.device_panel.reloading_plugins.retain(|device| {
                            self.device_panel.degraded_plugins.contains(device.value())
                        });
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    pub(in crate::editor) fn clear_route_telemetry(&mut self) {
        self.session_grid.routes.clear();
    }

    /// Retire editor export custody for an `Export` or `ExportRange` the
    /// service refused before admission; no export event will ever arrive.
    pub(super) fn retire_unsubmitted_export(&mut self, request: &Request) {
        if matches!(request, Request::Export(_) | Request::ExportRange { .. }) {
            self.persistence.export_pending = false;
            if let Some(control) = self.persistence.export_control.take() {
                control.cancel();
            }
            self.persistence.export_window = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relinquish_client_matches_requires_exact_generation_revision_and_output() {
        let ctx = hex_engine::AudioSourceContext {
            project_generation: 3,
            editor_revision: 5,
        };
        assert!(relinquish_client_matches(3, Some(5), Some(11), 11, ctx));
        assert!(!relinquish_client_matches(4, Some(5), Some(11), 11, ctx));
        assert!(!relinquish_client_matches(3, Some(6), Some(11), 11, ctx));
        assert!(!relinquish_client_matches(3, Some(5), Some(12), 11, ctx));
        assert!(relinquish_client_matches(3, None, Some(11), 11, ctx));
        assert!(!relinquish_client_matches(3, Some(5), None, 11, ctx));
    }

    #[test]
    fn submitted_audio_status_respects_already_applied_and_clears_on_ack() {
        let mut status = String::from("audio batch imported · one undo");
        assert!(!record_submitted_audio_status(&mut status, 644, 644));
        assert_eq!(status, "audio batch imported · one undo");

        let mut stale_waiting = String::from("audio revision 643 submitted · waiting for playback");
        assert!(record_submitted_audio_status(&mut stale_waiting, 644, 644));
        assert_eq!(stale_waiting, "audio ready");

        let mut pending = String::from("preparing audio");
        assert!(record_submitted_audio_status(&mut pending, 645, 644));
        assert_eq!(
            pending,
            "audio revision 645 submitted · waiting for playback"
        );
        assert!(!clear_applied_submitted_audio_status(&mut pending, 644));
        assert!(clear_applied_submitted_audio_status(&mut pending, 645));
        assert_eq!(pending, "audio ready");
    }
}
