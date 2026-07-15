"""Persistent OmniVoice worker for Code Dweller.

Runs inside the app-managed OmniVoice venv (provisioned under
data_root/voice/omnivoice/venv by the Integrations-tab Install flow).
Loads the OmniVoice model ONCE and keeps it warm, serving generation
requests over a tiny local HTTP endpoint; model weights are fetched on
first load via from_pretrained into HF_HOME (pinned by the launcher to
data_root/voice/omnivoice/hf so nothing leaks into the user profile).

Protocol (all local, 127.0.0.1):
  GET  /health   -> 200 "ok" once the model is loaded
  POST /generate -> JSON body in, raw float32 little-endian PCM out.
                    Response header X-Sample-Rate gives the rate (Hz).
  POST /stream   -> JSON body in, sentence-chunked audio out as repeated
                    [4-byte big-endian length][float32 PCM] frames,
                    terminated by a 0 length.

Request JSON fields (mirror omnivoice.cli.infer args; all optional except text):
  text, ref_audio, ref_text, language, num_step, guidance_scale, speed,
  duration, t_shift, denoise, postprocess_output

Launched by the Code Dweller backend (omnivoice_sidecar.rs); not meant to
be run by hand, though it can be:
  python omnivoice_worker.py --device cuda:0 --port 7862
"""

import argparse
import json
import re
import struct
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import numpy as np
import torch
from omnivoice.models.omnivoice import OmniVoice

# Set once at startup, read by the handler.
_MODEL = None
_SR = 24000
_LOCK = threading.Lock()  # one accelerator — serialize generations

# Sentence chunker. Split text at sentence boundaries so the FIRST sentence
# can be generated and start playing almost immediately, instead of waiting
# for the whole passage. The first chunk requires a minimum length so it
# isn't a tiny fragment; later chunks can be any size. Run-on text without
# punctuation falls back to a length cap.
_BREAK_RE = re.compile(r'[.!?]["\')\]]*\s+')


def _chunk_text(text, first_min=45, later_max=260, first_fallback=220):
    text = (text or "").strip()
    chunks = []
    buf = text
    first = True
    while buf:
        m = _BREAK_RE.search(buf)
        if m:
            cut = m.end()
            if cut >= (first_min if first else 1):
                piece = buf[:cut].strip()
                buf = buf[cut:].lstrip()
                if piece:
                    chunks.append(piece)
                    first = False
                continue
        limit = first_fallback if first else later_max
        if len(buf) >= limit:
            cut = buf.rfind(" ", 0, limit)
            if cut == -1:
                cut = limit
            piece = buf[:cut].strip()
            buf = buf[cut:].lstrip()
            if piece:
                chunks.append(piece)
                first = False
            continue
        break
    if buf.strip():
        chunks.append(buf.strip())
    return [c for c in chunks if c]


# Reusable voice-clone prompts, keyed by (ref_audio, ref_text). Encoding the
# reference audio is the dominant per-call cost; caching it means only the
# FIRST generation per reference pays it, and every sentence after is fast.
_PROMPT_CACHE = {}


def _get_voice_clone_prompt(params):
    ref_audio = params.get("ref_audio")
    if not ref_audio:
        return None
    key = (ref_audio, params.get("ref_text"))
    prompt = _PROMPT_CACHE.get(key)
    if prompt is None:
        with _LOCK:
            prompt = _MODEL.create_voice_clone_prompt(ref_audio, params.get("ref_text"))
        _PROMPT_CACHE[key] = prompt
        print(f"[omnivoice-worker] cached voice-clone prompt for {ref_audio}", flush=True)
    return prompt


