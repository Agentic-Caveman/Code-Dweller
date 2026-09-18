use super::{
    error::{FlintError, FlintErrorCode, IoFailure},
    host::{FlintHost, FlintOutputSink},
};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

/// Metadata handle returned by the broker, re-exported so builtin modules can
/// name it without touching the filesystem API surface themselves.
pub type FileMetadata = fs::Metadata;

static STAGED_REPLACEMENT_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Directory entry produced by the broker's bound directory enumeration.
///
/// A `std::fs::DirEntry` retains only the path spelling used to enumerate it;
/// using that path after a reparse swap would reopen the attacker-selected
/// directory. Flint keeps the caller-visible spelling separately from the
/// handle-bound enumeration and only exposes the name/type facts callers need.
#[derive(Debug, Clone)]
pub struct FlintDirEntry {
    path: PathBuf,
    file_name: OsString,
    is_dir: bool,
    is_reparse: bool,
    followable: bool,
}

impl FlintDirEntry {
    pub fn path(&self) -> PathBuf {
        self.path.clone()
    }

    pub fn file_name(&self) -> OsString {
        self.file_name.clone()
    }

    pub fn is_dir(&self) -> bool {
        self.is_dir
    }

    fn is_reparse(&self) -> bool {
        self.is_reparse
    }

    /// Whether an operation may resolve THROUGH this entry.
    ///
    /// False for a reparse entry whose target lands outside the directory it
    /// was enumerated from, and for one that cannot be opened at all (a
    /// dangling link). Naming such an entry is in-bounds -- the name is a fact
    /// about the authorized directory -- but following it is not, so a caller
    /// that walks, stats or archives must not resolve it. A caller that only
    /// reports names ignores this.
    pub fn followable(&self) -> bool {
        self.followable
    }
}

/// A live filesystem object plus the logical spelling used for evidence and
/// diagnostics. The object, not `logical_path`, is the mutation target.
pub(crate) struct FlintBoundFile {
    file: fs::File,
    logical_path: PathBuf,
    bound_path: PathBuf,
    identity: String,
    parent: Option<fs::File>,
    name: Option<OsString>,
    existed: bool,
    is_directory: bool,
    target_handle: bool,
}

/// A fully-written replacement object created relative to the already-bound
/// destination parent. It remains a sibling until the transaction journal is
/// durable, then is atomically renamed into the authorized destination.
pub(crate) struct FlintBoundStagedFile {
    file: Option<fs::File>,
    parent: fs::File,
    name: OsString,
    bound_path: PathBuf,
}

struct BoundParent {
    requested: PathBuf,
    parent: fs::File,
    name: OsString,
    bound_target: PathBuf,
    identity: String,
}

impl FlintBoundFile {
    #[allow(clippy::too_many_arguments)]
    fn new(
        file: fs::File,
        logical_path: PathBuf,
        bound_path: PathBuf,
        identity: String,
        parent: Option<fs::File>,
        name: Option<OsString>,
        existed: bool,
        is_directory: bool,
    ) -> Self {
        Self {
            file,
            logical_path,
            bound_path,
            identity,
            parent,
            name,
            existed,
            is_directory,
            target_handle: true,
        }
    }

    fn new_unbound(
        file: fs::File,
        logical_path: PathBuf,
        bound_path: PathBuf,
        identity: String,
        parent: Option<fs::File>,
        name: Option<OsString>,
        existed: bool,
        is_directory: bool,
    ) -> Self {
        let mut target = Self::new(
            file,
            logical_path,
            bound_path,
            identity,
            parent,
            name,
            existed,
            is_directory,
        );
        target.target_handle = false;
        target
    }

    pub(crate) fn logical_path(&self) -> &Path {
        &self.logical_path
    }

    pub(crate) fn bound_path(&self) -> &Path {
        &self.bound_path
    }

    pub(crate) fn identity(&self) -> &str {
        &self.identity
    }

    pub(crate) fn existed(&self) -> bool {
        self.existed
    }

    pub(crate) fn is_directory(&self) -> bool {
        self.is_directory
    }

    pub(crate) fn has_target_handle(&self) -> bool {
        self.target_handle
    }

    pub(crate) fn metadata(&self) -> io::Result<fs::Metadata> {
        self.file.metadata()
    }

    pub(crate) fn version_identity(
        &self,
    ) -> io::Result<crate::tool_loop::FilesystemVersionIdentity> {
        bound_file_version_identity(&self.file)
    }

    pub(crate) fn read_contents(&mut self) -> io::Result<Vec<u8>> {
        if !self.target_handle {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "bound target has no readable handle",
            ));
        }
        self.file.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::new();
        self.file.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    pub(crate) fn create_staged_sibling(
        &self,
        stage_name: &OsStr,
    ) -> io::Result<FlintBoundStagedFile> {
        let parent = self.parent.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "bound write target has no authorized parent handle",
            )
        })?;
        let staged_parent = parent.try_clone()?;
        let file = open_create_bound_child_handle(parent, stage_name)?;
        let bound_path = match bound_path_for_handle(&file) {
            Ok(path) => path,
            Err(error) => {
                let _ = remove_bound_object(&file, Some(&staged_parent), Some(stage_name), false);
                return Err(error);
            }
        };
        Ok(FlintBoundStagedFile {
            file: Some(file),
            parent: staged_parent,
            name: stage_name.to_os_string(),
            bound_path,
        })
    }

    pub(crate) fn promote_staged(
        &mut self,
        staged: &mut FlintBoundStagedFile,
    ) -> io::Result<()> {
        let target_parent = self.parent.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "bound write target has no authorized parent handle",
            )
        })?;
        let target_name = self.name.as_deref().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "bound write target has no entry name")
        })?;
        let replacement = staged.file.take().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "staged replacement has no live handle")
        })?;
        if let Err(error) = promote_staged_bound(
            &replacement,
            &staged.parent,
            &staged.name,
            target_parent,
            target_name,
        ) {
            staged.file = Some(replacement);
            return Err(error);
        }
        // Nothing fallible occurs after the atomic rename succeeds. The
        // destination spelling/identity was already bound and authorized; only
        // ownership of the now-promoted staged handle changes here.
        self.file = replacement;
        self.existed = true;
        self.is_directory = false;
        self.target_handle = true;
        Ok(())
    }

    pub(crate) fn replace_contents(&mut self, bytes: &[u8]) -> io::Result<()> {
        let original_permissions = if self.existed && self.target_handle {
            Some(self.file.metadata()?.permissions())
        } else {
            None
        };
        let counter = STAGED_REPLACEMENT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let stage_name = OsString::from(format!(
            ".codedweller-{}-{counter}.staged",
            std::process::id()
        ));
        let mut staged = self.create_staged_sibling(&stage_name)?;
        if let Err(error) = staged.write_all_synced(bytes) {
            let _ = staged.discard();
            return Err(error);
        }
        if let Some(permissions) = original_permissions.as_ref() {
            if let Err(error) = staged.set_permissions(permissions.clone()) {
                let _ = staged.discard();
                return Err(error);
            }
        }
        if let Err(error) = self.promote_staged(&mut staged) {
            let _ = staged.discard();
            return Err(error);
        }
        Ok(())
    }

    fn copy_contents_to(&mut self, destination: &mut Self) -> io::Result<u64> {
        self.file.seek(SeekFrom::Start(0))?;
        let original_permissions = if destination.existed && destination.target_handle {
            Some(destination.file.metadata()?.permissions())
        } else {
            None
        };
        let counter = STAGED_REPLACEMENT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let stage_name = OsString::from(format!(
            ".codedweller-copy-{}-{counter}.staged",
            std::process::id()
        ));
        let mut staged = destination.create_staged_sibling(&stage_name)?;
        let copied = match staged.copy_from_synced(&mut self.file) {
            Ok(copied) => copied,
            Err(error) => {
                let _ = staged.discard();
                return Err(error);
            }
        };
        if let Some(permissions) = original_permissions.as_ref() {
            if let Err(error) = staged.set_permissions(permissions.clone()) {
                let _ = staged.discard();
                return Err(error);
            }
        }
        if let Err(error) = destination.promote_staged(&mut staged) {
            let _ = staged.discard();
            return Err(error);
        }
        Ok(copied)
    }

    pub(crate) fn remove_bound(&mut self) -> io::Result<()> {
        if !self.existed {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "target does not exist",
            ));
        }
        remove_bound_object(
            &self.file,
            self.parent.as_ref(),
            self.name.as_deref(),
            self.is_directory,
        )
    }

    pub(crate) fn remove_tree_bound(&mut self) -> io::Result<()> {
        if !self.existed {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "target does not exist",
            ));
        }
        if !self.is_directory {
            return self.remove_bound();
        }
        remove_tree_bound_object(
            &self.file,
            self.parent.as_ref(),
            self.name.as_deref(),
        )
    }
}

impl FlintBoundStagedFile {
    pub(crate) fn bound_path(&self) -> &Path {
        &self.bound_path
    }

    fn file_mut(&mut self) -> io::Result<&mut fs::File> {
        self.file.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "staged replacement handle was consumed")
        })
    }

    pub(crate) fn write_all_synced(&mut self, bytes: &[u8]) -> io::Result<()> {
        let file = self.file_mut()?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(bytes)?;
        file.sync_all()
    }

    fn copy_from_synced(&mut self, source: &mut fs::File) -> io::Result<u64> {
        let file = self.file_mut()?;
        let copied = io::copy(source, file)?;
        file.sync_all()?;
        Ok(copied)
    }

    pub(crate) fn set_permissions(&self, permissions: fs::Permissions) -> io::Result<()> {
        self.file
            .as_ref()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "staged replacement handle was consumed",
                )
            })?
            .set_permissions(permissions)
    }

    pub(crate) fn discard(&mut self) -> io::Result<()> {
        let file = self.file.as_ref().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "staged replacement no longer exists")
        })?;
        remove_bound_object(file, Some(&self.parent), Some(&self.name), false)?;
        self.file.take();
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectKind {
    Read,
    Write,
    Delete,
    /// Entering a directory. Path-shaped like the others, but it is not a read
    /// of the contents: it changes how every later relative path in the script
    /// resolves. The native ownership audit found `cd` to be the single largest
    /// builtin form in the corpus with no effect representation at all.
    Cwd,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedPathEffect {
    pub kind: EffectKind,
    pub path: PathBuf,
    pub recursive: bool,
}

/// Effects that are not addressed by a filesystem path. They need the same
/// declare-before-you-do discipline as [`AuthorizedPathEffect`], but they are
/// keyed by a variable name, a pid, or nothing at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NonPathEffect {
    /// Mutating (or removing) one environment variable.
    Env {
        name: String,
        /// True when the variable redirects what actually executes. Recorded
        /// separately because "sets a variable" and "changes which program
        /// runs" are different facts.
        behaviour_altering: bool,
    },
    /// Signalling or terminating a process.
    ProcessSignal { pid: u32 },
    /// Reading process state.
    ProcessInspect,
}

/// Variables whose presence changes which executable runs or what it loads.
/// Flint never resolves capabilities through `PATH`, so its own lane is not
/// bypassed by these — but the effect is still real and must be visible rather
/// than indistinguishable from an ordinary assignment.
pub(super) fn is_behaviour_altering_env(name: &str) -> bool {
    const EXACT: &[&str] = &[
        "PATH",
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "DYLD_INSERT_LIBRARIES",
        "PYTHONPATH",
        "PYTHONSTARTUP",
        "NODE_OPTIONS",
        "NODE_PATH",
        "RUSTC",
        "RUSTC_WRAPPER",
        "RUSTFLAGS",
        "SSH_ASKPASS",
        "BROWSER",
        "EDITOR",
        "VISUAL",
        "PAGER",
        "JAVA_TOOL_OPTIONS",
    ];
    const PREFIXES: &[&str] = &["GIT_", "CARGO_", "NPM_CONFIG_", "BUN_"];
    let upper = name.to_ascii_uppercase();
    EXACT.contains(&upper.as_str()) || PREFIXES.iter().any(|prefix| upper.starts_with(prefix))
}

/// Sole host-filesystem interface for the Flint interpreter. All operations are
/// checked again against the post-expansion effect set immediately before I/O.
/// Path identity/containment semantics come from the host (WS-0).
pub struct FlintIo<'h> {
    host: &'h dyn FlintHost,
    effects: Mutex<Vec<(AuthorizedPathEffect, String)>>,
    non_path_effects: Mutex<Vec<NonPathEffect>>,
    output_sink: Option<Arc<dyn FlintOutputSink>>,
    outer_deadline: Option<Instant>,
    /// Deadline for the builtin currently running under `timeout N`. Separate
    /// from `outer_deadline` so the two can be reported differently.
    command_deadline: Mutex<Option<Instant>>,
}

impl<'h> FlintIo<'h> {
    pub fn new(host: &'h dyn FlintHost) -> Self {
        Self {
            host,
            effects: Mutex::new(Vec::new()),
            non_path_effects: Mutex::new(Vec::new()),
            output_sink: None,
            outer_deadline: None,
            command_deadline: Mutex::new(None),
        }
    }

    pub fn with_execution_budget(
        host: &'h dyn FlintHost,
        output_sink: Option<Arc<dyn FlintOutputSink>>,
        budget: Option<Duration>,
    ) -> Self {
        Self {
            host,
            effects: Mutex::new(Vec::new()),
            non_path_effects: Mutex::new(Vec::new()),
            output_sink,
            outer_deadline: budget.map(|limit| Instant::now() + limit),
            command_deadline: Mutex::new(None),
        }
    }

