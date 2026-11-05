//! Per-turn performance accounting — canonical model-step semantics.
//!
//! One recorder per inference request == one assistant turn. Each model step
//! (one real provider request within the turn's tool loop) follows the same
//! explicit lifecycle:
//!
//! ```text
//! model step starts            -> record stepStartTime
//!     first model token        -> record firstTokenTime exactly once for THIS step
//!     model step completes     -> Model += completed - started; rounds += 1
//! ```
//!
//! Each step is independent. A step that streams no token (tool-call-only,
//! synthesis bookkeeping, an aborted stream) contributes its wall-clock to
//! Model and NO TTFT sample, and the next step gets a fresh timing identity —
//! a tokenless step can never poison later timing.
//!
//! Canonical metrics derived here:
//!
//! - `rounds`  — completed model steps (canonical `steps`).
//! - `model_wait_ms` — `Σ (stepCompleted - stepStarted)`: TTFT + decode per
//!   step, never tool execution between steps.
//! - `ttft_ms` — `Σ TTFT / steps-with-a-TTFT-sample` where
//!   `TTFT = firstTokenTime - stepStartTime`.
//! - `decode_ms` — `Σ decodeMs` per step, where `decodeMs` is the runtime's
//!   own decode timing when reported (llama.cpp `predicted_ms`) and otherwise
//!   `stepCompleted - firstTokenTime`.
//! - `output_tokens` — `Σ` provider/runtime-authoritative output tokens per
//!   step (never stream-chunk counts; character estimation is a frontend
//!   last-resort fallback outside this recorder).
//! - `tool_phase_ms` — wall-clock union of tool-execution batches, measured
//!   as ONE explicit interval per batch (open when the batch is dispatched,
//!   closed when it settles — also settled at terminal), so parallel tools
//!   never multiply elapsed time.
//!
//! The recorder never mixes buckets: the gap between the last model step and
//! turn finalization is neither Model nor Tools and belongs to neither.

use std::sync::Mutex;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TurnPerformance {
    /// Completed model inference steps belonging to this assistant turn
    /// (canonical `steps`; the footer labels them "rounds").
    pub rounds: u32,
    /// Wall-clock ms waiting on model inference: `Σ (completed - started)`
    /// across steps. Includes TTFT + decode; excludes tool execution.
    pub model_wait_ms: u64,
    /// Wall-clock union of tool-execution batches (never summed per-tool).
    pub tool_phase_ms: u64,
    /// Mean TTFT across the steps that obtained a first-token sample.
    ///
    /// This is the TURN's figure. Do not average it across turns — a mean of
    /// means silently reweights every turn to equal size. The two fields below
    /// carry the numerator and denominator so a session-level mean can be
    /// computed the only correct way: `Σ ttft_total_ms / Σ ttft_samples`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    /// `Σ` TTFT milliseconds over the steps that obtained a sample.
    /// `#[serde(default)]`: turns recorded before this field existed load as 0
    /// and contribute nothing to a session mean rather than corrupting it.
    #[serde(default)]
    pub ttft_total_ms: u64,
    /// How many steps obtained a first-token sample. Tokenless steps are not
    /// counted — they have no TTFT, and inventing one would drag the mean down.
    #[serde(default)]
    pub ttft_samples: u32,
    /// `Σ decodeMs` across steps (runtime decode timing when reported,
    /// otherwise the step's firstToken -> completed window).
    pub decode_ms: u64,
    /// `Σ` provider/runtime-authoritative output tokens across steps.
    pub output_tokens: u64,
}

/// Authoritative per-step figures known only when the step settles.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ModelStepOutcome {
    /// Runtime decode milliseconds for this step (llama.cpp `predicted_ms`).
    /// `None` -> the decode window is `stepCompleted - firstTokenTime`.
    pub decode_ms: Option<u64>,
    /// Provider/runtime-authoritative output tokens for this step.
    pub output_tokens: Option<u64>,
}

