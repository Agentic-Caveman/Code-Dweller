/**
 * Push-to-talk mic capture for the composer.
 *
 * Captures mono audio at 16 kHz (the rate the Parakeet recognizer expects),
 * accumulates PCM while recording, and returns base64 PCM16 little-endian on
 * stop — the exact payload `tts_transcribe` takes. ~1 MB per 30 s, fine for
 * a single IPC invoke.
 */

export const MIC_CAPTURE_SAMPLE_RATE = 16_000;

export interface MicCaptureResult {
  audioBase64: string;
  sampleRate: number;
  durationSeconds: number;
}

export interface MicCapture {
  stop(): Promise<MicCaptureResult>;
  cancel(): void;
}

export interface StartMicCaptureOptions {
  /** Called per audio frame with a normalized 0..1 input level (RMS, lightly
   *  shaped) so the composer can render a live capture indicator. */
  onLevel?: (level: number) => void;
}

export async function startMicCapture(options: StartMicCaptureOptions = {}): Promise<MicCapture> {
  const stream = await navigator.mediaDevices.getUserMedia({
    audio: {
      channelCount: 1,
      echoCancellation: true,
      noiseSuppression: true,
      autoGainControl: true,
    },
  });

  // Asking the context for 16 kHz makes the browser do the resampling; the
  // processor then sees Parakeet-ready samples directly.
  const context = new AudioContext({ sampleRate: MIC_CAPTURE_SAMPLE_RATE });
  const source = context.createMediaStreamSource(stream);
  // ScriptProcessorNode is deprecated but universally supported in WebView2
  // and avoids shipping a separate AudioWorklet module for a PTT recorder.
  const processor = context.createScriptProcessor(4096, 1, 1);
  const chunks: Float32Array[] = [];
  let totalSamples = 0;

  const onLevel = options.onLevel;
  processor.onaudioprocess = (event) => {
    const input = event.inputBuffer.getChannelData(0);
    chunks.push(new Float32Array(input));
    totalSamples += input.length;
    if (onLevel) {
      let sumSquares = 0;
      for (let i = 0; i < input.length; i += 1) sumSquares += input[i] * input[i];
      const rms = Math.sqrt(sumSquares / input.length);
      // Speech RMS sits well below 1.0; scale and clamp so normal talking spans
      // most of the 0..1 range while silence stays near 0.
      onLevel(Math.min(1, rms * 4));
    }
  };
  source.connect(processor);
  // Chrome requires ScriptProcessor to be connected to a destination to fire.
  processor.connect(context.destination);

  const teardown = () => {
    processor.disconnect();
    source.disconnect();
    stream.getTracks().forEach((track) => track.stop());
    void context.close().catch(() => undefined);
  };

  return {
    async stop() {
      const sampleRate = context.sampleRate;
      teardown();
      return {
        audioBase64: floatToPcm16Base64(chunks, totalSamples),
        sampleRate,
        durationSeconds: totalSamples / sampleRate,
      };
    },
    cancel() {
      teardown();
    },
  };
}

function floatToPcm16Base64(chunks: Float32Array[], totalSamples: number): string {
  const bytes = new Uint8Array(totalSamples * 2);
  const view = new DataView(bytes.buffer);
  let offset = 0;
  for (const chunk of chunks) {
    for (let i = 0; i < chunk.length; i += 1) {
      const clamped = Math.max(-1, Math.min(1, chunk[i]));
      view.setInt16(offset, Math.round(clamped * 32767), true);
      offset += 2;
    }
  }
  // btoa in slices — a single call on a multi-MB string blows the arg limit.
  let binary = "";
  const SLICE = 0x8000;
  for (let i = 0; i < bytes.length; i += SLICE) {
    binary += String.fromCharCode(...bytes.subarray(i, Math.min(i + SLICE, bytes.length)));
  }
  return btoa(binary);
}
