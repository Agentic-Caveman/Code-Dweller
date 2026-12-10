use super::{
    error::{FlintError, FlintErrorCode, IoFailure, MutationOperand},
    host::{FlintHost, FlintOutputSink},
};
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering},
        Arc, Mutex, OnceLock, Weak,
    },
    thread::ThreadId,
    time::{Duration, Instant},
};

// C-08 defaults match the standalone runtime's ExecutionLimits::default().
const REQUEST_PROCESS_COUNT_LIMIT: u32 = 32;
const REQUEST_OBSERVED_OUTPUT_LIMIT: u64 = 64 * 1024 * 1024;

/// Command-visible metadata. Physical facts stay sourced from an authorized
/// OS handle. Prepared empty files carry explicit projected size/type/time,
/// never impersonate a real OS metadata object or supply filesystem authority.
#[derive(Debug)]
pub struct FileMetadata {
    physical: Option<fs::Metadata>,
    prepared_at: Option<std::time::SystemTime>,
    directory_record: Option<DirectoryRecordMetadata>,
}
impl FileMetadata {
    pub(super) fn physical(metadata: fs::Metadata) -> Self {
        Self { physical: Some(metadata), prepared_at: None, directory_record: None }
    }
    fn prepared(metadata: Option<fs::Metadata>, at: std::time::SystemTime) -> Self {
        Self { physical: metadata, prepared_at: Some(at), directory_record: None }
    }
    pub fn is_dir(&self) -> bool { self.directory_record.as_ref().map_or_else(|| self.physical.as_ref().is_some_and(|m| m.is_dir()), |r| r.is_dir) }
    pub fn is_file(&self) -> bool { self.prepared_at.is_some() || self.directory_record.as_ref().map_or_else(|| self.physical.as_ref().is_some_and(|m| m.is_file()), |r| !r.is_dir) }
    pub fn is_symlink(&self) -> bool { self.physical.as_ref().is_some_and(|m| m.file_type().is_symlink()) }
    pub fn readonly(&self) -> bool { self.directory_record.as_ref().map_or_else(|| self.physical.as_ref().is_some_and(|m| m.permissions().readonly()), |r| r.readonly) }
    pub fn len(&self) -> u64 {
        if self.prepared_at.is_some() { 0 } else { self.directory_record.as_ref().map_or_else(|| self.physical.as_ref().map_or(0, |m| m.len()), |r| r.len) }
    }
    pub fn modified(&self) -> io::Result<std::time::SystemTime> {
        if let Some(record) = &self.directory_record {
            return record.modified.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "directory record modification time unavailable"));
        }
        match self.prepared_at {
            Some(at) => Ok(at),
            None => self.physical.as_ref().expect("physical metadata").modified(),
        }
    }
}

/// A data-plane read, not a filesystem capability. Retain the admitted
/// physical handle for live files; a prepared empty file has an EOF stream.
/// No temporary pathname, replacement handle, or host permission is created.
#[derive(Debug)]
pub struct CommandReadFile {
    file: Option<fs::File>,
    metadata: FileMetadata,
    stdout_alias: bool,
}
impl CommandReadFile {
    pub(super) fn is_stdout_alias(&self) -> bool { self.stdout_alias }
    pub fn metadata(&self) -> &FileMetadata { &self.metadata }
    pub(super) fn rewind(&self) -> io::Result<()> {
        if let Some(file) = &self.file { let mut f = file; f.seek(SeekFrom::Start(0))?; }
        Ok(())
    }
}
impl Read for &CommandReadFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match &self.file {
            Some(file) => { let mut file = file; file.read(buffer) }
            None => Ok(0),
        }
    }
}
impl Read for CommandReadFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut reader = &*self;
        reader.read(buffer)
    }
}

struct CommandReadEntry {
    requested: PathBuf,
    bound: PathBuf,
    identity: String,
    data: CommandReadFile,
}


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

    pub(crate) fn is_reparse(&self) -> bool {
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

enum CopyTreeEntry {
    Directory(PathBuf),
    File(PathBuf),
}

impl CopyTreeEntry {
    fn parts(&self) -> (&Path, bool) {
        match self {
            Self::Directory(path) => (path, true),
            Self::File(path) => (path, false),
        }
    }
}

fn bound_read_tree_from_parts(
    logical_root: PathBuf,
    root: fs::File,
    bound_root: PathBuf,
) -> Result<FlintBoundReadTree, FlintError> {
    if !root
        .metadata()
        .map_err(|error| io_error("inspect bound read root", &logical_root, error))?
        .is_dir()
    {
        return Err(FlintError::runtime(
            FlintErrorCode::IoDenied,
            "bound read-tree root is not a directory",
        ));
    }
    let directory_identity = bound_directory_instance_identity(&root)
        .map_err(|error| io_error("identify bound read root", &bound_root, error))?;
    Ok(FlintBoundReadTree {
        root,
        logical_root,
        bound_root,
        directory_identity,
    })
}

fn partial_copy_error(mut error: FlintError, changed: Vec<PathBuf>) -> FlintError {
    if changed.is_empty() {
        return error;
    }
    error.message = format!(
        "cp partially copied {} path(s) before failure: {}",
        changed.len(),
        error.message
    );
    error.with_partial_mutations(changed)
}

/// A read-only tree rooted at one already-opened directory instance.
///
/// Every descendant open is relative to this pinned directory handle and uses
/// no-follow semantics. The caller may therefore compare `directory_identity`
/// once with its durable authority record and know that later pathname swaps of
/// the root cannot redirect reads into a replacement directory.
pub(crate) struct FlintBoundReadTree {
    root: fs::File,
    logical_root: PathBuf,
    bound_root: PathBuf,
    directory_identity: String,
}

impl FlintBoundReadTree {
    /// Canonical physical path reported by the same opened directory handle
    /// whose `directory_identity` backs this capability.
    pub(crate) fn bound_root(&self) -> &Path {
        &self.bound_root
    }

    pub(crate) fn directory_identity(&self) -> &str {
        &self.directory_identity
    }

    fn open_relative(&self, relative: &Path) -> Result<fs::File, FlintError> {
        let mut current = self
            .root
            .try_clone()
            .map_err(|error| io_error("clone bound read root", &self.logical_root, error))?;
        let components = relative
            .components()
            .filter_map(|component| match component {
                std::path::Component::CurDir => None,
                std::path::Component::Normal(name) => Some(Ok(name.to_os_string())),
                _ => Some(Err(FlintError::runtime(
                    FlintErrorCode::IoDenied,
                    "bound read-tree paths must be relative and cannot traverse parents",
                ))),
            })
            .collect::<Result<Vec<_>, _>>()?;
        for (index, name) in components.iter().enumerate() {
            let next = open_read_bound_child_handle(&current, name)
                .map_err(|error| io_error("open bound read child", &self.logical_root.join(relative), error))?;
            if bound_handle_is_reparse(&next).map_err(|error| {
                io_error("inspect bound read child", &self.logical_root.join(relative), error)
            })? {
                return Err(FlintError::runtime(
                    FlintErrorCode::IoDenied,
                    format!(
                        "FlintIo refused reparse traversal inside bound read tree at {}",
                        self.logical_root.join(relative).display()
                    ),
                ));
            }
            if index + 1 < components.len()
                && !next.metadata().map_err(|error| {
                    io_error("inspect bound read child", &self.logical_root.join(relative), error)
                })?.is_dir()
            {
                return Err(FlintError::runtime(
                    FlintErrorCode::IoDenied,
                    "bound read-tree intermediate component is not a directory",
                ));
            }
            current = next;
        }
        Ok(current)
    }

    pub(crate) fn metadata(&self, relative: &Path) -> Result<fs::Metadata, FlintError> {
        self.open_relative(relative)?
            .metadata()
            .map_err(|error| io_error("read bound metadata", &self.logical_root.join(relative), error))
    }

    pub(crate) fn open_read(&self, relative: &Path) -> Result<fs::File, FlintError> {
        self.open_relative(relative)
    }

    pub(crate) fn read_dir(&self, relative: &Path) -> Result<Vec<FlintDirEntry>, FlintError> {
        let directory = self.open_relative(relative)?;
        if !directory.metadata().map_err(|error| {
            io_error("inspect bound directory", &self.logical_root.join(relative), error)
        })?.is_dir() {
            return Err(FlintError::runtime(
                FlintErrorCode::IoDenied,
                "bound read-tree directory target is not a directory",
            ));
        }
        let mut entries = read_directory_from_handle(&directory, relative)
            .map_err(|error| io_error("read bound directory", &self.logical_root.join(relative), error))?;
        for entry in &mut entries {
            if entry.is_reparse {
                entry.followable = false;
            }
        }
        Ok(entries)
    }
}

fn runtime_read_error(target: &Path, error: io::Error) -> FlintError {
    let mut denial = FlintError::runtime(FlintErrorCode::IoDenied, format!("Flint read scope denied {}: {error}", target.display()));
    denial.read_authority_unavailable = error.get_ref().is_some_and(|cause| cause.is::<super::host::ReadAuthorityUnavailable>());
    denial
}

fn collect_copy_tree(
    io: &FlintIo<'_>,
    tree: &FlintBoundReadTree,
    relative: &Path,
    entries: &mut Vec<CopyTreeEntry>,
) -> Result<(), FlintError> {
    let mut children = io.read_copy_tree_directory(tree, relative)?;
    children.sort_by_key(FlintDirEntry::file_name);
    for entry in children {
        let name = entry.file_name();
        let child = relative.join(&name);
        if entry.is_reparse() {
            return Err(FlintError::runtime(
                FlintErrorCode::IoDenied,
                format!("cp refuses reparse entry {}", tree.logical_root.join(&child).display()),
            ));
        }
        if entry.is_dir() {
            entries.push(CopyTreeEntry::Directory(child.clone()));
            collect_copy_tree(io, tree, &child, entries)?;
        } else if io.read_copy_tree_metadata(tree, &child)?.is_file() {
            entries.push(CopyTreeEntry::File(child));
        } else {
            return Err(FlintError::runtime(
                FlintErrorCode::IoDenied,
                format!("cp refuses a non-regular source entry {}", tree.logical_root.join(&child).display()),
            ));
        }
    }
    Ok(())
}

/// A directory-entry transaction is distinct from a POSIX open descriptor.
/// Serialize binding, latest-content acquisition, authorization and promotion
/// on one canonical entry. A live prepared request retains the coordinator,
/// so unrelated namespace changes cannot masquerade as a broker promotion.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WriteObjectWitness {
    parent: String,
    file: Option<String>,
}
#[derive(Default)]
struct WriteEntryState {
    epoch: u64,
    current: Option<WriteObjectWitness>,
    // Retain the latest promoted object while prepared requests refer to
    // this coordinator. A recycled filesystem ID is not a valid witness.
    current_handle: Option<fs::File>,
}
impl WriteEntryState {
    fn observe(&mut self, observed: WriteObjectWitness) {
        if self.current.as_ref().is_some_and(|current| *current != observed) {
            self.epoch = self.epoch.wrapping_add(1);
            self.current_handle = None;
        }
        self.current = Some(observed);
    }
    fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.current = None;
        self.current_handle = None;
    }
}
type WriteEntry = Arc<Mutex<WriteEntryState>>;
fn write_entry(identity: &str) -> WriteEntry {
    static ENTRIES: OnceLock<Mutex<HashMap<String, Weak<Mutex<WriteEntryState>>>>> = OnceLock::new();
    let mut entries = ENTRIES.get_or_init(|| Mutex::new(HashMap::new())).lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    entries.retain(|_, entry| entry.strong_count() != 0);
    if let Some(entry) = entries.get(identity).and_then(Weak::upgrade) { return entry; }
    let entry = Arc::new(Mutex::new(WriteEntryState::default()));
    entries.insert(identity.to_owned(), Arc::downgrade(&entry));
    entry
}

pub(crate) struct BoundWriteIntent {
    pub(crate) timestamp: Option<std::time::SystemTime>,
    truncate: bool,
    emissions: Vec<(usize, bool, Vec<u8>)>,
}
impl BoundWriteIntent {
    // Only host-authorized transaction code calls this, while it owns the
    // serialization scope and the current verified target, never beforehand.
    pub(crate) fn materialize(self, target: &mut FlintBoundFile) -> Result<Vec<u8>, FlintError> {
        if self.timestamp.is_some() {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied, "metadata-only mutation requires timestamp-aware host"));
        }
        let mut content = if !self.truncate && target.existed() {
            target.read_contents().map_err(|e| io_error("read for append", target.logical_path(), e))?
        } else { Vec::new() };
        let mut offsets = std::collections::BTreeMap::<usize, usize>::new();
        for (descriptor, append, bytes) in self.emissions {
            let offset = offsets.entry(descriptor).or_default();
            let start = if append { content.len() } else { *offset };
            let end = start.checked_add(bytes.len()).ok_or_else(|| FlintError::runtime(
                FlintErrorCode::ExecutionFailed, "write output size overflow"))?;
            if end > content.len() { content.resize(end, 0); }
            content[start..end].copy_from_slice(&bytes);
            *offset = end;
        }
        Ok(content)
    }
}

/// Host-owned mutation scope. The host obtains its workspace lease before
/// invoking this request, which binds and materializes only under the entry
/// lock. No caller-supplied full-file append snapshot crosses that boundary.
pub(crate) struct BoundWriteRequest<'a> {
    #[cfg(windows)]
    native_created: Option<Arc<EarlyNativeOutput>>,
    identity: String,
    entry: WriteEntry,
    expected_epoch: Option<u64>,
    require_single_link: bool,
    bind: Box<dyn FnOnce() -> Result<FlintBoundFile, FlintError> + 'a>,
    intent: BoundWriteIntent,
}
impl BoundWriteRequest<'_> {
    pub(crate) fn execute(self, commit: impl FnOnce(&mut FlintBoundFile, BoundWriteIntent) -> Result<(), FlintError>) -> Result<(), FlintError> {
        let mut entry = self.entry.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut target = (self.bind)()?;
        if target.identity() != self.identity {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied,
                "bound write destination changed before publication"));
        }
        let observed = target.write_object_witness()
            .map_err(|e| io_error("identify bound write object", target.logical_path(), e))?;
        if let Some(epoch) = self.expected_epoch {
            // Permit another serialized Flint commit on this same entry,
            // but not an independent replacement, deletion or parent swap.
            if entry.epoch != epoch || entry.current.as_ref() != Some(&observed) {
                return Err(FlintError::runtime(FlintErrorCode::IoDenied,
                    "prepared redirection object changed before publication"));
            }
        } else {
            entry.observe(observed);
        }
        if self.require_single_link && target.existed() &&
            file_link_count(&target.file).map_err(|e| io_error("recheck redirection links", target.logical_path(), e))? != 1 {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied, "redirection acquired unprepared hard-link aliases"));
        }
        #[cfg(windows)]
        if let Some(early) = self.native_created.as_ref() {
            // Release the ordinary read/write binding before acquiring the
            // no-write/no-delete guard. The exact object and version are
            // independently verified again on that guard.
            drop(target);
            target = early.lock_unchanged().map_err(|e| io_error("verify native output before publication", &early.path, e))?;
        }
        let mut result = commit(&mut target, self.intent);
        match &mut result {
            Ok(()) => {
                // Promotion retains the new file handle. Record that exact
                // object, not a fresh pathname lookup. If bookkeeping cannot
                // identify it, invalidate outstanding prepared witnesses.
                match (target.write_object_witness(), target.file.try_clone()) {
                    (Ok(witness), Ok(handle)) => {
                        entry.current = Some(witness);
                        entry.current_handle = Some(handle);
                    }
                    _ => entry.invalidate(),
                }
            }
            Err(error) => {
                // A host may fail after promotion (journal or evidence).
                // The retained handle changes only through a broker
                // promotion. Report such a completed mutation, and never
                // let uncertain state admit another prepared write.
                let actual = target.write_object_witness().ok();
                if actual.as_ref() != entry.current.as_ref() {
                    if actual.is_some() && !error.partial_mutations.iter().any(|p| p == target.logical_path()) {
                        error.partial_mutations.push(target.logical_path().to_path_buf());
                    }
                    entry.invalidate();
                }
            }
        }
        result
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DescriptorDisposition { Pending, Materialized, Detached }

#[derive(Clone)]
struct DescriptorLocation {
    path: PathBuf,
    identity: String,
    entry: WriteEntry,
    epoch: u64,
}

struct DescriptorLifecycle {
    disposition: DescriptorDisposition,
    witness: Option<FlintBoundFile>,
    relocated: Option<DescriptorLocation>,
    #[cfg(windows)]
    native_created: Option<Arc<EarlyNativeOutput>>,
}
type SharedDescriptor = Arc<Mutex<DescriptorLifecycle>>;

/// An approval is minted by the host for this one newly created descriptor.
/// It is never supplied by a command or exposed through an IPC argument.
#[cfg(windows)]
#[derive(Clone)]
pub(crate) struct NativeRedirectionGrant {
    pub(crate) scope: Option<(String, String)>,
    pub(crate) outside: bool,
}

#[cfg(windows)]
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(crate) struct NativePlaceholderVersion {
    pub(crate) object: String,
    version: crate::tool_loop::FilesystemVersionIdentity,
    change_time: i64,
    attributes: u32,
    security: String,
}

#[cfg(windows)]
fn native_placeholder_version(file: &fs::File, parent: &fs::File, name: &OsStr) -> io::Result<NativePlaceholderVersion> {
    use std::{mem::size_of, os::windows::io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandleEx, FILE_BASIC_INFO, FileBasicInfo};
    let version = bound_file_version_identity(file)?;
    if !file.metadata()?.is_file() || bound_handle_is_reparse(file)? || file_link_count(file)? != 1 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "native transaction object is no longer a single-link regular file"));
    }
    let mut basic = FILE_BASIC_INFO::default();
    if unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileBasicInfo,
        (&mut basic as *mut FILE_BASIC_INFO).cast(), size_of::<FILE_BASIC_INFO>() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // Last-access time is intentionally not compared: the very purpose of
    // this file is to let a native reader open it. ChangeTime is the actual
    // NTFS metadata change timestamp, unlike the generic creation timestamp.
    Ok(NativePlaceholderVersion {
        object: bound_directory_instance_identity(file)?,
        version,
        change_time: basic.ChangeTime,
        attributes: basic.FileAttributes,
        security: linked_security_fingerprint(file, parent, name)?,
    })
}

#[cfg(windows)]
struct EarlyNativeOutput {
    // Attribute-only handle pins the object identity without denying ordinary
    // native reads, writes, or replacements during the command.
    pin: fs::File,
    parent: fs::File,
    name: OsString,
    path: PathBuf,
    bound_path: PathBuf,
    identity: String,
    version: NativePlaceholderVersion,
    grant: NativeRedirectionGrant,
    journal: Arc<crate::tool_loop::NativePlaceholderLease>,
}

#[cfg(windows)]
impl EarlyNativeOutput {
    fn verify_parent(&self) -> io::Result<()> {
        let actual = bound_path_for_handle(&self.parent)?.join(&self.name);
        if super::host::normalize_standalone(&actual.to_string_lossy()) !=
            super::host::normalize_standalone(&self.bound_path.to_string_lossy()) ||
            bound_handle_is_reparse(&self.parent)? {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "native output parent changed"));
        }
        Ok(())
    }

    // The final guard denies new data writes and deletes and cannot be
    // acquired while an incompatible writer/deleter is open. A changed
    // inode, contents, metadata, security descriptor, or link count is a
    // conflict, not an invitation to truncate or clean up someone else's file.
    fn lock_unchanged(&self) -> io::Result<FlintBoundFile> {
        self.verify_parent()?;
        let file = open_native_placeholder_guard(&self.parent, &self.name, false)?;
        let actual = bound_path_for_handle(&file)?;
        let version = native_placeholder_version(&file, &self.parent, &self.name)?;
        let changed_path = super::host::normalize_standalone(&actual.to_string_lossy()) !=
            super::host::normalize_standalone(&self.bound_path.to_string_lossy());
        let changed_object = bound_directory_instance_identity(&self.pin)? != bound_directory_instance_identity(&file)?;
        if changed_path || changed_object || version != self.version {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!(
                "native output placeholder changed; preserving live file (path={changed_path}, object={changed_object}, version={}, changeTime={}, attributes={}, security={})",
                version.version != self.version.version, version.change_time != self.version.change_time,
                version.attributes != self.version.attributes, version.security != self.version.security)));
        }
        let mut target = FlintBoundFile::new(file, self.path.clone(), self.bound_path.clone(),
            self.identity.clone(), Some(self.parent.try_clone()?), Some(self.name.clone()), true, false);
        target.native_placeholder = Some((self.version.clone(), self.grant.clone(), self.journal.clone()));
        Ok(target)
    }

    fn cleanup(&self) -> io::Result<bool> {
        let removed = match self.lock_unchanged() {
            Ok(mut target) => { target.remove_transaction_entry()?; true }
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        };
        // If preparation had already recorded a stage, leave its durable
        // evidence for recovery unless the publisher retired it explicitly.
        self.journal.finish_cleanup()?;
        Ok(removed)
    }
}

/// Prepared descriptors cross the verified launch boundary as typed requests.
/// The host runs them only after its launch authority and workspace ACLs are ready.
#[derive(Default)]
pub(crate) struct NativeLaunchPreparation<'a, 'h> {
    #[cfg(windows)]
    requests: Vec<BoundNativeCreateRequest<'a, 'h>>,
    #[cfg(not(windows))]
    lifetime: std::marker::PhantomData<(&'a (), &'h ())>,
    error: Option<FlintError>,
}

impl NativeLaunchPreparation<'_, '_> {
    pub(crate) fn is_pending(&self) -> bool {
        #[cfg(windows)]
        { !self.requests.is_empty() }
        #[cfg(not(windows))]
        { false }
    }

    #[cfg(windows)]
    pub(crate) fn run(&mut self, mut create: impl FnMut(BoundNativeCreateRequest<'_, '_>) -> Result<(), FlintError>) -> Result<(), String> {
        for request in std::mem::take(&mut self.requests) {
            if let Err(error) = create(request) {
                let message = error.message.clone();
                self.error = Some(error);
                return Err(message);
            }
        }
        Ok(())
    }

    pub(super) fn take_error(&mut self) -> Option<FlintError> { self.error.take() }
}

#[cfg(windows)]
pub(crate) struct BoundNativeCreateRequest<'a, 'h> {
    io: &'a FlintIo<'h>,
    descriptor: PreparedReadTarget,
}

#[cfg(windows)]
impl BoundNativeCreateRequest<'_, '_> {
    pub(crate) fn execute(self, store: &Path, authorize: impl FnOnce(&FlintBoundFile) -> Result<NativeRedirectionGrant, FlintError>) -> Result<Option<PathBuf>, FlintError> {
        let descriptor = self.descriptor;
        if !descriptor.needs_native_creation() { return Ok(None); }
        let location = descriptor.location();
        let mut entry = location.entry.lock().unwrap_or_else(|p| p.into_inner());
        let target = self.io.bind_write_file(&location.path)?;
        let observed = target.write_object_witness()
            .map_err(|e| io_error("identify native output", &location.path, e))?;
        if target.existed() || target.identity() != location.identity ||
            observed.parent != descriptor.parent_instance || entry.epoch != location.epoch ||
            entry.current.as_ref() != Some(&observed) {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied,
                format!("native output appeared or changed before creation: {}", location.path.display())));
        }
        let grant = authorize(&target)?;
        let parent = target.parent.as_ref().ok_or_else(|| FlintError::runtime(FlintErrorCode::IoDenied, "native output has no bound parent"))?;
        let name = target.name.as_deref().ok_or_else(|| FlintError::runtime(FlintErrorCode::IoDenied, "native output has no bound name"))?;
        let parent = parent.try_clone().map_err(|e| io_error("retain native output parent", &location.path, e))?;
        let name = name.to_os_string();
        // FILE_CREATE (not FILE_OPEN_IF or overwrite): if another creator
        // wins the race after authorization, the kernel refuses this open.
        let file = open_native_placeholder_guard(&parent, &name, true)
            .map_err(|e| io_error("create absent native output", &location.path, e))?;
        let mut created = FlintBoundFile::new(file, target.logical_path.clone(), target.bound_path.clone(),
            location.identity.clone(), Some(parent), Some(name), true, false);
        let prepared = (|| -> io::Result<EarlyNativeOutput> {
            let parent = created.parent.as_ref().expect("created parent");
            let name = created.name.as_deref().expect("created name");
            let actual = bound_path_for_handle(&created.file)?;
            if self.io.identity_of(&actual) != location.identity ||
                bound_directory_instance_identity(parent)? != descriptor.parent_instance {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "native output creation identity changed"));
            }
            let version = native_placeholder_version(&created.file, parent, name)?;
            if version.version.byte_length != 0 {
                return Err(io::Error::other("new native placeholder not empty"));
            }
            let journal = Arc::new(crate::tool_loop::NativePlaceholderLease::begin(store,
                NativeRecoveryEntry { path: created.bound_path.clone(), parent: descriptor.parent_instance.clone(), version: version.clone() })?);
            let pin = open_native_placeholder_pin(parent, name)?;
            if bound_directory_instance_identity(&pin)? != version.object {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "native output pin changed"));
            }
            Ok(EarlyNativeOutput { pin, parent: parent.try_clone()?, name: name.to_os_string(),
                path: location.path.clone(), bound_path: created.bound_path.clone(), identity: location.identity.clone(),
                version, grant, journal })
        })();
        let early = match prepared {
            Ok(early) => Arc::new(early),
            Err(error) => {
                let mut error = io_error("verify new native output", &location.path, error);
                // The exclusive creation handle still owns the new empty
                // object, so this is compensation, not an arbitrary delete.
                if created.remove_transaction_entry().is_err() {
                    error.partial_mutations.push(location.path.clone());
                }
                return Err(error);
            }
        };
        let retained = early.pin.try_clone().map_err(|e| io_error("retain native output identity", &location.path, e));
        let retained = match retained {
            Ok(retained) => retained,
            Err(mut error) => {
                if created.remove_transaction_entry().is_err() { error.partial_mutations.push(location.path.clone()); }
                return Err(error);
            }
        };
        // The kernel owns cleanup until the exact object proof is durable.
        // Keep the no-write/no-delete guard across the transition. Failure
        // to clear delete-on-close cannot expose an unjournaled object.
        if let Err(e) = clear_native_delete_on_close(&created.file) {
            return Err(io_error("release journaled native output", &location.path, e));
        }
        if native_placeholder_version(&created.file, &early.parent, &early.name)
            .map_err(|e| io_error("recheck released native output", &location.path, e))? != early.version {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied, "native output version changed on release"));
        }
        entry.epoch = entry.epoch.wrapping_add(1);
        entry.current = Some(WriteObjectWitness { parent: observed.parent, file: Some(early.version.object.clone()) });
        entry.current_handle = Some(retained);
        let mut lifecycle = descriptor.lifecycle.lock().unwrap_or_else(|p| p.into_inner());
        lifecycle.relocated = Some(DescriptorLocation { path: location.path.clone(), identity: location.identity,
            entry: location.entry.clone(), epoch: entry.epoch });
        lifecycle.native_created = Some(early);
        // Drop the exclusive creation handle before starting a native child.
        // Only the attribute-only pin remains.
        drop(created);
        Ok(Some(location.path))
    }
}