#[derive(Debug, Default, Clone, Copy)]
struct StepRecord {
    model_ms: u64,
    ttft_ms: Option<u64>,
    decode_ms: Option<u64>,
    output_tokens: Option<u64>,
}

#[derive(Debug)]
struct OpenStep {
    started_at: Instant,
    first_token_at: Option<Instant>,
}

#[derive(Debug, Default)]
struct RecorderState {
    steps: Vec<StepRecord>,
    tool_phase_ms: u64,
    open_step: Option<OpenStep>,
    tool_phase_started: Option<Instant>,
}

impl RecorderState {
    /// Begin a model step with a fresh timing identity. Any open step is
    /// discarded first (steps never nest: an already-open step failed to
    /// complete and its time is not defensible against what follows).
    fn begin_model_step(&mut self) {
        self.open_step = None;
        // Defensive settle only: with the explicit lifecycle the batch is
        // already closed before the next request is sent. This exists so a
        // misordered call site can never double-count the phase.
        self.settle_open_tool_phase();
        self.open_step = Some(OpenStep {
            started_at: Instant::now(),
            first_token_at: None,
        });
    }

    /// Complete the open model step. Returns the step's index (its identity
    /// for usage-sample replacement), or `None` when nothing was open.
    fn complete_model_step(&mut self, outcome: ModelStepOutcome) -> Option<u32> {
        let step = self.open_step.take()?;
        let completed = Instant::now();
        let model_ms = completed.saturating_duration_since(step.started_at).as_millis() as u64;
        // TTFT = firstTokenTime - stepStartTime, at most one sample per step.
        let ttft_ms = step.first_token_at.map(|first| {
            first
                .saturating_duration_since(step.started_at)
                .as_millis() as u64
        });
        // decodeMs = completed - firstTokenTime (TTFT excluded), unless the
        // runtime supplied its own decode timing for the step.
        let decode_ms = outcome.decode_ms.or_else(|| {
            step.first_token_at
                .map(|first| completed.saturating_duration_since(first).as_millis() as u64)
        });
        let index = self.steps.len() as u32;
        self.steps.push(StepRecord {
            model_ms,
            ttft_ms,
            decode_ms,
            output_tokens: outcome.output_tokens,
        });
        Some(index)
    }

    /// Drop an open step without recording it (failure/cancellation path).
    /// The next step starts with a fresh timing identity.
    fn discard_open_step(&mut self) {
        self.open_step = None;
    }

    fn record_first_token(&mut self) {
        if let Some(step) = self.open_step.as_mut() {
            // Exactly once for THIS step; a tokenless step never fabricates
            // one and never shifts a later step's sample.
            if step.first_token_at.is_none() {
                step.first_token_at = Some(Instant::now());
            }
        }
    }

    fn begin_tool_phase(&mut self) {
        // Idempotent: one interval per batch, however many tools it contains.
        if self.tool_phase_started.is_none() {
            self.tool_phase_started = Some(Instant::now());
        }
    }

    fn end_tool_phase(&mut self) {
        self.settle_open_tool_phase();
    }

    fn settle_open_tool_phase(&mut self) {
        if let Some(started) = self.tool_phase_started.take() {
            self.tool_phase_ms = self
                .tool_phase_ms
                .saturating_add(started.elapsed().as_millis() as u64);
        }
    }

    fn current_step_index(&self) -> u32 {
        self.steps.len() as u32
    }

    /// A finalized usage sample for a step REPLACES the earlier sample for
    /// that same step (canonical `totals - previous + final`).
    #[cfg(test)]
    fn replace_step_output_tokens(&mut self, step_index: u32, tokens: u64) {
        if let Some(record) = self.steps.get_mut(step_index as usize) {
            record.output_tokens = Some(tokens);
        }
    }

