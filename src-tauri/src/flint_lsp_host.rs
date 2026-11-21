//! LSP byte streams over Code Dweller's existing assigned-process lane.
//! This adapter does not issue permissions or fall back to standalone spawning.
use crate::flint_lsp_io::{CHUNK, QUEUE, failure, InputReader, OutputReader, ProcessControl, deliver};
use async_trait::async_trait;
use flint_symbols::{
    SpawnedSymbolProcess, SymbolError, SymbolErrorCode, SymbolProcessSpec, SymbolProcessSupervisor,
};
use std::{collections::BTreeMap, io, path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::Duration};
use tokio::{io::AsyncReadExt, sync::{mpsc, oneshot, watch}};

/// Purpose-bound daemon authority for language-server launches. A language
/// server is a long-lived read-only observer, so it runs on the approved daemon
/// lane instead of the ordinary command lane's full-lifetime mutation lease.
pub(crate) mod daemon;

fn denied(message: impl Into<String>) -> SymbolError {
    SymbolError::new(SymbolErrorCode::ToolsDisabled, message)
}

/// Backend-owned launch context.
///
/// `launch` is the one-shot trusted launch context the semantic request path
/// stages for this exact `(session, root)` before the runtime is built. It is
/// taken exactly once, so a supervisor that has already launched — or one built
/// without a current proof, as on a cold start or restart — has nothing to take
/// and is refused. There is deliberately no cached or synthetic fingerprint
/// fallback: a permanently cached supervisor can never re-mint a grant forever.
///
/// Pins come from verified component records, never tool args. They are filled
/// in as session providers resolve components, which happens after the
/// supervisor is constructed but before any spawn it can serve.
pub(crate) struct CodeDwellerSymbolSupervisor {
    pub paths: crate::paths::CodeDwellerPaths,
    pub session_id: String,
    pub launch: Arc<Mutex<Option<crate::tools::SemanticLaunchAuthority>>>,
    pub executable_hashes: Arc<Mutex<BTreeMap<PathBuf, String>>>,
}

/// Revoke a grant if a supervisor exits before it can claim it. Claim itself
/// consumes the grant, so the same cleanup is harmless after a successful claim.
struct PendingLaunchRevoker {
    session_id: String,
    authority: crate::flint_host::FlintWorkerExecutionAuthority,
}

impl Drop for PendingLaunchRevoker {
    fn drop(&mut self) {
        let _ = daemon::DaemonLaunchGrant::revoke(&self.session_id, &self.authority);
    }
}

