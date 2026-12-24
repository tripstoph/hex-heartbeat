//! Actual ordinary resource book + retained verified file + native queue/return
//! owners. This is headless source-boundary evidence, not a physical device run.
use super::*;
use hex_engine::native_device_resources::{PreparedDeviceResources, ResidentDeviceAssets};
use std::collections::BTreeMap;
use std::time::Duration;
fn resource_limits() -> hex_engine::AudioStorageLedgerReservation {
    hex_engine::AudioStorageLedgerReservation {
        data_rows: 512,
        handle_rows: 256,
        root_rows: 128,
        max_retained_bytes: 20_000_000,
        max_construction_peak_bytes: 20_000_000,
    }
}
fn compile(
    project: &hex_project::Project,
    metadata: hex_engine::StreamedSourceMetadata,
    store: &ResidentDeviceAssets,
) -> Playback {
    compile_sources(project, vec![metadata], store)
}
fn compile_sources(
    project: &hex_project::Project,
    metadata: Vec<hex_engine::StreamedSourceMetadata>,
    store: &ResidentDeviceAssets,
) -> Playback {
    compile_with_resources(project, metadata, store).0
}

fn compile_with_resources(
    project: &hex_project::Project,
    metadata: Vec<hex_engine::StreamedSourceMetadata>,
    store: &ResidentDeviceAssets,
) -> (Playback, PreparedDeviceResources) {
    let cancel = AtomicBool::new(false);
    let resources =
        PreparedDeviceResources::prepare_on_control(store, project, 1_000_000, &cancel).unwrap();
    let generation = metadata[0].key().generation();
    let sources = metadata
        .into_iter()
        .map(|metadata| {
            (
                metadata.key().asset(),
                hex_engine::compile::PreparedAudioSource::Streamed(Arc::new(metadata)),
            )
        })
        .collect();
    let revision =
        hex_engine::PreparedRevision::prepare_with_prepared_audio_sources_and_device_resources(
            project,
            &sources,
            generation,
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(hex_devices::SineTable::new()),
                previous_session: None,
                transforms: &hex_engine::audio_transform::AudioTransformPreparation::default(),
                resources: &resources,
                max_scan_frames: 100_000,
                cancel: &cancel,
            },
        )
        .unwrap();
    let playback =
        Playback::try_from_prepared_with_device_resources(Arc::new(revision), &resources).unwrap();
    (playback, resources)
}
fn measured_block(
    data: &mut crate::native_callback_owner::Guard<
        crate::native_callback_owner::NativeCallbackOwner,
    >,
) -> [Frame; 8] {
    let mut output = [[1.0; 2]; 8];
    measured_render(data, &mut output);
    output
}
pub(super) fn measured_render(
    data: &mut crate::native_callback_owner::Guard<
        crate::native_callback_owner::NativeCallbackOwner,
    >,
    output: &mut [Frame],
) {
    let counted = allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|callback, _| {
            callback.begin_block();
            callback.render(output).unwrap();
        });
    });
    assert_eq!(
        (
            counted.count_total,
            counted.bytes_total,
            counted.count_current,
            counted.bytes_current
        ),
        (0, 0, 0, 0)
    );
}

// These readiness fixtures render identical left and right channels. Keep an
// PCM oracle for both the committed source and the short output-only
// bridge. Each checked window starts with a settled signal or a settled hold.
fn assert_stream_window(
    output: &[Frame],
    committed: usize,
    previous: Frame,
    recovering: bool,
    tolerance: f32,
    source: impl Fn(usize) -> f32,
) {
    let interpolate = |from: f32, to: f32, index: usize| {
        let gain = (index + 1).min(64) as f32 / 64.0;
        from * (1.0 - gain) + to * gain
    };
    let assert_pcm = |index: usize, actual: Frame, expected: Frame| {
        for (actual, expected) in actual.into_iter().zip(expected) {
            assert!(
                (actual - expected).abs() <= tolerance,
                "frame {index}: {actual} != {expected}"
            );
        }
    };
    let mut last = previous;
    for (index, frame) in output[..committed].iter().enumerate() {
        let value = source(index);
        last = if recovering {
            previous.map(|from| interpolate(from, value, index))
        } else {
            [value; 2]
        };
        assert_pcm(index, *frame, last);
    }
    for (index, frame) in output[committed..].iter().enumerate() {
        assert_pcm(
            committed + index,
            *frame,
            last.map(|from| interpolate(from, 0.0, index)),
        );
    }
}

#[test]
fn streamed_retained_restart_under_live_fence_keeps_audio_and_cursor() {
    use hex_project::{Command, Created, Editor, Project, TrackDeviceSlot};

    let _serial = serial();
    let frames = 12_288;
    let mut editor = Editor::new(super::readiness::project_with_frames(frames), 16).unwrap();
    let Created::Track(receiver) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "receiver".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_project::default_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("receiver track")
    };
    let source = editor
        .project()
        .track(receiver)
        .unwrap()
        .source_id()
        .unwrap();
    let Created::Track(peer) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "peer".into(),
        }))
        .unwrap()
    else {
        panic!("peer track")
    };
    editor
        .execute(Command::from(hex_project::DeviceCommand::BindTrackSource {
            track: peer,
            source: Some(source),
        }))
        .unwrap();
    let original = editor.project().clone();
    let mut snapshot = original.snapshot();
    snapshot.retained_source_paths.push(receiver.value());
    let retained = Project::from_snapshot(snapshot).unwrap();
    let asset = original.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::with_frames(frames as u32);
    let definition = wav.definition(asset, 11);
    let metadata = definition.metadata.clone();
    let store = ResidentDeviceAssets::default();
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 3,
    };
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            2,
            4096,
        )
        .unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair_with_pool(vec![definition], 3),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 2,
            },
        )
        .unwrap_or_else(|_| panic!("source registration"));
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let revision = control
        .publish_with_admission_and_source_on_control(
            compile(&original, metadata.clone(), &store),
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let mut output = [[0.0; 2]; 32];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while control.status.position.load(Acquire) < 64 {
        measured_render(&mut data, &mut output);
        assert!(
            std::time::Instant::now() < deadline,
            "initial stream readiness"
        );
        std::thread::yield_now();
    }
    assert_eq!(control.status.applied_revision.load(Acquire), revision);
    let mut unfenced = compile(&retained, metadata.clone(), &store);
    assert!(unfenced.request_live_restart());
    let refused = control
        .publish_with_admission_and_source_on_control(
            unfenced,
            PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                editor_revision: 4,
                ..context
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    while control
        .status
        .rejected_revision()
        .is_none_or(|(id, _)| id != refused)
    {
        measured_render(&mut data, &mut output);
        assert!(std::time::Instant::now() < deadline, "unfenced refusal");
        std::thread::yield_now();
    }
    assert_eq!(control.status.applied_revision.load(Acquire), revision);
    control.reclaim();

    let stale = control
        .request_live_arrangement_edit_fence(7, revision)
        .unwrap();
    measured_render(&mut data, &mut output);
    assert_eq!(control.arrangement_edit_playing(stale), Some(true));
    let mut cancelled = compile(&retained, metadata.clone(), &store);
    assert!(cancelled.request_live_restart());
    let cancelled_revision = control
        .publish_with_admission_and_source_on_control(
            cancelled,
            PublicationPolicy::InheritUnderArrangement(stale),
            hex_engine::AudioSourceContext {
                editor_revision: 4,
                ..context
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control.release_stopped_edit_fence(stale);
    measured_render(&mut data, &mut output);
    assert!(
        control
            .status
            .rejected_revision()
            .is_some_and(|(id, _)| id == cancelled_revision)
    );
    assert_eq!(control.status.applied_revision.load(Acquire), revision);
    control.reclaim();

    let fence = control
        .request_live_arrangement_edit_fence(7, revision)
        .unwrap();
    measured_render(&mut data, &mut output);
    assert_eq!(control.arrangement_edit_playing(fence), Some(true));
    let mut candidate = compile(&retained, metadata.clone(), &store);
    assert!(candidate.request_live_restart());
    let next = control
        .publish_with_admission_and_source_on_control(
            candidate,
            PublicationPolicy::InheritUnderArrangement(fence),
            hex_engine::AudioSourceContext {
                editor_revision: 4,
                ..context
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    let install_position = loop {
        let before = control.status.position.load(Acquire);
        measured_render(&mut data, &mut output);
        assert!(
            control
                .status
                .rejected_revision()
                .is_none_or(|(id, _)| id != next),
            "fenced streamed restart refused: {:?}",
            control.status.rejected_revision()
        );
        if control.status.applied_revision.load(Acquire) == next {
            break before;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "fenced restart readiness"
        );
        std::thread::yield_now();
    };
    let audio = hex_engine::Audio::new(48_000, vec![[0.25; 2]; frames as usize]).unwrap();
    let resources = PreparedDeviceResources::prepare_on_control(
        &store,
        &retained,
        1_000_000,
        &AtomicBool::new(false),
    )
    .unwrap();
    let resident = hex_engine::PreparedRevision::prepare_with_device_resources(
        &retained,
        &BTreeMap::from([(asset, audio)]),
        hex_engine::PreparedDeviceResourcesInputs {
            sine_table: Arc::new(hex_devices::SineTable::new()),
            previous_session: None,
            transforms: &hex_engine::audio_transform::AudioTransformPreparation::default(),
            resources: &resources,
            max_scan_frames: 100_000,
            cancel: &AtomicBool::new(false),
        },
    )
    .unwrap();
    let mut oracle =
        Playback::try_from_prepared_with_device_resources(Arc::new(resident), &resources).unwrap();
    oracle.apply(PlaybackCommand::PlayFrom(install_position));
    let mut expected = [[0.0; 2]; 32];
    oracle.render(&mut expected).unwrap();
    assert_eq!(output, expected);
    assert_eq!(control.status.position.load(Acquire), install_position + 32);
    assert!(control.status.playing.load(Acquire));
    control.release_stopped_edit_fence(fence);
    control.reclaim();

    let stop_fence = control
        .request_live_arrangement_edit_fence(7, next)
        .unwrap();
    measured_render(&mut data, &mut output);
    assert_eq!(control.arrangement_edit_playing(stop_fence), Some(true));
    let mut stop_candidate = compile(&original, metadata, &store);
    assert!(stop_candidate.request_live_restart());
    let stop_revision = control
        .publish_with_admission_and_source_on_control(
            stop_candidate,
            PublicationPolicy::InheritUnderArrangement(stop_fence),
            hex_engine::AudioSourceContext {
                editor_revision: 5,
                ..context
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control.stop();
    while control.status.applied_revision.load(Acquire) != stop_revision
        || control.status.playing.load(Acquire)
    {
        measured_render(&mut data, &mut output);
        assert!(
            control
                .status
                .rejected_revision()
                .is_none_or(|(id, _)| id != stop_revision)
        );
        assert!(
            std::time::Instant::now() < deadline,
            "priority stop and restart"
        );
        std::thread::yield_now();
    }
    assert_eq!(control.status.position.load(Acquire), 0);
    control.release_stopped_edit_fence(stop_fence);
    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    while control.recover_audio_candidate_domain(domain).is_none() {
        measured_render(&mut data, &mut output);
        control.reclaim();
        assert!(std::time::Instant::now() < deadline, "source retirement");
        std::thread::yield_now();
    }
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
}
#[test]
fn ordinary_streamed_actions_deliver_split_client_outcomes() {
    let _serial = serial();
    let project = super::readiness::project_with_frames(12_288);
    let asset = project.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::with_frames(12_288);
    let definition = wav.definition(asset, 11);
    let metadata = definition.metadata.clone();
    let store = ResidentDeviceAssets::default();
    let (mut control, mut callback) = channel(48_000).unwrap();
    let mut reader = control
        .enable_action_outcomes_on_control(&mut callback)
        .unwrap();
    let root = control.native_candidate_root();
    let (mut data, errors, terminals, mut client, mut publication) =
        crate::native_callback_owner::reserve_native_worker(control, callback, None);
    let mut retirement =
        crate::native_callback_owner::NativeRetirement::new(terminals, root.clone());
    let control = publication.control().unwrap();
    control.enable_native_custody().unwrap();
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            3,
            4096,
        )
        .unwrap();
    let _domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair(definition),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .ok()
        .unwrap();
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let revision = control
        .publish_with_admission_and_source_on_control(
            compile(&project, metadata.clone(), &store),
            PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 3,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    client.activate();
    let play = client.command_with_ticket(PlaybackCommand::Play).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while client.status().unwrap().applied_revision.load(Acquire) != revision {
        measured_block(&mut data);
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(
        reader.try_take(),
        Some(ActionOutcomeReceipt {
            ticket: play,
            outcome: ActionOutcome::Applied
        })
    );
    data.owner_mut()
        .unwrap()
        .run(|callback, _| assert!(callback.streamed_transport_mode()));
    let track = project.tracks()[0].id();
    let mut take = client
        .start_sample_recording(7, &[hex_engine::OutputCaptureId::Track(track)], true)
        .unwrap();
    assert!(take.ready());
    let output = measured_block(&mut data);
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.finish_sample_recording(true));
    client.stop_sample_recording();
    measured_block(&mut data);
    let mut seen = false;
    assert_eq!(
        take.drain(|frames, _, pcm| {
            assert!(!seen);
            assert!(output.iter().flatten().any(|sample| *sample != 0.0));
            for layer in 0..2 {
                assert_eq!(
                    crate::sample_recording::Reader::source_frames(pcm, frames, layer),
                    Some(&output[..])
                );
            }
            seen = true;
        }),
        Some(crate::sample_recording::End::Stopped)
    );
    assert!(seen);
    client.reclaim_sample_recording();
    assert!(
        !client
            .status()
            .unwrap()
            .verified_streaming_mode
            .load(Acquire)
    );
    let seek = client
        .command_with_ticket(PlaybackCommand::Seek(4096))
        .unwrap();
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let pause = client.command_with_ticket(PlaybackCommand::Pause).unwrap();
    measured_block(&mut data);
    assert_eq!(
        reader.try_take(),
        Some(ActionOutcomeReceipt {
            ticket: seek,
            outcome: ActionOutcome::Rejected(PlaybackActionRejection::StreamActionCancelled)
        })
    );
    assert_eq!(
        reader.try_take(),
        Some(ActionOutcomeReceipt {
            ticket: pause,
            outcome: ActionOutcome::Applied
        })
    );
    let resume = client.command_with_ticket(PlaybackCommand::Play).unwrap();
    let resume_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        measured_block(&mut data);
        if let Some(receipt) = reader.try_take() {
            assert_eq!(
                receipt,
                ActionOutcomeReceipt {
                    ticket: resume,
                    outcome: ActionOutcome::Applied
                }
            );
            break;
        }
        assert!(
            std::time::Instant::now() < resume_deadline,
            "resume current playback"
        );
        std::thread::yield_now();
    }
    let pending_seek = client
        .command_with_ticket(PlaybackCommand::Seek(8192))
        .unwrap();
    data.owner_mut().unwrap().run(|callback, _| {
        callback.begin_block();
        assert!(callback.stream_action_pending());
    });
    let successor = control
        .publish_with_admission_and_source_on_control(
            compile(&project, metadata.clone(), &store),
            PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 3,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    let successor_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        measured_block(&mut data);
        if let Some(receipt) = reader.try_take() {
            assert_eq!(
                receipt,
                ActionOutcomeReceipt {
                    ticket: pending_seek,
                    outcome: ActionOutcome::Rejected(
                        PlaybackActionRejection::StreamActionCancelled
                    ),
                }
            );
            break;
        }
        assert!(
            std::time::Instant::now() < successor_deadline,
            "legacy action cancellation"
        );
        std::thread::yield_now();
    }
    while client.status().unwrap().applied_revision.load(Acquire) != successor {
        measured_block(&mut data);
        assert!(
            std::time::Instant::now() < successor_deadline,
            "legacy successor installation"
        );
        std::thread::yield_now();
    }
    control.reclaim();
    let stale = client.command_with_ticket(PlaybackCommand::Play).unwrap();
    let stale_second = client
        .command_with_ticket(PlaybackCommand::PlayFrom(32))
        .unwrap();
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.report_render_fault(Some(&Invalid("injected failure")), 4096));
    let replacement = control
        .publish_with_admission_and_source_on_control(
            compile(&project, metadata, &store),
            PublicationPolicy::InstallFreshRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 3,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    measured_block(&mut data);
    assert_eq!(
        client.status().unwrap().applied_revision.load(Acquire),
        replacement
    );
    for ticket in [stale, stale_second] {
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket,
                outcome: ActionOutcome::Rejected(PlaybackActionRejection::OutputFailed)
            })
        );
    }
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.report_render_fault(Some(&Invalid("second failure")), 0));
    let seek = client
        .command_with_ticket(PlaybackCommand::Seek(49))
        .unwrap();
    let play_from = client
        .command_with_ticket(PlaybackCommand::PlayFrom(64))
        .unwrap();
    assert_eq!(measured_block(&mut data), [[0.0; 2]; 8]);
    // Seek keeps its ordinary stopped-graph semantics; only the start is refused.
    assert_eq!(
        reader.try_take(),
        Some(ActionOutcomeReceipt {
            ticket: seek,
            outcome: ActionOutcome::Applied
        })
    );
    assert_eq!(
        reader.try_take(),
        Some(ActionOutcomeReceipt {
            ticket: play_from,
            outcome: ActionOutcome::Rejected(PlaybackActionRejection::OutputFailed)
        })
    );
    assert_eq!(client.status().unwrap().recovery_position(), 64);
    assert!(!client.status().unwrap().playing.load(Acquire));
    client.stop();
    assert_eq!(measured_block(&mut data), [[0.0; 2]; 8]);
    assert_eq!(client.status().unwrap().recovery_position(), 0);
    assert_eq!(reader.failure(), None);
    let mut backend = Some(());
    let mut pending = false;
    let mut disposed = false;
    crate::lifecycle::test_dispose_backend(
        &mut backend,
        &mut pending,
        &mut disposed,
        &mut retirement,
        |_| Ok(()),
    )
    .unwrap();
    drop(data);
    drop(errors);
    drop(client);
    drop(publication);
    finish(&mut retirement);
    while !root.test_eligible_complete() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
}
#[test]
fn ordinary_publication_reports_changed_source_after_catalog_admission() {
    let _serial = serial();
    let project = super::readiness::project_with_frames(32_768);
    let asset = project.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::with_frames(32_768);
    let definition = wav.definition(asset, 11);
    let metadata = definition.metadata.clone();
    let source_path = definition.path.clone();
    let store = ResidentDeviceAssets::default();
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            3,
            4096,
        )
        .unwrap();
    let audio = hex_engine::Audio::new(48_000, vec![[0.375; 2]; 32_768]).unwrap();
    let resources = PreparedDeviceResources::prepare_on_control(
        &store,
        &project,
        1_000_000,
        &AtomicBool::new(false),
    )
    .unwrap();
    let revision = hex_engine::PreparedRevision::prepare_with_device_resources(
        &project,
        &BTreeMap::from([(asset, audio)]),
        hex_engine::PreparedDeviceResourcesInputs {
            sine_table: Arc::new(hex_devices::SineTable::new()),
            previous_session: None,
            transforms: &hex_engine::audio_transform::AudioTransformPreparation::default(),
            resources: &resources,
            max_scan_frames: 100_000,
            cancel: &AtomicBool::new(false),
        },
    )
    .unwrap();
    let donor =
        Playback::try_from_prepared_with_device_resources(Arc::new(revision), &resources).unwrap();
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 3,
    };
    control.status.stream_source_changed.store(true, Release);
    control.status.stream_read_failed.store(true, Release);
    let donor_revision = control
        .publish_with_admission_and_source_on_control(
            donor,
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|error| panic!("donor publication: {error:?}"));
    control.command(PlaybackCommand::Play).unwrap();
    assert_eq!(measured_block(&mut data), [[0.375; 2]; 8]);
    assert_eq!(
        control.status.applied_revision.load(Acquire),
        donor_revision
    );
    assert!(!control.status.stream_source_changed.load(Acquire));
    assert!(!control.status.take_stream_read_failure());
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair(definition),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .unwrap_or_else(|_| panic!("source registration"));
    std::fs::write(source_path, b"changed source bytes").unwrap();
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let revision = control
        .publish_with_admission_and_source_on_control(
            compile(&project, metadata, &store),
            PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                editor_revision: 4,
                ..context
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("ordinary publication"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let rejection = loop {
        assert_eq!(measured_block(&mut data), [[0.375; 2]; 8]);
        if let Some(rejection) = control.status.rejected_revision() {
            break rejection;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    };
    assert_eq!(
        rejection,
        (revision, PlaybackHandoffRejection::StreamSourceChanged)
    );
    assert_eq!(
        control.status.applied_revision.load(Acquire),
        donor_revision
    );
    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    loop {
        measured_block(&mut data);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(0));
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
}

#[test]
fn ordinary_resource_graph_requires_actual_catalog_and_protected_pages_and_returns_before_join() {
    ordinary_case(false, false, false, false);
}
#[test]
fn ordinary_sampler_and_streamed_clip_share_resource_and_page_custody_without_callback_allocations()
{
    ordinary_case(true, false, false, false);
}
#[test]
fn ordinary_paused_keyboard_monitor_and_first_play_keep_resident_pcm_and_clock_semantics() {
    ordinary_case(true, true, false, false);
}
#[test]
fn grouped_file_backed_native_playback_matches_resident_oracle_without_callback_allocations() {
    ordinary_case(false, false, true, false);
}
#[test]
fn grouped_sampler_and_file_backed_sources_keep_existing_resource_custody() {
    ordinary_case(true, false, true, false);
}
#[test]
fn stop_and_restart_with_streamed_audio_and_active_sampler_match_resident_pcm() {
    assert!(hex_engine::audio_storage_constructor_layout_supported());
    ordinary_case(true, false, false, true);
}
fn ordinary_case(sampler: bool, keyboard: bool, grouped: bool, stop_restart: bool) {
    let _serial = serial();
    let frames = if stop_restart { 8192 } else { 8 };
    let mut project = super::readiness::project_with_frames(frames as u64);
    let asset = project.assets().next().unwrap().id();
    let mut store = ResidentDeviceAssets::default();
    let mut session_clip = None;
    if sampler {
        use hex_project::{BeatTime, Command, Created, Editor};
        let mut editor = Editor::new(project, 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "sampler".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertInstrument {
                track,
                state:
                    hex_engine::native_device_resources::current_sampler_fixture::one_shot_state(
                        frames, asset,
                    )
                    .unwrap(),
            }))
            .unwrap();
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::ONE,
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 60,
                channel: 0,
                velocity: 127,
            }))
            .unwrap();
        if keyboard {
            let audio_track = editor.project().tracks()[0].id();
            let Created::Scene(scene) = editor
                .execute(Command::from(hex_project::ClipCommand::AddScene {
                    name: "scene".into(),
                }))
                .unwrap()
            else {
                panic!("scene")
            };
            let Created::SessionClip(clip) = editor
                .execute(Command::from(
                    hex_project::ClipCommand::CreateSessionAudioClip {
                        track: audio_track,
                        scene,
                        name: "source".into(),
                        asset,
                        source_start: 0,
                        source_end: 8,
                    },
                ))
                .unwrap()
            else {
                panic!("session clip")
            };
            session_clip = Some(clip);
        }
        project = editor.project().clone();
        store
            .insert_on_control(
                (
                    asset,
                    hex_engine::OwnedAudioSource::try_resident(48_000, vec![[0.25; 2]; frames])
                        .ok()
                        .unwrap(),
                ),
                0,
                resource_limits(),
                frames as u64,
                &AtomicBool::new(false),
                || Ok::<_, hex_engine::native_device_resources::ResourcePreparationError>(()),
            )
            .unwrap();
    }
    if grouped {
        let mut editor = hex_project::Editor::new(project, 16).unwrap();
        let ids: Vec<_> = editor
            .project()
            .tracks()
            .iter()
            .map(|track| track.id())
            .collect();
        let hex_project::Created::Track(group) = editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::GroupTracks {
                    tracks: hex_project::TrackSelectionIds::new(&ids).unwrap(),
                    name: "group".into(),
                },
            ))
            .unwrap()
        else {
            panic!("group")
        };
        editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::Gain {
                    track: group,
                    gain: 0.5,
                },
            ))
            .unwrap();
        editor
            .execute(hex_project::Command::from(
                hex_project::RoutingCommand::SetAudioFeed {
                    source: hex_project::RoutingOwner::Track(ids[0]),
                    destination: group,
                    gain: 0.5,
                },
            ))
            .unwrap();
        project = editor.project().clone();
    }
    let resources = PreparedDeviceResources::prepare_on_control(
        &store,
        &project,
        1_000_000,
        &AtomicBool::new(false),
    )
    .unwrap();
    let oracle_revision = hex_engine::PreparedRevision::prepare_with_device_resources(
        &project,
        &BTreeMap::from([(
            asset,
            hex_engine::Audio::new(48_000, vec![[0.25; 2]; frames]).unwrap(),
        )]),
        hex_engine::PreparedDeviceResourcesInputs {
            sine_table: Arc::new(hex_devices::SineTable::new()),
            previous_session: None,
            transforms: &hex_engine::audio_transform::AudioTransformPreparation::default(),
            resources: &resources,
            max_scan_frames: 100_000,
            cancel: &AtomicBool::new(false),
        },
    )
    .unwrap();
    let oracle_revision = Arc::new(oracle_revision);
    let mut oracle =
        Playback::try_from_prepared_with_device_resources(Arc::clone(&oracle_revision), &resources)
            .unwrap();
    let input = Arc::new(hex_live_input::ComputerKeyboardInput::default());
    if keyboard {
        input.set_key(0, Some((60, 127, 1))).unwrap();
        let target = project
            .tracks()
            .iter()
            .find(|track| track.instrument().is_some())
            .unwrap()
            .id();
        oracle
            .prepare_computer_keyboard(&project, target, Arc::clone(&input))
            .unwrap();
    } else {
        oracle
            .try_apply_action(hex_engine::PlaybackAction::Transport(PlaybackCommand::Play))
            .unwrap();
    }
    let mut expected = [[0.0; 2]; 8];
    oracle.render(&mut expected).unwrap();
    let compile = |metadata| {
        let mut runtime = compile(&project, metadata, &store);
        if keyboard {
            let target = project
                .tracks()
                .iter()
                .find(|track| track.instrument().is_some())
                .unwrap()
                .id();
            runtime
                .prepare_computer_keyboard(&project, target, Arc::clone(&input))
                .unwrap();
        }
        runtime
    };
    let wav = stream_fixture::Wav::with_frames(frames as u32);
    let definition = wav.definition(asset, 11);
    let metadata = definition.metadata.clone();
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 3,
    };
    let (mut control, mut data, errors, mut retirement) = anchored();
    control.set_audio_diagnostics(AudioDiagnosticsFlags::TRANSPORT);
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    for (extents, metadata_bytes) in [(usize::MAX, 4096), (3, 1)] {
        let mut refused = false;
        let counted = allocation_counter::measure(|| {
            refused = control
                .configure_ordinary_streaming_on_control(
                    crate::AudioCandidateDomainReservation {
                        max_retained_data_bytes: 8 * 1024 * 1024,
                        max_construction_peak_data_bytes: 8 * 1024 * 1024,
                    },
                    extents,
                    metadata_bytes,
                )
                .is_err();
        });
        assert!(refused);
        assert_eq!(
            (
                counted.count_total,
                counted.bytes_total,
                counted.count_current,
                counted.bytes_current
            ),
            (0, 0, 0, 0)
        );
        assert!(
            !control.candidate_root.domains_configured(),
            "oversized refusal must precede allocation and Root mutation"
        );
    }
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            3,
            4096,
        )
        .unwrap();
    let refused = control
        .publish_with_admission_and_source_on_control(
            compile(metadata.clone()),
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .err()
        .unwrap();
    assert!(matches!(refused, AdmittedPublishError::Publication(_)));
    assert_eq!(control.submitted_revision(), 0);
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(0));
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair(definition),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .unwrap_or_else(|_| panic!("source registration"));
    assert!(control.audio_candidate_domain_is_sealed(domain));
    assert!(
        !control.audio_candidate_domain_endpoint_is_installed(domain),
        "catalog sealing must not stand in for callback delivery"
    );
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    assert!(control.audio_candidate_domain_endpoint_is_installed(domain));
    let mut revision = control
        .publish_with_admission_and_source_on_control(
            compile(metadata.clone()),
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("ordinary publication"));
    let mut play = if keyboard {
        0
    } else {
        control.command_with_ticket(PlaybackCommand::Play).unwrap()
    };
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    assert_eq!(
        control.status.applied_revision.load(Acquire),
        0,
        "no graph installation before an exact render window"
    );
    assert_eq!(control.status.performance_frame.load(Acquire), 0);
    if !keyboard && !sampler {
        // The queue cut has passed; this start races the faulting callback.
        let stale = control
            .command_with_ticket(PlaybackCommand::PlayFrom(2))
            .unwrap();
        data.owner_mut().unwrap().run(|callback, _| {
            assert_eq!(callback.custody.stream_pending_play(), Some(play));
            callback.report_render_fault(Some(&Invalid("injected buffered failure")), 0);
        });
        assert_eq!(
            control.status.rejected_action(),
            Some((play, PlaybackActionRejection::OutputFailed))
        );
        assert_eq!(control.status.recovery_position(), 0);
        data.owner_mut()
            .unwrap()
            .run(|callback, _| callback.begin_block());
        assert_eq!(
            control.status.rejected_action(),
            Some((stale, PlaybackActionRejection::OutputFailed))
        );
        assert_eq!(control.status.recovery_position(), 0);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut output = loop {
        let output = measured_block(&mut data);
        if control.status.applied_revision.load(Acquire) == revision {
            break output;
        }
        assert_eq!(output, [[0.0; 2]; 8]);
        assert_eq!(control.status.performance_frame.load(Acquire), 0);
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    };
    if !keyboard && !sampler {
        // The pre-fault start failed. A fresh user start is admitted only
        // after this replacement has actually cleared the render fault.
        assert!(!control.status.render_fault.load(Acquire));
        play = control.command_with_ticket(PlaybackCommand::Play).unwrap();
        loop {
            output = measured_block(&mut data);
            if control.status.playing.load(Acquire) {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }
    assert_eq!(output, expected);
    if stop_restart {
        assert!(
            output.iter().any(|frame| frame[0] > 0.25),
            "sampler must contribute before Stop"
        );
        oracle
            .try_apply_action(hex_engine::PlaybackAction::Transport(PlaybackCommand::Stop))
            .unwrap();
        control.stop();
        assert_eq!(measured_block(&mut data), [[0.0; 2]; 8]);
        assert_eq!(control.status.position.load(Acquire), 0);
        assert_eq!(control.status.performance_frame.load(Acquire), 0);
        assert!(!control.status.playing.load(Acquire));
        oracle
            .try_apply_action(hex_engine::PlaybackAction::Transport(PlaybackCommand::Play))
            .unwrap();
        oracle.render(&mut expected).unwrap();
        let restarted = control.command_with_ticket(PlaybackCommand::Play).unwrap();
        let output = measured_block(&mut data);
        assert_eq!(output, expected);
        assert_eq!(
            control.status.stream_applied_command_prefix.load(Acquire),
            restarted
        );
        play = restarted;
    }
    if !keyboard {
        assert!(std::iter::from_fn(|| control.take_audio_diagnostic()).any(|event|
            matches!(event.kind, AudioDiagnosticKind::CommandDequeued { ticket, action: PlaybackAction::Transport(PlaybackCommand::Play), .. } if ticket == play)));
    }

    if sampler {
        assert!(control.outstanding_device_resource_leases() > 0);
    }
    assert_eq!(
        control.status.position.load(Acquire),
        if keyboard { 0 } else { 8 }
    );
    assert_eq!(
        control.status.performance_frame.load(Acquire),
        if keyboard { 0 } else { 8 }
    );
    assert_eq!(
        control.status.stream_applied_command_prefix.load(Acquire),
        play
    );
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(1));
    if keyboard {
        oracle
            .try_apply_action(hex_engine::PlaybackAction::Transport(PlaybackCommand::Play))
            .unwrap();
        oracle.render(&mut expected).unwrap();
        let play = control.command_with_ticket(PlaybackCommand::Play).unwrap();
        let actual = loop {
            let output = measured_block(&mut data);
            if control.status.performance_frame.load(Acquire) == 8 {
                break output;
            }
            assert_eq!(control.status.performance_frame.load(Acquire), 0);
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        };
        assert_eq!(actual, expected);
        assert_eq!(
            control.status.stream_applied_command_prefix.load(Acquire),
            play
        );
    }
    if let Some(clip) = session_clip {
        let action = hex_engine::SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: hex_engine::LaunchQuantization::Immediate,
        };
        oracle
            .try_apply_action(hex_engine::PlaybackAction::Session(action))
            .unwrap();
        oracle.render(&mut expected).unwrap();
        let ticket = control.session_command_with_ticket(action).unwrap();
        assert_eq!(measured_block(&mut data), expected);
        assert_eq!(
            control.status.stream_applied_command_prefix.load(Acquire),
            ticket
        );
        let mut resident_successor = Playback::try_from_prepared_with_device_resources(
            Arc::clone(&oracle_revision),
            &resources,
        )
        .unwrap();
        let target = project
            .tracks()
            .iter()
            .find(|track| track.instrument().is_some())
            .unwrap()
            .id();
        resident_successor
            .prepare_computer_keyboard(&project, target, Arc::clone(&input))
            .unwrap();
        resident_successor
            .try_inherit_runtime_from(&mut oracle)
            .unwrap();
        resident_successor.render(&mut expected).unwrap();
        revision = control
            .publish_with_admission_and_source_on_control(
                compile(metadata.clone()),
                PublicationPolicy::InheritRuntime,
                context,
                |_| Ok::<_, ()>(()),
            )
            .unwrap_or_else(|_| panic!("keyboard source handoff"));
        let output = loop {
            let output = measured_block(&mut data);
            if control.status.applied_revision.load(Acquire) == revision {
                break output;
            }
            assert!(control.status.rejected_revision().is_none());
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        };
        assert_eq!(output, expected);
        assert_eq!(
            control.status.performance_frame.load(Acquire),
            resident_successor.performance_frame()
        );
        control.reclaim();
        assert_eq!(control.unreturned_resident_graphs_on_control(), Some(1));
    }
    if !sampler {
        let seek = control
            .command_with_ticket(PlaybackCommand::PlayFrom(0))
            .unwrap();
        // The eight-frame source has ended at the old playhead. Its output
        // stays silent for the 128-frame seek fade before the target replays.
        let mut outgoing = [[1.0; 2]; 128];
        measured_render(&mut data, &mut outgoing);
        assert_eq!(outgoing, [[0.0; 2]; 128]);
        assert_eq!(
            control.status.stream_applied_command_prefix.load(Acquire),
            play
        );
        let source = if grouped { 0.1875 } else { 0.25 };
        let replay = std::array::from_fn(|i| [source * (i + 1) as f32 / 128.0; 2]);
        assert_eq!(measured_block(&mut data), replay);
        assert_eq!(control.status.position.load(Acquire), 8);
        assert_eq!(
            control.status.stream_applied_command_prefix.load(Acquire),
            seek
        );
    }
    // A compatible scalar generation does not substitute for the actual catalog.
    assert!(
        control
            .publish_with_admission_and_source_on_control(
                compile(wav.definition(asset, 12).metadata),
                PublicationPolicy::InheritRuntime,
                context,
                |_| Ok::<_, ()>(())
            )
            .is_err()
    );
    assert_eq!(control.submitted_revision(), revision);
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(1));
    let fence = control.capture_fresh_runtime_fence().unwrap();
    let cancelled = control
        .publish_with_admission_and_source_on_control(
            compile(metadata.clone()),
            PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
            hex_engine::AudioSourceContext {
                editor_revision: context.editor_revision + 1,
                ..context
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("fresh publication"));
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(2));
    assert_eq!(
        control.cancel_fresh_runtime_publication(cancelled),
        FreshRuntimeCancellationResult::Cancelled
    );
    measured_block(&mut data);
    assert_eq!(control.status.applied_revision.load(Acquire), revision);
    assert_eq!(
        control.status.rejected_revision(),
        Some((cancelled, PlaybackHandoffRejection::FreshRuntimeCancelled))
    );
    control.reclaim();
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(1));
    let refused = control.publish_with_admission_and_source_on_control(
        compile(metadata.clone()),
        PublicationPolicy::InheritRuntime,
        context,
        |_| Err::<(), _>("injected admission refusal"),
    );
    assert!(matches!(
        refused,
        Err(AdmittedPublishError::Admission { .. })
    ));
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(1));
    let wrong_context = control
        .publish_with_admission_and_source_on_control(
            compile(metadata.clone()),
            PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: context.project_generation + 1,
                ..context
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("cross-context queue"));
    measured_block(&mut data);
    assert_eq!(control.status.applied_revision.load(Acquire), revision);
    assert_eq!(
        control.status.rejected_revision(),
        Some((wrong_context, PlaybackHandoffRejection::RuntimeFenceChanged))
    );
    control.reclaim();
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(1));
    if !sampler {
        let last_position = control.status.position.load(Acquire);
        data.owner_mut()
            .unwrap()
            .run(|callback, _| callback.report_render_fault(None, last_position));
        let refused = control
            .command_with_ticket(PlaybackCommand::PlayFrom(2))
            .unwrap();
        data.owner_mut()
            .unwrap()
            .run(|callback, _| callback.begin_block());
        assert_eq!(control.status.recovery_position(), 2);
        assert_eq!(
            control.status.rejected_action(),
            Some((refused, PlaybackActionRejection::OutputFailed))
        );
        control.stop();
        assert_eq!(control.status.recovery_position(), 0);
        measured_block(&mut data);
        assert_eq!(control.status.recovery_position(), 0);
        data.owner_mut()
            .unwrap()
            .run(|callback, _| callback.report_render_fault(None, 0));
        let seek = control
            .command_with_ticket(PlaybackCommand::PlayFrom(2))
            .unwrap();
        loop {
            measured_block(&mut data);
            if control.status.stream_applied_command_prefix.load(Acquire) >= seek {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(control.status.recovery_position(), 2);
        assert_eq!(
            control.status.rejected_action(),
            Some((seek, PlaybackActionRejection::OutputFailed))
        );
    }
    if stop_restart {
        let last_position = control.status.position.load(Acquire);
        assert!(last_position > 0);
        let allocations = allocation_counter::measure(|| {
            data.owner_mut()
                .unwrap()
                .run(|callback, _| callback.report_render_fault(None, last_position));
        });
        assert_eq!(
            (
                allocations.count_total,
                allocations.bytes_total,
                allocations.count_current,
                allocations.bytes_current,
            ),
            (0, 0, 0, 0)
        );
        assert_eq!(control.status.position.load(Acquire), 0);
        assert_eq!(control.status.recovery_position(), last_position);
        assert!(!control.status.playing.load(Acquire));
        let seek = control
            .command_with_ticket(PlaybackCommand::Seek(12))
            .unwrap();
        measured_block(&mut data);
        assert_eq!(
            control.status.rejected_action().map(|(ticket, _)| ticket),
            Some(seek)
        );
        assert_eq!(control.status.recovery_position(), last_position);
        control.stop();
        assert_eq!(control.status.recovery_position(), 0);
        measured_block(&mut data);
        assert_eq!(control.status.recovery_position(), 0);
    }
    if !sampler {
        control.reclaim();
        let restored = control
            .publish_with_admission_and_source_on_control(
                compile(metadata.clone()),
                PublicationPolicy::InstallFreshRuntime,
                context,
                |_| Ok::<_, ()>(()),
            )
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while control.status.applied_revision.load(Acquire) != restored {
            measured_block(&mut data);
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        let cursor = control.status.recovery_position();
        let pending = control
            .command_with_ticket(PlaybackCommand::PlayFrom(1))
            .unwrap();
        data.owner_mut().unwrap().run(|callback, _| {
            callback.begin_block();
            assert!(callback.stream_action_pending());
        });
        let measured = allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|callback, _| {
                callback.report_render_fault(Some(&Invalid("injected render failure")), cursor);
            });
        });
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0)
        );
        assert_eq!(control.status.recovery_position(), cursor);
        assert_eq!(
            control.status.rejected_action(),
            Some((pending, PlaybackActionRejection::OutputFailed))
        );
    }
    if !sampler {
        control.reclaim();
        let restored = control
            .publish_with_admission_and_source_on_control(
                compile(metadata.clone()),
                PublicationPolicy::InstallFreshRuntime,
                context,
                |_| Ok::<_, ()>(()),
            )
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while control.status.applied_revision.load(Acquire) != restored {
            measured_block(&mut data);
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        let cursor = control.status.recovery_position();
        let pending = control
            .command_with_ticket(PlaybackCommand::PlayFrom(1))
            .unwrap();
        data.owner_mut()
            .unwrap()
            .run(|callback, _| callback.begin_block());
        control.status.device_fault.store(true, Release);
        assert_eq!(measured_block(&mut data), [[0.0; 2]; 8]);
        assert_eq!(control.status.recovery_position(), cursor);
        assert_eq!(
            control.status.rejected_action(),
            Some((pending, PlaybackActionRejection::OutputFailed))
        );
    }
    assert!(control.retire_audio_candidate_domain(domain));
    assert!(
        !control.audio_candidate_domain_endpoint_is_installed(domain),
        "retiring domains must not authorize a new association"
    );
    for _ in 0..3 {
        control.reclaim();
    }
    assert!(
        control.recover_audio_candidate_domain(domain).is_none(),
        "the active graph still holds the actual source association"
    );
    control.request_shutdown();
    loop {
        measured_block(&mut data);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(0));
    assert!(!control.audio_candidate_domain_endpoint_is_installed(domain));
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
}

