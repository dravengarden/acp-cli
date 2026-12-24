//! A server behind an address, whose network fails.

use std::io::{self, BufRead as _, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_cli_acp::{Agent, Credentials, Place, Remote, Start, Token};
use acp_cli_core::credentials::Secret;
use acp_cli_core::model::{Answer, FieldValue, Link};
use acp_cli_core::state::{Client, Delivery};
use tempfile::TempDir;

use crate::support::{Bench, home, session, stopped, texts};

struct Server {
    child: Child,
    address: String,
    home: TempDir,
}

impl Server {
    fn start(options: &[&str]) -> Self {
        let home = home();
        let mut child = Command::new(env!("CARGO_BIN_EXE_scripted-agent"))
            .arg("--listen")
            .args(options)
            .current_dir(home.path())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut address = String::new();
        BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut address).unwrap();
        Self { child, address: address.trim().into(), home }
    }

    fn agent(&self, tokens: &Arc<Tokens>, start: Start) -> Agent {
        let place = Place::Remote(Remote::new(self.address.clone(), tokens.clone()));
        Agent { name: "far".into(), place, cwd: "/".into(), start, log: None }
    }

    fn open(&self, start: Start) -> Bench {
        Bench::of(self.agent(&Arc::default(), start))
    }

    /// Leave a file that tells it what to do.
    fn tell(&self, what: &str) {
        std::fs::write(self.home.path().join(what), "").unwrap();
    }

    /// Each connection that was tried: its path and its token.
    fn requests(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.home.path().join("requests")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    /// How often the agent ran a prompt with this text.
    fn runs(&self, text: &str) -> usize {
        let is_session = |p: &Path| p.extension().is_some_and(|e| e == "session");
        let files = std::fs::read_dir(self.home.path()).unwrap().map(|e| e.unwrap().path());
        let all: String = files.filter(|p| is_session(p)).map(|p| std::fs::read_to_string(p).unwrap()).collect();
        all.lines().filter(|l| l.contains("\"user_message\"") && l.contains(text)).count()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Debug, Default)]
struct Tokens {
    stored: Mutex<Option<Secret>>,
    source: Option<String>,
}

impl Tokens {
    fn with(token: &str, source: Option<&str>) -> Arc<Self> {
        Arc::new(Self { stored: Mutex::new(Some(secret(token))), source: source.map(str::to_owned) })
    }

    fn stored(&self) -> Option<Secret> {
        self.stored.lock().unwrap().clone()
    }
}

impl Credentials for Tokens {
    fn token(&self, origin: &str) -> Token {
        assert!(origin.starts_with("ws://127.0.0.1:") && !origin.ends_with("/acp"), "{origin}");
        let token = self.stored();
        Box::pin(async { Ok(token) })
    }

    fn keep(&self, _: &str, token: &Secret) -> io::Result<()> {
        *self.stored.lock().unwrap() = Some(token.clone());
        Ok(())
    }

    fn source(&self) -> Option<String> {
        self.source.clone()
    }
}

fn secret(text: &str) -> Secret {
    Secret::new(text).unwrap()
}

fn token(text: &str) -> Answer {
    Answer::Form(vec![("token".into(), FieldValue::Text(text.into()))])
}

fn failure(c: &Client) -> &str {
    if let Link::Failed { reason } = c.link() { reason } else { "" }
}

#[tokio::test]
async fn a_token_is_asked_for_and_stored_once_it_works() {
    let server = Server::start(&["--token"]);
    let tokens: Arc<Tokens> = Arc::default();
    let mut b = Bench::of(server.agent(&tokens, Start::New));
    b.until("the question", |c| c.question().is_some()).await;
    assert_eq!(b.client.link(), &Link::NeedsLogin);
    b.answer(token("bad-token")).await;
    b.until("the next question", |c| c.question().is_some_and(|(_, q)| q.detail.is_some())).await;
    assert_eq!(tokens.stored(), None, "it was refused");
    assert!(!format!("{:?}", b.client).contains("bad-token"));

    // Whoever does not want to answer can come back to it.
    b.answer(Answer::Cancelled).await;
    let request = b.client.reconnect();
    b.send(request).await;
    b.until("the question again", |c| c.question().is_some()).await;
    b.answer(token("good-token")).await;
    b.ready().await;
    assert_eq!(tokens.stored(), Some(secret("good-token")));
    b.turn("hello").await;
    let wanted = ["nobody", "Bearer bad-token", "nobody", "Bearer good-token"].map(|t| format!("/acp {t}"));
    assert_eq!(server.requests(), wanted);
}

#[tokio::test]
async fn a_token_from_elsewhere_is_not_asked_for() {
    let server = Server::start(&["--token"]);
    let mut b = Bench::of(server.agent(&Tokens::with("old-token", Some("$TOKEN")), Start::New));
    b.until("the refusal", |c| !failure(c).is_empty()).await;
    assert_eq!(failure(&b.client), "The server refuses the token from $TOKEN");
    let mut b = Bench::of(server.agent(&Tokens::with("good-token", Some("$TOKEN")), Start::New));
    b.ready().await;
    assert!(!b.client.capabilities().login);
}

#[tokio::test]
async fn an_address_that_does_not_work_is_not_tried_again() {
    let mut server = Server::start(&["--token"]);
    let right = server.address.clone();
    for (path, wanted) in [("/moved", "302"), ("/gone", "404")] {
        server.address = right.replace("/acp", path);
        let mut b = Bench::of(server.agent(&Tokens::with("good-token", None), Start::New));
        b.until("the failure", |c| !failure(c).is_empty()).await;
        assert!(failure(&b.client).contains(wanted) && !failure(&b.client).contains("good-token"));
    }
    assert_eq!(server.requests(), ["/moved Bearer good-token", "/gone Bearer good-token"], "nothing is followed");
    server.address = "ws://127.0.0.1:1/acp".into();
    let mut b = server.open(Start::New);
    b.until("the failure", |c| failure(c).contains("cannot be reached")).await;
    server.address = "ws://example.com/acp".into();
    let mut b = server.open(Start::New);
    b.until("the failure", |c| failure(c).contains("not encrypted")).await;
}

#[tokio::test]
async fn a_lost_prompt_is_sent_again_without_running_twice() {
    // Before it arrived, and after it ran.
    for text in ["lose before", "lose after"] {
        let server = Server::start(&["--keeps-prompts"]);
        let mut b = server.open(Start::New);
        b.ready().await;
        b.turn("hello").await;
        let id = session(&b.client).id.clone();
        b.prompt(text).await;
        b.until("the loss", |c| matches!(c.link(), Link::Reconnecting { .. })).await;
        assert_eq!(b.client.outbox()[0].delivery, Delivery::Unknown);
        b.until("the session", Client::is_ready).await;
        // The interface does this after each event.
        for request in b.client.resend_safely() {
            b.send(Some(request)).await;
        }
        b.until("the answer", |c| {
            c.outbox().is_empty() && texts(session(c)).last().is_some_and(|t| t.ends_with(&format!("**{text}**.")))
        })
        .await;
        assert_eq!(session(&b.client).id, id);
        assert_eq!(
            texts(session(&b.client))[3..],
            [format!("user: {text}"), "thought: Hm.".into(), format!("You said **{text}**.")]
        );
        assert_eq!(server.runs(text), 1);
    }
}

#[tokio::test]
async fn an_uncertain_prompt_waits_for_the_user() {
    let server = Server::start(&[]);
    let mut b = server.open(Start::New);
    b.ready().await;
    b.prompt("lose before").await;
    b.until("the loss", |c| matches!(c.link(), Link::Reconnecting { .. })).await;
    b.until("the session", Client::is_ready).await;
    assert!(b.client.resend_safely().is_empty());
    assert_eq!(b.client.outbox()[0].delivery, Delivery::Unknown);
}

#[tokio::test]
async fn a_silent_server_is_given_up_and_a_broken_one_tried_until_it_works() {
    let server = Server::start(&["--keeps-prompts"]);
    let mut remote = Remote::new(server.address.clone(), Arc::<Tokens>::default());
    remote.beat = Duration::from_millis(100);
    let mut b = Bench::of(Agent { place: Place::Remote(remote), ..server.agent(&Arc::default(), Start::New) });
    b.ready().await;
    b.turn("hello").await;
    // The pings keep a connection that has nothing to say.
    tokio::time::sleep(Duration::from_millis(500)).await;
    b.turn("still there").await;
    assert_eq!(server.requests().len(), 1);

    let broken = server.home.path().join("broken");
    std::fs::write(&broken, "").unwrap();
    b.prompt("be silent").await;
    b.until("some attempts", |c| matches!(c.link(), Link::Reconnecting { attempt: 3.. })).await;
    std::fs::remove_file(broken).unwrap();
    let request = b.client.reconnect();
    b.send(request).await;
    b.until("the session", Client::is_ready).await;
    for request in b.client.resend_safely() {
        b.send(Some(request)).await;
    }
    b.until("the end", |c| c.outbox().is_empty() && stopped(c).is_some()).await;
    assert_eq!(server.runs("be silent"), 1);
}

#[tokio::test]
async fn the_log_has_the_messages_but_no_token() {
    let server = Server::start(&["--token"]);
    let log = server.home.path().join("log");
    let agent = Agent { log: Some(log.clone()), ..server.agent(&Tokens::with("good-token", None), Start::New) };
    let mut b = Bench::of(agent);
    b.ready().await;
    b.turn("hello").await;
    let text = std::fs::read_to_string(log).unwrap();
    assert!(text.contains(">> {") && text.contains("<< {") && text.contains("session/prompt"), "{text}");
    assert!(!text.contains("good-token"));
}

/// Do what the interface does after each event, until the answer to this prompt is there.
async fn answered(b: &mut Bench, text: &str) {
    let end = format!("You said **{text}**.");
    let is_there = |c: &Client| c.is_ready() && texts(session(c)).last() == Some(&end);
    let all = async {
        while !is_there(&b.client) {
            b.step().await;
            for request in b.client.resend_safely() {
                b.send(Some(request)).await;
            }
        }
    };
    assert!(tokio::time::timeout(Duration::from_secs(20), all).await.is_ok(), "{:#?}", b.client);
}

#[tokio::test]
async fn a_new_session_that_is_lost_before_its_first_prompt_is_replaced() {
    let server = Server::start(&["--keeps-prompts"]);
    // The user chose it from the list, so that the start was something else.
    let mut b = server.open(Start::Choose);
    b.until("the list", |c| c.sessions().is_some()).await;
    let request = b.client.open_session(None);
    b.send(request).await;
    b.ready().await;
    // The prompt is on its way when the connection ends.
    server.tell("drop");
    tokio::time::sleep(Duration::from_millis(200)).await;
    b.prompt("early").await;
    b.until("the refusal", |c| matches!(c.outbox(), [o] if matches!(o.delivery, Delivery::Refused(_)))).await;
    b.until("another session", Client::is_ready).await;
    assert_eq!(b.client.outbox()[0].text, "early", "it is still the user's");
    let id = b.client.outbox()[0].submission.clone();
    let request = b.client.resend(&id);
    b.send(request).await;
    answered(&mut b, "early").await;
    assert_eq!(server.runs("early"), 1);
}

#[tokio::test]
async fn a_server_that_says_nothing_can_be_left() {
    let server = Server::start(&["--keeps-prompts"]);
    let mut b = server.open(Start::New);
    b.ready().await;
    b.turn("hello").await;
    server.tell("asleep");
    server.tell("drop");
    b.until("the loss", |c| matches!(c.link(), Link::Reconnecting { .. })).await;
    let before = server.requests().len();
    while server.requests().len() == before {
        let _ = tokio::time::timeout(Duration::from_millis(50), b.step()).await;
    }
    std::fs::remove_file(server.home.path().join("asleep")).unwrap();
    let request = b.client.reconnect();
    b.send(request).await;
    b.until("the session", Client::is_ready).await;
    assert_eq!(texts(session(&b.client)).len(), 3);
}

#[tokio::test]
async fn a_login_of_the_agent_is_not_the_token() {
    let server = Server::start(&["--token", "--locked"]);
    let tokens = Tokens::with("good-token", None);
    let mut b = Bench::of(server.agent(&tokens, Start::New));
    b.until("the failure", |c| !failure(c).is_empty()).await;
    assert!(failure(&b.client).contains("offers no way") && b.client.question().is_none());
    assert_eq!(tokens.stored(), Some(secret("good-token")));
}