#[cfg(windows)]
pub(crate) struct BoundNativeCleanupRequest {
    descriptor: PreparedReadTarget,
}

#[cfg(windows)]
impl BoundNativeCleanupRequest {
    pub(crate) fn execute(self) -> Result<Option<PathBuf>, FlintError> {
        let location = self.descriptor.location();
        let mut entry = location.entry.lock().unwrap_or_else(|p| p.into_inner());
        let Some(early) = self.descriptor.native_created() else { return Ok(None); };
        let result = early.cleanup().map_err(|e| io_error("clean up unchanged native output", &location.path, e)
            .with_partial_mutations(vec![location.path.clone()]));
        // Never let another prepared write mistake an aborted creation for a
        // successful broker promotion. A replacement from a later epoch is
        // not ours to invalidate.
        if entry.epoch == location.epoch { entry.invalidate(); }
        self.descriptor.lifecycle.lock().unwrap_or_else(|p| p.into_inner()).native_created.take();
        result.map(|removed| removed.then_some(location.path))
    }
}


#[cfg(windows)]
fn enumerate_object_names(target: &FlintBoundFile) -> io::Result<Vec<PathBuf>> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, ERROR_HANDLE_EOF};
    use windows_sys::Win32::Storage::FileSystem::{FindFirstFileNameW, FindNextFileNameW, FindClose, GetVolumePathNameW};
    let count = file_link_count(&target.file)?;
    let version = target.version_identity()?;
    let path = target.bound_path.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>();
    let mut volume = vec![0u16; 32768];
    if unsafe { GetVolumePathNameW(path.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let volume = PathBuf::from(OsString::from_wide(&volume[..volume.iter().position(|&x| x == 0).unwrap_or(volume.len())]));
    if !volume.is_absolute() || path_is_unsafe(&volume) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "cannot establish hard-link volume root"));
    }
    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    let handle = unsafe { FindFirstFileNameW(path.as_ptr(), 0, &mut length, buffer.as_mut_ptr()) };
    if handle == INVALID_HANDLE_VALUE { return Err(io::Error::last_os_error()); }
    struct FindGuard(windows_sys::Win32::Foundation::HANDLE);
    impl Drop for FindGuard { fn drop(&mut self) { unsafe { FindClose(self.0); } } }
    let _guard = FindGuard(handle);
    let mut result = Vec::new();
    loop {
        let end = buffer.iter().position(|&x| x == 0).ok_or_else(|| io::Error::other("unterminated hard-link name"))?;
        if buffer.first() != Some(&(b'\\' as u16)) || end < 2 {
            return Err(io::Error::other("invalid volume-relative hard-link name"));
        }
        let name = PathBuf::from(OsString::from_wide(&buffer[1..end]));
        if name.components().any(|part| !matches!(part, std::path::Component::Normal(_))) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "unsafe hard-link name"));
        }
        let full = volume.join(name);
        if path_is_unsafe(&full) { return Err(io::Error::new(io::ErrorKind::PermissionDenied, "unsafe hard-link path")); }
        result.push(full);
        if result.len() as u64 > count {
            return Err(io::Error::other("hard-link set changed during enumeration"));
        }
        buffer.fill(0);
        length = buffer.len() as u32;
        if unsafe { FindNextFileNameW(handle, &mut length, buffer.as_mut_ptr()) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) { break; }
            return Err(error);
        }
    }
    if result.len() as u64 != count || target.version_identity()? != version || file_link_count(&target.file)? != count {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "hard-link set could not be established"));
    }
    Ok(result)
}

#[cfg(not(windows))]
fn enumerate_object_names(_target: &FlintBoundFile) -> io::Result<Vec<PathBuf>> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "complete hard-link enumeration is unavailable on this platform"))
}

// An alias is not an additional general-purpose command effect. This
// private binding is callable only from the verified link-group path,
// and the host independently admits the write to every canonical name.
fn bind_admitted_object_name(host: &dyn FlintHost, path: &Path) -> Result<FlintBoundFile, FlintError> {
    let invalid = || FlintError::runtime(FlintErrorCode::IoDenied, "hard-link alias did not resolve to its verified entry");
    if !path.is_absolute() || path_is_unsafe(path) { return Err(invalid()); }
    super::policy::gate_redirection_target(super::ast::RedirectionKind::Write, path)?;
    let requested_identity = host.path_identity(path);
    host.preview_bound_write(&requested_identity, path).map_err(|e| io_error("authorize hard-link alias", path, e))?;
    let parent_path = path.parent().ok_or_else(invalid)?;
    let name = path.file_name().ok_or_else(invalid)?.to_os_string();
    let parent = open_bound_handle(parent_path, cfg!(windows)).map_err(|e| io_error("bind hard-link parent", path, e))?;
    let actual_parent = bound_path_for_handle(&parent).map_err(|e| io_error("resolve hard-link parent", path, e))?;
    if !parent.metadata().map_err(|e| io_error("inspect hard-link parent", path, e))?.is_dir() ||
        bound_handle_is_reparse(&parent).map_err(|e| io_error("inspect hard-link parent", path, e))? ||
        host.normalize_path(&actual_parent.to_string_lossy()) != host.normalize_path(&parent_path.to_string_lossy()) {
        return Err(invalid());
    }
    let file = open_write_bound_child_handle(&parent, &name).map_err(|e| io_error("bind hard-link alias", path, e))?;
    let bound = bound_path_for_handle(&file).map_err(|e| io_error("resolve hard-link alias", path, e))?;
    let identity = host.path_identity(&bound);
    if path_is_unsafe(&bound) || identity != requested_identity ||
        host.normalize_path(&bound.to_string_lossy()) != host.normalize_path(&path.to_string_lossy()) ||
        !file.metadata().map_err(|e| io_error("inspect hard-link alias", path, e))?.is_file() ||
        bound_handle_is_reparse(&file).map_err(|e| io_error("inspect hard-link alias", path, e))? {
        return Err(invalid());
    }
    super::policy::gate_redirection_target(super::ast::RedirectionKind::Write, &bound)?;
    host.preview_bound_write(&identity, path).map_err(|e| io_error("authorize hard-link alias", path, e))?;
    Ok(FlintBoundFile::new(file, path.to_path_buf(), bound, identity, Some(parent), Some(name), true, false))
}

struct LinkedEntry {
    identity: String,
    path: PathBuf,
    parent: String,
    coordinator: WriteEntry,
    epoch: u64,
    // Keep the original file and parent identities alive until publication.
    _bound: FlintBoundFile,
}

struct LinkedRedirection {
    names: Vec<LinkedEntry>,
}

impl LinkedRedirection {
    fn prepare(host: &dyn FlintHost, original: &FlintBoundFile) -> Result<Option<Arc<Self>>, FlintError> {
        if !original.existed() { return Ok(None); }
        let count = file_link_count(&original.file).map_err(|e| io_error("count redirection links", original.logical_path(), e))?;
        if count == 1 { return Ok(None); }
        let expected = original.write_object_witness().map_err(|e| io_error("identify linked object", original.logical_path(), e))?;
        let mut paths = enumerate_object_names(original).map_err(|e| io_error("enumerate complete hard-link set", original.logical_path(), e))?;
        paths.sort_by_key(|path| host.path_identity(path));
        let mut names: Vec<LinkedEntry> = Vec::with_capacity(paths.len());
        for path in paths {
            let identity = host.path_identity(&path);
            if names.last().is_some_and(|entry| entry.identity == identity) {
                return Err(FlintError::runtime(FlintErrorCode::IoDenied, "hard-link enumeration returned a duplicate entry"));
            }
            let coordinator = write_entry(&identity);
            let mut state = coordinator.lock().unwrap_or_else(|p| p.into_inner());
            let bound = bind_admitted_object_name(host, &path)?;
            let observed = bound.write_object_witness().map_err(|e| io_error("identify hard-link entry", &path, e))?;
            if bound.identity() != identity || observed.file != expected.file ||
                file_link_count(&bound.file).map_err(|e| io_error("count hard-link aliases", &path, e))? != count {
                return Err(FlintError::runtime(FlintErrorCode::IoDenied, "hard-link object changed before preparation"));
            }
            state.observe(observed.clone());
            let epoch = state.epoch;
            drop(state);
            names.push(LinkedEntry { identity, path, parent: observed.parent, coordinator, epoch, _bound: bound });
        }
        if names.len() as u64 != count || !names.iter().any(|entry| entry.identity == original.identity()) {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied, "hard-link membership incomplete"));
        }
        Ok(Some(Arc::new(Self { names })))
    }

    fn paths(&self) -> Vec<PathBuf> { self.names.iter().map(|entry| entry.path.clone()).collect() }
}

pub(crate) struct BoundLinkedWriteRequest<'a> {
    host: &'a dyn FlintHost,
    group: Arc<LinkedRedirection>,
    intent: BoundWriteIntent,
}

impl BoundLinkedWriteRequest<'_> {
    pub(crate) fn execute(self, commit: impl FnOnce(&mut [FlintBoundFile], BoundWriteIntent) -> Result<(), FlintError>) -> Result<(), FlintError> {
        // All alias entry locks are acquired in the same canonical order.
        // This coordinates against ordinary single-entry commits and other
        // linked appends, even across different workspace domains.
        let mut states = self.group.names.iter().map(|entry|
            entry.coordinator.lock().unwrap_or_else(|p| p.into_inner())).collect::<Vec<_>>();
        let mut targets = Vec::with_capacity(states.len());
        let mut instance = None;
        for (member, state) in self.group.names.iter().zip(states.iter()) {
            let bound = bind_admitted_object_name(self.host, &member.path)?;
            let observed = bound.write_object_witness().map_err(|e| io_error("identify linked publication", &member.path, e))?;
            if state.epoch != member.epoch || state.current.as_ref() != Some(&observed) ||
                observed.parent != member.parent || observed.file.is_none() ||
                instance.as_ref().is_some_and(|prior| Some(prior) != observed.file.as_ref()) {
                return Err(FlintError::runtime(FlintErrorCode::IoDenied, "prepared hard-link object changed before publication"));
            }
            instance = observed.file;
            targets.push(bound);
        }
        let mut actual = enumerate_object_names(&targets[0])
            .map_err(|e| io_error("recheck complete hard-link set", targets[0].logical_path(), e))?
            .into_iter().map(|path| self.host.path_identity(&path)).collect::<Vec<_>>();
        actual.sort();
        if !actual.iter().map(String::as_str).eq(self.group.names.iter().map(|entry| entry.identity.as_str())) {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied, "hard-link membership changed before publication"));
        }
        let mut result = commit(&mut targets, self.intent);
        if result.is_ok() {
            let mut promoted = None;
            for (target, state) in targets.iter().zip(states.iter_mut()) {
                match (target.write_object_witness(), target.file.try_clone()) {
                    (Ok(observed), Ok(handle)) if observed.file.is_some() &&
                        promoted.as_ref().is_none_or(|id| Some(id) == observed.file.as_ref()) => {
                        promoted = observed.file.clone();
                        state.current = Some(observed);
                        state.current_handle = Some(handle);
                    }
                    _ => {
                        result = Err(FlintError::runtime(FlintErrorCode::ExecutionFailed,
                            "linked publication committed but common object identity could not be retained")
                            .with_partial_mutations(self.group.paths()));
                        break;
                    }
                }
            }
        }
        if result.is_err() {
            // Uncertain or rolled-back publication never admits a later
            // prepared descriptor on the strength of an old generation.
            for state in &mut states { state.invalidate(); }
        }
        result
    }
}

/// Input descriptors retain the exact read-authorized object, not only its
/// spelling. Holding the handle also prevents reuse of the instance ID.
#[derive(Clone)]
pub(super) struct RedirectionInputIdentity {
    identity: String,
    instance: Option<String>,
    _handle: Option<Arc<fs::File>>,
}

impl RedirectionInputIdentity {
    pub(super) fn missing(identity: String) -> Self {
        Self { identity, instance: None, _handle: None }
    }
}

/// Non-mutating preparation of one redirection target. Publication must
/// independently bind and authorize the same filesystem identity.
pub(super) struct PreparedRedirectionWrite {
    path: PathBuf,
    identity: String,
    existed: bool,
    bound_path: PathBuf,
    parent_instance: String,
    file_instance: Option<String>,
    opened_at: std::time::SystemTime,
    entry: WriteEntry,
    epoch: u64,
    // Retain the original object and parent until publication; object
    // identities cannot be recycled while these handles remain live.
    lifecycle: SharedDescriptor,
    linked: Option<Arc<LinkedRedirection>>,
}

#[derive(Clone)]
pub(super) struct PreparedReadTarget {
    identity: String,
    bound_path: PathBuf,
    parent_instance: String,
    file_instance: Option<String>,
    opened_at: std::time::SystemTime,
    path: PathBuf,
    truncate: bool,
    entry: WriteEntry,
    epoch: u64,
    lifecycle: SharedDescriptor,
    linked: Option<Arc<LinkedRedirection>>,
}

impl PreparedReadTarget {
    #[cfg(windows)]
    fn native_created(&self) -> Option<Arc<EarlyNativeOutput>> {
        self.lifecycle.lock().unwrap_or_else(|p| p.into_inner()).native_created.clone()
    }

    #[cfg(windows)]
    fn needs_native_creation(&self) -> bool {
        let state = self.lifecycle.lock().unwrap_or_else(|p| p.into_inner());
        state.disposition == DescriptorDisposition::Pending && self.file_instance.is_none() &&
            state.relocated.is_none() && state.native_created.is_none()
    }

    fn visible_instance(&self) -> Option<String> {
        #[cfg(windows)]
        if let Some(early) = self.native_created() { return Some(early.version.object.clone()); }
        self.file_instance.clone()
    }

    fn location(&self) -> DescriptorLocation {
        self.lifecycle.lock().unwrap_or_else(|p| p.into_inner()).relocated.clone()
            .unwrap_or_else(|| DescriptorLocation { path: self.path.clone(),
                identity: self.identity.clone(), entry: self.entry.clone(), epoch: self.epoch })
    }
    fn disposition(&self) -> DescriptorDisposition {
        self.lifecycle.lock().unwrap_or_else(|p| p.into_inner()).disposition
    }
    fn projects_empty(&self) -> bool {
        self.disposition() == DescriptorDisposition::Pending &&
            (self.truncate || self.file_instance.is_none())
    }
    fn verify_witness(&self, target: &FlintBoundFile) -> Result<(), FlintError> {
        let observed = target.write_object_witness()
            .map_err(|e| io_error("identify descriptor target", target.logical_path(), e))?;
        let location = self.location();
        let entry = location.entry.lock().unwrap_or_else(|p| p.into_inner());
        if target.identity() != location.identity || entry.epoch != location.epoch ||
            entry.current.as_ref() != Some(&observed) {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied, "prepared descriptor object changed before mutation"));
        }
        Ok(())
    }
    fn transition(&self, disposition: DescriptorDisposition) {
        if disposition == DescriptorDisposition::Detached {
            let location = self.location();
            let mut entry = location.entry.lock().unwrap_or_else(|p| p.into_inner());
            if entry.epoch == location.epoch { entry.invalidate(); }
        }
        let mut state = self.lifecycle.lock().unwrap_or_else(|p| p.into_inner());
        state.disposition = disposition;
        state.witness.take();
        #[cfg(windows)]
        { state.native_created.take(); }
    }
}

impl PreparedRedirectionWrite {
    pub(super) fn identity(&self) -> &str { &self.identity }
    pub(super) fn existed(&self) -> bool { self.existed }
    pub(super) fn same_object(&self, other: &Self) -> bool {
        match (&self.file_instance, &other.file_instance) {
            (Some(a), Some(b)) => a == b,
            (None, None) => self.identity == other.identity && self.parent_instance == other.parent_instance,
            _ => false,
        }
    }
    pub(super) fn same_link_membership(&self, other: &Self) -> bool {
        match (&self.linked, &other.linked) {
            (None, None) => true,
            (Some(a), Some(b)) => a.names.iter().map(|e| (&e.identity, &e.parent, e.epoch))
                .eq(b.names.iter().map(|e| (&e.identity, &e.parent, e.epoch))),
            _ => false,
        }
    }

    pub(super) fn matches_input(&self, input: &RedirectionInputIdentity) -> bool {
        match (&self.file_instance, &input.instance) {
            (Some(a), Some(b)) => a == b,
            (None, None) => self.identity == input.identity,
            _ => false,
        }
    }

    pub(super) fn read_target(&self, truncate: bool) -> PreparedReadTarget {
        PreparedReadTarget {
            identity: self.identity.clone(),
            bound_path: self.bound_path.clone(),
            parent_instance: self.parent_instance.clone(),
            file_instance: self.file_instance.clone(),
            opened_at: self.opened_at,
            path: self.path.clone(),
            truncate,
            entry: self.entry.clone(),
            epoch: self.epoch,
            lifecycle: self.lifecycle.clone(),
            linked: self.linked.clone(),
        }
    }
}

/// A host-owned two-entry operation. The workspace lease precedes both
/// entry locks, ordered by identity to avoid AB/BA deadlocks with another
/// rename. All three effects are independently bound before the host
/// authorizes the mutation and prepares its durable journal.
pub(crate) struct BoundRedirectRenameRequest<'a> {
    source_descriptor: PreparedReadTarget,
    destination_descriptor: Option<PreparedReadTarget>,
    destination_identity: String,
    bind: Box<dyn FnOnce() -> Result<(FlintBoundFile, FlintBoundFile, FlintBoundFile), FlintError> + 'a>,
}

impl BoundRedirectRenameRequest<'_> {
    pub(crate) fn execute(self, commit: impl FnOnce(&mut FlintBoundFile, &mut FlintBoundFile, bool) -> Result<(), FlintError>) -> Result<(), FlintError> {
        let location = self.source_descriptor.location();
        let destination_entry = write_entry(&self.destination_identity);
        if location.identity == self.destination_identity {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied, "redirected rename needs two distinct entries"));
        }
        let (mut first, mut second) = if location.identity < self.destination_identity {
            (location.entry.lock().unwrap_or_else(|p| p.into_inner()),
                destination_entry.lock().unwrap_or_else(|p| p.into_inner()))
        } else {
            (destination_entry.lock().unwrap_or_else(|p| p.into_inner()),
                location.entry.lock().unwrap_or_else(|p| p.into_inner()))
        };
        let (source_state, destination_state) = if location.identity < self.destination_identity {
            (&mut *first, &mut *second)
        } else { (&mut *second, &mut *first) };
        let (source_write, mut source, mut destination) = (self.bind)()?;
        let witness = |target: &FlintBoundFile| target.write_object_witness()
            .map_err(|e| io_error("identify redirected rename", target.logical_path(), e));
        let source_observed = witness(&source)?;
        let destination_observed = witness(&destination)?;
        if source.identity() != location.identity || source_write.identity() != location.identity ||
            destination.identity() != self.destination_identity || source.is_directory() || destination.is_directory() ||
            witness(&source_write)? != source_observed ||
            source_state.epoch != location.epoch || source_state.current.as_ref() != Some(&source_observed) {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied, "redirected rename entry changed before commit"));
        }
        if let Some(replaced) = &self.destination_descriptor {
            let old = replaced.location();
            if old.identity != self.destination_identity || !Arc::ptr_eq(&old.entry, &destination_entry) ||
                destination_state.epoch != old.epoch || destination_state.current.as_ref() != Some(&destination_observed) {
                return Err(FlintError::runtime(FlintErrorCode::IoDenied, "redirected rename destination descriptor changed"));
            }
        } else {
            destination_state.observe(destination_observed);
        }
        let truncate = self.source_descriptor.projects_empty();
        drop(source_write);
        let result = commit(&mut source, &mut destination, truncate);
        source_state.invalidate();
        destination_state.invalidate();
        if result.is_ok() {
            match (witness(&destination), destination.file.try_clone()) {
                (Ok(observed), Ok(handle)) => {
                    destination_state.current = Some(observed);
                    destination_state.current_handle = Some(handle);
                }
                _ => {
                    // The physical commit already succeeded. Refuse to
                    // publish future emissions through an unproven object.
                    return Err(FlintError::runtime(FlintErrorCode::ExecutionFailed,
                        "redirected rename committed but descriptor witness could not be retained")
                        .with_partial_mutations(vec![source.logical_path().to_path_buf(), destination.logical_path().to_path_buf()]));
                }
            }
            let epoch = destination_state.epoch;
            drop(first);
            drop(second);
            if let Some(replaced) = self.destination_descriptor {
                replaced.transition(DescriptorDisposition::Detached);
            }
            let mut state = self.source_descriptor.lifecycle.lock().unwrap_or_else(|p| p.into_inner());
            state.relocated = Some(DescriptorLocation { path: destination.logical_path().to_path_buf(),
                identity: self.destination_identity, entry: destination_entry, epoch });
            state.disposition = DescriptorDisposition::Materialized;
            state.witness.take();
        }
        result
    }
}

/// Durable proof for a redirected rename journal. A move may change the
/// object's change/creation timestamp; identity, content and permissions must
/// still match the recorded object. No arbitrary path can stand in for it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(crate) struct RenameObjectWitness {
    pub(crate) version: crate::tool_loop::FilesystemVersionIdentity,
    pub(crate) sha256: String,
    pub(crate) readonly: bool,
    pub(crate) unix_mode: Option<u32>,
}

impl RenameObjectWitness {
    pub(crate) fn same_moved(&self, other: &Self) -> bool {
        self.version.file_id == other.version.file_id &&
            self.version.byte_length == other.version.byte_length &&
            self.version.modified == other.version.modified &&
            self.sha256 == other.sha256 && self.readonly == other.readonly &&
            self.unix_mode == other.unix_mode
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct RenameEntryWitness {
    pub(crate) path: PathBuf,
    pub(crate) parent: String,
    pub(crate) object: Option<RenameObjectWitness>,
}

impl RenameEntryWitness {
    pub(crate) fn sibling(&self, name: &OsStr) -> io::Result<Self> {
        if Path::new(name).components().count() != 1 ||
            !matches!(Path::new(name).components().next(), Some(std::path::Component::Normal(_))) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid transaction sibling name"));
        }
        Ok(Self { path: self.path.with_file_name(name), parent: self.parent.clone(), object: None })
    }
    fn bind_parent(&self) -> io::Result<(fs::File, OsString, String)> {
        // Called only by the trusted transaction broker/recovery code. The
        // recorded directory instance and spelling must still designate the
        // same parent; never follow a replacement entry or reparse point.
        if !self.path.is_absolute() || path_is_unsafe(&self.path) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "unsafe transaction entry"));
        }
        let parent_path = self.path.parent().ok_or_else(|| io::Error::other("transaction entry has no parent"))?;
        let name = self.path.file_name().ok_or_else(|| io::Error::other("transaction entry has no name"))?.to_os_string();
        let parent = open_bound_handle(parent_path, cfg!(windows))?;
        let actual_parent = bound_path_for_handle(&parent)?;
        if bound_handle_is_reparse(&parent)? ||
            !parent.metadata()?.is_dir() ||
            bound_directory_instance_identity(&parent)? != self.parent ||
            super::host::normalize_standalone(&actual_parent.to_string_lossy()) != super::host::normalize_standalone(&parent_path.to_string_lossy()) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "transaction parent changed"));
        }
        let identity = super::host::normalize_standalone(&self.path.to_string_lossy());
        Ok((parent, name, identity))
    }

    pub(crate) fn bind(&self) -> io::Result<FlintBoundFile> {
        let (parent, name, identity) = self.bind_parent()?;
        match open_delete_bound_child_handle(&parent, &name) {
            Ok(file) => {
                let actual = bound_path_for_handle(&file)?;
                if bound_handle_is_reparse(&file)? || !file.metadata()?.is_file() ||
                    super::host::normalize_standalone(&actual.to_string_lossy()) != identity {
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, "transaction entry changed or is not a regular file"));
                }
                Ok(FlintBoundFile::new(file, self.path.clone(), self.path.clone(), identity, Some(parent), Some(name), true, false))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let file = parent.try_clone()?;
                Ok(FlintBoundFile::new_unbound(file, self.path.clone(), self.path.clone(), identity, Some(parent), Some(name), false, false))
            }
            Err(e) => Err(e),
        }
    }
}

#[cfg(windows)]
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct NativeRecoveryEntry {
    pub(crate) path: PathBuf,
    pub(crate) parent: String,
    pub(crate) version: NativePlaceholderVersion,
}

#[cfg(windows)]
impl NativeRecoveryEntry {
    pub(crate) fn bind_guard(&self) -> io::Result<Option<FlintBoundFile>> {
        let entry = RenameEntryWitness { path: self.path.clone(), parent: self.parent.clone(), object: None };
        let (parent, name, identity) = entry.bind_parent()?;
        match open_native_placeholder_guard(&parent, &name, false) {
            Ok(file) => {
                let actual = bound_path_for_handle(&file)?;
                if bound_handle_is_reparse(&file)? || !file.metadata()?.is_file() ||
                    super::host::normalize_standalone(&actual.to_string_lossy()) != identity {
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, "native recovery object changed"));
                }
                Ok(Some(FlintBoundFile::new(file, self.path.clone(), self.path.clone(), identity,
                    Some(parent), Some(name), true, false)))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub(crate) fn matches(&self, target: &FlintBoundFile) -> io::Result<bool> {
        let parent = target.parent.as_ref().ok_or_else(|| io::Error::other("native recovery parent missing"))?;
        let name = target.name.as_deref().ok_or_else(|| io::Error::other("native recovery name missing"))?;
        Ok(native_placeholder_version(&target.file, parent, name)? == self.version)
    }

    pub(crate) fn has_object(&self, target: &FlintBoundFile) -> io::Result<bool> {
        Ok(bound_directory_instance_identity(&target.file)? == self.version.object)
    }
}

fn rename_object_snapshot(file: &mut fs::File) -> io::Result<(RenameObjectWitness, Vec<u8>)> {
    if file_link_count(file)? != 1 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "redirected rename requires a verified single-link regular file"));
    }
    let result = linked_object_snapshot(file)?;
    if file_link_count(file)? != 1 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "redirected rename acquired hard-link aliases"));
    }
    Ok(result)
}

