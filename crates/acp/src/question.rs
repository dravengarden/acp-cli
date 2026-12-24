//! Permissions, forms and logins as questions, and answers as responses.

use std::fmt::Write as _;
use std::path::Path;

use acp_cli_core::credentials::Secret;
use acp_cli_core::model::{
    Answer, Choice, ChoiceKind, Field, FieldKind, FieldOption, FieldValue, Question, QuestionId, TextFormat,
};
use agent_client_protocol::v2::schema;
use serde_json::Value;

use crate::mapper::changes;

const OPEN: &str = "open";
const COPY: &str = "copy";
pub const SKIP: &str = "skip";
const TOKEN: &str = "token";

pub fn permission(id: QuestionId, request: &schema::RequestPermissionRequest, cwd: &str) -> Question {
    let mut detail: Vec<String> = request.description.iter().cloned().collect();
    match &request.subject {
        Some(schema::RequestPermissionSubject::Command(c)) => {
            detail.push(c.command.clone());
            if c.cwd.0 != Path::new(cwd) {
                detail.push(format!("in {}", c.cwd.0.display()));
            }
        }
        Some(schema::RequestPermissionSubject::ToolCall(t)) => {
            detail.extend(arguments(&t.tool_call, &request.title, cwd));
        }
        _ => {}
    }
    let choice = |o: &schema::PermissionOption| Choice {
        id: o.option_id.0.to_string(),
        label: o.name.clone(),
        kind: match o.kind {
            schema::PermissionOptionKind::AllowOnce => ChoiceKind::Allow,
            schema::PermissionOptionKind::AllowAlways => ChoiceKind::AllowAlways,
            schema::PermissionOptionKind::RejectOnce => ChoiceKind::Reject,
            schema::PermissionOptionKind::RejectAlways => ChoiceKind::RejectAlways,
            _ => ChoiceKind::Other,
        },
    };
    Question {
        id,
        title: request.title.clone(),
        detail: (!detail.is_empty()).then(|| detail.join("\n")),
        choices: request.options.iter().map(choice).collect(),
        fields: Vec::new(),
        link: None,
    }
}

/// What exactly the call would do. The user must not have to trust a title.
fn arguments(call: &schema::ToolCallUpdate, title: &str, cwd: &str) -> Option<String> {
    let input = call.raw_input.value();
    // The changes themselves are in the transcript, above the question.
    let files: String = call.content.value().into_iter().flatten().fold(String::new(), |all, part| match part {
        schema::ToolCallContent::Diff(diff) => all + &changes(diff, cwd),
        _ => all,
    });
    if !files.is_empty() {
        return Some(files.trim_end().to_owned());
    }
    match input {
        Some(Value::Object(input)) if !input.is_empty() => match input.get("command") {
            Some(Value::String(command)) => {
                let mut text = command.clone();
                // Something like a switch for the sandbox can matter as much as the command.
                for (name, value) in input.iter().filter(|(name, value)| *name != "command" && !value.is_null()) {
                    let _ = match value {
                        Value::String(place) if name == "cwd" && place == cwd => Ok(()),
                        Value::String(value) => write!(text, "\n{name}: {value}"),
                        value => write!(text, "\n{name}: {value}"),
                    };
                }
                Some(text)
            }
            _ => serde_json::to_string_pretty(input).ok(),
        },
        Some(Value::Null | Value::Object(_)) | None => call.title.value().filter(|t| *t != title).cloned(),
        Some(other) => Some(other.to_string()),
    }
}

#[must_use]
pub fn permission_response(answer: &Answer) -> schema::RequestPermissionResponse {
    let outcome = match answer {
        Answer::Choice(id) => {
            schema::RequestPermissionOutcome::Selected(schema::SelectedPermissionOutcome::new(id.as_str()))
        }
        _ => schema::CancelledPermissionOutcome::new().into(),
    };
    schema::RequestPermissionResponse::new(outcome)
}

/// `None` if it asks for something this client cannot show.
pub fn elicitation(id: QuestionId, request: &schema::CreateElicitationRequest) -> Option<Question> {
    let choice = |id: &str, label: &str, kind| Choice { id: id.into(), label: label.into(), kind };
    let mut question = Question {
        id,
        title: request.message.clone(),
        detail: None,
        choices: Vec::new(),
        fields: Vec::new(),
        link: None,
    };
    match &request.mode {
        schema::ElicitationMode::Form(form) => {
            question.fields = fields(&form.requested_schema)?;
            question.detail.clone_from(&form.requested_schema.description);
            if question.fields.is_empty() {
                question.choices = vec![choice("yes", "Yes", ChoiceKind::Allow)];
            }
        }
        schema::ElicitationMode::Url(url) => {
            question.detail = Some(url.url.clone());
            question.link = Some(url.url.clone());
            question.choices = vec![
                choice(OPEN, "Open it in the browser", ChoiceKind::Open),
                choice(COPY, "Copy the address", ChoiceKind::Copy),
            ];
        }
        _ => return None,
    }
    Some(question)
}

