use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use cookie_agent_protocol::{ModelKey, PermissionAction, SkillSource, WildcardPattern, paths};
use serde::{Deserialize, Serialize};

use crate::ConfigError;

const MAX_SKILL_BYTES: u64 = 256 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SkillContext {
    Fork,
}

#[derive(Clone, Debug)]
pub struct SkillAllowedTool {
    pub action: PermissionAction,
    pub pattern: WildcardPattern,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct SkillFrontmatter {
    pub name: String,
    pub description: String,
    #[serde(default, rename = "when_to_use")]
    pub when_to_use: Option<String>,
    #[serde(default, deserialize_with = "deserialize_allowed_tools")]
    pub allowed_tools: Vec<SkillAllowedTool>,
    #[serde(default)]
    pub disable_model_invocation: bool,
    #[serde(default = "default_true")]
    pub user_invocable: bool,
    #[serde(default, deserialize_with = "deserialize_model")]
    pub model: Option<ModelKey>,
    #[serde(default)]
    pub context: Option<SkillContext>,
    #[serde(default)]
    pub argument_hint: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub compatibility: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, serde_yaml::Value>,
}

const fn default_true() -> bool {
    true
}

fn deserialize_allowed_tools<'de, D>(deserializer: D) -> Result<Vec<SkillAllowedTool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    parse_allowed_tools(&value).map_err(serde::de::Error::custom)
}

fn deserialize_model<'de, D>(deserializer: D) -> Result<Option<ModelKey>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer)?
        .map(|value| {
            value
                .parse::<ModelKey>()
                .map_err(|_| serde::de::Error::custom(format!("invalid skill model `{value}`")))
        })
        .transpose()
}