fn linked_object_snapshot(file: &mut fs::File) -> io::Result<(RenameObjectWitness, Vec<u8>)> {
    use sha2::{Digest, Sha256};
    let meta = file.metadata()?;
    let count = file_link_count(file)?;
    if !meta.is_file() || bound_handle_is_reparse(file)? || count == 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "transaction requires a verified regular file object"));
    }
    let version = bound_file_version_identity(file)?;
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if version != bound_file_version_identity(file)? || file_link_count(file)? != count {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "transaction object changed while snapshotting"));
    }
    #[cfg(unix)]
    let unix_mode = {
        use std::os::unix::fs::PermissionsExt;
        Some(meta.permissions().mode())
    };
    #[cfg(not(unix))]
    let unix_mode = None;
    Ok((RenameObjectWitness {
        version, sha256: format!("{:x}", Sha256::digest(&bytes)),
        readonly: meta.permissions().readonly(), unix_mode,
    }, bytes))
}

#[cfg(windows)]
fn file_link_count(file: &fs::File) -> io::Result<u64> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.nNumberOfLinks as u64)
}
#[cfg(unix)]
fn file_link_count(file: &fs::File) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata()?.nlink())
}
#[cfg(not(any(unix, windows)))]
fn file_link_count(_file: &fs::File) -> io::Result<u64> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "link count unavailable"))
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
    #[cfg(windows)]
    native_placeholder: Option<(NativePlaceholderVersion, NativeRedirectionGrant, Arc<crate::tool_loop::NativePlaceholderLease>)>,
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
            #[cfg(windows)]
            native_placeholder: None,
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

    pub(crate) fn create_timestamp_target(&mut self, stamp: std::time::SystemTime) -> Result<(), FlintError> {
        let counter = STAGED_REPLACEMENT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = OsString::from(format!(".codedweller-{}-{counter}.staged", std::process::id()));
        let mut stage = self.create_staged_sibling(&name)
            .map_err(|e| io_error("prepare timestamp target", &self.logical_path, e))?;
        let result = stage.set_times_synced(stamp).and_then(|_| self.promote_staged_no_replace(&mut stage));
        if let Err(error) = result {
            let _ = stage.discard();
            return Err(io_error("create timestamp target", &self.logical_path, error));
        }
        Ok(())
    }

    pub(crate) fn set_bound_times(&self, stamp: std::time::SystemTime) -> Result<(), FlintError> {
        if !self.existed || !self.target_handle {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied, "timestamp target not bound"));
        }
        // In-place metadata changes affect every hard link. Refuse aliases
        // rather than using one path's grant to mutate another name.
        if !self.is_directory && file_link_count(&self.file)
            .map_err(|e| io_error("inspect timestamp links", &self.logical_path, e))? != 1 {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied, "timestamp target has hard-link aliases"));
        }
        self.file.set_times(fs::FileTimes::new().set_modified(stamp).set_accessed(stamp))
            .map_err(|e| io_error("set file times", &self.logical_path, e))
    }

    pub(crate) fn is_native_placeholder(&self) -> bool {
        #[cfg(windows)]
        { self.native_placeholder.is_some() }
        #[cfg(not(windows))]
        { false }
    }

    #[cfg(windows)]
    pub(crate) fn native_redirection_grant(&self) -> Option<&NativeRedirectionGrant> {
        self.native_placeholder.as_ref().map(|(_, grant, _)| grant)
    }

    #[cfg(windows)]
    pub(crate) fn native_placeholder_lease(&self) -> Option<Arc<crate::tool_loop::NativePlaceholderLease>> {
        self.native_placeholder.as_ref().map(|(_, _, journal)| journal.clone())
    }

    #[cfg(windows)]
    fn retire_native_placeholder(&mut self) -> io::Result<()> {
        let (version, _, _) = self.native_placeholder.as_ref().ok_or_else(|| io::Error::other("native output guard absent"))?;
        let parent = self.parent.as_ref().ok_or_else(|| io::Error::other("native output parent absent"))?;
        let name = self.name.as_deref().ok_or_else(|| io::Error::other("native output name absent"))?;
        if native_placeholder_version(&self.file, parent, name)? != *version {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "native output changed before publication"));
        }
        let empty_binding = parent.try_clone()?;
        self.remove_transaction_entry()?;
        // The handle-relative POSIX unlink removes only the guarded object.
        // Drop that handle and publish the fully staged file with a
        // non-overwriting rename. A racing creator can win the name, but
        // can never have its contents replaced by this transaction.
        self.file = empty_binding;
        self.existed = false;
        self.target_handle = false;
        self.native_placeholder.take();
        Ok(())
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

    fn write_object_witness(&self) -> io::Result<WriteObjectWitness> {
        let parent = self.parent.as_ref().ok_or_else(|| io::Error::other("bound write has no parent"))?;
        Ok(WriteObjectWitness {
            parent: bound_directory_instance_identity(parent)?,
            file: if self.existed() { Some(bound_directory_instance_identity(&self.file)?) } else { None },
        })
    }

    #[cfg(windows)]
    pub(crate) fn linked_security_fingerprint(&self) -> io::Result<String> {
        let parent = self.parent.as_ref().ok_or_else(|| io::Error::other("linked security parent missing"))?;
        let name = self.name.as_deref().ok_or_else(|| io::Error::other("linked security name missing"))?;
        linked_security_fingerprint(&self.file, parent, name)
    }

    #[cfg(not(windows))]
    pub(crate) fn linked_security_fingerprint(&self) -> io::Result<String> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "linked security verification unavailable"))
    }

    pub(crate) fn hard_link_count(&self) -> io::Result<u64> {
        if !self.existed || !self.target_handle { return Ok(0); }
        file_link_count(&self.file)
    }

    pub(crate) fn linked_names(&self) -> io::Result<Vec<PathBuf>> {
        enumerate_object_names(self)
    }

    pub(crate) fn linked_snapshot(&mut self) -> io::Result<RenameEntryWitness> {
        let parent = self.parent.as_ref().ok_or_else(|| io::Error::other("linked entry has no parent"))?;
        let object = if self.existed {
            if !self.target_handle || self.is_directory {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "linked entry has no regular file handle"));
            }
            Some(linked_object_snapshot(&mut self.file)?.0)
        } else { None };
        Ok(RenameEntryWitness { path: self.bound_path.clone(),
            parent: bound_directory_instance_identity(parent)?, object })
    }

    /// Atomically bind this admitted directory entry to the exact retained
    /// source object. No path-based hard-link creation and no in-place
    /// overwrite of either file's contents.
    pub(crate) fn rebind_hard_link(&mut self, source: &FlintBoundFile, replace: bool) -> io::Result<()> {
        let parent = self.parent.as_ref().ok_or_else(|| io::Error::other("linked entry has no parent"))?;
        let name = self.name.as_deref().ok_or_else(|| io::Error::other("linked entry has no name"))?;
        if !source.existed || !source.target_handle || self.existed != replace {
            return Err(io::Error::other("linked publication entry state changed"));
        }
        let source_instance = bound_directory_instance_identity(&source.file)?;
        link_bound(&source.file, parent, name, replace)?;
        let file = open_delete_bound_child_handle(parent, name)?;
        if bound_directory_instance_identity(&file)? != source_instance ||
            bound_handle_is_reparse(&file)? {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "linked promotion object could not be verified"));
        }
        self.file = file;
        self.existed = true;
        self.is_directory = false;
        self.target_handle = true;
        Ok(())
    }

    pub(crate) fn rename_snapshot(&mut self) -> io::Result<(RenameEntryWitness, Option<Vec<u8>>)> {
        let parent = self.parent.as_ref().ok_or_else(|| io::Error::other("transaction entry has no parent"))?;
        let (object, bytes) = if self.existed {
            if !self.target_handle || self.is_directory {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "transaction entry has no regular file handle"));
            }
            let (object, bytes) = rename_object_snapshot(&mut self.file)?;
            (Some(object), Some(bytes))
        } else { (None, None) };
        Ok((RenameEntryWitness { path: self.bound_path.clone(),
            parent: bound_directory_instance_identity(parent)?, object }, bytes))
    }

    pub(crate) fn move_to_sibling_no_replace(&mut self, name: &OsStr) -> io::Result<()> {
        let parent = self.parent.as_ref().ok_or_else(|| io::Error::other("transaction entry has no parent"))?;
        let old = self.name.as_deref().ok_or_else(|| io::Error::other("transaction entry has no name"))?;
        if !self.existed || !self.target_handle { return Err(io::Error::other("transaction source missing")); }
        rename_no_replace(&self.file, parent, old, parent, name)?;
        self.name = Some(name.to_os_string());
        self.bound_path = self.bound_path.with_file_name(name);
        Ok(())
    }

    pub(crate) fn remove_transaction_entry(&mut self) -> io::Result<()> {
        if !self.existed || !self.target_handle { return Err(io::Error::other("transaction entry missing")); }
        #[cfg(windows)]
        {
            use std::{mem::size_of, os::windows::io::AsRawHandle};
            use windows_sys::Win32::Storage::FileSystem::{SetFileInformationByHandle,
                FILE_DISPOSITION_INFO_EX, FILE_DISPOSITION_FLAG_DELETE,
                FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FileDispositionInfoEx};
            let info = FILE_DISPOSITION_INFO_EX { Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS };
            if unsafe { SetFileInformationByHandle(self.file.as_raw_handle(), FileDispositionInfoEx,
                (&info as *const FILE_DISPOSITION_INFO_EX).cast(), size_of::<FILE_DISPOSITION_INFO_EX>() as u32) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(not(windows))]
        { self.remove_bound() }
    }

    pub(crate) fn into_transaction_stage(self) -> io::Result<FlintBoundStagedFile> {
        if !self.existed || !self.target_handle { return Err(io::Error::other("transaction stage missing")); }
        Ok(FlintBoundStagedFile { file: Some(self.file),
            parent: self.parent.ok_or_else(|| io::Error::other("stage has no parent"))?,
            name: self.name.ok_or_else(|| io::Error::other("stage has no name"))?,
            bound_path: self.bound_path })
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

    #[cfg(windows)]
    pub(crate) fn create_native_publication_stage(&self, stage_name: &OsStr) -> io::Result<FlintBoundStagedFile> {
        let parent = self.parent.as_ref().ok_or_else(|| io::Error::other("native publication parent missing"))?;
        let staged_parent = parent.try_clone()?;
        let file = open_native_stage_guard(parent, stage_name)?;
        let bound_path = bound_path_for_handle(&file)?;
        Ok(FlintBoundStagedFile { file: Some(file), parent: staged_parent,
            name: stage_name.to_os_string(), bound_path })
    }

    pub(crate) fn promote_staged(
        &mut self,
        staged: &mut FlintBoundStagedFile,
    ) -> io::Result<()> {
        self.promote_staged_impl(staged, true)
    }

    pub(crate) fn promote_staged_no_replace(&mut self, staged: &mut FlintBoundStagedFile) -> io::Result<()> {
        self.promote_staged_impl(staged, false)
    }

    fn promote_staged_impl(&mut self, staged: &mut FlintBoundStagedFile, replace: bool) -> io::Result<()> {
        #[cfg(windows)]
        let replace = if let Some((version, _, _)) = self.native_placeholder.as_ref() {
            if staged.linked_security_fingerprint()? != version.security {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied,
                    "native output stage would change the authorized placeholder security descriptor"));
            }
            self.retire_native_placeholder()?;
            false
        } else { replace };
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
        let promotion = if replace {
            promote_staged_bound(&replacement, &staged.parent, &staged.name, target_parent, target_name)
        } else {
            rename_no_replace(&replacement, &staged.parent, &staged.name, target_parent, target_name)
        };
        if let Err(error) = promotion {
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

    fn copy_contents_from(destination: &mut Self, source: &mut impl Read) -> io::Result<u64> {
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
        let copied = match staged.copy_from_synced(source) {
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
    #[cfg(windows)]
    pub(crate) fn native_recovery_entry(&self) -> io::Result<NativeRecoveryEntry> {
        let file = self.file.as_ref().ok_or_else(|| io::Error::other("native stage missing"))?;
        Ok(NativeRecoveryEntry { path: self.bound_path.clone(),
            parent: bound_directory_instance_identity(&self.parent)?,
            version: native_placeholder_version(file, &self.parent, &self.name)? })
    }

    #[cfg(windows)]
    pub(crate) fn release_native_stage(&self) -> io::Result<()> {
        clear_native_delete_on_close(self.file.as_ref().ok_or_else(|| io::Error::other("native stage missing"))?)
    }

    pub(crate) fn bound_path(&self) -> &Path {
        &self.bound_path
    }

    #[cfg(windows)]
    pub(crate) fn linked_security_fingerprint(&self) -> io::Result<String> {
        let file = self.file.as_ref().ok_or_else(|| io::Error::other("linked stage handle missing"))?;
        linked_security_fingerprint(file, &self.parent, &self.name)
    }

    #[cfg(not(windows))]
    pub(crate) fn linked_security_fingerprint(&self) -> io::Result<String> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "linked security verification unavailable"))
    }

    pub(crate) fn rename_snapshot(&mut self) -> io::Result<RenameEntryWitness> {
        let parent = bound_directory_instance_identity(&self.parent)?;
        let path = self.bound_path.clone();
        let (object, _) = rename_object_snapshot(self.file_mut()?)?;
        Ok(RenameEntryWitness { path, parent, object: Some(object) })
    }

    fn file_mut(&mut self) -> io::Result<&mut fs::File> {
        self.file.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "staged replacement handle was consumed")
        })
    }

    pub(crate) fn set_times_synced(&mut self, stamp: std::time::SystemTime) -> io::Result<()> {
        let file = self.file_mut()?;
        file.set_times(fs::FileTimes::new().set_modified(stamp).set_accessed(stamp))?;
        file.sync_all()
    }

    pub(crate) fn write_all_synced(&mut self, bytes: &[u8]) -> io::Result<()> {
        let file = self.file_mut()?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(bytes)?;
        file.sync_all()
    }

    fn copy_from_synced(&mut self, source: &mut impl Read) -> io::Result<u64> {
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
    /// Manifest/preflight IO is host-internal; execution IO must also honor
    /// Code Dweller's session filesystem permissions.
    enforce_runtime_read_scope: bool,
    effects: Mutex<Vec<(AuthorizedPathEffect, String)>>,
    non_path_effects: Mutex<Vec<NonPathEffect>>,
    output_sink: Option<Arc<dyn FlintOutputSink>>,
    /// Shared by every pipeline stage and nested dispatch in this execution.
    request_processes: AtomicU32,
    request_observed_bytes: Arc<AtomicU64>,
    /// The foreground execution budget. Behind a lock only so time spent
    /// waiting on the user can be given back (`exclude_user_wait`). This one
    /// IS request-wide: every pipeline sibling sees the same budget.
    outer_deadline: Mutex<Option<Instant>>,
    /// Active `timeout N` deadlines per execution branch — one branch is one
    /// pipeline worker thread. Separate from `outer_deadline` so the two can
    /// be reported differently, and per-thread so concurrent pipeline
    /// siblings cannot widen, clear, or restore each other's scope. The last
    /// entry is the tightest deadline currently in force on that branch.
    command_deadlines: Mutex<HashMap<ThreadId, Vec<Instant>>>,
    // The read view belongs to a single command branch, never to the request
    // globally. Nested dispatch (env/timeout/xargs) inherits that branch.
    prepared_reads: Mutex<HashMap<ThreadId, PreparedReadView>>,
}

struct PreparedReadView {
    targets: Vec<PreparedReadTarget>,
    stdin_identity: Option<RedirectionInputIdentity>,
    stdout_identity: Option<String>,
    completed_mutations: Option<Arc<Mutex<Vec<PathBuf>>>>,
}

pub(super) struct PreparedReadScope<'a, 'h> {
    io: &'a FlintIo<'h>,
    thread: ThreadId,
    previous: Option<PreparedReadView>,
}
impl PreparedReadScope<'_, '_> {
    pub(super) fn completed_mutations(&self) -> Vec<PathBuf> {
        let scopes = self.io.prepared_reads.lock().unwrap_or_else(|p| p.into_inner());
        scopes.get(&self.thread).and_then(|view| view.completed_mutations.as_ref())
            .map(|paths| paths.lock().unwrap_or_else(|p| p.into_inner()).clone()).unwrap_or_default()
    }
}
impl Drop for PreparedReadScope<'_, '_> {
    fn drop(&mut self) {
        let mut scopes = self.io.prepared_reads.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(previous) = self.previous.take() {
            scopes.insert(self.thread, previous);
        } else {
            scopes.remove(&self.thread);
        }
    }
}

/// RAII scope for one `timeout N` command deadline on one execution branch.
///
/// Entering pushes `min(branch deadline, now + limit)`; dropping pops it, so
/// the branch's previous deadline is restored without ever passing through an
/// unbounded state. Early returns and `?` error paths release the scope
/// through `Drop`, so a failure cannot leave a stale deadline behind.
pub(super) struct CommandDeadlineScope<'a, 'h> {
    io: &'a FlintIo<'h>,
    thread: ThreadId,
}

impl Drop for CommandDeadlineScope<'_, '_> {
    fn drop(&mut self) {
        self.io.leave_command_deadline(self.thread);
    }
}

