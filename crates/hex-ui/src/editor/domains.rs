//! Explicit domain state owners extracted from [`super::EditorView`].
//!
//! Each struct groups cohesive UI state for one editor domain so [`super::EditorView`]
//! coordinates domain owners rather than carrying hundreds of unrelated flat fields.
//! Browser state lives directly on [`super::browser::BrowserState`] and device-panel
//! state lives directly on [`super::device_panel::DevicePanelState`].

use super::{
    PendingSceneDuplicate, arrangement_audio_panel, arrangement_focus, arrangement_locators,
    arrangement_sections, arranger_navigation, audio_event_editor, audio_recording,
    automation_take_recovery, automation_view, capture_automation, capture_midi, changelog,
    clip_detail_resize, clip_loop, clip_name, clip_selection, clip_view, computer_keyboard,
    console_returns, context_menu, controller_input, cpu_meter, cpu_profiler, detail_context,
    dialogs, focal_points, gain_lane, gain_recording, group_selection, issue_report,
    leftover_recovery, midi_audition, midi_created_selection, midi_creation, midi_drag,
    midi_group_drag, midi_loop_notes, midi_origin_view, midi_pan, midi_pending_drag,
    midi_pitch_viewport::PitchViewport, midi_pitch_zoom, midi_recording, midi_ruler, midi_scene,
    midi_selection, midi_step, midi_stroke, midi_velocity_randomize, midi_velocity_ui,
    missing_media, musical_audio_controls, musical_time, native_automation_recording,
    pending_clip_move, play_intent, playback_settings, playback_subviews, poll_cadence,
    project_directory, project_rate_settings, recent_devices, recent_projects, record_mode,
    refresh, save, section_launch, selection, session_route_view, theme_settings, track_defaults,
    track_gain, track_hierarchy_indent, track_io, track_layout, track_meters, track_name,
    track_performance, track_reorder, track_tags, trim, truncated_import, tuning, update_flow,
    waveform_geometry, waveform_zoom, zoom_fit,
};
use gpui::{FocusHandle, Subscription};
use hex_project::{ClipId, SceneId, TrackId};
use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};

/// Piano roll and MIDI clip editing state owned by [`super::EditorView`].
pub(in crate::editor) struct MidiEditorState {
    pub(in crate::editor) selection: midi_selection::MidiSelection,
    pub(in crate::editor) note_gesture: Option<midi_drag::NoteGesture>,
    pub(in crate::editor) group_gesture: Option<midi_group_drag::GroupGesture>,
    pub(in crate::editor) pending_drag: midi_pending_drag::PendingQueue,
    pub(in crate::editor) origin_history: midi_origin_view::State,
    pub(in crate::editor) creation: Option<midi_creation::Creation>,
    pub(in crate::editor) stroke: Option<midi_stroke::MidiStroke>,
    pub(in crate::editor) draw_mode: bool,
    pub(in crate::editor) draw_pitch_locked: bool,
    /// Source-relative insertion beat; reset with the existing `piano_view_clip` owner.
    /// Pure view state: never transport position or a canonical project edit.
    pub(in crate::editor) marker: Option<u64>,
    pub(in crate::editor) step: midi_step::StepEntry,
    pub(in crate::editor) velocity: midi_velocity_ui::State,
    pub(in crate::editor) velocity_randomize: midi_velocity_randomize::State,
    pub(in crate::editor) pan: midi_pan::State,
    pub(in crate::editor) ruler: midi_ruler::State,
    pub(in crate::editor) time_selection: midi_ruler::TimeSelection,
    pub(in crate::editor) audition: midi_audition::MidiAudition,
    pub(in crate::editor) pending_created_note_selection: Option<midi_created_selection::Pending>,
    pub(in crate::editor) marquee: Option<midi_selection::Marquee>,
    pub(in crate::editor) selection_extent: super::selection_edges::Cache,
    pub(in crate::editor) references: super::midi_references::References,
    pub(in crate::editor) scene_cache: midi_scene::MidiSceneCache,
    pub(in crate::editor) hit_cycle: Option<midi_scene::HitCycle>,
    /// Only suppresses redundant pointer invalidations; paint resolves current geometry.
    pub(in crate::editor) hover: Option<midi_scene::NoteHover>,
    pub(in crate::editor) piano_view_clip: Option<(u64, ClipId)>,
    pub(in crate::editor) piano_zoom_wheel_accum: f32,
    pub(in crate::editor) piano_pitch_scroll_accum: f32,
    pub(in crate::editor) piano_beat_start: i128,
    pub(in crate::editor) piano_beat_span: hex_project::BeatTime,
    pub(in crate::editor) pattern: super::midi_canvas::pattern::State,
    pub(in crate::editor) drum_keys: Option<super::midi_canvas::DrumKeys>,
    pub(in crate::editor) piano_pitch: PitchViewport,
    pub(in crate::editor) piano_pitch_zoom: Option<midi_pitch_zoom::Zoom>,
    pub(in crate::editor) piano_pitch_grid_height: f32,
    pub(in crate::editor) piano_pitch_note_fit: bool,
    pub(in crate::editor) groove: super::midi::groove::Clipboard,
    pub(in crate::editor) snap_grid: midi_drag::MidiGrid,
    pub(in crate::editor) focus: FocusHandle,
    pub(in crate::editor) _focus_lifecycle: [Subscription; 3],
    pub(in crate::editor) visible_notes: RefCell<midi_loop_notes::VisibleNotesCache>,
    pub(in crate::editor) tile_images: Rc<RefCell<midi_loop_notes::TileImages>>,
    pub(in crate::editor) recorder: midi_recording::Recorder,
    pub(in crate::editor) active_trim_drag: Option<trim::MidiTrimDrag>,
}