    pub(super) fn host(&self) -> &'h dyn FlintHost {
        self.host
    }

    pub(super) fn output_sink(&self) -> Option<Arc<dyn FlintOutputSink>> {
        self.output_sink.clone()
    }

    pub(super) fn effective_timeout(
        &self,
        requested: Option<Duration>,
    ) -> (Option<Duration>, bool) {
        let Some(deadline) = self.outer_deadline else {
            return (requested, false);
        };
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        match requested {
            Some(explicit) if explicit <= remaining => (Some(explicit), false),
            _ => (Some(remaining), true),
        }
    }

    /// Absolute form of `path` with its spelling intact. This is what gets
    /// opened, created, and renamed.
    ///
    /// FLINT-CASE-001: this used to be the normalized *comparison identity*,
    /// which lowercases on Windows — and callers wrote to whatever it returned.
    /// So the shell could not create `Cargo.toml`, `Makefile`, `Dockerfile`, or
    /// `README.md`; it produced `cargo.toml` and friends. `mv cargo.toml
    /// Cargo.toml` normalized both sides to the same string, so the rename
    /// became a no-op that returned exit 0. Invisible on case-insensitive
    /// Windows, build-breaking on the Tier 1 Linux and macOS targets.
    ///
    /// Normalization still happens — see `identity_of` — but only to decide
    /// whether an effect was authorized, never to decide what to touch.
    fn absolute_preserving_case(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(path)
        }
    }

    /// The normalized comparison string for containment decisions. Case-folded
    /// on Windows by design: `SRC\A.TXT` and `src\a.txt` are the same file and
    /// must not be separately authorizable.
    fn identity_of(&self, path: &Path) -> String {
        let normalized = PathBuf::from(self.host.normalize_path(&path.to_string_lossy()));
        self.host.path_identity(&normalized)
    }

    pub(super) fn authorize(&self, effect: AuthorizedPathEffect) {
        let absolute = self.absolute_preserving_case(&effect.path);
        // Authorization is a declaration, not permission to probe an OS
        // namespace. Do not let a device spelling reach `path_identity`,
        // which canonicalizes existing components as part of deduplication.
        if path_is_unsafe(&absolute) {
            return;
        }
        let mut effects = self
            .effects
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let identity = self.identity_of(&absolute);
        if !effects.iter().any(|(existing, existing_identity)| {
            existing.kind == effect.kind
                && existing.recursive == effect.recursive
                && existing_identity == &identity
        }) {
            effects.push((AuthorizedPathEffect {
                path: absolute,
                ..effect
            }, identity));
        }
    }

    pub(super) fn authorize_path(&self, kind: EffectKind, path: &Path) {
        self.authorize(AuthorizedPathEffect {
            kind,
            path: path.to_path_buf(),
            recursive: false,
        });
    }

    pub(super) fn authorize_tree(&self, kind: EffectKind, path: &Path) {
        self.authorize(AuthorizedPathEffect {
            kind,
            path: path.to_path_buf(),
            recursive: true,
        });
    }

    pub(super) fn authorize_non_path(&self, effect: NonPathEffect) {
        let mut effects = self
            .non_path_effects
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !effects.contains(&effect) {
            effects.push(effect);
        }
    }

    /// Declared-but-not-yet-performed path effects.
    ///
    /// WS-PERM: read by the static semantic analyzer, which dry-runs the
    /// declaration layer (`authorize_builtin_effects`) without running builtin
    /// bodies. Because the broker denies any builtin I/O that was not declared
    /// here, the declared set is by construction what execution may touch —
    /// there is no second table to drift.
    pub(super) fn declared_path_effects(&self) -> Vec<AuthorizedPathEffect> {
        self.effects
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|(effect, _)| effect.clone())
            .collect()
    }

    /// Declared non-path effects (env mutation, process signal/inspect).
    pub(super) fn declared_non_path_effects(&self) -> Vec<NonPathEffect> {
        self.non_path_effects
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(super) fn authorize_env(&self, name: &str) {
        self.authorize_non_path(NonPathEffect::Env {
            name: name.to_string(),
            behaviour_altering: is_behaviour_altering_env(name),
        });
    }

    pub(super) fn authorize_process_signal(&self, pid: u32) {
        self.authorize_non_path(NonPathEffect::ProcessSignal { pid });
    }

    pub(super) fn authorize_process_inspect(&self) {
        self.authorize_non_path(NonPathEffect::ProcessInspect);
    }

    fn check_non_path(&self, wanted: &NonPathEffect, described: &str) -> Result<(), FlintError> {
        let effects = self
            .non_path_effects
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if effects.contains(wanted) {
            return Ok(());
        }
        Err(FlintError::runtime(
            FlintErrorCode::IoDenied,
            format!("FlintIo rejected an undeclared {described}"),
        ))
    }

    /// Mutating or removing one environment variable. Declared per name, so a
    /// script that declared `FOO` cannot then rewrite `PATH`.
    pub fn mutate_env(&self, name: &str) -> Result<(), FlintError> {
        self.check_non_path(
            &NonPathEffect::Env {
                name: name.to_string(),
                behaviour_altering: is_behaviour_altering_env(name),
            },
            &format!("Env effect on {name}"),
        )
    }

    /// Signalling a process. Declared per pid: authorizing one signal does not
    /// authorize signalling anything else.
    pub fn signal_process(&self, pid: u32) -> Result<(), FlintError> {
        self.check_non_path(
            &NonPathEffect::ProcessSignal { pid },
            &format!("ProcessSignal effect on pid {pid}"),
        )
    }

    /// Reading process state.
    pub fn inspect_processes(&self) -> Result<(), FlintError> {
        self.check_non_path(&NonPathEffect::ProcessInspect, "ProcessInspect effect")
    }

    /// Entering a directory. Separate from reading it: `cd` changes how every
    /// later relative path in the script resolves, and that is the effect being
    /// authorized here.
    pub fn enter_directory(&self, path: &Path) -> Result<PathBuf, FlintError> {
        self.check(EffectKind::Cwd, path)
    }

    /// Bound the builtin about to run. Returns the previous deadline so the
    /// caller can restore it -- `timeout 5 timeout 1 cmd` must not widen.
    pub(super) fn set_command_deadline(&self, deadline: Option<Instant>) -> Option<Instant> {
        let mut slot = self
            .command_deadline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::replace(&mut *slot, deadline)
    }

    /// FLINT-TIMEOUT-001. `timeout N <builtin>` used to drop the duration
    /// entirely: only the external spawn path consulted it, so a builtin child
    /// ran unbounded and 124 could never be produced for it. The foreground
    /// execution budget had the same hole.
    ///
    /// This is a *cooperative* deadline, not preemptive interruption. It fires
    /// only where a builtin asks — here, on every filesystem touch, which
    /// covers the tree-walking cases (`grep -r`, `find`, `du`), and in `sleep`,
    /// which asks between slices.
    ///
    /// It does **not** cover a builtin that spends time between checkpoints:
    /// CPU work, or processing stdin that is already in memory. `awk`, `sort`,
    /// `tr`, `grep` over a pipe, and a pathological regex can all run past the
    /// deadline without ever arriving here. So can any future builtin whose
    /// loop does not ask.
    ///
    /// State of `timeout` after this change:
    ///
    /// ```text
    /// external command                     enforced by the spawn path
    /// builtin doing filesystem work        enforced here
    /// sleep                                enforced by its own slice loop
    /// CPU / in-memory builtin loop         NOT ENFORCED
    /// ```
    ///
    /// Closing the last row needs a generic cancellation checkpoint that
    /// builtin execution loops consult — the same budget, reachable from a
    /// search loop or a sort as well as from an I/O call. That is a design
    /// change, not a widening of this function, and it is deliberately not
    /// attempted here.
    pub(super) fn assert_within_deadline_public(&self) -> Result<(), FlintError> {
        self.assert_within_deadline()
    }

    fn assert_within_deadline(&self) -> Result<(), FlintError> {
        let command = *self
            .command_deadline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        if command.is_some_and(|deadline| now >= deadline) {
            return Err(FlintError::runtime(
                FlintErrorCode::TimedOut,
                "command exceeded the requested limit",
            ));
        }
        if self.outer_deadline.is_some_and(|deadline| now >= deadline) {
            return Err(FlintError::runtime(
                FlintErrorCode::TimedOut,
                "command exceeded the default foreground limit",
            ));
        }
        Ok(())
    }

    fn check(&self, kind: EffectKind, path: &Path) -> Result<PathBuf, FlintError> {
        self.assert_within_deadline()?;
        // Two different things, deliberately kept apart: `target` is what will
        // be touched, `target_identity` is what the authorization check
        // compares. Collapsing them is FLINT-CASE-001.
        let target = self.absolute_preserving_case(path);
        if path_is_unsafe(&target) {
            return Err(unsafe_path_error(kind, &target));
        }
        let target_identity = self.identity_of(&target);
        self.check_identity(kind, &target, &target_identity)?;
        Ok(target)
    }

    /// Check an identity that came from an already-bound OS object. This must
    /// not resolve the caller's pathname again: the object is the authority
    /// boundary for the operation, and its identity is what is being checked.
    fn check_identity(
        &self,
        kind: EffectKind,
        target: &Path,
        target_identity: &str,
    ) -> Result<(), FlintError> {
        let effects = self
            .effects
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let allowed = effects.iter().any(|(effect, authorized_identity)| {
            if effect.kind != kind {
                return false;
            }
            target_identity == authorized_identity
                || (effect.recursive
                    && self.host.identity_within(target_identity, authorized_identity))
        });
        if !allowed {
            return Err(FlintError::runtime(
                FlintErrorCode::IoDenied,
                format!(
                    "FlintIo rejected an undeclared {kind:?} effect on {}",
                    target.display()
                ),
            ));
        }
        Ok(())
    }

    /// Open the target first, then authorize the identity reported by that
    /// open object. Once this returns, the caller must use the handle (or the
    /// descriptor-relative enumeration it provides), never the pathname.
    fn open_verified_handle(
        &self,
        kind: EffectKind,
        path: &Path,
        write: bool,
    ) -> Result<(PathBuf, fs::File, PathBuf, String), FlintError> {
        let requested = self.check(kind, path)?;
        let (file, bound_path) = self.open_bound_object(kind, &requested, write)?;
        let bound_identity = self.identity_of(&bound_path);
        self.check_identity(kind, &bound_path, &bound_identity)?;
        self.host.after_filesystem_authorized();
        Ok((requested, file, bound_path, bound_identity))
    }

    /// Open an object and report the identity of the object the OS actually
    /// selected, without requiring a second child effect grant. This is used
    /// only while validating a reparse entry returned by an already-authorized
    /// directory handle; the caller compares the result with that parent
    /// handle's identity.
    fn open_bound_object(
        &self,
        kind: EffectKind,
        requested: &Path,
        write: bool,
    ) -> Result<(fs::File, PathBuf), FlintError> {
        let file = open_bound_handle(requested, write)
            .map_err(|error| io_error("open", requested, error))?;
        let bound_path = bound_path_for_handle(&file)
            .map_err(|error| io_error("resolve opened path", requested, error))?;
        if path_is_unsafe(&bound_path) {
            return Err(unsafe_path_error(kind, &bound_path));
        }
        Ok((file, bound_path))
    }

    fn bind_write_file(&self, path: &Path) -> Result<FlintBoundFile, FlintError> {
        let binding = self.bind_parent_target(EffectKind::Write, path)?;
        match open_write_bound_child_handle(&binding.parent, &binding.name) {
            Ok(file) => {
                let bound_path = bound_path_for_handle(&file).map_err(|error| {
                    io_error("resolve opened write target", &binding.requested, error)
                })?;
                if path_is_unsafe(&bound_path) {
                    return Err(unsafe_path_error(EffectKind::Write, &bound_path));
                }
                let identity = self.identity_of(&bound_path);
                self.check_identity(EffectKind::Write, &bound_path, &identity)?;
                #[cfg(windows)]
                if handle_is_reparse(&file).map_err(|error| {
                    io_error("inspect write target", &binding.requested, error)
                })? {
                    return Err(unsafe_path_error(EffectKind::Write, &bound_path));
                }
                self.host.after_filesystem_authorized();
                let is_directory = file
                    .metadata()
                    .map(|metadata| metadata.is_dir())
                    .unwrap_or(false);
                Ok(FlintBoundFile::new(
                    file,
                    binding.requested,
                    bound_path,
                    identity,
                    Some(binding.parent),
                    Some(binding.name),
                    true,
                    is_directory,
                ))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // Do not create an empty placeholder merely to obtain a handle.
                // The authorized parent+name is sufficient to stage and later
                // atomically promote a complete replacement.
                self.host.after_filesystem_authorized();
                let file = binding.parent.try_clone().map_err(|error| {
                    io_error("clone write parent", &binding.requested, error)
                })?;
                Ok(FlintBoundFile::new_unbound(
                    file,
                    binding.requested,
                    binding.bound_target,
                    binding.identity,
                    Some(binding.parent),
                    Some(binding.name),
                    false,
                    false,
                ))
            }
            Err(error) => Err(io_error("open write target", &binding.requested, error)),
        }
    }

    fn bind_delete_file(&self, path: &Path) -> Result<FlintBoundFile, FlintError> {
        let binding = self.bind_parent_target(EffectKind::Delete, path)?;

        #[cfg(windows)]
        {
            match open_delete_bound_child_handle(&binding.parent, &binding.name) {
                Ok(file) => {
                    let bound_path = bound_path_for_handle(&file).map_err(|error| {
                        io_error("resolve opened deletion target", &binding.requested, error)
                    })?;
                    let identity = self.identity_of(&bound_path);
                    self.check_identity(EffectKind::Delete, &bound_path, &identity)?;
                    let is_reparse = handle_is_reparse(&file).map_err(|error| {
                        io_error("inspect deletion target", &binding.requested, error)
                    })?;
                    let is_directory = file
                        .metadata()
                        .map(|metadata| metadata.is_dir())
                        .unwrap_or(false);
                    let is_directory = is_directory && !is_reparse;
                    self.host.after_filesystem_authorized();
                    return Ok(FlintBoundFile::new(
                        file,
                        binding.requested,
                        bound_path,
                        identity,
                        Some(binding.parent),
                        Some(binding.name),
                        true,
                        is_directory,
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    let file = binding.parent.try_clone().map_err(|error| {
                        io_error("clone deletion parent", &binding.requested, error)
                    })?;
                    return Ok(FlintBoundFile::new(
                        file,
                        binding.requested,
                        binding.bound_target,
                        binding.identity,
                        Some(binding.parent),
                        Some(binding.name),
                        false,
                        false,
                    ));
                }
                Err(error) => return Err(io_error("open deletion target", &binding.requested, error)),
            }
        }

        #[cfg(unix)]
        {
            let metadata = match bound_child_metadata(&binding.parent, &binding.name) {
                Ok(metadata) => Some(metadata),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(io_error(
                        "inspect deletion target",
                        &binding.requested,
                        error,
                    ))
                }
            };
            let exists = metadata.is_some();
            let is_directory = metadata.is_some_and(|metadata| metadata.is_dir());
            self.host.after_filesystem_authorized();
            let file = match open_delete_bound_child_handle(&binding.parent, &binding.name) {
                Ok(file) => {
                    return Ok(FlintBoundFile::new(
                        file,
                        binding.requested,
                        binding.bound_target,
                        binding.identity,
                        Some(binding.parent),
                        Some(binding.name),
                        exists,
                        is_directory,
                    ))
                }
                Err(error)
                    if error.kind() == io::ErrorKind::PermissionDenied
                        || error.kind() == io::ErrorKind::Other => binding
                    .parent
                    .try_clone()
                    .map_err(|error| io_error("clone deletion parent", &binding.requested, error))?,
                Err(error) => {
                    return Err(io_error(
                        "open deletion target",
                        &binding.requested,
                        error,
                    ))
                }
            };
            return Ok(FlintBoundFile::new_unbound(
                file,
                binding.requested,
                binding.bound_target,
                binding.identity,
                Some(binding.parent),
                Some(binding.name),
                exists,
                is_directory,
            ));
        }

        #[cfg(not(any(unix, windows)))]
        {
            let _ = binding;
            Err(FlintError::runtime(
                FlintErrorCode::IoDenied,
                "bound deletion is not implemented for this target",
            ))
        }
    }

    fn bind_parent_target(
        &self,
        kind: EffectKind,
        path: &Path,
    ) -> Result<BoundParent, FlintError> {
        let requested = self.check(kind, path)?;
        let parent = requested.parent().ok_or_else(|| {
            FlintError::runtime(
                FlintErrorCode::IoDenied,
                format!("FlintIo rejected a path without a parent: {}", requested.display()),
            )
        })?;
        let name = requested
            .file_name()
            .ok_or_else(|| {
            FlintError::runtime(
                FlintErrorCode::IoDenied,
                format!("FlintIo rejected a path without a filename: {}", requested.display()),
            )
        })?
            .to_os_string();
        let parent_file = open_bound_handle(parent, cfg!(windows) && kind == EffectKind::Write)
            .map_err(|error| io_error("open parent", &requested, error))?;
        if !parent_file
            .metadata()
            .map_err(|error| io_error("inspect parent", &requested, error))?
            .is_dir()
        {
            return Err(io_error(
                "open parent",
                &requested,
                io::Error::new(io::ErrorKind::NotADirectory, "bound parent is not a directory"),
            ));
        }
        let bound_parent = bound_path_for_handle(&parent_file)
            .map_err(|error| io_error("resolve opened parent", &requested, error))?;
        let bound_target = bound_parent.join(&name);
        if path_is_unsafe(&bound_target) {
            return Err(unsafe_path_error(kind, &bound_target));
        }
        let identity = self.identity_of(&bound_target);
        self.check_identity(kind, &bound_target, &identity)?;
        Ok(BoundParent {
            requested,
            parent: parent_file,
            name,
            bound_target,
            identity,
        })
    }

    /// Bind an existing target, or its deepest existing parent when the target
    /// is being created. The missing leaf components are returned in the
    /// caller's order; callers that create them must do so relative to the
    /// returned parent handle.
    fn bind_target(
        &self,
        kind: EffectKind,
        path: &Path,
    ) -> Result<(PathBuf, fs::File, PathBuf, bool, bool, Vec<OsString>), FlintError> {
        let requested = self.check(kind, path)?;
        match open_bound_handle(&requested, false) {
            Ok(file) => {
                let bound_path = bound_path_for_handle(&file).map_err(|error| {
                    io_error("resolve opened path", &requested, error)
                })?;
                if path_is_unsafe(&bound_path) {
                    return Err(unsafe_path_error(kind, &bound_path));
                }
                let bound_identity = self.identity_of(&bound_path);
                self.check_identity(kind, &bound_path, &bound_identity)?;
                self.host.after_filesystem_authorized();
                Ok((requested, file, bound_path, true, true, Vec::new()))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut ancestor = requested.clone();
                let mut missing = Vec::new();
                let parent_file = loop {
                    match open_bound_handle(&ancestor, false) {
                        Ok(file) => break file,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            let Some(name) = ancestor.file_name() else {
                                return Err(io_error("open parent", &requested, error));
                            };
                            missing.push(name.to_os_string());
                            if !ancestor.pop() {
                                return Err(io_error("open parent", &requested, error));
                            }
                        }
                        Err(error) => return Err(io_error("open parent", &requested, error)),
                    }
                };
                let bound_ancestor = bound_path_for_handle(&parent_file).map_err(|error| {
                    io_error("resolve opened parent", &requested, error)
                })?;
                let mut bound_path = bound_ancestor;
                for name in missing.iter().rev() {
                    bound_path.push(name);
                }
                if path_is_unsafe(&bound_path) {
                    return Err(unsafe_path_error(kind, &bound_path));
                }
                let bound_identity = self.identity_of(&bound_path);
                self.check_identity(kind, &bound_path, &bound_identity)?;
                self.host.after_filesystem_authorized();
                Ok((
                    requested,
                    parent_file,
                    bound_path,
                    false,
                    missing.len() == 1,
                    missing,
                ))
            }
            Err(error) => Err(io_error("open", &requested, error)),
        }
    }

    pub fn read(&self, path: &Path) -> Result<Vec<u8>, FlintError> {
        let (path, mut file, _, _) = self.open_verified_handle(EffectKind::Read, path, false)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|error| io_error("read", &path, error))?;
        Ok(bytes)
    }

    pub fn read_to_string(&self, path: &Path) -> Result<String, FlintError> {
        let (path, mut file, _, _) = self.open_verified_handle(EffectKind::Read, path, false)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|error| io_error("read", &path, error))?;
        String::from_utf8(bytes).map_err(|error| {
            io_error(
                "read text",
                &path,
                io::Error::new(io::ErrorKind::InvalidData, error),
            )
        })
    }

    /// Authorized handle for streaming reads. Recursive search must not hold a
    /// whole file in memory to look at one line of it, and a file being too
    /// large to slurp is not a reason to leave it unsearched.
    pub fn open_read(&self, path: &Path) -> Result<fs::File, FlintError> {
        let (_, file, _, _) = self.open_verified_handle(EffectKind::Read, path, false)?;
        Ok(file)
    }

    /// Enumerate a directory: name every entry, follow only the ones this
    /// boundary can vouch for.
    ///
    /// A reparse entry is resolved through the same verified directory handle
    /// the enumeration is bound to, and the answer decides exactly one thing --
    /// whether callers may resolve THROUGH that entry. It does not decide
    /// whether the listing succeeds.
    ///
    /// It used to. Any single entry resolving outside the enumerated directory
    /// returned `IoDenied` for the whole call, which is the wrong scope twice
    /// over: the operation asked for is the authorized directory, and one link
    /// inside it pointing elsewhere does not make reading it an escape. A data
    /// root holding a `models` junction to a shared model library therefore had
    /// no listable entries at all -- `ls`, `find` and `du` died on the junction
    /// and took the other thirty-odd entries with them, at `offset 0`, so
    /// `2>/dev/null` and `|| true` could not recover it either. The message
    /// ("rejected reparse entry outside directory") read like a transient
    /// quirk, so agents retried it instead of stopping: one session spent 24
    /// authorized tool calls re-phrasing the same listing.
    ///
    /// Containment is unchanged. Nothing here follows an entry it rejected,
    /// `entry.path` was never authorization-bearing, and every later read,
    /// stat or traversal is re-authorized against the effect grant by
    /// `open_verified_handle` -- which is what already stops `glob` from
    /// exposing an escaping candidate. What changes is that the refusal is
    /// scoped to the entry that earned it.
    pub fn read_dir(&self, path: &Path) -> Result<Vec<FlintDirEntry>, FlintError> {
        let (requested, file, _parent_bound, parent_identity) =
            self.open_verified_handle(EffectKind::Read, path, false)?;
        let mut entries = read_directory_from_handle(&file, &requested)
            .map_err(|error| io_error("read directory", &requested, error))?;
        for entry in &mut entries {
            if !entry.is_reparse {
                continue;
            }
            // Enumeration itself is handle-bound. Resolve a reparse child
            // relative to that same verified directory handle as well; the
            // caller-visible `entry.path` is diagnostic text only and must
            // never become a post-authorization lookup root.
            //
            // Every failure mode collapses to the same answer -- do not follow
            // it -- because the caller cannot tell them apart and must not act
            // on any of them: a dangling link that will not open, a target in a
            // device/pipe namespace, or a target outside the directory being
            // enumerated.
            entry.followable = open_bound_child_following_reparse(&file, &entry.file_name)
                .ok()
                .and_then(|handle| bound_path_for_handle(&handle).ok())
                .is_some_and(|bound_path| {
                    !path_is_unsafe(&bound_path)
                        && self
                            .host
                            .identity_within(&self.identity_of(&bound_path), &parent_identity)
                });
        }
        Ok(entries)
    }

    pub fn metadata(&self, path: &Path) -> Result<fs::Metadata, FlintError> {
        let (path, file, _, _) = self.open_verified_handle(EffectKind::Read, path, false)?;
        file.metadata()
            .map_err(|error| io_error("read metadata", &path, error))
    }

    /// Set a file's modification and access times. A metadata WRITE on the
    /// operand: authorized exactly like writing its bytes, through the same
    /// check. `touch -t` is the only caller.
    pub fn set_file_times(&self, path: &Path, stamp: std::time::SystemTime) -> Result<(), FlintError> {
        let (path, file, _, _) = self.open_verified_handle(EffectKind::Write, path, true)?;
        file.set_times(fs::FileTimes::new().set_modified(stamp).set_accessed(stamp))
            .map_err(|error| io_error("set file times", &path, error))
    }

    pub fn canonicalize(&self, path: &Path) -> Result<PathBuf, FlintError> {
        let (_, _file, bound_path, _) = self.open_verified_handle(EffectKind::Read, path, false)?;
        Ok(bound_path)
    }

    pub fn exists(&self, path: &Path) -> Result<bool, FlintError> {
        match self.open_verified_handle(EffectKind::Read, path, false) {
            Ok(_) => Ok(true),
            Err(error) if error.code == FlintErrorCode::IoDenied => Err(error),
            Err(_) => Ok(false),
        }
    }

    /// Symlink target of `path`, or `None` when it is not a symlink.
    pub fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FlintError> {
        let binding = match self.bind_parent_target(EffectKind::Read, path) {
            Ok(binding) => binding,
            Err(error) if error.code != FlintErrorCode::IoDenied => return Ok(None),
            Err(error) => return Err(error),
        };
        self.host.after_filesystem_authorized();
        match read_link_bound(&binding.parent, &binding.name) {
            Ok(target) => Ok(target),
            Err(_) => Ok(None),
        }
    }

    pub fn write(&self, path: &Path, bytes: &[u8], append: bool) -> Result<(), FlintError> {
        let mut target = self.bind_write_file(path)?;
        let requested = target.logical_path().to_path_buf();
        // Resolve the append here so the host receives the file's complete
        // intended content: the recorded edit path commits whole files, and it
        // needs the before and after of one write, not a suffix.
        let content = if append && target.existed {
            let mut existing = target
                .read_contents()
                .map_err(|error| io_error("read for append", &requested, error))?;
            existing.extend_from_slice(bytes);
            existing
        } else {
            bytes.to_vec()
        };
        self.host
            .commit_write_bound(&mut target, &content)
            .map_err(|error| io_error("write", &requested, error))
    }

    pub fn create_dir(&self, path: &Path) -> Result<(), FlintError> {
        let (requested, parent, _bound_path, existed, parent_existed, missing) =
            self.bind_target(EffectKind::Write, path)?;
        if existed {
            return Err(io_error(
                "create directory",
                &requested,
                io::Error::new(io::ErrorKind::AlreadyExists, "directory already exists"),
            ));
        }
        if !parent_existed || missing.len() != 1 {
            return Err(io_error(
                "create directory",
                &requested,
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "parent directory does not exist",
                ),
            ));
        }
        create_directory_child(&parent, &missing[0])
            .map(|_| ())
            .map_err(|error| io_error("create directory", &requested, error))
    }

    pub fn create_dir_all(&self, path: &Path) -> Result<(), FlintError> {
        let (requested, parent, _bound_path, existed, _parent_existed, missing) =
            self.bind_target(EffectKind::Write, path)?;
        if existed {
            if parent
                .metadata()
                .map(|metadata| metadata.is_dir())
                .unwrap_or(false)
            {
                return Ok(());
            }
            return Err(io_error(
                "create directory",
                &requested,
                io::Error::new(io::ErrorKind::AlreadyExists, "target is not a directory"),
            ));
        }
        let mut current = parent;
        for name in missing.iter().rev() {
            current = create_directory_child(&current, name)
                .map_err(|error| io_error("create directory", &requested, error))?;
        }
        Ok(())
    }

    pub fn remove(&self, path: &Path, recursive: bool) -> Result<(), FlintError> {
        if recursive {
            let mut target = self.bind_delete_file(path)?;
            let requested = target.logical_path().to_path_buf();
            return self
                .host
                .commit_remove_tree_bound(&mut target)
                .map_err(|error| io_error("remove", &requested, error));
        }
        let mut target = self.bind_delete_file(path)?;
        let requested = target.logical_path().to_path_buf();
        self.host
            .commit_remove_bound(&mut target)
            .map_err(|error| io_error("remove", &requested, error))
    }

    pub fn copy(&self, from: &Path, to: &Path) -> Result<u64, FlintError> {
        let (requested_from, source_handle, bound_from, source_identity) =
            self.open_verified_handle(EffectKind::Read, from, false)?;
        let source_is_directory = source_handle
            .metadata()
            .map(|metadata| metadata.is_dir())
            .unwrap_or(false);
        let mut source = FlintBoundFile::new(
            source_handle,
            requested_from,
            bound_from,
            source_identity,
            None,
            None,
            true,
            source_is_directory,
        );
        let mut destination = self.bind_write_file(to)?;
        if source.identity() == destination.identity() {
            return Err(FlintError::runtime(
                FlintErrorCode::ExecutionFailed,
                "FlintIo cannot copy a file onto itself",
            ));
        }
        source
            .copy_contents_to(&mut destination)
            .map_err(|error| io_error("copy", destination.logical_path(), error))
    }

    pub fn rename(&self, from: &Path, to: &Path) -> Result<(), FlintError> {
        let source = self.bind_parent_target(EffectKind::Delete, from)?;
        let destination = self.bind_parent_target(EffectKind::Write, to)?;

        #[cfg(windows)]
        {
            let source_handle = open_delete_bound_child_handle(&source.parent, &source.name)
                .map_err(|error| {
                io_error("open rename source", &source.requested, error)
            })?;
            let source_path = bound_path_for_handle(&source_handle).map_err(|error| {
                io_error("resolve rename source", &source.requested, error)
            })?;
            let source_identity = self.identity_of(&source_path);
            self.check_identity(EffectKind::Delete, &source_path, &source_identity)?;
            self.host.after_filesystem_authorized();
            rename_bound(&source_handle, &destination.parent, &destination.name)
                .map_err(|error| io_error("rename", &destination.requested, error))
        }

        #[cfg(unix)]
        {
            self.host.after_filesystem_authorized();
            rename_bound(&source, &destination)
                .map_err(|error| io_error("rename", &destination.requested, error))
        }

        #[cfg(not(any(unix, windows)))]
        {
            let _ = (source, destination);
            Err(FlintError::runtime(
                FlintErrorCode::IoDenied,
                "bound rename is not implemented for this target",
            ))
        }
    }

    pub fn glob(&self, cwd: &Path, pattern: &str) -> Result<Vec<PathBuf>, FlintError> {
        let absolute = resolve_path(cwd, pattern);
        let (base, segments) = glob_base_and_segments(&absolute);
        self.check(EffectKind::Read, &base)?;
        let mut current = vec![base];
        for segment in segments {
            let mut next = Vec::new();
            for dir in current {
                if has_glob_meta(&segment) {
                    // FLINT-GLOB-005. This was `self.read_dir(&dir)?`, so a
                    // pattern whose directory does not exist ABORTED THE RUN:
                    //
                    //   echo nodir/*.rs            bash prints `nodir/*.rs`
                    //   cat nodir/*.rs || echo ok  bash recovers
                    //
                    // Flint killed the script in both. A directory that is not
                    // there contributes no candidates -- that is a miss, not an
                    // error, and the pattern then falls through as literal the
                    // way an unmatched glob already does.
                    //
                    // Same rule as every other read on this boundary: a broker
                    // denial is NOT a miss and still propagates.
                    let entries = match self.read_dir(&dir) {
                        Ok(entries) => entries,
                        Err(error) if error.code == FlintErrorCode::IoDenied => {
                            return Err(error)
                        }
                        Err(_) => continue,
                    };
                    for entry in entries {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if glob_segment_matches(&segment, &name) {
                            next.push(entry.path());
                        }
                    }
                } else {
                    next.push(dir.join(&segment));
                }
            }
            current = next;
        }
        let mut existing = Vec::with_capacity(current.len());
        for path in current {
            // A final literal segment was previously appended without going
            // through the broker. That exposed an outside target reached via
            // a safe-looking lexical parent (for example, `root/*/secret`)
            // even though the later direct read would be denied. Open the
            // candidate through the same verified-handle boundary used by
            // reads; an absent candidate is still an ordinary glob miss.
            match self.open_verified_handle(EffectKind::Read, &path, false) {
                Ok(_) => existing.push(path),
                Err(error) if error.code == FlintErrorCode::IoDenied => return Err(error),
                Err(error) if error.io_failure == Some(IoFailure::NotFound) => {}
                Err(_) => {}
            }
        }
        let mut current = existing;
        current.sort_by_key(|path| path.to_string_lossy().to_ascii_lowercase());
        Ok(current)
    }

    pub fn glob_with_mask(
        &self,
        cwd: &Path,
        pattern: &str,
        mask: &[bool],
    ) -> Result<Vec<PathBuf>, FlintError> {
        if !has_active_glob(pattern, mask) {
            let literal = resolve_path(cwd, pattern);
            self.check(EffectKind::Read, &literal)?;
            return Ok(vec![literal]);
        }
        let absolute = resolve_path(cwd, pattern);
        let parent = absolute
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let name = absolute
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let name_start = pattern
            .rfind(['/', '\\'])
            .map(|index| pattern[..index].chars().count() + 1)
            .unwrap_or(0);
        let name_mask = mask.get(name_start..).unwrap_or(&[]);
        // Wildcard-parent traversal remains the C21 contract. Preserve the
        // existing traversal path for an entirely active pattern, but fail
        // closed when a protected parent metacharacter would otherwise be
        // reinterpreted by the legacy unmasked walker.
        if parent
            .to_string_lossy()
            .chars()
            .any(|character| matches!(character, '*' | '?' | '['))
        {
            // C04 REGRESSION FIX. This asked whether EVERY character of the
            // pattern was mask-active. The mask marks only unquoted glob
            // metacharacters -- `push_text` sets it as
            // `glob && matches!(ch, '*' | '?' | '[' | ']')` -- so `/`, letters
            // and dots are false even in a fully unquoted word. `sub/*/f.rs`
            // could therefore never satisfy it, delegation never happened, and
            // the multi-component walker this branch exists to reach became
            // unreachable. Every wildcard-parent pattern came back literal, and
            // the missing-directory miss handling inside `glob` (FLINT-GLOB-005)
            // never ran either.
            //
            // The question that actually matters is narrower: `glob` is
            // UNMASKED, so it will treat every metacharacter in the pattern as
            // live. Handing it a pattern is only safe when none of them is
            // quoted or escaped. Asking exactly that restores the pre-C04
            // traversal while keeping C04's provenance -- and it is strictly
            // safer than pre-C04, which had no mask to consult at all.
            //
            // A protected metacharacter anywhere still falls through to the
            // literal result below, which is the existing narrow behaviour.
            // Expanding those correctly needs the mask-aware multi-component
            // walker, and that is C21's scope, not this correction's.
            let delegation_cannot_reactivate = !pattern.chars().enumerate().any(|(index, ch)| {
                matches!(ch, '*' | '?' | '[' | ']')
                    && !mask.get(index).copied().unwrap_or(false)
            });
            return if delegation_cannot_reactivate {
                self.glob(cwd, pattern)
            } else {
                Ok(vec![resolve_path(cwd, pattern)])
            };
        }
        let mut matches = Vec::new();
        // FLINT-GLOB-005, applied to the masked basename path as well.
        //
        // `glob` already treats an absent directory as contributing no
        // candidates -- a miss, not an error -- so `echo nodir/*.rs` prints the
        // pattern and `cat nodir/*.rs || echo ok` recovers. Before C04 every
        // pattern went through `glob` and inherited that. C04 routed expansion
        // here instead, where `read_dir(parent)?` propagated NotFound and killed
        // the run, so the same three oracle cases regressed even though their
        // wildcard is in the basename and never reaches the branch above.
        //
        // A broker denial is NOT a miss and still propagates: this must stay
        // fail-closed on IoDenied, exactly as `glob` does.
        let entries = match self.read_dir(parent) {
            Ok(entries) => entries,
            Err(error) if error.code == FlintErrorCode::IoDenied => return Err(error),
            Err(_) => Vec::new(),
        };
        for entry in entries {
            let matches_pattern = entry
                .file_name()
                .to_str()
                .map(|value| glob_segment_matches_masked(name, name_mask, value, false))
                .unwrap_or(false);
            if matches_pattern {
                // A matching directory entry may itself be a symlink or
                // junction. Check the resolved candidate before retaining it;
                // operation-time checking alone is too late because the
                // expansion layer exposes the returned path.
                let candidate = entry.path();
                match self.open_verified_handle(EffectKind::Read, &candidate, false) {
                    Ok(_) => matches.push(candidate),
                    Err(error) if error.code == FlintErrorCode::IoDenied => return Err(error),
                    Err(_) => {}
                }
            }
        }
        matches.sort_by_key(|path| path.to_string_lossy().to_ascii_lowercase());
        Ok(matches)
    }
}