#[test]
fn callback_stream_projection_is_allocation_free_for_both_runtime_kinds() {
    let frames = 8192;
    let mut snapshot = super::readiness::project_with_frames(frames).snapshot();
    snapshot.loop_region = Some(hex_project::LoopRegion::new(3840, 4224, true).unwrap());
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let asset = project.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::with_frames(frames as u32);
    let definition = wav.definition(asset, 11);
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 3,
    };
    let mut ordinary = compile(
        &project,
        definition.metadata.clone(),
        &ResidentDeviceAssets::default(),
    );
    ordinary.apply(PlaybackCommand::PlayFrom(4160));
    let mut owner =
        stream_fixture::owner_sources(&project, vec![definition.metadata], Some(context));
    let _limits = reservation(&mut owner);
    let (mut constructor, _anchors) = owner.split_constructor_on_control().ok().unwrap();
    constructor
        .apply_action(hex_engine::PlaybackAction::Transport(
            PlaybackCommand::PlayFrom(4160),
        ))
        .unwrap();
    let mut ordinary_extents = Vec::with_capacity(32);
    let mut ordinary_result = None;
    let ordinary_allocations = allocation_counter::measure(|| {
        ordinary_result = Some(
            ordinary
                .stream_playback(context)
                .visit_current_stream_quantum_at(128, 256, None, &mut |extent| {
                    ordinary_extents.push(extent);
                    Ok(())
                }),
        );
    });
    let mut constructor_extents = Vec::with_capacity(32);
    let mut constructor_result = None;
    let constructor_allocations = allocation_counter::measure(|| {
        constructor_result = Some(
            constructor
                .stream_playback()
                .visit_current_stream_quantum_at(128, 256, None, &mut |extent| {
                    constructor_extents.push(extent);
                    Ok(())
                }),
        );
    });
    for allocations in [ordinary_allocations, constructor_allocations] {
        assert_eq!(
            (
                allocations.count_total,
                allocations.bytes_total,
                allocations.count_current,
                allocations.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    assert_eq!(ordinary_result, Some(Ok(256)));
    assert_eq!(constructor_result, Some(Ok(256)));
    assert_eq!(ordinary_extents, constructor_extents);
    assert!(ordinary_extents.iter().any(|extent| extent.page_index == 0));
    assert!(ordinary_extents.iter().any(|extent| extent.page_index == 1));
    let mut ordinary_failure = None;
    let allocation = allocation_counter::measure(|| {
        ordinary_failure = Some(
            ordinary
                .stream_playback(context)
                .visit_current_stream_quantum_at(128, 256, None, &mut |_| {
                    Err(hex_engine::Invalid("visitor full"))
                }),
        );
    });
    assert_eq!(
        (
            allocation.count_total,
            allocation.bytes_total,
            allocation.count_current,
            allocation.bytes_current
        ),
        (0, 0, 0, 0)
    );
    let mut constructor_failure = None;
    let allocation = allocation_counter::measure(|| {
        constructor_failure = Some(
            constructor
                .stream_playback()
                .visit_current_stream_quantum_at(128, 256, None, &mut |_| {
                    Err(hex_engine::Invalid("visitor full"))
                }),
        );
    });
    assert_eq!(
        (
            allocation.count_total,
            allocation.bytes_total,
            allocation.count_current,
            allocation.bytes_current
        ),
        (0, 0, 0, 0)
    );
    let expected = Some(Err(
        hex_engine::playback::StreamQuantumProjectionError::Visitor(hex_engine::Invalid(
            "visitor full",
        )),
    ));
    assert_eq!(ordinary_failure, expected);
    assert_eq!(constructor_failure, expected);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn file_tempo_cut_requests_future_page_and_missing_it_keeps_playing() {
    use hex_project::{Command, Editor, Tempo};

    let _serial = serial();
    let frames = 16_384;
    let mut editor = Editor::new(super::readiness::project_with_frames(frames), 8).unwrap();
    let track = editor.project().tracks()[0].id();
    let asset = editor.project().assets().next().unwrap().id();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 6000,
            end: 6300,
            enabled: true,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Effect,
                hex_engine::DeviceTypeId::from_static("hex.limiter"),
            )
            .unwrap(),
        }))
        .unwrap();
    let wav = stream_fixture::Wav::with_samples(frames.try_into().unwrap(), |_| 8192);
    let definition = wav.definition(asset, 11);
    // The old loop reads page 1 and may prefetch page 2. The retimed
    // cut lands on page 3, outside that ordinary next-page lookahead.
    let page_key = hex_stream::PageKey {
        source: definition.metadata.key(),
        page_index: 3,
    };
    let (gate, entered, release) = hex_stream::test_support::PageGate::new(page_key);
    let store = ResidentDeviceAssets::default();
    let old = compile(editor.project(), definition.metadata.clone(), &store);
    editor
        .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
            tempo: Tempo::new(60_000_000).unwrap(),
        }))
        .unwrap();
    let (successor, resources) =
        compile_with_resources(editor.project(), vec![definition.metadata.clone()], &store);
    let previous = Arc::clone(old.prepared_revision().unwrap());
    let candidate = Arc::clone(successor.prepared_revision().unwrap());
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            3,
            4096,
        )
        .unwrap();
    let domain = control
        .begin_audio_candidate_domain_preparation_with_gate(
            hex_stream::StreamConfig::with_pool_pages(8),
            vec![definition],
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
            gate,
        )
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while control
        .poll_audio_candidate_domain_preparation(domain)
        .unwrap()
        != crate::AudioCandidateDomainPreparationProgress::Ready
    {
        assert!(std::time::Instant::now() < deadline, "waiting for catalog");
        std::thread::yield_now();
    }
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 3,
    };
    let applied = control
        .publish_with_admission_and_source_on_control(
            old,
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("old file graph admission"));
    let mut out = [[0.0; 2]; 16];
    while control.status.applied_revision.load(Acquire) != applied {
        measured_render(&mut data, &mut out);
        assert!(
            std::time::Instant::now() < deadline,
            "waiting for original graph"
        );
    }
    control.command(PlaybackCommand::PlayFrom(6180)).unwrap();
    while control.status.performance_frame.load(Acquire) == 0 {
        measured_render(&mut data, &mut out);
        assert!(std::time::Instant::now() < deadline, "waiting for old page");
        std::thread::yield_now();
    }
    let performance = control.status.performance_frame.load(Acquire);
    let due = performance + 300;
    let cut = control
        .prepare_fenced_tempo_anchor(
            applied,
            context.project_generation,
            Arc::clone(&previous),
            Arc::clone(&candidate),
            due,
        )
        .unwrap()
        .unwrap();
    let edit_context = hex_engine::AudioSourceContext {
        editor_revision: 4,
        ..context
    };
    let submitted = control
        .publish_tempo_cut_with_admission_on_control(successor, cut, edit_context, |_| {
            Ok::<_, ()>(())
        })
        .unwrap_or_else(|_| panic!("file tempo cut admission"));
    measured_render(&mut data, &mut out);
    entered
        .recv_timeout(std::time::Duration::from_millis(250))
        .expect("the cold successor page must be requested before the cut");
    assert_eq!(
        control.status.performance_frame.load(Acquire),
        performance + 16
    );
    assert_eq!(control.status.applied_revision.load(Acquire), applied);
    let receipt = control.fresh_runtime_receipt(submitted).unwrap();
    for index in 1..=21 {
        measured_render(&mut data, &mut out);
        assert_eq!(
            control.status.performance_frame.load(Acquire),
            performance + (index + 1) * 16
        );
        assert_eq!(control.status.applied_revision.load(Acquire), applied);
    }
    assert_eq!(
        receipt.state(),
        PublicationReceiptState::Refused(PlaybackHandoffRejection::TempoCutMissed)
    );
    assert!(control.status.playing.load(Acquire));
    assert!(out.iter().flatten().all(|sample| *sample > 0.20));
    release.send(()).unwrap();
    drop(receipt);
    control.reclaim();
    let retry_due = control.status.performance_frame.load(Acquire) + 300;
    let retry_cut = control
        .reprepare_missed_tempo_cut(submitted, edit_context, &previous, &candidate, retry_due)
        .unwrap()
        .unwrap();
    let retry_playback =
        Playback::try_from_prepared_with_device_resources(candidate, &resources).unwrap();
    let retry = control
        .publish_tempo_cut_with_admission_on_control(
            retry_playback,
            retry_cut,
            edit_context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("retry file tempo cut admission"));
    loop {
        measured_render(&mut data, &mut out[..1]);
        let mut protected = false;
        data.owner_mut().unwrap().run(|callback, _| {
            let (deferred_slot, domain_pages) = callback.custody.deferred_and_domain_pages_mut();
            protected = deferred_slot
                .and_then(|deferred| deferred.ordinary())
                .and_then(|next| next.streams.as_ref())
                .is_some_and(|streams| {
                    streams.test_domain_protected(domain_pages, page_key.source.into())
                })
        });
        if protected {
            break;
        }
        assert!(control.status.performance_frame.load(Acquire) < retry_due);
        assert!(
            std::time::Instant::now() < deadline,
            "retry never prepared its page"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    loop {
        measured_render(&mut data, &mut out);
        if control.status.performance_frame.load(Acquire) > retry_due {
            assert_eq!(
                control.status.applied_revision.load(Acquire),
                retry,
                "rejected revision: {:?}",
                control.status.rejected_revision()
            );
            assert!(out.iter().flatten().all(|sample| *sample > 0.20));
            break;
        }
        assert_eq!(control.status.applied_revision.load(Acquire), applied);
        assert!(
            std::time::Instant::now() < deadline,
            "waiting for the retry cut"
        );
    }

    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    loop {
        measured_render(&mut data, &mut out);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "waiting for page worker retirement"
        );
        std::thread::yield_now();
    }
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
}

