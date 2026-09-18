//! Shared voice runtime: sentence chunker, audio playback, and the synthesis
//! worker thread that feeds the selected TTS engine while the LLM streams.
//!
//! Threading model:
//! - A dedicated playback thread owns the rodio `OutputStream` (it is !Send);
//!   an `OutputStreamHandle` is shared so any thread can open sinks against it.
//! - A dedicated synthesis thread owns the lazily-loaded local engines
//!   (Kokoro) and drains a job queue. Each job carries a generation number;
//!   `stop()` bumps the generation so stale jobs are dropped and the current
//!   sink is cleared. This keeps synthesis off the IPC threads entirely.

use crate::paths::CodeDwellerPaths;
use rodio::{buffer::SamplesBuffer, OutputStream, OutputStreamHandle, Sink};
use serde::Serialize;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    mpsc::{self, Sender},
    Arc, Mutex, OnceLock,
};
use std::time::Duration;
use tauri::{AppHandle, Emitter};

/// Emitted once the speaker actually falls silent for a turn — the sink has
/// drained, no synthesis jobs remain, and (for streamed chat) the stream has
/// ended. This is the real "audio finished" signal that replaces the old
/// frontend character-count estimate: the UI clears its speaking/stop state
/// when it fires, so the icon timing tracks the audio tail instead of drifting.
pub const TTS_PLAYBACK_FINISHED_EVENT: &str = "tts-playback-finished";

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct TtsPlaybackFinished {
    generation: u64,
}

// Ported verbatim from the proven `omnivoice_worker.py::_chunk_text` tuning:
// the first chunk must be long enough to not sound like a fragment, later
// chunks are capped so a run-on paragraph still streams.
const FIRST_MIN: usize = 45;
const LATER_MAX: usize = 260;
const FIRST_FALLBACK: usize = 220;

/// Incremental port of the Python sentence chunker. `push` accepts streaming
/// text deltas and returns every chunk that became complete; `finish` flushes
/// whatever is left. Batch behaviour (`chunk_text`) matches the Python
/// function output-for-output.
#[derive(Debug, Default)]
pub struct SentenceChunker {
    buf: Vec<char>,
    first_done: bool,
}

impl SentenceChunker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, delta: &str) -> Vec<String> {
        self.buf.extend(delta.chars());
        self.drain_ready()
    }

    pub fn finish(&mut self) -> Vec<String> {
        let mut chunks = self.drain_ready();
        let rest: String = self.buf.iter().collect::<String>().trim().to_string();
        self.buf.clear();
        if !rest.is_empty() {
            chunks.push(rest);
        }
        chunks
    }

    fn drain_ready(&mut self) -> Vec<String> {
        let mut chunks = Vec::new();
        loop {
            if self.buf.is_empty() {
                break;
            }
            let min = if self.first_done { 1 } else { FIRST_MIN };
            if let Some(cut) = find_sentence_break(&self.buf) {
                if cut >= min {
                    self.emit(cut, &mut chunks);
                    continue;
                }
            }
            let limit = if self.first_done {
                LATER_MAX
            } else {
                FIRST_FALLBACK
            };
            if self.buf.len() >= limit {
                // Cut at the last space before the cap, like Python's rfind.
                let cut = self.buf[..limit]
                    .iter()
                    .rposition(|c| *c == ' ')
                    .unwrap_or(limit);
                self.emit(cut.max(1), &mut chunks);
                continue;
            }
            break;
        }
        chunks
    }

    fn emit(&mut self, cut: usize, chunks: &mut Vec<String>) {
        let piece: String = self.buf[..cut]
            .iter()
            .collect::<String>()
            .trim()
            .to_string();
        let rest: Vec<char> = self.buf[cut..].to_vec();
        let skip = rest.iter().take_while(|c| c.is_whitespace()).count();
        self.buf = rest[skip..].to_vec();
        if !piece.is_empty() {
            chunks.push(piece);
            self.first_done = true;
        }
    }
}

