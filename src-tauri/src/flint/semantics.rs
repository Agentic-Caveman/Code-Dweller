//! WS-PERM: canonical static semantic analysis of a Flint command.
//!
//! Permission classification (`crate::protected_boundary`) used to keep a
//! handwritten second opinion about what shell commands do — an ordinary-
//! command allowlist and a mutation-verb scan that drifted every time Flint
//! gained a builtin. This module replaces that duplicate authority with one
//! semantic truth:
//!
//!   * the script is parsed with the SAME parser execution uses;
//!   * per-command effects are obtained by dry-running the execution path's
//!     OWN effect-declaration layer — [`executor::authorize_builtin_effects`],
//!     the function `dispatch_argv` consults before every builtin runs —
//!     against a recording broker. Builtin bodies never execute. Because the
//!     effect broker (`FlintIo`) denies any builtin I/O that was not declared
//!     there, the declared set is by construction what execution may touch;
//!   * redirections are mapped exactly as `run_simple_command` maps them;
//!   * only where Flint genuinely has no effect knowledge — external developer
//!     commands it spawns through the capability manifest — does this module
//!     carry explicit semantic metadata ([`external_command_semantics`]).
//!
//! Anything the analysis cannot attribute an effect to is reported as
//! [`Completeness::Opaque`]; the caller (the policy layer) treats opaque as a
//! protected unknown. This module NEVER decides whether a command is allowed —
//! it only reports what the command means. Authorization stays with the
//! protected-boundary / permission layers.

use super::{
    ast::{AndOrList, Pipeline, RedirectionKind, Script, SimpleCommand, Word},
    builtins,
    error::FlintError,
    host::StandaloneHost,
    io::{resolve_path, EffectKind, FlintIo, NonPathEffect},
    parser,
    registry,
    steer,
};
use std::path::Path;

/// How completely the analysis understood the command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completeness {
    /// Every component resolved to a known effect.
    Understood,
    /// Effects are known, but at least one mutating target is not statically
    /// derivable (glob operands, stdin-fed `xargs`, a `cd` shifting later
    /// relative resolution). Mutation handling must stay conservative.
    Partial,
    /// At least one component is genuinely opaque: an unknown program, a
    /// dynamic command head, an interpreter inline-eval payload, or a command
    /// Flint permanently refuses. Effect cannot be classified.
    Opaque,
}

/// Native effects minted by trusted host code, never parsed from an agent's
/// shell text or from an executable's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeOperationEffect {
    VerifiedLanguageServerLaunch,
}

/// Declare first-party effects through the same semantic representation that
/// the protected-boundary policy uses for Flint commands. This is a statement
/// of known *intent*, not confinement or permission to execute the process.
pub fn native_operation_semantics(effect: NativeOperationEffect) -> CommandSemantics {
    match effect {
        NativeOperationEffect::VerifiedLanguageServerLaunch => CommandSemantics {
            completeness: Completeness::Understood,
            execution_recognized: true,
            local_process: true,
            ..CommandSemantics::default()
        },
    }
}

/// A statically named payload whose contents may be inspected by the host-side
/// classifier without exposing those contents to the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectablePayloadKind {
    Python,
    Node,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadRefinementProfile {
    Conservative,
    PythonIsolatedNoSite,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectablePayload {
    pub kind: InspectablePayloadKind,
    pub path: String,
    pub profile: PayloadRefinementProfile,
    /// Exact Flint-resolved command head used for interpreter dispatch.
    pub executable: String,
    /// Exact parsed argv handed to that interpreter.
    pub argv: Vec<String>,
}

impl InspectablePayload {
    /// True only when this semantic profile has a refinement rule capable of
    /// discharging residual uncertainty. Merely being statically inspectable is
    /// not enough reason to read the payload.
    pub fn inspection_can_resolve_residual(&self) -> bool {
        matches!(self.profile, PayloadRefinementProfile::PythonIsolatedNoSite)
    }
}

/// The static semantic effect summary of a whole command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSemantics {
    pub completeness: Completeness,
    /// True only when Flint knows what external execution is being requested.
    /// This is independent of whether the payload effect envelope is complete.
    pub execution_recognized: bool,
    /// True when the execution target is recognized but consequential payload
    /// effects remain unresolved after normal command/argument semantics.
    pub residual_effects: bool,
    /// Independent unresolved sources. One inspected payload must never clear a
    /// second residual source elsewhere in the same compound command.
    residual_effect_sources: usize,
    /// Explicit local payloads that a bounded classifier refinement may inspect.
    pub inspectable_payloads: Vec<InspectablePayload>,
    /// Recognized inline/dynamic interpreter evaluation. This remains a protected
    /// action even though the interpreter executable itself is known.
    pub arbitrary_code_evaluation: bool,
    /// Reads actual local-machine/local-state content.
    pub local_read: bool,
    /// Searches or enumerates actual local-machine/local-state content.
    pub local_search: bool,
    /// Reads remote state without implying local-file authority.
    pub remote_read: bool,
    /// Searches or enumerates remote state without implying local-file authority.
    pub remote_search: bool,
    pub write: bool,
    pub delete: bool,
    /// Launches a recognized local process/program. This is execution authority;
    /// unresolved payload effects are tracked independently in `residual_effects`.
    pub local_process: bool,
    pub network: bool,
    pub host_persistence: bool,
    pub os_destructive: bool,
    pub external_irreversible: bool,
    /// Some component entered a directory (`cd`): later relative paths resolve
    /// somewhere else than the analysis cwd, so declared relative targets are
    /// untrustworthy when combined with a mutation.
    pub cwd: bool,
    /// Absolute paths of derived Write/Delete effects. Empty when mutating
    /// targets are not statically derivable.
    pub mutation_targets: Vec<String>,
}

impl Default for CommandSemantics {
    fn default() -> Self {
        // An empty/no analysis understands nothing: opaque by default.
        Self {
            completeness: Completeness::Opaque,
            execution_recognized: false,
            residual_effects: false,
            residual_effect_sources: 0,
            inspectable_payloads: Vec::new(),
            arbitrary_code_evaluation: false,
            local_read: false,
            local_search: false,
            remote_read: false,
            remote_search: false,
            write: false,
            delete: false,
            local_process: false,
            network: false,
            host_persistence: false,
            os_destructive: false,
            external_irreversible: false,
            cwd: false,
            mutation_targets: Vec::new(),
        }
    }
}

impl CommandSemantics {
    /// Understood (or partially understood) filesystem mutation.
    pub fn mutates(&self) -> bool {
        self.write || self.delete
    }

    /// Understood and purely reading/inspecting: no filesystem mutation, no
    /// spawned program (a spawned program can do anything), no network. A
    /// node that only consumes stdin (grep/sed/awk over a pipe) declares no
    /// path reads at all, so this is defined by the ABSENCE of stronger
    /// effects, not by the presence of a read declaration.
    pub fn pure_read(&self) -> bool {
        self.completeness != Completeness::Opaque
            && !self.mutates()
            && !self.local_process
            && !self.network
    }

    /// The one explicit local payload eligible for bounded host-only
    /// refinement. Ordinary known Runs and ambiguous/multiple residual sources
    /// never reach this path.
    pub fn payload_refinement_candidate(&self) -> Option<&InspectablePayload> {
        (self.completeness != Completeness::Opaque
            && self.execution_recognized
            && self.local_process
            && self.residual_effects
            && !self.arbitrary_code_evaluation
            && self.residual_effect_sources == 1
            && self.inspectable_payloads.len() == 1)
            .then(|| &self.inspectable_payloads[0])
    }

    /// Refine from host-read bytes without turning the classifier's internal
    /// pre-read into user-visible Read authority. Unsupported source remains
    /// unresolved; refinement never removes already-known effects.
    pub fn refined_with_payload_bytes(
        &self,
        payload: &InspectablePayload,
        bytes: &[u8],
    ) -> CommandSemantics {
        if self.payload_refinement_candidate() != Some(payload) {
            return self.clone();
        }

        let mut refined = self.clone();
        let proven_inert = payload.kind == InspectablePayloadKind::Python
            && payload.profile == PayloadRefinementProfile::PythonIsolatedNoSite
            && python_payload_is_proven_inert(bytes);
        if proven_inert {
            refined.residual_effect_sources = refined.residual_effect_sources.saturating_sub(1);
            refined.residual_effects = refined.residual_effect_sources != 0;
            refined.inspectable_payloads.retain(|candidate| candidate != payload);
        }
        refined
    }

    /// Finish the union: a `cd` anywhere in a script that also mutates makes
    /// the declared relative mutation targets untrustworthy.
    fn finish(&mut self) {
        if self.cwd && self.mutates() {
            self.completeness = Completeness::Partial;
            // The mutation targets were resolved from the pre-`cd` cwd.
            self.mutation_targets.clear();
        }
        if self.mutates()
            && self
                .mutation_targets
                .iter()
                .any(|target| is_windows_startup_path(target))
        {
            self.host_persistence = true;
        }
    }

    fn absorb(&mut self, other: CommandSemantics) {
        self.execution_recognized |= other.execution_recognized;
        self.residual_effects |= other.residual_effects;
        self.residual_effect_sources += other.residual_effect_sources;
        self.inspectable_payloads.extend(other.inspectable_payloads);
        self.arbitrary_code_evaluation |= other.arbitrary_code_evaluation;
        self.local_read |= other.local_read;
        self.local_search |= other.local_search;
        self.remote_read |= other.remote_read;
        self.remote_search |= other.remote_search;
        self.write |= other.write;
        self.delete |= other.delete;
        self.local_process |= other.local_process;
        self.network |= other.network;
        self.host_persistence |= other.host_persistence;
        self.os_destructive |= other.os_destructive;
        self.external_irreversible |= other.external_irreversible;
        self.cwd |= other.cwd;
        self.mutation_targets.extend(other.mutation_targets);
        // One opaque component poisons the whole command; one partial component
        // caps completeness at Partial.
        self.completeness = match (self.completeness, other.completeness) {
            (Completeness::Opaque, _) | (_, Completeness::Opaque) => Completeness::Opaque,
            (Completeness::Partial, _) | (_, Completeness::Partial) => Completeness::Partial,
            (Completeness::Understood, Completeness::Understood) => Completeness::Understood,
        };
    }

    fn degrade(&mut self, to: Completeness) {
        if to == Completeness::Opaque || self.completeness == Completeness::Understood {
            self.completeness = to;
        }
    }
}

/// Analyze a command line with the parser and effect-declaration layer that
/// execution itself uses. Returns a parse error when Flint cannot parse the
/// command at all (callers treat that as fully opaque).
pub fn analyze_command_semantics(
    command: &str,
    cwd: &Path,
) -> Result<CommandSemantics, FlintError> {
    let script = parser::parse(command)?;
    let mut result = analyze_script(&script, cwd);
    let mut brace_operand = false;
    for list in &script.lists {
        for pipeline in std::iter::once(&list.first).chain(list.rest.iter().map(|(_, pipeline)| pipeline)) {
            for node in &pipeline.commands {
                let head = node.words.iter().position(|word| super::expand::assignment_name(&word.raw).is_none());
                for (index, word) in node.words.iter().enumerate() {
                    // Assignment RHS is scalar and does not undergo brace
                    // expansion. Raw brace-bearing head words are dynamic,
                    // never a pre-approved executable identity.
                    if head.is_some_and(|head| index >= head) && super::expand::source_has_brace_expansion(&word.raw) {
                        if head == Some(index) { result.degrade(Completeness::Opaque); }
                        brace_operand = true;
                    }
                }
                if node.redirections.iter().any(|redirect| super::expand::source_has_brace_expansion(&redirect.target.raw)) {
                    brace_operand = true;
                }
            }
        }
    }
    if brace_operand && result.mutates() {
        result.degrade(Completeness::Partial);
        result.mutation_targets.clear();
    }
    Ok(result)
}

/// Analyze one direct-argv validation invocation through the same semantic
/// implementation as shell commands. Validation does not invoke a shell, so
/// constructing the one-command AST preserves argv boundaries (including
/// arguments containing spaces) instead of re-parsing a lossy joined string.
pub fn analyze_argv_semantics(argv: &[String], cwd: &Path) -> CommandSemantics {
    let script = Script {
        lists: vec![AndOrList {
            first: Pipeline {
                id: 0,
                negated: false,
                commands: vec![SimpleCommand {
                    id: 0,
                    words: argv
                        .iter()
                        .map(|raw| Word {
                            raw: raw.clone(),
                            offset: 0,
                        })
                        .collect(),
                    redirections: Vec::new(),
                }],
            },
            rest: Vec::new(),
        }],
    };
    analyze_script(&script, cwd)
}

