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

use std::{
    collections::HashMap,
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
};

#[derive(Debug, Clone)]
pub struct GgufModelInfo {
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