#[async_trait]
impl SymbolProcessSupervisor for CodeDwellerSymbolSupervisor {
    async fn spawn_language_server(&self, spec: &SymbolProcessSpec) -> Result<SpawnedSymbolProcess, SymbolError> {
        // Take the trusted launch context exactly once. Consuming it here is
        // what makes one decision authorize at most one process.
        let launch = self
            .launch
            .lock()
            .map_err(|_| failure("LSP launch context state poisoned"))?
            .take()
            .ok_or_else(|| {
                denied(
                    "daemon_launch_denied: no current trusted launch context for this language server",
                )
            })?;
        let _grant_cleanup = PendingLaunchRevoker {
            session_id: launch.session_id().to_string(),
            authority: launch.authority().clone(),
        };

        // The proof must belong to this supervisor's session and to the exact
        // project root the server will serve. A proof for another session or
        // another tree is refused, never re-targeted.
        if launch.session_id() != self.session_id {
            return Err(denied(
                "daemon_launch_denied: launch context belongs to another session",
            ));
        }
        let purpose = daemon::DaemonPurpose::project_language_server(&spec.working_directory)?;
        let launch_root = Path::new(launch.root())
            .canonicalize()
            .map_err(|error| failure(format!("resolve launch context root: {error}")))?;
        if launch_root != purpose.root() {
            return Err(denied(
                "daemon_launch_denied: launch context is for a different project root",
            ));
        }

        // Verified installation pin, then the reviewed invocation bound to the
        // exact backend-resolved spec (executable bytes, args and environment).
        let pin = {
            let pins = self.executable_hashes.lock()
                .map_err(|_| failure("LSP executable pin state poisoned"))?;
            daemon::InstalledExecutablePin::from_verified_pins(&pins, &spec.executable)?
        };
        // The caller must have obtained an independent decision for the exact
        // executable, arguments, environment and project *before* activation.
        // A semantic-tool decision by itself does not approve a program. This
        // supervisor consumes a one-shot grant; it must never create one.
        let grant = daemon::DaemonLaunchGrant::claim(&self.session_id, launch.authority())?;
        let approved = daemon::ApprovedDaemonLaunch::approve(&pin, spec, &purpose, grant)?;

        let (stdin, mut input) = tokio::io::duplex(CHUNK);
        let (input_send, input_receive) = mpsc::channel(QUEUE);
        let input_task = tokio::spawn(async move {
            let mut buffer = vec![0; CHUNK];
            loop {
                match input.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(count) => if input_send.send(buffer[..count].to_vec()).await.is_err() { break; },
                }
            }
        });
        let abort_input = input_task.abort_handle();
        let (out_send, out_receive) = mpsc::channel(QUEUE);
        let (err_send, err_receive) = mpsc::channel(QUEUE);
        let cancel = Arc::new(AtomicBool::new(false));
        let fault = Arc::new(Mutex::new(None));
        let (finished, completion) = watch::channel(None);
        let control = Arc::new(ProcessControl { cancel: cancel.clone(), input_task: abort_input.clone(), completion });
        let (started, start_receive) = oneshot::channel();
        // Retain a sender slot until the select ends so launch refusals are
        // returned from completion, not raced against a dropped start sender.
        let started_slot = Arc::new(Mutex::new(Some(started)));
        let start_callback = started_slot.clone();
        let exit_abort = abort_input.clone();
        let lifecycle = Arc::new(move |event| match event {
            crate::agent_subprocess::ProcessLifecycleEvent::Started { .. } => {
                if let Ok(mut slot) = start_callback.lock() {
                    if let Some(sender) = slot.take() { let _ = sender.send(()); }
                }
            }
            crate::agent_subprocess::ProcessLifecycleEvent::RootExited { .. } => exit_abort.abort(),
        });
        let output_cancel = cancel.clone();
        let output_fault = fault.clone();
        let sink = Arc::new(move |stdout: bool, bytes: &[u8]| {
            deliver(if stdout { &out_send } else { &err_send }, bytes, &output_cancel, &output_fault);
        });
        let paths = self.paths.clone();
        let session = self.session_id.clone();
        let final_fault = fault.clone();
        tokio::task::spawn_blocking(move || {
            let check: crate::agent_subprocess::CancelCheck = Arc::new(move || cancel.load(Ordering::Acquire));
            let result = crate::flint_host::spawn_approved_daemon_program_with_lifecycle(
                &paths, &session, approved,
                Box::new(InputReader { receiver: input_receive, current: io::Cursor::new(Vec::new()) }),
                None, Some(check), Some(sink), Some(lifecycle),
            ).map_err(failure).and_then(|output| {
                let fault = final_fault.lock().map_err(|_| failure("LSP transport state poisoned"))?;
                if let Some(message) = fault.as_ref() { return Err(failure(message.clone())); }
                output.exit_code.ok_or_else(|| failure("LSP process exited without a status"))
            });
            abort_input.abort();
            finished.send_replace(Some(result));
        });
        let mut completion = control.completion.clone();
        tokio::select! {
            started = start_receive => started.map_err(|_| failure("LSP process ended before startup"))?,
            _ = completion.changed() => return Err(match completion.borrow().clone() {
                Some(Err(error)) => error, _ => failure("LSP process exited before startup"),
            }),
            _ = tokio::time::sleep(Duration::from_secs(30)) => return Err(failure("controlled LSP startup deadline exceeded")),
        }
        drop(started_slot);
        Ok(SpawnedSymbolProcess {
            stdin: Box::new(stdin), control,
            stdout: Box::new(OutputReader { receiver: out_receive, current: io::Cursor::new(Vec::new()), fault: fault.clone() }),
            stderr: Box::new(OutputReader { receiver: err_receive, current: io::Cursor::new(Vec::new()), fault }),
        })
    }
}
