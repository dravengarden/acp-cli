//! The backend with an agent in a process of its own.

use acp_cli_acp::{Agent, Place, Start};
use acp_cli_core::backend::Backend;
use acp_cli_core::model::{
    Activity, Answer, FieldKind, FieldValue, Image, Item, Link, SessionEntry, Stop, ToolCall, ToolContent, ToolKind,
    ToolStatus,
};
use acp_cli_core::state::{Client, Delivery, Session};

use crate::support::{Bench, home, items, session, stopped, texts};

fn calls(s: &Session) -> Vec<ToolCall> {
    items(s).into_iter().filter_map(|i| if let Item::Tool(call) = i { Some(call) } else { None }).collect()
}

#[tokio::test]
async fn a_turn_is_shown_and_can_be_resumed() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    assert_eq!((b.client.server(), b.client.account()), ("scripted", Some("me@example.com")));
    b.turn("hello").await;
    let wanted = ["user: hello", "thought: Hm.", "You said **hello**."];
    assert_eq!(texts(session(&b.client)), wanted);
    assert_eq!(session(&b.client).commands[0].name, "review");
    let id = session(&b.client).id.clone();
    drop(b);

    let mut b = Bench::start(home.path(), Start::Find(id.clone()), &[]);
    b.ready().await;
    assert_eq!(texts(session(&b.client)), wanted);
    assert_eq!(session(&b.client).title.as_deref(), Some(format!("Title of {id}").as_str()));
}

#[tokio::test]
async fn a_command_waits_for_permission_and_shows_its_output() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    b.prompt("run").await;
    b.until("a question", |c| c.question().is_some()).await;
    let question = b.client.question().unwrap().1;
    assert_eq!(
        (question.title.as_str(), question.detail.as_deref()),
        ("Run it?", Some("make all\ncwd: /elsewhere\nsandbox: false"))
    );
    b.answer(Answer::Choice("yes".into())).await;
    b.until("the end", |c| stopped(c).is_some()).await;
    let calls = calls(session(&b.client));
    assert!(matches!(&calls[0].content[0], ToolContent::Patch { text } if text.contains("+new")));
    assert_eq!((calls[1].kind, calls[1].status), (ToolKind::Execute, ToolStatus::Failed));
    let ToolContent::Output { text, end, .. } = &calls[1].content[0] else { panic!("{calls:?}") };
    assert_eq!((text.as_str(), end.as_deref()), ("early 你 late\n", Some("exit code 2")));
    assert!(texts(session(&b.client)).iter().any(|t| t.contains("\"optionId\":\"yes\"")));
}

#[tokio::test]
async fn stopping_answers_what_the_agent_waits_for() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    b.prompt("run").await;
    b.until("a question", |c| c.question().is_some()).await;
    let request = b.client.cancel();
    b.send(request).await;
    b.until("the end", |c| stopped(c).is_some()).await;
    assert!(b.client.question().is_none());
    assert!(texts(session(&b.client)).iter().any(|t| t.contains("cancelled")));

    b.prompt("wait").await;
    b.until("work", |c| session(c).activity == Activity::Running).await;
    let request = b.client.cancel();
    b.send(request).await;
    b.until("the end", |c| stopped(c) == Some(&Stop::Cancelled)).await;
}

