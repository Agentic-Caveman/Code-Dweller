//! Per-project, per-language LSP session lifecycle coordination.
//!
//! This module owns *state only*. It never spawns, signals, or authorizes a
//! language server, and it never touches the filesystem, the network, or the
//! operator preference store. Every transition that needs the supervisor to act
//! returns a [`SessionToken`] naming the exact session generation the action
//! belongs to; the supervisor performs the wake or shutdown and reports back
//! through [`ProjectLspLifecycle::session_ready`] and
//! [`ProjectLspLifecycle::session_stopped`].
//!
//! Contract with the caller:
//! * `project` is the canonical, platform-normalized project identity already
//!   produced by `project_lsp::preference` (see `project_lsp::root_identity`).
//!   This module does no path handling, so equivalent spellings must be
//!   normalized before they reach it.
//! * `idle_minutes` is the stored operator preference; `project_lsp` already
//!   defaults it to [`DEFAULT_IDLE_MINUTES`] and validates 1-120.
//! * [`ProjectLspLifecycle::tick`] must be called periodically and after
//!   operations complete. It is the only place that reports idle expiry and
//!   deferred shutdowns.
//!
//! Invariants:
//! * A project is usable only while its operator policy is enabled. Disabling
//!   or closing a project retires every language session and refuses new
//!   operations.
//! * Sessions are per language, so one language's operation never keeps another
//!   language's server awake, and vice versa.
//! * Idle expiry fires only for a session with no in-flight operation.
//! * Retirement never interrupts an in-flight operation: the shutdown token is
//!   deferred until the last lease is dropped.
//! * Every wake allocates a fresh, globally unique generation. Tokens from an
//!   older generation are rejected, so a late wake or stop report cannot
//!   disturb the replacement session, including after a failed startup.
//! * A poisoned state mutex fails closed: every mutating call returns
//!   [`LifecycleError::StatePoisoned`] instead of resuming on possibly
//!   inconsistent policy or counters. The caller must rebuild the coordinator.
//! * Tracked projects are capped at [`MAX_TRACKED_PROJECTS`]. A disabled or
//!   closed, fully dormant project is evicted to make room; a new project is
//!   refused rather than growing the map without bound.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Mirrors `project_lsp::DEFAULT_IDLE_MINUTES`. Callers pass the stored
/// preference; this constant is the fallback for a project with no entry yet.
pub const DEFAULT_IDLE_MINUTES: u32 = 10;
/// Lower bound accepted by `project_lsp::set_preference`.
pub const MIN_IDLE_MINUTES: u32 = 1;
/// Upper bound accepted by `project_lsp::set_preference`.
pub const MAX_IDLE_MINUTES: u32 = 120;
/// Upper bound on tracked projects. Each project holds at most one session per
/// [`Language`], so this also bounds sessions and pending shutdowns.
pub const MAX_TRACKED_PROJECTS: usize = 256;

/// A language server family. Each language has its own independent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Language {
    Rust,
    TypeScript,
    Python,
    Go,
}

impl Language {
    #[cfg(test)]
    pub fn as_str(self) -> &'static str {
        match self {
            Language::Rust => "rust",
            Language::TypeScript => "typescript",
            Language::Python => "python",
            Language::Go => "go",
        }
    }
}

/// Time source. Injected so lifecycle tests are deterministic and never sleep.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

/// Wall-clock source used in production.
#[derive(Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Identity of one concrete language-server session.
///
/// Generations come from a single coordinator-wide counter, so a token is never
/// reused even across project close and re-open. The supervisor must echo the
/// token back when it reports a wake or a stop; a token whose generation no
/// longer matches the live session is rejected.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionToken {
    project: String,
    language: Language,
    generation: u64,
}

impl SessionToken {
    pub fn project(&self) -> &str {
        &self.project
    }

    pub fn language(&self) -> Language {
        self.language
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }
}

/// Lifecycle state of one (project, language) session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// No server. The next operation must wake one.
    Dormant,
    /// Wake requested; the supervisor has not reported ready yet.
    Starting,
    /// Server ready and serving.
    Running,
    /// Retirement requested while an operation was in flight. The shutdown
    /// token is deferred until the last lease is dropped.
    Retiring,
    /// Shutdown token issued; waiting for the supervisor to confirm.
    Stopping,
}