pub fn resolve_path(cwd: &Path, value: &str) -> PathBuf {
    let path = PathBuf::from(value.replace('/', std::path::MAIN_SEPARATOR_STR));
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}


/// The ONE place a `std::io::Error` becomes a `FlintError`.
///
/// The kind is carried across as a type (FLINT-CD-003). Formatting it into the
/// message and re-reading it later would be string parsing against an OS whose
/// wording is neither stable nor the reference's — Windows says "The system
/// cannot find the file specified", the reference says "No such file or
/// directory", and neither is something to match on.
fn io_error(action: &str, path: &Path, error: std::io::Error) -> FlintError {
    let failure = IoFailure::from(error.kind());
    FlintError::runtime(
        FlintErrorCode::ExecutionFailed,
        format!("Flint could not {action} {}: {error}", path.display()),
    )
    .with_io_failure(failure)
}

fn has_glob_meta(value: &str) -> bool {
    value.contains('*') || value.contains('?') || value.contains('[')
}

fn has_active_glob(value: &str, mask: &[bool]) -> bool {
    value
        .chars()
        .enumerate()
        .any(|(index, character)| {
            mask.get(index).copied().unwrap_or(true)
                && matches!(character, '*' | '?' | '[')
        })
}

fn path_is_unsafe(path: &Path) -> bool {
    let raw = path.as_os_str().to_string_lossy();
    if raw.chars().any(|character| character == '\0') {
        return true;
    }

    #[cfg(windows)]
    {
        let normalized = raw.replace('/', "\\");
        let lower = normalized.to_ascii_lowercase();
        // These namespaces are not ordinary files under an authorized root.
        // `\\?\\C:\\...` and `\\?\\UNC\\...` remain usable extended spellings;
        // GLOBALROOT, PIPE, volume/device names, and `\\.\\` / `\\??\\` do not.
        if lower.starts_with("\\\\.\\")
            || lower.starts_with("\\??\\")
            || lower.starts_with("\\\\??\\")
            || lower.starts_with("\\device\\")
            || lower.starts_with("\\global??\\")
            || lower.starts_with("\\\\?\\globalroot\\")
            || lower.starts_with("\\\\?\\pipe\\")
        {
            return true;
        }
        if let Some(rest) = lower.strip_prefix("\\\\?\\") {
            let normal_extended_drive = rest.len() >= 3
                && rest.as_bytes()[0].is_ascii_alphabetic()
                && rest.as_bytes()[1] == b':'
                && matches!(rest.as_bytes().get(2), Some(byte) if *byte == b'\\' || *byte == b'/');
            let normal_extended_unc = rest.starts_with("unc\\");
            if !normal_extended_drive && !normal_extended_unc {
                return true;
            }
        }

        let bytes = normalized.as_bytes();
        if bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && !bytes
                .get(2)
                .is_some_and(|byte| *byte == b'\\' || *byte == b'/')
        {
            // `C:foo` is drive-relative, not relative to the operation cwd.
            return true;
        }

        for component in path.components() {
            let std::path::Component::Normal(component) = component else {
                continue;
            };
            let component = component.to_string_lossy();
            if component.contains(':') {
                // A colon after the drive prefix names an alternate data
                // stream/device syntax rather than a normal path component.
                return true;
            }
            let base = component
                .trim_end_matches([' ', '.'])
                .split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            if matches!(
                base.as_str(),
                "CON"
                    | "PRN"
                    | "AUX"
                    | "NUL"
                    | "CLOCK$"
                    | "COM1"
                    | "COM2"
                    | "COM3"
                    | "COM4"
                    | "COM5"
                    | "COM6"
                    | "COM7"
                    | "COM8"
                    | "COM9"
                    | "LPT1"
                    | "LPT2"
                    | "LPT3"
                    | "LPT4"
                    | "LPT5"
                    | "LPT6"
                    | "LPT7"
                    | "LPT8"
                    | "LPT9"
            ) {
                return true;
            }
        }
    }

    false
}

