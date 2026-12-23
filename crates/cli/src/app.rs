//! The interactive screen.
use std::{collections::VecDeque, path::{Path, PathBuf}, pin::Pin, process::ExitCode, time::{Duration, Instant, SystemTime}};

use anyhow::{Result, bail};
use crossterm::{event::{Event as Input, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers}, style::Stylize};
use futures_util::StreamExt;
use nova_core::{Agent, Approval, Approve, Config, Detail, Effort, Event, Question, SandboxMode, Summary, effort_name, parse_effort, save_model};
use tokio::sync::{mpsc, oneshot};

use crate::{composer::Composer, render::{self, BLUE, Line, Markdown, clean, cut, dim, plain, wrap}, screen::Screen};

const COMMANDS: [(&str, &str); 7] = [
    ("/model", "Change the model or how much it thinks"),
    ("/permissions", "Change what it can do without asking"),
    ("/diff", "Show what changed since the last commit"),
    ("/compact", "Summarize the conversation to free up room"),
    ("/status", "Show the model, folder, permissions and tokens"),
    ("/new", "Start a new conversation"),
    ("/quit", "Leave"),
];

/// Keys pressed right as a question appears were meant for something else.
const SETTLE: Duration = Duration::from_millis(500);

/// A list to choose from.
struct Menu<T> {
    title: String,
    options: Vec<(String, String, T)>,
    at: usize,
}

impl<T: Clone> Menu<T> {
    /// The choice, once there is one. None is Esc.
    fn key(&mut self, key: KeyEvent) -> Option<Option<T>> {
        let count = self.options.len();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.at = (self.at + count - 1) % count,
            KeyCode::Down | KeyCode::Char('j') => self.at = (self.at + 1) % count,
            KeyCode::Enter => return Some(Some(self.options[self.at].2.clone())),
            KeyCode::Esc => return Some(None),
            KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => return Some(None),
            KeyCode::Char(c) if count < 10 => {
                if let Some(i) = c.to_digit(10).and_then(|d| (d as usize).checked_sub(1)).filter(|i| *i < count) {
                    return Some(Some(self.options[i].2.clone()));
                }
            }
            _ => {}
        }
        None
    }

    fn draw(&self, rows: usize) -> Vec<Line> {
        let room = rows.saturating_sub(5).clamp(3, 12);
        let from = (self.at + 1).saturating_sub(room);
        let wide = self.options.iter().map(|o| o.0.chars().count()).max().unwrap_or(0).min(40);
        let mut lines = vec![vec![], vec![self.title.clone().bold()]];
        for (i, (name, about, _)) in self.options.iter().enumerate().skip(from).take(room) {
            let number = if self.options.len() < 10 { format!("{}. ", i + 1) } else { String::new() };
            let text = format!("{number}{name:<wide$}  ");
            lines.push(if i == self.at { vec!["› ".to_string().with(BLUE), text.with(BLUE), dim(about)] } else { vec![plain("  "), plain(text), dim(about)] });
        }
        lines.push(vec![dim("  Enter to choose, Esc to go back")]);
        lines
    }
}

#[derive(Clone)]
enum Choice {
    Model(String),
    Effort(String, Option<Effort>),
    Permissions(SandboxMode, Approval),
}

enum Popup {
    Menu(Menu<Choice>),
    Ask { menu: Menu<Approve>, reply: Option<oneshot::Sender<Approve>>, since: Instant },
}

/// Gives the agent back, and None if it was stopped.
type Job = Pin<Box<dyn Future<Output = (Agent, Option<Result<()>>)>>>;

/// What Nova is busy with.
struct Work {
    job: Job,
    stop: Option<oneshot::Sender<()>>,
    since: Instant,
}

struct App {
    screen: Screen,
    config: Config,
    home: PathBuf,
    /// None while it works.
    agent: Option<Agent>,
    work: Option<Work>,
    events: mpsc::UnboundedSender<Event>,
    inbox: mpsc::UnboundedReceiver<Event>,
    composer: Composer,
    popup: Option<Popup>,
    /// Sent when the work in front of them is done.
    queue: VecDeque<String>,
    /// Lines to print for good.
    done: Vec<Line>,
    markdown: Markdown,
    /// The answer's line that isn't finished yet.
    partial: String,
    /// Whether this answer has shown anything yet.
    answering: bool,
    thinking: String,
    doing: Option<String>,
    size: u64,
    /// The row in the command list.
    command: usize,
    quit: bool,
}

