//! What a user sees and what their keys do, without a terminal.

use std::time::{Duration, Instant};

use acp_cli_core::demo::entry;
use acp_cli_core::event::{Action, Envelope, Event as Server, ToolPatch};
use acp_cli_core::model::{
    Activity, Answer, Capabilities, Choice, ChoiceKind, Command, Field, FieldKind, FieldOption, FieldValue, Image,
    Level, Link, Question, Role, SessionEntry, SessionId, Setting, SettingRole, SettingValue, Stop, SubmissionId,
    TextFormat, ToolContent,
};
use acp_cli_tui::{App, Background, Effect, Keys, Options, Theme};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthStr;

struct Bench {
    app: App,
    terminal: Terminal<TestBackend>,
    now: Instant,
    generation: u64,
}

impl Bench {
    fn new(width: u16, height: u16) -> Self {
        let now = Instant::now();
        Self::with(width, height, Options { files: true, servers: true, images: true, ..Options::default() }, now)
    }

    fn with(width: u16, height: u16, options: Options, now: Instant) -> Self {
        let app = App::new(Theme::new(Background::Dark), options, now);
        let mut bench =
            Self { app, terminal: Terminal::new(TestBackend::new(width, height)).unwrap(), now, generation: 1 };
        bench.connect(None);
        bench
    }

    fn connect(&mut self, history: Option<usize>) {
        let connection = |event| Envelope { generation: self.generation, session: None, event };
        let capabilities =
            Capabilities { images: true, rename: true, delete: true, fork: true, ..Capabilities::default() };
        let hello = Server::Hello { server: "test".into(), capabilities };
        let events = [connection(hello), connection(Server::Link { link: Link::Ready })];
        for event in events {
            self.app.apply(event, self.now);
        }
        self.server(Server::Opened { title: None, cwd: "/work".into(), parent: None });
        if let Some(history) = history {
            self.server(Server::ReplayStarted);
            (0..history).for_each(|n| self.server(entry(n)));
            self.server(Server::ReplayFinished);
        }
        self.server(Server::Activity { activity: Activity::Idle { stop: None } });
        self.rows();
    }

    fn server(&mut self, event: Server) {
        let envelope = Envelope { generation: self.generation, session: Some(SessionId::from("s")), event };
        self.app.apply(envelope, self.now);
    }

    fn text(&mut self, id: &str, role: Role, text: &str) {
        self.server(Server::TextAppended { id: id.into(), role, text: text.into() });
    }

    fn key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Vec<Effect> {
        self.app.handle(Event::Key(KeyEvent::new(code, modifiers)), self.now)
    }

    fn press(&mut self, code: KeyCode) -> Vec<Effect> {
        self.key(code, KeyModifiers::NONE)
    }

    fn write(&mut self, text: &str) {
        for c in text.chars() {
            self.press(KeyCode::Char(c));
        }
    }

    fn mouse(&mut self, kind: MouseEventKind, column: u16, row: u16) -> Vec<Effect> {
        self.app.handle(Event::Mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE }), self.now)
    }

    fn rows(&mut self) -> Vec<String> {
        let now = self.now;
        // Not the buffer of the backend: it keeps what a wide character covers.
        let frame = self.terminal.draw(|frame| self.app.draw(frame, now)).unwrap();
        let buffer = frame.buffer;
        let row = |y| {
            let (mut text, mut x) = (String::new(), 0);
            while x < buffer.area.width {
                let symbol = buffer[(x, y)].symbol();
                text.push_str(symbol);
                // The cell behind a wide character is not shown.
                x += u16::try_from(symbol.width()).unwrap().max(1);
            }
            text.trim_end().to_owned()
        };
        (0..buffer.area.height).map(row).collect()
    }

    fn sees(&mut self, text: &str) -> bool {
        self.rows().iter().any(|r| r.contains(text))
    }

    fn row_of(&mut self, text: &str) -> u16 {
        let at = self.rows().iter().position(|r| r.contains(text));
        u16::try_from(at.unwrap_or_else(|| panic!("no {text:?} in {:#?}", self.rows()))).unwrap()
    }
}

fn sent(effects: &[Effect]) -> Option<&Action> {
    effects.iter().find_map(|e| if let Effect::Send(r) = e { Some(&r.action) } else { None })
}

fn lines(word: &str, count: usize) -> String {
    (0..count).map(|n| format!("{word} {n}")).collect::<Vec<_>>().join("\n")
}

