//! Settings, from `~/.nova/config.toml` and then the command line. The names are the same as Codex's.
use std::{env, fmt, fs, path::{Path, PathBuf}, str::FromStr};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use tensorai::Effort;
use toml_edit::{DocumentMut, Item, Table, Value};

use crate::SandboxMode;

/// When Nova may ask to do something the sandbox doesn't allow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approval {
    OnRequest,
    Never,
}

impl FromStr for Approval {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        match text {
            "on-request" => Ok(Self::OnRequest),
            "never" => Ok(Self::Never),
            _ => bail!("approval must be on-request or never, not \"{text}\""),
        }
    }
}

impl fmt::Display for Approval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if *self == Self::OnRequest { "on-request" } else { "never" })
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    /// The folder Nova works in.
    pub cwd: PathBuf,
    /// The server's address, if it isn't TensorAI's own.
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub sandbox: SandboxMode,
    pub approval: Approval,
    /// Lets commands use the network.
    pub network: bool,
    /// More folders that commands may change, such as a tool's cache.
    pub writable: Vec<PathBuf>,
    pub web_search: bool,
    /// How many tokens the model can hold. Without it, Nova finds out when the server says it's full.
    pub context_window: Option<u64>,
}

/// The file as it's written. A name it doesn't know is an error, so a typo can't quietly weaken a setting.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct File {
    base_url: Option<String>,
    model: Option<String>,
    model_reasoning_effort: Option<String>,
    model_context_window: Option<u64>,
    sandbox_mode: Option<String>,
    approval_policy: Option<String>,
    web_search: Option<String>,
    sandbox_workspace_write: WorkspaceWrite,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct WorkspaceWrite {
    network_access: bool,
    writable_roots: Vec<PathBuf>,
}

/// Where Nova keeps its settings and sessions: `NOVA_HOME`, or `~/.nova`.
pub fn home() -> Result<PathBuf> {
    match env::var_os("NOVA_HOME").filter(|v| !v.is_empty()) {
        Some(path) => Ok(std::path::absolute(path)?),
        None => Ok(PathBuf::from(env::var_os("HOME").context("HOME isn't set")?).join(".nova")),
    }
}

