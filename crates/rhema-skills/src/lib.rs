//! rhema-skills: discovery of markdown skills, the folders of
//! instruction files an agent loads on demand.
//!
//! A skill is a folder holding a `SKILL.md` whose YAML frontmatter
//! carries a `description`, the trigger. Only name, trigger, and file
//! enter a system prompt; the model reads a skill's body itself with
//! the bash tool (`cat`) when a trigger applies, so skills need no
//! tool of their own, no approval, and no machinery beyond discovery.
//! Skills shadow by folder name across four tiers. From highest to
//! lowest: the workspace's `.rhema/skills`, rhema's global directory,
//! the workspace's `.agents/skills`, and `~/.agents/skills`. A rhema
//! skill of the same name hides an `.agents` one, never the reverse.
//! Each discovered skill carries the tier it came from, so a consumer
//! routes by tier and never matches the tier directories' paths.
//!
//! rhema-prompt renders the discovered list into its template; the
//! sandbox seeders, the subagent specs, and the settings UI read the
//! same discovery.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The largest `SKILL.md` discovery will read. A skill body is prompt
/// material, not a data store; the cap keeps a cloned repository from
/// stalling startup with a huge or endless file.
pub const MAX_SKILL_BYTES: u64 = 1024 * 1024;

/// The shadowing tier a skill was discovered in, from the top of the
/// order down. Discovery stamps it on every [`Skill`], so a consumer
/// tags or routes by tier, and a tier's directory can move or a tier
/// join the order without touching any consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SkillTier {
    /// The workspace's `.rhema/skills`, the top of the shadowing
    /// order.
    Workspace,
    /// rhema's global config directory, over the `.agents` tiers.
    Global,
    /// The workspace's `.agents/skills`, the `skills` CLI's project
    /// tier, over the home one.
    WorkspaceAgents,
    /// The home `~/.agents/skills`, the bottom of the order.
    HomeAgents,
}

/// One discovered skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skill {
    /// The folder's name.
    pub name: String,
    /// The frontmatter description, the trigger shown to the model.
    pub description: String,
    /// The frontmatter license, when the skill declares one, a short
    /// SPDX name or a name-and-copyright line the UIs show under the
    /// description. Absent on skills authored into their repository.
    pub license: Option<String>,
    /// Absolute path of the `SKILL.md` the model reads.
    pub path: PathBuf,
    /// The tier discovery read the skill from. The path alone does not
    /// say where a skill lives; a consumer tags or routes by this,
    /// never by matching the path against a tier directory.
    pub tier: SkillTier,
    /// The whole `SKILL.md`, frontmatter included, as discovery read
    /// it. Only the transcript's skill pinning consumes it today; the
    /// prompt carries name, trigger, and path only.
    pub body: String,
}

/// The `SKILL.md` frontmatter this crate reads. Everything else in the
/// block is ignored.
#[derive(Debug, Deserialize)]
struct Frontmatter {
    description: String,
    license: Option<String>,
}

/// The workspace's skill tier (`<workspace>/.rhema/skills`), the top
/// of the shadowing order, over the global directories.
pub fn skills_dir(workspace: &Path) -> PathBuf {
    rhema_core::workspace::rhema_dir(workspace).join("skills")
}

/// The workspace's cross-agent skill tier (`<workspace>/.agents/skills`),
/// under the two rhema tiers and over `~/.agents/skills`: other agents
/// and the `skills` CLI install project skills here.
pub fn agents_skills_dir(workspace: &Path) -> PathBuf {
    workspace.join(".agents").join("skills")
}

/// Discovers skills from the lowest shadowing tier up: the cross-agent
/// `agents` directory, the workspace's `.agents/skills`, rhema's own
/// `global` directory, then the workspace's `.rhema/skills`. A name
/// found twice appears once, the higher tier shadowing the lower by
/// folder name, so a skill in either rhema directory hides the
/// `.agents` copy of the same name.
/// A folder is a skill only when its `SKILL.md` parses with a
/// `description`; the trigger is the whole point, and an undescribed
/// skill has nothing to show the model.
pub fn discover(agents: Option<&Path>, global: Option<&Path>, workspace: &Path) -> Vec<Skill> {
    let mut by_name: BTreeMap<String, Skill> = BTreeMap::new();
    if let Some(agents) = agents {
        collect_into(agents, SkillTier::HomeAgents, &mut by_name);
    }
    collect_into(
        &agents_skills_dir(workspace),
        SkillTier::WorkspaceAgents,
        &mut by_name,
    );
    if let Some(global) = global {
        collect_into(global, SkillTier::Global, &mut by_name);
    }
    collect_into(&skills_dir(workspace), SkillTier::Workspace, &mut by_name);
    by_name.into_values().collect()
}

