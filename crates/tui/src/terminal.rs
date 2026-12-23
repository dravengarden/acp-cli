//! The interface in a terminal of its own.

use std::io::{self, Write, stdout};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use acp_cli_core::backend::Connection;
use acp_cli_core::event::Request;
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use crossterm::cursor::Show;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste, EnableFocusChange,
    EnableMouseCapture, Event, EventStream, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::style::Print;
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen, SetTitle,
    disable_raw_mode, enable_raw_mode,
};
use crossterm::{execute, queue};
use futures::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use terminal_colorsaurus::{QueryOptions, ThemeMode, theme_mode};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::app::{App, Effect, Options};
use crate::theme::{Background, Theme, syntax};

/// Text of the server is shown this often at most. Keys are answered at once.
const FRAME: Duration = Duration::from_millis(16);
/// Events taken in before the terminal gets a turn.
const BATCH: usize = 512;
/// Files offered for `@`.
const FILES: usize = 50_000;

#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// `None` asks the terminal.
    pub background: Option<Background>,
    /// Where to look for files that are mentioned with `@`.
    pub files: Option<PathBuf>,
}

/// Restores the terminal when it is dropped.
struct Screen;

impl Screen {
    fn open() -> io::Result<Self> {
        enable_raw_mode()?;
        let screen = Self;
        execute!(
            stdout(),
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste,
            EnableFocusChange,
            // Terminals that do not know this ignore it.
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
        Ok(screen)
    }

    fn close() {
        // Nothing can be done if this fails.
        let _ = execute!(
            stdout(),
            PopKeyboardEnhancementFlags,
            DisableFocusChange,
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen,
            SetTitle(""),
            Show
        );
        let _ = disable_raw_mode();
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        Self::close();
    }
}

/// Reads the terminal in a task of its own. Only that task may poll the stream, because the stream forgets a second waker.
struct Keys {
    events: mpsc::Receiver<io::Result<Event>>,
    task: JoinHandle<()>,
}

impl Keys {
    fn read() -> Self {
        let (sender, events) = mpsc::channel(BATCH);
        let task = tokio::spawn(async move {
            let mut stream = EventStream::new();
            while let Some(event) = stream.next().await {
                if sender.send(event).await.is_err() {
                    return;
                }
            }
        });
        Self { events, task }
    }

    /// Stop reading, so that another program can.
    async fn stop(&mut self) {
        self.task.abort();
        // It was cancelled, which is what we want.
        let _ = (&mut self.task).await;
    }
}

/// What the interface needs from the machine it runs on.
struct Host {
    /// `None` while another program has the terminal.
    screen: Option<Screen>,
    terminal: Terminal<CrosstermBackend<io::BufWriter<io::Stdout>>>,
    keys: Keys,
    title: String,
    root: Option<PathBuf>,
    found: mpsc::Sender<Vec<String>>,
}

impl Host {
    fn draw(&mut self, app: &mut App, now: Instant) -> io::Result<()> {
        app.tick(now);
        queue!(self.terminal.backend_mut(), BeginSynchronizedUpdate)?;
        self.terminal.draw(|frame| app.draw(frame, now))?;
        let title = app.title();
        if title != self.title {
            queue!(self.terminal.backend_mut(), SetTitle(&title))?;
            self.title = title;
        }
        execute!(self.terminal.backend_mut(), EndSynchronizedUpdate)
    }

