//! An agent for tests. It writes the protocol by hand, so that it shares no mistake with the SDK, and it can break the rules.
//!
//! A prompt says what to do. Sessions are kept in files of the working directory, so that another process can resume them.

mod listen;

use std::collections::VecDeque;
use std::io::{BufRead, Lines, StdinLock, Write, stdin, stdout};
use std::path::PathBuf;

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use serde_json::{Value, json};

struct Agent {
    input: Lines<StdinLock<'static>>,
    /// Requests that arrived while it waited for a response.
    waiting: VecDeque<Value>,
    options: Vec<String>,
    session: String,
    count: u64,
    cancelled: bool,
    model: String,
    /// The client understands that a session goes back.
    rewinds: bool,
}

fn main() {
    let options: Vec<String> = std::env::args().skip(1).collect();
    if options.iter().any(|o| o == "log-me-in") {
        std::fs::write("logged-in", "").unwrap();
        println!("You are logged in now");
        return;
    }
    if let Some(("--listen", rest)) = options.split_first().map(|(o, rest)| (o.as_str(), rest)) {
        return listen::run(rest);
    }
    let mut agent = Agent {
        input: stdin().lock().lines(),
        waiting: VecDeque::new(),
        options,
        session: String::new(),
        count: 0,
        cancelled: false,
        model: "fast".into(),
        rewinds: false,
    };
    while let Some(message) = agent.waiting.pop_front().or_else(|| agent.read()) {
        agent.answer(&message);
    }
}

fn send(message: &Value) {
    let mut out = stdout().lock();
    writeln!(out, "{message}").unwrap();
    out.flush().unwrap();
}

fn respond(request: &Value, result: &Value) {
    send(&json!({"jsonrpc": "2.0", "id": request["id"], "result": result}));
}

fn refuse(request: &Value, code: i64, message: &str) {
    send(&json!({"jsonrpc": "2.0", "id": request["id"], "error": {"code": code, "message": message}}));
}

impl Agent {
    fn read(&mut self) -> Option<Value> {
        self.input.next().map(|line| serde_json::from_str(&line.unwrap()).unwrap())
    }

    fn has(&self, option: &str) -> bool {
        self.options.iter().any(|o| o == option)
    }

    fn name(&mut self, kind: &str) -> String {
        self.count += 1;
        format!("{kind}-{}-{}", std::process::id(), self.count)
    }

    fn file(&self) -> PathBuf {
        PathBuf::from(format!("{}.session", self.session))
    }

    fn update(&self, update: &Value) {
        send(&json!({"jsonrpc": "2.0", "method": "session/update",
            "params": {"sessionId": self.session, "update": update}}));
        if update["sessionUpdate"] != "state_update" {
            let mut file = std::fs::File::options().create(true).append(true).open(self.file()).unwrap();
            writeln!(file, "{update}").unwrap();
        }
    }

    fn state(&self, state: &str, stop: Option<&str>) {
        self.update(&json!({"sessionUpdate": "state_update", "state": state, "stopReason": stop}));
    }

    fn say(&self, kind: &str, id: &str, text: &str) {
        self.update(&json!({"sessionUpdate": kind, "messageId": id, "content": {"type": "text", "text": text}}));
    }

    /// Ask the client, and wait for its answer. `None` if the user cancelled meanwhile.
    fn ask(&mut self, method: &str, params: &Value) -> Value {
        let id = self.name("request");
        send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        self.response(&id)
    }

    fn response(&mut self, id: &str) -> Value {
        while let Some(message) = self.read() {
            if message["id"] == id && message.get("method").is_none() {
                return message;
            }
            if message["method"] == "session/cancel" {
                self.cancelled = true;
            } else {
                self.waiting.push_back(message);
            }
        }
        std::process::exit(0);
    }

    fn options(&self) -> Value {
        json!([
            {"configId": "model", "name": "Model", "category": "model", "type": "select", "currentValue": self.model,
             "options": [{"value": "fast", "name": "Fast"}, {"value": "deep", "name": "Deep", "description": "Thinks more"}]},
            {"configId": "web", "name": "Web search", "type": "boolean", "currentValue": false},
            {"configId": "new", "name": "Something new", "type": "_dial", "currentValue": 7},
        ])
    }