impl<'h> FlintIo<'h> {
    pub fn new(host: &'h dyn FlintHost) -> Self {
        Self {
            host,
            enforce_runtime_read_scope: false,
            effects: Mutex::new(Vec::new()),
            non_path_effects: Mutex::new(Vec::new()),
            output_sink: None,
            request_processes: AtomicU32::new(0),
            request_observed_bytes: Arc::new(AtomicU64::new(0)),
            outer_deadline: Mutex::new(None),
            command_deadlines: Mutex::new(HashMap::new()),
            prepared_reads: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_execution_budget(
        host: &'h dyn FlintHost,
        output_sink: Option<Arc<dyn FlintOutputSink>>,
        budget: Option<Duration>,
    ) -> Self {
        Self {
            host,
            enforce_runtime_read_scope: true,
            effects: Mutex::new(Vec::new()),
            non_path_effects: Mutex::new(Vec::new()),
            output_sink,
            request_processes: AtomicU32::new(0),
            request_observed_bytes: Arc::new(AtomicU64::new(0)),
            outer_deadline: Mutex::new(budget.map(|limit| Instant::now() + limit)),
            command_deadlines: Mutex::new(HashMap::new()),
            prepared_reads: Mutex::new(HashMap::new()),
        }
    }

    pub(super) fn host(&self) -> &'h dyn FlintHost {
        self.host
    }

    pub(super) fn output_sink(&self) -> Arc<RequestOutputSink> {
        Arc::new(RequestOutputSink {
            inner: self.output_sink.clone(),
            request_observed_bytes: self.request_observed_bytes.clone(),
            streamed_bytes: AtomicU64::new(0),
        })
    }

    pub(super) fn charge_process(&self) -> Result<(), FlintError> {
        self.request_processes
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < REQUEST_PROCESS_COUNT_LIMIT).then_some(count + 1)
            })
            .map(|_| ())
            .map_err(|_| {
                FlintError::runtime(
                    FlintErrorCode::ExecutionFailed,
                    format!(
                        "request process count limit exceeded ({REQUEST_PROCESS_COUNT_LIMIT})"
                    ),
                )
            })
    }

    /// Debit collected bytes before they enter a pipeline or xargs aggregate.
    pub(super) fn charge_observed_output(
        &self,
        stdout_bytes: usize,
        stderr_bytes: usize,
    ) -> Result<(), FlintError> {
        let observed = u64::try_from(stdout_bytes)
            .unwrap_or(u64::MAX)
            .saturating_add(u64::try_from(stderr_bytes).unwrap_or(u64::MAX));
        if debit_observed_bytes(&self.request_observed_bytes, observed)
            <= REQUEST_OBSERVED_OUTPUT_LIMIT
        {
            Ok(())
        } else {
            Err(self.observed_output_limit_error())
        }
    }

    pub(super) fn observed_output_limit_error(&self) -> FlintError {
        FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!(
                "request combined observed output limit exceeded \
                 ({REQUEST_OBSERVED_OUTPUT_LIMIT} bytes)"
            ),
        )
    }

    /// The timeout a spawned child may actually run under: the requested cap
    /// narrowed by every deadline still active on this execution branch. C-08:
    /// nested work must not outlive the limits already in force. The `timeout
    /// N` command deadline binds spawns reached through helpers that drop or
    /// widen the requested duration (`xargs` grandchildren arrive with `None`,
    /// `timeout 5 timeout 600 child` arrives with `Some(600s)`) exactly like
    /// the foreground budget does; it is branch-scoped, so a concurrent
    /// pipeline sibling's `timeout` cannot widen or clear it. The bool reports
    /// whether the FOREGROUND budget was the binding constraint: only that
    /// case gets the "retry with background: true" diagnostic, because an
    /// expiry of an explicit `timeout N` is the author's own limit and stays
    /// silent.
    pub(super) fn effective_timeout(
        &self,
        requested: Option<Duration>,
    ) -> (Option<Duration>, bool) {
        let now = Instant::now();
        let mut bound = requested;
        let mut outer_timeout_won = false;
        if let Some(deadline) = self.command_deadline() {
            let remaining = deadline
                .saturating_duration_since(now)
                .max(Duration::from_millis(1));
            bound = Some(bound.map_or(remaining, |current| current.min(remaining)));
        }
        if let Some(deadline) = self.outer_deadline() {
            let remaining = deadline
                .saturating_duration_since(now)
                .max(Duration::from_millis(1));
            if !matches!(bound, Some(current) if current <= remaining) {
                bound = Some(remaining);
                outer_timeout_won = true;
            }
        }
        (bound, outer_timeout_won)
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
        #[cfg(windows)]
        if let Some(raw) = path.to_str() {
            if let Some(drive_path) = windows_msys_drive_path(raw) {
                return drive_path;
            }
        }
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

    pub(crate) fn authorize_tree(&self, kind: EffectKind, path: &Path) {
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

    /// Logical cd cannot erase a missing or non-directory component with '..'.
    /// Validate only discarded path components, under their independent
    /// metadata policy, after the final target's effects have been checked.
    pub(super) fn validate_cd_discarded(&self, target: &Path, components: &[PathBuf]) -> Result<(), FlintError> {
        if components.is_empty() { return Ok(()); }
        self.check(EffectKind::Read, target)?;
        self.check(EffectKind::Cwd, target)?;
        for component in components {
            self.assert_within_deadline()?;
            match self.cd_component_is_dir(component) {
                Ok(true) => {},
                Ok(false) => return Err(io_error("resolve cd component", component,
                    io::Error::new(io::ErrorKind::NotADirectory, "not a directory"))),
                Err(error) => {
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    fn cd_component_is_dir(&self, path: &Path) -> Result<bool, FlintError> {
        if path_is_unsafe(path) { return Err(unsafe_path_error(EffectKind::Read, path)); }
        let check = |p: &Path| {
            let identity = self.host.normalize_path(&p.to_string_lossy());
            self.host.authorize_runtime_read(&identity, path).map_err(|e| runtime_read_error(path,e))?;
            self.host.authorize_read_metadata(&identity, path).map_err(|e| runtime_read_error(path,e))
        };
        check(path)?;
        #[cfg(windows)]
        let file = open_windows_bound_handle(path, windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES, 0);
        #[cfg(target_os = "linux")]
        let file = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new().read(true).custom_flags(libc::O_PATH).open(path)
        };
        #[cfg(target_os = "macos")]
        let file = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new().read(true).custom_flags(libc::O_EVTONLY).open(path)
        };
        #[cfg(not(any(windows,target_os = "linux",target_os = "macos")))]
        let file = open_bound_handle(path,false);
        let file = file.map_err(|e| io_error("open cd component",path,e))?;
        let bound = bound_path_for_handle(&file).map_err(|e| io_error("resolve cd component",path,e))?;
        if path_is_unsafe(&bound) { return Err(unsafe_path_error(EffectKind::Read,&bound)); }
        check(&bound)?;
        file.metadata().map(|m|m.is_dir()).map_err(|e|io_error("inspect cd component",path,e))
    }

    fn outer_deadline(&self) -> Option<Instant> {
        *self
            .outer_deadline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The tightest `timeout N` deadline in force on the CURRENT execution
    /// branch. A concurrent pipeline sibling's scope lives on its own worker
    /// thread and is invisible here.
    pub(super) fn command_deadline(&self) -> Option<Instant> {
        let thread = std::thread::current().id();
        self.command_deadlines
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&thread)
            .and_then(|stack| stack.last().copied())
    }

    /// Give back time the script spent blocked on the user — a credential
    /// approval prompt — so the rest of the script keeps the foreground budget
    /// it had. Waiting for a person is not execution time. Only the harness
    /// budget moves; an explicit `timeout N` is the author's own limit.
    pub(super) fn exclude_user_wait(&self, waited: Duration) {
        if waited.is_zero() {
            return;
        }
        let mut slot = self
            .outer_deadline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(deadline) = slot.as_mut() {
            *deadline += waited;
        }
    }

    /// Enter one `timeout N` scope on the current execution branch. The new
    /// deadline is derived from the branch's current deadline in ONE step —
    /// `min(current, now + limit)` — and pushed, so there is never a window in
    /// which the branch is temporarily unbounded, and a nested `timeout` can
    /// only narrow. The returned guard pops the scope when it is dropped.
    pub(super) fn enter_command_deadline(&self, limit: Duration) -> CommandDeadlineScope<'_, 'h> {
        let thread = std::thread::current().id();
        let candidate = Instant::now() + limit;
        {
            let mut stacks = self
                .command_deadlines
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let stack = stacks.entry(thread).or_default();
            let effective = stack
                .last()
                .map_or(candidate, |current| (*current).min(candidate));
            stack.push(effective);
        }
        CommandDeadlineScope { io: self, thread }
    }

    /// `CommandDeadlineScope::drop` — pop this branch's scope. Keyed by the
    /// creating thread so unwinding on a worker cannot disturb a sibling.
    fn leave_command_deadline(&self, thread: ThreadId) {
        let mut stacks = self
            .command_deadlines
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(stack) = stacks.get_mut(&thread) {
            stack.pop();
            if stack.is_empty() {
                stacks.remove(&thread);
            }
        }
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
    /// It consults the active `timeout N` scope of the CURRENT execution branch
    /// plus the request-wide foreground budget. A concurrent pipeline sibling's
    /// `timeout` lives on its own worker thread and is never consulted here —
    /// a sibling can neither widen nor clear this branch's command deadline —
    /// while the foreground budget stays request-global for every sibling.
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

    /// A synchronous file matcher runs on one branch. Its command deadline
    /// stack cannot change until that matcher returns; the outer deadline
    /// can only be extended if one already exists. With no sink and neither
    /// deadline, per-line interrupt checks have nothing to observe.
    pub(super) fn has_active_interrupt_checks(&self) -> bool {
        self.output_sink.is_some()
            || self.command_deadline().is_some()
            || self.outer_deadline().is_some()
    }

    fn assert_within_deadline(&self) -> Result<(), FlintError> {
        if self.output_sink.as_ref().is_some_and(|sink| sink.cancelled()) {
            return Err(FlintError::runtime(FlintErrorCode::ExecutionFailed, "command cancelled"));
        }
        let command = self.command_deadline();
        let now = Instant::now();
        if command.is_some_and(|deadline| now >= deadline) {
            return Err(FlintError::runtime(
                FlintErrorCode::TimedOut,
                "command exceeded the requested limit",
            ));
        }
        if self.outer_deadline().is_some_and(|deadline| now >= deadline) {
            return Err(FlintError::runtime(
                FlintErrorCode::TimedOut,
                "command exceeded the default foreground limit",
            ));
        }
        Ok(())
    }

    fn check(&self, kind: EffectKind, path: &Path) -> Result<PathBuf, FlintError> {
        self.check_resolved(kind, path).map(|(path, _)| path)
    }

    fn check_resolved(&self, kind: EffectKind, path: &Path) -> Result<(PathBuf, String), FlintError> {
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
        Ok((target, target_identity))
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
        drop(effects);
        if self.enforce_runtime_read_scope && matches!(kind, EffectKind::Read | EffectKind::Cwd) {
            self.host
                .authorize_runtime_read(target_identity, target)
                .map_err(|error| runtime_read_error(target, error))?;
        }
        Ok(())
    }

    pub(super) fn native_launch_preparation(&self) -> NativeLaunchPreparation<'_, 'h> {
        #[cfg(windows)]
        {
            let targets = self.prepared_reads.lock().unwrap_or_else(|p| p.into_inner())
                .get(&std::thread::current().id()).map(|view| view.targets.clone()).unwrap_or_default();
            NativeLaunchPreparation {
                requests: targets.into_iter().filter(|d| d.needs_native_creation())
                    .map(|descriptor| BoundNativeCreateRequest { io: self, descriptor }).collect(),
                ..Default::default()
            }
        }
        #[cfg(not(windows))]
        { NativeLaunchPreparation::default() }
    }

    #[cfg(windows)]
    pub(super) fn cleanup_native_redirection(&self, target: &PreparedRedirectionWrite) -> Result<(), FlintError> {
        let descriptor = target.read_target(false);
        if descriptor.native_created().is_some() {
            self.host.cleanup_native_redirection(BoundNativeCleanupRequest { descriptor })?;
        }
        Ok(())
    }

    pub(super) fn enter_prepared_reads(&self, targets: Vec<PreparedReadTarget>, stdin_identity: Option<RedirectionInputIdentity>, stdout_identity: Option<String>, track_mutations: bool) -> PreparedReadScope<'_, 'h> {
        let thread = std::thread::current().id();
        let view = PreparedReadView { targets, stdin_identity, stdout_identity,
            completed_mutations: track_mutations.then(|| Arc::new(Mutex::new(Vec::new()))) };
        let previous = self.prepared_reads.lock().unwrap_or_else(|p| p.into_inner()).insert(thread, view);
        PreparedReadScope { io: self, thread, previous }
    }

    pub(super) fn detach_prepared_stdin(&self) -> Option<PreparedReadScope<'_, 'h>> {
        let thread = std::thread::current().id();
        let mut scopes = self.prepared_reads.lock().unwrap_or_else(|p| p.into_inner());
        let current = scopes.get(&thread)?;
        let view = PreparedReadView {
            targets: current.targets.clone(),
            stdin_identity: None,
            stdout_identity: current.stdout_identity.clone(),
            completed_mutations: current.completed_mutations.clone(),
        };
        let previous = scopes.insert(thread, view);
        Some(PreparedReadScope { io: self, thread, previous })
    }

    // Record actual successful broker mutations, never merely declared or
    // prepared effects. A later publication conflict must not hide a copy,
    // rename or deletion that has already completed during dispatch.
    fn record_command_mutation(&self, path: &Path) {
        let scopes = self.prepared_reads.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(paths) = scopes.get(&std::thread::current().id()).and_then(|view| view.completed_mutations.as_ref()) {
            let mut paths = paths.lock().unwrap_or_else(|p| p.into_inner());
            if !paths.iter().any(|p| p == path) { paths.push(path.to_path_buf()); }
        }
    }

    fn active_descriptor(&self, identity: &str) -> Option<PreparedReadTarget> {
        self.prepared_reads.lock().unwrap_or_else(|p| p.into_inner())
            .get(&std::thread::current().id())?
            .targets.iter().find(|target| target.disposition() != DescriptorDisposition::Detached &&
                target.location().identity == identity).cloned()
    }

    fn linked_descriptor_contains(&self, identity: &str) -> bool {
        self.prepared_reads.lock().unwrap_or_else(|p| p.into_inner())
            .get(&std::thread::current().id()).is_some_and(|view| view.targets.iter().any(|target|
                target.disposition() != DescriptorDisposition::Detached &&
                target.linked.as_ref().is_some_and(|group| group.names.iter().any(|entry| entry.identity == identity))))
    }

    fn prepared_read(&self, identity: &str) -> Option<PreparedReadTarget> {
        self.active_descriptor(identity).filter(PreparedReadTarget::projects_empty)
    }

    fn is_stdout_identity(&self, identity: &str) -> bool {
        self.prepared_reads.lock().unwrap_or_else(|p| p.into_inner())
            .get(&std::thread::current().id()).is_some_and(|view| {
                let Some(stdout) = view.stdout_identity.as_deref() else { return false; };
                view.targets.iter().find(|target| target.identity == stdout).map_or(stdout == identity, |target|
                    target.disposition() != DescriptorDisposition::Detached && target.location().identity == identity)
            })
    }

    /// The prepared descriptor retains regular-file provenance even though
    /// the executor materializes the bytes supplied to a builtin.
    pub(super) fn stdin_is_redirected(&self) -> bool {
        self.prepared_reads.lock().unwrap_or_else(|p| p.into_inner())
            .get(&std::thread::current().id()).is_some_and(|view| view.stdin_identity.is_some())
    }

    pub(super) fn stdin_is_stdout_alias(&self) -> bool {
        self.prepared_reads.lock().unwrap_or_else(|p| p.into_inner())
            .get(&std::thread::current().id()).is_some_and(|view| {
                let (Some(input), Some(stdout)) = (view.stdin_identity.as_ref(), view.stdout_identity.as_ref()) else { return false; };
                view.targets.iter().find(|target| &target.identity == stdout).is_some_and(|target| {
                    target.disposition() != DescriptorDisposition::Detached &&
                        match (&input.instance, &target.visible_instance()) {
                            (Some(a), Some(b)) => a == b,
                            (None, None) => input.identity == target.identity,
                            _ => false,
                        }
                })
            })
    }

    fn prepared_read_targets(&self) -> Vec<PreparedReadTarget> {
        self.prepared_reads.lock().unwrap_or_else(|p| p.into_inner())
            .get(&std::thread::current().id()).map(|view| view.targets.iter()
                .filter(|target| target.projects_empty()).cloned().collect()).unwrap_or_default()
    }

    // Only a physically authorized file handle can reach this function.
    // Match its instance as well as pathname so a replacement object cannot
    // inherit a previous object's prepared contents.
    fn command_read_from_bound(&self, requested: PathBuf, file: fs::File, bound: PathBuf, identity: String) -> Result<CommandReadEntry, FlintError> {
        let meta = file.metadata().map_err(|e| io_error("read metadata", &requested, e))?;
        let mut stdout_alias = self.is_stdout_identity(&identity);
        // The read effect has already been authorized on this specific
        // handle. Matching an object here supplies data state, not authority
        // to open another pathname.
        let mut projected = self.prepared_read(&identity);
        if meta.is_file() {
            let scopes = self.prepared_reads.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(view) = scopes.get(&std::thread::current().id()).filter(|view| !view.targets.is_empty()) {
                let instance = bound_directory_instance_identity(&file)
                    .map_err(|e| io_error("identify command-visible object", &requested, e))?;
                if projected.is_none() {
                    projected = view.targets.iter().find(|target| target.projects_empty() &&
                        (target.visible_instance().as_deref() == Some(instance.as_str()) ||
                        target.linked.as_ref().is_some_and(|group| group.names.iter().any(|name| name.identity == identity)))).cloned();
                }
                stdout_alias |= view.targets.iter().any(|target|
                    view.stdout_identity.as_deref() == Some(target.identity.as_str()) &&
                    target.disposition() == DescriptorDisposition::Pending &&
                    target.visible_instance().as_deref() == Some(instance.as_str()));
            }
        }
        let data = if let Some(target) = projected {
            let instance = bound_directory_instance_identity(&file)
                .map_err(|e| io_error("identify prepared read", &requested, e))?;
            if !meta.is_file() || target.visible_instance().as_deref() != Some(&instance) {
                return Err(FlintError::runtime(FlintErrorCode::IoDenied,
                    "prepared redirection read target changed before dispatch"));
            }
            CommandReadFile { file: None, metadata: FileMetadata::prepared(Some(meta), target.opened_at), stdout_alias }
        } else {
            CommandReadFile { file: Some(file), metadata: FileMetadata::physical(meta), stdout_alias }
        };
        Ok(CommandReadEntry { requested, bound, identity, data })
    }

    // Missing files can be projected only from an explicitly prepared
    // creation, after the original read checks and bound parent verification.
    // No read denial or different directory instance is converted into EOF.
    fn prepared_missing_read(&self, requested: PathBuf, parent: &fs::File, bound: PathBuf, identity: String, error: FlintError) -> Result<CommandReadEntry, FlintError> {
        if error.io_failure != Some(IoFailure::NotFound) { return Err(error); }
        if path_is_unsafe(&bound) { return Err(unsafe_path_error(EffectKind::Read, &bound)); }
        self.check_identity(EffectKind::Read, &bound, &identity)?;
        let Some(target) = self.prepared_read(&identity) else { return Err(error); };
        if target.visible_instance().is_some() { return Err(error); }
        let parent_instance = bound_directory_instance_identity(parent)
            .map_err(|e| io_error("identify prepared read parent", &requested, e))?;
        if parent_instance != target.parent_instance {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied,
                "prepared redirection read parent changed before dispatch"));
        }
        self.host.after_filesystem_authorized();
        let data = CommandReadFile { file: None, metadata: FileMetadata::prepared(None, target.opened_at), stdout_alias: self.is_stdout_identity(&identity) };
        Ok(CommandReadEntry { requested, bound, identity, data })
    }

    fn command_read_after_open(&self, path: &Path, opened: Result<(PathBuf, fs::File, PathBuf, String), FlintError>) -> Result<CommandReadEntry, FlintError> {
        match opened {
            Ok((requested, file, bound, identity)) => self.command_read_from_bound(requested, file, bound, identity),
            Err(error) => {
                if error.io_failure != Some(IoFailure::NotFound) || self.prepared_read_targets().is_empty() { return Err(error); }
                let (_, identity) = self.check_resolved(EffectKind::Read, path)?;
                if !self.prepared_read(&identity).is_some_and(|target| target.visible_instance().is_none()) { return Err(error); }
                let binding = self.bind_parent_target(EffectKind::Read, path)?;
                // Recheck absence relative to the newly verified parent.
                match open_read_bound_child_handle(&binding.parent, &binding.name) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound =>
                        self.prepared_missing_read(binding.requested, &binding.parent, binding.bound_target, binding.identity, error),
                    _ => Err(FlintError::runtime(FlintErrorCode::IoDenied,
                        "prepared redirection read target changed before dispatch")),
                }
            }
        }
    }

    fn command_read_entry(&self, path: &Path) -> Result<CommandReadEntry, FlintError> {
        self.command_read_after_open(path, self.open_verified_handle(EffectKind::Read, path, false))
    }

    fn command_bound_read_entry(&self, path: &Path) -> Result<CommandReadEntry, FlintError> {
        self.command_read_after_open(path, self.open_bound_read_entry(path))
    }

    fn command_tree_read_entry(&self, tree: &FlintBoundReadTree, relative: &Path) -> Result<CommandReadEntry, FlintError> {
        let requested = tree.logical_root.join(relative);
        self.check(EffectKind::Read, &requested)?;
        match tree.open_read(relative) {
            Ok(file) => {
                let bound = bound_path_for_handle(&file).map_err(|e| io_error("resolve bound read child", &requested, e))?;
                let identity = self.identity_of(&bound);
                self.check_identity(EffectKind::Read, &bound, &identity)?;
                self.command_read_from_bound(requested, file, bound, identity)
            }
            Err(error) if error.io_failure == Some(IoFailure::NotFound) && !self.prepared_read_targets().is_empty() => {
                let Some(parent_path) = relative.parent() else { return Err(error); };
                let Some(name) = relative.file_name() else { return Err(error); };
                let parent = tree.open_relative(parent_path)?;
                let bound_parent = bound_path_for_handle(&parent).map_err(|e| io_error("resolve bound read parent", &requested, e))?;
                let bound = bound_parent.join(name);
                let identity = self.identity_of(&bound);
                match open_read_bound_child_handle(&parent, name) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound =>
                        self.prepared_missing_read(requested, &parent, bound, identity, error),
                    _ => Err(FlintError::runtime(FlintErrorCode::IoDenied,
                        "prepared redirection tree read target changed before dispatch")),
                }
            }
            Err(error) => Err(error),
        }
    }

    // Expose prepared creations to an already admitted directory reader.
    // Directory instance and normal child metadata policy still apply.
    fn add_prepared_directory_entries(&self, file: &fs::File, requested: &Path, bound: &Path, entry_root: &Path, entries: &mut Vec<FlintDirEntry>) -> Result<(), FlintError> {
        let targets = self.prepared_read_targets();
        if targets.is_empty() { return Ok(()); }
        let parent_identity = bound_directory_instance_identity(file)
            .map_err(|e| io_error("identify prepared directory", requested, e))?;
        for target in targets {
            if target.visible_instance().is_some() || target.parent_instance != parent_identity { continue; }
            let Some(name) = target.bound_path.file_name() else { continue; };
            if entries.iter().any(|entry| entry.file_name() == name) { continue; }
            let child_bound = bound.join(name);
            let child_identity = self.identity_of(&child_bound);
            if child_identity != target.identity { continue; }
            let child = requested.join(name);
            match self.host.authorize_read_metadata(&child_identity, &child) {
                Ok(()) => {},
                Err(error) => return Err(runtime_read_error(&child, error)),
            }
            // A projected entry must still be absent from this exact parent.
            match open_read_bound_child_handle(file, name) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {},
                _ => continue,
            }
            entries.push(FlintDirEntry { path: entry_root.join(name), file_name: name.to_os_string(), is_dir: false, is_reparse: false, followable: true });
        }
        Ok(())
    }

    /// Refine a failed path open, never a successful operation or an
    /// authorization refusal. Windows ERROR_PATH_NOT_FOUND merges ENOENT
    /// and ENOTDIR. Resolve only the already admitted target's ancestry;
    /// no path effect is added, no contents or directory entries are read.
    fn path_open_error(&self, kind: EffectKind, action: &str, requested: &Path, error: io::Error) -> FlintError {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::ERROR_PATH_NOT_FOUND;
            if error.raw_os_error() == Some(ERROR_PATH_NOT_FOUND as i32) {
                match self.classify_missing_component(kind, requested) {
                    Ok(Some(failure)) => return io_error(action, requested, error).with_io_failure(failure),
                    Ok(None) => {
                        // The failing lookup is known, but the reason cannot
                        // be proven without metadata outside existing authority.
                        // Do not assert absence or let rm -f swallow ambiguity.
                        return io_error(action, requested, error).with_io_failure(IoFailure::Other);
                    }
                    Err(interruption) => return interruption,
                }
            }
        }
        #[cfg(not(windows))]
        let _ = kind;
        io_error(action, requested, error)
    }

    #[cfg(windows)]
    fn metadata_policy_admits(&self, logical: &Path, identity: &str) -> bool {
        self.host.authorize_runtime_read(identity, logical).is_ok()
            && self.host.authorize_read_metadata(identity, logical).is_ok()
    }

    #[cfg(windows)]
    fn classify_missing_component(&self, kind: EffectKind, requested: &Path) -> Result<Option<IoFailure>, FlintError> {
        // The target was checked before the failing open. Check it again
        // before this diagnostic-only lookup; a change cannot inherit a grant.
        self.check(kind, requested)?;
        let lexical_target = self.host.normalize_path(&requested.to_string_lossy());
        for prefix in requested.ancestors().skip(1) {
            self.assert_within_deadline()?;
            if prefix.as_os_str().is_empty() || path_is_unsafe(prefix) {
                return Ok(None);
            }
            let lexical = self.host.normalize_path(&prefix.to_string_lossy());
            // Do not inspect a prefix outside the original target ancestry,
            // including a lexical parent of a path containing dot segments.
            if !self.host.identity_within(&lexical_target, &lexical) {
                continue;
            }
            // This is a metadata-only path-resolution witness, not a new
            // Read effect. Both runtime and protected-path policy must admit
            // the component. Neither check asks for or consumes a grant.
            if !self.metadata_policy_admits(prefix, &lexical) {
                return Ok(None);
            }
            let file = match open_component_attributes(prefix) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return Ok(None),
            };
            let Ok(bound) = bound_path_for_handle(&file) else { return Ok(None); };
            if path_is_unsafe(&bound) { return Ok(None); }
            let identity = self.host.normalize_path(&bound.to_string_lossy());
            if !self.metadata_policy_admits(prefix, &identity) {
                return Ok(None);
            }
            // A reparse entry is not proof of the selected ancestor's type.
            // Bound metadata is consumed only after both identity checks.
            if bound_handle_is_reparse(&file).unwrap_or(true) {
                return Ok(None);
            }
            let Ok(suffix) = requested.strip_prefix(prefix) else { return Ok(None); };
            let bound_target = bound.join(suffix);
            if path_is_unsafe(&bound_target) { return Ok(None); }
            let target_identity = self.host.normalize_path(&bound_target.to_string_lossy());
            // Match the original target effect against the object selected by
            // this lookup; do not confer any authority on the prefix itself.
            self.check_identity(kind, requested, &target_identity)?;
            let Ok(metadata) = file.metadata() else { return Ok(None); };
            return Ok(Some(if metadata.is_dir() { IoFailure::NotFound } else { IoFailure::NotADirectory }));
        }
        Ok(None)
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
        self.open_verified_handle_after_check(kind, requested, write)
    }

    fn open_verified_handle_after_check(
        &self, kind: EffectKind, requested: PathBuf, write: bool,
    ) -> Result<(PathBuf, fs::File, PathBuf, String), FlintError> {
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
            .map_err(|error| self.path_open_error(kind, "open", requested, error))?;
        let bound_path = bound_path_for_handle(&file)
            .map_err(|error| io_error("resolve opened path", requested, error))?;
        if path_is_unsafe(&bound_path) {
            return Err(unsafe_path_error(kind, &bound_path));
        }
        Ok((file, bound_path))
    }

    fn bind_write_file(&self, path: &Path) -> Result<FlintBoundFile, FlintError> {
        let requested = self.check(EffectKind::Write, path)?;
        self.bind_write_file_checked(requested)
    }

    fn bind_write_file_checked(&self, requested: PathBuf) -> Result<FlintBoundFile, FlintError> {
        self.bind_write_target_checked(requested, false)
    }

    fn bind_write_target_checked(&self, requested: PathBuf, metadata_only: bool) -> Result<FlintBoundFile, FlintError> {
        self.assert_within_deadline()?;
        let binding = self.bind_parent_target_checked(EffectKind::Write, requested)?;
        let opened = if metadata_only {
            open_timestamp_bound_child_handle(&binding.parent, &binding.name)
        } else {
            open_write_bound_child_handle(&binding.parent, &binding.name)
        };
        match opened {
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
        self.bind_parent_target_checked(kind, requested)
    }

    fn bind_parent_target_checked(&self, kind: EffectKind, requested: PathBuf) -> Result<BoundParent, FlintError> {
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
            .map_err(|error| self.path_open_error(kind, "open parent", &requested, error))?;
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
                if !parent_file.metadata().map_err(|error| io_error("inspect bound parent", &requested, error))?.is_dir() {
                    return Err(io_error("open parent", &requested,
                        io::Error::new(io::ErrorKind::NotADirectory, "bound parent is not a directory"))
                        .at_mutation_operand(MutationOperand::BlockingAncestor(ancestor)));
                }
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

    /// Inspect the selected destination using its existing write authority.
    /// This does not grant read access to destination contents.
    pub(crate) fn copy_destination_is_directory(&self, path: &Path) -> Result<bool, FlintError> {
        let (requested, handle, bound, exists, _, _) = self.bind_target(EffectKind::Write, path)
            .map_err(|e| e.at_mutation_operand(MutationOperand::Destination))?;
        if !exists { return Ok(false); }
        self.host.authorize_read_metadata(&self.identity_of(&bound), &requested)
            .map_err(|e| runtime_read_error(&requested, e))?;
        handle.metadata().map(|m| m.is_dir())
            .map_err(|error| io_error("inspect copy destination", &requested, error))
    }

    fn read_entry_with_metadata(&self, mut entry: CommandReadEntry) -> Result<(Vec<u8>, FileMetadata), FlintError> {
        if !entry.data.metadata().is_file() {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied, "diff requires regular file operands"));
        }
        let mut bytes = Vec::new();
        entry.data.read_to_end(&mut bytes).map_err(|e| io_error("read", &entry.requested, e))?;
        Ok((bytes, entry.data.metadata))
    }

    pub(crate) fn read_with_metadata(&self, path: &Path) -> Result<(Vec<u8>, FileMetadata), FlintError> {
        self.read_entry_with_metadata(self.command_read_entry(path)?)
    }

    /// Bound directory traversal shares the broker's identity checks with
    /// recursive copy; never follow a reparse child or reopen the tree root.
    pub(crate) fn diff_tree_directory(&self, tree: &FlintBoundReadTree, relative: &Path) -> Result<Vec<FlintDirEntry>, FlintError> {
        let entries = self.read_copy_tree_directory(tree, relative)?;
        for entry in &entries {
            let requested = tree.logical_root.join(relative).join(entry.file_name());
            let physical = tree.bound_root().join(relative).join(entry.file_name());
            self.host.authorize_read_metadata(&self.host.normalize_path(&physical.to_string_lossy()), &requested)
                .map_err(|e| runtime_read_error(&requested, e))?;
        }
        Ok(entries)
    }

    pub(crate) fn diff_tree_file(&self, tree: &FlintBoundReadTree, relative: &Path) -> Result<(Vec<u8>, FileMetadata), FlintError> {
        self.read_entry_with_metadata(self.command_tree_read_entry(tree, relative)?)
    }

    pub fn read(&self, path: &Path) -> Result<Vec<u8>, FlintError> {
        let mut entry = self.command_read_entry(path)?;
        let mut bytes = Vec::new();
        entry.data.read_to_end(&mut bytes).map_err(|e| io_error("read", &entry.requested, e))?;
        Ok(bytes)
    }

    pub(super) fn read_redirection_input(&self, path: &Path) -> Result<(Vec<u8>, RedirectionInputIdentity), FlintError> {
        let (path, mut file, _, identity) = self.open_verified_handle(EffectKind::Read, path, false)?;
        let instance = bound_directory_instance_identity(&file)
            .map_err(|error| io_error("identify redirection input", &path, error))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|error| io_error("read", &path, error))?;
        Ok((bytes, RedirectionInputIdentity { identity, instance: Some(instance), _handle: Some(Arc::new(file)) }))
    }

    // A previously prepared output can create a missing leaf in the logical
    // redirection view. Read authorization remains independent of write.
    pub(super) fn redirection_read_identity(&self, path: &Path) -> Result<String, FlintError> {
        self.check_resolved(EffectKind::Read, path).map(|(_, identity)| identity)
    }

    #[cfg(test)]
    pub fn read_to_string(&self, path: &Path) -> Result<String, FlintError> {
        let bytes = self.read(path)?;
        String::from_utf8(bytes).map_err(|error| {
            io_error(
                "read text",
                path,
                io::Error::new(io::ErrorKind::InvalidData, error),
            )
        })
    }

    /// Authorized handle for streaming reads. Recursive search must not hold a
    /// whole file in memory to look at one line of it, and a file being too
    /// large to slurp is not a reason to leave it unsearched.
    pub fn open_read(&self, path: &Path) -> Result<CommandReadFile, FlintError> {
        self.command_read_entry(path).map(|entry| entry.data)
    }

    pub(crate) fn open_physical_read(&self, path: &Path) -> Result<fs::File, FlintError> {
        let (_, file, _, _) = self.open_verified_handle(EffectKind::Read, path, false)?;
        Ok(file)
    }

    pub(super) fn read_physical_to_string(&self, path: &Path) -> Result<String, FlintError> {
        let mut file = self.open_physical_read(path)?;
        let mut text = String::new();
        file.read_to_string(&mut text).map_err(|error| io_error("read text", path, error))?;
        Ok(text)
    }

    /// Use the enumerated parent rather than reopening the full child path.
    /// The original pre-open gate and the independent bound-object gate
    /// both remain. If the parent/entry changed, relative access is not
    /// supported, or a reparse point is encountered, use the legacy path.
    fn open_search_entry(&self, path: &Path, parent: Option<(&fs::File, &OsStr)>) -> Result<(PathBuf, fs::File, PathBuf, String), FlintError> {
        let Some((parent, name)) = parent else {
            return self.open_verified_handle(EffectKind::Read, path, false);
        };
        let (requested, expected_identity) = self.check_resolved(EffectKind::Read, path)?;
        let relative = (|| -> Option<(fs::File, PathBuf, String)> {
            let file = open_search_bound_child_handle(parent, name).ok()?;
            if bound_handle_is_reparse(&file).ok()? { return None; }
            let bound = bound_path_for_handle(&file).ok()?;
            if path_is_unsafe(&bound) { return None; }
            // This is the OS-reported name of the actual opened handle.
            // Normalize it without another pathname lookup. A differing
            // name means the retained parent no longer describes the
            // requested path; retry using the established absolute broker.
            let identity = self.host.normalize_path(&bound.to_string_lossy());
            if identity != expected_identity { return None; }
            Some((file, bound, identity))
        })();
        let Some((file, bound, identity)) = relative else {
            return self.open_verified_handle_after_check(EffectKind::Read, requested, false);
        };
        self.check_identity(EffectKind::Read, &bound, &identity)?;
        self.host.after_filesystem_authorized();
        Ok((requested, file, bound, identity))
    }

    pub(super) fn open_search_file(&self, path: &Path, parent: Option<(&fs::File, &OsStr)>) -> Result<CommandReadFile, FlintError> {
        self.command_read_after_open(path, self.open_search_entry(path, parent)).map(|entry| entry.data)
    }

    pub(super) fn open_search_directory(&self, path: &Path, parent: Option<(&fs::File, &OsStr)>) -> Result<(Arc<fs::File>, Vec<FlintDirEntry>), FlintError> {
        let (requested, file, bound, identity) = self.open_search_entry(path, parent)?;
        let mut entries = self.enumerate_verified_directory(&file, &requested, &identity)?;
        self.add_prepared_directory_entries(&file, &requested, &bound, &requested, &mut entries)?;
        Ok((Arc::new(file), entries))
    }

    /// Bind one recursively-authorized read tree to the physical directory
    /// instance selected by the OS. Descendant access through the returned
    /// capability never reopens the root pathname and never follows reparse
    /// entries.
    pub(crate) fn bind_read_tree(&self, path: &Path) -> Result<FlintBoundReadTree, FlintError> {
        // Volume roots have no parent/name; their verified handle is already the tree anchor.
        let (requested, file, bound_path, _) = if path.is_absolute() && path.parent().is_none() {
            self.open_verified_handle(EffectKind::Read, path, false)?
        } else {
            self.open_bound_read_entry(path)?
        };
        bound_read_tree_from_parts(requested, file, bound_path)
    }

    fn open_bound_read_entry(
        &self,
        path: &Path,
    ) -> Result<(PathBuf, fs::File, PathBuf, String), FlintError> {
        let requested = self.check(EffectKind::Read, path)?;
        let parent_path = requested.parent().ok_or_else(|| {
            FlintError::runtime(
                FlintErrorCode::IoDenied,
                format!("FlintIo rejected a path without a parent: {}", requested.display()),
            )
        })?;
        let name = requested.file_name().ok_or_else(|| {
            FlintError::runtime(
                FlintErrorCode::IoDenied,
                format!("FlintIo rejected a path without a filename: {}", requested.display()),
            )
        })?;
        let parent = open_bound_handle(parent_path, false)
            .map_err(|error| self.path_open_error(EffectKind::Read, "open parent", &requested, error))?;
        if !parent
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
        let bound_parent = bound_path_for_handle(&parent)
            .map_err(|error| io_error("resolve opened parent", &requested, error))?;
        let bound_target = bound_parent.join(name);
        if path_is_unsafe(&bound_target) {
            return Err(unsafe_path_error(EffectKind::Read, &bound_target));
        }
        #[cfg(unix)]
        if bound_child_metadata(&parent, name)
            .map_err(|error| io_error("inspect read entry", &requested, error))?
            .file_type()
            .is_symlink()
        {
            return Err(unsafe_path_error(EffectKind::Read, &requested));
        }
        let file = open_read_bound_child_handle(&parent, name).map_err(|error| {
            if is_reparse_open_error(&error) {
                unsafe_path_error(EffectKind::Read, &requested)
            } else {
                io_error("open read entry", &requested, error)
            }
        })?;
        if bound_handle_is_reparse(&file)
            .map_err(|error| io_error("inspect read entry", &requested, error))?
        {
            return Err(unsafe_path_error(EffectKind::Read, &requested));
        }
        let bound_path = bound_path_for_handle(&file)
            .map_err(|error| io_error("resolve opened path", &requested, error))?;
        if path_is_unsafe(&bound_path) {
            return Err(unsafe_path_error(EffectKind::Read, &bound_path));
        }
        let identity = self.identity_of(&bound_path);
        self.check_identity(EffectKind::Read, &bound_path, &identity)?;
        self.host.after_filesystem_authorized();
        Ok((requested, file, bound_path, identity))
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
        let (requested, file, parent_bound, parent_identity) =
            self.open_verified_handle(EffectKind::Read, path, false)?;
        let mut entries = self.enumerate_verified_directory(&file, &requested, &parent_identity)?;
        self.add_prepared_directory_entries(&file, &requested, &parent_bound, &requested, &mut entries)?;
        Ok(entries)
    }

    fn enumerate_verified_directory(&self, file: &fs::File, requested: &Path, parent_identity: &str) -> Result<Vec<FlintDirEntry>, FlintError> {
        let mut entries = read_directory_from_handle(file, requested)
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
            entry.followable = open_bound_child_following_reparse(file, &entry.file_name)
                .ok()
                .and_then(|handle| bound_path_for_handle(&handle).ok())
                .is_some_and(|bound_path| {
                    !path_is_unsafe(&bound_path)
                        && self
                            .host
                            .identity_within(&self.identity_of(&bound_path), parent_identity)
                });
        }
        Ok(entries)
    }

    /// Volume metadata, not a file read or write. Admit the target through
    /// the same bound-object read check used by metadata/canonicalize.
    /// The host's volume query remains path based; use the resolved target,
    /// not the caller's unverified spelling.
    pub fn disk_space(&self,path:&Path)->Result<(u64,u64),FlintError>{
        let (_,file,bound,_)=self.open_verified_handle(EffectKind::Read,path,false)?;
        let metadata=file.metadata().map_err(|e|io_error("read volume target metadata",path,e))?;
        let directory=if metadata.is_dir(){bound.as_path()}else{bound.parent().unwrap_or(&bound)};
        self.host.disk_space(directory).map_err(|reason|FlintError::runtime(
            FlintErrorCode::ExecutionFailed,format!("df: {reason}")))
    }

    /// Find's explicit starting operand uses no-follow semantics for the
    /// terminal entry. Keep the existing canonical read authorization and
    /// additionally check metadata policy for both spellings of the link.
    /// Never grant authority to a link target or read through a link here.
    pub(super) fn find_root_is_reparse(&self, path: &Path) -> Result<bool, FlintError> {
        let requested = self.check(EffectKind::Read, path)?;
        let raw = requested.to_string_lossy();
        // A trailing separator or terminal dot component explicitly asks the
        // OS for directory resolution, not the terminal link object.
        if requested.file_name().is_none() || raw.ends_with(['/', '\\']) ||
            raw.ends_with("/.") || raw.ends_with("\\.") ||
            raw.ends_with("/..") || raw.ends_with("\\..") {
            return Ok(false);
        }
        let logical = self.host.normalize_path(&requested.to_string_lossy());
        self.host.authorize_read_metadata(&logical, &requested)
            .map_err(|e| runtime_read_error(&requested,e))?;
        #[cfg(windows)]
        {
            // An explicit file operand does not imply permission to list
            // its parent. Open only terminal attributes, no-follow; verify
            // the actual selected identity and protected metadata overlay.
            let handle = match open_component_attributes(&requested) {
                Ok(handle) => handle,
                Err(error) if matches!(error.kind(),io::ErrorKind::NotFound|io::ErrorKind::NotADirectory) => return Ok(false),
                Err(error) if error.kind()==io::ErrorKind::PermissionDenied => {
                    // The existing metadata fallback admits only an exact,
                    // non-reparse directory record. Never fall through to
                    // a potentially followed link on an ambiguous denial.
                    if self.stat_bound_entry(&requested)?.is_some() { return Ok(false); }
                    return Err(io_error("inspect find operand",&requested,error));
                }
                Err(error) => return Err(self.path_open_error(EffectKind::Read,"inspect find operand",&requested,error)),
            };
            let actual = bound_path_for_handle(&handle)
                .map_err(|e| io_error("resolve find operand",&requested,e))?;
            if path_is_unsafe(&actual) { return Err(unsafe_path_error(EffectKind::Read,&actual)); }
            let identity=self.identity_of(&actual);
            self.check_identity(EffectKind::Read,&actual,&identity)?;
            self.host.authorize_read_metadata(&self.host.normalize_path(&actual.to_string_lossy()),&requested)
                .map_err(|e| runtime_read_error(&requested,e))?;
            self.host.authorize_read_metadata(&identity,&requested)
                .map_err(|e| runtime_read_error(&requested,e))?;
            bound_handle_is_reparse(&handle)
                .map_err(|e| io_error("inspect find operand",&requested,e))
        }
        #[cfg(unix)]
        {
            let binding=match self.bind_parent_target_checked(EffectKind::Read,requested) {
                Ok(binding)=>binding,
                Err(error) if error.code==FlintErrorCode::ExecutionFailed &&
                    matches!(error.io_failure,Some(IoFailure::NotFound|IoFailure::NotADirectory))=>return Ok(false),
                Err(error)=>return Err(error),
            };
            let expected=self.host.normalize_path(&binding.bound_target.to_string_lossy());
            self.host.authorize_read_metadata(&expected,&binding.requested)
                .map_err(|e| runtime_read_error(&binding.requested,e))?;
            match bound_child_metadata(&binding.parent,&binding.name) {
                Ok(metadata)=>Ok(metadata.file_type().is_symlink()),
                Err(error) if error.kind()==io::ErrorKind::NotFound=>Ok(false),
                Err(error)=>Err(io_error("inspect find operand",&binding.requested,error)),
            }
        }
        #[cfg(not(any(unix,windows)))]
        { Ok(false) }
    }

    pub fn metadata(&self, path: &Path) -> Result<FileMetadata, FlintError> {
        self.command_read_entry(path).map(|entry| entry.data.metadata)
    }

    /// Stat consumers do not need a readable data stream. Keep the ordinary
    /// authorized, projected handle path first. On Windows only, if the OS
    /// refuses the data handle, a permitted parent may still supply the
    /// exact named entry's metadata. This never supplies bytes or enumeration.
    pub(crate) fn metadata_for_stat(&self, path: &Path) -> Result<FileMetadata, FlintError> {
        match self.metadata(path) {
            #[cfg(windows)]
            Err(error) if error.code == FlintErrorCode::ExecutionFailed
                && error.io_failure == Some(IoFailure::PermissionDenied) => {
                if let Some(metadata) = self.stat_bound_entry(path)? { Ok(metadata) } else { Err(error) }
            }
            result => result,
        }
    }

    #[cfg(windows)]
    fn stat_bound_entry(&self, path: &Path) -> Result<Option<FileMetadata>, FlintError> {
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        let requested = self.check(EffectKind::Read, path)?;
        // Do not replace the descriptor-local projected metadata contract
        // with a physical-directory snapshot.
        if !self.prepared_read_targets().is_empty() { return Ok(None); }
        let Some(parent) = requested.parent() else { return Ok(None); };
        let Some(name) = requested.file_name() else { return Ok(None); };
        if path_is_unsafe(parent) || !self.metadata_policy_admits(parent, &self.host.normalize_path(&parent.to_string_lossy())) {
            return Ok(None);
        }
        let Ok(directory) = open_windows_bound_handle(parent, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES, FILE_FLAG_OPEN_REPARSE_POINT) else {
            return Ok(None);
        };
        let Ok(bound) = bound_path_for_handle(&directory) else { return Ok(None); };
        if path_is_unsafe(&bound) || !self.metadata_policy_admits(parent, &self.host.normalize_path(&bound.to_string_lossy()))
            || bound_handle_is_reparse(&directory).unwrap_or(true) {
            return Ok(None);
        }
        let bound_target = bound.join(name);
        if path_is_unsafe(&bound_target) { return Ok(None); }
        let expected = self.host.normalize_path(&bound_target.to_string_lossy());
        self.check_identity(EffectKind::Read, &bound_target, &expected)?;
        self.host.authorize_read_metadata(&expected, &requested).map_err(|e| runtime_read_error(&requested, e))?;
        self.host.after_filesystem_authorized();
        let Ok(Some((actual_name, record))) = query_bound_directory_entry(&directory, name) else { return Ok(None); };
        let actual_path = bound.join(actual_name);
        if path_is_unsafe(&actual_path) { return Ok(None); }
        let actual_identity = self.host.normalize_path(&actual_path.to_string_lossy());
        // An exact-entry query must not confer access to a differently named
        // entry, DOS wildcard result or a reparse-selected destination.
        if actual_identity != expected { return Ok(None); }
        self.check_identity(EffectKind::Read, &actual_path, &actual_identity)?;
        self.host.authorize_read_metadata(&actual_identity, &requested).map_err(|e| runtime_read_error(&requested, e))?;
        if !record.is_dir && requested.to_string_lossy().ends_with(['\\', '/']) {
            return Err(io_error("stat", &requested, io::Error::new(io::ErrorKind::NotADirectory, "trailing directory separator")));
        }
        Ok(Some(FileMetadata { physical: None, prepared_at: None, directory_record: Some(record) }))
    }

    /// Set a file's modification and access times. A metadata WRITE on the
    /// operand: authorized exactly like writing its bytes, through the same
    /// check. `touch -t` is the only caller.
    pub fn set_file_times(&self, path: &Path, stamp: std::time::SystemTime) -> Result<(), FlintError> {
        let (requested, identity) = self.check_resolved(EffectKind::Write, path)?;
        let entry = write_entry(&identity);
        let logical_path = requested.clone();
        self.host.commit_write_bound(BoundWriteRequest {
            identity, entry, expected_epoch: None, require_single_link: false,
            #[cfg(windows)]
            native_created: None,
            bind: Box::new(|| self.bind_write_target_checked(requested, true)
                .map_err(|e| e.at_mutation_operand(MutationOperand::Target))),
            intent: BoundWriteIntent { timestamp: Some(stamp), truncate: false, emissions: Vec::new() },
        })?;
        self.record_command_mutation(&logical_path);
        Ok(())
    }

    pub fn canonicalize(&self, path: &Path) -> Result<PathBuf, FlintError> {
        self.command_read_entry(path).map(|entry| entry.bound)
    }

    pub fn exists(&self, path: &Path) -> Result<bool, FlintError> {
        match self.open_verified_handle(EffectKind::Read, path, false) {
            Ok(_) => Ok(true),
            Err(error) if error.code == FlintErrorCode::IoDenied => Err(error),
            Err(_) => Ok(false),
        }
    }

    /// Inspect an extraction target through the authorized bound-parent path.
    /// `Some(true)` is a directory, `Some(false)` a regular file, and `None`
    /// does not yet exist. Reparse traversal and objects outside the granted
    /// write tree are refused by `bind_write_file` before this returns.
    pub(crate) fn extraction_target_kind(&self, path: &Path) -> Result<Option<bool>, FlintError> {
        let (_requested, bound, _bound_path, existed, _parent_existed, _missing) =
            self.bind_target(EffectKind::Write, path)?;
        if !existed { return Ok(None); }
        bound.metadata()
            .map(|metadata| Some(metadata.is_dir()))
            .map_err(|error| io_error("inspect extraction target", path, error))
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

    pub(super) fn prepare_redirection_write(&self, path: &Path) -> Result<PreparedRedirectionWrite, FlintError> {
        let (requested, identity) = self.check_resolved(EffectKind::Write, path)?;
        let entry = write_entry(&identity);
        let mut state = entry.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let target = self.bind_write_file_checked(requested)?;
        if target.identity() != identity {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied,
                "prepared redirection destination changed before preparation"));
        }
        if target.is_directory() {
            return Err(io_error("open redirection target", path,
                io::Error::new(io::ErrorKind::IsADirectory, "redirection target is a directory")));
        }
        self.host.preview_bound_write(target.identity(), target.logical_path())
            .map_err(|error| {
                let mut error = io_error("write", target.logical_path(), error);
                error.io_failure = None;
                error
            })?;
        let observed = target.write_object_witness()
            .map_err(|e| io_error("identify redirection target", path, e))?;
        state.observe(observed.clone());
        let epoch = state.epoch;
        drop(state);
        let linked = LinkedRedirection::prepare(self.host, &target)?;
        Ok(PreparedRedirectionWrite {
            path: target.logical_path().to_path_buf(),
            identity,
            existed: target.existed(),
            bound_path: target.bound_path().to_path_buf(),
            parent_instance: observed.parent,
            file_instance: observed.file,
            opened_at: std::time::SystemTime::now(),
            entry,
            epoch,
            lifecycle: Arc::new(Mutex::new(DescriptorLifecycle {
                disposition: DescriptorDisposition::Pending,
                witness: Some(target),
                relocated: None,
                #[cfg(windows)]
                native_created: None,
            })),
            linked,
        })
    }

    #[cfg(test)]
    pub(super) fn publish_redirection_write(
        &self,
        prepared: PreparedRedirectionWrite,
        truncate: bool,
        emissions: Vec<(usize, bool, Vec<u8>)>,
    ) -> Result<(), FlintError> {
        self.publish_descriptor(&prepared.read_target(truncate), emissions).map(|_| ())
    }

    // Preserve descriptor offsets until the current object is bound inside
    // the serialized host transaction; authorization is consumed only there.
    pub(super) fn publish_redirection_write_recorded(&self, prepared: &PreparedRedirectionWrite,
        truncate: bool, emissions: Vec<(usize, bool, Vec<u8>)>) -> Result<Vec<PathBuf>, FlintError> {
        self.publish_descriptor(&prepared.read_target(truncate), emissions)
    }

    fn publish_descriptor(&self, descriptor: &PreparedReadTarget,
        emissions: Vec<(usize, bool, Vec<u8>)>) -> Result<Vec<PathBuf>, FlintError> {
        let truncate = match descriptor.disposition() {
            DescriptorDisposition::Detached => return Ok(Vec::new()),
            DescriptorDisposition::Materialized if emissions.iter().all(|(_, _, bytes)| bytes.is_empty()) => return Ok(Vec::new()),
            DescriptorDisposition::Materialized => false,
            DescriptorDisposition::Pending => descriptor.truncate,
        };
        self.commit_descriptor_intent(descriptor, BoundWriteIntent { timestamp: None, truncate, emissions })?;
        Ok(descriptor.linked.as_ref().map_or_else(|| vec![descriptor.location().path], |group| group.paths()))
    }

    fn commit_descriptor_intent(&self, descriptor: &PreparedReadTarget, intent: BoundWriteIntent) -> Result<(), FlintError> {
        if let Some(group) = descriptor.linked.as_ref() {
            self.host.commit_linked_redirection(BoundLinkedWriteRequest {
                host: self.host, group: group.clone(), intent,
            })?;
            descriptor.transition(DescriptorDisposition::Materialized);
            return Ok(());
        }
        let location = descriptor.location();
        let request = BoundWriteRequest {
            identity: location.identity.clone(), entry: location.entry.clone(), expected_epoch: Some(location.epoch),
            require_single_link: true,
            #[cfg(windows)]
            native_created: descriptor.native_created(),
            bind: Box::new(|| {
                let target = self.bind_write_file(&location.path)?;
                if target.is_directory() {
                    return Err(FlintError::runtime(FlintErrorCode::IoDenied,
                        "prepared redirection destination became a directory"));
                }
                Ok(target)
            }),
            intent,
        };
        self.host.commit_write_bound(request)?;
        descriptor.transition(DescriptorDisposition::Materialized);
        Ok(())
    }

    pub fn write(&self, path: &Path, bytes: &[u8], append: bool) -> Result<(), FlintError> {
        self.write_inner(path, bytes, append, false)
    }

    pub(super) fn write_transfer(&self, path: &Path, bytes: &[u8]) -> Result<(), FlintError> {
        self.write_inner(path, bytes, false, true)
    }

    fn write_inner(&self, path: &Path, bytes: &[u8], append: bool, transfer: bool) -> Result<(), FlintError> {
        let (requested, identity) = self.check_resolved(EffectKind::Write, path)?;
        let entry = write_entry(&identity);
        let logical_path = requested.clone();
        self.host.commit_write_bound(BoundWriteRequest {
            identity, entry, expected_epoch: None,
            require_single_link: false,
            #[cfg(windows)]
            native_created: None,
            bind: Box::new(|| self.bind_write_file_checked(requested).map_err(|error|
                if transfer { error.at_mutation_operand(MutationOperand::Target) } else { error })),
            intent: BoundWriteIntent { timestamp: None, truncate: !append, emissions: vec![(0, append, bytes.to_vec())] },
        })?;
        self.record_command_mutation(&logical_path);
        Ok(())
    }

    /// Write a Flint-owned runtime file without routing it through the host's
    /// workspace mutation broker. The caller must derive the target from
    /// Flint-owned configuration, never command input. Handle binding and the
    /// normal Flint path authorization still apply.
    pub(super) fn write_runtime_owned(&self, path: &Path, bytes: &[u8]) -> Result<(), FlintError> {
        let mut target = self.bind_write_file(path)?;
        let requested = target.logical_path().to_path_buf();
        target
            .replace_contents(bytes)
            .map_err(|error| io_error("write runtime file", &requested, error))
    }

    pub fn create_dir(&self, path: &Path) -> Result<(), FlintError> {
        let (requested, parent, _bound_path, existed, parent_existed, missing) =
            self.bind_target(EffectKind::Write, path)
                .map_err(|e| e.at_mutation_operand(MutationOperand::Target))?;
        if existed {
            return Err(io_error(
                "create directory",
                &requested,
                io::Error::new(io::ErrorKind::AlreadyExists, "directory already exists"),
            ).at_mutation_operand(MutationOperand::Target));
        }
        if !parent_existed || missing.len() != 1 {
            return Err(io_error(
                "create directory",
                &requested,
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "parent directory does not exist",
                ),
            ).at_mutation_operand(MutationOperand::Target));
        }
        create_directory_child(&parent, &missing[0])
            .map_err(|error| io_error("create directory", &requested, error))?;
        self.record_command_mutation(&requested);
        Ok(())
    }

    fn ensure_copy_directory(
        &self,
        path: &Path,
        created: &mut Vec<PathBuf>,
    ) -> Result<(), FlintError> {
        let (requested, parent, bound_path, existed, parent_existed, missing) =
            self.bind_target(EffectKind::Write, path)
                .map_err(|e| e.at_mutation_operand(MutationOperand::DirectoryDestination))?;
        if existed {
            if parent.metadata().map_err(|e| io_error("inspect copy directory", &requested,e))?.is_dir() {
                return Ok(());
            }
            return Err(io_error("copy directory", &requested,
                io::Error::new(io::ErrorKind::AlreadyExists,"directory destination is a regular file"))
                .at_mutation_operand(MutationOperand::DirectoryDestination));
        }
        if !parent_existed || missing.len()!=1 {
            return Err(io_error("copy directory", &requested,
                io::Error::new(io::ErrorKind::NotFound,"parent directory does not exist"))
                .at_mutation_operand(MutationOperand::DirectoryDestination));
        }
        create_directory_child(&parent,&missing[0])
            .map_err(|e| io_error("create copy directory",&requested,e))?;
        self.record_command_mutation(&requested);
        created.push(bound_path);
        Ok(())
    }

    pub fn create_dir_all(&self, path: &Path) -> Result<(), FlintError> {
        let (requested, parent, _bound_path, existed, _parent_existed, missing) =
            self.bind_target(EffectKind::Write, path)
                .map_err(|e| e.at_mutation_operand(MutationOperand::Target))?;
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
            ).at_mutation_operand(MutationOperand::Target));
        }
        let mut current = parent;
        let mut logical = requested.clone();
        for _ in &missing { logical.pop(); }
        for name in missing.iter().rev() {
            current = create_directory_child(&current, name)
                .map_err(|error| io_error("create directory", &requested, error))?;
            logical.push(name);
            self.record_command_mutation(&logical);
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn remove(&self, path: &Path, recursive: bool) -> Result<(), FlintError> {
        self.remove_inner(path,recursive,false)
    }

    pub(super) fn remove_command(&self,path:&Path,recursive:bool)->Result<(),FlintError>{
        self.remove_inner(path,recursive,true)
    }

    fn remove_inner(&self, path: &Path, recursive: bool, shell_rm: bool) -> Result<(), FlintError> {
        let mut target = self.bind_delete_file(path)
            .map_err(|e| if shell_rm { e.at_mutation_operand(MutationOperand::Target) } else { e })?;
        let requested = target.logical_path().to_path_buf();
        if shell_rm && target.existed() {
            if path.to_string_lossy().ends_with(['/', '\\']) && !target.is_directory() {
                return Err(io_error("remove",&requested,io::Error::new(io::ErrorKind::NotADirectory,"trailing separator requires a directory"))
                    .at_mutation_operand(MutationOperand::Target));
            }
            if target.is_directory() && !recursive {
                return Err(io_error("remove",&requested,io::Error::new(io::ErrorKind::IsADirectory,"nonrecursive rm cannot remove a directory"))
                    .at_mutation_operand(MutationOperand::Target));
            }
        }
        if self.linked_descriptor_contains(target.identity()) {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied,
                "overlapping removal of an open hard-link descriptor requires object namespace transition"));
        }
        let descriptor = self.active_descriptor(target.identity());
        if let Some(descriptor) = &descriptor {
            descriptor.verify_witness(&target)?;
            if !target.existed() && descriptor.projects_empty() {
                self.host.authorize_bound_path(target.identity(), &requested, "delete")
                    .map_err(|e| io_error("authorize projected deletion", &requested, e))?;
                descriptor.transition(DescriptorDisposition::Detached);
                return Ok(());
            }
        }
        let result = if recursive {
            self.host.commit_remove_tree_bound(&mut target)
        } else {
            self.host.commit_remove_bound(&mut target)
        };
        result.map_err(|error| {
            let missing = !target.existed() && error.kind() == io::ErrorKind::NotFound;
            let error = io_error("remove", &requested, error);
            if shell_rm && missing { error.at_mutation_operand(MutationOperand::Target) } else { error }
        })?;
        drop(target);
        if let Some(descriptor) = descriptor { descriptor.transition(DescriptorDisposition::Detached); }
        self.record_command_mutation(&requested);
        Ok(())
    }

    /// Remove one Flint-owned runtime file while retaining Flint's bound-path
    /// checks. This intentionally bypasses the host workspace mutation broker
    /// for runtime files such as generated command shims.
    pub(super) fn remove_runtime_owned(&self, path: &Path) -> Result<(), FlintError> {
        let mut target = self.bind_delete_file(path)?;
        let requested = target.logical_path().to_path_buf();
        target
            .remove_bound()
            .map_err(|error| io_error("remove runtime file", &requested, error))
    }

    pub fn copy_recursive(&self, from: &Path, to: &Path) -> Result<(), FlintError> {
        let source = self.command_bound_read_entry(from)
            .map_err(|e| e.at_mutation_operand(MutationOperand::Source))?;
        if !source.data.metadata().is_dir() {
            if !source.data.metadata().is_file() {
                return Err(FlintError::runtime(
                    FlintErrorCode::IoDenied,
                    "cp refuses a non-regular source file",
                ));
            }
            self.copy_bound_file_to_path(source, to)?;
            return Ok(());
        }

        let tree = bound_read_tree_from_parts(source.requested, source.data.file.expect("verified physical directory"), source.bound)?;
        let mut entries = Vec::new();
        collect_copy_tree(self, &tree, Path::new(""), &mut entries)?;

        let (_, destination_anchor, _, existed, _, _) =
            self.bind_target(EffectKind::Write, to)
                .map_err(|e| e.at_mutation_operand(MutationOperand::Destination))?;
        let anchor_path = bound_path_for_handle(&destination_anchor)
            .map_err(|error| io_error("resolve copy destination", to, error))?;
        let anchor_identity = self.identity_of(&anchor_path);
        let source_root_identity = self.identity_of(tree.bound_root());
        if existed && anchor_identity == source_root_identity {
            return Err(FlintError::runtime(FlintErrorCode::ExecutionFailed,"cp source and destination are the same directory")
                .with_io_failure(IoFailure::SameFile).at_mutation_operand(MutationOperand::Destination));
        }
        if self
            .host
            .identity_within(&anchor_identity, &source_root_identity)
            || (existed && path_is_same_or_descendant(&anchor_path, tree.bound_root()))
            || path_is_same_or_descendant(to, tree.bound_root())
        {
            return Err(FlintError::runtime(
                FlintErrorCode::IoDenied,
                "cp refuses a destination inside its source tree",
            ));
        }
        for entry in &entries {
            let (relative, _) = entry.parts();
            let target = to.join(relative);
            if path_is_same_or_descendant(&target, tree.bound_root()) {
                return Err(FlintError::runtime(
                    FlintErrorCode::IoDenied,
                    "cp refuses a destination that overlaps its source tree",
                ));
            }
        }

        let mut changed = Vec::new();
        let result = (|| {
            self.ensure_copy_directory(to, &mut changed)?;
            for entry in &entries {
                let (relative, is_directory) = entry.parts();
                let target = to.join(relative);
                if is_directory {
                    self.ensure_copy_directory(&target, &mut changed)?;
                } else {
                    self.copy_read_tree_file(&tree, relative, &target)?;
                    changed.push(target);
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            return Err(partial_copy_error(error, changed));
        }
        Ok(())
    }

    fn read_copy_tree_directory(
        &self,
        tree: &FlintBoundReadTree,
        relative: &Path,
    ) -> Result<Vec<FlintDirEntry>, FlintError> {
        let requested = tree.logical_root.join(relative);
        self.check(EffectKind::Read, &requested)?;
        let directory = tree.open_relative(relative)?;
        let bound_path = bound_path_for_handle(&directory)
            .map_err(|error| io_error("resolve copy directory", &requested, error))?;
        let identity = self.identity_of(&bound_path);
        self.check_identity(EffectKind::Read, &bound_path, &identity)?;
        if !directory
            .metadata()
            .map_err(|error| io_error("inspect copy directory", &requested, error))?
            .is_dir()
        {
            return Err(FlintError::runtime(
                FlintErrorCode::IoDenied,
                "cp source tree changed during traversal",
            ));
        }
        let mut entries = read_directory_from_handle(&directory, relative)
            .map_err(|error| io_error("read copy directory", &requested, error))?;
        self.add_prepared_directory_entries(&directory, &requested, &bound_path, relative, &mut entries)?;
        for entry in &mut entries {
            if entry.is_reparse {
                entry.followable = false;
            }
        }
        Ok(entries)
    }

    fn read_copy_tree_metadata(
        &self,
        tree: &FlintBoundReadTree,
        relative: &Path,
    ) -> Result<FileMetadata, FlintError> {
        self.command_tree_read_entry(tree, relative).map(|entry| entry.data.metadata)
    }

    fn copy_read_tree_file(
        &self,
        tree: &FlintBoundReadTree,
        relative: &Path,
        to: &Path,
    ) -> Result<u64, FlintError> {
        let source = self.command_tree_read_entry(tree, relative)?;
        let destination = self.bind_write_file(to)?;
        self.copy_bound_files(source, destination)
    }

    fn copy_bound_files(
        &self,
        mut source: CommandReadEntry,
        mut destination: FlintBoundFile,
    ) -> Result<u64, FlintError> {
        if destination.is_directory() {
            return Err(io_error(
                "copy",
                destination.logical_path(),
                io::Error::new(io::ErrorKind::IsADirectory, "destination is a directory"),
            ).at_mutation_operand(MutationOperand::Destination));
        }
        let same_object=if destination.existed && destination.target_handle {
            if let Some(file)=source.data.file.as_ref() {
                let left=bound_file_version_identity(file).map_err(|e|io_error("identify copy source",&source.requested,e))?;
                let right=bound_file_version_identity(&destination.file).map_err(|e|io_error("identify copy destination",destination.logical_path(),e))?;
                left.file_id==right.file_id
            } else {false}
        } else {false};
        if source.identity == destination.identity() || same_object {
            return Err(FlintError::runtime(
                FlintErrorCode::ExecutionFailed,
                "FlintIo cannot copy a file onto itself",
            ).with_io_failure(IoFailure::SameFile).at_mutation_operand(MutationOperand::Destination));
        }
        let linked_copy = self.prepared_reads.lock().unwrap_or_else(|p| p.into_inner())
            .get(&std::thread::current().id()).and_then(|view| view.targets.iter().find(|target|
                target.disposition() != DescriptorDisposition::Detached &&
                target.linked.as_ref().is_some_and(|group| group.names.iter().any(|entry| entry.identity == destination.identity()))).cloned());
        if let Some(descriptor) = linked_copy.or_else(|| self.active_descriptor(destination.identity())) {
            if let Some(group) = descriptor.linked.as_ref() {
                if group.names.iter().any(|entry| entry.identity == source.identity) {
                    return Err(FlintError::runtime(FlintErrorCode::ExecutionFailed,
                        "FlintIo cannot copy a file onto itself through a hard-link alias").with_io_failure(IoFailure::SameFile).at_mutation_operand(MutationOperand::Destination));
                }
                let member = group.names.iter().find(|entry| entry.identity == destination.identity())
                    .ok_or_else(|| FlintError::runtime(FlintErrorCode::IoDenied, "copy destination not in linked descriptor group"))?;
                let observed = destination.write_object_witness().map_err(|e| io_error("identify copy alias", destination.logical_path(), e))?;
                let state = member.coordinator.lock().unwrap_or_else(|p| p.into_inner());
                if state.epoch != member.epoch || state.current.as_ref() != Some(&observed) {
                    return Err(FlintError::runtime(FlintErrorCode::IoDenied, "copy alias changed before publication"));
                }
            } else {
                descriptor.verify_witness(&destination)?;
            }
            let mut bytes = Vec::new();
            source.data.read_to_end(&mut bytes)
                .map_err(|e| io_error("copy source", &source.requested, e))?;
            let count = bytes.len() as u64;
            self.commit_descriptor_intent(&descriptor, BoundWriteIntent {
                timestamp: None, truncate: true, emissions: vec![(0, false, bytes)],
            })?;
            if let Some(group) = descriptor.linked.as_ref() {
                for path in group.paths() { self.record_command_mutation(&path); }
            } else { self.record_command_mutation(destination.logical_path()); }
            return Ok(count);
        }
        self.host
            .authorize_bound_path(
                destination.identity(),
                destination.logical_path(),
                "write",
            )
            .map_err(|error| {
                io_error("authorize copy destination", destination.logical_path(), error)
            })?;
        let bytes = FlintBoundFile::copy_contents_from(&mut destination, &mut source.data)
            .map_err(|error| io_error("copy", destination.logical_path(), error))?;
        self.record_command_mutation(destination.logical_path());
        Ok(bytes)
    }

    pub fn copy(&self, from: &Path, to: &Path) -> Result<u64, FlintError> {
        let source = self.command_bound_read_entry(from)
            .map_err(|e| e.at_mutation_operand(MutationOperand::Source))?;
        let source_metadata = source.data.metadata();
        if source_metadata.is_dir() {
            return Err(FlintError::runtime(
                FlintErrorCode::ExecutionFailed,
                "directory copy requires -r",
            ).with_io_failure(IoFailure::IsDirectory).at_mutation_operand(MutationOperand::Source));
        }
        if !source_metadata.is_file() {
            return Err(FlintError::runtime(
                FlintErrorCode::IoDenied,
                "cp refuses a non-regular source file",
            ));
        }
        self.copy_bound_file_to_path(source, to)
    }

    fn copy_bound_file_to_path(
        &self,
        source: CommandReadEntry,
        to: &Path,
    ) -> Result<u64, FlintError> {
        if to.to_string_lossy().ends_with(['/', '\\']) {
            self.check(EffectKind::Write,to)?;
            return Err(io_error("copy",to,io::Error::new(io::ErrorKind::NotADirectory,"file destination has a trailing separator"))
                .at_mutation_operand(MutationOperand::Destination));
        }
        let destination = self.bind_write_file(to)
            .map_err(|e| e.at_mutation_operand(MutationOperand::Destination))?;
        self.copy_bound_files(source, destination)
    }

    pub(super) fn check_same_rename_operand(&self,path:&Path)->Result<(),FlintError>{
        self.check(EffectKind::Write,path)?;
        let target=self.bind_delete_file(path)?;
        if !target.existed() {
            return Err(io_error("inspect rename source",path,io::Error::new(io::ErrorKind::NotFound,"source does not exist"))
                .at_mutation_operand(MutationOperand::Source));
        }
        self.host.preview_bound_write(target.identity(),target.logical_path())
            .map_err(|e|io_error("authorize rename destination",path,e))?;
        Ok(())
    }

    pub fn rename(&self, from: &Path, to: &Path) -> Result<(), FlintError> {
        let source = self.bind_parent_target(EffectKind::Delete, from)
            .map_err(|e| e.at_mutation_operand(MutationOperand::Source))?;
        let destination = self.bind_parent_target(EffectKind::Write, to)
            .map_err(|e| e.at_mutation_operand(MutationOperand::Destination))?;
        if self.linked_descriptor_contains(&source.identity) || self.linked_descriptor_contains(&destination.identity) {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied,
                "overlapping rename of an open hard-link descriptor requires object namespace transition"));
        }
        if source.identity != destination.identity {
            if let Some(descriptor) = self.active_descriptor(&source.identity) {
                let source_parent = bound_directory_instance_identity(&source.parent)
                    .map_err(|e| io_error("identify rename source parent", &source.requested, e))?;
                let destination_parent = bound_directory_instance_identity(&destination.parent)
                    .map_err(|e| io_error("identify rename destination parent", &destination.requested, e))?;
                let request = BoundRedirectRenameRequest {
                    source_descriptor: descriptor,
                    destination_descriptor: self.active_descriptor(&destination.identity),
                    destination_identity: destination.identity.clone(),
                    bind: Box::new(|| {
                        let write = self.bind_write_file(&source.requested)?;
                        let delete = self.bind_delete_file(&source.requested)?;
                        let target = self.bind_write_file(&destination.requested)?;
                        let source_witness = write.write_object_witness()
                            .map_err(|e| io_error("identify rename source", &source.requested, e))?;
                        let destination_witness = target.write_object_witness()
                            .map_err(|e| io_error("identify rename destination", &destination.requested, e))?;
                        if source_witness.parent != source_parent || destination_witness.parent != destination_parent {
                            return Err(FlintError::runtime(FlintErrorCode::IoDenied,
                                "redirected rename parent changed before commit"));
                        }
                        Ok((write, delete, target))
                    }),
                };
                self.host.commit_redirected_rename(request)?;
                self.record_command_mutation(&source.requested);
                self.record_command_mutation(&destination.requested);
                return Ok(());
            }
        }
        let replaced_descriptor = if source.identity != destination.identity {
            self.active_descriptor(&destination.identity)
        } else { None };
        if let Some(descriptor) = &replaced_descriptor {
            let bound = self.bind_write_file(&destination.requested)?;
            descriptor.verify_witness(&bound)?;
            let parent = bound_directory_instance_identity(&destination.parent)
                .map_err(|e| io_error("identify rename destination parent", &destination.requested, e))?;
            if bound.write_object_witness()
                .map_err(|e| io_error("identify rename destination", &destination.requested, e))?.parent != parent {
                return Err(FlintError::runtime(FlintErrorCode::IoDenied,
                    "rename destination parent changed before mutation"));
            }
        }
        self.host
            .authorize_bound_path(&source.identity, &source.requested, "delete")
            .map_err(|error| io_error("authorize rename source", &source.requested, error))?;
        self.host
            .authorize_bound_path(&destination.identity, &destination.requested, "write")
            .map_err(|error| io_error("authorize rename destination", &destination.requested, error))?;

        #[cfg(windows)]
        {
            let source_handle = open_delete_bound_child_handle(&source.parent, &source.name)
                .map_err(|error| {
                io_error("open rename source", &source.requested, error)
                    .at_mutation_operand(MutationOperand::Source)
            })?;
            let source_path = bound_path_for_handle(&source_handle).map_err(|error| {
                io_error("resolve rename source", &source.requested, error)
            })?;
            let source_identity = self.identity_of(&source_path);
            self.check_identity(EffectKind::Delete, &source_path, &source_identity)?;
            let is_directory=source_handle.metadata()
                .map_err(|e|io_error("inspect rename source",&source.requested,e))?.is_dir()
                && !handle_is_reparse(&source_handle).map_err(|e|io_error("inspect rename source",&source.requested,e))?;
            if source.requested.to_string_lossy().ends_with(['/', '\\']) && !is_directory {
                return Err(io_error("rename",&source.requested,io::Error::new(io::ErrorKind::NotADirectory,"trailing separator requires a directory"))
                    .at_mutation_operand(MutationOperand::Source));
            }
            if destination.requested.to_string_lossy().ends_with(['/', '\\']) && !is_directory {
                return Err(io_error("rename",&destination.requested,io::Error::new(io::ErrorKind::NotFound,"trailing separator requires a directory"))
                    .at_mutation_operand(MutationOperand::Destination));
            }
            if is_directory && source_identity != destination.identity &&
                self.host.identity_within(&destination.identity,&source_identity) {
                return Err(FlintError::runtime(FlintErrorCode::ExecutionFailed,"mv refuses a destination inside its source tree")
                    .with_io_failure(IoFailure::InvalidInput).at_mutation_operand(MutationOperand::SelfTree));
            }
            self.host.after_filesystem_authorized();
            if (is_directory && source_identity != destination.identity) || replaced_descriptor.is_some() {
                // FileRenameInformationEx + POSIX_SEMANTICS performs the
                // replacement and enforces compatible types and emptiness
                // atomically in the kernel. Legacy replacement can replace a
                // regular file with a directory; no-replace rejects even an
                // empty directory. Do not pre-delete or race a type probe.
                rename_bound_over_open_destination(&source_handle, &destination.parent, &destination.name)
            } else {
                rename_bound(&source_handle, &destination.parent, &destination.name)
            }.map_err(|error| {
                let error = io_error("rename", &destination.requested, error);
                let role = if is_directory && error.io_failure == Some(IoFailure::NotADirectory) {
                    MutationOperand::DirectoryDestination
                } else { MutationOperand::Destination };
                error.at_mutation_operand(role)
            })?;
            if let Some(descriptor) = replaced_descriptor { descriptor.transition(DescriptorDisposition::Detached); }
            self.record_command_mutation(&source.requested);
            self.record_command_mutation(&destination.requested);
            Ok(())
        }

        #[cfg(unix)]
        {
            self.host.after_filesystem_authorized();
            rename_bound(&source, &destination)
                .map_err(|error| io_error("rename", &destination.requested, error))?;
            if let Some(descriptor) = replaced_descriptor { descriptor.transition(DescriptorDisposition::Detached); }
            self.record_command_mutation(&source.requested);
            self.record_command_mutation(&destination.requested);
            Ok(())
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

    /// Expand each component with its own quote mask. The physical path
    /// remains separate from the spelling supplied to the downstream argv.
    /// Never use a matched pathname as a new authorization root.
    fn glob_walk(&self, cwd: &Path, pattern: &str, mask: &[bool]) -> Result<Vec<GlobMatch>, FlintError> {
        let normalized = if cfg!(windows) { pattern.replace('\\', "/") } else { pattern.to_owned() };
        let chars = normalized.chars().collect::<Vec<_>>();
        let segments = glob_pattern_segments(&normalized);
        let first = segments.iter().position(|&(start, end)| {
            has_active_glob(&chars[start..end].iter().collect::<String>(), mask.get(start..end).unwrap_or(&[]))
        });
        let Some(first) = first else {
            let path = resolve_path(cwd, pattern);
            return match self.open_verified_handle(EffectKind::Read, &path, false) {
                Ok(_) => Ok(vec![GlobMatch { path, spelling: normalized }]),
                Err(error) if error.code == FlintErrorCode::IoDenied => Err(error),
                Err(_) => Ok(Vec::new()),
            };
        };
        let prefix = chars[..segments[first].0].iter().collect::<String>();
        let base = resolve_path(cwd, &prefix);
        self.check(EffectKind::Read, &base)?;
        let mut current = vec![GlobMatch { path: base, spelling: prefix }];
        for (index, &(start, end)) in segments.iter().enumerate().skip(first) {
            let segment = chars[start..end].iter().collect::<String>();
            let segment_mask = mask.get(start..end).unwrap_or(&[]);
            let active = has_active_glob(&segment, segment_mask);
            let directory_required = index + 1 < segments.len() || end < chars.len();
            let mut next = Vec::new();
            for branch in current {
                let candidates = if active {
                    let entries = match self.read_dir(&branch.path) {
                        Ok(entries) => entries,
                        Err(error) if error.code == FlintErrorCode::IoDenied => return Err(error),
                        Err(_) => continue,
                    };
                    entries.into_iter().filter_map(|entry| {
                        let name = entry.file_name().into_string().ok()?;
                        // POSIX shell pathname expansion does not match a
                        // leading period unless the component starts with a
                        // literal period (not a bracket expression or '?').
                        // Keep this rule local to pathname expansion; find
                        // -name and other filename filters use the matcher too.
                        if name.starts_with('.') && !segment.starts_with('.') { return None; }
                        if glob_segment_matches_masked(&segment, segment_mask, &name, true) {
                            Some((entry.path(), name))
                        } else { None }
                    }).collect::<Vec<_>>()
                } else {
                    vec![(branch.path.join(&segment), segment.clone())]
                };
                for (path, spelling) in candidates {
                    // Validate EACH component, including a literal suffix.
                    // In particular, Windows may normalize file/.. to the
                    // file's parent: require a real directory before using
                    // any non-final component or satisfying a trailing '/'.
                    match self.open_verified_handle(EffectKind::Read, &path, false) {
                        Ok((_, handle, _, _)) => {
                            if directory_required && !handle.metadata()
                                .map_err(|error| io_error("inspect glob directory", &path, error))?.is_dir() {
                                continue;
                            }
                        }
                        Err(error) if error.code == FlintErrorCode::IoDenied => return Err(error),
                        Err(_) => continue,
                    }
                    let mut rendered = branch.spelling.clone();
                    rendered.push_str(&spelling);
                    if directory_required { rendered.push('/'); }
                    next.push(GlobMatch { path, spelling: rendered });
                }
            }
            current = next;
        }
        current.sort_by(|a,b| a.spelling.cmp(&b.spelling));
        Ok(current)
    }

    #[cfg(test)]
    pub fn glob(&self, cwd: &Path, pattern: &str) -> Result<Vec<PathBuf>, FlintError> {
        let mask = vec![true; pattern.chars().count()];
        self.glob_walk(cwd, pattern, &mask).map(|matches| matches.into_iter().map(|m| m.path).collect())
    }

    pub fn glob_with_mask(&self, cwd: &Path, pattern: &str, mask: &[bool]) -> Result<Vec<String>, FlintError> {
        self.glob_walk(cwd, pattern, mask).map(|matches| matches.into_iter().map(|m| m.spelling).collect())
    }
}

/// Accounts host-streamed bytes before forwarding them and exposes the shared
/// limit through the host's existing cancellation poll.
pub(super) struct RequestOutputSink {
    inner: Option<Arc<dyn FlintOutputSink>>,
    request_observed_bytes: Arc<AtomicU64>,
    streamed_bytes: AtomicU64,
}

impl RequestOutputSink {
    pub(super) fn streamed_bytes(&self) -> u64 {
        self.streamed_bytes.load(Ordering::Relaxed)
    }

    pub(super) fn limit_exceeded(&self) -> bool {
        self.request_observed_bytes.load(Ordering::Relaxed) > REQUEST_OBSERVED_OUTPUT_LIMIT
    }

    fn observe(&self, stdout: bool, bytes: &[u8]) {
        let count = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        debit_observed_bytes(&self.streamed_bytes, count);
        if debit_observed_bytes(&self.request_observed_bytes, count)
            <= REQUEST_OBSERVED_OUTPUT_LIMIT
        {
            if let Some(inner) = &self.inner {
                if stdout {
                    inner.stdout(bytes);
                } else {
                    inner.stderr(bytes);
                }
            }
        }
    }
}

impl FlintOutputSink for RequestOutputSink {
    fn command_started(&self) {
        if let Some(inner) = &self.inner { inner.command_started(); }
    }

    fn command_resumed(&self) {
        if let Some(inner) = &self.inner { inner.command_resumed(); }
    }

    fn command_settling(&self) {
        if let Some(inner) = &self.inner { inner.command_settling(); }
    }

    fn started(&self, pid: u32) {
        if let Some(inner) = &self.inner { inner.started(pid); }
    }

    fn root_exited(&self, pid: u32, exit_code: Option<i32>) {
        if let Some(inner) = &self.inner { inner.root_exited(pid, exit_code); }
    }

    fn stdout(&self, bytes: &[u8]) {
        self.observe(true, bytes);
    }

    fn stderr(&self, bytes: &[u8]) {
        self.observe(false, bytes);
    }

    fn cancelled(&self) -> bool {
        self.limit_exceeded() || self.inner.as_ref().is_some_and(|sink| sink.cancelled())
    }

    fn failure(&self) -> Option<String> {
        self.inner.as_ref().and_then(|sink| sink.failure())
    }
}

fn debit_observed_bytes(counter: &AtomicU64, bytes: u64) -> u64 {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            Some(current.saturating_add(bytes))
        })
        .unwrap()
        .saturating_add(bytes)
}

