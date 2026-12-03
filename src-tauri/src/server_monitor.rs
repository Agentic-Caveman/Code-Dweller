use serde::Serialize;
use std::{collections::{BTreeMap, VecDeque}, sync::{Arc, Mutex}};

// Display history only: these bounds never constrain the native server or
// inference. Keep a recent failed/ejected process available after its pool entry
// disappears, without retaining every process ever started in memory.
const HISTORY_BYTES: usize = 2 * 1024 * 1024;
const FINISHED_HISTORY: usize = 8;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MonitorServer {
    server_id: String,
    capture_id: u64,
    model_id: String,
    pid: u32,
    status: String,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct NativeMeasurements {
    prefill_tps: Option<f64>,
    prefill_source: Option<String>,
    decode_tps: Option<f64>,
    decode_source: Option<String>,
    context: Option<u64>,
    layer_split: Option<String>,
    pipeline: Option<String>,
    load_mode: Option<String>,
    offloaded_layers: Option<String>,
}

fn finite_rate(text: &str) -> Option<f64> {
    let rate = text.trim().parse::<f64>().ok()?;
    (rate.is_finite() && rate >= 0.0).then_some(rate)
}

impl NativeMeasurements {
    fn observe(&mut self, line: &str) {
        // These are the native llama-server timing lines, not calculated
        // estimates. Keep the source so concurrent slots are distinguishable.
        if line.contains("print_timing:") {
            if let Some((before, _)) = line.split_once(" tokens per second") {
                if let Some(rate) = before.split_whitespace().last().and_then(finite_rate) {
                    if line.contains("prompt eval time =") {
                        self.prefill_tps = Some(rate);
                        self.prefill_source = Some(line.into());
                    } else if line.contains("eval time =") {
                        self.decode_tps = Some(rate);
                        self.decode_source = Some(line.into());
                    }
                }
            } else if let Some((_, tail)) = line.split_once("tg =") {
                if let Some(rate) = tail.split_whitespace().next().and_then(finite_rate) {
                    self.decode_tps = Some(rate);
                    self.decode_source = Some(line.into());
                }
            }
        }
        if let Some((_, tail)) = line.split_once("llama_context:") {
            if let Some((name, value)) = tail.split_once('=') {
                if name.trim() == "n_ctx" && self.context.is_none() {
                    self.context = value.trim().parse().ok();
                }
            }
        }
        if let Some((_, value)) = line.split_once("actual layer split:") {
            self.layer_split = Some(value.trim().into());
        }
        if let Some((_, value)) = line.split_once("actual pipeline parallelism:") {
            self.pipeline = value.split_whitespace().next().map(str::to_owned);
        }
        if line.contains("load_tensors:") {
            if let Some((_, value)) = line.split_once("load_mode = ") {
                self.load_mode = value.split(')').next().map(str::trim).map(str::to_owned);
            }
            if let Some((_, value)) = line.split_once("offloaded ") {
                if let Some((layers, _)) = value.split_once(" layers to GPU") {
                    self.offloaded_layers = Some(layers.trim().into());
                }
            }
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct MonitorLine {
    seq: u64,
    text: String,
}

pub(crate) struct Capture {
    server: MonitorServer,
    measurements: NativeMeasurements,
    lines: VecDeque<MonitorLine>,
    bytes: usize,
    last_seq: u64,
    dropped_lines: u64,
    ended: bool,
}

impl Capture {
    pub(crate) fn record(&mut self, stream: &str, line: &str) {
        // Preserve native console output for local diagnostics.
        self.measurements.observe(line);
        let text = format!("[llama-server {stream}] {line}");
        self.last_seq += 1;
        self.bytes += text.len();
        self.lines.push_back(MonitorLine { seq: self.last_seq, text });
        while self.bytes > HISTORY_BYTES && self.lines.len() > 1 {
            if let Some(line) = self.lines.pop_front() {
                self.bytes -= line.text.len();
                self.dropped_lines += 1;
            }
        }
    }

    pub(crate) fn finish(&mut self, message: &str) {
        if self.ended { return; }
        self.record("monitor", message);
        self.server.status = "Capture ended".into();
        self.ended = true;
    }
}

#[derive(Default)]
struct Registry {
    next_id: u64,
    captures: BTreeMap<String, Arc<Mutex<Capture>>>,
}

#[derive(Default)]
pub(crate) struct ServerMonitorState(Mutex<Registry>);

impl ServerMonitorState {
    pub(crate) fn start(&self, server_id: &str, model_id: &str, pid: u32) -> Arc<Mutex<Capture>> {
        let mut registry = self.0.lock().unwrap();
        let mut finished = registry.captures.iter().filter_map(|(id, capture)| {
            let capture = capture.lock().unwrap();
            capture.ended.then(|| (capture.server.capture_id, id.clone()))
        }).collect::<Vec<_>>();
        finished.sort();
        let excess = finished.len().saturating_sub(FINISHED_HISTORY);
        for (_, id) in finished.into_iter().take(excess) { registry.captures.remove(&id); }
        registry.next_id += 1;
        let capture = Arc::new(Mutex::new(Capture {
            server: MonitorServer { server_id: server_id.into(), capture_id: registry.next_id, model_id: model_id.into(), pid, status: "Loading".into() },
            measurements: NativeMeasurements::default(), lines: VecDeque::new(), bytes: 0, last_seq: 0, dropped_lines: 0, ended: false,
        }));
        registry.captures.insert(server_id.into(), capture.clone());
        capture
    }

    pub(crate) fn ready(&self, server_id: &str, pid: u32) {
        let registry = self.0.lock().unwrap();
        if let Some(capture) = registry.captures.get(server_id) {
            let mut capture = capture.lock().unwrap();
            if capture.server.pid == pid && !capture.ended { capture.server.status = "Ready".into(); }
        }
    }

    fn snapshot(&self, server_id: Option<&str>, capture_id: Option<u64>, after: Option<u64>) -> MonitorSnapshot {
        let registry = self.0.lock().unwrap();
        let mut servers = registry.captures.values().map(|capture| capture.lock().unwrap().server.clone()).collect::<Vec<_>>();
        // Prefer the newest running/loading server, then the newest failure.
        servers.sort_by_key(|server| (server.status == "Capture ended", std::cmp::Reverse(server.capture_id)));
        let selected = server_id.and_then(|id| registry.captures.get(id)).or_else(|| servers.first().and_then(|server| registry.captures.get(&server.server_id)));
        let Some(selected) = selected else {
            return MonitorSnapshot { servers, selected: None, measurements: NativeMeasurements::default(), lines: vec![], reset: true, last_seq: 0, dropped_lines: 0 };
        };
        let capture = selected.lock().unwrap();
        let first = capture.lines.front().map(|line| line.seq).unwrap_or(1);
        let reset = capture_id != Some(capture.server.capture_id) || after.is_none_or(|seq| seq.saturating_add(1) < first || seq > capture.last_seq);
        // On every poll trim the frontend to the retained history too; no
        // retransmission of the full console while output is unchanged.
        let lines = capture.lines.iter().filter(|line| reset || line.seq > after.unwrap_or(0)).cloned().collect();
        MonitorSnapshot { servers, selected: Some(capture.server.clone()), measurements: capture.measurements.clone(), lines, reset, last_seq: capture.last_seq, dropped_lines: capture.dropped_lines }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MonitorSnapshot {
    servers: Vec<MonitorServer>,
    selected: Option<MonitorServer>,
    measurements: NativeMeasurements,
    lines: Vec<MonitorLine>,
    reset: bool,
    last_seq: u64,
    dropped_lines: u64,
}

#[tauri::command]
pub(crate) fn llama_monitor_snapshot(state: tauri::State<'_, ServerMonitorState>, server_id: Option<String>, capture_id: Option<u64>, after: Option<u64>) -> MonitorSnapshot {
    state.snapshot(server_id.as_deref(), capture_id, after)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_capture_replays_native_timings_and_isolates_server_restarts() {
        let state = ServerMonitorState::default();
        let first = state.start("local-1", "Inkling", 10);
        {
            let mut capture = first.lock().unwrap();
            capture.record("stderr", "0.02.241.602 I load_tensors: actual layer split: total=25 CPU=0 CUDA0=15 CUDA1=10");
            capture.record("stderr", "0.08.425.304 I llama_context: n_ctx                 = 131072");
            capture.record("stderr", "0.12.461.236 I slot print_timing: id  0 | task 0 | prompt eval time =     482.56 ms /   256 tokens (    1.89 ms per token,   530.50 tokens per second)");
            capture.record("stderr", "0.12.461.246 I slot print_timing: id  0 | task 0 |        eval time =     966.00 ms /    64 tokens (   15.33 ms per token,    65.22 tokens per second)");
        }
        state.ready("local-1", 10);
        let snapshot = state.snapshot(Some("local-1"), None, None);
        assert_eq!(snapshot.measurements.prefill_tps, Some(530.50));
        assert_eq!(snapshot.measurements.decode_tps, Some(65.22));
        assert_eq!(snapshot.measurements.context, Some(131072));
        assert_eq!(snapshot.measurements.layer_split.as_deref(), Some("total=25 CPU=0 CUDA0=15 CUDA1=10"));
        assert_eq!(snapshot.lines.len(), 4);
        let id = snapshot.selected.unwrap().capture_id;
        let native = "0.00.641.812 I print_info: EOS token             = 200006 '<|content_model_end_sampling|>'";
        first.lock().unwrap().record("stderr", native);
        let token_output = state.snapshot(Some("local-1"), Some(id), Some(snapshot.last_seq));
        assert_eq!(token_output.lines.len(), 1);
        assert_eq!(token_output.lines[0].text, format!("[llama-server stderr] {native}"));
        first.lock().unwrap().record("stdout", "0.15.787.062 I slot print_timing: id 0 | task 1 | n_gen = 378, tg = 62.55 t/s, tg_3s = 61.35 t/s");
        let delta = state.snapshot(Some("local-1"), Some(id), Some(token_output.last_seq));
        assert!(!delta.reset);
        assert_eq!(delta.lines.len(), 1);
        assert_eq!(delta.measurements.decode_tps, Some(62.55));
        let other = state.start("local-2", "Other", 11);
        other.lock().unwrap().record("stderr", "error: invalid argument: --pipeline-parallelism");
        other.lock().unwrap().finish("Exit code 1");
        assert!(state.snapshot(Some("local-2"), None, None).lines[0].text.contains("invalid argument"));
        assert_eq!(state.snapshot(Some("local-1"), Some(id), Some(delta.last_seq)).lines.len(), 0);
        let replacement = state.start("local-1", "Replacement", 12);
        first.lock().unwrap().finish("Old process ended");
        replacement.lock().unwrap().record("stderr", "new process");
        let snapshot = state.snapshot(Some("local-1"), Some(id), Some(delta.last_seq));
        assert!(snapshot.reset);
        assert_eq!(snapshot.lines.len(), 1);
        assert_eq!(snapshot.measurements.decode_tps, None);
        assert_eq!(snapshot.selected.unwrap().pid, 12);
    }
}
