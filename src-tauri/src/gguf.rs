//! Minimal GGUF metadata reader.
//!
//! Code Dweller used to *guess* a model's context length and layer count from
//! its filename, which produced wrong values (e.g. a 262144-token model capped
//! at the 131072 default, or every model reporting 48 layers). This reads the
//! real values straight out of the GGUF header: `general.architecture`, then
//! `{arch}.context_length` and `{arch}.block_count`.
//!
//! Only the header key/value section is parsed, and parsing stops as soon as
//! the basic keys are found — so the large tokenizer arrays that come later are
//! never walked in the common case.

use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
};

#[derive(Debug, Clone)]
pub struct GgufModelInfo {
    /// `general.architecture`. Also the prefix every shape key is stored under.
    pub architecture: Option<String>,
    /// The `general.*` identity block, written by the converter from the model
    /// card. Where present this is authoritative and beats any attempt to read
    /// a name out of the filename.
    pub general: GgufGeneral,
    pub context_length: Option<u32>,
    pub block_count: Option<u32>,
    pub embedding_length: Option<u32>,
    pub head_count: Option<u32>,
    pub head_count_kv: Option<serde_json::Value>,
    pub n_kv_heads: Option<f64>,
    pub n_attention_layers: Option<u32>,
    pub key_length: Option<u32>,
    pub value_length: Option<u32>,
    pub key_length_swa: Option<u32>,
    pub value_length_swa: Option<u32>,
    pub sliding_window_pattern: Option<Vec<bool>>,
}

/// The converter-written identity of a model.
///
/// These keys are exactly the ones the GGUF naming convention exists to encode
/// into a filename, so when they are present there is nothing to parse:
/// `<basename>-<size_label>-<finetune>-<version>` is the name, and `file_type`
/// names the quantisation without guessing at it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GgufGeneral {
    pub name: Option<String>,
    pub basename: Option<String>,
    pub size_label: Option<String>,
    pub finetune: Option<String>,
    pub version: Option<String>,
    pub organization: Option<String>,
    /// `general.type` — "model" or "mmproj". The converter writes it; it is the
    /// one field that names a projector outright.
    pub model_type: Option<String>,
    /// `general.file_type`, an enum whose values are the llama.cpp ftypes.
    pub file_type: Option<u32>,
}

const MAGIC: &[u8; 4] = b"GGUF";

// GGUF metadata value type tags.
const T_UINT8: u32 = 0;
const T_INT8: u32 = 1;
const T_UINT16: u32 = 2;
const T_INT16: u32 = 3;
const T_UINT32: u32 = 4;
const T_INT32: u32 = 5;
const T_FLOAT32: u32 = 6;
const T_BOOL: u32 = 7;
const T_STRING: u32 = 8;
const T_ARRAY: u32 = 9;
const T_UINT64: u32 = 10;
const T_INT64: u32 = 11;
const T_FLOAT64: u32 = 12;

/// Read context length and block (layer) count from a GGUF file. Returns `None`
/// when the file is not a parseable GGUF, so callers can fall back to inference.
pub fn read_model_info(path: &Path) -> Option<GgufModelInfo> {
    let file = File::open(path).ok()?;
    read_model_info_from(BufReader::new(file))
}

pub fn resolve_kv_head_metadata(raw: &serde_json::Value) -> (Option<f64>, Option<u32>) {
    if raw.is_null() {
        return (None, None);
    }
    if let Some(arr) = raw.as_array() {
        let positive: Vec<f64> = arr
            .iter()
            .filter_map(|v| v.as_f64())
            .filter(|v| *v > 0.0)
            .collect();
        let sum: f64 = positive.iter().sum();
        let n_kv_heads = if sum > 0.0 && !positive.is_empty() {
            Some(sum / positive.len() as f64)
        } else {
            None
        };
        let n_attention_layers = if !positive.is_empty() {
            Some(positive.len() as u32)
        } else {
            None
        };
        (n_kv_heads, n_attention_layers)
    } else if let Some(val) = raw.as_f64() {
        let n_kv_heads = if val > 0.0 { Some(val) } else { None };
        (n_kv_heads, None)
    } else if let Some(val) = raw.as_u64() {
        let val_f = val as f64;
        let n_kv_heads = if val_f > 0.0 { Some(val_f) } else { None };
        (n_kv_heads, None)
    } else if let Some(val) = raw.as_i64() {
        let val_f = val as f64;
        let n_kv_heads = if val_f > 0.0 { Some(val_f) } else { None };
        (n_kv_heads, None)
    } else {
        (None, None)
    }
}

