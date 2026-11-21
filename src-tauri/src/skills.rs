// ---------------------------------------------------------------------------
// Skill discovery — the single scanner behind /skills, /skill <name>, the
// Cave Workshop Skills section, and the agentic planner's skill read.
//
// Native skills are directories containing SKILL.md with frontmatter for
// name/description and a non-empty instruction body. Flat .md files are no
// longer invocable; invalid packages remain visible but cannot be executed.
//
// Progressive disclosure: skills_list returns metadata only; the body is
// fetched by skills_read at invocation time. Existence is enablement — there
// is deliberately no enabled flag (owner decision 2026-07-04). Sandbox skills
// are listed but the slash layer refuses to invoke them until promoted.
// ---------------------------------------------------------------------------

use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use serde::{Deserialize, Serialize};
use std::{fs, io::{Read, Write}, path::{Path, PathBuf}};
use tauri::{AppHandle, Manager, State};

fn skill_err(message: String) -> CommandError {
    CommandError::SkillFailed(message)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SkillOrigin {
    User,
    Generated,
    /// First-party packages shipped with the app (resource dir / source tree).
    /// Listed last among invocable origins so a user or generated copy of the
    /// same id shadows the builtin.
    Builtin,
    Sandbox,
}

/// Frontmatter values the scanner cares about. `disable_model_invocation`
/// keeps a skill composer-only: the `$` surface and `/` Skills group still
/// dispatch it, but `skill_invoke` refuses model-side calls.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SkillFrontmatter {
    pub name: String,
    pub description: String,
    pub disable_model_invocation: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillSummary {
    /// File stem; stable across edits and the invocation key for /skill.
    pub id: String,
    pub name: String,
    pub description: String,
    pub confidence: Option<f64>,
    pub origin: SkillOrigin,
    pub path: String,
    /// True when a lower-priority dir holds a same-id skill this one hides.
    pub shadows_duplicate: bool,
    pub validation_error: Option<String>,
    /// Frontmatter `disable-model-invocation: true` — composer-only skill.
    pub disable_model_invocation: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillBody {
    pub id: String,
    pub name: String,
    pub origin: SkillOrigin,
    pub content: String,
    pub disable_model_invocation: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillCreateInput {
    pub name: String,
    pub description: String,
    pub instructions: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillUpdateInput {
    pub id: String,
    pub content: String,
    pub expected_content: String,
}



const MAX_SKILL_BYTES: usize = 256 * 1024;

fn read_package_content(path: &Path) -> Result<String, String> {
    let file = fs::File::open(path).map_err(|error| error.to_string())?;
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.len() > MAX_SKILL_BYTES as u64 {
        return Err("SKILL.md must be a regular file of at most 256 KiB".into());
    }
    let mut content = String::new();
    file.take((MAX_SKILL_BYTES + 1) as u64).read_to_string(&mut content).map_err(|error| error.to_string())?;
    if content.len() > MAX_SKILL_BYTES { return Err("SKILL.md exceeds 256 KiB".into()); }
    Ok(content)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && !id.starts_with('-') && !id.ends_with('-')
        && id.bytes().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')
}

fn decode_frontmatter_value(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.starts_with('"') {
        serde_json::from_str::<String>(raw).map_err(|error| format!("invalid quoted YAML scalar: {error}"))
    } else if raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2 {
        Ok(raw[1..raw.len() - 1].replace("''", "'"))
    } else {
        Ok(raw.to_string())
    }
}

pub(crate) fn package_metadata(raw: &str) -> Result<SkillFrontmatter, String> {
    if raw.len() > MAX_SKILL_BYTES { return Err("SKILL.md exceeds 256 KiB".into()); }
    let mut lines = raw.lines();
    if lines.next().map(str::trim) != Some("---") { return Err("SKILL.md requires YAML frontmatter".into()); }
    let mut name = None;
    let mut description = None;
    let mut disable_model_invocation = false;
    let mut closed = false;
    for line in lines.by_ref() {
        let trimmed = line.trim();
        if trimmed == "---" { closed = true; break; }
        if let Some((key, value)) = trimmed.split_once(':') {
            let value = decode_frontmatter_value(value)?;
            match key.trim() {
                "name" => name = Some(value),
                "description" => description = Some(value),
                "disable-model-invocation" => {
                    disable_model_invocation = matches!(
                        value.trim().to_ascii_lowercase().as_str(),
                        "true" | "yes" | "1",
                    );
                }
                _ => {},
            }
        }
    }
    if !closed { return Err("SKILL.md frontmatter is not closed".into()); }
    let name = name.filter(|value: &String| !value.trim().is_empty()).ok_or("SKILL.md is missing a name")?;
    let description = description.filter(|value: &String| !value.trim().is_empty() && !value.starts_with('>') && !value.starts_with('|') && value.len() <= 1024)
        .ok_or("SKILL.md is missing a description")?;
    if !lines.any(|line| !line.trim().is_empty()) { return Err("SKILL.md has no instructions".into()); }
    Ok(SkillFrontmatter { name, description, disable_model_invocation })
}

fn package_file(dir: &Path) -> Option<PathBuf> {
    if !fs::symlink_metadata(dir).ok()?.file_type().is_dir() { return None; }
    let path = dir.join("SKILL.md");
    if !fs::symlink_metadata(&path).ok()?.file_type().is_file() { return None; }
    Some(path)
}



/// Scan order defines collision priority: user dir wins over generated, then
/// builtin packages, then sandbox. A shadowed duplicate flips
/// `shadows_duplicate` on the winner so the UI can warn.
fn scan_dirs(paths: &CodeDwellerPaths) -> Vec<(SkillOrigin, PathBuf)> {
    let mut dirs = vec![
        (SkillOrigin::User, paths.skills.clone()),
        (SkillOrigin::Generated, paths.skills.join("generated")),
    ];
    dirs.extend(
        paths
            .builtin_skills
            .iter()
            .filter(|dir| dir.is_dir())
            .cloned()
            .map(|dir| (SkillOrigin::Builtin, dir)),
    );
    dirs.push((SkillOrigin::Sandbox, paths.skills.join("sandbox")));
    dirs
}

pub(crate) fn list_inner(paths: &CodeDwellerPaths) -> CommandResult<Vec<SkillSummary>> {
    let mut skills: Vec<SkillSummary> = Vec::new();

    for (origin, dir) in scan_dirs(paths) {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            // Missing dir means no skills of that origin, not an error.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(skill_err(format!("read {}: {error}", dir.display())));
            }
        };
        let mut names: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|entry| entry.path())
            .filter(|path| package_file(path).is_some())
            .collect();
        names.sort();

        for path in names {
            let Some(stem) = path.file_name().and_then(|s| s.to_str()).map(String::from) else {
                continue;
            };
            if !valid_id(&stem) || (origin == SkillOrigin::User && (stem == "generated" || stem == "sandbox")) {
                continue;
            }
            if let Some(existing) = skills.iter_mut().find(|s| s.id == stem) {
                if origin == SkillOrigin::Builtin && existing.origin == SkillOrigin::Builtin
                    && read_package_content(Path::new(&existing.path)).ok()
                        .zip(read_package_content(&path.join("SKILL.md")).ok())
                        .is_some_and(|(left, right)| left == right)
                { continue; }
                existing.shadows_duplicate = true;
                continue;
            }
            let file = path.join("SKILL.md");
            let parsed = read_package_content(&file)
                .and_then(|raw| package_metadata(&raw))
                .and_then(|frontmatter| {
                    if frontmatter.name != stem { Err(format!("SKILL.md name must match directory id '{stem}'")) }
                    else { Ok(frontmatter) }
                });
            let (name, description, disable_model_invocation, validation_error) = match parsed {
                Ok(frontmatter) => (frontmatter.name, frontmatter.description, frontmatter.disable_model_invocation, None),
                Err(error) => (stem.clone(), String::new(), false, Some(error)),
            };
            skills.push(SkillSummary {
                id: stem,
                name,
                description,
                confidence: None,
                origin,
                path: file.to_string_lossy().to_string(),
                shadows_duplicate: false,
                validation_error,
                disable_model_invocation,
            });
        }
    }

    Ok(skills)
}

#[tauri::command]
pub fn skills_list(paths: State<'_, CodeDwellerPaths>) -> CommandResult<Vec<SkillSummary>> {
    list_inner(paths.inner())
}

/// Resolve an id to its winning file through the same scan (never accepts a
/// raw path from the frontend) and return the full body.
pub(crate) fn read_inner(paths: &CodeDwellerPaths, id: &str) -> CommandResult<SkillBody> {
    if !valid_id(id) { return Err(skill_err(format!("invalid skill id: {id:?}"))); }
    for (origin, dir) in scan_dirs(paths) {
        let Some(path) = package_file(&dir.join(id)) else { continue; };
        let content = read_package_content(&path)
            .map_err(|error| skill_err(format!("read {}: {error}", path.display())))?;
        let frontmatter = package_metadata(&content).map_err(skill_err)?;
        if frontmatter.name != id { return Err(skill_err("SKILL.md name must match its directory id".into())); }
        return Ok(SkillBody {
            id: id.to_string(),
            name: frontmatter.name,
            origin,
            content,
            disable_model_invocation: frontmatter.disable_model_invocation,
        });
    }
    Err(skill_err(format!("unknown skill: {id}")))
}

#[tauri::command]
pub fn skills_read(paths: State<'_, CodeDwellerPaths>, id: String) -> CommandResult<SkillBody> {
    if !valid_id(&id) {
        return Err(skill_err(format!("invalid skill id: {id:?}")));
    }
    read_inner(paths.inner(), &id)
}

/// A user's own malformed package is still editable so validation failures
/// can be repaired in Cave Workshop. Invocation uses the strict skills_read.
#[tauri::command]
pub fn skills_read_for_edit(paths: State<'_, CodeDwellerPaths>, id: String) -> CommandResult<SkillBody> {
    if !valid_id(&id) { return Err(skill_err("invalid skill id".into())); }
    let path = package_file(&paths.skills.join(&id))
        .ok_or_else(|| skill_err("Only user-owned skill packages can be edited".into()))?;
    let content = read_package_content(&path).map_err(skill_err)?;
    Ok(SkillBody { id, name: String::new(), origin: SkillOrigin::User, content, disable_model_invocation: false })
}

/// Kebab-case the display name into a file stem (matches the on-disk
/// convention, e.g. "Sample Skill" → "sample-skill"). The output
/// is alphanumeric + hyphen only, so it can never traverse out of skills/.
fn slugify_skill_id(name: &str) -> CommandResult<String> {
    let mut slug = String::new();
    let mut prev_hyphen = false;
    for ch in name.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            prev_hyphen = false;
        } else if !prev_hyphen {
            slug.push('-');
            prev_hyphen = true;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if !valid_id(&slug) {
        return Err(skill_err(format!("invalid skill name: {name:?}")));
    }
    Ok(slug)
}

/// Author a new user-origin skill from the template the boot prompt teaches.
/// Never overwrites (a same-id file is a hard error), so a hand-written skill
/// is safe. Confidence is left blank — that section is for model-authored
/// skills to populate, not humans.
fn create_inner(paths: &CodeDwellerPaths, input: SkillCreateInput) -> CommandResult<SkillSummary> {
    let id = slugify_skill_id(&input.name)?;
    if input.description.trim().is_empty() || input.instructions.trim().is_empty() {
        return Err(skill_err("Skill description and instructions are required".into()));
    }
    let directory = paths.skills.join(&id);
    let path = directory.join("SKILL.md");
    let body = format!(
        "---\nname: {name}\ndescription: {description}\n---\n\n{instructions}\n",
        name = serde_json::to_string(&id).map_err(|error| skill_err(error.to_string()))?,
        description = serde_json::to_string(input.description.trim()).map_err(|error| skill_err(error.to_string()))?,
        instructions = input.instructions.trim(),
    );
    let frontmatter = package_metadata(&body).map_err(skill_err)?;
    fs::create_dir_all(&paths.skills)
        .map_err(|error| skill_err(format!("create {}: {error}", paths.skills.display())))?;
    fs::create_dir(&directory).map_err(|error| skill_err(format!("create skill {id}: {error}")))?;
    let written = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
        file.write_all(body.as_bytes())
    })();
    if let Err(error) = written {
        let _ = fs::remove_dir_all(&directory);
        return Err(skill_err(format!("write {}: {error}", path.display())));
    }
    Ok(SkillSummary {
        id,
        name: frontmatter.name,
        description: frontmatter.description,
        confidence: None,
        origin: SkillOrigin::User,
        path: path.to_string_lossy().to_string(),
        shadows_duplicate: false,
        validation_error: None,
        disable_model_invocation: false,
    })
}