fn unsafe_path_error(kind: EffectKind, path: &Path) -> FlintError {
    FlintError::runtime(
        FlintErrorCode::IoDenied,
        format!(
            "FlintIo rejected unsafe {kind:?} path {}",
            path.display()
        ),
    )
}

#[cfg(windows)]
fn open_bound_handle(path: &Path, write: bool) -> io::Result<fs::File> {
    use std::os::windows::{
        ffi::OsStrExt,
        io::FromRawHandle,
    };
    use windows_sys::Win32::{
        Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        },
    };

    let wide = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let access = if write {
        GENERIC_READ | GENERIC_WRITE
    } else {
        GENERIC_READ
    };
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { fs::File::from_raw_handle(handle) })
}

#[cfg(unix)]
fn open_bound_handle(path: &Path, write: bool) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(write)
        .open(path)
}

#[cfg(not(any(unix, windows)))]
fn open_bound_handle(path: &Path, write: bool) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(write)
        .open(path)
}

#[cfg(windows)]
fn open_write_bound_child_handle(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, SYNCHRONIZE,
    };
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
    };

    nt_open_child(
        parent,
        name,
        FILE_READ_DATA
            | FILE_WRITE_DATA
            | FILE_READ_ATTRIBUTES
            | FILE_WRITE_ATTRIBUTES
            | SYNCHRONIZE,
        FILE_OPEN,
        FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
        0,
    )
}

#[cfg(unix)]
fn open_write_bound_child_handle(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, io::{AsRawFd, FromRawFd}},
    };

    let name = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in entry name"))?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { fs::File::from_raw_fd(fd) })
}

#[cfg(not(any(unix, windows)))]
fn open_write_bound_child_handle(_parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!("bound write is not implemented for {name:?}"),
    ))
}

#[cfg(windows)]
fn open_bound_child_following_reparse(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, SYNCHRONIZE};
    use windows_sys::Wdk::Storage::FileSystem::{FILE_OPEN, FILE_SYNCHRONOUS_IO_NONALERT};

    nt_open_child(
        parent,
        name,
        FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_OPEN,
        FILE_SYNCHRONOUS_IO_NONALERT,
        0,
    )
}

#[cfg(unix)]
fn open_bound_child_following_reparse(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, io::{AsRawFd, FromRawFd}},
    };

    let name = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in entry name"))?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { fs::File::from_raw_fd(fd) })
}

#[cfg(not(any(unix, windows)))]
fn open_bound_child_following_reparse(_parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!("bound reparse inspection is not implemented for {name:?}"),
    ))
}

#[cfg(windows)]
fn open_create_bound_child_handle(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_WRITE_DATA, FILE_WRITE_ATTRIBUTES,
        SYNCHRONIZE,
    };
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_CREATE, FILE_NON_DIRECTORY_FILE, FILE_SYNCHRONOUS_IO_NONALERT,
    };

    nt_open_child(
        parent,
        name,
        DELETE
            | FILE_READ_DATA
            | FILE_WRITE_DATA
            | FILE_READ_ATTRIBUTES
            | FILE_WRITE_ATTRIBUTES
            | SYNCHRONIZE,
        FILE_CREATE,
        FILE_NON_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT,
        0,
    )
}

#[cfg(unix)]
fn open_create_bound_child_handle(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    // `/proc/self/fd/N` (or `/dev/fd/N`) is a descriptor-relative namespace:
    // the held parent descriptor remains the lookup root even if its original
    // pathname is replaced. `create_new` also refuses a final symlink.
    let path = descriptor_path(parent)?.join(name);
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
}

#[cfg(not(any(unix, windows)))]
fn open_create_bound_child_handle(_parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!("bound creation is not implemented for {name:?}"),
    ))
}

#[cfg(windows)]
fn open_delete_bound_child_handle(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_READ_ATTRIBUTES, FILE_READ_DATA, SYNCHRONIZE,
    };
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
    };

    match nt_open_child(
        parent,
        name,
        DELETE | FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        windows_sys::Wdk::Storage::FileSystem::FILE_OPEN,
        FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
        0,
    ) {
        Ok(file) => Ok(file),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => nt_open_child(
            parent,
            name,
            DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            windows_sys::Wdk::Storage::FileSystem::FILE_OPEN,
            FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            0,
        ),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn open_delete_bound_child_handle(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use std::{
        ffi::CString,
        os::unix::ffi::OsStrExt,
        os::unix::io::{AsRawFd, FromRawFd},
    };

    let name = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in entry name"))?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { fs::File::from_raw_fd(fd) })
}

#[cfg(windows)]
fn open_delete_tree_child_handle(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, SYNCHRONIZE,
    };
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
    };

    nt_open_child(
        parent,
        name,
        DELETE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_OPEN,
        FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
        0,
    )
}

#[cfg(windows)]
fn nt_open_child(
    parent: &fs::File,
    name: &OsStr,
    desired_access: u32,
    create_disposition: u32,
    create_options: u32,
    file_attributes: u32,
) -> io::Result<fs::File> {
    use std::{
        mem::size_of,
        os::windows::{ffi::OsStrExt, io::{AsRawHandle, FromRawHandle}},
    };
    use windows_sys::Win32::Foundation::{
        RtlNtStatusToDosError, UNICODE_STRING, OBJ_CASE_INSENSITIVE, STATUS_NOT_A_DIRECTORY,
        STATUS_SUCCESS,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::NtCreateFile;

    let mut name = name.encode_wide().collect::<Vec<_>>();
    let byte_length = name
        .len()
        .checked_mul(size_of::<u16>())
        .filter(|length| *length <= usize::from(u16::MAX))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path component is too long"))?;
    let unicode_name = UNICODE_STRING {
        Length: byte_length as u16,
        MaximumLength: byte_length as u16,
        Buffer: name.as_mut_ptr(),
    };
    let object_attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &unicode_name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: std::ptr::null(),
        SecurityQualityOfService: std::ptr::null(),
    };
    let mut io_status = IO_STATUS_BLOCK::default();
    let mut handle = std::ptr::null_mut();
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            desired_access,
            &object_attributes,
            &mut io_status,
            std::ptr::null(),
            file_attributes,
            windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ
                | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE
                | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE,
            create_disposition,
            create_options,
            std::ptr::null(),
            0,
        )
    };
    if status != STATUS_SUCCESS {
        if status == STATUS_NOT_A_DIRECTORY {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "bound parent is not a directory",
            ));
        }
        let error = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    if handle.is_null() {
        return Err(io::Error::other("filesystem open returned a null handle"));
    }
    Ok(unsafe { fs::File::from_raw_handle(handle) })
}

#[cfg(windows)]
fn create_directory_child(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ADD_SUBDIRECTORY, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, SYNCHRONIZE,
    };
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_CREATE, FILE_DIRECTORY_FILE, FILE_SYNCHRONOUS_IO_NONALERT,
    };

    nt_open_child(
        parent,
        name,
        FILE_LIST_DIRECTORY | FILE_ADD_SUBDIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_CREATE,
        FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT,
        0,
    )
}

#[cfg(unix)]
fn create_directory_child(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use std::{
        ffi::CString,
        os::unix::ffi::OsStrExt,
        os::unix::io::{AsRawFd, FromRawFd},
    };

    let name = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in directory name"))?;
    let result = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o777) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { fs::File::from_raw_fd(fd) })
}

#[cfg(not(any(unix, windows)))]
fn create_directory_child(_parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!("bound directory creation is not implemented for {name:?}"),
    ))
}

#[cfg(unix)]
fn remove_bound_object(
    _file: &fs::File,
    parent: Option<&fs::File>,
    name: Option<&std::ffi::OsStr>,
    is_directory: bool,
) -> io::Result<()> {
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, io::AsRawFd},
    };
    let parent = parent.ok_or_else(|| {
        io::Error::new(io::ErrorKind::Unsupported, "missing bound parent directory")
    })?;
    let name = name.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "missing bound directory entry name")
    })?;
    let name = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in directory entry name"))?;
    let flags = if is_directory { libc::AT_REMOVEDIR } else { 0 };
    let result = unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(unix)]
fn remove_tree_bound_object(
    _file: &fs::File,
    parent: Option<&fs::File>,
    name: Option<&std::ffi::OsStr>,
) -> io::Result<()> {
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, io::{AsRawFd, FromRawFd}},
    };
    let parent = parent.ok_or_else(|| {
        io::Error::new(io::ErrorKind::Unsupported, "missing bound parent directory")
    })?;
    let name = name.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "missing bound directory entry name")
    })?;
    let name = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in directory entry name"))?;
    let directory = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0,
        )
    };
    if directory < 0 {
        return Err(io::Error::last_os_error());
    }
    let directory = unsafe { fs::File::from_raw_fd(directory) };
    remove_tree_contents_unix(&directory)?;
    let result = unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(unix)]
fn remove_tree_contents_unix(directory: &fs::File) -> io::Result<()> {
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, io::{AsRawFd, FromRawFd}},
    };
    for entry in fs::read_dir(descriptor_path(directory)?)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_c = CString::new(name.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "NUL in directory entry name")
        })?;
        let file_type = entry.file_type()?;
        if file_type.is_dir() && !file_type.is_symlink() {
            let child = unsafe {
                libc::openat(
                    directory.as_raw_fd(),
                    name_c.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    0,
                )
            };
            if child < 0 {
                return Err(io::Error::last_os_error());
            }
            let child = unsafe { fs::File::from_raw_fd(child) };
            remove_tree_contents_unix(&child)?;
            let result = unsafe {
                libc::unlinkat(directory.as_raw_fd(), name_c.as_ptr(), libc::AT_REMOVEDIR)
            };
            if result != 0 {
                return Err(io::Error::last_os_error());
            }
        } else {
            let result = unsafe { libc::unlinkat(directory.as_raw_fd(), name_c.as_ptr(), 0) };
            if result != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn handle_is_reparse(file: &fs::File) -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
    };
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut information) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((information.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0)
}

#[cfg(windows)]
fn remove_tree_bound_object(
    file: &fs::File,
    parent: Option<&fs::File>,
    name: Option<&std::ffi::OsStr>,
) -> io::Result<()> {
    let directory = match (parent, name) {
        (Some(parent), Some(name)) => open_delete_tree_child_handle(parent, name)?,
        _ => file.try_clone()?,
    };
    let entries = read_directory_from_handle(&directory, Path::new("."))?;
    for entry in entries {
        let child = open_delete_bound_child_handle(&directory, &entry.file_name)?;
        if entry.is_reparse() || !child.metadata()?.is_dir() {
            remove_bound_object(&child, None, None, false)?;
        } else {
            remove_tree_bound_object(&child, Some(&directory), Some(&entry.file_name))?;
        }
    }
    remove_bound_object(file, None, None, true)
}

#[cfg(not(any(unix, windows)))]
fn remove_tree_bound_object(
    _file: &fs::File,
    _parent: Option<&fs::File>,
    _name: Option<&std::ffi::OsStr>,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "bound recursive deletion is not implemented for this target",
    ))
}

#[cfg(windows)]
fn remove_bound_object(
    file: &fs::File,
    _parent: Option<&fs::File>,
    _name: Option<&std::ffi::OsStr>,
    _is_directory: bool,
) -> io::Result<()> {
    use std::{mem::size_of, os::windows::io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        SetFileInformationByHandle, FILE_DISPOSITION_INFO, FileDispositionInfo,
    };
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&info as *const FILE_DISPOSITION_INFO).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(any(unix, windows)))]
fn remove_bound_object(
    _file: &fs::File,
    _parent: Option<&fs::File>,
    _name: Option<&std::ffi::OsStr>,
    _is_directory: bool,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "bound deletion is not implemented for this target",
    ))
}