impl MidiEditorState {
    pub(in crate::editor) fn new(focus: FocusHandle, focus_lifecycle: [Subscription; 3]) -> Self {
        Self {
            selection: midi_selection::MidiSelection::default(),
            note_gesture: None,
            group_gesture: None,
            pending_drag: midi_pending_drag::PendingQueue::default(),
            origin_history: midi_origin_view::State::default(),
            creation: None,
            stroke: None,
            draw_mode: false,
            draw_pitch_locked: true,
            marker: None,
            step: midi_step::StepEntry::default(),
            velocity: midi_velocity_ui::State::default(),
            velocity_randomize: midi_velocity_randomize::State::default(),
            pan: midi_pan::State::default(),
            ruler: midi_ruler::State::default(),
            time_selection: midi_ruler::TimeSelection::default(),
            audition: midi_audition::MidiAudition::default(),
            pending_created_note_selection: None,
            marquee: None,
            selection_extent: Default::default(),
            references: Default::default(),
            scene_cache: midi_scene::MidiSceneCache::default(),
            hit_cycle: None,
            hover: None,
            piano_view_clip: None,
            piano_zoom_wheel_accum: 0.0,
            piano_pitch_scroll_accum: 0.0,
            piano_beat_start: 0,
            piano_beat_span: hex_project::BeatTime::from_quarters(4)
                .unwrap_or(hex_project::BeatTime::ONE),
            pattern: Default::default(),
            drum_keys: None,
            piano_pitch: PitchViewport::DEFAULT,
            piano_pitch_zoom: None,
            piano_pitch_grid_height: 0.0,
            piano_pitch_note_fit: false,
            groove: Default::default(),
            snap_grid: midi_drag::MidiGrid::default(),
            focus,
            _focus_lifecycle: focus_lifecycle,
            visible_notes: RefCell::default(),
            tile_images: Rc::default(),
            recorder: midi_recording::Recorder::default(),
            active_trim_drag: None,
        }
    }
}

/// Audio clip detail and clip-local event editing state owned by [`super::EditorView`].
pub(in crate::editor) struct AudioEventEditorState {
    pub(in crate::editor) event: audio_event_editor::State,
    pub(in crate::editor) random_gain_millidb: i32,
    pub(in crate::editor) focus: FocusHandle,
    pub(in crate::editor) _blur: Subscription,
    pub(in crate::editor) clip_controls: arrangement_audio_panel::controls::Controls,
    pub(in crate::editor) sample_bpm_control: Option<musical_audio_controls::sample_bpm::Binding>,
    pub(in crate::editor) warp_sliders: musical_audio_controls::sliders::Sliders,
    pub(in crate::editor) clip_loop: clip_loop::State,
    pub(in crate::editor) clip_view_open: bool,
    pub(in crate::editor) automation: Option<super::clip_automation::Lane>,
    pub(in crate::editor) detail_body_height: f32,
    pub(in crate::editor) detail_resize: clip_detail_resize::State,
    pub(in crate::editor) detail_viewport_scroll: gpui::ScrollHandle,
    pub(in crate::editor) waveform_geometry_cache: Rc<waveform_geometry::WaveformViewCache>,
    pub(in crate::editor) detail_context: Option<detail_context::DetailContext>,
}

impl AudioEventEditorState {
    pub(in crate::editor) fn new(
        focus: FocusHandle,
        blur: Subscription,
        waveform_geometry_cache: Rc<waveform_geometry::WaveformViewCache>,
    ) -> Self {
        Self {
            event: audio_event_editor::State::default(),
            random_gain_millidb: 3_000,
            focus,
            _blur: blur,
            clip_controls: Default::default(),
            sample_bpm_control: None,
            warp_sliders: Default::default(),
            clip_loop: clip_loop::State::default(),
            clip_view_open: true,
            automation: None,
            detail_body_height: clip_view::CLIP_DETAIL_BODY_HEIGHT,
            detail_resize: clip_detail_resize::State::default(),
            detail_viewport_scroll: gpui::ScrollHandle::new(),
            waveform_geometry_cache,
            detail_context: None,
        }
    }
}

/// Session grid, scene/cell selection, console returns, and routing panel state.
pub(in crate::editor) struct SessionGridState {
    pub(in crate::editor) heartbeat: super::session_grid::Heartbeat,
    pub(in crate::editor) cells: super::session_grid::CellLookup,
    pub(super) active_clip_drag: Option<super::console_clip_drag::ConsoleClipDrag>,
    pub(super) clip_drag_preview: Option<super::drag::DropPreview>,
    pub(super) pending_clip_drop: Option<super::console_clip_drag::PendingConsoleClipDrop>,
    pub(in crate::editor) selected_scene: Option<SceneId>,
    pub(in crate::editor) selected_cell: Option<(TrackId, SceneId)>,
    pub(in crate::editor) copy_source: Option<ClipId>,
    pub(in crate::editor) track_start: usize,
    pub(in crate::editor) visible_columns: usize,
    pub(in crate::editor) rendered_columns: usize,
    pub(in crate::editor) scroll_sub_px: f32,
    pub(in crate::editor) quantization: hex_engine::LaunchQuantization,
    pub(in crate::editor) scene_scroll: gpui::UniformListScrollHandle,
    pub(in crate::editor) routes: session_route_view::RouteView,
    pub(in crate::editor) pending_scene_duplicate: Option<PendingSceneDuplicate>,
    pub(in crate::editor) pending_session_ticket: Option<(u64, u64)>,
    pub(in crate::editor) observed_capability: Option<u32>,
    pub(in crate::editor) capability_message: Option<String>,
    pub(in crate::editor) console_returns: console_returns::State,
    pub(in crate::editor) focused_return: Option<hex_project::ReturnId>,
    pub(in crate::editor) send_menu_track: Option<TrackId>,
    pub(in crate::editor) mixer_resize: super::console_mixer_resize::State,
}

