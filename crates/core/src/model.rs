//! What a session consists of.

use serde::{Deserialize, Serialize};

macro_rules! ids {
    ($($(#[$doc:meta])* $name:ident),+ $(,)?) => {$(
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub struct $name(pub String);

        impl From<&str> for $name {
            fn from(id: &str) -> Self {
                Self(id.to_owned())
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }
    )+};
}

ids! {
    /// A session, unique within its server.
    SessionId,
    /// An entry of a transcript, unique within its session.
    ItemId,
    /// A question the server waits for.
    QuestionId,
    /// One submission of a prompt. It stays the same when the prompt is sent again.
    SubmissionId,
}

/// An entry of a transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Item {
    User { text: String },
    Assistant { text: String },
    Thought { text: String },
    Tool(ToolCall),
    Notice { level: Level, text: String },
}

impl Item {
    /// Roughly the memory the entry needs.
    #[must_use]
    pub fn bytes(&self) -> usize {
        64 + match self {
            Self::User { text } | Self::Assistant { text } | Self::Thought { text } | Self::Notice { text, .. } => {
                text.len()
            }
            Self::Tool(call) => call.title.len() + call.content.iter().map(ToolContent::bytes).sum::<usize>(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    Thought,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub title: String,
    pub kind: ToolKind,
    pub status: ToolStatus,
    pub content: Vec<ToolContent>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    #[default]
    Other,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    #[default]
    Pending,
    Running,
    Paused,
    Done,
    Failed,
    Cancelled,
}

impl ToolStatus {
    #[must_use]
    pub fn is_final(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolContent {
    /// Markdown.
    Text { text: String },
    /// Output of a command, as it is. In a state it may contain what [`crate::text::append_output`] leaves in it.
    Output {
        /// Names the command, so that its output can arrive on its own. When a call gets new content without a text for a
        /// command it already had, the text stays.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal: Option<String>,
        text: String,
        /// How the command ended, if that is worth knowing, such as `exit code 1`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end: Option<String>,
    },
    /// A changed file. No `old` means that it is new.
    Diff { path: String, old: Option<String>, new: String },
    /// Changed files as a patch in the format of Git.
    Patch { text: String },
}

impl ToolContent {
    #[must_use]
    pub fn output(text: impl Into<String>) -> Self {
        Self::Output { terminal: None, text: text.into(), end: None }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Text { text } | Self::Output { text, .. } | Self::Patch { text } => text.len(),
            Self::Diff { path, old, new } => path.len() + old.as_ref().map_or(0, String::len) + new.len(),
        }
    }
}

/// A picture that goes with a prompt.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    /// Such as `image/png`.
    pub media: String,
    /// In base64.
    pub data: String,
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Image({}, {} bytes)", self.media, self.data.len() / 4 * 3)
    }
}

/// A place in a session that the server has a name for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub id: String,
    /// It is next to this entry.
    pub item: ItemId,
    /// It is behind the entry and not before it.
    pub after: bool,
    /// The session can go back to it.
    pub rewind: bool,
}

/// Something only the user can decide.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub id: QuestionId,
    pub title: String,
    /// What exactly is asked for, such as the full command.
    pub detail: Option<String>,
    pub choices: Vec<Choice>,
    /// Asked one after the other instead of the choices.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<Field>,
    /// The address that a choice of the kind [`ChoiceKind::Open`] or [`ChoiceKind::Copy`] is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// One value of a form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    pub id: String,
    pub label: String,
    pub detail: Option<String>,
    pub required: bool,
    pub kind: FieldKind,
    /// Another field, for an answer in the user's own words instead of one of the options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FieldKind {
    Text { default: String, format: TextFormat },
    One { options: Vec<FieldOption>, default: Option<String> },
    Many { options: Vec<FieldOption>, default: Vec<String>, least: usize, most: Option<usize> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextFormat {
    /// Any text of so many characters.
    Any {
        least: usize,
        most: Option<usize>,
    },
    /// Any text, which must not be readable while it is written.
    Secret,
    Number,
    Integer {
        least: Option<i64>,
        most: Option<i64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldOption {
    pub id: String,
    pub label: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldValue {
    Text(String),
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub kind: ChoiceKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChoiceKind {
    Allow,
    AllowAlways,
    Reject,
    RejectAlways,
    /// Open the link of the question.
    Open,
    /// Copy the link of the question.
    Copy,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Choice(String),
    /// The values by the names of their fields. A field without an answer is missing.
    Form(Vec<(String, FieldValue)>),
    /// No answer, but the work may go on.
    Declined,
    /// No answer, and the work stops.
    Cancelled,
}

/// What a session is doing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Activity {
    #[default]
    Unknown,
    Idle {
        stop: Option<Stop>,
    },
    Running,
    /// It waits for an answer.
    Waiting,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stop {
    Done,
    Cancelled,
    /// The server ended the work for the given reason.
    Failed(String),
}

/// The connection to the server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Link {
    #[default]
    Connecting,
    Ready,
    Reconnecting {
        attempt: u32,
    },
    NeedsLogin,
    /// The server does not speak a version we do.
    Incompatible {
        reason: String,
    },
    Failed {
        reason: String,
    },
}

/// What the server offers beyond prompts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[expect(clippy::struct_excessive_bools, reason = "each is offered or not, whatever the others are")]
pub struct Capabilities {
    /// The server states that it recognizes a prompt that is sent again, also after a lost connection.
    pub keeps_submissions: bool,
    /// The server runs on this machine and its work ends with the connection.
    #[serde(default)]
    pub local: bool,
    /// There is a way to log in.
    #[serde(default)]
    pub login: bool,
    /// Prompts may have images.
    #[serde(default)]
    pub images: bool,
    /// The user can change the titles of sessions.
    #[serde(default)]
    pub rename: bool,
    /// The user can delete sessions.
    #[serde(default)]
    pub delete: bool,
    /// A session can go on as two.
    #[serde(default)]
    pub fork: bool,
}

/// An earlier session that can be opened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEntry {
    pub id: SessionId,
    pub title: Option<String>,
    pub cwd: String,
    /// Seconds since 1970.
    pub updated: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub name: String,
    pub description: String,
}

/// A setting of the session, such as the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setting {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub role: SettingRole,
    pub value: String,
    pub values: Vec<SettingValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingValue {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// What a setting is about, as far as an interface treats it differently.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingRole {
    Model,
    Effort,
    Mode,
    #[default]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub text: String,
    pub status: ToolStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub used: u64,
    pub size: u64,
}