/// Git Bash/MSYS `/c/Users/...` syntax refers to a DRIVE root on Windows,
/// not a `c` subdirectory on the current drive. Only accept the unambiguous
/// slash-letter-slash form. This never changes Flint read/write authorization:
/// the resulting native target still goes through the same bound-path checks.
#[cfg(windows)]
fn windows_msys_drive_path(value: &str) -> Option<PathBuf> {
    let bytes = value.as_bytes();
    (bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b'/')
        .then(|| PathBuf::from(format!(
            "{}:\\{}",
            (bytes[1] as char).to_ascii_uppercase(),
            value[3..].replace('/', "\\"),
        )))
}

pub fn resolve_path(cwd: &Path, value: &str) -> PathBuf {
    // Builtins, globbing, and declared-effect preflight all use resolve_path.
    // Translating at this seam makes their requested target match the OS path
    // that FlintIo subsequently authorizes and opens.
    #[cfg(windows)]
    if let Some(drive_path) = windows_msys_drive_path(value) {
        return drive_path;
    }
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
pub(crate) fn io_error(action: &str, path: &Path, error: std::io::Error) -> FlintError {
    let failure = IoFailure::from(error.kind());
    #[cfg(windows)]
    let failure = if error.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_DIRECTORY as i32) {
        IoFailure::NotADirectory
    } else if error.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_DIR_NOT_EMPTY as i32) {
        IoFailure::DirectoryNotEmpty
    } else { failure };
    FlintError::runtime(
        FlintErrorCode::ExecutionFailed,
        format!("Flint could not {action} {}: {error}", path.display()),
    )
    .with_io_failure(failure)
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