#[tokio::test]
async fn a_form_is_answered_in_the_types_it_asks_for() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    b.prompt("form").await;
    b.until("a question", |c| c.question().is_some()).await;
    let fields = &b.client.question().unwrap().1.fields;
    assert_eq!(fields.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["color", "sizes", "count", "sure"]);
    assert_eq!(fields[0].other.as_deref(), Some("color_other"));
    assert!(matches!(&fields[0].kind, FieldKind::One { options, .. } if options[0].label == "Red"));
    let values = vec![
        ("color_other".into(), FieldValue::Text("green".into())),
        ("sizes".into(), FieldValue::Many(vec!["s".into(), "l".into()])),
        ("count".into(), FieldValue::Text("3".into())),
        ("sure".into(), FieldValue::One("true".into())),
    ];
    b.answer(Answer::Form(values)).await;
    b.until("the end", |c| stopped(c).is_some()).await;
    let texts = texts(session(&b.client));
    let answer = texts.iter().find(|t| t.contains("accept")).unwrap();
    for part in ["\"color_other\":\"green\"", "\"sizes\":[\"s\",\"l\"]", "\"count\":3", "\"sure\":true"] {
        assert!(answer.contains(part), "{part} in {answer}");
    }
    b.prompt("link").await;
    b.until("a question", |c| c.question().is_some()).await;
    assert_eq!(b.client.question().unwrap().1.link.as_deref(), Some("https://example.com/allow?code=1"));
    b.answer(Answer::Declined).await;
    b.until("the refusal", |c| texts_have(c, "decline")).await;
}

fn texts_have(c: &Client, text: &str) -> bool {
    texts(session(c)).iter().any(|t| t.contains(text))
}

#[tokio::test]
async fn a_question_can_be_taken_back() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    b.turn("withdraw").await;
    assert!(b.client.question().is_none());
    assert!(texts_have(&b.client, "-32800"), "{:?}", texts(session(&b.client)));
}

#[tokio::test]
async fn what_is_not_known_does_no_harm() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    b.turn("odd").await;
    assert!(texts_have(&b.client, "Still here") && texts_have(&b.client, "tool: Odd"));
}

#[tokio::test]
async fn a_child_has_its_own_transcript() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    b.turn("child").await;
    let child = &b.client.children()[0];
    assert_eq!((child.title.as_deref(), texts(child)), (Some("Look around"), vec!["I am the child".into()]));
    assert!(!child.is_busy() && !texts_have(&b.client, "I am the child"));
    assert!(matches!(&calls(session(&b.client))[0].content[0], ToolContent::Text { text } if text == "↳ Look around"));
}

#[tokio::test]
async fn a_crash_leaves_the_prompt_open_and_the_session_comes_back() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    b.turn("hello").await;
    let id = session(&b.client).id.clone();
    let request = b.client.rename(&id, "Renamed");
    b.send(request).await;
    let renamed = |c: &Client| session(c).title.as_deref() == Some("Renamed");
    b.until("the title", renamed).await;
    b.prompt("crash").await;
    b.until("the failure", |c| matches!(c.link(), Link::Failed { .. })).await;
    let Link::Failed { reason } = b.client.link() else { unreachable!() };
    assert!(reason.contains("the disk is on fire"), "{reason}");
    assert_eq!(b.client.outbox()[0].delivery, Delivery::Unknown);
    assert!(texts_have(&b.client, "You said"), "it can still be read");
    b.send(b.client.reconnect()).await;
    b.ready().await;
    assert_eq!(b.client.outbox()[0].delivery, Delivery::Unknown, "only the user can decide");
    assert!(renamed(&b.client), "the agent does not repeat the title");
    let lost = b.client.outbox()[0].submission.clone();
    assert_eq!(texts(session(&b.client)).iter().filter(|t| *t == "You said **hello**.").count(), 1);
    b.prompt("again").await;
    b.until("the end", |c| texts_have(c, "**again**") && stopped(c).is_some()).await;
    assert_eq!(b.client.outbox()[0].submission, lost);
}

#[tokio::test]
async fn a_refused_prompt_says_why() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    b.prompt("refuse").await;
    b.until("the refusal", |c| c.outbox().iter().any(|o| o.delivery == Delivery::Refused("Too busy".into()))).await;
}

#[tokio::test]
async fn settings_change() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    let names: Vec<_> = session(&b.client).settings.iter().map(|s| s.id.clone()).collect();
    assert_eq!(names, ["model", "web"], "an unknown kind is left out");
    b.send(b.client.set("web", "true")).await;
    b.send(b.client.set("model", "deep")).await;
    b.until("the change", |c| session(c).settings[0].value == "deep").await;
    assert!(session(&b.client).transcript.is_empty(), "no error");
}

