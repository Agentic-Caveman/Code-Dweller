use crate::filesystem::FileSystem;
use flint_core::{ErrorCode, FlintError};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryType { File, Directory }

struct FindOptions<'a> {
    name: Option<&'a str>,
    entry_type: Option<EntryType>,
    max_depth: Option<usize>,
}

pub fn find(filesystem: &FileSystem, cwd: &Path, root: &Path, name: Option<&str>, entry_type: Option<EntryType>, max_depth: Option<usize>) -> Result<Vec<PathBuf>, FlintError> {
    let root = filesystem.resolve_entry(cwd, root, crate::filesystem::EffectKind::Read)?;
    let mut results = Vec::new();
    let options = FindOptions { name, entry_type, max_depth };
    visit(filesystem, cwd, &root, 0, &options, &mut results)?;
    results.sort_by(|a, b| a.to_string_lossy().as_bytes().cmp(b.to_string_lossy().as_bytes()));
    Ok(results)
}

fn visit(filesystem: &FileSystem, cwd: &Path, path: &Path, depth: usize, options: &FindOptions<'_>, results: &mut Vec<PathBuf>) -> Result<(), FlintError> {
    let metadata = filesystem.entry_metadata(cwd, path)?;
    let is_symlink = metadata.file_type().is_symlink();
    let type_matches = match options.entry_type { Some(EntryType::File) => metadata.is_file(), Some(EntryType::Directory) => metadata.is_dir(), None => true };
    let name_matches = options.name.map(|pattern| path.file_name().and_then(|value| value.to_str()).map(|value| wildcard(pattern, value)).unwrap_or(false)).unwrap_or(true);
    if type_matches && name_matches { results.push(path.to_path_buf()); }
    if metadata.is_dir() && !is_symlink && options.max_depth.map(|limit| depth < limit).unwrap_or(true) {
        for child in filesystem.read_dir(cwd, path)? { visit(filesystem, cwd, &child, depth + 1, options, results)?; }
    }
    Ok(())
}

pub(crate) fn wildcard(pattern: &str, value: &str) -> bool {
    fn inner(pattern: &[u8], value: &[u8]) -> bool {
        match pattern {
            [] => value.is_empty(),
            [b'*', rest @ ..] => inner(rest, value) || (!value.is_empty() && inner(pattern, &value[1..])),
            [b'?', rest @ ..] => !value.is_empty() && inner(rest, &value[1..]),
            [first, rest @ ..] => !value.is_empty() && *first == value[0] && inner(rest, &value[1..]),
        }
    }
    inner(pattern.as_bytes(), value.as_bytes())
}

pub fn parse_type(value: &str) -> Result<EntryType, FlintError> {
    match value { "f" => Ok(EntryType::File), "d" => Ok(EntryType::Directory), _ => Err(FlintError::new(ErrorCode::UnsupportedOption, format!("unsupported find type: {value}"))) }
}