pub(crate) fn path_is_unsafe(path: &Path) -> bool {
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

fn path_is_same_or_descendant(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let normalize = |path: &Path| {
            path.to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_ascii_lowercase()
        };
        let path = normalize(path);
        let root = normalize(root);
        path == root
            || path
                .strip_prefix(&root)
                .is_some_and(|suffix| suffix.starts_with('\\'))
    }
    #[cfg(not(windows))]
    {
        path == root || path.starts_with(root)
    }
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
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
    open_windows_bound_handle(path, if write { GENERIC_READ | GENERIC_WRITE } else { GENERIC_READ }, 0)
}

/// A single exact-name directory record, acquired from a verified parent.
/// Unlike a file handle, this contains no data-stream authority. Reparse
/// records are never returned from this fallback.
#[derive(Debug)]
struct DirectoryRecordMetadata {
    is_dir: bool,
    readonly: bool,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

#[cfg(windows)]
fn query_bound_directory_entry(parent: &fs::File, name: &OsStr) -> io::Result<Option<(OsString, DirectoryRecordMetadata)>> {
    use std::{mem::{offset_of,size_of}, os::windows::{ffi::{OsStrExt,OsStringExt},io::AsRawHandle}, ptr::read_unaligned};
    use windows_sys::Win32::{
        Foundation::{UNICODE_STRING, RtlNtStatusToDosError, STATUS_SUCCESS, STATUS_NO_SUCH_FILE, STATUS_NO_MORE_FILES},
        Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT},
        System::IO::IO_STATUS_BLOCK,
    };
    use windows_sys::Wdk::Storage::FileSystem::{NtQueryDirectoryFile, FILE_DIRECTORY_INFORMATION, FileDirectoryInformation};
    let mut wide = name.encode_wide().collect::<Vec<_>>();
    // NT directory queries interpret the DOS wildcard characters as well
    // as '*' and '?'. No wildcard, alternate stream or path traversal may
    // ever reach this metadata-only exact-entry primitive.
    if wide.is_empty() || wide.iter().any(|&c| matches!(c, 0|34|42|47|58|60|62|63|92))
        || name == OsStr::new(".") || name == OsStr::new("..") {
        return Ok(None);
    }
    let length = wide.len().checked_mul(2).filter(|n|*n<=u16::MAX as usize)
        .ok_or_else(||io::Error::new(io::ErrorKind::InvalidInput,"directory entry name too long"))? as u16;
    let search = UNICODE_STRING { Length:length, MaximumLength:length, Buffer:wide.as_mut_ptr() };
    let mut status = IO_STATUS_BLOCK::default();
    let mut buffer = vec![0u8;64*1024];
    // The parent is a fresh synchronous handle. ReturnSingleEntry and the
    // literal filename filter ensure only one requested record is fetched.
    let rc = unsafe { NtQueryDirectoryFile(parent.as_raw_handle(),std::ptr::null_mut(),None,std::ptr::null(),
        &mut status,buffer.as_mut_ptr().cast(),buffer.len() as u32,FileDirectoryInformation,true,&search,true) };
    if matches!(rc,STATUS_NO_SUCH_FILE|STATUS_NO_MORE_FILES) { return Ok(None); }
    if rc!=STATUS_SUCCESS { return Err(io::Error::from_raw_os_error(unsafe{RtlNtStatusToDosError(rc)} as i32)); }
    let header=offset_of!(FILE_DIRECTORY_INFORMATION,FileName);
    if status.Information < size_of::<FILE_DIRECTORY_INFORMATION>() || status.Information > buffer.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidData,"invalid exact directory record length"));
    }
    let info=unsafe{read_unaligned(buffer.as_ptr().cast::<FILE_DIRECTORY_INFORMATION>())};
    let name_len=info.FileNameLength as usize;
    if info.NextEntryOffset!=0 || name_len==0 || name_len%2!=0 || header.checked_add(name_len).is_none_or(|end|end>status.Information)
        || info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT !=0 {
        return Ok(None);
    }
    let returned=buffer[header..header+name_len].chunks_exact(2).map(|c|u16::from_le_bytes([c[0],c[1]])).collect::<Vec<_>>();
    let ticks=info.LastWriteTime as i128-116444736000000000i128;
    let magnitude=ticks.unsigned_abs();
    let modified=u64::try_from(magnitude/10_000_000).ok().and_then(|seconds|{
        let duration=Duration::new(seconds,((magnitude%10_000_000)*100) as u32);
        if ticks>=0 {std::time::UNIX_EPOCH.checked_add(duration)} else {std::time::UNIX_EPOCH.checked_sub(duration)}
    });
    let Some(len)=u64::try_from(info.EndOfFile).ok() else{return Ok(None);};
    Ok(Some((OsString::from_wide(&returned),DirectoryRecordMetadata{
        is_dir:info.FileAttributes&FILE_ATTRIBUTE_DIRECTORY!=0,
        readonly:info.FileAttributes&FILE_ATTRIBUTE_READONLY!=0,len,modified,
    })))
}