fn question(detail: String) -> Server {
    let choice = |id: &str, kind| Choice { id: id.into(), label: id.into(), kind };
    let choices = vec![choice("yes", ChoiceKind::Allow), choice("no", ChoiceKind::Reject)];
    Server::Asked {
        question: Question {
            id: "q".into(),
            title: "Run it?".into(),
            detail: Some(detail),
            choices,
            fields: Vec::new(),
            link: None,
        },
    }
}

#[test]
fn a_prompt_is_sent_and_shown_once() {
    let mut b = Bench::new(60, 20);
    b.write("hello");
    let effects = b.press(KeyCode::Enter);
    let Some(Action::Prompt { submission, text, .. }) = sent(&effects) else { panic!("{effects:?}") };
    assert_eq!(text, "hello");
    assert_eq!(b.rows().iter().filter(|r| r.contains("hello")).count(), 1);
    let submission: SubmissionId = submission.clone();
    b.server(Server::TextReplaced { id: "m".into(), role: Role::User, text: "hello".into() });
    assert_eq!(b.rows().iter().filter(|r| r.contains("hello")).count(), 1);
    b.server(Server::PromptInserted { submission, message: "m".into() });
    assert_eq!(b.rows().iter().filter(|r| r.contains("hello")).count(), 1);
}

#[test]
fn a_draft_survives_a_lost_connection() {
    let mut b = Bench::new(60, 20);
    b.app.apply(
        Envelope { generation: 1, session: None, event: Server::Link { link: Link::Reconnecting { attempt: 2 } } },
        b.now,
    );
    b.write("keep me");
    assert!(b.press(KeyCode::Enter).is_empty());
    assert!(b.sees("› keep me") && b.sees("attempt 2"));
}

#[test]
fn reading_is_not_disturbed_by_new_text() {
    let mut b = Bench::new(80, 24);
    b.connect(Some(200));
    b.press(KeyCode::PageUp);
    b.press(KeyCode::PageUp);
    let before = b.rows();
    b.server(Server::Activity { activity: Activity::Running });
    let reading = b.rows();
    // Work takes a row at the bottom. What is being read stays where it is.
    assert_eq!(before[..15], reading[..15]);
    for n in 0..50 {
        b.text("new", Role::Assistant, &format!("line {n}\n\n"));
    }
    assert_eq!(reading[..15], b.rows()[..15]);
    assert!(b.sees("Ctrl+End"));
    b.key(KeyCode::End, KeyModifiers::CONTROL);
    assert!(b.sees("line 49"));
}

#[test]
fn reading_goes_on_after_a_reconnect() {
    let mut b = Bench::new(80, 24);
    b.connect(Some(100));
    b.press(KeyCode::PageUp);
    b.press(KeyCode::PageUp);
    let before = b.rows();
    b.generation = 2;
    b.connect(Some(100));
    assert_eq!(before[..18], b.rows()[..18]);
}

#[test]
fn scrolling_up_and_down_returns_to_the_same_place() {
    let mut b = Bench::new(70, 20);
    b.connect(Some(60));
    let end = b.rows();
    for _ in 0..40 {
        b.mouse(MouseEventKind::ScrollUp, 5, 5);
    }
    assert_ne!(end, b.rows());
    for _ in 0..40 {
        b.mouse(MouseEventKind::ScrollDown, 5, 5);
    }
    assert_eq!(end, b.rows());
    b.key(KeyCode::Home, KeyModifiers::CONTROL);
    assert!(b.rows()[0].contains("Question 0"));
}

#[test]
fn text_that_streams_ends_like_text_that_was_there() {
    let Server::TextReplaced { text, .. } = entry(4) else { panic!("an answer") };
    let text = format!("# Title\n\n{text}\n- one\n- two\n\n> quoted\n\n{text}");
    for width in [24, 61, 100] {
        let mut whole = Bench::new(width, 120);
        whole.text("a", Role::Assistant, &text);
        let mut grown = Bench::new(width, 120);
        grown.server(Server::Activity { activity: Activity::Running });
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let at = rest.char_indices().nth(5).map_or(rest.len(), |(at, _)| at);
            grown.text("a", Role::Assistant, &rest[..at]);
            grown.rows();
            rest = &rest[at..];
        }
        let streamed = grown.rows();
        let whole = whole.rows();
        assert_eq!(whole[..90], streamed[..90], "while it is live");
        grown.server(Server::Activity { activity: Activity::Idle { stop: Some(Stop::Done) } });
        assert_eq!(whole, grown.rows());
        assert!(!whole.iter().any(|r| r.contains("**") || r.contains("```")), "{whole:#?}");
    }
}