fn read_array<R: Read + Seek>(
    reader: &mut R,
    elem_type: u32,
    count: u64,
) -> Option<serde_json::Value> {
    let mut vec = Vec::new();
    for _ in 0..count {
        let val = match elem_type {
            T_UINT8 => serde_json::Value::from(read_exact_n(reader, 1)?),
            T_INT8 => serde_json::Value::from(read_exact_n(reader, 1)? as i64),
            T_UINT16 => serde_json::Value::from(read_exact_n(reader, 2)?),
            T_INT16 => serde_json::Value::from(read_exact_n(reader, 2)? as i64),
            T_UINT32 => serde_json::Value::from(read_exact_n(reader, 4)?),
            T_INT32 => serde_json::Value::from(read_exact_n(reader, 4)? as i64),
            T_UINT64 => serde_json::Value::from(read_exact_n(reader, 8)?),
            T_INT64 => serde_json::Value::from(read_exact_n(reader, 8)? as i64),
            T_BOOL => serde_json::Value::from(read_exact_n(reader, 1)? != 0),
            T_FLOAT32 => {
                let mut buf = [0u8; 4];
                reader.read_exact(&mut buf).ok()?;
                serde_json::Value::from(f32::from_le_bytes(buf) as f64)
            }
            T_FLOAT64 => {
                let mut buf = [0u8; 8];
                reader.read_exact(&mut buf).ok()?;
                serde_json::Value::from(f64::from_le_bytes(buf))
            }
            T_STRING => {
                let s = read_gguf_string(reader)?;
                serde_json::Value::from(s)
            }
            _ => {
                return None;
            }
        };
        vec.push(val);
    }
    Some(serde_json::Value::Array(vec))
}