/// Equivalent of Python's `_BREAK_RE.search(buf)` returning `m.end()`:
/// a sentence terminator, optional closing quotes/brackets, then at least one
/// whitespace char (the whole whitespace run is consumed).
fn find_sentence_break(buf: &[char]) -> Option<usize> {
    let mut i = 0;
    while i < buf.len() {
        if matches!(buf[i], '.' | '!' | '?') {
            let mut j = i + 1;
            while j < buf.len() && matches!(buf[j], '"' | '\'' | ')' | ']') {
                j += 1;
            }
            let ws_start = j;
            while j < buf.len() && buf[j].is_whitespace() {
                j += 1;
            }
            if j > ws_start {
                return Some(j);
            }
        }
        i += 1;
    }
    None
}

/// Batch chunking, parity with `_chunk_text(text)`.
pub fn chunk_text(text: &str) -> Vec<String> {
    let mut chunker = SentenceChunker::new();
    let mut chunks = chunker.push(text.trim());
    chunks.extend(chunker.finish());
    chunks
}

/// Strip markdown so a TTS engine speaks the words, not the symbols. Kokoro
/// (and every other engine) does grapheme-to-phoneme on whatever it's handed,
/// so raw `**bold**` is read as "asterisk asterisk". This removes formatting
/// markers and summarizes fenced code blocks as a short spoken placeholder
/// rather than reading source aloud.
///
/// Stateless by design: on full text it pairs code fences correctly; on a
/// single streaming chunk it degrades gracefully (an unpaired fence segment is
/// still summarized instead of spoken). Applied to every chunk that reaches an
/// engine, and to the whole reply on the bridge voice-note path.
pub fn sanitize_for_speech(text: &str) -> String {
    // 1. Fenced code: split on ``` and replace the odd (inside-fence) segments
    //    with a spoken placeholder. Correct for matched pairs; an unmatched
    //    trailing fence (streaming) still collapses to the placeholder.
    let mut out = String::with_capacity(text.len());
    for (index, segment) in text.split("```").enumerate() {
        if index % 2 == 1 {
            out.push_str(" code block. ");
        } else {
            out.push_str(segment);
        }
    }

    // 2. Line-level block markers: headers, blockquotes, list bullets, and
    //    horizontal rules. Rebuild line by line so leading markers are dropped
    //    without touching mid-line text.
    let mut cleaned_lines = Vec::new();
    for raw_line in out.split('\n') {
        let trimmed = raw_line.trim();
        // Horizontal rule (---, ***, ___) → drop entirely.
        if trimmed.len() >= 3
            && (trimmed.chars().all(|c| c == '-')
                || trimmed.chars().all(|c| c == '*')
                || trimmed.chars().all(|c| c == '_'))
        {
            continue;
        }
        let mut line = trimmed;
        // Leading blockquote / header markers.
        line = line.trim_start_matches('>').trim_start();
        line = line.trim_start_matches('#').trim_start();
        // Leading unordered list marker ("- ", "* ", "+ ").
        if let Some(rest) = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .or_else(|| line.strip_prefix("+ "))
        {
            line = rest.trim_start();
        } else if let Some(rest) = strip_ordered_list_marker(line) {
            // Leading ordered list marker ("1. ", "2) ", …).
            line = rest.trim_start();
        }
        cleaned_lines.push(line.to_string());
    }
    let joined = cleaned_lines.join(" ");

    // 3. Inline spans: images/links collapse to their label; emphasis and
    //    inline-code markers are dropped.
    let delinked = collapse_links(&joined);
    let mut result = String::with_capacity(delinked.len());
    for ch in delinked.chars() {
        match ch {
            '*' | '`' | '~' => continue, // bold/italic/strikethrough/inline-code markers
            _ => result.push(ch),
        }
    }

    // 4. Collapse whitespace runs so dropped markers don't leave gaps.
    result.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `[label](url)` and `![alt](url)` → `label` / `alt`. Anything malformed is
/// passed through unchanged.
fn collapse_links(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        // Optional leading '!' for images.
        let bracket = if chars[i] == '!' && i + 1 < chars.len() && chars[i + 1] == '[' {
            i + 1
        } else if chars[i] == '[' {
            i
        } else {
            out.push(chars[i]);
            i += 1;
            continue;
        };
        // Find matching ']' then require "(...)".
        if let Some(close) = (bracket + 1..chars.len()).find(|&j| chars[j] == ']') {
            if close + 1 < chars.len() && chars[close + 1] == '(' {
                if let Some(paren) = (close + 2..chars.len()).find(|&j| chars[j] == ')') {
                    out.extend(&chars[bracket + 1..close]); // the label/alt text
                    i = paren + 1;
                    continue;
                }
            }
        }
        // Not a well-formed link; emit the original char and move on.
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Strip a leading ordered-list marker like "12. " or "3) ". Returns the rest
/// of the line when present.
fn strip_ordered_list_marker(line: &str) -> Option<&str> {
    let digits: String = line.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let rest = &line[digits.len()..];
    let rest = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')'))?;
    rest.strip_prefix(' ')
}