#[test]
fn ordinary_pending_replacement_yields_small_pool_to_the_current_stream() {
    pending_replacement_case(true, false, None, (false, false), false, false, false);
}

#[test]
fn ordinary_short_one_shot_replacement_at_device_cadence() {
    pending_replacement_case(false, false, None, (false, false), false, false, false);
}

#[test]
fn fenced_retained_restart_waits_for_missing_pages_without_displacing_current_audio() {
    pending_replacement_case(false, true, None, (false, false), false, false, false);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn ordinary_loop_seek_keeps_resident_destination_while_prefetching() {
    pending_replacement_case(
        true,
        false,
        Some(false),
        (false, false),
        false,
        false,
        false,
    );
    pending_replacement_case(true, false, Some(true), (false, false), false, false, false);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn ordinary_pending_replacement_preserves_resident_loop_page_in_same_callback() {
    pending_replacement_case(true, false, None, (true, false), false, false, false);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn ordinary_pending_replacement_preserves_resident_loop_pages_in_long_callback() {
    crate::candidate_window_probe::begin();
    pending_replacement_case(true, false, None, (true, true), false, false, false);
    let (_, _, smallest) = crate::candidate_window_probe::finish().unwrap();
    assert_eq!(
        smallest, 1,
        "candidate must actually try a one-frame window"
    );
}

#[cfg(feature = "stream-test-support")]
#[test]
fn oversized_current_demand_refuses_successor_after_bounded_attempts() {
    pending_replacement_case(false, false, None, (false, false), true, false, false);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn quantized_streamed_handoff_releases_old_page_before_new_suffix() {
    pending_replacement_case(true, false, None, (false, false), false, true, false);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn ordinary_candidate_retries_smaller_window_at_two_page_boundary() {
    crate::candidate_window_probe::begin();
    pending_replacement_case(true, false, None, (false, false), false, false, true);
    let (failed, next, _) = crate::candidate_window_probe::finish().unwrap();
    assert_eq!((failed, next), (256, 128));
}

fn pending_replacement_case(
    looping: bool,
    retained_restart: bool,
    lookahead: Option<bool>,
    (_short_loop, _long_callback): (bool, bool),
    _oversized: bool,
    _quantized: bool,
    _cross_page: bool,
) {
    use hex_project::{Command, Created, Editor};

    let _serial = serial();
    let frames = (hex_engine::STREAM_PAGE_FRAMES
        * if _oversized {
            32
        } else if lookahead == Some(true) {
            3
        } else {
            2
        }) as u64;
    let mut snapshot = super::readiness::project_with_frames(frames).snapshot();
    if looping {
        snapshot.loop_region = Some(if _quantized {
            hex_project::LoopRegion::new(3840, 6004, true).unwrap()
        } else if lookahead.is_some() {
            hex_project::LoopRegion::new(3840, 6272, true).unwrap()
        } else if _short_loop {
            hex_project::LoopRegion::new(3840, 4224, true).unwrap()
        } else {
            hex_project::LoopRegion::new(0, frames, true).unwrap()
        });
    }
    let original = hex_project::Project::from_snapshot(snapshot).unwrap();
    let a_track = original.tracks()[0].id();
    let a_asset = original.assets().next().unwrap().id();
    let mut editor = Editor::new(original, 16).unwrap();
    let receiver = if retained_restart {
        let Created::Track(receiver) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "receiver".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: hex_project::default_instrument_state().unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("receiver")
        };
        let source = editor
            .project()
            .track(receiver)
            .unwrap()
            .source_id()
            .unwrap();
        let Created::Track(peer) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "peer".into(),
            }))
            .unwrap()
        else {
            panic!("peer")
        };
        editor
            .execute(Command::from(hex_project::DeviceCommand::BindTrackSource {
                track: peer,
                source: Some(source),
            }))
            .unwrap();
        Some(receiver)
    } else {
        None
    };
    let Created::Track(b_track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "replacement".into(),
        }))
        .unwrap()
    else {
        panic!("replacement track")
    };
    let Created::Asset(b_asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "replacement.wav".into(),
            sample_rate: 48_000,
            frames: if _quantized { frames * 2 } else { frames },
        }))
        .unwrap()
    else {
        panic!("replacement asset")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track: b_track,
            asset: b_asset,
            start: 0,
            duration: frames,
            source_offset: if _quantized { 2192 } else { 0 },
            source_length: frames,
            looping: false,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::Mute {
            track: b_track,
            muted: true,
        }))
        .unwrap();
    let a_project = editor.project().clone();
    editor
        .execute(Command::from(hex_project::TrackCommand::Mute {
            track: a_track,
            muted: true,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::Mute {
            track: b_track,
            muted: false,
        }))
        .unwrap();
    let b_project = if let Some(receiver) = receiver {
        let mut snapshot = editor.project().snapshot();
        snapshot.retained_source_paths.push(receiver.value());
        hex_project::Project::from_snapshot(snapshot).unwrap()
    } else {
        editor.project().clone()
    };
    let a_wav = stream_fixture::Wav::with_frames(frames.try_into().unwrap());
    let b_wav = stream_fixture::Wav::with_samples(
        (if _quantized { frames * 2 } else { frames })
            .try_into()
            .unwrap(),
        |_| 16_384,
    );
    let a_definition = a_wav.definition(a_asset, 11);
    let b_definition = b_wav.definition(b_asset, 11);
    #[cfg(feature = "stream-test-support")]
    let a_key = a_definition.metadata.key();
    #[cfg(feature = "stream-test-support")]
    let b_key = b_definition.metadata.key();
    let metadata = vec![a_definition.metadata.clone(), b_definition.metadata.clone()];
    let store = ResidentDeviceAssets::default();
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 3,
    };
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            2,
            4096,
        )
        .unwrap();
    #[cfg(feature = "stream-test-support")]
    let (pair, prefetch_gate) = if lookahead == Some(true) {
        let (gate, entered, release) =
            hex_stream::test_support::PageGate::new(hex_stream::PageKey {
                source: a_key,
                page_index: 2,
            });
        let mut runtime = hex_stream::StreamRuntime::new_with_page_gate(
            hex_stream::StreamConfig::with_pool_pages(3),
            vec![a_definition, b_definition],
            gate,
        )
        .unwrap();
        runtime
            .wait_until_ready(std::time::Duration::from_secs(2))
            .unwrap();
        (runtime.split().ok().unwrap(), Some((entered, release)))
    } else {
        (
            stream_fixture::pair_with_pool(
                vec![a_definition, b_definition],
                if _quantized { 4 } else { 3 },
            ),
            None,
        )
    };
    #[cfg(not(feature = "stream-test-support"))]
    let pair = stream_fixture::pair_with_pool(vec![a_definition, b_definition], 3);
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            pair,
            hex_stream::StreamReadinessReservation {
                extents_per_role: 2,
            },
        )
        .unwrap_or_else(|_| panic!("source registration"));
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let a_revision = control
        .publish_with_admission_and_source_on_control(
            compile_sources(&a_project, metadata.clone(), &store),
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("original publication"));
    control.command(PlaybackCommand::Play).unwrap();
    let mut warmup = [[0.0; 2]; 1024];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while control.status.position.load(Acquire) < hex_engine::STREAM_PAGE_FRAMES as u64 {
        measured_render(&mut data, &mut warmup);
        let committed = if control.status.stream_buffering.load(Acquire) {
            usize::try_from(control.status.stream_committed_frames.load(Acquire)).unwrap()
        } else {
            warmup.len()
        };
        assert!(committed <= warmup.len());
        for (index, frame) in warmup.iter().enumerate() {
            assert_eq!(*frame, [if index < committed { 0.25 } else { 0.0 }; 2]);
        }
        assert!(control.status.rejected_revision().is_none());
        assert!(
            std::time::Instant::now() < deadline,
            "initial page readiness"
        );
        std::thread::yield_now();
    }
    assert_eq!(control.status.applied_revision.load(Acquire), a_revision);
    assert_eq!(
        control.status.position.load(Acquire),
        hex_engine::STREAM_PAGE_FRAMES as u64
    );
    let mut output = [warmup[warmup.len() - 1]; 256];

    #[cfg(feature = "stream-test-support")]
    if _oversized {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while control.status.position.load(Acquire) == 4096 {
            measured_render(&mut data, &mut output[..64]);
            assert!(
                std::time::Instant::now() < deadline,
                "warm oversized boundary"
            );
            std::thread::yield_now();
        }
    }

    #[cfg(feature = "stream-test-support")]
    if _quantized {
        // Keep old A0/A1 and new B1 resident, with B2 already decoded but
        // still queued. Old A0/A1 pins must be released at the actual swap so
        // the new graph can consume B2 in the same callback.
        // Arrive at the split after the 128-frame target fade. The prefix
        // then measures only the loop seam before the new graph takes over.
        let seek = control
            .command_with_ticket(PlaybackCommand::Seek(5869))
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while control.status.stream_applied_command_prefix.load(Acquire) != seek
            || control.status.position.load(Acquire) != 5997
        {
            measured_render(&mut data, &mut output[..1]);
            assert!(
                std::time::Instant::now() < deadline,
                "warm quantized old page"
            );
            std::thread::yield_now();
        }
        let first = hex_engine::StreamResourceExtent {
            source: b_key.into(),
            page_index: 1,
            start: hex_engine::STREAM_PAGE_FRAMES - 2,
            end: hex_engine::STREAM_PAGE_FRAMES,
        };
        let mut stamp = None;
        data.owner_mut().unwrap().run(|c, _| {
            let (active_slot, domain_pages) = c.custody.active_and_domain_pages_mut();
            let Some(ActivePublication::Ordinary(active)) = active_slot else {
                panic!("active graph")
            };
            let (loan, epoch) = active
                .streams
                .as_ref()
                .unwrap()
                .test_loan_for(domain_pages, first.source)
                .unwrap();
            *epoch += 1;
            let value = hex_stream::ReadinessStamp {
                request_epoch: *epoch,
                artifact: hex_stream::ReadinessArtifact::Ordinary {
                    publication: a_revision,
                },
                project_generation: context.project_generation,
                editor_revision: context.editor_revision,
                device_epoch: 1,
                device_rate: 48_000,
                predecessor: None,
                admitted_command_prefix: 0,
                window: hex_engine::StreamChunkWindow {
                    performance_frame: 0,
                    arrangement_frame: 0,
                    route_generation: 0,
                    frames: 2,
                },
            };
            loan.submit_resources(hex_stream::ProtectionRole::Candidate, value, &[first])
                .unwrap();
            stamp = Some(value);
        });
        let stamp = stamp.unwrap();
        loop {
            let mut ready = false;
            data.owner_mut().unwrap().run(|c, _| {
                let (active_slot, domain_pages) = c.custody.active_and_domain_pages_mut();
                let Some(ActivePublication::Ordinary(active)) = active_slot else {
                    panic!("active graph")
                };
                let (loan, _) = active
                    .streams
                    .as_ref()
                    .unwrap()
                    .test_loan_for(domain_pages, first.source)
                    .unwrap();
                ready = loan
                    .service(hex_stream::ProtectionRole::Candidate, stamp, 1, 1)
                    .unwrap()
                    == hex_stream::ReadinessProgress::InstalledProtected;
            });
            if ready {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "warm new first page");
            std::thread::yield_now();
        }
        data.owner_mut().unwrap().run(|c, _| {
            let (active_slot, domain_pages) = c.custody.active_and_domain_pages_mut();
            let Some(ActivePublication::Ordinary(active)) = active_slot else {
                panic!("active graph")
            };
            let (loan, _) = active
                .streams
                .as_ref()
                .unwrap()
                .test_loan_for(domain_pages, first.source)
                .unwrap();
            loan.test_prefetch_audio_page(b_key, 2);
        });
        loop {
            let mut ready = false;
            data.owner_mut().unwrap().run(|c, _| {
                let (active_slot, domain_pages) = c.custody.active_and_domain_pages_mut();
                let Some(ActivePublication::Ordinary(active)) = active_slot else {
                    panic!("active graph")
                };
                let (loan, _) = active
                    .streams
                    .as_ref()
                    .unwrap()
                    .test_loan_for(domain_pages, first.source)
                    .unwrap();
                ready = loan.test_ready_page(hex_stream::ResourcePageKey {
                    source: b_key.into(),
                    page_index: 2,
                });
            });
            if ready {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "queue new second page"
            );
            std::thread::yield_now();
        }
        data.owner_mut().unwrap().run(|c, _| {
            let (active_slot, domain_pages) = c.custody.active_and_domain_pages_mut();
            let Some(ActivePublication::Ordinary(active)) = active_slot else {
                panic!("active graph")
            };
            let (loan, _) = active
                .streams
                .as_ref()
                .unwrap()
                .test_loan_for(domain_pages, first.source)
                .unwrap();
            assert!(loan.cancel(hex_stream::ProtectionRole::Candidate, stamp.request_epoch));
        });
        data.owner_mut().unwrap().run(|c, _| {
            let (active_slot, domain_pages) = c.custody.active_and_domain_pages_mut();
            let Some(ActivePublication::Ordinary(active)) = active_slot else {
                panic!("active graph")
            };
            let streams = active.streams.as_ref().unwrap();
            for extent in [
                hex_engine::StreamResourceExtent {
                    source: a_key.into(),
                    page_index: 0,
                    start: 3840,
                    end: 3841,
                },
                hex_engine::StreamResourceExtent {
                    source: a_key.into(),
                    page_index: 1,
                    start: 1904,
                    end: 1905,
                },
                first,
            ] {
                assert!(
                    streams.test_has_extent(domain_pages, extent),
                    "fixture page missing: {extent:?}"
                );
            }
        });
    }

    #[cfg(feature = "stream-test-support")]
    if let Some(long_source) = lookahead {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while control.status.position.load(Acquire) == 4096 {
            measured_render(&mut data, &mut output);
            assert!(std::time::Instant::now() < deadline, "warm A1");
            std::thread::yield_now();
        }
        assert_eq!(control.status.position.load(Acquire), 4352);
        control.command(PlaybackCommand::Seek(3712)).unwrap();
        while control.status.position.load(Acquire) != 3968 {
            measured_render(&mut data, &mut output[..128]);
            assert!(std::time::Instant::now() < deadline, "restore A0");
            std::thread::yield_now();
        }
        let mut cached = [false; 2];
        data.owner_mut().unwrap().run(|c, _| {
            let (active_slot, domain_pages) = c.custody.active_and_domain_pages_mut();
            if let Some(ActivePublication::Ordinary(active)) = active_slot
                && let Some(streams) = active.streams.as_ref()
            {
                for (page_index, result) in cached.iter_mut().enumerate() {
                    *result = streams.test_has_extent(
                        domain_pages,
                        hex_engine::StreamResourceExtent {
                            source: a_key.into(),
                            page_index: page_index as u64,
                            start: 0,
                            end: 1,
                        },
                    );
                }
            }
        });
        assert_eq!(cached, [true; 2], "A0 and A1 must be resident before seek");
        let seek = control
            .command_with_ticket(PlaybackCommand::Seek(6208))
            .unwrap();
        measured_render(&mut data, &mut output[..128]);
        assert!(!control.status.stream_buffering.load(Acquire));
        for (index, frame) in output[..128].iter().enumerate() {
            assert_eq!(*frame, [0.25 * (127 - index) as f32 / 128.0; 2]);
        }
        measured_render(&mut data, &mut output[..32]);
        assert_eq!(
            control.status.stream_applied_command_prefix.load(Acquire),
            seek
        );
        assert!(!control.status.stream_buffering.load(Acquire));
        assert_eq!(control.status.position.load(Acquire), 6240);
        for (index, frame) in output[..32].iter().enumerate() {
            let seam = (63 - index) as f32 / 127.0;
            let seek_gain = (index + 1) as f32 / 128.0;
            assert_eq!(*frame, [0.25 * seam * seek_gain; 2]);
        }
        if long_source {
            let (entered, release) = prefetch_gate.expect("prefetch gate");
            entered
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("prefetch entered");
            release.send(()).expect("release prefetch");
            let ready_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                let mut ready = false;
                data.owner_mut().unwrap().run(|c, _| {
                    let (active_slot, domain_pages) = c.custody.active_and_domain_pages_mut();
                    if let Some(ActivePublication::Ordinary(active)) = active_slot
                        && let Some(streams) = active.streams.as_ref()
                    {
                        ready = streams.test_ready_page(
                            domain_pages,
                            hex_stream::ResourcePageKey {
                                source: a_key.into(),
                                page_index: 2,
                            },
                        );
                    }
                });
                if ready {
                    break;
                }
                assert!(
                    std::time::Instant::now() < ready_deadline,
                    "prefetch did not become ready"
                );
                std::thread::yield_now();
            }
        }
        measured_render(&mut data, &mut output);
        assert!(
            !control.status.stream_buffering.load(Acquire),
            "resident loop destination was lost, long_source={long_source}"
        );
        assert_eq!(control.status.position.load(Acquire), 4064);
        for (index, frame) in output.iter().enumerate() {
            let expected = if index < 32 {
                0.25 * ((31 - index) as f32 / 127.0)
            } else {
                0.25
            };
            // The target fade continues through the loop wrap.
            let seek_gain = (index + 33).min(128) as f32 / 128.0;
            assert_eq!(*frame, [expected * seek_gain; 2], "loop PCM at {index}");
        }
        for _ in 0..12 {
            let before = control.status.position.load(Acquire);
            measured_render(&mut data, &mut output);
            assert!(
                !control.status.stream_buffering.load(Acquire),
                "loop buffered after lookahead, long_source={long_source}, before={before}"
            );
            let expected_position = 3840 + ((before - 3840 + 256) % (6272 - 3840));
            assert_eq!(control.status.position.load(Acquire), expected_position);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(control.retire_audio_candidate_domain(domain));
        control.request_shutdown();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            measured_render(&mut data, &mut output);
            control.reclaim();
            if let Some(report) = control.recover_audio_candidate_domain(domain) {
                assert!(report.worker_joined && report.accounting_complete);
                break;
            }
            assert!(std::time::Instant::now() < deadline, "source reclamation");
            std::thread::yield_now();
        }
        drop(data);
        drop(errors);
        drop(control);
        finish(&mut retirement);
        return;
    }

    #[cfg(feature = "stream-test-support")]
    let loop_baseline = if _short_loop {
        // Warm A1 and leave its first 64 frames active; A0 remains resident.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while control.status.position.load(Acquire) == 4096 {
            measured_render(&mut data, &mut output[..64]);
            assert!(std::time::Instant::now() < deadline, "warm A1");
            std::thread::yield_now();
        }
        assert_eq!(control.status.position.load(Acquire), 4160);
        let a0 = hex_engine::StreamResourceExtent {
            source: a_key.into(),
            page_index: 0,
            start: 3840,
            end: 3841,
        };
        let mut cached = false;
        data.owner_mut().unwrap().run(|c, _| {
            let (active_slot, domain_pages) = c.custody.active_and_domain_pages_mut();
            if let Some(ActivePublication::Ordinary(active)) = active_slot
                && let Some(streams) = active.streams.as_ref()
            {
                cached = streams.test_has_extent(domain_pages, a0);
            }
        });
        assert!(cached, "loop destination must be resident");
        measured_render(&mut data, &mut output);
        assert!(!control.status.stream_buffering.load(Acquire));
        assert_eq!(control.status.position.load(Acquire), 4032);
        let baseline = output;
        let seek = control
            .command_with_ticket(PlaybackCommand::Seek(4032))
            .unwrap();
        while control.status.stream_applied_command_prefix.load(Acquire) != seek
            || control.status.position.load(Acquire) != 4160
        {
            measured_render(&mut data, &mut output[..64]);
            assert!(std::time::Instant::now() < deadline, "restore A1 boundary");
            std::thread::yield_now();
        }
        let long_baseline = if _long_callback {
            let mut long = [[0.0; 2]; 512];
            measured_render(&mut data, &mut long);
            assert!(!control.status.stream_buffering.load(Acquire));
            assert_eq!(control.status.position.load(Acquire), 3904);
            let seek = control
                .command_with_ticket(PlaybackCommand::Seek(4032))
                .unwrap();
            while control.status.stream_applied_command_prefix.load(Acquire) != seek
                || control.status.position.load(Acquire) != 4160
            {
                measured_render(&mut data, &mut output[..64]);
                assert!(
                    std::time::Instant::now() < deadline,
                    "restore long callback boundary"
                );
                std::thread::yield_now();
            }
            Some(long)
        } else {
            None
        };
        cached = false;
        data.owner_mut().unwrap().run(|c, _| {
            let (active_slot, domain_pages) = c.custody.active_and_domain_pages_mut();
            if let Some(ActivePublication::Ordinary(active)) = active_slot
                && let Some(streams) = active.streams.as_ref()
            {
                cached = streams.test_has_extent(domain_pages, a0);
            }
        });
        assert!(
            cached,
            "loop destination must remain resident before successor"
        );
        Some((baseline, long_baseline))
    } else {
        None
    };
    #[cfg(feature = "stream-test-support")]
    if looping && !retained_restart && !_short_loop && !_quantized {
        let boundary = if _cross_page { 3968 } else { 4096 };
        // Exercise A1 once so it can remain resident after returning to A0.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut previous = output[255];
        let mut recovering = false;
        while control.status.position.load(Acquire) == 4096 {
            previous = output[255];
            recovering = control.status.stream_buffering.load(Acquire);
            measured_render(&mut data, &mut output);
            assert!(
                std::time::Instant::now() < deadline,
                "baseline A1 readiness"
            );
            std::thread::yield_now();
        }
        assert_eq!(control.status.position.load(Acquire), 4352);
        assert_stream_window(&output, 256, previous, recovering, 0.0, |_| 0.25);
        control
            .command(PlaybackCommand::Seek(boundary - 256))
            .unwrap();
        while control.status.position.load(Acquire) != boundary {
            measured_render(&mut data, &mut output[..128]);
            assert!(
                std::time::Instant::now() < deadline,
                "return to A0 boundary"
            );
            std::thread::yield_now();
        }
        let extent = hex_engine::StreamResourceExtent {
            source: a_key.into(),
            page_index: 1,
            start: 0,
            end: 1,
        };
        let mut cached = false;
        data.owner_mut().unwrap().run(|c, _| {
            let (active_slot, domain_pages) = c.custody.active_and_domain_pages_mut();
            if let Some(ActivePublication::Ordinary(active)) = active_slot
                && let Some(streams) = active.streams.as_ref()
            {
                cached = streams.test_has_extent(domain_pages, extent);
            }
        });
        assert!(cached, "A1 must be resident before candidate publication");
        measured_render(&mut data, &mut output);
        assert!(!control.status.stream_buffering.load(Acquire));
        assert_eq!(control.status.position.load(Acquire), boundary + 256);
        assert_eq!(output, [[0.25; 2]; 256], "resident baseline PCM");
        control
            .command(PlaybackCommand::Seek(boundary - 256))
            .unwrap();
        while control.status.position.load(Acquire) != boundary {
            measured_render(&mut data, &mut output[..128]);
            assert!(std::time::Instant::now() < deadline, "restore A0 boundary");
            std::thread::yield_now();
        }
        cached = false;
        data.owner_mut().unwrap().run(|c, _| {
            let (active_slot, domain_pages) = c.custody.active_and_domain_pages_mut();
            if let Some(ActivePublication::Ordinary(active)) = active_slot
                && let Some(streams) = active.streams.as_ref()
            {
                cached = streams.test_has_extent(domain_pages, extent);
            }
        });
        assert!(
            cached,
            "A1 must remain resident for the candidate comparison"
        );
    }

    // The last committed chunk protects A0. The next candidate needs B1, which
    // has never been requested: its first service must return Pending even if
    // the real worker finishes immediately afterward. The current graph then
    // needs A1. A0 + the speculative B1 intent + A1 cannot fit cache capacity 2.
    // Yielding the candidate's exact intent lets the old graph advance instead
    // of turning ordinary disk latency into a readiness refusal.
    let fence = if retained_restart {
        let fence = control
            .request_live_arrangement_edit_fence(7, a_revision)
            .unwrap();
        measured_render(&mut data, &mut output);
        assert_eq!(control.arrangement_edit_playing(fence), Some(true));
        Some(fence)
    } else {
        None
    };
    let mut b_playback = compile_sources(&b_project, metadata, &store);
    if retained_restart {
        assert!(b_playback.request_live_restart());
    }
    let mut policy = fence.map_or(
        PublicationPolicy::InheritRuntime,
        PublicationPolicy::InheritUnderArrangement,
    );
    let mut quantized_prefix = None;
    if _quantized {
        b_playback.apply(PlaybackCommand::PlayFrom(5998));
        // A real route boundary limits initial candidate demand to B1; the
        // next stream chunk needs the queued B2 without changing audible B.
        b_playback
            .try_apply_action(hex_engine::PlaybackAction::Session(
                hex_engine::SessionPlaybackCommand::StopTrack {
                    track: a_track,
                    quantization: hex_engine::LaunchQuantization::ThirtySecond,
                },
            ))
            .unwrap();
        assert_eq!(
            b_playback
                .session_route_status(0)
                .unwrap()
                .pending
                .unwrap()
                .performance_frame,
            6000,
            "candidate route boundary must split its first page from the next",
        );
        let mut prefix = None;
        data.owner_mut().unwrap().run(|c, _| {
            let Some(ActivePublication::Ordinary(active)) = c.custody.active() else {
                panic!("active graph")
            };
            let due = active
                .playback
                .quantized_seek_frame(hex_engine::LaunchQuantization::ThirtySecond)
                .unwrap();
            prefix = Some(usize::try_from(due - active.playback.performance_frame()).unwrap());
        });
        let prefix = prefix.unwrap();
        assert!(
            prefix > 0 && prefix < 16,
            "handoff must be inside the callback"
        );
        quantized_prefix = Some(prefix);
        policy = PublicationPolicy::InstallQuantizedSeekWhenReady {
            fence: control.capture_fresh_runtime_fence().unwrap(),
            quantization: hex_engine::LaunchQuantization::ThirtySecond,
        };
    }
    let b_revision = control
        .publish_with_admission_and_source_on_control(
            b_playback,
            policy,
            hex_engine::AudioSourceContext {
                editor_revision: 4,
                ..context
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("replacement publication"));
    #[cfg(feature = "stream-test-support")]
    if let Some(prefix) = quantized_prefix {
        let mut split = [[0.0; 2]; 16];
        measured_render(&mut data, &mut split);
        assert_eq!(
            control.status.applied_revision.load(Acquire),
            b_revision,
            "pending={} rejection={:?} buffering={} position={} prefix={prefix}",
            control.status.publication_pending.load(Acquire),
            control.status.rejected_revision(),
            control.status.stream_buffering.load(Acquire),
            control.status.position.load(Acquire)
        );
        assert!(!control.status.stream_buffering.load(Acquire));
        for (index, frame) in split[..prefix].iter().enumerate() {
            let remaining = 6004 - (5997 + index);
            assert_eq!(*frame, [0.25 * (remaining - 1) as f32 / 127.0; 2]);
        }
        for (index, frame) in split[prefix..].iter().enumerate() {
            let position = 3840 + ((5998 - 3840 + index) % (6004 - 3840));
            let remaining = 6004 - position;
            let gain = if remaining <= 128 {
                (remaining - 1) as f32 / 127.0
            } else {
                1.0
            };
            assert_eq!(*frame, [0.5 * gain; 2]);
        }
        assert_eq!(
            control.status.position.load(Acquire),
            3840 + ((5998 - 3840 + split.len() - prefix) % (6004 - 3840)) as u64
        );
        assert!(control.retire_audio_candidate_domain(domain));
        control.request_shutdown();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            measured_render(&mut data, &mut output);
            control.reclaim();
            if let Some(report) = control.recover_audio_candidate_domain(domain) {
                assert!(report.worker_joined && report.accounting_complete);
                break;
            }
            assert!(std::time::Instant::now() < deadline, "source reclamation");
            std::thread::yield_now();
        }
        assert_eq!(control.unreturned_resident_graphs_on_control(), Some(0));
        drop(data);
        drop(errors);
        drop(control);
        finish(&mut retirement);
        return;
    }
    #[cfg(not(feature = "stream-test-support"))]
    let _ = quantized_prefix;
    #[cfg(feature = "stream-test-support")]
    if _oversized {
        let mut large = vec![[0.0; 2]; hex_engine::STREAM_PAGE_FRAMES * 2 + 1];
        let mut total_committed = 0;
        let mut previous = output[255];
        for _ in 0..8 {
            let before = control.status.position.load(Acquire);
            let recovering = control.status.stream_buffering.load(Acquire);
            measured_render(&mut data, &mut large);
            let committed = if control.status.stream_buffering.load(Acquire) {
                usize::try_from(control.status.stream_committed_frames.load(Acquire)).unwrap()
            } else {
                large.len()
            };
            assert!(committed <= large.len());
            assert_eq!(
                control.status.position.load(Acquire),
                before + committed as u64
            );
            assert_stream_window(&large, committed, previous, recovering, 0.0, |_| 0.25);
            previous = *large.last().unwrap();
            total_committed += committed;
            std::thread::yield_now();
        }
        assert!(total_committed > 0, "current playback must continue");
        assert_eq!(
            control.status.rejected_revision(),
            Some((b_revision, PlaybackHandoffRejection::StreamedPageCapacity))
        );
        assert!(!control.status.publication_pending.load(Acquire));
        assert!(control.retire_audio_candidate_domain(domain));
        control.request_shutdown();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            measured_render(&mut data, &mut output);
            control.reclaim();
            if let Some(report) = control.recover_audio_candidate_domain(domain) {
                assert!(report.worker_joined && report.accounting_complete);
                break;
            }
            assert!(std::time::Instant::now() < deadline, "source reclamation");
            std::thread::yield_now();
        }
        assert_eq!(control.unreturned_resident_graphs_on_control(), Some(0));
        drop(data);
        drop(errors);
        drop(control);
        finish(&mut retirement);
        return;
    }
    control.set_audio_diagnostics(AudioDiagnosticsFlags::READINESS);
    let mut mute_started = None;
    let mut unmute_started = None;
    let mut render_checked = |control: &mut Control, data: &mut _, output: &mut [Frame; 256]| {
        let before = control.status.position.load(Acquire);
        let performance_before = control.status.performance_frame.load(Acquire);
        let previous = output[255];
        let recovering = control.status.stream_buffering.load(Acquire);
        let previous_revision = control.status.applied_revision.load(Acquire);
        measured_render(data, output);
        let after = control.status.position.load(Acquire);
        let performance_after = control.status.performance_frame.load(Acquire);
        let committed = if control.status.stream_buffering.load(Acquire) {
            usize::try_from(control.status.stream_committed_frames.load(Acquire)).unwrap()
        } else {
            output.len()
        };
        assert!(committed <= output.len());
        assert_eq!(
            performance_after,
            performance_before + committed as u64,
            "performance clock follows audible frames"
        );
        let expected_position = if looping {
            (before + committed as u64) % frames
        } else {
            before + committed as u64
        };
        assert_eq!(after, expected_position, "position follows audible frames");
        let revision = control.status.applied_revision.load(Acquire);
        let expected = if revision == a_revision {
            0.25
        } else {
            assert_eq!(revision, b_revision);
            0.5
        };
        // Page readiness determines when the old track can begin its mute.
        // The new track ramps up only after its own revision is installed.
        while let Some(event) = control.take_audio_diagnostic() {
            if event.revision == b_revision
                && event.kind
                    == (AudioDiagnosticKind::PublicationWaiting {
                        reason: PublicationWaitReason::NativeRemovalFade,
                    })
            {
                mute_started.get_or_insert(performance_before);
            }
        }
        if revision == b_revision && previous_revision == a_revision && mute_started.is_some() {
            unmute_started = Some(performance_before);
        }
        let ramp_start = if revision == a_revision {
            mute_started
        } else {
            unmute_started
        };
        // Five milliseconds at 48 kHz. The DSP accumulates f32 gain each frame.
        const RAMP: u64 = 240;
        let ramp_offset = ramp_start.map(|start| performance_before - start);
        let tolerance = if ramp_offset.is_some_and(|offset| offset < RAMP) {
            1e-6
        } else {
            0.0
        };
        assert_stream_window(
            output,
            committed,
            previous,
            recovering && revision == previous_revision,
            tolerance,
            |index| {
                let position = (before + index as u64) % frames;
                let remaining = frames - position;
                let seam_gain = if looping && remaining <= 128 {
                    (remaining - 1) as f32 / 127.0
                } else {
                    1.0
                };
                let gain = ramp_offset.map_or(1.0, |offset| {
                    let progress = (offset + index as u64 + 1).min(RAMP) as f32 / RAMP as f32;
                    if revision == a_revision {
                        1.0 - progress
                    } else {
                        progress
                    }
                });
                expected * seam_gain * gain
            },
        );
    };
    #[cfg(feature = "stream-test-support")]
    if let Some((baseline, long_baseline)) = loop_baseline {
        let mut long_output = [[0.0; 2]; 512];
        if long_baseline.is_some() {
            measured_render(&mut data, &mut long_output);
        } else {
            measured_render(&mut data, &mut output);
        }
        assert!(
            !control.status.stream_buffering.load(Acquire),
            "successor displaced resident loop destination"
        );
        if let Some(long_baseline) = long_baseline {
            assert_eq!(control.status.position.load(Acquire), 3904);
            assert_eq!(
                long_output, long_baseline,
                "successor changed long callback PCM"
            );
            // The candidate gets one final one-frame admission attempt; the
            // protected predecessor must remain audible through that attempt.
            for _ in 0..8 {
                let before = control.status.position.load(Acquire);
                measured_render(&mut data, &mut long_output);
                assert!(!control.status.stream_buffering.load(Acquire));
                assert_eq!(
                    control.status.position.load(Acquire),
                    3840 + ((before - 3840 + 512) % (4224 - 3840))
                );
            }
            assert_eq!(
                control.status.rejected_revision(),
                Some((b_revision, PlaybackHandoffRejection::StreamedPageCapacity))
            );
            assert!(!control.status.publication_pending.load(Acquire));
        } else {
            assert_eq!(control.status.position.load(Acquire), 4032);
            assert_eq!(output, baseline, "successor changed current callback PCM");
        }
        assert!(control.retire_audio_candidate_domain(domain));
        control.request_shutdown();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            measured_render(&mut data, &mut output);
            control.reclaim();
            if let Some(report) = control.recover_audio_candidate_domain(domain) {
                assert!(report.worker_joined && report.accounting_complete);
                break;
            }
            assert!(std::time::Instant::now() < deadline, "source reclamation");
            std::thread::yield_now();
        }
        assert_eq!(control.unreturned_resident_graphs_on_control(), Some(0));
        drop(data);
        drop(errors);
        drop(control);
        finish(&mut retirement);
        return;
    }
    render_checked(&mut control, &mut data, &mut output);
    #[cfg(feature = "stream-test-support")]
    if looping && !retained_restart {
        assert!(
            !control.status.stream_buffering.load(Acquire),
            "a pending successor displaced the resident current page"
        );
    }
    let refused = control.status.stream_readiness_refused.load(Acquire);
    let rejected = control.status.rejected_revision();
    let pending = control.status.publication_pending.load(Acquire);
    if !refused && rejected.is_none() {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while control.status.applied_revision.load(Acquire) != b_revision {
            // Keep the first contested callback above. Then simulate 256 frames
            // at 48 kHz so the 2 ms worker can service the next page. Racing
            // through a loop wrap mid-fade exercises deliberate rejection.
            std::thread::sleep(std::time::Duration::from_micros(5_333));
            render_checked(&mut control, &mut data, &mut output);
            assert_eq!(control.status.rejected_revision(), None);
            assert!(
                std::time::Instant::now() < deadline,
                "replacement readiness"
            );
        }
    }

    if let Some(fence) = fence {
        control.release_stopped_edit_fence(fence);
    }
    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        measured_render(&mut data, &mut output);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(std::time::Instant::now() < deadline, "source reclamation");
        std::thread::yield_now();
    }
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(0));
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
    assert!(
        pending,
        "the replacement must remain owned while pages arrive"
    );
    assert!(rejected.is_none(), "replacement rejected: {rejected:?}");
    assert!(
        !refused,
        "pending candidate intent blocked the current page"
    );
}