#[cfg(windows)]
fn open_component_attributes(path: &Path) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, FILE_FLAG_OPEN_REPARSE_POINT};
    open_windows_bound_handle(path, FILE_READ_ATTRIBUTES, FILE_FLAG_OPEN_REPARSE_POINT)
}

#[cfg(windows)]
fn open_windows_bound_handle(path: &Path, access: u32, extra_flags: u32) -> io::Result<fs::File> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        },
    };
    let wide = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect::<Vec<_>>();
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(), access, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(), OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL | FILE_FLAG_BACKUP_SEMANTICS | extra_flags,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE { return Err(io::Error::last_os_error()); }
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

#[cfg(windows)]
fn open_timestamp_bound_child_handle(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, FILE_WRITE_ATTRIBUTES, SYNCHRONIZE, FILE_SHARE_READ};
    use windows_sys::Wdk::Storage::FileSystem::{FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT};
    nt_open_child_with_share(parent, name, FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE,
        FILE_OPEN, FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT, 0, FILE_SHARE_READ)
}
#[cfg(not(windows))]
fn open_timestamp_bound_child_handle(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    open_read_bound_child_handle(parent, name)
}

#[cfg(windows)]
fn open_read_bound_child_handle(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, FILE_READ_DATA, SYNCHRONIZE};
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
    };

    nt_open_child(
        parent,
        name,
        FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_OPEN,
        FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
        0,
    )
}

#[cfg(windows)]
fn open_search_bound_child_handle(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use windows_sys::Win32::Foundation::GENERIC_READ;
    use windows_sys::Wdk::Storage::FileSystem::{FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT};
    // Match the absolute broker's GENERIC_READ access mask; a narrower
    // child open must not make an OS-denied read newly available.
    nt_open_child(parent, name, GENERIC_READ, FILE_OPEN,
        FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT, 0)
}

#[cfg(not(windows))]
fn open_search_bound_child_handle(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    open_read_bound_child_handle(parent, name)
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

#[cfg(unix)]
fn open_read_bound_child_handle(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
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
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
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

#[cfg(not(any(unix, windows)))]
fn open_read_bound_child_handle(_parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!("bound read is not implemented for {name:?}"),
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
fn open_native_placeholder_guard(parent: &fs::File, name: &OsStr, create: bool) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_READ_DATA, FILE_READ_ATTRIBUTES, SYNCHRONIZE, FILE_SHARE_READ};
    use windows_sys::Wdk::Storage::FileSystem::{FILE_CREATE, FILE_OPEN, FILE_NON_DIRECTORY_FILE,
        FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, FILE_DELETE_ON_CLOSE};
    nt_open_child_with_share(parent, name, DELETE | FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        if create { FILE_CREATE } else { FILE_OPEN },
        FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT |
            if create { FILE_DELETE_ON_CLOSE } else { 0 }, 0, FILE_SHARE_READ)
}

#[cfg(windows)]
fn open_native_stage_guard(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_READ_DATA, FILE_WRITE_DATA,
        FILE_READ_ATTRIBUTES, FILE_WRITE_ATTRIBUTES, SYNCHRONIZE, FILE_SHARE_READ};
    use windows_sys::Wdk::Storage::FileSystem::{FILE_CREATE, FILE_NON_DIRECTORY_FILE,
        FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, FILE_DELETE_ON_CLOSE};
    nt_open_child_with_share(parent, name, DELETE | FILE_READ_DATA | FILE_WRITE_DATA |
        FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE, FILE_CREATE,
        FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT |
        FILE_DELETE_ON_CLOSE, 0, FILE_SHARE_READ)
}

#[cfg(windows)]
fn clear_native_delete_on_close(file: &fs::File) -> io::Result<()> {
    use std::{mem::size_of, os::windows::io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{SetFileInformationByHandle,
        FILE_DISPOSITION_INFO_EX, FILE_DISPOSITION_FLAG_ON_CLOSE, FileDispositionInfoEx};
    // ON_CLOSE without DELETE clears the kernel's on-close disposition.
    // The caller still holds the creation guard and has synced its journal.
    let info = FILE_DISPOSITION_INFO_EX { Flags: FILE_DISPOSITION_FLAG_ON_CLOSE };
    if unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileDispositionInfoEx,
        (&info as *const FILE_DISPOSITION_INFO_EX).cast(), size_of::<FILE_DISPOSITION_INFO_EX>() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
fn open_native_placeholder_pin(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, SYNCHRONIZE};
    use windows_sys::Wdk::Storage::FileSystem::{FILE_OPEN, FILE_NON_DIRECTORY_FILE, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT};
    nt_open_child(parent, name, FILE_READ_ATTRIBUTES | SYNCHRONIZE, FILE_OPEN,
        FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT, 0)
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
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_SHARE_DELETE};
    nt_open_child_with_share(parent, name, desired_access, create_disposition, create_options,
        file_attributes, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
}

#[cfg(windows)]
fn nt_open_child_with_share(
    parent: &fs::File,
    name: &OsStr,
    desired_access: u32,
    create_disposition: u32,
    create_options: u32,
    file_attributes: u32,
    share_access: u32,
) -> io::Result<fs::File> {
    use std::{
        mem::size_of,
        os::windows::{ffi::OsStrExt, io::{AsRawHandle, FromRawHandle}},
    };
    use windows_sys::Win32::Foundation::{
        RtlNtStatusToDosError, UNICODE_STRING, OBJ_CASE_INSENSITIVE, STATUS_NOT_A_DIRECTORY, STATUS_FILE_IS_A_DIRECTORY,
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
            share_access,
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
        // Preserve the native type before Win32 maps this status to ACCESS_DENIED.
        // No secondary metadata lookup or new authority is required.
        if status == STATUS_FILE_IS_A_DIRECTORY {
            return Err(io::Error::new(io::ErrorKind::IsADirectory, "bound target is a directory"));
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
    let mut entries = fs::read_dir(descriptor_path(directory)?)?
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort_by(|left, right| left.file_name().as_bytes().cmp(right.file_name().as_bytes()));
    for entry in entries {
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
fn bound_handle_is_reparse(file: &fs::File) -> io::Result<bool> {
    handle_is_reparse(file)
}

#[cfg(not(windows))]
fn bound_handle_is_reparse(_file: &fs::File) -> io::Result<bool> {
    // Unix child opens use O_NOFOLLOW; a symlink never reaches this point.
    Ok(false)
}

#[cfg(unix)]
fn is_reparse_open_error(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::ELOOP)
}

#[cfg(not(unix))]
fn is_reparse_open_error(_error: &io::Error) -> bool {
    false
}

#[cfg(windows)]
fn remove_tree_bound_object(
    file: &fs::File,
    _parent: Option<&fs::File>,
    _name: Option<&std::ffi::OsStr>,
) -> io::Result<()> {
    let path = bound_path_for_handle(file)?;
    let mut failures = Vec::new();
    remove_tree_bound_object_collect(file, &path, &mut failures);
    if failures.is_empty() { Ok(()) } else {
        Err(io::Error::other(format!("recursive deletion failed for {}: {}",
            path.display(), failures.join("; "))))
    }
}

#[cfg(windows)]
fn remove_tree_bound_object_collect(file: &fs::File, path: &Path, failures: &mut Vec<String>) {
    // Each child is opened relative to the already-bound parent handle. A
    // failed child does not justify reopening a pathname, following a reparse
    // point, or deleting an incompletely emptied parent. Independent siblings
    // can still be attempted and every failure is preserved for the caller.
    let mut entries = match read_directory_from_handle(file, Path::new(".")) {
        Ok(entries) => entries,
        Err(error) => {
            record_tree_delete_failure(path, &error, failures);
            return;
        }
    };
    entries.sort_by(|left, right| {
        left.file_name
            .to_string_lossy()
            .as_bytes()
            .cmp(right.file_name.to_string_lossy().as_bytes())
    });
    let before = failures.len();
    for entry in entries {
        let child_path = path.join(&entry.file_name);
        let child = match open_delete_bound_child_handle(file, &entry.file_name) {
            Ok(child) => child,
            Err(error) => {
                record_tree_delete_failure(&child_path, &error, failures);
                continue;
            }
        };
        let metadata = match child.metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                record_tree_delete_failure(&child_path, &error, failures);
                continue;
            }
        };
        if entry.is_reparse() || !metadata.is_dir() {
            if let Err(error) = remove_bound_object(&child, None, None, false) {
                record_tree_delete_failure(&child_path, &error, failures);
            }
        } else {
            remove_tree_bound_object_collect(&child, &child_path, failures);
        }
    }
    if failures.len() == before {
        if let Err(error) = remove_bound_object(file, None, None, true) {
            record_tree_delete_failure(path, &error, failures);
        }
    }
}

#[cfg(windows)]
fn record_tree_delete_failure(path: &Path, error: &io::Error, failures: &mut Vec<String>) {
    let code = error.raw_os_error().map(|code| code.to_string())
        .unwrap_or_else(|| "unavailable".to_string());
    failures.push(format!("{} (OS error {}): {}", path.display(), code, error));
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
    rename_bound_impl(source, destination_parent, destination_name, false, true)
}

#[cfg(windows)]
fn rename_bound_over_open_destination(source: &fs::File, parent: &fs::File, name: &OsStr) -> io::Result<()> {
    rename_bound_impl(source, parent, name, true, true)
}

#[cfg(windows)]
fn rename_bound_impl(
    source: &fs::File,
    destination_parent: &fs::File,
    destination_name: &OsStr,
    replace_open_destination: bool,
    replace_existing: bool,
) -> io::Result<()> {
    use std::{
        mem::{offset_of, size_of},
        os::windows::{ffi::OsStrExt, io::AsRawHandle},
    };
    use windows_sys::Win32::Foundation::{RtlNtStatusToDosError, STATUS_SUCCESS};
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    use windows_sys::Wdk::Storage::FileSystem::{
        NtSetInformationFile, FILE_RENAME_INFORMATION, FileRenameInformation,
        FileRenameInformationEx, FILE_RENAME_REPLACE_IF_EXISTS, FILE_RENAME_POSIX_SEMANTICS,
    };
    let name = destination_name.encode_wide().collect::<Vec<_>>();
    let name_offset = offset_of!(FILE_RENAME_INFORMATION, FileName);
    let size = name_offset
        .checked_add(name.len().saturating_mul(size_of::<u16>()))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "rename name is too long"))?;
    let mut buffer = vec![0u8; size.max(size_of::<FILE_RENAME_INFORMATION>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    unsafe {
        if replace_open_destination {
            (*info).Anonymous.Flags = FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_POSIX_SEMANTICS;
        } else {
            (*info).Anonymous.ReplaceIfExists = replace_existing;
        }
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
            if replace_open_destination { FileRenameInformationEx } else { FileRenameInformation },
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
fn linked_security_fingerprint(file: &fs::File, parent: &fs::File, name: &OsStr) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows_sys::Win32::Security::{
        GetKernelObjectSecurity, OWNER_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION,
        DACL_SECURITY_INFORMATION, LABEL_SECURITY_INFORMATION, ATTRIBUTE_SECURITY_INFORMATION,
        SCOPE_SECURITY_INFORMATION,
    };
    use windows_sys::Win32::Storage::FileSystem::{READ_CONTROL, FILE_READ_ATTRIBUTES, SYNCHRONIZE};
    use windows_sys::Wdk::Storage::FileSystem::{FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT};
    let admitted = nt_open_child(parent, name, READ_CONTROL | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_OPEN, FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT, 0)?;
    if bound_directory_instance_identity(file)? != bound_directory_instance_identity(&admitted)? ||
        bound_handle_is_reparse(&admitted)? {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "linked security object changed"));
    }
    let flags = OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION |
        LABEL_SECURITY_INFORMATION | ATTRIBUTE_SECURITY_INFORMATION | SCOPE_SECURITY_INFORMATION;
    let mut needed = 0u32;
    let ok = unsafe { GetKernelObjectSecurity(admitted.as_raw_handle(), flags,
        std::ptr::null_mut(), 0, &mut needed) };
    if ok != 0 || io::Error::last_os_error().raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || needed == 0 {
        return Err(io::Error::last_os_error());
    }
    // Security descriptors are native aligned objects; zero initialized
    // storage avoids hashing uninitialized padding.
    let mut buffer = vec![0usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
    if unsafe { GetKernelObjectSecurity(admitted.as_raw_handle(), flags, buffer.as_mut_ptr().cast(), needed, &mut needed) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if needed as usize > buffer.len() * std::mem::size_of::<usize>() {
        return Err(io::Error::other("linked security descriptor length changed"));
    }
    let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), needed as usize) };
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

#[cfg(windows)]
fn link_bound(source: &fs::File, parent: &fs::File, name: &OsStr, replace: bool) -> io::Result<()> {
    use std::{mem::{offset_of, size_of}, os::windows::{ffi::OsStrExt, io::AsRawHandle}};
    use windows_sys::Win32::Foundation::{RtlNtStatusToDosError, STATUS_SUCCESS};
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    use windows_sys::Wdk::Storage::FileSystem::{
        NtSetInformationFile, FILE_LINK_INFORMATION, FileLinkInformationEx,
        FILE_LINK_REPLACE_IF_EXISTS, FILE_LINK_POSIX_SEMANTICS,
    };
    let wide = name.encode_wide().collect::<Vec<_>>();
    let offset = offset_of!(FILE_LINK_INFORMATION, FileName);
    let size = offset.checked_add(wide.len().saturating_mul(size_of::<u16>()))
        .ok_or_else(|| io::Error::other("hard-link name too long"))?
        .max(size_of::<FILE_LINK_INFORMATION>());
    // A usize buffer ensures native structure alignment.
    let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
    let info = buffer.as_mut_ptr().cast::<FILE_LINK_INFORMATION>();
    unsafe {
        (*info).Anonymous.Flags = if replace { FILE_LINK_REPLACE_IF_EXISTS | FILE_LINK_POSIX_SEMANTICS } else { 0 };
        (*info).RootDirectory = parent.as_raw_handle();
        (*info).FileNameLength = (wide.len() * size_of::<u16>()) as u32;
        std::ptr::copy_nonoverlapping(wide.as_ptr().cast::<u8>(),
            info.cast::<u8>().add(offset), wide.len() * size_of::<u16>());
        let mut status = IO_STATUS_BLOCK::default();
        let code = NtSetInformationFile(source.as_raw_handle(), &mut status,
            info.cast(), size as u32, FileLinkInformationEx);
        if code != STATUS_SUCCESS {
            Err(io::Error::from_raw_os_error(RtlNtStatusToDosError(code) as i32))
        } else { Ok(()) }
    }
}

#[cfg(not(windows))]
fn link_bound(_source: &fs::File, _parent: &fs::File, _name: &OsStr, _replace: bool) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "atomic handle-relative hard-link rebinding unavailable"))
}

#[cfg(windows)]
fn rename_no_replace(file: &fs::File, _from_parent: &fs::File, _from: &OsStr, to_parent: &fs::File, to: &OsStr) -> io::Result<()> {
    rename_bound_impl(file, to_parent, to, false, false)
}
#[cfg(target_os = "linux")]
fn rename_no_replace(_file: &fs::File, from_parent: &fs::File, from: &OsStr, to_parent: &fs::File, to: &OsStr) -> io::Result<()> {
    use std::{ffi::CString, os::unix::{ffi::OsStrExt, io::AsRawFd}};
    let from = CString::new(from.as_bytes()).map_err(|_| io::Error::other("NUL in transaction source"))?;
    let to = CString::new(to.as_bytes()).map_err(|_| io::Error::other("NUL in transaction destination"))?;
    if unsafe { libc::renameat2(from_parent.as_raw_fd(), from.as_ptr(), to_parent.as_raw_fd(), to.as_ptr(), libc::RENAME_NOREPLACE) } != 0 {
        Err(io::Error::last_os_error())
    } else { Ok(()) }
}
#[cfg(target_os = "macos")]
fn rename_no_replace(_file: &fs::File, from_parent: &fs::File, from: &OsStr, to_parent: &fs::File, to: &OsStr) -> io::Result<()> {
    use std::{ffi::CString, os::unix::{ffi::OsStrExt, io::AsRawFd}};
    let from = CString::new(from.as_bytes()).map_err(|_| io::Error::other("NUL in transaction source"))?;
    let to = CString::new(to.as_bytes()).map_err(|_| io::Error::other("NUL in transaction destination"))?;
    if unsafe { libc::renameatx_np(from_parent.as_raw_fd(), from.as_ptr(), to_parent.as_raw_fd(), to.as_ptr(), libc::RENAME_EXCL) } != 0 {
        Err(io::Error::last_os_error())
    } else { Ok(()) }
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn rename_no_replace(_file: &fs::File, _from_parent: &fs::File, _from: &OsStr, _to_parent: &fs::File, _to: &OsStr) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "atomic no-replace rename unavailable"))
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

