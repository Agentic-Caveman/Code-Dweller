import type {
  FlintCapabilityApproval,
  FlintCapabilityScanEntry,
} from "../ipc/flint";

export type ProgramSource = "automatic" | "manual";

export type ProgramDefinition = {
  command: string;
  label: string;
};

export type ProgramChoice = {
  executable: string | null;
  candidates: string[];
  selected: boolean;
  source: ProgramSource;
};

export const INITIAL_PROGRAMS: ProgramDefinition[] = [
  { command: "git", label: "Git" },
  { command: "cargo", label: "Cargo" },
  { command: "rustc", label: "Rust" },
  { command: "bun", label: "Bun" },
  { command: "node", label: "Node" },
  { command: "python", label: "Python" },
  { command: "python3", label: "Python 3" },
  { command: "rg", label: "Ripgrep" },
];

export function blankProgramChoices(source: ProgramSource): Record<string, ProgramChoice> {
  return Object.fromEntries(
    INITIAL_PROGRAMS.map(({ command }) => [
      command,
      { executable: null, candidates: [], selected: false, source },
    ]),
  );
}

export function choicesFromScan(
  entries: FlintCapabilityScanEntry[],
): Record<string, ProgramChoice> {
  const byCommand = new Map(entries.map((entry) => [entry.command, entry]));
  return Object.fromEntries(
    INITIAL_PROGRAMS.map(({ command }) => {
      const entry = byCommand.get(command);
      const candidates = entry?.candidates ?? (entry?.executable ? [entry.executable] : []);
      const executable = entry?.executable ?? candidates[0] ?? null;
      return [
        command,
        // Discovery is not permission. A user must opt in before these paths
        // are included in the allowlist passed to Flint.
        { executable, candidates, selected: false, source: "automatic" as const },
      ];
    }),
  );
}

export function withAutomaticProgramChoice(
  choices: Record<string, ProgramChoice>,
  command: string,
  executable: string,
): Record<string, ProgramChoice> {
  const choice = choices[command];
  if (!choice?.candidates.includes(executable)) return choices;
  return {
    ...choices,
    [command]: { ...choice, executable, source: "automatic" },
  };
}

export function withManualProgramChoice(
  choices: Record<string, ProgramChoice>,
  command: string,
  executable: string,
): Record<string, ProgramChoice> {
  return {
    ...choices,
    [command]: {
      executable,
      candidates: [executable, ...(choices[command]?.candidates ?? []).filter((candidate) => candidate !== executable)],
      selected: true,
      source: "manual",
    },
  };
}

export function withProgramApprovalSelection(
  choices: Record<string, ProgramChoice>,
  command: string,
  selected: boolean,
): Record<string, ProgramChoice> {
  const choice = choices[command];
  if (!choice?.executable) return choices;
  return { ...choices, [command]: { ...choice, selected } };
}

export function buildProgramApprovals(
  choices: Record<string, ProgramChoice>,
): FlintCapabilityApproval[] {
  return INITIAL_PROGRAMS.flatMap(({ command }) => {
    const choice = choices[command];
    if (!choice?.selected || !choice.executable) return [];
    return [{ command, executable: choice.executable, source: choice.source }];
  });
}