#[cfg(feature = "stream-test-support")]
#[test]
fn prepared_audio_domain_holds_later_page_without_blocking_callback_or_custody() {
    prepared_audio_domain_gate(GatedPageAction::Resume);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn prepared_audio_domain_retires_while_later_page_is_held() {
    prepared_audio_domain_gate(GatedPageAction::Retire);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn prepared_audio_seek_does_not_render_a_late_old_page() {
    for settled in [false, true] {
        prepared_audio_domain_gate_with_hold(GatedPageAction::Seek, settled);
    }
}

#[cfg(feature = "stream-test-support")]
fn assert_stream_seek_ramp_in(output: &[Frame; 256], source: f32) {
    let expected = std::array::from_fn(|i| [source * (i + 1).min(128) as f32 / 128.0; 2]);
    assert_eq!(*output, expected);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn seek_then_source_replacement_does_not_render_late_old_generation() {
    let _serial = serial();
    let frames = (hex_engine::STREAM_PAGE_FRAMES * 3) as u64;
    let project = super::readiness::project_with_frames(frames);
    let asset = project.assets().next().unwrap().id();
    let old_wav = stream_fixture::Wav::with_samples(frames.try_into().unwrap(), |_| 8192);
    let new_wav = stream_fixture::Wav::with_samples(frames.try_into().unwrap(), |_| 24_576);
    let old = old_wav.definition(asset, 11);
    let new = new_wav.definition(asset, 12);
    let old_key = old.metadata.key();
    let new_key = new.metadata.key();
    let (gate, entered, release) = hex_stream::test_support::PageGate::new(hex_stream::PageKey {
        source: old_key,
        page_index: 1,
    });
    let store = ResidentDeviceAssets::default();
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            3,
            4096,
        )
        .unwrap();
    let domain = control
        .begin_audio_candidate_domain_preparation_with_gate(
            hex_stream::StreamConfig::with_pool_pages(8),
            vec![old.clone(), new.clone()],
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
            gate,
        )
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match control
            .poll_audio_candidate_domain_preparation(domain)
            .unwrap()
        {
            crate::AudioCandidateDomainPreparationProgress::Ready => break,
            crate::AudioCandidateDomainPreparationProgress::Verifying => {}
            other => panic!("unexpected preparation: {other:?}"),
        }
        assert!(std::time::Instant::now() < deadline, "catalog did not seal");
        std::thread::yield_now();
    }
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 3,
    };
    let revision = control
        .publish_with_admission_and_source_on_control(
            compile(&project, old.metadata, &store),
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("old source publication"));
    let mut output = [[0.0; 2]; 256];
    while control.status.applied_revision.load(Acquire) != revision {
        measured_render(&mut data, &mut output);
        assert!(
            std::time::Instant::now() < deadline,
            "old source not installed"
        );
        std::thread::yield_now();
    }
    // Warm the replacement position before holding the single worker. The
    // second seek targets a cold page with the same index as the delayed page.
    let extents =
        [(old_key, 2), (new_key, 2)].map(|(source, page_index)| hex_engine::StreamResourceExtent {
            source: source.into(),
            page_index,
            start: 0,
            end: hex_engine::STREAM_PAGE_FRAMES,
        });
    let mut stamp = None;
    data.owner_mut().unwrap().run(|callback, _| {
        let (active_slot, domain_pages) = callback.custody.active_and_domain_pages_mut();
        let Some(ActivePublication::Ordinary(active)) = active_slot else {
            panic!("active graph")
        };
        let (loan, epoch) = active
            .streams
            .as_ref()
            .unwrap()
            .test_loan_for(domain_pages, old_key.into())
            .unwrap();
        *epoch += 1;
        let value = hex_stream::ReadinessStamp {
            request_epoch: *epoch,
            artifact: hex_stream::ReadinessArtifact::Ordinary {
                publication: revision,
            },
            project_generation: context.project_generation,
            editor_revision: context.editor_revision,
            device_epoch: 1,
            device_rate: 48_000,
            predecessor: None,
            admitted_command_prefix: 0,
            window: hex_engine::StreamChunkWindow {
                performance_frame: 0,
                arrangement_frame: 0,
                route_generation: 0,
                frames: 256,
            },
        };
        loan.submit_resources(hex_stream::ProtectionRole::Candidate, value, &extents)
            .unwrap();
        stamp = Some(value);
    });
    let stamp = stamp.unwrap();
    loop {
        let mut ready = false;
        data.owner_mut().unwrap().run(|callback, _| {
            let (active_slot, domain_pages) = callback.custody.active_and_domain_pages_mut();
            let Some(ActivePublication::Ordinary(active)) = active_slot else {
                panic!("active graph")
            };
            let (loan, _) = active
                .streams
                .as_ref()
                .unwrap()
                .test_loan_for(domain_pages, old_key.into())
                .unwrap();
            ready = loan
                .service(hex_stream::ProtectionRole::Candidate, stamp, 2, 2)
                .unwrap()
                == hex_stream::ReadinessProgress::InstalledProtected;
        });
        if ready {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "destination pages not prewarmed"
        );
        std::thread::yield_now();
    }
    data.owner_mut().unwrap().run(|callback, _| {
        let (active_slot, domain_pages) = callback.custody.active_and_domain_pages_mut();
        let Some(ActivePublication::Ordinary(active)) = active_slot else {
            panic!("active graph")
        };
        let (loan, _) = active
            .streams
            .as_ref()
            .unwrap()
            .test_loan_for(domain_pages, old_key.into())
            .unwrap();
        assert!(loan.cancel(hex_stream::ProtectionRole::Candidate, stamp.request_epoch));
    });
    control.command(PlaybackCommand::Play).unwrap();
    loop {
        measured_render(&mut data, &mut output);
        // Give the worker a callback interval to acknowledge lookahead.
        // Advancing into the held page would test a buffered seek instead
        // of a seek with a fully audible outgoing fade.
        if entered
            .recv_timeout(std::time::Duration::from_micros(5_333))
            .is_ok()
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "old page not held");
    }
    assert!(!control.status.stream_buffering.load(Acquire));
    let destination = 2 * hex_engine::STREAM_PAGE_FRAMES as u64;
    control
        .command(PlaybackCommand::PlayFrom(destination))
        .unwrap();
    measured_render(&mut data, &mut output);
    let expected = std::array::from_fn(|i| {
        let gain = if i < 128 { 127 - i } else { i - 127 };
        [0.25 * gain as f32 / 128.0; 2]
    });
    assert_eq!(output, expected);
    assert_eq!(control.status.position.load(Acquire), destination + 128);
    let replacement = control
        .publish_with_admission_and_source_on_control(
            compile(&project, new.metadata, &store),
            PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                editor_revision: 4,
                ..context
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("new source publication"));
    while control.status.applied_revision.load(Acquire) != replacement {
        measured_render(&mut data, &mut output);
        assert!(
            std::time::Instant::now() < deadline,
            "replacement not installed"
        );
        std::thread::yield_now();
    }
    if output[0] != [0.75; 2] {
        // A replacement may enter at unity or with the 5 ms mixer ramp,
        // depending on whether the previous graph retained its gain state.
        // Either path must contain only the new source.
        const RAMP_FRAMES: usize = 240;
        for (index, frame) in output.iter().enumerate() {
            let expected = 0.75 * (index + 1).min(RAMP_FRAMES) as f32 / RAMP_FRAMES as f32;
            assert!(frame.iter().all(|sample| (*sample - expected).abs() < 2e-6));
        }
    } else {
        assert_eq!(output, [[0.75; 2]; 256]);
    }
    let replacement_destination = hex_engine::STREAM_PAGE_FRAMES as u64;
    let previous_position = control.status.position.load(Acquire);
    let seek = control
        .command_with_ticket(PlaybackCommand::PlayFrom(replacement_destination))
        .unwrap();
    measured_render(&mut data, &mut output);
    assert_eq!(
        control.status.position.load(Acquire),
        previous_position + 128
    );
    assert_eq!(
        output,
        std::array::from_fn(|i| [0.75 * 127usize.saturating_sub(i) as f32 / 128.0; 2])
    );
    assert!(control.status.stream_applied_command_prefix.load(Acquire) < seek);
    release.send(()).unwrap();
    loop {
        let mut ready = false;
        data.owner_mut().unwrap().run(|callback, _| {
            let (active_slot, domain_pages) = callback.custody.active_and_domain_pages_mut();
            let Some(ActivePublication::Ordinary(active)) = active_slot else {
                panic!("active graph")
            };
            let (loan, _) = active
                .streams
                .as_ref()
                .unwrap()
                .test_loan_for(domain_pages, new_key.into())
                .unwrap();
            ready = loan.test_ready_page(hex_stream::ResourcePageKey {
                source: old_key.into(),
                page_index: 1,
            });
        });
        if ready {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "old completion not delivered"
        );
        std::thread::yield_now();
    }
    loop {
        measured_render(&mut data, &mut output);
        if control.status.stream_applied_command_prefix.load(Acquire) == seek {
            assert_stream_seek_ramp_in(&output, 0.75);
            break;
        }
        assert_eq!(
            output, [[0.0; 2]; 256],
            "late old generation reached the callback"
        );
        assert!(
            std::time::Instant::now() < deadline,
            "new destination not rendered"
        );
        std::thread::yield_now();
    }
    assert_eq!(
        control.status.position.load(Acquire),
        replacement_destination + 256
    );
    data.owner_mut().unwrap().run(|callback, _| {
        let (active_slot, domain_pages) = callback.custody.active_and_domain_pages_mut();
        let Some(ActivePublication::Ordinary(active)) = active_slot else {
            panic!("active graph")
        };
        let (loan, _) = active
            .streams
            .as_ref()
            .unwrap()
            .test_loan_for(domain_pages, new_key.into())
            .unwrap();
        assert!(
            !loan.test_ready_page(hex_stream::ResourcePageKey {
                source: old_key.into(),
                page_index: 1
            }),
            "callback did not consume the late completion"
        );
    });
    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    loop {
        measured_render(&mut data, &mut output);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "domain did not retire"
        );
        std::thread::yield_now();
    }
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn prepared_audio_cold_seek_waits_for_destination_after_old_page() {
    prepared_audio_domain_gate(GatedPageAction::SeekCold);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn stop_cancels_cold_seek_while_an_old_stream_page_is_held() {
    prepared_audio_domain_gate(GatedPageAction::SeekColdStop);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn candidate_capacity_in_second_domain_rolls_back_first_domain_and_installs() {
    candidate_two_domain_capacity_case(TwoDomainAfterPressure::Install);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn stop_remains_effective_after_candidate_window_shrinks() {
    candidate_two_domain_capacity_case(TwoDomainAfterPressure::Stop);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn changed_source_after_candidate_window_shrinks_refuses_without_losing_current_audio() {
    candidate_two_domain_capacity_case(TwoDomainAfterPressure::ChangeSource);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn seek_during_candidate_pressure_is_refused_and_can_be_retried() {
    candidate_two_domain_capacity_case(TwoDomainAfterPressure::Seek);
}

#[cfg(feature = "stream-test-support")]
enum TwoDomainAfterPressure {
    Install,
    Stop,
    ChangeSource,
    Seek,
}

#[cfg(feature = "stream-test-support")]
fn candidate_two_domain_capacity_case(action: TwoDomainAfterPressure) {
    use hex_project::{Command, Created, Editor};
    let _serial = serial();
    let frames = 8192_u64;
    let original = super::readiness::project_with_frames(frames);
    let first_asset = original.assets().next().unwrap().id();
    let mut editor = Editor::new(original, 16).unwrap();
    let mut tracks = Vec::new();
    let mut assets = Vec::new();
    for name in ["old second", "new second"] {
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Asset(asset) = editor
            .execute(Command::from(hex_project::ClipCommand::AddAsset {
                path: format!("{name}.wav").into(),
                sample_rate: 48_000,
                frames,
            }))
            .unwrap()
        else {
            panic!("asset")
        };
        editor
            .execute(Command::from(hex_project::ClipCommand::PlaceClip {
                track,
                asset,
                start: 0,
                duration: frames,
                source_offset: 0,
                source_length: frames,
                looping: false,
            }))
            .unwrap();
        tracks.push(track);
        assets.push(asset);
    }
    editor
        .execute(Command::from(hex_project::TrackCommand::Mute {
            track: tracks[1],
            muted: true,
        }))
        .unwrap();
    let old = editor.project().clone();
    editor
        .execute(Command::from(hex_project::TrackCommand::Mute {
            track: tracks[0],
            muted: true,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::Mute {
            track: tracks[1],
            muted: false,
        }))
        .unwrap();
    let next = editor.project().clone();
    let first_wav = stream_fixture::Wav::with_frames(8192);
    let old_wav = stream_fixture::Wav::with_frames(8192);
    let new_wav = stream_fixture::Wav::with_samples(8192, |_| 16_384);
    let first = first_wav.definition(first_asset, 11);
    let first_key = first.metadata.key();
    let old_second = old_wav.definition(assets[0], 11);
    let new_second = new_wav.definition(assets[1], 11);
    let new_key = new_second.metadata.key();
    let new_path = new_second.path.clone();
    let metadata = vec![
        first.metadata.clone(),
        old_second.metadata.clone(),
        new_second.metadata.clone(),
    ];
    let store = ResidentDeviceAssets::default();
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8_000_000,
                max_construction_peak_data_bytes: 8_000_000,
            },
            2,
            4096,
        )
        .unwrap();
    let first_domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair_with_pool(vec![first], 3),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 2,
            },
        )
        .unwrap_or_else(|_| panic!("first domain"));
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let second_domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair_with_pool(vec![old_second, new_second], 3),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 2,
            },
        )
        .unwrap_or_else(|_| panic!("second domain"));
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 3,
    };
    let old_revision = control
        .publish_with_admission_and_source_on_control(
            compile_sources(&old, metadata.clone(), &store),
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("old publication"));
    control.command(PlaybackCommand::Play).unwrap();
    let mut output = [[0.0; 2]; 256];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while control.status.applied_revision.load(Acquire) != old_revision {
        measured_render(&mut data, &mut output);
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    control.command(PlaybackCommand::Seek(3840)).unwrap();
    while control.status.position.load(Acquire) != 3968 {
        measured_render(&mut data, &mut output[..128]);
        assert!(
            std::time::Instant::now() < deadline,
            "seek to candidate boundary"
        );
        std::thread::yield_now();
    }
    let mut previous = output[127];
    let mut recovering = false;
    while control.status.position.load(Acquire) == 3968 {
        recovering = control.status.stream_buffering.load(Acquire);
        if recovering {
            previous = output[255];
        }
        measured_render(&mut data, &mut output);
        assert!(
            std::time::Instant::now() < deadline,
            "warm both current domains"
        );
        std::thread::yield_now();
    }
    assert_eq!(control.status.position.load(Acquire), 4224);
    assert_stream_window(&output, 256, previous, recovering, 0.0, |_| 0.5);
    control.command(PlaybackCommand::Seek(3840)).unwrap();
    while control.status.position.load(Acquire) != 3968 {
        measured_render(&mut data, &mut output[..128]);
        assert!(
            std::time::Instant::now() < deadline,
            "restore candidate boundary"
        );
        std::thread::yield_now();
    }
    crate::candidate_window_probe::begin();
    let new_revision = control
        .publish_with_admission_and_source_on_control(
            compile_sources(&next, metadata, &store),
            PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                editor_revision: 4,
                ..context
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("new publication"));
    measured_render(&mut data, &mut output);
    assert_eq!(control.status.applied_revision.load(Acquire), old_revision);
    assert!(!control.status.stream_buffering.load(Acquire));
    assert_eq!(output, [[0.5; 2]; 256], "old sources remain audible");
    data.owner_mut().unwrap().run(|c, _| {
        let (deferred_slot, domain_pages) = c.custody.deferred_and_domain_pages_mut();
        let deferred = deferred_slot
            .and_then(|deferred| deferred.ordinary())
            .expect("candidate remains owned");
        assert!(
            !deferred.streams.as_ref().unwrap().has_install_pending(),
            "partial candidate intents must roll back"
        );
        assert!(
            deferred
                .streams
                .as_ref()
                .unwrap()
                .test_candidate_role_idle(domain_pages, first_key.into()),
            "first domain's actual candidate role must be idle"
        );
    });
    assert_eq!(
        crate::candidate_window_probe::domains(),
        Some((1, 1)),
        "the first domain must admit its intent before the second refuses capacity"
    );
    match action {
        TwoDomainAfterPressure::Stop => {
            control.stop();
            measured_render(&mut data, &mut output);
            assert!(
                !control.status.playing.load(Acquire),
                "priority stop must not wait for candidate readiness"
            );
            measured_render(&mut data, &mut output);
            assert!(output.iter().all(|frame| *frame == [0.0; 2]));
            let (failed, _, _) = crate::candidate_window_probe::finish().unwrap();
            assert_eq!(failed, 256);
        }
        TwoDomainAfterPressure::ChangeSource => {
            std::fs::write(&new_path, b"changed source").unwrap();
            // Have the real worker attempt the retry's page before advancing
            // the old graph. The callback still owns the refusal and rollback.
            loop {
                let mut failure = None;
                data.owner_mut().unwrap().run(|c, _| {
                    let loan = c
                        .custody
                        .domain_pages_mut()
                        .iter_mut()
                        .flatten()
                        .find_map(|pages| pages.test_page_loan(second_domain))
                        .unwrap();
                    loan.test_request_audio_page(new_key, 1);
                    failure = loan.test_next_failure();
                });
                if let Some(failure) = failure {
                    assert_eq!(failure.key, new_key.into());
                    assert_eq!(failure.page_index, 1);
                    assert_eq!(failure.kind, hex_stream::StreamFailureKind::SourceChanged);
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "changed source worker failure did not arrive"
                );
                std::thread::yield_now();
            }
            measured_render(&mut data, &mut output);
            assert_eq!(control.status.applied_revision.load(Acquire), old_revision);
            assert!(!control.status.stream_buffering.load(Acquire));
            assert_eq!(output, [[0.5; 2]; 256], "old sources remain audible");
            assert_eq!(
                control.status.rejected_revision(),
                Some((new_revision, PlaybackHandoffRejection::StreamSourceChanged))
            );
            let (failed, next_width, _) = crate::candidate_window_probe::finish().unwrap();
            assert_eq!((failed, next_width), (256, 128));
        }
        TwoDomainAfterPressure::Seek => {
            let seek = control
                .command_with_ticket(PlaybackCommand::Seek(128))
                .unwrap();
            measured_render(&mut data, &mut output);
            assert_eq!(
                control.status.rejected_action(),
                Some((seek, PlaybackActionRejection::StreamActionBusy))
            );
            while control.status.applied_revision.load(Acquire) != new_revision {
                measured_render(&mut data, &mut output);
                assert!(control.status.rejected_revision().is_none());
                assert!(
                    std::time::Instant::now() < deadline,
                    "candidate did not complete"
                );
                std::thread::yield_now();
            }
            let retry = control
                .command_with_ticket(PlaybackCommand::Seek(128))
                .unwrap();
            while control.status.stream_applied_command_prefix.load(Acquire) < retry {
                measured_render(&mut data, &mut output);
                assert!(
                    std::time::Instant::now() < deadline,
                    "seek retry did not complete"
                );
                std::thread::yield_now();
            }
            assert_ne!(
                control.status.rejected_action().map(|(ticket, _)| ticket),
                Some(retry)
            );
            assert_eq!(control.status.position.load(Acquire), 384);
            let (failed, _, _) = crate::candidate_window_probe::finish().unwrap();
            assert_eq!(failed, 256);
        }
        TwoDomainAfterPressure::Install => {
            while control.status.applied_revision.load(Acquire) != new_revision {
                measured_render(&mut data, &mut output);
                assert!(control.status.rejected_revision().is_none());
                assert!(!control.status.stream_buffering.load(Acquire));
                assert!(
                    std::time::Instant::now() < deadline,
                    "candidate never installed"
                );
                assert!(
                    control.status.playing.load(Acquire),
                    "fixture passed the clip end"
                );
                // This headless callback can otherwise exhaust the short
                // clip before the real worker has a chance to deliver a page.
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let (failed, next_width, _) = crate::candidate_window_probe::finish().unwrap();
            assert_eq!((failed, next_width), (256, 128));
            // The first domain remains at 0.25. The newly unmuted source in
            // the second domain reaches 0.5 over five milliseconds at 48 kHz.
            let (ramp, settled) = output.split_at(240);
            assert_stream_window(ramp, ramp.len(), [0.25; 2], false, 1e-6, |i| {
                0.25 + 0.5 * (i + 1) as f32 / 240.0
            });
            assert!(settled.iter().all(|frame| *frame == [0.75; 2]));
        }
    }
    assert!(control.retire_audio_candidate_domain(first_domain));
    assert!(control.retire_audio_candidate_domain(second_domain));
    control.request_shutdown();
    let mut recovered = [false; 2];
    while !recovered.iter().all(|v| *v) {
        measured_render(&mut data, &mut output);
        control.reclaim();
        for (i, domain) in [first_domain, second_domain].into_iter().enumerate() {
            if !recovered[i]
                && let Some(report) = control.recover_audio_candidate_domain(domain)
            {
                assert!(report.worker_joined && report.accounting_complete);
                recovered[i] = true;
            }
        }
        assert!(std::time::Instant::now() < deadline, "domain retirement");
        std::thread::yield_now();
    }
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn ordinary_partial_domain_readiness_survives_buffering_and_stop() {
    partial_domain_readiness_case(false);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn fresh_replacement_can_escape_a_stalled_stream_window() {
    partial_domain_readiness_case(true);
}

#[cfg(feature = "stream-test-support")]
fn partial_domain_readiness_case(replace_while_stalled: bool) {
    use hex_project::{Command, Created, Editor};

    let _serial = serial();
    let frames = (hex_engine::STREAM_PAGE_FRAMES * 2) as u64;
    let original = super::readiness::project_with_frames(frames);
    let first_asset = original.assets().next().unwrap().id();
    let mut editor = Editor::new(original, 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "second".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Asset(second_asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "second.wav".into(),
            sample_rate: 48_000,
            frames,
        }))
        .unwrap()
    else {
        panic!("asset")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track,
            asset: second_asset,
            start: 0,
            duration: frames,
            source_offset: 0,
            source_length: frames,
            looping: false,
        }))
        .unwrap();
    let project = editor.project().clone();
    editor
        .execute(Command::from(hex_project::TrackCommand::Mute {
            track,
            muted: true,
        }))
        .unwrap();
    let replacement_project = editor.project().clone();
    let first_wav = stream_fixture::Wav::with_frames(frames.try_into().unwrap());
    let second_wav = stream_fixture::Wav::with_samples(frames.try_into().unwrap(), |_| 16_384);
    let first = first_wav.definition(first_asset, 11);
    let second = second_wav.definition(second_asset, 11);
    let first_key = first.metadata.key();
    let second_key = second.metadata.key();
    let (gate, entered, release) = hex_stream::test_support::PageGate::new(hex_stream::PageKey {
        source: second.metadata.key(),
        page_index: 1,
    });
    let store = ResidentDeviceAssets::default();
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            2,
            4096,
        )
        .unwrap();
    let first_domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair_with_pool(vec![first.clone()], 3),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 2,
            },
        )
        .unwrap_or_else(|_| panic!("first domain"));
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let second_domain = control
        .begin_audio_candidate_domain_preparation_with_gate(
            hex_stream::StreamConfig::with_pool_pages(3),
            vec![second.clone()],
            hex_stream::StreamReadinessReservation {
                extents_per_role: 2,
            },
            gate,
        )
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match control
            .poll_audio_candidate_domain_preparation(second_domain)
            .unwrap()
        {
            crate::AudioCandidateDomainPreparationProgress::Ready => break,
            crate::AudioCandidateDomainPreparationProgress::Verifying => {}
            other => panic!("unexpected preparation: {other:?}"),
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    control
        .publish_with_admission_and_source_on_control(
            compile_sources(
                &project,
                vec![first.metadata.clone(), second.metadata.clone()],
                &store,
            ),
            PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 3,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("publication"));
    control.command(PlaybackCommand::Play).unwrap();
    let mut output = [[0.0; 2]; 256];
    let mut held = false;
    while control.status.position.load(Acquire) < hex_engine::STREAM_PAGE_FRAMES as u64 {
        measured_render(&mut data, &mut output);
        held |= entered.try_recv().is_ok();
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    while !held {
        measured_render(&mut data, &mut output);
        held = entered.try_recv().is_ok();
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    let observed = |data: &mut crate::native_callback_owner::Guard<
        crate::native_callback_owner::NativeCallbackOwner,
    >| {
        let mut result = (false, false);
        data.owner_mut().unwrap().run(|c, _| {
            let (active_slot, domain_pages) = c.custody.active_and_domain_pages_mut();
            if let Some(ActivePublication::Ordinary(active)) = active_slot
                && let Some(streams) = active.streams.as_ref()
            {
                result.0 = streams.test_domain_cached(
                    domain_pages,
                    hex_engine::StreamResourceKey::Audio(first_key),
                );
                result.1 = streams.test_domain_protected(
                    domain_pages,
                    hex_engine::StreamResourceKey::Audio(first_key),
                );
            }
        });
        result
    };
    let mut result = (false, false);
    for _ in 0..256 {
        let previous = output[255];
        measured_render(&mut data, &mut output);
        assert!(control.status.stream_buffering.load(Acquire));
        assert_eq!(
            control.status.position.load(Acquire),
            hex_engine::STREAM_PAGE_FRAMES as u64
        );
        assert_stream_window(&output, 0, previous, false, 0.0, |_| 0.0);
        result = observed(&mut data);
        if result.0 {
            break;
        }
        std::thread::yield_now();
    }
    let mut coalesced = false;
    data.owner_mut().unwrap().run(|c, _| {
        let (active_slot, domain_pages) = c.custody.active_and_domain_pages_mut();
        if let Some(ActivePublication::Ordinary(active)) = active_slot
            && let Some(streams) = active.streams.as_ref()
        {
            coalesced = streams.test_coalesced_prefetch(
                domain_pages,
                hex_stream::ResourcePageKey {
                    source: second_key.into(),
                    page_index: 1,
                },
            );
        }
    });
    assert!(
        coalesced,
        "the gated page must be lookahead coalesced with actual readiness"
    );
    assert!(result.0, "first domain did not deliver the requested page");
    assert!(
        result.1,
        "ready domain lost its protection while the other domain was pending"
    );
    measured_render(&mut data, &mut output);
    assert!(
        observed(&mut data).1,
        "protection must survive the next callback"
    );
    if replace_while_stalled {
        let replacement = control
            .publish_with_admission_and_source_on_control(
                compile_sources(
                    &replacement_project,
                    vec![first.metadata, second.metadata],
                    &store,
                ),
                PublicationPolicy::InstallFreshRuntime,
                hex_engine::AudioSourceContext {
                    project_generation: 7,
                    editor_revision: 4,
                },
                |_| Ok::<_, ()>(()),
            )
            .unwrap_or_else(|_| panic!("fresh replacement"));
        for _ in 0..256 {
            measured_render(&mut data, &mut output);
            if control.status.applied_revision.load(Acquire) == replacement {
                break;
            }
            assert!(control.status.rejected_revision().is_none());
            std::thread::yield_now();
        }
        assert_eq!(
            control.status.applied_revision.load(Acquire),
            replacement,
            "fresh replacement remained blocked by an unrelated held page"
        );
        release.send(()).unwrap();
        control.command(PlaybackCommand::Play).unwrap();
        loop {
            measured_render(&mut data, &mut output);
            if output.iter().all(|frame| *frame == [0.25; 2]) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "fresh replacement did not resume its resident source"
            );
            std::thread::yield_now();
        }
    } else {
        control.stop();
        measured_render(&mut data, &mut output);
        assert!(!observed(&mut data).1);
        assert!(!control.status.playing.load(Acquire));
        release.send(()).unwrap();
        control.command(PlaybackCommand::Play).unwrap();
        loop {
            measured_render(&mut data, &mut output);
            if output.iter().all(|frame| *frame == [0.75; 2]) {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }
    assert!(control.retire_audio_candidate_domain(first_domain));
    assert!(control.retire_audio_candidate_domain(second_domain));
    control.request_shutdown();
    let mut recovered = [false; 2];
    while !recovered.iter().all(|value| *value) {
        measured_render(&mut data, &mut output);
        control.reclaim();
        for (index, domain) in [first_domain, second_domain].into_iter().enumerate() {
            if !recovered[index]
                && let Some(report) = control.recover_audio_candidate_domain(domain)
            {
                assert!(report.worker_joined && report.accounting_complete);
                recovered[index] = true;
            }
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
}

#[cfg(feature = "stream-test-support")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum GatedPageAction {
    PlayNearBoundary,
    AuditionNearBoundary,
    Resume,
    Retire,
    ScopePause,
    Seek,
    SeekCold,
    SeekColdStop,
}

#[cfg(feature = "stream-test-support")]
#[test]
fn short_play_waits_for_the_next_page_and_stop_cancels_preroll() {
    prepared_audio_domain_gate(GatedPageAction::PlayNearBoundary);
    prepared_audio_domain_gate(GatedPageAction::AuditionNearBoundary);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn streamed_scope_edit_can_install_after_pause_with_the_previous_page_held() {
    prepared_audio_domain_gate(GatedPageAction::ScopePause);
}

#[cfg(feature = "stream-test-support")]
fn prepared_audio_domain_gate(action: GatedPageAction) {
    prepared_audio_domain_gate_with_hold(action, true);
}

#[cfg(feature = "stream-test-support")]
fn prepared_audio_domain_gate_with_hold(action: GatedPageAction, settled: bool) {
    let _serial = serial();
    let frames = (hex_engine::STREAM_PAGE_FRAMES * 3) as u64;
    let project = super::readiness::project_with_frames(frames);
    let asset = project.assets().next().unwrap().id();
    let wav = if matches!(
        action,
        GatedPageAction::Seek | GatedPageAction::SeekCold | GatedPageAction::SeekColdStop
    ) {
        stream_fixture::Wav::with_samples(frames.try_into().unwrap(), |frame| {
            if frame < hex_engine::STREAM_PAGE_FRAMES as u32 {
                8192
            } else if frame < 2 * hex_engine::STREAM_PAGE_FRAMES as u32 {
                16_384
            } else {
                24_576
            }
        })
    } else {
        stream_fixture::Wav::with_frames(frames.try_into().unwrap())
    };
    let definition = wav.definition(asset, 11);
    let metadata = definition.metadata.clone();
    let source_key = metadata.key();
    let (gate, entered, release) = hex_stream::test_support::PageGate::new(hex_stream::PageKey {
        source: metadata.key(),
        page_index: 1,
    });
    let store = ResidentDeviceAssets::default();
    let (mut control, mut data, errors, mut retirement) = anchored();
    let (refused_gate, refused_entered, _refused_release) =
        hex_stream::test_support::PageGate::new(hex_stream::PageKey {
            source: metadata.key(),
            page_index: 1,
        });
    assert!(matches!(
        control.begin_audio_candidate_domain_preparation_with_gate(
            hex_stream::StreamConfig::with_pool_pages(4),
            vec![wav.definition(asset, 11)],
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3
            },
            refused_gate,
        ),
        Err(crate::AudioCandidateDomainStartError::Busy(_))
    ));
    assert!(matches!(
        refused_entered.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Disconnected)
    ));
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            3,
            4096,
        )
        .unwrap();
    let domain = control
        .begin_audio_candidate_domain_preparation_with_gate(
            hex_stream::StreamConfig::with_pool_pages(4),
            vec![definition],
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
            gate,
        )
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match control
            .poll_audio_candidate_domain_preparation(domain)
            .unwrap()
        {
            crate::AudioCandidateDomainPreparationProgress::Ready => break,
            crate::AudioCandidateDomainPreparationProgress::Verifying => {}
            other => panic!("unexpected preparation: {other:?}"),
        }
        assert!(std::time::Instant::now() < deadline, "catalog did not seal");
        std::thread::yield_now();
    }
    assert!(control.audio_candidate_domain_covers_source(domain, &metadata));
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let revision = control
        .publish_with_admission_and_source_on_control(
            compile(&project, metadata.clone(), &store),
            PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 3,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("source publication"));
    let mut output = [[0.0; 2]; 256];
    if action == GatedPageAction::Seek {
        while control.status.applied_revision.load(Acquire) != revision {
            measured_render(&mut data, &mut output);
            assert!(std::time::Instant::now() < deadline, "source not installed");
            std::thread::yield_now();
        }
        data.owner_mut().unwrap().run(|callback, _| {
            let (active_slot, domain_pages) = callback.custody.active_and_domain_pages_mut();
            let Some(ActivePublication::Ordinary(active)) = active_slot else {
                panic!("active streamed graph")
            };
            let (loan, _) = active
                .streams
                .as_ref()
                .unwrap()
                .test_loan_for(domain_pages, source_key.into())
                .unwrap();
            loan.test_prefetch_audio_page(source_key, 2);
        });
        loop {
            measured_render(&mut data, &mut output);
            let mut destination_ready = false;
            data.owner_mut().unwrap().run(|callback, _| {
                let (active_slot, domain_pages) = callback.custody.active_and_domain_pages_mut();
                let Some(ActivePublication::Ordinary(active)) = active_slot else {
                    panic!("active streamed graph")
                };
                let (loan, _) = active
                    .streams
                    .as_ref()
                    .unwrap()
                    .test_loan_for(domain_pages, source_key.into())
                    .unwrap();
                destination_ready = loan.has_resource_extent(hex_engine::StreamResourceExtent {
                    source: source_key.into(),
                    page_index: 2,
                    start: 0,
                    end: hex_engine::STREAM_PAGE_FRAMES,
                });
            });
            if destination_ready {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "destination not prewarmed"
            );
            std::thread::yield_now();
        }
    }
    let near_boundary = matches!(
        action,
        GatedPageAction::PlayNearBoundary | GatedPageAction::AuditionNearBoundary
    );
    if near_boundary {
        while control.status.applied_revision.load(Acquire) != revision {
            measured_render(&mut data, &mut output);
            assert!(Instant::now() < deadline);
        }
        let start = hex_engine::STREAM_PAGE_FRAMES as u64 - 128;
        let play = if action == GatedPageAction::AuditionNearBoundary {
            PlaybackCommand::PlayFromWithNoteChase {
                frame: start,
                note_chase: hex_engine::NoteChase::On,
                fade: hex_engine::PlaybackStartFade::Audition,
            }
        } else {
            PlaybackCommand::Play
        };
        control.command(PlaybackCommand::Seek(start)).unwrap();
        while control.status.position.load(Acquire) != start {
            measured_render(&mut data, &mut output[..128]);
            assert!(Instant::now() < deadline);
        }
        control.command(play).unwrap();
        measured_render(&mut data, &mut output[..128]);
        entered
            .recv_timeout(LIFECYCLE_BOUND)
            .expect("Play should request the next page before releasing the first block");
        measured_render(&mut data, &mut output[..128]);
        assert_eq!(control.status.position.load(Acquire), start);
        assert_eq!(output[..128], [[0.0; 2]; 128]);
        assert!(!control.status.playing.load(Acquire));
        assert_eq!(control.status.stream_starved_callbacks.load(Relaxed), 0);
        control.stop();
        measured_render(&mut data, &mut output[..128]);
        assert_eq!(control.status.position.load(Acquire), 0);
        assert!(!control.status.playing.load(Acquire));
        assert_eq!(output[..128], [[0.0; 2]; 128]);

        // Restart at the boundary with the gate still held. The optional
        // successor gets at most two callback intervals to catch up.
        control.command(PlaybackCommand::Seek(start)).unwrap();
        while control.status.position.load(Acquire) != start {
            measured_render(&mut data, &mut output[..128]);
            assert!(Instant::now() < deadline);
        }
        control.command(play).unwrap();
        for _ in 0..3 {
            measured_render(&mut data, &mut output[128..]);
            if control.status.playing.load(Acquire) {
                break;
            }
        }
        assert_eq!(control.status.position.load(Acquire), start + 128);
        assert_eq!(control.status.stream_starved_callbacks.load(Relaxed), 0);
    } else {
        control.command(PlaybackCommand::Play).unwrap();
    }
    let mut heard = near_boundary && output[128..].contains(&[0.25; 2]);
    while control.status.position.load(Acquire) < hex_engine::STREAM_PAGE_FRAMES as u64 {
        measured_render(&mut data, &mut output);
        heard |= output.contains(&[0.25; 2]);
        assert!(
            std::time::Instant::now() < deadline,
            "first page did not finish"
        );
        std::thread::yield_now();
    }
    assert!(heard);
    assert_eq!(control.status.applied_revision.load(Acquire), revision);
    let held_position = control.status.position.load(Acquire);
    let last = output[255];
    assert_eq!(last, [0.25; 2]);
    measured_render(&mut data, &mut output[..8]);
    assert!(control.status.stream_buffering.load(Acquire));
    assert!(output[0][0] > 0.0 && output[0][0] <= last[0]);
    let partial = output[7][0];
    assert!(partial > 0.0 && partial < output[0][0]);
    if settled {
        measured_render(&mut data, &mut output);
        assert!(output[0][0] > 0.0 && output[0][0] < partial);
        assert!(output.windows(2).all(|pair| pair[1][0] <= pair[0][0]));
        assert_eq!(output[255], [0.0; 2]);
        assert_eq!(control.status.position.load(Acquire), held_position);
        // The held page starved audible playback: the published count rises (#4074).
        let starved = control.status.stream_starved_callbacks.load(Relaxed);
        assert!(starved > 0, "mid-play page hold was not counted");
        measured_render(&mut data, &mut output);
        assert!(control.status.stream_starved_callbacks.load(Relaxed) > starved);
    }
    if !near_boundary {
        entered
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .expect("later page was requested");
    }
    if action == GatedPageAction::ScopePause {
        let mut editor = hex_project::Editor::new(project, 4).unwrap();
        editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::SetLoopRegion {
                    start: 0,
                    end: frames,
                    enabled: true,
                },
            ))
            .unwrap();
        control.set_audio_diagnostics(AudioDiagnosticsFlags::READINESS);
        let replacement = control
            .publish_with_admission_and_source_on_control(
                compile(editor.project(), metadata, &store),
                PublicationPolicy::InheritRuntime,
                hex_engine::AudioSourceContext {
                    project_generation: 7,
                    editor_revision: 4,
                },
                |_| Ok::<_, ()>(()),
            )
            .unwrap();
        measured_render(&mut data, &mut output);
        assert_eq!(control.status.applied_revision.load(Acquire), revision);
        let waiting = control.take_audio_diagnostic().unwrap();
        assert_eq!(waiting.revision, replacement);
        assert_eq!(
            waiting.kind,
            AudioDiagnosticKind::PublicationWaiting {
                reason: PublicationWaitReason::PredecessorWindow,
            }
        );
        let pause_position = control.status.position.load(Acquire);
        control.command(PlaybackCommand::Pause).unwrap();
        for _ in 0..4 {
            measured_render(&mut data, &mut output);
        }
        assert!(!control.status.playing.load(Acquire));
        assert_eq!(control.status.position.load(Acquire), pause_position);
        assert_eq!(control.status.rejected_revision(), None);
        assert_eq!(control.status.applied_revision.load(Acquire), replacement);
        release.send(()).unwrap();
        control.command(PlaybackCommand::Play).unwrap();
        while !output.iter().all(|frame| *frame == [0.25; 2]) {
            measured_render(&mut data, &mut output);
            assert!(
                std::time::Instant::now() < deadline,
                "scope edit did not resume"
            );
            std::thread::yield_now();
        }
    } else if action == GatedPageAction::Retire {
        control.stop();
        measured_render(&mut data, &mut output);
        assert!(!control.status.playing.load(Acquire));
        assert_eq!(output, [[0.0; 2]; 256]);
        // Stopped holds are not audible starvation.
        let stopped = control.status.stream_starved_callbacks.load(Relaxed);
        measured_render(&mut data, &mut output);
        assert_eq!(
            control.status.stream_starved_callbacks.load(Relaxed),
            stopped
        );
    } else if matches!(
        action,
        GatedPageAction::Seek | GatedPageAction::SeekCold | GatedPageAction::SeekColdStop
    ) {
        let destination = 2 * hex_engine::STREAM_PAGE_FRAMES as u64;
        let seek = control
            .command_with_ticket(PlaybackCommand::PlayFrom(destination))
            .unwrap();
        if !settled {
            // Eight of the 64 output-only hold frames have already played.
            measured_render(&mut data, &mut output[..56]);
            for (i, frame) in output[..56].iter().enumerate() {
                assert_eq!(*frame, [0.25 * (55 - i) as f32 / 64.0; 2]);
            }
            assert_eq!(control.status.position.load(Acquire), held_position);
            assert!(control.status.stream_applied_command_prefix.load(Acquire) < seek);
        }
        measured_render(&mut data, &mut output);
        if action == GatedPageAction::Seek {
            assert_stream_seek_ramp_in(&output, 0.75);
            assert_eq!(
                control.status.stream_applied_command_prefix.load(Acquire),
                seek
            );
            assert_eq!(control.status.position.load(Acquire), destination + 256);
        } else {
            assert_eq!(output, [[0.0; 2]; 256]);
            assert_eq!(
                control.status.position.load(Acquire),
                hex_engine::STREAM_PAGE_FRAMES as u64
            );
        }
        let stopped_position = if action == GatedPageAction::SeekColdStop {
            control.stop();
            measured_render(&mut data, &mut output);
            assert!(!control.status.playing.load(Acquire));
            assert_eq!(output, [[0.0; 2]; 256]);
            Some(control.status.position.load(Acquire))
        } else {
            None
        };
        release.send(()).unwrap();
        let old_page_is_ready = |data: &mut crate::native_callback_owner::Guard<
            crate::native_callback_owner::NativeCallbackOwner,
        >| {
            let mut ready = false;
            data.owner_mut().unwrap().run(|callback, _| {
                let (active_slot, domain_pages) = callback.custody.active_and_domain_pages_mut();
                let Some(ActivePublication::Ordinary(active)) = active_slot else {
                    panic!("active streamed graph")
                };
                let (loan, _) = active
                    .streams
                    .as_ref()
                    .unwrap()
                    .test_loan_for(domain_pages, source_key.into())
                    .unwrap();
                ready = loan.test_ready_page(hex_stream::ResourcePageKey {
                    source: source_key.into(),
                    page_index: 1,
                });
            });
            ready
        };
        while !old_page_is_ready(&mut data) {
            assert!(
                std::time::Instant::now() < deadline,
                "old page was not delivered"
            );
            std::thread::yield_now();
        }
        measured_render(&mut data, &mut output);
        assert!(
            !old_page_is_ready(&mut data),
            "callback did not consume the old completion"
        );
        if action == GatedPageAction::SeekColdStop {
            assert!(!control.status.playing.load(Acquire));
            assert_eq!(output, [[0.0; 2]; 256]);
            data.owner_mut().unwrap().run(|callback, _| {
                let (active_slot, domain_pages) = callback.custody.active_and_domain_pages_mut();
                let Some(ActivePublication::Ordinary(active)) = active_slot else {
                    panic!("active streamed graph")
                };
                let (loan, _) = active
                    .streams
                    .as_ref()
                    .unwrap()
                    .test_loan_for(domain_pages, source_key.into())
                    .unwrap();
                loan.test_prefetch_audio_page(source_key, 2);
            });
            loop {
                let mut available = false;
                data.owner_mut().unwrap().run(|callback, _| {
                    let (active_slot, domain_pages) =
                        callback.custody.active_and_domain_pages_mut();
                    let Some(ActivePublication::Ordinary(active)) = active_slot else {
                        panic!("active streamed graph")
                    };
                    let (loan, _) = active
                        .streams
                        .as_ref()
                        .unwrap()
                        .test_loan_for(domain_pages, source_key.into())
                        .unwrap();
                    available = loan.test_ready_page(hex_stream::ResourcePageKey {
                        source: source_key.into(),
                        page_index: 2,
                    }) || loan.has_resource_extent(hex_engine::StreamResourceExtent {
                        source: source_key.into(),
                        page_index: 2,
                        start: 0,
                        end: hex_engine::STREAM_PAGE_FRAMES,
                    });
                });
                if available {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "destination page not delivered"
                );
                std::thread::yield_now();
            }
            for _ in 0..3 {
                measured_render(&mut data, &mut output);
                assert!(!control.status.playing.load(Acquire));
                assert_eq!(output, [[0.0; 2]; 256]);
                assert_eq!(
                    Some(control.status.position.load(Acquire)),
                    stopped_position
                );
            }
            control.command(PlaybackCommand::Play).unwrap();
            loop {
                measured_render(&mut data, &mut output);
                assert!(output.iter().all(|frame| *frame != [0.75; 2]));
                if output.iter().all(|frame| *frame == [0.5; 2]) {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "stopped position did not resume"
                );
                std::thread::yield_now();
            }
        } else {
            if action == GatedPageAction::SeekCold {
                while control.status.position.load(Acquire) < destination {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "cold seek did not apply"
                    );
                    std::thread::yield_now();
                    measured_render(&mut data, &mut output);
                }
            }
            assert_eq!(
                control.status.stream_applied_command_prefix.load(Acquire),
                seek
            );
            if action == GatedPageAction::Seek {
                assert_eq!(
                    output, [[0.75; 2]; 256],
                    "late old page must not reach the output"
                );
                assert_eq!(control.status.position.load(Acquire), destination + 512);
            } else {
                assert_stream_seek_ramp_in(&output, 0.75);
                assert_eq!(control.status.position.load(Acquire), destination + 256);
                for _ in 0..3 {
                    measured_render(&mut data, &mut output);
                    assert_eq!(output, [[0.75; 2]; 256]);
                }
            }
        }
    } else {
        release.send(()).unwrap();
        loop {
            measured_render(&mut data, &mut output);
            if control.status.position.load(Acquire) > held_position {
                assert!(output[0][0] > 0.0 && output[0][0] < 0.25);
                assert!(output.windows(2).all(|pair| pair[1][0] >= pair[0][0]));
                assert_eq!(output[255], [0.25; 2]);
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "released page did not render"
            );
            std::thread::yield_now();
        }
    }
    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    loop {
        measured_render(&mut data, &mut output);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "domain did not retire"
        );
        std::thread::yield_now();
    }
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
}