// ---------------------------------------------------------------------------
// Playback
// ---------------------------------------------------------------------------

pub struct AudioOut {
    handle: OutputStreamHandle,
    sink: Mutex<Option<Sink>>,
}

impl AudioOut {
    /// Start (once) the thread that owns the OutputStream and hand back a
    /// shared handle. Fails when no audio output device exists.
    pub fn shared() -> Result<&'static Arc<AudioOut>, String> {
        static AUDIO: OnceLock<Result<Arc<AudioOut>, String>> = OnceLock::new();
        AUDIO
            .get_or_init(|| {
                let (tx, rx) = mpsc::channel::<Result<OutputStreamHandle, String>>();
                std::thread::Builder::new()
                    .name("voice-audio-out".into())
                    .spawn(move || {
                        match OutputStream::try_default() {
                            Ok((stream, handle)) => {
                                let _ = tx.send(Ok(handle));
                                // Keep the stream alive for the app lifetime.
                                let _stream = stream;
                                loop {
                                    std::thread::park();
                                }
                            }
                            Err(error) => {
                                let _ = tx.send(Err(format!("audio output unavailable: {error}")));
                            }
                        }
                    })
                    .map_err(|error| format!("audio thread spawn failed: {error}"))?;
                let handle = rx
                    .recv()
                    .map_err(|_| "audio thread exited before ready".to_string())??;
                Ok(Arc::new(AudioOut {
                    handle,
                    sink: Mutex::new(None),
                }))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Append a mono f32 buffer to the playback queue, creating the sink on
    /// first use. Sinks are recreated after `stop()` because a stopped rodio
    /// sink discards subsequent appends.
    pub fn play(&self, sample_rate: u32, samples: Vec<f32>) -> Result<(), String> {
        if samples.is_empty() {
            return Ok(());
        }
        let mut guard = self.sink.lock().map_err(|_| "audio sink poisoned")?;
        if guard.is_none() {
            let sink = Sink::try_new(&self.handle)
                .map_err(|error| format!("audio sink open failed: {error}"))?;
            *guard = Some(sink);
        }
        if let Some(sink) = guard.as_ref() {
            sink.append(SamplesBuffer::new(1, sample_rate, samples));
        }
        Ok(())
    }

    pub fn stop(&self) {
        if let Ok(mut guard) = self.sink.lock() {
            if let Some(sink) = guard.take() {
                sink.stop();
            }
        }
    }

    /// Whether queued audio is still playing. Read by the playback watcher to
    /// detect the falling edge (sink drained) and by tests/diagnostics.
    pub fn is_active(&self) -> bool {
        self.sink
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|sink| !sink.empty()))
            .unwrap_or(false)
    }
}

// ---------------------------------------------------------------------------
// Synthesis worker
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SynthEngine {
    Kokoro,
    Omnivoice,
    GptRealtime,
}

