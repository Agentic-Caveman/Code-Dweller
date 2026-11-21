#[cfg(not(flint_supply_build))]
use flate2::write::GzEncoder;
#[cfg(not(flint_supply_build))]
use flate2::Compression;
use flint_core::{ErrorCode, FlintError};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};
#[cfg(not(flint_supply_build))]
use std::io::Write;
use std::path::{Component, Path, PathBuf};

#[cfg(not(flint_supply_build))]
pub(crate) fn create_zip(entries: Vec<ArchiveEntry>) -> Result<Vec<u8>, FlintError> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for entry in entries {
        match entry {
            ArchiveEntry::Directory(name) => {
                let options = zip::write::SimpleFileOptions::default()
                    .last_modified_time(zip::DateTime::default())
                    .unix_permissions(0o755);
                writer
                    .add_directory(path_text(&name)?, options)
                    .map_err(archive_error)?;
            }
            ArchiveEntry::File(name, bytes) => {
                let options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated)
                    .last_modified_time(zip::DateTime::default())
                    .unix_permissions(0o644);
                writer
                    .start_file(path_text(&name)?, options)
                    .map_err(archive_error)?;
                writer.write_all(&bytes).map_err(archive_error)?;
            }
        }
    }
    Ok(writer.finish().map_err(archive_error)?.into_inner())
}

#[cfg(not(flint_supply_build))]
pub(crate) fn create_tar(entries: Vec<ArchiveEntry>, gzip: bool) -> Result<Vec<u8>, FlintError> {
    let mut builder = tar::Builder::new(Vec::new());
    builder.mode(tar::HeaderMode::Deterministic);
    for entry in entries {
        match entry {
            ArchiveEntry::Directory(name) => {
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(tar::EntryType::Directory);
                header.set_size(0);
                header.set_mode(0o755);
                header.set_mtime(0);
                header.set_cksum();
                let mut name = path_text(&name)?;
                if !name.ends_with('/') {
                    name.push('/');
                }
                builder
                    .append_data(&mut header, name, std::io::empty())
                    .map_err(archive_error)?;
            }
            ArchiveEntry::File(name, bytes) => {
                let mut header = tar::Header::new_gnu();
                header.set_size(bytes.len() as u64);
                header.set_mode(0o644);
                header.set_mtime(0);
                header.set_cksum();
                builder
                    .append_data(&mut header, path_text(&name)?, bytes.as_slice())
                    .map_err(archive_error)?;
            }
        }
    }
    builder.finish().map_err(archive_error)?;
    let mut tar = builder.into_inner().map_err(archive_error)?;
    const RECORD_SIZE: usize = 512 * 20;
    if tar.len() % RECORD_SIZE != 0 {
        tar.resize(tar.len().div_ceil(RECORD_SIZE) * RECORD_SIZE, 0);
    }
    if !gzip {
        return Ok(tar);
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&tar).map_err(archive_error)?;
    encoder.finish().map_err(archive_error)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ArchiveEntry {
    Directory(PathBuf),
    File(PathBuf, Vec<u8>),
}

#[cfg(not(flint_supply_build))]
impl ArchiveEntry {
    pub(crate) fn path(&self) -> &Path {
        match self { Self::Directory(path) | Self::File(path, _) => path }
    }

    pub(crate) fn is_directory(&self) -> bool { matches!(self, Self::Directory(_)) }
}

#[derive(Debug)]
enum PlannedEntry {
    Directory,
    File(Vec<u8>),
}

#[cfg(not(flint_supply_build))]
pub(crate) fn extract_zip(bytes: &[u8], entry_limit: u64, byte_limit: u64) -> Result<Vec<ArchiveEntry>, FlintError> {
    extract_zip_entries(bytes, entry_limit, byte_limit, false)
}

#[cfg(any(all(test, feature = "symbols"), flint_supply_build))]
pub(crate) fn extract_component_zip(bytes: &[u8], entry_limit: u64, byte_limit: u64) -> Result<Vec<ArchiveEntry>, FlintError> {
    extract_zip_entries(bytes, entry_limit, byte_limit, true)
}

fn extract_zip_entries(bytes: &[u8], entry_limit: u64, byte_limit: u64, reject_duplicates: bool) -> Result<Vec<ArchiveEntry>, FlintError> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(archive_error)?;
    if archive.len() as u64 > entry_limit { return Err(limit_error("archive entry limit exceeded")); }
    let mut entries = BTreeMap::new(); let mut total = 0u64;
    let mut names = BTreeSet::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(archive_error)?;
        let path = safe_path(entry.name())?;
        if reject_duplicates && !names.insert(path.to_string_lossy().to_ascii_lowercase()) {
            return Err(unsafe_entry(&format!("duplicate normalized component member: {}", path.display())));
        }
        let kind = entry.unix_mode().map(|mode| mode & 0o170000).unwrap_or(0);
        if entry.is_dir() || kind == 0o040000 {
            insert_entry(&mut entries, path, PlannedEntry::Directory)?;
            continue;
        }
        if !matches!(kind, 0 | 0o100000) { return Err(unsafe_entry(entry.name())); }
        total = total.checked_add(entry.size()).ok_or_else(|| limit_error("archive size overflow"))?;
        if total > byte_limit { return Err(limit_error("archive expansion limit exceeded")); }
        let mut content = Vec::new(); entry.read_to_end(&mut content).map_err(archive_error)?;
        insert_entry(&mut entries, path, PlannedEntry::File(content))?;
    }
    finish_plan(entries)
}

