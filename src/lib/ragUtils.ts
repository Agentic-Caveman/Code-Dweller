import { embeddingEmbedTexts } from "../ipc/embeddings";
import { getEmbeddingSidecarStatus } from "../ipc/sidecar";
import type { SmartPasteAttachment, SmartPasteRagState, SmartPasteRagChunk, SmartPasteRetrievedChunk } from "../stores/chatHistoryStore";
import { describeError } from "./describeError";

export const SMART_PASTE_RAG_TOKEN_THRESHOLD = 9000;
export const SMART_PASTE_RAG_CHUNK_TOKENS = 1200;
export const SMART_PASTE_RAG_CHUNK_OVERLAP_TOKENS = 160;
export const SMART_PASTE_RAG_TOP_N = 3;

export function estimateSmartPasteTokens(text: string): number {
  const chars = text.trim().length;
  return chars === 0 ? 0 : Math.ceil(chars / 4);
}

export function isCodePaste(sample: string): boolean {
  if (sample.length < 20) return false;
  const markers = [
    /^\s*(import|from|export|const|let|var|class|interface|type|function)\b/m,
    /^\s*[{[]\s*$/m,
    /^\s*[}\]]\s*$/m,
    /=>/,
    /;\s*$/,
    /^\s*(if|for|while|switch|return|pub|fn|use|mod)\b/m,
  ];
  return sample.includes("\n") && markers.filter((marker) => marker.test(sample)).length >= 2;
}

export function chunkSmartPasteDocument(text: string): Array<Omit<SmartPasteRagChunk, "embedding">> {
  const targetChars = SMART_PASTE_RAG_CHUNK_TOKENS * 4;
  const overlapChars = SMART_PASTE_RAG_CHUNK_OVERLAP_TOKENS * 4;
  const normalized = text.replace(/\r\n/g, "\n").trim();
  if (!normalized) return [];

  const chunks: Array<Omit<SmartPasteRagChunk, "embedding">> = [];
  let start = 0;
  while (start < normalized.length) {
    const hardEnd = Math.min(normalized.length, start + targetChars);
    let end = hardEnd;
    if (hardEnd < normalized.length) {
      const boundary = normalized.lastIndexOf("\n\n", hardEnd);
      if (boundary > start + Math.floor(targetChars * 0.55)) {
        end = boundary;
      } else {
        const sentence = normalized.lastIndexOf(". ", hardEnd);
        if (sentence > start + Math.floor(targetChars * 0.55)) end = sentence + 1;
      }
    }
    const chunkText = normalized.slice(start, end).trim();
    if (chunkText) {
      chunks.push({
        id: `chunk-${chunks.length + 1}`,
        index: chunks.length,
        text: chunkText,
        tokenEstimate: estimateSmartPasteTokens(chunkText),
      });
    }
    if (end >= normalized.length) break;
    start = Math.max(0, end - overlapChars);
  }
  return chunks;
}

function cosineSimilarity(a: number[], b: number[]): number {
  const length = Math.min(a.length, b.length);
  if (length === 0) return 0;
  let dot = 0;
  let aNorm = 0;
  let bNorm = 0;
  for (let index = 0; index < length; index += 1) {
    const av = a[index] ?? 0;
    const bv = b[index] ?? 0;
    dot += av * bv;
    aNorm += av * av;
    bNorm += bv * bv;
  }
  if (aNorm === 0 || bNorm === 0) return 0;
  return dot / (Math.sqrt(aNorm) * Math.sqrt(bNorm));
}

export function retrieveSmartPasteRagChunks(
  rag: SmartPasteRagState | undefined,
  questionEmbedding: number[],
  topN = SMART_PASTE_RAG_TOP_N,
): SmartPasteRetrievedChunk[] {
  if (!rag || rag.status !== "ready" || !rag.chunks?.length) return [];
  return rag.chunks
    .map((chunk) => ({
      index: chunk.index,
      text: chunk.text,
      score: cosineSimilarity(chunk.embedding, questionEmbedding),
    }))
    .sort((left, right) => right.score - left.score || left.index - right.index)
    .slice(0, topN);
}

