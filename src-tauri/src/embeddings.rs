use crate::{
    commands::{CommandError, CommandResult},
    sidecar::{self, EmbeddingSidecarState},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::State;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingBatch {
    pub model_id: String,
    pub vectors: Vec<Vec<f32>>,
    pub dimensions: usize,
}

#[derive(Debug, Deserialize)]
struct OpenAiEmbeddingResponse {
    data: Option<Vec<OpenAiEmbeddingItem>>,
    embedding: Option<Vec<f32>>,
}

#[derive(Debug, Deserialize)]
struct OpenAiEmbeddingItem {
    embedding: Vec<f32>,
}

#[tauri::command]
pub async fn embedding_embed_texts(
    embedding: State<'_, EmbeddingSidecarState>,
    texts: Vec<String>,
) -> CommandResult<EmbeddingBatch> {
    embed_texts(embedding.inner().inner(), texts).await
}

pub(crate) async fn embed_texts(
    embedding: &sidecar::LlamaSidecarState,
    texts: Vec<String>,
) -> CommandResult<EmbeddingBatch> {
    let texts = texts
        .into_iter()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>();
    if texts.is_empty() {
        return Err(CommandError::EmbeddingFailed(
            "embedding input must contain at least one non-empty text".to_string(),
        ));
    }

    let status = sidecar::sidecar_status_snapshot(embedding);
    if !status.loaded || status.port == 0 {
        return Err(CommandError::EmbeddingFailed(
            "No embedding model is loaded.".to_string(),
        ));
    }

    let endpoint = format!("http://127.0.0.1:{}/v1/embeddings", status.port);
    let body = json!({
        "model": status.model_id,
        "input": texts,
    });
    let response = crate::http_client::shared_client()
        .post(endpoint)
        .header("content-type", "application/json")
        .json(&body)
        .timeout(crate::http_client::HTTP_REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|error| {
            CommandError::EmbeddingFailed(format!("send embedding request: {error}"))
        })?;
    if !response.status().is_success() {
        let status_code = response.status();
        let text = response.text().await.unwrap_or_default();
        return Err(CommandError::EmbeddingFailed(format!(
            "embedding HTTP {status_code}: {text}"
        )));
    }

    let parsed = response
        .json::<OpenAiEmbeddingResponse>()
        .await
        .map_err(|error| {
            CommandError::EmbeddingFailed(format!("parse embedding response: {error}"))
        })?;
    let vectors = if let Some(data) = parsed.data {
        data.into_iter()
            .map(|item| item.embedding)
            .collect::<Vec<_>>()
    } else if let Some(vector) = parsed.embedding {
        vec![vector]
    } else {
        Vec::new()
    };
    if vectors.len() != texts.len() {
        return Err(CommandError::EmbeddingFailed(format!(
            "embedding response count {} did not match input count {}",
            vectors.len(),
            texts.len()
        )));
    }
    let dimensions = vectors.first().map(|vector| vector.len()).unwrap_or(0);
    if dimensions == 0 || vectors.iter().any(|vector| vector.len() != dimensions) {
        return Err(CommandError::EmbeddingFailed(
            "embedding response contained empty or mismatched vectors".to_string(),
        ));
    }

    Ok(EmbeddingBatch {
        model_id: status.model_id,
        vectors,
        dimensions,
    })
}