fn parse_allowed_tools(value: &str) -> Result<Vec<SkillAllowedTool>, String> {
    if value.is_empty() || value.trim().is_empty() {
        return Err("allowed-tools contains an empty token".into());
    }
    let mut parsed = Vec::new();
    let mut offset = 0;
    while offset < value.len() {
        while value[offset..].starts_with(char::is_whitespace) {
            offset += value[offset..]
                .chars()
                .next()
                .expect("offset is within string")
                .len_utf8();
            if offset == value.len() {
                break;
            }
        }
        if offset == value.len() {
            break;
        }
        let start = offset;
        let name_end = value[offset..]
            .char_indices()
            .find_map(|(index, character)| {
                (character == '(' || character.is_whitespace()).then_some(offset + index)
            })
            .unwrap_or(value.len());
        if name_end == start {
            return Err(format!(
                "malformed allowed-tools token near `{}`: tool name is empty",
                &value[start..]
            ));
        }
        let name = &value[start..name_end];
        offset = name_end;
        let pattern = if offset < value.len() && value[offset..].starts_with('(') {
            offset += 1;
            let pattern_start = offset;
            let mut depth = 1_u32;
            let mut closing = None;
            for (index, character) in value[offset..].char_indices() {
                match character {
                    '(' => depth = depth.saturating_add(1),
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            closing = Some(offset + index);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let closing = closing.ok_or_else(|| {
                format!("malformed allowed-tools token `{name}`: unbalanced parentheses")
            })?;
            if closing == pattern_start {
                return Err(format!(
                    "malformed allowed-tools token `{name}()`: pattern is empty"
                ));
            }
            offset = closing + 1;
            if offset < value.len()
                && value[offset..]
                    .chars()
                    .next()
                    .is_some_and(|character| !character.is_whitespace())
            {
                return Err(format!(
                    "malformed allowed-tools token `{}`: expected whitespace after final `)`",
                    &value[start..]
                ));
            }
            &value[pattern_start..closing]
        } else {
            "*"
        };
        let action = tool_action(name)
            .map_err(|error| format!("invalid allowed-tools tool `{name}`: {error}"))?;
        if let Some(prefix) = pattern.strip_suffix(":*") {
            if prefix.is_empty() {
                return Err(format!(
                    "malformed allowed-tools token `{name}({pattern})`: prefix is empty"
                ));
            }
            for expanded in [prefix.to_owned(), format!("{prefix} *")] {
                let pattern = WildcardPattern::new(expanded).map_err(|error| {
                    format!("invalid allowed-tools prefix for `{name}`: {error}")
                })?;
                parsed.push(SkillAllowedTool {
                    action: action.clone(),
                    pattern,
                });
            }
        } else {
            let pattern = WildcardPattern::new(pattern)
                .map_err(|error| format!("invalid allowed-tools pattern for `{name}`: {error}"))?;
            parsed.push(SkillAllowedTool { action, pattern });
        }
    }
    if parsed.is_empty() {
        return Err("allowed-tools contains an empty token".into());
    }
    Ok(parsed)
}

/// The permission action an `allowed-tools` name grants. The names of the
/// tools Cookie Agent ships map case-insensitively (`Edit` grants `write`),
/// and so does `WebFetch`, as skills written for other agents name the web
/// fetch tool; any other name is the action itself, lowercased, so a skill
/// can grant a runtime's own action.
fn tool_action(
    name: &str,
) -> Result<PermissionAction, cookie_agent_protocol::PermissionActionError> {
    if name.eq_ignore_ascii_case("edit") {
        return Ok(PermissionAction::WRITE);
    }
    if name.eq_ignore_ascii_case("webfetch") {
        return Ok(PermissionAction::WEB_FETCH);
    }
    PermissionAction::new(name.to_ascii_lowercase())
}

#[derive(Clone, Debug)]
pub struct SkillDocument {
    pub frontmatter: SkillFrontmatter,
    pub body: String,
    /// The `SKILL.md` text the document was parsed from, line endings
    /// normalized. A coding runtime sends it to the daemon.
    pub document: String,
    pub source: SkillSource,
    pub path: PathBuf,
    pub base_dir: PathBuf,
    pub supporting_files: Vec<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct SkillDiscovery {
    pub name: String,
    pub source: SkillSource,
    pub path: PathBuf,
    pub precedence_winner: bool,
}

#[derive(Clone, Debug)]
pub struct SkillDiagnostic {
    pub name: String,
    pub message: String,
    pub shadowed_path: PathBuf,
    pub winner_path: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub struct SkillRegistry {
    skills: BTreeMap<String, SkillDocument>,
    discoveries: Vec<SkillDiscovery>,
    diagnostics: Vec<SkillDiagnostic>,
}

impl SkillRegistry {
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&SkillDocument> {
        self.skills.get(name)
    }

    pub fn skills(&self) -> impl ExactSizeIterator<Item = (&String, &SkillDocument)> {
        self.skills.iter()
    }

    #[must_use]
    pub fn discoveries(&self) -> &[SkillDiscovery] {
        &self.discoveries
    }

    #[must_use]
    pub fn diagnostics(&self) -> &[SkillDiagnostic] {
        &self.diagnostics
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }

    /// A registry of already discovered skills, as a runtime reported them:
    /// the precedence winners and every discovery.
    ///
    /// # Errors
    ///
    /// Fails when two skills share a name.
    pub fn from_parts(
        skills: Vec<SkillDocument>,
        discoveries: Vec<SkillDiscovery>,
    ) -> Result<Self, ConfigError> {
        let mut registry = Self {
            discoveries,
            ..Self::default()
        };
        for skill in skills {
            let name = skill.frontmatter.name.clone();
            if registry.skills.contains_key(&name) {
                return Err(skill_document(
                    &skill.path,
                    format!("skill `{name}` is reported twice"),
                ));
            }
            registry.skills.insert(name, skill);
        }
        Ok(registry)
    }
}

/// Parses a `SKILL.md` text a runtime reported, with the same rules as
/// discovery: the frontmatter name must match the skill directory
/// `base_dir`.
///
/// # Errors
///
/// Fails when the document is malformed or too large.
pub fn parse_skill_document(
    document: &str,
    source: SkillSource,
    path: &Path,
    base_dir: &Path,
    supporting_files: Vec<PathBuf>,
) -> Result<SkillDocument, ConfigError> {
    if document.len() as u64 > MAX_SKILL_BYTES {
        return Err(skill_document(path, "SKILL.md exceeds 256 KiB"));
    }
    let directory_name = base_dir
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| ConfigError::SkillName {
            path: base_dir.to_owned(),
            name: "<non-UTF-8>".into(),
        })?;
    validate_name(directory_name, base_dir)?;
    let mut skill = parse_skill_text(directory_name, document.as_bytes(), source, path, base_dir)?;
    skill.supporting_files = supporting_files;
    Ok(skill)
}

/// Loads the user skills (`~/.agents/skills`, then the cookie-agent user root)
/// once for engine construction; the global runtime contributes them. Skill
/// files are intentionally not hot-reloaded.
pub fn load_user_skills() -> Result<SkillRegistry, ConfigError> {
    load_user_skills_with_official(false)
}

/// [`load_user_skills`], with the official skills of the data root below
/// them when `official` is on (`[skills] official`).
pub fn load_user_skills_with_official(official: bool) -> Result<SkillRegistry, ConfigError> {
    let shared_user = paths::home_dir()
        .ok()
        .map(|home| home.join(".agents/skills"));
    let user = user_skill_root();
    let official_root = official
        .then(|| {
            paths::user_data_root()
                .ok()
                .map(|root| official_skills_root(&root))
        })
        .flatten();
    load_skill_roots_with_official(
        official_root.as_deref(),
        shared_user.as_deref(),
        user.as_deref(),
        &[],
    )
}

/// Loads the project skills a coding runtime contributes for `workspace`:
/// each directory from the repository root (the nearest ancestor with
/// `.git`, else the workspace itself) down to the workspace, in that order.
pub fn load_project_skills(workspace: &Path) -> Result<SkillRegistry, ConfigError> {
    let workspace =
        cookie_agent_protocol::paths::canonicalize(workspace).map_err(ConfigError::Io)?;
    load_skill_roots(None, None, &project_skill_roots(&workspace))
}

/// Loads explicit skill roots in low-to-high project precedence order.
///
/// `shared_user_root` is the cross-client `~/.agents/skills` convention and ranks below the
/// cookie-agent-native user root. Each project directory contributes its `.agents/skills` root
/// before its `.cookie-agent/skills` root, so native roots win same-scope name collisions.
pub fn load_skill_roots(
    shared_user_root: Option<&Path>,
    user_root: Option<&Path>,
    project_roots: &[PathBuf],
) -> Result<SkillRegistry, ConfigError> {
    load_skill_roots_with_official(None, shared_user_root, user_root, project_roots)
}

/// The folder of the official skills the daemon keeps up to date, below the
/// data root: `<data_root>/official_skills`.
#[must_use]
pub fn official_skills_root(data_root: &Path) -> PathBuf {
    data_root.join(OFFICIAL_SKILLS_DIRECTORY)
}

/// The name of the official skills folder below the data root.
pub const OFFICIAL_SKILLS_DIRECTORY: &str = "official_skills";

/// [`load_skill_roots`] with the official skills folder as the lowest root:
/// any user or project skill of the same name wins. Entries of that folder
/// whose names start with `.` (the daemon's own index) are not skills.
pub fn load_skill_roots_with_official(
    official_root: Option<&Path>,
    shared_user_root: Option<&Path>,
    user_root: Option<&Path>,
    project_roots: &[PathBuf],
) -> Result<SkillRegistry, ConfigError> {
    let mut candidates = Vec::new();
    if let Some(root) = official_root {
        candidates.extend(load_root_skipping_hidden(
            root,
            SkillSource::Official,
            true,
        )?);
    }
    if let Some(root) = shared_user_root {
        candidates.extend(load_root(root, SkillSource::User)?);
    }
    if let Some(root) = user_root {
        candidates.extend(load_root(root, SkillSource::User)?);
    }
    for directory in project_roots {
        candidates.extend(load_root(
            &directory.join(".agents/skills"),
            SkillSource::Project,
        )?);
        candidates.extend(load_root(
            // Part by part: on Windows a `/` in here stays in the path shown.
            &directory.join(".cookie-agent").join("skills"),
            SkillSource::Project,
        )?);
    }

    let mut winner_index = BTreeMap::<String, usize>::new();
    for (index, document) in candidates.iter().enumerate() {
        winner_index.insert(document.frontmatter.name.clone(), index);
    }
    let mut registry = SkillRegistry::default();
    for (index, document) in candidates.into_iter().enumerate() {
        let name = document.frontmatter.name.clone();
        let precedence_winner = winner_index.get(&name) == Some(&index);
        registry.discoveries.push(SkillDiscovery {
            name: name.clone(),
            source: document.source,
            path: document.path.clone(),
            precedence_winner,
        });
        if precedence_winner {
            registry.skills.insert(name, document);
        }
    }
    for discovery in registry
        .discoveries
        .iter()
        .filter(|entry| entry.source == SkillSource::User && !entry.precedence_winner)
    {
        let winner = registry
            .skills
            .get(&discovery.name)
            .expect("shadowed skill has a winner");
        let winner_scope = match winner.source {
            SkillSource::User => "user",
            SkillSource::Project => "project",
            SkillSource::Official => "official",
        };
        registry.diagnostics.push(SkillDiagnostic {
            name: discovery.name.clone(),
            message: format!(
                "user skill `{}` is shadowed by {winner_scope} skill {}",
                discovery.name,
                winner.path.display()
            ),
            shadowed_path: discovery.path.clone(),
            winner_path: winner.path.clone(),
        });
    }
    registry.discoveries.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.path.cmp(&right.path))
    });
    Ok(registry)
}

