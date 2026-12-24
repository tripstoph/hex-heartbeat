//! Ordered session worker event ingestion and canonical state/receipt reconciliation.
mod reconcile;
use super::*;
pub(super) struct ReceivePostState {
    pub(super) event_state: Arc<ViewState>,
    pub(super) revision: u64,
    pub(super) clip_cut_completed: bool,
    pub(super) sampler_edit_complete: Option<u64>,
    pub(super) sampler_load_complete: Option<hex_session::service::SamplerLoadCompletion>,
    pub(super) sampler_load_succeeded: bool,
    pub(super) import_receipt: Option<(crate::editor::external_audio_drop::ImportDisplay, bool)>,
    pub(super) recorded_audio_failed_path: Option<std::path::PathBuf>,
    pub(super) bounce_completed: bool,
    pub(super) bounce_drop_cursor: Option<crate::editor::edit_cursor::DropCursor>,
    pub(super) successfully_opened_path: Option<std::path::PathBuf>,
    pub(super) scene_duplicate_intent: Option<crate::editor::PendingSceneDuplicate>,
    pub(super) time_duplicate_repeats: u8,
    pub(super) recovering_refused_resize: bool,
    pub(super) recovering_refused_time_copy: bool,
    pub(super) initialize_clip_selection: bool,
    pub(super) save_confirmation_required: bool,
    pub(super) bounced_created_tracks: Vec<hex_project::TrackId>,
    pub(super) clip_drop: Option<(
        crate::editor::edit_cursor::DropCursor,
        Option<hex_project::ClipId>,
    )>,
    pub(super) midi_edit_audition: Option<crate::editor::midi_pending_drag::EditAudition>,
    pub(super) retired_trim: Option<crate::editor::trim::RetiredTrimViewport>,
    pub(super) group_copy_intent: Option<crate::editor::group_copy::Pending>,
    pub(super) midi_step_complete: Option<crate::editor::midi_step::Pending>,
    pub(super) created_note_selection: Option<crate::editor::midi_created_selection::Completion>,
    pub(super) duplicate_completion: Option<crate::editor::duplicate::Completion>,
    pub(super) track_clipboard_completion: Option<crate::editor::track_clipboard::Completion>,
}