#[tauri::command]
pub fn skills_create(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    input: SkillCreateInput,
) -> CommandResult<SkillSummary> {
    let skill = create_inner(paths.inner(), input)?;
    app.state::<crate::extension_registry::ExtensionRegistry>().publish(&app, &paths)?;
    Ok(skill)
}

fn update_inner(paths: &CodeDwellerPaths, input: SkillUpdateInput) -> CommandResult<SkillBody> {
    if !valid_id(&input.id) { return Err(skill_err("invalid skill id".into())); }
    let directory = paths.skills.join(&input.id);
    let path = package_file(&directory)
        .ok_or_else(|| skill_err("Only existing user-owned SKILL.md packages can be edited".into()))?;
    let current = read_package_content(&path).map_err(skill_err)?;
    if current != input.expected_content {
        return Err(skill_err("Skill changed on disk since it was opened. Reopen it before saving.".into()));
    }
    let frontmatter = package_metadata(&input.content).map_err(skill_err)?;
    if frontmatter.name != input.id { return Err(skill_err("SKILL.md name must match its directory id".into())); }
    let mut file = tempfile::NamedTempFile::new_in(&directory)
        .map_err(|error| skill_err(error.to_string()))?;
    file.write_all(input.content.as_bytes()).map_err(|error| skill_err(error.to_string()))?;
    file.persist(&path).map_err(|error| skill_err(error.to_string()))?;
    Ok(SkillBody {
        id: input.id,
        name: frontmatter.name,
        origin: SkillOrigin::User,
        content: input.content,
        disable_model_invocation: frontmatter.disable_model_invocation,
    })
}