    /// Returns whether to go on.
    async fn carry_out(&mut self, effect: Effect, app: &mut App, requests: &mpsc::Sender<Request>) -> io::Result<bool> {
        match effect {
            Effect::Send(request) => {
                // The backend is gone if this fails, and then it has said so.
                let _ = requests.send(request).await;
            }
            Effect::Copy(text) => copy(&text, self.terminal.backend_mut())?,
            Effect::Notify(_) => execute!(self.terminal.backend_mut(), Print('\x07'))?,
            Effect::Repaint => repaint(&mut self.terminal)?,
            Effect::ListFiles => {
                // Taken, so that it happens once.
                if let Some(root) = self.root.take() {
                    let found = self.found.clone();
                    std::thread::spawn(move || found.blocking_send(list_files(&root)));
                }
            }
            Effect::Edit(text) => {
                // The editor must be the only one that reads the terminal.
                self.keys.stop().await;
                drop(self.screen.take());
                let edited = edit(&text);
                self.screen = Some(Screen::open()?);
                self.keys = Keys::read();
                repaint(&mut self.terminal)?;
                app.edited(edited.ok().flatten().as_deref(), Instant::now());
            }
            Effect::Quit => return Ok(false),
        }
        Ok(true)
    }
}

/// Show a connection until the user leaves.
///
/// # Errors
/// If the terminal fails.
pub async fn run(connection: Connection, settings: Settings) -> io::Result<()> {
    let Connection { requests, mut events } = connection;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        Screen::close();
        hook(info);
    }));
    let background = settings.background.unwrap_or_else(ask_background);
    std::thread::spawn(syntax);

    let mut app = App::new(Theme::new(background), Options { files: settings.files.is_some() }, Instant::now());
    let (found, mut files) = mpsc::channel(1);
    let mut host = Host {
        screen: Some(Screen::open()?),
        terminal: Terminal::new(CrosstermBackend::new(io::BufWriter::with_capacity(64 * 1024, stdout())))?,
        keys: Keys::read(),
        title: String::new(),
        root: settings.files,
        found,
    };
    let (mut hangup, mut terminate) = (signal(SignalKind::hangup())?, signal(SignalKind::terminate())?);
    let (mut typed, mut batch) = (Vec::with_capacity(BATCH), Vec::with_capacity(BATCH));
    let mut connected = true;
    let (mut drawn, mut due) = (Instant::now(), Some(Instant::now()));

    loop {
        let now = Instant::now();
        if due.is_some_and(|at| at <= now) {
            host.draw(&mut app, now)?;
            (drawn, due) = (now, app.wake(now));
        }
        let sleep = async {
            match due {
                Some(at) => tokio::time::sleep_until(at.into()).await,
                None => std::future::pending().await,
            }
        };
        let mut effects = Vec::new();
        tokio::select! {
            biased;
            _ = hangup.recv() => return Ok(()),
            _ = terminate.recv() => return Ok(()),
            count = host.keys.events.recv_many(&mut typed, BATCH) => {
                if count == 0 {
                    return Ok(());
                }
                let now = Instant::now();
                // What was typed or scrolled meanwhile needs one frame, not one each.
                for event in typed.drain(..) {
                    effects.extend(app.handle(event?, now));
                }
                due = Some(now);
            }
            count = events.recv_many(&mut batch, BATCH), if connected => {
                connected = count > 0;
                let now = Instant::now();
                for envelope in batch.drain(..) {
                    effects.extend(app.apply(envelope, now));
                }
                let next = (drawn + FRAME).max(now);
                due = Some(due.map_or(next, |due| due.min(next)));
            }
            Some(list) = files.recv() => {
                app.files(list);
                due = Some(Instant::now());
            }
            () = sleep => {}
        }
        for effect in effects {
            if !host.carry_out(effect, &mut app, &requests).await? {
                return Ok(());
            }
        }
    }
}

/// Draw everything with the next frame. `Terminal::clear` would ask the terminal for its cursor and fail without an answer.
fn repaint<W: Write>(terminal: &mut Terminal<CrosstermBackend<W>>) -> io::Result<()> {
    let size = terminal.size()?;
    terminal.resize(Rect::new(0, 0, size.width, size.height))
}

fn ask_background() -> Background {
    let mut options = QueryOptions::default();
    options.timeout = Duration::from_millis(500);
    match theme_mode(options) {
        Ok(ThemeMode::Light) => Background::Light,
        _ => Background::Dark,
    }
}

/// Copy through the terminal, which also works over SSH. Terminal.app does not support that, but its system has a command.
fn copy(text: &str, terminal: &mut impl Write) -> io::Result<()> {
    if cfg!(target_os = "macos")
        && std::env::var_os("SSH_TTY").is_none()
        && let Ok(mut child) = Command::new("pbcopy").stdin(Stdio::piped()).spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes())?;
        }
        return child.wait().map(drop);
    }
    execute!(terminal, Print(format_args!("\x1b]52;c;{}\x07", BASE64_STANDARD.encode(text))))
}

/// `None` if the editor reports a failure.
fn edit(text: &str) -> io::Result<Option<String>> {
    let mut file = tempfile::Builder::new().prefix("prompt-").suffix(".md").tempfile()?;
    file.write_all(text.as_bytes())?;
    file.flush()?;
    let editor = ["VISUAL", "EDITOR"].iter().find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()));
    // The variable may contain arguments, so a shell has to read it.
    let command = format!("{} \"$1\"", editor.as_deref().unwrap_or("vi"));
    let status = Command::new("sh").arg("-c").arg(command).arg("sh").arg(file.path()).status()?;
    if !status.success() {
        return Ok(None);
    }
    // Editors replace the file, so it has to be opened again.
    Ok(Some(acp_cli_core::text::clean(&std::fs::read_to_string(file.path())?).into_owned()))
}

fn list_files(root: &std::path::Path) -> Vec<String> {
    let walk = ignore::WalkBuilder::new(root).hidden(false).filter_entry(|e| e.file_name() != ".git").build();
    let mut files: Vec<String> = walk
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .filter_map(|e| Some(acp_cli_core::text::reveal(e.path().strip_prefix(root).ok()?.to_str()?)))
        .take(FILES)
        .collect();
    files.sort_unstable();
    files
}
