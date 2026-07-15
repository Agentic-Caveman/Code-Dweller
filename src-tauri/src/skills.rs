// ---------------------------------------------------------------------------
// Skill discovery — the single scanner behind /skills, /skill <name>, the
// Cave Workshop Skills section, and the agentic planner's skill read.
//
// Skills are markdown files in <data_root>/skills (origin "user"),
// skills/generated ("generated"), and skills/sandbox ("sandbox"). The on-disk
// schema is the template boot.md already teaches the model:
//   # Skill: [name] / ## Trigger conditions / ## Procedure / ## Tool sequence
//   / ## Confidence score / ## Version history
// Parsing is tolerant: a file missing sections still lists, with blanks.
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
use std::{fs, path::PathBuf};
use tauri::State;

fn skill_err(message: String) -> CommandError {
    CommandError::SkillFailed(message)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SkillOrigin {
    User,
    Generated,
    Sandbox,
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
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillBody {
    pub id: String,
    pub name: String,
    pub origin: SkillOrigin,
    pub content: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillCreateInput {
    pub name: String,
    pub description: Option<String>,
}

/// The bootstrap seeds a literal `[skill-name].md` template that is
/// documentation, not a runnable skill.
fn is_template_stem(stem: &str) -> bool {
    stem == "[skill-name]"
}

fn parse_metadata(stem: &str, raw: &str) -> (String, String, Option<f64>) {
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut fallback_description: Option<String> = None;
    let mut confidence: Option<f64> = None;
    let mut section = String::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(heading) = trimmed.strip_prefix("##") {
            section = heading.trim_start_matches('#').trim().to_ascii_lowercase();
            continue;
        }
        if let Some(heading) = trimmed.strip_prefix('#') {
            if name.is_none() {
                let cleaned = heading.trim().trim_start_matches("Skill:").trim();
                if !cleaned.is_empty() {
                    name = Some(cleaned.to_string());
                }
            }
            section.clear();
            continue;
        }
        if section.starts_with("trigger") && description.is_none() {
            description = Some(trimmed.trim_start_matches(['-', '*']).trim().to_string());
        } else if section.starts_with("confidence") && confidence.is_none() {
            confidence = trimmed
                .split(|c: char| !(c.is_ascii_digit() || c == '.'))
                .filter(|token| !token.is_empty())
                .find_map(|token| token.parse::<f64>().ok())
                .filter(|value| (0.0..=1.0).contains(value));
        } else if section.is_empty() && fallback_description.is_none() {
            fallback_description = Some(trimmed.trim_start_matches(['-', '*']).trim().to_string());
        }
    }

    (
        name.unwrap_or_else(|| stem.to_string()),
        description.or(fallback_description).unwrap_or_default(),
        confidence,
    )
}

/// Scan order defines collision priority: user dir wins over generated, which
/// wins over sandbox. A shadowed duplicate flips `shadows_duplicate` on the
/// winner so the UI can warn.
fn scan_dirs(paths: &CodeDwellerPaths) -> Vec<(SkillOrigin, PathBuf)> {
    vec![
        (SkillOrigin::User, paths.skills.clone()),
        (SkillOrigin::Generated, paths.skills.join("generated")),
        (SkillOrigin::Sandbox, paths.skills.join("sandbox")),
    ]
}

fn list_inner(paths: &CodeDwellerPaths) -> CommandResult<Vec<SkillSummary>> {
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
            .filter(|entry| entry.file_type().map(|t| t.is_file()).unwrap_or(false))
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("md"))
            })
            .collect();
        names.sort();

        for path in names {
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()).map(String::from) else {
                continue;
            };
            if is_template_stem(&stem) {
                continue;
            }
            if let Some(existing) = skills.iter_mut().find(|s| s.id == stem) {
                existing.shadows_duplicate = true;
                continue;
            }
            let raw = match fs::read_to_string(&path) {
                Ok(raw) => raw,
                Err(_) => continue,
            };
            let (name, description, confidence) = parse_metadata(&stem, &raw);
            skills.push(SkillSummary {
                id: stem,
                name,
                description,
                confidence,
                origin,
                path: path.to_string_lossy().to_string(),
                shadows_duplicate: false,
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
    for (origin, dir) in scan_dirs(paths) {
        let path = dir.join(format!("{id}.md"));
        if !path.is_file() || is_template_stem(id) {
            continue;
        }
        let content = fs::read_to_string(&path)
            .map_err(|error| skill_err(format!("read {}: {error}", path.display())))?;
        let (name, _, _) = parse_metadata(id, &content);
        return Ok(SkillBody {
            id: id.to_string(),
            name,
            origin,
            content,
        });
    }
    Err(skill_err(format!("unknown skill: {id}")))
}

#[tauri::command]
pub fn skills_read(paths: State<'_, CodeDwellerPaths>, id: String) -> CommandResult<SkillBody> {
    // Ids are file stems; refuse anything that could leave the skills dirs.
    if id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err(skill_err(format!("invalid skill id: {id:?}")));
    }
    read_inner(paths.inner(), &id)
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
    if slug.is_empty() {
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
    fs::create_dir_all(&paths.skills)
        .map_err(|error| skill_err(format!("create {}: {error}", paths.skills.display())))?;
    let path = paths.skills.join(format!("{id}.md"));
    if path.exists() {
        return Err(skill_err(format!("skill already exists: {id}")));
    }
    let description = input.description.unwrap_or_default();
    let trigger = if description.trim().is_empty() {
        "Describe when this skill should be used."
    } else {
        description.trim()
    };
    let body = format!(
        "# Skill: {name}\n\n## Trigger conditions\n- {trigger}\n\n## Procedure\n1. \n\n## Tool sequence\n- \n\n## Confidence score\n\n## Version history\n- v1 — authored in Cave Workshop\n",
        name = input.name.trim(),
        trigger = trigger,
    );
    fs::write(&path, &body)
        .map_err(|error| skill_err(format!("write {}: {error}", path.display())))?;
    let (name, description, confidence) = parse_metadata(&id, &body);
    Ok(SkillSummary {
        id,
        name,
        description,
        confidence,
        origin: SkillOrigin::User,
        path: path.to_string_lossy().to_string(),
        shadows_duplicate: false,
    })
}

#[tauri::command]
pub fn skills_create(
    paths: State<'_, CodeDwellerPaths>,
    input: SkillCreateInput,
) -> CommandResult<SkillSummary> {
    create_inner(paths.inner(), input)
}

#[cfg(test)]
mod tests {
    use super::*;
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

    const FULL_SKILL: &str = "# Skill: Sample Skill\n\n## Trigger conditions\n- User asks to navigate the knowledge graph.\n\n## Procedure\n1. Do the thing.\n\n## Confidence score\n0.85\n\n## Version history\n- v1\n";

    #[test]
    fn parses_template_shaped_skill() {
        let paths = temp_paths("parse");
        fs::write(paths.skills.join("sample-skill.md"), FULL_SKILL).unwrap();
        let skills = list_inner(&paths).unwrap();
        assert_eq!(skills.len(), 1);
        let skill = &skills[0];
        assert_eq!(skill.id, "sample-skill");
        assert_eq!(skill.name, "Sample Skill");
        assert_eq!(
            skill.description,
            "User asks to navigate the knowledge graph."
        );
        assert_eq!(skill.confidence, Some(0.85));
        assert_eq!(skill.origin, SkillOrigin::User);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn tolerates_files_missing_sections_and_skips_template() {
        let paths = temp_paths("tolerant");
        fs::write(paths.skills.join("bare.md"), "just some prose").unwrap();
        fs::write(paths.skills.join("[skill-name].md"), FULL_SKILL).unwrap();
        let skills = list_inner(&paths).unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].id, "bare");
        assert_eq!(skills[0].name, "bare");
        assert_eq!(skills[0].description, "just some prose");
        assert_eq!(skills[0].confidence, None);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn user_dir_wins_collisions_and_flags_shadow() {
        let paths = temp_paths("collision");
        fs::write(paths.skills.join("dup.md"), "# Skill: User Copy").unwrap();
        fs::write(
            paths.skills.join("generated").join("dup.md"),
            "# Skill: Generated Copy",
        )
        .unwrap();
        fs::write(
            paths.skills.join("sandbox").join("sandboxed.md"),
            "# Skill: Sandboxed",
        )
        .unwrap();
        let skills = list_inner(&paths).unwrap();
        let dup = skills.iter().find(|s| s.id == "dup").unwrap();
        assert_eq!(dup.name, "User Copy");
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
                description: Some("User asks to navigate the graph.".to_string()),
            },
        )
        .unwrap();
        assert_eq!(created.id, "sample-skill");
        assert_eq!(created.name, "Sample Skill");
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
                description: None,
            },
        )
        .is_err());
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn read_resolves_by_priority_and_rejects_unknown() {
        let paths = temp_paths("read");
        fs::write(
            paths.skills.join("generated").join("gen-only.md"),
            FULL_SKILL,
        )
        .unwrap();
        let body = read_inner(&paths, "gen-only").unwrap();
        assert_eq!(body.origin, SkillOrigin::Generated);
        assert!(body.content.contains("## Procedure"));
        assert!(read_inner(&paths, "missing").is_err());
        let _ = fs::remove_dir_all(&paths.data_root);
    }
}