export function buildSmartPasteRagStateFromVectors(
  text: string,
  vectors: number[][],
  embeddingModelId: string,
): SmartPasteRagState {
  const chunks = chunkSmartPasteDocument(text);
  return {
    status: "ready",
    thresholdTokens: SMART_PASTE_RAG_TOKEN_THRESHOLD,
    chunkCount: chunks.length,
    embeddingModelId,
    chunks: chunks.map((chunk, index) => ({
      ...chunk,
      embedding: vectors[index] ?? [],
    })),
  };
}

export async function buildSmartPasteRagState(text: string): Promise<SmartPasteRagState> {
  const tokenEstimate = estimateSmartPasteTokens(text);
  if (tokenEstimate < SMART_PASTE_RAG_TOKEN_THRESHOLD) {
    return {
      status: "fallback",
      thresholdTokens: SMART_PASTE_RAG_TOKEN_THRESHOLD,
      chunkCount: 0,
      fallbackReason: "under-threshold",
    };
  }
  if (isCodePaste(text)) {
    return {
      status: "fallback",
      thresholdTokens: SMART_PASTE_RAG_TOKEN_THRESHOLD,
      chunkCount: 0,
      fallbackReason: "code-paste",
    };
  }
  const embeddingStatus = await getEmbeddingSidecarStatus().catch(() => null);
  if (!embeddingStatus?.loaded) {
    return {
      status: "fallback",
      thresholdTokens: SMART_PASTE_RAG_TOKEN_THRESHOLD,
      chunkCount: 0,
      fallbackReason: "no-embedding-model",
    };
  }
  const chunks = chunkSmartPasteDocument(text);
  if (chunks.length === 0) {
    return {
      status: "fallback",
      thresholdTokens: SMART_PASTE_RAG_TOKEN_THRESHOLD,
      chunkCount: 0,
      fallbackReason: "under-threshold",
    };
  }
  try {
    const batch = await embeddingEmbedTexts(chunks.map((chunk) => chunk.text));
    return buildSmartPasteRagStateFromVectors(text, batch.vectors, batch.modelId || embeddingStatus.modelId);
  } catch (error) {
    return {
      status: "fallback",
      thresholdTokens: SMART_PASTE_RAG_TOKEN_THRESHOLD,
      chunkCount: chunks.length,
      embeddingModelId: embeddingStatus.modelId,
      fallbackReason: "embedding-failed",
      error: describeError(error),
    };
  }
}

export async function prepareAttachmentRag(attachment: SmartPasteAttachment): Promise<SmartPasteAttachment> {
  if (attachment.mode !== "context") return attachment;
  const rag = await buildSmartPasteRagState(attachment.text);
  return rag.status === "ready" ? { ...attachment, rag } : { ...attachment, rag };
}

export async function prepareAttachmentsForSend(
  attachments: SmartPasteAttachment[],
  question: string,
): Promise<SmartPasteAttachment[]> {
  const ragAttachments = attachments.filter((attachment) => attachment.rag?.status === "ready");
  if (ragAttachments.length === 0) return attachments;

  const embeddingStatus = await getEmbeddingSidecarStatus().catch(() => null);
  if (!embeddingStatus?.loaded) return attachments;

  try {
    const questionBatch = await embeddingEmbedTexts([question]);
    const questionEmbedding = questionBatch.vectors[0];
    if (!questionEmbedding) return attachments;

    return attachments.map((attachment) => {
      if (attachment.rag?.status !== "ready") return attachment;
      const retrievedChunks = retrieveSmartPasteRagChunks(attachment.rag, questionEmbedding);
      return {
        ...attachment,
        retrievedChunkCount: retrievedChunks.length,
        retrievedChunks,
      };
    });
  } catch (error) {
    console.error("Failed to generate question embedding for RAG substitution", error);
    return attachments;
  }
}