pub struct SynthJob {
    pub generation: u64,
    pub engine: SynthEngine,
    pub text: String,
    pub paths: CodeDwellerPaths,
    pub speed: f32,
    pub voice: String,
}

pub struct VoiceRuntime {
    pub generation: AtomicU64,
    synth_tx: Mutex<Option<Sender<SynthJob>>>,
    pub parakeet: Mutex<Option<sherpa_onnx::OfflineRecognizer>>,
    /// Last synthesis error surfaced back to state queries; the synth thread
    /// runs detached so command results cannot carry its failures directly.
    pub last_synth_error: Mutex<Option<String>>,
    pub synth_status: Mutex<Option<String>>,
    /// Synthesis jobs enqueued but not yet appended to the sink. Combined with
    /// `is_active()` (sink not drained) and `stream_active` this tells the
    /// playback watcher whether audio is still outstanding for the turn.
    pending_audio: AtomicUsize,
    /// True between `tts_stream_begin` and `tts_stream_end`: the LLM is still
    /// streaming a chat reply, so a momentary gap between sentence chunks must
    /// not be mistaken for the end of playback.
    stream_active: AtomicBool,
    /// App handle for emitting `tts-playback-finished`; set once at startup.
    app: OnceLock<AppHandle>,
    /// The playback watcher thread, kept so enqueue/begin can unpark it.
    watcher: OnceLock<std::thread::Thread>,
}

impl Default for VoiceRuntime {
    fn default() -> Self {
        Self {
            generation: AtomicU64::new(0),
            synth_tx: Mutex::new(None),
            parakeet: Mutex::new(None),
            last_synth_error: Mutex::new(None),
            synth_status: Mutex::new(None),
            pending_audio: AtomicUsize::new(0),
            stream_active: AtomicBool::new(false),
            app: OnceLock::new(),
            watcher: OnceLock::new(),
        }
    }
}

impl VoiceRuntime {
    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Wire the app handle and start the playback watcher (idempotent). Called
    /// once at startup so `tts-playback-finished` can be emitted.
    pub fn set_app_handle(&self, app: AppHandle) {
        let _ = self.app.set(app);
        self.ensure_watcher();
    }

    /// Mark whether a streamed chat reply is in flight. While active, gaps
    /// between sentence chunks don't count as "playback finished".
    pub fn set_stream_active(&self, active: bool) {
        self.stream_active.store(active, Ordering::SeqCst);
        if active {
            self.wake_watcher();
        }
    }

    fn ensure_watcher(&self) {
        if self.watcher.get().is_some() {
            return;
        }
        let ptr = RuntimePtr(self as *const VoiceRuntime);
        if let Ok(handle) = std::thread::Builder::new()
            .name("voice-playback-watch".into())
            .spawn(move || playback_watch_loop(ptr))
        {
            // Keep only the Thread handle for unparking; the JoinHandle is
            // dropped so the watcher runs detached for the app lifetime.
            let _ = self.watcher.set(handle.thread().clone());
        }
    }

    fn wake_watcher(&self) {
        if let Some(thread) = self.watcher.get() {
            thread.unpark();
        }
    }

    /// Cancel queued + playing speech.
    pub fn stop_speech(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.stream_active.store(false, Ordering::SeqCst);
        if let Ok(audio) = AudioOut::shared() {
            audio.stop();
        }
        // Wake the watcher so it observes the falling edge promptly and emits
        // the finished event (the frontend stop button clears optimistically,
        // but the event keeps any other listener honest).
        self.wake_watcher();
    }