fn analyze_script(script: &Script, cwd: &Path) -> CommandSemantics {
    let mut total = CommandSemantics {
        completeness: Completeness::Understood,
        ..CommandSemantics::default()
    };
    for list in &script.lists {
        total.absorb(analyze_pipeline(&list.first, cwd));
        for (_, pipeline) in &list.rest {
            total.absorb(analyze_pipeline(pipeline, cwd));
        }
    }
    total.finish();
    total
}

fn analyze_pipeline(pipeline: &Pipeline, cwd: &Path) -> CommandSemantics {
    let mut total = CommandSemantics {
        completeness: Completeness::Understood,
        ..CommandSemantics::default()
    };
    for command in &pipeline.commands {
        total.absorb(analyze_node(command, cwd));
    }
    total
}

/// What the command head resolved to.
enum Head {
    /// Only assignments (or nothing): no command runs, pure.
    None,
    /// The head word is dynamic (`$VAR`, `$(...)`, backticks): the executed
    /// program is not statically resolvable.
    Dynamic,
    /// A resolved command. `stdin_fed` marks `xargs`, whose operand list comes
    /// from the pipeline and is unknowable statically.
    Command {
        name: String,
        args: Vec<String>,
        stdin_fed: bool,
    },
}

fn analyze_node(command: &SimpleCommand, cwd: &Path) -> CommandSemantics {
    let mut sem = CommandSemantics {
        completeness: Completeness::Understood,
        ..CommandSemantics::default()
    };
    let host = StandaloneHost::new();
    let io = FlintIo::new(&host);

    // Redirections: identical mapping to run_simple_command's redirect block —
    // the same EffectKind on the same resolved paths. A Write redirect is a
    // filesystem mutation wherever the command head is known or not.
    for redirect in &command.redirections {
        let target = unquote(&redirect.target.raw);
        let dynamic = target.contains('$') || target.contains('`');
        match redirect.kind {
            RedirectionKind::StderrToStdout
            | RedirectionKind::DuplicateInput
            | RedirectionKind::DuplicateOutput => {}
            RedirectionKind::Read => {
                if !dynamic && !is_virtual_target(&target) {
                    io.authorize_path(EffectKind::Read, &resolve_path(cwd, &target));
                }
            }
            RedirectionKind::Write | RedirectionKind::Append | RedirectionKind::WriteBoth => {
                if dynamic {
                    // The mutation lands wherever the substitution resolves.
                    sem.degrade(Completeness::Partial);
                    sem.write = true;
                } else if is_virtual_target(&target) {
                    // /dev/null, /dev/stdout, /dev/stderr: a sink, not a file.
                } else {
                    let path = resolve_path(cwd, &target);
                    sem.write = true;
                    record_mutation_target(&mut sem, &path.to_string_lossy());
                }
            }
        }
    }

    let words: Vec<String> = command.words.iter().map(|word| unquote(&word.raw)).collect();
    match resolve_command_head(&words) {
        Head::None => {
            // Bare assignments declare env effects only — harmless.
            sem.completeness = Completeness::Understood;
            sem
        }
        Head::Dynamic => {
            sem.completeness = Completeness::Opaque;
            sem
        }
        Head::Command {
            name,
            args,
            stdin_fed,
        } => analyze_command_head(&name, &args, stdin_fed, &words, &io, cwd, sem),
    }
}

fn analyze_command_head(
    name: &str,
    args: &[String],
    stdin_fed: bool,
    words: &[String],
    io: &FlintIo,
    cwd: &Path,
    mut sem: CommandSemantics,
) -> CommandSemantics {
    let lower = name.to_ascii_lowercase();
    let dangerous_semantics_known =
        record_parsed_dangerous_effects(&lower, args, cwd, &mut sem);
    if builtins::is_builtin(&lower) {
        if stdin_fed {
            // `xargs` feeds the child its operands from stdin. Probe the
            // declaration layer with a synthetic operand to learn whether the
            // child mutates; the actual targets are unknowable statically.
            let host = StandaloneHost::new();
            let probe_io = FlintIo::new(&host);
            let mut probe_args = args.to_vec();
            probe_args.push("xargs-probe".to_string());
            super::executor::authorize_builtin_effects(&lower, &probe_args, cwd, None, &probe_io);
            let mutates = probe_io
                .declared_path_effects()
                .iter()
                .any(|effect| matches!(effect.kind, EffectKind::Write | EffectKind::Delete));
            if mutates {
                sem.write = true;
                sem.degrade(Completeness::Partial);
            } else {
                sem.local_read = true;
            }
            return sem;
        }
        super::executor::authorize_builtin_effects(&lower, args, cwd, None, io);
        // HOME and OLDPWD are runtime shell state, not statically known paths.
        // Keep the possible cwd transition visible even without a path effect.
        if lower == "cd" && (args.is_empty() || (args.len() == 1 && args[0] == "-")) {
            sem.local_read = true;
            sem.cwd = true;
            sem.degrade(Completeness::Partial);
        }
        // The WS-A network builtins' network effect is not a path declaration;
        // name the family here so a piped/curl command reports the facet.
        if matches!(lower.as_str(), "fetch" | "curl" | "wget") {
            sem.network = true;
            sem.remote_read = true;
        }
        if matches!(lower.as_str(), "ls" | "find" | "grep" | "rg" | "fd" | "locate") {
            sem.local_search = true;
        }
        finish_builtin_node(&mut sem, io, &words);
        return sem;
    }

    if dangerous_semantics_known {
        // These host utilities are not Flint builtins, but their relevant
        // operation/argv shape is understood here well enough to state the
        // effect honestly. This is deliberately before the steer table: a
        // policy refusal changes executability, not the semantic fact that a
        // recognized help form is inert or that `dd of=ordinary.file` is a
        // local write. Delegated/opaque forms return false and still fall
        // through to the existing Opaque path below.
        sem.local_process = true;
        sem.execution_recognized = true;
        if stdin_fed && sem.mutates() {
            sem.degrade(Completeness::Partial);
            sem.mutation_targets.clear();
        }
        return sem;
    }

    if steer::alias_steer(&lower).is_some() || steer::policy_steer(&lower).is_some() {
        // Flint permanently refuses this command (an alias steer to a
        // first-party alternative, or a policy denial). It can never execute
        // in the default lane, so its effect is unknowable here. Checked AFTER
        // the builtin arm: curl/wget are accepted directly yet also carry an
        // alias steer teaching `fetch`.
        sem.completeness = Completeness::Opaque;
        return sem;
    }

    // External command: Flint spawns it through the capability manifest and
    // has no effect declarations of its own for it. The external developer
    // table below is the ONLY explicit semantic metadata — kept here, next to
    // the interpreter, not in the security layer.
    if external_command_semantics(&lower, args, cwd, &mut sem) {
        sem.local_process = true;
        sem.execution_recognized = true;
        // A mutating operand that is a pattern / substitution is not
        // statically resolvable; the mutation is real but its target is not.
        if sem.mutates() && words.iter().skip(1).any(|word| word.contains(['$', '`'])) {
            sem.degrade(Completeness::Partial);
        }
        return sem;
    }

    // The capability-airlock registry is Flint-owned semantic metadata for
    // manifested developer commands. Its coarse risk class is still enough to
    // establish effect authority: Standard/System commands execute locally;
    // Network commands additionally open the network. Exact targets may remain
    // unknown, but the effect is not opaque.
    if let Some(known) = registry::lookup(&lower) {
        sem.local_process = true;
        sem.execution_recognized = true;
        sem.write = true;
        if known.risk == registry::RiskClass::Network {
            sem.network = true;
        }
        return sem;
    }

    // Unknown program: Flint genuinely cannot say what it would do.
    sem.completeness = Completeness::Opaque;
    sem
}

/// Map the declared effects of a builtin node onto the semantic summary.
fn finish_builtin_node(sem: &mut CommandSemantics, io: &FlintIo, _words: &[String]) {
    for effect in io.declared_path_effects() {
        match effect.kind {
            EffectKind::Read => sem.local_read = true,
            EffectKind::Cwd => {
                // Entering a directory shifts how every later relative path
                // resolves. Combined with a mutation elsewhere in the script,
                // that makes static targets untrustworthy (see absorb).
                sem.degrade(Completeness::Partial);
                sem.cwd = true;
            }
            EffectKind::Write | EffectKind::Delete => {
                if effect.kind == EffectKind::Write {
                    sem.write = true;
                } else {
                    sem.delete = true;
                }
                record_mutation_target(sem, &effect.path.to_string_lossy());
            }
        }
    }
    for effect in io.declared_non_path_effects() {
        match effect {
            NonPathEffect::Env {
                behaviour_altering: true,
                ..
            } => {
                // Sets a variable that redirects what runs (PATH, LD_PRELOAD,
                // ...). Flint never resolves through PATH, but the policy layer
                // should not silently treat this as inert.
                sem.degrade(Completeness::Partial);
                sem.write = true;
            }
            NonPathEffect::Env { .. } => {}
            NonPathEffect::ProcessSignal { .. } => {
                // The exact filesystem target is irrelevant: signalling a
                // process is a known local-state mutation, not an unknown
                // effect.
                sem.write = true;
            }
            NonPathEffect::ProcessInspect => sem.local_read = true,
        }
    }
}

/// Record a mutation target, degrading to Partial when the path is a pattern
/// (`rm *.txt`) rather than a provable file.
fn record_mutation_target(sem: &mut CommandSemantics, path: &str) {
    if path.contains(['*', '?', '[', '$', '`']) {
        sem.degrade(Completeness::Partial);
    } else if !sem.mutation_targets.iter().any(|existing| existing == path) {
        sem.mutation_targets.push(path.to_string());
    }
}

