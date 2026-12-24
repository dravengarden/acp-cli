//! The scripted server follows the rules of the state, and a recording of it plays back to the same view.

use std::time::Duration;

use acp_cli_core::backend::{Backend, Connection};
use acp_cli_core::demo::Demo;
use acp_cli_core::model::{Activity, Answer, Item, Stop};
use acp_cli_core::record;
use acp_cli_core::state::{Client, Delivery};

struct Run {
    client: Client,
    connection: Connection,
    recording: Vec<u8>,
}

impl Run {
    async fn start() -> Self {
        let connection = Demo { history: 12, pace: Duration::from_micros(10) }.connect();
        let mut run = Self { client: Client::default(), connection, recording: Vec::new() };
        run.until(|c| c.session().is_some_and(|s| s.activity == Activity::Idle { stop: None })).await;
        run
    }

    async fn until(&mut self, done: impl Fn(&Client) -> bool) {
        while !done(&self.client) {
            let event = tokio::time::timeout(Duration::from_secs(10), self.connection.events.recv());
            let event = event.await.expect("the server goes on").expect("the server lives");
            record::write(&mut self.recording, &event).unwrap();
            self.client.apply(event);
        }
    }

    async fn prompt(&mut self, text: &str) {
        let request = self.client.prompt(text, Vec::new()).unwrap();
        self.connection.requests.send(request).await.unwrap();
    }
}

fn view(c: &Client) -> (Vec<Item>, Activity) {
    let s = c.session().unwrap();
    ((0..s.transcript.len()).map(|n| s.transcript.get(n).unwrap().into_owned()).collect(), s.activity.clone())
}
fn stopped(c: &Client, stop: &Stop) -> bool {
    c.session().is_some_and(|s| matches!(&s.activity, Activity::Idle { stop: Some(s) } if s == stop))
}

#[tokio::test]
async fn a_recording_plays_back_identically() {
    let mut run = Run::start().await;
    run.prompt("fix it").await;
    run.until(|c| c.question().is_some()).await;
    let id = run.client.question().unwrap().1.id.clone();
    let answer = run.client.answer(&id, Answer::Choice("once".into())).unwrap();
    run.connection.requests.send(answer).await.unwrap();
    run.until(|c| stopped(c, &Stop::Done)).await;
    assert_eq!(run.client.session().unwrap().transcript.len(), 12 + 7);
    let replayed = record::replay(record::read(run.recording.as_slice()).unwrap());
    assert_eq!(view(&replayed), view(&run.client));
}

#[tokio::test]
async fn cancel_also_drops_held_prompts() {
    let mut run = Run::start().await;
    run.prompt("/long").await;
    run.until(|c| c.session().unwrap().is_busy()).await;
    run.prompt("later").await;
    let cancel = run.client.cancel().unwrap();
    run.connection.requests.send(cancel).await.unwrap();
    run.until(|c| stopped(c, &Stop::Cancelled)).await;
    assert_eq!(run.client.outbox()[0].delivery, Delivery::Refused("Cancelled".into()));
}

#[tokio::test]
async fn a_lost_connection_leaves_the_prompt_open() {
    let mut run = Run::start().await;
    run.prompt("/drop").await;
    run.until(|c| c.session().unwrap().transcript.len() == 3 && c.is_ready()).await;
    assert_eq!(run.client.outbox()[0].delivery, Delivery::Unknown);
}
