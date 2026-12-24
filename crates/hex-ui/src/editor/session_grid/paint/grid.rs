//! Session grid container, track header strip and pinned console layout.

use super::super::*;
use hex_ui_model::console_mixer_layout::MIN_COLUMN_WIDTH;

impl EditorView {
    pub(in crate::editor) fn session_grid(
        &mut self,
        timeline: &crate::editor::surface_views::TimelineSurfaceState,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(state) = self.state.clone() else {
            return div().flex_1().min_h_0();
        };
        let revision = state.revision;
        let generation = self.project_generation;
        let tracks = state.project.tracks();
        let scenes = state.project.scenes();
        let audible = self.audio_pub.audible_playback.as_ref().map(|candidate| {
            (
                candidate.audio_revision,
                candidate.state.revision,
                candidate.project_generation,
            )
        });
        let route_snapshot = self.audio.as_ref().and_then(|audio| {
            self.session_grid.routes.matching_snapshot(
                audio.control.output_identity()?,
                audible,
                revision,
                generation,
            )
        });
        let transport_playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire));
        let routes_ready = route_snapshot.is_some_and(|snapshot| {
            self.session_grid.routes.routes_available(
                snapshot,
                &state.project,
                revision,
                generation,
            )
        });
        if self.session_grid.heartbeat.open {
            return self.heartbeat_panel(
                route_snapshot.filter(|_| routes_ready),
                transport_playing,
                cx,
            );
        }
        let available_width = self.workspace_body_width(window);
        crate::editor::device_panel::retire_removed_send_controls(self, cx);
        let pending_send = crate::editor::device_panel::pending_send(self, cx);
        let pending_return = self
            .tracks
            .name
            .pending_return(generation)
            .or_else(|| {
                self.tracks
                    .gain_controls
                    .pending_return_gain(generation, cx)
            })
            .or_else(|| pending_send.map(|(_, id)| id));
        let column_width = self.console_column_width();
        let return_page = self.session_grid.console_returns.page(
            &state.project,
            generation,
            available_width - column_width - SCENE_HEADER_WIDTH - 12.0,
            pending_return,
        );
        let return_width = return_page.width();
        let viewport_width = (available_width - return_width - SCENE_HEADER_WIDTH - 12.0).max(0.0);
        let visible_columns = (viewport_width / column_width).floor().max(1.0) as usize;
        self.session_grid.visible_columns = visible_columns;
        let indices = &self
            .timeline_nav
            .arrangement_focus
            .projection
            .console_indices;
        let track_count = indices.len();
        self.session_grid
            .mixer_resize
            .update_horizontal_bounds(viewport_width, track_count);
        if let Some(index) = pending_send.and_then(|(track, _)| {
            indices.iter().position(|&index| {
                tracks
                    .get(index)
                    .is_some_and(|candidate| candidate.id() == track)
            })
        }) {
            let range = crate::editor::console_track_page::visible_track_range(
                indices.len(),
                self.session_grid.track_start,
                visible_columns,
            );
            if index < range.start || index >= range.end {
                self.session_grid.track_start = index.saturating_sub(visible_columns - 1);
                self.session_grid.scroll_sub_px = 0.0;
            }
        }
        self.clamp_console_horizontal_scroll();
        let scroll_sub_px = self.session_grid.scroll_sub_px;
        let max_render = track_count
            .saturating_sub(self.session_grid.track_start)
            .max(visible_columns);
        let render_columns = ((viewport_width + scroll_sub_px) / column_width)
            .ceil()
            .max(visible_columns as f32) as usize;
        let page_columns = render_columns.min(max_render).max(1);
        self.session_grid.rendered_columns = page_columns;
        let page = self.session_track_page(&state.project, page_columns);
        let column_start = page.range.start;
        let next_track = page.next;
        let frame = ColumnFrame::capture(self, window, revision);
        let row_context = SessionRowContext {
            frame,
            revision,
            generation,
            page: page.clone(),
            route_snapshot,
            routes_ready,
            transport_playing,
            stroke: 1.0 / window.scale_factor().max(1.0),
            return_width,
            column_width,
            scroll_sub_px,
        };
        let active_theme = theme::ActiveTheme::get(cx);
        let header = div()
            .relative()
            .w_full()
            .h(px(TRACK_HEADER_HEIGHT))
            .flex_shrink_0()
            .flex()
            .when(scroll_sub_px > 0.0, |row| row.ml(px(-scroll_sub_px)))
            .border_b_1()
            .border_color(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Border,
            )))
            .children(
                page.displayed_columns()
                    .enumerate()
                    .filter_map(|(index, column)| match column {
                        Some(column) => tracks
                            .get(column.index)
                            .filter(|track| track.id() == column.id)
                            .map(Ok),
                        None => page.proposal_at(index).map(Err),
                    })
                    .map(|column| {
                        let track = match column {
                            Ok(track) => track,
                            Err(TrackProposal::Device { .. }) => {
                                return self.proposed_session_track(column_width, cx);
                            }
                            Err(TrackProposal::AudioImport(row)) => {
                                return self
                                    .import_header(row, column_width, active_theme)
                                    .id(("pending-import", row));
                            }
                            Err(TrackProposal::Empty(id)) => {
                                return self.proposed_session_empty_track(
                                    active_theme,
                                    id,
                                    column_width,
                                );
                            }
                        };
                        let track_id = track.id();
                        let colors = theme::element_colors(active_theme, track.color());
                        let selected = self.tracks.selection.contains(track_id);
                        let hierarchy_indent =
                            self.timeline_nav.track_hierarchy_indent.pixels(track_id);
                        let ancestors =
                            self.timeline_nav.track_hierarchy_indent.ancestors(track_id);
                        let band_height = ancestors.len() as f32 * GROUP_BAND_HEIGHT;
                        let group_bands = ancestors
                            .iter()
                            .enumerate()
                            .map(|(depth, &(ancestor, color))| {
                                div()
                                    .absolute()
                                    .left_0()
                                    .right_0()
                                    .top(px(depth as f32 * GROUP_BAND_HEIGHT))
                                    .h(px(GROUP_BAND_HEIGHT))
                                    .debug_selector(move || {
                                        format!(
                                            "session-group-band-{}-{}",
                                            track_id.value(),
                                            ancestor.value()
                                        )
                                    })
                                    .bg(rgb(theme::element_colors(active_theme, color).accent))
                            })
                            .collect::<Vec<_>>();
                        let header_focus = self.track_header_focus(track_id, cx);
                        let click_focus = header_focus.clone();
                        let header = div()
                            .id(("session-track", track.id().value()))
                            .track_focus(&header_focus)
                            .key_context("hex_track_header")
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(
                                    move |view, event: &gpui::MouseDownEvent, window, cx| {
                                        if event.click_count == 1 {
                                            view.begin_track_reorder(
                                                track_id,
                                                event.position,
                                                window,
                                                cx,
                                            );
                                        }
                                    },
                                ),
                            )
                            .on_click(cx.listener(
                                move |view, event: &gpui::ClickEvent, window, cx| {
                                    view.select_track_with_modifiers(
                                        track_id,
                                        event.modifiers(),
                                        window,
                                    );
                                    view.session_grid.selected_cell = None;
                                    view.session_grid.selected_scene = None;
                                    click_focus.focus(window);
                                    cx.notify();
                                },
                            ))
                            .debug_selector(move || format!("session-track-{}", track_id.value()))
                            .relative()
                            .children(selected.then(|| {
                                div()
                                    .absolute()
                                    .inset_0()
                                    .border_1()
                                    .border_color(rgb(theme::color_in(
                                        active_theme,
                                        theme::PaletteRole::Primary,
                                    )))
                                    .debug_selector(move || {
                                        format!("selected-console-track-{}", track_id.value())
                                    })
                            }))
                            .children(group_bands)
                            .child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .right_0()
                                    .top(px(band_height))
                                    .h(px(4.0))
                                    .debug_selector(move || {
                                        format!("session-track-color-strip-{}", track_id.value())
                                    })
                                    .bg(rgb(colors.accent)),
                            )
                            .on_mouse_down(
                                gpui::MouseButton::Right,
                                cx.listener(
                                    move |view, event: &gpui::MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        view.open_track_color_context_menu(
                                            event.position,
                                            track_id,
                                            window,
                                            cx,
                                        );
                                    },
                                ),
                            )
                            .w(px(column_width))
                            .pt(px(if band_height > 0.0 {
                                band_height + 4.0
                            } else {
                                0.0
                            }))
                            .flex_shrink_0()
                            .px_2()
                            .flex()
                            .items_center()
                            .border_l_1()
                            .border_color(rgb(theme::color_in(
                                active_theme,
                                theme::PaletteRole::Border,
                            )))
                            .bg(rgb(colors.accent))
                            .text_size(px(11.0))
                            .line_height(px(14.0))
                            .relative()
                            .children(
                                self.signal_path_marker(
                                    hex_project::RoutingOwner::Track(track_id),
                                    cx,
                                ),
                            )
                            .text_color(rgb(theme::color_in(
                                active_theme,
                                theme::PaletteRole::ClipText,
                            )))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .flex()
                                    .items_center()
                                    .debug_selector(move || {
                                        format!("session-track-label-{}", track_id.value())
                                    })
                                    .children((hierarchy_indent > 0.0).then(|| {
                                        div()
                                            .w(px(hierarchy_indent))
                                            .flex_shrink_0()
                                            .debug_selector(move || {
                                                format!(
                                                    "track-hierarchy-indent-{}",
                                                    track_id.value()
                                                )
                                            })
                                    }))
                                    .children(track.is_group().then(|| {
                                        let folded = self
                                            .timeline_nav
                                            .arrangement_focus
                                            .projection
                                            .folded(track_id);
                                        div()
                                            .id(("console-group-fold", track_id.value()))
                                            .debug_selector(move || {
                                                format!("console-group-fold-{}", track_id.value())
                                            })
                                            .w(px(14.0))
                                            .flex_shrink_0()
                                            .cursor_pointer()
                                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation()
                                            })
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                cx.stop_propagation();
                                                if view.mode == EditorMode::Session
                                                    && view.track_view_change_available(cx)
                                                    && view
                                                        .state
                                                        .as_ref()
                                                        .and_then(|state| {
                                                            state.project.track(track_id)
                                                        })
                                                        .is_some_and(hex_project::Track::is_group)
                                                {
                                                    view.timeline_nav
                                                        .arrangement_focus
                                                        .projection
                                                        .toggle_fold(track_id);
                                                    view.reconcile_arrangement_focus();
                                                    cx.notify();
                                                }
                                            }))
                                            .tooltip(move |_, cx| {
                                                cx.new(|_| crate::editor::transport::MiniTooltip {
                                                    kind: crate::tooltips::Kind::Identification,
                                                    description: if folded {
                                                        "expand group"
                                                    } else {
                                                        "fold group"
                                                    }
                                                    .into(),
                                                })
                                                .into()
                                            })
                                            .child(theme::text(if folded { "▸" } else { "▾" }))
                                    }))
                                    // Keep the label in the selectable header. Only the
                                    // adjacent disclosure arrow should toggle the group.
                                    .children(track.is_group().then(|| {
                                        let compact =
                                            column_width - hierarchy_indent < MIN_COLUMN_WIDTH;
                                        div()
                                            .debug_selector(move || {
                                                format!("console-group-label-{}", track_id.value())
                                            })
                                            .flex_shrink_0()
                                            .mr(px(4.0))
                                            .px(px(3.0))
                                            .rounded(px(2.0))
                                            .bg(rgb(colors.accent_text))
                                            .text_color(rgb(colors.accent))
                                            .text_size(px(9.5))
                                            .line_height(px(14.0))
                                            .child(theme::text(if compact { "g" } else { "group" }))
                                    }))
                                    .child(div().flex_1().min_w_0().truncate().child(theme::text(
                                        hex_session::service::text::verbatim(track.name()),
                                    )))
                                    .children(self.track_performance_indicator(
                                        active_theme,
                                        hex_engine::OutputCaptureId::Track(track_id),
                                    ))
                                    .children(self.track_latency_indicator(
                                        active_theme,
                                        crate::editor::track_latency::Owner::Track(track_id),
                                    )),
                            )
                            .child(self.track_tag_corner(track, cx).top(px(band_height)))
                            .children(self.route_marker_for_track(
                                track.id().value(),
                                route_snapshot,
                                routes_ready,
                                transport_playing,
                            ))
                            .children([self.focal_header_slot_or_inline(track_id, active_theme)]);
                        let header = self.device_drop_header(track_id, header, cx);
                        header
                            .child(self.console_column_edge(
                                Some(track_id),
                                SessionSceneTarget::Insert { before: None },
                                frame,
                                true,
                                format!("console-column-header-before-{}", track_id.value()),
                                cx,
                            ))
                            .child(self.console_column_resize_handle(
                                format!("console-column-resize-{}", track_id.value()),
                                cx,
                            ))
                    }),
            )
            .child(
                self.console_column_surface(
                    div()
                        .id("console-column-header-tail")
                        .debug_selector(|| "console-column-header-tail".into())
                        .flex_1()
                        .min_w(px(12.0))
                        .h_full(),
                    next_track,
                    SessionSceneTarget::Insert { before: None },
                    frame,
                    true,
                    cx,
                ),
            );
        let header = crate::editor::console_columns::pinned_row(
            header,
            return_width,
            self.console_main_header(
                SCENE_HEADER_WIDTH,
                &return_page,
                frame,
                timeline.routing_open,
                cx,
            ),
            TRACK_HEADER_HEIGHT,
        )
        .child(self.console_reorder_layer(
            page.clone(),
            frame,
            column_width,
            scroll_sub_px,
            SCENE_HEADER_WIDTH + return_width,
            cx,
        ));

        let scene_rows = uniform_list(
            "session-scene-rows",
            scenes.len().saturating_add(1),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let mut rows = Vec::with_capacity(range.end.saturating_sub(range.start));
                for index in range {
                    rows.push(this.session_scene_row(index, row_context.clone(), cx));
                }
                rows
            }),
        )
        .flex_1()
        .min_h_0()
        .track_scroll(self.session_grid.scene_scroll.clone());

        let route_feedback = if routes_ready {
            None
        } else if route_snapshot.is_some() || self.audio.is_none() {
            Some("session routes unavailable")
        } else {
            Some("audio updating")
        };
        let body_height_cell = std::rc::Rc::clone(&timeline.console_body_height);
        let measured_body_height = body_height_cell.get();
        let sections_above = self.console_mixer_sections_above_fader_with(
            timeline.mixer_show_io,
            timeline.mixer_show_sends,
            return_page.range.len(),
            cx,
        );
        let horizontal_scrollbar =
            self.console_horizontal_scrollbar(return_width, SCENE_HEADER_WIDTH, cx);
        let scrollbar_height = if horizontal_scrollbar.is_some() {
            hex_ui_model::console_mixer_layout::HORIZONTAL_SCROLLBAR_HEIGHT
        } else {
            0.0
        };
        self.session_grid.mixer_resize.update_max_height(
            measured_body_height,
            TRACK_HEADER_HEIGHT,
            sections_above + scrollbar_height,
        );
        let fader_height = self.console_mixer_fader_height();
        let mixer_total_height = sections_above
            + hex_ui_model::console_mixer_layout::RESIZE_HANDLE_HEIGHT
            + fader_height
            + scrollbar_height;
        let pan_entity = cx.entity();
        let pinned_right_width = return_width + SCENE_HEADER_WIDTH;
        let body = div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                gpui::canvas(
                    move |bounds, window, cx| {
                        let height = f32::from(bounds.size.height);
                        if height.is_finite()
                            && height > 0.0
                            && body_height_cell.replace(height) != height
                        {
                            // Fader bounds were calculated before layout, using the previous height.
                            let view = window.current_view();
                            cx.defer(move |cx| cx.notify(view));
                        }
                    },
                    move |bounds, _, window, _| {
                        let tracks_right = bounds.right() - px(pinned_right_width.max(0.0));
                        let header_bottom = bounds.top() + px(TRACK_HEADER_HEIGHT);
                        let mixer_top = bounds.bottom() - px(mixer_total_height);
                        let wheel_entity = pan_entity.clone();
                        window.on_mouse_event(
                            move |event: &gpui::ScrollWheelEvent, phase, _, cx| {
                                if !bounds.contains(&event.position)
                                    || event.position.x >= tracks_right
                                {
                                    return;
                                }
                                let delta = event.delta.pixel_delta(px(36.0));
                                let dx = f32::from(delta.x);
                                let dy = f32::from(delta.y);
                                let over_scene_rows = event.position.y > header_bottom
                                    && event.position.y < mixer_top;
                                // Let the device list consume vertical scrolling before
                                // falling back to panning the mixer. Keep horizontal
                                // and shift-wheel gestures on the Console itself.
                                let defer_to_slots = event.position.y >= mixer_top
                                    && !event.modifiers.shift
                                    && dy.abs() >= dx.abs();
                                if phase.bubble() != defer_to_slots {
                                    return;
                                }
                                let horizontal = if event.modifiers.shift && dy.abs() >= dx.abs() {
                                    -dy
                                } else if dx.abs() > dy.abs() && dx != 0.0 {
                                    -dx
                                } else if !over_scene_rows && dy != 0.0 {
                                    -dy
                                } else {
                                    0.0
                                };
                                if horizontal == 0.0 || !horizontal.is_finite() {
                                    return;
                                }
                                let scrolled = wheel_entity.update(cx, |view, cx| {
                                    view.scroll_console_horizontal_by(horizontal, cx)
                                });
                                if scrolled {
                                    cx.stop_propagation();
                                }
                            },
                        );
                        let down_entity = pan_entity.clone();
                        window.on_mouse_event(
                            move |event: &gpui::MouseDownEvent, phase, window, cx| {
                                if !phase.capture()
                                    || event.button != gpui::MouseButton::Middle
                                    || !bounds.contains(&event.position)
                                    || event.position.x >= tracks_right
                                {
                                    return;
                                }
                                let started = down_entity.update(cx, |view, cx| {
                                    view.begin_console_horizontal_pan(
                                        f32::from(event.position.x),
                                        window,
                                        cx,
                                    )
                                });
                                if started {
                                    cx.stop_propagation();
                                }
                            },
                        );
                        let move_entity = pan_entity.clone();
                        window.on_mouse_event(
                            move |event: &gpui::MouseMoveEvent, phase, window, cx| {
                                if !phase.capture()
                                    || !move_entity.read(cx).session_grid.mixer_resize.pan_active()
                                {
                                    return;
                                }
                                if event.pressed_button != Some(gpui::MouseButton::Middle) {
                                    move_entity.update(cx, |view, cx| {
                                        view.finish_console_horizontal_pan(cx);
                                    });
                                    return;
                                }
                                let moved = move_entity.update(cx, |view, cx| {
                                    view.update_console_horizontal_pan(
                                        f32::from(event.position.x),
                                        window,
                                        cx,
                                    )
                                });
                                if moved {
                                    cx.stop_propagation();
                                }
                            },
                        );
                        let up_entity = pan_entity.clone();
                        window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, _, cx| {
                            if !phase.capture()
                                || event.button != gpui::MouseButton::Middle
                                || !up_entity.read(cx).session_grid.mixer_resize.pan_active()
                            {
                                return;
                            }
                            let finished = up_entity
                                .update(cx, |view, cx| view.finish_console_horizontal_pan(cx));
                            if finished {
                                cx.stop_propagation();
                            }
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .flex()
                    .overflow_hidden()
                    .child(header),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .flex()
                    .child(scene_rows),
            )
            .child(self.console_mixer_row(
                &page,
                crate::editor::console_mixer::ConsoleMixerLayout {
                    column_width,
                    scroll_sub_px,
                    scene_width: SCENE_HEADER_WIDTH,
                },
                &return_page,
                timeline,
                cx,
            ))
            .children(horizontal_scrollbar)
            .children(self.console_return_bank(
                &return_page,
                frame,
                SCENE_HEADER_WIDTH,
                timeline,
                scrollbar_height,
                cx,
            ));
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.session_toolbar(
                cx,
                visible_columns,
                column_start,
                track_count,
                route_feedback,
                timeline,
            ))
            .child(body)
            .child(self.track_reorder_events(cx))
    }
}
