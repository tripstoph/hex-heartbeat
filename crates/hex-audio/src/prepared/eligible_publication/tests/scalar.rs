//! Actual sealed automation file -> shared scalar worker/domain -> ordinary
//! native publication/render/return path. Headless allocation and custody
//! evidence only; this does not establish physical callback deadlines.
use super::*;
use hex_lattice_contract::{DeviceAutomationTarget, DeviceTypeId};
use hex_project::{AutomationValue, Command, Created, Editor, LoopRegion};
use hex_storage::automation_draft::{
    AppliedEvent, CaptureClock, CompletedAutomationTake, DraftClock, DraftProvenance,
    DraftReadLimits, DraftTarget, DraftTerminal, DraftWriter,
};
use std::{collections::BTreeMap, path::PathBuf};

struct DraftFile(PathBuf);
impl Drop for DraftFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
fn scalar_source(
    project: &hex_project::Project,
    device: hex_project::DeviceId,
    target: DeviceAutomationTarget,
) -> (DraftFile, hex_stream::ScalarSourceDefinition) {
    scalar_source_with_value(project, device, target, 0.75)
}
fn scalar_source_with_value(
    project: &hex_project::Project,
    device: hex_project::DeviceId,
    target: DeviceAutomationTarget,
    value: f32,
) -> (DraftFile, hex_stream::ScalarSourceDefinition) {
    scalar_source_for_target(project, DraftTarget::Device { device, target }, value)
}
fn scalar_source_for_target(
    project: &hex_project::Project,
    target: DraftTarget,
    value: f32,
) -> (DraftFile, hex_stream::ScalarSourceDefinition) {
    scalar_source_for_target_with_id(project, target, value, 1)
}
fn scalar_source_for_target_with_id(
    project: &hex_project::Project,
    target: DraftTarget,
    value: f32,
    source_id: u64,
) -> (DraftFile, hex_stream::ScalarSourceDefinition) {
    let path = crate::test_temp::unique_path("hex-native-scalar");
    let mut writer = DraftWriter::create_with_clock(
        &path,
        project,
        target,
        DraftProvenance {
            sample_rate: 48_000,
            output_identity: 1,
            project_generation: 7,
            editor_revision: 3,
            audio_revision: 3,
            transport_epoch: 1,
            gesture_serial: 1,
        },
        CaptureClock {
            sample_rate: 48_000,
            loop_region: Some(LoopRegion::new(0, 12, true).unwrap()),
        },
    )
    .unwrap();
    writer
        .append(&[
            AppliedEvent {
                sequence: 1,
                performance_frame: 100,
                content_frame: 10,
                loop_pass: 0,
                value: AutomationValue::new(0.0).unwrap(),
            },
            AppliedEvent {
                sequence: 2,
                performance_frame: 102,
                content_frame: 0,
                loop_pass: 1,
                value: AutomationValue::new(value).unwrap(),
            },
        ])
        .unwrap();
    writer
        .finish(DraftTerminal::Finished(DraftClock {
            performance_frame: 110,
            content_frame: 8,
            loop_pass: 1,
        }))
        .unwrap();
    drop(writer); // release the writer lock before transferring the closed reader
    let source = CompletedAutomationTake::open_on_control(
        &path,
        DraftReadLimits {
            max_source_bytes: 128 * 1024,
        },
    )
    .unwrap()
    .into_prepared_on_control()
    .unwrap();
    let source = hex_stream::ScalarSourceDefinition::new(
        hex_engine::ScalarSourceKey::new(7, source_id, 1).unwrap(),
        source,
        Arc::new(project.tempo_map().clone()),
    )
    .unwrap();
    (DraftFile(path), source)
}

