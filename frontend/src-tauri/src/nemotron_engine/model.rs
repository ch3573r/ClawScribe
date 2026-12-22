// nemotron_engine/model.rs
//
// Streaming RNN-T inference for the soniqo Nemotron 3.5 ASR ONNX export
// (int8 / fp16). Interface reverse-engineered from the model graphs + soniqo's
// open-source speech-core decoder:
//
//   encoder.onnx
//     in:  audio_signal[1,128,32] (feature-major mel), audio_length:i32[1],
//          language_mask[1,128] (one-hot at the language's prompt slot),
//          pre_cache[1,128,9], cache_last_channel[24,1,56,1024],
//          cache_last_time[24,1,1024,8], cache_last_channel_len:i32[1]
//     out: encoded_output[1,T,1024], encoded_length, new_pre_cache,
//          new_cache_last_channel, new_cache_last_time, new_cache_last_channel_len
//   decoder.onnx  token:i64[1,1] + h[2,1,640] + c[2,1,640]
//                 -> decoder_output[1,1,640] + h_out + c_out
//   joint.onnx    encoder_output[1,1,1024] + decoder_output[1,1,640]
//                 -> logits[1,1,13088]   (blank id 13087 = vocab_size)
//
// Per VAD segment: zero the caches, prime the predictor with the blank token,
// then stream 320 ms (5120-sample / 32-mel-frame) windows, threading the
// pre_cache + conformer caches across windows, and run a greedy RNN-T over each
// window's encoder frames. `language_mask` as one-hot is the one unverified
// assumption (the prompt-conditioning mask is undocumented) — validate de/en
// on-device.

use ndarray::{Array, Array1, Array2, ArrayD, IxDyn};
use ort::execution_providers::CPUExecutionProvider;
#[cfg(feature = "directml")]
use ort::execution_providers::DirectMLExecutionProvider;
use ort::inputs;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::TensorRef;

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use super::features::MelExtractor;
use crate::audio::phrase_bias::{self, PhraseBias, Transducer};

// Fixed model geometry (identical across the int8/fp16 exports — config.json).
const MEL_BINS: usize = 128;
const HOP: usize = 160;
const CHUNK_MEL_FRAMES: usize = 32; // 320 ms
const WIN_SAMPLES: usize = CHUNK_MEL_FRAMES * HOP; // 5120
const PRE_CACHE_SIZE: usize = 9;
const ENCODER_LAYERS: usize = 24;
const ATTN_LEFT_CONTEXT: usize = 56;
const ENCODER_HIDDEN: usize = 1024;
const CONV_CACHE_SIZE: usize = 8;
const DECODER_LAYERS: usize = 2;
const DECODER_HIDDEN: usize = 640;
const NUM_PROMPTS: usize = 128;
const BLANK_ID: i32 = 13087; // == vocab_size; the extra logit
const N_LOGITS: usize = 13088;
const MAX_SYMBOLS: usize = 10;
/// soniqo's log-mel guard: ln(x + 2^-24).
const LOG_FLOOR: f32 = 1.0 / (1u32 << 24) as f32;

