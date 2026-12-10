import { invoke } from "@tauri-apps/api/core";

export interface PlacementMeasurement {
  context?: number;
  pipeline_parallelism?: boolean | null;
  qualified?: boolean;
  conditions?: { shape: [number, number] };
  sample_pairs?: { id: string; conditions?: { shape: [number, number] } }[];
  split: number[];
  prefill_tps: number;
  decode_tps: number;
  samples: number;
  memory?: { start_free_bytes: number; min_free_bytes: number; reserve_bytes: number }[];
  load_mode?: "none" | "mmap";
  host_required_bytes?: number;
}

export interface PlacementPhaseTiming {
  name: string;
  seconds: number;
  success: boolean;
}

export interface PlacementEvidence {
  attempt: {
    id: string;
    modelId: string;
    status: string;
    context: number | null;
    workload: [number, number] | null;
    baseline: number[] | null;
    reference?: number[] | null;
    pid?: number | null;
    detail?: string | null;
    budget?: { split: number[]; device: number; usedBytes: number; availableBytes: number }[];
    trials?: {
      split: number[];
      result: string;
      detail: string | null;
      timing?: { totalSeconds: number; phases: PlacementPhaseTiming[] };
      reusedFromAttempt?: string;
    }[];
    phases?: PlacementPhaseTiming[];
    selected: number[] | null;
    selectedPipeline?: boolean | null;
    selectedLoadMode?: "none" | "mmap" | null;
    selectionSource: "measured" | "measured_ram" | "graph_heuristic" | "stock" | null;
    fitSeconds: number | null;
    ready: boolean;
    updatedAt: number;
  } | null;
  calibration: {
    prompt_tokens: number;
    generated_tokens: number;
    rows: PlacementMeasurement[];
    expanded: boolean;
    calibration_seconds: number | null;
  } | null;
  history: { total: number; requests: [number, number][] } | null;
  estimatedWorkload: [number, number] | null;
  recalibrationRequested: boolean;
  trialJournalPath?: string | null;
  nearMiss?: {
    split: number[];
    deficitBytes: number;
    availableBytes: number;
    weightBound?: boolean;
    actualAllocationBound?: boolean;
    devices?: {
      device: number;
      pci?: [number, number, number, number];
      requiredBytes: number;
      availableBytes: number;
      deficitBytes: number;
    }[];
  } | null;
}

export function placementEvidence(modelId: string) {
  return invoke<PlacementEvidence>("placement_optimization_evidence", { modelId });
}

export function requestPlacementRecalibration(modelId: string) {
  return invoke<void>("placement_optimization_recalibrate", { modelId });
}

/** Never mistake a previous load's persisted receipt for the current load. */
export function currentPlacementEvidence(
  evidence: PlacementEvidence,
  modelId: string,
  previousAttemptId: string | null,
): PlacementEvidence | null {
  const attempt = evidence.attempt;
  return attempt && attempt.modelId === modelId && attempt.id !== previousAttemptId
    ? evidence : null;
}