impl Default for SessionGridState {
    fn default() -> Self {
        Self {
            heartbeat: Default::default(),
            cells: Default::default(),
            active_clip_drag: None,
            clip_drag_preview: None,
            pending_clip_drop: None,
            selected_scene: None,
            selected_cell: None,
            copy_source: None,
            track_start: 0,
            visible_columns: 1,
            rendered_columns: 1,
            scroll_sub_px: 0.0,
            quantization: hex_engine::LaunchQuantization::OneBar,
            scene_scroll: gpui::UniformListScrollHandle::new(),
            routes: session_route_view::RouteView::default(),
            pending_scene_duplicate: None,
            pending_session_ticket: None,
            observed_capability: None,
            capability_message: None,
            console_returns: console_returns::State::default(),
            focused_return: None,
            send_menu_track: None,
            mixer_resize: super::console_mixer_resize::State::default(),
        }
    }
}

/// Preferences, tuning, changelog, issue reporting, and missing-media dialog state.
pub(in crate::editor) struct SettingsState {
    pub(in crate::editor) recent_projects: recent_projects::RecentProjectsState,
    pub(in crate::editor) recent_devices: recent_devices::RecentDevicesState,
    pub(in crate::editor) project_directory: project_directory::State,
    pub(in crate::editor) changelog: changelog::State,
    pub(in crate::editor) issue_report: issue_report::State,
    pub(in crate::editor) missing_media: Option<missing_media::Panel>,
    pub(in crate::editor) theme: theme_settings::ThemeSettingsState,
    pub(in crate::editor) audio_device: super::audio_device_settings::State,
    pub(in crate::editor) project_rate: project_rate_settings::State,
    pub(in crate::editor) project_target_gain: super::project_target_gain_settings::State,
    pub(in crate::editor) audio_import: super::audio_import_settings::State,
    pub(in crate::editor) playback: playback_settings::State,
    pub(in crate::editor) track_defaults: track_defaults::State,
    pub(in crate::editor) waveform_threshold: super::waveform_threshold_settings::State,
    pub(in crate::editor) ui_scale: super::ui_scale_settings::State,
    pub(in crate::editor) window_bounds: super::window_lifecycle::WindowBoundsPersistence,
    pub(in crate::editor) silence_removal: super::silence_removal_settings::State,
    pub(in crate::editor) tuning: tuning::TuningState,
}

/// State of a held `shift-b` gesture for merge-into bounce.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::editor) enum MergeBounceHold {
    #[default]
    Idle,
    /// `shift-b` pressed outside a drag; releasing without dragging runs
    /// ordinary merged bounce, while starting a drag promotes to `ActiveInDrag`.
    ArmedBeforeDrag,
    /// `shift-b` is active during an in-progress clip or time-range drag;
    /// dropping onto an existing track runs `BounceTarget::MergeInto`.
    ActiveInDrag,
    /// A merge-into drop already consumed this `shift-b` hold; wait for key-up.
    Consumed,
}

/// Project open/save, export, bounce, batch import, close, and update workflow state.
#[derive(Default)]
pub(in crate::editor) struct PersistenceState {
    pub(in crate::editor) service_disconnected: bool,
    pub(in crate::editor) opening_project: bool,
    pub(in crate::editor) open_progress: Option<hex_session::service::ProjectOpenProgress>,
    pub(in crate::editor) project_open: dialogs::project_open::State,
    pub(in crate::editor) pending_open_path: Option<PathBuf>,
    pub(in crate::editor) pending_open_mode: Option<hex_session::DocumentAudioMode>,
    pub(in crate::editor) requested_audio_mode: Option<hex_session::DocumentAudioMode>,
    pub(in crate::editor) close_prompt_open: bool,
    pub(in crate::editor) automation_close_preflight: super::close::AutomationClosePreflight,
    pub(in crate::editor) export_pending: bool,
    pub(in crate::editor) bounce_control: Option<hex_session::service::ExportControl>,
    pub(in crate::editor) bounce_fraction: f32,
    pub(in crate::editor) bounce_progress_revision: u64,
    pub(in crate::editor) in_place_bounce: Option<super::bounce_visual::InPlaceBounceDisplay>,
    pub(in crate::editor) bounce_target: Option<super::bounce_visual::BounceTargetDisplay>,
    pub(in crate::editor) bounce_lock: Option<super::bounce_lock::BounceLock>,
    /// `b` is held during the active Arrangement clip drag; release bounces.
    pub(in crate::editor) drag_bounce_held: bool,
    pub(in crate::editor) merge_bounce_hold: MergeBounceHold,
    pub(in crate::editor) pending_bounce_drop: Option<super::bounce::PendingBounceDrop>,
    pub(in crate::editor) export_control: Option<hex_session::service::ExportControl>,
    pub(in crate::editor) export_progress: Option<hex_session::service::ExportProgress>,
    pub(in crate::editor) export_window: Option<gpui::AnyWindowHandle>,
    pub(in crate::editor) export_dialog_open: bool,
    pub(in crate::editor) saving_project: bool,
    pub(in crate::editor) default_template_exists: bool,
    pub(in crate::editor) update_flow: update_flow::State,
    pub(in crate::editor) save_dialog_open: bool,
    pub(in crate::editor) document_format_upgrade_required: bool,
    pub(in crate::editor) format_upgrade_prompt: Option<save::FormatUpgradeIntent>,
    pub(in crate::editor) committed_copy: save::CommittedCopy,
    pub(in crate::editor) audio_batch:
        Option<Arc<hex_session::import_batch_decode::AudioBatchControl>>,
    pub(in crate::editor) import_display: Option<super::external_audio_drop::ImportDisplay>,
    pub(in crate::editor) audio_batch_progress:
        Option<hex_session::import_batch_decode::AudioBatchProgress>,
}

