//! WS-B Tier 2: archives and integrity, built on crates over in-memory
//! buffers so every filesystem effect still flows through `FlintIo`.
//!
//! Builtin archives are *safer* than external ones: extraction targets get
//! zip-slip checks (no absolute entries, no `..` escapes) before a single
//! byte is written, and the protected-boundary policy sees every write.

use super::{
    builtins::{operands, BuiltinContext, CommandResult},
    error::{FlintError, FlintErrorCode},
    io::resolve_path,
};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};

const ARCHIVE_CAP_BYTES: u64 = 512 * 1024 * 1024;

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

/// Reject archive entry names that would land outside the extraction root.
fn safe_entry_path(root: &Path, entry: &str) -> Result<PathBuf, FlintError> {
    let entry_path = Path::new(entry);
    if entry_path.is_absolute() || entry.contains(':') {
        return Err(archive_error(format!(
            "archive entry {entry} has an absolute path; extraction refused (zip-slip)"
        )));
    }
    let mut target = root.to_path_buf();
    for component in entry_path.components() {
        match component {
            Component::Normal(name) => target.push(name),
            Component::CurDir => {}
            _ => {
                return Err(archive_error(format!(
                    "archive entry {entry} escapes the extraction directory; refused (zip-slip)"
                )))
            }
        }
    }
    Ok(target)
}

pub struct TarPlan {
    pub create: bool,
    pub extract: bool,
    pub list: bool,
    pub gzip: bool,
    pub file: Option<String>,
    pub directory: Option<String>,
    pub members: Vec<String>,
}