impl EditorView {
    pub(in crate::editor) fn receive(&mut self, mut event: Event) -> Option<std::path::PathBuf> {
        // Read acknowledgements must not retire any edit's ordered completion
        // custody, even if the worker consumed the query while an edit queued.
        if event.plugin_parameter_observation {
            event.request_complete = false;
        }
        if !event.project_replaced
            && let Some(previous) = self.state.as_ref()
            && let Some(proof) = event.state.comparison_audio.as_ref()
            && !proof.follows(previous, &event.state, self.project_generation)
            && !(previous.revision == event.state.revision
                && previous.project == event.state.project
                && previous
                    .canonical_audio_source
                    .as_ref()
                    .zip(event.state.canonical_audio_source.as_ref())
                    .is_some_and(|(old, current)| {
                        Arc::ptr_eq(old, current)
                            && current.context().project_generation == self.project_generation
                            && event.state.audio_authoring_revision(current.context())
                                == Some(event.state.revision)
                    }))
        {
            // Worker events are ordered and retained under backpressure. A
            // duplicate old proof or mismatched source cannot advance authoring,
            // admission, an input target, or any pending publication owner.
            return None;
        }
        if self
            .diagnostics
            .track_switch_observation
            .as_ref()
            .is_some_and(|view| event.project_replaced || event.state.revision >= view.revision)
        {
            self.diagnostics.track_switch_observation = None;
        }
        if event.request_complete && event.error.is_some() {
            self.cancel_new_preparation();
        }
        let clip_cut_completed = self.observe_clip_cuts(&event);
        self.persistence.document_format_upgrade_required = event.document_format_upgrade_required;
        self.diagnostics.recovery_failure = event.recovery_failure.clone();
        self.observe_automation_close(&event);
        let sampler_edit_complete = event.sampler_edit_complete;
        if let Some(offer) = event.device_insert_confirmation.take() {
            self.install_device_confirmation(offer);
        }
        self.plugin_effect_complete(&event);
        self.observe_recent_device_completions(&event);
        self.native_automation_take_completion(&event);
        self.observe_automation_take_recovery(&event);
        if let Some(result) = event.plugin_parameters.take() {
            crate::editor::device_panel::vst3_parameters::install_result(
                self,
                result,
                event.state.revision,
            );
        }
        if let Some(result) = event.plugin_parameter_conversion.take() {
            crate::editor::device_panel::vst3_parameters::install_conversion_result(
                self,
                result,
                event.state.revision,
            );
        }
        let sampler_load_complete = event.sampler_load_complete;
        let sampler_load_succeeded = event.error.is_none();
        let crate::editor::pending_edit_custody::PendingEditOutcomes {
            audio_placement_selection,
            retry_clip_resize,
            clip_drop,
            midi_edit_audition,
            retired_trim,
            loop_complete,
            group_copy_intent,
            midi_step_complete,
            created_note_selection,
            duplicate_completion,
            track_clipboard_completion,
        } = self.observe_pending_edit_completions(&mut event);
        if event.project_replaced {
            self.reset_momentary_tools();
            self.timeline_nav.section_loop_key = Default::default();
            self.timeline_nav.locators.clear_review_key();
            self.cancel_focal_on_mode_change();
            self.clear_device_confirmation_on_project_replace();
            self.device_panel.pending_plugin_effect.take();
            self.device_panel.failed_plugin_proposal.take();
            self.retire_sampler_parameter();
            self.retire_first_sampler_load();
            self.cancel_open_after_save();
            self.invalidate_prepared_seek();
            let next_generation = self.project_generation.saturating_add(1);
            // A held endpoint stays open until the worker names the outcome
            // (`OutputRebound`/`OutputReleased`) or a fresh result replaces it.
            if !self.hold_audio_across_replacement(next_generation) {
                self.retire_audio_preserving_gain_take();
            }
            if self
                .audio_pub
                .pending_audio_result
                .as_ref()
                .is_some_and(|pending| pending.project_generation() < next_generation)
                && let Some(pending) = self.audio_pub.pending_audio_result.take()
            {
                pending.close();
            }
            if self
                .audio_pub
                .pending_restart_request
                .is_some_and(|(generation, _)| generation < next_generation)
            {
                self.audio_pub.pending_restart_request = None;
            }
            self.audio_pub.pending_recovery_generation = None;
            self.clear_recovery();
            self.audio_pub.pending_playback = None;
            self.audio_pub.pending_resident_publication = None;
            self.audio_pub.prepared_seek = None;
            self.audio_pub.latched_seek_intent = None;
            self.audio_pub.pending_audio_commands.clear();
            self.audio_pub.pending_seek_ticket = None;
            self.audio_pub.pending_play_start_retry = None;
            self.audio_pub.pending_metronome_ticket = None;
            self.session_grid.pending_session_ticket = None;
            self.session_grid.heartbeat.stop();
            self.audio_pub.playback_candidates.clear();
            self.audio_pub.audible_playback = None;
            self.audio_pub.deferred_toggle_play = None;
            self.audio_pub.deferred_metadata_seek = None;
            self.audio_pub.audio_admission.reset_audio();
        }
        if (event.stopped_playback_restore_cancelled
            || (event.stopped_playback_restore_complete && event.error.is_some()))
            && event.playback.is_none()
        {
            self.audio_pub.stopped_playback_restore = None;
            self.audio_pub.deferred_play = None;
        }
        if event.project_replaced {
            self.audio_pub.stopped_playback_restore = None;
            self.audio_pub.vst3_dsp_dirty = false;
            self.audio_pub.vst3_pause_reset_attempted = false;
            self.browser.pending_insertions.clear();
            self.browser.marked_sample = None;
            self.browser.marked_window = None;
            self.browser.marked_asset = None;
        }
        if event.request_complete
            && event.computer_keyboard_complete.is_none()
            && event.error.is_some()
            && event.playback.is_none()
        {
            self.recording.gain.arm_failed();
        }
        let mut import_receipt = None;
        let mut recorded_audio_failed_path = None;
        if event
            .audio_batch_complete
            .as_ref()
            .is_some_and(|completed| {
                self.persistence
                    .audio_batch
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, completed))
            })
        {
            if event.error.is_some() {
                recorded_audio_failed_path = self.recording.audio.pending_commit_path.take();
            } else {
                self.recording.audio.pending_commit_path = None;
            }
            import_receipt = self
                .persistence
                .import_display
                .take()
                .map(|display| (display, event.error.is_none()));
            if let (Some((display, _)), Some(failure)) =
                (&import_receipt, &mut event.audio_batch_failure)
            {
                failure.member += display.installed_count();
            }
            self.persistence.audio_batch = None;
            self.persistence.audio_batch_progress = None;
        }
        let consolidate = self.reconcile_group_selection(&event);
        let bounce_completed = event.bounce_complete.as_ref().is_some_and(|completed| {
            self.persistence
                .bounce_control
                .as_ref()
                .is_some_and(|active| active.same_job(completed))
        });
        let bounce_drop_cursor = if bounce_completed {
            self.persistence.bounce_control = None;
            self.clear_active_bounce_display();
            self.persistence
                .pending_bounce_drop
                .take()
                .and_then(|p| p.complete(&event))
        } else {
            None
        };
        if event.project_replaced {
            self.abandon_bounce();
        }
        // A bounce drop's ghost retires with its job's terminal, in the same
        // receive that installs the adopted (or unchanged, refused) state.
        if self.persistence.bounce_control.is_none() {
            self.persistence.pending_bounce_drop = None;
            self.clear_active_bounce_display();
        }
        if event.save_complete {
            self.persistence.saving_project = false;
        }
        if let Some(exists) = event.default_template_exists {
            self.persistence.default_template_exists = exists;
        }
        if event.request_complete && !event.plugin_parameter_observation {
            self.worker_requests_pending = self.worker_requests_pending.saturating_sub(1);
            self.complete_direct_capture(
                (event.error.is_none() && !event.project_replaced).then_some(&event.state.project),
            );
        }
        if self
            .browser
            .insertion_flight
            .as_mut()
            .is_some_and(|flight| flight.finished(self.project_generation, &event))
        {
            self.remember_marked_import(&event);
            self.browser.insertion_flight = None;
        }
        // Combined input receipts belong to the keyboard request below.
        // A standalone expression request already has a controller target.
        if event.computer_keyboard_complete.is_none()
            && let Some(input) = &event.live_expression_complete
        {
            if self
                .state
                .as_ref()
                .is_some_and(|state| state.revision == event.state.revision)
                && self.controller_input_matches(input)
            {
                self.controller_expression_prepared();
            } else {
                input.cancel();
                return None;
            }
        }
        if let Some(input) = &event.live_expression_note_only {
            if self
                .state
                .as_ref()
                .is_some_and(|state| state.revision == event.state.revision)
                && self.controller_note_only_matches(input)
            {
                self.controller_note_only_prepared();
            } else {
                input.cancel();
                return None;
            }
        }
        if event.open_complete {
            self.persistence.opening_project = false;
            self.persistence.open_progress = None;
            self.persistence.pending_open_path = None;
            self.persistence.pending_open_mode = None;
            self.interaction.duplicate_intent.cancel_chain();
            if !event.project_replaced || event.error.is_some() {
                self.persistence.requested_audio_mode = None;
            }
        }
        if event
            .restore_complete
            .is_some_and(|generation| self.audio_pub.recovery.generation() != Some(generation))
        {
            return None;
        }
        if let Some(input) = event.tuning_audition_complete.as_ref() {
            let current = self.settings.tuning.open
                && input.project_generation == self.project_generation
                && self
                    .settings
                    .tuning
                    .audition_input
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, input))
                && self
                    .state
                    .as_ref()
                    .is_some_and(|state| state.revision == event.state.revision);
            if !current {
                input.cancel();
                return None;
            }
            self.settings.tuning.audition_preparing = false;
            if input.is_cancelled() {
                self.cancel_tuning_audition();
                if let Some(error) = event.error {
                    self.settings.tuning.error = Some(error.clone());
                    self.error = Some(error.into());
                }
                return None;
            }
        }
        if let Some(request_id) = event.computer_keyboard_complete {
            let note_audition =
                self.midi_audition_preparation_matches(request_id, event.state.revision);
            let current = note_audition
                || (((self.recording.computer_keyboard.enabled
                    && !self.recording.computer_keyboard.suspended)
                    || (self.controller_wants_live_notes()
                        && !self.recording.computer_keyboard.hardware_retry_blocked))
                    && request_id == self.recording.computer_keyboard.request_id
                    && self.recording.computer_keyboard.target
                        == self
                            .live_midi_target_track(&event.state.project)
                            .map(|track| (self.project_generation, event.state.revision, track))
                    && self
                        .recording
                        .computer_keyboard
                        .input
                        .as_ref()
                        .is_some_and(|input| !input.is_cancelled())
                    && self
                        .state
                        .as_ref()
                        .is_some_and(|state| state.revision == event.state.revision));
            if let Some(input) = event.live_expression_complete.take() {
                if current
                    && !note_audition
                    && event.error.is_none()
                    && self.controller_wants_live_notes()
                    && self.controller_target()
                        == Some((input.project_generation, input.track, input.instrument))
                {
                    self.recording.computer_keyboard.paired_expression = Some(input);
                } else {
                    input.cancel();
                }
            }
            if current {
                let was_preparing_midi = self.midi_editor.recorder.preparing();
                self.recording.computer_keyboard.prepared = event.error.is_none();
                if event.error.is_some() {
                    self.midi_recording_preparation_failed();
                }
                let audition_ok = event.error.is_none();
                if let Some(error) = event.error {
                    self.error = Some(error.into());
                    if was_preparing_midi {
                        // A failed MIDI-recording preparation must not block ordinary
                        // live MIDI monitoring on the next tick.
                        self.reprepare_controller_for_recording();
                        self.cancel_computer_keyboard();
                        self.recording.computer_keyboard.suspended = false;
                    } else {
                        self.cancel_computer_keyboard();
                        self.recording.computer_keyboard.suspended = true;
                        self.recording.computer_keyboard.hardware_retry_blocked = true;
                    }
                }
                if audition_ok {
                    let _ = self.try_trigger_midi_audition_now();
                }
                if let Some(playback) = event.playback {
                    let previous_reset =
                        self.audio_pub.pending_playback.as_ref().map(|pending| {
                            (pending.project_generation, pending.install_fresh_runtime)
                        });
                    let mut pending = pending_playback_for_state(
                        Arc::clone(&event.state),
                        self.project_generation,
                        playback,
                    );
                    pending.install_fresh_runtime = retained_install_fresh_policy(
                        false,
                        self.project_generation,
                        previous_reset,
                    );
                    self.audio_pub.pending_playback = Some(pending);
                }
            }
            return None;
        }
        let successfully_opened_path =
            (event.open_complete && event.project_replaced && event.error.is_none())
                .then(|| event.state.document_path.clone())
                .flatten();
        if let Some(generation) = event.restore_complete {
            if let Some(error) = &event.error {
                self.fail_audio_recovery(error.clone());
            } else {
                self.audio_pub.recovery.restored(generation);
            }
        }
        // Scene duplication is admitted only with no pending worker request, so
        // its next completion is the exact response for this bounded intent.
        let scene_duplicate_intent =
            if event.request_complete && !event.gesture_request && !event.tuning_gesture_request {
                self.session_grid.pending_scene_duplicate.take()
            } else {
                None
            };
        self.observe_catalog_barrier(&event);
        let event_state = Arc::clone(&event.state);
        let revision = event_state.revision;
        if !event.project_replaced {
            // A successful comparison commit can also report a later recovery
            // checkpoint error. Reconcile its sealed, ordered proof regardless
            // of that diagnostic; a refusal without valid proof cannot advance
            // audio correlation. The error is still surfaced below.
            self.reconcile_comparison_authoring(&event_state);
        }
        if event.project_replaced
            || self
                .state
                .as_ref()
                .is_some_and(|previous| previous.revision != revision)
        {
            self.device_panel.resident_preview = None;
            self.audio_pub.resident_tuning_preview = None;
            self.invalidate_prepared_seek();
            self.cancel_active_browser_audio_drag();
        }
        // Resize previews retain their own captured viewport through the exact
        // terminal below. Never adopt that private extent as canonical tail.
        let resize_owns_viewport = retired_trim.is_some()
            || self.interaction.pending_trim.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some();
        self.reconcile_arranger_navigation(
            &event_state,
            event.project_replaced,
            resize_owns_viewport,
        );
        let time_range_was_pending = self.interaction.pending_time_range_move.is_some();
        let recovery_before_time_completion = self.audio_pub.recovery.generation();
        let time_duplicate_repeats = if event.project_replaced {
            self.interaction.time_range_move_gesture = None;
            self.interaction.pending_time_range_move = None;
            self.interaction.ahead_time_range_move = None;
            0
        } else {
            self.complete_time_duplicate_pair(&event)
        };
        let recovering_refused_resize = retry_clip_resize.is_some_and(|request| {
            if self.audio.is_none()
                || self
                    .state
                    .as_ref()
                    .is_none_or(|state| state.revision != revision)
            {
                self.retire_unsubmitted_request(&request, Some("clip edit source changed"));
                return false;
            }
            self.recover_before_graph_edit(
                crate::editor::recovery_state::DeferredEditKind::GraphEdit,
                request,
            )
        });
        let recovering_refused_time_copy = event.resident_edit_source_unavailable.is_some()
            && recovery_before_time_completion.is_none()
            && self
                .audio_pub
                .recovery
                .deferred_edit
                .as_ref()
                .is_some_and(|edit| {
                    edit.kind == crate::editor::recovery_state::DeferredEditKind::TimeDuplicate
                });
        if !event.project_replaced {
            crate::editor::loop_rail::cancel_stale(
                self,
                self.project_generation,
                revision,
                event_state.project.loop_region(),
            );
        }
        if self
            .state
            .as_ref()
            .is_some_and(|state| state.revision != revision)
        {
            self.cancel_stale_midi_creation_gestures(revision);
        }
        self.timeline_caches
            .drag_lanes
            .retain(|track, _| event.state.project.track(*track).is_some());
        self.timeline_caches
            .drag_lane_epochs
            .retain(|track, _| event.state.project.track(*track).is_some());
        self.timeline_caches
            .track_drop_lanes
            .retain(|track, _| event.state.project.track(*track).is_some());
        self.tracks.gain_lane.reconcile(
            self.project_generation,
            revision,
            &event.state.project,
            event.project_replaced,
        );
        // Initial population may choose the first clip. Subsequent control
        // acknowledgements must not recreate a deliberately empty selection.
        let initialize_clip_selection = self
            .state
            .as_ref()
            .is_none_or(|state| state.project.tracks().is_empty())
            && !event.state.project.tracks().is_empty();
        let save_confirmation_required =
            event.save_confirmation_required && !event.project_replaced;
        let loop_was_enabled = self
            .state
            .as_ref()
            .and_then(|state| state.project.loop_region())
            .is_some_and(|region| region.enabled());
        self.complete_device_duplicate(&event);
        self.reconcile_deleted_device_selection(&event);
        if event.project_replaced
            || self
                .pending_edits
                .committed_paste_view
                .as_ref()
                .is_some_and(|view| event.state.revision >= view.revision)
        {
            self.pending_edits.committed_paste_view = None;
        }
        if event.project_replaced
            || (time_range_was_pending
                && self.interaction.pending_time_range_move.is_none()
                && event.request_complete
                && !event.plugin_parameter_observation)
        {
            self.pending_edits.committed_time_range_copy_view = None;
        }
        let bounced_created_tracks: Vec<hex_project::TrackId> =
            if bounce_completed && event.error.is_none() && !event.project_replaced {
                self.state
                    .as_ref()
                    .map(|previous| {
                        let existing: std::collections::BTreeSet<_> = previous
                            .project
                            .tracks()
                            .iter()
                            .map(hex_project::Track::id)
                            .collect();
                        event
                            .state
                            .project
                            .tracks()
                            .iter()
                            .map(hex_project::Track::id)
                            .filter(|id| !existing.contains(id))
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
        self.state = Some(Arc::clone(&event_state));
        if !event.project_replaced {
            if let Ok(mut cache) = self
                .timeline_caches
                .waveform_geometry_cache
                .try_borrow_mut()
            {
                cache.prune_expired();
            }
            if let Ok(mut cache) = self.audio_detail.waveform_geometry_cache.try_borrow_mut() {
                cache.prune_expired();
            }
        }
        if let Some(project) = self
            .state
            .as_ref()
            .map(|state| std::sync::Arc::clone(&state.project))
        {
            self.reconcile_record_arms(&project, event.project_replaced);
        }
        if let Some(selection) = audio_placement_selection {
            self.install_audio_placement_selection(selection);
        }
        if self
            .interaction
            .selection_loop_start
            .is_some_and(|(_, region)| {
                self.state
                    .as_ref()
                    .and_then(|state| state.project.loop_region())
                    != Some(region)
            })
        {
            self.interaction.selection_loop_start = None;
        }
        if !event.project_replaced {
            self.retire_point_cursor_on_loop_enable(loop_was_enabled);
        }
        self.gain_take_state_installed();
        self.device_automation_state_installed(event.project_replaced);
        if save_confirmation_required {
            self.queue_save_confirmation();
        }
        self.observe_midi_take_completion(event.midi_take_complete);
        if loop_complete {
            self.loop_state_installed(event.error.is_none());
        }
        // Capture is submitted only with an empty edit queue. The next
        // ordered completion owns its cutoff, just like scene duplication.
        let edit_terminal =
            event.request_complete && !event.gesture_request && !event.tuning_gesture_request;
        let edit_succeeded = event.error.is_none() && !event.project_replaced;
        if edit_terminal {
            if !edit_succeeded {
                self.recording.capture_midi.cancel_pending();
                self.recording.capture_automation.cancel_pending();
            } else {
                self.acknowledge_midi_capture();
                self.acknowledge_automation_capture();
            }
        }
        let path = self.reconcile_received_event(
            event,
            ReceivePostState {
                event_state,
                revision,
                clip_cut_completed,
                sampler_edit_complete,
                sampler_load_complete,
                sampler_load_succeeded,
                import_receipt,
                recorded_audio_failed_path,
                bounce_completed,
                bounce_drop_cursor,
                successfully_opened_path,
                scene_duplicate_intent,
                time_duplicate_repeats,
                recovering_refused_resize,
                recovering_refused_time_copy,
                initialize_clip_selection,
                save_confirmation_required,
                bounced_created_tracks,
                clip_drop,
                midi_edit_audition,
                retired_trim,
                group_copy_intent,
                midi_step_complete,
                created_note_selection,
                duplicate_completion,
                track_clipboard_completion,
            },
        );
        if edit_terminal {
            self.finish_loop_step(edit_succeeded);
        }
        // Finish the refusal before admitting a second, independently guarded job.
        if let Some(before) = consolidate {
            self.retry_group_as_consolidation(before);
        }
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_status_only_reports_change_when_text_differs() {
        let mut status = String::from("ready");
        assert!(!replace_status(&mut status, "ready"));
        assert!(replace_status(&mut status, "saved"));
        assert_eq!(status, "saved");
    }
}
