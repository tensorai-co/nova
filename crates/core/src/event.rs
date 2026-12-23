//! What happens while Nova works. The JSON names are the ones `codex exec --json` uses.
use serde::Serialize;
use tokio::sync::{mpsc, oneshot};

pub type Events = mpsc::UnboundedSender<Event>;

#[derive(Debug, Serialize)]
#[serde(tag = "type")]
pub enum Event {
    #[serde(rename = "thread.started")]
    ThreadStarted { thread_id: String },
    #[serde(rename = "turn.started")]
    TurnStarted {},
    #[serde(rename = "item.started")]
    ItemStarted { item: Item },
    #[serde(rename = "item.completed")]
    ItemCompleted { item: Item },
    #[serde(rename = "turn.completed")]
    TurnCompleted { usage: Usage },
    #[serde(rename = "turn.failed")]
    TurnFailed { error: Message },
    // The rest are for the screen, and aren't printed as JSON.
    /// A few letters of the answer.
    #[serde(skip)]
    Text(String),
    /// A few letters of the model's thinking.
    #[serde(skip)]
    Thinking(String),
    /// The model started to write a call to this tool. Long changes take a while.
    #[serde(skip)]
    Writing(String),
    /// Something the person should know, such as a retry.
    #[serde(skip)]
    Notice(String),
    /// Nova waits for an answer before it carries on.
    #[serde(skip)]
    Ask { question: Question, reply: oneshot::Sender<Approve> },
}

#[derive(Clone, Debug, Serialize)]
pub struct Message {
    pub message: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_output_tokens: u64,
}

impl std::ops::AddAssign for Usage {
    fn add_assign(&mut self, other: Self) {
        self.input_tokens += other.input_tokens;
        self.cached_input_tokens += other.cached_input_tokens;
        self.output_tokens += other.output_tokens;
        self.reasoning_output_tokens += other.reasoning_output_tokens;
    }
}

/// One thing the model said or did.
#[derive(Clone, Debug, Serialize)]
pub struct Item {
    pub id: String,
    #[serde(flatten)]
    pub detail: Detail,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Detail {
    AgentMessage { text: String },
    Reasoning { text: String },
    CommandExecution { command: String, aggregated_output: String, exit_code: Option<i32>, status: Status },
    FileChange {
        changes: Vec<Change>,
        status: Status,
        /// The patch, to show on the screen.
        #[serde(skip)]
        patch: String,
        /// Why it failed.
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    WebSearch { query: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    InProgress,
    Completed,
    Failed,
    Declined,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Change {
    pub path: String,
    pub kind: ChangeKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Add,
    Delete,
    Update,
}

/// Something that needs a yes, because the sandbox doesn't allow it.
#[derive(Clone, Debug)]
pub struct Question {
    /// The whole command or patch.
    pub what: String,
    /// The model's reason.
    pub why: Option<String>,
    pub is_command: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approve {
    Once,
    /// The same thing again, until Nova closes.
    Session,
    No,
}