#[cfg(unix)]
fn promote_staged_bound(
    _staged_file: &fs::File,
    staged_parent: &fs::File,
    staged_name: &OsStr,
    target_parent: &fs::File,
    target_name: &OsStr,
) -> io::Result<()> {
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, io::AsRawFd},
    };
    let staged_name = CString::new(staged_name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in staged name"))?;
    let target_name = CString::new(target_name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in target name"))?;
    let result = unsafe {
        libc::renameat(
            staged_parent.as_raw_fd(),
            staged_name.as_ptr(),
            target_parent.as_raw_fd(),
            target_name.as_ptr(),
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn promote_staged_bound(
    staged_file: &fs::File,
    _staged_parent: &fs::File,
    _staged_name: &OsStr,
    target_parent: &fs::File,
    target_name: &OsStr,
) -> io::Result<()> {
    use std::{
        mem::{offset_of, size_of},
        os::windows::{ffi::OsStrExt, io::AsRawHandle},
    };
    use windows_sys::Win32::Foundation::{RtlNtStatusToDosError, STATUS_SUCCESS};
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    use windows_sys::Wdk::Storage::FileSystem::{
        NtSetInformationFile, FILE_RENAME_IGNORE_READONLY_ATTRIBUTE,
        FILE_RENAME_INFORMATION, FILE_RENAME_POSIX_SEMANTICS,
        FILE_RENAME_REPLACE_IF_EXISTS, FileRenameInformationEx,
    };

    // FileRenameInformationEx is the NT handle-relative form that can replace
    // an existing destination which remains open with FILE_SHARE_DELETE. Both
    // source and destination are already-authorized handles; no caller pathname
    // is reopened for the atomic staged promotion.
    let name = target_name.encode_wide().collect::<Vec<_>>();
    let name_offset = offset_of!(FILE_RENAME_INFORMATION, FileName);
    let size = name_offset
        .checked_add(name.len().saturating_mul(size_of::<u16>()))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "rename name is too long"))?;
    let mut buffer = vec![0u8; size.max(size_of::<FILE_RENAME_INFORMATION>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    unsafe {
        (*info).Anonymous.Flags = FILE_RENAME_REPLACE_IF_EXISTS
            | FILE_RENAME_POSIX_SEMANTICS
            | FILE_RENAME_IGNORE_READONLY_ATTRIBUTE;
        (*info).RootDirectory = target_parent.as_raw_handle();
        (*info).FileNameLength = (name.len() * size_of::<u16>()) as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr().cast::<u8>(),
            buffer.as_mut_ptr().add(name_offset),
            name.len() * size_of::<u16>(),
        );
        let mut io_status = IO_STATUS_BLOCK::default();
        let status = NtSetInformationFile(
            staged_file.as_raw_handle(),
            &mut io_status,
            info.cast(),
            buffer.len() as u32,
            FileRenameInformationEx,
        );
        if status != STATUS_SUCCESS {
            Err(io::Error::from_raw_os_error(
                RtlNtStatusToDosError(status) as i32,
            ))
        } else {
            Ok(())
        }
    }
}

#[cfg(not(any(unix, windows)))]
fn promote_staged_bound(
    _staged_file: &fs::File,
    _staged_parent: &fs::File,
    _staged_name: &OsStr,
    _target_parent: &fs::File,
    _target_name: &OsStr,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "bound staged promotion is not implemented for this target",
    ))
}

#[cfg(unix)]
fn rename_bound(source: &BoundParent, destination: &BoundParent) -> io::Result<()> {
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, io::AsRawFd},
    };
    let source_name = CString::new(source.name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in rename source"))?;
    let destination_name = CString::new(destination.name.as_bytes()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "NUL in rename destination")
    })?;
    let result = unsafe {
        libc::renameat(
            source.parent.as_raw_fd(),
            source_name.as_ptr(),
            destination.parent.as_raw_fd(),
            destination_name.as_ptr(),
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn rename_bound(
    source: &fs::File,
    destination_parent: &fs::File,
    destination_name: &OsStr,
) -> io::Result<()> {
    use std::{
        mem::{offset_of, size_of},
        os::windows::{ffi::OsStrExt, io::AsRawHandle},
    };
    use windows_sys::Win32::Foundation::{RtlNtStatusToDosError, STATUS_SUCCESS};
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    use windows_sys::Wdk::Storage::FileSystem::{
        NtSetInformationFile, FILE_RENAME_INFORMATION, FileRenameInformation,
    };
    let name = destination_name.encode_wide().collect::<Vec<_>>();
    let name_offset = offset_of!(FILE_RENAME_INFORMATION, FileName);
    let size = name_offset
        .checked_add(name.len().saturating_mul(size_of::<u16>()))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "rename name is too long"))?;
    let mut buffer = vec![0u8; size.max(size_of::<FILE_RENAME_INFORMATION>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    unsafe {
        (*info).Anonymous.ReplaceIfExists = true;
        (*info).RootDirectory = destination_parent.as_raw_handle();
        (*info).FileNameLength = (name.len() * size_of::<u16>()) as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr().cast::<u8>(),
            buffer.as_mut_ptr().add(name_offset),
            name.len() * size_of::<u16>(),
        );
        let mut io_status = IO_STATUS_BLOCK::default();
        let status = NtSetInformationFile(
            source.as_raw_handle(),
            &mut io_status,
            info.cast(),
            buffer.len() as u32,
            FileRenameInformation,
        );
        if status != STATUS_SUCCESS {
            Err(io::Error::from_raw_os_error(
                RtlNtStatusToDosError(status) as i32,
            ))
        } else {
            Ok(())
        }
    }
}

#[cfg(windows)]
fn bound_path_for_handle(file: &fs::File) -> io::Result<PathBuf> {
    use std::os::windows::{
        ffi::OsStringExt,
        io::AsRawHandle,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED,
    };

    let handle = file.as_raw_handle();
    let mut buffer = vec![0u16; 512];
    loop {
        let length = unsafe {
            GetFinalPathNameByHandleW(
                handle,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                FILE_NAME_NORMALIZED,
            )
        };
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        if (length as usize) < buffer.len() {
            return Ok(PathBuf::from(OsString::from_wide(
                &buffer[..length as usize],
            )));
        }
        buffer.resize(buffer.len().saturating_mul(2), 0);
    }
}

#[cfg(unix)]
fn descriptor_path(file: &fs::File) -> io::Result<PathBuf> {
    use std::os::unix::io::AsRawFd;

    let fd = file.as_raw_fd().to_string();
    for root in [Path::new("/proc/self/fd"), Path::new("/dev/fd")] {
        let descriptor = root.join(&fd);
        match fs::read_link(&descriptor) {
            Ok(_) => return Ok(descriptor),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no descriptor namespace is available for bound directory access",
    ))
}

#[cfg(unix)]
fn bound_child_metadata(parent: &fs::File, name: &OsStr) -> io::Result<fs::Metadata> {
    fs::symlink_metadata(descriptor_path(parent)?.join(name))
}

#[cfg(unix)]
fn bound_path_for_handle(file: &fs::File) -> io::Result<PathBuf> {
    fs::read_link(descriptor_path(file)?)
}

#[cfg(not(any(unix, windows)))]
fn bound_path_for_handle(file: &fs::File) -> io::Result<PathBuf> {
    let _ = file;
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "bound filesystem handles are not implemented for this target",
    ))
}

#[cfg(windows)]
fn bound_file_version_identity(
    file: &fs::File,
) -> io::Result<crate::tool_loop::FilesystemVersionIdentity> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut information) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let file_index = ((information.nFileIndexHigh as u64) << 32)
        | information.nFileIndexLow as u64;
    let modified = ((information.ftLastWriteTime.dwHighDateTime as u128) << 32)
        | information.ftLastWriteTime.dwLowDateTime as u128;
    let changed = ((information.ftCreationTime.dwHighDateTime as u128) << 32)
        | information.ftCreationTime.dwLowDateTime as u128;
    let byte_length = ((information.nFileSizeHigh as u64) << 32)
        | information.nFileSizeLow as u64;
    Ok(crate::tool_loop::FilesystemVersionIdentity {
        file_id: format!("{}:{file_index}", information.dwVolumeSerialNumber),
        modified,
        changed,
        byte_length,
    })
}

#[cfg(unix)]
fn bound_file_version_identity(
    file: &fs::File,
) -> io::Result<crate::tool_loop::FilesystemVersionIdentity> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    let modified = (metadata.mtime() as i128)
        .saturating_mul(1_000_000_000)
        .saturating_add(metadata.mtime_nsec() as i128) as u128;
    let changed = (metadata.ctime() as i128)
        .saturating_mul(1_000_000_000)
        .saturating_add(metadata.ctime_nsec() as i128) as u128;
    Ok(crate::tool_loop::FilesystemVersionIdentity {
        file_id: format!("{}:{}", metadata.dev(), metadata.ino()),
        modified,
        changed,
        byte_length: metadata.len(),
    })
}

#[cfg(not(any(unix, windows)))]
fn bound_file_version_identity(
    _file: &fs::File,
) -> io::Result<crate::tool_loop::FilesystemVersionIdentity> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "bound filesystem identity is not implemented for this target",
    ))
}

#[cfg(unix)]
fn read_link_bound(parent: &fs::File, name: &OsStr) -> io::Result<Option<PathBuf>> {
    use std::{
        ffi::CString,
        os::unix::{ffi::{OsStrExt, OsStringExt}, io::AsRawFd},
    };
    let name = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in link name"))?;
    let mut buffer = vec![0u8; 256];
    loop {
        let length = unsafe {
            libc::readlinkat(
                parent.as_raw_fd(),
                name.as_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        if length < 0 {
            let error = io::Error::last_os_error();
            return if matches!(
                error.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::NotFound
            ) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let length = length as usize;
        if length < buffer.len() {
            return Ok(Some(PathBuf::from(OsString::from_vec(
                buffer[..length].to_vec(),
            ))));
        }
        buffer.resize(buffer.len().saturating_mul(2), 0);
    }
}

#[cfg(windows)]
fn read_link_bound(parent: &fs::File, name: &OsStr) -> io::Result<Option<PathBuf>> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::{ERROR_NOT_A_REPARSE_POINT, ERROR_PATH_NOT_FOUND},
        Storage::FileSystem::{MAXIMUM_REPARSE_DATA_BUFFER_SIZE},
        System::{IO::{DeviceIoControl}, Ioctl::FSCTL_GET_REPARSE_POINT},
    };

    let file = open_reparse_read_child_handle(parent, name)?;
    let mut buffer = vec![0u8; MAXIMUM_REPARSE_DATA_BUFFER_SIZE as usize];
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_GET_REPARSE_POINT,
            std::ptr::null(),
            0,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let error = io::Error::last_os_error();
        let code = error.raw_os_error();
        return if code == Some(ERROR_NOT_A_REPARSE_POINT as i32)
            || code == Some(ERROR_PATH_NOT_FOUND as i32)
        {
            Ok(None)
        } else {
            Err(error)
        };
    }
    let data = &buffer[..(returned as usize).min(buffer.len())];
    parse_windows_reparse_link(data)
}

#[cfg(not(any(unix, windows)))]
fn read_link_bound(_parent: &fs::File, _name: &OsStr) -> io::Result<Option<PathBuf>> {
    Ok(None)
}

#[cfg(windows)]
fn open_reparse_read_child_handle(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, SYNCHRONIZE};
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
    };

    nt_open_child(
        parent,
        name,
        FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_OPEN,
        FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
        0,
    )
}

#[cfg(windows)]
fn parse_windows_reparse_link(data: &[u8]) -> io::Result<Option<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemServices::{
        IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK,
    };

    if data.len() < 8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated reparse data",
        ));
    }
    let tag = u32::from_le_bytes(data[0..4].try_into().unwrap());
    let path_buffer_offset = match tag {
        IO_REPARSE_TAG_SYMLINK => 20,
        IO_REPARSE_TAG_MOUNT_POINT => 16,
        _ => return Ok(None),
    };
    if data.len() < path_buffer_offset {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated reparse path buffer",
        ));
    }
    let print_offset = u16::from_le_bytes(data[12..14].try_into().unwrap());
    let print_length = u16::from_le_bytes(data[14..16].try_into().unwrap());
    let substitute_offset = u16::from_le_bytes(data[8..10].try_into().unwrap());
    let substitute_length = u16::from_le_bytes(data[10..12].try_into().unwrap());
    let (offset, length) = if print_length != 0 {
        (print_offset, print_length)
    } else {
        (substitute_offset, substitute_length)
    };
    let start = path_buffer_offset
        .checked_add(offset as usize)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "reparse path overflow"))?;
    let end = start
        .checked_add(length as usize)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "reparse path overflow"))?;
    if length % 2 != 0 || end > data.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid reparse path range",
        ));
    }
    let units = data[start..end]
        .chunks(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect::<Vec<_>>();
    Ok(Some(PathBuf::from(OsString::from_wide(&units))))
}

#[cfg(unix)]
fn read_directory_from_handle(
    file: &fs::File,
    requested: &Path,
) -> io::Result<Vec<FlintDirEntry>> {
    let descriptor = descriptor_path(file)?;
    fs::read_dir(descriptor)?
        .map(|entry| {
            let entry = entry?;
            let file_name = entry.file_name();
            let file_type = entry.file_type()?;
            Ok(FlintDirEntry {
                path: requested.join(&file_name),
                file_name,
                is_dir: file_type.is_dir(),
                is_reparse: file_type.is_symlink(),
                // Decided by `read_dir`, which holds the verified parent handle
                // a reparse entry has to be resolved against.
                followable: true,
            })
        })
        .collect()
}

#[cfg(windows)]
fn read_directory_from_handle(
    file: &fs::File,
    requested: &Path,
) -> io::Result<Vec<FlintDirEntry>> {
    use std::{
        mem::size_of,
        ffi::OsStr,
        os::windows::{ffi::OsStringExt, io::AsRawHandle},
        ptr::read_unaligned,
    };
    use windows_sys::Win32::{
        Foundation::ERROR_NO_MORE_FILES,
        Storage::FileSystem::{
            GetFileInformationByHandleEx, FILE_ATTRIBUTE_DIRECTORY, FILE_ID_BOTH_DIR_INFO,
            FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo,
        },
    };

    // `repr(C)` gives this binding trailing alignment padding after the
    // one-element `FileName` array, so `size_of::<...>() - 2` is not the
    // filename offset. Use the field offset itself or every name is shifted
    // into the padding/FileId bytes.
    let header_size = std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
    let record_size = size_of::<FILE_ID_BOTH_DIR_INFO>();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut entries = Vec::new();
    let mut restart = true;

    loop {
        let class = if restart {
            FileIdBothDirectoryRestartInfo
        } else {
            FileIdBothDirectoryInfo
        };
        let ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                class,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                break;
            }
            return Err(error);
        }
        restart = false;

        let mut offset = 0usize;
        loop {
            if buffer.len().saturating_sub(offset) < record_size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated Windows directory record",
                ));
            }
            let info = unsafe {
                read_unaligned(buffer.as_ptr().add(offset).cast::<FILE_ID_BOTH_DIR_INFO>())
            };
            let name_length = info.FileNameLength as usize;
            if !name_length.is_multiple_of(size_of::<u16>())
                || header_size
                    .checked_add(name_length)
                    .and_then(|length| offset.checked_add(length))
                    .is_none_or(|end| end > buffer.len())
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid Windows directory filename length",
                ));
            }
            let name = unsafe {
                std::slice::from_raw_parts(
                    buffer.as_ptr().add(offset + header_size).cast::<u16>(),
                    name_length / size_of::<u16>(),
                )
            };
            let file_name = OsString::from_wide(name);
            if file_name != OsStr::new(".") && file_name != OsStr::new("..") {
                entries.push(FlintDirEntry {
                    path: requested.join(&file_name),
                    file_name,
                    is_dir: (info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0,
                    is_reparse: (info.FileAttributes
                        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT)
                        != 0,
                    // Decided by `read_dir`, which holds the verified parent
                    // handle a reparse entry has to be resolved against.
                    followable: true,
                });
            }

            let next = info.NextEntryOffset as usize;
            if next == 0 {
                break;
            }
            if next < record_size
                || next > buffer.len().saturating_sub(offset)
                || offset + next <= offset
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid Windows directory record offset",
                ));
            }
            offset += next;
        }
    }

    Ok(entries)
}

#[cfg(not(any(unix, windows)))]
fn read_directory_from_handle(
    file: &fs::File,
    requested: &Path,
) -> io::Result<Vec<FlintDirEntry>> {
    let _ = (file, requested);
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "bound directory enumeration is not implemented for this target",
    ))
}

fn glob_base_and_segments(path: &Path) -> (PathBuf, Vec<String>) {
    let mut base = PathBuf::new();
    let mut segments = Vec::new();
    let mut found_meta = false;
    for component in path.components() {
        let text = component.as_os_str().to_string_lossy().to_string();
        if !found_meta && !has_glob_meta(&text) {
            base.push(component.as_os_str());
        } else {
            found_meta = true;
            segments.push(text);
        }
    }
    (base, segments)
}

/// One element of a pathname pattern.
///
/// FLINT-GLOB-001: the matcher below used to index the DP table by pattern
/// CHARACTER, which cannot express a bracket expression — `[ab]` is one element
/// spanning four characters. `[` therefore fell to the literal arm, so
/// `echo [ab].rs` matched nothing and the pattern came back unexpanded.
///
/// Tokenising first is what makes a multi-character element representable.
enum GlobToken {
    /// `*` — any run of characters, including none.
    AnyRun,
    /// `?` — exactly one character.
    AnyOne,
    /// `[…]` — one character from the set.
    Set(Vec<char>),
    /// Anything else, matched literally.
    Literal(char),
}

/// Split a pattern into elements.
///
/// An unterminated `[` is a literal `[`, which is what the reference does:
/// `echo [ab.rs` prints `[ab.rs` rather than failing.
fn glob_tokens_masked(pattern: &[char], mask: &[bool]) -> Vec<GlobToken> {
    let mut tokens = Vec::new();
    let mut index = 0usize;
    let is_active = |position: usize| mask.get(position).copied().unwrap_or(false);
    while index < pattern.len() {
        match pattern[index] {
            '*' if is_active(index) => {
                tokens.push(GlobToken::AnyRun);
                index += 1;
            }
            '?' if is_active(index) => {
                tokens.push(GlobToken::AnyOne);
                index += 1;
            }
            '[' if is_active(index) => {
                // A `]` immediately after `[` (or after a leading negation) is
                // a literal member, not the terminator: `[]a]` is the set
                // `]` and `a`.
                let mut scan = index + 1;
                if matches!(pattern.get(scan), Some('!') | Some('^')) {
                    scan += 1;
                }
                if pattern.get(scan) == Some(&']') {
                    scan += 1;
                }
                match pattern[scan..].iter().enumerate().position(|(offset, ch)| {
                    *ch == ']' && is_active(scan + offset)
                }) {
                    Some(offset) => {
                        let close = scan + offset;
                        tokens.push(GlobToken::Set(pattern[index + 1..close].to_vec()));
                        index = close + 1;
                    }
                    None => {
                        tokens.push(GlobToken::Literal('['));
                        index += 1;
                    }
                }
            }
            literal => {
                tokens.push(GlobToken::Literal(literal));
                index += 1;
            }
        }
    }
    tokens
}

/// Shell pathname matching for one path segment.
///
/// Case-INSENSITIVE in the literal arm, which is FLINT-CASE-002: a recorded
/// pre-existing divergence from the reference, left alone here because
/// changing it is not this pass's business.
fn glob_segment_matches(pattern: &str, value: &str) -> bool {
    glob_segment_matches_with(pattern, value, false)
}