/// Why a lifecycle request was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleError {
    /// The project has no enabled operator policy (never enabled, disabled, or
    /// closed). No session may be woken.
    NotEnabled,
    /// The session is being retired. The caller must wait for the supervisor to
    /// confirm the stop and retry.
    SessionRetiring,
    /// The token does not identify the current live session for that
    /// (project, language). The report is stale and was ignored.
    StaleSession,
    /// The idle preference is outside 1-120 minutes.
    InvalidIdleMinutes(u32),
    /// A panic poisoned the lifecycle state. The state is not trusted; rebuild
    /// the coordinator instead of continuing.
    StatePoisoned,
    /// [`MAX_TRACKED_PROJECTS`] is reached and no dormant project can be
    /// evicted.
    TooManyProjects,
}

impl fmt::Display for LifecycleError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LifecycleError::NotEnabled => write!(formatter, "project LSP policy is not enabled"),
            LifecycleError::SessionRetiring => write!(formatter, "language session is retiring"),
            LifecycleError::StaleSession => write!(formatter, "session token is stale"),
            LifecycleError::InvalidIdleMinutes(minutes) => {
                write!(formatter, "LSP idle minutes must be between 1 and 120, got {minutes}")
            }
            LifecycleError::StatePoisoned => {
                write!(formatter, "project LSP lifecycle state is poisoned")
            }
            LifecycleError::TooManyProjects => write!(
                formatter,
                "project LSP lifecycle tracks at most {MAX_TRACKED_PROJECTS} projects"
            ),
        }
    }
}

impl std::error::Error for LifecycleError {}

/// Result of starting an operation.
#[derive(Debug)]
pub struct OperationStart {
    /// Keeps the session non-idle and non-retirable until dropped.
    pub lease: OperationLease,
    /// Present when the caller must wake a server for this token before the
    /// operation can be served. Absent when a session already exists.
    pub wake: Option<SessionToken>,
}

/// RAII lease for one in-flight operation.
///
/// Dropping it decrements the language's active-operation count, restarts that
/// session's idle timer, and completes a deferred retirement. A lease whose
/// session has been replaced is fenced: it cannot decrement or retire the
/// replacement session.
pub struct OperationLease {
    state: Arc<Mutex<Inner>>,
    clock: Arc<dyn Clock>,
    token: SessionToken,
}

impl OperationLease {
    #[cfg(test)]
    pub fn token(&self) -> &SessionToken {
        &self.token
    }
}

impl fmt::Debug for OperationLease {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OperationLease")
            .field("token", &self.token)
            .finish()
    }
}

impl Drop for OperationLease {
    fn drop(&mut self) {
        let now = self.clock.now();
        // `Drop` cannot report an error and must never panic. A poisoned state
        // is left untouched because it cannot be trusted; the caller has
        // already been told to rebuild the coordinator.
        let Ok(mut inner) = lock(&self.state) else {
            return;
        };
        let Some(project) = inner.projects.get_mut(&self.token.project) else {
            return;
        };
        let Some(session) = project.sessions.get_mut(&self.token.language) else {
            return;
        };
        if session.generation != self.token.generation {
            // The session this lease belonged to is gone; never touch its
            // replacement.
            return;
        }
        session.inflight = session.inflight.saturating_sub(1);
        session.last_activity = now;
        if session.inflight == 0 && session.state == SessionState::Retiring {
            session.state = SessionState::Stopping;
            inner.pending_shutdowns.push(self.token.clone());
        }
    }
}

/// Read-only view of one session, for diagnostics and tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub generation: u64,
    pub state: SessionState,
    pub inflight: usize,
    pub idle_for: Duration,
}

struct Session {
    generation: u64,
    state: SessionState,
    inflight: usize,
    last_activity: Instant,
}

struct ProjectState {
    enabled: bool,
    /// The operator closed the project. A closed project is reclaimed once its
    /// last session is dormant; a merely disabled project keeps its entry so
    /// the stored policy can be re-applied.
    closed: bool,
    idle_timeout: Duration,
    last_touched: Instant,
    sessions: BTreeMap<Language, Session>,
}

impl ProjectState {
    fn fully_dormant(&self) -> bool {
        self.sessions
            .values()
            .all(|session| session.state == SessionState::Dormant)
    }
}

struct Inner {
    projects: BTreeMap<String, ProjectState>,
    /// Shutdowns that became due outside a coordinator call (a deferred
    /// retirement completed when its last lease dropped). Drained by `tick`.
    /// Bounded by `MAX_TRACKED_PROJECTS * 2`: a session contributes at most one
    /// pending token before it leaves `Stopping`.
    pending_shutdowns: Vec<SessionToken>,
}

