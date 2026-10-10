import { invoke } from "../diagnostics/transitionInstrumentation";

export const EXECUTION_CAPACITY_COMMANDS = {
  get: "execution_capacity_get",
  useDefault: "execution_capacity_use_default",
  useCustom: "execution_capacity_use_custom",
  calibrate: "execution_capacity_calibrate",
  applyAuto: "execution_capacity_apply_auto",
} as const;

export type ExecutionCapacityMode = "default" | "custom" | "auto";

export interface ExecutionCapacityCalibration {
  logicalProcessors: number;
  processorIdentifier: string;
  totalMemoryBytes: number;
  measuredAt: string;
}

export interface ExecutionCapacityMeasurement {
  capacity: number;
  taskCount: number;
  wallMs: number;
  throughputPerSecond: number;
  hostCpuBusyPercent: number | null;
}

export interface ExecutionCapacityRecommendation {
  perHost: number;
  perProject: number;
  calibration: ExecutionCapacityCalibration;
  measurements: ExecutionCapacityMeasurement[];
}

export interface ExecutionCapacityStatus {
  mode: ExecutionCapacityMode;
  effectivePerHost: number;
  effectivePerProject: number;
  defaultPerHost: number;
  defaultPerProject: number;
  logicalProcessors: number;
  hardwareChanged: boolean;
  pendingRecommendation: ExecutionCapacityRecommendation | null;
}

export function executionCapacityGet(): Promise<ExecutionCapacityStatus> {
  return invoke<ExecutionCapacityStatus>(EXECUTION_CAPACITY_COMMANDS.get);
}

export function executionCapacityUseDefault(): Promise<ExecutionCapacityStatus> {
  return invoke<ExecutionCapacityStatus>(EXECUTION_CAPACITY_COMMANDS.useDefault);
}

export function executionCapacityUseCustom(
  perHost: number,
  perProject: number,
): Promise<ExecutionCapacityStatus> {
  return invoke<ExecutionCapacityStatus>(EXECUTION_CAPACITY_COMMANDS.useCustom, {
    perHost,
    perProject,
  });
}

export function executionCapacityCalibrate(): Promise<ExecutionCapacityRecommendation> {
  return invoke<ExecutionCapacityRecommendation>(EXECUTION_CAPACITY_COMMANDS.calibrate);
}

export function executionCapacityApplyAuto(): Promise<ExecutionCapacityStatus> {
  return invoke<ExecutionCapacityStatus>(EXECUTION_CAPACITY_COMMANDS.applyAuto);
}
