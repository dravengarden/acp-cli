//! What goes between a backend and the state.

use serde::{Deserialize, Serialize};

use crate::model::{
    Activity, Answer, Capabilities, Command, Image, ItemId, Level, Link, PlanStep, Question, QuestionId, Role,
    SessionEntry, SessionId, Setting, SubmissionId, ToolContent, ToolKind, ToolStatus, Usage,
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
    /// Who the server says is logged in.
    Account {
        label: Option<String>,
    },
    /// Earlier sessions, newest first.
    Sessions {
        sessions: Vec<SessionEntry>,
    },
    /// The user has to work with this program in the terminal. [`Action::Ran`] tells that it ended.
    Run {
        command: Vec<String>,
        environment: Vec<(String, String)>,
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
    /// Add a part to a tool call.
    ToolContentAdded {
        id: ItemId,
        content: ToolContent,
    },
    /// Add to an output of a tool call: that of the given command, or else the last.
    ToolOutput {
        id: ItemId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal: Option<String>,
        text: String,
        /// The text is all of the output so far.
        #[serde(default)]
        whole: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end: Option<String>,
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
    /// There is a place in the session that has a name, or something about it has changed. What is missing stays.
    Checkpoint {
        id: String,
        /// The entry next to it, and whether it is behind that.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        place: Option<(ItemId, bool)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rewind: Option<bool>,
    },
    /// Everything after the checkpoint is no longer part of the session.
    Rewound {
        checkpoint: String,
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
    /// `None` for what belongs to the connection.
    pub session: Option<SessionId>,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Prompt {
        submission: SubmissionId,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<Image>,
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
    /// Send [`Event::Sessions`].
    ListSessions,
    /// Leave the open session and open another, or a new one.
    Open {
        session: Option<SessionEntry>,
    },
    /// Change the title of a session and send [`Event::Sessions`]. A failure is a notice without a session, as for the next.
    Rename {
        session: SessionId,
        title: String,
    },
    Delete {
        session: SessionId,
    },
    /// Copy the open session and open the copy.
    Fork,
    /// Go back to a checkpoint. [`Event::Rewound`] says when that is done.
    Rewind {
        checkpoint: String,
    },
    /// Try again after a failure.
    Reconnect,
    /// Ask how to log in.
    Login,
    /// The program of [`Event::Run`] ended.
    Ran {
        succeeded: bool,
    },
}