impl Config {
    /// Reads the settings. `overrides` are `key=value` pairs, as in `-c model_reasoning_effort=high`.
    /// `sandbox` is the one to use if nobody chose.
    pub fn load(home: &Path, cwd: &Path, overrides: &[String], sandbox: SandboxMode) -> Result<Self> {
        let path = home.join("config.toml");
        let mut document: DocumentMut = match fs::read_to_string(&path) {
            Ok(text) => text.parse().with_context(|| format!("{} isn't valid TOML", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => DocumentMut::new(),
            Err(e) => return Err(e).with_context(|| format!("can't read {}", path.display())),
        };
        for pair in overrides {
            set(document.as_table_mut(), pair)?;
        }
        let file: File = toml_edit::de::from_document(document).map_err(|e| anyhow!("in {}: {}", path.display(), e.message()))?;
        Ok(Self {
            cwd: cwd.canonicalize().with_context(|| format!("can't open {}", cwd.display()))?,
            base_url: file.base_url,
            model: file.model.filter(|m| !m.is_empty()),
            effort: file.model_reasoning_effort.as_deref().map(parse_effort).transpose()?,
            sandbox: file.sandbox_mode.as_deref().map_or(Ok(sandbox), str::parse)?,
            approval: file.approval_policy.as_deref().unwrap_or("on-request").parse()?,
            network: file.sandbox_workspace_write.network_access,
            writable: file
                .sandbox_workspace_write
                .writable_roots
                .iter()
                .map(|folder| folder.canonicalize().with_context(|| format!("can't open {}, from writable_roots", folder.display())))
                .collect::<Result<_>>()?,
            web_search: match file.web_search.as_deref() {
                None | Some("disabled") => false,
                Some("live") => true,
                Some(other) => bail!("web_search must be live or disabled, not \"{other}\""),
            },
            context_window: file.model_context_window,
        })
    }
}

/// Puts one `a.b=value` in the settings. A value that isn't TOML is taken as text.
fn set(mut table: &mut Table, pair: &str) -> Result<()> {
    let (key, value) = pair.split_once('=').with_context(|| format!("-c needs key=value, not \"{pair}\""))?;
    let value: Value = value.trim().parse().unwrap_or_else(|_| value.trim().into());
    let mut names: Vec<&str> = key.trim().split('.').collect();
    let last = names.pop().filter(|n| !n.is_empty()).with_context(|| format!("-c needs key=value, not \"{pair}\""))?;
    for name in names {
        table = table.entry(name).or_insert_with(|| Item::Table(Table::new())).as_table_mut().with_context(|| format!("\"{name}\" isn't a group of settings"))?;
    }
    table.insert(last, Item::Value(value));
    Ok(())
}

pub fn parse_effort(text: &str) -> Result<Effort> {
    Ok(match text {
        "none" => Effort::None,
        "minimal" => Effort::Minimal,
        "low" => Effort::Low,
        "medium" => Effort::Medium,
        "high" => Effort::High,
        "xhigh" => Effort::XHigh,
        "max" => Effort::Max,
        _ => bail!("the thinking level must be none, minimal, low, medium, high, xhigh or max, not \"{text}\""),
    })
}

pub fn effort_name(effort: Effort) -> &'static str {
    match effort {
        Effort::None => "none",
        Effort::Minimal => "minimal",
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High => "high",
        Effort::XHigh => "xhigh",
        Effort::Max => "max",
    }
}

/// Remembers the model for next time, and leaves the rest of the file as it was.
pub fn save_model(home: &Path, model: &str, effort: Option<Effort>) -> Result<()> {
    let path = home.join("config.toml");
    let mut document: DocumentMut = fs::read_to_string(&path).unwrap_or_default().parse().with_context(|| format!("{} isn't valid TOML", path.display()))?;
    document["model"] = toml_edit::value(model);
    match effort {
        Some(effort) => document["model_reasoning_effort"] = toml_edit::value(effort_name(effort)),
        None => _ = document.remove("model_reasoning_effort"),
    }
    fs::create_dir_all(home)?;
    fs::write(&path, document.to_string()).with_context(|| format!("can't save {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(text: &str, overrides: &[&str]) -> Result<Config> {
        let home = tempfile::tempdir()?;
        fs::write(home.path().join("config.toml"), text)?;
        Config::load(home.path(), home.path(), &overrides.iter().map(|s| s.to_string()).collect::<Vec<_>>(), SandboxMode::WorkspaceWrite)
    }

    #[test]
    fn starts_safe_without_a_file() {
        let home = tempfile::tempdir().unwrap();
        let config = Config::load(home.path(), home.path(), &[], SandboxMode::WorkspaceWrite).unwrap();
        assert_eq!((config.sandbox, config.approval, config.network, config.model), (SandboxMode::WorkspaceWrite, Approval::OnRequest, false, None));
    }

    #[test]
    fn the_command_line_wins() {
        let config = load("model = 'a'\nsandbox_mode = 'read-only'", &["model=b", "sandbox_workspace_write.network_access=true", "model_context_window=1000"]).unwrap();
        assert_eq!((config.model.as_deref(), config.sandbox, config.network, config.context_window), (Some("b"), SandboxMode::ReadOnly, true, Some(1000)));
    }

    #[test]
    fn a_typo_is_an_error() {
        assert!(load("sandbox_mod = 'read-only'", &[]).unwrap_err().to_string().contains("sandbox_mod"));
        assert!(load("sandbox_mode = 'readonly'", &[]).is_err());
        assert!(load("", &["model"]).is_err());
    }

    #[test]
    fn saving_the_model_keeps_the_rest() {
        let home = tempfile::tempdir().unwrap();
        fs::write(home.path().join("config.toml"), "# mine\nmodel = 'a'\nsandbox_mode = 'read-only'\n").unwrap();
        save_model(home.path(), "b", Some(Effort::High)).unwrap();
        let text = fs::read_to_string(home.path().join("config.toml")).unwrap();
        assert!(text.starts_with("# mine\nmodel = \"b\"") && text.contains("read-only") && text.contains("high"), "{text}");
    }
}
