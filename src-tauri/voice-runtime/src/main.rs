//! Code Dweller's tiny local-voice worker.
//!
//! The main application deliberately does not link sherpa-onnx. This helper is
//! built separately and ships as first-party glue only; the sherpa native
//! runtime is downloaded from k2-fsa when the user installs Parakeet or Kokoro.
//! Requests and responses are newline-delimited JSON over stdin/stdout so no
//! network listener or extra local permission surface is needed.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Write};

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct ParakeetModel {
    encoder: String,
    decoder: String,
    joiner: String,
    tokens: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct KokoroModel {
    model: String,
    voices: String,
    tokens: String,
    data_dir: String,
    dict_dir: String,
    lexicon: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Ping,
    Transcribe {
        #[serde(rename = "sampleRate")]
        sample_rate: u32,
        #[serde(rename = "samplesF32Base64")]
        samples_f32_base64: String,
        model: ParakeetModel,
    },
    Synthesize {
        text: String,
        voice: String,
        speed: f32,
        model: KokoroModel,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sample_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    samples_f32_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl Response {
    fn pong() -> Self {
        Self {
            ok: true,
            kind: Some("pong"),
            text: None,
            sample_rate: None,
            samples_f32_base64: None,
            error: None,
        }
    }

    fn transcript(text: String) -> Self {
        Self {
            ok: true,
            kind: Some("transcript"),
            text: Some(text),
            sample_rate: None,
            samples_f32_base64: None,
            error: None,
        }
    }

    fn audio(sample_rate: u32, samples: &[f32]) -> Self {
        Self {
            ok: true,
            kind: Some("audio"),
            text: None,
            sample_rate: Some(sample_rate),
            samples_f32_base64: Some(encode_f32(samples)),
            error: None,
        }
    }

    fn error(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            kind: Some("error"),
            text: None,
            sample_rate: None,
            samples_f32_base64: None,
            error: Some(error.into()),
        }
    }
}

struct Runtime {
    parakeet: Option<(ParakeetModel, sherpa_onnx::OfflineRecognizer)>,
    kokoro: Option<(KokoroModel, sherpa_onnx::OfflineTts)>,
}

impl Runtime {
    fn new() -> Self {
        Self {
            parakeet: None,
            kokoro: None,
        }
    }

    fn handle(&mut self, request: Request) -> Result<Response, String> {
        match request {
            Request::Ping => Ok(Response::pong()),
            Request::Transcribe {
                sample_rate,
                samples_f32_base64,
                model,
            } => {
                let samples = decode_f32(&samples_f32_base64)?;
                let recognizer = self.parakeet(&model)?;
                let stream = recognizer.create_stream();
                stream.accept_waveform(sample_rate as i32, &samples);
                recognizer.decode(&stream);
                Ok(Response::transcript(
                    stream
                        .get_result()
                        .map(|result| result.text)
                        .unwrap_or_default(),
                ))
            }
            Request::Synthesize {
                text,
                voice,
                speed,
                model,
            } => {
                let tts = self.kokoro(&model)?;
                let config = sherpa_onnx::GenerationConfig {
                    sid: kokoro_speaker_id(&voice),
                    speed,
                    // Keep parity with the pre-sidecar engine path.
                    silence_scale: 0.0,
                    ..Default::default()
                };
                let generated = tts
                    .generate_with_config(&text, &config, None::<fn(&[f32], f32) -> bool>)
                    .ok_or_else(|| "kokoro synthesis failed".to_string())?;
                Ok(Response::audio(
                    generated.sample_rate() as u32,
                    generated.samples(),
                ))
            }
        }
    }

    fn parakeet(
        &mut self,
        model: &ParakeetModel,
    ) -> Result<&sherpa_onnx::OfflineRecognizer, String> {
        let reload = self
            .parakeet
            .as_ref()
            .map(|(loaded, _)| loaded != model)
            .unwrap_or(true);
        if reload {
            let mut config = sherpa_onnx::OfflineRecognizerConfig {
                decoding_method: Some("greedy_search".to_string()),
                ..Default::default()
            };
            config.model_config.transducer = sherpa_onnx::OfflineTransducerModelConfig {
                encoder: Some(model.encoder.clone()),
                decoder: Some(model.decoder.clone()),
                joiner: Some(model.joiner.clone()),
            };
            config.model_config.tokens = Some(model.tokens.clone());
            config.model_config.model_type = Some("nemo_transducer".to_string());
            config.model_config.num_threads = 4;
            config.model_config.provider = Some("cpu".to_string());
            let recognizer = sherpa_onnx::OfflineRecognizer::create(&config).ok_or_else(|| {
                "load Parakeet recognizer: sherpa-onnx rejected the model configuration"
                    .to_string()
            })?;
            self.parakeet = Some((model.clone(), recognizer));
        }
        Ok(&self.parakeet.as_ref().expect("Parakeet loaded").1)
    }

    fn kokoro(&mut self, model: &KokoroModel) -> Result<&sherpa_onnx::OfflineTts, String> {
        let reload = self
            .kokoro
            .as_ref()
            .map(|(loaded, _)| loaded != model)
            .unwrap_or(true);
        if reload {
            let mut config = sherpa_onnx::OfflineTtsConfig::default();
            config.model.kokoro = sherpa_onnx::OfflineTtsKokoroModelConfig {
                model: Some(model.model.clone()),
                voices: Some(model.voices.clone()),
                tokens: Some(model.tokens.clone()),
                data_dir: Some(model.data_dir.clone()),
                dict_dir: Some(model.dict_dir.clone()),
                lexicon: Some(model.lexicon.clone()),
                lang: Some(String::new()),
                length_scale: 1.0,
            };
            config.model.num_threads = 1;
            config.model.provider = Some("cpu".to_string());
            let tts = sherpa_onnx::OfflineTts::create(&config).ok_or_else(|| {
                "load Kokoro engine: sherpa-onnx rejected the model configuration".to_string()
            })?;
            self.kokoro = Some((model.clone(), tts));
        }
        Ok(&self.kokoro.as_ref().expect("Kokoro loaded").1)
    }
}

fn decode_f32(encoded: &str) -> Result<Vec<f32>, String> {
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|error| format!("decode audio payload: {error}"))?;
    if bytes.len() % 4 != 0 {
        return Err("audio payload has an invalid f32 byte length".to_string());
    }
    Ok(bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect())
}

fn encode_f32(samples: &[f32]) -> String {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    STANDARD.encode(bytes)
}

fn kokoro_speaker_id(voice: &str) -> i32 {
    voice
        .rsplit('-')
        .next()
        .and_then(|raw| raw.parse::<i32>().ok())
        .filter(|sid| (0..=52).contains(sid))
        .unwrap_or(0)
}

fn main() {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    let mut runtime = Runtime::new();
    let mut line = String::new();

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                let _ = writeln!(
                    writer,
                    "{}",
                    serde_json::to_string(&Response::error(format!("read request: {error}")))
                        .expect("serialize error response")
                );
                let _ = writer.flush();
                break;
            }
        }

        let response = match serde_json::from_str::<Request>(line.trim_end()) {
            Ok(request) => runtime
                .handle(request)
                .unwrap_or_else(Response::error),
            Err(error) => Response::error(format!("invalid request: {error}")),
        };
        match serde_json::to_string(&response) {
            Ok(body) => {
                if writeln!(writer, "{body}").is_err() || writer.flush().is_err() {
                    break;
                }
            }
            Err(error) => {
                let _ = writeln!(writer, "{{\"ok\":false,\"kind\":\"error\",\"error\":\"serialize response: {error}\"}}");
                let _ = writer.flush();
            }
        }
    }
}

