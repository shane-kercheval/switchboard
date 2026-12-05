//! Antigravity skills registry loader.
//!
//! This inventory reads folder names, not Antigravity's discovery manifests or
//! skill frontmatter. Standalone skills from standard user and project folders
//! appear once per name. User plugin skills keep the `<plugin>/<skill>` prefix
//! so they stay distinct even when their bare names match.

use std::path::Path;

use super::paths;

/// Return the sorted standalone and qualified plugin skill names for an agent.
#[must_use]
pub fn load_skills(home_dir: &Path, cwd: &Path) -> Vec<String> {
    let mut names = load_plugin_skills(home_dir);
    for root in [
        home_dir.join(".agents/skills"),
        paths::config_root(home_dir).join("skills"),
        home_dir.join(".gemini/skills"),
        paths::antigravity_root(home_dir).join("skills"),
        cwd.join(".agents/skills"),
    ] {
        names.extend(scan_skills_directory(&root));
    }
    names.sort_unstable();
    names.dedup();
    names
}

fn load_plugin_skills(home_dir: &Path) -> Vec<String> {
    let plugins_root = paths::plugins_root(home_dir);
    let plugin_entries = match std::fs::read_dir(&plugins_root) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            tracing::warn!(
                path = %plugins_root.display(),
                error = %e,
                "Antigravity skills: failed to read plugins root; treating as empty"
            );
            return Vec::new();
        }
    };

    let mut qualified = Vec::new();
    for plugin in plugin_entries.flatten() {
        let plugin_path = plugin.path();
        if !plugin_path.is_dir() {
            continue;
        }
        let Some(plugin_name) = plugin_path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        for skill in scan_skills_directory(&plugin_path.join("skills")) {
            qualified.push(format!("{plugin_name}/{skill}"));
        }
    }
    qualified
}

