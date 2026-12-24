//! The same agent behind a WebSocket, on a network that fails when a prompt says so.
//!
//! Each connection gets a process of its own, so that nothing but the files outlives it.

use std::path::Path;
use std::process::Stdio;

use futures::{SinkExt as _, StreamExt as _};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode, header};

/// The only token it takes, if `--token` is given.
const TOKEN: &str = "Bearer good-token";

pub fn run(options: &[String]) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        println!("ws://{}/acp", listener.local_addr().unwrap());
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(serve(stream, options.to_vec()));
        }
    });
}

fn note(line: &str) {
    use std::io::Write as _;
    let mut file = std::fs::File::options().create(true).append(true).open("requests").unwrap();
    writeln!(file, "{line}").unwrap();
}

fn greet(request: &Request, response: Response, locked: bool) -> Result<Response, ErrorResponse> {
    let token = request.headers().get(header::AUTHORIZATION).and_then(|t| t.to_str().ok()).unwrap_or("nobody");
    note(&format!("{} {token}", request.uri().path()));
    let refuse = |status: StatusCode| {
        // A careless server that repeats what it got.
        let mut response = ErrorResponse::new(Some(format!("You sent {token}")));
        *response.status_mut() = status;
        response.headers_mut().insert(header::LOCATION, HeaderValue::from_static("/elsewhere"));
        Err(response)
    };
    match request.uri().path() {
        "/moved" => refuse(StatusCode::FOUND),
        "/gone" => refuse(StatusCode::NOT_FOUND),
        _ if Path::new("broken").exists() => refuse(StatusCode::SERVICE_UNAVAILABLE),
        _ if locked && token != TOKEN => refuse(StatusCode::UNAUTHORIZED),
        _ => Ok(response),
    }
}

/// Until a test takes the network away.
async fn until_dropped() {
    while !Path::new("drop").exists() {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let _ = std::fs::remove_file("drop");
}

/// Whether this is the first time.
fn first(what: &str) -> bool {
    std::fs::File::options().create_new(true).write(true).open(what).is_ok()
}

async fn serve(stream: TcpStream, options: Vec<String>) {
    let locked = options.iter().any(|o| o == "--token");
    let accepted = tokio_tungstenite::accept_hdr_async(stream, |request: &Request, response: Response| {
        greet(request, response, locked)
    });
    let Ok(mut socket) = accepted.await else { return };
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(options)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    loop {
        tokio::select! {
            message = socket.next() => {
                let Some(Ok(message)) = message else { break };
                let Message::Text(text) = message else { continue };
                if text.contains("lose before") && first("lost-before") {
                    return;
                }
                // The connection is fine, but nobody works behind it.
                if Path::new("asleep").exists() {
                    continue;
                }
                if text.contains("be silent") && first("silenced") {
                    // Not even a ping is answered, and the connection stays.
                    std::future::pending::<()>().await;
                }
                input.write_all(format!("{text}\n").as_bytes()).await.unwrap();
                if text.contains("lose after") && first("lost-after") {
                    break;
                }
            }
            () = until_dropped() => break,
            line = output.next_line() => {
                let Ok(Some(line)) = line else { break };
                if socket.send(Message::text(line)).await.is_err() {
                    break;
                }
            }
        }
    }
    // It finishes what it does, although nobody listens.
    drop(input);
    while let Ok(Some(_)) = output.next_line().await {}
}