#[derive(thiserror::Error, Debug)]
pub enum NemotronError {
    #[error("ORT error: {0}")]
    Ort(#[from] ort::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("ndarray shape error: {0}")]
    Shape(#[from] ndarray::ShapeError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Model output not found: {0}")]
    OutputNotFound(String),
    #[error("This Nemotron model needs a DirectML-capable GPU (its int8 ops have no CPU implementation). Use a DirectML build/GPU, or pick the fp16 Nemotron or another engine.")]
    CpuUnsupported,
    #[error("Invalid Nemotron model: {0}")]
    InvalidModel(String),
}

pub struct NemotronModel {
    encoder: Session,
    decoder: Session,
    joint: Session,
    mel: MelExtractor,
    vocab: Vec<String>,
    lang_slots: HashMap<String, i64>,
    pub(crate) backend: (SessionBackend, SessionBackend),
    /// The listed words and their form in this model's tokens.
    vocabulary: (Vec<String>, Option<std::sync::Arc<PhraseBias>>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionBackend {
    Cpu,
    DirectMl,
    CpuFallback,
}

impl NemotronModel {
    pub fn new<P: AsRef<Path>>(model_dir: P, cpu_capable: bool) -> Result<Self, NemotronError> {
        let dir = model_dir.as_ref();
        // The encoder is the heavy part. fp16 (cpu_capable) tries DirectML with a
        // CPU-vs-DML self-test and CPU fallback; int8 is DirectML(GPU)-only. The
        // decoder/joint default to CPU for both variants (int8's are MatMul-based,
        // not ConvInteger, so the CPU EP handles them). fp16 can opt into a
        // DirectML decoder/joint probe by default on fp16 DirectML builds. The
        // self-test keeps CPU as the correctness fallback, and
        // NEMOTRON_DECODE_EP=cpu remains the opt-out for benchmarking.
        let (encoder, encoder_backend) = Self::load_encoder(dir, cpu_capable)?;
        // Variant-aware decoder/joint CPU threading. The joint is a large
        // 640x13088 matmul called hundreds of times per segment: int8 weights run
        // fast single-threaded, but fp16 weights upconvert to fp32 and need a
        // small CPU thread pool. On the 7900X3D, ORT auto oversubscribes this
        // path; 4 threads is the measured knee. Override either variant with
        // NEMOTRON_DECODE_THREADS=auto|1|2|4|8.
        let default_decode_threads = if cpu_capable { Some(4) } else { Some(1) };
        let decode_threads: Option<usize> =
            match std::env::var("NEMOTRON_DECODE_THREADS").ok().as_deref() {
                Some("auto") => None,
                Some(n) => n
                    .parse::<usize>()
                    .ok()
                    .filter(|&t| t >= 1)
                    .or(default_decode_threads),
                None => default_decode_threads,
            };
        let decode_mode = match decode_threads {
            None => "auto threads".to_string(),
            Some(1) => "1 thread".to_string(),
            Some(n) => format!("{n} threads"),
        };
        let (decoder, joint, decode_backend) =
            Self::load_decode_sessions(dir, cpu_capable, decode_threads, &decode_mode)?;
        let vocab = Self::load_vocab(dir)?;
        // Prompt slots are required. Loading without them used to silently map
        // every language to English and produce plausible but incorrect text.
        let lang_slots = Self::load_lang_slots(dir)?;
        if lang_slots.is_empty() {
            return Err(NemotronError::InvalidModel(
                "languages.json has no usable promptDictionary entries".to_string(),
            ));
        }
        log::info!(
            "Loaded Nemotron: {} vocab tokens, {} language slots, blank_id={}",
            vocab.len(),
            lang_slots.len(),
            BLANK_ID
        );
        Ok(Self {
            encoder,
            decoder,
            joint,
            mel: MelExtractor::new(),
            vocab,
            lang_slots,
            backend: (encoder_backend, decode_backend),
            vocabulary: (Vec::new(), None),
        })
    }

    /// Prefer these words while decoding. Repeating the same list is free.
    pub fn set_vocabulary(&mut self, words: &[String]) {
        if self.vocabulary.0 != words {
            let bias = PhraseBias::new(words, &self.vocab, BLANK_ID).map(std::sync::Arc::new);
            self.vocabulary = (words.to_vec(), bias);
        }
    }

    /// CPU session (decoder/joint, and the encoder's fallback). fp16 runs
    /// correctly here; int8's ConvInteger has no CPU kernel → clear error.
    fn init_session<P: AsRef<Path>>(
        model_dir: P,
        filename: &str,
    ) -> Result<Session, NemotronError> {
        let path = model_dir.as_ref().join(filename);
        Self::build_cpu_session(&path).map_err(|e| {
            let msg = e.to_string();
            if msg.contains("ConvInteger") {
                NemotronError::CpuUnsupported
            } else {
                e
            }
        })
    }

    /// Load the encoder. fp16 builds a CPU baseline and uses DirectML only when a
    /// graph-opt level is both correct and measurably faster, falling back to
    /// CPU. int8 prefers DirectML (its `ConvInteger` encoder hits a graph-opt
    /// fusion bug at full optimization, so levels are probed high→low), but is no
    /// longer assumed GPU-only: when DirectML is unavailable or every level
    /// fails, it falls back to a CPU probe, reporting `CpuUnsupported` only when
    /// neither path can run the encoder.
    fn load_encoder(
        dir: &Path,
        cpu_capable: bool,
    ) -> Result<(Session, SessionBackend), NemotronError> {
        let path = dir.join("encoder.onnx");

        // Benchmark lever: NEMOTRON_FORCE_CPU=1 skips DirectML so the same audio
        // can be timed CPU-only vs GPU for an honest RTF comparison. It now
        // applies to int8 too (which has a CPU probe path); if int8 can't run on
        // the CPU EP the load fails — the intended "is CPU viable?" signal here.
        if std::env::var("NEMOTRON_FORCE_CPU").is_ok_and(|v| !v.is_empty() && v != "0") {
            log::info!("Nemotron encoder: NEMOTRON_FORCE_CPU set — forcing CPU execution");
            if cpu_capable {
                return Ok((
                    Self::init_session(dir, "encoder.onnx")?,
                    SessionBackend::Cpu,
                ));
            }
            return Ok((
                Self::try_cpu_encoder(&path).ok_or(NemotronError::CpuUnsupported)?,
                SessionBackend::Cpu,
            ));
        }

        #[cfg(feature = "directml")]
        {
            use GraphOptimizationLevel as G;
            // int8: prefer DirectML — its ConvInteger encoder hits a graph-opt
            // fusion bug at full optimization, so probe levels high→low and accept
            // the first whose ramp-probe output isn't collapsed (a correct encoder
            // peaks ~8; the bug collapses it to ~0.3). No longer GPU-only: if every
            // level fails, fall back to a CPU probe before giving up.
            if !cpu_capable {
                for opt in [G::Level3, G::Level2, G::Level1, G::Disable] {
                    let lvl = format!("{opt:?}");
                    match Self::build_dml_session(&path, opt) {
                        Ok(mut session) => match Self::encoder_probe_output(&mut session) {
                            Ok(probe) => {
                                let pmax = probe.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
                                if pmax > 2.0 {
                                    log::info!(
                                        "Nemotron encoder: DirectML (GPU) @ graph_opt={lvl}, probe |max|={pmax:.3} (int8)"
                                    );
                                    return Ok((session, SessionBackend::DirectMl));
                                }
                                log::warn!(
                                    "Nemotron encoder: DirectML @ graph_opt={lvl} probe collapsed (|max|={pmax:.3}); trying a lower level"
                                );
                            }
                            Err(e) => log::warn!(
                                "Nemotron encoder: DirectML probe @ graph_opt={lvl} failed ({e})"
                            ),
                        },
                        Err(e) => log::warn!(
                            "Nemotron encoder: DirectML init @ graph_opt={lvl} failed ({e})"
                        ),
                    }
                }
                log::warn!("Nemotron int8 encoder: no DirectML graph_opt level produced valid output; trying CPU");
                if let Some(session) = Self::try_cpu_encoder(&path) {
                    return Ok((session, SessionBackend::CpuFallback));
                }
                log::error!(
                    "Nemotron int8 encoder: neither DirectML nor the CPU EP could run this encoder"
                );
                return Err(NemotronError::CpuUnsupported);
            }

            // fp16: build a CPU baseline, then accept the first DirectML level
            // whose output matches it; fall back to CPU if none do.
            let mut cpu_session = Self::init_session(dir, "encoder.onnx")?;
            for opt in [G::Level3, G::Level2, G::Level1, G::Disable] {
                let lvl = format!("{opt:?}");
                match Self::build_dml_session(&path, opt) {
                    Ok(mut session) => {
                        if Self::encoder_self_test(&mut session, &mut cpu_session) {
                            // The self-test only proves the DML output is correct,
                            // not that the heavy work runs on the GPU: ORT silently
                            // places unsupported nodes on the CPU EP, so a "passing"
                            // DML session can still be mostly CPU. A correct session
                            // is not enough — require a measured speedup over the CPU
                            // baseline before trusting DirectML, otherwise the DML
                            // session only adds overhead over the CPU one we already
                            // have. Below threshold (or an inconclusive probe), keep
                            // probing lower graph-opt levels and fall back to CPU.
                            match Self::encoder_speed_ratio(&mut session, &mut cpu_session) {
                                Some(ratio) if ratio >= 1.15 => {
                                    log::info!(
                                        "Nemotron encoder: DirectML GPU-accelerated @ graph_opt={lvl} (self-test passed, ~{ratio:.2}x CPU)"
                                    );
                                    return Ok((session, SessionBackend::DirectMl));
                                }
                                Some(ratio) => log::warn!(
                                    "Nemotron encoder: DirectML @ graph_opt={lvl} self-test passed but only ~{ratio:.2}x CPU — ORT likely placed the heavy ops on the CPU EP; not using DirectML at this level"
                                ),
                                None => log::warn!(
                                    "Nemotron encoder: DirectML @ graph_opt={lvl} self-test passed but the speed probe was inconclusive; can't confirm GPU acceleration, not using DirectML at this level"
                                ),
                            }
                        } else {
                            log::warn!(
                                "Nemotron encoder: DirectML @ graph_opt={lvl} mismatched CPU; trying a lower level"
                            );
                        }
                    }
                    Err(e) => {
                        log::warn!("Nemotron encoder: DirectML init @ graph_opt={lvl} failed ({e})")
                    }
                }
            }
            log::warn!("Nemotron encoder: no DirectML graph_opt level was both correct and measurably GPU-accelerated; using CPU");
            return Ok((cpu_session, SessionBackend::CpuFallback));
        }
        // Built without DirectML: fp16 runs on CPU; int8 falls back to a CPU probe
        // (some ORT builds can run its ConvInteger encoder on the CPU EP).
        #[cfg(not(feature = "directml"))]
        {
            if !cpu_capable {
                log::info!("Nemotron int8 encoder: DirectML not in this build — probing CPU");
                if let Some(session) = Self::try_cpu_encoder(&path) {
                    return Ok((session, SessionBackend::Cpu));
                }
                log::error!("Nemotron int8 encoder: CPU EP cannot run this encoder and DirectML isn't in this build");
                return Err(NemotronError::CpuUnsupported);
            }
            let session = Self::init_session(dir, "encoder.onnx")?;
            log::info!("Nemotron encoder: CPU");
            Ok((session, SessionBackend::Cpu))
        }
    }

    /// Feed a deterministic mel-shaped probe through CPU and DML and require the
    /// DML output to closely match CPU. An absolute activation threshold is too
    /// brittle: some synthetic probes produce small-but-valid CPU activations.
    #[cfg(feature = "directml")]
    fn encoder_self_test(candidate: &mut Session, baseline: &mut Session) -> bool {
        let base = match Self::encoder_probe_output(baseline) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("Nemotron encoder CPU self-test run failed: {e}");
                return false;
            }
        };
        let cand = match Self::encoder_probe_output(candidate) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("Nemotron encoder DirectML self-test run failed: {e}");
                return false;
            }
        };
        if base.len() != cand.len() || base.is_empty() {
            log::warn!(
                "Nemotron encoder self-test shape mismatch: CPU={} DML={}",
                base.len(),
                cand.len()
            );
            return false;
        }

        let mut max_abs_err = 0.0f32;
        let mut base_max = 0.0f32;
        let mut cand_max = 0.0f32;
        let mut dot = 0.0f64;
        let mut base_norm = 0.0f64;
        let mut cand_norm = 0.0f64;
        for (&a, &b) in base.iter().zip(cand.iter()) {
            max_abs_err = max_abs_err.max((a - b).abs());
            base_max = base_max.max(a.abs());
            cand_max = cand_max.max(b.abs());
            let af = a as f64;
            let bf = b as f64;
            dot += af * bf;
            base_norm += af * af;
            cand_norm += bf * bf;
        }
        let cosine = if base_norm > 0.0 && cand_norm > 0.0 {
            dot / (base_norm.sqrt() * cand_norm.sqrt())
        } else {
            0.0
        };
        log::info!(
            "Nemotron encoder self-test: CPU|max|={base_max:.3} DML|max|={cand_max:.3} max_abs_err={max_abs_err:.4} cosine={cosine:.5}"
        );
        max_abs_err <= 0.1 && cosine >= 0.995 && cand_max > 0.5
    }

