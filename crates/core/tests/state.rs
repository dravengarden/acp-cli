//! The rules a user relies on: nothing is lost, sent twice, or shown for the wrong session.

use acp_cli_core::event::{Action, Envelope, Event, ToolPatch};
use acp_cli_core::model::{
    Activity, Answer, Capabilities, Choice, ChoiceKind, Item, Link, Question, Role, SessionId, Stop, SubmissionId,
    ToolStatus,
};
use acp_cli_core::record;
use acp_cli_core::state::{Client, Delivery, Session, Signal};

fn on(generation: u64, session: &str, event: Event) -> Envelope {
    Envelope { generation, session: Some(session.into()), event }
}
fn link(generation: u64, link: Link) -> Envelope {
    Envelope { generation, session: None, event: Event::Link { link } }
}
fn opened(parent: Option<&str>) -> Event {
    Event::Opened { title: None, cwd: "/work".into(), parent: parent.map(SessionId::from) }
}
fn say(id: &str, role: Role, text: &str) -> Event {
    Event::TextAppended { id: id.into(), role, text: text.into() }
}
fn ask(id: &str) -> Event {
    let choice = Choice { id: "yes".into(), label: "Yes".into(), kind: ChoiceKind::Allow };
    Event::Asked {
        question: Question { id: id.into(), title: "Run?".into(), detail: Some("ls".into()), choices: vec![choice] },
    }
}
fn running() -> Event {
    Event::Activity { activity: Activity::Running }
}
fn idle() -> Event {
    Event::Activity { activity: Activity::Idle { stop: Some(Stop::Done) } }
}
fn ready() -> Client {
    record::replay([link(1, Link::Connecting), on(1, "s", opened(None)), link(1, Link::Ready)])
}
fn texts(s: &Session) -> Vec<String> {
    (0..s.transcript.len())
        .map(|n| match s.transcript.get(n).unwrap().into_owned() {
            Item::User { text } => format!("user: {text}"),
            Item::Assistant { text } => text,
            other => format!("{other:?}"),
        })
        .collect()
}
fn submission(action: &Action) -> SubmissionId {
    let Action::Prompt { submission, .. } = action else { panic!("not a prompt") };
    submission.clone()
}

#[test]
fn a_prompt_leaves_the_outbox_when_it_is_inserted() {
    let mut c = ready();
    let request = c.prompt("hi").unwrap();
    assert_eq!(c.outbox()[0].delivery, Delivery::Sent);
    c.apply(on(1, "s", say("m1", Role::User, "hi")));
    assert_eq!(c.outbox()[0].delivery, Delivery::Visible);
    c.apply(on(1, "s", Event::PromptInserted { submission: submission(&request.action), message: "m1".into() }));
    assert!(c.outbox().is_empty());
    assert_eq!(texts(c.session().unwrap()), ["user: hi"]);
}

#[test]
fn a_lost_answer_is_never_repeated_silently() {
    let mut c = ready();
    let first = c.prompt("deploy").unwrap();
    c.apply(link(1, Link::Reconnecting { attempt: 1 }));
    assert_eq!(c.outbox()[0].delivery, Delivery::Unknown);
    assert!(c.prompt("more").is_none(), "nothing can be sent while disconnected");
    c.apply(link(2, Link::Ready));
    assert!(c.resend_safely().is_empty(), "the server did not say that this is safe");
    let again = c.resend(&submission(&first.action)).unwrap();
    assert_eq!(first.action, again.action, "it is the same submission");
    assert_eq!(again.generation, 2);
    assert!(c.resend(&submission(&first.action)).is_none(), "it is already under way");
}

#[test]
fn a_server_that_remembers_submissions_gets_them_again() {
    let mut c = ready();
    let hello = Event::Hello { server: "x".into(), capabilities: Capabilities { keeps_submissions: true } };
    c.apply(Envelope { generation: 1, session: None, event: hello });
    c.prompt("a").unwrap();
    c.apply(link(2, Link::Ready));
    assert_eq!(c.resend_safely().len(), 1);
    assert!(c.resend_safely().is_empty());
}

#[test]
fn a_refused_prompt_gives_its_text_back() {
    let mut c = ready();
    let id = submission(&c.prompt("text").unwrap().action);
    assert_eq!(c.discard(&id), None, "it may still arrive");
    c.apply(on(1, "s", Event::PromptRefused { submission: id.clone(), reason: "quota".into() }));
    assert_eq!(c.outbox()[0].delivery, Delivery::Refused("quota".into()));
    assert_eq!(c.discard(&id).as_deref(), Some("text"));
}

