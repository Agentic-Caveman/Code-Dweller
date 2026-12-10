//! WS-B Tier 2: archives and integrity, built on crates over in-memory
//! buffers so every filesystem effect still flows through `FlintIo`.
//!
//! Builtin archives are *safer* than external ones: extraction targets get
//! zip-slip checks (no absolute entries, no `..` escapes) before a single
//! byte is written, and the protected-boundary policy sees every write.

use super::{
    builtins::{
        operand_failure, operands, read_one_input, reject_unknown_flags, BuiltinContext,
        CommandResult, InputRead,
    },
    error::{FlintError, FlintErrorCode},
    io::resolve_path,
};
use std::io::{Cursor, Read, Write};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

fn archive_error(message: impl Into<String>) -> FlintError {
    FlintError::runtime(FlintErrorCode::ExecutionFailed, message)
}

/// A member the broker will not follow, in a writer that can only store
/// contents.
///
/// Listing tools report such an entry and move on, because naming it is
/// truthful and following it is the only thing refused. An archive has no
/// equivalent: it either stores what is behind the link -- reaching outside the
/// tree being archived -- or produces a file that claims a member it does not
/// hold. So this one refuses, and says which member and why, instead of letting
/// the walk die further in on a bare undeclared-effect denial.
fn unarchivable_link_error(tool: &str, member: &str) -> FlintError {
    archive_error(format!(
        "{tool}: {member} is a link out of the tree being archived; \
         archive the target directly, or exclude it"
    ))
}

fn safe_relative_entry_path(entry: &str) -> Result<PathBuf, FlintError> {
    let normalized = entry.replace('\\', "/");
    if normalized.split('/').any(|component| matches!(component, "." | "..")) {
        return Err(archive_error(format!("archive entry {entry} escapes the extraction directory; refused (zip-slip)")));
    }
    let entry_path = Path::new(&normalized);
    if entry_path.is_absolute() || entry.contains(':') {
        return Err(archive_error(format!(
            "archive entry {entry} has an absolute path; extraction refused (zip-slip)"
        )));
    }
    let mut target = PathBuf::new();
    for component in entry_path.components() {
        match component {
            Component::Normal(name) => target.push(name),
            _ => {
                return Err(archive_error(format!(
                    "archive entry {entry} escapes the extraction directory; refused (zip-slip)"
                )))
            }
        }
    }
    Ok(target)
}