fn user_skill_root() -> Option<PathBuf> {
    paths::user_data_root().ok().map(|root| root.join("skills"))
}

fn project_skill_roots(cwd: &Path) -> Vec<PathBuf> {
    let ancestors = cwd.ancestors().collect::<Vec<_>>();
    let stop = ancestors
        .iter()
        .position(|path| path.join(".git").exists())
        .unwrap_or(0);
    ancestors[..=stop]
        .iter()
        .rev()
        .map(|path| path.to_path_buf())
        .collect()
}

fn load_root(root: &Path, source: SkillSource) -> Result<Vec<SkillDocument>, ConfigError> {
    load_root_skipping_hidden(root, source, false)
}

fn load_root_skipping_hidden(
    root: &Path,
    source: SkillSource,
    skip_hidden: bool,
) -> Result<Vec<SkillDocument>, ConfigError> {
    let metadata = match fs::metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(ConfigError::Io(error)),
    };
    if !metadata.is_dir() {
        return Err(skill_document(root, "expected a skill root directory"));
    }
    let mut directories = fs::read_dir(root)
        .map_err(ConfigError::Io)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(ConfigError::Io)?;
    directories.sort_by_key(std::fs::DirEntry::file_name);
    let mut documents = Vec::new();
    for entry in directories {
        if skip_hidden && entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let file_type = entry.file_type().map_err(ConfigError::Io)?;
        if file_type.is_file() {
            continue;
        }
        if !file_type.is_dir() || file_type.is_symlink() {
            return Err(skill_document(
                &entry.path(),
                "expected a skill directory, not a symlink or special file",
            ));
        }
        let directory_name =
            entry
                .file_name()
                .into_string()
                .map_err(|_| ConfigError::SkillName {
                    path: entry.path(),
                    name: "<non-UTF-8>".into(),
                })?;
        validate_name(&directory_name, &entry.path())?;
        let path = entry.path().join("SKILL.md");
        let metadata = fs::metadata(&path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ConfigError::SkillDocument {
                    path: path.clone(),
                    message: "required SKILL.md was not found".into(),
                }
            } else {
                ConfigError::Io(error)
            }
        })?;
        if !metadata.is_file() || metadata.len() > MAX_SKILL_BYTES {
            return Err(ConfigError::SkillDocument {
                path,
                message: "SKILL.md is not a regular file or exceeds 256 KiB".into(),
            });
        }
        let bytes = fs::read(&path).map_err(ConfigError::Io)?;
        documents.push(parse_skill(
            &directory_name,
            &bytes,
            source,
            &path,
            &entry.path(),
        )?);
    }
    Ok(documents)
}