    /// Wall-time ratio cpu/dml of repeated encoder probe runs. >1 means the DML
    /// session is genuinely faster than CPU (real GPU offload); ~1 (or <1) means
    /// ORT placed most ops on the CPU EP and the "GPU" session isn't accelerating.
    /// Returns None if either side errors. A few iterations is enough to clear
    /// one-shot init noise without slowing model load meaningfully.
    #[cfg(feature = "directml")]
    fn encoder_speed_ratio(dml: &mut Session, cpu: &mut Session) -> Option<f32> {
        use std::time::Instant;
        const ITERS: u32 = 3;
        // One warm-up each so first-run graph/kernel init isn't timed.
        Self::encoder_probe_output(dml).ok()?;
        Self::encoder_probe_output(cpu).ok()?;

        let cpu_start = Instant::now();
        for _ in 0..ITERS {
            Self::encoder_probe_output(cpu).ok()?;
        }
        let cpu_time = cpu_start.elapsed().as_secs_f32();

        let dml_start = Instant::now();
        for _ in 0..ITERS {
            Self::encoder_probe_output(dml).ok()?;
        }
        let dml_time = dml_start.elapsed().as_secs_f32();

        if dml_time > 0.0 {
            Some(cpu_time / dml_time)
        } else {
            None
        }
    }