#[cfg(not(flint_supply_build))]
pub(crate) fn extract_tar(bytes: &[u8], gzip: bool, entry_limit: u64, byte_limit: u64) -> Result<Vec<ArchiveEntry>, FlintError> {
    extract_tar_entries(bytes, gzip, entry_limit, byte_limit, false)
}

#[cfg(flint_supply_build)]
pub(crate) fn extract_component_tar_gzip(bytes: &[u8], entry_limit: u64, byte_limit: u64) -> Result<Vec<ArchiveEntry>, FlintError> {
    extract_tar_entries(bytes, true, entry_limit, byte_limit, true)
}

#[cfg(flint_supply_build)]
pub(crate) fn extract_component_gzip(bytes: &[u8], path: &Path, byte_limit: u64) -> Result<Vec<ArchiveEntry>, FlintError> {
    let path = safe_path(&path.to_string_lossy())?;
    let mut content = Vec::new();
    flate2::read::GzDecoder::new(bytes).take(byte_limit.saturating_add(1))
        .read_to_end(&mut content).map_err(archive_error)?;
    if content.len() as u64 > byte_limit { return Err(limit_error("gzip expansion limit exceeded")); }
    Ok(vec![ArchiveEntry::File(path, content)])
}

#[cfg(all(feature = "release-tools", not(flint_supply_build)))]
pub(crate) fn component_executable_paths(manifest: &flint_symbols::ComponentManifest, bytes: &[u8]) -> Result<BTreeSet<PathBuf>, FlintError> {
    use flint_symbols::ArchiveFormat;
    let (entry_limit, byte_limit) = crate::symbol_host::component_archive_limits(manifest);
    match manifest.archive_format {
        ArchiveFormat::Zip => {
            let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(archive_error)?;
            if archive.len() as u64 > entry_limit { return Err(limit_error("component metadata entry limit exceeded")); }
            let mut executables = BTreeSet::new();
            for index in 0..archive.len() {
                let entry = archive.by_index(index).map_err(archive_error)?;
                if !entry.is_dir() && entry.unix_mode().is_some_and(|mode| mode & 0o111 != 0) {
                    executables.insert(safe_path(entry.name())?);
                }
            }
            Ok(executables)
        }
        ArchiveFormat::TarXz => tar_executable_paths(
            lzma_rust2::XzReader::new(Cursor::new(bytes), false), entry_limit, byte_limit),
        ArchiveFormat::TarGzip => tar_executable_paths(
            flate2::read::GzDecoder::new(bytes), entry_limit, byte_limit),
        ArchiveFormat::Gzip | ArchiveFormat::Files => Ok(BTreeSet::new()),
    }
}