pub fn parse_tar(args: &[String]) -> Result<TarPlan, FlintError> {
    let mut plan = TarPlan {
        create: false,
        extract: false,
        list: false,
        gzip: false,
        file: None,
        directory: None,
        members: Vec::new(),
    };
    let mut expect_file = false;
    let mut expect_directory = false;
    for arg in args {
        if expect_file {
            plan.file = Some(arg.clone());
            expect_file = false;
            continue;
        }
        if expect_directory {
            plan.directory = Some(arg.clone());
            expect_directory = false;
            continue;
        }
        if arg == "-C" {
            expect_directory = true;
            continue;
        }
        let cluster = arg.strip_prefix('-').unwrap_or(arg);
        let is_flag_cluster = arg.starts_with('-')
            || (!plan.create && !plan.extract && !plan.list && plan.members.is_empty()
                && cluster.chars().all(|flag| "cxtzfv".contains(flag)));
        if is_flag_cluster && !cluster.is_empty() {
            for flag in cluster.chars() {
                match flag {
                    'c' => plan.create = true,
                    'x' => plan.extract = true,
                    't' => plan.list = true,
                    'z' => plan.gzip = true,
                    'f' => expect_file = true,
                    'v' => {}
                    other => {
                        return Err(FlintError::runtime(
                            FlintErrorCode::UnsupportedConstruct,
                            format!("tar supports -c -x -t -z -f -C; got -{other}"),
                        ))
                    }
                }
            }
            continue;
        }
        plan.members.push(arg.clone());
    }
    if expect_file {
        return Err(archive_error("tar: -f requires an archive name"));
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
    Ok(plan)
}

/// Paths this tar invocation reads and writes; the executor authorizes them.
pub fn tar_effects(args: &[String]) -> (Vec<String>, Vec<String>) {
    let Ok(plan) = parse_tar(args) else {
        return (Vec::new(), Vec::new());
    };
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    let target_dir = plan.directory.clone().unwrap_or_else(|| ".".to_string());
    if plan.create {
        if let Some(file) = &plan.file {
            writes.push(file.clone());
        }
        reads.extend(plan.members.clone());
    } else {
        if let Some(file) = &plan.file {
            reads.push(file.clone());
        }
        if plan.extract {
            writes.push(target_dir);
        }
    }
    (reads, writes)
}

pub fn tar(
    args: &[String],
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let plan = parse_tar(args)?;
    if plan.create {
        return tar_create(&plan, context);
    }
    let archive_bytes = match &plan.file {
        Some(file) => context.io.read(&resolve_path(context.cwd, file))?,
        None => stdin.to_vec(),
    };
    let raw = if plan.gzip || looks_gzip(&archive_bytes) {
        let decoder = flate2::read::GzDecoder::new(Cursor::new(&archive_bytes));
        let mut out = Vec::new();
        decoder
            .take(ARCHIVE_CAP_BYTES)
            .read_to_end(&mut out)
            .map_err(|error| archive_error(format!("tar: gzip decode failed: {error}")))?;
        out
    } else {
        archive_bytes
    };
    let mut archive = ::tar::Archive::new(Cursor::new(raw));
    let entries = archive
        .entries()
        .map_err(|error| archive_error(format!("tar: unreadable archive: {error}")))?;
    if plan.list {
        let mut out = String::new();
        for entry in entries {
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
    for entry in entries {
        let entry = entry.map_err(|error| archive_error(format!("tar: {error}")))?;
        let name = entry
            .path()
            .map_err(|error| archive_error(format!("tar: {error}")))?
            .to_string_lossy()
            .to_string();
        let target = safe_entry_path(&root, &name)?;
        if entry.header().entry_type().is_dir() {
            context.io.create_dir_all(&target)?;
            continue;
        }
        if !entry.header().entry_type().is_file() {
            // Symlinks/devices inside archives are a containment hazard.
            return Err(archive_error(format!(
                "tar: entry {name} is not a regular file or directory; extraction refused"
            )));
        }
        if let Some(parent) = target.parent() {
            context.io.create_dir_all(parent)?;
        }
        let mut bytes = Vec::new();
        entry
            .take(ARCHIVE_CAP_BYTES)
            .read_to_end(&mut bytes)
            .map_err(|error| archive_error(format!("tar: {error}")))?;
        context.io.write(&target, &bytes, false)?;
    }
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
    let absolute = resolve_path(context.cwd, member);
    let name = member.trim_end_matches(['/', '\\']).replace('\\', "/");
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

/// Paths a zip invocation reads and writes; the executor authorizes them.
pub fn zip_effects(args: &[String]) -> (Vec<String>, Vec<String>) {
    let members: Vec<String> = operands(args, &[]).iter().map(|value| value.to_string()).collect();
    match members.split_first() {
        Some((archive, rest)) => (rest.to_vec(), vec![archive.clone()]),
        None => (Vec::new(), Vec::new()),
    }
}

/// Paths an unzip invocation reads and writes; the executor authorizes them.
pub fn unzip_effects(args: &[String]) -> (Vec<String>, Vec<String>) {
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    let mut index = 0usize;
    let mut directory = ".".to_string();
    while index < args.len() {
        match args[index].as_str() {
            "-d" => {
                index += 1;
                if let Some(dir) = args.get(index) {
                    directory = dir.clone();
                }
            }
            "-l" => {}
            value if !value.starts_with('-') => reads.push(value.to_string()),
            _ => {}
        }
        index += 1;
    }
    if !args.iter().any(|arg| arg == "-l") {
        writes.push(directory);
    }
    (reads, writes)
}

pub fn zip(
    args: &[String],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    for arg in args {
        if arg.starts_with('-') && !matches!(arg.as_str(), "-r" | "-q") {
            return Err(FlintError::runtime(
                FlintErrorCode::UnsupportedConstruct,
                format!("zip supports -r and -q; got {arg}"),
            ));
        }
    }
    let members: Vec<String> = operands(args, &[]).iter().map(|value| value.to_string()).collect();
    let Some((archive_name, inputs)) = members.split_first() else {
        return Ok(CommandResult::failure("zip: missing archive name\n"));
    };
    if inputs.is_empty() {
        return Ok(CommandResult::failure("zip: nothing to do\n"));
    }
    let mut writer = ::zip::ZipWriter::new(Cursor::new(Vec::new()));
    for member in inputs {
        append_zip_member(context, &mut writer, member)?;
    }
    let cursor = writer
        .finish()
        .map_err(|error| archive_error(format!("zip: {error}")))?;
    context.io.write(
        &resolve_path(context.cwd, archive_name),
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
    let absolute = resolve_path(context.cwd, member);
    let name = member.trim_end_matches(['/', '\\']).replace('\\', "/");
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
    let mut archive_name = None;
    let mut directory = ".".to_string();
    let mut list_only = false;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "-d" => {
                index += 1;
                directory = args
                    .get(index)
                    .cloned()
                    .ok_or_else(|| archive_error("unzip: -d requires a directory"))?;
            }
            "-l" => list_only = true,
            "-q" | "-o" => {}
            value if !value.starts_with('-') => archive_name = Some(value.to_string()),
            other => {
                return Err(FlintError::runtime(
                    FlintErrorCode::UnsupportedConstruct,
                    format!("unzip supports -d -l -q -o; got {other}"),
                ))
            }
        }
        index += 1;
    }
    let Some(archive_name) = archive_name else {
        return Ok(CommandResult::failure("unzip: missing archive name\n"));
    };
    let bytes = context.io.read(&resolve_path(context.cwd, &archive_name))?;
    let mut archive = ::zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| archive_error(format!("unzip: {error}")))?;
    if list_only {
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
    let root = resolve_path(context.cwd, &directory);
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|error| archive_error(format!("unzip: {error}")))?;
        let name = entry.name().to_string();
        let target = safe_entry_path(&root, &name)?;
        if entry.is_dir() {
            context.io.create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            context.io.create_dir_all(parent)?;
        }
        let mut bytes = Vec::new();
        entry
            .take(ARCHIVE_CAP_BYTES)
            .read_to_end(&mut bytes)
            .map_err(|error| archive_error(format!("unzip: {error}")))?;
        context.io.write(&target, &bytes, false)?;
    }
    Ok(CommandResult::success(Vec::new()))
}

// --- hashes ------------------------------------------------------------------

pub fn hash_sum(
    algorithm: &str,
    args: &[String],
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let files = operands(args, &[]);
    let mut out = String::new();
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
    if files.is_empty() {
        out.push_str(&format!("{}  -\n", digest_of(stdin)));
    } else {
        for file in files {
            let bytes = if file == "-" {
                stdin.to_vec()
            } else {
                context.io.read(&resolve_path(context.cwd, file))?
            };
            out.push_str(&format!("{}  {file}\n", digest_of(&bytes)));
        }
    }
    Ok(CommandResult::success(out.into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_slip_entries_are_refused() {
        let root = Path::new("extract");
        assert!(safe_entry_path(root, "ok/nested.txt").is_ok());
        assert!(safe_entry_path(root, "../escape.txt").is_err());
        assert!(safe_entry_path(root, "a/../../escape.txt").is_err());
        assert!(safe_entry_path(root, "C:/absolute.txt").is_err());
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
}