def _gen_kwargs_from(params, text, prompt=None):
    gk = dict(
        text=text,
        language=params.get("language"),
        num_step=int(params.get("num_step", 32)),
        guidance_scale=float(params.get("guidance_scale", 2.0)),
        speed=float(params.get("speed", 1.0)),
        t_shift=float(params.get("t_shift", 0.1)),
        denoise=bool(params.get("denoise", True)),
        postprocess_output=bool(params.get("postprocess_output", True)),
    )
    if prompt is not None:
        gk["voice_clone_prompt"] = prompt  # overrides ref_audio/ref_text, skips re-encode
    else:
        gk["ref_audio"] = params.get("ref_audio")
        gk["ref_text"] = params.get("ref_text")
    duration = params.get("duration")
    if duration is not None and float(duration) > 0:
        gk["duration"] = float(duration)
    return gk


def _load_model(model_name: str, device: str):
    global _MODEL, _SR
    print(f"[omnivoice-worker] loading {model_name} on {device} ...", flush=True)
    dtype = torch.float16 if device.startswith("cuda") else torch.float32
    _MODEL = OmniVoice.from_pretrained(model_name, device_map=device, dtype=dtype)
    _SR = getattr(_MODEL, "sampling_rate", 24000)
    print(f"[omnivoice-worker] model loaded (sr={_SR}). Ready.", flush=True)


class _Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):  # silence default request logging
        pass

    def do_GET(self):
        if self.path == "/health":
            ready = _MODEL is not None
            self.send_response(200 if ready else 503)
            self.end_headers()
            self.wfile.write(b"ok" if ready else b"loading")
        else:
            self.send_response(404)
            self.end_headers()

    def do_POST(self):
        if self.path == "/generate":
            self._handle_generate()
        elif self.path == "/stream":
            self._handle_stream()
        else:
            self.send_response(404)
            self.end_headers()

    def _read_params(self):
        length = int(self.headers.get("Content-Length", 0))
        params = json.loads(self.rfile.read(length))
        if not params.get("text"):
            raise ValueError("No text provided")
        return params

    def _handle_generate(self):
        """Whole-clip generation: generate everything, return one blob."""
        try:
            params = self._read_params()
            prompt = _get_voice_clone_prompt(params)
            with _LOCK:
                audios = _MODEL.generate(**_gen_kwargs_from(params, params["text"], prompt))
            raw = np.asarray(audios[0], dtype=np.float32).tobytes()
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("X-Sample-Rate", str(_SR))
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
        except Exception as e:
            self._send_error(e)

    def _handle_stream(self):
        """Sentence-chunked streaming: split text, generate each sentence, and
        write its audio as soon as it's ready. Wire format:
        repeated [4-byte big-endian length][float32 PCM], terminated by a 0 length.
        """
        try:
            params = self._read_params()
            pieces = _chunk_text(params["text"]) or [params["text"]]
            prompt = _get_voice_clone_prompt(params)  # encode reference once, reuse per sentence
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("X-Sample-Rate", str(_SR))
            self.end_headers()
            for piece in pieces:
                with _LOCK:
                    audios = _MODEL.generate(**_gen_kwargs_from(params, piece, prompt))
                raw = np.asarray(audios[0], dtype=np.float32).tobytes()
                self.wfile.write(struct.pack(">I", len(raw)))
                self.wfile.write(raw)
                self.wfile.flush()
            self.wfile.write(struct.pack(">I", 0))  # sentinel
            self.wfile.flush()
        except Exception:
            # Headers may already be sent; just log and stop.
            import traceback
            traceback.print_exc()
            try:
                self.wfile.write(struct.pack(">I", 0))
            except Exception:
                pass

    def _send_error(self, e):
        import traceback
        traceback.print_exc()
        msg = str(e).encode("utf-8", "replace")
        self.send_response(500)
        self.send_header("Content-Length", str(len(msg)))
        self.end_headers()
        self.wfile.write(msg)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--model", default="k2-fsa/OmniVoice")
    ap.add_argument("--device", default="cpu")
    ap.add_argument("--port", type=int, default=7862)
    args = ap.parse_args()

    _load_model(args.model, args.device)

    server = ThreadingHTTPServer(("127.0.0.1", args.port), _Handler)
    print(f"[omnivoice-worker] serving on http://127.0.0.1:{args.port}", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