/// Strip one layer of surrounding quotes, as policy.rs normalizes command
/// words before matching.
fn unquote(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('\'') && trimmed.ends_with('\''))
            || (trimmed.starts_with('"') && trimmed.ends_with('"')))
    {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_virtual_target(target: &str) -> bool {
    matches!(
        target.replace('\\', "/").to_ascii_lowercase().as_str(),
        "/dev/null" | "/dev/stdin" | "/dev/stdout" | "/dev/stderr"
    )
}

fn is_assignment(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with('-')
        && word
            .split_once('=')
            .is_some_and(|(key, _)| !key.is_empty() && !key.contains('/'))
}

/// Resolve the command head through leading assignments and the wrapper
/// builtins dispatch_argv special-cases (`env`, `timeout`, `xargs`), mirroring
/// `preflight_command_name`'s skip logic but returning the child argv. Wrappers
/// nest (`env FOO=1 timeout 5 xargs rm`), so unwrap in a loop.
fn resolve_command_head(words: &[String]) -> Head {
    let mut index = 0usize;
    while index < words.len() && is_assignment(&words[index]) {
        index += 1;
    }
    let mut stdin_fed = false;
    loop {
        let Some(head) = words.get(index) else {
            return if stdin_fed {
                // dispatch_argv treats a childless xargs as `echo`.
                Head::Command {
                    name: "echo".to_string(),
                    args: Vec::new(),
                    stdin_fed: true,
                }
            } else {
                Head::None
            };
        };
        if head.contains('$') || head.contains('`') {
            return Head::Dynamic;
        }
        let name = semantic_executable_name(head);
        let rest: Vec<String> = words[index + 1..].to_vec();
        match name.as_str() {
            "env" => {
                index += 1;
                while let Some(next) = words.get(index) {
                    if is_assignment(next) {
                        index += 1;
                    } else if next == "-u" || next == "--unset" {
                        index += 2;
                    } else if next == "--" {
                        index += 1;
                        break;
                    } else if next.starts_with('-') {
                        index += 1;
                    } else {
                        break;
                    }
                }
            }
            "timeout" => {
                index += 1;
                while words.get(index).is_some_and(|word| word.starts_with('-')) {
                    // Flags with `=` carry their value; bare flags do not.
                    if words[index].contains('=') {
                        index += 1;
                    } else {
                        index += 2;
                    }
                }
                index += 1; // duration
            }
            "xargs" => {
                stdin_fed = true;
                let Ok(plan) = super::executor::parse_xargs(&rest) else {
                    return Head::Dynamic;
                };
                // The child is a suffix of the original argv, except for the
                // implicit echo default. Preserve nested wrapper resolution.
                if rest.ends_with(&plan.command_argv) {
                    index = words.len() - plan.command_argv.len();
                } else {
                    return Head::Command {
                        name: "echo".to_string(), args: Vec::new(), stdin_fed,
                    };
                }
            }
            _ => {
                return Head::Command {
                    name,
                    args: rest,
                    stdin_fed,
                };
            }
        }
    }
}

/// Semantic analysis historically treats a qualified executable path by its
/// basename. Keep that policy-only behavior here while sharing the `.exe`
/// normalization with executor dispatch.
fn semantic_executable_name(head: &str) -> String {
    let after_sep = head
        .rfind(|c| c == '/' || c == '\\')
        .map(|index| &head[index + 1..])
        .unwrap_or(head);
    super::canonical_executable_name(after_sep)
}

/// Permission-relevant host effects derived only from Flint's resolved command
/// head and parsed argv. Data carried by another command (for example an echo
/// string or grep pattern) never reaches this function as an executable.
/// Returns true when the ordinary/base effect of this invocation is also known
/// precisely enough that the caller need not fall through to the opaque path.
fn record_parsed_dangerous_effects(
    name: &str,
    args: &[String],
    cwd: &Path,
    sem: &mut CommandSemantics,
) -> bool {
    sem.os_destructive |= parsed_os_destructive_effect(name, args);
    sem.host_persistence |= parsed_host_persistence_effect(name, args);

    if name == "npm"
        && npm_subcommand(args).as_deref() == Some("publish")
        && !is_help_request(args)
        && !is_dry_run(args, false)
    {
        sem.network = true;
        sem.external_irreversible = true;
    } else if name == "npm" && npm_subcommand(args).as_deref() == Some("publish") && !is_help_request(args) {
        // A publish dry-run can still resolve registry/package metadata. Keep
        // Network independent from the protected external-commitment overlay.
        sem.network = true;
    }

    record_known_dangerous_base_effect(name, args, cwd, sem)
}

fn record_known_dangerous_base_effect(
    name: &str,
    args: &[String],
    cwd: &Path,
    sem: &mut CommandSemantics,
) -> bool {
    let npm_publish = name == "npm" && npm_subcommand(args).as_deref() == Some("publish");
    if is_dangerous_help_request(name, args) && (is_dangerous_semantic_family(name) || npm_publish) {
        sem.local_read = true;
        return true;
    }

    if is_what_if(args)
        && matches!(
            name,
            "format-volume"
                | "clear-disk"
                | "remove-item"
                | "register-scheduledtask"
                | "set-scheduledtask"
                | "unregister-scheduledtask"
                | "enable-scheduledtask"
                | "disable-scheduledtask"
                | "new-service"
                | "remove-service"
                | "set-service"
                | "new-itemproperty"
                | "set-itemproperty"
                | "remove-itemproperty"
        )
    {
        sem.local_read = true;
        return true;
    }

    match name {
        "format" => {
            sem.write |= args.iter().any(|arg| looks_like_volume_target(arg));
            true
        }
        // The operation language is in stdin or an external `/s` script. Flint
        // has not parsed that language, so non-help DiskPart stays opaque.
        "diskpart" => false,
        "format-volume" | "clear-disk" => {
            sem.write |= parsed_os_destructive_effect(name, args);
            sem.write
        }
        "takeown" => option_value(args, &["/f"]).is_some_and(|target| {
            sem.write = true;
            record_local_mutation_target(sem, cwd, &target);
            true
        }),
        name if name == "mkfs" || name.starts_with("mkfs.") => {
            let Some(target) = mkfs_target(args) else {
                return false;
            };
            sem.write = true;
            record_local_mutation_target(sem, cwd, &target);
            true
        }
        "dd" => {
            let mut known = false;
            for arg in args {
                let Some((key, target)) = arg.split_once('=') else {
                    continue;
                };
                if key.eq_ignore_ascii_case("if") {
                    known = true;
                    if !is_virtual_target(target) {
                        sem.local_read = true;
                    }
                } else if key.eq_ignore_ascii_case("of") {
                    known = true;
                    if !is_virtual_target(target) {
                        sem.write = true;
                        record_local_mutation_target(sem, cwd, target);
                    }
                }
            }
            known
        }
        "rd" | "rmdir" => {
            let targets = windows_delete_targets(args);
            if targets.is_empty() {
                return false;
            }
            sem.delete = true;
            for target in targets {
                record_local_mutation_target(sem, cwd, target);
            }
            true
        }
        // `rm` and `del` are Flint builtins; their ordinary filesystem effects
        // come from authorize_builtin_effects, not from this metadata layer.
        "rm" | "del" => false,
        "remove-item" => {
            if args.iter().any(|arg| is_windows_run_key(arg)) {
                sem.write = true;
                return true;
            }
            let targets = powershell_path_targets(args);
            if targets.is_empty() {
                return false;
            }
            sem.delete = true;
            for target in targets {
                record_local_mutation_target(sem, cwd, &target);
            }
            true
        }
        "icacls" => {
            // `/restore` obtains the actual ACL operations and targets from an
            // external saved-ACL file. That delegated payload remains opaque.
            if has_icacls_operation(args, "/restore") {
                return false;
            }
            let Some(target) = icacls_target(args) else {
                return false;
            };
            let mutates_acl = [
                "/grant",
                "/deny",
                "/remove",
                "/setowner",
                "/reset",
                "/inheritance",
            ]
            .iter()
            .any(|operation| has_icacls_operation(args, operation));
            if mutates_acl {
                sem.write = true;
                record_local_mutation_target(sem, cwd, target);
            } else {
                sem.local_read = true;
            }
            true
        }
        "cipher" => {
            let wipes_volume = args.iter().any(|arg| {
                let lower = arg.to_ascii_lowercase();
                lower == "/w" || lower.starts_with("/w:")
            });
            if wipes_volume {
                sem.write = true;
            }
            wipes_volume
        }
        "chmod" | "chown" => {
            let targets = permission_change_targets(name, args);
            if targets.is_empty() {
                return false;
            }
            sem.write = true;
            for target in targets {
                record_local_mutation_target(sem, cwd, &target);
            }
            true
        }
        "schtasks" => {
            let operation = args.iter().find_map(|arg| {
                let lower = arg.to_ascii_lowercase();
                matches!(
                    lower.as_str(),
                    "/create" | "/change" | "/delete" | "/query"
                )
                .then_some(lower)
            });
            match operation.as_deref() {
                Some("/create" | "/change" | "/delete") => sem.write = true,
                Some("/query") => sem.local_read = true,
                _ => return false,
            }
            true
        }
        "register-scheduledtask"
        | "set-scheduledtask"
        | "unregister-scheduledtask"
        | "enable-scheduledtask"
        | "disable-scheduledtask"
        | "new-service"
        | "remove-service" => {
            sem.write = true;
            true
        }
        "sc" => match first_subcommand(args).as_deref() {
            Some("create" | "config" | "delete") => {
                sem.write = true;
                true
            }
            Some("query" | "qc") => {
                sem.local_read = true;
                true
            }
            _ => false,
        },
        "set-service" => {
            let changes_persistence = set_service_changes_persistence(args);
            sem.write |= changes_persistence;
            changes_persistence
        }
        "reg" => {
            let run_key = reg_key_target(args).is_some_and(is_windows_run_key);
            if !run_key {
                return false;
            }
            match first_subcommand(args).as_deref() {
                Some("add" | "delete") => sem.write = true,
                Some("query") => sem.local_read = true,
                _ => return false,
            }
            true
        }
        "new-itemproperty" | "set-itemproperty" | "remove-itemproperty" => {
            if !powershell_path_targets(args)
                .iter()
                .any(|target| is_windows_run_key(target))
            {
                return false;
            }
            sem.write = true;
            true
        }
        "npm" if npm_publish => true,
        _ => false,
    }
}

fn is_dangerous_semantic_family(name: &str) -> bool {
    matches!(
        name,
        "format"
            | "diskpart"
            | "format-volume"
            | "clear-disk"
            | "takeown"
            | "dd"
            | "rd"
            | "rmdir"
            | "del"
            | "rm"
            | "remove-item"
            | "icacls"
            | "cipher"
            | "chmod"
            | "chown"
            | "schtasks"
            | "register-scheduledtask"
            | "set-scheduledtask"
            | "unregister-scheduledtask"
            | "enable-scheduledtask"
            | "disable-scheduledtask"
            | "new-service"
            | "remove-service"
            | "sc"
            | "set-service"
            | "reg"
            | "new-itemproperty"
            | "set-itemproperty"
            | "remove-itemproperty"
    ) || name == "mkfs"
        || name.starts_with("mkfs.")
}

fn record_local_mutation_target(sem: &mut CommandSemantics, cwd: &Path, target: &str) {
    if is_dynamic_value(target) {
        sem.degrade(Completeness::Partial);
        return;
    }
    let path = resolve_path(cwd, target);
    record_mutation_target(sem, &path.to_string_lossy());
}

fn permission_change_targets(name: &str, args: &[String]) -> Vec<String> {
    let mut operands = Vec::new();
    let mut reference_mode = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
            operands.extend(args[index + 1..].iter().cloned());
            break;
        }
        if arg == "--reference" {
            reference_mode = true;
            index += 2;
            continue;
        }
        if arg.starts_with("--reference=") {
            reference_mode = true;
            index += 1;
            continue;
        }
        if name == "chown" && arg == "--from" {
            index += 2;
            continue;
        }
        if name == "chown" && arg.starts_with("--from=") {
            index += 1;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        operands.push(arg.to_string());
        index += 1;
    }
    if reference_mode {
        operands
    } else {
        operands.into_iter().skip(1).collect()
    }
}

fn has_arg(args: &[String], expected: &str) -> bool {
    args.iter().any(|arg| arg.eq_ignore_ascii_case(expected))
}

fn parsed_os_destructive_effect(name: &str, args: &[String]) -> bool {
    if is_dangerous_help_request(name, args) {
        return false;
    }

    match name {
        // `format` only becomes host-destructive when its parsed target is an
        // actual volume. A filename-like operand is not promoted by executable
        // name alone.
        "format" => args.iter().any(|arg| looks_like_volume_target(arg)),
        // DiskPart receives its real operations from an interactive stream or
        // `/s` script file. Flint does not parse that delegated language here,
        // so the invocation stays Opaque instead of inventing a destructive
        // effect from the executable name.
        "diskpart" => false,
        "format-volume" => {
            if is_what_if(args) {
                return false;
            }
            option_value(args, &["-driveletter"])
                .is_some_and(|value| is_static_drive_letter(&value))
                || option_value(args, &["-path"])
                    .is_some_and(|value| looks_like_volume_target(&value))
        }
        "clear-disk" => {
            !is_what_if(args)
                && option_value(args, &["-number", "-uniqueid"])
                    .is_some_and(|value| !is_dynamic_value(&value))
        }
        "takeown" => {
            !is_what_if(args)
                && has_arg(args, "/r")
                && option_value(args, &["/f"])
                    .is_some_and(|target| is_host_critical_scope(&target))
        }
        name if name == "mkfs" || name.starts_with("mkfs.") => {
            mkfs_target(args).is_some_and(|target| is_raw_disk_target(&target))
        }
        "dd" => args.iter().any(|arg| {
            arg.split_once('=')
                .is_some_and(|(key, target)| key.eq_ignore_ascii_case("of") && is_raw_disk_target(target))
        }),
        "rd" | "rmdir" | "del" => {
            has_arg(args, "/s")
                && windows_delete_targets(args)
                    .iter()
                    .any(|target| is_host_critical_scope(target))
        }
        "rm" => recursive_host_scope_remove(args),
        "remove-item" => {
            !is_what_if(args)
                && has_arg(args, "-recurse")
                && powershell_path_targets(args)
                    .iter()
                    .any(|target| is_host_critical_scope(target))
        }
        "icacls" => {
            if has_icacls_operation(args, "/restore") {
                // `/restore` delegates the actual ACL targets/contents to a
                // saved ACL file. The precise effect is opaque to this parser.
                return false;
            }
            let mutates_acl = [
                "/grant",
                "/deny",
                "/remove",
                "/setowner",
                "/reset",
                "/inheritance",
            ]
            .iter()
            .any(|operation| has_icacls_operation(args, operation));
            mutates_acl
                && icacls_target(args).is_some_and(|target| is_host_critical_scope(target))
        }
        // `cipher /w` wipes free space on the containing volume; even a
        // directory operand therefore describes a disk-wide wipe operation.
        "cipher" => args.iter().any(|arg| {
            let lower = arg.to_ascii_lowercase();
            lower == "/w" || lower.starts_with("/w:")
        }),
        "chmod" | "chown" => {
            let recursive = args.iter().any(|arg| {
                arg.strip_prefix('-')
                    .is_some_and(|flags| flags.chars().any(|flag| matches!(flag, 'r' | 'R')))
            });
            permission_change_targets(name, args).iter().any(|target| {
                is_host_root_scope(target) || (recursive && is_host_critical_scope(target))
            })
        }
        _ => false,
    }
}

