//! Native Session performance surface.
use super::*;
use std::sync::atomic::Ordering::Acquire;
use theme::PaletteRole;

#[derive(Clone, Copy)]
enum Press {
    Console,
    Stop,
    AddScene(&'static str),
    Length(TrackId),
    Hold(TrackId),
    Follow(TrackId),
    Cue(Option<TrackId>, usize),
}

#[derive(Clone, Copy)]
struct Stamp {
    revision: u64,
    generation: u64,
    output: Option<u64>,
    routes: Option<SessionRouteSnapshot>,
}

impl Stamp {
    fn button(
        self,
        id: impl Into<ElementId>,
        title: gpui::SharedString,
        action: Option<Press>,
        selected: bool,
        cx: &mut Context<EditorView>,
    ) -> gpui::Stateful<Div> {
        let t = theme::ActiveTheme::get(cx);
        let button = hex_widgets::toggle_action(title, theme::action_style(t))
            .id(id)
            .h(px(25.0))
            .px_2()
            .text_xs()
            .flex_shrink_0()
            .when(selected, |b| {
                b.bg(rgb(theme::color_in(t, PaletteRole::Secondary)))
                    .text_color(rgb(theme::color_in(t, PaletteRole::OnSecondary)))
            });
        let button = match action {
            Some(Press::Console) => button.debug_selector(|| "heartbeat-console".into()),
            Some(Press::Stop) => button.debug_selector(|| "heartbeat-stop".into()),
            Some(Press::AddScene(name)) => {
                button.debug_selector(move || format!("heartbeat-add-{name}"))
            }
            _ => button,
        };
        if let Some(action) = action {
            button.on_click(cx.listener(move |view, _, _, cx| {
                if let Err(message) = view.heartbeat_press(self, action) {
                    view.error = Some(message.into());
                }
                cx.notify();
            }))
        } else {
            button.opacity(if selected { 1.0 } else { 0.5 })
        }
    }
}

impl EditorView {
    fn heartbeat_beat(&self, snapshot: SessionRouteSnapshot, frame: u64) -> Option<BeatTime> {
        let audible = self.audio_pub.audible_playback.as_ref()?;
        if self.audio_status()?.applied_revision.load(Acquire) != snapshot.audio_revision {
            return None;
        }
        match &audible.observation {
            Some(o) => o
                .activity()
                .performance_beat_at(frame, snapshot.clock_anchor)
                .ok(),
            None => audible
                .prepared_revision
                .as_ref()?
                .midi_performance_beat_at(frame, snapshot.clock_anchor)
                .ok(),
        }
    }

    fn heartbeat_position(
        &self,
        module: &Module,
        snapshot: Option<SessionRouteSnapshot>,
    ) -> Position {
        module.position(
            |id| self.route_entry_for_track(id.value(), snapshot, snapshot.is_some()),
            |beat| {
                Some(
                    self.state
                        .as_ref()?
                        .project
                        .meter_map()
                        .position(beat)
                        .ok()?
                        .bar(),
                )
            },
            |frame| self.heartbeat_beat(snapshot?, frame),
        )
    }