#[tokio::test]
async fn sessions_are_listed_and_opened() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    b.turn("first").await;
    let first = session(&b.client).id.clone();
    b.send(b.client.open_session(None)).await;
    b.until("another session", |c| c.is_ready() && session(c).id != first).await;
    b.turn("second").await;
    let request = b.client.list_sessions();
    b.send(request).await;
    b.until("the list", |c| c.sessions().is_some_and(|s| s.len() == 2)).await;
    let entry = b.client.sessions().unwrap().iter().find(|s| s.id == first).cloned().unwrap();
    assert_eq!(entry.updated, Some(1_798_080_217));
    b.send(b.client.open_session(Some(entry))).await;
    b.until("the first session", |c| c.is_ready() && session(c).id == first).await;
    assert!(texts_have(&b.client, "You said **first**."));
    drop(b);

    let mut b = Bench::start(home.path(), Start::Choose, &[]);
    b.until("the list", |c| c.sessions().is_some_and(|s| s.len() == 2)).await;
    assert!(b.client.session().is_none());
    let entry = b.client.sessions().unwrap()[0].clone();
    b.send(b.client.open_session(Some(entry.clone()))).await;
    b.ready().await;
    assert_eq!(session(&b.client).id, entry.id);
}

#[tokio::test]
async fn a_session_that_is_gone_is_reported() {
    let home = home();
    let entry = SessionEntry { id: "gone".into(), title: None, cwd: home.path().display().to_string(), updated: None };
    let mut b = Bench::start(home.path(), Start::Resume(entry), &[]);
    b.until("the failure", |c| matches!(c.link(), Link::Failed { reason } if reason.contains("not found"))).await;
    b.send(b.client.open_session(None)).await;
    b.ready().await;
}

#[tokio::test]
async fn a_login_comes_first() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &["--login"]);
    b.until("a question", |c| c.question().is_some()).await;
    assert_eq!(b.client.link(), &Link::NeedsLogin);
    assert_eq!(b.client.question().unwrap().1.choices[0].label, "Key · Use a key");
    // Without it no session can be created, and it asks again.
    b.answer(Answer::Choice("skip".into())).await;
    b.answer(Answer::Cancelled).await;
    b.until("nothing", |c| c.question().is_none() && c.link() == &Link::NeedsLogin).await;
    b.send(b.client.reconnect()).await;
    b.answer(Answer::Choice("method:key".into())).await;
    b.ready().await;
}

#[tokio::test]
async fn a_login_in_the_terminal_starts_the_agent_again() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &["--terminal-login"]);
    b.answer(Answer::Choice("method:tty".into())).await;
    while b.run.is_none() {
        b.step().await;
    }
    let run = |b: &mut Bench| {
        let command = b.run.take().unwrap();
        std::process::Command::new(&command[0]).args(&command[1..]).output().unwrap().status.success()
    };
    b.send(Some(b.client.ran(false))).await;
    b.until("the failure", |c| c.question().is_some_and(|(_, q)| q.detail.is_some())).await;
    assert!(run(&mut b));
    b.send(Some(b.client.ran(true))).await;
    b.ready().await;
    assert_eq!(b.client.account(), Some("me@example.com"));
}

#[tokio::test]
async fn a_failure_to_start_is_explained() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &["--v1"]);
    b.until("the failure", |c| matches!(c.link(), Link::Incompatible { .. })).await;
    let mut b = Bench::start(home.path(), Start::New, &["--silent-exit"]);
    b.until("the failure", |c| matches!(c.link(), Link::Failed { reason } if reason.contains("ended"))).await;
    let agent = Agent {
        name: "none".into(),
        place: Place::Program(vec!["/no/such/program".into()]),
        cwd: home.path().into(),
        start: Start::New,
        log: None,
    };
    let mut b = Bench { client: Client::default(), connection: agent.connect(), run: None };
    b.until("the failure", |c| matches!(c.link(), Link::Failed { reason } if reason.contains("No such file"))).await;
}

