//! The loop: ask the model, do what it asks for, give it the results, and again until it answers.
use std::{collections::HashSet, path::PathBuf, time::Duration};

use anyhow::{Context, Result, bail};
use serde_json::Value;
use tensorai::{Client, Error, Input, Item, Kind, Reasoning, Response, ResponseEvent, ResponseRequest, StreamExt, TextOptions};
use tokio::sync::oneshot;

use crate::{
    Approval, Approve, Config, Detail, Event, Events, Question, Sandbox, SandboxMode, Session, Status, Usage, event,
    patch, process::{self, Output}, prompt, sandbox::looks_blocked, session::said, tools::{self, ApplyPatch, Shell},
};

pub struct Agent {
    client: Client,
    config: Config,
    home: PathBuf,
    /// The Nova program, which also makes the changes in a patch.
    program: PathBuf,
    sandbox: Sandbox,
    instructions: String,
    /// What the AGENTS.md files say.
    guide: Option<Item>,
    session: Session,
    items: Vec<Item>,
    /// What the person allowed until Nova closes.
    allowed: HashSet<String>,
    usage: Usage,
    /// Tokens in the conversation after the last answer.
    size: u64,
    shown: usize,
}

impl Agent {
    /// Fails if the sandbox can't start. `resume` is a saved session's ID.
    pub async fn new(client: Client, config: Config, home: PathBuf, program: PathBuf, resume: Option<&str>) -> Result<Self> {
        let (session, items) = match resume {
            Some(id) => Session::open(&home, id)?,
            None => (Session::new(&home, &config.cwd), vec![]),
        };
        let sandbox = Sandbox::new(&config, &home);
        sandbox.check().await?;
        let instructions = prompt::instructions(&config);
        let guide = prompt::guide(&config, &home).map(Item::user);
        Ok(Self { client, config, home, program, sandbox, instructions, guide, session, items, allowed: HashSet::new(), usage: Usage::default(), size: 0, shown: 0 })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn session_id(&self) -> &str {
        &self.session.id
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Everything used in this session since Nova opened it.
    pub fn usage(&self) -> Usage {
        self.usage
    }

    /// Tokens in the conversation now.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// What was said so far, as (role, text).
    pub fn conversation(&self) -> Vec<(String, String)> {
        self.items.iter().filter_map(said).collect()
    }

    /// Uses other settings from the next turn on.
    pub async fn set_config(&mut self, config: Config) -> Result<()> {
        let sandbox = Sandbox::new(&config, &self.home);
        sandbox.check().await?;
        self.instructions = prompt::instructions(&config);
        self.guide = prompt::guide(&config, &self.home).map(Item::user);
        (self.sandbox, self.config) = (sandbox, config);
        Ok(())
    }

    /// What changed in the folder since the last commit. Git runs in the sandbox, because a project can tell it to run programs.
    pub async fn diff(&self) -> Result<String> {
        const SCRIPT: &str = "git --no-pager diff --no-ext-diff --no-textconv HEAD -- . || exit; \
            git ls-files --others --exclude-standard | while IFS= read -r f; do git --no-pager diff --no-index --no-ext-diff --no-textconv -- /dev/null \"$f\"; done; true";
        let output = process::run(self.sandbox.command("/bin/bash", ["-c", SCRIPT])?, None, Duration::from_secs(20)).await?;
        if output.code != Some(0) {
            bail!("{}", output.text.trim());
        }
        Ok(output.text)
    }

    /// Starts an empty conversation.
    pub fn clear(&mut self) {
        self.session = Session::new(&self.home, &self.config.cwd);
        self.items.clear();
        (self.usage, self.size) = (Usage::default(), 0);
    }

    /// Works on a task until the model gives its answer, which is returned. It's safe to stop waiting halfway:
    /// whatever is running ends, and the next turn carries on from there.
    pub async fn turn(&mut self, task: &str, events: &Events) -> Result<String> {
        send(events, Event::TurnStarted {});
        let before = self.usage;
        let result = async {
            self.close_calls()?;
            self.add(vec![Item::user(task)])?;
            self.work(events).await
        };
        let result = result.await;
        match &result {
            Ok(_) => {
                let mut usage = self.usage;
                usage.input_tokens -= before.input_tokens;
                usage.cached_input_tokens -= before.cached_input_tokens;
                usage.output_tokens -= before.output_tokens;
                usage.reasoning_output_tokens -= before.reasoning_output_tokens;
                send(events, Event::TurnCompleted { usage });
            }
            Err(e) => send(events, Event::TurnFailed { error: event::Message { message: format!("{e:#}") } }),
        }
        result
    }

    async fn work(&mut self, events: &Events) -> Result<String> {
        let mut compacted = false; // Twice in a row wouldn't help.
        loop {
            if !compacted && self.config.context_window.is_some_and(|most| self.size > most / 10 * 8) {
                self.compact(events).await?;
                compacted = true;
            }
            let response = match self.ask(events).await {
                Err(e) if too_long(&e) && !compacted => {
                    self.compact(events).await?;
                    compacted = true;
                    continue;
                }
                other => other?,
            };
            let calls: Vec<_> = response.function_calls().cloned().collect();
            let answer = response.output_text();
            self.add(response.output)?;
            if response.status.as_deref() == Some("incomplete") {
                if compacted {
                    bail!("the answer was cut off, because the model ran out of room");
                }
                self.close_calls()?;
                self.compact(events).await?;
                compacted = true;
                continue;
            }
            if calls.is_empty() {
                if answer.trim().is_empty() {
                    bail!("the model stopped without an answer. Ask again, or try another model");
                }
                return Ok(answer);
            }
            for call in calls {
                let output = match call.name.as_str() {
                    "shell" => match serde_json::from_str(&call.arguments) {
                        Ok(shell) => self.shell(shell, events).await?,
                        Err(e) => format!("The arguments aren't right: {e}"),
                    },
                    "apply_patch" => match serde_json::from_str(&call.arguments) {
                        Ok(ApplyPatch { input }) => self.patch(&input, events).await?,
                        Err(e) => format!("The arguments aren't right: {e}"),
                    },
                    other => format!("There's no tool called {other}. Use shell or apply_patch."),
                };
                self.add(vec![Item::function_output(call.call_id, output)])?;
            }
            compacted = false;
        }
    }

    /// Asks the model once, and again if the connection drops.
    async fn ask(&mut self, events: &Events) -> Result<Response, Error> {
        let request = ResponseRequest {
            instructions: Some(self.instructions.clone()),
            tools: tools::tools(&self.config),
            ..self.request(Input::Items(self.guide.iter().chain(&self.items).cloned().collect()))
        };
        let mut tries = 0;
        loop {
            match self.stream(&request, events).await {
                Err(Error::Connection(_) | Error::StreamEnded) if tries < 2 => {
                    tries += 1;
                    send(events, Event::Notice("The connection dropped. Trying again.".into()));
                }
                other => return other,
            }
        }
    }

    fn request(&self, input: impl Into<Input>) -> ResponseRequest {
        ResponseRequest {
            reasoning: self.config.effort.map(|effort| Reasoning { effort }),
            store: Some(false),
            ..ResponseRequest::new(self.config.model.clone().unwrap_or_default(), input)
        }
    }

    async fn stream(&mut self, request: &ResponseRequest, events: &Events) -> Result<Response, Error> {
        let mut stream = self.client.responses().stream(request).await?;
        while let Some(event) = stream.next().await {
            match event? {
                ResponseEvent::Text { delta } => send(events, Event::Text(delta)),
                ResponseEvent::Reasoning { delta } => send(events, Event::Thinking(delta)),
                ResponseEvent::ItemAdded { item, .. } => {
                    if let Kind::FunctionCall(call) = item.kind {
                        send(events, Event::Writing(call.name));
                    }
                }
                ResponseEvent::ItemDone { item, .. } => {
                    let text = |parts: &[tensorai::Content]| parts.iter().map(|p| p.text.as_str()).collect::<String>();
                    let detail = match &item.kind {
                        Kind::Message { content, .. } => Detail::AgentMessage { text: text(content) },
                        Kind::Reasoning { summary, content } => Detail::Reasoning { text: content.as_deref().map(text).unwrap_or_else(|| text(summary)) },
                        Kind::WebSearchCall { action, .. } => Detail::WebSearch { query: action.as_ref().and_then(|a| a["query"].as_str()).unwrap_or_default().into() },
                        _ => continue,
                    };
                    let id = self.next_id();
                    send(events, Event::ItemCompleted { item: event::Item { id, detail } });
                }
                ResponseEvent::Finished { response } => {
                    if let Some(usage) = &response.usage {
                        self.count(usage);
                        self.size = usage.total_tokens;
                    }
                    return Ok(response);
                }
                _ => {}
            }
        }
        Err(Error::StreamEnded)
    }

    fn count(&mut self, usage: &tensorai::ResponseUsage) {
        self.usage += Usage {
            input_tokens: usage.input_tokens,
            cached_input_tokens: usage.input_tokens_details.cached_tokens,
            output_tokens: usage.output_tokens,
            reasoning_output_tokens: usage.output_tokens_details.reasoning_tokens,
        };
    }

    /// Gives the last answer again, as JSON that fits a schema. It's a request of its own, because many servers can't
    /// limit the format while there are tools.
    pub async fn answer_as(&mut self, schema: Value) -> Result<String> {
        let mut items = self.items.clone();
        items.push(Item::user("Give your final answer again, as JSON that fits the schema."));
        let request = ResponseRequest { instructions: Some(self.instructions.clone()), text: Some(TextOptions::json_schema("answer", schema)), ..self.request(items) };
        let response = self.client.responses().create(&request).await?;
        response.usage.as_ref().inspect(|usage| self.count(usage));
        if response.status.as_deref() == Some("incomplete") {
            bail!("the JSON was cut off, because the model ran out of room");
        }
        Ok(response.output_text())
    }

    async fn shell(&mut self, shell: Shell, events: &Events) -> Result<String> {
        let id = self.next_id();
        let item = |status, text: &str, exit_code| event::Item {
            id: id.clone(),
            detail: Detail::CommandExecution { command: shell.command.clone(), aggregated_output: text.into(), exit_code, status },
        };
        let escalated = shell.sandbox_permissions.as_deref() == Some("require_escalated") && self.config.sandbox != SandboxMode::DangerFullAccess;
        if escalated {
            let question = Question { what: shell.command.clone(), why: shell.justification.clone(), is_command: true };
            if let Err(refusal) = self.allow(format!("run {}", shell.command), question, events).await {
                send(events, Event::ItemCompleted { item: item(Status::Declined, "", None) });
                return Ok(refusal);
            }
        }
        send(events, Event::ItemStarted { item: item(Status::InProgress, "", None) });
        let args = ["-c", &shell.command];
        let command = if escalated { self.sandbox.outside("/bin/bash", args) } else { self.sandbox.command("/bin/bash", args)? };
        let limit = Duration::from_millis(shell.timeout_ms.unwrap_or(120_000).clamp(1000, 1_800_000));
        let Output { mut text, code, time, timed_out } = process::run(command, None, limit).await?;
        let status = if code == Some(0) { Status::Completed } else { Status::Failed };
        send(events, Event::ItemCompleted { item: item(status, &text, code) });

        let result = match code {
            _ if timed_out => format!("Stopped after {} seconds, the time limit", limit.as_secs()),
            Some(code) => format!("Exit code: {code}"),
            None => "Stopped by a signal".into(),
        };
        if status == Status::Failed && !escalated && self.config.sandbox != SandboxMode::DangerFullAccess && looks_blocked(&text) {
            text += match self.config.approval {
                Approval::OnRequest => "\n[Nova: the sandbox may have blocked this. If it matters, ask with sandbox_permissions \"require_escalated\".]",
                Approval::Never => "\n[Nova: the sandbox may have blocked this, and nobody can be asked. That limit is on purpose, so don't look for a way around it. Finish what you can, and say what you couldn't do.]",
            };
        }
        Ok(format!("{result}\nTime: {:.1} seconds\nOutput:\n{text}", time.as_secs_f64()))
    }

    async fn patch(&mut self, input: &str, events: &Events) -> Result<String> {
        let changes = match patch::parse(input) {
            Ok(hunks) => patch::changes(&hunks),
            Err(e) => return Ok(format!("Nothing was changed: {e:#}")),
        };
        let id = self.next_id();
        let item = |status, error: Option<String>| event::Item { id: id.clone(), detail: Detail::FileChange { changes: changes.clone(), status, patch: input.into(), error } };
        send(events, Event::ItemStarted { item: item(Status::InProgress, None) });

        let limit = Duration::from_secs(60);
        let mut output = process::run(self.sandbox.command(&self.program, [tools::APPLY])?, Some(input.as_bytes()), limit).await?;
        if output.code != Some(0) && self.config.sandbox != SandboxMode::DangerFullAccess && looks_blocked(&output.text) {
            let question = Question { what: input.trim().into(), why: None, is_command: false };
            if let Err(refusal) = self.allow(format!("change {input}"), question, events).await {
                send(events, Event::ItemCompleted { item: item(Status::Declined, None) });
                return Ok(refusal);
            }
            output = process::run(self.sandbox.outside(&self.program, [tools::APPLY]), Some(input.as_bytes()), limit).await?;
        }
        if output.code == Some(0) {
            send(events, Event::ItemCompleted { item: item(Status::Completed, None) });
            return Ok(output.text);
        }
        let error = output.text.trim().to_string();
        send(events, Event::ItemCompleted { item: item(Status::Failed, Some(error.clone())) });
        Ok(format!("Nothing was changed: {error}"))
    }

    /// Asks the person, unless they said yes to the same thing before. The error is what to tell the model.
    async fn allow(&mut self, key: String, question: Question, events: &Events) -> Result<(), String> {
        if self.allowed.contains(&key) {
            return Ok(());
        }
        if self.config.approval == Approval::Never {
            return Err("The sandbox doesn't allow this, and nobody can be asked. That limit is on purpose, so don't look for a way around it. Finish what you can, and say what you couldn't do.".into());
        }
        let (reply, answer) = oneshot::channel();
        send(events, Event::Ask { question, reply });
        match answer.await.unwrap_or(Approve::No) {
            Approve::No => Err("The person said no. Don't try the same thing another way. Do what you can without it, or ask what they'd like instead.".into()),
            Approve::Once => Ok(()),
            Approve::Session => {
                self.allowed.insert(key);
                Ok(())
            }
        }
    }

    /// Replaces the conversation with a summary of it.
    pub async fn compact(&mut self, events: &Events) -> Result<()> {
        if self.items.is_empty() {
            return Ok(());
        }
        send(events, Event::Notice("Summarizing the conversation to free up room.".into()));
        let mut transcript = transcript(&self.items);
        if let Some(most) = self.config.context_window {
            transcript = ending(&transcript, most as usize * 2); // At 3 or 4 letters a token, that leaves room for the summary.
        }
        let summary = loop {
            let request = ResponseRequest { instructions: Some(prompt::SUMMARIZE.into()), ..self.request(transcript.as_str()) };
            match self.client.responses().create(&request).await {
                Ok(response) => {
                    response.usage.as_ref().inspect(|usage| self.count(usage));
                    let text = response.output_text();
                    if text.trim().is_empty() {
                        bail!("the model couldn't summarize the conversation");
                    }
                    break text;
                }
                Err(e) if too_long(&e) && transcript.len() > 4000 => transcript = ending(&transcript, transcript.len() / 2),
                Err(e) => return Err(e).context("can't summarize the conversation"),
            }
        };
        // The last request stays word for word, so nothing in it is lost.
        let last = self.items.iter().rev().filter_map(said).find(|(role, text)| role == "user" && !text.starts_with(prompt::SUMMARY)).map(|(_, text)| ending(&text, 20_000));
        let mut text = format!("{}{summary}", prompt::SUMMARY);
        if let Some(last) = last {
            text += &format!("\n\nThe last request, word for word:\n\n{last}");
        }
        self.items = vec![Item::user(text)];
        self.size = 0;
        self.session.replace(&self.items)?;
        send(events, Event::Notice("Done. Nova carries on from the summary.".into()));
        Ok(())
    }

    /// Answers calls that never got a result, because the turn was stopped. Servers refuse a conversation without them.
    fn close_calls(&mut self) -> Result<()> {
        let done: HashSet<&str> = self.items.iter().filter(|i| i.json["type"] == "function_call_output").filter_map(|i| i.json["call_id"].as_str()).collect();
        let open = self.items.iter().filter_map(|i| if let Kind::FunctionCall(call) = &i.kind { Some(&call.call_id) } else { None });
        let missing: Vec<Item> = open.filter(|id| !done.contains(id.as_str())).map(|id| Item::function_output(id, "The person stopped this before it finished.")).collect();
        self.add(missing)
    }

    fn add(&mut self, mut items: Vec<Item>) -> Result<()> {
        for item in &mut items {
            // Some servers can't read a call back if its arguments are broken.
            if let Kind::FunctionCall(call) = &item.kind
                && !serde_json::from_str::<Value>(&call.arguments).is_ok_and(|v| v.is_object())
            {
                item.json["arguments"] = "{}".into();
            }
        }
        self.session.add(&items)?;
        self.items.extend(items);
        Ok(())
    }

    fn next_id(&mut self) -> String {
        self.shown += 1;
        format!("item_{}", self.shown)
    }
}

fn send(events: &Events, event: Event) {
    let _ = events.send(event); // Nobody listens anymore, but the work still counts.
}

/// Whether the server says the conversation doesn't fit. Every engine words it differently.
fn too_long(error: &(dyn std::error::Error + 'static)) -> bool {
    let Some(Error::Api { code, message, .. }) = error.downcast_ref() else { return false };
    let message = message.to_lowercase();
    code.as_deref() == Some("context_length_exceeded") || (message.contains("context") && ["exceed", "maximum", "too long", "longer than", "input and output together"].iter().any(|w| message.contains(w)))
}

/// The conversation as plain text. That fits every model, and long outputs can be cut.
fn transcript(items: &[Item]) -> String {
    let mut text = String::new();
    for item in items {
        if let Some((role, said)) = said(item) {
            text += &format!("## {role}\n{said}\n\n");
        } else if let Kind::FunctionCall(call) = &item.kind {
            text += &format!("## call to {}\n{}\n\n", call.name, call.arguments);
        } else if let Some(output) = item.json["output"].as_str() {
            text += &format!("## result\n{}\n\n", ending(output, 2000));
        }
    }
    text
}

/// The last part of a text, at most `most` bytes long.
fn ending(text: &str, most: usize) -> String {
    if text.len() <= most {
        return text.into();
    }
    let start = (text.len() - most..text.len()).find(|&i| text.is_char_boundary(i)).unwrap_or(text.len());
    format!("[…]\n{}", &text[start..])
}