    // Not DirectML-gated: also used by the CPU int8 encoder probe, which runs in
    // both DirectML and CPU-only builds.
    fn encoder_probe_output(enc: &mut Session) -> Result<Vec<f32>, NemotronError> {
        let mut audio = Array::zeros((1, MEL_BINS, CHUNK_MEL_FRAMES));
        for b in 0..MEL_BINS {
            for t in 0..CHUNK_MEL_FRAMES {
                audio[[0, b, t]] = (b as f32 / (MEL_BINS - 1) as f32) * -14.0
                    + (t as f32 / (CHUNK_MEL_FRAMES - 1) as f32) * 2.0;
            }
        }
        let audio = audio.into_dyn();
        let length = Array1::<i32>::from_vec(vec![CHUNK_MEL_FRAMES as i32]);
        let chl = Array1::<i32>::from_vec(vec![0]);
        let mut mask = Array2::<f32>::zeros((1, NUM_PROMPTS));
        mask[[0, 0]] = 1.0;
        let mask = mask.into_dyn();
        let pre = ArrayD::<f32>::zeros(IxDyn(&[1, MEL_BINS, PRE_CACHE_SIZE]));
        let clc = ArrayD::<f32>::zeros(IxDyn(&[
            ENCODER_LAYERS,
            1,
            ATTN_LEFT_CONTEXT,
            ENCODER_HIDDEN,
        ]));
        let clt =
            ArrayD::<f32>::zeros(IxDyn(&[ENCODER_LAYERS, 1, ENCODER_HIDDEN, CONV_CACHE_SIZE]));
        let out = enc.run(inputs![
            "audio_signal" => TensorRef::from_array_view(audio.view())?,
            "audio_length" => TensorRef::from_array_view(length.view())?,
            "language_mask" => TensorRef::from_array_view(mask.view())?,
            "pre_cache" => TensorRef::from_array_view(pre.view())?,
            "cache_last_channel" => TensorRef::from_array_view(clc.view())?,
            "cache_last_time" => TensorRef::from_array_view(clt.view())?,
            "cache_last_channel_len" => TensorRef::from_array_view(chl.view())?,
        ])?;
        let e = out
            .get("encoded_output")
            .ok_or_else(|| NemotronError::OutputNotFound("encoded_output".into()))?
            .try_extract_array::<f32>()?;
        Ok(e.iter().copied().collect())
    }

    /// CPU session: full graph optimization + parallel execution. Used for the
    /// fp16 encoder, whose single per-window call is heavy enough to benefit.
    fn build_cpu_session(path: &Path) -> Result<Session, NemotronError> {
        let builder = Session::builder()?
            .with_optimization_level(GraphOptimizationLevel::Level3)?
            .with_execution_providers([CPUExecutionProvider::default().build()])?
            .with_parallel_execution(true)?;
        Ok(builder.commit_from_file(path)?)
    }

    /// CPU session for the decoder/joint graphs with a caller-chosen thread count.
    /// `None` leaves ORT's defaults (auto ≈ cores), which the large fp16 joint
    /// matmul needs (fp16 weights upconvert to fp32 on CPU, so a single thread
    /// serializes it); `Some(n)` pins intra/inter threads (int8 uses 1 — its
    /// weights run fast single-threaded via Zen VNNI/AVX). Sequential execution
    /// either way — the graphs are linear, so inter-op parallelism only adds
    /// overhead.
    fn build_decode_session(path: &Path, threads: Option<usize>) -> Result<Session, NemotronError> {
        let mut builder = Session::builder()?
            .with_optimization_level(GraphOptimizationLevel::Level3)?
            .with_execution_providers([CPUExecutionProvider::default().build()])?
            .with_parallel_execution(false)?;
        if let Some(t) = threads {
            builder = builder.with_intra_threads(t)?.with_inter_threads(t)?;
        }
        Ok(builder.commit_from_file(path)?)
    }

    fn load_decode_sessions(
        dir: &Path,
        cpu_capable: bool,
        threads: Option<usize>,
        cpu_mode: &str,
    ) -> Result<(Session, Session, SessionBackend), NemotronError> {
        let decoder_path = dir.join("decoder.onnx");
        let joint_path = dir.join("joint.onnx");
        let variant = if cpu_capable { "fp16" } else { "int8" };
        let decode_ep = std::env::var("NEMOTRON_DECODE_EP")
            .unwrap_or_else(|_| Self::default_decode_ep(cpu_capable))
            .to_ascii_lowercase();
        let wants_dml = matches!(decode_ep.as_str(), "dml" | "directml" | "gpu");

        #[cfg(feature = "directml")]
        {
            if wants_dml && cpu_capable {
                log::info!(
                    "Nemotron decoder/joint: DirectML requested for fp16 (CPU fallback {cpu_mode})"
                );
                let mut cpu_decoder = Self::build_decode_session(&decoder_path, threads)?;
                let mut cpu_joint = Self::build_decode_session(&joint_path, threads)?;
                match (
                    Self::build_dml_session(&decoder_path, GraphOptimizationLevel::Level3),
                    Self::build_dml_session(&joint_path, GraphOptimizationLevel::Level3),
                ) {
                    (Ok(mut dml_decoder), Ok(mut dml_joint)) => {
                        let decoder_ok =
                            Self::decoder_self_test(&mut dml_decoder, &mut cpu_decoder);
                        let joint_ok = Self::joint_self_test(&mut dml_joint, &mut cpu_joint);
                        if decoder_ok && joint_ok {
                            log::info!(
                                "Nemotron decoder/joint: DirectML enabled for fp16 (self-test passed)"
                            );
                            return Ok((dml_decoder, dml_joint, SessionBackend::DirectMl));
                        }
                        log::warn!(
                            "Nemotron decoder/joint: DirectML self-test failed; using CPU {cpu_mode} (fp16)"
                        );
                        return Ok((cpu_decoder, cpu_joint, SessionBackend::CpuFallback));
                    }
                    (decoder_result, joint_result) => {
                        if let Err(e) = decoder_result {
                            log::warn!("Nemotron decoder: DirectML init failed: {e}");
                        }
                        if let Err(e) = joint_result {
                            log::warn!("Nemotron joint: DirectML init failed: {e}");
                        }
                        log::warn!(
                            "Nemotron decoder/joint: DirectML unavailable; using CPU {cpu_mode} ({variant})"
                        );
                        return Ok((cpu_decoder, cpu_joint, SessionBackend::CpuFallback));
                    }
                }
            } else if wants_dml && !cpu_capable {
                log::warn!(
                    "Nemotron decoder/joint: NEMOTRON_DECODE_EP=dml ignored for int8; using CPU {cpu_mode}"
                );
            } else if !matches!(decode_ep.as_str(), "" | "cpu") {
                log::warn!(
                    "Nemotron decoder/joint: unknown NEMOTRON_DECODE_EP='{decode_ep}', using CPU {cpu_mode} ({variant})"
                );
            }
        }

        #[cfg(not(feature = "directml"))]
        {
            if wants_dml {
                log::warn!(
                    "Nemotron decoder/joint: NEMOTRON_DECODE_EP=dml requested, but this build has no DirectML feature; using CPU {cpu_mode} ({variant})"
                );
            } else if !matches!(decode_ep.as_str(), "" | "cpu") {
                log::warn!(
                    "Nemotron decoder/joint: unknown NEMOTRON_DECODE_EP='{decode_ep}', using CPU {cpu_mode} ({variant})"
                );
            }
        }

        log::info!("Nemotron decoder/joint: CPU {cpu_mode} ({variant})");
        let decoder = Self::build_decode_session(&decoder_path, threads)?;
        let joint = Self::build_decode_session(&joint_path, threads)?;
        let backend = if wants_dml {
            SessionBackend::CpuFallback
        } else {
            SessionBackend::Cpu
        };
        Ok((decoder, joint, backend))
    }