/// Reads every skill directly under `dir` into the map, keyed by folder
/// name, each stamped with `tier`.
fn collect_into(dir: &Path, tier: SkillTier, by_name: &mut BTreeMap<String, Skill>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        // A symlinked directory is not a skill folder: the file below
        // may point anywhere.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() {
            continue;
        }
        let path = entry.path();
        let file = path.join("SKILL.md");
        // Only a regular file, never a symlink: a cloned repo can
        // point one at a device or a file outside the tree, and
        // discovery must not follow it.
        let Ok(metadata) = std::fs::symlink_metadata(&file) else {
            continue;
        };
        if !metadata.file_type().is_file() || metadata.len() > MAX_SKILL_BYTES {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&file) else {
            continue;
        };
        let Some((description, license)) = parse_description(&raw) else {
            continue;
        };
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        by_name.insert(
            name.clone(),
            Skill {
                name,
                description,
                license,
                path: file,
                tier,
                body: raw,
            },
        );
    }
}

/// The `description` out of a leading `---` frontmatter block, and the
/// optional `license`; `None` for the description when there is no
/// block or no field, which makes the folder not a skill at all.
///
/// Tier-three skill folders cross machines and tools, so the fence is
/// tolerated in the spellings a foreign editor leaves behind: a UTF-8
/// BOM in front of it, and the CRLF line endings of a file authored
/// on Windows. Refusing them drops a skill from the prompt and the
/// pin list with no diagnostic anywhere.
fn parse_description(raw: &str) -> Option<(String, Option<String>)> {
    let raw = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let rest = raw
        .strip_prefix("---\n")
        .or_else(|| raw.strip_prefix("---\r\n"))?;
    let block = rest.split_once("\n---")?.0;
    let front: Frontmatter = serde_saphyr::from_str(block).ok()?;
    let description = front.description.trim();
    (!description.is_empty()).then(|| {
        (
            description.to_owned(),
            front
                .license
                .map(|license| license.trim().to_owned())
                .filter(|license| !license.is_empty()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_skill(dir: &Path, name: &str, description: &str) -> PathBuf {
        let folder = dir.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("SKILL.md");
        std::fs::write(
            &file,
            format!("---\ndescription: {description}\n---\n\nDo the thing.\n"),
        )
        .unwrap();
        file
    }

    #[test]
    fn frontmatter_tolerates_crlf_line_endings() {
        let crlf = "---\r\ndescription: the trigger\r\n---\r\n\r\nDo the thing.\r\n";
        let (description, license) = parse_description(crlf).expect("the CRLF fence parses");
        assert_eq!(description, "the trigger");
        assert_eq!(license, None);
    }

    #[test]
    fn frontmatter_tolerates_a_bom_before_the_fence() {
        let bom = "\u{FEFF}---\ndescription: the trigger\n---\n\nDo the thing.\n";
        let (description, _) = parse_description(bom).expect("the BOM fence parses");
        assert_eq!(description, "the trigger");
    }

    #[test]
    fn a_crlf_skill_reaches_the_discovery_list() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("crlf-skill");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("SKILL.md"),
            "---\r\ndescription: the crlf trigger\r\n---\r\n\r\nDo the thing.\r\n",
        )
        .unwrap();
        let mut by_name = BTreeMap::new();
        collect_into(dir.path(), SkillTier::Global, &mut by_name);
        let skill = by_name.get("crlf-skill").expect("the folder is a skill");
        assert_eq!(skill.description, "the crlf trigger");
    }

    #[test]
    fn discovery_reads_global_and_project_sorted_by_name() {
        let global = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        write_skill(global.path(), "zskill", "the z trigger");
        write_skill(
            &workspace.path().join(".rhema").join("skills"),
            "askill",
            "the a trigger",
        );

        let skills = discover(None, Some(global.path()), workspace.path());
        assert_eq!(
            skills,
            vec![
                Skill {
                    name: "askill".into(),
                    description: "the a trigger".into(),
                    license: None,
                    path: workspace.path().join(".rhema/skills/askill/SKILL.md"),
                    tier: SkillTier::Workspace,
                    body: "---\ndescription: the a trigger\n---\n\nDo the thing.\n".into(),
                },
                Skill {
                    name: "zskill".into(),
                    description: "the z trigger".into(),
                    license: None,
                    path: global.path().join("zskill/SKILL.md"),
                    tier: SkillTier::Global,
                    body: "---\ndescription: the z trigger\n---\n\nDo the thing.\n".into(),
                },
            ]
        );
    }

    #[test]
    fn an_oversized_skill_is_not_read() {
        let global = tempfile::tempdir().unwrap();
        let folder = global.path().join("huge");
        std::fs::create_dir_all(&folder).unwrap();
        let mut raw = b"---\ndescription: huge\n---\n".to_vec();
        raw.resize(MAX_SKILL_BYTES as usize + 1, b'x');
        std::fs::write(folder.join("SKILL.md"), raw).unwrap();

        assert!(discover(None, Some(global.path()), Path::new("/nowhere")).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_skill_is_not_followed() {
        let global = tempfile::tempdir().unwrap();
        let real = write_skill(global.path(), "real", "the real trigger");
        let linked = global.path().join("linked");
        std::fs::create_dir_all(&linked).unwrap();
        std::os::unix::fs::symlink(&real, linked.join("SKILL.md")).unwrap();

        let skills = discover(None, Some(global.path()), Path::new("/nowhere"));
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "real");
    }

    #[test]
    fn the_license_field_rides_the_frontmatter_when_present() {
        let global = tempfile::tempdir().unwrap();
        let folder = global.path().join("borrowed");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("SKILL.md"),
            "---\ndescription: a trigger\nlicense: MIT (c) someone\n---\nbody",
        )
        .unwrap();

        let skills = discover(None, Some(global.path()), Path::new("/nowhere"));
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].license.as_deref(), Some("MIT (c) someone"));
    }

    #[test]
    fn a_project_skill_shadows_a_global_one_by_name() {
        let global = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        write_skill(global.path(), "shared", "global trigger");
        write_skill(
            &workspace.path().join(".rhema").join("skills"),
            "shared",
            "project trigger",
        );

        let skills = discover(None, Some(global.path()), workspace.path());
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].description, "project trigger");
        assert!(skills[0].path.starts_with(workspace.path()));
    }

    #[test]
    fn folders_without_a_described_skill_md_are_not_skills() {
        let global = tempfile::tempdir().unwrap();
        // No frontmatter block.
        let empty = global.path().join("no-block");
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::write(empty.join("SKILL.md"), "just text").unwrap();
        // Frontmatter without the field.
        let undescribed = global.path().join("no-description");
        std::fs::create_dir_all(&undescribed).unwrap();
        std::fs::write(undescribed.join("SKILL.md"), "---\nname: x\n---\nbody").unwrap();
        // A bare file, not a folder.
        std::fs::write(global.path().join("stray.md"), "x").unwrap();

        assert!(discover(None, Some(global.path()), Path::new("/nowhere")).is_empty());
    }

    #[test]
    fn the_cross_agent_agents_directory_is_discovered() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        write_skill(
            &home.path().join(".agents").join("skills"),
            "shared",
            "agents trigger",
        );

        let skills = discover(
            Some(&home.path().join(".agents").join("skills")),
            None,
            workspace.path(),
        );
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].description, "agents trigger");
        assert!(
            skills[0]
                .path
                .starts_with(home.path().join(".agents").join("skills")),
            "the body reads from the .agents tree"
        );
    }

    #[test]
    fn a_rhema_skill_hides_the_agents_copy_of_the_same_name() {
        let home = tempfile::tempdir().unwrap();
        let global = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        write_skill(
            &home.path().join(".agents").join("skills"),
            "shared",
            "agents trigger",
        );
        write_skill(global.path(), "shared", "global trigger");
        write_skill(
            &workspace.path().join(".rhema").join("skills"),
            "shared",
            "workspace trigger",
        );

        let skills = discover(
            Some(&home.path().join(".agents").join("skills")),
            Some(global.path()),
            workspace.path(),
        );
        assert_eq!(skills.len(), 1, "one name, one skill");
        assert_eq!(skills[0].description, "workspace trigger");

        // Without the workspace copy, rhema's global still wins, the
        // .agents folder only serves names nothing above it claims.
        let skills = discover(
            Some(&home.path().join(".agents").join("skills")),
            Some(global.path()),
            Path::new("/nowhere"),
        );
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].description, "global trigger");
    }

    #[test]
    fn agents_skills_sit_alongside_rhema_ones_when_the_names_differ() {
        let home = tempfile::tempdir().unwrap();
        let global = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        write_skill(
            &home.path().join(".agents").join("skills"),
            "askill",
            "agents trigger",
        );
        write_skill(global.path(), "zskill", "global trigger");

        let skills = discover(
            Some(&home.path().join(".agents").join("skills")),
            Some(global.path()),
            workspace.path(),
        );
        assert_eq!(
            skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["askill", "zskill"],
            "sorted by name, both present"
        );
    }

    #[test]
    fn the_workspace_agents_directory_is_discovered() {
        let workspace = tempfile::tempdir().unwrap();
        write_skill(
            &workspace.path().join(".agents").join("skills"),
            "installed",
            "installed trigger",
        );

        let skills = discover(None, None, workspace.path());
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].description, "installed trigger");
        assert!(
            skills[0]
                .path
                .starts_with(workspace.path().join(".agents").join("skills"))
        );
    }

    #[test]
    fn the_workspace_agents_tier_sits_between_home_agents_and_rhema_global() {
        let home = tempfile::tempdir().unwrap();
        let global = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let home_agents = home.path().join(".agents").join("skills");
        write_skill(&home_agents, "shared", "home agents trigger");
        write_skill(
            &workspace.path().join(".agents").join("skills"),
            "shared",
            "workspace agents trigger",
        );

        // The workspace .agents copy hides the home .agents copy.
        let skills = discover(Some(&home_agents), Some(global.path()), workspace.path());
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].description, "workspace agents trigger");

        // Rhema's global copy hides the workspace .agents copy.
        write_skill(global.path(), "shared", "global trigger");
        let skills = discover(Some(&home_agents), Some(global.path()), workspace.path());
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].description, "global trigger");
    }

    #[test]
    fn every_discovered_skill_names_its_tier() {
        let home = tempfile::tempdir().unwrap();
        let global = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        write_skill(
            &home.path().join(".agents").join("skills"),
            "home",
            "the home trigger",
        );
        write_skill(
            &workspace.path().join(".agents").join("skills"),
            "project",
            "the project trigger",
        );
        write_skill(global.path(), "global", "the global trigger");
        write_skill(
            &workspace.path().join(".rhema").join("skills"),
            "workspace",
            "the workspace trigger",
        );

        let skills = discover(
            Some(&home.path().join(".agents").join("skills")),
            Some(global.path()),
            workspace.path(),
        );
        let tier_of = |name: &str| {
            skills
                .iter()
                .find(|skill| skill.name == name)
                .map(|skill| skill.tier)
        };
        assert_eq!(tier_of("workspace"), Some(SkillTier::Workspace));
        assert_eq!(tier_of("global"), Some(SkillTier::Global));
        assert_eq!(tier_of("project"), Some(SkillTier::WorkspaceAgents));
        assert_eq!(tier_of("home"), Some(SkillTier::HomeAgents));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_skill_folder_in_the_workspace_agents_tier_is_not_followed() {
        let workspace = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        write_skill(elsewhere.path(), "linked", "linked trigger");
        let tier = workspace.path().join(".agents").join("skills");
        std::fs::create_dir_all(&tier).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("linked"), tier.join("linked")).unwrap();

        assert!(discover(None, None, workspace.path()).is_empty());
    }

    #[test]
    fn missing_directories_discover_to_nothing() {
        let workspace = tempfile::tempdir().unwrap();
        assert!(
            discover(None, Some(Path::new("/nowhere")), workspace.path()).is_empty(),
            "no global dir is normal, not an error"
        );
    }
}
