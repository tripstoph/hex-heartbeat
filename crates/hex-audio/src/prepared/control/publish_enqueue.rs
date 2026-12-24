//! Legacy/ordinary graph publication enqueueing and cancellable fresh-runtime receipts.

use super::super::*;
use super::{PublicationControl, PublishError, PublishErrorKind};

impl PublicationControl {
    pub fn publish(&mut self, playback: Playback) -> Result<u64, PublishError> {
        self.publish_with_policy(playback, PublicationPolicy::InheritRuntime)
    }

    pub fn publish_with_policy(
        &mut self,
        playback: Playback,
        policy: PublicationPolicy,
    ) -> Result<u64, PublishError> {
        self.publish_with_pcm_obligation(playback, policy, 0, false, false)
    }

    /// Publish a prepared graph tagged with the control-side project context
    /// that produced it. Legacy `publish`/`publish_with_policy` retain unknown context,
    /// even though their scalar generation remains zero for existing telemetry.
    pub fn publish_with_policy_and_context_generation(
        &mut self,
        playback: Playback,
        policy: PublicationPolicy,
        control_context_generation: u64,
    ) -> Result<u64, PublishError> {
        self.publish_with_pcm_obligation(playback, policy, control_context_generation, true, false)
    }

    pub(in crate::prepared) fn publish_with_pcm_obligation(
        &mut self,
        playback: Playback,
        policy: PublicationPolicy,
        control_context_generation: u64,
        explicit_control_context: bool,
        forwarded_pcm: bool,
    ) -> Result<u64, PublishError> {
        let Some(mut resources) = self.device_resources.take() else {
            if playback.contains_device_resource_leases()
                || playback.has_foreign_continuation_states()
            {
                return Err(PublishError {
                    kind: PublishErrorKind::Other,
                    reason: "device resource publication was not reserved for this output",
                    playback: Box::new(playback),
                });
            }
            return self.publish_unaccounted_pcm_obligation(
                playback,
                policy,
                control_context_generation,
                explicit_control_context,
                forwarded_pcm,
                None,
            );
        };
        if forwarded_pcm {
            self.device_resources = Some(resources);
            return Err(PublishError {
                kind: PublishErrorKind::Other,
                reason: "graph publication belongs to the audio worker for this output",
                playback: Box::new(playback),
            });
        }
        let legacy_pcm = playback
            .resident_pcm_capacity_frames()
            .and_then(|frames| self.legacy_pcm_frames.checked_add(frames));
        let result = if legacy_pcm.is_some() {
            resources.publish_on_control(playback, |playback| {
                self.publish_unaccounted_pcm_obligation(playback, policy, control_context_generation, explicit_control_context, forwarded_pcm, None)
            }).map_err(|error| match error {
                hex_engine::native_device_resources::DeviceResourcePublishError::Resources { playback, .. } => PublishError { kind: PublishErrorKind::Other,
                    reason: "device resource publication storage reservation exceeded", playback: Box::new(playback),
                },
                hex_engine::native_device_resources::DeviceResourcePublishError::Publication(error) => error,
            })
        } else {
            Err(PublishError {
                kind: PublishErrorKind::Other,
                reason: "resident pcm obligation unavailable or overflowing",
                playback: Box::new(playback),
            })
        };
        self.device_resources = Some(resources);
        result
    }

    pub(in crate::prepared) fn publish_unaccounted_pcm_obligation(
        &mut self,
        playback: Playback,
        policy: PublicationPolicy,
        control_context_generation: u64,
        explicit_control_context: bool,
        forwarded_pcm: bool,
        source_context: Option<hex_engine::AudioSourceContext>,
    ) -> Result<u64, PublishError> {
        self.publish_unaccounted_with_native_continuation(
            playback,
            UnaccountedPublishOptions {
                admitted: AdmittedPublishOptions {
                    policy,
                    control_context_generation,
                    source_context,
                    admission: None,
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    native_continuation: None,
                },
                explicit_control_context,
                forwarded_pcm,
            },
        )
    }