#[tauri::command]
pub fn skills_update(app: AppHandle, paths: State<'_, CodeDwellerPaths>, input: SkillUpdateInput) -> CommandResult<SkillBody> {
    let skill = update_inner(paths.inner(), input)?;
    app.state::<crate::extension_registry::ExtensionRegistry>().publish(&app, &paths)?;
    Ok(skill)
}

/// Removes a user-owned skill from discovery without destroying supporting
/// files. The entire package is archived outside the skill search roots.
/// Builtin, generated and plugin-owned skills are never eligible here.
pub(crate) fn delete_user_skill_inner(paths: &CodeDwellerPaths, id: &str) -> CommandResult<()> {
    if !valid_id(id) { return Err(skill_err("invalid user skill id".into())); }
    let dir = paths.skills.join(id);
    let meta = fs::symlink_metadata(&dir).map_err(|error| skill_err(format!("user skill not found: {error}")))?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(skill_err("Only normal user-owned skill directories can be removed".into()));
    }
    let file_meta = fs::symlink_metadata(dir.join("SKILL.md"))
        .map_err(|error| skill_err(format!("user skill SKILL.md missing: {error}")))?;
    if !file_meta.is_file() || file_meta.file_type().is_symlink() {
        return Err(skill_err("Only regular user SKILL.md files can be removed".into()));
    }
    let archive = paths.data_root.join("removed-user-skills");
    fs::create_dir_all(&archive).map_err(|error| skill_err(format!("create skill archive: {error}")))?;
    let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| skill_err(error.to_string()))?.as_nanos();
    for attempt in 0..32 {
        let destination = archive.join(format!("{id}-{unique}-{attempt}"));
        if destination.exists() { continue; }
        fs::rename(&dir, &destination).map_err(|error| skill_err(format!("archive user skill: {error}")))?;
        return Ok(());
    }
    Err(skill_err("unable to allocate unique removed-skill archive path".into()))
}