#[test]
fn sealed_take_cannot_be_bound_to_another_parameter_device_or_track_gain_target() {
    let mut snapshot = readiness::project_with_frames(8192).snapshot();
    snapshot.assets[0].path = crate::test_temp::unique_file_path("hex-scalar-target-source", "wav");
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let track = project.tracks()[0].id();
    let mut editor = Editor::new(project, 8).unwrap();
    let mut devices = Vec::new();
    for _ in 0..2 {
        let Created::Device(device) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: hex_engine::default_native_device_state(DeviceTypeId::from_static(
                    "hex.utility",
                ))
                .unwrap(),
            }))
            .unwrap()
        else {
            panic!("utility device")
        };
        devices.push(device);
    }
    let project = editor.project();
    let gain = DeviceAutomationTarget::Parameter(hex_devices::utility::parameter::GAIN);
    let mute = DeviceAutomationTarget::Parameter(hex_devices::utility::parameter::MUTE);
    let (_take, source) = scalar_source(project, devices[0], gain);
    let (_track_take, track_source) =
        scalar_source_for_target(project, DraftTarget::TrackGain { track }, 0.75);
    let asset = project.assets().next().unwrap().id();
    let media = BTreeMap::from([(
        asset,
        hex_engine::Audio::new(48_000, vec![[0.25; 2]; 8192]).unwrap(),
    )]);
    let prepare = |device, target, source: &hex_stream::ScalarSourceDefinition| {
        hex_engine::PreparedRevision::prepare_with_scalar_automation(
            project,
            &media,
            Arc::new(hex_devices::SineTable::new()),
            None,
            hex_engine::ScalarAutomationBinding {
                device,
                target,
                source: source.metadata().clone(),
            },
        )
    };
    assert!(prepare(devices[0], gain, &source).is_ok());
    assert!(
        prepare(devices[0], mute, &source).is_err(),
        "a gain take cannot silently drive mute"
    );
    assert!(
        prepare(devices[1], gain, &source).is_err(),
        "a take cannot silently move to another device"
    );
    assert!(
        prepare(devices[0], gain, &track_source).is_err(),
        "track-gain takes are not device takes"
    );
}
fn compile(
    project: &hex_project::Project,
    device: hex_project::DeviceId,
    target: DeviceAutomationTarget,
    source: hex_engine::ScalarSourceMetadata,
    audio: Option<&hex_engine::StreamedSourceMetadata>,
) -> Playback {
    let asset = project.assets().next().unwrap().id();
    let binding = hex_engine::ScalarAutomationBinding {
        device,
        target,
        source,
    };
    let revision = match audio {
        Some(audio) => {
            hex_engine::PreparedRevision::prepare_with_scalar_automation_and_prepared_sources(
                project,
                &BTreeMap::from([(
                    asset,
                    hex_engine::compile::PreparedAudioSource::Streamed(Arc::new(audio.clone())),
                )]),
                audio.key().generation(),
                Arc::new(hex_devices::SineTable::new()),
                None,
                binding,
            )
        }
        None => hex_engine::PreparedRevision::prepare_with_scalar_automation(
            project,
            &BTreeMap::from([(
                asset,
                hex_engine::Audio::new(48_000, vec![[0.25; 2]; 8192]).unwrap(),
            )]),
            Arc::new(hex_devices::SineTable::new()),
            None,
            binding,
        ),
    }
    .unwrap();
    assert!(
        revision.contains_streamed_sources(),
        "the scalar dependency alone must enter native page preflight"
    );
    Playback::from_prepared(Arc::new(revision))
}
fn measured_block(
    data: &mut crate::native_callback_owner::Guard<
        crate::native_callback_owner::NativeCallbackOwner,
    >,
) -> [Frame; 8] {
    let mut output = [[9.0; 2]; 8];
    let measured = allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|callback, _| {
            callback.begin_block();
            callback.render(&mut output).unwrap();
        });
    });
    assert_eq!(
        (
            measured.count_total,
            measured.bytes_total,
            measured.count_current,
            measured.bytes_current,
        ),
        (0, 0, 0, 0)
    );
    output
}
#[test]
fn scalar_source_change_or_write_lock_does_not_report_changed_audio_media() {
    let _serial = serial();
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    let mut snapshot = readiness::project_with_frames(8192).snapshot();
    snapshot.assets[0].path =
        crate::test_temp::unique_file_path("hex-native-scalar-resident", "wav");
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let track = project.tracks()[0].id();
    let mut editor = Editor::new(project, 8).unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state(DeviceTypeId::from_static(
                "hex.utility",
            ))
            .unwrap(),
        }))
        .unwrap()
    else {
        panic!("utility fixture device")
    };
    let project = editor.project();
    let target = DeviceAutomationTarget::Parameter(hex_devices::utility::parameter::GAIN);
    let (file, source) = scalar_source(project, device, target);
    let metadata = source.metadata().clone();
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 256,
                root_rows: 128,
                max_retained_bytes: 20_000_000,
                max_construction_peak_bytes: 20_000_000,
            },
        )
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
    let mut runtime = hex_stream::StreamRuntime::spawn_with_scalar_sources(
        hex_stream::StreamConfig::with_pool_pages(4),
        vec![],
        vec![source],
    )
    .unwrap();
    runtime
        .wait_until_ready(std::time::Duration::from_secs(2))
        .unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            runtime.split().ok().unwrap(),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .unwrap_or_else(|_| panic!("scalar domain registration"));
    #[cfg(windows)]
    {
        use std::io::Write;
        // Windows locks are mandatory. Open without truncation so the test
        // exercises the locked range without replacing the sealed source.
        let error = std::fs::OpenOptions::new()
            .write(true)
            .open(&file.0)
            .unwrap()
            .write_all(b"changed automation bytes")
            .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(33), "expected a lock violation");
    }
    #[cfg(not(windows))]
    std::fs::write(&file.0, b"changed automation bytes").unwrap();
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let revision = control
        .publish_with_admission_and_source_on_control(
            compile(project, device, target, metadata, None),
            PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 3,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("scalar publication"));
    control.command(PlaybackCommand::Play).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let (applied, rejection) = loop {
        let block = measured_block(&mut data);
        let applied = control.status.applied_revision.load(Acquire);
        let rejection = control.status.rejected_revision();
        if cfg!(windows) {
            if rejection.is_some()
                || (applied == revision && block.iter().any(|frame| frame[0].abs() > 0.0))
            {
                break (applied, rejection);
            }
        } else {
            assert_eq!(block, [[0.0; 2]; 8]);
            if rejection.is_some() {
                break (applied, rejection);
            }
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    };
    let source_changed = control.status.stream_source_changed.load(Acquire);
    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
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
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
    if cfg!(windows) {
        assert_eq!(applied, revision);
        assert_eq!(rejection, None);
    } else {
        assert_eq!(
            rejection,
            Some((revision, PlaybackHandoffRejection::StreamedPagesNotReady))
        );
    }
    assert!(!source_changed);
}