/// The session that an elicitation belongs to, or `None` if it belongs to a request such as a login.
#[must_use]
pub fn elicitation_session(request: &schema::CreateElicitationRequest) -> Option<&schema::SessionId> {
    let scope = match &request.mode {
        schema::ElicitationMode::Form(f) => &f.scope,
        schema::ElicitationMode::Url(u) => &u.scope,
        schema::ElicitationMode::Other(o) => &o.scope,
        _ => return None,
    };
    match scope {
        schema::ElicitationScope::Session(s) => Some(&s.session_id),
        _ => None,
    }
}

fn fields(form: &schema::ElicitationSchema) -> Option<Vec<Field>> {
    let mut fields: Vec<Field> = Vec::new();
    for (id, property) in &form.properties {
        let required = form.required.as_ref().is_some_and(|r| r.contains(id));
        if is_own_words(property)
            && !required
            && let Some(before) = fields.last_mut()
            && before.other.is_none()
            && !matches!(before.kind, FieldKind::Text { .. })
        {
            before.other = Some(id.clone());
            continue;
        }
        let (title, detail, kind) = field(property)?;
        let label = title.clone().unwrap_or_else(|| id.clone());
        fields.push(Field { id: id.clone(), label, detail: detail.clone(), required, kind, other: None });
    }
    Some(fields)
}

/// Agents add a text field after a choice, for an answer that is not among the options. The protocol has no word for that,
/// so they mark it each in their own way.
fn is_own_words(property: &schema::ElicitationPropertySchema) -> bool {
    let schema::ElicitationPropertySchema::String(text) = property else { return false };
    if text.enum_values.is_some() || text.one_of.is_some() {
        return false;
    }
    let Some(meta) = &text.meta else { return false };
    let at = |path: &[&str]| path.iter().skip(1).fold(meta.get(path[0]), |v, key| v?.get(key));
    at(&["_askUserQuestionCustomAnswer"]).is_some()
        || at(&["jetbrains", "air", "customAnswer"]).is_some()
        || at(&["codex", "role"]).and_then(Value::as_str) == Some("user_note")
}

type Parts<'a> = (&'a Option<String>, &'a Option<String>, FieldKind);

fn field(property: &schema::ElicitationPropertySchema) -> Option<Parts<'_>> {
    use schema::ElicitationPropertySchema as P;

    let plain = |v: &String| FieldOption { id: v.clone(), label: v.clone(), detail: None };
    let titled = |o: &schema::EnumOption| FieldOption {
        id: o.value.clone(),
        label: o.title.clone(),
        detail: o.description.clone(),
    };
    let number = |n: Option<String>, format| FieldKind::Text { default: n.unwrap_or_default(), format };
    Some(match property {
        P::String(s) => {
            let options = match (&s.one_of, &s.enum_values) {
                (Some(options), _) => Some(options.iter().map(titled).collect()),
                (None, Some(values)) => Some(values.iter().map(plain).collect()),
                (None, None) => None,
            };
            let kind = match options {
                Some(options) => FieldKind::One { options, default: s.default.clone() },
                None => FieldKind::Text {
                    default: s.default.clone().unwrap_or_default(),
                    format: TextFormat::Any { least: s.min_length.map_or(0, size), most: s.max_length.map(size) },
                },
            };
            (&s.title, &s.description, kind)
        }
        P::Number(n) => (&n.title, &n.description, number(n.default.map(|d| d.to_string()), TextFormat::Number)),
        P::Integer(n) => {
            let format = TextFormat::Integer { least: n.minimum, most: n.maximum };
            (&n.title, &n.description, number(n.default.map(|d| d.to_string()), format))
        }
        P::Boolean(b) => {
            let option = |id: &str, label: &str| FieldOption { id: id.into(), label: label.into(), detail: None };
            let options = vec![option("true", "Yes"), option("false", "No")];
            (&b.title, &b.description, FieldKind::One { options, default: b.default.map(|d| d.to_string()) })
        }
        P::Array(a) => {
            let options = match &a.items {
                schema::MultiSelectItems::String(s) => s.values.iter().map(plain).collect(),
                schema::MultiSelectItems::Titled(t) => t.options.iter().map(titled).collect(),
                _ => return None,
            };
            let count = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
            let kind = FieldKind::Many {
                options,
                default: a.default.clone().unwrap_or_default(),
                least: a.min_items.map_or(0, count),
                most: a.max_items.map(count),
            };
            (&a.title, &a.description, kind)
        }
        _ => return None,
    })
}

