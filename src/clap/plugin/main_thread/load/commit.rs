// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;

/// The identity and the retained payload of a committed model.
///
/// Grouped in a single value so the publish call stays within the project's
/// argument-count budget.
struct ModelIdentity {
    /// SHA-256 of the model file.
    hash: String,
    /// Native sample rate required by the model.
    rate: u32,
    /// Size of the model file on disk.
    bytes: usize,
    /// Full WaveNet weights kept for the main-thread slimmable rebuild.
    full_wavenet: Option<Box<StaticModel>>,
    /// Parsed root data retained for the lifetime of the model (D3).
    model_data: Option<std::sync::Arc<neural_amp_modeler_rs::loader::nam_json::NamModelData>>,
    /// `true` for a True Dual-Mono pair (two independent mono models).
    is_dual_mono: bool,
    /// `true` when the model has a coupled topology (D1 fallback).
    is_coupled: bool,
}

struct EpochAdaptInput<'a> {
    path: &'a Path,
    model_rate: u32,
    audio_epoch: AudioEpoch,
    current_host_rate: u32,
    current_buffer_size: usize,
}

struct SriLatencyCheckInput<'a> {
    model_data: Option<&'a neural_amp_modeler_rs::loader::nam_json::NamModelData>,
    is_dual_mono: bool,
    is_coupled: bool,
    has_model: bool,
    current_host_rate: u32,
    model_rate: u32,
    new_stream_latency: u32,
}

impl<'a> NamClapMainThread<'a> {
    /// Effectful phase of a model load: installs a [`PreparedModel`] produced by
    /// [`Self::prepare_model`] into the plugin state.
    ///
    /// Publishes params/`ui_*`, stores the slimmable WaveNet clone, allocates the
    /// model generation and delivers the resources to the audio thread (SPSC
    /// swap, staged swap or `pending_model` deferral), then rescans params and
    /// marks the state dirty. Mirrors the historical ordering of `load_model`
    /// one-to-one, so an explicit same-latency swap keeps its exact semantics.
    pub(crate) fn commit_prepared_model(&self, prepared: PreparedModel) {
        let generation = self.shared.cold.allocate_model_generation();
        self.commit_prepared_model_with_generation(prepared, generation);
    }

    /// Publishes the UI/host commit for a retained model: identity metadata,
    /// name, load counter, param rescan, stale-error clear and host dirty bit.
    ///
    /// Called in **every** outcome that retains the model for the audio thread
    /// (SPSC-ok, staged-restart, pending/`Full`, deferred): the UI may advance
    /// because the model is retained, never ahead of it. All
    /// `RefCell` borrows are released before the host calls below.
    fn finish_commit_ui(&self, path: &Path, metadata: NamModelMetadata, model_info: ModelInfo) {
        let basename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();

        // Publish the process-global crash telemetry using
        // `try_write` so this main-thread path never blocks on a panic report.
        #[cfg(test)]
        let _active_telem_guard = crate::clap::test_util::lock_active_telemetry_shared();
        if let Ok(mut active_name) =
            neural_amp_modeler_rs::common::diagnostics::ACTIVE_MODEL_NAME.try_write()
        {
            active_name.clear();
            active_name.push_str(&basename);
        }
        if let Ok(mut active_info) =
            neural_amp_modeler_rs::common::diagnostics::ACTIVE_MODEL_INFO.try_write()
        {
            *active_info = Some(model_info.clone());
        }
        neural_amp_modeler_rs::common::diagnostics::ACTIVE_SAMPLE_RATE
            .store(metadata.sample_rate, Ordering::Relaxed);
        #[cfg(test)]
        drop(_active_telem_guard);

        *lock_cold(&self.shared.cold.ui_model_metadata, "ui_model_metadata") = Some(metadata);
        *lock_cold(&self.shared.cold.ui_model_info, "ui_model_info") = Some(model_info);

        self.shared
            .cold
            .model_load_counter
            .fetch_add(1, Ordering::Relaxed);

        *lock_cold(&self.shared.cold.ui_model_name, "ui_model_name") = basename;

        if let Some(params_ext) = self
            .host
            .get_extension::<clack_extensions::params::HostParams>()
        {
            params_ext.rescan(
                &self.host,
                clack_extensions::params::ParamRescanFlags::VALUES
                    | clack_extensions::params::ParamRescanFlags::TEXT,
            );
        }

        log::info!("Model loaded: {path:?}");

        // A successful adoption clears any stale load error: a later
        // success must never be shadowed by an earlier failure.
        self.shared
            .cold
            .rt_status
            .clear_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_MODEL_LOAD_FAILED);
        self.shared
            .cold
            .ui_load_error
            .store(false, Ordering::Relaxed);
        lock_cold(&self.shared.cold.ui_load_error_msg, "ui_load_error_msg").clear();