fn read_model_info_from<R: Read + Seek>(mut reader: R) -> Option<GgufModelInfo> {
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic).ok()?;
    if &magic != MAGIC {
        return None;
    }
    let _version = read_u32(&mut reader)?;
    let _tensor_count = read_u64(&mut reader)?;
    let kv_count = read_u64(&mut reader)?;

    let mut architecture: Option<String> = None;
    let mut key_values: HashMap<String, Value> = HashMap::new();

    for _ in 0..kv_count {
        let key = read_gguf_string(&mut reader)?;
        let value_type = read_u32(&mut reader)?;
        let value = read_value(&mut reader, value_type)?;
        if key == "general.architecture" {
            if let Value::Str(text) = &value {
                architecture = Some(text.clone());
            }
        }
        let is_tokenizer_tokens = key == "tokenizer.ggml.tokens";
        key_values.insert(key, value);

        // Early exit once the basic configuration keys are found, avoiding the tokenizer arrays.
        if is_tokenizer_tokens {
            break;
        }
        if let Some(arch) = &architecture {
            let have_block = key_values.contains_key(&format!("{arch}.block_count"));
            let have_ctx = key_values.contains_key(&format!("{arch}.context_length"));
            let have_embed = key_values.contains_key(&format!("{arch}.embedding_length"));
            let have_head = key_values.contains_key(&format!("{arch}.attention.head_count"));
            let have_head_kv = key_values.contains_key(&format!("{arch}.attention.head_count_kv"));
            let have_key_len = key_values.contains_key(&format!("{arch}.attention.key_length"));
            let have_val_len = key_values.contains_key(&format!("{arch}.attention.value_length"));
            if have_block
                && have_ctx
                && have_embed
                && have_head
                && have_head_kv
                && have_key_len
                && have_val_len
            {
                break;
            }
        }
    }

    let arch = architecture?;

    let text_at = |key: &str| {
        key_values.get(key).and_then(|value| match value {
            Value::Str(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
            _ => None,
        })
    };
    let general = GgufGeneral {
        name: text_at("general.name"),
        basename: text_at("general.basename"),
        size_label: text_at("general.size_label"),
        finetune: text_at("general.finetune"),
        version: text_at("general.version"),
        organization: text_at("general.organization"),
        model_type: text_at("general.type"),
        file_type: key_values
            .get("general.file_type")
            .and_then(|value| match value {
                Value::Number(num) => Some(*num as u32),
                _ => None,
            }),
    };

    let block_count = key_values
        .get(&format!("{arch}.block_count"))
        .and_then(|v| match v {
            Value::Number(num) => Some(*num as u32),
            _ => None,
        });

    let context_length = key_values
        .get(&format!("{arch}.context_length"))
        .and_then(|v| match v {
            Value::Number(num) => Some(*num as u32),
            _ => None,
        });

    let embedding_length = key_values
        .get(&format!("{arch}.embedding_length"))
        .and_then(|v| match v {
            Value::Number(num) => Some(*num as u32),
            _ => None,
        });

    let head_count = key_values
        .get(&format!("{arch}.attention.head_count"))
        .and_then(|v| match v {
            Value::Number(num) => Some(*num as u32),
            _ => None,
        });

    let head_count_kv = key_values
        .get(&format!("{arch}.attention.head_count_kv"))
        .and_then(|v| match v {
            Value::Number(num) => Some(serde_json::Value::from(*num)),
            Value::Array(arr) => Some(arr.clone()),
            _ => None,
        });

    let (n_kv_heads, n_attention_layers) = head_count_kv
        .as_ref()
        .map(|raw| resolve_kv_head_metadata(raw))
        .unwrap_or((None, None));

    let key_length = key_values
        .get(&format!("{arch}.attention.key_length"))
        .and_then(|v| match v {
            Value::Number(num) => Some(*num as u32),
            _ => None,
        });

    let value_length = key_values
        .get(&format!("{arch}.attention.value_length"))
        .and_then(|v| match v {
            Value::Number(num) => Some(*num as u32),
            _ => None,
        });

    let key_length_swa = key_values
        .get(&format!("{arch}.attention.key_length_swa"))
        .and_then(|v| match v {
            Value::Number(num) => Some(*num as u32),
            _ => None,
        });

    let value_length_swa = key_values
        .get(&format!("{arch}.attention.value_length_swa"))
        .and_then(|v| match v {
            Value::Number(num) => Some(*num as u32),
            _ => None,
        });

    let sliding_window_pattern = key_values
        .get(&format!("{arch}.attention.sliding_window_pattern"))
        .and_then(|v| match v {
            Value::Array(serde_json::Value::Array(arr)) => {
                let bools: Vec<bool> = arr.iter().filter_map(|x| x.as_bool()).collect();
                if bools.len() == arr.len() {
                    Some(bools)
                } else {
                    None
                }
            }
            _ => None,
        });

    Some(GgufModelInfo {
        architecture: Some(arch.clone()),
        general,
        context_length,
        block_count,
        embedding_length,
        head_count,
        head_count_kv,
        n_kv_heads,
        n_attention_layers,
        key_length,
        value_length,
        key_length_swa,
        value_length_swa,
        sliding_window_pattern,
    })
}

enum Value {
    Number(u64),
    Str(String),
    Array(serde_json::Value),
    Bool,
    Other,
}