#[cfg(all(feature = "release-tools", not(flint_supply_build)))]
fn tar_executable_paths<R: Read>(reader: R, entry_limit: u64, byte_limit: u64) -> Result<BTreeSet<PathBuf>, FlintError> {
    let mut archive = tar::Archive::new(reader.take(byte_limit.saturating_add(1)));
    let mut executables = BTreeSet::new();
    let mut count = 0u64;
    let mut total = 0u64;
    for entry in archive.entries().map_err(archive_error)? {
        let entry = entry.map_err(archive_error)?;
        count += 1;
        if count > entry_limit { return Err(limit_error("component metadata entry limit exceeded")); }
        total = total.checked_add(entry.size()).ok_or_else(|| limit_error("component metadata size overflow"))?;
        if total > byte_limit { return Err(limit_error("component metadata size exceeded")); }
        if entry.header().entry_type().is_file() && entry.header().mode().map_err(archive_error)? & 0o111 != 0 {
            executables.insert(safe_path(&entry.path().map_err(archive_error)?.to_string_lossy())?);
        }
    }
    Ok(executables)
}

fn extract_tar_entries(bytes: &[u8], gzip: bool, entry_limit: u64, byte_limit: u64, reject_duplicates: bool) -> Result<Vec<ArchiveEntry>, FlintError> {
    extract_tar_entries_with_omissions(bytes, gzip, entry_limit, byte_limit, reject_duplicates, &BTreeMap::new())
}

fn extract_tar_entries_with_omissions(bytes: &[u8], gzip: bool, entry_limit: u64, byte_limit: u64, reject_duplicates: bool, omitted_links: &BTreeMap<PathBuf, String>) -> Result<Vec<ArchiveEntry>, FlintError> {
    let reader: Box<dyn Read> = if gzip { Box::new(flate2::read::GzDecoder::new(bytes)) } else { Box::new(Cursor::new(bytes)) };
    let mut archive = tar::Archive::new(reader);
    extract_tar_archive(&mut archive, entry_limit, byte_limit, reject_duplicates, omitted_links, &[])
}

fn extract_tar_archive<R: Read>(archive: &mut tar::Archive<R>, entry_limit: u64, byte_limit: u64, reject_duplicates: bool, omitted_links: &BTreeMap<PathBuf, String>, selected_prefixes: &[PathBuf]) -> Result<Vec<ArchiveEntry>, FlintError> {
    let mut entries = BTreeMap::new(); let mut count = 0u64; let mut total = 0u64;
    let mut names = BTreeSet::new();
    let mut omitted = BTreeSet::new();
    for entry in archive.entries().map_err(archive_error)? {
        let mut entry = entry.map_err(archive_error)?; count = count.checked_add(1).ok_or_else(|| limit_error("archive entry count overflow"))?; if count > entry_limit { return Err(limit_error("archive entry limit exceeded")); }
        let kind = entry.header().entry_type();
        let path = safe_path(&entry.path().map_err(archive_error)?.to_string_lossy())?;
        let selected = selected_prefixes.is_empty() || selected_prefixes.iter().any(|prefix| path.starts_with(prefix));
        if reject_duplicates && selected && !names.insert(path.to_string_lossy().to_ascii_lowercase()) {
            return Err(unsafe_entry(&format!("duplicate normalized component member: {}", path.display())));
        }
        if kind.is_dir() {
            if selected { insert_entry(&mut entries, path, PlannedEntry::Directory)?; }
            continue;
        }
        if kind.is_symlink() {
            if let Some(expected) = omitted_links.get(&path) {
                let target = entry.link_name().map_err(archive_error)?;
                if target.as_ref().is_some_and(|target| target.to_string_lossy() == expected.as_str()) {
                    omitted.insert(path);
                    continue;
                }
            }
        }
        if !kind.is_file() { return Err(unsafe_entry("link or special TAR entry")); }
        total = total.checked_add(entry.size()).ok_or_else(|| limit_error("archive size overflow"))?; if total > byte_limit { return Err(limit_error("archive expansion limit exceeded")); }
        if !selected { continue; }
        let mut content = Vec::new(); entry.read_to_end(&mut content).map_err(archive_error)?;
        insert_entry(&mut entries, path, PlannedEntry::File(content))?;
    }
    if omitted.len() != omitted_links.len() { return Err(unsafe_entry("missing approved component link omission")); }
    finish_plan(entries)
}

