//! Headless, bounded mixed-route playback over one prepared revision.
//!
//! Each track has one Arrangement, Session or Silence owner. Arrangement position and the
//! monotonic performance clock are distinct frame domains; route transitions use canonical
//! prepared musical timing. An exhausted Session one-shot keeps its route until an explicit
//! change. Compatible handoffs inherit actual runtime history; cut voices retain their original
//! sampler, suffix/mix and bounded tail owner. Tail banks are preallocated, and ownership moves
//! only after complete preflight; retired runtime/context destruction belongs on control. The
//! private loaded-sampler constructor retains its narrower transport/source class and must not be
//! treated as ordinary mixed-instrument publication.
use crate::prepared_tempo::{
    AnchoredSessionTempoView, PreparedPeriodicSessionTempo, SessionBaseTimingView,
    SessionClockAnchor, SessionTimingView,
};
use crate::{
    Frame, PreparedRevision,
    midi_compile::MAX_SIMULTANEOUS_VOICES_PER_TRACK,
    midi_template::{
        MidiOccurrenceSuppression, MidiReleaseVoice, MidiSpanBuffer, SessionMidiOrigin,
    },
    mutable_instrument::{
        MutableInstrumentTail, MutableInstrumentTrackRuntime, MutableOnsetBuffer,
    },
};
use hex_project::{BeatTime, ClipId, MAX_TRACKS, NoteId, SceneId, TrackId};
use std::{fmt, num::NonZeroU64, sync::Arc};

mod audition;
mod candidate_inspection;
mod construction;
mod error;
mod handoff_api;
pub use error::SessionPlaybackError;
mod browser_audition;
mod candidate_storage;
mod clip_fade;
mod device_move;
mod device_reorder;
mod foreign_arrangement;
mod hosted_instrument_move;
mod hosted_track_effect_move;
mod instrument_move;
mod instrument_removal;
mod main_pass_delay;
mod midi_capture;
mod multi_output;
mod mutable_checkpoint;
mod processor_midi;
mod render_work;
pub mod route_transitions;
#[cfg(test)]
mod scene_follow_tests;
mod track_fader;
mod track_route;
mod transport_loop_admission;
pub use mutable_checkpoint::{
    MAX_MUTABLE_RUNTIME_CHECKPOINT_STORE_BYTES, MAX_MUTABLE_RUNTIME_CHECKPOINTS,
    MutableRuntimeCheckpointError, MutableRuntimeCheckpointStore,
};

pub use crate::launch_quantization::LaunchQuantization;

/// One small, atomic performance cue. Stable IDs survive mixer reordering.
/// Keep the action inline and Copy so the callback never owns a selection allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionTrackScope {
    ids: [TrackId; Self::CAPACITY],
    count: usize,
}

impl SessionTrackScope {
    pub const CAPACITY: usize = 8;