fn parse_skill(
    directory_name: &str,
    bytes: &[u8],
    source: SkillSource,
    path: &Path,
    base_dir: &Path,
) -> Result<SkillDocument, ConfigError> {
    let mut skill = parse_skill_text(directory_name, bytes, source, path, base_dir)?;
    skill.supporting_files = supporting_file_sample(base_dir, path)?;
    Ok(skill)
}

/// Parses a `SKILL.md` without looking at its directory.
fn parse_skill_text(
    directory_name: &str,
    bytes: &[u8],
    source: SkillSource,
    path: &Path,
    base_dir: &Path,
) -> Result<SkillDocument, ConfigError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| skill_document(path, "content is not UTF-8"))?
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let rest = text
        .strip_prefix("---\n")
        .ok_or_else(|| skill_document(path, "frontmatter must start with `---`"))?;
    let closing = rest
        .find("\n---\n")
        .ok_or_else(|| skill_document(path, "frontmatter must end with `---`"))?;
    let yaml = &rest[..closing];
    let frontmatter: SkillFrontmatter = serde_yaml::from_str(yaml).map_err(|error| {
        let rendered = error.to_string();
        let message = if rendered.contains("unknown field") {
            format!("unknown frontmatter field: {rendered}")
        } else if rendered.contains("missing field") {
            format!("missing required frontmatter field: {rendered}")
        } else {
            format!("malformed YAML frontmatter: {rendered}")
        };
        skill_document(path, message)
    })?;
    validate_name(&frontmatter.name, path)?;
    if frontmatter.name != directory_name {
        return Err(ConfigError::SkillNameMismatch {
            path: path.to_owned(),
            directory: directory_name.to_owned(),
            frontmatter: frontmatter.name,
        });
    }
    if frontmatter.description.is_empty()
        || frontmatter.description.len() > 1024
        || frontmatter.description.chars().any(char::is_control)
    {
        return Err(skill_document(
            path,
            "description must be 1-1024 control-free UTF-8 bytes",
        ));
    }
    let body = format!(
        "{}\n",
        rest[closing + "\n---\n".len()..].trim_end_matches('\n')
    );
    if body.trim().is_empty() {
        return Err(skill_document(path, "skill body is empty"));
    }
    Ok(SkillDocument {
        frontmatter,
        body,
        document: text,
        source,
        path: path.to_owned(),
        base_dir: base_dir.to_owned(),
        supporting_files: Vec::new(),
    })
}