/// The same matcher, with the case rule as a parameter.
///
/// `grep --include` is case-SENSITIVE -- `--include='*.RS'` matches nothing
/// against `a.rs` -- while the shell's pathname expansion here case-folds. The
/// PRIMITIVE is identical (tokenise, then a DP over tokens) and is shared; the
/// SEMANTIC differs and is not. Collapsing them would have made one of the two
/// wrong, and grep's filters are not shell globbing even where they can borrow
/// its machinery.
pub(super) fn glob_segment_matches_with(pattern: &str, value: &str, case_sensitive: bool) -> bool {
    let mask = vec![true; pattern.chars().count()];
    glob_segment_matches_masked(pattern, &mask, value, case_sensitive)
}

fn glob_segment_matches_masked(
    pattern: &str,
    mask: &[bool],
    value: &str,
    case_sensitive: bool,
) -> bool {
    let tokens = glob_tokens_masked(&pattern.chars().collect::<Vec<_>>(), mask);
    let value = value.chars().collect::<Vec<_>>();
    let mut table = vec![vec![false; value.len() + 1]; tokens.len() + 1];
    table[0][0] = true;
    for i in 1..=tokens.len() {
        if matches!(tokens[i - 1], GlobToken::AnyRun) {
            table[i][0] = table[i - 1][0];
        }
        for j in 1..=value.len() {
            table[i][j] = match &tokens[i - 1] {
                GlobToken::AnyRun => table[i - 1][j] || table[i][j - 1],
                GlobToken::AnyOne => table[i - 1][j - 1],
                // Bracket expressions are case-SENSITIVE, matching the
                // reference: `[A].rs` does not match `a.rs`. The literal arm
                // below case-folds, which is a separate, pre-existing
                // divergence (FLINT-CASE-002) and not one to propagate into
                // new code.
                GlobToken::Set(set) => {
                    crate::flint::coreutils::char_set_matches(set, value[j - 1])
                        && table[i - 1][j - 1]
                }
                GlobToken::Literal(ch) => {
                    let same = if case_sensitive {
                        *ch == value[j - 1]
                    } else {
                        ch.eq_ignore_ascii_case(&value[j - 1])
                    };
                    same && table[i - 1][j - 1]
                }
            };
        }
    }
    table[tokens.len()][value.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flint::host::StandaloneHost;

        /// Every write and delete must reach the host's commit hook. Flint's
    /// builtins are a real editor - `sed -i`, `tee`, `cp`, `>` - and when they
    /// wrote straight to disk their edits had no undo snapshot and never
    /// appeared in the diff timeline, which made that view look complete while
    /// being partial.
    #[test]
    fn writes_and_removes_go_through_the_host_commit_hook() {
        use std::sync::Mutex as StdMutex;

        struct RecordingHost {
            inner: StandaloneHost,
            writes: StdMutex<Vec<(PathBuf, Vec<u8>)>>,
            removes: StdMutex<Vec<PathBuf>>,
            transactions: PathBuf,
        }
        impl FlintHost for RecordingHost {
            fn path_identity(&self, path: &Path) -> String { self.inner.path_identity(path) }
            fn normalize_path(&self, raw: &str) -> String { self.inner.normalize_path(raw) }
            fn identity_within(&self, target: &str, root: &str) -> bool {
                self.inner.identity_within(target, root)
            }
            // Delegating test host: forward the VERIFIED contract so the
            // authorized digest reaches the inner host instead of being dropped.
            fn spawn_program_streaming_verified(
                &self,
                program: std::path::PathBuf,
                expected_sha256: &str,
                args: Vec<String>,
                cwd: std::path::PathBuf,
                envs: Vec<(String, String)>,
                stdin: Box<dyn std::io::Read + Send>,
                timeout: Option<std::time::Duration>,
                sink: Option<std::sync::Arc<dyn crate::flint::host::FlintOutputSink>>,
            ) -> Result<crate::flint::host::HostSpawnOutput, String> {
                self.inner.spawn_program_streaming_verified(
                    program, expected_sha256, args, cwd, envs, stdin, timeout, sink,
                )
            }
            fn authorize_egress(&self, url: &str, host: &str) -> Result<(), String> {
                self.inner.authorize_egress(url, host)
            }
            fn capability_request(&self, request: &crate::flint::host::CapabilityRequest) {
                self.inner.capability_request(request)
            }
            fn disk_space(&self, path: &Path) -> Result<(u64, u64), String> {
                self.inner.disk_space(path)
            }
            fn project_executable(&self, source: &Path, destination: &Path) -> Result<(), String> {
                self.inner.project_executable(source, destination)
            }
            fn commit_write_bound(
                &self,
                target: &mut FlintBoundFile,
                bytes: &[u8],
            ) -> std::io::Result<()> {
                self.writes.lock().unwrap().push((
                    target.logical_path().to_path_buf(),
                    bytes.to_vec(),
                ));
                crate::tool_loop::commit_bound_file_bytes(
                    &self.transactions,
                    target,
                    bytes.to_vec(),
                )
                .map(|_| ())
                .map_err(|error| std::io::Error::other(error.to_string()))
            }
            fn commit_remove_bound(&self, target: &mut FlintBoundFile) -> std::io::Result<()> {
                self.removes
                    .lock()
                    .unwrap()
                    .push(target.logical_path().to_path_buf());
                crate::tool_loop::commit_bound_file_remove(
                    &self.transactions,
                    target,
                    false,
                )
                .map_err(crate::tool_loop::BoundFilesystemCommitError::into_io_error)
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file.txt");
        let host = RecordingHost {
            inner: StandaloneHost::new(),
            writes: StdMutex::new(Vec::new()),
            removes: StdMutex::new(Vec::new()),
            transactions: temp.path().join("transactions"),
        };
        let io = FlintIo::new(&host);
        io.authorize_tree(EffectKind::Write, temp.path());
        io.authorize_tree(EffectKind::Delete, temp.path());

        io.write(&path, b"one
", false).unwrap();
        // An append arrives at the hook as the file's whole intended content,
        // because the commit path commits whole files, not suffixes.
        io.write(&path, b"two
", true).unwrap();
        io.remove(&path, false).unwrap();

        let writes = host.writes.lock().unwrap();
        assert_eq!(writes.len(), 2, "both writes reached the commit hook");
        assert_eq!(writes[0].1, b"one
");
        assert_eq!(writes[1].1, b"one
two
", "append resolved before commit");
        assert_eq!(host.removes.lock().unwrap().len(), 1);
        assert!(temp.path().join("transactions").is_dir());
        assert_eq!(fs::read_dir(temp.path().join("transactions")).unwrap().count(), 0);
    }

    #[test]
    fn foreground_budget_wins_only_when_it_is_earlier_than_explicit_timeout() {
        let host = StandaloneHost::new();
        let io = FlintIo::with_execution_budget(
            &host,
            None,
            Some(std::time::Duration::from_secs(60)),
        );
        let (effective, outer_won) = io.effective_timeout(Some(std::time::Duration::from_secs(600)));
        assert!(outer_won);
        assert!(effective.unwrap() <= std::time::Duration::from_secs(60));

        let io = FlintIo::with_execution_budget(
            &host,
            None,
            Some(std::time::Duration::from_secs(600)),
        );
        let (effective, outer_won) = io.effective_timeout(Some(std::time::Duration::from_secs(60)));
        assert!(!outer_won);
        assert_eq!(effective, Some(std::time::Duration::from_secs(60)));
    }

/// FLINT-CASE-001: the two jobs `check` does must stay separated. It hands
    /// back the path to touch, spelling intact, while deciding authorization on
    /// the case-folded identity. Fixing the first must not narrow or widen the
    /// second.
    #[test]
    fn check_preserves_spelling_without_widening_authorization() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let target = temp.path().join("Cargo.toml");
        io.authorize_path(EffectKind::Write, &target);

        // What gets touched keeps its case — this is the whole defect.
        let resolved = io.check(EffectKind::Write, &target).unwrap();
        assert_eq!(
            resolved.file_name().unwrap().to_string_lossy(),
            "Cargo.toml"
        );

        // Authorization still folds case: the same file spelled differently is
        // the same file, not a second thing needing its own grant.
        let variant = temp.path().join("CARGO.TOML");
        let folded = io.check(EffectKind::Write, &variant).unwrap();
        assert_eq!(
            folded.file_name().unwrap().to_string_lossy(),
            "CARGO.TOML",
            "the caller's spelling is returned, not the authorized one"
        );

        // And nothing else was authorized by accident.
        assert!(
            io.check(EffectKind::Write, &temp.path().join("other.toml"))
                .is_err(),
            "an undeclared sibling must still be refused"
        );
        assert!(
            io.check(EffectKind::Read, &target).is_err(),
            "a write grant must not become a read grant"
        );
    }

    #[test]
    fn undeclared_io_is_denied_and_declared_io_succeeds() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("x.txt");
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        assert!(io.write(&path, b"x", false).is_err());
        io.authorize_path(EffectKind::Write, &path);
        io.write(&path, b"x", false).unwrap();
        io.authorize_path(EffectKind::Read, &path);
        assert_eq!(io.read_to_string(&path).unwrap(), "x");
    }

    /// The four effect families the native ownership audit found missing.
    ///
    /// Each was reachable before this test existed: `cd` changed the working
    /// directory, `export` rewrote the environment, `kill` signalled a process,
    /// and `ps` read process state — none of them declaring anything. Declaring
    /// a `Read` of a directory is not declaring that you entered it.
    #[test]
    fn cwd_env_signal_and_inspect_are_denied_until_declared() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);

        // Cwd is its own effect: a declared Read of the directory does not
        // authorize entering it.
        io.authorize_path(EffectKind::Read, temp.path());
        assert!(
            io.enter_directory(temp.path()).is_err(),
            "a Read of a directory must not authorize entering it"
        );
        io.authorize_path(EffectKind::Cwd, temp.path());
        io.enter_directory(temp.path()).unwrap();

        // Env is declared per name.
        assert!(io.mutate_env("FOO").is_err());
        io.authorize_env("FOO");
        io.mutate_env("FOO").unwrap();
        assert!(
            io.mutate_env("PATH").is_err(),
            "declaring one variable must not authorize another"
        );

        // ProcessSignal is declared per pid.
        assert!(io.signal_process(4242).is_err());
        io.authorize_process_signal(4242);
        io.signal_process(4242).unwrap();
        assert!(
            io.signal_process(4243).is_err(),
            "declaring one pid must not authorize signalling another"
        );

        // ProcessInspect has no target, but still has to be declared.
        assert!(io.inspect_processes().is_err());
        io.authorize_process_inspect();
        io.inspect_processes().unwrap();
    }

    /// The three process concepts are not interchangeable.
    ///
    /// The native audit found all three filed under one word, "spawn". Starting
    /// a process, signalling one, and reading process state are separate
    /// effects with separate authorization shapes, and a single word for all
    /// three cannot express any of them. This pins that they never substitute
    /// for one another in either direction — otherwise `ps` would quietly carry
    /// the authority to `kill`, which is the exact collapse the split exists to
    /// prevent.
    #[test]
    fn process_inspect_and_signal_never_substitute_for_each_other() {
        let host = StandaloneHost::new();

        // Inspect authority does not confer signal authority.
        let io = FlintIo::new(&host);
        io.authorize_process_inspect();
        io.inspect_processes().unwrap();
        assert!(
            io.signal_process(4242).is_err(),
            "reading process state must not authorize signalling a process"
        );

        // Nor the reverse: holding a signal grant for a pid does not let you
        // read the process table.
        let io = FlintIo::new(&host);
        io.authorize_process_signal(4242);
        io.signal_process(4242).unwrap();
        assert!(
            io.inspect_processes().is_err(),
            "signalling a process must not authorize reading process state"
        );

        // And neither is satisfied by path authority, which is the family they
        // were previously indistinguishable from at the declaration site.
        let temp = tempfile::tempdir().unwrap();
        let io = FlintIo::new(&host);
        io.authorize_tree(EffectKind::Read, temp.path());
        io.authorize_tree(EffectKind::Write, temp.path());
        assert!(io.inspect_processes().is_err());
        assert!(io.signal_process(4242).is_err());
    }

    /// §5.10e: "sets a variable" and "changes which program runs" are different
    /// facts and must not be indistinguishable.
    #[test]
    fn behaviour_altering_environment_variables_are_marked() {
        for name in ["PATH", "path", "RUSTC_WRAPPER", "GIT_SSH_COMMAND", "CARGO_TARGET_DIR", "NODE_OPTIONS"] {
            assert!(is_behaviour_altering_env(name), "{name} redirects execution");
        }
        for name in ["FOO", "MY_TOKEN", "CI", "PATHOLOGY"] {
            assert!(!is_behaviour_altering_env(name), "{name} is an ordinary variable");
        }
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_env("PATH");
        io.authorize_env("FOO");
        let declared = io.non_path_effects.lock().unwrap().clone();
        assert!(declared.contains(&NonPathEffect::Env {
            name: "PATH".into(),
            behaviour_altering: true
        }));
        assert!(declared.contains(&NonPathEffect::Env {
            name: "FOO".into(),
            behaviour_altering: false
        }));
    }

    #[test]
    fn file_write_does_not_create_an_undeclared_parent_directory() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("missing").join("x.txt");
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Write, &path);
        assert!(io.write(&path, b"x", false).is_err());
        assert!(!temp.path().join("missing").exists());
    }

    #[cfg(unix)]
    fn make_directory_link(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    #[cfg(windows)]
    fn make_directory_link(target: &Path, link: &Path) -> bool {
        let mut command = std::process::Command::new("cmd");
        crate::windows_spawn::mark_no_window(&mut command);
        command
            .args([
                "/c",
                "mklink",
                "/J",
                &link.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .status()
            .is_ok_and(|status| status.success())
    }

    #[cfg(unix)]
    fn replace_directory_link(target: &Path, link: &Path) -> bool {
        std::fs::remove_file(link).is_ok() && make_directory_link(target, link)
    }

    #[cfg(windows)]
    fn replace_directory_link(target: &Path, link: &Path) -> bool {
        std::fs::remove_dir(link).is_ok() && make_directory_link(target, link)
    }

    #[test]
    fn glob_rejects_an_outside_reparse_candidate_before_exposure() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("secret.txt"), b"inside").unwrap();
        fs::write(outside.join("secret.txt"), b"outside").unwrap();

        let escape = root.join("escape");
        if !make_directory_link(&outside, &escape) {
            eprintln!("directory reparse/link creation unavailable; skipping witness");
            return;
        }

        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_tree(EffectKind::Read, &root);

        let pattern = root.join("*").join("secret.txt");
        let error = io
            .glob(temp.path(), &pattern.to_string_lossy())
            .expect_err("glob must not expose a candidate whose target escapes the grant");
        assert_eq!(error.code, FlintErrorCode::IoDenied, "{}", error.message);

        let mask = vec![true; pattern.to_string_lossy().chars().count()];
        let error = io
            .glob_with_mask(temp.path(), &pattern.to_string_lossy(), &mask)
            .expect_err("masked glob must not expose a candidate whose target escapes the grant");
        assert_eq!(error.code, FlintErrorCode::IoDenied, "{}", error.message);
    }

    #[test]
    fn glob_allows_inside_reparse_aliases_and_does_not_loop_on_finite_cycles() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let target = root.join("target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("marker.txt"), b"marker").unwrap();

        let alias_a = root.join("alias-a");
        let alias_b = root.join("alias-b");
        if !make_directory_link(&target, &alias_a) || !make_directory_link(&target, &alias_b) {
            eprintln!("directory reparse/link creation unavailable; skipping witness");
            return;
        }

        let cycle_a = root.join("cycle-a");
        let cycle_b = root.join("cycle-b");
        fs::create_dir_all(&cycle_a).unwrap();
        fs::create_dir_all(&cycle_b).unwrap();
        if !make_directory_link(&cycle_b, &cycle_a.join("back"))
            || !make_directory_link(&cycle_a, &cycle_b.join("back"))
        {
            eprintln!("directory reparse/link creation unavailable; skipping witness");
            return;
        }
        fs::write(cycle_a.join("marker.txt"), b"a").unwrap();
        fs::write(cycle_b.join("marker.txt"), b"b").unwrap();

        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_tree(EffectKind::Read, &root);

        let pattern = root.join("alias-*").join("marker.txt");
        let aliases = io
            .glob(temp.path(), &pattern.to_string_lossy())
            .unwrap();
        assert_eq!(aliases.len(), 2, "safe aliases must remain visible: {aliases:?}");
        for path in aliases {
            assert!(
                io.host().identity_within(
                    &io.host().path_identity(&path),
                    &io.host().path_identity(&root)
                ),
                "safe alias escaped the authorized tree: {}",
                path.display()
            );
        }

        let finite = root
            .join("cycle-a")
            .join("back")
            .join("back")
            .join("marker.txt");
        let result = io.glob(temp.path(), &finite.to_string_lossy()).unwrap();
        assert_eq!(result.len(), 1, "finite cycle path must terminate: {result:?}");
    }

    #[cfg(any(unix, windows))]
    struct SwapAfterIdentityHost {
        inner: StandaloneHost,
        link: PathBuf,
        outside: PathBuf,
        armed: std::sync::atomic::AtomicBool,
        swapped: std::sync::atomic::AtomicBool,
        identity_calls: std::sync::atomic::AtomicUsize,
        swap_on_identity_call: usize,
    }

    #[cfg(any(unix, windows))]
    impl SwapAfterIdentityHost {
        fn arm(&self) {
            self.identity_calls
                .store(0, std::sync::atomic::Ordering::Release);
            self.armed.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    #[cfg(any(unix, windows))]
    impl FlintHost for SwapAfterIdentityHost {
        fn path_identity(&self, path: &Path) -> String {
            let identity = self.inner.path_identity(path);
            let call = self
                .identity_calls
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
                + 1;
            if self.armed.load(std::sync::atomic::Ordering::Acquire)
                && call == self.swap_on_identity_call
                && self
                    .swapped
                    .compare_exchange(
                        false,
                        true,
                        std::sync::atomic::Ordering::AcqRel,
                        std::sync::atomic::Ordering::Acquire,
                    )
                    .is_ok()
            {
                assert!(
                    replace_directory_link(&self.outside, &self.link),
                    "test link replacement must succeed"
                );
            }
            identity
        }

        fn normalize_path(&self, raw: &str) -> String {
            self.inner.normalize_path(raw)
        }

        fn identity_within(&self, target: &str, root: &str) -> bool {
            self.inner.identity_within(target, root)
        }

        // Delegating test host: forward the VERIFIED contract so the
        // authorized digest reaches the inner host instead of being dropped.
        fn spawn_program_streaming_verified(
            &self,
            program: std::path::PathBuf,
            expected_sha256: &str,
            args: Vec<String>,
            cwd: std::path::PathBuf,
            envs: Vec<(String, String)>,
            stdin: Box<dyn std::io::Read + Send>,
            timeout: Option<std::time::Duration>,
            sink: Option<std::sync::Arc<dyn crate::flint::host::FlintOutputSink>>,
        ) -> Result<crate::flint::host::HostSpawnOutput, String> {
            self.inner.spawn_program_streaming_verified(
                program, expected_sha256, args, cwd, envs, stdin, timeout, sink,
            )
        }

        fn authorize_egress(&self, url: &str, host: &str) -> Result<(), String> {
            self.inner.authorize_egress(url, host)
        }

        fn capability_request(&self, request: &crate::flint::host::CapabilityRequest) {
            self.inner.capability_request(request)
        }

        fn disk_space(&self, path: &Path) -> Result<(u64, u64), String> {
            self.inner.disk_space(path)
        }

        fn project_executable(&self, source: &Path, destination: &Path) -> Result<(), String> {
            self.inner.project_executable(source, destination)
        }
    }

    #[cfg(any(unix, windows))]
    struct SwapAfterAuthorizationHost {
        inner: StandaloneHost,
        link: PathBuf,
        outside: PathBuf,
        authorization_calls: std::sync::atomic::AtomicUsize,
        swap_on_authorization_call: usize,
        swapped: std::sync::atomic::AtomicBool,
    }

    #[cfg(any(unix, windows))]
    impl FlintHost for SwapAfterAuthorizationHost {
        fn path_identity(&self, path: &Path) -> String {
            self.inner.path_identity(path)
        }

        fn normalize_path(&self, raw: &str) -> String {
            self.inner.normalize_path(raw)
        }

        fn identity_within(&self, target: &str, root: &str) -> bool {
            self.inner.identity_within(target, root)
        }

        fn after_filesystem_authorized(&self) {
            let call = self
                .authorization_calls
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
                + 1;
            if call == self.swap_on_authorization_call
                && self
                    .swapped
                    .compare_exchange(
                        false,
                        true,
                        std::sync::atomic::Ordering::AcqRel,
                        std::sync::atomic::Ordering::Acquire,
                    )
                    .is_ok()
            {
                assert!(
                    replace_directory_link(&self.outside, &self.link),
                    "test link replacement must succeed"
                );
            }
        }

        fn commit_write_bound(
            &self,
            target: &mut FlintBoundFile,
            bytes: &[u8],
        ) -> std::io::Result<()> {
            crate::tool_loop::commit_bound_file_bytes(
                &self.outside.join(".flint-transactions"),
                target,
                bytes.to_vec(),
            )
            .map(|_| ())
            .map_err(|error| std::io::Error::other(error.to_string()))
        }

        // Delegating test host: forward the VERIFIED contract so the
        // authorized digest reaches the inner host instead of being dropped.
        fn spawn_program_streaming_verified(
            &self,
            program: std::path::PathBuf,
            expected_sha256: &str,
            args: Vec<String>,
            cwd: std::path::PathBuf,
            envs: Vec<(String, String)>,
            stdin: Box<dyn std::io::Read + Send>,
            timeout: Option<std::time::Duration>,
            sink: Option<std::sync::Arc<dyn crate::flint::host::FlintOutputSink>>,
        ) -> Result<crate::flint::host::HostSpawnOutput, String> {
            self.inner.spawn_program_streaming_verified(
                program, expected_sha256, args, cwd, envs, stdin, timeout, sink,
            )
        }

        fn authorize_egress(&self, url: &str, host: &str) -> Result<(), String> {
            self.inner.authorize_egress(url, host)
        }

        fn capability_request(&self, request: &crate::flint::host::CapabilityRequest) {
            self.inner.capability_request(request)
        }

        fn disk_space(&self, path: &Path) -> Result<(u64, u64), String> {
            self.inner.disk_space(path)
        }

        fn project_executable(&self, source: &Path, destination: &Path) -> Result<(), String> {
            self.inner.project_executable(source, destination)
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn read_rejects_a_reparse_target_swapped_before_open() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("secret.txt"), b"inside").unwrap();
        fs::write(outside.join("secret.txt"), b"outside").unwrap();
        assert!(make_directory_link(&inside, &link));

        let target = link.join("secret.txt");
        let host = SwapAfterIdentityHost {
            inner: StandaloneHost::new(),
            link,
            outside: outside.clone(),
            armed: std::sync::atomic::AtomicBool::new(false),
            swapped: std::sync::atomic::AtomicBool::new(false),
            identity_calls: std::sync::atomic::AtomicUsize::new(0),
            swap_on_identity_call: 1,
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Read, &target);
        host.arm();

        let error = io
            .read(&target)
            .expect_err("a target substituted after the identity check must be denied");
        assert_eq!(error.code, FlintErrorCode::IoDenied, "{}", error.message);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn read_uses_the_verified_handle_after_the_original_path_is_swapped() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("secret.txt"), b"inside").unwrap();
        fs::write(outside.join("secret.txt"), b"outside").unwrap();
        assert!(make_directory_link(&inside, &link));

        let target = link.join("secret.txt");
        let host = SwapAfterIdentityHost {
            inner: StandaloneHost::new(),
            link,
            outside: outside.clone(),
            armed: std::sync::atomic::AtomicBool::new(false),
            swapped: std::sync::atomic::AtomicBool::new(false),
            identity_calls: std::sync::atomic::AtomicUsize::new(0),
            // Call 1 is the requested pathname check. Call 2 is the final
            // identity check for the opened handle.
            swap_on_identity_call: 2,
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Read, &target);
        host.arm();

        let bytes = io
            .read(&target)
            .expect("the already-open inside handle remains safe");
        assert_eq!(bytes, b"inside");
        assert!(
            host.swapped.load(std::sync::atomic::Ordering::Acquire),
            "the pathname was swapped after handle verification"
        );
        assert_eq!(fs::read(&target).unwrap(), b"outside");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn open_read_uses_the_verified_handle_after_the_original_path_is_swapped() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("secret.txt"), b"inside").unwrap();
        fs::write(outside.join("secret.txt"), b"outside").unwrap();
        assert!(make_directory_link(&inside, &link));

        let target = link.join("secret.txt");
        let host = SwapAfterIdentityHost {
            inner: StandaloneHost::new(),
            link,
            outside,
            armed: std::sync::atomic::AtomicBool::new(false),
            swapped: std::sync::atomic::AtomicBool::new(false),
            identity_calls: std::sync::atomic::AtomicUsize::new(0),
            swap_on_identity_call: 2,
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Read, &target);
        host.arm();

        let mut file = io.open_read(&target).unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"inside");
        assert!(host.swapped.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(fs::read(&target).unwrap(), b"outside");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn metadata_uses_the_verified_handle_after_the_original_path_is_swapped() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("secret.txt"), b"inside").unwrap();
        fs::write(outside.join("secret.txt"), b"outside-long").unwrap();
        assert!(make_directory_link(&inside, &link));

        let target = link.join("secret.txt");
        let host = SwapAfterIdentityHost {
            inner: StandaloneHost::new(),
            link,
            outside,
            armed: std::sync::atomic::AtomicBool::new(false),
            swapped: std::sync::atomic::AtomicBool::new(false),
            identity_calls: std::sync::atomic::AtomicUsize::new(0),
            swap_on_identity_call: 2,
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Read, &target);
        host.arm();

        assert_eq!(io.metadata(&target).unwrap().len(), 6);
        assert!(host.swapped.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(fs::metadata(&target).unwrap().len(), 12);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn read_dir_uses_the_verified_directory_handle_after_the_original_path_is_swapped() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("inside.txt"), b"inside").unwrap();
        fs::write(outside.join("outside.txt"), b"outside").unwrap();
        assert!(make_directory_link(&inside, &link));

        let host = SwapAfterIdentityHost {
            inner: StandaloneHost::new(),
            link: link.clone(),
            outside: outside.clone(),
            armed: std::sync::atomic::AtomicBool::new(false),
            swapped: std::sync::atomic::AtomicBool::new(false),
            identity_calls: std::sync::atomic::AtomicUsize::new(0),
            swap_on_identity_call: 2,
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Read, &link);
        host.arm();

        let entries = io.read_dir(&link).unwrap();
        assert_eq!(
            entries.len(),
            1,
            "bound entries: {:?}",
            entries
                .iter()
                .map(|entry| entry.file_name())
                .collect::<Vec<_>>()
        );
        assert_eq!(entries[0].file_name(), OsString::from("inside.txt"));
        assert!(host.swapped.load(std::sync::atomic::Ordering::Acquire));
        assert!(link.join("outside.txt").exists());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn read_dir_reparse_check_uses_bound_parent_after_final_authorization() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(inside.join("inside-target")).unwrap();
        fs::create_dir_all(outside.join("outside-target")).unwrap();
        assert!(make_directory_link(&inside, &link));
        assert!(make_directory_link(
            &inside.join("inside-target"),
            &inside.join("child"),
        ));
        assert!(make_directory_link(
            &outside.join("outside-target"),
            &outside.join("child"),
        ));

        let host = SwapAfterAuthorizationHost {
            inner: StandaloneHost::new(),
            link: link.clone(),
            outside: outside.clone(),
            authorization_calls: std::sync::atomic::AtomicUsize::new(0),
            swap_on_authorization_call: 1,
            swapped: std::sync::atomic::AtomicBool::new(false),
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Read, &link);

        let entries = io
            .read_dir(&link)
            .expect("reparse validation must stay rooted at the bound inside directory");
        assert!(host.swapped.load(std::sync::atomic::Ordering::Acquire));
        assert!(entries.iter().any(|entry| entry.file_name() == OsString::from("child")));
        assert!(
            link.join("child").exists(),
            "the caller spelling now resolves through the swapped outside parent"
        );
    }

    /// One entry pointing elsewhere refuses one entry, not the directory.
    ///
    /// Reading an authorized directory is not an escape because something
    /// inside it points out; the escape would be resolving that entry, and
    /// that is what `followable()` withholds and what the second half of this
    /// witness proves is still denied.
    #[cfg(any(unix, windows))]
    #[test]
    fn read_dir_marks_an_escaping_entry_and_keeps_the_rest_of_the_listing() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(root.join("kept.txt"), b"kept").unwrap();
        fs::write(outside.join("secret.txt"), b"outside").unwrap();

        let escape = root.join("escape");
        if !make_directory_link(&outside, &escape) {
            eprintln!("directory reparse/link creation unavailable; skipping witness");
            return;
        }
        let alias = root.join("alias");
        assert!(make_directory_link(&inside, &alias));

        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_tree(EffectKind::Read, &root);

        let entries = io
            .read_dir(&root)
            .expect("one escaping entry must not fail the whole listing");
        let named = |name: &str| {
            entries
                .iter()
                .find(|entry| entry.file_name() == OsString::from(name))
        };
        assert!(named("kept.txt").is_some(), "listed: {entries:?}");
        assert!(named("inside").is_some(), "listed: {entries:?}");

        let escaping = named("escape").expect("the escaping entry must still be named");
        assert!(
            !escaping.followable(),
            "an entry resolving outside its own directory must not be followable"
        );
        assert!(
            named("alias").expect("an in-tree alias must be listed").followable(),
            "an alias that stays inside the directory is ordinary and stays followable"
        );

        // Containment is where it always was: at the attempt to resolve it.
        let error = io
            .read_dir(&escape)
            .expect_err("resolving through the escaping entry must still be denied");
        assert_eq!(error.code, FlintErrorCode::IoDenied, "{}", error.message);
    }

    /// A link with nothing behind it is unfollowable for a different reason and
    /// gets the same answer: named, not resolved, listing intact. The caller
    /// cannot act on the difference, so it is not asked to.
    #[cfg(any(unix, windows))]
    #[test]
    fn read_dir_marks_a_dangling_entry_and_keeps_the_rest_of_the_listing() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let target = root.join("target");
        fs::create_dir_all(&target).unwrap();
        fs::write(root.join("kept.txt"), b"kept").unwrap();

        let dangling = root.join("dangling");
        if !make_directory_link(&target, &dangling) {
            eprintln!("directory reparse/link creation unavailable; skipping witness");
            return;
        }
        fs::remove_dir(&target).unwrap();

        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_tree(EffectKind::Read, &root);

        let entries = io
            .read_dir(&root)
            .expect("a dangling entry must not fail the whole listing");
        assert!(
            entries
                .iter()
                .any(|entry| entry.file_name() == OsString::from("kept.txt")),
            "listed: {entries:?}"
        );
        let entry = entries
            .iter()
            .find(|entry| entry.file_name() == OsString::from("dangling"))
            .expect("the dangling entry must still be named");
        assert!(!entry.followable(), "there is nothing behind it to follow");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn write_uses_the_bound_target_after_the_original_path_is_swapped() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("target.txt"), b"inside-before").unwrap();
        fs::write(outside.join("target.txt"), b"outside-before").unwrap();
        assert!(make_directory_link(&inside, &link));

        let target = link.join("target.txt");
        let host = SwapAfterIdentityHost {
            inner: StandaloneHost::new(),
            link,
            outside,
            armed: std::sync::atomic::AtomicBool::new(false),
            swapped: std::sync::atomic::AtomicBool::new(false),
            identity_calls: std::sync::atomic::AtomicUsize::new(0),
            swap_on_identity_call: 2,
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Write, &target);
        host.arm();

        io.write(&target, b"inside-after", false).unwrap();
        assert_eq!(fs::read(inside.join("target.txt")).unwrap(), b"inside-after");
        assert_eq!(fs::read(&target).unwrap(), b"outside-before");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn write_uses_the_bound_target_after_final_authorization() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("target.txt"), b"inside-before").unwrap();
        fs::write(outside.join("target.txt"), b"outside-before").unwrap();
        assert!(make_directory_link(&inside, &link));

        let target = link.join("target.txt");
        let host = SwapAfterAuthorizationHost {
            inner: StandaloneHost::new(),
            link,
            outside: outside.clone(),
            authorization_calls: std::sync::atomic::AtomicUsize::new(0),
            swap_on_authorization_call: 1,
            swapped: std::sync::atomic::AtomicBool::new(false),
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Write, &target);

        io.write(&target, b"inside-after", false).unwrap();
        assert!(host.swapped.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(fs::read(inside.join("target.txt")).unwrap(), b"inside-after");
        assert_eq!(fs::read(&target).unwrap(), b"outside-before");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn transaction_preparation_failure_is_typed_other_at_flint_write_boundary() {
        struct FailingTransactionHost {
            inner: StandaloneHost,
            transaction_store: PathBuf,
        }

        impl FlintHost for FailingTransactionHost {
            fn path_identity(&self, path: &Path) -> String {
                self.inner.path_identity(path)
            }

            fn normalize_path(&self, raw: &str) -> String {
                self.inner.normalize_path(raw)
            }

            fn identity_within(&self, target: &str, root: &str) -> bool {
                self.inner.identity_within(target, root)
            }

            fn commit_write_bound(
                &self,
                target: &mut FlintBoundFile,
                bytes: &[u8],
            ) -> std::io::Result<()> {
                crate::tool_loop::commit_bound_file_bytes(
                    &self.transaction_store,
                    target,
                    bytes.to_vec(),
                )
                .map(|_| ())
                .map_err(|error| std::io::Error::other(error.to_string()))
            }

            // Delegating test host: forward the VERIFIED contract so the
            // authorized digest reaches the inner host instead of being dropped.
            fn spawn_program_streaming_verified(
                &self,
                program: std::path::PathBuf,
                expected_sha256: &str,
                args: Vec<String>,
                cwd: std::path::PathBuf,
                envs: Vec<(String, String)>,
                stdin: Box<dyn std::io::Read + Send>,
                timeout: Option<std::time::Duration>,
                sink: Option<std::sync::Arc<dyn crate::flint::host::FlintOutputSink>>,
            ) -> Result<crate::flint::host::HostSpawnOutput, String> {
                self.inner.spawn_program_streaming_verified(
                    program, expected_sha256, args, cwd, envs, stdin, timeout, sink,
                )
            }

            fn authorize_egress(&self, url: &str, host: &str) -> Result<(), String> {
                self.inner.authorize_egress(url, host)
            }

            fn capability_request(&self, request: &crate::flint::host::CapabilityRequest) {
                self.inner.capability_request(request)
            }

            fn disk_space(&self, path: &Path) -> Result<(u64, u64), String> {
                self.inner.disk_space(path)
            }

            fn project_executable(&self, source: &Path, destination: &Path) -> Result<(), String> {
                self.inner.project_executable(source, destination)
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target.txt");
        fs::write(&target, b"original-complete-bytes").unwrap();

        let transaction_store = temp.path().join("transaction-store-blocker");
        fs::write(&transaction_store, b"not a directory").unwrap();

        let host = FailingTransactionHost {
            inner: StandaloneHost::new(),
            transaction_store,
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Write, &target);

        let error = io
            .write(&target, b"replacement-complete-bytes", false)
            .expect_err("transaction preparation failure must reach the public Flint boundary");

        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert_eq!(error.io_failure, Some(IoFailure::Other));
        assert_eq!(fs::read(&target).unwrap(), b"original-complete-bytes");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn bound_transaction_failure_before_promotion_preserves_existing_file() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target.txt");
        let transactions = temp.path().join("transactions");
        fs::write(&target, b"original-complete-bytes").unwrap();

        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Write, &target);
        let mut bound = io.bind_write_file(&target).unwrap();

        let error = crate::tool_loop::commit_bound_file_bytes_fail_before_promotion(
            &transactions,
            &mut bound,
            b"replacement-complete-bytes".to_vec(),
        )
        .expect_err("the injected pre-promotion failure must abort the transaction");

        assert_eq!(error.code, "transaction_prepare_failed");
        assert_eq!(fs::read(&target).unwrap(), b"original-complete-bytes");
        assert!(transactions.is_dir());
        assert_eq!(fs::read_dir(&transactions).unwrap().count(), 0);
        assert_eq!(
            fs::read_dir(temp.path())
                .unwrap()
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().contains(".staged"))
                .count(),
            0,
            "failed preparation must not leak a staged sibling"
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn bound_transaction_failure_before_promotion_does_not_create_new_file() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("new-target.txt");
        let transactions = temp.path().join("transactions");
        assert!(!target.exists());

        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Write, &target);
        let mut bound = io.bind_write_file(&target).unwrap();
        assert!(
            !target.exists(),
            "authorization must not create an empty placeholder for a new file"
        );

        let error = crate::tool_loop::commit_bound_file_bytes_fail_before_promotion(
            &transactions,
            &mut bound,
            b"replacement-complete-bytes".to_vec(),
        )
        .expect_err("the injected pre-promotion failure must abort the transaction");

        assert_eq!(error.code, "transaction_prepare_failed");
        assert!(
            !target.exists(),
            "a failed new-file transaction must leave the target nonexistent"
        );
        assert!(transactions.is_dir());
        assert_eq!(fs::read_dir(&transactions).unwrap().count(), 0);
        assert_eq!(
            fs::read_dir(temp.path())
                .unwrap()
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().contains(".staged"))
                .count(),
            0,
            "failed preparation must discard the staged sibling"
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn bound_transaction_commit_atomically_replaces_instead_of_rewriting_live_handle() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target.txt");
        let transactions = temp.path().join("transactions");
        fs::write(&target, b"original-complete-bytes").unwrap();

        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Write, &target);
        let mut bound = io.bind_write_file(&target).unwrap();
        let mut original_object_witness = bound.file.try_clone().unwrap();

        crate::tool_loop::commit_bound_file_bytes(
            &transactions,
            &mut bound,
            b"replacement-complete-bytes".to_vec(),
        )
        .unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"replacement-complete-bytes");
        original_object_witness.seek(SeekFrom::Start(0)).unwrap();
        let mut original_bytes = Vec::new();
        original_object_witness.read_to_end(&mut original_bytes).unwrap();
        assert_eq!(
            original_bytes,
            b"original-complete-bytes",
            "the authorized live object must never be truncated and streamed into; successful commit is an atomic object replacement"
        );
        assert!(transactions.is_dir());
        assert_eq!(fs::read_dir(&transactions).unwrap().count(), 0);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn read_link_uses_the_bound_parent_after_final_authorization() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(inside.join("inside-destination")).unwrap();
        fs::create_dir_all(outside.join("outside-destination")).unwrap();
        assert!(make_directory_link(&inside, &link));
        assert!(make_directory_link(
            &inside.join("inside-destination"),
            &inside.join("child"),
        ));
        assert!(make_directory_link(
            &outside.join("outside-destination"),
            &outside.join("child"),
        ));

        let target = link.join("child");
        let host = SwapAfterAuthorizationHost {
            inner: StandaloneHost::new(),
            link,
            outside: outside.clone(),
            authorization_calls: std::sync::atomic::AtomicUsize::new(0),
            swap_on_authorization_call: 1,
            swapped: std::sync::atomic::AtomicBool::new(false),
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Read, &target);

        let link_target = io.read_link(&target).unwrap().unwrap();
        assert!(host.swapped.load(std::sync::atomic::Ordering::Acquire));
        assert!(link_target
            .to_string_lossy()
            .contains("inside-destination"));
        assert!(!link_target
            .to_string_lossy()
            .contains("outside-destination"));
        let replaced_target = fs::read_link(&target).unwrap();
        assert!(replaced_target
            .to_string_lossy()
            .contains("outside-destination"));
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn remove_uses_the_bound_target_after_the_original_path_is_swapped() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("target.txt"), b"inside").unwrap();
        fs::write(outside.join("target.txt"), b"outside").unwrap();
        assert!(make_directory_link(&inside, &link));

        let target = link.join("target.txt");
        let host = SwapAfterIdentityHost {
            inner: StandaloneHost::new(),
            link,
            outside,
            armed: std::sync::atomic::AtomicBool::new(false),
            swapped: std::sync::atomic::AtomicBool::new(false),
            identity_calls: std::sync::atomic::AtomicUsize::new(0),
            // Parent binding is the first bound identity; the deletion
            // handle's identity is the final check.
            swap_on_identity_call: 3,
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Delete, &target);
        host.arm();

        io.remove(&target, false).unwrap();
        assert!(!inside.join("target.txt").exists());
        assert_eq!(fs::read(&target).unwrap(), b"outside");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn remove_uses_the_bound_parent_after_final_authorization() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("target.txt"), b"inside").unwrap();
        fs::write(outside.join("target.txt"), b"outside").unwrap();
        assert!(make_directory_link(&inside, &link));

        let target = link.join("target.txt");
        let host = SwapAfterAuthorizationHost {
            inner: StandaloneHost::new(),
            link,
            outside: outside.clone(),
            authorization_calls: std::sync::atomic::AtomicUsize::new(0),
            swap_on_authorization_call: 1,
            swapped: std::sync::atomic::AtomicBool::new(false),
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Delete, &target);

        io.remove(&target, false).unwrap();
        assert!(host.swapped.load(std::sync::atomic::Ordering::Acquire));
        assert!(!inside.join("target.txt").exists());
        assert_eq!(fs::read(&target).unwrap(), b"outside");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn remove_directory_uses_the_bound_handle_after_final_authorization() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(inside.join("empty")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir(outside.join("empty")).unwrap();
        assert!(make_directory_link(&inside, &link));

        let target = link.join("empty");
        let host = SwapAfterAuthorizationHost {
            inner: StandaloneHost::new(),
            link,
            outside: outside.clone(),
            authorization_calls: std::sync::atomic::AtomicUsize::new(0),
            swap_on_authorization_call: 1,
            swapped: std::sync::atomic::AtomicBool::new(false),
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Delete, &target);

        io.remove(&target, false).unwrap();
        assert!(host.swapped.load(std::sync::atomic::Ordering::Acquire));
        assert!(!inside.join("empty").exists());
        assert!(outside.join("empty").exists());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn remove_tree_uses_bound_directory_handles_after_final_authorization() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        let tree = inside.join("tree");
        fs::create_dir_all(&tree).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(tree.join("inside.txt"), b"inside").unwrap();
        fs::write(outside.join("outside.txt"), b"outside").unwrap();
        assert!(make_directory_link(&outside, &tree.join("escape")));
        assert!(make_directory_link(&inside, &link));

        let target = link.join("tree");
        let host = SwapAfterAuthorizationHost {
            inner: StandaloneHost::new(),
            link,
            outside: outside.clone(),
            authorization_calls: std::sync::atomic::AtomicUsize::new(0),
            swap_on_authorization_call: 1,
            swapped: std::sync::atomic::AtomicBool::new(false),
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Delete, &target);

        io.remove(&target, true).unwrap();
        assert!(host.swapped.load(std::sync::atomic::Ordering::Acquire));
        assert!(!tree.exists());
        assert!(outside.join("outside.txt").exists());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn create_directory_uses_the_bound_parent_after_the_original_path_is_swapped() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        assert!(make_directory_link(&inside, &link));

        let target = link.join("created");
        let host = SwapAfterIdentityHost {
            inner: StandaloneHost::new(),
            link,
            outside: outside.clone(),
            armed: std::sync::atomic::AtomicBool::new(false),
            swapped: std::sync::atomic::AtomicBool::new(false),
            identity_calls: std::sync::atomic::AtomicUsize::new(0),
            swap_on_identity_call: 2,
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Write, &target);
        host.arm();

        io.create_dir(&target).unwrap();
        assert!(inside.join("created").is_dir());
        assert!(!outside.join("created").exists());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn create_directory_uses_the_bound_parent_after_final_authorization() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        assert!(make_directory_link(&inside, &link));

        let target = link.join("created");
        let host = SwapAfterAuthorizationHost {
            inner: StandaloneHost::new(),
            link,
            outside: outside.clone(),
            authorization_calls: std::sync::atomic::AtomicUsize::new(0),
            swap_on_authorization_call: 1,
            swapped: std::sync::atomic::AtomicBool::new(false),
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Write, &target);

        io.create_dir(&target).unwrap();
        assert!(host.swapped.load(std::sync::atomic::Ordering::Acquire));
        assert!(inside.join("created").is_dir());
        assert!(!outside.join("created").exists());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn create_directory_all_uses_bound_parents_after_final_authorization() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        assert!(make_directory_link(&inside, &link));

        let target = link.join("created").join("nested");
        let host = SwapAfterAuthorizationHost {
            inner: StandaloneHost::new(),
            link,
            outside: outside.clone(),
            authorization_calls: std::sync::atomic::AtomicUsize::new(0),
            swap_on_authorization_call: 1,
            swapped: std::sync::atomic::AtomicBool::new(false),
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Write, &target);

        io.create_dir_all(&target).unwrap();
        assert!(host.swapped.load(std::sync::atomic::Ordering::Acquire));
        assert!(inside.join("created").join("nested").is_dir());
        assert!(!outside.join("created").exists());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn copy_uses_the_bound_destination_after_the_original_path_is_swapped() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("source.txt"), b"source").unwrap();
        fs::write(inside.join("target.txt"), b"inside-before").unwrap();
        fs::write(outside.join("target.txt"), b"outside-before").unwrap();
        assert!(make_directory_link(&inside, &link));

        let source = inside.join("source.txt");
        let target = link.join("target.txt");
        let host = SwapAfterIdentityHost {
            inner: StandaloneHost::new(),
            link,
            outside,
            armed: std::sync::atomic::AtomicBool::new(false),
            swapped: std::sync::atomic::AtomicBool::new(false),
            identity_calls: std::sync::atomic::AtomicUsize::new(0),
            // source check + source handle identity, then destination check +
            // destination handle identity.
            swap_on_identity_call: 4,
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Read, &source);
        io.authorize_path(EffectKind::Write, &target);
        host.arm();

        io.copy(&source, &target).unwrap();
        assert_eq!(fs::read(inside.join("target.txt")).unwrap(), b"source");
        assert_eq!(fs::read(&target).unwrap(), b"outside-before");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn copy_uses_bound_handles_after_final_authorization() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("source.txt"), b"source").unwrap();
        fs::write(inside.join("target.txt"), b"inside-before").unwrap();
        fs::write(outside.join("target.txt"), b"outside-before").unwrap();
        assert!(make_directory_link(&inside, &link));

        let source = inside.join("source.txt");
        let target = link.join("target.txt");
        let host = SwapAfterAuthorizationHost {
            inner: StandaloneHost::new(),
            link,
            outside,
            authorization_calls: std::sync::atomic::AtomicUsize::new(0),
            // One authorization completes the source binding; the second is
            // the destination's final check and precedes the copy operation.
            swap_on_authorization_call: 2,
            swapped: std::sync::atomic::AtomicBool::new(false),
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Read, &source);
        io.authorize_path(EffectKind::Write, &target);

        io.copy(&source, &target).unwrap();
        assert!(host.swapped.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(fs::read(inside.join("target.txt")).unwrap(), b"source");
        assert_eq!(fs::read(&target).unwrap(), b"outside-before");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn rename_uses_bound_parent_handles_after_the_destination_path_is_swapped() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("source.txt"), b"source").unwrap();
        assert!(make_directory_link(&inside, &link));

        let source = inside.join("source.txt");
        let target = link.join("renamed.txt");
        let host = SwapAfterIdentityHost {
            inner: StandaloneHost::new(),
            link,
            outside: outside.clone(),
            armed: std::sync::atomic::AtomicBool::new(false),
            swapped: std::sync::atomic::AtomicBool::new(false),
            identity_calls: std::sync::atomic::AtomicUsize::new(0),
            // source parent binding, then destination parent binding; the
            // latter is the final pathname identity before renameat/handle
            // rename executes.
            swap_on_identity_call: 4,
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Delete, &source);
        io.authorize_path(EffectKind::Write, &target);
        host.arm();

        io.rename(&source, &target).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(inside.join("renamed.txt")).unwrap(), b"source");
        assert!(!outside.join("renamed.txt").exists());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn rename_uses_bound_handles_after_final_authorization() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        let link = root.join("link");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("source.txt"), b"source").unwrap();
        assert!(make_directory_link(&inside, &link));

        let source = inside.join("source.txt");
        let target = link.join("renamed.txt");
        let host = SwapAfterAuthorizationHost {
            inner: StandaloneHost::new(),
            link,
            outside: outside.clone(),
            authorization_calls: std::sync::atomic::AtomicUsize::new(0),
            // This hook runs after both parent/target checks and immediately
            // before the handle-bound rename.
            swap_on_authorization_call: 1,
            swapped: std::sync::atomic::AtomicBool::new(false),
        };
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Delete, &source);
        io.authorize_path(EffectKind::Write, &target);

        io.rename(&source, &target).unwrap();
        assert!(host.swapped.load(std::sync::atomic::Ordering::Acquire));
        assert!(!source.exists());
        assert_eq!(fs::read(inside.join("renamed.txt")).unwrap(), b"source");
        assert!(!outside.join("renamed.txt").exists());
    }

    #[test]
    fn path_normalization_cannot_escape_a_recursive_read_grant() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let inside = root.join("inside");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("ok.txt"), b"inside").unwrap();
        fs::write(outside.join("secret.txt"), b"outside").unwrap();

        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_tree(EffectKind::Read, &root);

        let traversal = root
            .join("inside")
            .join("..")
            .join("..")
            .join("outside")
            .join("secret.txt");
        let error = io
            .read(&traversal)
            .expect_err("lexical parent traversal must not escape the read grant");
        assert_eq!(error.code, FlintErrorCode::IoDenied, "{}", error.message);
    }

    #[cfg(windows)]
    #[test]
    fn windows_device_namespaces_are_denied_before_os_access() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        for raw in [r"\\.\NUL", r"\\.\PIPE\flint", r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy1"] {
            let path = Path::new(raw);
            io.authorize_path(EffectKind::Read, path);
            let error = io
                .read(path)
                .expect_err("device namespace must never be treated as an ordinary file");
            assert_eq!(error.code, FlintErrorCode::IoDenied, "{raw}: {}", error.message);
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_swap_after_authorization_is_rejected_at_operation_time() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let inside = temp.path().join("inside");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret"), b"secret").unwrap();
        let target = inside.join("link").join("secret");
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Read, &target);
        symlink(&outside, inside.join("link")).unwrap();
        assert!(io.read(&target).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn junction_swap_after_authorization_is_rejected_at_operation_time() {
        let temp = tempfile::tempdir().unwrap();
        let inside = temp.path().join("inside");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret"), b"secret").unwrap();
        let target = inside.join("link").join("secret");
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Read, &target);
        let mut command = std::process::Command::new("cmd");
        crate::windows_spawn::mark_no_window(&mut command);
        let status = command
            .args(["/c", "mklink", "/J", &inside.join("link").to_string_lossy(), &outside.to_string_lossy()])
            .status();
        if status.is_ok_and(|status| status.success()) {
            assert!(io.read(&target).is_err());
        }
    }
}
