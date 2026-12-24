//! The interface in a terminal of its own.

use std::io::{self, Write, stdout};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use acp_cli_core::backend::Connection;
use acp_cli_core::event::{Envelope, Request};
use acp_cli_core::history::History;
use acp_cli_core::model::{Image, Link};
use acp_cli_core::servers::{Server, Store};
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
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::{Frame, Terminal, TerminalOptions, Viewport};
use terminal_colorsaurus::{QueryOptions, ThemeMode, theme_mode};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::app::{App, Effect, Options};
use crate::inline::Place;
use crate::keys::Keys;
use crate::servers::{Intent, Servers};
use crate::theme::{Background, Theme, syntax};

/// Text of the server is shown this often at most. Keys are answered at once.
const FRAME: Duration = Duration::from_millis(16);
/// Events taken in before the terminal gets a turn.
const BATCH: usize = 512;
/// Files offered for `@`.
const FILES: usize = 50_000;
/// How long a backend may take to end. A program gets a chance to save its work, and is killed a little earlier than this.
const ENDING: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// Where to look for files that are mentioned with `@`.
    pub files: Option<PathBuf>,
    /// There are other servers to choose from.
    pub servers: bool,
    /// Write with the keys of Vim.
    pub vim: bool,
    pub keys: Keys,
    /// Where prompts are kept. Without it they are forgotten at the end.
    pub history: Option<History>,
}

/// How a session on the screen ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The user wants another server, and not to quit.
    pub servers: bool,
    /// Who was logged in, as the server says it.
    pub account: Option<String>,
    pub needs_login: bool,
}

/// The time a program has to give out the image in the clipboard.
const CLIPBOARD: Duration = Duration::from_secs(3);

/// Whether the alternate screen is shown. Leaving it twice would move the cursor.
static FULL: AtomicBool = AtomicBool::new(false);

/// Restores the terminal when it is dropped.
struct Screen;

impl Screen {
    fn open() -> io::Result<Self> {
        enable_raw_mode()?;
        let screen = Self;
        execute!(stdout(), EnableBracketedPaste, EnableFocusChange, enhance())?;
        Ok(screen)
    }

    /// Show the alternate screen, or the usual one.
    fn full(on: bool) -> io::Result<()> {
        if FULL.swap(on, Ordering::Relaxed) == on {
            return Ok(());
        }
        if on {
            // Each screen has its own flags for the keyboard.
            execute!(stdout(), EnterAlternateScreen, EnableMouseCapture, enhance())
        } else {
            execute!(stdout(), PopKeyboardEnhancementFlags, DisableMouseCapture, LeaveAlternateScreen)
        }
    }

    fn close() {
        // Nothing can be done if this fails.
        let _ = Self::full(false);
        let _ = execute!(
            stdout(),
            PopKeyboardEnhancementFlags,
            DisableFocusChange,
            DisableBracketedPaste,
            SetTitle(""),
            Show
        );
        let _ = disable_raw_mode();
    }
}

/// Terminals that do not know this ignore it.
fn enhance() -> PushKeyboardEnhancementFlags {
    PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
}

impl Drop for Screen {
    fn drop(&mut self) {
        Self::close();
    }
}

/// Reads the terminal in a task of its own. Only that task may poll the stream, because the stream forgets a second waker.
struct Input {
    events: mpsc::Receiver<io::Result<Event>>,
    task: JoinHandle<()>,
}