        if let Some(state_ext) = self
            .host
            .get_extension::<clack_extensions::state::HostState>()
        {
            state_ext.mark_dirty(&self.host);
        }
    }

    /// Rebuilds resampler, stream adapter, model buffer sizes, and prewarm cost
    /// off-RT when the active audio epoch diverged during an async prepare.
    fn adapt_model_for_epoch(
        &self,
        input: EpochAdaptInput<'_>,
        model_l: &mut Option<Box<StaticModel>>,
        model_r: &mut Option<Box<StaticModel>>,
    ) -> Option<(Box<NamResampler>, Box<StreamingResampleBuffer>, Option<f32>)> {
        let EpochAdaptInput {
            path,
            model_rate,
            audio_epoch,
            current_host_rate,
            current_buffer_size,
        } = input;
        log::info!(
            "NAM-Plug: audio configuration divergence detected during model commit \
             (epoch: {} Hz/{} frames -> host: {} Hz/{} frames); adapting off-RT",
            audio_epoch.sample_rate,
            audio_epoch.buffer_size,
            current_host_rate,
            current_buffer_size,
        );

        let adapted_resampler = match NamResampler::new(current_host_rate, model_rate) {
            Ok(r) => Box::new(r),
            Err(e) => {
                self.note_commit_failure(
                    path,
                    &format!("failed to build polyphase resampler for the active epoch: {e:?}"),
                );
                return None;
            }
        };

        let adapted_stream = match crate::clap::plugin::build_stream_adapter(
            current_host_rate,
            model_rate,
            current_buffer_size,
        ) {
            Ok(s) => s,
            Err(e) => {
                self.note_commit_failure(
                    path,
                    &format!("failed to build stream adapter for the active epoch: {e:?}"),
                );
                return None;
            }
        };

        let max_amp_frames =
            crate::clap::extensions::state_transaction::validate::compute_amp_model_max_buffer_size(
                current_buffer_size,
                current_host_rate,
                model_rate,
            );
        if let Some(model) = model_l.as_mut()
            && let Err(e) = model.set_max_buffer_size(max_amp_frames)
        {
            self.note_commit_failure(
                path,
                &format!("failed to resize left model to {max_amp_frames}: {e:?}"),
            );
            return None;
        }
        if let Some(model) = model_r.as_mut()
            && let Err(e) = model.set_max_buffer_size(max_amp_frames)
        {
            self.note_commit_failure(
                path,
                &format!("failed to resize right model to {max_amp_frames}: {e:?}"),
            );
            return None;
        }

        let prewarm_cost_ns = if crate::clap::processor::prewarm_policy::ADAPTIVE_COST_ENABLED {
            let measure_frames = crate::clap::processor::prewarm_policy::PREWARM_MEASURE_FRAMES
                .min(current_buffer_size);
            model_l
                .as_mut()
                .map(|model| model.measure_cost_ns_per_sample(measure_frames))
        } else {
            None
        };

        Some((adapted_resampler, adapted_stream, prewarm_cost_ns))
    }

    /// Computes the oversampling swap payload and checks whether the total
    /// effective amp latency matches the currently installed audio-thread latency.
    fn build_sri_swap_and_check_latency(
        &self,
        input: SriLatencyCheckInput<'_>,
    ) -> (crate::clap::plugin::shared::SriSwapPayload, bool) {
        let SriLatencyCheckInput {
            model_data,
            is_dual_mono,
            is_coupled,
            has_model,
            current_host_rate,
            model_rate,
            new_stream_latency,
        } = input;
        let pending_os = crate::clap::plugin::shared::PendingRestartOs::load(
            &self.shared.cold.pending_restart_os_factor,
            Ordering::Relaxed,
        );
        let requested_os = match pending_os {
            crate::clap::plugin::shared::PendingRestartOs::Pending(f) => f,
            crate::clap::plugin::shared::PendingRestartOs::None => {
                neural_amp_modeler_rs::dsp::oversample::OversampleFactor::from_f32(
                    self.shared
                        .ui_to_rt
                        .param_oversample
                        .load(Ordering::Relaxed) as f32,
                )
            }
        };
        let sri_swap = crate::clap::processor::activate::sri::build_sri_swap_payload(
            model_data,
            requested_os,
            neural_amp_modeler_rs::dsp::pipeline::MAX_RESAMP_BUF,
            is_dual_mono,
            is_coupled,
            has_model,
        );
        let new_os_latency = neural_amp_modeler_rs::dsp::oversample::convert_os_latency_to_host(
            sri_swap.native_latency_samples(),
            current_host_rate,
            model_rate,
        );
        let current_stream_latency = self
            .shared
            .cold
            .current_stream_latency
            .load(Ordering::Relaxed);
        let current_os_latency = self.shared.cold.current_os_latency.load(Ordering::Relaxed);
        let current_effective_amp_latency =
            current_stream_latency.saturating_add(current_os_latency);
        let new_effective_amp_latency = new_stream_latency.saturating_add(new_os_latency);
        (
            sri_swap,
            new_effective_amp_latency == current_effective_amp_latency,
        )
    }

    /// Delivers a prepared model to the audio thread either via continuous SPSC
    /// swap (retaining into `pending_model` on backpressure) or via staged restart.
    fn deliver_model_payload(&self, payload: LoadModelPayload, same_latency: bool) {
        if same_latency {
            // Same exact latency ⇒ continuous hot swap: deliver through
            // the SPSC and supersede any previously staged model (latest
            // user intent already landed).
            {
                let mut staged_swap = self.staged_swap.borrow_mut();
                if let Some(staged) = staged_swap.as_mut() {
                    staged.clear_model();
                    if staged.is_empty() {
                        *staged_swap = None;
                    }
                }
            }
            let model_rate = payload.model_rate;
            let push_result =
                self.cmd_producer
                    .borrow_mut()
                    .try_push_command(ClapParamPayload::LoadModel {
                        generation: payload.generation,
                        model_l: payload.model_l,
                        model_r: payload.model_r,
                        new_resampler: payload.new_resampler,
                        new_stream: payload.new_stream,
                        model_rate: payload.model_rate,
                        input_mult_adj: payload.input_mult_adj,
                        output_mult_adj: payload.output_mult_adj,
                        cal_meta: payload.cal_meta,
                        prewarm_cost_ns: payload.prewarm_cost_ns,
                        sri_swap: payload.sri_swap,
                    });
            if let Err(err) = push_result {
                let (_, payload) = *err;
                // Fail-closed — retain the model for retry instead of
                // dropping it. The model is retained, so the UI
                // commit advances together with it;
                // `flush_pending_model` retries on the next cycle.
                if let ClapParamPayload::LoadModel {
                    generation,
                    model_l,
                    model_r,
                    new_resampler,
                    new_stream,
                    model_rate: _,
                    input_mult_adj,
                    output_mult_adj,
                    cal_meta,
                    prewarm_cost_ns: _,
                    sri_swap,
                } = payload
                {
                    drop(sri_swap); // rebuilt by flush_pending_model()
                    drop(new_resampler); // rebuilt by flush_pending_model()
                    drop(new_stream); // rebuilt by flush_pending_model()
                    *lock_cold(&self.shared.cold.pending_model, "pending_model") =
                        Some(PendingModel {
                            generation,
                            model: model_l,
                            model_r,
                            model_rate,
                            input_mult_adj,
                            output_mult_adj,
                            cal_meta,
                        });
                }
                self.host.request_callback();
            }
        } else {
            // Different latency ⇒ Strict Restart Policy: the resources
            // are staged off-RT and land only on the next host restart
            // cycle (`activate()` consumes `staged_swap`). The DSP keeps
            // the old, still-reported latency until then — no sample ever
            // diverges from `PluginLatency::get()`.
            {
                let mut staged_swap = self.staged_swap.borrow_mut();
                let staged = staged_swap.get_or_insert_with(StagedSwap::default);
                staged.model = Some(payload);
            }
            self.host.request_restart();
        }
    }

    /// Generation-explicit variant of [`Self::commit_prepared_model`].
    ///
    /// The asynchronous loader allocates the generation on the main thread
    /// *before* dispatching the job, so the same generation can be echoed by the
    /// worker and used to discard results superseded by a newer request.
    pub(crate) fn commit_prepared_model_with_generation(
        &self,
        prepared: PreparedModel,
        generation: u64,
    ) {
        let PreparedModel {
            path,
            mut model_l,
            mut model_r,
            model_rate,
            cal_meta,
            model_hash,
            metadata,
            model_info,
            model_bytes,
            full_wavenet,
            mut new_resampler,
            mut new_stream,
            mut prewarm_cost_ns,
            model_data,
            is_dual_mono,
            is_coupled,
            audio_epoch,
        } = prepared;
        let (input_mult_adj, output_mult_adj) =
            crate::clap::extensions::calibration::compute_calibration_multipliers(
                cal_meta,
                self.shared.calibration_config(),
            );

        // Identity (path/hash/search-path), DSP epoch and display metadata are
        // published only after the resources have been committed (or
        // retained) successfully. A failed revalidation leaves the previous
        // identity and DSP untouched and surfaces a visible error.
        let current_host_rate = self.shared.cold.sample_rate.load(Ordering::Relaxed);
        let current_buffer_size = self.shared.cold.buffer_size.load(Ordering::Relaxed) as usize;

        if current_buffer_size == 0 {
            // Plugin not yet activated — defer installation to activate() via pending_model.
            *lock_cold(&self.shared.cold.pending_model, "pending_model") = Some(PendingModel {
                generation,
                model: model_l,
                model_r,
                model_rate,
                input_mult_adj,
                output_mult_adj,
                cal_meta,
            });
            self.publish_model_identity(
                &path,
                ModelIdentity {
                    hash: model_hash,
                    rate: model_rate,
                    bytes: model_bytes,
                    full_wavenet,
                    model_data,
                    is_dual_mono,
                    is_coupled,
                },
            );
            self.finish_commit_ui(&path, metadata, model_info);
            return;
        }

        let divergent = audio_epoch.sample_rate != current_host_rate
            || audio_epoch.buffer_size != current_buffer_size
            || new_stream.as_ref().is_none_or(|s| {
                s.host_rate() != current_host_rate || s.max_block() != current_buffer_size
            })
            || new_resampler.is_none();

        if divergent {
            let Some((adapted_resampler, adapted_stream, adapted_prewarm)) = self
                .adapt_model_for_epoch(
                    EpochAdaptInput {
                        path: &path,
                        model_rate,
                        audio_epoch,
                        current_host_rate,
                        current_buffer_size,
                    },
                    &mut model_l,
                    &mut model_r,
                )
            else {
                return;
            };
            new_resampler = Some(adapted_resampler);
            new_stream = Some(adapted_stream);
            prewarm_cost_ns = adapted_prewarm;
        }

        let (Some(new_resampler), Some(new_stream)) = (new_resampler, new_stream) else {
            self.note_commit_failure(
                &path,
                "model resources were not rebuilt for the active audio epoch",
            );
            return;
        };

        // Explicit user load supersedes any pending staged restore.
        *self.staged_restore.borrow_mut() = None;
        // Attach the canonical RT status instance off-RT so the audio-thread
        // install only performs a pointer-identity no-op.
        crate::clap::plugin::shared::preinject_rt_status(
            &self.shared.cold.rt_status,
            &mut model_l,
            &mut model_r,
        );

        let (sri_swap, same_latency) =
            self.build_sri_swap_and_check_latency(SriLatencyCheckInput {
                model_data: model_data.as_deref(),
                is_dual_mono,
                is_coupled,
                has_model: model_l.is_some(),
                current_host_rate,
                model_rate,
                new_stream_latency: new_stream.latency_samples(),
            });
        self.deliver_model_payload(
            LoadModelPayload {
                generation,
                model_l,
                model_r,
                new_resampler,
                new_stream,
                model_rate,
                input_mult_adj,
                output_mult_adj,
                cal_meta,
                prewarm_cost_ns,
                sri_swap: Some(sri_swap),
            },
            same_latency,
        );
        self.publish_model_identity(
            &path,
            ModelIdentity {
                hash: model_hash,
                rate: model_rate,
                bytes: model_bytes,
                full_wavenet,
                model_data,
                is_dual_mono,
                is_coupled,
            },
        );
        self.finish_commit_ui(&path, metadata, model_info);
    }

    /// Publishes the adopted model identity only after a valid commit.
    ///
    /// The retained parsed model data is stored here (replacing any previous
    /// value) so exactly one model payload is kept alive at a time — the
    /// previous one is released as soon as the swap succeeds.
    fn publish_model_identity(&self, path: &Path, identity: ModelIdentity) {
        let ModelIdentity {
            hash: model_hash,
            rate: model_rate,
            bytes: model_bytes,
            full_wavenet,
            model_data,
            is_dual_mono,
            is_coupled,
        } = identity;
        {
            let mut params = self.params.borrow_mut();
            params.model_path = Some(path.to_path_buf());
            params.model_basename = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_string());
            if let Some(parent) = path.parent() {
                let parent_buf = parent.to_path_buf();
                if !params.model_search_paths.contains(&parent_buf) {
                    params.model_search_paths.push(parent_buf);
                }
            }
            params.model_hash = Some(model_hash);
        }

        self.shared
            .cold
            .ui_model_memory_bytes
            .store(model_bytes, Ordering::Relaxed);
        self.shared
            .cold
            .model_sample_rate
            .store(model_rate, Ordering::Relaxed);
        // The polyphase bank is a mono-only construct: the right-channel bank
        // is only built for a True Dual-Mono pair (D1).
        self.shared
            .cold
            .model_is_dual_mono
            .store(is_dual_mono, Ordering::Relaxed);
        // A coupled model cannot use the polyphase bank: it falls back to
        // `Off` (D1). The flag is published so `activate()` can resolve the
        // applied factor before building the oversampling engines.
        self.shared
            .cold
            .model_is_coupled
            .store(is_coupled, Ordering::Relaxed);
        *lock_cold(&self.shared.cold.full_wavenet_model, "full_wavenet_model") = full_wavenet;
        // Replace (never duplicate) the retained parsed data: the previous
        // model payload is released here, so only one is alive at a time.
        *lock_cold(&self.shared.cold.model_data, "model_data") = model_data;
    }

    /// Surfaces a commit failure without publishing any identity: the previous
    /// model identity and DSP stay live.
    fn note_commit_failure(&self, path: &Path, msg: &str) {
        self.shared
            .cold
            .rt_status
            .set_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_MODEL_LOAD_FAILED);
        self.shared
            .cold
            .ui_load_error
            .store(true, Ordering::Relaxed);
        *lock_cold(&self.shared.cold.ui_load_error_msg, "ui_load_error_msg") =
            format!("Failed to commit model {:?}: {msg}", path);
        log::error!("NAM-Plug: failed to commit model {path:?}: {msg}");
    }
}
