import { invoke } from "../diagnostics/transitionInstrumentation";

export const FAST_MODE_COMMANDS = {
  listModels: "fast_mode_list_models",
  setModel: "fast_mode_set_model",
} as const;

/** Canonical catalog keys (`<kind>:<provider>:<model>`) of the models the user
 *  marked to run fast. */
export async function fastModeListModels(): Promise<string[]> {
  return invoke<string[]>(FAST_MODE_COMMANDS.listModels);
}

/** Mark or unmark one model; resolves to the whole set after the change. */
export async function fastModeSetModel(modelKey: string, enabled: boolean): Promise<string[]> {
  return invoke<string[]>(FAST_MODE_COMMANDS.setModel, { modelKey, enabled });
}
