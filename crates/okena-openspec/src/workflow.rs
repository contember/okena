//! What a repository brings of its own to the OpenSpec process.
//!
//! A repository may carry the whole flow as agent skills — an `/idea` skill
//! captures, `/build` interviews, writes the change, files the Linear project
//! and dispatches — and pin the CLI behind a script. okena runs those rather
//! than its own version of them; this says which are there.

use std::path::Path;

/// The OpenSpec process a repository has set up.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpecWorkflow {
    /// `openspec/` exists.
    pub openspec: bool,
    /// `.claude/skills/build/SKILL.md`: the repo's own start-to-archive flow.
    pub build_skill: bool,
    /// `.claude/skills/idea/SKILL.md`: the repo's own capture flow.
    pub idea_skill: bool,
    /// How this repository runs the CLI, relative to its root: its pinned
    /// wrapper when it has one (`scripts/openspec.sh`), else `openspec`.
    pub cli: String,
}

/// Wrapper scripts a repository pins the CLI with, in the order looked for.
const CLI_WRAPPERS: &[&str] = &["scripts/openspec.sh", "bin/openspec"];

/// Look at `root`.
pub fn detect(root: &Path) -> SpecWorkflow {
    let skill = |name: &str| {
        root.join(".claude/skills")
            .join(name)
            .join("SKILL.md")
            .is_file()
    };
    SpecWorkflow {
        openspec: root.join("openspec").is_dir(),
        build_skill: skill("build"),
        idea_skill: skill("idea"),
        cli: CLI_WRAPPERS
            .iter()
            .find(|w| root.join(w).is_file())
            .map_or_else(|| "openspec".to_string(), |w| w.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::write;

    #[test]
    fn a_repo_with_the_build_flow_is_recognised() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("openspec/config.yaml"), "schema: spec-driven\n");
        write(&root.join(".claude/skills/build/SKILL.md"), "---\nname: build\n---\n");
        write(&root.join(".claude/skills/idea/SKILL.md"), "---\nname: idea\n---\n");
        write(&root.join("scripts/openspec.sh"), "#!/bin/sh\n");
        assert_eq!(
            detect(root),
            SpecWorkflow {
                openspec: true,
                build_skill: true,
                idea_skill: true,
                cli: "scripts/openspec.sh".into(),
            }
        );
    }

    #[test]
    fn a_bare_root_uses_the_plain_cli() {
        let dir = tempfile::tempdir().unwrap();
        let w = detect(dir.path());
        assert!(!w.openspec && !w.build_skill && !w.idea_skill);
        assert_eq!(w.cli, "openspec");
    }
}