/// Per-project, per-language lifecycle coordinator. Cheap to clone; clones
/// share one state.
#[derive(Clone)]
pub struct ProjectLspLifecycle {
    inner: Arc<Mutex<Inner>>,
    clock: Arc<dyn Clock>,
    next_generation: Arc<AtomicU64>,
}

impl ProjectLspLifecycle {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                projects: BTreeMap::new(),
                pending_shutdowns: Vec::new(),
            })),
            clock,
            next_generation: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Production constructor.
    pub fn with_system_clock() -> Self {
        Self::new(Arc::new(SystemClock))
    }

    fn lock(&self) -> Result<MutexGuard<'_, Inner>, LifecycleError> {
        lock(&self.inner)
    }

    fn allocate_generation(&self) -> u64 {
        self.next_generation.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Apply the operator policy for a project.
    ///
    /// Enabling only arms the project: nothing is started until an operation
    /// asks for a wake. Disabling retires every language session and returns
    /// the shutdown tokens that are due immediately; sessions with an in-flight
    /// operation are retired by `tick` once their last lease drops.
    pub fn set_project_policy(
        &self,
        project: &str,
        enabled: bool,
        idle_minutes: u32,
    ) -> Result<Vec<SessionToken>, LifecycleError> {
        let idle_timeout = idle_timeout_from_minutes(idle_minutes)?;
        let now = self.clock.now();
        let mut inner = self.lock()?;
        if !inner.projects.contains_key(project) {
            make_room(&mut inner)?;
        }
        let state = inner
            .projects
            .entry(project.to_owned())
            .or_insert_with(|| ProjectState {
                enabled,
                closed: false,
                idle_timeout,
                last_touched: now,
                sessions: BTreeMap::new(),
            });
        state.enabled = enabled;
        // An explicit policy replaces a previous close.
        state.closed = false;
        state.idle_timeout = idle_timeout;
        state.last_touched = now;
        if enabled {
            return Ok(Vec::new());
        }
        Ok(retire_sessions(state, project))
    }

    /// Close a project: retire every session and forget the runtime policy.
    ///
    /// The caller must re-enable the project before any new operation. Returns
    /// the shutdown tokens that are due immediately; deferred ones arrive from
    /// `tick`. The entry is reclaimed once the last session is dormant.
    pub fn close_project(&self, project: &str) -> Result<Vec<SessionToken>, LifecycleError> {
        let mut inner = self.lock()?;
        let Some(state) = inner.projects.get_mut(project) else {
            return Ok(Vec::new());
        };
        state.enabled = false;
        state.closed = true;
        let tokens = retire_sessions(state, project);
        reclaim_closed(&mut inner, project);
        Ok(tokens)
    }

    /// Begin one operation against a language.
    ///
    /// The returned lease must be held for the whole operation. When `wake` is
    /// present the caller must start a server for that token; the operation may
    /// proceed while the session is still `Starting` because the lease keeps it
    /// alive and non-retirable.
    pub fn begin_operation(
        &self,
        project: &str,
        language: Language,
    ) -> Result<OperationStart, LifecycleError> {
        let now = self.clock.now();
        let mut inner = self.lock()?;
        let state = inner
            .projects
            .get_mut(project)
            .ok_or(LifecycleError::NotEnabled)?;
        if !state.enabled {
            return Err(LifecycleError::NotEnabled);
        }
        state.last_touched = now;
        let session = state
            .sessions
            .entry(language)
            .or_insert_with(|| Session {
                generation: 0,
                state: SessionState::Dormant,
                inflight: 0,
                last_activity: now,
            });
        let wake = match session.state {
            SessionState::Dormant => {
                // A fresh generation on every wake is what fences leases and
                // reports from a session that failed to start or was retired.
                session.generation = self.allocate_generation();
                session.state = SessionState::Starting;
                Some(SessionToken {
                    project: project.to_owned(),
                    language,
                    generation: session.generation,
                })
            }
            SessionState::Starting | SessionState::Running => None,
            SessionState::Retiring | SessionState::Stopping => {
                return Err(LifecycleError::SessionRetiring)
            }
        };
        session.inflight += 1;
        session.last_activity = now;
        let token = SessionToken {
            project: project.to_owned(),
            language,
            generation: session.generation,
        };
        Ok(OperationStart {
            lease: OperationLease {
                state: Arc::clone(&self.inner),
                clock: Arc::clone(&self.clock),
                token,
            },
            wake,
        })
    }

    /// Supervisor reports that the server for `token` is ready.
    ///
    /// A token from a retired generation is rejected and changes nothing.
    pub fn session_ready(&self, token: &SessionToken) -> Result<(), LifecycleError> {
        let now = self.clock.now();
        let mut inner = self.lock()?;
        let session = inner
            .projects
            .get_mut(&token.project)
            .and_then(|state| state.sessions.get_mut(&token.language))
            .ok_or(LifecycleError::StaleSession)?;
        if session.generation != token.generation {
            return Err(LifecycleError::StaleSession);
        }
        match session.state {
            SessionState::Starting => {
                session.state = SessionState::Running;
                session.last_activity = now;
                Ok(())
            }
            // Repeated ready reports for the live session are harmless.
            SessionState::Running => Ok(()),
            // The session was retired before it ever became ready.
            _ => Err(LifecycleError::StaleSession),
        }
    }

    /// Supervisor reports that the server for `token` is gone, either because a
    /// requested shutdown completed, because it exited on its own, or because
    /// it failed to start.
    ///
    /// A token from a retired generation is rejected and changes nothing.
    pub fn session_stopped(&self, token: &SessionToken) -> Result<(), LifecycleError> {
        let now = self.clock.now();
        let mut inner = self.lock()?;
        {
            let state = inner
                .projects
                .get_mut(&token.project)
                .ok_or(LifecycleError::StaleSession)?;
            let session = state
                .sessions
                .get_mut(&token.language)
                .ok_or(LifecycleError::StaleSession)?;
            if session.generation != token.generation {
                return Err(LifecycleError::StaleSession);
            }
            session.state = SessionState::Dormant;
            // The server is gone, so no lease can still be serving this
            // session. Outstanding leases stay fenced by generation, so they
            // cannot touch the next wake.
            session.inflight = 0;
            session.last_activity = now;
        }
        reclaim_closed(&mut inner, &token.project);
        Ok(())
    }

    /// Advance time-based state and report every shutdown the supervisor must
    /// perform now: idle-expired sessions plus deferred retirements whose last
    /// lease has dropped.
    pub fn tick(&self) -> Result<Vec<SessionToken>, LifecycleError> {
        let now = self.clock.now();
        let mut inner = self.lock()?;
        let mut actions = std::mem::take(&mut inner.pending_shutdowns);
        for (project, state) in inner.projects.iter_mut() {
            if !state.enabled {
                continue;
            }
            let idle_timeout = state.idle_timeout;
            for (language, session) in state.sessions.iter_mut() {
                if session.inflight > 0 {
                    // An in-flight operation always wins over idle expiry.
                    continue;
                }
                if !matches!(
                    session.state,
                    SessionState::Starting | SessionState::Running
                ) {
                    continue;
                }
                if now.saturating_duration_since(session.last_activity) < idle_timeout {
                    continue;
                }
                session.state = SessionState::Stopping;
                actions.push(SessionToken {
                    project: project.clone(),
                    language: *language,
                    generation: session.generation,
                });
            }
        }
        // Reclaim closed projects whose last session is dormant. A disabled
        // project keeps its entry so the stored policy can be re-applied.
        // Generations are coordinator-wide, so dropping an entry cannot
        // un-fence a token.
        inner.projects.retain(|_, state| {
            state.enabled || !state.closed || !state.fully_dormant()
        });
        Ok(actions)
    }

    /// `false` when the project is unknown, disabled, closed, or the state is
    /// poisoned.
    #[cfg(test)]
    pub fn is_enabled(&self, project: &str) -> bool {
        self.lock()
            .map(|inner| {
                inner
                    .projects
                    .get(project)
                    .is_some_and(|state| state.enabled)
            })
            .unwrap_or(false)
    }

    /// Current session view, or `None` when the project has no session entry or
    /// the state is poisoned.
    pub fn session(&self, project: &str, language: Language) -> Option<SessionSnapshot> {
        let now = self.clock.now();
        let inner = self.lock().ok()?;
        let session = inner.projects.get(project)?.sessions.get(&language)?;
        Some(SessionSnapshot {
            generation: session.generation,
            state: session.state,
            inflight: session.inflight,
            idle_for: now.saturating_duration_since(session.last_activity),
        })
    }
}