#[test]
fn real_scalar_only_native_source_requires_catalog_and_pages_then_renders_and_joins_without_callback_allocations()
 {
    let _serial = serial();
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    let gain = DeviceAutomationTarget::Parameter(hex_devices::utility::parameter::GAIN);
    let recorded_gain = scalar_case(gain, false);
    scalar_case(DeviceAutomationTarget::HostInputGain, false);
    scalar_case(DeviceAutomationTarget::HostOutputGain, false);
    // The same native endpoint must render a real streamed WAV beside both
    // recorded parameters. The independent one-lane run supplies the PCM oracle
    // for Utility's gain while the typed host law supplies the second factor.
    let mixed = scalar_case(gain, true);
    let trim = hex_lattice_contract::HostGain::from_normalized(0.75)
        .unwrap()
        .linear();
    assert!((mixed - recorded_gain * trim).abs() < 1e-6);
}
fn scalar_case(target: DeviceAutomationTarget, mixed: bool) -> f32 {
    let mut snapshot = readiness::project_with_frames(8192).snapshot();
    // This clip is resident in the scalar-only cases. Its recovery checkpoint
    // still uses an absolute media reference, as required by the draft codec.
    snapshot.assets[0].path =
        crate::test_temp::unique_file_path("hex-native-scalar-resident", "wav");
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let track = project.tracks()[0].id();
    let mut editor = Editor::new(project, 8).unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state(DeviceTypeId::from_static(
                "hex.utility",
            ))
            .unwrap(),
        }))
        .unwrap()
    else {
        panic!("utility fixture device")
    };
    let project = editor.project();
    let wav = mixed.then(|| stream_fixture::Wav::with_frames(8192));
    let audio_definition = wav
        .as_ref()
        .map(|wav| wav.definition(project.assets().next().unwrap().id(), 11));
    let audio_metadata = audio_definition
        .as_ref()
        .map(|definition| definition.metadata.clone());
    let (_file, source) = scalar_source(project, device, target);
    let extra = mixed.then(|| {
        scalar_source_for_target_with_id(
            project,
            DraftTarget::Device {
                device,
                target: DeviceAutomationTarget::HostInputGain,
            },
            0.75,
            2,
        )
    });
    let extra_metadata = extra.as_ref().map(|(_, source)| source.metadata().clone());
    let compile_selected = |source: hex_engine::ScalarSourceMetadata| {
        if let (Some(audio), Some(extra)) = (&audio_metadata, &extra_metadata) {
            let asset = project.assets().next().unwrap().id();
            let sources = BTreeMap::from([(
                asset,
                hex_engine::compile::PreparedAudioSource::Streamed(Arc::new(audio.clone())),
            )]);
            let revision = hex_engine::PreparedRevision::prepare_with_scalar_automation_bindings(
                project,
                &sources,
                audio.key().generation(),
                Arc::new(hex_devices::SineTable::new()),
                None,
                vec![
                    hex_engine::ScalarAutomationBinding {
                        device,
                        target,
                        source,
                    },
                    hex_engine::ScalarAutomationBinding {
                        device,
                        target: DeviceAutomationTarget::HostInputGain,
                        source: extra.clone(),
                    },
                ],
                None,
            )
            .unwrap();
            Playback::from_prepared(Arc::new(revision))
        } else {
            compile(project, device, target, source, audio_metadata.as_ref())
        }
    };
    let metadata = source.metadata().clone();
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 3,
    };
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 256,
                root_rows: 128,
                max_retained_bytes: 20_000_000,
                max_construction_peak_bytes: 20_000_000,
            },
        )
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
    let refused = control
        .publish_with_admission_and_source_on_control(
            compile_selected(metadata.clone()),
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .err()
        .unwrap();
    assert!(matches!(refused, AdmittedPublishError::Publication(_)));
    assert_eq!(control.submitted_revision(), 0);
    assert_eq!(control.unreturned_resident_graphs_on_control(), Some(0));

    // Three cases have no PCM definition and prove scalar-only readiness. The
    // mixed case additionally supplies a real WAV to the same endpoint/pool.
    let (_extra_file, extra_source) = match extra {
        Some((file, source)) => (Some(file), Some(source)),
        None => (None, None),
    };
    let definitions = std::iter::once(source).chain(extra_source).collect();
    let mut runtime = hex_stream::StreamRuntime::spawn_with_scalar_sources(
        hex_stream::StreamConfig::with_pool_pages(4),
        audio_definition.into_iter().collect(),
        definitions,
    )
    .unwrap();
    runtime
        .wait_until_ready(std::time::Duration::from_secs(2))
        .unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            runtime.split().ok().unwrap(),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .unwrap_or_else(|_| panic!("scalar-only domain registration"));
    assert!(control.audio_candidate_domain_is_sealed(domain));
    assert!(!control.audio_candidate_domain_endpoint_is_installed(domain));
    // Loan transfer is also a measured callback scope; no final owner drop is
    // hidden in the installation-only step.
    let measured = allocation_counter::measure(|| {
        data.owner_mut()
            .unwrap()
            .run(|callback, _| callback.begin_block());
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
    assert!(control.audio_candidate_domain_endpoint_is_installed(domain));
    if target == DeviceAutomationTarget::Parameter(hex_devices::utility::parameter::GAIN) {
        let forged_target =
            DeviceAutomationTarget::Parameter(hex_devices::utility::parameter::MUTE);
        let forged = hex_engine::ScalarSourceMetadata::new(
            metadata.key(),
            hex_engine::ScalarSourceTarget::Device {
                device,
                target: forged_target,
            },
            metadata.project_rate(),
            metadata.start_frame(),
            metadata.end_frame(),
            metadata.projection_identity(),
            metadata.file_identity(),
        )
        .unwrap();
        let refused = control.publish_with_admission_and_source_on_control(
            compile(
                project,
                device,
                forged_target,
                forged,
                audio_metadata.as_ref(),
            ),
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        );
        assert!(
            refused.is_err(),
            "the actual catalog must reject forged target facts"
        );
        assert_eq!(control.submitted_revision(), 0);
        assert_eq!(control.unreturned_resident_graphs_on_control(), Some(0));
    }
    let revision = control
        .publish_with_admission_and_source_on_control(
            compile_selected(metadata),
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("scalar-only ordinary publication"));
    control.command_with_ticket(PlaybackCommand::Play).unwrap();
    assert_eq!(measured_block(&mut data), [[0.0; 2]; 8]);
    assert_eq!(control.status.performance_frame.load(Acquire), 0);
    assert!(control.status.stream_buffering.load(Acquire));
    assert_eq!(control.status.applied_revision.load(Acquire), 0);

    // Stop retains priority while the actual scalar graph is pending, even
    // when no ordinary command slot remains. It must not advance either clock.
    for _ in 0..COMMANDS {
        control.command_with_ticket(PlaybackCommand::Play).unwrap();
    }
    control.stop();
    assert_eq!(measured_block(&mut data), [[0.0; 2]; 8]);
    assert!(!control.status.playing.load(Acquire));
    assert_eq!(control.status.performance_frame.load(Acquire), 0);
    assert_eq!(control.status.position.load(Acquire), 0);

    control.command_with_ticket(PlaybackCommand::Play).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let first = loop {
        let output = measured_block(&mut data);
        if control.status.performance_frame.load(Acquire) == 8 {
            break output;
        }
        assert_eq!(output, [[0.0; 2]; 8]);
        assert_eq!(control.status.performance_frame.load(Acquire), 0);
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    };
    assert_eq!(control.status.applied_revision.load(Acquire), revision);
    assert!(
        first
            .iter()
            .flatten()
            .all(|sample| sample.is_finite() && *sample > 0.25)
    );
    assert!(first.windows(2).all(|pair| pair[0] == pair[1]));
    let second = measured_block(&mut data);
    assert_eq!(
        &second[..2],
        &[[0.25; 2]; 2],
        "the actual internal coverage gap restores base"
    );
    let quiet = if target.is_host() { 0.00025 } else { 0.0 };
    for frame in &second[2..4] {
        for sample in frame {
            assert!(
                (*sample - quiet).abs() < 1.0e-8,
                "covered zero must use the shared target mapping"
            );
        }
    }
    assert_eq!(
        &second[4..],
        &[[0.25; 2]; 4],
        "outside coverage restores immutable base"
    );
    assert_eq!(control.status.performance_frame.load(Acquire), 16);

    assert!(control.retire_audio_candidate_domain(domain));
    control.reclaim();
    assert!(
        control.recover_audio_candidate_domain(domain).is_none(),
        "the live graph still retains its source association"
    );
    control.request_shutdown();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        measured_block(&mut data);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            assert_eq!(report.page_buffers, 4);
            assert_eq!(report.page_bytes, 4 * (4096 * 8 + 4096 * 4 + 64 * 8));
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
    first[0][0]
}

#[test]
fn delayed_scalar_native_publication_reads_stage_origins_without_callback_allocations() {
    let _serial = serial();
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    let mut snapshot = readiness::project_with_frames(8192).snapshot();
    snapshot.assets[0].path =
        crate::test_temp::unique_file_path("hex-native-scalar-delayed", "wav");
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let track = project.tracks()[0].id();
    let mut editor = Editor::new(project, 8).unwrap();
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state(DeviceTypeId::from_static(
                "hex.limiter",
            ))
            .unwrap(),
        }))
        .unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state(DeviceTypeId::from_static(
                "hex.utility",
            ))
            .unwrap(),
        }))
        .unwrap()
    else {
        panic!("utility fixture device")
    };
    let project = editor.project();
    let target = DeviceAutomationTarget::Parameter(hex_devices::utility::parameter::GAIN);
    let (_file, source) = scalar_source(project, device, target);
    let metadata = source.metadata().clone();
    let asset = project.assets().next().unwrap().id();
    let revision = hex_engine::PreparedRevision::prepare_with_scalar_automation(
        project,
        &BTreeMap::from([(
            asset,
            hex_engine::Audio::new(48_000, vec![[0.25; 2]; 8192]).unwrap(),
        )]),
        Arc::new(hex_devices::SineTable::new()),
        None,
        hex_engine::ScalarAutomationBinding {
            device,
            target,
            source: metadata.clone(),
        },
    )
    .unwrap();
    let latency = revision.arrangement().main_latency_frames() as usize;
    assert!(latency > 0);
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 256,
                root_rows: 128,
                max_retained_bytes: 20_000_000,
                max_construction_peak_bytes: 20_000_000,
            },
        )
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
    let mut stream = hex_stream::StreamRuntime::spawn_with_scalar_sources(
        hex_stream::StreamConfig::with_pool_pages(4),
        Vec::new(),
        vec![source],
    )
    .unwrap();
    stream
        .wait_until_ready(std::time::Duration::from_secs(2))
        .unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream.split().ok().unwrap(),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .unwrap_or_else(|_| panic!("delayed scalar domain registration"));
    measured_block(&mut data);
    control
        .publish_with_admission_and_source_on_control(
            Playback::from_prepared(Arc::new(revision)),
            PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 3,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("delayed scalar publication"));
    control.command_with_ticket(PlaybackCommand::Play).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut actual = Vec::new();
    let mut resume_at = None;
    while actual.len() < latency + 72 {
        let before = control.status.performance_frame.load(Acquire);
        let output = measured_block(&mut data);
        let after = control.status.performance_frame.load(Acquire);
        if after == before {
            assert_eq!(output, [[0.0; 2]; 8]);
            if before > 0 {
                // Before the delayed stage first needs its scalar page, the
                // committed limiter lead is silent. Page availability can vary.
                assert!(control.status.stream_buffering.load(Acquire));
                assert!(actual.len() <= latency);
                resume_at = Some(actual.len());
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        } else {
            assert_eq!(after - before, 8);
            actual.extend(output);
        }
    }
    assert!(actual[..latency].iter().all(|frame| *frame == [0.0; 2]));
    for (offset, frame) in actual[latency..].iter().enumerate() {
        // The capture covers 0..8 with 0.75 normalized linear gain, leaves
        // 8..10 uncovered, and covers 10..12 with zero. Later frames use base.
        let gain = match offset {
            0..8 => 0.75 * hex_devices::utility::MAX_UTILITY_GAIN,
            10..12 => 0.0,
            _ => 1.0,
        };
        let page_gain = resume_at.map_or(1.0, |start| {
            (latency + offset - start + 1).min(64) as f32 / 64.0
        });
        let expected = 0.25 * gain * page_gain;
        assert!(
            frame.iter().all(|sample| (*sample - expected).abs() < 1e-6),
            "delayed frame {offset}: {frame:?}, expected {expected}; page resume {resume_at:?}"
        );
    }
    control.retire_audio_candidate_domain(domain);
    control.request_shutdown();
    loop {
        measured_block(&mut data);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            assert_eq!(report.page_buffers, 4);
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
fn conflicting_scalar_key_facts_across_selected_domains_refuse_before_publication() {
    let _serial = serial();
    let mut snapshot = readiness::project_with_frames(8192).snapshot();
    snapshot.assets[0].path =
        crate::test_temp::unique_file_path("hex-native-scalar-resident", "wav");
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let track = project.tracks()[0].id();
    let mut editor = Editor::new(project, 8).unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state(DeviceTypeId::from_static(
                "hex.utility",
            ))
            .unwrap(),
        }))
        .unwrap()
    else {
        panic!("utility fixture device")
    };
    let project = editor.project();
    let target = DeviceAutomationTarget::Parameter(hex_devices::utility::parameter::GAIN);
    let (_old_file, old_scalar) = scalar_source_with_value(project, device, target, 0.25);
    let (_new_file, new_scalar) = scalar_source_with_value(project, device, target, 0.75);
    let old_metadata = old_scalar.metadata().clone();
    let new_metadata = new_scalar.metadata().clone();
    assert_eq!(old_metadata.key(), new_metadata.key());
    assert_eq!(
        old_metadata.projection_identity(),
        new_metadata.projection_identity()
    );
    assert_eq!(old_metadata.start_frame(), new_metadata.start_frame());
    assert_eq!(old_metadata.end_frame(), new_metadata.end_frame());
    assert_ne!(old_metadata.file_identity(), new_metadata.file_identity());
    let wav = stream_fixture::Wav::with_frames(8192);
    let audio = wav.definition(project.assets().next().unwrap().id(), 11);
    let audio_metadata = audio.metadata.clone();
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 256,
                root_rows: 128,
                max_retained_bytes: 20_000_000,
                max_construction_peak_bytes: 20_000_000,
            },
        )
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
    let mut domains = Vec::new();
    for (audio, scalar) in [(vec![audio], old_scalar), (vec![], new_scalar)] {
        let mut runtime = hex_stream::StreamRuntime::spawn_with_scalar_sources(
            hex_stream::StreamConfig::with_pool_pages(4),
            audio,
            vec![scalar],
        )
        .unwrap();
        runtime
            .wait_until_ready(std::time::Duration::from_secs(2))
            .unwrap();
        let token = control
            .register_audio_candidate_domain_with_readiness(
                runtime.split().ok().unwrap(),
                hex_stream::StreamReadinessReservation {
                    extents_per_role: 3,
                },
            )
            .unwrap_or_else(|_| panic!("conflicting-facts source fixture registration"));
        let measured = allocation_counter::measure(|| {
            data.owner_mut()
                .unwrap()
                .run(|callback, _| callback.begin_block());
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
        domains.push(token);
    }
    // A has the graph's required WAV but old scalar facts. B has the graph's
    // exact new scalar facts under the same key. Selecting both would make a
    // callback key lookup ambiguous, despite exact membership somewhere.
    let before = control.submitted_revision();
    let publication = control.publish_with_admission_and_source_on_control(
        compile(project, device, target, new_metadata, Some(&audio_metadata)),
        PublicationPolicy::InheritRuntime,
        hex_engine::AudioSourceContext {
            project_generation: 7,
            editor_revision: 3,
        },
        |_| Ok::<_, ()>(()),
    );
    let refused = matches!(&publication, Err(AdmittedPublishError::Publication(_)));
    let after = control.submitted_revision();
    drop(publication);
    // Preserve physical cleanup on the intentionally failing pre-fix path.
    // No Play or graph render is admitted before shutdown takes precedence.
    for token in &domains {
        assert!(control.retire_audio_candidate_domain(*token));
    }
    control.request_shutdown();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut reports = [false; 2];
    while reports.iter().any(|done| !done) {
        measured_block(&mut data);
        control.reclaim();
        for (index, token) in domains.iter().enumerate() {
            if !reports[index]
                && let Some(report) = control.recover_audio_candidate_domain(*token)
            {
                assert!(report.worker_joined && report.accounting_complete);
                assert_eq!(report.page_buffers, 4);
                reports[index] = true;
            }
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    drop(data);
    drop(errors);
    drop(control);
    finish(&mut retirement);
    assert!(
        refused,
        "conflicting full scalar facts under the same selected key must refuse before publication"
    );
    assert_eq!(
        after, before,
        "refusal must not consume a publication revision"
    );
}