/// Bounded `.tar.xz` extraction. Decompression runs through `lzma-rust2`
/// with a hard output ceiling, then every TAR entry passes the same safe-path
/// checks as plain tar before anything is returned.
#[cfg(any(all(test, feature = "symbols"), flint_supply_build))]
pub(crate) fn extract_tar_xz(bytes: &[u8], entry_limit: u64, byte_limit: u64) -> Result<Vec<ArchiveEntry>, FlintError> {
    extract_component_tar_xz(bytes, entry_limit, byte_limit, &BTreeMap::new(), &[])
}

#[cfg(any(all(test, feature = "symbols"), flint_supply_build))]
pub(crate) fn extract_component_tar_xz(bytes: &[u8], entry_limit: u64, byte_limit: u64, omitted_links: &BTreeMap<PathBuf, String>, selected_prefixes: &[PathBuf]) -> Result<Vec<ArchiveEntry>, FlintError> {
    let reader = lzma_rust2::XzReader::new(Cursor::new(bytes), false);
    let mut archive = tar::Archive::new(reader.take(byte_limit.saturating_add(1)));
    let entries = extract_tar_archive(&mut archive, entry_limit, byte_limit, true, omitted_links, selected_prefixes)?;
    let mut limited = archive.into_inner();
    // Drain only the remaining bound, including trailing padding after TAR EOF.
    std::io::copy(&mut limited, &mut std::io::sink()).map_err(archive_error)?;
    if limited.limit() == 0 {
        return Err(limit_error("xz decompression limit exceeded"));
    }
    Ok(entries)
}

#[cfg(not(flint_supply_build))]
pub(crate) fn list_zip(bytes: &[u8], entry_limit: u64) -> Result<Vec<String>, FlintError> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(archive_error)?;
    if archive.len() as u64 > entry_limit {
        return Err(limit_error("archive entry limit exceeded"));
    }
    (0..archive.len())
        .map(|index| {
            archive
                .by_index(index)
                .map(|entry| entry.name().to_string())
                .map_err(archive_error)
        })
        .collect()
}

#[cfg(not(flint_supply_build))]
pub(crate) fn list_tar(bytes: &[u8], gzip: bool, entry_limit: u64) -> Result<Vec<String>, FlintError> {
    let reader: Box<dyn Read> = if gzip {
        Box::new(flate2::read::GzDecoder::new(bytes))
    } else {
        Box::new(Cursor::new(bytes))
    };
    let mut archive = tar::Archive::new(reader);
    let mut names = Vec::new();
    for entry in archive.entries().map_err(archive_error)? {
        if names.len() as u64 >= entry_limit {
            return Err(limit_error("archive entry limit exceeded"));
        }
        names.push(
            entry
                .map_err(archive_error)?
                .path()
                .map_err(archive_error)?
                .to_string_lossy()
                .into_owned(),
        );
    }
    Ok(names)
}

