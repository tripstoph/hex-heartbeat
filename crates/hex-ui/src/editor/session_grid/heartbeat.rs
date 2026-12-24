//! First playable Heartbeat set. Console owns both rows and their clip IDs.
//! A root group contributes its ordinary descendants, a lone track contributes
//! itself. Only roots with material in either row participate. This projection
//! never edits a project or advances a clock.
use super::*;
use hex_engine::session_playback::SessionTrackScope;
use std::collections::{HashMap, HashSet};

mod panel;
#[cfg(test)]
mod tests;

const SCENE_NAMES: [&str; 2] = ["break", "vorwärts"];

fn scene_has_name(scene: &hex_project::Scene, name: &str) -> bool {
    scene.name().trim().to_lowercase() == name
}

fn cycle(bar: u64, origin: u64, length: u64) -> Option<(u64, u64)> {
    let elapsed = bar.checked_sub(origin)?;
    Some((
        elapsed.checked_rem(length)? + 1,
        elapsed.checked_div(length)?,
    ))
}

#[derive(Clone, Copy, Default)]
struct Position {
    active: Option<usize>,
    origin: Option<u64>,
    pending: Option<(usize, u64)>,
    busy: bool,
}

fn main_position(mut followers: impl Iterator<Item = Position>) -> Position {
    // An unaffected follower carries main's state while a module rejoins.
    let mut result = followers.next().unwrap_or_default();
    for follower in followers {
        if !follower.busy {
            result.active = follower.active;
        }
        if result.pending != follower.pending {
            result.pending = None;
        }
        result.busy |= follower.busy;
    }
    result
}

