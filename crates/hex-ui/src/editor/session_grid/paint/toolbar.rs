//! Session grid toolbar actions, track paging and cell helpers.

use super::super::*;

impl EditorView {
    pub(in crate::editor::session_grid) fn session_toolbar(
        &self,
        cx: &mut Context<Self>,
        page_size: usize,
        page_start: usize,
        track_count: usize,
        route_feedback: Option<&'static str>,
        timeline: &crate::editor::surface_views::TimelineSurfaceState,
    ) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let revision = self.state.as_ref().map(|state| state.revision);
        let generation = self.project_generation;
        let selected_scene = self.session_grid.selected_scene;
        let selected_track = self
            .session_grid
            .selected_cell
            .map(|cell| cell.0)
            .or(self.selected_track);
        let mut row = div()
            .id("session-toolbar")
            .w_full()
            .min_w_0()
            .overflow_x_scroll()
            .h(px(SESSION_TOOLBAR_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_1()
            .px_1()
            .border_b_1()
            .border_color(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Border,
            )))
            .bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Surface,
            )));
        row = row
            .child(
                hex_widgets::toggle_action(
                    theme::text(if self.session_grid.heartbeat.locked() {
                        "heartbeat · live"
                    } else {
                        "heartbeat"
                    }),
                    theme::action_style(active_theme),
                )
                .id("open-heartbeat")
                .debug_selector(|| "open-heartbeat".into())
                .px_2()
                .h(px(22.0))
                .text_xs()
                .flex_shrink_0()
                .on_click(cx.listener(|view, _, _, cx| {
                    if !view.track_reorder_active() && view.track_view_change_available(cx) {
                        view.session_grid.heartbeat.open = true;
                        cx.notify();
                    }
                })),
            )
            .child(
                self.session_icon(
                    active_theme,
                    "‹",
                    "previous tracks",
                    "session-page-previous",
                    cx.listener(move |view, _, _, cx| {
                        if !view.track_reorder_active() && view.track_view_change_available(cx) {
                            view.session_grid.track_start =
                                page_start.saturating_sub(page_size.max(1));
                            view.session_grid.scroll_sub_px = 0.0;
                        }
                        cx.notify();
                    }),
                )
                .opacity(
                    if page_start == 0 && self.session_grid.scroll_sub_px <= 0.0 {
                        0.45
                    } else {
                        1.0
                    },
                ),
            )
            .child(self.session_icon(
                active_theme,
                "+",
                "add scene",
                "session-add-scene",
                cx.listener(move |view, _, _, cx| {
                    if revision
                        .is_some_and(|revision| view.session_callback_current(revision, generation))
                    {
                        view.enqueue(Request::Edit(Command::from(
                            hex_project::ClipCommand::AddScene {
                                name: format!(
                                    "scene {}",
                                    view.state.as_ref().map_or(1, |state| state
                                        .project
                                        .scenes()
                                        .len()
                                        + 1)
                                ),
                            },
                        )));
                    }
                    cx.notify();
                }),
            ))
            .child(self.session_icon(
                active_theme,
                "▶",
                "launch selected scene",
                "session-launch-selected-scene",
                cx.listener(move |view, _, _, cx| {
                    if let (Some(scene), Some(revision)) = (selected_scene, revision)
                        && view.session_callback_current(revision, generation)
                    {
                        view.launch_scene(scene, revision, view.session_grid.quantization);
                    }
                    cx.notify();
                }),
            ))
            .child(self.session_icon(
                active_theme,
                "■",
                "stop selected track",
                "session-stop-track",
                cx.listener(move |view, _, _, cx| {
                    if let (Some(track), Some(revision)) = (selected_track, revision)
                        && view.session_callback_current(revision, generation)
                    {
                        view.queue_session_command(
                            with_quantization(
                                SessionPlaybackCommand::StopTrack {
                                    track,
                                    quantization: LaunchQuantization::Immediate,
                                },
                                view.session_grid.quantization,
                            ),
                            revision,
                        );
                    }
                    cx.notify();
                }),
            ))
            .child(self.session_icon(
                active_theme,
                "■■",
                "stop all session clips",
                "session-stop-all",
                cx.listener(move |view, _, _, cx| {
                    if let Some(revision) = revision
                        .filter(|revision| view.session_callback_current(*revision, generation))
                    {
                        view.queue_session_command(
                            with_quantization(
                                SessionPlaybackCommand::StopAllClips {
                                    quantization: LaunchQuantization::Immediate,
                                },
                                view.session_grid.quantization,
                            ),
                            revision,
                        );
                    }
                    cx.notify();
                }),
            ))
            .child(self.session_icon(
                active_theme,
                "↩",
                "back to arrange view",
                "session-back-arrangement",
                cx.listener(move |view, _, _, cx| {
                    if let Some(revision) = revision
                        .filter(|revision| view.session_callback_current(*revision, generation))
                    {
                        view.queue_session_command(
                            with_quantization(
                                SessionPlaybackCommand::BackToArrangement {
                                    quantization: LaunchQuantization::Immediate,
                                },
                                view.session_grid.quantization,
                            ),
                            revision,
                        );
                    }
                    view.set_mode(EditorMode::Arrangement);
                    cx.notify();
                }),
            ));
        if self.session_grid.selected_cell.is_none()
            && let (Some(scene), Some(revision)) = (selected_scene, revision)
        {
            let can_move_up = self.state.as_ref().is_some_and(|state| {
                crate::editor::session_navigation::resolve_scene_move(
                    &state.project,
                    scene,
                    crate::editor::session_navigation::Direction::Up,
                )
                .is_some()
            });
            let can_move_down = self.state.as_ref().is_some_and(|state| {
                crate::editor::session_navigation::resolve_scene_move(
                    &state.project,
                    scene,
                    crate::editor::session_navigation::Direction::Down,
                )
                .is_some()
            });
            row = row
                .child(self.session_icon(
                    active_theme,
                    "⧉",
                    shortcut!("duplicate scene · ", cmd, "-d"),
                    "session-duplicate-scene",
                    cx.listener(move |view, _, _, cx| {
                        view.duplicate_scene_if_current(scene, revision, generation);
                        cx.notify();
                    }),
                ))
                .child(
                    self.session_icon(
                        active_theme,
                        "↑",
                        shortcut!("move scene up · ", cmd, "-alt-up"),
                        "session-move-scene-up",
                        cx.listener(move |view, _, _, cx| {
                            view.move_scene_if_current(
                                scene,
                                crate::editor::session_navigation::Direction::Up,
                                revision,
                                generation,
                            );
                            cx.notify();
                        }),
                    )
                    .opacity(if can_move_up { 1.0 } else { 0.45 }),
                )
                .child(
                    self.session_icon(
                        active_theme,
                        "↓",
                        shortcut!("move scene down · ", cmd, "-alt-down"),
                        "session-move-scene-down",
                        cx.listener(move |view, _, _, cx| {
                            view.move_scene_if_current(
                                scene,
                                crate::editor::session_navigation::Direction::Down,
                                revision,
                                generation,
                            );
                            cx.notify();
                        }),
                    )
                    .opacity(if can_move_down { 1.0 } else { 0.45 }),
                );
        }
        row = row.child(self.session_icon(
            active_theme,
            "×",
            "cancel queued session launches",
            "session-cancel-pending",
            cx.listener(move |view, _, _, cx| {
                if let Some(revision) = revision
                    && view.session_callback_current(revision, generation)
                {
                    view.queue_session_command(
                        SessionPlaybackCommand::CancelPending { track: None },
                        revision,
                    );
                }
                cx.notify();
            }),
        ));
        row = row.child(
            self.session_icon(
                active_theme,
                "›",
                "next tracks",
                "session-page-next",
                cx.listener(move |view, _, _, cx| {
                    if !view.track_reorder_active() && view.track_view_change_available(cx) {
                        view.session_grid.track_start = page_start
                            .saturating_add(page_size.max(1))
                            .min(track_count.saturating_sub(page_size));
                        view.session_grid.scroll_sub_px = 0.0;
                    }
                    cx.notify();
                }),
            )
            .opacity(if page_start.saturating_add(page_size) >= track_count {
                0.45
            } else {
                1.0
            }),
        );
        if track_count > 0 {
            let first = page_start.saturating_add(1).min(track_count);
            let last = page_start.saturating_add(page_size).min(track_count);
            row = row.child(
                div()
                    .px_1()
                    .text_xs()
                    .text_color(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Muted,
                    )))
                    .child(theme::text(format!(
                        "tracks {first}–{last} / {track_count}"
                    ))),
            );
        }

        if let Some((track, scene)) = self.session_grid.selected_cell {
            let is_empty_destination = self.state.as_ref().is_some_and(|state| {
                state.project.track(track).is_some()
                    && state.project.session_cell(track, scene).is_none()
            });
            if is_empty_destination {
                row = row.child(self.session_icon(
                    active_theme,
                    "↓",
                    "import audio source to empty cell · one-shot",
                    "session-import-audio-source",
                    cx.listener(move |view, _, _, cx| {
                        if revision.is_some_and(|revision| {
                            view.session_callback_current(revision, generation)
                        }) {
                            view.import_audio_to_session_dialog(track, scene, cx);
                        }
                        cx.notify();
                    }),
                ));
                row = row.child(self.session_icon(
                    active_theme,
                    "♪",
                    "create midi cell",
                    "session-create-midi",
                    cx.listener(move |view, _, _, cx| {
                        if revision.is_some_and(|revision| {
                            view.session_callback_current(revision, generation)
                        }) {
                            view.create_session_midi(track, scene);
                        }
                        cx.notify();
                    }),
                ));
            }
            row = row
                .child(self.session_icon(
                    active_theme,
                    "⇥",
                    "copy audio source from arrange view · one-shot source only",
                    "session-copy-audio-source",
                    cx.listener(move |view, _, _, cx| {
                        if revision.is_some_and(|revision| {
                            view.session_callback_current(revision, generation)
                        }) {
                            view.copy_arrangement_audio_to_session(track, scene);
                        }
                        cx.notify();
                    }),
                ))
                .child(self.session_icon(
                    active_theme,
                    "♪",
                    "copy selected arrange view midi clip",
                    "session-copy-midi",
                    cx.listener(move |view, _, _, cx| {
                        if revision.is_some_and(|revision| {
                            view.session_callback_current(revision, generation)
                        }) {
                            view.copy_arrangement_midi_to_session(track, scene);
                        }
                        cx.notify();
                    }),
                ))
                .child(self.session_icon(
                    active_theme,
                    "■",
                    "set stop cell",
                    "session-set-stop",
                    cx.listener(move |view, _, _, cx| {
                        if revision.is_some_and(|revision| {
                            view.session_callback_current(revision, generation)
                        }) {
                            view.set_session_stop_cell(track, scene);
                        }
                        cx.notify();
                    }),
                ));
        }
        if let Some(message) = route_feedback {
            row = row.child(
                div()
                    .px_1()
                    .text_xs()
                    .text_color(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Muted,
                    )))
                    .child(theme::text(message)),
            );
        }
        let show_io = timeline.mixer_show_io;
        let show_sends = timeline.mixer_show_sends;
        let has_returns = self
            .state
            .as_ref()
            .is_some_and(|state| !state.project.return_tracks().is_empty());
        let (io_bg, io_fg) = crate::editor::track_gain::activator_colors(active_theme, show_io);
        let (sends_bg, sends_fg) =
            crate::editor::track_gain::activator_colors(active_theme, show_sends && has_returns);
        row = row
            .child(div().flex_1())
            .child(
                crate::editor::waveform::toggle_button_with_style(
                    "i·o",
                    if show_io {
                        "hide mixer in/out section"
                    } else {
                        "show mixer in/out section"
                    },
                    ("console-toggle-io", 0),
                    theme::action_style(active_theme).with_state_colors(io_bg, io_fg),
                )
                .debug_selector(|| "console-toggle-io".into())
                .px(px(5.0))
                .h(px(18.0))
                .rounded(px(2.0))
                .border_1()
                .border_color(rgb(theme::control_style(active_theme).border))
                .text_size(px(9.5))
                .on_click(cx.listener(|view, _, _, cx| {
                    let show_io = view.surfaces.timeline.update(cx, |surface, cx| {
                        surface.state.mixer_show_io = !surface.state.mixer_show_io;
                        cx.notify();
                        surface.state.mixer_show_io
                    });
                    if !show_io {
                        view.tracks.io.menu = None;
                    }
                    cx.notify();
                })),
            )
            .child(
                crate::editor::waveform::toggle_button_with_style(
                    "s",
                    if show_sends {
                        "hide mixer sends section"
                    } else {
                        "show mixer sends section"
                    },
                    ("console-toggle-sends", 0),
                    theme::action_style(active_theme).with_state_colors(sends_bg, sends_fg),
                )
                .debug_selector(|| "console-toggle-sends".into())
                .w(px(20.0))
                .h(px(18.0))
                .rounded(px(2.0))
                .border_1()
                .border_color(rgb(theme::control_style(active_theme).border))
                .text_size(px(9.5))
                .opacity(if has_returns { 1.0 } else { 0.45 })
                .on_click(cx.listener(|view, _, _, cx| {
                    if view.surfaces.timeline.read(cx).state.mixer_show_sends
                        && crate::editor::device_panel::pending_send(view, cx).is_some()
                    {
                        return;
                    }
                    view.surfaces.timeline.update(cx, |surface, cx| {
                        surface.state.mixer_show_sends = !surface.state.mixer_show_sends;
                        cx.notify();
                    });
                    cx.notify();
                })),
            );
        row
    }
}