    pub(in crate::prepared) fn publish_unaccounted_with_native_continuation(
        &mut self,
        mut playback: Playback,
        options: UnaccountedPublishOptions<'_>,
    ) -> Result<u64, PublishError> {
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        if playback
            .foreign_nodes_on_control()
            .any(|node| !node.bypassed)
        {
            return Err(PublishError {
                kind: PublishErrorKind::NativeSourceUnavailable,
                reason: "live foreign processor endpoints are unavailable on this platform",
                playback: Box::new(playback),
            });
        }
        let UnaccountedPublishOptions {
            admitted:
                AdmittedPublishOptions {
                    policy,
                    control_context_generation,
                    source_context,
                    admission,
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    native_continuation,
                },
            explicit_control_context,
            forwarded_pcm,
        } = options;
        let (insert, tempo_cut) = match admission {
            Some(FencedAdmission::DeviceInsert(insert)) => (Some(insert), None),
            Some(FencedAdmission::TempoCut(cut)) => (None, Some(cut)),
            None => (None, None),
        };
        if let PublicationPolicy::InheritAtTempoCut(fence) = policy
            && tempo_cut.as_ref().is_none_or(|cut| {
                cut.fence != fence
                    || cut.output_identity != self.candidate_root.root_id()
                    || cut.control_generation != control_context_generation
                    || playback.contains_streamed_sources()
                        && !self.candidate_root.ordinary_streams_configured()
            })
        {
            return Err(PublishError {
                kind: PublishErrorKind::Other,
                reason: "tempo cut requires its original output and ordinary source",
                playback: Box::new(playback),
            });
        }
        let approved = insert.as_ref().and_then(|insert| insert.approved);
        let preparation_deadline = insert.as_ref().map(|insert| insert.preparation_deadline);
        let preparation_expired =
            || preparation_deadline.is_some_and(|deadline| Instant::now() >= deadline);
        let timed_out = "resident graph edit preparation timed out";
        if preparation_expired() {
            return Err(PublishError {
                kind: PublishErrorKind::Other,
                reason: timed_out,
                playback: Box::new(playback),
            });
        }
        if approved
            .as_ref()
            .is_some_and(|consent| !self.device_insert_consent_is_current(consent))
        {
            return Err(PublishError {
                kind: PublishErrorKind::Other,
                reason: "device insert confirmation is no longer current",
                playback: Box::new(playback),
            });
        }
        let native_epoch = match policy {
            PublicationPolicy::InstallUnderNativeEpoch(token)
            | PublicationPolicy::InheritUnderStoppedNative { fence: token, .. } => Some(token),
            _ => None,
        };
        let native_inheritance = match policy {
            PublicationPolicy::InheritUnderStoppedNative { source, fence } => Some((source, fence)),
            _ => None,
        };
        let reason = if native_inheritance.is_some_and(|(source, fence)| {
            !self
                .status
                .stopped_native_source_fence_matches(source, fence)
                || self.status.applied_audio_source().is_some()
                || source_context.is_none_or(|context| {
                    context.project_generation != source.context.project_generation
                })
        }) {
            Some("native inheritance requires its exact stopped active source")
        } else if native_inheritance.is_none()
            && native_epoch.is_some_and(|token| {
                !native_epoch_accepts_successor(
                    self.status.sampler_edit.native_epoch_context(token),
                    source_context,
                ) || self.status.native_effect_source().is_some()
            })
        {
            Some("native successor requires its matching stopped returned source")
        } else if self.status.sampler_edit.native_epoch_active() && native_epoch.is_none() {
            Some("native epoch excludes unrelated graph publication")
        } else if self.status.sampler_edit.active()
            && !matches!(policy, PublicationPolicy::InstallUnderStoppedArrangement(token) | PublicationPolicy::InheritUnderArrangement(token) | PublicationPolicy::InstallUnderNativeEpoch(token) | PublicationPolicy::InheritUnderStoppedNative { fence: token, .. }
                if self.stopped_edit_fence_state(token) == StoppedEditFenceState::Ready)
        {
            Some("stopped edit excludes unrelated graph publication")
        } else if matches!(policy, PublicationPolicy::InstallUnderStoppedArrangement(token) | PublicationPolicy::InheritUnderArrangement(token) | PublicationPolicy::InstallUnderNativeEpoch(token) | PublicationPolicy::InheritUnderStoppedNative { fence: token, .. }
            if self.stopped_edit_fence_state(token) != StoppedEditFenceState::Ready)
        {
            Some("arrangement stopped fence is no longer ready")
        } else if matches!(policy, PublicationPolicy::HandoffFromVerified { .. })
            && (!self.status.constructor_mode.load(Acquire)
                || self.status.ordinary_owner_active.load(Acquire)
                || !self.candidate_root.ordinary_streams_configured())
        {
            Some("ordinary handoff requires an active combined verified output")
        } else if !matches!(policy, PublicationPolicy::HandoffFromVerified { .. })
            && ((self.status.constructor_mode.load(Acquire)
                && !self.status.ordinary_owner_active.load(Acquire))
                || (self.candidate_root.domains_configured()
                    && !self.candidate_root.ordinary_streams_configured()))
        {
            Some("constructor publication does not adopt legacy playback")
        } else if self.status.publication_pending.recording_active() {
            Some("finish recording before replacing playback")
        } else if self.status.closing.load(Acquire) {
            Some("playback is shutting down")
        } else if playback.sample_rate() != self.rate {
            Some("playback rate differs from device")
        } else if playback.contains_streamed_sources()
            && (!self.candidate_root.ordinary_streams_configured() || source_context.is_none())
        {
            Some("streamed playback requires a native media page endpoint")
        } else if self.revision == u64::MAX {
            Some("playback revision exhausted")
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(PublishError {
                kind: PublishErrorKind::Other,
                reason,
                playback: Box::new(playback),
            });
        }
        if let PublicationPolicy::DeviceInsert { predecessor, fence } = policy
            && (predecessor.output_identity != self.candidate_root.root_id()
                || predecessor.audio_revision != fence.expected_active_revision
                || self.status.recording_source() != Some(predecessor)
                || source_context.is_none_or(|context| {
                    context.project_generation != predecessor.context.project_generation
                        || context.editor_revision <= predecessor.context.editor_revision
                })
                || playback.session_capability_status() != SessionCapabilityStatus::Available)
        {
            return Err(PublishError {
                kind: PublishErrorKind::Other,
                reason: "device insert requires the exact installed project source",
                playback: Box::new(playback),
            });
        }
        let Some(pcm_frames) = playback.resident_pcm_capacity_frames() else {
            return Err(PublishError {
                kind: PublishErrorKind::Other,
                reason: "resident pcm capacity overflow",
                playback: Box::new(playback),
            });
        };
        let Some(next_pcm) =
            self.legacy_pcm_frames
                .checked_add(if forwarded_pcm { 0 } else { pcm_frames })
        else {
            return Err(PublishError {
                kind: PublishErrorKind::Other,
                reason: "resident pcm obligation overflow",
                playback: Box::new(playback),
            });
        };
        let reserved = if native_epoch.is_some() {
            self.status
                .publication_pending
                .reserve_native_epoch_publication()
        } else {
            self.status.publication_pending.reserve_publication()
        };
        if !reserved {
            return Err(PublishError {
                kind: PublishErrorKind::Other,
                reason: "playback publication already pending",
                playback: Box::new(playback),
            });
        }
        let revision = self.revision + 1;
        playback.set_device_metering(true);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let native_references = match self
            .candidate_root
            .retain_ordinary_native_sources(&playback)
        {
            Ok(Some(_)) if source_context.is_none() => {
                self.status.publication_pending.store(false, Release);
                return Err(PublishError {
                    kind: PublishErrorKind::Other,
                    reason: "native graph publication requires a canonical source context",
                    playback: Box::new(playback),
                });
            }
            Ok(references) => references,
            Err(failure) => {
                self.status.publication_pending.store(false, Release);
                return Err(PublishError {
                    kind: if failure.is_unavailable() {
                        PublishErrorKind::NativeSourceUnavailable
                    } else if failure.is_graph_preparation_busy() {
                        PublishErrorKind::GraphPreparationBusy
                    } else {
                        PublishErrorKind::Other
                    },
                    reason: failure.message(),
                    playback: Box::new(playback),
                });
            }
        };
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if native_continuation.is_some() && native_references.is_none() {
            self.status.publication_pending.store(false, Release);
            return Err(PublishError {
                kind: PublishErrorKind::NativeSourceUnavailable,
                reason: "native continuation requires its original graph source",
                playback: Box::new(playback),
            });
        }
        let streams = if self.candidate_root.ordinary_streams_configured() {
            let Some(context) = source_context else {
                self.status.publication_pending.store(false, Release);
                return Err(PublishError {
                    kind: PublishErrorKind::Other,
                    reason: "ordinary stream context unavailable",
                    playback: Box::new(playback),
                });
            };
            match self
                .candidate_root
                .prepare_ordinary_streams(&playback, revision, context)
            {
                Ok(streams) => {
                    self.candidate_root.set_stream_domains_idle(false);
                    Some(streams)
                }
                Err(reason) => {
                    self.status.publication_pending.store(false, Release);
                    return Err(PublishError {
                        kind: PublishErrorKind::Other,
                        reason,
                        playback: Box::new(playback),
                    });
                }
            }
        } else {
            None
        };
        let cancellation = policy.fresh_fence().map(|fence| {
            let basis = match policy {
                PublicationPolicy::DeviceInsert { predecessor, fence } => {
                    publication_receipt::ReceiptBasis::DeviceInsert(DeviceInsertBasis::new(
                        predecessor,
                        fence,
                        &self.status,
                        approved,
                        preparation_deadline,
                    ))
                }
                _ => tempo_cut.map_or(
                    publication_receipt::ReceiptBasis::None,
                    publication_receipt::ReceiptBasis::TempoCut,
                ),
            };
            CancellablePublicationReceipt::new(
                self.candidate_root.root_id(),
                source_context,
                revision,
                basis,
                fence.route_state_generation,
            )
        });
        let mut publication = Box::new(Publication {
            pcm_frames,
            forwarded_pcm,
            revision,
            control_context_generation,
            explicit_control_context,
            source_context,
            policy,
            fresh_runtime_cancellation: cancellation.clone().map(PublicationReceiptOwner),
            scheduled_cut_frame: None,
            streams,
            playback: Box::new(playback),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            native_continuation,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            native_references,
        });
        if preparation_expired() {
            publication.release_streams_on_control(&self.candidate_root);
            self.status.publication_pending.store(false, Release);
            return Err(PublishError {
                kind: PublishErrorKind::Other,
                reason: timed_out,
                playback: publication.playback,
            });
        }
        if let (Some(insert), Some(receipt)) = (insert, cancellation.as_ref()) {
            (insert.bind)(receipt);
        }
        if let Err(mut publication) = enqueue_ordinary(&mut self.publications, publication) {
            publication.release_streams_on_control(&self.candidate_root);
            self.status.publication_pending.store(false, Release);
            return Err(PublishError {
                kind: PublishErrorKind::Other,
                reason: "playback publication queue full",
                playback: publication.playback,
            });
        }
        self.legacy_pcm_frames = next_pcm;
        self.revision = revision;
        self.status.submitted_revision.store(revision, Release);
        self.latest_fresh_runtime_cancellation = cancellation;
        self.update_resident_cancellation();
        Ok(revision)
    }

    /// Get the latest cancellable submission's exact receipt. Retain it
    /// before another publication can replace this control-side lookup.
    pub fn fresh_runtime_receipt(&self, revision: u64) -> Option<CancellablePublicationReceipt> {
        self.latest_fresh_runtime_cancellation
            .as_ref()
            .filter(|receipt| receipt.revision() == revision)
            .cloned()
    }

    /// Cancel a conditional fresh-runtime publication until the callback's
    /// final Pending-to-Applying CAS. Once Applying wins, wait for the
    /// exact callback terminal before publishing a successor.
    pub fn cancel_fresh_runtime_publication(
        &self,
        revision: u64,
    ) -> FreshRuntimeCancellationResult {
        self.latest_fresh_runtime_cancellation
            .as_ref()
            .filter(|receipt| receipt.revision() == revision)
            .map_or(
                FreshRuntimeCancellationResult::UnknownRevision,
                CancellablePublicationReceipt::cancel,
            )
    }
}