    pub fn enqueue(&self, job: SynthJob) -> Result<(), String> {
        let mut guard = self.synth_tx.lock().map_err(|_| "synth queue poisoned")?;
        if guard.is_none() {
            *guard = Some(spawn_synth_thread(
                Arc::new(GenerationGate {
                    generation: &self.generation as *const AtomicU64,
                }),
                self as *const VoiceRuntime,
            )?);
        }
        // Count the job as outstanding audio before it reaches the synth thread
        // so the watcher never sees a false "idle" between enqueue and synthesis.
        self.pending_audio.fetch_add(1, Ordering::SeqCst);
        self.wake_watcher();
        self.record_synth_status(Some(format!("Queued preview for {:?}.", job.engine)));
        let sent = guard
            .as_ref()
            .expect("synth sender present")
            .send(job)
            .is_ok();
        if !sent {
            // The job never reaches the synth loop, so balance the counter here.
            self.pending_audio.fetch_sub(1, Ordering::SeqCst);
            return Err("synthesis thread is not running".to_string());
        }
        Ok(())
    }

    pub fn record_synth_error(&self, message: Option<String>) {
        if let Ok(mut guard) = self.last_synth_error.lock() {
            *guard = message;
        }
    }

    pub fn record_synth_status(&self, message: Option<String>) {
        if let Ok(mut guard) = self.synth_status.lock() {
            *guard = message;
        }
    }

    pub fn take_synth_error(&self) -> Option<String> {
        self.last_synth_error
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
    }

    pub fn synth_status(&self) -> Option<String> {
        self.synth_status
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }
}

/// The runtime lives in tauri managed state for the whole app lifetime, so
/// handing raw pointers to the synth thread is sound; the wrapper keeps the
/// unsafe dereference in one place.
struct GenerationGate {
    generation: *const AtomicU64,
}
unsafe impl Send for GenerationGate {}
unsafe impl Sync for GenerationGate {}

impl GenerationGate {
    fn current(&self) -> u64 {
        unsafe { (*self.generation).load(Ordering::SeqCst) }
    }
}

struct RuntimePtr(*const VoiceRuntime);
unsafe impl Send for RuntimePtr {}

/// Watches for the moment speech falls silent and emits `tts-playback-finished`.
///
/// A turn is "occupied" while any of these hold: the chat stream is still open
/// (`stream_active`), synthesis jobs remain (`pending_audio > 0`), or the sink
/// still has audio (`is_active`). On the falling edge — occupied → idle — the
/// event fires once with the current generation, then the thread parks until
/// the next `enqueue`/`stream_begin`/`stop` unparks it. Polling only runs while
/// audio is actually outstanding, so the idle cost is a parked thread.
fn playback_watch_loop(ptr: RuntimePtr) {
    let mut was_occupied = false;
    loop {
        // SAFETY: VoiceRuntime is app-lifetime tauri managed state.
        let runtime = unsafe { &*ptr.0 };
        let occupied = runtime.stream_active.load(Ordering::SeqCst)
            || runtime.pending_audio.load(Ordering::SeqCst) > 0
            || AudioOut::shared()
                .map(|audio| audio.is_active())
                .unwrap_or(false);
        if occupied {
            was_occupied = true;
            std::thread::sleep(Duration::from_millis(120));
            continue;
        }
        if was_occupied {
            was_occupied = false;
            if let Some(app) = runtime.app.get() {
                let _ = app.emit(
                    TTS_PLAYBACK_FINISHED_EVENT,
                    TtsPlaybackFinished {
                        generation: runtime.current_generation(),
                    },
                );
            }
        }
        std::thread::park();
    }
}

