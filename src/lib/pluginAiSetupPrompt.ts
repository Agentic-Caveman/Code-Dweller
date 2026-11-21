export type PluginSourceKind = "github" | "git" | "directory";

export function pluginAiSetupPrompt({
  source,
  kind,
  pluginId,
  installed = false,
}: {
  source: string;
  kind: PluginSourceKind;
  pluginId?: string;
  installed?: boolean;
}): string {
  const location = source.trim();
  if (!location) throw new Error("Enter a plugin repository link or folder path first.");
  const kindLabel = kind === "directory" ? "Local folder" : kind === "github" ? "GitHub repository" : "Git repository";
  return [
    `Help me ${installed ? "finish installing and configuring" : "install and configure"} a third-party plugin for Code Dweller.`,
    "",
    ...(pluginId ? [`Plugin: ${pluginId}`] : []),
    `${kindLabel}: ${location}`,
    "",
    "Inspect the source and its installation instructions, then use Code Dweller's existing plugin installer and integrations where possible. Check what was actually registered and works. If automated import skips features I need, investigate how to configure or safely adapt those features for Code Dweller rather than assuming everything is compatible.",
    "",
    "Do not run unreviewed installer scripts or vendor hooks, reveal credentials, bypass Code Dweller permissions, or grant access without asking me. Ask for approval when an action requires it. Preserve working parts of the plugin and avoid unnecessary changes. Summarize what works, what still needs setup, and anything you couldn't verify.",
  ].join("\n");
}