impl Input {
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

type Screenful = Terminal<CrosstermBackend<io::BufWriter<io::Stdout>>>;

/// The terminal of the process. It shows one thing after the other, and is restored when it is closed or dropped.
pub struct Console {
    /// `None` while another program has the terminal.
    screen: Option<Screen>,
    terminal: Screenful,
    /// Where the interface is if it has no screen of its own.
    place: Option<Place>,
    input: Input,
    title: String,
    theme: Theme,
    hangup: Signal,
    terminate: Signal,
    /// Ctrl+C in a program that has the terminal reaches us, too. Having a handler is enough to survive it.
    _interrupt: Signal,
    /// Backends that still end.
    ending: Vec<JoinHandle<()>>,
}

impl Console {
    /// Take the terminal. Needs a running tokio runtime. No `background` asks the terminal for it. With `inline` a
    /// connection is shown below what is already in the terminal, and stays there.
    ///
    /// # Errors
    /// If the terminal fails.
    pub fn open(background: Option<Background>, inline: bool) -> io::Result<Self> {
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            Screen::close();
            hook(info);
        }));
        let mut theme = Theme::new(background.unwrap_or_else(ask_background));
        // The console of Linux shows a part of what it does not know.
        theme.links = !matches!(std::env::var("TERM").as_deref(), Ok("linux" | "dumb") | Err(_));
        std::thread::spawn(syntax);
        let screen = Screen::open()?;
        // Before anything else reads what the terminal says.
        let place = if inline { Some(Place::find(&mut stdout())?) } else { None };
        Ok(Self {
            screen: Some(screen),
            terminal: terminal(place.as_ref().map_or(Viewport::Fullscreen, Place::viewport))?,
            place,
            input: Input::read(),
            title: String::new(),
            theme,
            hangup: signal(SignalKind::hangup())?,
            terminate: signal(SignalKind::terminate())?,
            _interrupt: signal(SignalKind::interrupt())?,
            ending: Vec::new(),
        })
    }

    /// Give the terminal back, and wait a moment for programs that are still ending.
    pub async fn close(mut self) {
        drop(self.screen.take());
        let ending = futures::future::join_all(std::mem::take(&mut self.ending));
        // What takes longer is ended with the process.
        let _ = tokio::time::timeout(ENDING, ending).await;
    }

    /// Let the user choose among the saved servers. `None` if they quit.
    ///
    /// # Errors
    /// If the terminal fails.
    pub async fn choose(
        &mut self,
        store: &Store,
        found: Vec<Server>,
        message: Option<String>,
    ) -> io::Result<Option<Server>> {
        let loaded = store.load();
        let mut servers = Servers::new(self.theme, loaded.as_ref().cloned().unwrap_or_default(), found);
        if let Some(message) = loaded.err().map(|e| e.to_string()).or(message) {
            servers.fail(message);
        }
        self.enter(true)?;
        repaint(&mut self.terminal)?;
        loop {
            self.show("acp-cli", |frame| servers.draw(frame))?;
            let event = tokio::select! {
                biased;
                _ = self.hangup.recv() => return Ok(None),
                _ = self.terminate.recv() => return Ok(None),
                event = self.input.events.recv() => match event {
                    Some(event) => event?,
                    None => return Ok(None),
                },
            };
            let Some(intent) = servers.handle(&event) else { continue };
            let (changed, then) = match intent {
                Intent::Quit => return Ok(None),
                Intent::Connect(server) => return Ok(Some(server)),
                Intent::Save { old, server, connect } => {
                    (store.save(old.as_deref(), &server), connect.then_some(server))
                }
                Intent::Remove(name) => (store.remove(&name), None),
                Intent::Default(name) => (store.set_default(name.as_deref()), None),
            };
            match changed.and_then(|()| store.load()) {
                Ok(catalog) => servers.show(catalog),
                Err(e) => {
                    servers.fail(e.to_string());
                    continue;
                }
            }
            if then.is_some() {
                return Ok(then);
            }
        }
    }

    /// Show a connection until the user leaves it. The connection then ends by itself; [`Console::close`] waits for that.
    ///
    /// # Errors
    /// If the terminal fails.
    pub async fn run(&mut self, connection: Connection, settings: Settings) -> io::Result<Outcome> {
        let Connection { requests, mut events } = connection;
        let Settings { files, servers, vim, keys, history } = settings;
        let prompts = history.as_ref().map(History::load).transpose();
        let options = Options {
            files: files.is_some(),
            servers,
            images: true,
            vim,
            keys,
            history: prompts.as_ref().ok().cloned().flatten().unwrap_or_default(),
        };
        let mut app = App::new(self.theme, options, Instant::now());
        if let Err(e) = prompts {
            app.toast(format!("Earlier prompts cannot be read: {e}"), Instant::now());
        }
        self.enter(self.place.is_none())?;
        if self.place.is_none() {
            repaint(&mut self.terminal)?;
        }
        let result = self.session(&mut app, &requests, &mut events, files, history.as_ref()).await;
        self.finish(&mut app)?;
        drop(requests);
        self.ending.push(tokio::spawn(async move { while events.recv().await.is_some() {} }));
        let client = app.client();
        Ok(Outcome {
            servers: result?,
            account: client.account().map(str::to_owned),
            needs_login: client.link() == &Link::NeedsLogin,
        })
    }

    /// Returns whether the user wants another server.
    async fn session(
        &mut self,
        app: &mut App,
        requests: &mpsc::Sender<Request>,
        events: &mut mpsc::Receiver<Envelope>,
        mut root: Option<PathBuf>,
        history: Option<&History>,
    ) -> io::Result<bool> {
        let (found, mut files) = mpsc::channel(1);
        let (pasted, mut images) = mpsc::channel(1);
        let (mut typed, mut batch) = (Vec::with_capacity(BATCH), Vec::with_capacity(BATCH));
        let mut connected = true;
        let (mut drawn, mut due) = (Instant::now(), Some(Instant::now()));
        loop {
            let now = Instant::now();
            if due.is_some_and(|at| at <= now) {
                app.tick(now);
                self.show_app(app, now)?;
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
                _ = self.hangup.recv() => return Ok(false),
                _ = self.terminate.recv() => return Ok(false),
                count = self.input.events.recv_many(&mut typed, BATCH) => {
                    if count == 0 {
                        return Ok(false);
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
                Some(image) = images.recv() => {
                    app.attach(image, Instant::now());
                    due = Some(Instant::now());
                }
                () = sleep => {}
            }
            for effect in effects {
                match effect {
                    Effect::Quit => return Ok(false),
                    Effect::Servers => return Ok(true),
                    Effect::ListFiles => {
                        // Taken, so that it happens once.
                        if let Some(root) = root.take() {
                            let found = found.clone();
                            std::thread::spawn(move || found.blocking_send(list_files(&root)));
                        }
                    }
                    Effect::PasteImage => {
                        let pasted = pasted.clone();
                        // Nobody wants a second one if this one is on its way.
                        tokio::spawn(async move { pasted.try_send(clipboard().await) });
                    }
                    Effect::Remember(prompt) => {
                        if let Some(Err(e)) = history.map(|h| h.add(&prompt)) {
                            app.toast(format!("The prompt was not kept: {e}"), Instant::now());
                        }
                    }
                    effect => {
                        if let Some(Effect::Send(request)) = self.carry_out(effect, app).await? {
                            // The backend is gone if this fails, and then it has said so.
                            let _ = requests.send(request).await;
                        }
                    }
                }
            }
        }
    }

    /// Show the alternate screen, or the usual one with the interface at its end.
    fn enter(&mut self, full: bool) -> io::Result<()> {
        if FULL.load(Ordering::Relaxed) == full {
            return Ok(());
        }
        Screen::full(full)?;
        let viewport = match &mut self.place {
            Some(place) if !full => {
                // It has to make room again.
                place.height = 0;
                place.viewport()
            }
            _ => Viewport::Fullscreen,
        };
        self.terminal = terminal(viewport)?;
        if full { repaint(&mut self.terminal) } else { Ok(()) }
    }

    fn show_app(&mut self, app: &mut App, now: Instant) -> io::Result<()> {
        let title = app.title();
        let size = self.terminal.size()?;
        if self.place.is_some() {
            app.inline(size.height);
        }
        self.enter(self.place.is_none() || app.is_full())?;
        if let Some(place) = self.place.as_mut().filter(|_| !app.is_full()) {
            queue!(self.terminal.backend_mut(), BeginSynchronizedUpdate)?;
            let size = (size.width, size.height);
            let lost = place.size != size;
            if lost {
                // This clears the screen if there are fewer columns, so nothing may be printed before.
                self.terminal.resize(Rect::new(0, 0, size.0, 1))?;
                place.clear(self.terminal.backend_mut(), size)?;
                app.reprint();
            }
            let mut rows = app.finished(size.0, false);
            if lost {
                // The rest is still above.
                rows.drain(..rows.len().saturating_sub(usize::from(size.1)));
            }
            let height = app.wanted(size.0, now);
            if !rows.is_empty() || height != place.height {
                let area = place.make_room(self.terminal.backend_mut(), &rows, height, self.theme.links)?;
                self.terminal.resize(area)?;
            }
        }
        self.show(&title, |frame| app.draw(frame, now))
    }

    /// Leave a connection. Without a screen of its own what it showed stays in the terminal.
    fn finish(&mut self, app: &mut App) -> io::Result<()> {
        if self.place.is_none() {
            return Ok(());
        }
        self.enter(false)?;
        let Some(place) = &mut self.place else { return Ok(()) };
        let rows = app.finished(place.size.0, true);
        let out = self.terminal.backend_mut();
        place.make_room(out, &rows, 1, self.theme.links)?;
        place.leave(out)?;
        Write::flush(out)
    }

    fn show(&mut self, title: &str, draw: impl FnOnce(&mut Frame)) -> io::Result<()> {
        queue!(self.terminal.backend_mut(), BeginSynchronizedUpdate)?;
        self.terminal.draw(draw)?;
        if title != self.title {
            queue!(self.terminal.backend_mut(), SetTitle(title))?;
            title.clone_into(&mut self.title);
        }
        execute!(self.terminal.backend_mut(), EndSynchronizedUpdate)
    }

    /// Do what the app asks for, and return what follows from it.
    async fn carry_out(&mut self, effect: Effect, app: &mut App) -> io::Result<Option<Effect>> {
        match effect {
            Effect::Copy(text) => copy(&text, self.terminal.backend_mut())?,
            Effect::Notify(_) => execute!(self.terminal.backend_mut(), Print('\x07'))?,
            Effect::Repaint => match &mut self.place {
                // As if the terminal had another size.
                Some(place) if !app.is_full() => place.size = (0, 0),
                _ => repaint(&mut self.terminal)?,
            },
            Effect::Attach { path, text } => match Image::load(&path) {
                Ok(image) => app.attach(Some(image), Instant::now()),
                Err(_) => app.insert(&text),
            },
            Effect::Edit(text) => {
                let edited = self.lend(move || edit(&text)).await?;
                app.edited(edited.ok().flatten().as_deref(), Instant::now());
            }
            Effect::Run { command, environment } => {
                let succeeded = self.lend(move || start(&command, environment)).await?;
                return Ok(Some(app.ran(succeeded)));
            }
            Effect::Browse(address) => {
                if browse(&address) {
                    app.toast("Opened in the browser", Instant::now());
                } else {
                    copy(&address, self.terminal.backend_mut())?;
                    app.toast("No browser here. The address is copied", Instant::now());
                }
            }
            effect @ (Effect::Send(_)
            | Effect::ListFiles
            | Effect::PasteImage
            | Effect::Remember(_)
            | Effect::Servers
            | Effect::Quit) => return Ok(Some(effect)),
        }
        Ok(None)
    }

    /// Let another program have the terminal. It must be the only one that reads it.
    async fn lend<T: Send + 'static>(&mut self, work: impl FnOnce() -> T + Send + 'static) -> io::Result<T> {
        self.input.stop().await;
        if let Some(place) = &mut self.place {
            place.leave(self.terminal.backend_mut())?;
            Write::flush(self.terminal.backend_mut())?;
        }
        drop(self.screen.take());
        let result = tokio::task::spawn_blocking(work).await;
        self.screen = Some(Screen::open()?);
        if self.place.is_some() {
            // The program may have written something.
            self.place = Some(Place::find(&mut stdout())?);
        }
        self.enter(self.place.is_none())?;
        self.input = Input::read();
        if self.place.is_none() {
            repaint(&mut self.terminal)?;
        }
        result.map_err(io::Error::other)
    }
}