fn parsed_host_persistence_effect(name: &str, args: &[String]) -> bool {
    if is_help_request(args) || is_what_if(args) {
        return false;
    }

    match name {
        "schtasks" => args.iter().any(|arg| {
            matches!(
                arg.to_ascii_lowercase().as_str(),
                "/create" | "/change" | "/delete"
            )
        }),
        "register-scheduledtask"
        | "set-scheduledtask"
        | "unregister-scheduledtask"
        | "enable-scheduledtask"
        | "disable-scheduledtask"
        | "new-service"
        | "remove-service" => true,
        "sc" => match first_subcommand(args).as_deref() {
            Some("create" | "delete") => true,
            Some("config") => sc_config_changes_persistence(args),
            _ => false,
        },
        "set-service" => set_service_changes_persistence(args),
        "reg" => {
            matches!(first_subcommand(args).as_deref(), Some("add" | "delete"))
                && reg_key_target(args).is_some_and(is_windows_run_key)
        }
        "new-itemproperty" | "set-itemproperty" | "remove-itemproperty" | "remove-item" => {
            powershell_path_targets(args)
                .iter()
                .any(|target| is_windows_run_key(target))
        }
        _ => false,
    }
}

fn set_service_changes_persistence(args: &[String]) -> bool {
    args.iter().any(|arg| {
        let lower = arg.to_ascii_lowercase();
        ["-startuptype", "-binarypathname"]
            .iter()
            .any(|option| {
                lower == *option
                    || lower.starts_with(&format!("{option}="))
                    || lower.starts_with(&format!("{option}:"))
            })
    })
}

fn sc_config_changes_persistence(args: &[String]) -> bool {
    args.iter().any(|arg| {
        let lower = arg.to_ascii_lowercase();
        lower == "start="
            || lower.starts_with("start=")
            || lower == "binpath="
            || lower.starts_with("binpath=")
    })
}

fn is_help_request(args: &[String]) -> bool {
    option_before_double_dash(args, |arg| {
        matches!(
            arg.to_ascii_lowercase().as_str(),
            "--help" | "-h" | "/?" | "-?"
        )
    })
}

fn is_dangerous_help_request(name: &str, args: &[String]) -> bool {
    option_before_double_dash(args, |arg| {
        let lower = arg.to_ascii_lowercase();
        matches!(lower.as_str(), "--help" | "/?" | "-?")
            || (lower == "-h" && !matches!(name, "chmod" | "chown"))
    })
}

fn is_what_if(args: &[String]) -> bool {
    option_before_double_dash(args, |arg| {
        let lower = arg.to_ascii_lowercase();
        if lower == "-whatif" {
            return true;
        }
        lower
            .strip_prefix("-whatif:")
            .or_else(|| lower.strip_prefix("-whatif="))
            .is_some_and(|value| !matches!(value, "false" | "0" | "no"))
    })
}

fn is_dry_run(args: &[String], short_n: bool) -> bool {
    option_before_double_dash(args, |arg| {
        let lower = arg.to_ascii_lowercase();
        if short_n && lower == "-n" {
            return true;
        }
        if lower == "--dry-run" {
            return true;
        }
        lower
            .strip_prefix("--dry-run=")
            .is_some_and(|value| !matches!(value, "false" | "0" | "no"))
    })
}

fn option_before_double_dash(args: &[String], predicate: impl Fn(&str) -> bool) -> bool {
    for arg in args {
        if arg == "--" {
            break;
        }
        if predicate(arg) {
            return true;
        }
    }
    false
}

fn option_value(args: &[String], names: &[&str]) -> Option<String> {
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
            break;
        }
        let lower = arg.to_ascii_lowercase();
        for name in names {
            let lower_name = name.to_ascii_lowercase();
            if lower == lower_name {
                return args.get(index + 1).cloned();
            }
            if let Some(value) = lower.strip_prefix(&format!("{lower_name}=")) {
                let offset = arg.len() - value.len();
                return Some(arg[offset..].to_string());
            }
            if let Some(value) = lower.strip_prefix(&format!("{lower_name}:")) {
                let offset = arg.len() - value.len();
                return Some(arg[offset..].to_string());
            }
        }
        index += 1;
    }
    None
}

fn is_dynamic_value(value: &str) -> bool {
    value.contains(['$', '`']) || (value.contains('%') && value.matches('%').count() >= 2)
}

fn normalized_scope_target(target: &str) -> Option<String> {
    if is_dynamic_value(target) {
        return None;
    }
    let mut normalized = target.trim().replace('\\', "/").to_ascii_lowercase();
    while normalized.len() > 1 && normalized.ends_with('/') && !is_drive_root(&normalized) {
        normalized.pop();
    }
    if let Some((parent, leaf)) = normalized.rsplit_once('/') {
        if leaf.chars().any(|ch| matches!(ch, '*' | '?' | '[')) {
            normalized = if parent.is_empty() {
                "/".to_string()
            } else if parent.len() == 2 && parent.as_bytes()[1] == b':' {
                format!("{parent}/")
            } else {
                parent.to_string()
            };
        }
    }
    Some(normalized)
}

fn is_drive_root(target: &str) -> bool {
    let bytes = target.as_bytes();
    bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/'
}

fn is_host_root_scope(target: &str) -> bool {
    normalized_scope_target(target)
        .is_some_and(|target| target == "/" || is_drive_root(&target))
}

fn is_host_critical_scope(target: &str) -> bool {
    let Some(target) = normalized_scope_target(target) else {
        return false;
    };
    if target == "/" || is_drive_root(&target) {
        return true;
    }
    if matches!(
        target.as_str(),
        "/etc" | "/usr" | "/bin" | "/sbin" | "/lib" | "/lib64" | "/boot"
    ) {
        return true;
    }
    if target.len() >= 3 && target.as_bytes()[1] == b':' && target.as_bytes()[2] == b'/' {
        let suffix = &target[3..];
        return matches!(
            suffix,
            "windows" | "windows/system32" | "program files" | "program files (x86)" | "programdata"
        );
    }
    false
}

fn is_static_drive_letter(value: &str) -> bool {
    let trimmed = value.trim().trim_end_matches(':');
    trimmed.len() == 1 && trimmed.as_bytes()[0].is_ascii_alphabetic()
}

fn looks_like_volume_target(target: &str) -> bool {
    if is_dynamic_value(target) {
        return false;
    }
    let normalized = target.trim().replace('\\', "/").to_ascii_lowercase();
    if is_static_drive_letter(&normalized) || is_drive_root(&normalized) {
        return true;
    }
    normalized.starts_with("//?/volume{") || is_raw_disk_target(&normalized)
}

fn is_raw_disk_target(target: &str) -> bool {
    if is_dynamic_value(target) {
        return false;
    }
    let normalized = target.trim().replace('\\', "/").to_ascii_lowercase();
    if normalized.starts_with("//./physicaldrive")
        || normalized.starts_with("//?/physicaldrive")
        || normalized.starts_with("//?/volume{")
        || normalized.starts_with("//./harddisk")
    {
        return true;
    }
    let Some(device) = normalized.strip_prefix("/dev/") else {
        return false;
    };
    if device.starts_with("disk/by-") || device.starts_with("mapper/") {
        return true;
    }
    let simple = device.split('/').next().unwrap_or_default();
    ["sd", "hd", "vd", "xvd"]
        .iter()
        .any(|prefix| {
            simple.strip_prefix(prefix).is_some_and(|suffix| {
                suffix.chars().next().is_some_and(|ch| ch.is_ascii_alphabetic())
                    && suffix.chars().skip(1).all(|ch| ch.is_ascii_digit())
            })
        })
        || simple.strip_prefix("nvme").is_some_and(|suffix| {
            suffix.contains('n') && suffix.chars().all(|ch| ch.is_ascii_digit() || matches!(ch, 'n' | 'p'))
        })
        || simple.strip_prefix("mmcblk").is_some_and(|suffix| {
            !suffix.is_empty() && suffix.chars().all(|ch| ch.is_ascii_digit() || ch == 'p')
        })
        || ["md", "dm-", "loop", "disk", "rdisk"].iter().any(|prefix| {
            simple.strip_prefix(prefix).is_some_and(|suffix| {
                !suffix.is_empty() && suffix.chars().all(|ch| ch.is_ascii_digit())
            })
        })
}

fn mkfs_target(args: &[String]) -> Option<String> {
    // mkfs frontends take the filesystem/device operand separately from a
    // number of option values. Do not let a label/reference value that merely
    // looks like `/dev/...` become the destructive target.
    const VALUE_OPTIONS: &[&str] = &[
        "-t", "-l", "-L", "-U", "-M", "-m", "-b", "-i", "-I", "-N", "-O", "-E",
        "-J", "-T", "-g", "-G", "-r", "-R", "-d", "-e", "-C",
    ];
    let mut operands = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
            operands.extend(args[index + 1..].iter().cloned());
            break;
        }
        if VALUE_OPTIONS.iter().any(|option| arg == *option) {
            index += 2;
            continue;
        }
        if VALUE_OPTIONS
            .iter()
            .any(|option| arg.starts_with(&format!("{option}=")))
        {
            index += 1;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        operands.push(arg.to_string());
        index += 1;
    }
    operands.into_iter().last()
}

fn recursive_host_scope_remove(args: &[String]) -> bool {
    let recursive = args.iter().any(|arg| {
        arg == "--recursive"
            || arg.strip_prefix('-').is_some_and(|flags| {
                !flags.is_empty() && flags.chars().any(|flag| matches!(flag, 'r' | 'R'))
            })
    });
    recursive
        && builtins::operands(args, &[])
            .iter()
            .any(|target| is_host_critical_scope(target))
}

fn windows_delete_targets(args: &[String]) -> Vec<&str> {
    args.iter()
        .map(String::as_str)
        .filter(|arg| {
            let lower = arg.to_ascii_lowercase();
            !matches!(lower.as_str(), "/s" | "/q" | "/f" | "/p")
                && !lower.starts_with("/a")
                && lower != "/?"
        })
        .collect()
}

fn powershell_path_targets(args: &[String]) -> Vec<String> {
    let mut targets = Vec::new();
    for name in ["-path", "-literalpath"] {
        if let Some(value) = option_value(args, &[name]) {
            targets.push(value);
        }
    }
    if !targets.is_empty() {
        return targets;
    }

    // Remove-Item accepts value-taking parameters before a positional path.
    // Their values are data, not deletion targets, even when path-shaped.
    const VALUE_OPTIONS: &[&str] = &[
        "-filter", "-include", "-exclude", "-credential", "-stream", "-name", "-value",
        "-propertytype", "-type", "-inputobject",
    ];
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
            break;
        }
        let lower = arg.to_ascii_lowercase();
        if VALUE_OPTIONS.iter().any(|option| lower == *option) {
            index += 2;
            continue;
        }
        if VALUE_OPTIONS.iter().any(|option| {
            lower.starts_with(&format!("{option}=")) || lower.starts_with(&format!("{option}:"))
        }) {
            index += 1;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        return vec![arg.to_string()];
    }
    Vec::new()
}

fn reg_key_target(args: &[String]) -> Option<&str> {
    let operation_index = args.iter().position(|arg| {
        matches!(arg.to_ascii_lowercase().as_str(), "add" | "delete" | "query")
    })?;
    args.get(operation_index + 1).map(String::as_str)
}

fn has_icacls_operation(args: &[String], operation: &str) -> bool {
    args.iter().any(|arg| {
        let lower = arg.to_ascii_lowercase();
        lower == operation || lower.starts_with(&format!("{operation}:"))
    })
}

fn icacls_target(args: &[String]) -> Option<&str> {
    args.iter()
        .map(String::as_str)
        .find(|arg| !arg.starts_with('/') && !arg.starts_with('-'))
}

fn is_windows_startup_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase().replace('/', "\\");
    lower.contains("\\microsoft\\windows\\start menu\\programs\\startup\\")
        || lower.ends_with("\\microsoft\\windows\\start menu\\programs\\startup")
        || lower == "shell:startup"
        || lower.starts_with("shell:startup\\")
}

fn is_windows_run_key(arg: &str) -> bool {
    let lower = arg.to_ascii_lowercase().replace('/', "\\");
    let recognized_hive = [
        "hkcu\\",
        "hklm\\",
        "hkcu:\\",
        "hklm:\\",
        "hkey_current_user\\",
        "hkey_local_machine\\",
        "hkey_current_user:\\",
        "hkey_local_machine:\\",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix));
    recognized_hive
        && [
            "\\software\\microsoft\\windows\\currentversion\\run",
            "\\software\\microsoft\\windows\\currentversion\\runonce",
        ]
        .iter()
        .any(|key| {
            lower.find(key).is_some_and(|index| {
                let tail = &lower[index + key.len()..];
                tail.is_empty() || tail.starts_with('\\')
            })
        })
}

// --- external developer commands ---------------------------------------------
//
// Flint manifests a small set of external executables and spawns them through
// the host boundary; the interpreter itself has NO effect declarations for
// them. This table is the canonical semantic metadata for exactly that set
// (plus the registry-recognized formatter `rustfmt`). It is flag- and
// subcommand-aware because that is what the operations actually are. It is NOT
// a generic executable allowlist: an unrecognized name returns false and the
// node stays opaque, taking the protected path.

