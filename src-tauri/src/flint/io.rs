use super::error::{FlintError, FlintErrorCode};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectKind {
    Read,
    Write,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedPathEffect {
    pub kind: EffectKind,
    pub path: PathBuf,
    pub recursive: bool,
}

/// Sole host-filesystem interface for the Flint interpreter. All operations are
/// checked again against the post-expansion effect set immediately before I/O.
pub struct FlintIo {
    effects: Mutex<Vec<(AuthorizedPathEffect, String)>>,
}

impl FlintIo {
    pub fn new() -> Self {
        Self {
            effects: Mutex::new(Vec::new()),
        }
    }

    pub(super) fn authorize(&self, effect: AuthorizedPathEffect) {
        let normalized = absolute_lexical(&effect.path);
        let mut effects = self
            .effects
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let identity = crate::path_safety::resolve_for_containment(&normalized);
        if !effects.iter().any(|(existing, existing_identity)| {
            existing.kind == effect.kind
                && existing.recursive == effect.recursive
                && existing_identity == &identity
        }) {
            effects.push((AuthorizedPathEffect {
                path: normalized,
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

    fn check(&self, kind: EffectKind, path: &Path) -> Result<PathBuf, FlintError> {
        let target = absolute_lexical(path);
        let target_identity = crate::path_safety::resolve_for_containment(&target);
        let effects = self
            .effects
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let allowed = effects.iter().any(|(effect, authorized_identity)| {
            if effect.kind != kind {
                return false;
            }
            target_identity == *authorized_identity
                || (effect.recursive
                    && crate::path_safety::is_within(&target_identity, authorized_identity))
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
        Ok(target)
    }

    pub fn read(&self, path: &Path) -> Result<Vec<u8>, FlintError> {
        let path = self.check(EffectKind::Read, path)?;
        fs::read(&path).map_err(|error| io_error("read", &path, error))
    }

    pub fn read_to_string(&self, path: &Path) -> Result<String, FlintError> {
        let path = self.check(EffectKind::Read, path)?;
        fs::read_to_string(&path).map_err(|error| io_error("read", &path, error))
    }

    pub fn read_dir(&self, path: &Path) -> Result<Vec<fs::DirEntry>, FlintError> {
        let path = self.check(EffectKind::Read, path)?;
        let entries = fs::read_dir(&path).map_err(|error| io_error("read directory", &path, error))?;
        entries
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| io_error("read directory entry", &path, error))
    }

    pub fn metadata(&self, path: &Path) -> Result<fs::Metadata, FlintError> {
        let path = self.check(EffectKind::Read, path)?;
        fs::metadata(&path).map_err(|error| io_error("read metadata", &path, error))
    }

    pub fn canonicalize(&self, path: &Path) -> Result<PathBuf, FlintError> {
        let path = self.check(EffectKind::Read, path)?;
        path.canonicalize()
            .map_err(|error| io_error("canonicalize", &path, error))
    }

    pub fn exists(&self, path: &Path) -> Result<bool, FlintError> {
        let path = self.check(EffectKind::Read, path)?;
        Ok(path.exists())
    }

    pub fn write(&self, path: &Path, bytes: &[u8], append: bool) -> Result<(), FlintError> {
        let path = self.check(EffectKind::Write, path)?;
        let mut options = fs::OpenOptions::new();
        options.create(true).write(true);
        if append {
            options.append(true);
        } else {
            options.truncate(true);
        }
        let mut file = options.open(&path).map_err(|error| io_error("open write", &path, error))?;
        file.write_all(bytes)
            .map_err(|error| io_error("write", &path, error))
    }

    pub fn create_dir(&self, path: &Path) -> Result<(), FlintError> {
        let path = self.check(EffectKind::Write, path)?;
        fs::create_dir(&path).map_err(|error| io_error("create directory", &path, error))
    }

    pub fn create_dir_all(&self, path: &Path) -> Result<(), FlintError> {
        let path = self.check(EffectKind::Write, path)?;
        fs::create_dir_all(&path).map_err(|error| io_error("create directory", &path, error))
    }

    pub fn remove(&self, path: &Path, recursive: bool) -> Result<(), FlintError> {
        let path = self.check(EffectKind::Delete, path)?;
        if path.is_dir() {
            if recursive {
                fs::remove_dir_all(&path).map_err(|error| io_error("remove directory", &path, error))
            } else {
                fs::remove_dir(&path).map_err(|error| io_error("remove directory", &path, error))
            }
        } else {
            fs::remove_file(&path).map_err(|error| io_error("remove file", &path, error))
        }
    }

    pub fn copy(&self, from: &Path, to: &Path) -> Result<u64, FlintError> {
        let from = self.check(EffectKind::Read, from)?;
        let to = self.check(EffectKind::Write, to)?;
        fs::copy(&from, &to).map_err(|error| io_error("copy", &to, error))
    }

    pub fn rename(&self, from: &Path, to: &Path) -> Result<(), FlintError> {
        let from = self.check(EffectKind::Delete, from)?;
        let to = self.check(EffectKind::Write, to)?;
        fs::rename(&from, &to).map_err(|error| io_error("rename", &to, error))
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
                    for entry in self.read_dir(&dir)? {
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
        current.retain(|path| path.exists());
        current.sort_by_key(|path| path.to_string_lossy().to_ascii_lowercase());
        Ok(current)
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

fn absolute_lexical(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    PathBuf::from(crate::path_safety::normalize(&absolute.to_string_lossy()))
}

fn io_error(action: &str, path: &Path, error: std::io::Error) -> FlintError {
    FlintError::runtime(
        FlintErrorCode::ExecutionFailed,
        format!("Flint could not {action} {}: {error}", path.display()),
    )
}

fn has_glob_meta(value: &str) -> bool {
    value.contains('*') || value.contains('?') || value.contains('[')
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

fn glob_segment_matches(pattern: &str, value: &str) -> bool {
    let pattern = pattern.chars().collect::<Vec<_>>();
    let value = value.chars().collect::<Vec<_>>();
    let mut table = vec![vec![false; value.len() + 1]; pattern.len() + 1];
    table[0][0] = true;
    for i in 1..=pattern.len() {
        if pattern[i - 1] == '*' {
            table[i][0] = table[i - 1][0];
        }
        for j in 1..=value.len() {
            table[i][j] = match pattern[i - 1] {
                '*' => table[i - 1][j] || table[i][j - 1],
                '?' => table[i - 1][j - 1],
                ch => ch.eq_ignore_ascii_case(&value[j - 1]) && table[i - 1][j - 1],
            };
        }
    }
    table[pattern.len()][value.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undeclared_io_is_denied_and_declared_io_succeeds() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("x.txt");
        let io = FlintIo::new();
        assert!(io.write(&path, b"x", false).is_err());
        io.authorize_path(EffectKind::Write, &path);
        io.write(&path, b"x", false).unwrap();
        io.authorize_path(EffectKind::Read, &path);
        assert_eq!(io.read_to_string(&path).unwrap(), "x");
    }

    #[test]
    fn file_write_does_not_create_an_undeclared_parent_directory() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("missing").join("x.txt");
        let io = FlintIo::new();
        io.authorize_path(EffectKind::Write, &path);
        assert!(io.write(&path, b"x", false).is_err());
        assert!(!temp.path().join("missing").exists());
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
        let io = FlintIo::new();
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
        let io = FlintIo::new();
        io.authorize_path(EffectKind::Read, &target);
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J", &inside.join("link").to_string_lossy(), &outside.to_string_lossy()])
            .status();
        if status.is_ok_and(|status| status.success()) {
            assert!(io.read(&target).is_err());
        }
    }
}