/// Shows the screen until the person leaves.
pub async fn run(mut config: Config, home: PathBuf, resume: Option<String>, task: Option<String>) -> Result<ExitCode> {
    let client = crate::client(&config)?;
    if config.model.is_none() {
        let models = client.models().list().await?;
        if models.is_empty() {
            bail!("the server has no models");
        }
        let options = models.into_iter().map(|m| (clean(&m.id), String::new(), m.id)).collect();
        let Some(model) = choose(Menu { title: "Which model should Nova use? /model changes it later".into(), options, at: 0 }).await? else { return Ok(ExitCode::SUCCESS) };
        save_model(&home, &model, config.effort)?;
        config.model = Some(model);
    }
    let agent = Agent::new(client, config.clone(), home.clone(), crate::program()?, resume.as_deref()).await?;
    let (events, inbox) = mpsc::unbounded_channel();
    let mut app = App {
        screen: Screen::open()?,
        config,
        home,
        agent: None,
        work: None,
        events,
        inbox,
        composer: Composer::default(),
        popup: None,
        queue: VecDeque::new(),
        done: vec![],
        markdown: Markdown::default(),
        partial: String::new(),
        answering: false,
        thinking: String::new(),
        doing: None,
        size: 0,
        command: 0,
        quit: false,
    };
    app.welcome(&agent);
    app.agent = Some(agent);
    if let Some(task) = task.filter(|t| !t.trim().is_empty()) {
        app.composer.remember(&task);
        app.queue.push_back(task);
    }
    app.run().await?;

    let id = app.agent.as_ref().filter(|a| !a.conversation().is_empty()).map(|a| a.session_id().to_string());
    drop(app);
    if let Some(id) = id {
        println!("To carry on later: nova resume {id}");
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn choose_session(sessions: &[Summary]) -> Result<Option<String>> {
    let options = sessions
        .iter()
        .map(|s| {
            let task: String = clean(&s.task).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(60).collect();
            (ago(s.changed), format!("{task}  {}", short(&s.cwd)), s.id.clone())
        })
        .collect();
    choose(Menu { title: "Which session?".into(), options, at: 0 }).await
}

/// Shows one list, before the rest of the screen.
async fn choose<T: Clone>(mut menu: Menu<T>) -> Result<Option<T>> {
    let mut screen = Screen::open()?;
    let mut input = EventStream::new();
    loop {
        let lines = menu.draw(Screen::size().1);
        let last = lines.len() - 1;
        screen.draw(&mut vec![], lines, (last, 0))?;
        match input.next().await {
            Some(Ok(Input::Key(key))) if key.kind != KeyEventKind::Release => {
                if let Some(choice) = menu.key(key) {
                    return Ok(choice);
                }
            }
            Some(Ok(_)) => {}
            _ => return Ok(None),
        }
    }
}

impl App {
    async fn run(&mut self) -> Result<()> {
        let mut input = EventStream::new();
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        while !self.quit {
            if self.work.is_none()
                && self.popup.is_none()
                && let Some(text) = self.queue.pop_front()
            {
                self.start(text);
            }
            self.draw()?;
            tokio::select! {
                event = input.next() => match event {
                    Some(Ok(Input::Key(key))) if key.kind != KeyEventKind::Release => self.key(key).await,
                    Some(Ok(Input::Paste(text))) if self.popup.is_none() => self.composer.paste(&text),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return Err(e.into()),
                    None => self.quit = true,
                },
                Some(event) = self.inbox.recv() => {
                    self.event(event);
                    // Everything that's waiting goes on the screen at once.
                    while let Ok(event) = self.inbox.try_recv() {
                        self.event(event);
                    }
                }
                (agent, result) = async { (&mut self.work.as_mut().expect("checked below").job).await }, if self.work.is_some() => self.finished(agent, result),
                _ = tick.tick(), if self.work.is_some() => {}
            }
        }
        // Stop what's running before leaving, so nothing is left behind.
        if let Some(mut work) = self.work.take() {
            self.popup = None;
            work.stop.take().map(|stop| stop.send(()));
            self.agent = Some(work.job.await.0);
        }
        Ok(())
    }

    fn welcome(&mut self, agent: &Agent) {
        let model = self.model();
        let columns = Screen::size().0;
        self.done.extend(wrap(vec!["Nova".to_string().with(BLUE).bold(), dim(format!(" {}  {model} · {}", env!("CARGO_PKG_VERSION"), short(&self.config.cwd)))], columns, 5));
        if self.config.sandbox == SandboxMode::DangerFullAccess {
            self.done.push(vec!["There's no sandbox: commands can change anything on this computer.".to_string().yellow()]);
        }
        for (role, text) in agent.conversation() {
            if role == "user" {
                self.done.extend(render::asked(&text, columns));
            } else {
                self.done.push(vec![]);
                let mut markdown = Markdown::default();
                self.done.extend(text.trim().lines().flat_map(|line| markdown.line(line, columns)));
            }
        }
    }

    fn model(&self) -> String {
        let model = self.config.model.as_deref().unwrap_or("no model");
        clean(&self.config.effort.map_or(model.into(), |effort| format!("{model} {}", effort_name(effort))))
    }

    /// Starts a turn.
    fn start(&mut self, text: String) {
        self.done.extend(render::asked(&text, Screen::size().0));
        let events = self.events.clone();
        self.spawn(move |mut agent, stop| {
            Box::pin(async move {
                let result = tokio::select! { result = agent.turn(&text, &events) => Some(result.map(|_| ())), _ = stop => None };
                (agent, result)
            })
        });
    }

    fn spawn(&mut self, job: impl FnOnce(Agent, oneshot::Receiver<()>) -> Job) {
        if let Some(agent) = self.agent.take() {
            let (stop, stopped) = oneshot::channel();
            self.work = Some(Work { job: job(agent, stopped), stop: Some(stop), since: Instant::now() });
        }
    }

    fn finished(&mut self, agent: Agent, result: Option<Result<()>>) {
        while let Ok(event) = self.inbox.try_recv() {
            self.event(event);
        }
        self.end_answer();
        self.size = agent.size();
        self.agent = Some(agent);
        self.work = None;
        self.doing = None;
        self.thinking.clear();
        if matches!(self.popup, Some(Popup::Ask { .. })) {
            self.popup = None;
        }
        match result {
            Some(Ok(())) => {}
            Some(Err(e)) => self.error(&format!("{e:#}")),
            None => self.notice("Stopped. Say what to do instead."),
        }
    }

    fn notice(&mut self, text: &str) {
        self.done.push(vec![]);
        self.done.extend(clean(text).lines().flat_map(|line| wrap(vec![dim(line)], Screen::size().0, 0)));
    }

    fn error(&mut self, text: &str) {
        self.done.push(vec![]);
        self.done.extend(clean(text).lines().flat_map(|line| wrap(vec![line.to_string().red()], Screen::size().0, 0)));
    }

    fn event(&mut self, event: Event) {
        let columns = Screen::size().0;
        match event {
            Event::Text(text) => {
                self.thinking.clear();
                self.partial += &text;
                while let Some(end) = self.partial.find('\n') {
                    let line: String = self.partial.drain(..=end).collect();
                    self.answer_line(line.trim_end());
                }
            }
            Event::Thinking(text) => self.thinking += &text,
            Event::Writing(tool) => {
                self.thinking.clear();
                self.doing = Some(if tool == "apply_patch" { "Writing changes" } else { "Writing a command" }.into());
            }
            Event::ItemStarted { item } => {
                self.doing = Some(match item.detail {
                    Detail::CommandExecution { command, .. } => format!("Running {}", command.split_whitespace().collect::<Vec<_>>().join(" ")),
                    _ => "Changing files".into(),
                });
            }
            Event::ItemCompleted { item } => {
                self.doing = None;
                self.thinking.clear();
                // Some servers send the whole answer at once.
                if let Detail::AgentMessage { text } = &item.detail
                    && !self.answering
                    && self.partial.is_empty()
                {
                    text.lines().for_each(|line| self.answer_line(line));
                }
                self.end_answer();
                self.done.extend(render::item(&item, columns));
            }
            Event::Notice(text) => {
                self.partial.clear();
                self.notice(&text);
            }
            Event::Ask { question, reply } => self.ask(&question, reply),
            Event::ThreadStarted { .. } | Event::TurnStarted {} | Event::TurnCompleted { .. } | Event::TurnFailed { .. } => {}
        }
    }

    fn answer_line(&mut self, text: &str) {
        if !self.answering {
            if text.trim().is_empty() {
                return;
            }
            self.answering = true;
            self.done.push(vec![]);
        }
        self.done.extend(self.markdown.line(text, Screen::size().0));
    }

    fn end_answer(&mut self) {
        let rest = std::mem::take(&mut self.partial);
        if !rest.trim().is_empty() {
            self.answer_line(rest.trim_end());
        }
        self.answering = false;
        self.markdown = Markdown::default();
    }

    /// The whole request is printed above the choices, however long it is.
    fn ask(&mut self, question: &Question, reply: oneshot::Sender<Approve>) {
        self.end_answer();
        let columns = Screen::size().0;
        self.done.push(vec![]);
        let title = if question.is_command { "Nova wants to run this without the sandbox:" } else { "Nova wants to change files outside the sandbox:" };
        self.done.push(vec![title.to_string().yellow()]);
        self.done.extend(render::code(vec![plain("    ")], &question.what.replace('\x1b', "\\x1b"), columns, usize::MAX));
        if let Some(why) = question.why.as_deref().filter(|why| !why.trim().is_empty()) {
            self.done.extend(wrap(vec![dim(format!("  Its reason: {}", clean(why).replace('\n', " ")))], columns, 2));
        }
        let options = vec![
            ("Yes, this time".into(), String::new(), Approve::Once),
            ("Yes, and don't ask again for exactly this".into(), "until Nova closes".into(), Approve::Session),
            ("No".into(), "Esc".into(), Approve::No),
        ];
        self.popup = Some(Popup::Ask { menu: Menu { title: "Allow it?".into(), options, at: 0 }, reply: Some(reply), since: Instant::now() });
    }

    async fn key(&mut self, key: KeyEvent) {
        let control = |c| key.code == KeyCode::Char(c) && key.modifiers.contains(KeyModifiers::CONTROL);
        match &mut self.popup {
            Some(Popup::Ask { since, .. }) if since.elapsed() < SETTLE => return,
            Some(Popup::Ask { menu, reply, .. }) => {
                if let Some(answer) = menu.key(key) {
                    let _ = reply.take().expect("asked once").send(answer.unwrap_or(Approve::No));
                    self.popup = None;
                }
                return;
            }
            Some(Popup::Menu(menu)) => {
                if let Some(choice) = menu.key(key) {
                    self.popup = None;
                    if let Some(choice) = choice {
                        self.chosen(choice).await;
                    }
                }
                return;
            }
            None => {}
        }
        let commands = self.commands();
        match key.code {
            KeyCode::Esc if self.work.is_some() => self.stop(),
            _ if control('c') => match (&self.work, self.composer.is_empty()) {
                (_, false) => self.composer.set(""),
                (Some(_), true) => self.stop(),
                (None, true) => self.quit = true,
            },
            _ if control('d') && self.composer.is_empty() => self.quit = true,
            KeyCode::Up if !commands.is_empty() => self.command = (self.command + commands.len() - 1) % commands.len(),
            KeyCode::Down if !commands.is_empty() => self.command = (self.command + 1) % commands.len(),
            KeyCode::Tab if !commands.is_empty() => self.composer.set(commands[self.command.min(commands.len() - 1)].0),
            KeyCode::Enter if key.modifiers.is_empty() => {
                if !commands.is_empty() {
                    self.composer.set(commands[self.command.min(commands.len() - 1)].0);
                }
                let text = self.composer.take();
                self.command = 0;
                match text.as_str() {
                    "" => {}
                    "/quit" | "/exit" => self.quit = true,
                    // A path such as /etc/hosts is part of a task, not a command.
                    _ if text.starts_with('/') && !text[1..].contains([' ', '/', '\n']) => self.slash(&text).await,
                    _ => self.queue.push_back(text),
                }
            }
            _ => {
                self.command = 0;
                self.composer.key(key);
            }
        }
    }

    fn stop(&mut self) {
        // What was waiting goes back in the box, instead of starting right away.
        let waiting: Vec<String> = self.queue.drain(..).collect();
        if !waiting.is_empty() && self.composer.is_empty() {
            self.composer.set(&waiting.join("\n"));
        }
        self.work.as_mut().and_then(|work| work.stop.take()).map(|stop| stop.send(()));
    }

    /// The commands that fit what's typed so far.
    fn commands(&self) -> Vec<(&'static str, &'static str)> {
        let text = self.composer.text();
        if text.starts_with('/') { COMMANDS.into_iter().filter(|(name, _)| name.starts_with(&text)).collect() } else { vec![] }
    }

    async fn slash(&mut self, name: &str) {
        let Some(agent) = self.agent.as_mut() else { return self.notice("Wait until Nova is done, or press Esc to stop it.") };
        match name {
            "/model" => match agent.client().models().list().await {
                Ok(models) if !models.is_empty() => {
                    let at = models.iter().position(|m| Some(&m.id) == self.config.model.as_ref()).unwrap_or(0);
                    let options = models.into_iter().map(|m| (clean(&m.id), String::new(), Choice::Model(m.id))).collect();
                    self.popup = Some(Popup::Menu(Menu { title: "Which model?".into(), options, at }));
                }
                Ok(_) => self.error("The server has no models."),
                Err(e) => self.error(&e.to_string()),
            },
            "/permissions" => {
                let choices = [
                    ("Read only", "Looks, and asks before any change", SandboxMode::ReadOnly, Approval::OnRequest),
                    ("Work in this folder", "Changes files here, and asks for more", SandboxMode::WorkspaceWrite, Approval::OnRequest),
                    ("Same, but never ask", "Anything more is refused", SandboxMode::WorkspaceWrite, Approval::Never),
                    ("Full access", "No sandbox and no questions. Be careful", SandboxMode::DangerFullAccess, Approval::Never),
                ];
                let at = choices.iter().position(|c| (c.2, c.3) == (self.config.sandbox, self.config.approval)).unwrap_or(1);
                let options = choices.into_iter().map(|(name, about, sandbox, approval)| (name.into(), about.into(), Choice::Permissions(sandbox, approval))).collect();
                self.popup = Some(Popup::Menu(Menu { title: "What can Nova do?".into(), options, at }));
            }
            "/diff" => match agent.diff().await {
                Ok(text) if text.trim().is_empty() => self.notice("Nothing changed since the last commit."),
                Ok(text) => {
                    self.done.push(vec![]);
                    self.done.extend(render::diff(&text));
                }
                Err(e) => self.error(&format!("Can't show the changes: {e:#}")),
            },
            "/compact" => {
                let events = self.events.clone();
                self.spawn(move |mut agent, stop| {
                    Box::pin(async move {
                        let result = tokio::select! { result = agent.compact(&events) => Some(result), _ = stop => None };
                        (agent, result)
                    })
                });
            }
            "/status" => {
                let usage = agent.usage();
                let rows = [
                    ("Model", self.config.model.clone().unwrap_or_default()),
                    ("Thinking", self.config.effort.map_or("the model's own default", effort_name).into()),
                    ("Folder", self.config.cwd.display().to_string()),
                    ("Sandbox", format!("{}{}", self.config.sandbox, if self.config.network { ", with network" } else { "" })),
                    ("Asks", self.config.approval.to_string()),
                    ("Conversation", format!("{} tokens", count(agent.size()))),
                    ("Used", format!("{} tokens in, of which {} cached, and {} out", count(usage.input_tokens), count(usage.cached_input_tokens), count(usage.output_tokens))),
                    ("Session", agent.session_id().into()),
                ];
                self.done.push(vec![]);
                self.done.extend(rows.into_iter().map(|(name, value)| vec![dim(format!("{name:<14}")), plain(clean(&value))]));
            }
            "/new" => {
                agent.clear();
                self.size = 0;
                self.notice("A new conversation.");
            }
            _ => self.error(&format!("There's no command {name}. Type / to see them all.")),
        }
    }

    async fn chosen(&mut self, choice: Choice) {
        let mut config = self.config.clone();
        let message = match choice {
            Choice::Model(model) => {
                let mut options = vec![("Default".to_string(), "Let the model decide".to_string(), Choice::Effort(model.clone(), None))];
                for name in ["none", "low", "medium", "high"] {
                    options.push((name.into(), String::new(), Choice::Effort(model.clone(), parse_effort(name).ok())));
                }
                let at = options.iter().position(|o| matches!(&o.2, Choice::Effort(_, effort) if *effort == config.effort)).unwrap_or(0);
                self.popup = Some(Popup::Menu(Menu { title: "How much should it think?".into(), options, at }));
                return;
            }
            Choice::Effort(model, effort) => {
                if let Err(e) = save_model(&self.home, &model, effort) {
                    self.error(&format!("{e:#}"));
                }
                (config.model, config.effort) = (Some(model), effort);
                None
            }
            Choice::Permissions(sandbox, approval) => {
                (config.sandbox, config.approval) = (sandbox, approval);
                Some(format!("The sandbox is now {sandbox}, and Nova asks {}.", if approval == Approval::Never { "never" } else { "when it needs more" }))
            }
        };
        let Some(agent) = self.agent.as_mut() else { return };
        match agent.set_config(config.clone()).await {
            Ok(()) => {
                self.config = config;
                self.notice(&message.unwrap_or_else(|| format!("Now using {}.", self.model())));
            }
            Err(e) => self.error(&format!("{e:#}")),
        }
    }

    fn draw(&mut self) -> Result<()> {
        let (columns, rows) = Screen::size();
        let mut live: Vec<Line> = Vec::new();
        if !self.partial.trim().is_empty() {
            if !self.answering {
                live.push(vec![]);
            }
            live.extend(wrap(vec![plain(clean(&self.partial))], columns - 1, 0));
        }
        if let Some(Popup::Ask { menu, .. }) = &self.popup {
            live.extend(menu.draw(rows));
            let last = live.len() - 1;
            return Ok(self.screen.draw(&mut self.done, live, (last, 0))?);
        }
        if let Some(work) = &self.work {
            let time = work.since.elapsed();
            let frame = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"][(time.as_millis() / 100 % 10) as usize];
            let doing = self.doing.clone().unwrap_or_else(|| if self.thinking.is_empty() { "Working".into() } else { "Thinking".into() });
            live.push(vec![]);
            live.push(cut(vec![frame.to_string().with(BLUE), plain(format!(" {}", clean(&doing))), dim(format!("  {} · Esc to stop", clock(time)))], columns - 1));
            if self.doing.is_none()
                && let Some(thought) = self.thinking.lines().rfind(|l| !l.trim().is_empty())
            {
                live.push(cut(vec![dim(format!("  {}", clean(thought)))], columns - 1));
            }
        }
        live.extend(self.queue.iter().map(|text| cut(vec![dim(format!("  Next: {}", clean(text).replace('\n', " ")))], columns - 1)));
        if let Some(Popup::Menu(menu)) = &self.popup {
            live.extend(menu.draw(rows));
            let last = live.len() - 1;
            return Ok(self.screen.draw(&mut self.done, live, (last, 0))?);
        }
        live.push(vec![]);
        live.push(vec![dim("─".repeat(columns - 1))]);
        let (lines, cursor) = self.composer.draw(columns, (rows / 3).max(3), "What should Nova do? / for commands");
        let cursor = (live.len() + cursor.0, cursor.1);
        live.extend(lines);
        live.push(vec![dim("─".repeat(columns - 1))]);
        let commands = self.commands();
        if commands.is_empty() {
            let tokens = if self.size > 0 { format!(" · {} tokens", count(self.size)) } else { String::new() };
            live.push(cut(vec![dim(format!("  {} · {} · {}{tokens}", self.model(), self.config.sandbox, short(&self.config.cwd)))], columns - 1));
        }
        for (i, (name, about)) in commands.iter().enumerate() {
            let name = format!("  {name:<14}");
            live.push(vec![if i == self.command.min(commands.len() - 1) { name.with(BLUE) } else { plain(name) }, dim(*about)]);
        }
        Ok(self.screen.draw(&mut self.done, live, cursor)?)
    }
}

/// A folder, with ~ for the person's own.
fn short(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    clean(&match path.strip_prefix(&home) {
        Ok(rest) if home != Path::new("") => Path::new("~").join(rest).display().to_string(),
        _ => path.display().to_string(),
    })
}

fn count(tokens: u64) -> String {
    if tokens < 1000 { tokens.to_string() } else { format!("{:.1}K", tokens as f64 / 1000.0) }
}

fn clock(time: Duration) -> String {
    let seconds = time.as_secs();
    if seconds < 60 { format!("{seconds}s") } else { format!("{}m {:02}s", seconds / 60, seconds % 60) }
}

fn ago(time: SystemTime) -> String {
    let minutes = time.elapsed().unwrap_or_default().as_secs() / 60;
    match minutes {
        0 => "just now".into(),
        1..60 => format!("{minutes}m ago"),
        60..1440 => format!("{}h ago", minutes / 60),
        _ => format!("{}d ago", minutes / 1440),
    }
}