fn archive_creation_name(member: &str) -> Option<String> {
    let path = safe_relative_entry_path(member.trim_end_matches(['/', '\\'])).ok()?;
    path.file_name()
        .map(|_| path.to_string_lossy().replace('\\', "/"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExtractionEntry {
    Directory(PathBuf),
    File(PathBuf, Vec<u8>),
}

impl ExtractionEntry {
    fn path(&self) -> &Path { match self { Self::Directory(path) | Self::File(path, _) => path } }
    fn is_directory(&self) -> bool { matches!(self, Self::Directory(_)) }
}

enum PlannedEntry { Directory, File(Vec<u8>) }

fn read_accounted<R, F>(reader: &mut R, total: &mut u64, checkpoint: &mut F, tool: &str) -> Result<Vec<u8>, FlintError>
where
    R: Read,
    F: FnMut() -> Result<(), FlintError>,
{
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        checkpoint()?;
        let read = reader.read(&mut chunk).map_err(|error| archive_error(format!("{tool}: {error}")))?;
        if read == 0 { return Ok(bytes); }
        *total = total.checked_add(read as u64).ok_or_else(|| archive_error(format!("{tool}: expanded byte count overflow")))?;
        bytes.extend_from_slice(&chunk[..read]);
    }
}

fn insert_planned(entries: &mut BTreeMap<PathBuf, PlannedEntry>, path: PathBuf, entry: PlannedEntry) -> Result<(), FlintError> {
    if let Some(existing) = entries.get(&path) {
        if !matches!((existing, &entry), (PlannedEntry::Directory, PlannedEntry::Directory) | (PlannedEntry::File(_), PlannedEntry::File(_))) {
            return Err(archive_error(format!("archive file/directory conflict at {}", path.display())));
        }
    }
    entries.insert(path, entry);
    Ok(())
}

fn finish_extraction_plan(entries: BTreeMap<PathBuf, PlannedEntry>) -> Result<Vec<ExtractionEntry>, FlintError> {
    for path in entries.keys() {
        let mut parent = path.parent();
        while let Some(candidate) = parent.filter(|value| !value.as_os_str().is_empty()) {
            if matches!(entries.get(candidate), Some(PlannedEntry::File(_))) {
                return Err(archive_error(format!("archive file parent conflict at {}", candidate.display())));
            }
            parent = candidate.parent();
        }
    }
    let mut entries = entries;
    let parents = entries.keys().flat_map(|path| {
        let mut current = path.parent();
        let mut parents = Vec::new();
        while let Some(parent) = current.filter(|value| !value.as_os_str().is_empty()) {
            parents.push(parent.to_path_buf());
            current = parent.parent();
        }
        parents
    }).collect::<Vec<_>>();
    for parent in parents { entries.entry(parent).or_insert(PlannedEntry::Directory); }
    Ok(entries.into_iter().map(|(path, entry)| match entry {
        PlannedEntry::Directory => ExtractionEntry::Directory(path),
        PlannedEntry::File(bytes) => ExtractionEntry::File(path, bytes),
    }).collect())
}

fn decode_tar_entries<F>(bytes: &[u8], gzip: bool, mut checkpoint: F) -> Result<Vec<ExtractionEntry>, FlintError>
where F: FnMut() -> Result<(), FlintError> {
    let reader: Box<dyn Read> = if gzip { Box::new(flate2::read::GzDecoder::new(bytes)) } else { Box::new(Cursor::new(bytes)) };
    let mut archive = ::tar::Archive::new(reader);
    let mut planned = BTreeMap::new();
    let mut _entry_count = 0u64;
    let mut _expanded_bytes = 0u64;
    for entry in archive.entries().map_err(|error| archive_error(format!("tar: unreadable archive: {error}")))? {
        checkpoint()?;
        let mut entry = entry.map_err(|error| archive_error(format!("tar: {error}")))?;
        _entry_count = _entry_count.checked_add(1).ok_or_else(|| archive_error("tar: entry count overflow"))?;
        let name = entry.path().map_err(|error| archive_error(format!("tar: {error}")))?.to_string_lossy().to_string();
        let path = safe_relative_entry_path(&name)?;
        let kind = entry.header().entry_type();
        if kind.is_dir() { insert_planned(&mut planned, path, PlannedEntry::Directory)?; continue; }
        if !kind.is_file() { return Err(archive_error(format!("tar: entry {name} is not a regular file or directory; extraction refused"))); }
        let content = read_accounted(&mut entry, &mut _expanded_bytes, &mut checkpoint, "tar")?;
        insert_planned(&mut planned, path, PlannedEntry::File(content))?;
    }
    finish_extraction_plan(planned)
}

fn decode_zip_entries<F>(archive: &mut ::zip::ZipArchive<Cursor<Vec<u8>>>, mut checkpoint: F) -> Result<Vec<ExtractionEntry>, FlintError>
where F: FnMut() -> Result<(), FlintError> {
    let mut planned = BTreeMap::new();
    let mut _entry_count = 0u64;
    let mut _expanded_bytes = 0u64;
    for index in 0..archive.len() {
        checkpoint()?;
        let mut entry = archive.by_index(index).map_err(|error| archive_error(format!("unzip: {error}")))?;
        _entry_count = _entry_count.checked_add(1).ok_or_else(|| archive_error("unzip: entry count overflow"))?;
        let path = safe_relative_entry_path(entry.name())?;
        let kind = entry.unix_mode().map(|mode| mode & 0o170000).unwrap_or(0);
        if entry.is_dir() || kind == 0o040000 { insert_planned(&mut planned, path, PlannedEntry::Directory)?; continue; }
        if !matches!(kind, 0 | 0o100000) { return Err(archive_error(format!("unzip: entry {} has an unsupported filesystem type", entry.name()))); }
        let content = read_accounted(&mut entry, &mut _expanded_bytes, &mut checkpoint, "unzip")?;
        insert_planned(&mut planned, path, PlannedEntry::File(content))?;
    }
    finish_extraction_plan(planned)
}

fn preflight_and_publish(root: &Path, entries: &[ExtractionEntry], context: &mut BuiltinContext<'_>) -> Result<(), FlintError> {
    let mut existing_directories = BTreeSet::new();
    for entry in entries {
        let target = root.join(entry.path());
        match context.io.extraction_target_kind(&target)? {
            Some(is_directory) if is_directory != entry.is_directory() => return Err(archive_error(format!("archive entry conflicts with existing filesystem object: {}", target.display()))),
            Some(true) => { existing_directories.insert(target); }
            _ => {}
        }
    }
    let mut published = Vec::new();
    for entry in entries {
        let target = root.join(entry.path());
        let result = match entry {
            ExtractionEntry::Directory(_) => context.io.create_dir_all(&target),
            ExtractionEntry::File(_, bytes) => {
                target.parent().map_or(Ok(()), |parent| context.io.create_dir_all(parent))
                    .and_then(|_| context.io.write(&target, bytes, false))
            }
        };
        if let Err(error) = result {
            if published.is_empty() { return Err(error); }
            return Err(partial_publication_error(error, published));
        }
        if !existing_directories.contains(&target) { published.push(target); }
    }
    Ok(())
}

fn partial_publication_error(error: FlintError, published: Vec<PathBuf>) -> FlintError {
    archive_error(format!("archive extraction partially published {} path(s) before failure: {error}", published.len()))
        .with_partial_mutations(published)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchivePlan {
    Tar(TarPlan),
    Zip(ZipPlan),
    Unzip(UnzipPlan),
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ArchiveEffects {
    pub file_reads: Vec<String>,
    pub tree_reads: Vec<String>,
    pub file_writes: Vec<String>,
    pub tree_writes: Vec<String>,
}

impl ArchivePlan {
    pub fn effects(&self) -> ArchiveEffects {
        let mut effects = ArchiveEffects::default();
        match self {
            Self::Tar(plan) if plan.create => {
                effects.file_writes.extend(plan.file.iter().cloned());
                effects.tree_reads.extend(plan.members.iter().cloned());
            }
            Self::Tar(plan) => {
                effects.file_reads.extend(plan.file.iter().cloned());
                if plan.extract {
                    effects
                        .tree_writes
                        .push(plan.directory.clone().unwrap_or_else(|| ".".to_string()));
                }
            }
            Self::Zip(plan) => {
                effects.file_writes.push(plan.archive.clone());
                effects.tree_reads.extend(plan.members.iter().cloned());
            }
            Self::Unzip(plan) => {
                effects.file_reads.push(plan.archive.clone());
                if !plan.list {
                    effects.tree_writes.push(plan.directory.clone());
                }
            }
        }
        effects
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipPlan {
    pub archive: String,
    pub members: Vec<String>,
    pub recursive: bool,
    pub quiet: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnzipPlan {
    pub archive: String,
    pub directory: String,
    pub list: bool,
    pub verbose: bool,
    pub quiet: bool,
    pub overwrite: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TarPlan {
    pub create: bool,
    pub extract: bool,
    pub list: bool,
    pub gzip: bool,
    pub verbose: bool,
    pub file: Option<String>,
    pub directory: Option<String>,
    pub members: Vec<String>,
}

pub fn parse_plan(name: &str, args: &[String]) -> Result<Option<ArchivePlan>, FlintError> {
    match name {
        "tar" => Ok(Some(ArchivePlan::Tar(parse_tar(args)?))),
        "zip" => Ok(Some(ArchivePlan::Zip(parse_zip(args)?))),
        "unzip" => Ok(Some(ArchivePlan::Unzip(parse_unzip(args)?))),
        _ => Ok(None),
    }
}

pub fn parse_tar(args: &[String]) -> Result<TarPlan, FlintError> {
    let mut plan = TarPlan {
        create: false,
        extract: false,
        list: false,
        gzip: false,
        verbose: false,
        file: None,
        directory: None,
        members: Vec::new(),
    };
    let mut expect_file = false;
    let mut expect_directory = false;
    let mut options = true;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if expect_file {
            if arg.is_empty() || (arg.starts_with('-') && arg != "-") {
                return Err(archive_error("tar: -f requires an archive name"));
            }
            plan.file = Some(arg.clone());
            expect_file = false;
            index += 1;
            continue;
        }
        if expect_directory {
            if arg.is_empty() || (arg.starts_with('-') && arg != "-") {
                return Err(archive_error("tar: -C requires a directory"));
            }
            plan.directory = Some(arg.clone());
            expect_directory = false;
            index += 1;
            continue;
        }
        if options && arg == "--" {
            options = false;
            index += 1;
            continue;
        }
        if options && arg == "-C" {
            if plan.directory.is_some() {
                return Err(archive_error("tar accepts one -C directory"));
            }
            expect_directory = true;
            index += 1;
            continue;
        }
        let cluster = arg.strip_prefix('-').unwrap_or(arg);
        let clustered = options
            && !cluster.is_empty()
            && cluster.chars().all(|flag| "cxtzfv".contains(flag))
            && (arg.starts_with('-') || (!plan.create && !plan.extract && !plan.list && plan.members.is_empty()));
        if clustered {
            for flag in cluster.chars() {
                match flag {
                    'c' => plan.create = true,
                    'x' => plan.extract = true,
                    't' => plan.list = true,
                    'z' => plan.gzip = true,
                    'v' => plan.verbose = true,
                    'f' => {
                        if plan.file.is_some() || expect_file {
                            return Err(archive_error("tar accepts one -f archive"));
                        }
                        expect_file = true;
                    }
                    _ => unreachable!(),
                }
            }
            index += 1;
            continue;
        }
        if options && arg.starts_with('-') && arg != "-" {
            return Err(FlintError::runtime(
                FlintErrorCode::UnsupportedConstruct,
                format!("tar supports -c -x -t -z -f -C -v; got {arg}"),
            ));
        }
        plan.members.push(arg.clone());
        index += 1;
    }
    if expect_file {
        return Err(archive_error("tar: -f requires an archive name"));
    }
    if expect_directory {
        return Err(archive_error("tar: -C requires a directory"));
    }
    let modes = [plan.create, plan.extract, plan.list]
        .iter()
        .filter(|mode| **mode)
        .count();
    if modes != 1 {
        return Err(archive_error(
            "tar: exactly one of -c, -x, -t is required",
        ));
    }
    if plan.file.is_none() {
        return Err(archive_error("tar: -f requires an archive name"));
    }
    if plan.file.as_ref().is_some_and(String::is_empty)
        || plan.members.iter().any(String::is_empty)
        || plan.directory.as_ref().is_some_and(String::is_empty)
    {
        return Err(archive_error("tar operands must not be empty"));
    }
    if plan.create {
        if plan.members.is_empty() {
            return Err(archive_error("tar: creation requires at least one member"));
        }
        if plan.directory.is_some() {
            return Err(archive_error("tar: -C is supported for extraction only"));
        }
    } else if !plan.members.is_empty() {
        return Err(archive_error("tar: extraction and listing do not accept member operands"));
    }
    if plan.list && plan.directory.is_some() {
        return Err(archive_error("tar: -C is supported for extraction only"));
    }
    Ok(plan)
}

pub fn parse_zip(args: &[String]) -> Result<ZipPlan, FlintError> {
    let mut operands = Vec::new();
    let mut options = true;
    let mut recursive = false;
    let mut quiet = false;
    for arg in args {
        if options && arg == "--" {
            options = false;
            continue;
        }
        if options && arg.starts_with('-') && arg != "-" {
            let cluster = arg.strip_prefix('-').unwrap_or_default();
            if cluster.is_empty() || !cluster.chars().all(|flag| matches!(flag, 'r' | 'q')) {
                return Err(FlintError::runtime(
                    FlintErrorCode::UnsupportedConstruct,
                    format!("zip supports -r and -q; got {arg}"),
                ));
            }
            recursive |= cluster.contains('r');
            quiet |= cluster.contains('q');
            continue;
        }
        operands.push(arg.clone());
    }
    if operands.len() < 2 {
        return Err(archive_error("zip requires an archive and at least one member"));
    }
    if operands.iter().any(String::is_empty) {
        return Err(archive_error("zip operands must not be empty"));
    }
    Ok(ZipPlan {
        archive: operands.remove(0),
        members: operands,
        recursive,
        quiet,
    })
}

pub fn parse_unzip(args: &[String]) -> Result<UnzipPlan, FlintError> {
    let mut operands = Vec::new();
    let mut directory = ".".to_string();
    let mut saw_directory = false;
    let mut list = false;
    let mut verbose = false;
    let mut quiet = false;
    let mut overwrite = false;
    let mut options = true;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if options && arg == "--" {
            options = false;
            index += 1;
            continue;
        }
        if options && arg == "-d" {
            if saw_directory {
                return Err(archive_error("unzip accepts one -d directory"));
            }
            directory = args
                .get(index + 1)
                .cloned()
                .ok_or_else(|| archive_error("unzip: -d requires a directory"))?;
            if directory.is_empty() || (directory.starts_with('-') && directory != "-") {
                return Err(archive_error("unzip: -d requires a directory"));
            }
            saw_directory = true;
            index += 2;
            continue;
        }
        if options && arg.starts_with('-') && arg != "-" {
            let cluster = arg.strip_prefix('-').unwrap_or_default();
            if cluster.is_empty() || !cluster.chars().all(|flag| matches!(flag, 'l' | 'v' | 'q' | 'o')) {
                return Err(FlintError::runtime(
                    FlintErrorCode::UnsupportedConstruct,
                    format!("unzip supports -d -l -v -q -o; got {arg}"),
                ));
            }
            list |= cluster.contains('l') || cluster.contains('v');
            verbose |= cluster.contains('v');
            quiet |= cluster.contains('q');
            overwrite |= cluster.contains('o');
            index += 1;
            continue;
        }
        operands.push(arg.clone());
        index += 1;
    }
    if operands.len() != 1 {
        return Err(archive_error("unzip requires exactly one archive"));
    }
    if operands[0].is_empty() {
        return Err(archive_error("unzip requires an archive"));
    }
    Ok(UnzipPlan {
        archive: operands.remove(0),
        directory,
        list,
        verbose,
        quiet,
        overwrite,
    })
}

pub fn tar(
    args: &[String],
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    tar_plan(&parse_tar(args)?, stdin, context)
}

pub fn run_plan(
    plan: &ArchivePlan,
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    match plan {
        ArchivePlan::Tar(plan) => tar_plan(plan, stdin, context),
        ArchivePlan::Zip(plan) => zip_plan(plan, context),
        ArchivePlan::Unzip(plan) => unzip_plan(plan, context),
    }
}

fn tar_plan(
    plan: &TarPlan,
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    if plan.create {
        return tar_create(&plan, context);
    }
    let archive_bytes = match &plan.file {
        Some(file) => context.io.read(&resolve_path(context.cwd, file))?,
        None => stdin.to_vec(),
    };
    if plan.list {
        let reader: Box<dyn Read> = if plan.gzip || looks_gzip(&archive_bytes) {
            Box::new(flate2::read::GzDecoder::new(archive_bytes.as_slice()))
        } else {
            Box::new(Cursor::new(archive_bytes.as_slice()))
        };
        let mut archive = ::tar::Archive::new(reader);
        let mut out = String::new();
        for entry in archive.entries().map_err(|error| archive_error(format!("tar: unreadable archive: {error}")))? {
            context.io.assert_within_deadline_public()?;
            let entry = entry.map_err(|error| archive_error(format!("tar: {error}")))?;
            out.push_str(&entry.path().map_err(|error| archive_error(format!("tar: {error}")))?.to_string_lossy());
            out.push('\n');
        }
        return Ok(CommandResult::success(out.into_bytes()));
    }
    // Extract.
    let root = resolve_path(
        context.cwd,
        plan.directory.as_deref().unwrap_or("."),
    );
    let entries = decode_tar_entries(&archive_bytes, plan.gzip || looks_gzip(&archive_bytes), || context.io.assert_within_deadline_public())?;
    preflight_and_publish(&root, &entries, context)?;
    Ok(CommandResult::success(Vec::new()))
}

fn looks_gzip(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b
}

fn tar_create(
    plan: &TarPlan,
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let mut builder = ::tar::Builder::new(Vec::new());
    builder.mode(::tar::HeaderMode::Deterministic);
    for member in &plan.members {
        append_tar_member(context, &mut builder, member)?;
    }
    let mut raw = builder
        .into_inner()
        .map_err(|error| archive_error(format!("tar: {error}")))?;

    // FLINT-TAR-001. GNU tar writes whole blocks: the default blocking factor
    // is 20 records of 512 bytes, so every archive is a multiple of 10240 and a
    // small one is exactly that. Flint emitted the bare 2048 bytes the builder
    // produced — readable, but not the format GNU writes, and a strict reader
    // or a byte-comparing tool sees a different artifact.
    //
    // Found by the oracle's filesystem-state comparison, which is the only
    // dimension that could have found it: stdout, stderr and exit code are all
    // identical between a padded and an unpadded archive.
    const BLOCK: usize = 512;
    const BLOCKING_FACTOR: usize = 20;
    const RECORD: usize = BLOCK * BLOCKING_FACTOR;
    if raw.len() % RECORD != 0 {
        raw.resize(raw.len().div_ceil(RECORD) * RECORD, 0);
    }
    let bytes = if plan.gzip {
        let mut encoder =
            flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder
            .write_all(&raw)
            .and_then(|_| encoder.finish())
            .map_err(|error| archive_error(format!("tar: gzip encode failed: {error}")))?
    } else {
        raw
    };
    match &plan.file {
        Some(file) => {
            context
                .io
                .write(&resolve_path(context.cwd, file), &bytes, false)?;
            Ok(CommandResult::success(Vec::new()))
        }
        None => Ok(CommandResult::success(bytes)),
    }
}

fn append_tar_member(
    context: &mut BuiltinContext<'_>,
    builder: &mut ::tar::Builder<Vec<u8>>,
    member: &str,
) -> Result<(), FlintError> {
    let name = archive_creation_name(member).ok_or_else(|| {
        archive_error(format!("tar: refusing unsafe archive member name: {member}"))
    })?;
    let absolute = resolve_path(context.cwd, member);
    let metadata = context.io.metadata(&absolute)?;
    if metadata.is_dir() {
        let mut header = ::tar::Header::new_gnu();
        header.set_entry_type(::tar::EntryType::Directory);
        header.set_size(0);
        header.set_mode(0o755);
        header.set_mtime(0);
        header.set_cksum();
        builder
            .append_data(&mut header, format!("{name}/"), std::io::empty())
            .map_err(|error| archive_error(format!("tar: {error}")))?;
        let mut entries = context
            .io
            .read_dir(&absolute)?
            .into_iter()
            .map(|entry| {
                (
                    entry.file_name().to_string_lossy().to_string(),
                    entry.followable(),
                )
            })
            .collect::<Vec<_>>();
        entries.sort();
        for (entry, followable) in entries {
            // An archive is the one caller that must not quietly omit an entry:
            // the artifact would claim to hold a tree it does not. This writer
            // stores contents, not link records, so a link out of the archived
            // tree has no truthful representation -- say which entry and why,
            // rather than failing later with an undeclared-effect denial.
            if !followable {
                return Err(unarchivable_link_error("tar", &format!("{name}/{entry}")));
            }
            append_tar_member(context, builder, &format!("{name}/{entry}"))?;
        }
        return Ok(());
    }
    let bytes = context.io.read(&absolute)?;
    let mut header = ::tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_cksum();
    builder
        .append_data(&mut header, name, Cursor::new(bytes))
        .map_err(|error| archive_error(format!("tar: {error}")))?;
    Ok(())
}

// --- zip / unzip -------------------------------------------------------------

pub fn zip(
    args: &[String],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    zip_plan(&parse_zip(args)?, context)
}

fn zip_plan(
    plan: &ZipPlan,
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let mut writer = ::zip::ZipWriter::new(Cursor::new(Vec::new()));
    for member in &plan.members {
        append_zip_member(context, &mut writer, member)?;
    }
    let cursor = writer
        .finish()
        .map_err(|error| archive_error(format!("zip: {error}")))?;
    context.io.write(
        &resolve_path(context.cwd, &plan.archive),
        &cursor.into_inner(),
        false,
    )?;
    Ok(CommandResult::success(Vec::new()))
}

fn append_zip_member(
    context: &mut BuiltinContext<'_>,
    writer: &mut ::zip::ZipWriter<Cursor<Vec<u8>>>,
    member: &str,
) -> Result<(), FlintError> {
    let options: ::zip::write::SimpleFileOptions = ::zip::write::SimpleFileOptions::default()
        .compression_method(::zip::CompressionMethod::Deflated);
    let name = archive_creation_name(member).ok_or_else(|| {
        archive_error(format!("zip: refusing unsafe archive member name: {member}"))
    })?;
    let absolute = resolve_path(context.cwd, member);
    let metadata = context.io.metadata(&absolute)?;
    if metadata.is_dir() {
        writer
            .add_directory(format!("{name}/"), options)
            .map_err(|error| archive_error(format!("zip: {error}")))?;
        let mut entries = context
            .io
            .read_dir(&absolute)?
            .into_iter()
            .map(|entry| {
                (
                    entry.file_name().to_string_lossy().to_string(),
                    entry.followable(),
                )
            })
            .collect::<Vec<_>>();
        entries.sort();
        for (entry, followable) in entries {
            // Same rule as `tar`: an archive that silently drops a member lies
            // about what it contains, so an unfollowable link is named and
            // refused instead of skipped.
            if !followable {
                return Err(unarchivable_link_error("zip", &format!("{name}/{entry}")));
            }
            append_zip_member(context, writer, &format!("{name}/{entry}"))?;
        }
        return Ok(());
    }
    let bytes = context.io.read(&absolute)?;
    writer
        .start_file(name, options)
        .and_then(|_| writer.write_all(&bytes).map_err(::zip::result::ZipError::Io))
        .map_err(|error| archive_error(format!("zip: {error}")))?;
    Ok(())
}

pub fn unzip(
    args: &[String],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    unzip_plan(&parse_unzip(args)?, context)
}

fn unzip_plan(
    plan: &UnzipPlan,
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let bytes = context.io.read(&resolve_path(context.cwd, &plan.archive))?;
    let mut archive = ::zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| archive_error(format!("unzip: {error}")))?;
    if plan.list {
        let mut out = String::new();
        for index in 0..archive.len() {
            let entry = archive
                .by_index(index)
                .map_err(|error| archive_error(format!("unzip: {error}")))?;
            out.push_str(entry.name());
            out.push('\n');
        }
        return Ok(CommandResult::success(out.into_bytes()));
    }
    let root = resolve_path(context.cwd, &plan.directory);
    let entries = decode_zip_entries(&mut archive, || context.io.assert_within_deadline_public())?;
    preflight_and_publish(&root, &entries, context)?;
    Ok(CommandResult::success(Vec::new()))
}

// --- hashes ------------------------------------------------------------------

/// `md5sum` / `sha256sum`: digest every operand, in argument order.
///
/// C33 / B-13. The reference (GNU coreutils 8.32) does not stop at the first
/// unreadable operand. It digests everything it *can* read, writes those lines,
/// reports each failure on stderr, and exits nonzero:
///
/// ```text
///   md5sum a missing b   reference: <a>, "md5sum: missing: No such file...", <b>, exit 1
///                        was:      aborts at `missing`, discarding <a>
/// ```
///
/// The abort was the less safe of the two behaviours, not the safer one: it
/// silently dropped digests the caller asked for, so the output depended on
/// which operand happened to fail. Continuation plus a nonzero status is what
/// fails closed — `operand_failure` gives the status, and `$?` / `&&` see it.
///
/// A broker denial still aborts (FLINT-DIRREAD-001): `read_one_input`
/// propagates `IoDenied` through the `?`, so an authorization refusal never
/// becomes a recoverable operand error.
pub fn hash_sum(
    algorithm: &str,
    args: &[String],
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    // Checksums read no flags, so an unrecognised one is a refusal. Dropping it
    // and digesting the remaining operands would report SUCCESS for a command
    // the reference rejects.
    reject_unknown_flags(algorithm, args, &[])?;
    let files = operands(args, &[]);
    let digest_of = |bytes: &[u8]| -> String {
        match algorithm {
            "sha256sum" => {
                use sha2::Digest;
                format!("{:x}", sha2::Sha256::digest(bytes))
            }
            _ => {
                use md5::Digest;
                format!("{:x}", md5::Md5::digest(bytes))
            }
        }
    };
    let mut out = String::new();
    let mut stderr: Vec<u8> = Vec::new();
    let mut status = 0;
    // No operand at all digests stdin, labelled `-`. That is NOT the same as an
    // operand list containing only `/dev/null`.
    let sources: Vec<Option<&str>> = if files.is_empty() {
        vec![None]
    } else {
        files.iter().copied().map(Some).collect()
    };
    let mut remaining_stdin = stdin;
    for source in sources {
        // The line ends in the operand EXACTLY as written, so `/dev/stdin`
        // labels itself `/dev/stdin` rather than being normalised to `-`.
        let label = source.unwrap_or("-");
        let input = if matches!(source, None | Some("-") | Some("/dev/stdin")) {
            std::mem::take(&mut remaining_stdin)
        } else { stdin };
        match read_one_input(source, input, context)? {
            InputRead::Bytes(bytes) => out.push_str(&format!("{}  {label}\n", digest_of(&bytes))),
            InputRead::Failed { name, failure } => {
                let reported = operand_failure(algorithm, &name, &failure);
                stderr.extend(reported.stderr);
                status = reported.status;
            }
        }
    }
    let mut result = CommandResult::success(out.into_bytes());
    result.stderr = stderr;
    result.status = status;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_slip_entries_are_refused() {
        assert!(safe_relative_entry_path("ok/nested.txt").is_ok());
        assert!(safe_relative_entry_path("../escape.txt").is_err());
        assert!(safe_relative_entry_path("a/../../escape.txt").is_err());
        assert!(safe_relative_entry_path("C:/absolute.txt").is_err());
    }

    #[test]
    fn tar_flag_clusters_parse_with_and_without_dash() {
        let plan = parse_tar(&["czf".to_string(), "out.tgz".to_string(), "src".to_string()]).unwrap();
        assert!(plan.create && plan.gzip);
        assert_eq!(plan.file.as_deref(), Some("out.tgz"));
        assert_eq!(plan.members, vec!["src".to_string()]);

        let extract = parse_tar(&[
            "-xzf".to_string(),
            "out.tgz".to_string(),
            "-C".to_string(),
            "dest".to_string(),
        ])
        .unwrap();
        assert!(extract.extract && extract.gzip);
        assert_eq!(extract.directory.as_deref(), Some("dest"));
    }

    fn tar_with(entries: &[(&str, ::tar::EntryType, &[u8])]) -> Vec<u8> {
        let mut builder = ::tar::Builder::new(Vec::new());
        for (name, kind, bytes) in entries {
            let mut header = ::tar::Header::new_gnu();
            header.set_entry_type(*kind);
            header.set_size(bytes.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, name, *bytes).unwrap();
        }
        builder.into_inner().unwrap()
    }

    #[test]
    fn c48_tar_preflight_keeps_empty_directories() {
        let plan = decode_tar_entries(&tar_with(&[("empty/", ::tar::EntryType::Directory, b"")]), false, || Ok(())).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].path(), Path::new("empty"));
        assert!(plan[0].is_directory());
    }

    #[test]
    fn c48_tar_preflight_rejects_file_parent_conflicts() {
        let bytes = tar_with(&[
            ("foo", ::tar::EntryType::Regular, b"file"),
            ("foo/bar.txt", ::tar::EntryType::Regular, b"child"),
        ]);
        assert!(decode_tar_entries(&bytes, false, || Ok(())).is_err());
    }

    #[test]
    fn c48_duplicate_regular_file_uses_the_later_entry() {
        let bytes = tar_with(&[
            ("same.txt", ::tar::EntryType::Regular, b"first"),
            ("same.txt", ::tar::EntryType::Regular, b"second"),
        ]);
        let plan = decode_tar_entries(&bytes, false, || Ok(())).unwrap();
        assert_eq!(plan, vec![ExtractionEntry::File(PathBuf::from("same.txt"), b"second".to_vec())]);
    }

    #[test]
    fn c48_partial_publication_error_names_committed_paths() {
        let paths = vec![PathBuf::from("out/a.txt"), PathBuf::from("out/b.txt")];
        let error = partial_publication_error(archive_error("device failure"), paths.clone());
        assert_eq!(error.partial_mutations, paths);
        assert!(error.message.contains("partially published 2 path(s)"));
        assert!(error.message.contains("device failure"));
    }

    #[test]
    fn c48_zip_rejects_unix_symlink_metadata() {
        let mut writer = ::zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer.add_symlink("link", "target", ::zip::write::SimpleFileOptions::default()).unwrap();
        let mut archive = ::zip::ZipArchive::new(writer.finish().unwrap()).unwrap();
        assert!(decode_zip_entries(&mut archive, || Ok(())).is_err());
    }

    #[test]
    fn c48_tar_rejects_links_and_special_types() {
        for kind in [
            ::tar::EntryType::Symlink,
            ::tar::EntryType::Link,
            ::tar::EntryType::Char,
            ::tar::EntryType::Block,
            ::tar::EntryType::Fifo,
        ] {
            let bytes = tar_with(&[("special", kind, b"")]);
            assert!(decode_tar_entries(&bytes, false, || Ok(())).is_err(), "{kind:?}");
        }
    }

    #[test]
    fn c48_paths_reject_absolute_unc_mixed_and_dot_components() {
        for path in ["/absolute", "C:/drive", "//server/share", "..\\escape", "a/./b"] {
            assert!(safe_relative_entry_path(path).is_err(), "{path}");
        }
    }

    #[test]
    fn c48_large_member_checks_the_deadline_while_accounting_bytes() {
        let payload = vec![b'x'; 130 * 1024];
        let bytes = tar_with(&[("large.bin", ::tar::EntryType::Regular, &payload)]);
        let mut checkpoints = 0;
        let plan = decode_tar_entries(&bytes, false, || {
            checkpoints += 1;
            Ok(())
        }).unwrap();
        assert_eq!(plan, vec![ExtractionEntry::File(PathBuf::from("large.bin"), payload)]);
        assert!(checkpoints >= 4, "entry plus each bounded read must checkpoint: {checkpoints}");
    }
}