#[cfg(windows)]
fn bound_directory_instance_identity(file: &fs::File) -> io::Result<String> {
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
    Ok(format!(
        "win:{:08x}:{file_index:016x}",
        information.dwVolumeSerialNumber
    ))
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

#[cfg(unix)]
fn bound_directory_instance_identity(file: &fs::File) -> io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    Ok(format!(
        "unix:{:016x}:{:016x}",
        metadata.dev(),
        metadata.ino()
    ))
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

#[cfg(not(any(unix, windows)))]
fn bound_directory_instance_identity(_file: &fs::File) -> io::Result<String> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "bound directory identity is not implemented for this target",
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

struct GlobMatch {
    path: PathBuf,
    spelling: String,
}

/// Character offsets, not Path::components(): the latter erases repeated
/// separators and interior "." components, and loses the quote mask's offsets.
/// A Windows structural prefix is not a wildcard-bearing pathname component.
fn glob_pattern_segments(pattern: &str) -> Vec<(usize, usize)> {
    #[cfg(windows)]
    let prefix_len = {
        let native = pattern.replace('/', "\\");
        match Path::new(&native).components().next() {
            Some(std::path::Component::Prefix(prefix)) => prefix.as_os_str().to_string_lossy().chars().count(),
            _ => 0,
        }
    };
    #[cfg(not(windows))]
    let prefix_len = 0;
    let chars = pattern.chars().collect::<Vec<_>>();
    let mut result = Vec::new();
    let mut index = prefix_len;
    while index < chars.len() {
        if chars[index] == '/' { index += 1; continue; }
        let start = index;
        while index < chars.len() && chars[index] != '/' { index += 1; }
        result.push((start, index));
    }
    result
}

#[cfg(all(test, windows))]
mod windows_glob_prefix_tests {
    use super::*;

    #[test]
    fn extended_path_prefix_is_not_a_glob_component() {
        let pattern = "//?/E:/flint_LSP/adapters/flint-mcp/src/*.rs";
        let chars = pattern.chars().collect::<Vec<_>>();
        let segments = glob_pattern_segments(pattern);
        let names = segments.into_iter().map(|(start,end)| chars[start..end].iter().collect::<String>()).collect::<Vec<_>>();
        assert_eq!(names, ["flint_LSP", "adapters", "flint-mcp", "src", "*.rs"]);
    }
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
    Set(Vec<char>, Vec<bool>),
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
                if matches!(pattern.get(scan), Some('!') | Some('^')) && is_active(scan) {
                    scan += 1;
                }
                if pattern.get(scan) == Some(&']') && is_active(scan) {
                    scan += 1;
                }
                let mut close = None;
                while scan < pattern.len() {
                    if pattern.get(scan) == Some(&'[') && is_active(scan)
                        && pattern.get(scan+1) == Some(&':') {
                        if let Some(end) = (scan+2..pattern.len().saturating_sub(1)).find(|&j|
                            pattern[j] == ':' && pattern[j+1] == ']' && is_active(j+1)) {
                            scan = end+2;
                            continue;
                        }
                    }
                    if pattern[scan] == ']' && is_active(scan) { close = Some(scan); break; }
                    scan += 1;
                }
                match close {
                    Some(close) => {
                        tokens.push(GlobToken::Set(
                            pattern[index + 1..close].to_vec(),
                            mask.get(index + 1..close).unwrap_or(&[]).to_vec(),
                        ));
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

/// The same matcher, with the case rule as a parameter.
///
/// The primitive is shared with filename filters; callers choose the case rule
/// because shell globbing and those filters have separate contracts.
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
                // Bracket expressions remain case-sensitive, matching the
                // reference: `[A].rs` does not match `a.rs`.
                GlobToken::Set(set, set_mask) => {
                    crate::flint::coreutils::char_set_matches_masked(
                        set,
                        set_mask,
                        value[j - 1],
                    )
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

/// Match a string pattern at every starting character position. For each
/// start, retain the shortest and longest exclusive end. A single rolling DP
/// supports prefix/suffix removal and leftmost-longest substitution without
/// re-running a quadratic matcher for every candidate substring. No paths,
/// directory enumeration, or filesystem authorization are involved.
pub(super) fn string_glob_match_bounds(
    pattern: &str, mask: &[bool], value: &str, io: &FlintIo<'_>,
) -> Result<Vec<Option<(usize, usize)>>, FlintError> {
    let tokens = glob_tokens_masked(&pattern.chars().collect::<Vec<_>>(), mask);
    let value = value.chars().collect::<Vec<_>>();
    let n = value.len();
    let mut next = (0..=n).map(|j| Some((j,j))).collect::<Vec<_>>();
    let mut row = vec![None; n+1];
    for token in tokens.iter().rev() {
        io.assert_within_deadline_public()?;
        row.fill(None);
        for j in (0..=n).rev() {
            row[j] = match token {
                GlobToken::AnyRun => {
                    let zero = next[j];
                    let more = if j < n { row[j+1] } else { None };
                    match (zero, more) {
                        (Some((a,b)),Some((c,d))) => Some((a.min(c), b.max(d))),
                        (a,b) => a.or(b),
                    }
                }
                _ if j == n => None,
                GlobToken::AnyOne => next[j+1],
                GlobToken::Set(set, set_mask) => {
                    if crate::flint::coreutils::char_set_matches_masked(set,set_mask,value[j]) { next[j+1] } else { None }
                }
                GlobToken::Literal(c) => if *c == value[j] { next[j+1] } else { None },
            };
        }
        std::mem::swap(&mut row, &mut next);
    }
    Ok(next)
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::flint::host::StandaloneHost;

    #[cfg(windows)]
    #[test]
    fn msys_drive_paths_resolve_to_the_requested_drive_for_execution_and_preflight() {
        let cwd = Path::new(r"E:\codex-chatgpt-web");
        let requested = "/c/Users/sampleuser/.codex-chatgpt-web/config.json";
        let expected = PathBuf::from(r"C:\Users\sampleuser\.codex-chatgpt-web\config.json");
        assert_eq!(resolve_path(cwd, requested), expected);
        assert_eq!(resolve_path(cwd, "/C/Users/sampleuser/config.json"), PathBuf::from(r"C:\Users\sampleuser\config.json"));

        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        assert_eq!(io.absolute_preserving_case(Path::new(requested)), expected);
        // An effect declaration and its subsequent IO must resolve the same
        // object. Authorization is still separately enforced by FlintHost.
        io.authorize_path(EffectKind::Read, &resolve_path(cwd, requested));
        let declared = io.declared_path_effects();
        assert_eq!(declared.len(), 1);
        assert_eq!(declared[0].path, expected);
    }

    #[cfg(windows)]
    #[test]
    fn msys_drive_fix_does_not_rewrite_native_unc_or_other_rooted_paths() {
        let cwd = Path::new(r"E:\project");
        assert_eq!(resolve_path(cwd, r"C:\Users\abc\file"), PathBuf::from(r"C:\Users\abc\file"));
        assert_eq!(resolve_path(cwd, "//server/share/file"), PathBuf::from(r"\\server\share\file"));
        assert_eq!(resolve_path(cwd, "/work/file"), PathBuf::from(r"E:\work\file"));
        assert_eq!(resolve_path(cwd, r"\c\Users\file"), PathBuf::from(r"E:\c\Users\file"));
    }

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
                native: &mut crate::flint::io::NativeLaunchPreparation<'_, '_>,
            ) -> Result<crate::flint::host::HostSpawnOutput, String> {
                self.inner.spawn_program_streaming_verified(
                    program, expected_sha256, args, cwd, envs, stdin, timeout, sink, native,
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
            fn commit_write_bound(&self, request: BoundWriteRequest<'_>) -> Result<(), FlintError> {
                request.execute(|target, intent| {
                    let bytes = intent.materialize(target)?;
                    self.writes.lock().unwrap().push((target.logical_path().to_path_buf(), bytes.clone()));
                    let path = target.logical_path().to_path_buf();
                    crate::tool_loop::commit_bound_file_bytes(&self.transactions, target, bytes)
                        .map(|_| ()).map_err(|e| io_error("write", &path, std::io::Error::other(e.to_string())))
                })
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
            fn commit_remove_tree_bound(&self, target: &mut FlintBoundFile) -> std::io::Result<()> {
                crate::tool_loop::commit_bound_file_remove(
                    &self.transactions,
                    target,
                    true,
                ).map_err(crate::tool_loop::BoundFilesystemCommitError::into_io_error)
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
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

            let tree = temp.path().join("partially-removed");
            fs::create_dir_all(&tree).unwrap();
            let locked = tree.join("locked.txt");
            let independent = tree.join("independent.txt");
            fs::write(&locked, b"held open without FILE_SHARE_DELETE").unwrap();
            fs::write(&independent, b"safe sibling").unwrap();
            let held_open = fs::OpenOptions::new().read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .open(&locked).unwrap();
            let failure = io.remove(&tree, true).unwrap_err();
            assert!(failure.message.contains("locked.txt"), "{failure:?}");
            assert!(failure.message.contains("OS error 32"), "{failure:?}");
            assert_eq!(fs::read(&locked).unwrap(), b"held open without FILE_SHARE_DELETE");
            assert!(!independent.exists(), "independent siblings should be attempted safely");
            assert_eq!(fs::read_dir(temp.path().join("transactions")).unwrap().count(), 0,
                "handled removal failure must leave no active transaction");
            let quarantined = temp.path().join("transaction-quarantine");
            let incident_dir = fs::read_dir(quarantined).unwrap().next().unwrap().unwrap().path();
            let incident: crate::tool_loop::TransactionRecoveryIncident =
                serde_json::from_slice(&fs::read(incident_dir.join("incident.json")).unwrap()).unwrap();
            assert_eq!(incident.status, "abortedIrreversible");
            assert!(incident.reason.contains("locked.txt"), "{incident:?}");
            drop(held_open);
        }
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

    /// C17: the active `timeout N` command deadline narrows every spawn, not
    /// just builtins. Before this batch `effective_timeout` consulted only the
    /// foreground budget, so `timeout 5 timeout 600 child` handed the spawn
    /// the inner 600s and `xargs` grandchildren (requested `None`) escaped the
    /// wrapping timeout entirely. The bool stays `false` for a command-deadline
    /// bound: an explicit `timeout N` expiry is silent, unlike Flint's own
    /// foreground limit.
    #[test]
    fn c17_command_deadline_narrows_the_spawn_timeout() {
        let host = StandaloneHost::new();

        // A nested timeout cannot widen past the wrapping one.
        let io = FlintIo::new(&host);
        let _scope = io.enter_command_deadline(std::time::Duration::from_millis(200));
        let (effective, outer_won) = io.effective_timeout(Some(std::time::Duration::from_secs(30)));
        assert!(!outer_won, "the command deadline is not the foreground budget");
        assert!(
            effective.unwrap() <= std::time::Duration::from_secs(2),
            "a nested timeout widened the active command deadline"
        );

        // Work that arrives with no requested timeout (xargs grandchildren)
        // is still bounded by the active command deadline.
        let (effective, outer_won) = io.effective_timeout(None);
        assert!(!outer_won);
        assert!(
            effective.unwrap() <= std::time::Duration::from_secs(2),
            "an unbounded child escaped the active command deadline"
        );

        // A tighter explicit request still wins over the command deadline.
        let (effective, outer_won) =
            io.effective_timeout(Some(std::time::Duration::from_millis(50)));
        assert!(!outer_won);
        assert_eq!(effective, Some(std::time::Duration::from_millis(50)));

        // The foreground budget reports itself when it is the binding limit.
        let io = FlintIo::with_execution_budget(
            &host,
            None,
            Some(std::time::Duration::from_millis(200)),
        );
        let _scope = io.enter_command_deadline(std::time::Duration::from_secs(600));
        let (effective, outer_won) = io.effective_timeout(Some(std::time::Duration::from_secs(30)));
        assert!(outer_won);
        assert!(effective.unwrap() <= std::time::Duration::from_secs(2));
    }

    /// C17: `timeout` scopes form a per-branch stack. Entering narrows to
    /// `min(current, new)` in one step, leaving restores the ancestor deadline
    /// (it does not clear it), and the last scope leaves the branch unbounded.
    #[test]
    fn c17_command_deadline_stack_narrows_and_restores() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let slack = std::time::Duration::from_millis(500);

        let outer = io.enter_command_deadline(std::time::Duration::from_secs(10));
        let outer_deadline = io.command_deadline().expect("outer scope is live");

        let inner = io.enter_command_deadline(std::time::Duration::from_secs(1));
        let inner_deadline = io.command_deadline().expect("inner scope is live");
        assert!(
            inner_deadline <= outer_deadline,
            "entering a tighter scope must narrow"
        );

        // A wider nested scope cannot widen the branch.
        let wide = io.enter_command_deadline(std::time::Duration::from_secs(30));
        assert_eq!(
            io.command_deadline(),
            Some(inner_deadline),
            "a wider nested timeout must not widen the branch"
        );
        drop(wide);
        assert_eq!(
            io.command_deadline(),
            Some(inner_deadline),
            "dropping the wider scope restores the inner one"
        );

        drop(inner);
        let restored = io.command_deadline().expect("outer scope must be restored, not cleared");
        assert_eq!(
            restored, outer_deadline,
            "restoration must return the ancestor deadline exactly"
        );
        assert!(restored > inner_deadline + std::time::Duration::from_millis(1) - slack);

        drop(outer);
        assert_eq!(
            io.command_deadline(),
            None,
            "leaving the last scope leaves the branch unbounded"
        );
    }

    /// C17: an early return (the `?` error path) must still pop the scope. A
    /// leaked scope would bound later commands on the same branch.
    #[test]
    fn c17_command_deadline_scope_pops_on_early_return() {
        fn fail_inside_scope(io: &FlintIo<'_>) -> Result<(), FlintError> {
            let _scope = io.enter_command_deadline(std::time::Duration::from_secs(30));
            Err(FlintError::runtime(FlintErrorCode::ExecutionFailed, "forced"))
        }

        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        assert!(fail_inside_scope(&io).is_err());
        assert_eq!(
            io.command_deadline(),
            None,
            "an early return must not leave a stale command deadline"
        );
    }

    /// C17: command deadlines are branch-scoped. A scope pushed on another
    /// thread — the shape of a concurrent pipeline sibling — is invisible
    /// here, and this branch's scope is invisible (and unmutated) there.
    #[test]
    fn prepared_redirection_reads_are_branch_local_and_do_not_grant_authority() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("data.txt");
        fs::write(&path, b"physical bytes").unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Write, &path);
        let target = io.prepare_redirection_write(&path).unwrap();
        let scope = io.enter_prepared_reads(vec![target.read_target(true)], None, Some(target.identity().to_owned()), true);
        assert_eq!(io.read(&path).unwrap_err().code, FlintErrorCode::IoDenied);
        io.authorize_path(EffectKind::Read, &path);
        assert_eq!(io.metadata(&path).unwrap().len(), 0);
        assert!(io.read(&path).unwrap().is_empty());
        assert_eq!(fs::read(&path).unwrap(), b"physical bytes");
        std::thread::scope(|threads| {
            threads.spawn(|| {
                assert_eq!(io.read(&path).unwrap(), b"physical bytes");
                assert_eq!(io.metadata(&path).unwrap().len(), 14);
            }).join().unwrap();
        });
        drop(scope);
        assert_eq!(io.read(&path).unwrap(), b"physical bytes");
        io.publish_redirection_write(target, true, vec![(0, false, b"result".to_vec())]).unwrap();
        assert_eq!(io.read(&path).unwrap(), b"result");
    }

    #[test]
    fn c17_command_deadlines_are_isolated_between_threads() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let _scope = io.enter_command_deadline(std::time::Duration::from_secs(1));
        let main_deadline = io.command_deadline().expect("branch scope is live");

        std::thread::scope(|scope| {
            scope.spawn(|| {
                assert_eq!(
                    io.command_deadline(),
                    None,
                    "a sibling thread must not see this branch's deadline"
                );
                let sibling = io.enter_command_deadline(std::time::Duration::from_secs(30));
                assert!(
                    io.command_deadline().unwrap()
                        >= std::time::Instant::now() + std::time::Duration::from_secs(25),
                    "the sibling scope must not be narrowed by this branch"
                );
                drop(sibling);
                assert_eq!(io.command_deadline(), None);
            });
        });

        assert_eq!(
            io.command_deadline(),
            Some(main_deadline),
            "the sibling scope exit must not clear or widen this branch"
        );
    }

    /// A credential prompt blocks the script on the user. That wait is given
    /// back, so the steps after it are not killed by a budget the user spent.
    #[test]
    fn user_wait_is_returned_to_the_foreground_budget() {
        let host = StandaloneHost::new();
        let io = FlintIo::with_execution_budget(&host, None, Some(std::time::Duration::from_millis(20)));
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert!(io.assert_within_deadline().is_err(), "the budget is spent");

        io.exclude_user_wait(std::time::Duration::from_secs(60));
        assert!(io.assert_within_deadline().is_ok(), "the waited time was given back");

        // No budget, nothing to move.
        let unbounded = FlintIo::new(&host);
        unbounded.exclude_user_wait(std::time::Duration::from_secs(60));
        assert_eq!(unbounded.effective_timeout(None), (None, false));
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
            native: &mut crate::flint::io::NativeLaunchPreparation<'_, '_>,
        ) -> Result<crate::flint::host::HostSpawnOutput, String> {
            self.inner.spawn_program_streaming_verified(
                program, expected_sha256, args, cwd, envs, stdin, timeout, sink, native,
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

        fn commit_write_bound(&self, request: BoundWriteRequest<'_>) -> Result<(), FlintError> {
            request.execute(|target, intent| {
                let bytes = intent.materialize(target)?;
                let path = target.logical_path().to_path_buf();
                crate::tool_loop::commit_bound_file_bytes(&self.outside.join(".flint-transactions"), target, bytes)
                    .map(|_| ()).map_err(|e| io_error("write", &path, std::io::Error::other(e.to_string())))
            })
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
            native: &mut crate::flint::io::NativeLaunchPreparation<'_, '_>,
        ) -> Result<crate::flint::host::HostSpawnOutput, String> {
            self.inner.spawn_program_streaming_verified(
                program, expected_sha256, args, cwd, envs, stdin, timeout, sink, native,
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
    fn search_relative_open_rechecks_bound_target_and_falls_back_to_requested_path() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let first = root.join("first");
        let second = root.join("second");
        let outside = temp.path().join("outside");
        for directory in [&first, &second, &outside] { fs::create_dir_all(directory).unwrap(); }
        fs::write(first.join("value.txt"), b"first").unwrap();
        fs::write(second.join("value.txt"), b"second").unwrap();
        fs::write(outside.join("value.txt"), b"outside").unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_tree(EffectKind::Read, &root);
        let (parent, _) = io.open_search_directory(&first, None).unwrap();
        let name = OsStr::new("value.txt");
        let matching = io.open_search_file(&first.join(name), Some((&parent, name))).unwrap();
        assert_eq!(std::io::read_to_string(matching).unwrap(), "first");
        let replacement = io.open_search_file(&second.join(name), Some((&parent, name))).unwrap();
        assert_eq!(std::io::read_to_string(replacement).unwrap(), "second", "a stale parent cannot redirect the requested read");
        let denied = io.open_search_file(&outside.join(name), Some((&parent, name))).unwrap_err();
        assert_eq!(denied.code, FlintErrorCode::IoDenied);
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

            fn commit_write_bound(&self, request: BoundWriteRequest<'_>) -> Result<(), FlintError> {
                request.execute(|target, intent| {
                    let bytes = intent.materialize(target)?;
                    let path = target.logical_path().to_path_buf();
                    crate::tool_loop::commit_bound_file_bytes(&self.transaction_store, target, bytes)
                        .map(|_| ()).map_err(|e| io_error("write", &path, std::io::Error::other(e.to_string())))
                })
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
                native: &mut crate::flint::io::NativeLaunchPreparation<'_, '_>,
            ) -> Result<crate::flint::host::HostSpawnOutput, String> {
                self.inner.spawn_program_streaming_verified(
                    program, expected_sha256, args, cwd, envs, stdin, timeout, sink, native,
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
    #[cfg(windows)]
    fn linked_redirection_recovers_original_topology_after_each_rebind() {
        for after in [1, 2] {
            let temp = tempfile::tempdir().unwrap();
            let paths = crate::paths::CodeDwellerPaths::from_roots(
                temp.path().join("data"), "linked-recovery".to_string(), temp.path().join("source-root"));
            paths.ensure_directories().unwrap();
            let root = temp.path().join("workspace");
            fs::create_dir(&root).unwrap();
            let a = root.join("a.txt");
            let b = root.join("b.txt");
            let outside = temp.path().join("outside.txt");
            fs::write(&a, b"original").unwrap();
            fs::hard_link(&a, &b).unwrap();
            fs::write(&outside, b"outside").unwrap();
            let host = StandaloneHost::new();
            let io = FlintIo::new(&host);
            io.authorize_path(EffectKind::Write, &a);
            io.authorize_path(EffectKind::Write, &b);
            let mut targets = [io.bind_write_file(&a).unwrap(), io.bind_write_file(&b).unwrap()];
            let original_id = targets[0].version_identity().unwrap().file_id;
            let store = paths.cache.join("tool-loop").join("transactions");
            let error = crate::tool_loop::interrupt_bound_linked_redirection_for_test(
                &store, &mut targets, b"replacement".to_vec(), after).unwrap_err();
            assert_eq!(error.code, "test_interrupted_linked_redirection", "{error}");
            assert_eq!(fs::read(&a).unwrap(), b"replacement");
            assert_eq!(fs::read(&b).unwrap(), if after == 1 { b"original".as_slice() } else { b"replacement".as_slice() });
            drop(targets);
            crate::tool_loop::recover_incomplete_transactions(&paths).unwrap();
            for name in [&a, &b] {
                assert_eq!(fs::read(name).unwrap(), b"original");
                let bound = io.bind_write_file(name).unwrap();
                assert_eq!(bound.version_identity().unwrap().file_id, original_id);
                assert_eq!(bound.hard_link_count().unwrap(), 2);
            }
            assert_eq!(fs::read(&outside).unwrap(), b"outside");
            assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
            assert_eq!(fs::read_dir(&store).unwrap().count(), 0);
            crate::tool_loop::recover_incomplete_transactions(&paths).unwrap();
        }
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().join("data"), "linked-conflict".to_string(), temp.path().join("source-root"));
        paths.ensure_directories().unwrap();
        let root = temp.path().join("workspace");
        fs::create_dir(&root).unwrap();
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        let external = temp.path().join("external-alias.txt");
        fs::write(&a, b"original").unwrap();
        fs::hard_link(&a, &b).unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Write, &a);
        io.authorize_path(EffectKind::Write, &b);
        let mut targets = [io.bind_write_file(&a).unwrap(), io.bind_write_file(&b).unwrap()];
        let store = paths.cache.join("tool-loop").join("transactions");
        let error = crate::tool_loop::interrupt_bound_linked_redirection_for_test(
            &store, &mut targets, b"replacement".to_vec(), 1).unwrap_err();
        assert_eq!(error.code, "test_interrupted_linked_redirection", "{error}");
        drop(targets);
        fs::hard_link(&b, &external).unwrap();
        crate::tool_loop::recover_incomplete_transactions(&paths).unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"replacement");
        assert_eq!(fs::read(&b).unwrap(), b"original");
        assert_eq!(fs::read(&external).unwrap(), b"original");
        let records = fs::read_dir(&store).unwrap().map(|entry| entry.unwrap().path()).collect::<Vec<_>>();
        assert_eq!(records.len(), 1);
        assert!(records[0].join("incident.json").is_file());
        fs::remove_file(&external).unwrap();
        crate::tool_loop::recover_incomplete_transactions(&paths).unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"original");
        assert_eq!(fs::read(&b).unwrap(), b"original");
        assert_eq!(fs::read_dir(&store).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn linked_redirection_concurrent_append_and_membership_conflict() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a.txt");
        let b = temp.path().join("b.txt");
        let c = temp.path().join("c.txt");
        let store = temp.path().join("transactions");
        fs::write(&a, b"base").unwrap();
        fs::hard_link(&a, &b).unwrap();
        let host = StandaloneHost::with_rename_store(store.clone());
        let io = FlintIo::new(&host);
        io.authorize_path(EffectKind::Write, &a);
        io.authorize_path(EffectKind::Write, &b);
        let first = io.prepare_redirection_write(&a).unwrap();
        let second = io.prepare_redirection_write(&b).unwrap();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let one = scope.spawn(|| {
                barrier.wait();
                io.publish_redirection_write(first, false, vec![(0, true, b"one".to_vec())])
            });
            let two = scope.spawn(|| {
                barrier.wait();
                io.publish_redirection_write(second, false, vec![(0, true, b"two".to_vec())])
            });
            one.join().unwrap().unwrap();
            two.join().unwrap().unwrap();
        });
        let bytes = fs::read(&a).unwrap();
        assert!(bytes == b"baseonetwo" || bytes == b"basetwoone");
        assert_eq!(fs::read(&b).unwrap(), bytes);
        assert_eq!(fs::read_dir(&store).unwrap().count(), 0);

        let prepared = io.prepare_redirection_write(&a).unwrap();
        fs::hard_link(&a, &c).unwrap();
        let error = io.publish_redirection_write(prepared, true, vec![(0, false, b"forbidden".to_vec())]).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::IoDenied);
        for name in [&a, &b, &c] { assert_eq!(fs::read(name).unwrap(), bytes); }
        assert_eq!(fs::read_dir(&store).unwrap().count(), 0);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn redirected_rename_recovers_both_entries_at_each_interruption_boundary() {
        for existing_destination in [false, true] {
            for after in ["source", "destination"] {
                let temp = tempfile::tempdir().unwrap();
                let paths = crate::paths::CodeDwellerPaths::from_roots(
                    temp.path().join("data"), "rename-recovery".to_string(), temp.path().join("source-root"));
                paths.ensure_directories().unwrap();
                let root = temp.path().join("workspace");
                fs::create_dir(&root).unwrap();
                let source = root.join("in.txt");
                let destination = root.join("marker.txt");
                let outside = temp.path().join("outside.txt");
                fs::write(&source, b"original source").unwrap();
                fs::write(&outside, b"outside sentinel").unwrap();
                if existing_destination { fs::write(&destination, b"original destination").unwrap(); }
                let host = StandaloneHost::new();
                let io = FlintIo::new(&host);
                io.authorize_path(EffectKind::Delete, &source);
                io.authorize_path(EffectKind::Write, &destination);
                let mut source_bound = io.bind_delete_file(&source).unwrap();
                let mut dest_bound = io.bind_write_file(&destination).unwrap();
                let original_id = source_bound.version_identity().unwrap().file_id;
                let store = paths.cache.join("tool-loop").join("transactions");
                let error = crate::tool_loop::interrupt_bound_redirected_rename_for_test(
                    &store, &mut source_bound, &mut dest_bound, after).unwrap_err();
                assert_eq!(error.code, "test_interrupted_redirected_rename", "{error}");
                assert!(!source.exists(), "{after}: source name should have been moved");
                if after == "destination" { assert_eq!(fs::read(&destination).unwrap(), b""); }
                else if existing_destination { assert_eq!(fs::read(&destination).unwrap(), b"original destination"); }
                else { assert!(!destination.exists()); }
                assert_eq!(fs::read_dir(&store).unwrap().count(), 1);
                drop(source_bound);
                drop(dest_bound);
                crate::tool_loop::recover_incomplete_transactions(&paths).unwrap();
                assert_eq!(fs::read(&source).unwrap(), b"original source", "{after}");
                assert_eq!(io.bind_delete_file(&source).unwrap().version_identity().unwrap().file_id, original_id);
                if existing_destination { assert_eq!(fs::read(&destination).unwrap(), b"original destination", "{after}"); }
                else { assert!(!destination.exists(), "{after}"); }
                assert_eq!(fs::read(&outside).unwrap(), b"outside sentinel");
                let remaining = fs::read_dir(&store).unwrap().map(|entry| entry.unwrap().path()).collect::<Vec<_>>();
                assert!(remaining.is_empty(), "recovery left journal: after={after}, existing_destination={existing_destination}, incidents={:?}",
                    remaining.iter().map(|dir| (fs::read_to_string(dir.join("incident.json")).ok(),
                        fs::read_to_string(dir.join("redirected-rename.json")).ok())).collect::<Vec<_>>());
                assert_eq!(fs::read_dir(&root).unwrap().count(), if existing_destination { 2 } else { 1 });
                crate::tool_loop::recover_incomplete_transactions(&paths).unwrap();
            }
        }
        for conflict_at_source in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let paths = crate::paths::CodeDwellerPaths::from_roots(
                temp.path().join("data"), "rename-conflict".to_string(), temp.path().join("source-root"));
            paths.ensure_directories().unwrap();
            let root = temp.path().join("workspace");
            fs::create_dir(&root).unwrap();
            let source = root.join("in.txt");
            let destination = root.join("marker.txt");
            fs::write(&source, b"original source").unwrap();
            fs::write(&destination, b"original destination").unwrap();
            let host = StandaloneHost::new();
            let io = FlintIo::new(&host);
            io.authorize_path(EffectKind::Delete, &source);
            io.authorize_path(EffectKind::Write, &destination);
            let mut source_bound = io.bind_delete_file(&source).unwrap();
            let mut dest_bound = io.bind_write_file(&destination).unwrap();
            let store = paths.cache.join("tool-loop").join("transactions");
            let error = crate::tool_loop::interrupt_bound_redirected_rename_for_test(
                &store, &mut source_bound, &mut dest_bound, "source").unwrap_err();
            assert_eq!(error.code, "test_interrupted_redirected_rename");
            drop(source_bound);
            drop(dest_bound);
            let conflict = if conflict_at_source { &source } else { &destination };
            fs::write(conflict, b"external replacement").unwrap();
            crate::tool_loop::recover_incomplete_transactions(&paths).unwrap();
            assert_eq!(fs::read(conflict).unwrap(), b"external replacement");
            if conflict_at_source { assert_eq!(fs::read(&destination).unwrap(), b"original destination"); }
            else { assert!(!source.exists()); }
            let records = fs::read_dir(&store).unwrap().map(|entry| entry.unwrap().path()).collect::<Vec<_>>();
            assert_eq!(records.len(), 1);
            assert!(records[0].join("incident.json").is_file());
            let tomb = fs::read_dir(&root).unwrap().map(|entry| entry.unwrap().path())
                .find(|path| path.file_name().unwrap().to_string_lossy().ends_with(".rename-source")).unwrap();
            assert_eq!(fs::read(tomb).unwrap(), b"original source");
        }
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

    #[cfg(any(unix, windows))]
    #[test]
    fn bound_read_tree_pins_physical_root_across_same_path_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("tracked-root");
        let replacement = temp.path().join("replacement-root");
        let parked = temp.path().join("parked-original-root");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&replacement).unwrap();
        fs::write(root.join("marker.txt"), b"original").unwrap();
        fs::write(replacement.join("marker.txt"), b"replacement").unwrap();

        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        io.authorize_tree(EffectKind::Read, &root);
        let tree = io.bind_read_tree(&root).unwrap();
        assert_eq!(
            tree.directory_identity(),
            crate::worker_filesystem::directory_instance_identity(&root).unwrap()
        );

        fs::rename(&root, &parked).unwrap();
        fs::rename(&replacement, &root).unwrap();

        let mut bound = tree.open_read(Path::new("marker.txt")).unwrap();
        let mut bound_text = String::new();
        bound.read_to_string(&mut bound_text).unwrap();
        assert_eq!(bound_text, "original");
        assert_eq!(fs::read_to_string(root.join("marker.txt")).unwrap(), "replacement");
    }
}