    fn snapshot(&mut self) -> TurnPerformance {
        // Terminal settlement: a tool batch still open when the turn ends
        // has defensibly occupied wall-clock up to now — settle it. (An open
        // model step is NOT completed here: a step only counts when it
        // genuinely completed as a model step.)
        self.settle_open_tool_phase();
        let rounds = self.steps.len() as u32;
        let model_wait_ms = self.steps.iter().map(|s| s.model_ms).sum();
        let ttft_samples: Vec<u64> = self.steps.iter().filter_map(|s| s.ttft_ms).collect();
        let ttft_total_ms: u64 = ttft_samples.iter().copied().sum();
        let ttft_sample_count = ttft_samples.len() as u32;
        let ttft_ms = if ttft_samples.is_empty() {
            None
        } else {
            Some(ttft_total_ms.max(1) / ttft_samples.len() as u64)
        };
        let decode_ms = self.steps.iter().map(|s| s.decode_ms.unwrap_or(0)).sum();
        let output_tokens = self.steps.iter().map(|s| s.output_tokens.unwrap_or(0)).sum();
        TurnPerformance {
            rounds,
            model_wait_ms,
            tool_phase_ms: self.tool_phase_ms,
            ttft_ms,
            ttft_total_ms,
            ttft_samples: ttft_sample_count,
            decode_ms,
            output_tokens,
        }
    }
}

/// Thread-safe per-turn recorder. Shared by the turn loop (phase boundaries),
/// the pass transports (step lifecycle) and the streaming emit path (first
/// tokens) through `ActiveRequest`.
#[derive(Debug, Default)]
pub(crate) struct TurnPerformanceRecorder {
    state: Mutex<RecorderState>,
}

/// RAII ownership of one open model step. Completing the step records its
/// wall-clock/TTFT/decode; dropping the guard without completing (any error
/// or early-return path) DISCARDS the step — a failed provider request never
/// corrupts the next step's timing identity.
pub(crate) struct ModelStepGuard<'a> {
    recorder: &'a TurnPerformanceRecorder,
    armed: bool,
}

impl ModelStepGuard<'_> {
    /// Complete the open step. Returns the step's index (usage-sample
    /// identity), or `None` when no step was open.
    pub(crate) fn complete(mut self, outcome: ModelStepOutcome) -> Option<u32> {
        self.armed = false;
        self.recorder
            .state
            .lock()
            .ok()
            .and_then(|mut state| state.complete_model_step(outcome))
    }
}

impl Drop for ModelStepGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            if let Ok(mut state) = self.recorder.state.lock() {
                state.discard_open_step();
            }
        }
    }
}