    fn answer(&mut self, request: &Value) {
        let params = &request["params"];
        match request["method"].as_str().unwrap_or_default() {
            "initialize" if self.has("--v1") => {
                respond(request, &json!({"protocolVersion": 1, "agentCapabilities": {}}));
            }
            "initialize" if self.has("--silent-exit") => std::process::exit(0),
            "initialize" => {
                let methods = if self.has("--login") {
                    json!([{"type": "agent", "methodId": "key", "name": "Key", "description": "Use a key"}])
                } else if self.has("--terminal-login") {
                    json!([{"type": "terminal", "methodId": "tty", "name": "Terminal", "args": ["log-me-in"]}])
                } else {
                    json!([])
                };
                self.rewinds = params["capabilities"]["session"]["rewind"].is_object();
                let keeps = json!({"_meta": {"skymote/keepsPrompts": self.has("--keeps-prompts")},
                    "prompt": {"image": {}}, "title": {}, "delete": {}, "fork": {}});
                respond(
                    request,
                    &json!({"protocolVersion": 2, "info": {"name": "scripted", "version": "1"},
                    "capabilities": {"session": keeps, "auth": {"status": {}}}, "authMethods": methods}),
                );
            }
            "auth/status" => {
                let state = if self.locked() { "unauthenticated" } else { "authenticated" };
                let accounts = if self.locked() { json!([]) } else { json!([{"label": "me@example.com"}]) };
                respond(request, &json!({"state": state, "accounts": accounts}));
            }
            "auth/login" => {
                std::fs::write("logged-in", "").unwrap();
                respond(request, &json!({}));
            }
            "session/new" if self.locked() => refuse(request, -32000, "Authentication required"),
            "session/new" => {
                self.session = self.name("session");
                respond(request, &json!({"sessionId": self.session, "configOptions": self.options()}));
                self.update(&json!({"sessionUpdate": "available_commands_update", "availableCommands":
                    [{"type": "command", "name": "review", "description": "Review the changes"}]}));
            }
            "session/list" => {
                let mut sessions = Vec::new();
                for entry in std::fs::read_dir(".").unwrap() {
                    let name = entry.unwrap().file_name().into_string().unwrap();
                    if let Some(id) = name.strip_suffix(".session") {
                        let title = std::fs::read_to_string(format!("{id}.title"));
                        sessions.push(json!({"sessionId": id, "cwd": std::env::current_dir().unwrap(),
                            "title": title.unwrap_or_else(|_| format!("Title of {id}")), "updatedAt": "2026-12-24T02:43:37.800Z"}));
                    }
                }
                respond(request, &json!({"sessions": sessions}));
            }
            "session/resume" => self.resume(request),
            "session/set_config_option" => {
                if params["configId"] == "model" {
                    params["value"].as_str().unwrap().clone_into(&mut self.model);
                } else if params["type"] != "boolean" {
                    return refuse(request, -32602, "This is a boolean");
                }
                respond(request, &json!({"configOptions": self.options()}));
            }
            "session/prompt" => self.prompt(request),
            "session/set_title" => {
                let title = params["title"].as_str().unwrap().trim();
                if title == "bad" {
                    return refuse(request, -32602, "This title is bad");
                }
                std::fs::write(format!("{}.title", params["sessionId"].as_str().unwrap()), title).unwrap();
                respond(request, &json!({"title": title}));
            }
            "session/delete" => {
                match std::fs::remove_file(format!("{}.session", params["sessionId"].as_str().unwrap())) {
                    Ok(()) => respond(request, &json!({})),
                    Err(_) => refuse(request, -32002, "Session not found"),
                }
            }
            "session/fork" => {
                let from = params["sessionId"].as_str().unwrap();
                let id = self.name("fork");
                std::fs::copy(format!("{from}.session"), format!("{id}.session")).unwrap();
                respond(request, &json!({"sessionId": id}));
            }
            "session/rewind" => self.rewind(request),
            _ if request.get("id").is_some() => refuse(request, -32601, "Method not found"),
            _ => {}
        }
    }

    fn locked(&self) -> bool {
        (self.has("--login") || self.has("--terminal-login") || self.has("--locked"))
            && !PathBuf::from("logged-in").exists()
    }

    fn resume(&mut self, request: &Value) {
        request["params"]["sessionId"].as_str().unwrap().clone_into(&mut self.session);
        let Ok(history) = std::fs::read_to_string(self.file()) else {
            return refuse(request, -32002, "Session not found");
        };
        for line in history.lines() {
            let update: Value = serde_json::from_str(line).unwrap();
            send(&json!({"jsonrpc": "2.0", "method": "session/update",
                "params": {"sessionId": self.session, "update": update}}));
        }
        if !self.has("--no-replay-end") {
            send(&json!({"jsonrpc": "2.0", "method": "session/update",
                "params": {"sessionId": self.session, "update": {"sessionUpdate": "replay_complete"}}}));
        }
        self.state("idle", None);
        respond(request, &json!({"configOptions": self.options()}));
    }

