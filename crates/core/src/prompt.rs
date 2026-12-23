//! What the model is told before a task.
use std::{fs, path::{Path, PathBuf}};

use crate::{Approval, Config, SandboxMode};

/// The most text to take from AGENTS.md files, as in Codex.
const MOST: usize = 32 * 1024;

const INSTRUCTIONS: &str = include_str!("prompt.md");

pub const SUMMARIZE: &str = "The conversation is getting too long, so another model will carry on from your summary and won't see the rest. \
Write that summary now. Include the task and exactly what was asked for, what has been done and which files changed, what was learned, \
decisions and why, and what's left to do. Keep file names, commands and error messages exact. Write only the summary.";

pub const SUMMARY: &str = "The conversation so far was summarized to make room. Carry on from here without repeating finished work.\n\n";

pub fn instructions(config: &Config) -> String {
    let sandbox = match config.sandbox {
        SandboxMode::ReadOnly => "Commands can read files, but can't change any. They can't use the network.",
        SandboxMode::WorkspaceWrite if config.network => "Commands can read files, and change the ones in the working folder and the temporary folders, except in .git. They can use the network.",
        SandboxMode::WorkspaceWrite => "Commands can read files, and change the ones in the working folder and the temporary folders, except in .git. They can't use the network.",
        SandboxMode::DangerFullAccess => "There's no sandbox. Commands can change anything, so be careful.",
    };
    let asking = match (config.sandbox, config.approval) {
        (SandboxMode::DangerFullAccess, _) => "",
        (_, Approval::OnRequest) => " If a command that matters needs more, such as installing a package or making a commit, call `shell` again with `sandbox_permissions` set to `require_escalated` and a short `justification`. The person is then asked.",
        (_, Approval::Never) => " Nobody can be asked for more. These limits are on purpose, so don't look for a way around them: finish what you can, and say what you couldn't do.",
    };
    format!(
        "{}\n\n# This session\n\n- Working folder: {}\n- System: {}\n- Shell: bash\n- Sandbox: {sandbox}{asking}\n",
        INSTRUCTIONS.trim(),
        config.cwd.display(),
        std::env::consts::OS
    )
}

/// What the AGENTS.md files say. It's a message of its own before the task, because models overlook it in long instructions.
pub fn guide(config: &Config, home: &Path) -> Option<String> {
    let (mut text, mut left) = (String::new(), MOST);
    for path in guides(config, home) {
        let Ok(guide) = fs::read_to_string(&path) else { continue };
        let guide: String = guide.trim().chars().take(left).collect();
        if !guide.is_empty() {
            left -= guide.chars().count();
            text += &format!("# Instructions from {}\n\n{guide}\n\n", path.display());
        }
    }
    (!text.is_empty()).then(|| format!("Follow these instructions for everything you do here.\n\n{}", text.trim_end()))
}

/// The AGENTS.md files that count: the person's own, then from the project's top folder down to this one.
fn guides(config: &Config, home: &Path) -> Vec<PathBuf> {
    let top = config.cwd.ancestors().find(|folder| folder.join(".git").exists()).unwrap_or(&config.cwd);
    let mut folders: Vec<&Path> = config.cwd.ancestors().take_while(|folder| folder.starts_with(top)).collect();
    folders.reverse();
    std::iter::once(home).chain(folders).map(|folder| folder.join("AGENTS.md")).filter(|path| path.is_file()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_guides_from_the_top_down() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let inner = repo.path().join("a/b");
        fs::create_dir_all(&inner).unwrap();
        fs::create_dir(repo.path().join(".git")).unwrap();
        fs::write(home.path().join("AGENTS.md"), "rule zero").unwrap();
        fs::write(repo.path().join("AGENTS.md"), "rule one").unwrap();
        fs::write(inner.join("AGENTS.md"), "rule two").unwrap();
        let text = guide(&Config::load(home.path(), &inner, &[], SandboxMode::ReadOnly).unwrap(), home.path()).unwrap();
        let at = |rule| text.find(rule).unwrap();
        assert!(at("rule zero") < at("rule one") && at("rule one") < at("rule two"));
    }
}