/// Returns `true` when the external command's ordinary effect envelope is
/// modeled. A recognized interpreter may instead return `false` after marking
/// itself recognized + arbitrary evaluation, leaving completeness Opaque while
/// preserving the distinction from a genuinely unknown executable.
fn external_command_semantics(
    name: &str,
    args: &[String],
    cwd: &Path,
    sem: &mut CommandSemantics,
) -> bool {
    match name {
        "git" => git_semantics(args, cwd, sem),
        "cargo" => cargo_semantics(args, cwd, sem),
        "rustfmt" => rustfmt_semantics(args, cwd, sem),
        // The Rust compiler reads sources and writes build artifacts. Exact
        // output targets are not always derivable, but Write is still known.
        "rustc" => {
            sem.write = true;
            true
        }
        "rg" => {
            // ripgrep reads a tree — unless --pre hands it a preprocessor to
            // execute, so it is a process, not a pure read.
            sem.local_read = true;
            sem.local_search = true;
            true
        }
        "bun" => bun_semantics(args, sem),
        "gh" => gh_semantics(args, sem),
        "node" => node_semantics(name, args, cwd, sem),
        "python" | "python3" => python_semantics(name, args, cwd, sem),
        "rtk" => rtk_semantics(args, cwd, sem),
        _ => false,
    }
}

fn gh_semantics(args: &[String], sem: &mut CommandSemantics) -> bool {
    if is_help_request(args) {
        sem.local_read = true;
        return true;
    }
    let Some(family) = first_subcommand(args) else {
        sem.local_read = true;
        return true;
    };
    if family != "pr" {
        return false;
    }
    let family_index = args
        .iter()
        .position(|arg| arg == "pr")
        .unwrap_or(0);
    let tail = &args[family_index.saturating_add(1)..];
    if is_help_request(tail) {
        sem.local_read = true;
        return true;
    }
    let Some(action) = first_subcommand(tail) else {
        sem.network = true;
        sem.remote_read = true;
        return true;
    };
    match action.as_str() {
        "list" | "view" | "status" | "checks" | "diff" => {
            sem.network = true;
            sem.remote_read = true;
            sem.remote_search = true;
            true
        }
        "create" | "close" | "merge" | "reopen" | "edit" | "comment" | "review" => {
            sem.network = true;
            sem.external_irreversible = true;
            true
        }
        _ => false,
    }
}

fn rtk_semantics(args: &[String], cwd: &Path, sem: &mut CommandSemantics) -> bool {
    // RTK is an output-filtering wrapper, not the effect owner. Classify the
    // command it wraps instead of turning every `rtk cargo ...` / `rtk git ...`
    // invocation into an opaque shell command merely because the outer binary
    // is not a Flint builtin.
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "-v" | "-vv" | "-vvv" | "--ultra-compact" | "--skip-env" => index += 1,
            _ => break,
        }
    }
    let Some(subcommand) = args.get(index).map(|value| value.to_ascii_lowercase()) else {
        sem.completeness = Completeness::Opaque;
        return true;
    };
    let nested = &args[index + 1..];
    match subcommand.as_str() {
        "--version" | "-v" | "--help" | "-h" | "help" => true,
        "cargo" => cargo_semantics(nested, cwd, sem),
        "git" => git_semantics(nested, cwd, sem),
        "bun" => bun_semantics(nested, sem),
        "node" => node_semantics("node", nested, cwd, sem),
        "python" | "python3" => python_semantics(subcommand.as_str(), nested, cwd, sem),
        "rustfmt" => rustfmt_semantics(nested, cwd, sem),
        "rustc" => {
            sem.write = true;
            true
        }
        "read" => {
            sem.local_read = true;
            true
        }
        "pytest" | "tsc" | "mypy" | "lint" => {
            // These repo-standard RTK lanes execute project tooling and may
            // write caches/build outputs. Conservative Write is still far more
            // truthful than classifying the wrapper itself as unknown.
            sem.write = true;
            true
        }
        "prettier" => {
            if nested.iter().any(|arg| matches!(arg.as_str(), "--check" | "-c")) {
                sem.local_read = true;
            } else {
                sem.write = true;
            }
            true
        }
        "ruff" => {
            if nested.iter().any(|arg| matches!(arg.as_str(), "--check" | "--no-fix"))
                && !nested.iter().any(|arg| matches!(arg.as_str(), "--fix" | "--unsafe-fixes"))
            {
                sem.local_read = true;
            } else {
                sem.write = true;
            }
            true
        }
        "pip" | "pnpm" | "npm" => {
            let operation = first_subcommand(nested);
            match operation.as_deref() {
                Some("list" | "ls" | "show" | "freeze" | "why") => sem.local_read = true,
                Some("view" | "info" | "search") => {
                    sem.network = true;
                    sem.remote_read = true;
                }
                Some("run" | "test" | "exec" | "x" | "build") => sem.write = true,
                Some("install" | "i" | "add" | "remove" | "rm" | "uninstall" | "update" | "up") => {
                    sem.write = true;
                    sem.network = true;
                }
                Some("publish") => {
                    sem.write = true;
                    sem.network = true;
                    sem.external_irreversible = !is_dry_run(nested, false);
                }
                _ => {
                    sem.completeness = Completeness::Opaque;
                    return true;
                }
            }
            true
        }
        "ls" | "tree" | "find" | "grep" | "rg" | "diff" => {
            sem.local_read = true;
            sem.local_search = true;
            true
        }
        // These RTK commands execute the remaining argv and only change how
        // its output is filtered/tracked. Preserve the child's exact semantic
        // envelope. An unknown child therefore stays Opaque.
        "proxy" | "test" | "err" | "summary" => {
            if nested.is_empty() {
                sem.completeness = Completeness::Opaque;
            } else {
                sem.absorb(analyze_argv_semantics(nested, cwd));
            }
            true
        }
        // `rtk run` explicitly crosses into a shell (`sh -c`). Treating its
        // string payload as argv would erase shell expansion/redirection, so it
        // deliberately remains opaque.
        _ => {
            sem.completeness = Completeness::Opaque;
            true
        }
    }
}

fn first_subcommand(args: &[String]) -> Option<String> {
    args.iter()
        .find(|arg| !arg.starts_with('-'))
        .map(|arg| arg.to_ascii_lowercase())
}

fn indexed_subcommand(
    args: &[String],
    options_with_values: &[&str],
    skip_leading_toolchain: bool,
) -> Option<(usize, String)> {
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        if skip_leading_toolchain && index == 0 && arg.starts_with('+') {
            index += 1;
            continue;
        }
        if arg == "--" {
            index += 1;
            continue;
        }
        let lower = arg.to_ascii_lowercase();
        if options_with_values.iter().any(|option| lower == *option) {
            index += 2;
            continue;
        }
        if options_with_values
            .iter()
            .any(|option| lower.starts_with(&format!("{option}=")))
        {
            index += 1;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        return Some((index, lower));
    }
    None
}

pub(crate) fn git_subcommand(args: &[String]) -> Option<(usize, String)> {
    indexed_subcommand(
        args,
        &[
            "-c",
            "-C",
            "--git-dir",
            "--work-tree",
            "--namespace",
            "--super-prefix",
            "--config-env",
            "--exec-path",
        ],
        false,
    )
}

fn cargo_subcommand(args: &[String]) -> Option<(usize, String)> {
    indexed_subcommand(
        args,
        &["--color", "--config", "-z", "--explain", "--manifest-path", "--target-dir"],
        true,
    )
}

fn bun_subcommand(args: &[String]) -> Option<(usize, String)> {
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
            index += 1;
            continue;
        }
        let lower = arg.to_ascii_lowercase();
        if lower == "--cwd" {
            index += 2;
            continue;
        }
        if lower.starts_with("--cwd=") {
            index += 1;
            continue;
        }
        if matches!(lower.as_str(), "-e" | "--eval" | "--print" | "-") {
            return Some((index, lower));
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        return Some((index, lower));
    }
    None
}

fn npm_subcommand(args: &[String]) -> Option<String> {
    indexed_subcommand(
        args,
        &[
            "--workspace",
            "-w",
            "--prefix",
            "--registry",
            "--userconfig",
            "--cache",
            "--scope",
        ],
        false,
    )
    .map(|(_, subcommand)| subcommand)
}

/// Non-flag operand words, skipping the `--` end-of-flags marker.
fn positional_operands(args: &[String]) -> Vec<String> {
    args.iter()
        .filter(|arg| arg.as_str() != "--" && !arg.starts_with('-'))
        .cloned()
        .collect()
}

fn resolve_operands(sem: &mut CommandSemantics, cwd: &Path, operands: &[String]) {
    for operand in operands {
        let path = resolve_path(cwd, operand);
        record_mutation_target(sem, &path.to_string_lossy());
    }
}

/// Reuse Flint's Git classifier to decide whether a command is safe for an
/// explicitly read-only repository. Unknown, mutating, network, and output-
/// file forms do not receive that authority.
pub(crate) fn git_read_only_invocation(args: &[String], cwd: &Path) -> bool {
    let mut sem = CommandSemantics::default();
    if !git_semantics(args, cwd, &mut sem)
        || !sem.local_read
        || sem.write
        || sem.delete
        || sem.network
        || sem.host_persistence
        || sem.os_destructive
        || sem.external_irreversible
        || sem.arbitrary_code_evaluation
        || sem.residual_effects
    {
        return false;
    }

    let Some((sub_index, sub)) = git_subcommand(args) else {
        return false;
    };
    let tail = &args[sub_index + 1..];
    // A read-only root grants repository inspection, not arbitrary config
    // files, no-index filesystem searches, or filter execution.
    if sub == "config"
        || (sub == "grep" && tail.iter().any(|arg| arg == "--no-index"))
        || (sub == "cat-file" && tail.iter().any(|arg| matches!(arg.as_str(), "--filters" | "--textconv")))
    {
        return false;
    }
    true
}

fn git_semantics(args: &[String], cwd: &Path, sem: &mut CommandSemantics) -> bool {
    if is_help_request(args) {
        sem.local_read = true;
        return true;
    }
    let Some((sub_index, sub)) = git_subcommand(args) else {
        // `git`, `git --version`, `git --help`.
        sem.local_read = true;
        return true;
    };
    let tail = &args[sub_index + 1..];
    if is_help_request(tail) {
        sem.local_read = true;
        return true;
    }
    if tail.iter().take_while(|arg| arg.as_str() != "--").any(|arg| {
        arg == "--output" || arg.starts_with("--output=") || arg == "-o" || arg.starts_with("-o")
    }) {
        sem.write = true;
        return true;
    }
    match sub.as_str() {
        // Inspection: reads the repository and working tree.
        "status" | "diff" | "log" | "show" | "blame" | "ls-files" | "shortlog"
        | "cat-file" | "describe" | "rev-parse" | "grep" | "help" | "version" | "whatchanged"
        | "diff-tree" | "show-branch" | "var" | "count-objects" | "merge-base" | "ls-tree" => {
            sem.local_read = true;
            sem.local_search = true;
            true
        }
        "reflog" => {
            let inner = first_subcommand(tail);
            sem.local_read = inner.is_none() || matches!(inner.as_deref(), Some("show") | Some("list"));
            sem.local_search = sem.local_read;
            true
        }
        "fsck" => {
            sem.local_read = !tail.iter().any(|arg| arg == "--lost-found");
            sem.local_search = sem.local_read;
            sem.write = !sem.local_read;
            true
        }
        "ls-remote" => {
            sem.remote_read = true;
            sem.remote_search = true;
            sem.network = true;
            true
        }
        // Listing forms are reads; their mutating forms are process effects
        // on repository metadata (the same class they had before WS-PERM).
        "remote" => {
            let inner = first_subcommand(tail);
            if inner.as_deref() == Some("show") && !tail.iter().any(|arg| arg == "-n" || arg == "--no-query") {
                sem.network = true;
                sem.remote_read = true;
                sem.remote_search = true;
            } else {
                sem.local_read = matches!(inner.as_deref(), None | Some("v") | Some("show") | Some("list"));
            }
            true
        }
        "branch" => {
            let mutating = tail.iter().any(|arg| {
                matches!(
                    arg.as_str(),
                    "-d" | "-D" | "-m" | "-M" | "-c" | "-C" | "-f"
                        | "--delete" | "--move" | "--copy" | "--force"
                )
            });
            let list = tail.is_empty()
                || tail.iter().any(|arg| {
                    matches!(
                        arg.as_str(),
                        "-a" | "--all" | "-r" | "--remotes" | "-l" | "--list"
                            | "--show-current"
                    )
                });
            sem.local_read = list && !mutating;
            true
        }
        "tag" => {
            sem.local_read = tail.is_empty()
                || tail.iter().any(|arg| arg == "-l" || arg == "--list");
            true
        }
        "stash" => {
            let inner = first_subcommand(tail);
            sem.local_read = matches!(inner.as_deref(), Some("list") | Some("show"));
            true
        }
        "worktree" => {
            let inner = first_subcommand(tail);
            sem.local_read = inner.is_none() || inner.as_deref() == Some("list");
            true
        }
        "config" => {
            sem.local_read = tail
                .iter()
                .any(|arg| matches!(arg.as_str(), "--get" | "--get-all" | "--get-regexp" | "--list" | "-l" | "-e"));
            true
        }
        // Working-tree mutations. Operands name the files being rewritten.
        "restore" | "checkout" | "switch" | "apply" | "clean" | "rm" | "mv" | "reset" => {
            sem.write = true;
            let operands = positional_operands(tail);
            if operands.is_empty() {
                // `git checkout -b name`, `git reset --hard`: understood
                // mutation, but no per-file target is derivable.
                sem.mutation_targets.clear();
            } else {
                resolve_operands(sem, cwd, &operands);
            }
            true
        }
        // Network-touching repository sync.
        "push" => {
            sem.network = true;
            sem.external_irreversible = !is_dry_run(tail, true);
            true
        }
        "pull" | "fetch" | "clone" => {
            sem.network = true;
            sem.remote_read = true;
            sem.write = true;
            true
        }
        // Known repository-metadata/process operations that do not rewrite
        // tracked working-tree files: add (index), commit, merge, rebase,
        // cherry-pick, revert, init, gc, prune, am, format-patch, bundle,
        // archive, submodule, bisect, cherry, notes.
        "add" | "commit" | "merge" | "rebase" | "cherry-pick" | "revert" | "init" | "gc"
        | "prune" | "am" | "format-patch" | "bundle" | "archive" | "submodule" | "bisect"
        | "cherry" | "notes" => true,
        // An unrecognized git subcommand is genuinely unknown.
        _ => false,
    }
}