fn spawn_synth_thread(
    gate: Arc<GenerationGate>,
    runtime: *const VoiceRuntime,
) -> Result<Sender<SynthJob>, String> {
    let (tx, rx) = mpsc::channel::<SynthJob>();
    let runtime_ptr = RuntimePtr(runtime);
    std::thread::Builder::new()
        .name("voice-synth".into())
        .spawn(move || {
            let runtime_ptr = runtime_ptr;
            let mut kokoro: Option<sherpa_onnx::OfflineTts> = None;
            while let Ok(job) = rx.recv() {
                // SAFETY: the runtime is app-lifetime managed state (same as the
                // generation gate). Every received job decrements `pending_audio`
                // exactly once — including stale jobs skipped below — so the
                // counter stays balanced against `enqueue`'s increment.
                let runtime = unsafe { &*runtime_ptr.0 };
                if job.generation != gate.current() {
                    runtime.pending_audio.fetch_sub(1, Ordering::SeqCst);
                    continue;
                }
                runtime.record_synth_error(None);
                runtime.record_synth_status(Some(format!("Synthesizing with {:?}...", job.engine)));
                let result = run_synth_job(&job, &mut kokoro, &gate);
                match result {
                    Ok(()) => runtime
                        .record_synth_status(Some(format!("Finished {:?} preview.", job.engine))),
                    Err(message) => {
                        runtime.record_synth_error(Some(message.clone()));
                        runtime
                            .record_synth_status(Some(format!("{:?} preview failed.", job.engine)));
                    }
                }
                // The samples are now appended to the sink (or the job failed);
                // either way this job is no longer outstanding synthesis. The
                // sink's own drain — observed via `is_active()` — is what keeps
                // the watcher "occupied" until the audio actually plays out.
                runtime.pending_audio.fetch_sub(1, Ordering::SeqCst);
            }
        })
        .map_err(|error| format!("synth thread spawn failed: {error}"))?;
    Ok(tx)
}

fn run_synth_job(
    job: &SynthJob,
    kokoro: &mut Option<sherpa_onnx::OfflineTts>,
    gate: &GenerationGate,
) -> Result<(), String> {
    let audio = AudioOut::shared()?.clone();
    match job.engine {
        SynthEngine::Kokoro => {
            let tts = ensure_kokoro(kokoro, &job.paths)?;
            let sid = kokoro_speaker_id(&job.voice);
            let (sample_rate, samples) = kokoro_generate(tts, &job.text, sid, job.speed)?;
            if job.generation != gate.current() {
                return Ok(());
            }
            audio.play(sample_rate, samples)
        }
        SynthEngine::Omnivoice => crate::omnivoice_sidecar::synthesize_streaming(
            &job.paths,
            &job.text,
            job.speed,
            |sample_rate, frame| {
                if job.generation != gate.current() {
                    return Err("cancelled".to_string());
                }
                audio.play(sample_rate, frame)
            },
        ),
        SynthEngine::GptRealtime => {
            let (sample_rate, samples) = crate::realtime_voice::synthesize(&job.text, &job.voice)?;
            if job.generation != gate.current() {
                return Ok(());
            }
            audio.play(sample_rate, samples)
        }
    }
}

fn ensure_kokoro<'a>(
    slot: &'a mut Option<sherpa_onnx::OfflineTts>,
    paths: &CodeDwellerPaths,
) -> Result<&'a mut sherpa_onnx::OfflineTts, String> {
    if slot.is_none() {
        let files = crate::voice_models::kokoro_files(paths)
            .ok_or_else(|| "Kokoro model files are not installed".to_string())?;
        let mut config = sherpa_onnx::OfflineTtsConfig::default();
        config.model.kokoro = sherpa_onnx::OfflineTtsKokoroModelConfig {
            model: Some(files.model.to_string_lossy().to_string()),
            voices: Some(files.voices.to_string_lossy().to_string()),
            tokens: Some(files.tokens.to_string_lossy().to_string()),
            data_dir: Some(files.data_dir.to_string_lossy().to_string()),
            // `dict_dir`, `lexicon` and `lang` are legitimately absent for some
            // bundles. They are passed as (possibly empty) strings rather than
            // `None` because that is what the previous binding handed the C
            // API -- `None` becomes a null pointer, a different input.
            dict_dir: Some(files.dict_dir.to_string_lossy().to_string()),
            lexicon: Some(files.lexicon.clone()),
            lang: Some(String::new()),
            length_scale: 1.0,
        };
        config.model.num_threads = 1;
        config.model.provider = Some("cpu".to_string());
        // The previous binding returned an engine unconditionally and only
        // failed later, at the first synthesis; a rejected config is caught
        // here instead.
        *slot = Some(sherpa_onnx::OfflineTts::create(&config).ok_or_else(|| {
            "load Kokoro engine: sherpa-onnx rejected the model configuration".to_string()
        })?);
    }
    Ok(slot.as_mut().expect("kokoro engine present"))
}