impl Module {
    fn position(
        &self,
        mut lookup: impl FnMut(TrackId) -> Option<SessionRouteEntry>,
        bar: impl Fn(BeatTime) -> Option<u64>,
        at_frame: impl Fn(u64) -> Option<BeatTime>,
    ) -> Position {
        let mut result = Position::default();
        for (index, member) in self.members.iter().enumerate() {
            let Some(entry) = lookup(member.track) else {
                return Position {
                    busy: true,
                    ..Position::default()
                };
            };
            let active = member.clips.iter().position(|id| {
                entry.owner
                    == SessionRouteOwner::Session {
                        clip_id: id.value(),
                    }
            });
            let origin = entry
                .active_origin
                .map(|o| o.performance_anchor)
                .or_else(|| entry.audio_launch_frame.and_then(&at_frame))
                .and_then(&bar);
            let pending = entry.pending.and_then(|p| {
                let target = member.clips.iter().position(|id| {
                    p.target
                        == SessionRouteTarget::Session {
                            clip_id: id.value(),
                        }
                })?;
                Some((target, bar(BeatTime::from_raw(p.beat_raw))?))
            });
            result.busy |= entry.pending.is_some();
            if index == 0 {
                result.active = active;
                result.origin = origin;
                result.pending = pending;
            } else {
                if result.active != active {
                    result.active = None;
                }
                if result.origin != origin {
                    result.origin = None;
                }
                if result.pending != pending {
                    result.pending = None;
                }
            }
        }
        result
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Member {
    track: TrackId,
    clips: [ClipId; 2],
}

#[derive(Debug, PartialEq, Eq)]
struct Module {
    id: TrackId,
    name: String,
    members: Vec<Member>,
}

#[derive(Debug, PartialEq, Eq)]
struct Set {
    scenes: [SceneId; 2],
    names: [String; 2],
    modules: Vec<Module>,
}

impl Set {
    fn read(project: &hex_project::Project) -> Result<Self, String> {
        let [first, second, ..] = project.scenes() else {
            return Err("add two console scenes for break and vorwärts".into());
        };
        let named = |name: &str| {
            let mut rows = project.scenes().iter().filter(|s| scene_has_name(s, name));
            let row = rows.next();
            if rows.next().is_some() {
                return Err(format!("rename duplicate {name} scenes in console"));
            }
            Ok(row)
        };
        let rows = match (named(SCENE_NAMES[0])?, named(SCENE_NAMES[1])?) {
            (Some(a), Some(b)) => [a, b],
            (None, None) => [first, second],
            _ => return Err("use both scene names break and vorwärts or use neither".into()),
        };
        if let Some(row) = rows.iter().find(|row| row.timeline().is_some()) {
            return Err(format!(
                "{} has a timeline · choose an ordinary scene",
                row.name()
            ));
        }
        let scenes = rows.map(|s| s.id());
        let names = rows.map(|s| s.name().to_owned());
        let hierarchy = project
            .track_hierarchy()
            .map_err(|_| "invalid track groups")?;
        let cells: HashMap<_, _> = project
            .session_cells()
            .iter()
            .filter(|cell| scenes.contains(&cell.scene()))
            .map(|cell| ((cell.track(), cell.scene()), cell.content()))
            .collect();
        let mut modules = Vec::new();
        let mut count = 0;
        for root in hierarchy
            .rows()
            .iter()
            .filter(|row| row.parent_group().is_none())
        {
            let tracks = project
                .tracks()
                .get(root.subtree_range())
                .ok_or("invalid group range")?;
            if !tracks
                .iter()
                .any(|t| scenes.iter().any(|s| cells.contains_key(&(t.id(), *s))))
            {
                continue;
            }
            let mut members = Vec::new();
            for track in tracks.iter().filter(|t| !t.is_group()) {
                count += 1;
                if count > SessionTrackScope::CAPACITY {
                    return Err(format!(
                        "heartbeat supports up to {} performing tracks",
                        SessionTrackScope::CAPACITY
                    ));
                }
                let clip = |scene, name: &str| match cells.get(&(track.id(), scene)) {
                    Some(SessionCellContent::Audio(c)) if c.active() => Ok(c.id()),
                    Some(SessionCellContent::Midi(c)) if c.active() => Ok(c.id()),
                    _ => Err(format!(
                        "{} · add an active audio or midi clip in {}",
                        track.name(),
                        name
                    )),
                };
                let clips = [clip(scenes[0], &names[0])?, clip(scenes[1], &names[1])?];
                members.push(Member {
                    track: track.id(),
                    clips,
                });
            }
            let name = tracks.first().ok_or("empty group")?.name().to_owned();
            modules.push(Module {
                id: root.id(),
                name,
                members,
            });
        }
        if modules.is_empty() {
            return Err("fill both console rows · group tracks to play them together".into());
        }
        Ok(Self {
            scenes,
            names,
            modules,
        })
    }

    fn scope(
        &self,
        controls: &Heartbeat,
        solo: Option<TrackId>,
    ) -> Result<SessionTrackScope, &'static str> {
        let ids: Vec<_> = self
            .modules
            .iter()
            .filter(|m| solo.map_or_else(|| !controls.held.contains(&m.id), |id| id == m.id))
            .flat_map(|m| m.members.iter().map(|member| member.track))
            .collect();
        SessionTrackScope::new(&ids).map_err(|_| "select at least one valid follower")
    }
}

/// Transient performance controls only. Route ownership, quantization and
/// pending targets are always read from the accepted Session snapshot.
#[derive(Default)]
pub(in crate::editor) struct Heartbeat {
    pub(in crate::editor) open: bool,
    cached: Option<CachedSet>,
    held: HashSet<TrackId>,
    lengths: HashMap<TrackId, u64>,
    live: bool,
    sending: Option<Change>,
}

struct CachedSet {
    generation: u64,
    revision: u64,
    set: Result<Arc<Set>, String>,
}

#[derive(Clone, Copy)]
enum Change {
    Start,
    Switch,
    Rejoin(TrackId),
}

impl Heartbeat {
    pub(in crate::editor) fn locked(&self) -> bool {
        self.live || self.sending.is_some()
    }

    pub(in crate::editor) fn stop(&mut self) {
        self.live = false;
        self.sending = None;
        self.held.clear();
    }

    pub(in crate::editor) fn finish_request(&mut self, accepted: bool) {
        let Some(change) = self.sending.take() else {
            return;
        };
        if accepted {
            match change {
                Change::Start => self.live = true,
                Change::Rejoin(id) => {
                    self.held.remove(&id);
                }
                Change::Switch => {}
            }
        }
    }

    fn length(&self, id: TrackId) -> u64 {
        self.lengths.get(&id).copied().unwrap_or(4)
    }

    fn read(
        &mut self,
        project: &hex_project::Project,
        generation: u64,
        revision: u64,
    ) -> Result<Arc<Set>, String> {
        if let Some(cache) = &self.cached {
            if (cache.generation, cache.revision) == (generation, revision) {
                return cache.set.clone();
            }
            self.stop();
            self.lengths.clear();
        }
        let set = Set::read(project).map(Arc::new);
        self.cached = Some(CachedSet {
            generation,
            revision,
            set: set.clone(),
        });
        set
    }
}