/// Test-only editor command/drag observation probes.
#[cfg(test)]
#[derive(Default)]
pub(in crate::editor) struct EditorTestProbes {
    #[cfg(all(target_os = "macos", feature = "ui-test-support"))]
    pub(in crate::editor) window_move_requests: usize,
    pub(in crate::editor) drag_move_event_count: usize,
    pub(in crate::editor) last_enqueued_edit: Option<hex_project::Command>,
    pub(in crate::editor) last_enqueued_clip_conversion: Option<(u64, u64, ClipId, bool)>,
    pub(in crate::editor) last_enqueued_native_device_add: Option<(
        TrackId,
        hex_engine::NativeDeviceClass,
        hex_lattice_contract::DeviceTypeId,
    )>,
    pub(in crate::editor) last_enqueued_native_device_replace: Option<(
        hex_project::DeviceId,
        hex_engine::NativeDeviceClass,
        hex_lattice_contract::DeviceTypeId,
    )>,
    pub(in crate::editor) last_enqueued_arrangement_device_drop:
        Option<hex_session::service::ArrangementDeviceDestination>,
    pub(in crate::editor) last_enqueued_device_track_gain: Option<Option<f32>>,
    pub(in crate::editor) last_enqueued_native_device_drop: Option<super::EnqueuedNativeDeviceDrop>,
    pub(in crate::editor) last_time_request: Option<(&'static str, Option<(TrackId, u64)>)>,
    pub(in crate::editor) last_paste_in_place_audition:
        Option<Option<hex_engine::playback::BrowserAuditionTiming>>,
    pub(in crate::editor) last_transport_command: Option<hex_engine::playback::PlaybackCommand>,
    pub(in crate::editor) last_trim_release_snap: Option<bool>,
    pub(in crate::editor) last_enqueued_import_to_track: Option<(PathBuf, TrackId, u64, bool)>,
    pub(in crate::editor) last_enqueued_import_to_new_track:
        Option<(PathBuf, Option<TrackId>, u64)>,
}

/// Audio publication, recovery, deferred transport and seek tracking state owned by [`super::EditorView`].
pub(in crate::editor) struct AudioPublicationState {
    pub(in crate::editor) audio_events: std::sync::mpsc::Receiver<crate::EditorAudioEvent>,
    pub(in crate::editor) play_intent: play_intent::Tracker,
    pub(in crate::editor) playback_subviews: playback_subviews::PlaybackSubviews,
    pub(in crate::editor) retired_action_outcomes: Option<hex_audio::prepared::ActionOutcomeReader>,
    pub(in crate::editor) retired_action_message: Option<String>,
    pub(in crate::editor) source_reservation: Option<hex_session::SourcePlanReservation>,
    pub(in crate::editor) restart_request_id: u64,
    pub(in crate::editor) pending_restart_request: Option<(u64, u64)>,
    pub(in crate::editor) pending_recovery_generation: Option<u64>,
    /// Output whose default route changed and still awaits its recovery.
    pub(in crate::editor) route_follow: Option<u64>,
    pub(in crate::editor) pending_audio_result: Option<super::PendingEditorAudioResult>,
    pub(in crate::editor) pending_publication_observation:
        Option<super::PendingEditorPublicationObservation>,
    pub(in crate::editor) document_audio_mode: hex_session::DocumentAudioMode,
    pub(in crate::editor) recovery: super::RecoveryState,
    pub(in crate::editor) stopped_playback_restore:
        Option<super::audio_admission::StoppedPlaybackRestore>,
    /// A suspended graph needs a VST3 reset unless the user deliberately
    /// left its effects ringing. An explicit hard Stop restores independently.
    pub(in crate::editor) vst3_dsp_dirty: bool,
    /// Guards proactive pause-time VST3 buffer reset to a single attempt per
    /// playback run so a failed restore never spin-loops on every tick.
    pub(in crate::editor) vst3_pause_reset_attempted: bool,
    pub(in crate::editor) latency_rebuild: Option<super::audio_admission::LatencyRebuild>,
    /// Tracks `(project_generation, output_identity)` once `LATENCY_EDIT_WAITING`
    /// has been displayed for the active playback run so subsequent track clicks,
    /// ordinary edits, or repeated native latency notices do not re-emit it.
    pub(in crate::editor) latency_waiting_notified: Option<(u64, u64)>,
    pub(in crate::editor) paused_republish: Option<super::audio_admission::PausedRepublish>,
    pub(in crate::editor) deferred_record_pause: Option<super::transport_selection::RecordPause>,
    // Play requested while the stopped restore renews effects (for example
    // vst3); it starts once that restore settles (Pulse #3784).
    pub(in crate::editor) deferred_play:
        Option<(hex_engine::playback::PlaybackAction, Option<u64>, u64)>,
    // Play requested during a brief sub-frame window where an in-flight edit
    // or audio publication is completing; dispatches once the applied source
    // is ready (Pulse #8948).
    pub(in crate::editor) deferred_toggle_play: Option<super::DeferredTogglePlay>,
    // Seek requested while an already-applied Resident audio revision is
    // waiting for its worker_submitted preroll metadata (Pulse #8948).
    pub(in crate::editor) deferred_metadata_seek: Option<(u64, u64)>,
    pub(in crate::editor) offline_cursor: u64,
    pub(in crate::editor) pending_playback: Option<super::PendingPlayback>,
    pub(in crate::editor) pending_resident_publication: Option<super::PendingResidentPublication>,
    pub(in crate::editor) pending_audio_commands:
        std::collections::VecDeque<super::PendingPlaybackAction>,
    pub(in crate::editor) pending_seek_ticket: Option<u64>,
    pub(in crate::editor) pending_play_start_retry: Option<super::PendingPlayStartRetry>,
    pub(in crate::editor) next_play_start_retries: Option<u8>,
    pub(in crate::editor) pending_metronome_ticket: Option<u64>,
    pub(in crate::editor) desired_metronome: Option<bool>,
    pub(in crate::editor) playback_candidates: std::collections::VecDeque<super::PlaybackCandidate>,
    pub(in crate::editor) audible_playback: Option<super::PlaybackCandidate>,
    pub(in crate::editor) resident_tuning_preview: Option<hex_session::service::TuningPreview>,
    pub(in crate::editor) audio_admission: super::AudioAdmissionStatus,
    pub(in crate::editor) prepared_seek: Option<super::arrangement_seek::PendingSeek>,
    pub(in crate::editor) seek_request_serial: u64,
    pub(in crate::editor) latched_seek_intent: Option<super::arrangement_seek::SeekIntent>,
    pub(in crate::editor) retired_seek_result:
        Option<hex_session::arrangement_seek::ArrangementSeekResult>,
    pub(in crate::editor) applied_project_revision: Option<u64>,
    pub(in crate::editor) observed_rejected_action: u64,
    pub(in crate::editor) observed_rejected_revision: u64,
}

impl AudioPublicationState {
    pub(in crate::editor) fn new(
        editor: gpui::WeakEntity<super::EditorView>,
        cx: &mut gpui::Context<super::EditorView>,
    ) -> Self {
        Self {
            audio_events: std::sync::mpsc::channel().1,
            play_intent: play_intent::Tracker::default(),
            playback_subviews: playback_subviews::PlaybackSubviews::new(editor, cx),
            retired_action_outcomes: None,
            retired_action_message: None,
            source_reservation: None,
            restart_request_id: 0,
            pending_restart_request: None,
            pending_recovery_generation: None,
            route_follow: None,
            pending_audio_result: None,
            pending_publication_observation: None,
            document_audio_mode: hex_session::DocumentAudioMode::Resident,
            recovery: super::RecoveryState::default(),
            stopped_playback_restore: None,
            vst3_dsp_dirty: false,
            vst3_pause_reset_attempted: false,
            latency_rebuild: None,
            latency_waiting_notified: None,
            paused_republish: None,
            deferred_record_pause: None,
            deferred_play: None,
            deferred_toggle_play: None,
            deferred_metadata_seek: None,
            offline_cursor: 0,
            pending_playback: None,
            pending_resident_publication: None,
            pending_audio_commands: std::collections::VecDeque::new(),
            pending_seek_ticket: None,
            pending_play_start_retry: None,
            next_play_start_retries: None,
            pending_metronome_ticket: None,
            desired_metronome: None,
            playback_candidates: std::collections::VecDeque::new(),
            audible_playback: None,
            resident_tuning_preview: None,
            audio_admission: super::AudioAdmissionStatus::default(),
            prepared_seek: None,
            seek_request_serial: 0,
            latched_seek_intent: None,
            retired_seek_result: None,
            applied_project_revision: None,
            observed_rejected_action: 0,
            observed_rejected_revision: 0,
        }
    }