impl TurnPerformanceRecorder {
    /// Begin a model step. The returned guard owns the step's lifecycle:
    /// `complete` records it; dropping the guard discards it.
    pub(crate) fn begin_model_step(&self) -> ModelStepGuard<'_> {
        if let Ok(mut state) = self.state.lock() {
            state.begin_model_step();
        }
        ModelStepGuard {
            recorder: self,
            armed: true,
        }
    }

    /// Record the step's first model token (once per step). Control events
    /// (`streamReset`) never reach this; reasoning tokens do when the
    /// transport counts them as generated output.
    pub(crate) fn record_first_token(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.record_first_token();
        }
    }

    pub(crate) fn begin_tool_phase(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.begin_tool_phase();
        }
    }

    pub(crate) fn end_tool_phase(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.end_tool_phase();
        }
    }

    /// Index of the step currently in flight (== completed steps so far).
    /// Stamped onto token events and used as the usage-sample identity.
    pub(crate) fn current_step_index(&self) -> u32 {
        self.state
            .lock()
            .map(|state| state.current_step_index())
            .unwrap_or(0)
    }

    /// A finalized usage sample for a step REPLACES the earlier sample for
    /// that same step (canonical `totals - previous + final`).
    #[cfg(test)]
    pub(crate) fn replace_step_output_tokens(&self, step_index: u32, tokens: u64) {
        if let Ok(mut state) = self.state.lock() {
            state.replace_step_output_tokens(step_index, tokens);
        }
    }

    pub(crate) fn snapshot(&self) -> TurnPerformance {
        self.state
            .lock()
            .map(|mut state| state.snapshot())
            .unwrap_or(TurnPerformance {
                rounds: 0,
                model_wait_ms: 0,
                tool_phase_ms: 0,
                ttft_ms: None,
                ttft_total_ms: 0,
                ttft_samples: 0,
                decode_ms: 0,
                output_tokens: 0,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A step with no first-token stamp reports neither TTFT nor decode.
    ///
    /// This is why one missing `record_first_token` cost two footer segments
    /// rather than one: `decode_ms` falls back to `completed - firstToken`, so
    /// a transport that never stamped the first token lost tok/s along with
    /// TTFT wherever the runtime supplied no decode timing of its own — which
    /// is every frontier route. The ChatGPT/xAI lane shipped that way.
    #[test]
    fn a_step_without_a_first_token_stamp_reports_neither_ttft_nor_decode() {
        let recorder = TurnPerformanceRecorder::default();

        // Silent step: opened, completed, never stamped.
        let guard = recorder.begin_model_step();
        std::thread::sleep(std::time::Duration::from_millis(4));
        guard.complete(ModelStepOutcome { decode_ms: None, output_tokens: Some(50) });

        let silent = recorder.snapshot();
        assert_eq!(silent.rounds, 1);
        assert!(silent.model_wait_ms > 0, "wall clock is still measured");
        assert_eq!(silent.ttft_samples, 0, "no sample is invented");
        assert_eq!(silent.ttft_total_ms, 0);
        assert_eq!(silent.ttft_ms, None);
        assert_eq!(silent.decode_ms, 0, "and the decode window goes with it");

        // The same step, stamped: both figures appear.
        let recorder = TurnPerformanceRecorder::default();
        let guard = recorder.begin_model_step();
        std::thread::sleep(std::time::Duration::from_millis(4));
        recorder.record_first_token();
        std::thread::sleep(std::time::Duration::from_millis(4));
        guard.complete(ModelStepOutcome { decode_ms: None, output_tokens: Some(50) });

        let timed = recorder.snapshot();
        assert_eq!(timed.ttft_samples, 1);
        assert!(timed.ttft_total_ms > 0, "TTFT is measured from the stamp");
        assert!(timed.ttft_ms.is_some_and(|ms| ms > 0));
        assert!(timed.decode_ms > 0, "and so is the decode window");
        assert_eq!(timed.output_tokens, 50);
    }

    /// Reasoning counts. A round that thinks before it speaks has a TTFT, and
    /// it is the time to the first REASONING token — measuring from the first
    /// visible token instead would report the whole preamble as latency.
    #[test]
    fn the_first_stamp_wins_and_later_output_never_moves_it() {
        let recorder = TurnPerformanceRecorder::default();
        let guard = recorder.begin_model_step();
        std::thread::sleep(std::time::Duration::from_millis(4));
        // First output of the step (reasoning, on a thinking model).
        recorder.record_first_token();
        std::thread::sleep(std::time::Duration::from_millis(30));
        // Prose arrives much later in the same step.
        recorder.record_first_token();
        guard.complete(ModelStepOutcome { decode_ms: None, output_tokens: Some(10) });

        let snapshot = recorder.snapshot();
        assert_eq!(snapshot.ttft_samples, 1, "at most one sample per step");
        // The stamp stayed at the first token: TTFT is nearer the 4ms mark than
        // the 34ms one. Measuring from the later token would report the whole
        // reasoning preamble as latency.
        assert!(
            snapshot.ttft_total_ms < 30,
            "TTFT followed the later token: {}ms",
            snapshot.ttft_total_ms,
        );
        assert!(snapshot.decode_ms >= 25, "decode covers the rest of the step");
    }

    fn backdate(instant: &mut Instant, ms: u64) {
        *instant = Instant::now()
            .checked_sub(std::time::Duration::from_millis(ms))
            .unwrap_or_else(Instant::now);
    }

    /// Backdate the open step's start. Assumes `begin_model_step` ran.
    fn backdate_step_start(recorder: &TurnPerformanceRecorder, ms_ago: u64) {
        if let Ok(mut state) = recorder.state.lock() {
            if let Some(step) = state.open_step.as_mut() {
                backdate(&mut step.started_at, ms_ago);
            }
        }
    }

    /// Record the first token and backdate it. Assumes a step is open.
    fn backdate_first_token(recorder: &TurnPerformanceRecorder, ms_ago: u64) {
        if let Ok(mut state) = recorder.state.lock() {
            if let Some(step) = state.open_step.as_mut() {
                if step.first_token_at.is_none() {
                    step.first_token_at = Some(Instant::now());
                }
                if let Some(first) = step.first_token_at.as_mut() {
                    backdate(first, ms_ago);
                }
            }
        }
    }

    fn backdate_open_tool_phase(recorder: &TurnPerformanceRecorder, ms_ago: u64) {
        if let Ok(mut state) = recorder.state.lock() {
            if let Some(started) = state.tool_phase_started.as_mut() {
                backdate(started, ms_ago);
            }
        }
    }

    /// Canonical example: round1 0->3s->8s, tools, round2 38->42s->47s.
    /// rounds=2, Model=17s (8s + 9s), TTFT=avg(3s,4s), decode=5s+5s=10s.
    #[test]
    fn two_step_lifecycle_follows_the_canonical_example() {
        let recorder = TurnPerformanceRecorder::default();

        // Round 1: start 0s, first token 3s, complete 8s.
        let guard = recorder.begin_model_step();
        backdate_step_start(&recorder, 8_000);
        backdate_first_token(&recorder, 5_000);
        let step1 = guard.complete(ModelStepOutcome::default()).expect("step 1");

        recorder.begin_tool_phase();
        recorder.end_tool_phase();

        // Round 2: start 38s, first token 42s, complete 47s.
        let guard = recorder.begin_model_step();
        backdate_step_start(&recorder, 9_000);
        backdate_first_token(&recorder, 5_000);
        let step2 = guard.complete(ModelStepOutcome::default()).expect("step 2");
        let _ = (step1, step2);

        let snapshot = recorder.snapshot();
        assert_eq!(snapshot.rounds, 2);
        assert!(
            (17_000..=17_500).contains(&snapshot.model_wait_ms),
            "Model = sum of the two step wall-clocks: {}",
            snapshot.model_wait_ms
        );
        assert_eq!(snapshot.ttft_ms, Some(3_500));
        assert!(
            (10_000..=10_500).contains(&snapshot.decode_ms),
            "decode = Σ (completed - firstToken): {}",
            snapshot.decode_ms
        );
    }

    /// A tokenless step contributes NO TTFT and cannot poison the next step:
    /// the second step records its TTFT normally. This fails the old
    /// `first_token_ms.len() == rounds` design, which dropped the next
    /// step's sample after a tokenless step.
    #[test]
    fn tokenless_step_does_not_poison_the_next_step_ttft() {
        let recorder = TurnPerformanceRecorder::default();

        // Step 1: completes as a model step but streams no token.
        let guard = recorder.begin_model_step();
        backdate_step_start(&recorder, 2_000);
        assert_eq!(guard.complete(ModelStepOutcome::default()), Some(0));

        // Step 2: normal step with a token.
        let guard = recorder.begin_model_step();
        backdate_step_start(&recorder, 4_000);
        backdate_first_token(&recorder, 3_000);
        assert_eq!(
            guard.complete(ModelStepOutcome::default()),
            Some(1),
            "fresh step identity"
        );

        let snapshot = recorder.snapshot();
        assert_eq!(snapshot.rounds, 2);
        // Only the second step produced a TTFT sample: 4000 - 3000 = 1000ms.
        assert_eq!(snapshot.ttft_ms, Some(1_000));
    }

    /// Terminal after tools: the tool phase is settled by the snapshot even
    /// though no further model request ever begins. The previous implicit
    /// "next begin_model_pass closes tools" model lost this duration.
    #[test]
    fn terminal_after_tools_retains_the_tool_wall_clock() {
        let recorder = TurnPerformanceRecorder::default();
        let guard = recorder.begin_model_step();
        backdate_step_start(&recorder, 1_000);
        guard.complete(ModelStepOutcome::default());

        recorder.begin_tool_phase();
        backdate_open_tool_phase(&recorder, 30_000);

        // The turn terminates here — no further model request.
        let snapshot = recorder.snapshot();
        assert!(
            (29_900..=30_100).contains(&snapshot.tool_phase_ms),
            "terminal settlement keeps the tool wall-clock: {}",
            snapshot.tool_phase_ms
        );
        assert_eq!(snapshot.rounds, 1);
    }

    /// Five tools executing concurrently for 30s occupy 30s of wall-clock —
    /// the batch is ONE interval, and per-tool durations never exist to be
    /// summed.
    #[test]
    fn parallel_tools_do_not_inflate_the_tools_wall_clock() {
        let recorder = TurnPerformanceRecorder::default();
        recorder.begin_tool_phase();
        backdate_open_tool_phase(&recorder, 30_000);
        recorder.end_tool_phase();
        let snapshot = recorder.snapshot();
        assert!(
            (29_900..=30_100).contains(&snapshot.tool_phase_ms),
            "Tools ~= 30s, not 150s: {}",
            snapshot.tool_phase_ms
        );
    }

    /// Partially overlapping tools: A 0-30 and B 20-50 occupy 50s — the
    /// batch interval is the union, not the sum of durations (60s).
    #[test]
    fn partially_overlapping_tools_measure_the_union() {
        let recorder = TurnPerformanceRecorder::default();
        recorder.begin_tool_phase();
        backdate_open_tool_phase(&recorder, 50_000);
        recorder.end_tool_phase();
        let snapshot = recorder.snapshot();
        assert!(
            (49_900..=50_100).contains(&snapshot.tool_phase_ms),
            "Tools ~= 50s, not 60s: {}",
            snapshot.tool_phase_ms
        );
    }

    /// Canonical frontier tok/s example: decode1 5s + tools 30s + decode2 5s,
    /// 900 output tokens -> decodeMs = 10s -> 90 tok/s (NOT 900/44 ≈ 20).
    #[test]
    fn frontier_two_round_decode_denominator_is_the_sum_of_step_windows() {
        let recorder = TurnPerformanceRecorder::default();

        // Round 1: TTFT 3s, decode 5s.
        let guard = recorder.begin_model_step();
        backdate_step_start(&recorder, 8_000);
        backdate_first_token(&recorder, 5_000);
        let step1 = guard.complete(ModelStepOutcome::default()).expect("step 1");

        recorder.begin_tool_phase();
        recorder.end_tool_phase();

        // Round 2: TTFT 4s, decode 5s.
        let guard = recorder.begin_model_step();
        backdate_step_start(&recorder, 9_000);
        backdate_first_token(&recorder, 5_000);
        let step2 = guard.complete(ModelStepOutcome::default()).expect("step 2");

        // Provider-authoritative output for the whole turn: 900 tokens.
        recorder.replace_step_output_tokens(step1, 450);
        recorder.replace_step_output_tokens(step2, 450);

        let snapshot = recorder.snapshot();
        assert_eq!(snapshot.rounds, 2);
        assert!(
            (10_000..=10_500).contains(&snapshot.decode_ms),
            "decodeMs = 5s + 5s = 10s: {}",
            snapshot.decode_ms
        );
        assert_eq!(snapshot.output_tokens, 900);
        let tokens_per_second =
            snapshot.output_tokens as f64 / (snapshot.decode_ms as f64 / 1_000.0);
        assert!(
            (tokens_per_second - 90.0).abs() < 2.0,
            "90 tok/s, not ~20: {tokens_per_second}"
        );
    }

    /// Provider usage replacement: an early sample for a step then a
    /// finalized sample for the SAME step must count once (replace, not add).
    #[test]
    fn usage_sample_replacement_counts_a_step_exactly_once() {
        let recorder = TurnPerformanceRecorder::default();
        let guard = recorder.begin_model_step();
        backdate_step_start(&recorder, 1_000);
        let step = guard
            .complete(ModelStepOutcome {
                decode_ms: None,
                output_tokens: Some(400),
            })
            .expect("step");

        // Early usage sample...
        recorder.replace_step_output_tokens(step, 400);
        assert_eq!(recorder.snapshot().output_tokens, 400);
        // ...then the finalized sample replaces it.
        recorder.replace_step_output_tokens(step, 500);
        assert_eq!(recorder.snapshot().output_tokens, 500, "not 900");
    }

    /// Local llama.cpp runtime authority: multiple passes aggregate as
    /// Σ predicted_n / Σ predicted_ms.
    #[test]
    fn local_runtime_decode_aggregates_across_passes() {
        let recorder = TurnPerformanceRecorder::default();
        let guard = recorder.begin_model_step();
        backdate_step_start(&recorder, 2_000);
        guard.complete(ModelStepOutcome {
            decode_ms: Some(1_500),
            output_tokens: Some(120),
        });
        let guard = recorder.begin_model_step();
        backdate_step_start(&recorder, 4_000);
        guard.complete(ModelStepOutcome {
            decode_ms: Some(3_000),
            output_tokens: Some(240),
        });
        let snapshot = recorder.snapshot();
        assert_eq!(snapshot.rounds, 2);
        assert_eq!(snapshot.decode_ms, 4_500);
        assert_eq!(snapshot.output_tokens, 360);
        let tokens_per_second =
            snapshot.output_tokens as f64 / (snapshot.decode_ms as f64 / 1_000.0);
        assert!(
            (tokens_per_second - 80.0).abs() < 0.5,
            "80 tok/s: {tokens_per_second}"
        );
    }

    /// A failed step (guard dropped without completing) is discarded: no
    /// rounds, no Model time, and the next step is unaffected.
    #[test]
    fn failed_steps_are_discarded_and_do_not_corrupt_the_next_step() {
        let recorder = TurnPerformanceRecorder::default();
        {
            let _guard = recorder.begin_model_step(); // dropped without complete
        }
        let snapshot = recorder.snapshot();
        assert_eq!(snapshot.rounds, 0);
        assert_eq!(snapshot.model_wait_ms, 0);
        assert_eq!(snapshot.ttft_ms, None);

        // The next step has a fresh timing identity.
        let guard = recorder.begin_model_step();
        backdate_step_start(&recorder, 6_000);
        backdate_first_token(&recorder, 4_000);
        guard.complete(ModelStepOutcome::default());
        let snapshot = recorder.snapshot();
        assert_eq!(snapshot.rounds, 1);
        assert_eq!(snapshot.ttft_ms, Some(2_000));
    }

    /// Re-entering the tool phase never restarts or stacks the interval.
    #[test]
    fn re_entering_the_tool_phase_does_not_restart_or_stack_the_interval() {
        let recorder = TurnPerformanceRecorder::default();
        recorder.begin_tool_phase();
        recorder.begin_tool_phase();
        recorder.begin_tool_phase();
        backdate_open_tool_phase(&recorder, 5_000);
        recorder.end_tool_phase();
        let snapshot = recorder.snapshot();
        assert!(snapshot.tool_phase_ms >= 4_900 && snapshot.tool_phase_ms <= 5_100);
    }

    /// The final-answer gap lands in neither bucket: a completed step's
    /// snapshot does not grow Tools, and an open step is never fabricated.
    #[test]
    fn final_answer_gap_lands_in_neither_bucket() {
        let recorder = TurnPerformanceRecorder::default();
        let guard = recorder.begin_model_step();
        backdate_step_start(&recorder, 1_000);
        guard.complete(ModelStepOutcome::default());
        std::thread::sleep(std::time::Duration::from_millis(15));
        let snapshot = recorder.snapshot();
        assert_eq!(snapshot.rounds, 1);
        assert_eq!(snapshot.tool_phase_ms, 0);
    }
}
