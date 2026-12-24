use super::*;
use hex_project::{ClipCommand, Created, Editor, Project, TrackCommand, TrackSelectionIds};

#[cfg(feature = "ui-test-support")]
#[gpui::test]
fn empty_console_can_create_the_two_named_scene_rows(cx: &mut gpui::TestAppContext) {
    use crate::editor::{bind_editor_keys, rendered_test_fixture};
    use gpui::{Modifiers, VisualTestContext};
    cx.update(bind_editor_keys);
    let (window, editor) =
        rendered_test_fixture::editor_window(cx, Project::new(48_000).unwrap(), Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    editor.update(&mut visual, |view, cx| {
        view.mode = EditorMode::Session;
        view.session_grid.heartbeat.open = true;
        cx.notify();
    });
    for (count, (selector, name)) in [
        ("heartbeat-add-break", "break"),
        ("heartbeat-add-vorwärts", "vorwärts"),
    ]
    .into_iter()
    .enumerate()
    {
        visual.run_until_parked();
        let button = visual
            .debug_bounds(selector)
            .expect("setup button")
            .center();
        visual.simulate_click(button, Modifiers::default());
        let deadline = crate::test_wait::hang_deadline();
        loop {
            let arrived = editor.update(&mut visual, |view, cx| {
                if view.tick(cx) {
                    cx.notify();
                }
                view.state.as_ref().is_some_and(|s| {
                    s.project
                        .scenes()
                        .get(count)
                        .is_some_and(|scene| scene.name() == name)
                })
            });
            if arrived {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "scene did not arrive");
            std::thread::yield_now();
        }
    }
}

#[cfg(feature = "ui-test-support")]
#[gpui::test]
fn rendered_console_round_trip_preserves_live_lock_until_stop(cx: &mut gpui::TestAppContext) {
    use crate::editor::{bind_editor_keys, rendered_test_fixture};
    use gpui::{Modifiers, VisualTestContext};
    cx.update(bind_editor_keys);
    let (window, editor) =
        rendered_test_fixture::editor_window(cx, Project::new(48_000).unwrap(), Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        view.mode = EditorMode::Session;
        cx.notify();
    });
    let click = |visual: &mut VisualTestContext, selector: &'static str| {
        visual.run_until_parked();
        let button = visual
            .debug_bounds(selector)
            .expect("heartbeat control")
            .center();
        visual.simulate_click(button, Modifiers::default());
        visual.run_until_parked();
    };
    click(&mut visual, "open-heartbeat");
    editor.update(&mut visual, |view, cx| {
        let controls = &mut view.session_grid.heartbeat;
        assert!(controls.open);
        assert!(!controls.locked());
        controls.sending = Some(Change::Start);
        controls.finish_request(true);
        cx.notify();
    });
    click(&mut visual, "heartbeat-console");
    editor.update(&mut visual, |view, _| {
        assert!(!view.session_grid.heartbeat.open);
        assert!(view.session_grid.heartbeat.locked());
        assert!(
            !view.enqueue(Request::Edit(Command::from(ClipCommand::AddScene {
                name: "blocked".into()
            })))
        );
        assert!(!view.enqueue(Request::Undo));
        assert!(!view.enqueue(Request::Redo));
        view.request_seek(12_000);
        assert!(
            view.error
                .as_deref()
                .is_some_and(|s| s.contains("live lock"))
        );
    });
    click(&mut visual, "open-heartbeat");
    click(&mut visual, "heartbeat-stop");
    editor.read_with(&visual, |view, _| {
        assert!(!view.session_grid.heartbeat.locked())
    });
}