fn insert_entry(entries: &mut BTreeMap<PathBuf, PlannedEntry>, path: PathBuf, entry: PlannedEntry) -> Result<(), FlintError> {
    if let Some(existing) = entries.get(&path) {
        if !matches!((existing, &entry), (PlannedEntry::File(_), PlannedEntry::File(_)) | (PlannedEntry::Directory, PlannedEntry::Directory)) {
            return Err(unsafe_entry(&format!("file/directory conflict at {}", path.display())));
        }
    }
    entries.insert(path, entry);
    Ok(())
}

fn finish_plan(entries: BTreeMap<PathBuf, PlannedEntry>) -> Result<Vec<ArchiveEntry>, FlintError> {
    for path in entries.keys() {
        let mut parent = path.parent();
        while let Some(candidate) = parent.filter(|value| !value.as_os_str().is_empty()) {
            if matches!(entries.get(candidate), Some(PlannedEntry::File(_))) {
                return Err(unsafe_entry(&format!("file parent conflict at {}", candidate.display())));
            }
            parent = candidate.parent();
        }
    }
    Ok(entries.into_iter().map(|(path, entry)| match entry {
        PlannedEntry::Directory => ArchiveEntry::Directory(path),
        PlannedEntry::File(bytes) => ArchiveEntry::File(path, bytes),
    }).collect())
}

pub(crate) fn safe_path(raw: &str) -> Result<PathBuf, FlintError> {
    let normalized = raw.replace('\\', "/");
    let path = PathBuf::from(&normalized);
    if normalized.split('/').any(|component| matches!(component, "." | "..")) { return Err(unsafe_entry(raw)); }
    if path.is_absolute() || path.components().any(|part| !matches!(part, Component::Normal(_))) || raw.contains(':') { return Err(unsafe_entry(raw)); }
    if path
        .components()
        .filter_map(|part| match part { Component::Normal(value) => value.to_str(), _ => None })
        .any(is_windows_device_name)
    {
        return Err(unsafe_entry(raw));
    }
    Ok(path)
}