#[test]
fn compensated_demand_retries_a_smaller_window_at_page_capacity() {
    let _serial = serial();
    let mut snapshot = super::readiness::project_with_frames(8192).snapshot();
    let clips = match &mut snapshot.tracks[0].content {
        hex_project::TrackContentSnapshot::Audio(clips) => clips,
        hex_project::TrackContentSnapshot::Hybrid { audio_clips, .. } => audio_clips,
        _ => panic!("audio fixture"),
    };
    clips[0].source_offset = 4095;
    clips[0].source_length = 4097;
    clips[0].duration = 4097;
    clips[0].fade = hex_project::ClipFade::neutral(4097).unwrap();
    snapshot.tracks[0].devices.clear();
    snapshot.tracks[0]
        .devices
        .push(hex_project::DeviceSnapshot {
            modulation: Default::default(),
            parent: None,
            automation: Vec::new(),
            comparison: None,
            id: snapshot.next_id,
            bypassed: false,
            state: hex_engine::default_native_device_state(
                hex_lattice_contract::DeviceTypeId::from_static("hex.limiter"),
            )
            .unwrap(),
        });
    snapshot.next_id += 1;
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let asset = project.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::with_frames(8192);
    let definition = wav.definition(asset, 11);
    let store = ResidentDeviceAssets::default();
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8_000_000,
                max_construction_peak_data_bytes: 8_000_000,
            },
            1,
            4096,
        )
        .unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair(definition.clone()),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 1,
            },
        )
        .unwrap_or_else(|_| panic!("source registration"));
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let revision = control
        .publish_with_admission_and_source_on_control(
            compile(&project, definition.metadata, &store),
            PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 3,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("publication"));
    control.command(PlaybackCommand::Play).unwrap();
    let mut collected = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while collected.len() < 512 {
        let mut output = [[0.0; 2]; 256];
        let before = control.status.performance_frame.load(Acquire);
        measured_render(&mut data, &mut output);
        assert!(!control.status.stream_readiness_refused.load(Acquire));
        assert!(control.status.rejected_revision().is_none());
        let after = control.status.performance_frame.load(Acquire);
        let count = usize::try_from(after - before).unwrap();
        collected.extend_from_slice(&output[..count]);
        assert!(
            std::time::Instant::now() < deadline,
            "stream made no progress"
        );
        std::thread::yield_now();
    }
    assert_eq!(control.status.applied_revision.load(Acquire), revision);
    assert!(collected[..72].iter().all(|frame| *frame == [0.0; 2]));
    assert!(collected[72..512].iter().all(|frame| *frame == [0.25; 2]));
    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        measured_render(&mut data, &mut [[0.0; 2]; 256]);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(std::time::Instant::now() < deadline, "source reclamation");
        std::thread::yield_now();
    }
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(0));
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn refused_parameter_successor_reenables_predecessor_launch_prewarm() {
    let _serial = serial();
    let mut snapshot = super::readiness::project_with_frames(12288).snapshot();
    let scene = snapshot.next_id;
    let clip = scene + 1;
    snapshot.next_id += 2;
    snapshot.session.scenes.push(hex_project::SceneSnapshot {
        timeline: None,
        alternative_origin: None,
        id: scene,
        name: "launch".into(),
    });
    snapshot
        .session
        .cells
        .push(hex_project::SessionCellSnapshot {
            track: snapshot.tracks[0].id,
            scene,
            content: hex_project::SessionCellContentSnapshot::Audio(
                hex_project::SessionAudioClipSnapshot {
                    loop_range: None,
                    active: true,
                    flavor: hex_project::ClipFlavor::default(),
                    gain: hex_project::ClipGain::UNITY,
                    id: clip,
                    name: "future".into(),
                    asset: snapshot.assets[0].id,
                    source_start: 8192,
                    source_end: 12288,
                },
            ),
        });
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let hex_project::SessionCellContent::Audio(clip) = project.session_cells()[0].content() else {
        panic!("audio clip")
    };
    let clip = clip.id();
    let asset = project.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::with_frames(12288);
    let definition = wav.definition(asset, 11);
    let metadata = definition.metadata.clone();
    let store = ResidentDeviceAssets::default();
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 3,
    };
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            2,
            4096,
        )
        .unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair_with_pool(vec![definition], 3),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 2,
            },
        )
        .unwrap_or_else(|_| panic!("source registration"));
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let revision = control
        .publish_with_admission_and_source_on_control(
            compile(&project, metadata.clone(), &store),
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut output = [[0.0; 2]; 32];
    while control.status.position.load(Acquire) < 64 {
        measured_render(&mut data, &mut output);
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    let ticket = control
        .session_command_with_ticket(hex_engine::SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: hex_engine::LaunchQuantization::FourQuarter,
        })
        .unwrap();
    measured_render(&mut data, &mut output);
    assert_eq!(
        control.status.stream_scheduled_command.load(Acquire),
        ticket
    );
    let pinned = |data: &mut crate::native_callback_owner::Guard<
        crate::native_callback_owner::NativeCallbackOwner,
    >| {
        let mut pinned = false;
        let counted = allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|callback, _| {
                let (active_slot, domain_pages, _, stream_prefix) =
                    callback.custody.stream_render_parts_mut();
                if let Some(mut active) = active_slot.and_then(ActivePublication::stream_view) {
                    pinned = active.test_launch_prewarm_protected(domain_pages, stream_prefix);
                }
            });
        });
        assert_eq!(
            (
                counted.count_total,
                counted.bytes_total,
                counted.count_current,
                counted.bytes_current
            ),
            (0, 0, 0, 0)
        );
        pinned
    };
    while !pinned(&mut data) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    // Simulate the earlier preflight of this exact successor. The callback's
    // rejection below must restore the retained graph's pending schedule.
    data.owner_mut().unwrap().run(|callback, _| {
        let (active_slot, domain_pages) = callback.custody.active_and_domain_pages_mut();
        active_slot
            .unwrap()
            .stream_view()
            .unwrap()
            .publication_replaces_prewarm(domain_pages);
    });
    control
        .status
        .ordinary_native_revision
        .store(revision, Release);
    let (source, epoch) = control.status.native_parameter_source(true).unwrap();
    let candidate = control
        .publish_with_admission_and_source_on_control(
            compile(&project, metadata.clone(), &store),
            PublicationPolicy::InheritUnderNativeParameter {
                source,
                transport_epoch: epoch + 1,
                playing: true,
            },
            hex_engine::AudioSourceContext {
                editor_revision: context.editor_revision + 1,
                ..context
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    while control
        .status
        .rejected_revision()
        .is_none_or(|(id, _)| id != candidate)
    {
        measured_render(&mut data, &mut output);
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(control.status.applied_revision.load(Acquire), revision);
    while !pinned(&mut data) {
        assert!(
            std::time::Instant::now() < deadline,
            "retained launch never regained prewarm"
        );
        std::thread::yield_now();
    }
    assert_eq!(
        control.status.stream_scheduled_command.load(Acquire),
        ticket
    );
    assert_eq!(control.status.stream_activated_command.load(Acquire), 0);
    control.reclaim();
    let candidate = control
        .publish_with_admission_and_source_on_control(
            compile(&project, metadata, &store),
            PublicationPolicy::InheritUnderNativeParameter {
                source,
                transport_epoch: epoch,
                playing: true,
            },
            hex_engine::AudioSourceContext {
                editor_revision: context.editor_revision + 1,
                ..context
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    // Receive the graph without stream preflight, then model an earlier
    // revocation before a command is admitted on the predecessor.
    data.owner_mut().unwrap().run(|callback, _| {
        callback.begin_block();
        assert!(callback.custody.deferred().is_some());
        let (active_slot, domain_pages) = callback.custody.active_and_domain_pages_mut();
        active_slot
            .unwrap()
            .stream_view()
            .unwrap()
            .publication_replaces_prewarm(domain_pages);
    });
    control
        .action_with_ticket(PlaybackAction::SetMetronome(true))
        .unwrap();
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    while !pinned(&mut data) {
        assert!(
            std::time::Instant::now() < deadline,
            "queued command stranded launch prewarm"
        );
        std::thread::yield_now();
    }
    assert_eq!(control.status.applied_revision.load(Acquire), revision);
    assert_eq!(
        control.status.stream_scheduled_command.load(Acquire),
        ticket
    );
    control.stop();
    while control
        .status
        .rejected_revision()
        .is_none_or(|(id, _)| id != candidate)
    {
        measured_render(&mut data, &mut output);
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    while control.recover_audio_candidate_domain(domain).is_none() {
        measured_render(&mut data, &mut output);
        control.reclaim();
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn cancelled_quantized_stream_releases_pending_candidate_pages() {
    rejected_quantized_stream_releases_pending_candidate_pages(false);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn stale_quantized_stream_releases_pending_candidate_pages() {
    rejected_quantized_stream_releases_pending_candidate_pages(true);
}

#[cfg(feature = "stream-test-support")]
fn rejected_quantized_stream_releases_pending_candidate_pages(stale: bool) {
    let _serial = serial();
    let frames = (hex_engine::STREAM_PAGE_FRAMES * 2) as u64;
    let project = super::readiness::project_with_frames(frames);
    let asset = project.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::with_frames(frames.try_into().unwrap());
    let definition = wav.definition(asset, 11);
    let metadata = definition.metadata.clone();
    let key = metadata.key();
    let (gate, entered, release) = hex_stream::test_support::PageGate::new(hex_stream::PageKey {
        source: key,
        page_index: 1,
    });
    let mut runtime = hex_stream::StreamRuntime::new_with_page_gate(
        hex_stream::StreamConfig::with_pool_pages(3),
        vec![definition],
        gate,
    )
    .unwrap();
    runtime
        .wait_until_ready(std::time::Duration::from_secs(2))
        .unwrap();
    let pair = runtime.split().ok().unwrap();
    let store = ResidentDeviceAssets::default();
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 3,
    };
    let (mut control, mut data, errors, mut retirement) = anchored();
    struct ReleaseGate(Option<std::sync::mpsc::SyncSender<()>>);
    impl Drop for ReleaseGate {
        fn drop(&mut self) {
            if let Some(release) = self.0.take() {
                let _ = release.try_send(());
            }
        }
    }
    let mut release = ReleaseGate(Some(release));
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            2,
            4096,
        )
        .unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            pair,
            hex_stream::StreamReadinessReservation {
                extents_per_role: 2,
            },
        )
        .unwrap_or_else(|error| panic!("domain registration: {}", error.reason));
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let old = control
        .publish_with_admission_and_source_on_control(
            compile(&project, metadata.clone(), &store),
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("old publication"));
    control.command(PlaybackCommand::Play).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut output = [[0.0; 2]; 8];
    loop {
        measured_render(&mut data, &mut output);
        if output.contains(&[0.25; 2]) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "initial page");
        std::thread::yield_now();
    }
    let mut next = compile(&project, metadata.clone(), &store);
    next.apply(PlaybackCommand::PlayFrom(
        hex_engine::STREAM_PAGE_FRAMES as u64,
    ));
    let fence = control.capture_fresh_runtime_fence().unwrap();
    let revision = control
        .publish_with_admission_and_source_on_control(
            next,
            PublicationPolicy::InstallQuantizedSeekWhenReady {
                fence,
                quantization: hex_engine::LaunchQuantization::Immediate,
            },
            hex_engine::AudioSourceContext {
                editor_revision: 4,
                ..context
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("candidate publication"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut pending = false;
    while !pending {
        measured_render(&mut data, &mut output);
        data.owner_mut().unwrap().run(|callback, _| {
            pending = callback
                .deferred_ordinary()
                .and_then(|p| p.streams.as_ref())
                .is_some_and(|s| s.has_install_pending());
        });
        assert!(
            std::time::Instant::now() < deadline,
            "candidate reservation"
        );
        std::thread::yield_now();
    }
    assert_eq!(control.status.applied_revision.load(Acquire), old);
    assert!(
        entered
            .recv_timeout(std::time::Duration::from_millis(500))
            .is_ok()
    );
    let reason = if stale {
        control.command(PlaybackCommand::Play).unwrap();
        PlaybackHandoffRejection::RuntimeFenceChanged
    } else {
        assert_eq!(
            control.cancel_fresh_runtime_publication(revision),
            FreshRuntimeCancellationResult::Cancelled
        );
        PlaybackHandoffRejection::FreshRuntimeCancelled
    };
    measured_render(&mut data, &mut output);
    assert_eq!(control.status.rejected_revision(), Some((revision, reason)));
    assert_eq!(control.status.applied_revision.load(Acquire), old);
    assert!(output.contains(&[0.25; 2]), "old stream continues");
    let returned = control.publication.retired.as_mut().unwrap().pop().unwrap();
    let ReturnedPublication::Ordinary(ref publication) = returned else {
        panic!("returned candidate")
    };
    let pending_after_return = publication.streams.as_ref().unwrap().has_install_pending();
    release.0.take().unwrap().send(()).unwrap();
    assert!(
        !pending_after_return,
        "cancelled candidate must release its page reservation"
    );
    control.publication.held_control_return = Some(returned);
    control.reclaim();
    let mut retry = compile(&project, metadata, &store);
    retry.apply(PlaybackCommand::PlayFrom(
        hex_engine::STREAM_PAGE_FRAMES as u64,
    ));
    let fence = control.capture_fresh_runtime_fence().unwrap();
    let retry_revision = control
        .publish_with_admission_and_source_on_control(
            retry,
            PublicationPolicy::InstallQuantizedSeekWhenReady {
                fence,
                quantization: hex_engine::LaunchQuantization::Immediate,
            },
            hex_engine::AudioSourceContext {
                editor_revision: 5,
                ..context
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("retry publication"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while control.status.applied_revision.load(Acquire) != retry_revision {
        measured_render(&mut data, &mut output);
        assert!(
            std::time::Instant::now() < deadline,
            "released page must admit the next candidate"
        );
        std::thread::yield_now();
    }
    assert!(output.contains(&[0.25; 2]));
    control.reclaim();
    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    loop {
        measured_render(&mut data, &mut output);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(std::time::Instant::now() < deadline, "source reclamation");
        std::thread::yield_now();
    }
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn ordinary_file_removal_cancellation_restores_the_running_stage() {
    ordinary_file_removal_rollback(true);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn ordinary_file_removal_missed_page_restores_the_running_stage() {
    ordinary_file_removal_rollback(false);
}

#[cfg(feature = "stream-test-support")]
fn ordinary_file_removal_rollback(cancel: bool) {
    use hex_lattice_contract::NativeDeviceMetadata;
    use hex_project::{Command, Created, Editor};
    use std::time::{Duration, Instant};

    let _serial = serial();
    const PAGE: usize = hex_engine::STREAM_PAGE_FRAMES;
    const QUANTUM: usize = 64;
    let wav = stream_fixture::Wav::with_frames((PAGE * 3) as u32);
    let project = super::readiness::project_with_frames((PAGE * 3) as u64);
    let asset = project.assets().next().unwrap().id();
    let definition = wav.definition(asset, 11);
    let metadata = definition.metadata.clone();
    let (gate, entered, release) = hex_stream::test_support::PageGate::new(hex_stream::PageKey {
        source: metadata.key(),
        page_index: 1,
    });
    let store = ResidentDeviceAssets::default();
    let mut editor = Editor::new(project, 8).unwrap();
    let Created::Device(room) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_devices::reverb::REVERB_DEFINITION
                    .default_state()
                    .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("reverb");
    };
    let wet = compile(editor.project(), metadata.clone(), &store);
    editor
        .execute(Command::from(hex_project::DeviceCommand::RemoveDevice(
            room,
        )))
        .unwrap();

    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            3,
            PAGE,
        )
        .unwrap();
    let domain = control
        .begin_audio_candidate_domain_preparation_with_gate(
            hex_stream::StreamConfig::with_pool_pages(4),
            vec![definition],
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
            gate,
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match control
            .poll_audio_candidate_domain_preparation(domain)
            .unwrap()
        {
            crate::AudioCandidateDomainPreparationProgress::Ready => break,
            crate::AudioCandidateDomainPreparationProgress::Verifying => {}
            other => panic!("stream catalog: {other:?}"),
        }
        assert!(Instant::now() < deadline, "stream catalog timed out");
        std::thread::yield_now();
    }
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let old_context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 3,
    };
    control
        .publish_with_admission_and_source_on_control(
            wet,
            PublicationPolicy::InstallFreshRuntime,
            old_context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let mut pcm = [[0.0; 2]; QUANTUM];
    let cut = (PAGE - 2 * QUANTUM) as u64;
    while control.status.position.load(Acquire) < cut {
        measured_render(&mut data, &mut pcm);
        assert!(
            Instant::now() < deadline,
            "predecessor did not reach the cut"
        );
        std::thread::yield_now();
    }
    assert_eq!(control.status.position.load(Acquire), cut);
    let predecessor = control.status.recording_source().unwrap();
    let submit = |control: &mut PublicationControl, editor_revision| {
        let revision = control
            .publish_device_insert_with_receipt_on_control(
                compile(editor.project(), metadata.clone(), &store),
                PublicationPolicy::DeviceInsert {
                    predecessor,
                    fence: control.capture_fresh_runtime_fence().unwrap(),
                },
                hex_engine::AudioSourceContext {
                    editor_revision,
                    ..old_context
                },
                Instant::now() + std::time::Duration::from_secs(10),
                |_| {},
                |_| Ok::<_, ()>(()),
            )
            .unwrap();
        control.fresh_runtime_receipt(revision).unwrap()
    };
    let receipt = submit(&mut control, 4);
    measured_render(&mut data, &mut pcm);
    data.owner_mut().unwrap().run(|callback, _| {
        assert!(
            callback
                .deferred_ordinary()
                .unwrap()
                .playback
                .native_removal_started()
        );
    });
    assert_eq!(receipt.state(), PublicationReceiptState::Pending);
    if cancel {
        assert_eq!(receipt.cancel(), FreshRuntimeCancellationResult::Cancelled);
        measured_render(&mut data, &mut pcm);
    }
    while receipt.state() == PublicationReceiptState::Pending {
        measured_render(&mut data, &mut pcm);
        assert!(Instant::now() < deadline, "removal did not terminate");
    }
    assert_eq!(
        receipt.state(),
        if cancel {
            PublicationReceiptState::Cancelled
        } else {
            PublicationReceiptState::Refused(PlaybackHandoffRejection::StreamedPagesNotReady)
        }
    );
    assert_eq!(control.status.recording_source(), Some(predecessor));
    assert!(control.status.playing.load(Acquire));
    assert_eq!(control.reclaim(), 1);

    // The same still-running stage must be able to fade again after the
    // worker releases the first page beyond the original render window.
    entered.recv_timeout(Duration::from_millis(300)).unwrap();
    release.send(()).unwrap();
    while control.status.position.load(Acquire) < (PAGE + QUANTUM) as u64 {
        measured_render(&mut data, &mut pcm);
        assert!(Instant::now() < deadline, "old output did not resume");
        std::thread::yield_now();
    }
    let retry = submit(&mut control, 5);
    while retry.state() == PublicationReceiptState::Pending {
        measured_render(&mut data, &mut pcm);
        assert!(Instant::now() < deadline, "restored stage did not fade");
    }
    assert_eq!(retry.state(), PublicationReceiptState::Installed);
    assert_eq!(
        control
            .status
            .recording_source()
            .unwrap()
            .context
            .editor_revision,
        5
    );
    assert_eq!(
        control.status.recording_source().unwrap().output_identity,
        predecessor.output_identity
    );

    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        measured_render(&mut data, &mut pcm);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(Instant::now() < deadline, "source reclamation");
        std::thread::yield_now();
    }
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(0));
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
}

#[test]
fn sixteen_aligned_streamed_tracks_cross_page_boundary_with_zero_starved_callbacks() {
    let _serial = serial();
    use std::time::Duration;
    const TRACKS: usize = 16;
    const PAGES: u64 = 3;
    const QUANTUM: usize = 256;
    const PCM_SAMPLE: i16 = 1024;
    let frames = PAGES * hex_engine::STREAM_PAGE_FRAMES as u64;

    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 4).unwrap();
    let mut wavs = Vec::with_capacity(TRACKS);
    let mut definitions = Vec::with_capacity(TRACKS);
    let mut metadata = Vec::with_capacity(TRACKS);
    for idx in 0..TRACKS {
        let hex_project::Created::Track(track) = editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack {
                    name: format!("stream-{idx}"),
                },
            ))
            .unwrap()
        else {
            panic!("track");
        };
        let wav = stream_fixture::Wav::with_samples(frames as u32, |_| PCM_SAMPLE);
        let hex_project::Created::Asset(asset) = editor
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::AddAsset {
                    path: format!("stream-{idx}.wav").into(),
                    sample_rate: 48_000,
                    frames,
                },
            ))
            .unwrap()
        else {
            panic!("asset");
        };
        editor
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::PlaceClip {
                    track,
                    asset,
                    start: 0,
                    duration: frames,
                    source_offset: 0,
                    source_length: frames,
                    looping: false,
                },
            ))
            .unwrap();
        let def = wav.definition(asset, 21);
        metadata.push(def.metadata.clone());
        definitions.push(def);
        wavs.push(wav);
    }

    let store = ResidentDeviceAssets::default();
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 32 * 1024 * 1024,
                max_construction_peak_data_bytes: 32 * 1024 * 1024,
            },
            63,
            64 * 1024,
        )
        .unwrap();
    let domain = control
        .begin_audio_candidate_domain_preparation(
            hex_stream::StreamConfig::with_pool_pages(64),
            definitions,
            hex_stream::StreamReadinessReservation {
                extents_per_role: 63,
            },
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match control
            .poll_audio_candidate_domain_preparation(domain)
            .unwrap()
        {
            crate::AudioCandidateDomainPreparationProgress::Ready => break,
            crate::AudioCandidateDomainPreparationProgress::Verifying => {}
            other => panic!("unexpected preparation: {other:?}"),
        }
        assert!(Instant::now() < deadline, "catalog did not seal");
        std::thread::yield_now();
    }
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let revision = control
        .publish_with_admission_and_source_on_control(
            compile_sources(editor.project(), metadata, &store),
            PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 21,
                editor_revision: 1,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("16-track source publication"));

    let mut output = [[0.0; 2]; QUANTUM];
    while control.status.applied_revision.load(Acquire) != revision {
        measured_render(&mut data, &mut output);
        assert!(Instant::now() < deadline, "16-track graph did not install");
        std::thread::sleep(Duration::from_millis(1));
    }

    control.command(PlaybackCommand::Play).unwrap();
    while control.status.position.load(Acquire) == 0 {
        measured_render(&mut data, &mut output);
        assert!(
            Instant::now() < deadline,
            "initial 16-track play did not start"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let starved_after_start = control.status.stream_starved_callbacks.load(Relaxed);

    // Pace 256-frame callbacks (~2 ms apart, tighter than real 5.33 ms @ 48 kHz)
    // across both 4096-frame page boundaries (0->1 and 1->2).
    let expected = [TRACKS as f32 * (f32::from(PCM_SAMPLE) / 32_768.0); 2];
    while control.status.position.load(Acquire) < frames {
        let remaining = (frames - control.status.position.load(Acquire)) as usize;
        let block = remaining.min(QUANTUM);
        measured_render(&mut data, &mut output[..block]);
        for frame in &output[..block] {
            assert!(
                (frame[0] - expected[0]).abs() < 1e-3 && (frame[1] - expected[1]).abs() < 1e-3,
                "unexpected 16-track sample {:?}, expected {:?}",
                frame,
                expected
            );
        }
        assert!(Instant::now() < deadline, "16-track playback timed out");
        std::thread::sleep(Duration::from_millis(2));
    }

    assert_eq!(
        control.status.stream_starved_callbacks.load(Relaxed) - starved_after_start,
        0,
        "16 aligned streamed tracks must cross STREAM_PAGE_FRAMES with zero starved callbacks"
    );

    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    let shutdown_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        measured_render(&mut data, &mut output);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(Instant::now() < shutdown_deadline, "16-track reclamation");
        std::thread::yield_now();
    }
    drop(wavs);
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
}