fn lock(inner: &Arc<Mutex<Inner>>) -> Result<MutexGuard<'_, Inner>, LifecycleError> {
    // Fail closed. A panic during a lifecycle mutation may have left policy or
    // counters inconsistent, so never resume on a poisoned guard.
    inner.lock().map_err(|_| LifecycleError::StatePoisoned)
}

fn idle_timeout_from_minutes(minutes: u32) -> Result<Duration, LifecycleError> {
    if !(MIN_IDLE_MINUTES..=MAX_IDLE_MINUTES).contains(&minutes) {
        return Err(LifecycleError::InvalidIdleMinutes(minutes));
    }
    Ok(Duration::from_secs(u64::from(minutes) * 60))
}

/// Drop a closed project once every session is dormant.
fn reclaim_closed(inner: &mut Inner, project: &str) {
    let finished = inner
        .projects
        .get(project)
        .is_some_and(|state| state.closed && !state.enabled && state.fully_dormant());
    if finished {
        inner.projects.remove(project);
    }
}

/// Keep the project map bounded.
///
/// Evicts the least recently touched project that is not enabled and has no
/// live session. A project with an enabled policy or a live session is never
/// evicted; when none can be evicted the new project is refused.
fn make_room(inner: &mut Inner) -> Result<(), LifecycleError> {
    if inner.projects.len() < MAX_TRACKED_PROJECTS {
        return Ok(());
    }
    let victim = inner
        .projects
        .iter()
        .filter(|(_, state)| !state.enabled && state.fully_dormant())
        .min_by_key(|(_, state)| state.last_touched)
        .map(|(project, _)| project.clone());
    match victim {
        Some(project) => {
            inner.projects.remove(&project);
            Ok(())
        }
        None => Err(LifecycleError::TooManyProjects),
    }
}

