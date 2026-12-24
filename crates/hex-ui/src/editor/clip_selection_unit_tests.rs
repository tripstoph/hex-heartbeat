use super::test_fixture::fixture;
use super::*;

#[test]
fn multitrack_shift_and_additive_range_select_2d_rectangle_with_toggle_fallback() {
    let (project, clips, other) = fixture();
    let owner = |clip| {
        project
            .tracks()
            .iter()
            .find(|track| {
                track.clips().iter().any(|c| c.id() == clip)
                    || track.midi_clips().iter().any(|c| c.id() == clip)
            })
            .unwrap()
            .id()
    };
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    let cmd_shift = Modifiers {
        platform: cfg!(target_os = "macos"),
        control: !cfg!(target_os = "macos"),
        shift: true,
        ..Default::default()
    };
    let mut selection = super::ClipSelection::default();
    // Anchor on clips[2] ([72_000, 96_000) on track 0), Shift+click `other` ([0, 24_000) on track 1).
    selection.only(owner(clips[2]), clips[2]);
    selection.select(&project, owner(other), other, shift, |_| true);
    assert_eq!(
        selection.members,
        BTreeSet::from([clips[0], clips[1], clips[2], other])
    );
    // Anchor stays on clips[2]; Shift+click back to clips[4] selects track 0 [2..=4].
    selection.select(&project, owner(clips[4]), clips[4], shift, |_| true);
    assert_eq!(
        selection.members,
        BTreeSet::from([clips[2], clips[3], clips[4]])
    );
    // Command+Shift+click on `other` unions the 2D rectangle [0, 96_000) across both tracks
    // with the existing selection {clips[2], clips[3], clips[4]}.
    selection.select(&project, owner(other), other, cmd_shift, |_| true);
    assert_eq!(
        selection.members,
        BTreeSet::from([clips[0], clips[1], clips[2], clips[3], clips[4], other])
    );
    // If the range anchor has been invalidated, command+shift still toggles.
    selection.anchor = None;
    selection.select(&project, owner(other), other, cmd_shift, |_| true);
    assert_eq!(
        selection.members,
        BTreeSet::from([clips[0], clips[1], clips[2], clips[3], clips[4]])
    );
}

#[test]
fn shift_selection_follows_the_anchor_across_a_track_move_and_undo() {
    let (project, clips, other) = fixture();
    let source = project.tracks()[0].id();
    let target = project.tracks()[1].id();
    let mut editor = hex_project::Editor::new(project, 8).unwrap();
    let mut selection = ClipSelection::default();
    let anchor = clips[0];
    selection.only(source, anchor);
    selection.reconcile(editor.project(), 0, 0);
    editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::MoveClip {
                clip: anchor,
                track: target,
                start: 48_000,
            },
        ))
        .unwrap();

    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    selection.reconcile(editor.project(), 0, 1);
    selection.select(editor.project(), target, other, shift, |_| true);
    assert_eq!(selection.members, BTreeSet::from([anchor, other]));
    assert!(editor.undo());
    selection.reconcile(editor.project(), 0, 2);
    selection.select(editor.project(), source, clips[2], shift, |_| true);
    assert_eq!(selection.members, clips[..=2].iter().copied().collect());
}