#[test]
fn mid_arrangement_clip_entry_and_loop_wrap_render_with_zero_starved_callbacks() {
    let _serial = serial();
    use std::time::Duration;
    const PAGE: u64 = hex_engine::STREAM_PAGE_FRAMES as u64;
    const LOOP_END: u64 = 8 * PAGE;
    const POOL_PAGES: usize = 20;
    const QUANTUM: usize = 256;
    const PCM_SAMPLE: i16 = 1024;
    // Total distinct pages across one loop pass = 8 + 6 + 4 + 4 = 22 > 19 cached pages,
    // guaranteeing Track 0's page 0 is evicted before the loop wraps unless prefetched.
    let specs: [(u64, u64); 4] = [
        (0, LOOP_END),
        (2 * PAGE + 500, LOOP_END - (2 * PAGE + 500)),
        (4 * PAGE + 100, LOOP_END - (4 * PAGE + 100)),
        (4 * PAGE + 100, LOOP_END - (4 * PAGE + 100)),
    ];

    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 16).unwrap();
    editor
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::SetLoopRegion {
                start: 0,
                end: LOOP_END,
                enabled: true,
            },
        ))
        .unwrap();
    let mut wavs = Vec::with_capacity(specs.len());
    let mut definitions = Vec::with_capacity(specs.len());
    let mut metadata = Vec::with_capacity(specs.len());
    for (idx, &(start, duration)) in specs.iter().enumerate() {
        let hex_project::Created::Track(track) = editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack {
                    name: format!("entry-{idx}"),
                },
            ))
            .unwrap()
        else {
            panic!("track");
        };
        let wav = stream_fixture::Wav::with_samples(duration as u32, |_| PCM_SAMPLE);
        let hex_project::Created::Asset(asset) = editor
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::AddAsset {
                    path: format!("entry-{idx}.wav").into(),
                    sample_rate: 48_000,
                    frames: duration,
                },
            ))
            .unwrap()
        else {
            panic!("asset");
        };
        editor
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::PlaceClip {
                    track,
                    asset,
                    start,
                    duration,
                    source_offset: 0,
                    source_length: duration,
                    looping: false,
                },
            ))
            .unwrap();
        let def = wav.definition(asset, 22);
        metadata.push(def.metadata.clone());
        definitions.push(def);
        wavs.push(wav);
    }

    let store = ResidentDeviceAssets::default();
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 32 * 1024 * 1024,
                max_construction_peak_data_bytes: 32 * 1024 * 1024,
            },
            POOL_PAGES - 1,
            64 * 1024,
        )
        .unwrap();
    let domain = control
        .begin_audio_candidate_domain_preparation(
            hex_stream::StreamConfig::with_pool_pages(POOL_PAGES),
            definitions,
            hex_stream::StreamReadinessReservation {
                extents_per_role: POOL_PAGES - 1,
            },
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match control
            .poll_audio_candidate_domain_preparation(domain)
            .unwrap()
        {
            crate::AudioCandidateDomainPreparationProgress::Ready => break,
            crate::AudioCandidateDomainPreparationProgress::Verifying => {}
            other => panic!("unexpected preparation: {other:?}"),
        }
        assert!(Instant::now() < deadline, "catalog did not seal");
        std::thread::yield_now();
    }
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let revision = control
        .publish_with_admission_and_source_on_control(
            compile_sources(editor.project(), metadata, &store),
            PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 22,
                editor_revision: 1,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("entry/loop source publication"));

    let mut output = [[0.0; 2]; QUANTUM];
    while control.status.applied_revision.load(Acquire) != revision {
        measured_render(&mut data, &mut output);
        assert!(Instant::now() < deadline, "graph did not install");
        std::thread::sleep(Duration::from_millis(1));
    }

    control.command(PlaybackCommand::Play).unwrap();
    while control.status.position.load(Acquire) == 0 {
        measured_render(&mut data, &mut output);
        assert!(Instant::now() < deadline, "initial play did not start");
        std::thread::sleep(Duration::from_millis(1));
    }
    let starved_after_start = control.status.stream_starved_callbacks.load(Relaxed);

    // Advance across all mid-arrangement clip entries, across the loop wrap
    // (LOOP_END -> 0), and one full page into the second pass.
    let target_callbacks = ((LOOP_END + PAGE) as usize) / QUANTUM;
    let mut wrapped = false;
    let mut prev_pos = control.status.position.load(Acquire);
    let mut first_starvation = None;
    for _ in 0..target_callbacks {
        measured_render(&mut data, &mut output);
        let pos = control.status.position.load(Acquire);
        if control.status.stream_starved_callbacks.load(Relaxed) > starved_after_start {
            first_starvation.get_or_insert((prev_pos, pos));
        }
        if pos < prev_pos {
            wrapped = true;
        }
        prev_pos = pos;
        assert!(Instant::now() < deadline, "loop playback timed out");
        // A 256-frame callback at 48 kHz gives the worker 5.33 ms. The
        // headless loop must not consume content five times faster.
        std::thread::sleep(Duration::from_secs_f64(QUANTUM as f64 / 48_000.0));
    }
    assert!(wrapped, "playback must wrap across the arrangement loop");
    assert_eq!(
        control.status.stream_starved_callbacks.load(Relaxed) - starved_after_start,
        0,
        "mid-arrangement clip entries and arrangement loop wrap must incur zero starved callbacks, first {first_starvation:?}"
    );

    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    let shutdown_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        measured_render(&mut data, &mut output);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(Instant::now() < shutdown_deadline, "reclamation");
        std::thread::yield_now();
    }
    drop(wavs);
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
}