    fn default_decode_ep(_cpu_capable: bool) -> String {
        if std::env::var("NEMOTRON_FORCE_CPU").is_ok_and(|v| !v.is_empty() && v != "0") {
            return "cpu".to_string();
        }
        #[cfg(feature = "directml")]
        {
            if _cpu_capable {
                return "dml".to_string();
            }
        }
        "cpu".to_string()
    }

    #[cfg(feature = "directml")]
    fn decoder_self_test(candidate: &mut Session, baseline: &mut Session) -> bool {
        let base = match Self::decoder_probe_output(baseline) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("Nemotron decoder CPU self-test run failed: {e}");
                return false;
            }
        };
        let cand = match Self::decoder_probe_output(candidate) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("Nemotron decoder DirectML self-test run failed: {e}");
                return false;
            }
        };
        Self::compare_probe_outputs("decoder", &base, &cand, 0.05, 0.999)
    }

    #[cfg(feature = "directml")]
    fn joint_self_test(candidate: &mut Session, baseline: &mut Session) -> bool {
        let base = match Self::joint_probe_output(baseline) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("Nemotron joint CPU self-test run failed: {e}");
                return false;
            }
        };
        let cand = match Self::joint_probe_output(candidate) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("Nemotron joint DirectML self-test run failed: {e}");
                return false;
            }
        };
        Self::compare_probe_outputs("joint", &base, &cand, 0.5, 0.995)
    }

    #[cfg(feature = "directml")]
    fn decoder_probe_output(decoder: &mut Session) -> Result<Vec<f32>, NemotronError> {
        let tok = Array2::<i64>::from_shape_vec((1, 1), vec![BLANK_ID as i64])?.into_dyn();
        let mut h = ArrayD::<f32>::zeros(IxDyn(&[DECODER_LAYERS, 1, DECODER_HIDDEN]));
        let mut c = ArrayD::<f32>::zeros(IxDyn(&[DECODER_LAYERS, 1, DECODER_HIDDEN]));
        for layer in 0..DECODER_LAYERS {
            for k in 0..DECODER_HIDDEN {
                h[[layer, 0, k]] = ((k % 31) as f32 - 15.0) * 0.001 + layer as f32 * 0.01;
                c[[layer, 0, k]] = ((k % 17) as f32 - 8.0) * 0.001 - layer as f32 * 0.005;
            }
        }
        let outputs = decoder.run(inputs![
            "token" => TensorRef::from_array_view(tok.view())?,
            "h" => TensorRef::from_array_view(h.view())?,
            "c" => TensorRef::from_array_view(c.view())?,
        ])?;

        let mut values = Vec::with_capacity(DECODER_HIDDEN * 5);
        for name in ["decoder_output", "h_out", "c_out"] {
            let arr = outputs
                .get(name)
                .ok_or_else(|| NemotronError::OutputNotFound(name.into()))?
                .try_extract_array::<f32>()?;
            values.extend(arr.iter().copied());
        }
        Ok(values)
    }

    #[cfg(feature = "directml")]
    fn joint_probe_output(joint: &mut Session) -> Result<Vec<f32>, NemotronError> {
        let mut enc = Array::zeros((1, 1, ENCODER_HIDDEN)).into_dyn();
        let mut dec = Array::zeros((1, 1, DECODER_HIDDEN)).into_dyn();
        for k in 0..ENCODER_HIDDEN {
            enc[[0, 0, k]] = ((k % 101) as f32 - 50.0) * 0.002;
        }
        for k in 0..DECODER_HIDDEN {
            dec[[0, 0, k]] = ((k % 67) as f32 - 33.0) * 0.002;
        }
        let outputs = joint.run(inputs![
            "encoder_output" => TensorRef::from_array_view(enc.view())?,
            "decoder_output" => TensorRef::from_array_view(dec.view())?,
        ])?;
        let logits = outputs
            .get("logits")
            .ok_or_else(|| NemotronError::OutputNotFound("logits".into()))?
            .try_extract_array::<f32>()?;
        Ok(logits.iter().take(N_LOGITS).copied().collect())
    }

    #[cfg(feature = "directml")]
    fn compare_probe_outputs(
        label: &str,
        base: &[f32],
        cand: &[f32],
        max_abs_limit: f32,
        cosine_limit: f64,
    ) -> bool {
        if base.len() != cand.len() || base.is_empty() {
            log::warn!(
                "Nemotron {label} self-test shape mismatch: CPU={} DML={}",
                base.len(),
                cand.len()
            );
            return false;
        }

        let mut max_abs_err = 0.0f32;
        let mut base_max = 0.0f32;
        let mut cand_max = 0.0f32;
        let mut dot = 0.0f64;
        let mut base_norm = 0.0f64;
        let mut cand_norm = 0.0f64;
        for (&a, &b) in base.iter().zip(cand.iter()) {
            max_abs_err = max_abs_err.max((a - b).abs());
            base_max = base_max.max(a.abs());
            cand_max = cand_max.max(b.abs());
            let af = a as f64;
            let bf = b as f64;
            dot += af * bf;
            base_norm += af * af;
            cand_norm += bf * bf;
        }
        let cosine = if base_norm > 0.0 && cand_norm > 0.0 {
            dot / (base_norm.sqrt() * cand_norm.sqrt())
        } else {
            0.0
        };
        log::info!(
            "Nemotron {label} self-test: CPU|max|={base_max:.3} DML|max|={cand_max:.3} max_abs_err={max_abs_err:.4} cosine={cosine:.5}"
        );
        max_abs_err <= max_abs_limit && cosine >= cosine_limit && cand_max > 0.0
    }

    /// Try to run the int8 encoder on the CPU EP. The int8 export uses
    /// `ConvInteger`, which historically had no CPU kernel in ORT — but that is a
    /// property of the specific ORT build, not a law, so probe it rather than
    /// assume. Builds a CPU session and runs the deterministic encoder probe;
    /// accepts only if the output has a valid (non-empty) shape and a sane peak
    /// activation (a correct encoder peaks well above 2.0; a collapsed/garbage
    /// run does not). Returns the validated CPU session, or `None` if the CPU EP
    /// can't build or run it — the raw ORT error (e.g. a `ConvInteger` "no
    /// kernel" message) is logged so the failure is diagnosable.
    fn try_cpu_encoder(path: &Path) -> Option<Session> {
        let mut session = match Self::build_cpu_session(path) {
            Ok(s) => s,
            Err(e) => {
                log::warn!(
                    "Nemotron int8 encoder: CPU session build failed: {e} \
                     (a ConvInteger 'no kernel' error here means this ORT build has no CPU int8 path)"
                );
                return None;
            }
        };
        match Self::encoder_probe_output(&mut session) {
            Ok(probe) => {
                let pmax = probe.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
                if !probe.is_empty() && pmax > 2.0 {
                    log::info!(
                        "Nemotron int8 encoder: CPU self-test passed (probe |max|={pmax:.3})"
                    );
                    Some(session)
                } else {
                    log::warn!(
                        "Nemotron int8 encoder: CPU probe output invalid (len={}, |max|={pmax:.3}); not using CPU",
                        probe.len()
                    );
                    None
                }
            }
            Err(e) => {
                log::warn!("Nemotron int8 encoder: CPU probe run failed: {e}");
                None
            }
        }
    }

    /// DirectML session at a given graph-optimization level. Full optimization
    /// (Level3) collapses this encoder on DML (a fusion/layout bug), but lower
    /// levels may be both correct AND faster than fully-disabled — load_encoder
    /// probes levels high→low and self-tests each. DirectML requires sequential
    /// execution + no memory pattern.
    #[cfg(feature = "directml")]
    fn build_dml_session(
        path: &Path,
        opt: GraphOptimizationLevel,
    ) -> Result<Session, NemotronError> {
        let providers = [
            // Let the caller's existing CPU retry handle registration failures.
            // A silent ORT fallback would make a CPU probe look like a GPU run.
            DirectMLExecutionProvider::default()
                .build()
                .error_on_failure(),
            CPUExecutionProvider::default().build(),
        ];
        let builder = Session::builder()?
            .with_optimization_level(opt)?
            .with_execution_providers(providers)?
            .with_parallel_execution(false)?
            .with_memory_pattern(false)?;
        Ok(builder.commit_from_file(path)?)
    }

    /// vocab.json is a flat `{ "id": "token" }` object.
    fn load_vocab<P: AsRef<Path>>(dir: P) -> Result<Vec<String>, NemotronError> {
        let text = fs::read_to_string(dir.as_ref().join("vocab.json"))?;
        let map: HashMap<String, String> = serde_json::from_str(&text)?;
        let max_id = map
            .keys()
            .filter_map(|k| k.parse::<usize>().ok())
            .max()
            .unwrap_or(0);
        let mut vocab = vec![String::new(); max_id + 1];
        for (k, v) in map {
            if let Ok(id) = k.parse::<usize>() {
                if id < vocab.len() {
                    vocab[id] = v;
                }
            }
        }
        Ok(vocab)
    }

    /// languages.json: `{ "promptDictionary": { "de-DE": 9, "de": 9, ... } }`.
    fn load_lang_slots<P: AsRef<Path>>(dir: P) -> Result<HashMap<String, i64>, NemotronError> {
        let text = fs::read_to_string(dir.as_ref().join("languages.json"))?;
        let v: serde_json::Value = serde_json::from_str(&text)?;
        let mut slots = HashMap::new();
        if let Some(obj) = v.get("promptDictionary").and_then(|d| d.as_object()) {
            for (k, val) in obj {
                if let Some(n) = val.as_i64() {
                    slots.insert(k.to_ascii_lowercase(), n);
                }
            }
        }
        Ok(slots)
    }

    /// Map a language code (e.g. "de", "en", "de-DE") to its prompt slot.
    pub fn resolve_lang_slot(&self, code: Option<&str>) -> Option<i64> {
        let code = match code {
            Some(c) if !c.is_empty() && c != "auto" => c.to_ascii_lowercase(),
            _ => return None,
        };
        self.lang_slots
            .get(&code)
            .or_else(|| self.lang_slots.get(code.split('-').next().unwrap_or(&code)))
            .copied()
    }

    /// Transcribe a mono 16 kHz speech segment in the given language slot.
    pub fn transcribe_samples(
        &mut self,
        samples: Vec<f32>,
        lang_slot: i64,
    ) -> Result<String, NemotronError> {
        self.transcribe_samples_cancellable(
            samples,
            lang_slot,
            &std::sync::atomic::AtomicBool::new(false),
        )
    }

    pub fn transcribe_samples_cancellable(
        &mut self,
        samples: Vec<f32>,
        lang_slot: i64,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<String, NemotronError> {
        if samples.len() < HOP {
            return Ok(String::new());
        }

        // Compute ONE continuous log-mel over the whole (zero-padded to a whole
        // number of 320 ms windows) segment, then slice contiguous 32-frame
        // windows out of it — matching soniqo's push_chunk/end_stream. (Computing
        // mel per-window independently adds reflect-padding artifacts at every
        // boundary and leaves the model under-confident → mostly blank.)
        let total_windows = samples.len().div_ceil(WIN_SAMPLES);
        let mut padded = samples;
        padded.resize(total_windows * WIN_SAMPLES, 0.0);
        let mel = self.mel.compute(&padded, LOG_FLOOR); // [128][produced]
        let produced = mel.first().map(|r| r.len()).unwrap_or(0);

        // Per-segment streaming state (zeroed; predictor primed with blank).
        let mut pre_cache = ArrayD::<f32>::zeros(IxDyn(&[1, MEL_BINS, PRE_CACHE_SIZE]));
        let mut clc = ArrayD::<f32>::zeros(IxDyn(&[
            ENCODER_LAYERS,
            1,
            ATTN_LEFT_CONTEXT,
            ENCODER_HIDDEN,
        ]));
        let mut clt =
            ArrayD::<f32>::zeros(IxDyn(&[ENCODER_LAYERS, 1, ENCODER_HIDDEN, CONV_CACHE_SIZE]));
        let mut ch_len: i32 = 0;

        // One-hot language prompt mask.
        let mut mask = Array2::<f32>::zeros((1, NUM_PROMPTS));
        if (lang_slot as usize) < NUM_PROMPTS {
            mask[[0, lang_slot as usize]] = 1.0;
        }
        let lang_mask = mask.into_dyn();

        let t0 = std::time::Instant::now();
        let mut stats = SegmentStats::default();
        // The encoder does not depend on the emitted tokens, so the whole segment is
        // encoded first. A listed term can then be followed across window borders.
        let mut frames = Vec::new();
        for k in 0..total_windows {
            if cancelled.load(std::sync::atomic::Ordering::Acquire) {
                return Err(cancelled_error());
            }
            self.encode_window(
                &mel,
                k * CHUNK_MEL_FRAMES,
                produced,
                &lang_mask,
                &mut pre_cache,
                &mut clc,
                &mut clt,
                &mut ch_len,
                &mut frames,
                &mut stats,
            )?;
        }
        let text = self.decode_frames(&frames, cancelled, &mut stats)?;
        let secs = (padded.len() as f32 / 16_000.0).max(0.001);
        let ms = t0.elapsed().as_secs_f32() * 1000.0;
        let avg_enc_ms = stats.enc_ms / (total_windows.max(1) as f64);
        let avg_dec_ms_per_frame = stats.dec_ms / (stats.encoded_frames.max(1) as f64);
        log::info!(
            "Nemotron segment: {secs:.1}s audio, {windows} windows, {frames} enc frames, \
             {ms:.0}ms compute (encoder {enc:.0}ms, decode {dec:.0}ms), \
             {jc} joint_calls, {dc} decoder_calls, {tok} tokens, \
             avg enc {avg_enc:.1}ms/window, avg decode {avg_dec:.2}ms/frame, RTF {rtf:.2} (lower=faster)",
            windows = total_windows,
            frames = stats.encoded_frames,
            enc = stats.enc_ms,
            dec = stats.dec_ms,
            jc = stats.joint_calls,
            dc = stats.decoder_calls,
            tok = stats.emitted_tokens,
            avg_enc = avg_enc_ms,
            avg_dec = avg_dec_ms_per_frame,
            rtf = (ms / 1000.0) / secs,
        );
        Ok(text)
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_window(
        &mut self,
        mel: &[Vec<f32>],
        f0: usize,
        produced: usize,
        lang_mask: &ArrayD<f32>,
        pre_cache: &mut ArrayD<f32>,
        clc: &mut ArrayD<f32>,
        clt: &mut ArrayD<f32>,
        ch_len: &mut i32,
        frames: &mut Vec<f32>,
        stats: &mut SegmentStats,
    ) -> Result<(), NemotronError> {
        // Slice the contiguous 32-frame window [f0 .. f0+32] out of the
        // segment's continuous mel (zero-pad any frames past the end).
        let mut audio = Array::zeros((1, MEL_BINS, CHUNK_MEL_FRAMES));
        for b in 0..MEL_BINS {
            for i in 0..CHUNK_MEL_FRAMES {
                let f = f0 + i;
                audio[[0, b, i]] = if f < produced { mel[b][f] } else { 0.0 };
            }
        }
        let audio = audio.into_dyn();
        let audio_length = Array1::<i32>::from_vec(vec![CHUNK_MEL_FRAMES as i32]);
        let chl = Array1::<i32>::from_vec(vec![*ch_len]);

        let t_enc = std::time::Instant::now();
        let outputs = self.encoder.run(inputs![
            "audio_signal" => TensorRef::from_array_view(audio.view())?,
            "audio_length" => TensorRef::from_array_view(audio_length.view())?,
            "language_mask" => TensorRef::from_array_view(lang_mask.view())?,
            "pre_cache" => TensorRef::from_array_view(pre_cache.view())?,
            "cache_last_channel" => TensorRef::from_array_view(clc.view())?,
            "cache_last_time" => TensorRef::from_array_view(clt.view())?,
            "cache_last_channel_len" => TensorRef::from_array_view(chl.view())?,
        ])?;
        stats.enc_ms += t_enc.elapsed().as_secs_f64() * 1000.0;

        let enc = outputs
            .get("encoded_output")
            .ok_or_else(|| NemotronError::OutputNotFound("encoded_output".into()))?
            .try_extract_array::<f32>()?
            .into_dimensionality::<ndarray::Ix3>()?; // [1, T, 1024]
        stats.encoded_frames += enc.shape()[1] as u64;
        frames.extend(enc.iter());

        *pre_cache = outputs
            .get("new_pre_cache")
            .ok_or_else(|| NemotronError::OutputNotFound("new_pre_cache".into()))?
            .try_extract_array::<f32>()?
            .to_owned();
        *clc = outputs
            .get("new_cache_last_channel")
            .ok_or_else(|| NemotronError::OutputNotFound("new_cache_last_channel".into()))?
            .try_extract_array::<f32>()?
            .to_owned();
        *clt = outputs
            .get("new_cache_last_time")
            .ok_or_else(|| NemotronError::OutputNotFound("new_cache_last_time".into()))?
            .try_extract_array::<f32>()?
            .to_owned();
        if let Some(v) = outputs.get("new_cache_last_channel_len") {
            // Scalar; int32 on this export.
            if let Ok(a) = v.try_extract_array::<i32>() {
                if let Some(n) = a.iter().next() {
                    *ch_len = *n;
                }
            }
        }
        Ok(())
    }

    /// Greedy RNN-T over the segment's encoder frames (`ENCODER_HIDDEN` values each).
    fn decode_frames(
        &mut self,
        frames: &[f32],
        cancelled: &std::sync::atomic::AtomicBool,
        stats: &mut SegmentStats,
    ) -> Result<String, NemotronError> {
        let started = std::time::Instant::now();
        let mut start = DecodePosition {
            h: ArrayD::zeros(IxDyn(&[DECODER_LAYERS, 1, DECODER_HIDDEN])),
            c: ArrayD::zeros(IxDyn(&[DECODER_LAYERS, 1, DECODER_HIDDEN])),
            hidden: ArrayD::zeros(IxDyn(&[1, 1, DECODER_HIDDEN])),
            frame: 0,
            emitted: 0,
        };
        self.decoder_step(
            BLANK_ID as i64,
            &mut start.h,
            &mut start.c,
            &mut start.hidden,
        )?;
        let bias = self.vocabulary.1.clone();
        let mut decoder = FrameDecoder {
            model: self,
            frames,
            cancelled,
            stats,
        };
        let tokens = phrase_bias::decode(&mut decoder, start, BLANK_ID, bias.as_deref())?;
        stats.emitted_tokens += tokens.len() as u64;
        stats.dec_ms += started.elapsed().as_secs_f64() * 1000.0;
        Ok(tokens
            .into_iter()
            .map(|(token, _)| self.token_to_text(token))
            .collect())
    }

    fn decoder_step(
        &mut self,
        token: i64,
        dec_h: &mut ArrayD<f32>,
        dec_c: &mut ArrayD<f32>,
        dec_hidden: &mut ArrayD<f32>,
    ) -> Result<(), NemotronError> {
        let tok = Array2::<i64>::from_shape_vec((1, 1), vec![token])?.into_dyn();
        let outputs = self.decoder.run(inputs![
            "token" => TensorRef::from_array_view(tok.view())?,
            "h" => TensorRef::from_array_view(dec_h.view())?,
            "c" => TensorRef::from_array_view(dec_c.view())?,
        ])?;
        *dec_hidden = outputs
            .get("decoder_output")
            .ok_or_else(|| NemotronError::OutputNotFound("decoder_output".into()))?
            .try_extract_array::<f32>()?
            .to_owned();
        *dec_h = outputs
            .get("h_out")
            .ok_or_else(|| NemotronError::OutputNotFound("h_out".into()))?
            .try_extract_array::<f32>()?
            .to_owned();
        *dec_c = outputs
            .get("c_out")
            .ok_or_else(|| NemotronError::OutputNotFound("c_out".into()))?
            .try_extract_array::<f32>()?
            .to_owned();
        Ok(())
    }

    /// Run the joint network and let `choose` pick a token from its logits,
    /// without copying all `N_LOGITS` (~13k) of them first.
    fn joint_choose(
        &mut self,
        enc_frame: ndarray::ArrayView3<'_, f32>,
        dec_hidden: &ArrayD<f32>,
        choose: &mut dyn FnMut(&[f32]) -> i32,
    ) -> Result<i32, NemotronError> {
        let outputs = self.joint.run(inputs![
            "encoder_output" => TensorRef::from_array_view(enc_frame)?,
            "decoder_output" => TensorRef::from_array_view(dec_hidden.view())?,
        ])?;
        let logits = outputs
            .get("logits")
            .ok_or_else(|| NemotronError::OutputNotFound("logits".into()))?
            .try_extract_array::<f32>()?;
        let logits = logits.as_slice().ok_or_else(|| {
            NemotronError::Shape(ndarray::ShapeError::from_kind(
                ndarray::ErrorKind::IncompatibleShape,
            ))
        })?;
        Ok(choose(&logits[..logits.len().min(N_LOGITS)]))
    }

    fn token_to_text(&self, id: i32) -> String {
        let piece = match self.vocab.get(id as usize) {
            Some(p) => p.as_str(),
            None => return String::new(),
        };
        // Strip the SentencePiece word-boundary marker.
        let (lead, body) = match piece.strip_prefix('\u{2581}') {
            Some(rest) => (" ", rest),
            None => ("", piece),
        };
        // Drop special / language-prompt tokens like <en-US>, <unk>, <bg-BG>.
        if body.starts_with('<') && body.ends_with('>') {
            return String::new();
        }
        format!("{lead}{body}")
    }
}

#[derive(Clone)]
struct DecodePosition {
    h: ArrayD<f32>,
    c: ArrayD<f32>,
    hidden: ArrayD<f32>,
    frame: usize,
    emitted: usize,
}

struct FrameDecoder<'a> {
    model: &'a mut NemotronModel,
    frames: &'a [f32],
    cancelled: &'a std::sync::atomic::AtomicBool,
    stats: &'a mut SegmentStats,
}