fn validate_name(name: &str, path: &Path) -> Result<(), ConfigError> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        });
    if valid {
        Ok(())
    } else {
        Err(ConfigError::SkillName {
            path: path.to_owned(),
            name: name.to_owned(),
        })
    }
}

fn supporting_file_sample(base_dir: &Path, skill_path: &Path) -> Result<Vec<PathBuf>, ConfigError> {
    let mut pending = vec![base_dir.to_owned()];
    let mut files = BTreeSet::new();
    while let Some(directory) = pending.pop() {
        let mut entries = fs::read_dir(&directory)
            .map_err(ConfigError::Io)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(ConfigError::Io)?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let file_type = entry.file_type().map_err(ConfigError::Io)?;
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                pending.push(entry.path());
            } else if file_type.is_file() && entry.path() != skill_path {
                files.insert(entry.path());
                if files.len() == 10 {
                    return Ok(files.into_iter().collect());
                }
            }
        }
    }
    Ok(files.into_iter().collect())
}

fn skill_document(path: &Path, message: impl Into<String>) -> ConfigError {
    ConfigError::SkillDocument {
        path: path.to_owned(),
        message: message.into(),
    }
}

/// Renders the listing of `skills`, each under the name the session knows it
/// by: an intro saying that `tool` loads them, then one `- name: description`
/// line per skill. The lines fit in 1% of `context_tokens`, at about four
/// bytes a token: every `when_to_use` goes first, then the longest
/// descriptions are cut.
pub fn render_skill_listing<'a>(
    skills: impl IntoIterator<Item = (&'a str, &'a SkillDocument)>,
    tool: &str,
    context_tokens: u64,
) -> Result<String, ConfigError> {
    let skills = skills.into_iter().collect::<Vec<_>>();
    if skills.is_empty() {
        return Ok(String::new());
    }
    let budget = usize::try_from(context_tokens / 100)
        .unwrap_or(usize::MAX)
        .saturating_mul(4);
    let mut descriptions = skills
        .iter()
        .map(|(_, skill)| skill.frontmatter.description.clone())
        .collect::<Vec<_>>();
    let names = skills.iter().map(|(name, _)| *name).collect::<Vec<_>>();
    let with_when = skills
        .iter()
        .zip(&descriptions)
        .map(
            |((_, skill), description)| match &skill.frontmatter.when_to_use {
                Some(when) => format!("{description} {}", one_line(when)),
                None => description.clone(),
            },
        )
        .collect::<Vec<_>>();
    let mut lines = skill_lines(&names, &with_when);
    if lines.len() > budget {
        lines = skill_lines(&names, &descriptions);
    }
    while lines.len() > budget {
        let Some((index, _)) = descriptions
            .iter()
            .enumerate()
            .filter(|(_, description)| !description.is_empty())
            .max_by_key(|(_, description)| description.len())
        else {
            return Err(ConfigError::SkillListingBudget);
        };
        descriptions[index].pop();
        lines = skill_lines(&names, &descriptions);
    }
    Ok(format!(
        "The following skills are available. When a task matches a skill's description, \
         load it by name with {tool} before starting.\n\n{lines}"
    ))
}