fn read_value<R: Read + Seek>(reader: &mut R, value_type: u32) -> Option<Value> {
    match value_type {
        T_UINT8 | T_INT8 => Some(Value::Number(read_exact_n(reader, 1)? as u64)),
        T_BOOL => {
            let _ = read_exact_n(reader, 1)?;
            Some(Value::Bool)
        }
        T_UINT16 | T_INT16 => Some(Value::Number(read_exact_n(reader, 2)?)),
        T_UINT32 | T_INT32 => Some(Value::Number(read_exact_n(reader, 4)?)),
        T_UINT64 | T_INT64 => Some(Value::Number(read_exact_n(reader, 8)?)),
        T_FLOAT32 => {
            skip(reader, 4)?;
            Some(Value::Other)
        }
        T_FLOAT64 => {
            skip(reader, 8)?;
            Some(Value::Other)
        }
        T_STRING => Some(Value::Str(read_gguf_string(reader)?)),
        T_ARRAY => {
            let elem_type = read_u32(reader)?;
            let count = read_u64(reader)?;
            if let Some(arr) = read_array(reader, elem_type, count) {
                Some(Value::Array(arr))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn read_exact_n<R: Read>(reader: &mut R, bytes: usize) -> Option<u64> {
    let mut buf = [0u8; 8];
    reader.read_exact(&mut buf[..bytes]).ok()?;
    Some(u64::from_le_bytes(buf))
}

fn read_u32<R: Read>(reader: &mut R) -> Option<u32> {
    let mut buf = [0u8; 4];
    reader.read_exact(&mut buf).ok()?;
    Some(u32::from_le_bytes(buf))
}

fn read_u64<R: Read>(reader: &mut R) -> Option<u64> {
    let mut buf = [0u8; 8];
    reader.read_exact(&mut buf).ok()?;
    Some(u64::from_le_bytes(buf))
}

fn read_gguf_string<R: Read>(reader: &mut R) -> Option<String> {
    let len = read_u64(reader)?;
    // Guard against absurd lengths from a corrupt/non-GGUF file.
    if len > 64 * 1024 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    reader.read_exact(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn skip<R: Seek>(reader: &mut R, bytes: u64) -> Option<()> {
    reader.seek(SeekFrom::Current(bytes as i64)).ok()?;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn push_str(buf: &mut Vec<u8>, value: &str) {
        buf.extend_from_slice(&(value.len() as u64).to_le_bytes());
        buf.extend_from_slice(value.as_bytes());
    }

    fn push_kv_str(buf: &mut Vec<u8>, key: &str, value: &str) {
        push_str(buf, key);
        buf.extend_from_slice(&T_STRING.to_le_bytes());
        push_str(buf, value);
    }

    fn push_kv_u32(buf: &mut Vec<u8>, key: &str, value: u32) {
        push_str(buf, key);
        buf.extend_from_slice(&T_UINT32.to_le_bytes());
        buf.extend_from_slice(&value.to_le_bytes());
    }

    fn push_kv_str_array(buf: &mut Vec<u8>, key: &str, values: &[&str]) {
        push_str(buf, key);
        buf.extend_from_slice(&T_ARRAY.to_le_bytes());
        buf.extend_from_slice(&T_STRING.to_le_bytes());
        buf.extend_from_slice(&(values.len() as u64).to_le_bytes());
        for value in values {
            push_str(buf, value);
        }
    }

    #[test]
    fn reads_context_and_block_count_past_a_string_array() {
        let mut buf = Vec::new();
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&3u32.to_le_bytes()); // version
        buf.extend_from_slice(&0u64.to_le_bytes()); // tensor_count
        buf.extend_from_slice(&6u64.to_le_bytes()); // kv_count
        push_kv_str(&mut buf, "general.architecture", "qwen35moe");
        push_kv_str_array(&mut buf, "qwen35moe.scratch", &["alpha", "beta"]);
        push_kv_u32(&mut buf, "qwen35moe.block_count", 40);
        push_kv_u32(&mut buf, "qwen35moe.context_length", 262_144);
        push_kv_u32(&mut buf, "qwen35moe.embedding_length", 2048);
        push_kv_u32(&mut buf, "qwen35moe.attention.head_count", 16);
        push_kv_u32(&mut buf, "qwen35moe.attention.head_count_kv", 2);

        let info = read_model_info_from(Cursor::new(buf)).expect("parse");
        assert_eq!(info.context_length, Some(262_144));
        assert_eq!(info.block_count, Some(40));
    }

    #[test]
    fn rejects_non_gguf() {
        let info = read_model_info_from(Cursor::new(b"NOPE and some trailing bytes".to_vec()));
        assert!(info.is_none());
    }
}

/// The quantisation a file actually uses, read from its tensor types.
///
/// Some builds record the quantisation nowhere: no token in the filename, no
/// `general.file_type` in the header. The tensors still carry their own type,
/// and the type most of the weights use *is* the quantisation — a file whose
/// blocks are `Q4_K` is a Q4_K build whatever it forgot to write down.
///
/// This walks past the whole key-value section, which the cheap read
/// deliberately avoids, so it is only worth calling when the other two sources
/// have come up empty.
pub fn read_dominant_tensor_type(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(1 << 20, file);

    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic).ok()?;
    if &magic != MAGIC {
        return None;
    }
    let _version = read_u32(&mut reader)?;
    let tensor_count = read_u64(&mut reader)?;
    let kv_count = read_u64(&mut reader)?;

    // Step over every key and value without building them.
    for _ in 0..kv_count {
        skip_gguf_string(&mut reader)?;
        let value_type = read_u32(&mut reader)?;
        skip_value(&mut reader, value_type)?;
    }

    // Counting the first few hundred is enough to find the majority type, and
    // bounds the work on models with thousands of tensors.
    let mut counts: HashMap<u32, usize> = HashMap::new();
    for _ in 0..tensor_count.min(512) {
        skip_gguf_string(&mut reader)?;
        let dimensions = read_u32(&mut reader)?;
        for _ in 0..dimensions {
            read_u64(&mut reader)?;
        }
        let tensor_type = read_u32(&mut reader)?;
        let _offset = read_u64(&mut reader)?;
        // Norms and biases stay full precision in every quantised file, so
        // counting them would make every model look like F32.
        if !matches!(tensor_type, 0 | 1 | 28 | 30) {
            *counts.entry(tensor_type).or_default() += 1;
        }
    }

    let (dominant, _) = counts.into_iter().max_by_key(|(_, count)| *count)?;
    ggml_type_name(dominant).map(str::to_string)
}

/// A detached NextN/MTP file may retain the parent architecture and its
/// original block numbering/count. Identify it by the actual tensor directory:
/// every present transformer block belongs to a prediction head. A complete
/// model with embedded heads also contains ordinary transformer blocks.
/// Read descriptors only, never the weight payload. Split GGUF shards are
/// not standalone files and must not be mistaken for detached heads.
pub(crate) fn has_only_mtp_blocks(path: &Path) -> Option<bool> {
    let mut reader = BufReader::with_capacity(1 << 20, File::open(path).ok()?);
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic).ok()?;
    if &magic != MAGIC { return None; }
    let version = read_u32(&mut reader)?;
    if !matches!(version, 2 | 3) { return None; }
    let tensor_count = read_u64(&mut reader)?;
    let kv_count = read_u64(&mut reader)?;
    for _ in 0..kv_count {
        let key = read_gguf_string(&mut reader)?;
        if matches!(key.as_str(), "split.no" | "split.count" | "split.tensors.count") {
            return Some(false);
        }
        let value_type = read_u32(&mut reader)?;
        skip_value(&mut reader, value_type)?;
    }

    let mut blocks = HashSet::new();
    let mut prediction_blocks = HashSet::new();
    for _ in 0..tensor_count {
        let name = read_gguf_string(&mut reader)?;
        let dimensions = read_u32(&mut reader)?;
        if dimensions > 4 { return None; }
        for _ in 0..dimensions { read_u64(&mut reader)?; }
        read_u32(&mut reader)?; // tensor type
        read_u64(&mut reader)?; // data offset
        if let Some((index, suffix)) = name.strip_prefix("blk.").and_then(|s| s.split_once('.')) {
            let index = index.parse::<u32>().ok()?;
            blocks.insert(index);
            if suffix.starts_with("nextn.") {
                prediction_blocks.insert(index);
            }
        }
    }
    Some(!prediction_blocks.is_empty() && blocks == prediction_blocks)
}

/// `ggml_type`, the per-tensor encoding.
fn ggml_type_name(value: u32) -> Option<&'static str> {
    Some(match value {
        0 => "F32",
        1 => "F16",
        2 => "Q4_0",
        3 => "Q4_1",
        6 => "Q5_0",
        7 => "Q5_1",
        8 => "Q8_0",
        10 => "Q2_K",
        11 => "Q3_K",
        12 => "Q4_K",
        13 => "Q5_K",
        14 => "Q6_K",
        15 => "Q8_K",
        16 => "IQ2_XXS",
        17 => "IQ2_XS",
        18 => "IQ3_XXS",
        19 => "IQ1_S",
        20 => "IQ4_NL",
        21 => "IQ3_S",
        22 => "IQ2_S",
        23 => "IQ4_XS",
        29 => "IQ1_M",
        30 => "BF16",
        34 => "TQ1_0",
        35 => "TQ2_0",
        39 => "MXFP4",
        _ => return None,
    })
}

/// Bytes a value of this type occupies, for the types that have a fixed size.
fn fixed_width(value_type: u32) -> Option<u32> {
    Some(match value_type {
        0 | 1 | 7 => 1,
        2 | 3 => 2,
        4 | 5 | 6 => 4,
        10 | 11 | 12 => 8,
        _ => return None,
    })
}

fn skip_gguf_string(reader: &mut BufReader<File>) -> Option<()> {
    let length = read_u64(reader)?;
    skip_bytes(reader, length)
}

/// `BufReader::seek_relative` keeps the buffer when the jump lands inside it.
/// A plain `Seek` drops it on every call, which for a six-figure tokenizer
/// vocabulary is a syscall per token.
fn skip_bytes(reader: &mut BufReader<File>, count: u64) -> Option<()> {
    reader.seek_relative(i64::try_from(count).ok()?).ok()?;
    Some(())
}

/// Step over a value of any type, including arrays, without allocating it.
fn skip_value(reader: &mut BufReader<File>, value_type: u32) -> Option<()> {
    match value_type {
        // u8, i8, bool
        0 | 1 | 7 => skip_bytes(reader, 1),
        // u16, i16
        2 | 3 => skip_bytes(reader, 2),
        // u32, i32, f32
        4 | 5 | 6 => skip_bytes(reader, 4),
        // u64, i64, f64
        10 | 11 | 12 => skip_bytes(reader, 8),
        8 => skip_gguf_string(reader),
        9 => {
            let element_type = read_u32(reader)?;
            let count = read_u64(reader)?;
            // A tokenizer vocabulary is a six-figure array. Fixed-width
            // elements are one seek for the whole run; only strings have to be
            // stepped through individually.
            match fixed_width(element_type) {
                Some(width) => skip_bytes(reader, count.checked_mul(width as u64)?)?,
                None => {
                    for _ in 0..count {
                        skip_value(reader, element_type)?;
                    }
                }
            }
            Some(())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tensor_type_tests {
    use super::*;

    /// Runs against the real models folder when one is present; skipped in CI.
    #[test]
    fn dominant_tensor_type_matches_the_name_where_the_name_says() {
        let root = match std::env::var("CODE_DWELLER_TEST_MODELS") {
            Ok(value) => std::path::PathBuf::from(value),
            Err(_) => return,
        };
        let cases = [
            ("local/ornith-1.0-9b-Q8_0/ornith-1.0-9b-Q8_0.gguf", "Q8_0"),
            (
                "local/Qwen3.8-27B-MTP-Q4_K_M/Qwen3.8-27B-MTP-Q4_K_M.gguf",
                "Q4_K",
            ),
        ];
        for (relative, expected) in cases {
            let path = root.join(relative);
            if !path.exists() {
                continue;
            }
            assert_eq!(
                read_dominant_tensor_type(&path).as_deref(),
                Some(expected),
                "{relative}"
            );
        }

        // The file that records its quantisation nowhere else: no token in the
        // name, no `general.file_type`. The tensors still know.
        let orphan = root.join(
            "local/Hermes3.6-35B-A3B-Uncensored-Genesis-V5-APEX-Compact/Hermes3.6-35B-A3B-Uncensored-Genesis-V5-APEX-Compact.gguf",
        );
        if orphan.exists() {
            let resolved = read_dominant_tensor_type(&orphan);
            println!("orphan resolves to {resolved:?}");
            assert!(resolved.is_some());
        }
    }
}