#[test]
fn keys_meant_for_the_draft_do_not_answer_a_question() {
    let mut b = Bench::new(60, 20);
    b.write("half a dra");
    b.server(question("rm -rf build".into()));
    assert!(b.press(KeyCode::Enter).is_empty(), "too early");
    assert!(b.sees("rm -rf build"));
    b.now += Duration::from_secs(1);
    let effects = b.press(KeyCode::Char('2'));
    assert!(
        matches!(sent(&effects), Some(Action::Answer { answer: Answer::Choice(c), .. }) if c == "no"),
        "{effects:?}"
    );
    assert!(b.sees("› half a dra"));
    assert!(b.press(KeyCode::Char('2')).is_empty(), "answered once");
}

#[test]
fn a_long_command_can_be_read_before_answering() {
    let mut b = Bench::new(60, 20);
    b.server(question(lines("step", 40)));
    b.now += Duration::from_secs(1);
    assert!(b.sees("more rows") && b.sees("1. yes") && b.sees("2. no") && !b.sees("step 39"));
    for _ in 0..12 {
        b.press(KeyCode::PageDown);
        b.rows();
    }
    assert!(b.sees("step 39") && !b.sees("more rows"));
}

#[test]
fn escape_stops_and_control_c_quits_only_twice() {
    let mut b = Bench::new(60, 20);
    b.server(Server::Activity { activity: Activity::Running });
    assert_eq!(sent(&b.press(KeyCode::Esc)), Some(&Action::Cancel));
    b.server(Server::Activity { activity: Activity::Idle { stop: Some(Stop::Cancelled) } });
    b.write("draft");
    let control_c = |b: &mut Bench| b.key(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(control_c(&mut b).is_empty());
    assert!(!b.sees("draft"));
    assert!(control_c(&mut b).is_empty());
    assert!(b.sees("again to quit"));
    b.now += Duration::from_secs(5);
    b.app.tick(b.now);
    assert!(control_c(&mut b).is_empty(), "too late");
    assert_eq!(control_c(&mut b), [Effect::Quit]);
    // The draft is in the history.
    let mut b = Bench::new(60, 20);
    b.write("draft");
    control_c(&mut b);
    b.press(KeyCode::Up);
    assert!(b.sees("› draft"));
}

#[test]
fn copying_gives_the_text_and_not_its_layout() {
    let mut b = Bench::new(24, 20);
    b.text("a", Role::Assistant, "1. one two three four five six seven eight\n2. end");
    b.server(Server::Activity { activity: Activity::Idle { stop: None } });
    let (from, to) = (b.row_of("one two"), b.row_of("end"));
    assert!(to > from + 1, "it wraps");
    b.mouse(MouseEventKind::Down(MouseButton::Left), 0, from);
    b.mouse(MouseEventKind::Drag(MouseButton::Left), 20, to);
    let effects = b.mouse(MouseEventKind::Up(MouseButton::Left), 20, to);
    assert_eq!(effects, [Effect::Copy("1. one two three four five six seven eight\n2. end".into())]);
}

#[test]
fn a_click_opens_a_tool_call_in_place() {
    let mut b = Bench::new(60, 24);
    let output = lines("out", 60);
    let patch = ToolPatch {
        title: Some("make".into()),
        content: Some(vec![ToolContent::output(output)]),
        ..ToolPatch::default()
    };
    b.server(Server::Tool { id: "t".into(), patch });
    assert!(b.sees("55 more lines") && b.sees("out 59") && !b.sees("out 3 "));
    let row = b.row_of("make");
    let click = |b: &mut Bench| {
        b.now += Duration::from_secs(1);
        b.mouse(MouseEventKind::Down(MouseButton::Left), 3, row);
        b.mouse(MouseEventKind::Up(MouseButton::Left), 3, row);
    };
    click(&mut b);
    assert!(b.rows()[usize::from(row) + 1].ends_with("out 0"));
    click(&mut b);
    assert!(b.sees("55 more lines"));
}

#[test]
fn commands_of_the_server_and_our_own() {
    let mut b = Bench::new(70, 24);
    b.server(Server::Commands { commands: vec![Command { name: "review".into(), description: "Look at it".into() }] });
    b.write("/rev");
    assert!(b.sees("/review") && b.sees("Look at it"));
    assert!(matches!(sent(&b.press(KeyCode::Enter)), Some(Action::Prompt { text, .. }) if text == "/review"));
    b.write("/qui");
    assert_eq!(b.press(KeyCode::Enter), [Effect::Quit]);
}

#[test]
fn files_are_completed() {
    let mut b = Bench::new(70, 24);
    b.write("see @mai");
    assert_eq!(b.press(KeyCode::Char('n')), [Effect::ListFiles]);
    b.app.files(vec!["src/lib.rs".into(), "src/main.rs".into()]);
    assert!(b.sees("› src/main.rs"));
    b.press(KeyCode::Enter);
    assert!(b.sees("› see @src/main.rs"));
    let effects = b.press(KeyCode::Enter);
    assert!(matches!(sent(&effects), Some(Action::Prompt { text, .. }) if text == "see @src/main.rs"));
}

#[test]
fn a_large_paste_is_one_mark_but_is_sent_whole() {
    let mut b = Bench::new(70, 24);
    let pasted = lines("row", 30).trim_end().replace('\n', "\r\n");
    b.app.handle(Event::Paste(pasted), b.now);
    assert!(b.sees("[Pasted 30 lines]") && !b.sees("row 7"));
    let effects = b.press(KeyCode::Enter);
    assert!(
        matches!(sent(&effects), Some(Action::Prompt { text, .. }) if text.starts_with("row 0\nrow 1\n") && text.ends_with("row 29"))
    );
}

#[test]
fn a_prompt_that_may_be_lost_is_offered_again() {
    let mut b = Bench::new(90, 24);
    b.write("important");
    b.press(KeyCode::Enter);
    b.generation = 2;
    b.connect(Some(2));
    assert!(b.sees("may not have arrived") && b.sees("Alt+R"));
    let effects = b.key(KeyCode::Char('e'), KeyModifiers::ALT);
    assert!(effects.is_empty());
    assert!(b.sees("› important") && !b.sees("may not have arrived"));
}

#[test]
fn every_size_can_be_drawn() {
    let mut b = Bench::new(80, 24);
    b.connect(Some(30));
    b.server(Server::Activity { activity: Activity::Running });
    b.write("一段很长的中文 draft with words 一段很长的中文");
    for step in 0..3 {
        for (width, height) in [(1, 1), (2, 3), (3, 40), (9, 5), (20, 7), (200, 2), (300, 90), (80, 24)] {
            b.terminal.backend_mut().resize(width, height);
            b.app.handle(Event::Resize(width, height), b.now);
            b.rows();
            b.press(KeyCode::PageUp);
            b.rows();
        }
        match step {
            0 => b.server(question("a long command ".repeat(20))),
            _ => drop(b.key(KeyCode::F(1), KeyModifiers::NONE)),
        }
    }
}

// Forms, links and sessions.

fn field(id: &str, required: bool, kind: FieldKind) -> Field {
    Field { id: id.into(), label: format!("Which {id}?"), detail: None, required, kind, other: None }
}

fn options(ids: &[&str]) -> Vec<FieldOption> {
    ids.iter().map(|id| FieldOption { id: (*id).into(), label: id.to_uppercase(), detail: None }).collect()
}

fn asks(b: &mut Bench, fields: Vec<Field>, link: Option<&str>) {
    let choices = link.iter().map(|_| Choice { id: "open".into(), label: "Open it".into(), kind: ChoiceKind::Open });
    let question = Question {
        id: "q".into(),
        title: "A few questions".into(),
        detail: link.map(str::to_owned),
        choices: choices.collect(),
        fields,
        link: link.map(str::to_owned),
    };
    b.server(Server::Asked { question });
    b.now += Duration::from_secs(1);
}

fn answered(effects: &[Effect]) -> Option<&Answer> {
    match sent(effects) {
        Some(Action::Answer { answer, .. }) => Some(answer),
        _ => None,
    }
}

#[test]
fn a_form_asks_one_thing_after_the_other() {
    let mut b = Bench::new(70, 24);
    let color = Field {
        other: Some("color_other".into()),
        ..field("color", true, FieldKind::One { options: options(&["red", "blue"]), default: None })
    };
    let sizes = FieldKind::Many { options: options(&["s", "m", "l"]), default: vec!["m".into()], least: 2, most: None };
    let count =
        FieldKind::Text { default: String::new(), format: TextFormat::Integer { least: Some(1), most: Some(9) } };
    asks(&mut b, vec![color, field("size", true, sizes), field("count", true, count)], None);
    assert!(b.sees("1 of 3  Which color?") && b.sees("1. RED") && b.sees("3. Other …"));

    b.press(KeyCode::Char('3'));
    b.write("绿色");
    assert!(b.sees("› 绿色") && b.sees("Esc back"));
    b.press(KeyCode::Enter);
    assert!(b.sees("2 of 3  Which size?") && b.sees("[x] M"));
    // Too few.
    b.press(KeyCode::Char('4'));
    assert!(b.sees("Choose at least 2"));
    b.press(KeyCode::Char('1'));
    // Back shows what was said.
    b.key(KeyCode::BackTab, KeyModifiers::SHIFT);
    assert!(b.sees("Other: 绿色"));
    b.press(KeyCode::Enter);
    b.press(KeyCode::Enter);
    b.press(KeyCode::Char('4'));

    b.press(KeyCode::Enter);
    assert!(b.sees("This needs an answer"));
    b.write("12");
    assert!(answered(&b.press(KeyCode::Enter)).is_none() && b.sees("The most is 9"));
    b.press(KeyCode::Backspace);
    let effects = b.press(KeyCode::Enter);
    let text = |id: &str, text: &str| (id.to_owned(), FieldValue::Text(text.into()));
    let wanted = Answer::Form(vec![
        text("color_other", "绿色"),
        ("size".into(), FieldValue::Many(vec!["m".into(), "s".into()])),
        text("count", "1"),
    ]);
    assert_eq!(answered(&effects), Some(&wanted));
    assert!(b.sees("Ask the agent"));
}

#[test]
fn a_secret_is_not_shown() {
    let mut b = Bench::new(70, 24);
    let kind = FieldKind::Text { default: String::new(), format: TextFormat::Secret };
    asks(&mut b, vec![field("token", true, kind)], None);
    b.write("abc");
    b.app.handle(Event::Paste("def\n".into()), b.now);
    b.key(KeyCode::Enter, KeyModifiers::SHIFT);
    assert!(b.sees("› ••••••") && !b.sees("•••••••") && !b.sees("abc") && !b.sees("def"));
    b.press(KeyCode::Left);
    b.write("ä");
    assert!(answered(&b.press(KeyCode::Enter)).is_none() && b.sees("only ASCII"));
    b.press(KeyCode::Backspace);
    // Longer than the screen.
    b.write(&"x".repeat(200));
    assert!(!b.sees("xx"));
    let effects = b.press(KeyCode::Enter);
    let text = format!("abcde{}f", "x".repeat(200));
    assert_eq!(answered(&effects), Some(&Answer::Form(vec![("token".into(), FieldValue::Text(text))])));
    // Nothing brings it back.
    b.press(KeyCode::Up);
    assert!(!b.sees("abc"));
}

#[test]
fn a_form_can_be_left_empty_declined_or_stopped() {
    let mut b = Bench::new(70, 24);
    let one = || field("color", false, FieldKind::One { options: options(&["red"]), default: None });
    asks(&mut b, vec![one()], None);
    assert!(b.sees("(optional)"));
    assert_eq!(answered(&b.press(KeyCode::Char('2'))), Some(&Answer::Form(Vec::new())));
    asks(&mut b, vec![one()], None);
    assert_eq!(answered(&b.key(KeyCode::Char('x'), KeyModifiers::CONTROL)), Some(&Answer::Declined));
    asks(&mut b, vec![one()], None);
    assert_eq!(answered(&b.press(KeyCode::Esc)), Some(&Answer::Cancelled));
}

#[test]
fn a_link_is_shown_and_opened_only_when_chosen() {
    let mut b = Bench::new(70, 24);
    asks(&mut b, Vec::new(), Some("https://example.com/allow"));
    assert!(b.sees("https://example.com/allow"));
    let effects = b.press(KeyCode::Enter);
    assert!(effects.contains(&Effect::Browse("https://example.com/allow".into())), "{effects:?}");
    assert_eq!(answered(&effects), Some(&Answer::Choice("open".into())));
}

#[test]
fn a_patch_has_the_numbers_of_its_lines() {
    let mut b = Bench::new(70, 24);
    let text = "--- a/x.rs\n+++ b/x.rs\n@@ -98,3 +98,3 @@\n fn a() {\n-    old();\n+    new();\n }\n".into();
    let patch = ToolPatch {
        title: Some("Edit x.rs".into()),
        content: Some(vec![ToolContent::Patch { text }]),
        ..ToolPatch::default()
    };
    b.server(Server::Tool { id: "t".into(), patch });
    for row in ["x.rs +1 -1", " 98   fn a() {", " 99 -     old();", " 99 +     new();", "100   }"] {
        assert!(b.sees(row), "{row:?} in {:#?}", b.rows());
    }
}

fn entry_of(id: &str) -> SessionEntry {
    let updated = Some(acp_cli_core::servers::now() - 7200);
    SessionEntry { id: id.into(), title: Some(format!("About {id}")), cwd: "/work".into(), updated }
}

fn list(b: &mut Bench) {
    let event = Server::Sessions { sessions: vec![entry_of("s"), entry_of("other")] };
    b.app.apply(Envelope { generation: b.generation, session: None, event }, b.now);
}

#[test]
fn another_session_is_opened_from_a_list() {
    let mut b = Bench::new(70, 24);
    b.write("/resume");
    assert_eq!(sent(&b.press(KeyCode::Enter)), Some(&Action::ListSessions));
    assert!(b.sees("Looking for sessions"));
    list(&mut b);
    assert!(b.sees("open now · 2h ago") && b.sees("About other"));
    b.write("other");
    assert_eq!(sent(&b.press(KeyCode::Enter)), Some(&Action::Open { session: Some(entry_of("other")) }));
}

#[test]
fn the_list_comes_by_itself_without_a_session() {
    let mut b = Bench::new(70, 24);
    b.app = App::new(Theme::new(Background::Dark), Options::default(), b.now);
    let link = Server::Link { link: Link::Ready };
    b.app.apply(Envelope { generation: 1, session: None, event: link }, b.now);
    assert!(b.sees("No session is open"));
    list(&mut b);
    b.press(KeyCode::Down);
    assert_eq!(sent(&b.press(KeyCode::Enter)), Some(&Action::Open { session: Some(entry_of("other")) }));
}

#[test]
fn work_is_not_stopped_by_accident() {
    let mut b = Bench::new(70, 24);
    let capabilities = Capabilities { local: true, ..Capabilities::default() };
    let hello = Server::Hello { server: "test".into(), capabilities };
    b.app.apply(Envelope { generation: 1, session: None, event: hello }, b.now);
    b.server(Server::Activity { activity: Activity::Running });
    let quit = |b: &mut Bench| {
        b.write("/quit");
        b.press(KeyCode::Enter)
    };
    assert!(quit(&mut b).is_empty() && b.sees("leaving stops it"));
    assert!(b.press(KeyCode::Enter).is_empty(), "the first entry stays");
    quit(&mut b);
    b.press(KeyCode::Down);
    assert_eq!(b.press(KeyCode::Enter), [Effect::Quit]);
    assert!(b.key(KeyCode::Char('d'), KeyModifiers::CONTROL).is_empty());
    assert_eq!(b.key(KeyCode::Char('d'), KeyModifiers::CONTROL), [Effect::Quit]);
}

#[test]
fn the_mode_is_chosen_and_not_just_changed() {
    let mut b = Bench::new(70, 24);
    let value =
        |id: &str| SettingValue { id: id.into(), name: id.to_uppercase(), detail: Some(format!("Detail of {id}")) };
    let setting = Setting {
        id: "mode".into(),
        name: "Mode".into(),
        role: SettingRole::Mode,
        value: "ask".into(),
        values: vec![value("ask"), value("all")],
    };
    b.server(Server::Settings { settings: vec![setting] });
    assert!(b.key(KeyCode::BackTab, KeyModifiers::SHIFT).is_empty());
    assert!(b.sees("current · Detail of ask"));
    b.key(KeyCode::BackTab, KeyModifiers::SHIFT);
    let wanted = Action::Set { setting: "mode".into(), value: "all".into() };
    assert_eq!(sent(&b.press(KeyCode::Enter)), Some(&wanted));
}

// Commands about the session.

fn notice(b: &mut Bench, text: &str) {
    let event = Server::Notice { id: "n".into(), level: Level::Error, text: text.into() };
    b.app.apply(Envelope { generation: b.generation, session: None, event }, b.now);
}

#[test]
fn a_session_gets_another_title_and_another_one_is_deleted() {
    let mut b = Bench::new(70, 24);
    b.server(Server::Title { title: Some("Old".into()) });
    b.write("/rename");
    assert!(b.press(KeyCode::Enter).is_empty() && b.sees("› /rename Old"));
    b.write(" and new");
    let wanted = Action::Rename { session: "s".into(), title: "Old and new".into() };
    assert_eq!(sent(&b.press(KeyCode::Enter)), Some(&wanted));

    b.write("/resume");
    b.press(KeyCode::Enter);
    list(&mut b);
    let delete = |b: &mut Bench| b.key(KeyCode::Char('x'), KeyModifiers::CONTROL);
    assert!(delete(&mut b).is_empty() && b.sees("This session is open"));
    b.press(KeyCode::Down);
    assert!(delete(&mut b).is_empty() && b.sees("Keep it"));
    b.press(KeyCode::Enter);
    assert!(b.sees("About other"), "back in the list");
    b.press(KeyCode::Down);
    list(&mut b);
    delete(&mut b);
    assert!(b.sees("Delete on the server: About other"), "a new list does not select another one");
    b.press(KeyCode::Down);
    assert_eq!(sent(&b.press(KeyCode::Enter)), Some(&Action::Delete { session: "other".into() }));
    notice(&mut b, "The session was not deleted: another one is a copy of it, and both would be lost");
    assert!(b.sees("! The session was not deleted") && b.sees("  would be lost") && b.sees("? keys"));
}

#[test]
fn going_back_brings_the_message_back() {
    let mut b = Bench::new(70, 24);
    b.write("/rew");
    assert!(!b.sees("/rewind"), "there is nothing to go back to");
    b.key(KeyCode::Char('c'), KeyModifiers::CONTROL);
    for (id, text) in [("1", "first"), ("2", "second [Image #4]")] {
        b.server(Server::Checkpoint { id: format!("c{id}"), place: Some((id.into(), false)), rewind: Some(true) });
        b.server(Server::TextReplaced { id: id.into(), role: Role::User, text: text.into() });
        b.text(&format!("a{id}"), Role::Assistant, "answer");
    }
    b.press(KeyCode::Esc);
    assert!(!b.sees("Go back to before"));
    b.press(KeyCode::Esc);
    assert!(b.sees("Go back to before"));
    b.press(KeyCode::Esc);
    b.write("/rewind");
    b.press(KeyCode::Enter);
    assert!(b.sees("Go back to before") && b.sees("› second"));
    assert_eq!(sent(&b.press(KeyCode::Enter)), Some(&Action::Rewind { checkpoint: "c2".into() }));
    b.write("draft");
    b.server(Server::Rewound { checkpoint: "c2".into() });
    assert!(b.sees("› second [Earlier image #4]") && b.sees("draft put away") && b.sees("first"));
}

#[test]
fn a_subagent_can_be_watched() {
    let mut b = Bench::new(70, 24);
    b.text("a", Role::Assistant, "I am the parent");
    let mut child = |event| {
        b.app.apply(Envelope { generation: 1, session: Some("kid".into()), event }, b.now);
    };
    child(Server::Opened { title: Some("Look around".into()), cwd: "/work".into(), parent: Some("s".into()) });
    child(Server::TextReplaced { id: "k".into(), role: Role::Assistant, text: "I am the child".into() });
    b.write("/agents");
    b.press(KeyCode::Enter);
    b.press(KeyCode::Enter);
    assert!(b.sees("I am the child") && b.sees("You see Look around") && !b.sees("I am the parent"));
    assert!(b.press(KeyCode::Esc).is_empty());
    assert!(b.sees("I am the parent") && !b.sees("I am the child"));
}

#[test]
fn a_copy_of_the_session_is_opened() {
    let mut b = Bench::new(70, 24);
    b.write("/fork");
    assert_eq!(sent(&b.press(KeyCode::Enter)), Some(&Action::Fork));
}

// Images.

#[test]
fn images_are_sent_with_their_marks() {
    let image = |data: &str| Image { media: "image/png".into(), data: data.into() };
    let mut b = Bench::new(70, 24);
    let paste = |b: &mut Bench, text: &str| b.app.handle(Event::Paste(text.into()), b.now);
    assert_eq!(b.key(KeyCode::Char('v'), KeyModifiers::CONTROL), [Effect::PasteImage]);
    b.app.attach(Some(image("one")), b.now);
    let effects = paste(&mut b, "/tmp/two.png");
    assert_eq!(effects, [Effect::Attach { path: "/tmp/two.png".into(), text: "/tmp/two.png".into() }]);
    b.app.attach(Some(image("two")), b.now);
    b.app.attach(Some(image("three")), b.now);
    assert!(b.sees("› [Image #1] [Image #2] [Image #3]"));
    // The space, and then the whole mark.
    b.press(KeyCode::Backspace);
    b.press(KeyCode::Backspace);
    let effects = b.press(KeyCode::Enter);
    let Some(Action::Prompt { text, images, .. }) = sent(&effects) else { panic!("{effects:?}") };
    assert_eq!((text.as_str(), images.as_slice()), ("[Image #1] [Image #2]", &[image("one"), image("two")][..]));
    assert!(effects.contains(&Effect::Remember("[Earlier image #1] [Earlier image #2]".into())));

    // One that did not arrive can be edited, and still has them.
    b.generation = 2;
    b.connect(None);
    b.key(KeyCode::Char('e'), KeyModifiers::ALT);
    assert!(b.sees("› [Image #4] [Image #5]"));
    let effects = b.press(KeyCode::Enter);
    assert!(matches!(sent(&effects), Some(Action::Prompt { images, .. }) if images.len() == 2));

    // The history does not promise one that is gone.
    b.app.attach(Some(image("four")), b.now);
    b.write("look");
    b.key(KeyCode::Char('c'), KeyModifiers::CONTROL);
    b.write("other");
    b.press(KeyCode::Enter);
    b.press(KeyCode::Up);
    b.press(KeyCode::Up);
    assert!(b.sees("› [Earlier image #6] look"));
}

// The whole screen for one entry.

#[test]
fn an_entry_can_be_read_and_searched_as_a_whole() {
    let mut b = Bench::new(60, 12);
    b.text("a", Role::Assistant, "before");
    let patch = ToolPatch {
        title: Some("make".into()),
        content: Some(vec![ToolContent::output(lines("out", 3_000))]),
        ..ToolPatch::default()
    };
    b.server(Server::Tool { id: "t".into(), patch });
    b.rows();
    b.key(KeyCode::Char('t'), KeyModifiers::CONTROL);
    assert!(b.sees("2 of 2") && b.sees("out 0") && b.sees("/3001"));
    b.press(KeyCode::Char('/'));
    b.write("OUT 299");
    b.press(KeyCode::Enter);
    assert!(b.sees("out 299") && b.sees("1 of 11 matches"));
    b.press(KeyCode::Char('N'));
    assert!(b.sees("out 2999") && b.sees("11 of 11"));
    b.press(KeyCode::Char('/'));
    b.write("bEf");
    b.press(KeyCode::Enter);
    assert!(b.sees("no bEf here"));
    b.press(KeyCode::Char('n'));
    assert!(b.sees("1 of 2") && b.sees("1 of 1 matches"));
    assert!(b.sees("1 of 2") && b.sees("before"));
    assert_eq!(b.press(KeyCode::Char('y')).last(), Some(&Effect::Copy("before".into())));
    b.press(KeyCode::Esc);
    assert!(b.sees("1 of 2"), "the first one ends the search");
    b.press(KeyCode::Char('q'));
    assert!(b.sees("Ask the agent"));
}

// Keys.

#[test]
fn vim_writes_and_stops() {
    let mut b = Bench::new(60, 20);
    b.write("/vim");
    b.press(KeyCode::Enter);
    b.server(Server::Activity { activity: Activity::Running });
    b.write("one two");
    assert!(b.press(KeyCode::Esc).is_empty() && b.sees("NORMAL"), "it does not stop the work");
    b.write("bD");
    assert!(b.sees("› one") && !b.sees("two"));
    assert_eq!(sent(&b.press(KeyCode::Esc)), Some(&Action::Cancel));
    assert!(sent(&b.press(KeyCode::Enter)).is_some());
    b.write("dd");
    assert!(b.sees("› dd") && !b.sees("NORMAL"), "the next prompt is written at once");
}

#[test]
fn chosen_keys_are_used_and_shown() {
    let chosen = [("view".to_owned(), vec!["f2".to_owned()]), ("stash".to_owned(), vec!["alt+s".to_owned()])];
    let options = Options { keys: Keys::new(&chosen.into()).unwrap(), ..Options::default() };
    let mut b = Bench::with(80, 40, options, Instant::now());
    b.write("draft");
    b.key(KeyCode::Char('s'), KeyModifiers::ALT);
    assert!(b.sees("draft put away  Alt+S"));
    b.press(KeyCode::F(1));
    assert!(b.sees("  F2 ") && b.sees("  Alt+S ") && !b.sees("Ctrl+T"));
}

#[test]
fn the_help_can_be_scrolled() {
    let mut b = Bench::new(80, 12);
    b.press(KeyCode::Char('?'));
    assert!(b.sees("Enter") && b.sees("show the rest") && !b.sees("Drag"));
    b.press(KeyCode::PageDown);
    b.press(KeyCode::PageDown);
    assert!(b.sees("Drag"));
    b.press(KeyCode::Char('x'));
    assert!(b.sees("Ask the agent"));
}

#[test]
fn colors_of_a_command_are_shown_and_nothing_else_of_them() {
    let mut b = Bench::new(60, 20);
    let patch = ToolPatch {
        title: Some("test".into()),
        content: Some(vec![ToolContent::output("\u{1b}[31mred\u{1b}[0m plain")]),
        ..ToolPatch::default()
    };
    b.server(Server::Tool { id: "t".into(), patch });
    assert!(b.sees("red plain"));
}