impl Transducer for FrameDecoder<'_> {
    type Position = DecodePosition;
    type Error = NemotronError;

    fn frame(&self, position: &DecodePosition) -> Option<usize> {
        (position.frame < self.frames.len() / ENCODER_HIDDEN).then_some(position.frame)
    }

    fn score(
        &mut self,
        position: &DecodePosition,
        choose: &mut dyn FnMut(&[f32]) -> i32,
    ) -> Result<i32, NemotronError> {
        if self.cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return Err(cancelled_error());
        }
        let from = position.frame * ENCODER_HIDDEN;
        let frame = ndarray::ArrayView3::from_shape(
            (1, 1, ENCODER_HIDDEN),
            &self.frames[from..from + ENCODER_HIDDEN],
        )?;
        self.stats.joint_calls += 1;
        self.model.joint_choose(frame, &position.hidden, choose)
    }

    fn advance(&mut self, position: &mut DecodePosition, token: i32) -> Result<(), NemotronError> {
        if token != BLANK_ID {
            self.stats.decoder_calls += 1;
            self.model.decoder_step(
                token as i64,
                &mut position.h,
                &mut position.c,
                &mut position.hidden,
            )?;
            position.emitted += 1;
        }
        if token == BLANK_ID || position.emitted >= MAX_SYMBOLS {
            position.frame += 1;
            position.emitted = 0;
        }
        Ok(())
    }
}

fn cancelled_error() -> NemotronError {
    NemotronError::Io(std::io::Error::new(
        std::io::ErrorKind::Interrupted,
        "Transcription cancelled",
    ))
}

/// Per-segment decode metrics, accumulated across windows for one summary log
/// line so we can see whether encoder session time or the RNN-T decode/joint
/// loop dominates.
#[derive(Default)]
struct SegmentStats {
    enc_ms: f64,
    dec_ms: f64,
    encoded_frames: u64,
    joint_calls: u64,
    decoder_calls: u64,
    emitted_tokens: u64,
}