    /// The history up to the message that the cursor is before.
    fn rewind(&mut self, request: &Value) {
        let cursor = request["params"]["cursorId"].as_str().unwrap();
        let message = cursor.strip_prefix("before-").unwrap();
        let history = std::fs::read_to_string(self.file()).unwrap();
        let kept: Vec<&str> = history.lines().take_while(|l| !l.contains(&format!("\"{message}\""))).collect();
        if kept.len() == history.lines().count() {
            return refuse(request, -32602, "There is no such cursor");
        }
        std::fs::write(self.file(), kept.iter().fold(String::new(), |all, line| all + line + "\n")).unwrap();
        send(&json!({"jsonrpc": "2.0", "method": "session/update",
            "params": {"sessionId": self.session, "update": {"sessionUpdate": "session_rewound", "cursorId": cursor}}}));
        respond(request, &json!({}));
    }

    fn prompt(&mut self, request: &Value) {
        let text = request["params"]["prompt"][0]["text"].as_str().unwrap().to_owned();
        let message = self.name("message");
        if text == "refuse" {
            return refuse(request, -32004, "Too busy");
        }
        if self.has("--keeps-prompts") {
            let key = PathBuf::from(format!("{}.key", request["params"]["idempotencyKey"].as_str().unwrap()));
            if let Ok(message) = std::fs::read_to_string(&key) {
                return respond(request, &json!({"messageId": message}));
            }
            std::fs::write(key, &message).unwrap();
        }
        self.update(&json!({"sessionUpdate": "user_message", "messageId": message,
            "content": request["params"]["prompt"]}));
        if self.rewinds {
            self.update(&json!({"sessionUpdate": "cursor_update", "cursorId": format!("before-{message}"),
                "anchor": {"type": "user_message", "messageId": message, "position": "before"},
                "capabilities": {"rewind": {}}}));
        }
        if text == "crash" {
            eprintln!("the disk is on fire");
            std::process::exit(3);
        }
        respond(request, &json!({"messageId": message}));
        self.state("running", None);
        self.cancelled = false;
        match text.as_str() {
            "run" => self.run(),
            "form" => self.form(),
            "link" => self.link(),
            "withdraw" => self.withdraw(),
            "odd" => self.odd(),
            "child" => self.child(),
            text if text.starts_with("look") => {
                let image = &request["params"]["prompt"][1];
                let bytes = BASE64_STANDARD.decode(image["data"].as_str().unwrap()).unwrap().len();
                self.say("agent_message_chunk", "seen", &format!("I see {} of {bytes} bytes", image["mimeType"]));
            }
            "wait" => {
                self.say("agent_message_chunk", "waiting", "I wait");
                while !self.cancelled {
                    match self.read() {
                        Some(m) if m["method"] == "session/cancel" => self.cancelled = true,
                        Some(m) => self.waiting.push_back(m),
                        None => std::process::exit(0),
                    }
                }
            }
            _ => {
                // One name for both, as some agents do.
                let id = self.name("answer");
                self.say("agent_thought_chunk", &id, "Hm.");
                self.say("agent_message_chunk", &id, "You said ");
                self.say("agent_message_chunk", &id, &format!("**{text}**."));
            }
        }
        self.state("idle", Some(if self.cancelled { "cancelled" } else { "end_turn" }));
    }