/// Missing directories are normal, but an unreadable source should be reported
/// without losing skills from the other sources.
fn scan_skills_directory(skills_dir: &Path) -> Vec<String> {
    let entries = match std::fs::read_dir(skills_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            tracing::warn!(
                path = %skills_dir.display(),
                error = %e,
                "Antigravity skills: failed to read a skills directory; skipping it"
            );
            return Vec::new();
        }
    };

    let mut names = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() || !path.join("SKILL.md").is_file() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            names.push(name.to_owned());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_skill(plugins_root: &Path, plugin: &str, skill: &str) {
        write_skill(&plugins_root.join(plugin).join("skills").join(skill));
    }

    fn write_skill(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), "# skill content").unwrap();
    }

    #[test]
    fn combines_all_standalone_sources_with_qualified_plugin_skills() {
        let home = TempDir::new().unwrap();
        let cwd = TempDir::new().unwrap();
        for (root, name) in [
            (home.path().join(".agents/skills"), "agents-home"),
            (home.path().join(".gemini/config/skills"), "gemini-config"),
            (home.path().join(".gemini/skills"), "gemini-home"),
            (
                home.path().join(".gemini/antigravity-cli/skills"),
                "agy-home",
            ),
            (cwd.path().join(".agents/skills"), "workspace-only"),
        ] {
            write_skill(&root.join(name));
            write_skill(&root.join("shared-skill"));
        }
        let plugins = paths::plugins_root(home.path());
        make_skill(&plugins, "fixture-plugin", "shared-skill");
        make_skill(&plugins, "second-plugin", "shared-skill");

        assert_eq!(
            load_skills(home.path(), cwd.path()),
            [
                "agents-home",
                "agy-home",
                "fixture-plugin/shared-skill",
                "gemini-config",
                "gemini-home",
                "second-plugin/shared-skill",
                "shared-skill",
                "workspace-only",
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn follows_skill_directory_symlinks_and_skips_unusable_entries() {
        let home = TempDir::new().unwrap();
        let cwd = TempDir::new().unwrap();
        let root = cwd.path().join(".agents/skills");
        let target = home.path().join("external-skill");
        write_skill(&target);
        write_skill(&root.join("not-a-skill/nested-skill"));
        std::fs::create_dir_all(root.join("not-a-file/SKILL.md")).unwrap();
        std::os::unix::fs::symlink(target, root.join("linked-skill")).unwrap();
        std::os::unix::fs::symlink(home.path().join("absent"), root.join("broken-link")).unwrap();

        assert_eq!(load_skills(home.path(), cwd.path()), ["linked-skill"]);
    }

    #[test]
    fn missing_plugins_root_does_not_hide_standalone_skills() {
        let home = TempDir::new().unwrap();
        let cwd = TempDir::new().unwrap();
        write_skill(&home.path().join(".gemini/config/skills/global-skill"));

        assert_eq!(load_skills(home.path(), cwd.path()), ["global-skill"]);
    }

    #[test]
    fn unreadable_roots_do_not_hide_other_sources() {
        let home = TempDir::new().unwrap();
        let cwd = TempDir::new().unwrap();
        let plugins = paths::plugins_root(home.path());
        std::fs::create_dir_all(plugins.parent().unwrap()).unwrap();
        std::fs::write(plugins, "not a directory").unwrap();
        std::fs::create_dir_all(home.path().join(".agents")).unwrap();
        std::fs::write(home.path().join(".agents/skills"), "not a directory").unwrap();
        write_skill(&home.path().join(".gemini/skills/global-skill"));
        write_skill(&cwd.path().join(".agents/skills/workspace-skill"));

        assert_eq!(
            load_skills(home.path(), cwd.path()),
            ["global-skill", "workspace-skill"]
        );
    }

    #[test]
    fn missing_plugins_root_yields_empty() {
        let home = TempDir::new().unwrap();
        let cwd = TempDir::new().unwrap();
        assert!(load_skills(home.path(), cwd.path()).is_empty());
    }

    #[test]
    fn single_plugin_multiple_skills_qualified_and_sorted() {
        let home = TempDir::new().unwrap();
        let cwd = TempDir::new().unwrap();
        let root = paths::plugins_root(home.path());
        make_skill(&root, "chrome-devtools-plugin", "troubleshooting");
        make_skill(&root, "chrome-devtools-plugin", "a11y-debugging");

        let result = load_skills(home.path(), cwd.path());
        assert_eq!(
            result,
            vec![
                "chrome-devtools-plugin/a11y-debugging",
                "chrome-devtools-plugin/troubleshooting",
            ]
        );
    }

    #[test]
    fn multiple_plugins_each_contribute_qualified_names() {
        let home = TempDir::new().unwrap();
        let cwd = TempDir::new().unwrap();
        let root = paths::plugins_root(home.path());
        make_skill(&root, "plugin-b", "skill-x");
        make_skill(&root, "plugin-a", "skill-x");

        // Same skill name across plugins stays distinct via qualification.
        let result = load_skills(home.path(), cwd.path());
        assert_eq!(result, vec!["plugin-a/skill-x", "plugin-b/skill-x"]);
    }

    #[test]
    fn skill_dir_without_skill_md_is_skipped() {
        let home = TempDir::new().unwrap();
        let cwd = TempDir::new().unwrap();
        let root = paths::plugins_root(home.path());
        make_skill(&root, "p", "real");
        std::fs::create_dir_all(root.join("p").join("skills").join("empty")).unwrap();

        let result = load_skills(home.path(), cwd.path());
        assert_eq!(result, vec!["p/real"]);
    }

    #[test]
    fn plugin_without_skills_dir_is_skipped() {
        let home = TempDir::new().unwrap();
        let cwd = TempDir::new().unwrap();
        let root = paths::plugins_root(home.path());
        // A plugin directory that ships no skills/ subdir at all.
        std::fs::create_dir_all(root.join("bare-plugin")).unwrap();
        make_skill(&root, "real-plugin", "s");

        let result = load_skills(home.path(), cwd.path());
        assert_eq!(result, vec!["real-plugin/s"]);
    }

    #[test]
    fn one_unreadable_plugin_does_not_abort_scanning_others() {
        // Best-effort: a plugin whose skills/ path is a file (not a dir) must
        // not erase the other plugins' skills.
        let home = TempDir::new().unwrap();
        let cwd = TempDir::new().unwrap();
        let root = paths::plugins_root(home.path());
        make_skill(&root, "good-plugin", "good-skill");
        // "broken-plugin/skills" is a regular file, so read_dir on it errors.
        let broken = root.join("broken-plugin");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join("skills"), "not a directory").unwrap();

        let result = load_skills(home.path(), cwd.path());
        assert_eq!(
            result,
            vec!["good-plugin/good-skill"],
            "the readable plugin's skill survives the broken one"
        );
    }

    #[test]
    fn non_directory_entry_in_plugins_root_is_skipped() {
        let home = TempDir::new().unwrap();
        let cwd = TempDir::new().unwrap();
        let root = paths::plugins_root(home.path());
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("README.md"), "not a plugin").unwrap();
        make_skill(&root, "p", "s");

        let result = load_skills(home.path(), cwd.path());
        assert_eq!(result, vec!["p/s"]);
    }
}