#[test]
fn verified_to_ordinary_continuous_handoff_preserves_output_domain_and_refuses_competing_publishers()
 {
    let _serial = serial();
    let (project, _) = utility_fixture::project();
    let mut snapshot = project.snapshot();
    snapshot.tracks[0].devices.clear();
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let asset = project.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::new();
    let definition = wav.definition(asset, 11);
    let verified_context = hex_engine::AudioSourceContext {
        project_generation: 3,
        editor_revision: 1,
    };
    let mut owner = stream_fixture::owner_with_context(
        &project,
        definition.metadata.clone(),
        Some(verified_context),
    );
    let verified_identity = owner.identity();
    let verified = reservation(&mut owner);
    let ordinary = resource_limits();
    let total = hex_engine::AudioStorageLedgerReservation {
        data_rows: verified.data_rows + ordinary.data_rows + 1024,
        handle_rows: verified.handle_rows + ordinary.handle_rows,
        root_rows: 1 + ordinary.root_rows,
        max_retained_bytes: verified.max_retained_data_bytes
            + ordinary.max_retained_bytes
            + 1024 * 1024,
        max_construction_peak_bytes: verified.max_construction_peak_data_bytes
            + ordinary.max_construction_peak_bytes
            + 1024 * 1024,
    };

    let (control, callback) = channel(48_000).unwrap();
    let root = control.native_candidate_root();
    let (mut data, errors, terminals, mut client, mut publication) =
        crate::native_callback_owner::reserve_native_worker(control, callback, None);
    let mut retirement = crate::native_callback_owner::NativeRetirement::new(terminals, root);
    let control = publication.control().unwrap();
    let output_identity = control.output_identity().unwrap();
    control.enable_native_custody().unwrap();
    control
        .configure_combined_publication_on_control(verified, ordinary, 3, 4096, total)
        .unwrap();
    control.configure_audio_candidate_streaming(3).unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair(definition.clone()),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .ok()
        .unwrap();
    measured_block(&mut data);

    let verified_ticket = control
        .stage_eligible_audio_candidate(owner, vec![domain], PublicationPolicy::InheritRuntime, 3)
        .ok()
        .unwrap();
    assert!(client.activate());
    client.command(PlaybackCommand::Play).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let output = measured_block(&mut data);
        if output.iter().any(|frame| frame[0] != 0.0) {
            break;
        }
        assert!(Instant::now() < deadline, "verified source did not play");
        std::thread::yield_now();
    }
    let predecessor = control
        .status
        .applied_audio_source()
        .expect("installed verified audio source");
    assert_eq!(predecessor.output_identity, output_identity);
    assert_eq!(predecessor.context, verified_context);
    assert!(!control.status.ordinary_owner_active());

    let store = ResidentDeviceAssets::default();
    let handoff_context = hex_engine::AudioSourceContext {
        project_generation: 4,
        editor_revision: 1,
    };

    // Refusals on control must preserve the active verified graph and output.
    let wrong_output = compile(&project, definition.metadata.clone(), &store);
    let err = control
        .publish_ordinary_handoff_from_verified_on_control(
            wrong_output,
            output_identity + 1,
            Some(predecessor),
            handoff_context,
            |_| Ok::<(), &'static str>(()),
        )
        .unwrap_err();
    assert!(matches!(
        err,
        AdmittedPublishError::Publication(PublishError {
            reason: "ordinary handoff output identity mismatch",
            ..
        })
    ));

    let stale_predecessor = AppliedAudioSource {
        context: hex_engine::AudioSourceContext {
            project_generation: 3,
            editor_revision: 99,
        },
        ..predecessor
    };
    let stale_graph = compile(&project, definition.metadata.clone(), &store);
    let err = control
        .publish_ordinary_handoff_from_verified_on_control(
            stale_graph,
            output_identity,
            Some(stale_predecessor),
            handoff_context,
            |_| Ok::<(), &'static str>(()),
        )
        .unwrap_err();
    assert!(matches!(
        err,
        AdmittedPublishError::Publication(PublishError {
            reason: "ordinary handoff predecessor source changed",
            ..
        })
    ));

    let vacant_mismatch = compile(&project, definition.metadata.clone(), &store);
    let err = control
        .publish_ordinary_handoff_from_verified_on_control(
            vacant_mismatch,
            output_identity,
            None,
            handoff_context,
            |_| Ok::<(), &'static str>(()),
        )
        .unwrap_err();
    assert!(matches!(
        err,
        AdmittedPublishError::Publication(PublishError {
            reason: "ordinary handoff requires its exact active verified source",
            ..
        })
    ));

    let refused_admit = compile(&project, definition.metadata.clone(), &store);
    let err = control
        .publish_ordinary_handoff_from_verified_on_control(
            refused_admit,
            output_identity,
            Some(predecessor),
            handoff_context,
            |_| Err("admission refused"),
        )
        .unwrap_err();
    assert!(matches!(
        err,
        AdmittedPublishError::Admission {
            reason: "admission refused",
            ..
        }
    ));

    let wrong_rate = Playback::new(hex_engine::Project::new(44_100, vec![]).unwrap());
    let err = control
        .publish_ordinary_handoff_from_verified_on_control(
            wrong_rate,
            output_identity,
            Some(predecessor),
            handoff_context,
            |_| Ok::<(), &'static str>(()),
        )
        .unwrap_err();
    assert!(matches!(
        err,
        AdmittedPublishError::Publication(PublishError {
            reason: "playback rate differs from device",
            ..
        })
    ));

    let uncatalogued_wav = stream_fixture::Wav::new();
    let uncatalogued_def = uncatalogued_wav.definition(asset, 99);
    let uncatalogued_graph = compile(&project, uncatalogued_def.metadata.clone(), &store);
    let err = control
        .publish_ordinary_handoff_from_verified_on_control(
            uncatalogued_graph,
            output_identity,
            Some(predecessor),
            handoff_context,
            |_| Ok::<(), &'static str>(()),
        )
        .unwrap_err();
    assert!(matches!(
        err,
        AdmittedPublishError::Publication(PublishError {
            reason: "ordinary graph lacks its actual retained source catalog",
            ..
        })
    ));

    // Legacy publish and Client resident forwarding remain refused before handoff.
    let legacy_refused = control
        .publish(Playback::new(
            hex_engine::Project::new(48_000, vec![]).unwrap(),
        ))
        .unwrap_err();
    assert_eq!(
        legacy_refused.reason,
        "constructor publication does not adopt legacy playback"
    );
    let forward_refused = client
        .forward_resident_publication(
            Playback::new(hex_engine::Project::new(48_000, vec![]).unwrap()),
            PublicationPolicy::InheritRuntime,
            4,
        )
        .unwrap_err();
    assert_eq!(forward_refused.reason, "resident publication unavailable");

    // Active verified graph still renders uninterrupted after every refusal.
    assert_eq!(control.status.applied_audio_source(), Some(predecessor));
    assert!(!control.status.ordinary_owner_active());
    client.command(PlaybackCommand::PlayFrom(0)).unwrap();
    let replay_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let still_playing = measured_block(&mut data);
        if still_playing.iter().any(|frame| frame[0] != 0.0) {
            break;
        }
        assert!(
            Instant::now() < replay_deadline,
            "verified source stopped after refusals"
        );
        std::thread::yield_now();
    }

    // Now perform the actual same-rate continuous verified-to-ordinary handoff.
    let handoff_graph = compile(&project, definition.metadata.clone(), &store);
    let handoff_revision = control
        .publish_ordinary_handoff_from_verified_on_control(
            handoff_graph,
            output_identity,
            Some(predecessor),
            handoff_context,
            |_| Ok::<(), &'static str>(()),
        )
        .unwrap();
    assert!(control.status.publication_in_flight());

    // Competing verified staging is refused while handoff is pending.
    let competing_owner = stream_fixture::owner_with_context(
        &project,
        definition.metadata.clone(),
        Some(hex_engine::AudioSourceContext {
            project_generation: 3,
            editor_revision: 2,
        }),
    );
    let competing_err = control
        .stage_eligible_audio_candidate(
            competing_owner,
            vec![domain],
            PublicationPolicy::InheritRuntime,
            3,
        )
        .err()
        .expect("competing verified stage must refuse while handoff is pending");
    assert_eq!(competing_err.reason, "playback publication already pending");
    let competing_owner = competing_err.owner;

    // Drive callback with zero allocations until handoff installs.
    let handoff_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        measured_block(&mut data);
        if control.status.applied_revision.load(Acquire) == handoff_revision {
            break;
        }
        assert!(
            Instant::now() < handoff_deadline,
            "ordinary handoff did not install"
        );
        std::thread::yield_now();
    }
    assert!(control.status.ordinary_owner_active());
    assert!(!control.status.publication_in_flight());
    assert_eq!(control.status.applied_audio_source(), None);
    assert_eq!(
        control.status.recording_source(),
        Some(AppliedAudioSource {
            context: handoff_context,
            audio_revision: handoff_revision,
            output_identity,
        })
    );

    // Recover the displaced verified owner on control.
    let recover_deadline = Instant::now() + Duration::from_secs(2);
    let returned = loop {
        control.reclaim();
        if let Some(returned) = control.recover_audio_candidate(&verified_ticket) {
            break returned;
        }
        assert!(
            Instant::now() < recover_deadline,
            "displaced verified owner did not recover"
        );
        std::thread::yield_now();
    };
    assert_eq!(returned.disposed.identity(), verified_identity);
    assert_eq!(
        returned.return_kind,
        crate::AudioCandidateReturnKind::HandedOffToOrdinary
    );
    drop(returned);

    // Verified staging, duplicate handoff, and Client resident forwarding are all refused post-handoff.
    let post_verified_err = control
        .stage_eligible_audio_candidate(
            competing_owner,
            vec![domain],
            PublicationPolicy::InheritRuntime,
            3,
        )
        .err()
        .expect("verified staging must refuse after handoff");
    assert_eq!(
        post_verified_err.reason,
        "verified publication ended after ordinary handoff"
    );
    drop(post_verified_err);
    let duplicate_handoff = control
        .publish_ordinary_handoff_from_verified_on_control(
            compile(&project, definition.metadata.clone(), &store),
            output_identity,
            None,
            handoff_context,
            |_| Ok::<(), &'static str>(()),
        )
        .unwrap_err();
    assert!(matches!(
        duplicate_handoff,
        AdmittedPublishError::Publication(PublishError {
            reason: "ordinary owner handoff already completed",
            ..
        })
    ));
    let post_forward_err = client
        .forward_resident_publication(
            Playback::new(hex_engine::Project::new(48_000, vec![]).unwrap()),
            PublicationPolicy::InheritRuntime,
            4,
        )
        .unwrap_err();
    assert_eq!(post_forward_err.reason, "resident publication unavailable");

    // Ordinary playback now renders from the same retained streaming domain on the same output.
    client.command(PlaybackCommand::Play).unwrap();
    let play_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let output = measured_block(&mut data);
        if output.iter().any(|frame| frame[0] != 0.0) {
            break;
        }
        assert!(
            Instant::now() < play_deadline,
            "handed-off ordinary source did not play"
        );
        std::thread::yield_now();
    }

    // A subsequent ordinary worker edit succeeds on the exact same output and domain.
    let edit_context = hex_engine::AudioSourceContext {
        project_generation: 4,
        editor_revision: 2,
    };
    let edit_graph = compile(&project, definition.metadata.clone(), &store);
    let edit_revision = control
        .publish_with_admission_and_source_on_control(
            edit_graph,
            PublicationPolicy::InheritRuntime,
            edit_context,
            |_| Ok::<(), &'static str>(()),
        )
        .unwrap();
    let edit_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        measured_block(&mut data);
        if control.status.applied_revision.load(Acquire) == edit_revision {
            break;
        }
        assert!(
            Instant::now() < edit_deadline,
            "subsequent ordinary edit did not install"
        );
        std::thread::yield_now();
    }
    assert_eq!(
        control.status.recording_source(),
        Some(AppliedAudioSource {
            context: edit_context,
            audio_revision: edit_revision,
            output_identity,
        })
    );

    // Clean control-side shutdown, domain recovery, and resource book retirement.
    assert!(control.retire_audio_candidate_domain(domain));
    let book = control.take_device_resource_publication_on_shutdown();
    assert!(book.is_some());
    drop(data);
    drop(errors);
    let mut backend = Some(());
    let mut pending = false;
    let mut disposed = false;
    let _ = crate::lifecycle::test_dispose_backend(
        &mut backend,
        &mut pending,
        &mut disposed,
        &mut retirement,
        |_| Ok(()),
    )
    .unwrap();
    let cleanup_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(
            Instant::now() < cleanup_deadline,
            "domain recovery timed out"
        );
        std::thread::yield_now();
    }
    drop(book);
    client.close();
    publication.close();
    drop(client);
    drop(publication);
    finish(&mut retirement);
}

