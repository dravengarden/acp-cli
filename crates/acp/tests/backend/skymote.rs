//! A real Skymote on this machine, with the model of its own tests, behind a network that can be cut.
//!
//! `just try-skymote` starts both.

use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use acp_cli_acp::{Agent, Credentials, Place, Remote, Start, Token};
use acp_cli_core::credentials::Secret;
use acp_cli_core::model::{Link, SessionEntry};
use acp_cli_core::state::{Client, Delivery};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

use crate::support::{Bench, session, stopped, texts};

const PASS: u8 = 0;
/// Cut the connection instead of passing on what the client says next.
const BEFORE: u8 = 1;
/// Pass it on, and cut the connection then.
const AFTER: u8 = 2;

#[derive(Debug)]
struct Owner;

impl Credentials for Owner {
    fn token(&self, _: &str) -> Token {
        Box::pin(async { Ok(Secret::new("test-token").ok()) })
    }

    fn keep(&self, _: &str, _: &Secret) -> std::io::Result<()> {
        Ok(())
    }
}

/// Returns its address.
async fn network(server: String, mode: Arc<AtomicU8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (mut client, _) = listener.accept().await.unwrap();
            let (server, mode) = (server.clone(), mode.clone());
            tokio::spawn(async move {
                let mut server = TcpStream::connect(server).await.unwrap();
                let (mut up, mut down) = (vec![0; 65536], vec![0; 65536]);
                loop {
                    tokio::select! {
                        Ok(count @ 1..) = client.read(&mut up) => {
                            let mode = mode.swap(PASS, Ordering::SeqCst);
                            if mode == BEFORE || server.write_all(&up[..count]).await.is_err() {
                                return;
                            }
                            if mode == AFTER {
                                // Let it arrive.
                                tokio::time::sleep(Duration::from_millis(300)).await;
                                return;
                            }
                        }
                        Ok(count @ 1..) = server.read(&mut down) => {
                            if client.write_all(&down[..count]).await.is_err() {
                                return;
                            }
                        }
                        else => return,
                    }
                }
            });
        }
    });
    address
}

fn open(address: &str, start: Start) -> Bench {
    let place = Place::Remote(Remote::new(format!("ws://{address}/acp"), Arc::new(Owner)));
    Bench::of(Agent { name: "skymote".into(), place, cwd: "/".into(), start, log: None })
}

/// A hook of the test server.
fn hook(server: &str, path: &str) -> String {
    let output = Command::new("curl")
        .args(["-s", "-X", "POST", "-d", "[]", &format!("http://{server}/test/{path}")])
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap().trim_matches('"').to_owned()
}

/// Wait for the answer, which repeats the prompt, and do what the interface does meanwhile.
async fn answered(b: &mut Bench, text: &str) {
    let all = async {
        while !(b.client.outbox().is_empty()
            && b.client.is_ready()
            && b.client.session().is_some_and(|s| !s.is_busy() && texts(s).last().is_some_and(|t| t == text)))
        {
            b.step().await;
            for request in b.client.resend_safely() {
                b.send(Some(request)).await;
            }
        }
    };
    let in_time = tokio::time::timeout(Duration::from_mins(1), all).await;
    assert!(in_time.is_ok(), "waited for the answer to {text}: {:?} {:?}", b.client.link(), b.client.outbox());
}

#[tokio::test]
#[ignore = "needs a server: just try-skymote"]
async fn it_works_with_skymote() {
    let server = std::env::var("ACP_CLI_SKYMOTE").expect("just try-skymote");
    let mode = Arc::new(AtomicU8::new(PASS));
    let address = network(server.clone(), mode.clone()).await;
    let mut b = open(&address, Start::New);
    b.until("a session", Client::is_ready).await;
    assert!(b.client.capabilities().keeps_submissions);

    // More than one page of history, with two lost connections in it.
    let mut wanted = Vec::new();
    for n in 0..70 {
        let text = format!("number {n}");
        mode.store(
            if n == 20 {
                BEFORE
            } else if n == 40 {
                AFTER
            } else {
                PASS
            },
            Ordering::SeqCst,
        );
        b.prompt(&text).await;
        if n == 20 || n == 40 {
            b.until("the loss", |c| matches!(c.link(), Link::Reconnecting { .. })).await;
            assert_eq!(b.client.outbox()[0].delivery, Delivery::Unknown);
        }
        answered(&mut b, &text).await;
        wanted.extend([format!("user: {text}"), text]);
    }
    assert_eq!(texts(session(&b.client)), wanted);

    let entry = SessionEntry { id: session(&b.client).id.clone(), title: None, cwd: "/".into(), updated: None };
    let mut other = open(&address, Start::Resume(entry.clone()));
    other.until("the history", Client::is_ready).await;
    assert_eq!(texts(session(&other.client)), wanted);

    // So much that the server asks whether it is read.
    for n in 0..8 {
        let text = format!("{n} {}", "long ".repeat(30_000));
        b.prompt(text.trim()).await;
        answered(&mut b, text.trim()).await;
    }
    let mut third = open(&address, Start::Resume(entry.clone()));
    third.until("the long history", Client::is_ready).await;
    assert_eq!(texts(session(&third.client)), texts(session(&b.client)));

    // Both objects sleep, although pings go on.
    let name = hook(&server, "connection/x/name").replace('/', "%2F");
    let boots =
        || [hook(&server, &format!("connection/{name}/boot")), hook(&server, &format!("session/{}/boot", entry.id))];
    let awake = boots();
    tokio::time::sleep(Duration::from_secs(50)).await;
    b.prompt("good morning").await;
    answered(&mut b, "good morning").await;
    answered(&mut other, "good morning").await;
    let now = boots();
    assert!(awake[0] != now[0] && awake[1] != now[1], "they did not sleep: {awake:?} {now:?}");
    assert!(stopped(&b.client).is_some());
}
