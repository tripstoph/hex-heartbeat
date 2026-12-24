//! Connect control-side audio observations to editor redraw state.
use gpui::Context;
use std::time::Instant;

pub(super) use super::refresh_state::{AudioFrame, RedrawGate, capture_audio_frame};

impl super::EditorView {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn observe_audio_frame(
        &mut self,
        frame: Option<AudioFrame>,
        visible_change: bool,
        now: Instant,
        cx: &mut Context<Self>,
    ) -> bool {
        let cpu_changed = self.diagnostics.cpu_meter.observe(
            frame
                .filter(|f| !f.shutdown_complete && !f.device_fault)
                .map(|f| (f.source, f.cpu, f.deadline_misses)),
            now,
        );
        let main_changed = self.tracks.meters.observe_main(frame, now);
        let availability_changed = self.diagnostics.output_meter_frame.is_some() != frame.is_some();
        self.diagnostics.output_meter_frame = frame;
        let overload_changed = self.surfaces.transport.update(cx, |surface, _| {
            surface
                .state
                .disk_overload
                .observe(frame.map(|frame| (frame.source, frame.stream_starved)), now)
        });
        self.diagnostics.redraw_gate.should_redraw(
            visible_change
                || main_changed
                || availability_changed
                || overload_changed
                || cpu_changed,
            frame,
            now,
        )
    }

    /// Tick-path audio observation that routes 60 Hz position, CPU, output-meter,
    /// and track/Console meter updates to isolated GPUI entities instead of
    /// calling `cx.notify()` on root `EditorView`.
    pub(super) fn observe_audio_frame_for_tick(
        &mut self,
        frame: Option<AudioFrame>,
        visible_change: bool,
        track_meters_changed: bool,
        now: Instant,
        cx: &mut Context<Self>,
    ) -> bool {
        let audio_status = self.audio.as_ref().and_then(|audio| audio.control.status());
        let drain_peak = || {
            audio_status
                .as_ref()
                .map_or(0, |status| status.cpu_meter.take_window_peak())
        };
        let cpu_changed = self.diagnostics.cpu_meter.observe_with_window_peak(
            frame
                .filter(|f| !f.shutdown_complete && !f.device_fault)
                .map(|f| (f.source, f.cpu, f.deadline_misses)),
            audio_status
                .is_some()
                .then_some(&drain_peak as &dyn Fn() -> u32),
            now,
        );
        let main_changed = self.tracks.meters.observe_main(frame, now);
        let availability_changed = self.diagnostics.output_meter_frame.is_some() != frame.is_some();
        // The settings header lives on the root. Keep ordinary CPU and peak
        // changes isolated, including while the audio tab is visible.
        let callback_format = |frame: AudioFrame| (frame.cpu.frames, frame.cpu.rate);
        let settings_changed = self.settings.theme.audio_tab_visible()
            && self.diagnostics.output_meter_frame.map(callback_format)
                != frame.map(callback_format);
        self.diagnostics.output_meter_frame = frame;
        let overload_changed = self.surfaces.transport.update(cx, |surface, _| {
            surface
                .state
                .disk_overload
                .observe(frame.map(|frame| (frame.source, frame.stream_starved)), now)
        });
        let profiler_needs_redraw = self.diagnostics.cpu_profiler.is_open() && cpu_changed;
        let decision = self.diagnostics.redraw_gate.evaluate(
            visible_change
                || availability_changed
                || overload_changed
                || profiler_needs_redraw
                || settings_changed,
            frame,
            now,
        );

        let notify_isolated = !decision.root;
        // The performance counters sit outside the normal playhead overlay.
        if decision.position
            && notify_isolated
            && self.mode == super::EditorMode::Session
            && self.session_grid.heartbeat.open
        {
            self.surfaces.timeline.update(cx, |_, cx| cx.notify());
        }
        if decision.position || decision.root {
            self.sync_playhead_and_position_subviews(cx, notify_isolated);
        }
        self.sync_metronome_subview(cx, notify_isolated);
        if cpu_changed || decision.root {
            self.sync_cpu_meter_subview(cx, notify_isolated);
        }
        if main_changed || decision.output_meter || availability_changed || decision.root {
            self.sync_output_meter_subview(cx, notify_isolated);
        }
        if track_meters_changed || main_changed || decision.root {
            self.sync_live_meters_subview(cx, notify_isolated);
        }

        let inline_meters_changed =
            !self.uses_sibling_playback_overlay() && (track_meters_changed || main_changed);
        decision.root
            || inline_meters_changed
            || (decision.position && self.has_inline_playhead_panel())
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn callback_changes_refresh_only_the_visible_audio_settings(cx: &mut gpui::TestAppContext) {
    use super::theme_settings::click_tab;

    cx.update(super::bind_editor_keys);
    let (handle, editor) = super::rendered_test_fixture::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Default::default(),
    );
    let mut visual = gpui::VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-,");
    click_tab(&mut visual, "settings-tab-audio");
    let mut frame = capture_audio_frame(&hex_audio::prepared::Status::default());
    let now = Instant::now();
    editor.update(&mut visual, |view, cx| {
        view.observe_audio_frame_for_tick(Some(frame), false, false, now, cx);
        frame.cpu.frames = 128;
        frame.cpu.rate = 44_100;
        assert!(view.observe_audio_frame_for_tick(Some(frame), false, false, now, cx));
        frame.cpu.elapsed += 100;
        assert!(!view.observe_audio_frame_for_tick(Some(frame), false, false, now, cx));
        frame.cpu.frames = 512;
        assert!(view.observe_audio_frame_for_tick(Some(frame), false, false, now, cx));
        frame.cpu.rate = 48_000;
        assert!(view.observe_audio_frame_for_tick(Some(frame), false, false, now, cx));
    });
    click_tab(&mut visual, "settings-tab-playback");
    editor.update(&mut visual, |view, cx| {
        view.observe_audio_frame_for_tick(Some(frame), false, false, now, cx);
        frame.cpu.frames = 256;
        assert!(!view.observe_audio_frame_for_tick(Some(frame), false, false, now, cx));
    });
}