#[test]
fn verified_to_ordinary_handoff_callback_refusal_preserves_active_verified_graph() {
    let _serial = serial();
    let (project, _) = utility_fixture::project();
    let mut snapshot = project.snapshot();
    snapshot.tracks[0].devices.clear();
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let asset = project.assets().next().unwrap().id();
    let wav_a = stream_fixture::Wav::new();
    let def_a = wav_a.definition(asset, 11);
    let wav_b = stream_fixture::Wav::new();
    let def_b = wav_b.definition(asset, 22);
    let verified_context = hex_engine::AudioSourceContext {
        project_generation: 3,
        editor_revision: 1,
    };
    let mut owner = stream_fixture::owner_with_context(
        &project,
        def_a.metadata.clone(),
        Some(verified_context),
    );
    let verified_identity = owner.identity();
    let verified = reservation(&mut owner);
    let ordinary = resource_limits();
    let total = hex_engine::AudioStorageLedgerReservation {
        data_rows: verified.data_rows + ordinary.data_rows + 1024,
        handle_rows: verified.handle_rows + ordinary.handle_rows,
        root_rows: 1 + ordinary.root_rows,
        max_retained_bytes: verified.max_retained_data_bytes
            + ordinary.max_retained_bytes
            + 1024 * 1024,
        max_construction_peak_bytes: verified.max_construction_peak_data_bytes
            + ordinary.max_construction_peak_bytes
            + 1024 * 1024,
    };

    let (control, callback) = channel(48_000).unwrap();
    let root = control.native_candidate_root();
    let (mut data, errors, terminals, mut client, mut publication) =
        crate::native_callback_owner::reserve_native_worker(control, callback, None);
    let mut retirement = crate::native_callback_owner::NativeRetirement::new(terminals, root);
    let control = publication.control().unwrap();
    let output_identity = control.output_identity().unwrap();
    control.enable_native_custody().unwrap();
    control
        .configure_combined_publication_on_control(verified, ordinary, 3, 4096, total)
        .unwrap();
    control.configure_audio_candidate_streaming(3).unwrap();
    let domain_a = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair(def_a),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .ok()
        .unwrap();
    measured_block(&mut data);
    let domain_b = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair(def_b.clone()),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .ok()
        .unwrap();
    measured_block(&mut data);

    let verified_ticket = control
        .stage_eligible_audio_candidate(owner, vec![domain_a], PublicationPolicy::InheritRuntime, 3)
        .ok()
        .unwrap();
    assert!(client.activate());
    client.command(PlaybackCommand::Play).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let output = measured_block(&mut data);
        if output.iter().any(|frame| frame[0] != 0.0) {
            break;
        }
        assert!(Instant::now() < deadline, "verified source did not play");
        std::thread::yield_now();
    }
    let predecessor = control.status.applied_audio_source().unwrap();

    // Mutate wav_b on disk and mark the ordinary handoff candidate playing so
    // callback stream preflight demands page 0 and rejects with StreamSourceChanged.
    std::fs::write(&def_b.path, b"corrupted-by-external-writer").unwrap();
    let store = ResidentDeviceAssets::default();
    let mut handoff_graph = compile(&project, def_b.metadata.clone(), &store);
    handoff_graph.apply(PlaybackCommand::Play);
    let handoff_revision = control
        .publish_ordinary_handoff_from_verified_on_control(
            handoff_graph,
            output_identity,
            Some(predecessor),
            hex_engine::AudioSourceContext {
                project_generation: 4,
                editor_revision: 1,
            },
            |_| Ok::<(), &'static str>(()),
        )
        .unwrap();

    let refuse_deadline = Instant::now() + Duration::from_secs(2);
    let rejection = loop {
        measured_block(&mut data);
        if let Some(rejection) = control.status.rejected_revision()
            && rejection.0 == handoff_revision
        {
            break rejection;
        }
        assert!(
            Instant::now() < refuse_deadline,
            "handoff callback refusal did not arrive"
        );
        std::thread::yield_now();
    };
    assert_eq!(
        rejection,
        (
            handoff_revision,
            PlaybackHandoffRejection::StreamSourceChanged
        )
    );
    assert!(!control.status.ordinary_owner_active());
    assert!(!control.status.publication_in_flight());
    assert_eq!(control.status.applied_audio_source(), Some(predecessor));
    assert_eq!(
        control.status.applied_revision.load(Acquire),
        predecessor.audio_revision
    );

    // Control reclamation returns the refused ordinary graph cleanly.
    control.reclaim();
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(0));

    // Active verified graph still plays cleanly after callback refusal.
    client.command(PlaybackCommand::PlayFrom(0)).unwrap();
    let replay_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let still_playing = measured_block(&mut data);
        if still_playing.iter().any(|frame| frame[0] != 0.0) {
            break;
        }
        assert!(
            Instant::now() < replay_deadline,
            "verified source stopped after callback refusal"
        );
        std::thread::yield_now();
    }

    assert!(control.retire_audio_candidate_domain(domain_a));
    assert!(control.retire_audio_candidate_domain(domain_b));
    let book = control.take_device_resource_publication_on_shutdown();
    assert!(book.is_some());
    drop(data);
    drop(errors);
    let mut backend = Some(());
    let mut pending = false;
    let mut disposed = false;
    let _ = crate::lifecycle::test_dispose_backend(
        &mut backend,
        &mut pending,
        &mut disposed,
        &mut retirement,
        |_| Ok(()),
    )
    .unwrap();
    let cleanup_deadline = Instant::now() + Duration::from_secs(2);
    let returned = loop {
        control.reclaim();
        if let Some(returned) = control.recover_audio_candidate(&verified_ticket) {
            break returned;
        }
        assert!(Instant::now() < cleanup_deadline);
        std::thread::yield_now();
    };
    assert_eq!(returned.disposed.identity(), verified_identity);
    assert_eq!(
        returned.return_kind,
        crate::AudioCandidateReturnKind::FinalActive
    );
    drop(returned);
    for (idx, domain) in [domain_a, domain_b].into_iter().enumerate() {
        loop {
            control.reclaim();
            if let Some(report) = control.recover_audio_candidate_domain(domain) {
                assert!(report.worker_joined && report.accounting_complete);
                break;
            }
            assert!(
                Instant::now() < cleanup_deadline,
                "domain {idx} recovery timed out"
            );
            std::thread::yield_now();
        }
    }
    drop(book);
    client.close();
    publication.close();
    drop(client);
    drop(publication);
    finish(&mut retirement);
}

#[test]
fn quantized_streamed_section_launch_prewarms_destination_and_crossfades_on_time() {
    let _serial = serial();
    let page = hex_engine::STREAM_PAGE_FRAMES;
    let frames = (page * 3) as u64;
    let project = super::readiness::project_with_frames(frames);
    let asset = project.assets().next().unwrap().id();
    // Section A (page 0) is +0.25; Section B (page 2) is -0.5 so an uncrossfaded
    // cut produces a 0.75 single-sample step click.
    let wav = stream_fixture::Wav::with_samples(frames.try_into().unwrap(), |index| {
        if (index as usize) < 2 * page {
            8192
        } else {
            -16_384
        }
    });
    let source = wav.definition(asset, 31);
    let store = ResidentDeviceAssets::default();
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            3,
            4096,
        )
        .unwrap();
    let domain = control
        .begin_audio_candidate_domain_preparation(
            hex_stream::StreamConfig::with_pool_pages(8),
            vec![source.clone()],
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match control
            .poll_audio_candidate_domain_preparation(domain)
            .unwrap()
        {
            crate::AudioCandidateDomainPreparationProgress::Ready => break,
            crate::AudioCandidateDomainPreparationProgress::Verifying => {}
            other => panic!("unexpected preparation: {other:?}"),
        }
        assert!(std::time::Instant::now() < deadline, "catalog did not seal");
        std::thread::yield_now();
    }
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let context = hex_engine::AudioSourceContext {
        project_generation: 9,
        editor_revision: 1,
    };
    let a_revision = control
        .publish_with_admission_and_source_on_control(
            compile(&project, source.metadata.clone(), &store),
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("initial streamed graph"));
    let mut output = [[0.0; 2]; 256];
    while control.status.applied_revision.load(Acquire) != a_revision {
        measured_render(&mut data, &mut output);
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    control.command(PlaybackCommand::Play).unwrap();
    while control.status.position.load(Acquire) < 256 {
        measured_render(&mut data, &mut output);
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    let start_pos = control.status.position.load(Acquire);
    assert!(start_pos < 3_000, "must still be before the 1/32 boundary");

    // Prepare a quantized section jump to cold page 2 (2 * STREAM_PAGE_FRAMES).
    let destination = (2 * page) as u64;
    let (base, resources) = compile_with_resources(&project, vec![source.metadata], &store);
    let revision = Arc::clone(base.prepared_revision().unwrap());
    let region = hex_project::LoopRegion::new(destination, frames, true).unwrap();
    let candidate = Playback::from_interactive_arrangement_preroll(
        hex_engine::SessionPlayback::prepare_section_arrangement_preroll(
            revision,
            Some(&resources),
            region,
            16_000,
            &AtomicBool::new(false),
        )
        .unwrap(),
    )
    .unwrap();
    let fence = control.capture_fresh_runtime_fence().unwrap();
    let b_revision = control
        .publish_with_admission_and_source_on_control(
            candidate,
            PublicationPolicy::InstallQuantizedSeekWhenReady {
                fence,
                quantization: hex_engine::LaunchQuantization::ThirtySecond,
            },
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("quantized streamed section publication"));

    // First block schedules the cut at 3_000 and starts prewarming cold page 2.
    measured_render(&mut data, &mut output);
    assert_eq!(control.status.applied_revision.load(Acquire), a_revision);
    // Pump prewarm without advancing playback until cold page 2 is protected in
    // the candidate role (no wall-clock sleep).
    let prewarm_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let mut ready = false;
        data.owner_mut().unwrap().run(|callback, _| {
            callback.advance_ordinary_publication(Some(output.len()));
            let (deferred, _, domain_pages, _, _, _) = callback.custody.stream_install_parts_mut();
            if let Some(DeferredPublication::Ordinary(next)) = deferred {
                assert_eq!(next.scheduled_cut_frame, Some(3_000));
                ready = next
                    .streams
                    .as_mut()
                    .is_some_and(|streams| streams.prepare_commit(domain_pages).is_ok());
            }
        });
        if ready {
            break;
        }
        assert!(
            std::time::Instant::now() < prewarm_deadline,
            "prewarm_quantized_seek did not protect cold destination page before cut"
        );
        std::thread::yield_now();
    }
    // Advance up to the block immediately before 3_000.
    while control.status.position.load(Acquire) + 512 < 3_000 {
        measured_render(&mut data, &mut output);
        assert_eq!(control.status.applied_revision.load(Acquire), a_revision);
    }

    // Cross the exact 3_000-frame boundary and capture the seam PCM.
    let mut seam = Vec::new();
    let mut switched_at_block = None;
    for block in 0..8 {
        measured_render(&mut data, &mut output);
        assert!(
            !control.status.stream_buffering.load(Acquire),
            "prewarmed quantized section launch must never buffer"
        );
        seam.extend_from_slice(&output);
        if switched_at_block.is_none()
            && control.status.applied_revision.load(Acquire) == b_revision
        {
            switched_at_block = Some(block);
        }
    }
    assert!(
        switched_at_block.is_some_and(|block| block <= 2),
        "quantized streamed launch must land on the exact 3_000 boundary without missing the beat: {switched_at_block:?}"
    );
    let max_step = seam
        .windows(2)
        .map(|w| (w[1][0] - w[0][0]).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_step < 0.05,
        "quantized streamed cut must crossfade smoothly (got max step {max_step})"
    );
    assert_eq!(
        *seam.last().unwrap(),
        [-0.5, -0.5],
        "destination section must settle at full level after crossfade"
    );

    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    loop {
        measured_render(&mut data, &mut output);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(std::time::Instant::now() < deadline, "source reclamation");
        std::thread::yield_now();
    }
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(0));
    drop(data);
    drop(errors);
    let mut backend = Some(());
    let mut pending = false;
    let mut disposed = false;
    let _ = crate::lifecycle::test_dispose_backend(
        &mut backend,
        &mut pending,
        &mut disposed,
        &mut retirement,
        |_| Ok(()),
    )
    .unwrap();
    finish(&mut retirement);
}