/// One Kokoro generation, shared by the playback queue and the voice-note
/// path. `silence_scale` is pinned to the engine-level `0.0` the previous
/// binding used rather than `GenerationConfig`'s own `0.2` default, so
/// inter-sentence pacing is unchanged by the migration.
fn kokoro_generate(
    tts: &sherpa_onnx::OfflineTts,
    text: &str,
    sid: i32,
    speed: f32,
) -> Result<(u32, Vec<f32>), String> {
    let config = sherpa_onnx::GenerationConfig {
        sid,
        speed,
        silence_scale: 0.0,
        ..Default::default()
    };
    let generated = tts
        .generate_with_config(text, &config, None::<fn(&[f32], f32) -> bool>)
        .ok_or_else(|| "kokoro synthesis failed".to_string())?;
    Ok((
        generated.sample_rate() as u32,
        generated.samples().to_vec(),
    ))
}

/// One-shot Kokoro synthesis to raw samples, independent of the playback
/// queue — used for messaging voice notes where the audio is written to a
/// file instead of the speakers. Keeps its own engine slot so bridge sends
/// never contend with live speech synthesis.
pub(crate) fn kokoro_synthesize(
    paths: &CodeDwellerPaths,
    text: &str,
    voice: &str,
    speed: f32,
) -> Result<(u32, Vec<f32>), String> {
    static ENGINE: Mutex<Option<sherpa_onnx::OfflineTts>> = Mutex::new(None);
    let mut guard = ENGINE
        .lock()
        .map_err(|_| "kokoro voice-note slot poisoned".to_string())?;
    let tts = ensure_kokoro(&mut *guard, paths)?;
    kokoro_generate(tts, text, kokoro_speaker_id(voice), speed)
}

/// kokoro-multi-lang-v1_0 speaker ids: 0..52 (af_alloy .. zm_yunyang). Voice
/// strings are "kokoro-<n>"; anything unparseable falls back to speaker 0.
pub(crate) const KOKORO_MAX_SPEAKER_ID: i32 = 52;

fn kokoro_speaker_id(voice: &str) -> i32 {
    voice
        .rsplit('-')
        .next()
        .and_then(|raw| raw.parse::<i32>().ok())
        .filter(|sid| (0..=KOKORO_MAX_SPEAKER_ID).contains(sid))
        .unwrap_or(0)
}

