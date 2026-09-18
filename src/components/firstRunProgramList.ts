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
      { executable: null, selected: false, source },
    ]),
  );
}

export function choicesFromScan(
  entries: FlintCapabilityScanEntry[],
): Record<string, ProgramChoice> {
  const byCommand = new Map(entries.map((entry) => [entry.command, entry.executable]));
  return Object.fromEntries(
    INITIAL_PROGRAMS.map(({ command }) => {
      const executable = byCommand.get(command) ?? null;
      return [
        command,
        { executable, selected: executable !== null, source: "automatic" as const },
      ];
    }),
  );
}

export function withManualProgramChoice(
  choices: Record<string, ProgramChoice>,
  command: string,
  executable: string,
): Record<string, ProgramChoice> {
  return {
    ...choices,
    [command]: { executable, selected: true, source: "manual" },
  };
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