#[tauri::command]
pub fn skills_delete(app: AppHandle, paths: State<'_, CodeDwellerPaths>, id: String) -> CommandResult<()> {
    delete_user_skill_inner(&paths, &id)?;
    app.state::<crate::extension_registry::ExtensionRegistry>().clear_user_skill_setting(&paths, &id)?;
    app.state::<crate::extension_registry::ExtensionRegistry>().publish(&app, &paths)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleting_user_skill_archives_package_but_cannot_delete_builtin() {
        let root = tempfile::tempdir().unwrap();
        let mut paths = CodeDwellerPaths::for_data_root(root.path().join("data"));
        let user_dir = paths.skills.join("user-test");
        fs::create_dir_all(user_dir.join("references")).unwrap();
        fs::write(user_dir.join("SKILL.md"), "---\nname: user-test\ndescription: User test\n---\nDo this").unwrap();
        fs::write(user_dir.join("references/note.md"), "Keep this").unwrap();
        let builtin_dir = root.path().join("builtins");
        fs::create_dir_all(builtin_dir.join("builtin-guide")).unwrap();
        fs::write(builtin_dir.join("builtin-guide/SKILL.md"), "---\nname: builtin-guide\ndescription: Builtin\n---\nRead").unwrap();
        paths.builtin_skills = vec![builtin_dir];
        assert!(delete_user_skill_inner(&paths, "builtin-guide").is_err());
        assert!(delete_user_skill_inner(&paths, "../escape").is_err());
        delete_user_skill_inner(&paths, "user-test").unwrap();
        assert!(!user_dir.exists());
        assert!(list_inner(&paths).unwrap().iter().all(|skill| skill.id != "user-test"));
        let archived: Vec<_> = fs::read_dir(paths.data_root.join("removed-user-skills"))
            .unwrap().filter_map(Result::ok).collect();
        assert_eq!(archived.len(), 1);
        assert_eq!(fs::read_to_string(archived[0].path().join("references/note.md")).unwrap(), "Keep this");
    }

    #[test]
    fn oversized_packages_remain_visible_but_cannot_load() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(root.path().into());
        let package = paths.skills.join("large");
        fs::create_dir_all(&package).unwrap();
        fs::write(package.join("SKILL.md"), vec![b'x'; MAX_SKILL_BYTES + 1]).unwrap();
        let entries = list_inner(&paths).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].validation_error.as_ref().unwrap().contains("256 KiB"));
        assert!(read_inner(&paths, "large").is_err());
    }

    #[test]
    fn identical_builtin_resource_mirrors_do_not_report_a_collision() {
        let root = tempfile::tempdir().unwrap();
        let mut paths = CodeDwellerPaths::for_data_root(root.path().into());
        let first = root.path().join("bundled");
        let second = root.path().join("source");
        for dir in [&first, &second] {
            fs::create_dir_all(dir.join("guide")).unwrap();
            fs::write(dir.join("guide/SKILL.md"), "---\nname: guide\ndescription: First-party guide\n---\nRead the reference").unwrap();
        }
        paths.builtin_skills = vec![first, second];
        let entries = list_inner(&paths).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].shadows_duplicate);
    }
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_paths(label: &str) -> CodeDwellerPaths {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("cd-skills-{label}-{unique}"));
        let paths = CodeDwellerPaths::from_roots(
            root.join("appdata"),
            "test".to_string(),
            root.join("project"),
        );
        paths.ensure_directories().unwrap();
        paths
    }

    const FULL_SKILL: &str = "---\nname: sample-skill\ndescription: User asks to navigate the knowledge graph.\n---\n\n## Procedure\n1. Do the thing.\n";

    #[test]
    fn builtin_packages_list_and_lose_to_user_copies() {
        let paths = temp_paths("builtin");
        let builtin_root = &paths.builtin_skills[0];
        fs::create_dir_all(builtin_root.join("code-dweller-guide")).unwrap();
        fs::write(
            builtin_root.join("code-dweller-guide/SKILL.md"),
            "---\nname: code-dweller-guide\ndescription: Answer questions about the Code Dweller environment.\n---\n\nExplain the real environment.",
        )
        .unwrap();
        let skills = list_inner(&paths).unwrap();
        let guide = skills.iter().find(|s| s.id == "code-dweller-guide").unwrap();
        assert_eq!(guide.origin, SkillOrigin::Builtin);
        assert!(read_inner(&paths, "code-dweller-guide").is_ok());
        // A user copy of the same id shadows the builtin package.
        fs::create_dir_all(paths.skills.join("code-dweller-guide")).unwrap();
        fs::write(
            paths.skills.join("code-dweller-guide/SKILL.md"),
            "---\nname: code-dweller-guide\ndescription: User override.\n---\n\nUser body.",
        )
        .unwrap();
        let skills = list_inner(&paths).unwrap();
        let guide = skills.iter().find(|s| s.id == "code-dweller-guide").unwrap();
        assert_eq!(guide.origin, SkillOrigin::User);
        assert!(guide.shadows_duplicate);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn disable_model_invocation_flag_round_trips() {
        let paths = temp_paths("dmi");
        fs::create_dir_all(paths.skills.join("composer-only")).unwrap();
        fs::write(
            paths.skills.join("composer-only/SKILL.md"),
            "---\nname: composer-only\ndescription: Trigger text.\ndisable-model-invocation: true\n---\n\nBody.",
        )
        .unwrap();
        let skills = list_inner(&paths).unwrap();
        assert!(skills.iter().any(|s| s.id == "composer-only" && s.disable_model_invocation));
        assert!(read_inner(&paths, "composer-only").unwrap().disable_model_invocation);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn parses_template_shaped_skill() {
        let paths = temp_paths("parse");
        fs::create_dir_all(paths.skills.join("sample-skill")).unwrap();
        fs::write(paths.skills.join("sample-skill/SKILL.md"), FULL_SKILL).unwrap();
        let skills = list_inner(&paths).unwrap();
        assert_eq!(skills.len(), 1);
        let skill = &skills[0];
        assert_eq!(skill.id, "sample-skill");
        assert_eq!(skill.name, "sample-skill");
        assert_eq!(
            skill.description,
            "User asks to navigate the knowledge graph."
        );
        assert_eq!(skill.confidence, None);
        assert!(skill.validation_error.is_none());
        assert_eq!(skill.origin, SkillOrigin::User);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn tolerates_files_missing_sections_and_skips_template() {
        let paths = temp_paths("tolerant");
        fs::write(paths.skills.join("bare.md"), "just some prose").unwrap();
        fs::write(paths.skills.join("[skill-name].md"), FULL_SKILL).unwrap();
        let skills = list_inner(&paths).unwrap();
        assert!(skills.is_empty(), "legacy flat files must not be discovered as skills");
        fs::create_dir_all(paths.skills.join("invalid")).unwrap();
        fs::write(paths.skills.join("invalid/SKILL.md"), "just some prose").unwrap();
        let skills = list_inner(&paths).unwrap();
        assert_eq!(skills.len(), 1);
        assert!(skills[0].validation_error.is_some());
        assert!(read_inner(&paths, "invalid").is_err());
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn user_dir_wins_collisions_and_flags_shadow() {
        let paths = temp_paths("collision");
        fs::create_dir_all(paths.skills.join("dup")).unwrap();
        fs::write(paths.skills.join("dup/SKILL.md"), "---\nname: dup\ndescription: Use it.\n---\n\nRun user skill.").unwrap();
        fs::create_dir_all(paths.skills.join("generated/dup")).unwrap();
        fs::write(
            paths.skills.join("generated/dup/SKILL.md"),
            FULL_SKILL.replace("sample-skill", "dup"),
        )
        .unwrap();
        fs::create_dir_all(paths.skills.join("sandbox/sandboxed")).unwrap();
        fs::write(
            paths.skills.join("sandbox/sandboxed/SKILL.md"),
            FULL_SKILL.replace("sample-skill", "sandboxed"),
        )
        .unwrap();
        let skills = list_inner(&paths).unwrap();
        let dup = skills.iter().find(|s| s.id == "dup").unwrap();
        assert_eq!(dup.name, "dup");
        assert!(dup.shadows_duplicate);
        let sandboxed = skills.iter().find(|s| s.id == "sandboxed").unwrap();
        assert_eq!(sandboxed.origin, SkillOrigin::Sandbox);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn create_slugifies_scaffolds_and_never_overwrites() {
        let paths = temp_paths("create");
        let created = create_inner(
            &paths,
            SkillCreateInput {
                name: "Sample Skill".to_string(),
                description: "User asks to navigate the graph.".to_string(),
                instructions: "## Procedure\n1. Do the requested work.".to_string(),
            },
        )
        .unwrap();
        assert_eq!(created.id, "sample-skill");
        assert_eq!(created.name, "sample-skill");
        assert_eq!(created.origin, SkillOrigin::User);
        assert_eq!(created.description, "User asks to navigate the graph.");
        // It lists through the scanner and its body carries the template sections.
        let listed = list_inner(&paths).unwrap();
        assert!(listed.iter().any(|s| s.id == "sample-skill"));
        let body = read_inner(&paths, "sample-skill").unwrap();
        assert!(body.content.contains("## Procedure"));
        // Same name again is rejected — no clobbering an existing skill.
        assert!(create_inner(
            &paths,
            SkillCreateInput {
                name: "sample skill".to_string(),
                description: "Some trigger".to_string(),
                instructions: "## Procedure\n1. Do the requested work.".to_string(),
            },
        )
        .is_err());
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn read_resolves_by_priority_and_rejects_unknown() {
        let paths = temp_paths("read");
        fs::create_dir_all(paths.skills.join("generated/gen-only")).unwrap();
        fs::write(
            paths.skills.join("generated/gen-only/SKILL.md"),
            FULL_SKILL.replace("sample-skill", "gen-only"),
        )
        .unwrap();
        let body = read_inner(&paths, "gen-only").unwrap();
        assert_eq!(body.origin, SkillOrigin::Generated);
        assert!(body.content.contains("## Procedure"));
        assert!(read_inner(&paths, "missing").is_err());
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn user_skill_creation_requires_real_instructions_and_rejects_overwrite() {
        let paths = temp_paths("manual-create");
        assert!(create_inner(&paths, SkillCreateInput {
            name: "Empty".into(), description: "A trigger".into(), instructions: "   ".into(),
        }).is_err());
        assert!(!paths.skills.join("empty").exists());
        let created = create_inner(&paths, SkillCreateInput {
            name: "Review Source".into(),
            description: "Use when asked to review source code".into(),
            instructions: "## Steps\n1. Read code.\n2. Report findings.".into(),
        }).unwrap();
        assert_eq!(created.id, "review-source");
        assert!(created.path.ends_with("SKILL.md"));
        let content = read_inner(&paths, "review-source").unwrap().content;
        assert!(content.contains("2. Report findings."));
        assert!(content.starts_with("---\nname:"));
        assert!(create_inner(&paths, SkillCreateInput {
            name: "Review Source".into(), description: "another".into(), instructions: "changes".into(),
        }).is_err());
        assert_eq!(content, read_inner(&paths, "review-source").unwrap().content);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn user_edit_preserves_ownership_and_rejects_stale_or_invalid_content() {
        let paths = temp_paths("manual-edit");
        create_inner(&paths, SkillCreateInput {
            name: "Example".into(), description: "When examples help".into(),
            instructions: "## Steps\nDo the original steps".into(),
        }).unwrap();
        let initial = read_inner(&paths, "example").unwrap().content;
        let updated = initial.replace("original steps", "updated steps");
        let saved = update_inner(&paths, SkillUpdateInput {
            id: "example".into(), content: updated.clone(), expected_content: initial.clone(),
        }).unwrap();
        assert_eq!(saved.content, updated);
        assert!(update_inner(&paths, SkillUpdateInput {
            id: "example".into(), content: initial.clone(), expected_content: initial,
        }).is_err(), "Stale editor must not overwrite disk");
        assert!(update_inner(&paths, SkillUpdateInput {
            id: "example".into(), content: "not frontmatter".into(), expected_content: updated.clone(),
        }).is_err(), "Invalid skills must not replace working skills");
        assert_eq!(read_inner(&paths, "example").unwrap().content, updated);
        fs::create_dir_all(paths.skills.join("generated/internal")).unwrap();
        fs::write(paths.skills.join("generated/internal/SKILL.md"), FULL_SKILL).unwrap();
        assert!(update_inner(&paths, SkillUpdateInput {
            id: "internal".into(), content: updated.clone(), expected_content: FULL_SKILL.into(),
        }).is_err(), "A user editor cannot edit generated skills");
        let _ = fs::remove_dir_all(&paths.data_root);
    }

}
