//! `nova exec`: one task without the screen, for scripts and CI.
use std::{io::{IsTerminal, Read, Write}, os::{fd::AsFd, unix::fs::FileTypeExt}, path::PathBuf, process::ExitCode};

use anyhow::{Context, Result, bail};
use clap::Args;
use nova_core::{Agent, Config, Detail, Event, Status};
use tokio::sync::mpsc;

use crate::render::{clean, letter};

#[derive(Args)]
pub struct Options {
    /// What to do. With - it's read from the input
    task: Option<String>,
    /// Print what happens as JSON, one event per line
    #[arg(long)]
    json: bool,
    /// Also save the final answer to this file
    #[arg(short, long, value_name = "FILE")]
    output_last_message: Option<PathBuf>,
    /// Make the final answer JSON that fits the schema in this file
    #[arg(long, value_name = "FILE")]
    output_schema: Option<PathBuf>,
}

pub async fn run(options: Options, config: Config, home: PathBuf) -> Result<ExitCode> {
    let task = task(options.task)?;
    let schema = match &options.output_schema {
        Some(path) => {
            let text = std::fs::read_to_string(path).with_context(|| format!("can't read {}", path.display()))?;
            Some(serde_json::from_str(&text).with_context(|| format!("{} isn't valid JSON", path.display()))?)
        }
        None => None,
    };
    let client = crate::client(&config)?;
    if config.model.is_none() {
        let names: Vec<String> = client.models().list().await?.into_iter().map(|m| m.id).collect();
        bail!("no model is set. Choose one with -m, or set `model` in {}. The server has: {}", home.join("config.toml").display(), names.join(", "));
    }
    if !options.json {
        eprintln!("nova {} · {} · {} · {}", env!("CARGO_PKG_VERSION"), config.model.as_deref().unwrap_or_default(), config.sandbox, config.cwd.display());
    }
    let mut agent = Agent::new(client, config, home, crate::program()?, None).await?;
    let (events, mut inbox) = mpsc::unbounded_channel();
    let _ = events.send(Event::ThreadStarted { thread_id: agent.session_id().into() });

    let printer = tokio::spawn(async move {
        while let Some(event) = inbox.recv().await {
            if options.json { print_json(&event) } else { print(&event) }
        }
    });
    let work = async {
        let answer = agent.turn(&task, &events).await?;
        match schema {
            Some(schema) => agent.answer_as(schema).await,
            None => Ok(answer),
        }
    };
    // When it's told to stop, dropping the work also ends the command that's running.
    let answer = tokio::select! {
        answer = work => Some(answer),
        () = stopped() => None,
    };
    drop(events);
    let _ = printer.await;
    let Some(answer) = answer else { return Ok(ExitCode::from(130)) };
    let answer = answer?;
    if let Some(path) = options.output_last_message {
        std::fs::write(&path, &answer).with_context(|| format!("can't write {}", path.display()))?;
    }
    if options.json {
        if options.output_schema.is_some() {
            let item = nova_core::Item { id: "item_answer".into(), detail: Detail::AgentMessage { text: answer } };
            print_json(&Event::ItemCompleted { item });
        }
    } else if options.output_schema.is_some() || !std::io::stdout().is_terminal() || !std::io::stderr().is_terminal() {
        // Otherwise it's on the screen already, as the last thing the model said.
        line(&if std::io::stdout().is_terminal() { clean(&answer) } else { answer });
    }
    Ok(ExitCode::SUCCESS)
}

/// The task from the command line, and what was piped in.
fn task(task: Option<String>) -> Result<String> {
    let mut input = String::new();
    let from_input = task.as_deref().is_none_or(|t| t == "-");
    if from_input && std::io::stdin().is_terminal() {
        bail!("what should Nova do? For example: nova exec \"explain this project\"");
    }
    if from_input || piped() {
        std::io::stdin().read_to_string(&mut input).context("can't read the input")?;
    }
    let text = match task.filter(|_| !from_input) {
        Some(task) if input.trim().is_empty() => task,
        Some(task) => format!("{task}\n\n<stdin>\n{input}\n</stdin>"),
        None => input,
    };
    if text.trim().is_empty() {
        bail!("the task is empty");
    }
    Ok(text)
}

/// Whether the input is a pipe or a file. A program that starts Nova may leave something else open that never ends.
fn piped() -> bool {
    let file = std::io::stdin().as_fd().try_clone_to_owned().map(std::fs::File::from);
    file.and_then(|file| file.metadata()).is_ok_and(|about| about.is_file() || about.file_type().is_fifo())
}

async fn stopped() {
    use tokio::signal::unix::{SignalKind, signal};
    let Ok(mut terminate) = signal(SignalKind::terminate()) else { return std::future::pending().await };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
}

/// Unlike `println`, this doesn't crash when the reader went away.
fn line(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
}

fn print_json(event: &Event) {
    if !matches!(event, Event::Text(_) | Event::Thinking(_) | Event::Writing(_) | Event::Notice(_) | Event::Ask { .. }) {
        line(&serde_json::to_string(event).unwrap_or_default());
    }
}

/// Progress goes to stderr, so that stdout has only the answer.
fn print(event: &Event) {
    let text = match event {
        Event::ItemStarted { item } => match &item.detail {
            Detail::CommandExecution { command, .. } => format!("$ {command}"),
            _ => return,
        },
        Event::ItemCompleted { item } => match &item.detail {
            Detail::AgentMessage { text } => text.clone(),
            Detail::CommandExecution { command, status: Status::Declined, .. } => format!("$ {command}\n  refused: it needs more than the sandbox allows"),
            Detail::CommandExecution { aggregated_output, exit_code, .. } => {
                let lines: Vec<&str> = aggregated_output.trim_end().lines().collect();
                let mut text: String = lines[lines.len().saturating_sub(8)..].iter().map(|l| format!("  {l}\n")).collect();
                if *exit_code != Some(0) {
                    text += &exit_code.map_or("  stopped".into(), |code| format!("  exit code {code}"));
                }
                text.trim_end().into()
            }
            Detail::FileChange { changes, status, error, .. } => {
                let files: Vec<String> = changes.iter().map(|c| format!("{} {}", letter(c.kind), c.path)).collect();
                match status {
                    Status::Completed => files.join("\n"),
                    Status::Declined => format!("{}\n  refused: it needs more than the sandbox allows", files.join("\n")),
                    _ => format!("{}\n  failed: {}", files.join("\n"), error.as_deref().unwrap_or_default()),
                }
            }
            Detail::WebSearch { query } => format!("Searched the web: {query}"),
            Detail::Reasoning { .. } => return,
        },
        Event::Notice(text) => text.clone(),
        Event::TurnCompleted { usage } => format!("\n{} tokens in, {} out", usage.input_tokens, usage.output_tokens),
        _ => return,
    };
    if !text.is_empty() {
        eprintln!("{}", clean(&text));
    }
}
