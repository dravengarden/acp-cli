//! What goes between a backend and the state.

use serde::{Deserialize, Serialize};

use crate::model::{
    Activity, Answer, Capabilities, Command, ItemId, Level, Link, PlanStep, Question, QuestionId, Role, SessionId,
    Setting, SubmissionId, ToolContent, ToolKind, ToolStatus, Usage,
};

/// An event with its origin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    /// Counts connections. Events of an earlier connection are ignored.
    pub generation: u64,
    /// The session it belongs to, which may be a child of the open one. `None` is the connection itself.
    pub session: Option<SessionId>,
    pub event: Event,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    // The connection.
    Link {
        link: Link,
    },
    Hello {
        server: String,
        capabilities: Capabilities,
    },

    // A session.
    /// The session is open. A `parent` makes it a child, which is shown but takes no prompts.
    Opened {
        title: Option<String>,
        cwd: String,
        parent: Option<SessionId>,
    },
    /// The history follows. The old view stays until `ReplayFinished`.
    ReplayStarted,
    ReplayFinished,
    /// The history could not be completed. The old view stays.
    ReplayAborted,
    Title {
        title: Option<String>,
    },
    Activity {
        activity: Activity,
    },
    /// Add to a message, or start it.
    TextAppended {
        id: ItemId,
        role: Role,
        text: String,
    },
    /// Replace the whole text of a message, or start it.
    TextReplaced {
        id: ItemId,
        role: Role,
        text: String,
    },
    /// Change the given parts of a tool call, or start it.
    Tool {
        id: ItemId,
        patch: ToolPatch,
    },
    /// Add to the last output of a tool call.
    ToolOutput {
        id: ItemId,
        text: String,
    },
    Notice {
        id: ItemId,
        level: Level,
        text: String,
    },
    Asked {
        question: Question,
    },
    /// The question is settled, by us or by someone else.
    Settled {
        id: QuestionId,
    },
    Settings {
        settings: Vec<Setting>,
    },
    Commands {
        commands: Vec<Command>,
    },
    Plan {
        steps: Vec<PlanStep>,
    },
    Usage {
        usage: Usage,
    },
    /// The prompt is in the conversation, as the given message.
    PromptInserted {
        submission: SubmissionId,
        message: ItemId,
    },
    /// The prompt is certainly not in the conversation.
    PromptRefused {
        submission: SubmissionId,
        reason: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ToolKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ToolStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<ToolContent>>,
}

/// What the user wants from the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// The connection the user was looking at. A backend must refuse a request for an earlier one.
    pub generation: u64,
    pub session: SessionId,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Prompt {
        submission: SubmissionId,
        text: String,
    },
    /// Stop the current work and drop prompts that wait.
    Cancel,
    Answer {
        question: QuestionId,
        answer: Answer,
    },
    Set {
        setting: String,
        value: String,
    },
}