/// One `- name: description` line for each name, without a trailing newline.
fn skill_lines(names: &[&str], descriptions: &[String]) -> String {
    names
        .iter()
        .zip(descriptions)
        .map(|(name, description)| {
            let description = description.trim_end();
            if description.is_empty() {
                format!("- {name}")
            } else {
                format!("- {name}: {description}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `text` on one line, so it cannot start a line of its own in the listing.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use cookie_agent_protocol::PermissionAction;

    use super::{load_skill_roots, parse_allowed_tools, render_skill_listing, validate_name};
    use crate::simple_wildcard_match;

    #[test]
    fn validates_locked_skill_name_grammar() {
        for valid in ["a", "review-code", "skill9"] {
            assert!(validate_name(valid, std::path::Path::new(valid)).is_ok());
        }
        for invalid in ["", "UPPER", "two--parts", "-leading", "trailing-"] {
            assert!(validate_name(invalid, std::path::Path::new(invalid)).is_err());
        }
    }

    #[test]
    fn parses_agentskills_allowed_tools_format() {
        let parsed = parse_allowed_tools("Bash(git:*) Bash(jq:*) Read").expect("spec example");
        assert_eq!(parsed.len(), 5);
        assert_eq!(parsed[0].action, PermissionAction::BASH);
        assert_eq!(parsed[0].pattern.as_str(), "git");
        assert_eq!(parsed[1].pattern.as_str(), "git *");
        assert_eq!(parsed[2].pattern.as_str(), "jq");
        assert_eq!(parsed[3].pattern.as_str(), "jq *");
        assert_eq!(parsed[4].action, PermissionAction::READ);
        assert_eq!(parsed[4].pattern.as_str(), "*");
        for command in ["git", "git status", "git commit -m x"] {
            assert!(
                parsed[..2]
                    .iter()
                    .any(|grant| simple_wildcard_match(grant.pattern.as_str(), command)),
                "git prefix must grant {command:?}"
            );
        }
        assert!(
            !parsed[..2]
                .iter()
                .any(|grant| { simple_wildcard_match(grant.pattern.as_str(), "cargo test") })
        );

        let parsed = parse_allowed_tools(
            "read READ ReAd edit EDIT Write BASH(git commit -m *) McP(api(call *)) Webfetch(https://example.org/*) WEBFETCH",
        )
        .expect("case variants and patterns with spaces/parens");
        assert_eq!(parsed[0].action, PermissionAction::READ);
        assert_eq!(parsed[1].action, PermissionAction::READ);
        assert_eq!(parsed[2].action, PermissionAction::READ);
        assert_eq!(parsed[3].action, PermissionAction::WRITE);
        assert_eq!(parsed[4].action, PermissionAction::WRITE);
        assert_eq!(parsed[5].action, PermissionAction::WRITE);
        assert_eq!(parsed[6].action, PermissionAction::BASH);
        assert_eq!(parsed[6].pattern.as_str(), "git commit -m *");
        assert_eq!(parsed[7].action, PermissionAction::MCP);
        assert_eq!(parsed[7].pattern.as_str(), "api(call *)");
        assert_eq!(parsed[8].action, PermissionAction::WEB_FETCH);
        assert_eq!(parsed[8].pattern.as_str(), "https://example.org/*");
        assert_eq!(parsed[9].action, PermissionAction::WEB_FETCH);
        assert_eq!(parsed[9].pattern.as_str(), "*");

        let passthrough =
            parse_allowed_tools("Write(src/**) Bash(git commit -m *)").expect("pass-through globs");
        assert_eq!(passthrough[0].pattern.as_str(), "src/**");
        assert_eq!(passthrough[1].pattern.as_str(), "git commit -m *");
    }

    #[test]
    fn rejects_unknown_and_malformed_allowed_tools_tokens() {
        // A name that is no built-in tool is a runtime's own action.
        let custom = parse_allowed_tools("Browse(https://*)").unwrap();
        assert_eq!(custom[0].action.as_str(), "browse");
        assert_eq!(custom[0].pattern.as_str(), "https://*");
        for invalid in ["Web-Fetch", "plugin:x"] {
            let error = parse_allowed_tools(invalid).unwrap_err();
            assert!(
                error.contains(&format!("invalid allowed-tools tool `{invalid}`")),
                "{error}"
            );
        }

        for malformed in ["", "Bash(", "Bash()", "Bash(:*)", "(git:*)", "Bash(git:*))"] {
            assert!(
                parse_allowed_tools(malformed).is_err(),
                "expected malformed token error for {malformed:?}"
            );
        }
    }

    #[test]
    fn invalid_model_key_is_a_targeted_load_error() {
        let temp = tempfile::tempdir().expect("tempdir");
        write_skill(
            &temp.path().join(".cookie-agent/skills"),
            "model-test",
            "model-test",
            "model: not-a-model-key\n",
            "body",
        );
        let error = load_skill_roots(None, None, &[temp.path().to_owned()]).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("invalid skill model `not-a-model-key`"),
            "{error}"
        );
    }

    fn write_skill(root: &std::path::Path, directory: &str, name: &str, extra: &str, body: &str) {
        let directory = root.join(directory);
        fs::create_dir_all(&directory).expect("skill directory");
        fs::write(
            directory.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Test skill\n{extra}---\n{body}\n"),
        )
        .expect("skill document");
    }

    #[test]
    fn discovery_skips_regular_files_but_not_symlinks() {
        let root = tempfile::tempdir().expect("tempdir");
        let root = root.path();
        write_skill(root, "review", "review", "", "review");
        fs::write(root.join(".DS_Store"), b"").expect("metadata");
        let load = || load_skill_roots(Some(root), None, &[]);
        assert!(load().expect("registry").get("review").is_some());
        #[cfg(unix)]
        {
            let link = root.join("link");
            std::os::unix::fs::symlink(root.join(".DS_Store"), &link).expect("link");
            let error = load().expect_err("unsafe link").to_string();
            assert!(error.contains(&link.display().to_string()), "{error}");
        }
    }

    #[test]
    fn project_skill_shadows_user_and_records_diagnostic() {
        let temp = tempfile::tempdir().expect("tempdir");
        let user = temp.path().join("user");
        let project = temp.path().join("project");
        write_skill(&user, "review", "review", "", "user body");
        write_skill(
            &project.join(".cookie-agent/skills"),
            "review",
            "review",
            "",
            "project body",
        );
        let registry = load_skill_roots(None, Some(&user), &[project]).expect("registry");
        assert_eq!(
            registry.get("review").expect("winner").body,
            "project body\n"
        );
        assert_eq!(registry.diagnostics().len(), 1);
        assert_eq!(registry.discoveries().len(), 2);
    }

    #[test]
    fn precedence_runs_shared_user_then_user_then_project_shared_then_native() {
        let temp = tempfile::tempdir().expect("tempdir");
        let shared_user = temp.path().join("shared-user");
        let user = temp.path().join("user");
        let project = temp.path().join("project");
        // Distinct names per root all load.
        write_skill(
            &shared_user,
            "shared-only",
            "shared-only",
            "",
            "shared user body",
        );
        write_skill(&user, "user-only", "user-only", "", "user body");
        write_skill(
            &project.join(".agents/skills"),
            "project-shared-only",
            "project-shared-only",
            "",
            "project shared body",
        );
        // Same name at every level: native project wins, then project .agents,
        // then native user, then shared user.
        write_skill(
            &shared_user,
            "contested",
            "contested",
            "",
            "shared user body",
        );
        write_skill(&user, "contested", "contested", "", "user body");
        write_skill(
            &project.join(".agents/skills"),
            "contested",
            "contested",
            "",
            "project shared body",
        );
        write_skill(
            &project.join(".cookie-agent/skills"),
            "contested",
            "contested",
            "",
            "project native body",
        );
        let registry =
            load_skill_roots(Some(&shared_user), Some(&user), &[project]).expect("registry");
        assert_eq!(
            registry.get("shared-only").expect("shared").body,
            "shared user body\n"
        );
        assert_eq!(registry.get("user-only").expect("user").body, "user body\n");
        assert_eq!(
            registry
                .get("project-shared-only")
                .expect("project shared")
                .body,
            "project shared body\n"
        );
        assert_eq!(
            registry.get("contested").expect("winner").body,
            "project native body\n"
        );
        // Every shadowed user-scope discovery records a diagnostic.
        assert_eq!(registry.diagnostics().len(), 2);
        assert_eq!(registry.discoveries().len(), 7);
        // Native user beats shared user.
        let without_project = load_skill_roots(Some(&shared_user), Some(&user), &[])
            .expect("registry without project");
        assert_eq!(
            without_project.get("contested").expect("winner").body,
            "user body\n"
        );
        assert_eq!(without_project.diagnostics().len(), 1);
        assert!(
            without_project.diagnostics()[0]
                .message
                .contains("shadowed by user skill"),
            "{}",
            without_project.diagnostics()[0].message
        );
        // Project `.agents/skills` beats native user.
        let shared_only_project = temp.path().join("shared-project-only");
        write_skill(
            &shared_only_project.join(".agents/skills"),
            "contested",
            "contested",
            "",
            "project shared body",
        );
        let over_user = load_skill_roots(
            Some(&shared_user),
            Some(&user),
            std::slice::from_ref(&shared_only_project),
        )
        .expect("registry with shared project root");
        assert_eq!(
            over_user.get("contested").expect("winner").body,
            "project shared body\n"
        );
        // Native project beats project `.agents/skills` within the same directory.
        write_skill(
            &shared_only_project.join(".cookie-agent/skills"),
            "contested",
            "contested",
            "",
            "project native body",
        );
        let within_project =
            load_skill_roots(None, None, &[shared_only_project]).expect("registry within project");
        assert_eq!(
            within_project.get("contested").expect("winner").body,
            "project native body\n"
        );
    }

    #[test]
    fn mismatched_name_and_unknown_field_are_targeted_errors() {
        let temp = tempfile::tempdir().expect("tempdir");
        write_skill(
            &temp.path().join(".cookie-agent/skills"),
            "right",
            "wrong",
            "",
            "body",
        );
        assert!(
            load_skill_roots(None, None, &[temp.path().to_owned()])
                .unwrap_err()
                .to_string()
                .contains("name mismatch")
        );

        let temp = tempfile::tempdir().expect("tempdir");
        write_skill(
            &temp.path().join(".cookie-agent/skills"),
            "right",
            "right",
            "surprise: true\n",
            "body",
        );
        assert!(
            load_skill_roots(None, None, &[temp.path().to_owned()])
                .unwrap_err()
                .to_string()
                .contains("unknown frontmatter field")
        );
    }

    #[test]
    fn listing_drops_when_to_use_then_truncates_without_dropping_skill() {
        let temp = tempfile::tempdir().expect("tempdir");
        let description = "d".repeat(500);
        let directory = temp.path().join(".cookie-agent/skills/budget");
        fs::create_dir_all(&directory).expect("skill directory");
        fs::write(
            directory.join("SKILL.md"),
            format!(
                "---\nname: budget\ndescription: {description}\nwhen_to_use: {}\n---\nbody\n",
                "w".repeat(500)
            ),
        )
        .expect("skill document");
        let registry = load_skill_roots(None, None, &[temp.path().to_owned()]).expect("registry");
        let rendered = render_skill_listing(
            registry
                .skills()
                .map(|(name, skill)| (name.as_str(), skill)),
            "the `skill` tool",
            10_000,
        )
        .expect("bounded listing");
        let lines = rendered.lines().last().expect("the skill's line");
        assert!(lines.len() <= 400);
        assert!(lines.starts_with("- budget: "));
        assert!(!rendered.contains(&"w".repeat(100)));
    }

    fn skill_at(root: &std::path::Path, name: &str, frontmatter: &str) {
        let directory = root.join(".cookie-agent/skills").join(name);
        fs::create_dir_all(&directory).expect("skill directory");
        fs::write(
            directory.join("SKILL.md"),
            format!("---\nname: {name}\n{frontmatter}---\nbody\n"),
        )
        .expect("skill document");
    }

    #[test]
    fn the_listing_gives_each_skill_one_line_of_what_its_author_wrote() {
        let temp = tempfile::tempdir().expect("tempdir");
        skill_at(
            temp.path(),
            "first",
            "description: Handles <tags> & more.\nwhen_to_use: |\n  Use often.\n  - forged: entry\n",
        );
        skill_at(temp.path(), "second", "description: Plain.\n");
        let registry = load_skill_roots(None, None, &[temp.path().to_owned()]).expect("registry");
        let rendered = render_skill_listing(
            registry
                .skills()
                .map(|(name, skill)| (name.as_str(), skill)),
            "cookie's `skill` tool",
            200_000,
        )
        .expect("listing");
        assert!(
            rendered
                .lines()
                .next()
                .unwrap()
                .contains("cookie's `skill` tool")
        );
        let entries = rendered
            .lines()
            .filter(|line| line.starts_with("- "))
            .collect::<Vec<_>>();
        assert_eq!(
            entries,
            [
                "- first: Handles <tags> & more. Use often. - forged: entry",
                "- second: Plain."
            ]
        );
        assert!(!rendered.contains("SKILL.md"), "{rendered}");
    }

    #[test]
    fn a_listing_with_no_room_for_descriptions_keeps_the_names_or_fails() {
        let temp = tempfile::tempdir().expect("tempdir");
        skill_at(temp.path(), "only", "description: Long enough to be cut.\n");
        let registry = load_skill_roots(None, None, &[temp.path().to_owned()]).expect("registry");
        let render = |context_tokens| {
            render_skill_listing(
                registry
                    .skills()
                    .map(|(name, skill)| (name.as_str(), skill)),
                "the `skill` tool",
                context_tokens,
            )
        };
        // 200 tokens leave 8 bytes: just `- only`.
        let rendered = render(200).expect("the name fits");
        assert_eq!(rendered.lines().last(), Some("- only"));
        assert!(render(100).is_err(), "4 bytes hold not even the name");
    }
}
