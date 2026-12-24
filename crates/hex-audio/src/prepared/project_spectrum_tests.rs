//! Actual callback bridge, with both analyzers active and an independent PCM run.
use super::*;
use crate::spectrum_worker::{CaptureOutcome, SpectrumTargetId, spawn_native_spectrum_worker};
use hex_engine::ProjectSignal;
use std::time::Duration;

/// Hang bound for worker delivery; ordinary runs finish in milliseconds.
const DELIVERY_BOUND: Duration = Duration::from_secs(60);

#[test]
fn actual_callback_project_and_eq_capture_preserve_pcm_and_final_context_validation() {
    let initial = SpectrumStamp {
        target: SpectrumTargetId(0),
        generation: 0,
        sample_rate_hz: 48_000,
        applied_revision: 0,
    };
    let (capture, mut reader, reaper) = spawn_native_spectrum_worker(initial).unwrap();
    let (mut control, mut callback) = channel_with_spectrum(48_000, Some(capture)).unwrap();
    let (playback, identity) = super::tests::spectrum_eq8_graph_with_params(true, 0, -12.0, 1.0);
    let (mut reference, _) = super::tests::spectrum_eq8_graph_with_params(true, 0, -12.0, 1.0);
    let revision = control
        .publish_with_policy_and_context_generation(
            playback,
            PublicationPolicy::InstallFreshRuntime,
            7,
        )
        .unwrap();
    control
        .spectrum_target
        .select(identity, 7, revision, 48_000)
        .unwrap();
    control
        .status
        .project_spectrum
        .select(&[1], 7, revision, 48_000)
        .unwrap();
    let mut expected = [[0.0; 2]; 256];
    reference.render(&mut expected).unwrap();
    let mut actual = [[0.0; 2]; 256];
    let now = Instant::now();
    let mut run = || {
        callback.begin_block();
        callback.render(&mut actual).unwrap();
        assert_eq!(actual, expected);
        assert!(actual.iter().flatten().any(|sample| *sample != 0.0));
        let project = callback
            .capture
            .spectrum_capture()
            .unwrap()
            .project
            .as_ref()
            .unwrap();
        assert_eq!(project.staged(ProjectSignal::Master).unwrap(), actual);
        // This fixture has one unity-fader track and an unsent Return. The
        // actual direct stem therefore equals Main, independently of EQ input.
        assert_eq!(project.staged(ProjectSignal::Track(1)).unwrap(), actual);
        assert_eq!(
            callback.capture.spectrum_stages().get(0).unwrap().frames,
            actual
        );
        let (node, project) = callback.finish_analysis_block(now, true);
        assert_eq!(node, Some(CaptureOutcome::Queued { sequence: 0 }));
        assert_eq!(project, Some(CaptureOutcome::Queued { sequence: 0 }));
    };
    #[cfg(feature = "allocation-probe")]
    {
        let info = allocation_counter::measure(&mut run);
        assert_eq!(
            (
                info.count_total,
                info.bytes_total,
                info.count_current,
                info.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    #[cfg(not(feature = "allocation-probe"))]
    run();
    // Exercise the complete native factory -> worker -> retained reader value
    // path on the ordinary test-thread stack. Large inline publications used to
    // overflow during factory construction before any of this PCM ran.
    // Each block carries its actual capture time, as the device callback does.
    // The worker refuses captures older than the selection's stale window, so a
    // fixed test-start stamp lost every capture whenever this thread was
    // descheduled for longer than that window (#4108). Force that stall here.
    let selection = control.status.project_spectrum.read().unwrap();
    std::thread::sleep(selection.stale_after() + Duration::from_millis(20));
    let mut captured = now;
    for sequence in 1..16 {
        reference.render(&mut expected).unwrap();
        callback.begin_block();
        callback.render(&mut actual).unwrap();
        assert_eq!(actual, expected);
        captured = Instant::now();
        assert_eq!(
            callback.finish_analysis_block(captured, true).1,
            Some(CaptureOutcome::Queued { sequence })
        );
    }
    // Like a running callback, keep delivering fresh blocks until the worker
    // analyses one inside its stale window; only a real hang reaches the bound.
    let mut next = 16;
    let deadline = Instant::now() + DELIVERY_BOUND;
    let published = loop {
        if let Some(result) = reader.try_latest_project_at(captured, selection) {
            break result;
        }
        assert!(
            Instant::now() < deadline,
            "native project result was not delivered"
        );
        if captured.elapsed() >= selection.stale_after() / 2 {
            reference.render(&mut expected).unwrap();
            callback.begin_block();
            callback.render(&mut actual).unwrap();
            assert_eq!(actual, expected);
            captured = Instant::now();
            // A stalled worker may legitimately exert backpressure.
            let sequence = match callback.finish_analysis_block(captured, true).1 {
                Some(
                    CaptureOutcome::Queued { sequence }
                    | CaptureOutcome::QueueFull { sequence }
                    | CaptureOutcome::Skipped { sequence },
                ) => sequence,
                other => panic!("unexpected project capture outcome {other:?}"),
            };
            assert_eq!(sequence, next);
            next += 1;
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(published.frames().len(), 2);
    assert_eq!(published.selection, selection);
    assert!(
        published
            .frames()
            .iter()
            .all(|frame| frame.bins_dbfs.iter().all(|value| value.is_finite()))
    );
    drop(published);
    // A track click between render and publication must not punch a hole in
    // the master FFT. The old packet still belongs to the old selection.
    callback.begin_block();
    callback.render(&mut actual).unwrap();
    let master_only = control
        .status
        .project_spectrum
        .select(&[], 7, revision, 48_000)
        .unwrap();
    let mut finish = || {
        assert_eq!(
            callback.finish_analysis_block(Instant::now(), true).1,
            Some(CaptureOutcome::Queued { sequence: next })
        );
    };
    #[cfg(feature = "allocation-probe")]
    {
        let info = allocation_counter::measure(&mut finish);
        assert_eq!(
            (
                info.count_total,
                info.bytes_total,
                info.count_current,
                info.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    #[cfg(not(feature = "allocation-probe"))]
    finish();
    assert!(
        reader
            .try_latest_project_at(Instant::now(), master_only)
            .is_none()
    );
    next += 1;
    // Clearing the analyzer after rendering still invalidates its staged block.
    callback.begin_block();
    callback.render(&mut actual).unwrap();
    control.status.project_spectrum.clear().unwrap();
    let (_, project) = callback.finish_analysis_block(now, true);
    assert_eq!(project, Some(CaptureOutcome::Skipped { sequence: next }));
    assert!(
        reader
            .try_latest_project_at(now, control.status.project_spectrum.read().unwrap())
            .is_none()
    );
    // Unknown identities never acquire invented zero layers or refuse audio.
    control
        .status
        .project_spectrum
        .select(&[999], 7, revision, 48_000)
        .unwrap();
    callback.begin_block();
    callback.render(&mut actual).unwrap();
    let (_, project) = callback.finish_analysis_block(now, true);
    assert_eq!(
        project,
        Some(CaptureOutcome::Skipped { sequence: next + 1 })
    );
    // No track selection still captures the actual master.
    control
        .status
        .project_spectrum
        .select(&[], 7, revision, 48_000)
        .unwrap();
    callback.begin_block();
    callback.render(&mut actual).unwrap();
    let (_, project) = callback.finish_analysis_block(now, true);
    assert_eq!(project, Some(CaptureOutcome::Queued { sequence: next + 2 }));
    callback.begin_block();
    callback.render(&mut actual).unwrap();
    let (_, project) = callback.finish_analysis_block(now, false);
    assert_eq!(
        project,
        Some(CaptureOutcome::Skipped { sequence: next + 3 })
    );
    callback.begin_block();
    callback.render(&mut actual).unwrap();
    control.request_shutdown();
    assert!(
        matches!(
            callback.finish_analysis_block(now, true).1,
            Some(CaptureOutcome::Skipped { .. })
        ),
        "closing output cannot refresh a prior staged project result"
    );
    callback.begin_block();
    control.reclaim();
    drop(callback);
    drop(control);
    drop(reader);
    reaper.shutdown_and_join().unwrap();
}

#[test]
fn reference_player_and_master_spectrum_capture_concurrently_without_callback_allocation() {
    let rate = 48_000_u32;
    let initial = SpectrumStamp {
        target: SpectrumTargetId(0),
        generation: 0,
        sample_rate_hz: rate,
        applied_revision: 0,
    };
    let (capture, mut reader, reaper) = spawn_native_spectrum_worker(initial).unwrap();
    reader.set_worker_active(true);
    let (mut control, mut callback) = channel_with_spectrum(rate, Some(capture)).unwrap();
    let (playback, _) = super::tests::spectrum_eq8_graph_with_params(true, 0, 0.0, 1.0);
    let revision = control
        .publish_with_policy_and_context_generation(
            playback,
            PublicationPolicy::InstallFreshRuntime,
            7,
        )
        .unwrap();
    let selection = control
        .status
        .project_spectrum
        .select(&[], 7, revision, rate)
        .unwrap();

    // Load a 4000 Hz reference sine wave (well separated from the fixture's master tone).
    let ref_frames: Vec<Frame> = (0..rate as usize)
        .map(|i| {
            let v = (std::f32::consts::TAU * 4_000.0 * i as f32 / rate as f32).sin() * 0.5;
            [v, v]
        })
        .collect();
    let ref_audio = Arc::new(hex_engine::Audio::new(rate, ref_frames).unwrap());
    control.reference_player.load(ref_audio).unwrap();
    control.reference_player.set_loop(true, 0, 0).unwrap();
    control.reference_player.set_playing(true).unwrap();
    control.reference_player.set_monitor(true).unwrap();
    control
        .reference_player
        .set_monitor_band(crate::reference_player::MonitorBand::Low)
        .unwrap();

    let mut actual = [[0.0; 2]; 256];
    let now = Instant::now();
    // Run 18 blocks (4608 frames > 4096 FFT_SIZE) under allocation probe.
    let mut pump = || {
        for _ in 0..18 {
            callback.begin_block();
            callback.render(&mut actual).unwrap();
            let (_, project) = callback.finish_analysis_block(now, true);
            assert!(matches!(project, Some(CaptureOutcome::Queued { .. })));
        }
    };
    #[cfg(feature = "allocation-probe")]
    {
        let info = allocation_counter::measure(&mut pump);
        assert_eq!(
            (
                info.count_total,
                info.bytes_total,
                info.count_current,
                info.bytes_current
            ),
            (0, 0, 0, 0),
            "reference player + dual spectrum callback must perform zero allocations"
        );
    }
    #[cfg(not(feature = "allocation-probe"))]
    pump();

    assert!(
        actual.iter().flatten().all(|sample| sample.abs() < 0.001),
        "low-band listening should remove the 4 khz reference tone from output"
    );

    let deadline = Instant::now() + DELIVERY_BOUND;
    let published = loop {
        if let Some(published) = reader.try_latest_project_at(now, selection)
            && published.reference_frame.is_some()
        {
            break published;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for dual master + reference spectrum"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    let master_peak = crate::spectrum::without_default_slope(&published.frames()[0])
        .iter()
        .copied()
        .fold(f32::NEG_INFINITY, f32::max);
    let ref_frame = published
        .reference_frame
        .as_deref()
        .expect("reference spectrum frame");
    let ref_peak = crate::spectrum::without_default_slope(ref_frame)
        .iter()
        .copied()
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        master_peak > -70.0 && master_peak < -35.0,
        "master spectrum must reflect uncontaminated project mix while monitoring reference (peak={master_peak})"
    );
    assert!(
        ref_peak > -20.0,
        "reference spectrum must capture active reference sine (peak={ref_peak})"
    );

    // Feed >= 400 ms total (> 19,200 frames @ 48 kHz) so both BS.1770-4 short-term
    // LUFS meters cross their 400 ms onset and publish concurrently without
    // contaminating the project mix reading while monitoring reference.
    let mut lufs_time = now;
    for batch in 0..4 {
        lufs_time = now + Duration::from_millis(12 * (batch + 1));
        for block_index in 0..16 {
            callback.begin_block();
            callback.render(&mut actual).unwrap();
            // Only the last packet carries the barrier timestamp. An early
            // result from this batch can precede the LUFS onset.
            let captured_at = lufs_time - Duration::from_micros(15 - block_index);
            let (_, project) = callback.finish_analysis_block(captured_at, true);
            assert!(matches!(project, Some(CaptureOutcome::Queued { .. })));
        }
        let batch_deadline = Instant::now() + DELIVERY_BOUND;
        while reader
            .try_latest_project_at(lufs_time, selection)
            .is_none_or(|p| p.captured_at < lufs_time)
        {
            assert!(
                Instant::now() < batch_deadline,
                "worker stalled draining LUFS batch"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    let with_lufs = reader
        .try_latest_project_at(lufs_time, selection)
        .expect("published LUFS frame");
    let main_lufs = with_lufs
        .main_insight
        .short_term_lufs
        .expect("main short-term LUFS must publish while monitoring reference");
    let ref_lufs = with_lufs
        .reference_lufs
        .expect("reference short-term LUFS must publish when reference is active");
    let ref_insight = with_lufs
        .reference_insight
        .as_deref()
        .expect("reference insight must publish when reference is active");
    assert_eq!(ref_insight.short_term_lufs, Some(ref_lufs));
    assert!(
        !ref_insight.waveform_columns().is_empty() && !ref_insight.scope().is_empty(),
        "reference insight must populate multiband waveform columns and stereo scope"
    );
    assert!(
        ref_insight.peak_l > with_lufs.main_insight.peak_l * 3.0,
        "reference insight peak ({}) must stay isolated from quieter main mix ({})",
        ref_insight.peak_l,
        with_lufs.main_insight.peak_l
    );
    assert!(
        ref_lufs > main_lufs + 10.0,
        "loud reference ({ref_lufs} LUFS) must remain isolated from quieter project mix ({main_lufs} LUFS)"
    );

    // Pausing reference clears reference_frame, reference_insight, and reference_lufs cleanly.
    control.reference_player.set_playing(false).unwrap();
    let later = lufs_time + Duration::from_millis(50);
    for _ in 0..8 {
        callback.begin_block();
        callback.render(&mut actual).unwrap();
        let (_, project) = callback.finish_analysis_block(later, true);
        assert!(matches!(project, Some(CaptureOutcome::Queued { .. })));
    }
    let deadline_clear = Instant::now() + DELIVERY_BOUND;
    loop {
        if let Some(published) = reader.try_latest_project_at(later, selection)
            && published.captured_at == later
            && published.reference_frame.is_none()
            && published.reference_insight.is_none()
            && published.reference_lufs.is_none()
        {
            break;
        }
        assert!(
            Instant::now() < deadline_clear,
            "timed out waiting for reference spectrum and LUFS to clear after pause"
        );
        std::thread::sleep(Duration::from_millis(2));
    }

    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
    drop(callback);
    drop(control);
    drop(reader);
    reaper.shutdown_and_join().unwrap();
}

#[test]
fn reference_follows_installed_main_mono_while_transport_is_stopped() {
    let rate = 48_000;
    for (mono, expected) in [(true, [0.25, 0.25]), (false, [0.75, -0.25])] {
        let mut snapshot = hex_project::Project::new(rate).unwrap().snapshot();
        snapshot.main_mono = mono;
        let revision = hex_engine::PreparedRevision::prepare(
            &hex_project::Project::from_snapshot(snapshot).unwrap(),
            &Default::default(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap();
        let (mut control, mut callback) = channel_with_spectrum(rate, None).unwrap();
        control
            .publish_with_policy_and_context_generation(
                Playback::from_prepared(Arc::new(revision)),
                PublicationPolicy::InstallFreshRuntime,
                1,
            )
            .unwrap();
        let audio = hex_engine::Audio::new(rate, vec![[0.75, -0.25]; 4096]).unwrap();
        control.reference_player.load(Arc::new(audio)).unwrap();
        control.reference_player.set_playing(true).unwrap();
        control.reference_player.set_monitor(true).unwrap();
        let mut block = [[0.; 2]; 256];
        for _ in 0..8 {
            callback.begin_block();
            callback.render(&mut block).unwrap();
        }
        assert_eq!(block[255], expected);
    }
}
