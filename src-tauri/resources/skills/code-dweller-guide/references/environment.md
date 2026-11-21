# Code Dweller environment reference

## Interaction modes and boot prompts

Three main-agent modes, switchable with `/mode caveman | agentic | code`:

| Mode | Boot prompt | Character |
|---|---|---|
| Caveman | `<data>/boot/CAVEMAN.md` | default conversation mode |
| Agentic Caveman | `<data>/boot/AGENTIC_CAVEMAN.md` | autonomous-leaning agent |
| Code Dweller | `<data>/boot/CODE_DWELLER.md` | coding workflow mode |

Boot prompts are seeded on first run. Cave Workshop lists all three as main
Souls and allows independent, named versions for each. The selected active
version is written into the same `boot/*.md` path that the agent reads;
inactive versions do not change runtime behavior. The frontend owns the
base system message and passes it with each inference request.

## Souls and delegated agents

Worker souls (CODING, WRITER, RESEARCH, GENERALIST, GOALKEEPER, BROWSER) are
capability-bounded agent profiles. Manifests live in
`<data>/config/souls/<ID>.json`; prompts in `<data>/cavemen/<ID>.md`. The soul
capability matrix defines a hard ceiling of permitted tools per soul — a
manifest can only ever intersect that ceiling. Delegated runs receive a
durable capability lease recorded at dispatch. Inspect souls in Cave
Workshop. Plugins may declare agent manifests; those are recorded and listed
but do not grant any tool outside the matrix.
Soul versions live in `<data>/config/soul-versions/<ID>/` with an
`index.json` selection and separate Markdown bodies. The original Default
is retained after creating another version; "Use this Soul" activates the
selected version for new turns/delegations while keeping the existing runtime
prompt paths. The current turn is never rewritten retroactively.

## Sessions, Task Board, and the Cave

- One session = one JSON file `<data>/sessions/<sessionId>.json`; the projects
  registry is `<data>/config/projects.json`. Session IDs appear in the
  Session drawer and in execution log lines.
- Messaging bridges connect to existing conversations: use `/discord`,
  `/telegram`, or `/whatsapp` in the desktop session you want. Each bridge has
  exactly one saved tag; using its command in another session moves it there.
  Allowed senders share that session's history, model, workspace, and tools.
  Remote `/sessions`, `/session use`, and `/new` cannot change the connection.
  The desktop app must be running. Installation-wide program approval is a
  separate optional permission under Messaging Bridges.
- The Task Board (Pulse) is the recurring/scheduled work surface — distinct
  from a normal conversation. Loops created with `/loop <interval> <prompt>`
  are session-scoped recurring prompts.
- `the_cave/` in the project root is the agent artifact workspace (created on
  first run, gitignored).

## Data roots

| What | Where |
|---|---|
| Data root | `CODE_DWELLER_APP_DATA_ROOT` env, else `~/.codedweller` |
| Skills | `<data>/skills/` (+ `generated/`, `sandbox/`) |
| Command templates | `<data>/commands/` |
| Plugins | `<data>/plugins/` (packages), `<data>/plugins-data/` (mutable data) |
| Extension registry state | `<data>/config/extensions.json` |
| MCP servers | `<data>/config/mcp_servers.json` |
| Souls | `<data>/config/souls/`, prompts `<data>/cavemen/`, saved versions `<data>/config/soul-versions/` |
| Sessions | `<data>/sessions/` |
| Logs | `<data>/logs/execution-YYYY-MM-DD.log` (+ `logs/request-captures/`) |
| Boot prompts | `<data>/boot/` |

## Permission modes and boundaries

- Modes: **Ask** (prompt for privileged tool calls), **Autonomous**
  (pre-approved set), **FAFO** (ordinary calls skip confirmation; opt-in twice via `/fafo`
  then `/fafo confirm`). Switch with `/ask`, `/autonomous`, `/fafo`.
- Every tool call routes through the permission broker: durable-run lease →
  scoped allow-list → protected-policy routing → (when required) a blocking
  permission prompt the user answers with Allow once / Allow session /
  Standing / Deny.
- Protected boundaries (including host persistence and destructive OS actions)
  follow the user's protected-boundary policy even in FAFO: prompt, allow,
  read-only, or deny. Permission/classifier/gate authority mutation remains an
  absolute hard deny. No extension, hook, or skill can widen these policies.
- Containment: execution containment settings (`<data>/config/execution-containment-settings.json`)
  constrain command execution shells; the integrated shell setting selects
  the shell syntax for `run_command`. Unsupported shells are reported, never
  silently substituted.

## Approved runtimes

Command execution uses the user's configured integrated shell (Flint /
PowerShell / WSL2 family) under the containment settings above. Local model
inference runs through the bundled llama runtime (Model Control Center →
Local); frontier providers are configured in Model Control Center → Frontier.

## Logs and diagnostics

Runtime Logs viewer reads `<data>/logs/execution-*.log`. Every tool
execution, hook outcome, skill invocation, MCP state change, and slash
dispatch appends a typed event there and surfaces in the chat tool timeline.
`/compact` state and compaction memory live under `<data>/config/compact*.json`.