    pub(in crate::editor) fn record_play_start_retry(
        &mut self,
        ticket: u64,
        generation: u64,
        frame: u64,
        fade: hex_engine::PlaybackStartFade,
    ) {
        let retries_remaining = self
            .next_play_start_retries
            .take()
            .unwrap_or(super::MAX_PLAY_START_BUSY_RETRIES);
        self.pending_play_start_retry = Some(super::PendingPlayStartRetry {
            ticket,
            generation,
            frame,
            retries_remaining,
            fade,
        });
    }
}

/// Timeline paint, lane-bounds, arrangement-map and waveform geometry caches owned by [`super::EditorView`].
pub(in crate::editor) struct TimelineCacheState {
    pub(in crate::editor) selection_extent: super::selection_edges::Cache,
    pub(in crate::editor) clip_content_cache: super::clip_content_cache::TrackCache,
    pub(in crate::editor) track_header_cache: super::track_header_cache::TrackHeaderCache,
    pub(in crate::editor) waveform_overrange_epoch: u64,
    pub(in crate::editor) waveform_detail_epoch: u64,
    pub(in crate::editor) drag_lanes: std::collections::HashMap<TrackId, super::drag::LaneBounds>,
    pub(in crate::editor) track_drop_lanes:
        std::collections::HashMap<TrackId, super::drag::LaneBounds>,
    pub(in crate::editor) drag_lane_epochs: std::collections::HashMap<TrackId, u64>,
    pub(in crate::editor) arrangement_bounds: Option<super::drag::LaneBounds>,
    pub(in crate::editor) arrangement_bounds_epoch: u64,
    pub(in crate::editor) main_track_lane_bounds: Option<super::drag::LaneBounds>,
    pub(in crate::editor) main_track_lane_epoch: u64,
    pub(in crate::editor) locator_strip_bounds: Option<super::drag::LaneBounds>,
    pub(in crate::editor) locator_strip_epoch: u64,
    pub(in crate::editor) drag_layout_generation: u64,
    pub(in crate::editor) arrangement_map_cache:
        RefCell<Option<Rc<super::arrangement_map::MapCache>>>,
    pub(in crate::editor) focused_arrangement_map_cache:
        RefCell<Option<Rc<super::arrangement_map::MapCache>>>,
    pub(in crate::editor) section_map_cache:
        RefCell<Option<Rc<super::arrangement_map::SectionMapCache>>>,
    pub(in crate::editor) arrangement_clip_index:
        RefCell<super::arrangement_clip_index::ArrangementClipIndex>,
    pub(in crate::editor) clip_title_cache: Rc<RefCell<super::clip_title_cache::ClipTitleCache>>,
    pub(in crate::editor) group_overview_cache: RefCell<super::group_overview::Cache>,
    pub(in crate::editor) group_mute_index:
        Option<(u64, u64, super::group_output_mute::GroupMuteAncestorIndex)>,
    pub(in crate::editor) overview_waveform_cache: Rc<RefCell<super::overview_waveform::Cache>>,
    pub(in crate::editor) waveform_geometry_cache: Rc<waveform_geometry::WaveformViewCache>,
    pub(in crate::editor) waveform_detail_cache:
        RefCell<super::waveform_detail_cache::WaveformDetailCache>,
}

impl TimelineCacheState {
    pub(in crate::editor) fn new(
        waveform_geometry_cache: Rc<waveform_geometry::WaveformViewCache>,
    ) -> Self {
        Self {
            selection_extent: Default::default(),
            clip_content_cache: super::clip_content_cache::TrackCache::default(),
            track_header_cache: super::track_header_cache::TrackHeaderCache::default(),
            waveform_overrange_epoch: 0,
            waveform_detail_epoch: 0,
            drag_lanes: std::collections::HashMap::new(),
            track_drop_lanes: std::collections::HashMap::new(),
            drag_lane_epochs: std::collections::HashMap::new(),
            arrangement_bounds: None,
            arrangement_bounds_epoch: 0,
            main_track_lane_bounds: None,
            main_track_lane_epoch: 0,
            locator_strip_bounds: None,
            locator_strip_epoch: 0,
            drag_layout_generation: 0,
            arrangement_map_cache: RefCell::new(None),
            focused_arrangement_map_cache: RefCell::new(None),
            section_map_cache: RefCell::new(None),
            arrangement_clip_index: RefCell::new(Default::default()),
            clip_title_cache: Rc::new(RefCell::new(Default::default())),
            group_overview_cache: RefCell::default(),
            group_mute_index: None,
            overview_waveform_cache: Rc::new(RefCell::new(
                super::overview_waveform::Cache::default(),
            )),
            waveform_geometry_cache,
            waveform_detail_cache: RefCell::default(),
        }
    }
}

/// Arrangement pointer gestures, loop rail, fades, clip drags, edit cursor and time selection state.
pub(in crate::editor) struct ArrangementInteractionState {
    pub(in crate::editor) loop_rail_gesture: Option<super::loop_rail::LoopRailGesture>,
    pub(in crate::editor) loop_rail_bounds: Option<gpui::Bounds<gpui::Pixels>>,
    pub(in crate::editor) pending_loop: Option<super::loop_rail::PendingLoop>,
    pub(in crate::editor) section_launch_after_loop:
        Option<super::section_launch::SectionLaunchAfterLoop>,
    pub(in crate::editor) loop_rail_cursor: gpui::CursorStyle,
    pub(in crate::editor) loop_rail_hovered: bool,
    pub(in crate::editor) arrangement_pan: Option<super::ArrangementPan>,
    pub(in crate::editor) scrub: super::scrub::ScrubState,
    pub(in crate::editor) momentary_zoom: Option<super::viewport::Viewport>,
    pub(in crate::editor) zoom_wheel_accum: f32,
    pub(in crate::editor) hovered_arrangement_clip:
        Option<super::track_lane_canvas::HoveredArrangementClip>,
    pub(super) external_audio_hover: Option<super::external_audio_drop::AudioHover>,
    pub(in crate::editor) active_clip_drag: Option<super::drag::ClipDrag>,
    pub(in crate::editor) clip_move_audition: Option<super::drag::MoveAudition>,
    pub(in crate::editor) clip_move_gesture: u64,
    pub(in crate::editor) active_trim_drag: Option<trim::TrimDrag>,
    pub(in crate::editor) pending_trim: Option<trim::PendingTrim>,
    pub(in crate::editor) fade_key_held: bool,
    /// Option held: either clip header edge offers repeat-extend.
    pub(in crate::editor) option_held: bool,
    pub(in crate::editor) gain_brush: super::gain_brush::State,
    pub(in crate::editor) time_selection_key_held: bool,
    pub(in crate::editor) mute_brush_key_held: bool,
    pub(in crate::editor) momentary_tool_blur: Option<Subscription>,
    pub(in crate::editor) active_fade_drag: Option<super::fade_handles::FadeDrag>,
    pub(in crate::editor) pending_fade: Option<super::fade_handles::PendingFade>,
    pub(in crate::editor) clip_gain: super::clip_gain::State,
    pub(in crate::editor) pending_clip_activation: Option<super::activation::PendingClipActivation>,
    pub(in crate::editor) hovered_fade_clip: Option<(u64, ClipId)>,
    pub(in crate::editor) hovered_fade_handle: Option<super::fade_handles::Hover>,
    pub(in crate::editor) pointer_down: Option<super::drag::PointerDown>,
    pub(in crate::editor) edit_cursor: Option<super::edit_cursor::EditCursor>,
    pub(in crate::editor) timeline_cursor_hover: Option<super::edit_cursor::TimelineCursorHover>,
    /// Transient Arrangement play-start lock; never seeks the active transport.
    pub(in crate::editor) locked_play_start: Option<super::edit_cursor::EditCursor>,
    pub(in crate::editor) locked_play_start_drag: Option<super::edit_cursor::LockedPlayStartDrag>,
    pub(in crate::editor) bottom_play_start_marker_bounds:
        std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>,
    pub(in crate::editor) selected_clip_play_start:
        std::cell::Cell<Option<super::selection_play_start::SelectedClipPlayStart>>,
    pub(in crate::editor) play_start_at_beginning: bool,
    pub(in crate::editor) escape_stop_armed: bool,
    /// The selected clip a point cursor was deliberately placed inside; that
    /// cursor then outranks the clip's play start (see `selected_arrangement_play_start`).
    pub(in crate::editor) edit_cursor_in_selected_clip: Option<ClipId>,
    /// An acknowledged drop places a point independently of the clip or Main
    /// selection. A new selection intent ends that precedence.
    pub(in crate::editor) clip_drop_cursor_epoch: Option<u64>,
    /// The selected clip whose in-clip cursor a loop enable retired; the loop
    /// start then keeps outranking that clip's play start until a new click.
    pub(in crate::editor) loop_start_over_clip: Option<ClipId>,
    /// Successful selection-loop start, fenced by the user's selection intent.
    pub(in crate::editor) selection_loop_start: Option<(u64, hex_project::LoopRegion)>,
    pub(in crate::editor) clip_paint_gesture: Option<super::clip_paint::ClipPaintGesture>,
    pub(in crate::editor) time_selection: Option<super::time_selection::TimeSelection>,
    pub(in crate::editor) time_selection_project_scope: bool,
    pub(in crate::editor) selection_intent_epoch: Option<u64>,
    pub(in crate::editor) time_selection_gesture:
        Option<super::time_selection::TimeSelectionGesture>,
    pub(in crate::editor) time_range_move_gesture:
        Option<super::time_selection::TimeRangeMoveGesture>,
    pub(in crate::editor) pending_time_range_move:
        Option<super::time_selection::PendingTimeRangeMove>,
    pub(in crate::editor) ahead_time_range_move:
        Option<super::time_selection::PendingTimeRangeMove>,
    pub(in crate::editor) suppress_cursor_click: bool,
    pub(in crate::editor) duplicate_intent: super::DuplicateIntent,
    pub(in crate::editor) pending_clip_move: Option<pending_clip_move::Pending>,
    /// The latest held move intent; only an exact callback revision can make it audible.
    pub(in crate::editor) expected_clip_preview:
        Option<hex_session::service::ClipMovePreviewIdentity>,
    pub(in crate::editor) applied_clip_preview:
        Option<(u64, hex_session::service::ClipMovePreviewIdentity)>,
    pub(in crate::editor) clip_selection: clip_selection::ClipSelection,
    pub(in crate::editor) clip_name_edit: Option<clip_name::NameEdit>,
    pub(in crate::editor) focal_delete: focal_points::FocalDeleteState,
    pub(in crate::editor) context_menu:
        Option<crate::context_menu::PopupMenu<context_menu::EditorContextAction>>,
    pub(in crate::editor) _scrub_focus_lifecycle: Subscription,
}

impl ArrangementInteractionState {
    pub(in crate::editor) fn new(scrub_focus_lifecycle: Subscription) -> Self {
        Self {
            loop_rail_gesture: None,
            loop_rail_bounds: None,
            pending_loop: None,
            section_launch_after_loop: None,
            loop_rail_cursor: gpui::CursorStyle::Crosshair,
            loop_rail_hovered: false,
            arrangement_pan: None,
            scrub: super::scrub::ScrubState::default(),
            momentary_zoom: None,
            zoom_wheel_accum: 0.0,
            hovered_arrangement_clip: None,
            external_audio_hover: None,
            active_clip_drag: None,
            clip_move_audition: None,
            clip_move_gesture: 0,
            active_trim_drag: None,
            pending_trim: None,
            fade_key_held: false,
            option_held: false,
            gain_brush: Default::default(),
            time_selection_key_held: false,
            mute_brush_key_held: false,
            momentary_tool_blur: None,
            active_fade_drag: None,
            pending_fade: None,
            clip_gain: super::clip_gain::State::default(),
            pending_clip_activation: None,
            hovered_fade_clip: None,
            hovered_fade_handle: None,
            pointer_down: None,
            edit_cursor: None,
            timeline_cursor_hover: None,
            locked_play_start: None,
            locked_play_start_drag: None,
            bottom_play_start_marker_bounds: Default::default(),
            selected_clip_play_start: Default::default(),
            play_start_at_beginning: false,
            escape_stop_armed: false,
            edit_cursor_in_selected_clip: None,
            clip_drop_cursor_epoch: None,
            loop_start_over_clip: None,
            selection_loop_start: None,
            clip_paint_gesture: None,
            time_selection: None,
            time_selection_project_scope: false,
            selection_intent_epoch: Some(0),
            time_selection_gesture: None,
            time_range_move_gesture: None,
            pending_time_range_move: None,
            ahead_time_range_move: None,
            suppress_cursor_click: false,
            duplicate_intent: super::DuplicateIntent::default(),
            pending_clip_move: None,
            expected_clip_preview: None,
            applied_clip_preview: None,
            clip_selection: clip_selection::ClipSelection::default(),
            clip_name_edit: None,
            focal_delete: focal_points::FocalDeleteState::default(),
            context_menu: None,
            _scrub_focus_lifecycle: scrub_focus_lifecycle,
        }
    }
}

/// Diagnostics, recovery, telemetry, and performance metering state owned by [`super::EditorView`].
pub(in crate::editor) struct EditorDiagnosticsState {
    pub(in crate::editor) poll_cadence: poll_cadence::PollCadence,
    pub(in crate::editor) redraw_gate: super::RedrawGate,
    pub(in crate::editor) cpu_profiler: cpu_profiler::State,
    pub(in crate::editor) track_switch_observation:
        Option<hex_session::service::TrackSwitchViewObservation>,
    pub(in crate::editor) transport_trace: Option<crate::diagnostics::TransportTrace>,
    pub(in crate::editor) leftover_recovery: leftover_recovery::State,
    pub(in crate::editor) truncated_import: truncated_import::State,
    pub(in crate::editor) stream_source_warning: bool,
    pub(in crate::editor) recovery_failure: Option<Arc<hex_session::service::RecoveryFailure>>,
    pub(in crate::editor) recovery_prompt_open: bool,
    pub(in crate::editor) output_meter_frame: Option<refresh::AudioFrame>,
    pub(in crate::editor) show_track_latency: bool,
    pub(in crate::editor) track_performance: track_performance::State,
    pub(in crate::editor) cpu_meter: cpu_meter::CpuMeter,
}

impl EditorDiagnosticsState {
    pub(in crate::editor) fn new(
        poll_cadence: poll_cadence::PollCadence,
        cx: &mut gpui::Context<super::EditorView>,
    ) -> Self {
        Self {
            poll_cadence,
            redraw_gate: super::RedrawGate::default(),
            cpu_profiler: cpu_profiler::State::new(cx),
            track_switch_observation: None,
            transport_trace: crate::diagnostics::TransportTrace::from_app(cx),
            leftover_recovery: leftover_recovery::State::default(),
            truncated_import: truncated_import::State::default(),
            stream_source_warning: false,
            recovery_failure: None,
            recovery_prompt_open: false,
            output_meter_frame: None,
            show_track_latency: false,
            track_performance: track_performance::State::default(),
            cpu_meter: cpu_meter::CpuMeter::default(),
        }
    }
}

/// Arrangement navigation, zoom, section-launch, locators, grid, hierarchy, and track-tag state owned by [`super::EditorView`].
pub(in crate::editor) struct TimelineNavigationState {
    pub(in crate::editor) sections: arrangement_sections::Sections,
    pub(in crate::editor) locators: arrangement_locators::Locators,
    pub(in crate::editor) snap_grid: musical_time::SnapGrid,
    pub(in crate::editor) arrangement_focus: arrangement_focus::State,
    pub(in crate::editor) arranger_navigation: arranger_navigation::Extent,
    pub(in crate::editor) waveform_zoom: waveform_zoom::State,
    pub(in crate::editor) zoom_fit: zoom_fit::State,
    pub(in crate::editor) track_hierarchy_indent: track_hierarchy_indent::HierarchyIndent,
    pub(in crate::editor) section_autoplay: bool,
    pub(in crate::editor) section_loop_key: section_launch::SectionLoopKey,
    pub(in crate::editor) section_marker_only_modifier: bool,
    pub(in crate::editor) group_selection_history: group_selection::SelectionHistory,
    pub(in crate::editor) track_tags: track_tags::State,
}

impl TimelineNavigationState {
    pub(in crate::editor) fn new(cx: &mut gpui::Context<super::EditorView>) -> Self {
        Self {
            sections: arrangement_sections::Sections::default(),
            locators: arrangement_locators::Locators::new(cx),
            snap_grid: musical_time::SnapGrid::default(),
            arrangement_focus: arrangement_focus::State::default(),
            arranger_navigation: arranger_navigation::Extent::default(),
            waveform_zoom: waveform_zoom::State::default(),
            zoom_fit: zoom_fit::State::default(),
            track_hierarchy_indent: track_hierarchy_indent::HierarchyIndent::default(),
            section_autoplay: false,
            section_loop_key: section_launch::SectionLoopKey::default(),
            section_marker_only_modifier: false,
            group_selection_history: group_selection::SelectionHistory::default(),
            track_tags: track_tags::State::default(),
        }
    }
}

/// Track list selection, naming, gain/meters, layout/scroll, reorder, I/O, and automation lane state.
pub(in crate::editor) struct TrackWorkspaceState {
    pub(in crate::editor) selection: selection::TrackSelection,
    pub(in crate::editor) name: track_name::TrackNameState,
    pub(in crate::editor) gain_controls: track_gain::Controls,
    pub(in crate::editor) meters: track_meters::State,
    pub(in crate::editor) scroll: track_layout::TrackScroll,
    pub(in crate::editor) layout: track_layout::TrackLayout,
    pub(in crate::editor) reorder: track_reorder::TrackReorder,
    pub(in crate::editor) io: track_io::TrackIoUiState,
    pub(in crate::editor) gain_lane: gain_lane::GainLane,
    pub(in crate::editor) automation_view: automation_view::AutomationView,
}

impl Default for TrackWorkspaceState {
    fn default() -> Self {
        Self {
            selection: selection::TrackSelection::default(),
            name: track_name::TrackNameState::default(),
            gain_controls: track_gain::Controls::default(),
            meters: track_meters::State::default(),
            scroll: track_layout::TrackScroll::new(),
            layout: track_layout::TrackLayout::default(),
            reorder: track_reorder::TrackReorder::default(),
            io: track_io::TrackIoUiState::default(),
            gain_lane: gain_lane::GainLane::default(),
            automation_view: automation_view::AutomationView::default(),
        }
    }
}

/// Live input routing and audio/MIDI/automation recording & capture state owned by [`super::EditorView`].
pub(in crate::editor) struct RecordingState {
    pub(in crate::editor) audio: audio_recording::Recorder,
    pub(in crate::editor) mode: record_mode::RecordMode,
    pub(in crate::editor) capture_midi: capture_midi::CaptureMidiState,
    pub(in crate::editor) capture_automation: capture_automation::CaptureAutomationState,
    pub(in crate::editor) gain: gain_recording::Recorder,
    pub(in crate::editor) native_automation: native_automation_recording::Recorder,
    pub(in crate::editor) console_automation: super::automation_modes::ConsoleAutomationState,
    pub(in crate::editor) take_recovery: automation_take_recovery::Recovery,
    pub(in crate::editor) input_quantization: hex_project::InputQuantization,
    pub(in crate::editor) computer_keyboard: computer_keyboard::ComputerKeyboard,
    pub(in crate::editor) controller_input: controller_input::ControllerInput,
    pub(in crate::editor) _computer_keyboard_keys: Subscription,
}

impl RecordingState {
    pub(in crate::editor) fn new(
        controller_input: controller_input::ControllerInput,
        computer_keyboard_keys: Subscription,
    ) -> Self {
        Self {
            audio: audio_recording::Recorder::default(),
            mode: record_mode::RecordMode::default(),
            capture_midi: capture_midi::CaptureMidiState::new(),
            capture_automation: capture_automation::CaptureAutomationState::new(),
            gain: gain_recording::Recorder::default(),
            native_automation: native_automation_recording::Recorder::default(),
            console_automation: super::automation_modes::ConsoleAutomationState::default(),
            take_recovery: automation_take_recovery::Recovery::default(),
            input_quantization: hex_project::InputQuantization::Sixteenth,
            computer_keyboard: computer_keyboard::ComputerKeyboard::default(),
            controller_input,
            _computer_keyboard_keys: computer_keyboard_keys,
        }
    }
}
