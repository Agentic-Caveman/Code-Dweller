import { invoke } from "../diagnostics/transitionInstrumentation";

export const EMBEDDING_COMMANDS = {
  embedTexts: "embedding_embed_texts",
} as const;

export interface EmbeddingBatch {
  modelId: string;
  vectors: number[][];
  dimensions: number;
}

export async function embeddingEmbedTexts(texts: string[]): Promise<EmbeddingBatch> {
  return invoke<EmbeddingBatch>(EMBEDDING_COMMANDS.embedTexts, { texts });
}
