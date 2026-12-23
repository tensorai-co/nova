//! Limits what commands can do, with the operating system's own tools: Seatbelt on macOS and Bubblewrap on Linux.
use std::{ffi::OsStr, fmt, path::{Path, PathBuf}, str::FromStr, time::Duration};

#[cfg(target_os = "linux")]
use anyhow::Context;
use anyhow::{Result, bail};
use tokio::process::Command;

use crate::{Config, process};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxMode {
    /// Read anything, change nothing.
    ReadOnly,
    /// Also change files in the current folder and the temporary ones.
    WorkspaceWrite,
    /// No sandbox.
    DangerFullAccess,
}

impl FromStr for SandboxMode {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        match text {
            "read-only" => Ok(Self::ReadOnly),
            "workspace-write" => Ok(Self::WorkspaceWrite),
            "danger-full-access" => Ok(Self::DangerFullAccess),
            _ => bail!("the sandbox must be read-only, workspace-write or danger-full-access, not \"{text}\""),
        }
    }
}

impl fmt::Display for SandboxMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::DangerFullAccess => "danger-full-access",
        })
    }
}

#[derive(Clone, Debug)]
pub struct Sandbox {
    mode: SandboxMode,
    network: bool,
    /// The folder commands run in, without symlinks.
    root: PathBuf,
    /// Other folders that the settings allow.
    more: Vec<PathBuf>,
    /// Never writable: the repo's `.git`, whose hooks would run outside the sandbox, and Nova's own folder.
    protected: Vec<PathBuf>,
}

impl Sandbox {
    pub fn new(config: &Config, home: &Path) -> Self {
        let home = home.canonicalize().unwrap_or(home.into());
        Self { mode: config.sandbox, network: config.network, root: config.cwd.clone(), more: config.writable.clone(), protected: vec![config.cwd.join(".git"), home] }
    }

    /// Makes sure the sandbox can start. Nova must never carry on without the one that was asked for.
    pub async fn check(&self) -> Result<()> {
        if self.mode == SandboxMode::DangerFullAccess {
            return Ok(());
        }
        let output = process::run(self.command("/usr/bin/true", [""; 0])?, None, Duration::from_secs(20)).await?;
        if output.code != Some(0) {
            let hint = if cfg!(target_os = "linux") { "\nIf this is a container, it may not allow sandboxes. When the container itself is enough protection, use --sandbox danger-full-access" } else { "" };
            bail!("the sandbox can't start, so Nova stopped: {}{hint}", output.text.trim());
        }
        Ok(())
    }

    /// A command that runs inside the sandbox.
    pub fn command(&self, program: impl AsRef<OsStr>, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Result<Command> {
        let mut command = match self.mode {
            SandboxMode::DangerFullAccess => Command::new(program),
            _ => {
                let mut command = self.wrapper()?;
                command.arg("--").arg(program);
                command
            }
        };
        command.args(args).current_dir(&self.root);
        Ok(command)
    }

    /// A command that runs outside it, once someone has said yes.
    pub fn outside(&self, program: impl AsRef<OsStr>, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Command {
        let mut command = Command::new(program);
        command.args(args).current_dir(&self.root);
        command
    }

    /// The folders commands may change.
    fn writable(&self) -> Vec<PathBuf> {
        if self.mode != SandboxMode::WorkspaceWrite {
            return vec![];
        }
        let mut folders = vec![self.root.clone()];
        folders.extend(self.more.iter().cloned());
        for folder in [Some("/tmp".into()), std::env::var_os("TMPDIR")].into_iter().flatten() {
            if let Ok(folder) = Path::new(&folder).canonicalize()
                && folder != Path::new("/")
                && !folders.contains(&folder)
            {
                folders.push(folder);
            }
        }
        folders
    }

    #[cfg(target_os = "macos")]
    fn wrapper(&self) -> Result<Command> {
        let mut policy = include_str!("seatbelt.sbpl").to_string();
        let mut command = Command::new("/usr/bin/sandbox-exec");
        // Paths go in as parameters, so a strange folder name can't change the rules. The last rule that fits wins.
        for (i, folder) in self.writable().iter().enumerate() {
            policy += &format!("(allow file-write* (subpath (param \"WRITE_{i}\")))\n");
            command.arg("-D").arg(define(&format!("WRITE_{i}"), folder));
        }
        for (i, folder) in self.protected.iter().enumerate() {
            policy += &format!("(deny file-write* (subpath (param \"KEEP_{i}\")))\n");
            command.arg("-D").arg(define(&format!("KEEP_{i}"), folder));
        }
        if self.network && self.mode == SandboxMode::WorkspaceWrite {
            policy += include_str!("seatbelt_network.sbpl");
        }
        command.arg("-p").arg(policy);
        Ok(command)
    }

    #[cfg(target_os = "linux")]
    fn wrapper(&self) -> Result<Command> {
        // Fixed places only: a project could bring its own "bwrap".
        let program = ["/usr/bin/bwrap", "/bin/bwrap", "/usr/local/bin/bwrap"].into_iter().find(|p| Path::new(p).exists());
        let mut command = Command::new(program.context("the sandbox needs Bubblewrap. Install it with your package manager: the package is called bubblewrap")?);
        command.args(["--new-session", "--die-with-parent", "--unshare-user", "--unshare-pid", "--unshare-ipc", "--unshare-uts"]);
        command.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
        // Sockets in here, such as Docker's, are ways out of the sandbox.
        command.args(["--tmpfs", "/run"]);
        if self.network && self.mode == SandboxMode::WorkspaceWrite {
            command.args(["--ro-bind-try", "/run/systemd/resolve", "/run/systemd/resolve"]);
        } else {
            command.arg("--unshare-net");
        }
        let writable = self.writable();
        for folder in &writable {
            command.arg("--bind").arg(folder).arg(folder);
        }
        for folder in self.protected.iter().filter(|p| writable.iter().any(|w| p.starts_with(w)) && p.exists()) {
            command.arg("--ro-bind").arg(folder).arg(folder);
        }
        command.arg("--chdir").arg(&self.root);
        Ok(command)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn wrapper(&self) -> Result<Command> {
        bail!("Nova has no sandbox for this system yet. On Windows, use WSL")
    }
}

#[cfg(target_os = "macos")]
fn define(name: &str, path: &Path) -> std::ffi::OsString {
    let mut text = std::ffi::OsString::from(format!("{name}="));
    text.push(path);
    text
}

/// Whether a failed command looks like the sandbox stopped it.
pub fn looks_blocked(text: &str) -> bool {
    ["Operation not permitted", "Read-only file system", "Permission denied", "Could not resolve host", "Network is unreachable", "nodename nor servname", "Temporary failure in name resolution"]
        .iter()
        .any(|sign| text.contains(sign))
}