#[test]
fn events_of_an_earlier_connection_are_ignored() {
    let mut c = ready();
    c.apply(link(2, Link::Ready));
    c.apply(on(1, "s", say("late", Role::Assistant, "ghost")));
    c.apply(link(1, Link::Failed { reason: "old".into() }));
    assert_eq!(c.link(), &Link::Ready);
    assert!(c.session().unwrap().transcript.is_empty());
}

#[test]
fn history_replaces_the_view_only_when_complete() {
    let mut c = ready();
    c.apply(on(1, "s", say("a", Role::Assistant, "old")));
    c.apply(link(2, Link::Ready));
    c.apply(on(2, "s", Event::ReplayStarted));
    c.apply(on(2, "s", say("a", Role::Assistant, "old, complete")));
    assert_eq!(texts(c.session().unwrap()), ["old"]);
    assert!(!c.is_ready());
    c.apply(on(2, "s", Event::ReplayAborted));
    assert_eq!(texts(c.session().unwrap()), ["old"]);
    c.apply(on(2, "s", Event::ReplayStarted));
    c.apply(on(2, "s", say("a", Role::Assistant, "old, complete")));
    assert_eq!(c.apply(on(2, "s", idle())), None, "history is no news");
    c.apply(on(2, "s", Event::ReplayFinished));
    c.apply(on(2, "s", say("a", Role::Assistant, " and live")));
    assert_eq!(texts(c.session().unwrap()), ["old, complete and live"]);
    // A connection lost in the middle keeps the last complete view.
    c.apply(on(2, "s", Event::ReplayStarted));
    c.apply(link(3, Link::Ready));
    assert_eq!(texts(c.session().unwrap()), ["old, complete and live"]);
}

#[test]
fn children_do_not_mix_with_the_session() {
    let mut c = ready();
    c.apply(on(1, "child", opened(Some("s"))));
    c.apply(on(1, "child", say("m", Role::Assistant, "from the child")));
    c.apply(on(1, "s", say("m", Role::Assistant, "from the session")));
    c.apply(on(1, "stranger", say("m", Role::Assistant, "nobody")));
    assert_eq!(texts(c.session().unwrap()), ["from the session"]);
    assert_eq!(texts(&c.children()[0]), ["from the child"]);
    assert_eq!(c.apply(on(1, "child", ask("q"))), Some(Signal::Asked));
    let (asking, _) = c.question().unwrap();
    assert_eq!(asking.id, "child".into());
    let request = c.answer(&"q".into(), Answer::Choice("yes".into())).unwrap();
    assert_eq!(request.session, "child".into(), "the answer goes to the session that asked");
    c.apply(on(1, "child", running()));
    assert_eq!(c.apply(on(1, "child", idle())), None, "the user waits for the session, not for its child");
}

#[test]
fn a_question_is_answered_once_and_not_after_a_reconnect() {
    let mut c = ready();
    c.apply(on(1, "s", ask("q")));
    assert!(c.answer(&"q".into(), Answer::Cancelled).is_some());
    assert!(c.answer(&"q".into(), Answer::Choice("yes".into())).is_none());
    c.apply(on(1, "s", ask("r")));
    c.apply(link(2, Link::Ready));
    assert!(c.question().is_none());
}

#[test]
fn signals_tell_when_work_ends() {
    let mut c = ready();
    assert_eq!(c.apply(on(1, "s", idle())), None);
    assert!(c.cancel().is_none());
    c.apply(on(1, "s", running()));
    assert!(c.cancel().is_some());
    assert_eq!(c.apply(on(1, "s", idle())), Some(Signal::Finished));
}

#[test]
fn server_text_cannot_control_the_terminal() {
    let mut c = ready();
    let evil = "\u{1b}]52;c;eA==\u{7}\u{1b}[2Jok";
    c.apply(on(1, "s", say("m", Role::Assistant, evil)));
    let patch =
        ToolPatch { title: Some(format!("{evil}\nline")), status: Some(ToolStatus::Done), ..ToolPatch::default() };
    c.apply(on(1, "s", Event::Tool { id: "t".into(), patch }));
    c.apply(on(1, "s", Event::Title { title: Some(evil.into()) }));
    let s = c.session().unwrap();
    assert_eq!(texts(s)[0], "ok");
    let Item::Tool(call) = s.transcript.get(1).unwrap().into_owned() else { panic!() };
    assert_eq!(call.title, "ok line");
    assert_eq!(s.title.as_deref(), Some("ok"));
}