    pub fn new(tracks: &[TrackId]) -> Result<Self, SessionPlaybackError> {
        let Some(&first) = tracks.first() else {
            return Err(SessionPlaybackError::InvalidCommand);
        };
        if tracks.len() > Self::CAPACITY {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        let mut ids = [first; Self::CAPACITY];
        let (selected, padding) = ids.split_at_mut(tracks.len());
        selected.copy_from_slice(tracks);
        selected.sort_unstable();
        if selected.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        padding.fill(selected[0]);
        Ok(Self {
            ids,
            count: tracks.len(),
        })
    }

    pub fn tracks(&self) -> &[TrackId] {
        &self.ids[..self.count]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionPlaybackCommand {
    Play,
    Pause,
    Stop,
    /// Absolute first-pass cursor. At/after the loop end, retain the canonical
    /// linear tempo/source law instead of normalizing backwards into the loop.
    Seek(u64),
    /// Launch with the default initial-gate admission (NoteChase::On).
    LaunchClip {
        clip: ClipId,
        quantization: LaunchQuantization,
    },
    /// Capture an initial-gate choice for this launch, including queued cuts.
    /// Genuine boundary onsets and later source repeats remain eligible.
    LaunchClipWithNoteChase {
        clip: ClipId,
        quantization: LaunchQuantization,
        note_chase: crate::NoteChase,
    },
    /// Immediately cue an already active Session MIDI source without seeking
    /// either transport clock or changing the saved source/play-start markers.
    CueMidiClip {
        track: TrackId,
        clip: ClipId,
        source_beat: BeatTime,
        expected_route_generation: u64,
    },
    /// Launch every cell with the default initial-gate admission.
    LaunchScene {
        scene: SceneId,
        quantization: LaunchQuantization,
    },
    /// One captured choice applies to the scene's MIDI route incarnations;
    /// audio cells retain their existing transport and fade behavior.
    LaunchSceneWithNoteChase {
        scene: SceneId,
        quantization: LaunchQuantization,
        note_chase: crate::NoteChase,
    },
    /// Require every member cell, ignore nonmembers and never arm a scene follow.
    /// Once admitted, only transport discontinuities can interrupt the cue.
    LaunchSceneTracks {
        scene: SceneId,
        scope: SessionTrackScope,
        quantization: LaunchQuantization,
        note_chase: crate::NoteChase,
    },
    StopTrack {
        track: TrackId,
        quantization: LaunchQuantization,
    },
    StopAllClips {
        quantization: LaunchQuantization,
    },
    BackToArrangement {
        quantization: LaunchQuantization,
    },
    CancelPending {
        track: Option<TrackId>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionPlaybackOwner {
    Arrangement,
    Session { clip: ClipId },
    Silence,
}

/// The target selected by a pending Session transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionRouteTarget {
    Arrangement,
    Session { clip: ClipId },
    Silence,
}

/// The Session Arrangement loop law and its current iteration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArrangementLoopState {
    pub pass: u64,
    /// Active half-open Arrangement frame interval, when looping applies.
    pub active_region: Option<(u64, u64)>,
}

/// One stable-track route as displayed at a Session route snapshot cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionRouteStatus {
    pub track: TrackId,
    pub owner: SessionPlaybackOwner,
    /// Present only for a Session MIDI owner; both coordinates remain global/cued as typed.
    pub active_origin: Option<SessionMidiOrigin>,
    /// Present only for a Session audio owner: the performance frame at which
    /// its source elapsed time is zero (a launch or legacy seed, not a cursor).
    pub audio_launch_frame: Option<u64>,
    pub pending: Option<SessionPendingRouteStatus>,
}

/// Quantized target waiting to take ownership of a track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionPendingRouteStatus {
    pub target: SessionRouteTarget,
    pub performance_frame: u64,
    pub beat: BeatTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RouteTarget {
    Arrangement,
    Session(ClipId),
    Silence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RouteOwner {
    Arrangement,
    Session {
        clip: ClipId,
        origin: SessionMidiOrigin,
        note_chase: crate::NoteChase,
    },
    SessionAudio {
        clip: ClipId,
        launch_frame: u64,
    },
    Silence,
}

impl RouteOwner {
    /// Initial-window admission belongs to this route incarnation, never to
    /// mutable preferences or the source origin. Other owners have no such cut.
    fn note_chase(self) -> crate::NoteChase {
        match self {
            Self::Session { note_chase, .. } => note_chase,
            _ => crate::NoteChase::On,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CurrentRouteReservation {
    incarnation: u64,
    survivors: usize,
    note_offs: usize,
    incoming_voices: usize,
    incoming_onsets: usize,
}
#[derive(Clone, Copy, Debug)]
struct CurrentPendingCut {
    current_sampler_cut: bool,
    owner: RouteOwner,
    incarnation: u64,
    frame: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingRoute {
    committed: bool,
    note_chase: crate::NoteChase,
    frame: u64,
    beat: BeatTime,
    target: RouteTarget,
    scene: Option<hex_project::SceneId>,
    current_reservation: Option<CurrentRouteReservation>,
}

/// Bounded inline next-scene follow trigger scheduled on the performance clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PendingSceneFollow {
    pub(super) source_scene: SceneId,
    pub(super) next_scene: SceneId,
    pub(super) trigger_frame: u64,
    pub(super) trigger_beat: BeatTime,
    pub(super) note_chase: crate::NoteChase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TrackRoute {
    id: TrackId,
    owner: RouteOwner,
    pending: Option<PendingRoute>,
    current_incarnation: u64,
    current_first_frame: bool,
    /// Authored occurrence already replaced by a browser audition in this pass.
    retired_browser_start: Option<u64>,
    midi_paste: Option<crate::track::MidiPaste>,
    /// Outgoing Session audio clip still fading; see `audio_release`.
    audio_release: Option<audio_release::AudioRouteRelease>,
    clip_fade: Option<clip_fade::FadeRamp>,
    /// Last pre-FX Arrangement source sample rendered on this track; seeds
    /// the seam crossfade across a quantized section/locator jump.
    last_source_frame: SourceFrameBits,
    /// Outgoing sample held for an active quantized-jump seam crossfade.
    jump_crossfade_outgoing: Option<SourceFrameBits>,
}

#[derive(Clone, Copy)]
struct TransitionMoment {
    midi_fanout: [u64; MAX_TRACKS.div_ceil(64)],
    target_frame: u64,
    target_beat: BeatTime,
    immediate: bool,
    source_frame: u64,
    performance_frame: u64,
}

/// Actual source/output custody recorded at analytic release birth. TrackId on
/// ReleaseEntry remains the contributor/note identity. A current source may
/// reroute its summed releases through a new receiver; detached releases retain
/// the captured receiver suffix group and never infer origin from track binding.
#[derive(Clone, Copy, Debug)]
struct ReleaseSourceOrigin {
    source: hex_project::SourceId,
    receiver: TrackId,
    follows_current_configuration: bool,
}
impl ReleaseSourceOrigin {
    fn capture(revision: &PreparedRevision, contributor: usize) -> Option<Self> {
        let routing = revision.source_routing();
        Some(Self {
            source: routing.source(contributor)?,
            receiver: revision
                .arrangement()
                .tracks()
                .get(routing.receiver_index(contributor)?)?
                .canonical_track_id()?,
            follows_current_configuration: true,
        })
    }
}

/// The timeline which created a retained MIDI voice. This remains fixed even
/// when its track is later routed to the other view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReleaseTimeline {
    Arrangement,
    Session,
}

#[derive(Clone, Copy, Debug)]
struct ReleaseEntry {
    source_origin: Option<ReleaseSourceOrigin>,
    timeline: ReleaseTimeline,
    // Only paused monitoring advances this offset. Keeping it on Play avoids
    // rebasing an old onset into an unrepresentable negative musical frame.
    monitor_offset: u64,
    location: ReleaseLocation,
    track_id: TrackId,
    order: u64,
    mix: crate::PreparedTrackMix,
    continuation: Option<SessionContinuation>,
    inline_tuning_owned: bool,
    clip_gain: f64,
    voice: MidiReleaseVoice,
}

impl ReleaseEntry {
    fn end_frame(&self) -> u64 {
        self.voice.end_frame().saturating_sub(self.monitor_offset)
    }
    fn sample_frame(&self, musical: u64) -> Result<u64, SessionPlaybackError> {
        musical
            .checked_add(self.monitor_offset)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ContinuationKey {
    clip: ClipId,
    note: NoteId,
    iteration: u64,
}

#[derive(Clone, Copy, Debug)]
struct SessionContinuation {
    key: ContinuationKey,
    onset_beat: BeatTime,
    gate_end_beat: BeatTime,
    pitch: u8,
    channel: u8,
    velocity: u8,
}

/// Shared conservative owning-location count for fresh closed constructors.
/// Playback contributes five outer locations and Session three singleton roots.
pub(crate) fn candidate_group_reservation(
    tracks: usize,
    returns: usize,
) -> Result<usize, crate::AudioStorageError> {
    tracks
        .checked_mul(2)
        .and_then(|n| n.checked_add(returns))
        .and_then(|n| n.checked_add(SESSION_TAIL_GROUP_CAPACITY.checked_mul(2)?))
        .and_then(|n| n.checked_add(return_effect_tails::RETURN_EFFECT_TAIL_CAPACITY))
        .and_then(|n| n.checked_add(crate::shared_analytic::MAX_RETAINED_SHARED_CONTEXTS))
        .and_then(|n| n.checked_add(8))
        .ok_or(crate::AudioStorageError::Overflow)
}

const SESSION_RELEASE_CAPACITY: usize = MAX_TRACKS * MAX_SIMULTANEOUS_VOICES_PER_TRACK;
const SESSION_TAIL_GROUP_CAPACITY: usize = hex_lattice::MAX_STATEFUL_PROCESSORS;
const MAX_RETAINED_SUFFIX_ENTRIES: usize = 4_096;

/// Control-owned source conversion ceiling, separate from general WAV export.
pub const MAX_FINITE_BOUNCE_FRAMES: u64 = hex_project::MAX_ARRANGEMENT_BOUNCE_FRAMES;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RenderConstruction {
    Interactive,
    /// The resident keeps every instrument runtime and lends its source
    /// slots for a paused render. This constructor owns downstream DSP only.
    BorrowedPauseSources,
    LinearExport,
    LinearForeignExport,
    FiniteBounce,
    FiniteForeignBounce,
}
/// Finite serial-effect drain admission horizon. Ten minutes admits useful
/// chains of long-decay rooms without weakening processor-count or byte bounds.
/// It is a reclamation deadline, not additional per-block work or a transport
/// delay; quiescence permits earlier release and Stop clears retained histories.
pub(crate) const MAX_FINITE_EFFECT_TAIL_SECONDS: u64 = 600;

/// Bounded result for targets canceled because their stable track or clip was
/// removed by the candidate revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionHandoffReport {
    cancelled_pending: [Option<TrackId>; MAX_TRACKS],
    cancelled_pending_len: usize,
    running_audio_restart: bool,
    pub(crate) restarted_midi_chase: bool,
}

impl SessionHandoffReport {
    pub fn cancelled_pending_tracks(&self) -> &[Option<TrackId>] {
        &self.cancelled_pending[..self.cancelled_pending_len]
    }

    /// Whether this plan resets or relocates audio while the predecessor plays.
    /// A preview observes one predecessor and does not authorize a later commit.
    pub fn running_audio_restart(&self) -> bool {
        self.running_audio_restart
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static CURRENT_SAMPLER_RUNTIME_TEST_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES) };
}

mod substructs;
use substructs::{
    AnalyticContinuationState, AuxRoutingState, CaptureGainState, DetachedTailBank,
    DeviceTransitionState, HandoffPolicyState, LiveInputState, NativeInputState, RouteState,
    TelemetryState, TransactionScratch, TransportClocks,
};

/// Independent, headless mixed Arrangement/Session render kernel.
///
/// Routes and release storage are allocated at construction. Rendering uses
/// copied route state and commits clocks/routes/releases only after the entire
/// requested block succeeds. The existing native `Playback` remains unchanged.
#[derive(Clone, Copy)]
pub(super) struct PendingSharedChase {
    signature: crate::mutable_instrument::MutableOccurrenceSignature,
    frame: u64,
}
#[derive(Clone, Copy)]
pub(super) struct PendingSharedLive {
    input: crate::mutable_instrument::LiveInputId,
    token: u64,
    frame: u64,
}

/// How a track's audible output relates to its key signal stored in
/// `self.scratch.resident_sources[index]` during one compensated block render.
#[derive(Clone, Copy, Debug)]
pub(in crate::session_playback) enum TrackAudibleMode {
    /// `resident_sources[index]` is both the key signal and the audible output.
    SameAsKey,
    /// `resident_sources[index]` holds the un-solo-muted sidechain key signal;
    /// audible outputs are silent (`[0.0; 2]`).
    Silent,
    /// `resident_sources[index]` holds the un-faded sidechain key signal;
    /// audible outputs are scaled by `ramp` starting at `offset`.
    Fade {
        offset: usize,
        ramp: track_fader::MuteScaleRamp,
    },
}

impl TrackAudibleMode {
    #[inline]
    pub(in crate::session_playback) fn write_audible(self, key: &[Frame], dst: &mut [Frame]) {
        match self {
            Self::SameAsKey => dst.copy_from_slice(key),
            Self::Silent => dst.fill([0.0; 2]),
            Self::Fade { offset, ramp } => ramp.apply_block(key, dst, offset),
        }
    }
}

pub(in crate::session_playback) struct RouteBlockScratch {
    pub(in crate::session_playback) audio: [Frame; 256],
    pub(in crate::session_playback) generator: [Frame; 256],
    pub(in crate::session_playback) key: [Frame; 256],
    pub(in crate::session_playback) send: [Frame; 256],
    pub(in crate::session_playback) track_audible_mode: [TrackAudibleMode; MAX_TRACKS],
}

impl RouteBlockScratch {
    #[inline]
    pub(in crate::session_playback) fn zeroed() -> Self {
        Self {
            audio: [[0.0; 2]; 256],
            generator: [[0.0; 2]; 256],
            key: [[0.0; 2]; 256],
            send: [[0.0; 2]; 256],
            track_audible_mode: [TrackAudibleMode::SameAsKey; MAX_TRACKS],
        }
    }
}

/// Preallocated per-block render scratch owned by [`SessionPlayback`] and
/// moved out during `render_playing`, eliminating ~37 KiB of per-block stack
/// zeroing with zero callback allocations.
pub(in crate::session_playback) struct RenderScratch {
    pub(in crate::session_playback) stamps: [Option<crate::compensation::TransportStamp>; 256],
    pub(in crate::session_playback) aligned_main: [Frame; 256],
    pub(in crate::session_playback) arr_beats: [BeatTime; 256],
    pub(in crate::session_playback) perf_beats: [BeatTime; 256],
    pub(in crate::session_playback) route: RouteBlockScratch,
    pub(in crate::session_playback) grouped_tail: Vec<[Frame; 256]>,
}

impl RenderScratch {
    pub(in crate::session_playback) fn zeroed(grouped_tail: Vec<[Frame; 256]>) -> Self {
        Self {
            stamps: [None; 256],
            aligned_main: [[0.0; 2]; 256],
            arr_beats: [BeatTime::ZERO; 256],
            perf_beats: [BeatTime::ZERO; 256],
            route: RouteBlockScratch::zeroed(),
            grouped_tail,
        }
    }
}

pub struct SessionPlayback {
    pub(crate) live_input: LiveInputState,
    capture_gain: CaptureGainState,
    native_input: NativeInputState,
    compensation: Option<crate::signal_graph::SignalRuntime>,
    telemetry: TelemetryState,
    revision: Arc<PreparedRevision>,
    aux_routers: AuxRoutingState,
    pub(crate) midi_admission: Option<crate::session_inventory::PreparedSessionMidiAdmission>,
    clocks: TransportClocks,
    route_state: RouteState,
    scratch: TransactionScratch,
    tails: DetachedTailBank,
    source_effects: crate::source_effect_stage::SourceEffectStages,
    device_chains: Vec<hex_lattice::NativeRuntimeChain>,
    return_chains: Vec<hex_lattice::NativeRuntimeChain>,
    main_chain: hex_lattice::NativeRuntimeChain,
    /// Preallocated per-block render scratch moved out during `render_playing`
    /// and restored on every return path (zero per-block stack zeroing or
    /// callback allocations).
    render_scratch: Option<Box<RenderScratch>>,
    /// Control-allocated DAW-wide cross-device and mixer modulation runtime,
    /// moved out alongside `render_scratch` during `render_playing` so chunks
    /// can borrow it immutably without aliasing `&mut self`.
    daw_modulation: Option<Box<crate::daw_modulation::DawModulationRuntime>>,
    return_effect_tails: ReturnEffectTailBank,
    mutable_instruments: Vec<Option<MutableInstrumentTrackRuntime>>,
    foreign_arrangement: foreign_arrangement::ForeignArrangement,
    analytic_state: AnalyticContinuationState,
    // Keep the fixed large span payload out of by-value constructor temporaries.
    // Its stable Box is allocated on control and retired with this runtime.
    spans: Box<MidiSpanBuffer>,
    pub(crate) handoff_policy: HandoffPolicyState,
    device_transitions: DeviceTransitionState,
}

impl fmt::Debug for SessionPlayback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionPlayback")
            .field("track_count", &self.route_state.routes.len())
            .field("release_count", &self.route_state.releases.len())
            .field("release_capacity", &self.route_state.release_capacity)
            .field("performance_frame", &self.clocks.performance_frame)
            .field("arrangement_frame", &self.clocks.arrangement_frame)
            .field("playing", &self.clocks.playing)
            .field(
                "linear_arrangement_export",
                &self.handoff_policy.linear_arrangement_export,
            )
            .field("route_state_generation", &self.route_state.generation)
            .field(
                "candidate_admission_open",
                &self.handoff_policy.candidate_admission_open,
            )
            .finish()
    }
}

fn effective_midi_route(
    revision: &PreparedRevision,
    routes: &[TrackRoute],
    index: usize,
) -> Result<TrackRoute, SessionPlaybackError> {
    let mut route = *routes
        .get(index)
        .ok_or(SessionPlaybackError::UnknownTrack)?;
    let track = revision
        .arrangement()
        .tracks()
        .get(index)
        .ok_or(SessionPlaybackError::UnknownTrack)?;
    if let Some(source) = track.midi_source_index {
        let source = routes
            .get(source)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        route.midi_paste = source.midi_paste;
        route.owner = source.owner;
        route.pending = source.pending;
    }
    Ok(route)
}

mod queries;

pub(super) fn timing_view_for(
    session: &crate::PreparedSessionInventory,
    periodic_tempo: Option<PreparedPeriodicSessionTempo>,
    anchor: Option<SessionClockAnchor>,
) -> SessionTimingView<'_> {
    let base = base_timing_for(session, periodic_tempo);
    anchor.map_or_else(
        || SessionTimingView::from_base(base),
        |anchor| SessionTimingView::Anchored(AnchoredSessionTempoView::new(base, anchor)),
    )
}

pub(super) fn base_timing_for(
    session: &crate::PreparedSessionInventory,
    periodic_tempo: Option<PreparedPeriodicSessionTempo>,
) -> SessionBaseTimingView<'_> {
    let canonical = session.timing();
    periodic_tempo.map_or(SessionBaseTimingView::Canonical(canonical), |periodic| {
        SessionBaseTimingView::Periodic(periodic.view(canonical))
    })
}

mod audio_release;
mod capture;
mod meter_capture;
mod release_location;
use release_location::ReleaseLocation;
mod analytic_import;
mod clip_gain;
mod commands;
mod current_sampler_routes;
mod device_removal;
pub use device_removal::NativeRemovalProgress;
mod handoff;
pub(crate) use handoff::ClaimedTempoPair;
pub use handoff::PreparedTempoAnchor;
mod harmonic_import;
mod paused_track_monitor;
use paused_track_monitor::StoppedInputHistory;
pub use paused_track_monitor::{
    PausedKeyboardMonitor, PausedMonitorAdmissionError, PausedMonitorForeignBinding,
    PausedMonitorStorageHold, PausedSourceMonitor, PausedTrackMonitor,
};
mod preroll;
mod render;
pub(crate) use render::LiveAudioInputs;
pub use render::LiveTrackAudio;
mod stream_actions;
mod stream_demand;
pub use capture::{
    MAX_OUTPUT_CAPTURE_FRAMES, MAX_OUTPUT_CAPTURES, OutputCapture, OutputCaptureError,
    OutputCaptureId, OutputCapturePlan, ProjectOutputTap, ProjectSignal, ProjectSignalObserver,
};
pub use stream_actions::PreparedStreamAction;
pub(crate) use stream_demand::HandoffPreviewSpec;
mod return_effect_tails;
pub use preroll::{
    ArrangementPrerollError, MAX_ARRANGEMENT_PREROLL_FRAMES, MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
    OrdinaryPrerollRequest, PreparedPrerollPages,
};
use return_effect_tails::{ReturnEffectTailBank, ReturnEffectTailPlan};
#[cfg(test)]
mod harmonic_accounting;
#[cfg(test)]
pub(crate) fn test_note_chase_window(oracle: bool) -> hex_project::Project {
    tests::session_note_chase::fixture(oracle)
}

#[cfg(test)]
mod tests;

fn append_release(
    releases: &mut Vec<ReleaseEntry>,
    capacity: usize,
    next_order: &mut u64,
    mut entry: ReleaseEntry,
) -> Result<(), SessionPlaybackError> {
    if releases.len() >= capacity {
        return Err(SessionPlaybackError::ReleaseBankFull);
    }
    let order = *next_order;
    *next_order = next_order
        .checked_add(1)
        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
    entry.order = order;
    releases.push(entry);
    Ok(())
}

mod gain_recording;
pub use gain_recording::{
    LiveOverrideRelease, MAX_CONCURRENT_MIXER_OVERRIDES, MixerRecordingControl,
};
mod native_parameter_input;
mod quantized_jump;
use quantized_jump::{ArrangementJumpCrossfade, SourceFrameBits};
#[cfg(test)]
mod return_feed_tests;

#[cfg(test)]
mod compensation_tests;
#[cfg(test)]
mod foreign_tests;
#[cfg(test)]
mod live_track_audio_tests;

#[cfg(test)]
mod routing_tests;

#[cfg(test)]
mod live_expression_tests;

#[cfg(test)]
mod midi_processor_tests;

#[cfg(test)]
mod instrument_rack_tests;

#[cfg(test)]
mod multisample_tests;

#[cfg(test)]
mod wavetable_tests;

#[cfg(test)]
mod drum_rack_tests;