fn size(n: u32) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

pub fn elicitation_response(
    request: &schema::CreateElicitationRequest,
    answer: Answer,
) -> schema::CreateElicitationResponse {
    let action = match answer {
        Answer::Choice(_) => schema::ElicitationAction::Accept(schema::ElicitationAcceptAction::new()),
        Answer::Form(values) => {
            let schema::ElicitationMode::Form(form) = &request.mode else {
                return schema::CreateElicitationResponse::new(schema::ElicitationAction::Cancel);
            };
            let typed = |(id, value): (String, FieldValue)| {
                let value = typed(form.requested_schema.properties.get(&id)?, value)?;
                Some((id, value))
            };
            let mut action = schema::ElicitationAcceptAction::new();
            action.content = Some(values.into_iter().filter_map(typed).collect());
            schema::ElicitationAction::Accept(action)
        }
        Answer::Declined => schema::ElicitationAction::Decline,
        Answer::Cancelled => schema::ElicitationAction::Cancel,
    };
    schema::CreateElicitationResponse::new(action)
}

/// The value in the type that the form asks for.
fn typed(property: &schema::ElicitationPropertySchema, value: FieldValue) -> Option<schema::ElicitationContentValue> {
    use schema::ElicitationContentValue as V;
    use schema::ElicitationPropertySchema as P;

    let text = match value {
        FieldValue::Many(values) => return Some(V::StringArray(values)),
        FieldValue::Text(text) | FieldValue::One(text) => text,
    };
    match property {
        P::Boolean(_) => Some(V::Boolean(text == "true")),
        P::Integer(_) => text.trim().parse().ok().map(V::Integer),
        P::Number(_) => text.trim().parse().ok().map(V::Number),
        _ => Some(V::String(text)),
    }
}

pub fn login(
    id: QuestionId,
    server: &str,
    methods: &[schema::AuthMethod],
    failure: Option<&str>,
    skip: bool,
) -> Question {
    let mut choices = Vec::new();
    for method in methods {
        let (id, name, detail) = match method {
            schema::AuthMethod::Agent(m) => (&m.method_id, &m.name, &m.description),
            schema::AuthMethod::Terminal(m) => (&m.method_id, &m.name, &m.description),
            _ => continue,
        };
        let label = detail.as_ref().map_or_else(|| name.clone(), |d| format!("{name} · {}", d.trim()));
        choices.push(Choice { id: format!("method:{}", id.0), label, kind: ChoiceKind::Other });
    }
    if skip {
        choices.push(Choice { id: SKIP.into(), label: "Go on without".into(), kind: ChoiceKind::Other });
    }
    Question {
        id,
        title: format!("Log in to {server}"),
        detail: failure.map(str::to_owned),
        choices,
        fields: Vec::new(),
        link: None,
    }
}

/// Ask for the token of a remote server.
pub fn token(id: QuestionId, server: &str, failure: Option<String>) -> Question {
    let field = Field {
        id: TOKEN.into(),
        label: "Token".into(),
        detail: None,
        required: true,
        kind: FieldKind::Text { default: String::new(), format: TextFormat::Secret },
        other: None,
    };
    let title = format!("Log in to {server}");
    Question { id, title, detail: failure, choices: Vec::new(), fields: vec![field], link: None }
}

/// `None` if there is none, or it cannot be one.
pub fn typed_token(answer: Answer) -> Option<Secret> {
    let Answer::Form(values) = answer else { return None };
    values.into_iter().find_map(|(id, value)| match value {
        FieldValue::Text(text) if id == TOKEN => Secret::new(&text).ok(),
        _ => None,
    })
}

/// The method that a choice of [`login`] stands for.
#[must_use]
pub fn method<'a>(methods: &'a [schema::AuthMethod], choice: &str) -> Option<&'a schema::AuthMethod> {
    let wanted = choice.strip_prefix("method:")?;
    methods.iter().find(|m| match m {
        schema::AuthMethod::Agent(m) => *m.method_id.0 == *wanted,
        schema::AuthMethod::Terminal(m) => *m.method_id.0 == *wanted,
        _ => false,
    })
}