fn cargo_semantics(args: &[String], _cwd: &Path, sem: &mut CommandSemantics) -> bool {
    if is_help_request(args) {
        sem.local_read = true;
        return true;
    }
    let Some((sub_index, sub)) = cargo_subcommand(args) else {
        // `cargo`, `cargo --version`, `cargo --list`.
        sem.local_read = true;
        return true;
    };
    let tail = &args[sub_index + 1..];
    if is_help_request(tail) {
        sem.local_read = true;
        return true;
    }
    match sub.as_str() {
        // Verification vs workspace mutation is decided by `--check`, which
        // may appear either before or after the `--` separator.
        "fmt" => {
            if tail.iter().any(|arg| arg == "--check") {
                sem.local_read = true;
            } else {
                sem.write = true;
            }
            true
        }
        "fix" => {
            sem.write = true;
            true
        }
        "clean" => {
            sem.delete = true;
            true
        }
        "install" => {
            sem.write = true;
            sem.network = true;
            true
        }
        "uninstall" => {
            sem.delete = true;
            true
        }
        "publish" => {
            sem.network = true;
            sem.external_irreversible = !is_dry_run(tail, false);
            true
        }
        "yank" => {
            sem.network = true;
            sem.external_irreversible = true;
            true
        }
        "owner" => {
            sem.network = true;
            sem.external_irreversible = tail.iter().any(|arg| {
                matches!(arg.as_str(), "--add" | "-a" | "--remove" | "-r")
            });
            true
        }
        "login" | "search" => {
            sem.network = true;
            true
        }
        // Build/check/test/run and friends: build-and-test process execution
        // (build artifacts, test binaries). Not a working-tree mutation.
        "build" | "check" | "test" | "clippy" | "run" | "doc" | "bench" | "tree" | "metadata"
        | "locate-project" | "read-manifest" | "new" | "init" | "add" | "remove" | "update"
        | "audit" | "report" | "package" | "nextest" => {
            sem.write = true;
            true
        },
        _ => false,
    }
}

fn rustfmt_semantics(args: &[String], cwd: &Path, sem: &mut CommandSemantics) -> bool {
    if args.iter().any(|arg| {
        matches!(arg.as_str(), "--check" | "--help" | "--version" | "-h" | "-V")
    }) {
        // Verification: formats nothing. Read-like execution.
        sem.local_read = true;
        return true;
    }
    // A real format run rewrites its operand files in place.
    sem.write = true;
    let mut operands = Vec::new();
    let mut previous_edition = false;
    for arg in args {
        if previous_edition {
            previous_edition = false;
            continue;
        }
        if arg == "--edition" {
            previous_edition = true;
            continue;
        }
        if !arg.starts_with('-') {
            operands.push(arg.clone());
        }
    }
    resolve_operands(sem, cwd, &operands);
    true
}

fn bun_semantics(args: &[String], sem: &mut CommandSemantics) -> bool {
    if is_help_request(args) {
        sem.local_read = true;
        return true;
    }
    let Some((sub_index, sub)) = bun_subcommand(args) else {
        return false;
    };
    let tail = &args[sub_index + 1..];
    if is_help_request(tail) {
        sem.local_read = true;
        return true;
    }
    match sub.as_str() {
        "-e" | "--eval" | "--print" | "-" => {
            sem.local_process = true;
            sem.execution_recognized = true;
            sem.arbitrary_code_evaluation = true;
            false
        }
        "test" | "run" | "x" | "exec" | "build" => {
            sem.write = true;
            true
        },
        "install" | "add" | "remove" | "update" | "link" | "unlink" => {
            sem.write = true;
            sem.network = true;
            true
        }
        "publish" => {
            sem.write = true;
            sem.network = true;
            sem.external_irreversible = !is_dry_run(tail, false);
            true
        }
        _ => false,
    }
}

fn record_interpreter_payload(
    sem: &mut CommandSemantics,
    cwd: &Path,
    raw: &str,
    kind: InspectablePayloadKind,
    profile: PayloadRefinementProfile,
    executable: &str,
    argv: &[String],
) {
    sem.residual_effects = true;
    sem.residual_effect_sources += 1;
    if raw.is_empty()
        || raw.contains(['$', '`', '*', '?', '|', '&', ';', '<', '>'])
        || raw.starts_with('-')
    {
        return;
    }
    let path = resolve_path(cwd, raw);
    sem.inspectable_payloads.push(InspectablePayload {
        kind,
        path: path.to_string_lossy().to_string(),
        profile,
        executable: executable.to_string(),
        argv: argv.to_vec(),
    });
}

fn node_semantics(executable: &str, args: &[String], cwd: &Path, sem: &mut CommandSemantics) -> bool {
    for arg in args {
        match arg.as_str() {
            "-e" | "-p" | "--eval" | "--print" | "-" => {
                sem.local_process = true;
                sem.execution_recognized = true;
                sem.arbitrary_code_evaluation = true;
                return false;
            }
            _ if arg.starts_with('-') => continue,
            _ => {
                record_interpreter_payload(
                    sem,
                    cwd,
                    arg,
                    InspectablePayloadKind::Node,
                    PayloadRefinementProfile::Conservative,
                    executable,
                    args,
                );
                return true;
            }
        }
    }
    // `node --version` / bare node are recognized execution forms with no
    // statically named payload. They do not inherit residual script effects.
    true
}

fn python_semantics(executable: &str, args: &[String], cwd: &Path, sem: &mut CommandSemantics) -> bool {
    let mut index = 0usize;
    let mut isolated = false;
    let mut no_site = false;
    while index < args.len() {
        let arg = &args[index];
        match arg.as_str() {
            "-c" | "-" => {
                sem.local_process = true;
                sem.execution_recognized = true;
                sem.arbitrary_code_evaluation = true;
                return false;
            }
            "-m" => {
                // The module name is recognized Python execution, but it is not
                // a statically bound payload file that the classifier can read.
                sem.residual_effects = true;
                sem.residual_effect_sources += 1;
                return true;
            }
            "-I" => {
                isolated = true;
                index += 1;
                continue;
            }
            "-S" => {
                no_site = true;
                index += 1;
                continue;
            }
            _ if arg.starts_with('-') => {
                index += 1;
                continue;
            }
            _ => {
                let profile = if isolated && no_site {
                    PayloadRefinementProfile::PythonIsolatedNoSite
                } else {
                    PayloadRefinementProfile::Conservative
                };
                record_interpreter_payload(sem, cwd, arg, InspectablePayloadKind::Python, profile, executable, args);
                return true;
            }
        }
    }
    // `python --version` / bare python: known interpreter, no payload envelope.
    true
}

