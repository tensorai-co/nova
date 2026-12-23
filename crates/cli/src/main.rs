//! The `nova` command.
mod app;
mod composer;
mod exec;
mod render;
mod screen;

use std::{env, io::{IsTerminal, Read}, path::PathBuf, process::ExitCode};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use nova_core::{Client, Config, SandboxMode, Session, home, patch};

/// Nova, a coding agent for your terminal
#[derive(Parser)]
#[command(name = "nova", version, args_conflicts_with_subcommands = false, subcommand_negates_reqs = true)]
struct Cli {
    /// What to do first. Leave it out to start with an empty screen
    task: Option<String>,
    #[command(flatten)]
    options: Options,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Args, Clone, Default)]
struct Options {
    /// The model to use
    #[arg(short, long, global = true)]
    model: Option<String>,
    /// Work in this folder
    #[arg(short = 'C', long = "cd", global = true, value_name = "FOLDER")]
    cd: Option<PathBuf>,
    /// What commands may do: read-only, workspace-write or danger-full-access
    #[arg(short, long, global = true, value_name = "MODE")]
    sandbox: Option<String>,
    /// Let the model search the web
    #[arg(long, global = true)]
    search: bool,
    /// Change one setting for this run, such as model_reasoning_effort=high
    #[arg(short, long = "config", global = true, value_name = "KEY=VALUE")]
    config: Vec<String>,
    /// When to ask for more than the sandbox allows: on-request or never
    #[arg(short, long, value_name = "WHEN")]
    ask_for_approval: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Do one task without the screen, and print the answer
    #[command(visible_alias = "e")]
    Exec(exec::Options),
    /// Carry on with an earlier session
    Resume {
        /// The session's ID. Leave it out to choose from a list
        id: Option<String>,
        /// Take the newest one from this folder
        #[arg(long, conflicts_with = "id")]
        last: bool,
        /// List sessions from every folder
        #[arg(long)]
        all: bool,
    },
    #[command(name = nova_core::APPLY, hide = true)]
    ApplyPatch,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse()).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("nova: {}", render::clean(&format!("{e:#}")));
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<ExitCode> {
    let (options, home) = (cli.options, home()?);
    match cli.command {
        Some(Command::ApplyPatch) => {
            let mut text = String::new();
            std::io::stdin().read_to_string(&mut text)?;
            for change in patch::apply(&text, &env::current_dir()?)? {
                println!("{} {}", render::letter(change.kind), change.path);
            }
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Exec(exec)) => {
            if options.ask_for_approval.is_some() {
                bail!("`nova exec` can't ask anyone, so --ask-for-approval doesn't work with it");
            }
            let mut config = options.load(&home, SandboxMode::ReadOnly, None)?;
            config.approval = nova_core::Approval::Never;
            exec::run(exec, config, home).await
        }
        Some(Command::Resume { id, last, all }) => {
            terminal()?;
            let here = options.folder()?.canonicalize()?;
            let mut sessions = Session::list(&home, (!all).then_some(&here));
            let id = match id {
                Some(id) => id,
                None if last => sessions.first().context("there's no earlier session in this folder")?.id.clone(),
                None if sessions.is_empty() => bail!("there's no earlier session in this folder. `nova resume --all` lists the ones from every folder"),
                None => {
                    sessions.truncate(200);
                    match app::choose_session(&sessions).await? {
                        Some(id) => id,
                        None => return Ok(ExitCode::SUCCESS),
                    }
                }
            };
            let folder = if options.cd.is_none() { Some(Session::open(&home, &id)?.0.cwd().to_path_buf()) } else { None };
            let config = options.load(&home, SandboxMode::WorkspaceWrite, folder)?;
            app::run(config, home, Some(id), None).await
        }
        None => {
            terminal()?;
            app::run(options.load(&home, SandboxMode::WorkspaceWrite, None)?, home, None, cli.task).await
        }
    }
}

fn terminal() -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("the screen needs a terminal. For scripts, use `nova exec`");
    }
    Ok(())
}

impl Options {
    fn folder(&self) -> Result<PathBuf> {
        self.cd.clone().map_or_else(|| env::current_dir().context("can't find this folder"), Ok)
    }

    fn load(&self, home: &std::path::Path, sandbox: SandboxMode, folder: Option<PathBuf>) -> Result<Config> {
        let folder = folder.map_or_else(|| self.folder(), Ok)?;
        let mut config = Config::load(home, &folder, &self.config, sandbox)?;
        if let Some(model) = &self.model {
            config.model = Some(model.clone());
        }
        if let Some(sandbox) = &self.sandbox {
            config.sandbox = sandbox.parse()?;
        }
        if let Some(approval) = &self.ask_for_approval {
            config.approval = approval.parse()?;
        }
        config.web_search |= self.search;
        Ok(config)
    }
}

/// Connects to TensorAI, or to the address in `base_url` or `TENSORAI_BASE_URL`.
fn client(config: &Config) -> Result<Client> {
    let mut builder = Client::builder().header("User-Agent", concat!("nova/", env!("CARGO_PKG_VERSION")));
    if let Some(address) = &config.base_url {
        builder = builder.base_url(address);
    }
    Ok(builder.build()?)
}

/// This program, which the agent also runs to change files.
fn program() -> Result<PathBuf> {
    env::current_exe().context("can't find Nova's own program")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_command_line() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
        let cli = Cli::parse_from(["nova", "fix the tests", "-m", "a", "-s", "read-only", "-a", "never"]);
        assert_eq!((cli.task.as_deref(), cli.options.model.as_deref()), (Some("fix the tests"), Some("a")));
        let cli = Cli::parse_from(["nova", "-m", "a", "exec", "--json", "-C", "/", "-c", "x=1", "-c", "y=2", "go"]);
        assert_eq!((cli.options.config.len(), cli.options.model.as_deref()), (2, Some("a")));
        assert!(matches!(cli.command, Some(Command::Exec(_))));
        assert!(matches!(Cli::parse_from(["nova", "resume", "--last"]).command, Some(Command::Resume { last: true, .. })));
    }
}