fn is_windows_device_name(component: &str) -> bool {
    let stem = component
        .trim_end_matches([' ', '.'])
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .map(|suffix| matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"))
            .unwrap_or(false)
}

#[cfg(not(flint_supply_build))]
fn path_text(path: &Path) -> Result<String, FlintError> { path.to_str().map(|value| value.replace('\\', "/")).ok_or_else(|| unsafe_entry("non-UTF-8 archive path")) }
pub(crate) fn unsafe_entry(path: &str) -> FlintError { FlintError::new(ErrorCode::IoDenied, format!("unsafe archive entry: {path}")).construct("archive_entry") }
fn limit_error(message: &str) -> FlintError { FlintError::new(ErrorCode::ArchiveLimitExceeded, message) }
fn archive_error(error: impl std::fmt::Display) -> FlintError { FlintError::new(ErrorCode::IoDenied, error.to_string()).construct("archive") }

#[cfg(all(test, not(flint_supply_build)))]
mod c48_tests {
    use super::*;

    #[test]
    fn unselected_distribution_docs_do_not_create_installed_path_collisions() {
        let bytes = tar_with(&[
            ("bundle/rustc/bin/rustc", tar::EntryType::Regular, b"compiler"),
            ("bundle/rust-docs/fn.Pointer.html", tar::EntryType::Regular, b"upper docs"),
            ("bundle/rust-docs/fn.pointer.html", tar::EntryType::Regular, b"lower docs"),
        ]);
        let mut archive = tar::Archive::new(Cursor::new(&bytes));
        let plan = extract_tar_archive(&mut archive, 10, 100, true, &BTreeMap::new(), &[PathBuf::from("bundle/rustc")]).unwrap();
        assert_eq!(plan, vec![ArchiveEntry::File(PathBuf::from("bundle/rustc/bin/rustc"), b"compiler".to_vec())]);
    }

    #[test]
    fn selected_component_payloads_still_validate_and_account_for_skipped_members() {
        let bytes = tar_with(&[
            ("bundle/rustc/bin/rustc", tar::EntryType::Regular, b"compiler"),
            ("bundle/rust-docs/large", tar::EntryType::Regular, b"excluded docs"),
        ]);
        let prefixes = [PathBuf::from("bundle/rustc")];
        let mut archive = tar::Archive::new(Cursor::new(&bytes));
        let plan = extract_tar_archive(&mut archive, 10, 100, true, &BTreeMap::new(), &prefixes).unwrap();
        assert_eq!(plan, vec![ArchiveEntry::File(PathBuf::from("bundle/rustc/bin/rustc"), b"compiler".to_vec())]);
        let mut archive = tar::Archive::new(Cursor::new(&bytes));
        assert!(extract_tar_archive(&mut archive, 10, 8, true, &BTreeMap::new(), &prefixes).is_err());
        let unsafe_bytes = tar_with(&[("bundle/rust-docs/link", tar::EntryType::Link, b"")]);
        let mut archive = tar::Archive::new(Cursor::new(&unsafe_bytes));
        assert!(extract_tar_archive(&mut archive, 10, 100, true, &BTreeMap::new(), &prefixes).is_err());
    }

    #[test]
    fn approved_link_omissions_never_follow_links_or_accept_other_targets() {
        let path = PathBuf::from("node/bin/npm");
        let target = "../lib/node_modules/npm/bin/npm-cli.js";
        let omissions = BTreeMap::from([(path.clone(), target.to_string())]);
        let archive = |link_target: &str, link_kind: tar::EntryType| {
            let mut builder = tar::Builder::new(Vec::new());
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(link_kind);
            header.set_size(0);
            header.set_mode(0o777);
            header.set_cksum();
            builder.append_link(&mut header, &path, link_target).unwrap();
            let mut header = tar::Header::new_gnu();
            header.set_size(4);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, "node/bin/node", b"node".as_slice()).unwrap();
            builder.into_inner().unwrap()
        };
        let bytes = archive(target, tar::EntryType::Symlink);
        assert!(extract_tar(&bytes, false, 10, 100).is_err());
        let entries = extract_tar_entries_with_omissions(&bytes, false, 10, 100, true, &omissions).unwrap();
        assert_eq!(entries, vec![ArchiveEntry::File(PathBuf::from("node/bin/node"), b"node".to_vec())]);
        for bytes in [archive("../../outside", tar::EntryType::Symlink), archive(target, tar::EntryType::Link)] {
            assert!(extract_tar_entries_with_omissions(&bytes, false, 10, 100, true, &omissions).is_err());
        }
        let unexpected = BTreeMap::from([(PathBuf::from("node/bin/npx"), target.to_string())]);
        assert!(extract_tar_entries_with_omissions(&bytes, false, 10, 100, true, &unexpected).is_err());
    }

    #[cfg(feature = "symbols")]
    #[test]
    fn component_zip_rejects_case_collisions_without_changing_command_extraction() {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in ["Entry", "entry"] {
            writer.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(b"same").unwrap();
        }
        let bytes = writer.finish().unwrap().into_inner();
        assert!(extract_zip(&bytes, 10, 100).is_ok());
        assert!(extract_component_zip(&bytes, 10, 100).is_err());
    }

    #[cfg(feature = "symbols")]
    #[test]
    fn tar_xz_extraction_is_bounded_and_rejects_traversal() {
        // The `tar` crate refuses to even append `..` names, so build a raw
        // ustar entry by hand for the traversal case.
        let mut header = [0u8; 512];
        let name = b"../escape.txt";
        header[..name.len()].copy_from_slice(name);
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        header[124..136].copy_from_slice(b"00000000001\0");
        header[156] = b'0';
        for byte in &mut header[148..156] {
            *byte = b' ';
        }
        let checksum: u32 = header.iter().map(|byte| *byte as u32).sum();
        let text = format!("{checksum:06o}\0 ");
        header[148..156].copy_from_slice(text.as_bytes());
        let mut raw_tar = header.to_vec();
        raw_tar.extend_from_slice(b"x");
        raw_tar.extend(std::iter::repeat_n(0u8, 511));

        assert!(extract_tar(&raw_tar, false, 10, 4096).is_err());

        // A well-formed tar.xz archive extracts exactly its members.
        let mut builder = tar::Builder::new(Vec::new());
        let mut good_header = tar::Header::new_gnu();
        good_header.set_size(2);
        good_header.set_mode(0o644);
        good_header.set_cksum();
        builder
            .append_data(&mut good_header, "fine.txt", Cursor::new(b"ok".as_slice()))
            .unwrap();
        let tar = builder.into_inner().unwrap();
        let mut writer = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::default()).unwrap();
        writer.write_all(&tar).unwrap();
        let xz = writer.finish().unwrap();
        let extracted = extract_tar_xz(&xz, 100, 1024 * 1024).unwrap();
        assert_eq!(extracted.len(), 1);
        assert_eq!(extracted[0], ArchiveEntry::File(PathBuf::from("fine.txt"), b"ok".to_vec()));

        // A small expansion beyond a small ceiling exercises the same bound.
        let big_tar = vec![0u8; 64 * 1024];
        let mut writer = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::default()).unwrap();
        writer.write_all(&big_tar).unwrap();
        let bomb = writer.finish().unwrap();
        let error = extract_tar_xz(&bomb, 100_000, 4096).unwrap_err();
        assert_eq!(error.code, ErrorCode::ArchiveLimitExceeded);
        assert_eq!(error.message, "xz decompression limit exceeded");
    }

    fn tar_with(entries: &[(&str, tar::EntryType, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, kind, bytes) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(*kind);
            header.set_size(bytes.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, name, *bytes).unwrap();
        }
        builder.into_inner().unwrap()
    }

    #[test]
    fn c48_tar_keeps_empty_directories_in_the_extraction_plan() {
        let bytes = tar_with(&[("empty/", tar::EntryType::Directory, b"")]);
        let plan = extract_tar(&bytes, false, u64::MAX, u64::MAX).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].path(), Path::new("empty"));
        assert!(plan[0].is_directory());
    }

    #[test]
    fn c48_preflight_rejects_file_parent_conflicts() {
        let bytes = tar_with(&[
            ("foo", tar::EntryType::Regular, b"file"),
            ("foo/bar.txt", tar::EntryType::Regular, b"child"),
        ]);
        assert!(extract_tar(&bytes, false, u64::MAX, u64::MAX).is_err());
    }

    #[test]
    fn c48_zip_rejects_unix_symlink_metadata() {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer.add_symlink("link", "target", zip::write::SimpleFileOptions::default()).unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        assert!(extract_zip(&bytes, u64::MAX, u64::MAX).is_err());
    }

    #[test]
    fn c48_duplicate_regular_file_uses_the_later_entry() {
        let bytes = tar_with(&[
            ("same.txt", tar::EntryType::Regular, b"first"),
            ("same.txt", tar::EntryType::Regular, b"second"),
        ]);
        let plan = extract_tar(&bytes, false, u64::MAX, u64::MAX).unwrap();
        assert_eq!(plan, vec![ArchiveEntry::File(PathBuf::from("same.txt"), b"second".to_vec())]);
    }

    #[test]
    fn c48_tar_rejects_links_and_special_types() {
        for kind in [
            tar::EntryType::Symlink,
            tar::EntryType::Link,
            tar::EntryType::Char,
            tar::EntryType::Block,
            tar::EntryType::Fifo,
        ] {
            let bytes = tar_with(&[("special", kind, b"")]);
            assert!(extract_tar(&bytes, false, u64::MAX, u64::MAX).is_err(), "{kind:?}");
        }
    }

    #[test]
    fn c48_paths_reject_absolute_unc_mixed_and_dot_components() {
        for path in ["/absolute", "C:/drive", "//server/share", "..\\escape", "a/./b"] {
            assert!(safe_path(path).is_err(), "{path}");
        }
    }
}