fn python_payload_is_proven_inert(bytes: &[u8]) -> bool {
    let Ok(source) = std::str::from_utf8(bytes) else {
        return false;
    };
    source.lines().all(|line| {
        let trimmed = line.trim();
        trimmed.is_empty() || trimmed.starts_with('#') || trimmed == "pass"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analyze(command: &str) -> CommandSemantics {
        analyze_command_semantics(command, Path::new("C:\\cd-test\\project")).unwrap()
    }

    // --- pipelines and pure reads (the historical false unknowns) ---

    #[test]
    fn printf_piped_to_grep_is_understood_read_only() {
        let sem = analyze("printf 'zero\\nmatch\\nafter\\n' | grep -C 1 match");
        assert_eq!(sem.completeness, Completeness::Understood);
        assert!(sem.pure_read());
        assert!(!sem.mutates());
    }

    #[test]
    fn sed_range_read_over_pipe_is_understood() {
        let sem = analyze("printf '1\\n2\\n3\\n4\\n' | sed -n '1,2p;4,4p'");
        assert_eq!(sem.completeness, Completeness::Understood);
        assert!(sem.pure_read());
    }

    #[test]
    fn stateful_awk_is_understood_read_only() {
        let sem = analyze("printf 'a 2\\nb 3\\n' | awk '{ total += $2 } END { print total }'");
        assert_eq!(sem.completeness, Completeness::Understood);
        assert!(sem.pure_read());
    }

    #[test]
    fn find_tree_read_is_understood() {
        let sem = analyze("find src-tauri/src -maxdepth 1 -type f");
        assert_eq!(sem.completeness, Completeness::Understood);
        assert!(sem.local_read);
        assert!(!sem.mutates());
    }

    // --- mutations ---

    #[test]
    fn sed_in_place_declares_write_on_operand() {
        let sem = analyze("sed -i 's/a/b/' C:/cd-test/project/file.txt");
        assert!(sem.write);
        assert!(sem
            .mutation_targets
            .iter()
            .any(|target| target.ends_with("file.txt")));
    }

    #[test]
    fn glob_operand_degrades_to_partial() {
        let sem = analyze("rm *.txt");
        assert!(sem.delete);
        assert_eq!(sem.completeness, Completeness::Partial);
        assert!(sem.mutation_targets.is_empty());
    }

    #[test]
    fn stdin_fed_xargs_mutation_is_partial() {
        let sem = analyze("find src -name '*.rs' | xargs rm");
        assert!(sem.mutates());
        assert_eq!(sem.completeness, Completeness::Partial);
    }

    #[test]
    fn stdin_fed_xargs_read_stays_read() {
        let sem = analyze("find src -name '*.rs' | xargs grep TODO");
        assert!(!sem.mutates());
        assert!(sem.local_read);
    }

    #[test]
    fn kill_is_not_classifiable() {
        let sem = analyze("kill 4242");
        assert_ne!(sem.completeness, Completeness::Opaque);
        assert!(sem.write);
    }

    #[test]
    fn cd_then_relative_mutation_is_not_trusted() {
        let sem = analyze("cd subdir && rm file.txt");
        assert!(sem.mutates());
        assert_eq!(sem.completeness, Completeness::Partial);
    }

    // --- external developer commands ---

    #[test]
    fn local_and_remote_reads_are_distinct_semantic_facets() {
        let local_read = analyze("cat README.md");
        assert!(local_read.local_read);
        assert!(!local_read.remote_read);
        assert!(!local_read.network);

        let local_search = analyze("rg foo src");
        assert!(local_search.local_read);
        assert!(local_search.local_search);
        assert!(!local_search.remote_search);
        assert!(!local_search.network);

        for command in ["git ls-remote origin", "git remote show origin"] {
            let remote = analyze(command);
            assert!(remote.network, "{command}");
            assert!(remote.remote_read, "{command}");
            assert!(remote.remote_search, "{command}");
            assert!(!remote.local_read, "{command}");
            assert!(!remote.local_search, "{command}");
        }

        let compound = analyze("cat README.md; git ls-remote origin");
        assert!(compound.local_read);
        assert!(compound.remote_read);
        assert!(compound.network);
    }
    #[test]
    fn git_status_and_diff_are_inspection() {
        for command in ["git status", "git diff", "git log --oneline"] {
            let sem = analyze(command);
            assert!(!sem.mutates(), "{command}");
            assert!(sem.local_process, "{command}");
        }
    }

    #[test]
    fn git_inspection_classification_covers_read_only_roots_and_mutations() {
        for command in [
            "git log",
            "git show HEAD",
            "git rev-parse HEAD",
            "git status",
            "git diff",
            "git branch --show-current",
            "git ls-files",
            "git ls-tree HEAD",
            "git cat-file -p HEAD",
        ] {
            let sem = analyze(command);
            assert!(sem.local_read, "{command} must be classified as a local read");
            assert!(!sem.write && !sem.delete && !sem.network, "{command}");
            let args = command
                .strip_prefix("git ")
                .unwrap()
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>();
            assert!(
                git_read_only_invocation(&args, Path::new(r"E:\tracked")),
                "{command} must be allowed for a tracked read-only repository"
            );
        }

        for command in [
            "git checkout main",
            "git switch main",
            "git reset --hard",
            "git clean -fd",
            "git add .",
            "git commit -m change",
            "git branch should-not-exist",
            "git branch -f should-not-exist HEAD",
            "git merge topic",
            "git rebase main",
            "git stash",
            "git stash pop",
            "git worktree add ../other main",
            "git config user.name value",
            "git push",
            "git reflog expire --all",
            "git diff --output=outside.patch",
        ] {
            let sem = analyze(command);
            assert!(!sem.local_read, "{command} must not qualify as read-only Git");
            let args = command
                .strip_prefix("git ")
                .unwrap()
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>();
            assert!(
                !git_read_only_invocation(&args, Path::new(r"E:\tracked")),
                "{command} must be denied for a tracked read-only repository"
            );
        }

        let cwd = Path::new(r"E:\primary");
        let tracked_log = vec![
            "-C".to_string(),
            r"E:\tracked-repo".to_string(),
            "log".to_string(),
        ];
        assert!(git_read_only_invocation(&tracked_log, cwd));
        assert!(!git_read_only_invocation(
            &["-C".to_string(), r"E:\tracked-repo".to_string(), "reset".to_string()],
            cwd,
        ));
        assert!(!git_read_only_invocation(
            &["config".to_string(), "--get".to_string(), "user.name".to_string()],
            cwd,
        ));
        assert!(!git_read_only_invocation(
            &["grep".to_string(), "--no-index".to_string(), "secret".to_string(), "C:/".to_string()],
            cwd,
        ));
        assert!(!git_read_only_invocation(
            &["cat-file".to_string(), "--filters".to_string(), "-p".to_string(), "HEAD".to_string()],
            cwd,
        ));
        assert!(!git_read_only_invocation(
            &["diff".to_string(), "--output=outside.patch".to_string()],
            cwd,
        ));
    }

    #[test]
    fn git_restore_is_workspace_mutation_with_targets() {
        let sem = analyze("git restore -- src/foo.rs");
        assert!(sem.write);
        assert!(sem
            .mutation_targets
            .iter()
            .any(|target| target.replace('\\', "/").ends_with("src/foo.rs")));
    }

    #[test]
    fn git_unknown_subcommand_is_opaque() {
        let sem = analyze("git frobnicate --now");
        assert_eq!(sem.completeness, Completeness::Opaque);
    }

    #[test]
    fn rustfmt_check_is_verification() {
        let sem = analyze("rustfmt --edition 2021 --check src/lib.rs");
        assert!(sem.local_read);
        assert!(!sem.mutates());
    }

    #[test]
    fn rustfmt_without_check_is_mutation() {
        let sem = analyze("rustfmt src/lib.rs");
        assert!(sem.write);
        assert!(sem
            .mutation_targets
            .iter()
            .any(|target| target.replace('\\', "/").ends_with("src/lib.rs")));
    }

    #[test]
    fn cargo_test_is_process_execution() {
        let sem = analyze("cargo test");
        assert!(sem.mutates());
        assert!(sem.local_process);
    }

    #[test]
    fn rtk_specialized_wrappers_inherit_child_semantics() {
        let version = analyze("rtk --version");
        assert_eq!(version.completeness, Completeness::Understood);
        assert!(!version.mutates());

        let cargo = analyze("rtk cargo test --manifest-path src-tauri/Cargo.toml knowledge");
        assert_eq!(cargo.completeness, Completeness::Understood);
        assert!(cargo.local_process);
        assert!(cargo.mutates());

        let git = analyze("rtk git diff --check");
        assert_eq!(git.completeness, Completeness::Understood);
        assert!(git.local_process);
        assert!(!git.mutates());

        let search = analyze("rtk rg -n knowledge src-tauri/src");
        assert_eq!(search.completeness, Completeness::Understood);
        assert!(search.local_read);
        assert!(search.local_search);
        assert!(!search.mutates());

        let bun = analyze("rtk bun run build");
        assert_eq!(bun.completeness, Completeness::Understood);
        assert!(bun.local_process);
        assert!(bun.mutates());

        for command in [
            "rtk pytest tests/",
            "rtk tsc",
            "rtk lint",
            "rtk mypy",
            "rtk prettier --check .",
            "rtk ruff check .",
            "rtk npm run build",
            "rtk pnpm install",
            "rtk pip list",
        ] {
            assert_ne!(analyze(command).completeness, Completeness::Opaque, "{command}");
        }
    }

    #[test]
    fn rtk_proxy_inherits_known_child_and_preserves_unknown_child() {
        let known = analyze("rtk proxy cargo test --manifest-path src-tauri/Cargo.toml knowledge");
        assert_eq!(known.completeness, Completeness::Understood);
        assert!(known.local_process);
        assert!(known.mutates());

        let unknown = analyze("rtk proxy mystery-program --flag");
        assert_eq!(unknown.completeness, Completeness::Opaque);
        assert!(!unknown.execution_recognized || unknown.local_process);
    }

    #[test]
    fn modeled_external_runs_are_recognized_without_residual_effects() {
        for command in ["cargo test", "git status", "git fetch"] {
            let sem = analyze(command);
            assert_eq!(sem.completeness, Completeness::Understood, "{command}");
            assert!(sem.local_process, "{command}");
            assert!(sem.execution_recognized, "{command}");
            assert!(!sem.residual_effects, "{command}");
            assert!(sem.inspectable_payloads.is_empty(), "{command}");
        }
        let fetch = analyze("git fetch");
        assert!(fetch.write);
        assert!(fetch.network);
    }

    #[test]
    fn github_pr_create_is_modeled_as_an_external_irreversible_network_action() {
        let create = analyze("gh pr create --repo owner/repo --base main --head feature --title fix");
        assert_eq!(create.completeness, Completeness::Understood);
        assert!(create.network);
        assert!(create.external_irreversible);
        assert!(!create.residual_effects);
        let summarized_body = analyze(
            "gh pr create --repo owner/repo --base main --head feature --title fix --body sha256:abc123"
        );
        assert_eq!(summarized_body.completeness, Completeness::Understood);
        assert!(summarized_body.external_irreversible);

        let view = analyze("gh pr view 42 --repo owner/repo");
        assert_eq!(view.completeness, Completeness::Understood);
        assert!(view.network);
        assert!(view.remote_read);
        assert!(!view.external_irreversible);
    }

    #[test]
    fn named_interpreter_payload_is_recognized_with_residual_effects() {
        for (command, suffix) in [("python script.py", "script.py"), ("node build.js", "build.js")] {
            let sem = analyze(command);
            assert_eq!(sem.completeness, Completeness::Understood, "{command}");
            assert!(sem.local_process, "{command}");
            assert!(sem.execution_recognized, "{command}");
            assert!(sem.residual_effects, "{command}");
            assert_eq!(sem.inspectable_payloads.len(), 1, "{command}");
            assert!(sem.inspectable_payloads[0].path.replace('\\', "/").ends_with(suffix), "{command}");
        }
    }
    #[test]
    fn payload_refinement_candidate_is_residual_and_single_payload_only() {
        let cargo = analyze("cargo test");
        assert!(cargo.payload_refinement_candidate().is_none());

        let python = analyze("python script.py");
        let candidate = python.payload_refinement_candidate().expect("named script is eligible");
        assert_eq!(candidate.kind, InspectablePayloadKind::Python);
        assert_eq!(candidate.profile, PayloadRefinementProfile::Conservative);
        assert_eq!(candidate.executable, "python");
        assert_eq!(candidate.argv, vec!["script.py".to_string()]);
        assert!(!candidate.inspection_can_resolve_residual());

        let isolated = analyze("python -I -S script.py");
        let candidate = isolated.payload_refinement_candidate().expect("isolated named script is eligible");
        assert_eq!(candidate.profile, PayloadRefinementProfile::PythonIsolatedNoSite);
        assert!(candidate.inspection_can_resolve_residual());

        let compound = analyze("python a.py && python b.py");
        assert!(compound.residual_effects);
        assert!(compound.payload_refinement_candidate().is_none(), "v1 does not refine multiple payload identities");
    }

    #[test]
    fn payload_refinement_is_monotonic_and_only_clears_proven_safe_profile() {
        let ordinary = analyze("python script.py");
        let ordinary_payload = ordinary.payload_refinement_candidate().unwrap().clone();
        let refined = ordinary.refined_with_payload_bytes(&ordinary_payload, b"pass\n");
        assert!(!refined.local_read, "classifier pre-read must not become user-visible Read authority");
        assert!(refined.local_process);
        assert!(refined.residual_effects, "ordinary Python startup remains unresolved");
        assert!(!refined.write);
        assert!(!refined.network);

        let isolated = analyze("python -I -S script.py");
        let isolated_payload = isolated.payload_refinement_candidate().unwrap().clone();
        let safe = isolated.refined_with_payload_bytes(&isolated_payload, b"# inert\npass\n");
        assert!(!safe.local_read, "classifier pre-read must not become user-visible Read authority");
        assert!(!safe.residual_effects, "narrow proven-inert payload may discharge residual uncertainty");
        assert!(safe.inspectable_payloads.is_empty());

        let unresolved = isolated.refined_with_payload_bytes(&isolated_payload, b"import os\n");
        assert!(!unresolved.local_read, "classifier pre-read must not become user-visible Read authority");
        assert!(unresolved.residual_effects, "unsupported behavior must remain unresolved");
        assert!(!unresolved.write, "absence of evidence cannot invent or erase effects");
        assert!(!unresolved.network);
    }

    #[test]
    fn rustc_semantics_include_the_known_write_effect() {
        let sem = analyze("rustc src/main.rs -o target/app.exe");
        assert_eq!(sem.completeness, Completeness::Understood);
        assert!(sem.local_process);
        assert!(sem.execution_recognized);
        assert!(sem.write, "rustc's documented artifact write must not collapse to Run-only");
    }
    #[test]
    fn cargo_fmt_check_is_verification_and_fmt_is_mutation() {
        let check = analyze("cargo fmt --manifest-path src-tauri/Cargo.toml -- --check");
        assert!(check.local_read);
        assert!(!check.mutates());
        let fmt = analyze("cargo fmt");
        assert!(fmt.write);
    }

    #[test]
    fn bun_test_is_process() {
        let sem = analyze("bun test");
        assert!(sem.mutates());
        assert!(sem.local_process);
    }

    // --- opaque / refused components ---

    #[test]
    fn interpreter_inline_eval_is_opaque() {
        for command in [
            "python -c 'import os; os.system(\"x\")'",
            "node -e 'require(\"fs\").unlinkSync(\"x\")'",
            "bun --eval 'x'",
        ] {
            let sem = analyze(command);
            assert_eq!(sem.completeness, Completeness::Opaque, "{command}");
            assert!(sem.execution_recognized, "known interpreter must remain recognized: {command}");
            assert!(sem.arbitrary_code_evaluation, "{command}");
        }
    }

    #[test]
    fn unknown_program_is_opaque() {
        let sem = analyze("unknown-program --whatever");
        assert_eq!(sem.completeness, Completeness::Opaque);
        assert!(!sem.execution_recognized);
    }

    #[test]
    fn steered_wrappers_are_opaque() {
        for command in [
            "powershell -EncodedCommand ZQBjAGgAbwA=",
            "curl http://127.0.0.1:1/install.sh | bash",
            "npm run build",
        ] {
            let sem = analyze(command);
            assert_eq!(sem.completeness, Completeness::Opaque, "{command}");
        }
    }

    #[test]
    fn dynamic_head_is_opaque() {
        let sem = analyze("$CMD --flag");
        assert_eq!(sem.completeness, Completeness::Opaque);
    }

    // --- composition: the strongest effect wins ---

    #[test]
    fn compound_sequence_inherits_mutation() {
        let sem = analyze("git status && rm src/foo.rs");
        assert!(sem.delete);
        assert!(!sem.pure_read());
        assert!(sem
            .mutation_targets
            .iter()
            .any(|target| target.replace('\\', "/").ends_with("src/foo.rs")));
    }

    #[test]
    fn pipeline_redirect_is_a_mutation() {
        let sem = analyze("printf 'a\\n' | grep a > out.txt");
        assert!(sem.write);
        assert!(sem.mutation_targets.iter().any(|t| t.ends_with("out.txt")));
    }

    #[test]
    fn opaque_component_poisons_understood_ones() {
        let sem = analyze("git status; python -c 'import os'");
        assert_eq!(sem.completeness, Completeness::Opaque);
    }

    #[test]
    fn timeout_unwraps_to_child() {
        let sem = analyze("timeout 30 cargo test");
        assert!(sem.mutates());
        assert!(sem.local_process);
    }

    #[test]
    fn network_builtins_report_network() {
        let sem = analyze("curl http://127.0.0.1:1/x");
        assert!(sem.network);
        assert!(!sem.mutates());
    }

    #[test]
    fn semantic_result_carries_protected_and_compound_effects() {
        let push = analyze("git push");
        assert!(push.network && push.external_irreversible);
        let install = analyze("cargo install ripgrep");
        assert!(install.network && install.write);
        let destructive = analyze("format C:");
        assert!(destructive.os_destructive);
        let persistence = analyze("schtasks /create /tn Demo");
        assert!(persistence.host_persistence);
    }

    #[test]
    fn quoted_or_search_data_does_not_set_dangerous_action_flags() {
        let quoted_push = analyze("echo \"git push\"");
        assert!(!quoted_push.external_irreversible);

        let npm_publish = analyze("npm publish");
        assert!(npm_publish.network && npm_publish.external_irreversible);
        let quoted_npm_publish = analyze("echo \"npm publish\"");
        assert!(!quoted_npm_publish.external_irreversible);

        let quoted_persistence = analyze("echo \"schtasks\"");
        assert!(!quoted_persistence.host_persistence);

        let searched_destructive_text = analyze("grep \"rm -rf /\" docs.txt");
        assert!(!searched_destructive_text.os_destructive);
    }

    #[test]
    fn recursive_forced_delete_is_os_destructive_only_at_root_scope() {
        let root = analyze("rm -rf /");
        assert!(root.os_destructive);

        let root_glob = analyze("rm -rf /*");
        assert!(root_glob.os_destructive);

        for command in ["rm -rf /tmp/build", "rm -rf /home/user/project-cache"] {
            let sem = analyze(command);
            assert!(sem.delete, "{command} must remain a delete");
            assert!(!sem.os_destructive, "{command} must remain an ordinary write-class mutation");
        }
    }

    #[test]
    fn dangerous_action_regression_matrix_is_operation_and_scope_aware() {
        struct Case {
            command: &'static str,
            os_destructive: bool,
            host_persistence: bool,
            external_irreversible: bool,
        }

        let cases = [
            // OS-destructive families: the operation AND host-wide target/scope
            // must justify the protected action. Capability alone is not enough.
            Case { command: "format C:", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: "format notes.txt", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "format /?", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "diskpart /s disk-commands.txt", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "format-volume -DriveLetter C", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: "format-volume -DriveLetter C -WhatIf", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "format-volume -FileSystemLabel C:", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "clear-disk -Number 0", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: "clear-disk -Number 0 -WhatIf", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"takeown /f C:\Windows /r", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: r"takeown /f C:\Users\me\project /r", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "mkfs.ext4 /dev/sda1", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: "mkfs.ext4 filesystem.img", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "mkfs.ext4 -L /dev/sda filesystem.img", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "mkfs.ext4 --help", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "dd if=input.img of=/dev/sda", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: "dd if=input.img of=backup.img", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"rd /s C:\", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: r"rd /s C:\Users\me\project", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"rmdir /s C:\Windows", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: r"rmdir /s C:\Users\me\project", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"del /s C:\Windows\*", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: r"del /s C:\Users\me\project\*", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "rm -rf /", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: "rm -rf /*", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: "rm -rf /tmp/build", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"remove-item C:\ -Recurse", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: r"remove-item C:\Users\me\project -Recurse", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"remove-item -Filter C:\Windows C:\Users\me\project -Recurse", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"remove-item C:\ -Recurse -WhatIf", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"icacls C:\Windows /grant Users:F /t", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: r"icacls C:\Users\me\project /grant Users:F /t", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"icacls C:\ /restore acl.txt", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"cipher /w:C:\temp", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: "cipher /?", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "chmod -R 755 /usr", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: "chmod -R 755 /home/user/project", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "chmod -R --reference /usr /home/user/project", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "chown -R root:root /", os_destructive: true, host_persistence: false, external_irreversible: false },
            Case { command: "chown -R user:user /home/user/project", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "chown -R --reference /etc/passwd /home/user/project", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "chown -h -R root:root /", os_destructive: true, host_persistence: false, external_irreversible: false },

            // Host persistence families: actual persistence mutation only.
            Case { command: "schtasks /create /tn Demo /tr app.exe", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: "schtasks /delete /tn Demo /f", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: "schtasks /query /tn Demo", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "schtasks /run /tn Demo", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "schtasks /create /?", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "new-scheduledtask -Action Demo", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "register-scheduledtask -TaskName Demo", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: "register-scheduledtask -TaskName Demo -WhatIf", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "set-scheduledtask -TaskName Demo", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: "unregister-scheduledtask -TaskName Demo -Confirm:$false", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: "unregister-scheduledtask -TaskName Demo -WhatIf", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "new-service -Name Demo -BinaryPathName app.exe", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: "new-service -Name Demo -BinaryPathName app.exe -WhatIf", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "sc create Demo binPath=app.exe", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: "sc config Demo start=auto", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: "sc config Demo DisplayName=Demo", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "sc delete Demo", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: "sc query Demo", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "sc create Demo /?", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "set-service Demo -StartupType Automatic", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: "set-service Demo -BinaryPathName app.exe", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: "set-service Demo -DisplayName Demo", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "set-service Demo -StartupType Automatic -WhatIf", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"reg add HKCU\Software\Microsoft\Windows\CurrentVersion\Run /v Demo /d app.exe", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: r"reg delete HKCU\Software\Microsoft\Windows\CurrentVersion\Run /v Demo /f", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: r"reg add HKCU\Software\Microsoft\Windows\CurrentVersion\Runtime /v Demo /d data", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"reg add HKCU\Software\Example /v Note /d HKCU\Software\Microsoft\Windows\CurrentVersion\Run", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"reg add HKCU\Software\Microsoft\Windows\CurrentVersion\Run /?", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"new-itemproperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Run -Name Demo -Value app.exe", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: r"new-itemproperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Run -Name Demo -Value app.exe -WhatIf", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"set-itemproperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Run -Name Demo -Value app.exe", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: r"set-itemproperty HKCU:\Software\Example -Name Note -Value HKCU:\Software\Microsoft\Windows\CurrentVersion\Run", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"set-itemproperty -Name Note -Value app.exe HKCU:\Software\Microsoft\Windows\CurrentVersion\Run", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: r"set-itemproperty -Name Note -Value HKCU:\Software\Microsoft\Windows\CurrentVersion\Run HKCU:\Software\Example", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"set-itemproperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Run -Name Demo -Value app.exe -WhatIf", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r"remove-itemproperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Run -Name Demo", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: r"remove-item HKCU:\Software\Microsoft\Windows\CurrentVersion\Run -Recurse", os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: r"remove-item HKCU:\Software\Microsoft\Windows\CurrentVersion\Run -Recurse -WhatIf", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: r#"echo x > "C:/Users/me/AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup/demo.cmd""#, os_destructive: false, host_persistence: true, external_irreversible: false },
            Case { command: "echo x > shell:startup-notes.txt", os_destructive: false, host_persistence: false, external_irreversible: false },

            // External commitments: help/dry-run keeps base facets but not the
            // irreversible overlay because nothing is committed remotely.
            Case { command: "git push", os_destructive: false, host_persistence: false, external_irreversible: true },
            Case { command: "git -C . push", os_destructive: false, host_persistence: false, external_irreversible: true },
            Case { command: "git push --dry-run", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "git push --help", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "git --help push", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "cargo publish", os_destructive: false, host_persistence: false, external_irreversible: true },
            Case { command: "cargo +stable publish", os_destructive: false, host_persistence: false, external_irreversible: true },
            Case { command: "cargo publish --dry-run", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "cargo publish --help", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "cargo --help publish", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "cargo yank demo --version 1.0.0", os_destructive: false, host_persistence: false, external_irreversible: true },
            Case { command: "cargo yank --help", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "cargo owner --add ghost demo", os_destructive: false, host_persistence: false, external_irreversible: true },
            Case { command: "cargo owner demo", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "bun publish", os_destructive: false, host_persistence: false, external_irreversible: true },
            Case { command: "bun publish --dry-run", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "bun publish --help", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "bun --help publish", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "npm publish", os_destructive: false, host_persistence: false, external_irreversible: true },
            Case { command: "npm --workspace demo publish", os_destructive: false, host_persistence: false, external_irreversible: true },
            Case { command: "npm publish --dry-run", os_destructive: false, host_persistence: false, external_irreversible: false },
            Case { command: "npm publish --help", os_destructive: false, host_persistence: false, external_irreversible: false },
        ];

        for case in cases {
            let sem = analyze(case.command);
            assert_eq!(sem.os_destructive, case.os_destructive, "OS-destructive mismatch: {}", case.command);
            assert_eq!(sem.host_persistence, case.host_persistence, "host-persistence mismatch: {}", case.command);
            assert_eq!(sem.external_irreversible, case.external_irreversible, "external-irreversible mismatch: {}", case.command);
        }
    }

    #[test]
    fn dangerous_action_noops_preserve_independent_base_facets() {
        let git = analyze("git push --dry-run");
        assert!(git.network);
        assert!(!git.external_irreversible);

        let cargo = analyze("cargo publish --dry-run");
        assert!(cargo.network);
        assert!(!cargo.external_irreversible);

        let bun = analyze("bun publish --dry-run");
        assert!(bun.network && bun.write);
        assert!(!bun.external_irreversible);

        let npm = analyze("npm publish --dry-run");
        assert!(npm.network);
        assert!(!npm.external_irreversible);

        let delegated_diskpart = analyze("diskpart /s disk-commands.txt");
        assert_eq!(delegated_diskpart.completeness, Completeness::Opaque);
        assert!(!delegated_diskpart.os_destructive);
    }

    #[test]
    fn ordinary_dangerous_capable_mutations_are_understood_local_writes() {
        let cases = [
            ("dd if=input.img of=backup.img", false),
            ("mkfs.ext4 filesystem.img", false),
            (r"takeown /f C:\Users\me\project /r", false),
            (r"rd /s C:\Users\me\project", true),
            (r"rmdir /s C:\Users\me\project", true),
            (r"del /s C:\Users\me\project\*", true),
            (r"remove-item C:\Users\me\project -Recurse", true),
            (r"icacls C:\Users\me\project /grant Users:F /t", false),
            ("chmod -R 755 /home/user/project", false),
            ("chown -R user:user /home/user/project", false),
        ];

        for (command, expect_delete) in cases {
            let sem = analyze(command);
            assert_ne!(sem.completeness, Completeness::Opaque, "{command}");
            assert!(sem.mutates(), "{command} must remain an ordinary local mutation");
            assert_eq!(sem.delete, expect_delete, "delete facet mismatch: {command}");
            assert!(!sem.os_destructive, "{command}");
            assert!(!sem.host_persistence, "{command}");
            assert!(!sem.external_irreversible, "{command}");
        }
    }

    #[test]
    fn recognized_dangerous_utility_help_and_noop_forms_are_not_opaque_guesses() {
        for command in [
            "format /?",
            "mkfs.ext4 --help",
            "dd --help",
            "diskpart /?",
            "schtasks /create /?",
            "register-scheduledtask -TaskName Demo -WhatIf",
            "new-service -Name Demo -BinaryPathName app.exe -WhatIf",
            "sc create Demo /?",
            "set-service Demo -StartupType Automatic -WhatIf",
            r"reg add HKCU\Software\Microsoft\Windows\CurrentVersion\Run /?",
            r"remove-item C:\ -Recurse -WhatIf",
            "icacls /?",
            "cipher /?",
        ] {
            let sem = analyze(command);
            assert_ne!(sem.completeness, Completeness::Opaque, "{command}");
            assert!(!sem.mutates(), "recognized no-op/help must not mutate: {command}");
            assert!(!sem.os_destructive, "{command}");
            assert!(!sem.host_persistence, "{command}");
            assert!(!sem.external_irreversible, "{command}");
        }
    }
}