#[test]
fn rejected_changes_never_arm_or_return_a_held_module_to_main() {
    let mut controls = Heartbeat {
        sending: Some(Change::Start),
        ..Default::default()
    };
    assert!(controls.locked());
    controls.finish_request(false);
    assert!(!controls.locked());
    controls.sending = Some(Change::Start);
    controls.finish_request(true);
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
    let Created::Track(id) = editor
        .execute(Command::from(TrackCommand::AddTrack {
            name: "test".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    controls.held.insert(id);
    controls.sending = Some(Change::Rejoin(id));
    controls.finish_request(false);
    assert!(controls.held.contains(&id));
    controls.sending = Some(Change::Rejoin(id));
    controls.finish_request(true);
    assert!(controls.held.is_empty());
    controls.stop();
    assert!(!controls.locked());
}

#[test]
fn a_rejoining_first_track_cannot_move_the_main_indicator_early() {
    let unchanged = Position {
        active: Some(0),
        ..Position::default()
    };
    let rejoining = Position {
        active: Some(1),
        pending: Some((0, 9)),
        busy: true,
        ..Position::default()
    };
    let main = main_position([rejoining, unchanged].into_iter());
    assert_eq!(main.active, Some(0));
    assert_eq!(main.pending, None);
    assert!(main.busy);
    let queued = Position {
        active: Some(0),
        pending: Some((1, 13)),
        busy: true,
        ..Position::default()
    };
    assert_eq!(
        main_position([queued, queued].into_iter()).pending,
        Some((1, 13))
    );
}

#[test]
fn counts_reset_only_at_the_confirmed_origin() {
    assert_eq!(cycle(1, 1, 4), Some((1, 0)));
    assert_eq!(cycle(5, 1, 4), Some((1, 1)));
    assert_eq!(cycle(5, 5, 4), Some((1, 0)));
    assert_eq!(cycle(13, 1, 16), Some((13, 0)));
    assert_eq!(cycle(17, 1, 16), Some((1, 1)));
    assert_eq!(cycle(1, 5, 4), None);
}

#[test]
fn two_console_rows_reopen_as_the_same_disjoint_modules() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 40).unwrap();
    let [kick, bass, hats, pad, spare] = ["kick", "bass", "hats", "pad", "spare"].map(|name| {
        let Created::Track(track) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: name.into() }))
            .unwrap()
        else {
            panic!("track")
        };
        track
    });
    editor
        .execute(Command::from(TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[kick, bass]).unwrap(),
            name: "low end".into(),
        }))
        .unwrap();
    let [drive, rest] = ["vorwärts", "break"].map(|name| {
        let Created::Scene(scene) = editor
            .execute(Command::from(ClipCommand::AddScene { name: name.into() }))
            .unwrap()
        else {
            panic!("scene")
        };
        scene
    });
    let Created::Asset(asset) = editor
        .execute(Command::from(ClipCommand::AddAsset {
            path: "loop.wav".into(),
            sample_rate: 48_000,
            frames: 128,
        }))
        .unwrap()
    else {
        panic!("asset")
    };
    for (scene, track) in [rest, drive]
        .into_iter()
        .flat_map(|scene| [kick, hats, pad, bass].map(|track| (scene, track)))
    {
        if (scene, track) == (drive, bass) {
            assert!(Set::read(editor.project()).unwrap_err().contains("bass"));
        }
        editor
            .execute(Command::from(ClipCommand::CreateSessionAudioClip {
                track,
                scene,
                name: "loop".into(),
                asset,
                source_start: 0,
                source_end: 128,
            }))
            .unwrap();
    }
    let set = Set::read(editor.project()).unwrap();
    let reopened = hex_storage::decode(&hex_storage::encode(editor.project()).unwrap()).unwrap();
    assert_eq!(Set::read(&reopened).unwrap(), set);
    assert_eq!(set.scenes, [rest, drive]);
    assert_eq!(set.modules.len(), 3);
    let low = &set.modules[0];
    assert_eq!(low.name, "low end");
    // Both halves of a module must agree on one published target before
    // the UI labels that whole module queued.
    let read = |complete| {
        low.position(
            |track| {
                let member = low.members.iter().find(|m| m.track == track)?;
                Some(SessionRouteEntry {
                    track_id: track.value(),
                    owner: SessionRouteOwner::Session {
                        clip_id: member.clips[0].value(),
                    },
                    audio_launch_frame: Some(0),
                    pending: (complete || track == kick).then_some(
                        hex_audio::prepared::SessionPendingRoute {
                            target: SessionRouteTarget::Session {
                                clip_id: member.clips[1].value(),
                            },
                            performance_frame: 384_000,
                            beat_raw: BeatTime::from_quarters(16).unwrap().raw(),
                        },
                    ),
                    ..Default::default()
                })
            },
            |beat| Some(reopened.meter_map().position(beat).ok()?.bar()),
            |_| Some(BeatTime::ZERO),
        )
    };
    assert_eq!(read(false).pending, None);
    let position = read(true);
    assert_eq!(position.active, Some(0));
    assert_eq!(position.pending, Some((1, 5)));
    assert_eq!(position.origin, Some(1));
    let mut controls = Heartbeat::default();
    let main = set.scope(&controls, None).unwrap();
    assert_eq!(main.tracks(), &[kick, bass, hats, pad]);
    assert!(!main.tracks().contains(&spare));
    controls.held.insert(low.id);
    assert_eq!(
        set.scope(&controls, Some(low.id)).unwrap().tracks(),
        &[kick, bass]
    );
    assert_eq!(set.scope(&controls, None).unwrap().tracks(), &[hats, pad]);
    controls.held.insert(pad);
    controls.held.remove(&low.id);
    assert_eq!(
        set.scope(&controls, None).unwrap().tracks(),
        &[kick, bass, hats]
    );
}