fn terminal(viewport: Viewport) -> io::Result<Screenful> {
    let backend = CrosstermBackend::new(io::BufWriter::with_capacity(64 * 1024, stdout()));
    Terminal::with_options(backend, TerminalOptions { viewport })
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

/// The image in the clipboard of this machine.
async fn clipboard() -> Option<Image> {
    let commands: &[&[&str]] = if cfg!(target_os = "macos") {
        &[&["osascript", "-e", "get the clipboard as «class PNGf»"]]
    } else {
        &[&["wl-paste", "-t", "image/png"], &["xclip", "-selection", "clipboard", "-t", "image/png", "-o"]]
    };
    for command in commands {
        let mut program = tokio::process::Command::new(command[0]);
        program.args(&command[1..]).stdin(Stdio::null()).kill_on_drop(true);
        let Ok(Ok(output)) = tokio::time::timeout(CLIPBOARD, program.output()).await else { continue };
        let bytes = if cfg!(target_os = "macos") { from_script(&output.stdout) } else { Some(output.stdout) };
        if let Some(image) = bytes.and_then(|b| Image::new(&b).ok()) {
            return Some(image);
        }
    }
    None
}

/// The bytes in `«data PNGf89504E47…»`.
fn from_script(output: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(output).ok()?;
    let digits = text.split_once("PNGf")?.1.split_once('»')?.0;
    let byte = |pair: &[u8]| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok();
    digits.as_bytes().chunks(2).map(byte).collect()
}

/// Run a program in the terminal and return whether it succeeded.
fn start(command: &[String], environment: Vec<(String, String)>) -> bool {
    let Some((program, arguments)) = command.split_first() else { return false };
    println!("Running {}", acp_cli_core::text::reveal(&command.join(" ")));
    match Command::new(program).args(arguments).envs(environment).status() {
        Ok(status) => status.success(),
        Err(_) => false,
    }
}

/// Open an address in the browser of this machine. Returns whether that is possible.
fn browse(address: &str) -> bool {
    let is_web =
        ["https://", "http://"].iter().any(|s| address.get(..s.len()).is_some_and(|a| a.eq_ignore_ascii_case(s)));
    let set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    let program = match () {
        // The browser would open where nobody sees it.
        () if !is_web || set("SSH_CONNECTION") => return false,
        () if cfg!(target_os = "macos") => "open",
        () if set("WAYLAND_DISPLAY") || set("DISPLAY") => "xdg-open",
        () => return false,
    };
    let quiet = Stdio::null;
    let child = Command::new(program).arg(address).stdin(quiet()).stdout(quiet()).stderr(quiet()).spawn();
    child.map(|mut child| std::thread::spawn(move || child.wait())).is_ok()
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

fn list_files(root: &Path) -> Vec<String> {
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