/// Retire every live session of one project.
///
/// A session with no in-flight operation is stopped immediately and its token
/// is returned. A session with an in-flight operation is marked `Retiring`; its
/// shutdown token is produced by `tick` after the last lease drops.
fn retire_sessions(state: &mut ProjectState, project: &str) -> Vec<SessionToken> {
    let mut tokens = Vec::new();
    for (language, session) in state.sessions.iter_mut() {
        match session.state {
            SessionState::Dormant | SessionState::Retiring | SessionState::Stopping => {}
            SessionState::Starting | SessionState::Running => {
                if session.inflight == 0 {
                    session.state = SessionState::Stopping;
                    tokens.push(SessionToken {
                        project: project.to_owned(),
                        language: *language,
                        generation: session.generation,
                    });
                } else {
                    session.state = SessionState::Retiring;
                }
            }
        }
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = "c:/work/project";
    const OTHER_PROJECT: &str = "c:/work/other";

    /// Deterministic clock: time only moves when a test advances it.
    struct ManualClock {
        now: Mutex<Instant>,
    }

    impl ManualClock {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                now: Mutex::new(Instant::now()),
            })
        }

        fn advance(&self, duration: Duration) {
            let mut now = self.now.lock().unwrap();
            *now += duration;
        }
    }

    impl Clock for ManualClock {
        fn now(&self) -> Instant {
            *self.now.lock().unwrap()
        }
    }

    fn coordinator() -> (ProjectLspLifecycle, Arc<ManualClock>) {
        let clock = ManualClock::new();
        (ProjectLspLifecycle::new(clock.clone()), clock)
    }

    /// Enable the project and return a lease on a session the supervisor has
    /// already reported ready.
    fn running(coordinator: &ProjectLspLifecycle, language: Language) -> OperationLease {
        let start = coordinator.begin_operation(PROJECT, language).unwrap();
        let token = start.wake.clone().expect("first operation must wake");
        coordinator.session_ready(&token).unwrap();
        start.lease
    }

    #[test]
    fn rust_and_typescript_activity_are_independent() {
        let (coordinator, clock) = coordinator();
        coordinator.set_project_policy(PROJECT, true, 10).unwrap();
        let rust = running(&coordinator, Language::Rust);
        let typescript = running(&coordinator, Language::TypeScript);
        assert_ne!(
            rust.token().generation(),
            typescript.token().generation(),
            "each language owns its own session"
        );

        drop(rust);
        clock.advance(Duration::from_secs(600));
        let actions = coordinator.tick().unwrap();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].language(), Language::Rust);
        assert_eq!(
            coordinator.session(PROJECT, Language::TypeScript).unwrap().state,
            SessionState::Running,
            "an in-flight TypeScript operation keeps its server alive"
        );

        drop(typescript);
        clock.advance(Duration::from_secs(600));
        let actions = coordinator.tick().unwrap();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].language(), Language::TypeScript);
    }

    #[test]
    fn python_and_go_idle_independently() {
        assert_eq!(Language::Rust.as_str(), "rust");
        assert_eq!(Language::TypeScript.as_str(), "typescript");
        assert_eq!(Language::Python.as_str(), "python");
        assert_eq!(Language::Go.as_str(), "go");

        let (coordinator, clock) = coordinator();
        coordinator.set_project_policy(PROJECT, true, 10).unwrap();
        let python = running(&coordinator, Language::Python);
        let go = running(&coordinator, Language::Go);
        assert_ne!(
            python.token().generation(),
            go.token().generation(),
            "each language owns its own session"
        );

        drop(python);
        clock.advance(Duration::from_secs(600));
        let actions = coordinator.tick().unwrap();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].language(), Language::Python);
        assert_eq!(
            coordinator.session(PROJECT, Language::Go).unwrap().state,
            SessionState::Running,
            "an in-flight Go operation keeps its server alive"
        );

        drop(go);
        clock.advance(Duration::from_secs(600));
        let actions = coordinator.tick().unwrap();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].language(), Language::Go);
    }

    #[test]
    fn inflight_operation_blocks_idle_expiration() {
        let (coordinator, clock) = coordinator();
        coordinator.set_project_policy(PROJECT, true, 10).unwrap();
        let lease = running(&coordinator, Language::Rust);

        clock.advance(Duration::from_secs(3600));
        assert!(coordinator.tick().unwrap().is_empty());
        assert_eq!(
            coordinator.session(PROJECT, Language::Rust).unwrap().state,
            SessionState::Running
        );

        drop(lease);
        clock.advance(Duration::from_secs(599));
        assert!(
            coordinator.tick().unwrap().is_empty(),
            "idle timer restarts on completion"
        );
        clock.advance(Duration::from_secs(1));
        assert_eq!(coordinator.tick().unwrap().len(), 1);
    }

    #[test]
    fn concurrent_operations_share_one_session() {
        let (coordinator, _clock) = coordinator();
        coordinator.set_project_policy(PROJECT, true, 10).unwrap();
        let first = coordinator.begin_operation(PROJECT, Language::Rust).unwrap();
        assert!(first.wake.is_some());
        let second = coordinator.begin_operation(PROJECT, Language::Rust).unwrap();
        assert!(second.wake.is_none(), "a live session is reused");
        assert_eq!(coordinator.session(PROJECT, Language::Rust).unwrap().inflight, 2);

        drop(first);
        assert_eq!(coordinator.session(PROJECT, Language::Rust).unwrap().inflight, 1);
        drop(second);
        assert_eq!(coordinator.session(PROJECT, Language::Rust).unwrap().inflight, 0);
    }

    #[test]
    fn disable_retires_sessions_and_refuses_new_operations() {
        let (coordinator, _clock) = coordinator();
        coordinator.set_project_policy(PROJECT, true, 10).unwrap();
        drop(running(&coordinator, Language::Rust));

        let tokens = coordinator.set_project_policy(PROJECT, false, 10).unwrap();
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].language(), Language::Rust);
        assert_eq!(
            coordinator.begin_operation(PROJECT, Language::Rust).unwrap_err(),
            LifecycleError::NotEnabled
        );
        assert_eq!(
            coordinator.begin_operation(PROJECT, Language::TypeScript).unwrap_err(),
            LifecycleError::NotEnabled
        );
        assert!(!coordinator.is_enabled(PROJECT));

        coordinator.session_stopped(&tokens[0]).unwrap();
        assert_eq!(
            coordinator.session(PROJECT, Language::Rust).unwrap().state,
            SessionState::Dormant
        );
    }

    #[test]
    fn disable_defers_shutdown_until_inflight_operation_finishes() {
        let (coordinator, _clock) = coordinator();
        coordinator.set_project_policy(PROJECT, true, 10).unwrap();
        let lease = running(&coordinator, Language::Rust);

        assert!(coordinator.set_project_policy(PROJECT, false, 10).unwrap().is_empty());
        assert_eq!(
            coordinator.session(PROJECT, Language::Rust).unwrap().state,
            SessionState::Retiring
        );
        assert_eq!(
            coordinator.begin_operation(PROJECT, Language::Rust).unwrap_err(),
            LifecycleError::NotEnabled
        );
        assert!(
            coordinator.tick().unwrap().is_empty(),
            "no shutdown while an operation runs"
        );

        drop(lease);
        let actions = coordinator.tick().unwrap();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].language(), Language::Rust);
        assert_eq!(
            coordinator.session(PROJECT, Language::Rust).unwrap().state,
            SessionState::Stopping
        );
    }

    #[test]
    fn closed_project_is_reclaimed_after_final_stop() {
        let (coordinator, _clock) = coordinator();
        coordinator.set_project_policy(PROJECT, true, 10).unwrap();
        let lease = running(&coordinator, Language::Rust);

        // Closing with an operation in flight defers the shutdown.
        assert!(coordinator.close_project(PROJECT).unwrap().is_empty());
        assert_eq!(
            coordinator.session(PROJECT, Language::Rust).unwrap().state,
            SessionState::Retiring
        );
        assert_eq!(
            coordinator.begin_operation(PROJECT, Language::Rust).unwrap_err(),
            LifecycleError::NotEnabled
        );

        drop(lease);
        let tokens = coordinator.tick().unwrap();
        assert_eq!(tokens.len(), 1);
        assert!(
            coordinator.session(PROJECT, Language::Rust).is_some(),
            "the entry survives until the stop is confirmed"
        );

        coordinator.session_stopped(&tokens[0]).unwrap();
        assert!(
            coordinator.session(PROJECT, Language::Rust).is_none(),
            "a closed project is reclaimed after its final stop"
        );
        assert!(!coordinator.is_enabled(PROJECT));

        // A disabled project is not closed: it keeps its entry.
        coordinator.set_project_policy(OTHER_PROJECT, true, 10).unwrap();
        let start = coordinator.begin_operation(OTHER_PROJECT, Language::Rust).unwrap();
        let token = start.wake.clone().unwrap();
        coordinator.session_ready(&token).unwrap();
        drop(start.lease);
        let retired = coordinator.set_project_policy(OTHER_PROJECT, false, 10).unwrap();
        coordinator.session_stopped(&retired[0]).unwrap();
        assert!(coordinator.tick().unwrap().is_empty());
        assert!(
            coordinator.session(OTHER_PROJECT, Language::Rust).is_some(),
            "a disabled project keeps its policy entry"
        );
        assert!(!coordinator.is_enabled(OTHER_PROJECT));
    }

    #[test]
    fn stale_generation_cannot_disturb_replacement_session() {
        let (coordinator, _clock) = coordinator();
        coordinator.set_project_policy(PROJECT, true, 10).unwrap();
        let first = coordinator.begin_operation(PROJECT, Language::Rust).unwrap();
        let first_token = first.wake.clone().unwrap();
        coordinator.session_ready(&first_token).unwrap();
        drop(first.lease);

        let retired = coordinator.set_project_policy(PROJECT, false, 10).unwrap();
        assert_eq!(retired[0].generation(), first_token.generation());
        coordinator.session_stopped(&retired[0]).unwrap();

        coordinator.set_project_policy(PROJECT, true, 10).unwrap();
        let second = coordinator.begin_operation(PROJECT, Language::Rust).unwrap();
        let second_token = second.wake.clone().unwrap();
        assert!(second_token.generation() > first_token.generation());

        // Late reports from the retired generation are fenced.
        assert_eq!(
            coordinator.session_ready(&first_token).unwrap_err(),
            LifecycleError::StaleSession
        );
        assert_eq!(
            coordinator.session_stopped(&first_token).unwrap_err(),
            LifecycleError::StaleSession
        );
        let snapshot = coordinator.session(PROJECT, Language::Rust).unwrap();
        assert_eq!(snapshot.generation, second_token.generation());
        assert_eq!(snapshot.state, SessionState::Starting);
        assert_eq!(snapshot.inflight, 1);

        coordinator.session_ready(&second_token).unwrap();
        assert_eq!(
            coordinator.session(PROJECT, Language::Rust).unwrap().state,
            SessionState::Running
        );
        drop(second.lease);
    }

    #[test]
    fn startup_failure_keeps_outstanding_leases_fenced() {
        let (coordinator, _clock) = coordinator();
        coordinator.set_project_policy(PROJECT, true, 10).unwrap();
        let first = coordinator.begin_operation(PROJECT, Language::Rust).unwrap();
        let first_token = first.wake.clone().unwrap();
        assert_eq!(
            coordinator.session(PROJECT, Language::Rust).unwrap().state,
            SessionState::Starting
        );

        // The server failed to start while the first operation still holds a
        // lease on that generation.
        coordinator.session_stopped(&first_token).unwrap();
        let second = coordinator.begin_operation(PROJECT, Language::Rust).unwrap();
        let second_token = second.wake.clone().unwrap();
        assert!(second_token.generation() > first_token.generation());

        drop(first.lease);
        assert_eq!(
            coordinator.session(PROJECT, Language::Rust).unwrap().inflight,
            1,
            "the failed generation's lease must not touch the new session"
        );
        assert_eq!(
            coordinator.session_ready(&first_token).unwrap_err(),
            LifecycleError::StaleSession,
            "a late ready report from the failed generation is fenced"
        );
        coordinator.session_ready(&second_token).unwrap();
        assert_eq!(
            coordinator.session(PROJECT, Language::Rust).unwrap().state,
            SessionState::Running
        );
    }

    #[test]
    fn retiring_session_refuses_operations_until_stop_is_confirmed() {
        let (coordinator, clock) = coordinator();
        coordinator.set_project_policy(PROJECT, true, 10).unwrap();
        drop(running(&coordinator, Language::Rust));

        clock.advance(Duration::from_secs(600));
        let tokens = coordinator.tick().unwrap();
        assert_eq!(tokens.len(), 1);
        assert_eq!(
            coordinator.begin_operation(PROJECT, Language::Rust).unwrap_err(),
            LifecycleError::SessionRetiring
        );

        coordinator.session_stopped(&tokens[0]).unwrap();
        let restarted = coordinator.begin_operation(PROJECT, Language::Rust).unwrap();
        assert!(restarted.wake.is_some());
        assert!(restarted.wake.as_ref().unwrap().generation() > tokens[0].generation());
    }

    #[test]
    fn idle_preference_is_validated_and_defaults_to_ten_minutes() {
        assert_eq!(
            idle_timeout_from_minutes(DEFAULT_IDLE_MINUTES).unwrap(),
            Duration::from_secs(600)
        );
        assert_eq!(
            idle_timeout_from_minutes(0).unwrap_err(),
            LifecycleError::InvalidIdleMinutes(0)
        );
        assert_eq!(
            idle_timeout_from_minutes(121).unwrap_err(),
            LifecycleError::InvalidIdleMinutes(121)
        );

        let (coordinator, _clock) = coordinator();
        assert_eq!(
            coordinator.set_project_policy(PROJECT, true, 0).unwrap_err(),
            LifecycleError::InvalidIdleMinutes(0)
        );
        assert!(!coordinator.is_enabled(PROJECT), "a rejected policy arms nothing");
    }

    #[test]
    fn poisoned_state_fails_closed() {
        let (coordinator, _clock) = coordinator();
        coordinator.set_project_policy(PROJECT, true, 10).unwrap();
        let poisoned = coordinator.clone();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = poisoned.inner.lock().unwrap();
            panic!("poison the lifecycle state");
        }));

        assert_eq!(
            coordinator.begin_operation(PROJECT, Language::Rust).unwrap_err(),
            LifecycleError::StatePoisoned
        );
        assert_eq!(
            coordinator.set_project_policy(PROJECT, true, 10).unwrap_err(),
            LifecycleError::StatePoisoned
        );
        assert_eq!(coordinator.tick().unwrap_err(), LifecycleError::StatePoisoned);
        assert_eq!(
            coordinator.close_project(PROJECT).unwrap_err(),
            LifecycleError::StatePoisoned
        );
        assert!(!coordinator.is_enabled(PROJECT));
        assert!(coordinator.session(PROJECT, Language::Rust).is_none());
    }

    #[test]
    fn tracked_projects_are_bounded() {
        let (coordinator, _clock) = coordinator();
        for index in 0..MAX_TRACKED_PROJECTS {
            coordinator
                .set_project_policy(&format!("c:/work/{index}"), true, 10)
                .unwrap();
        }
        assert_eq!(
            coordinator
                .set_project_policy("c:/work/overflow", true, 10)
                .unwrap_err(),
            LifecycleError::TooManyProjects,
            "enabled projects are never evicted"
        );

        // A disabled, dormant project makes room for the new one.
        coordinator.set_project_policy("c:/work/0", false, 10).unwrap();
        coordinator
            .set_project_policy("c:/work/overflow", true, 10)
            .unwrap();
        assert!(coordinator.is_enabled("c:/work/overflow"));
        assert!(!coordinator.is_enabled("c:/work/0"));
    }
}