/// Decode base64 PCM16 mono into f32 samples for the recognizer.
pub fn decode_pcm16_base64(audio_base64: &str) -> Result<Vec<f32>, String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(audio_base64.trim())
        .map_err(|error| format!("audio payload is not valid base64: {error}"))?;
    if bytes.len() % 2 != 0 {
        return Err("audio payload is not 16-bit PCM (odd byte count)".to_string());
    }
    Ok(bytes
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Parity cases derived by running omnivoice_worker.py::_chunk_text.
    #[test]
    fn batch_chunking_matches_python_reference() {
        // Single short text with no qualifying first break stays whole.
        assert_eq!(chunk_text("Hi. How are you?"), vec!["Hi. How are you?"]);

        // First sentence long enough to emit at its boundary, remainder splits
        // per sentence, trailing piece without whitespace flushes at the end.
        let text =
            "Hello there my friend, this is a long first sentence for you. Second one here. Third.";
        assert_eq!(
            chunk_text(text),
            vec![
                "Hello there my friend, this is a long first sentence for you.",
                "Second one here.",
                "Third.",
            ]
        );

        // Quote/bracket suffixes participate in the break.
        let quoted = "\"This first sentence is definitely long enough to emit!\" And then more text follows here.";
        assert_eq!(
            chunk_text(quoted),
            vec![
                "\"This first sentence is definitely long enough to emit!\"",
                "And then more text follows here.",
            ]
        );

        // Run-on text without punctuation falls back to the length caps.
        let word = "word ";
        let run_on = word.repeat(100); // 500 chars, no sentence breaks
        let chunks = chunk_text(&run_on);
        assert!(chunks.len() >= 2);
        assert!(chunks[0].chars().count() <= FIRST_FALLBACK);
        for later in &chunks[1..] {
            assert!(later.chars().count() <= LATER_MAX);
        }
        assert_eq!(chunks.join(" "), run_on.trim());

        assert!(chunk_text("   ").is_empty());
    }

    #[test]
    fn incremental_chunking_emits_as_boundaries_arrive() {
        let mut chunker = SentenceChunker::new();
        assert!(chunker
            .push("Hello there my friend, this is a long first ")
            .is_empty());
        let first = chunker.push("sentence for you. And now the reply keeps ");
        assert_eq!(
            first,
            vec!["Hello there my friend, this is a long first sentence for you."]
        );
        let second = chunker.push("going. More");
        assert_eq!(second, vec!["And now the reply keeps going."]);
        assert_eq!(chunker.finish(), vec!["More"]);
        assert!(chunker.finish().is_empty());
    }

    #[test]
    fn decode_pcm16_round_trips() {
        use base64::Engine as _;
        let samples: Vec<i16> = vec![0, 16384, -16384, 32767, -32768];
        let mut bytes = Vec::new();
        for sample in &samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let decoded = decode_pcm16_base64(&encoded).unwrap();
        assert_eq!(decoded.len(), samples.len());
        assert!((decoded[1] - 0.5).abs() < 0.001);
        assert!(decode_pcm16_base64("not-base64!!").is_err());
    }

    #[test]
    fn kokoro_speaker_ids_parse_with_fallback() {
        assert_eq!(kokoro_speaker_id("kokoro-3"), 3);
        assert_eq!(kokoro_speaker_id("kokoro-52"), 52);
        assert_eq!(kokoro_speaker_id("kokoro-default"), 0);
        assert_eq!(kokoro_speaker_id("kokoro-99"), 0);
    }

    #[test]
    fn speech_sanitizer_strips_inline_markdown() {
        assert_eq!(sanitize_for_speech("**Code Dweller**"), "Code Dweller");
        assert_eq!(
            sanitize_for_speech("Use `cargo check` now"),
            "Use cargo check now"
        );
        assert_eq!(
            sanitize_for_speech("_emphasis_ and ~~strike~~"),
            "_emphasis_ and strike"
        );
    }

    #[test]
    fn speech_sanitizer_collapses_links_and_headers() {
        assert_eq!(
            sanitize_for_speech("See [the docs](https://example.com/x) here"),
            "See the docs here"
        );
        assert_eq!(
            sanitize_for_speech("# Heading\nBody text"),
            "Heading Body text"
        );
        assert_eq!(
            sanitize_for_speech("- first\n- second\n1. third"),
            "first second third"
        );
        // Image alt text is kept, url dropped.
        assert_eq!(sanitize_for_speech("![a cat](cat.png)"), "a cat");
    }

    #[test]
    fn speech_sanitizer_summarizes_fenced_code() {
        assert_eq!(
            sanitize_for_speech("Here:\n```python\ndef foo():\n    return 1\n```\nDone."),
            "Here: code block. Done."
        );
        // Unmatched fence (streaming chunk) still collapses instead of speaking source.
        assert_eq!(
            sanitize_for_speech("intro ```rust\nfn main() {"),
            "intro code block."
        );
    }

    #[test]
    fn speech_sanitizer_preserves_plain_text() {
        let plain = "Just a normal sentence, nothing special.";
        assert_eq!(sanitize_for_speech(plain), plain);
        // A bare parenthetical is not a link and passes through.
        assert_eq!(sanitize_for_speech("done (finally)"), "done (finally)");
    }
}
