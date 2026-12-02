import { invoke } from "../diagnostics/transitionInstrumentation";

export const PARSER_PROFILE_COMMANDS = {
  list: "parser_profiles_list",
  get: "parser_profiles_get",
  setEnabled: "parser_profiles_set_enabled",
  reset: "parser_profiles_reset",
  qualifyReplay: "parser_profiles_qualify_replay",
} as const;

export type ParserHintState = "observed" | "candidate" | "promoted" | "disabled";

export interface ParserReasoningTagHint {
  open: string;
  close: string;
  state: ParserHintState;
  count: number;
  distinctRequestCount: number;
  confidence: number;
  contradictionCount: number;
}

export interface ParserNamedHint {
  value: string;
  state: ParserHintState;
  count: number;
  distinctRequestCount: number;
  confidence: number;
  contradictionCount: number;
}

export interface ParserProfile {
  profileKey: string;
  provider: string;
  modelId: string;
  modelName?: string | null;
  schemaVersion: number;
  enabled: boolean;
  createdAt: string;
  updatedAt: string;
  observationCounts: Record<string, number>;
  preferredReasoningTags: ParserReasoningTagHint[];
  providerReasoningFields: ParserNamedHint[];
  toolCallShapeHints: ParserNamedHint[];
  repairPatternCounts: Record<string, number>;
  malformedPatternCounts: Record<string, number>;
  confidenceByHint: Record<string, number>;
  lastPromotedAt?: string | null;
  replay?: {
    version: number;
    profileKey: string;
    corpusSha256: string;
    pairs: [string, string][];
    caseCount: number;
    baselinePassed: number;
    candidatePassed: number;
    improvements: number;
    regressions: number;
    toolChanges: number;
    failedCases: string[];
    qualified: boolean;
    active: boolean;
    reason: string;
    liveApplications: number;
  } | null;
}

export interface ParserProfilesList {
  profiles: ParserProfile[];
  storePath: string;
}

export function parserProfilesList(): Promise<ParserProfilesList> {
  return invoke<ParserProfilesList>(PARSER_PROFILE_COMMANDS.list);
}

export function parserProfilesGet(profileKey: string): Promise<ParserProfile | null> {
  return invoke<ParserProfile | null>(PARSER_PROFILE_COMMANDS.get, { profileKey });
}

export function parserProfilesSetEnabled(profileKey: string, enabled: boolean): Promise<ParserProfile | null> {
  return invoke<ParserProfile | null>(PARSER_PROFILE_COMMANDS.setEnabled, {
    request: { profileKey, enabled },
  });
}

export function parserProfilesReset(profileKey: string): Promise<boolean> {
  return invoke<boolean>(PARSER_PROFILE_COMMANDS.reset, { profileKey });
}

export function parserProfilesQualifyReplay(profileKey: string): Promise<ParserProfile> {
  return invoke<ParserProfile>(PARSER_PROFILE_COMMANDS.qualifyReplay, { profileKey });
}