    fn heartbeat_press(&mut self, stamp: Stamp, press: Press) -> Result<(), &'static str> {
        match press {
            Press::Stop => {
                self.stop_transport(true);
                return Ok(());
            }
            Press::Console => {
                self.session_grid.heartbeat.open = false;
                return Ok(());
            }
            _ => {}
        }
        if !self.session_callback_current(stamp.revision, stamp.generation)
            || !self.session_grid.heartbeat.open
            || self.mode != EditorMode::Session
        {
            return Err("heartbeat set changed · try again");
        }
        let controls = &self.session_grid.heartbeat;
        if let Press::AddScene(name) = press {
            if controls.locked() {
                return Err("stop before adding a scene");
            }
            if self.state.as_ref().is_some_and(|s| {
                s.project
                    .scenes()
                    .iter()
                    .any(|scene| scene_has_name(scene, name))
            }) {
                return Err("scene already exists");
            }
            self.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::AddScene { name: name.into() },
            )));
            return Ok(());
        }
        let set = controls
            .cached
            .as_ref()
            .and_then(|c| c.set.as_ref().ok())
            .cloned()
            .ok_or("prepare two console rows first")?;
        if let Press::Length(id) = press {
            if controls.locked() {
                return Err("stop before changing outer length");
            }
            let next = match controls.length(id) {
                4 => 8,
                8 => 16,
                _ => 4,
            };
            self.session_grid.heartbeat.lengths.insert(id, next);
            return Ok(());
        }
        if self.settings.playback.loading
            || self.session_grid.pending_session_ticket.is_some()
            || controls.sending.is_some()
        {
            return Err("wait for the current audio request");
        }
        let snapshot = stamp.routes.ok_or("wait for prepared session routes")?;
        let audible = self
            .audio_pub
            .audible_playback
            .as_ref()
            .ok_or("wait for project audio")?;
        let identity = self
            .audio
            .as_ref()
            .and_then(|a| a.control.output_identity())
            .ok_or("audio unavailable")?;
        if stamp.output != Some(identity) {
            return Err("audio output changed · prepare heartbeat again");
        }
        let current = self.session_grid.routes.matching_snapshot(
            identity,
            Some((
                audible.audio_revision,
                audible.state.revision,
                audible.project_generation,
            )),
            stamp.revision,
            stamp.generation,
        );
        if !current.is_some_and(|s| {
            s.audio_revision == snapshot.audio_revision
                && s.route_state_generation == snapshot.route_state_generation
        }) {
            return Err("session routes changed · try again");
        }
        let position = |m| self.heartbeat_position(m, stamp.routes);
        let follower = |m: &&Module| !controls.held.contains(&m.id);
        let main = main_position(set.modules.iter().filter(follower).map(position));
        let (solo, target, change) = match press {
            Press::Cue(None, target) => {
                if main.busy {
                    return Err("main already has a queued cue");
                }
                if controls.live && main.active == Some(target) {
                    return Ok(());
                }
                (
                    None,
                    target,
                    if controls.live {
                        Change::Switch
                    } else {
                        Change::Start
                    },
                )
            }
            Press::Hold(id) | Press::Follow(id) | Press::Cue(Some(id), _) => {
                if !controls.live {
                    return Err("start main first");
                }
                let module = set
                    .modules
                    .iter()
                    .find(|m| m.id == id)
                    .ok_or("module unavailable")?;
                let status = position(module);
                if status.busy {
                    return Err("module already has a queued cue");
                }
                if let Press::Hold(_) = press {
                    if main.busy {
                        return Err("wait for main to arrive");
                    }
                    if !set
                        .modules
                        .iter()
                        .any(|m| m.id != id && !controls.held.contains(&m.id))
                    {
                        return Err("keep one module following main");
                    }
                    self.session_grid.heartbeat.held.insert(id);
                    return Ok(());
                }
                if !controls.held.contains(&id) {
                    return Err("select override first");
                }
                if let Press::Cue(_, target) = press {
                    if status.active == Some(target) {
                        return Ok(());
                    }
                    (Some(id), target, Change::Switch)
                } else {
                    if main.busy {
                        return Err("wait for main to arrive");
                    }
                    let target = main.active.ok_or("main has no confirmed state")?;
                    if status.active == Some(target) {
                        self.session_grid.heartbeat.held.remove(&id);
                        return Ok(());
                    }
                    (Some(id), target, Change::Rejoin(id))
                }
            }
            _ => return Err("invalid heartbeat control"),
        };
        let command = SessionPlaybackCommand::LaunchSceneTracks {
            scene: *set.scenes.get(target).ok_or("unknown scene")?,
            scope: set.scope(controls, solo)?,
            quantization: LaunchQuantization::FourBars,
            note_chase: self.settings.playback.policy(),
        };
        self.queue_session_command(command, stamp.revision);
        if self.session_grid.pending_session_ticket.is_some() {
            self.session_grid.heartbeat.sending = Some(change);
        }
        Ok(())
    }

    pub(in crate::editor::session_grid) fn heartbeat_panel(
        &mut self,
        snapshot: Option<SessionRouteSnapshot>,
        playing: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(state) = self.state.clone() else {
            return div();
        };
        let stamp = Stamp {
            generation: self.project_generation,
            revision: state.revision,
            output: self
                .audio
                .as_ref()
                .and_then(|a| a.control.output_identity()),
            routes: snapshot,
        };
        let set =
            self.session_grid
                .heartbeat
                .read(&state.project, stamp.generation, stamp.revision);
        let controls = &self.session_grid.heartbeat;
        let color = theme::ActiveTheme::get(cx);
        let ink = |role| rgb(theme::color_in(color, role));
        let row = || {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(ink(PaletteRole::Border))
        };
        let beat = snapshot.and_then(|s| {
            self.heartbeat_beat(s, self.audio_status()?.performance_frame.load(Acquire))
        });
        let now = beat.and_then(|b| state.project.meter_map().position(b).ok());
        let mut header = row()
            .bg(ink(PaletteRole::Raised))
            .child(stamp.button(
                "heartbeat-stop",
                theme::text("stop"),
                Some(Press::Stop),
                false,
                cx,
            ))
            .child(stamp.button(
                "heartbeat-console",
                theme::text("console"),
                Some(Press::Console),
                false,
                cx,
            ))
            .child(theme::text("heartbeat"))
            .child(theme::text(if controls.sending.is_some() {
                "sending…"
            } else if controls.live {
                "live lock · stop to unlock"
            } else {
                "start to lock"
            }));
        if let Some(now) = now {
            header = header.child(theme::text(format!(
                "bar {} · beat {}",
                now.bar(),
                now.beat()
            )));
        }
        let panel = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .text_sm()
            .text_color(ink(PaletteRole::Text))
            .bg(ink(PaletteRole::Surface))
            .child(header);
        let set = match set {
            Ok(set) => set,
            Err(message) => {
                let mut setup = row().child(theme::text(message));
                for (index, name) in SCENE_NAMES.into_iter().enumerate() {
                    if !state
                        .project
                        .scenes()
                        .iter()
                        .any(|scene| scene_has_name(scene, name))
                    {
                        setup = setup.child(stamp.button(
                            ("heartbeat-add-scene", index),
                            theme::text(format!("add {name}")),
                            (!controls.locked()).then_some(Press::AddScene(name)),
                            false,
                            cx,
                        ));
                    }
                }
                return panel.child(setup);
            }
        };
        let mut body = div()
            .id("heartbeat-lanes")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        let sending = controls.sending.is_some();
        let ready = !sending && snapshot.is_some();
        let mut main = row().child(theme::text("main · 4 bars"));
        let followers = set
            .modules
            .iter()
            .filter(|m| !controls.held.contains(&m.id))
            .map(|m| self.heartbeat_position(m, snapshot));
        let conductor = main_position(followers);
        let busy = conductor.busy;
        for (index, name) in set.names.iter().enumerate() {
            let active = controls.live && conductor.active == Some(index);
            main = main.child(stamp.button(
                ("heartbeat-main", index),
                name.clone().into(),
                (ready && !busy && !active).then_some(Press::Cue(None, index)),
                active,
                cx,
            ));
        }
        if let Some((state, bar)) = conductor.pending {
            main = main
                .child(theme::text("queued"))
                .child(set.names[state].clone())
                .child(theme::text(format!("bar {bar}")));
        }
        if snapshot.is_none() {
            let reason = self
                .audio_status()
                .and_then(|s| s.session_capability())
                .and_then(hex_engine::SessionCapabilityStatus::message)
                .unwrap_or("waiting for prepared session audio");
            main = main.child(theme::text(reason));
        }
        body = body.child(main);
        if !controls.locked() {
            body = body.child(row().text_xs().text_color(ink(PaletteRole::Muted)).child(
                theme::text(
                    "choose a main scene to start · click a length to set the loop counter",
                ),
            ));
        }
        for module in &set.modules {
            let id = module.id;
            let held = controls.held.contains(&id);
            let position = self.heartbeat_position(module, snapshot);
            let length = controls.length(id);
            let live = controls.live && ready && playing && !position.busy;
            let mut lane = row()
                .child(div().w(px(144.0)).truncate().child(module.name.clone()))
                .child(stamp.button(
                    ("heartbeat-hold", id.value()),
                    theme::text(if held {
                        "override · rejoin"
                    } else {
                        "follow · override"
                    }),
                    (live && !busy).then_some(if held {
                        Press::Follow(id)
                    } else {
                        Press::Hold(id)
                    }),
                    held,
                    cx,
                ))
                .child(stamp.button(
                    ("heartbeat-length", id.value()),
                    theme::text(format!("{length} bars")),
                    (!controls.locked()).then_some(Press::Length(id)),
                    false,
                    cx,
                ));
            for (index, name) in set.names.iter().enumerate() {
                let active = playing && position.active == Some(index);
                let key = if index == 0 {
                    "heartbeat-break"
                } else {
                    "heartbeat-drive"
                };
                lane = lane.child(stamp.button(
                    (key, id.value()),
                    name.clone().into(),
                    (live && held && !active).then_some(Press::Cue(Some(id), index)),
                    active,
                    cx,
                ));
            }
            if let Some((state, bar)) = position.pending {
                lane = lane.child(
                    div()
                        .flex()
                        .gap_1()
                        .text_color(ink(PaletteRole::WarmAccent))
                        .child(theme::text("queued"))
                        .child(set.names[state].clone())
                        .child(theme::text(format!("· bar {bar}"))),
                );
            } else if position.busy {
                lane = lane.child(theme::text("waiting for routes"));
            }
            if playing
                && let (Some(index), Some(origin), Some(now)) =
                    (position.active, position.origin, now)
                && let Some((bar, loops)) = cycle(now.bar(), origin, length)
            {
                lane = lane
                    .child(theme::text("playing"))
                    .child(set.names[index].clone())
                    .child(theme::text(format!("· {bar}/{length} · {loops} loops")));
            }
            body = body.child(lane);
        }
        panel.child(body)
    }
}