#[tokio::test]
async fn an_unfinished_history_is_marked() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    b.turn("hello").await;
    let id = session(&b.client).id.clone();
    let mut b = Bench::start(home.path(), Start::Find(id), &["--no-replay-end"]);
    b.ready().await;
    assert!(texts_have(&b.client, "did not say that this history is complete"));
}

#[tokio::test]
async fn an_image_goes_with_a_prompt() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    let request = b.client.prompt("look", vec![Image { media: "image/png".into(), data: "AAEC".into() }]);
    b.send(request).await;
    b.until("the end", |c| c.outbox().is_empty() && stopped(c).is_some()).await;
    assert_eq!(texts(session(&b.client)), ["user: look[image: image/png]", "I see \"image/png\" of 3 bytes"]);
}

#[tokio::test]
async fn sessions_are_renamed_and_deleted() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    b.turn("hello").await;
    let first = session(&b.client).id.clone();
    let request = b.client.rename(&first, " A better name ");
    b.send(request).await;
    b.until("the list", |c| c.sessions().is_some()).await;
    assert_eq!(b.client.sessions().unwrap()[0].title.as_deref(), Some("A better name"));
    assert_eq!(session(&b.client).title.as_deref(), Some("A better name"));
    let request = b.client.rename(&first, "bad");
    b.send(request).await;
    b.until("the list", |c| c.sessions().is_some()).await;
    assert_eq!(b.client.complaint(), Some("The title stays: This title is bad"));

    assert!(b.client.delete(&first).is_none(), "it is open");
    let request = b.client.open_session(None);
    b.send(request).await;
    b.until("another session", |c| c.is_ready() && session(c).id != first).await;
    let request = b.client.delete(&first);
    b.send(request).await;
    b.until("the list", |c| c.sessions().is_some()).await;
    assert!(b.client.sessions().unwrap().iter().all(|s| s.id != first) && b.client.complaint().is_none());
}

#[tokio::test]
async fn a_session_goes_on_as_two() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    b.turn("hello").await;
    let first = session(&b.client).id.clone();
    let request = b.client.fork();
    b.send(request).await;
    b.until("the copy", |c| c.is_ready() && session(c).id != first).await;
    let shared = ["user: hello", "thought: Hm.", "You said **hello**."];
    assert_eq!(texts(session(&b.client)), shared);
    b.turn("more").await;
    assert_eq!(texts(session(&b.client)).len(), 6);
    drop(b);
    let mut b = Bench::start(home.path(), Start::Find(first), &[]);
    b.ready().await;
    assert_eq!(texts(session(&b.client)), shared);
}

#[tokio::test]
async fn a_session_goes_back() {
    let home = home();
    let mut b = Bench::start(home.path(), Start::New, &[]);
    b.ready().await;
    for text in ["one", "two", "three"] {
        b.turn(text).await;
    }
    let rewinds = session(&b.client).rewinds();
    assert_eq!(rewinds.iter().map(|(_, text)| text.as_str()).collect::<Vec<_>>(), ["three", "two", "one"]);
    let request = b.client.rewind(&rewinds[1].0);
    b.send(request).await;
    b.until("the past", |c| session(c).transcript.len() == 3).await;
    assert_eq!(session(&b.client).rewinds(), rewinds[2..]);
    b.turn("four").await;
    // The agent has forgotten it, too.
    let request = b.client.rewind(&rewinds[0].0);
    b.send(request).await;
    b.until("a refusal", |c| c.complaint().is_some()).await;
    let id = session(&b.client).id.clone();
    drop(b);
    let mut b = Bench::start(home.path(), Start::Find(id), &[]);
    b.ready().await;
    let texts = texts(session(&b.client));
    assert!(texts.len() == 6 && texts[3] == "user: four", "{texts:?}");
    assert_eq!(session(&b.client).rewinds().len(), 2);
}