    fn run(&mut self) {
        let (call, terminal) = (self.name("call"), self.name("terminal"));
        let patch = "diff --git /w/a.txt /w/a.txt\n--- /w/a.txt\n+++ /w/a.txt\n@@ -1 +1 @@\n-old\n+new\n";
        let edit = self.name("call");
        self.update(&json!({"sessionUpdate": "tool_call_update", "toolCallId": edit, "title": "Edit a.txt", "kind": "edit",
            "status": "completed", "content": [{"type": "diff", "changes": [{"operation": "modify", "path": "/w/a.txt"}],
            "patch": {"format": "git_patch", "text": patch}}]}));
        let chunk = |bytes: &[u8]| json!({"sessionUpdate": "terminal_output_chunk", "terminalId": terminal, "data": BASE64_STANDARD.encode(bytes)});
        // The output comes before the call that shows it, and a character comes in two parts.
        self.update(&chunk(b"early \xe4\xbd"));
        self.update(
            &json!({"sessionUpdate": "tool_call_update", "toolCallId": call, "title": "make", "kind": "execute",
            "status": "in_progress", "rawInput": {"command": "make all", "cwd": "/elsewhere", "sandbox": false},
            "content": [{"type": "terminal", "terminalId": terminal}]}),
        );
        let answer = self.ask(
            "session/request_permission",
            &json!({"sessionId": self.session, "title": "Run it?",
            "subject": {"type": "tool_call", "toolCall": {"toolCallId": call}},
            "options": [{"optionId": "yes", "name": "Yes", "kind": "allow_once"},
                        {"optionId": "no", "name": "No", "kind": "reject_once"}]}),
        );
        let outcome = &answer["result"]["outcome"];
        self.say("agent_message_chunk", "outcome", &outcome.to_string());
        self.update(&chunk(b"\xa0 late\n"));
        self.update(
            &json!({"sessionUpdate": "terminal_update", "terminalId": terminal, "exitStatus": {"exitCode": 2}}),
        );
        self.update(&json!({"sessionUpdate": "tool_call_update", "toolCallId": call, "status": "failed"}));
    }

    fn form(&mut self) {
        let answer = self.ask("elicitation/create", &json!({"mode": "form", "sessionId": self.session,
            "message": "Some questions", "requestedSchema": {"type": "object", "required": ["color", "count"], "properties": {
                "color": {"type": "string", "title": "Which color?", "oneOf": [
                    {"const": "r", "title": "Red", "description": "Like a rose"}, {"const": "b", "title": "Blue"}]},
                "color_other": {"type": "string", "title": "Other", "_meta": {"_askUserQuestionCustomAnswer": {}}},
                "sizes": {"type": "array", "title": "Which sizes?", "items": {"anyOf": [
                    {"const": "s", "title": "Small"}, {"const": "l", "title": "Large"}]}},
                "count": {"type": "integer", "title": "How many?", "minimum": 1, "maximum": 9},
                "sure": {"type": "boolean", "title": "Are you sure?"}
            }}}));
        self.say("agent_message_chunk", "form", &answer["result"].to_string());
    }

    fn link(&mut self) {
        let answer = self.ask(
            "elicitation/create",
            &json!({"mode": "url", "sessionId": self.session,
            "elicitationId": "e1", "url": "https://example.com/allow?code=1", "message": "Allow it in the browser"}),
        );
        self.say("agent_message_chunk", "link", &answer["result"].to_string());
    }

    fn withdraw(&mut self) {
        let id = self.name("request");
        send(&json!({"jsonrpc": "2.0", "id": id, "method": "session/request_permission",
            "params": {"sessionId": self.session, "title": "Never mind",
                "options": [{"optionId": "ok", "name": "OK", "kind": "allow_once"}]}}));
        send(&json!({"jsonrpc": "2.0", "method": "$/cancel_request", "params": {"requestId": id}}));
        let answer = self.response(&id);
        self.say("agent_message_chunk", "withdraw", &answer["error"]["code"].to_string());
    }

    /// What a later version or a careless agent might send.
    fn odd(&self) {
        self.update(&json!({"sessionUpdate": "hologram", "size": 3}));
        self.update(
            &json!({"sessionUpdate": "tool_call_update", "toolCallId": "odd", "title": "Odd", "kind": "teleport",
            "status": "dreaming", "content": [{"type": "smell"}]}),
        );
        send(&json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": self.session,
            "update": {"sessionUpdate": "agent_message_chunk", "content": "no message id"}}}));
        send(&json!({"jsonrpc": "2.0", "method": "_vendor/news", "params": {"a": 1}}));
        println!("this is not JSON");
        self.say("agent_message_chunk", "odd", "Still here");
    }

    fn child(&self) {
        self.update(&json!({"sessionUpdate": "subagent_update", "sessionId": "kid", "title": "Look around",
            "state": {"state": "running"}}));
        send(&json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "kid", "update":
            {"sessionUpdate": "agent_message_chunk", "messageId": "k", "content": {"type": "text", "text": "I am the child"}}}}));
        self.update(&json!({"sessionUpdate": "tool_call_update", "toolCallId": "delegate", "title": "Delegate",
            "status": "completed", "content": [{"type": "session", "sessionId": "kid"}]}));
        self.update(&json!({"sessionUpdate": "subagent_update", "sessionId": "kid", "state": {"state": "idle"}}));
    }
}
