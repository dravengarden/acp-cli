//! `acp-cli` in a pseudo terminal, with a screen that understands what it prints.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

pub struct Screen {
    parser: vt100::Parser,
    /// Everything that was printed.
    pub raw: Vec<u8>,
    /// Finished frames.
    pub frames: usize,
    /// A frame has begun and not ended, so the screen is neither the old one nor the new one.
    drawing: bool,
}

impl Screen {
    fn text(&self) -> String {
        self.parser.screen().contents().lines().map(str::trim_end).collect::<Vec<_>>().join("\n")
    }
}

type Keys = Arc<Mutex<Box<dyn Write + Send>>>;
type Shared = Arc<(Mutex<Screen>, Condvar)>;

pub struct Terminal {
    pub child: Box<dyn Child + Send + Sync>,
    master: Box<dyn MasterPty + Send>,
    keys: Keys,
    screen: Shared,
}

/// The agent for tests. Cargo builds it with the tests of the whole workspace.
pub fn agent() -> PathBuf {
    let agent = Path::new(env!("CARGO_BIN_EXE_acp-cli")).with_file_name("scripted-agent");
    assert!(agent.exists(), "build it first: cargo build -p acp-cli-acp --features scripted");
    agent
}

/// Run a command that needs no terminal, and return what it prints and whether it succeeds.
pub fn command(home: &Path, arguments: &[&str]) -> (String, bool) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_acp-cli"))
        .args(arguments)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .current_dir(home)
        .output()
        .unwrap();
    let text = [output.stdout, output.stderr].concat();
    (String::from_utf8(text).unwrap(), output.status.success())
}

const FRAME_START: &[u8] = b"\x1b[?2026h";
const FRAME_END: &[u8] = b"\x1b[?2026l";

impl Terminal {
    pub fn start(arguments: &[&str], columns: u16, rows: u16) -> Self {
        Self::start_in(Path::new(env!("CARGO_MANIFEST_DIR")), arguments, columns, rows)
    }

    /// The directory is the home of the user, too.
    pub fn start_in(home: &Path, arguments: &[&str], columns: u16, rows: u16) -> Self {
        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_acp-cli"));
        command.args(arguments);
        command.args(["--theme", "dark"]);
        Self::spawn(home, command, columns, rows)
    }

    /// With one more variable in the environment.
    pub fn start_with(home: &Path, arguments: &[&str], variable: (&str, &str)) -> Self {
        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_acp-cli"));
        command.args(arguments);
        command.args(["--theme", "dark"]);
        command.env(variable.0, variable.1);
        Self::spawn(home, command, 100, 30)
    }

    /// Run a script of the shell, in which `$0` is the program.
    pub fn start_shell(script: &str, columns: u16, rows: u16) -> Self {
        let mut command = CommandBuilder::new("sh");
        command.args(["-c", script, env!("CARGO_BIN_EXE_acp-cli")]);
        Self::spawn(Path::new(env!("CARGO_MANIFEST_DIR")), command, columns, rows)
    }

    fn spawn(home: &Path, mut command: CommandBuilder, columns: u16, rows: u16) -> Self {
        let size = PtySize { rows, cols: columns, pixel_width: 0, pixel_height: 0 };
        let pair = native_pty_system().openpty(size).unwrap();
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        command.env_remove("NO_COLOR");
        command.env_remove("VISUAL");
        command.env("EDITOR", "printf 'from the editor' >");
        command.env("XDG_CONFIG_HOME", home.join("config"));
        command.env("XDG_STATE_HOME", home.join("state"));
        command.cwd(home);
        let child = pair.slave.spawn_command(command).unwrap();
        let mut output = pair.master.try_clone_reader().unwrap();
        let screen =
            Screen { parser: vt100::Parser::new(rows, columns, 10_000), raw: Vec::new(), frames: 0, drawing: false };
        let screen: Shared = Arc::new((Mutex::new(screen), Condvar::new()));
        let shared = screen.clone();
        let keys: Keys = Arc::new(Mutex::new(pair.master.take_writer().unwrap()));
        let answers = keys.clone();
        std::thread::spawn(move || {
            let mut bytes = vec![0; 65536];
            while let Ok(count @ 1..) = output.read(&mut bytes) {
                let mut screen = shared.0.lock().unwrap();
                let from = screen.raw.len().saturating_sub(FRAME_END.len() - 1);
                screen.parser.process(&bytes[..count]);
                screen.raw.extend_from_slice(&bytes[..count]);
                let frames = screen.raw[from..].windows(FRAME_END.len()).filter(|w| *w == FRAME_END).count();
                screen.frames += frames;
                let last = |mark: &[u8]| screen.raw[from..].windows(mark.len()).rposition(|w| w == mark);
                let (start, end) = (last(FRAME_START), last(FRAME_END));
                if start.or(end).is_some() {
                    screen.drawing = start > end;
                }
                // It asks where the cursor is.
                if bytes[..count].windows(4).any(|w| w == b"\x1b[6n") {
                    let (row, column) = screen.parser.screen().cursor_position();
                    write!(answers.lock().unwrap(), "\x1b[{};{}R", row + 1, column + 1).unwrap();
                }
                shared.1.notify_all();
            }
        });
        Self { child, master: pair.master, keys, screen }
    }

    pub fn send(&mut self, keys: &str) {
        let mut writer = self.keys.lock().unwrap();
        writer.write_all(keys.as_bytes()).unwrap();
        writer.flush().unwrap();
    }

    pub fn resize(&self, columns: u16, rows: u16) {
        self.screen.0.lock().unwrap().parser.screen_mut().set_size(rows, columns);
        self.master.resize(PtySize { rows, cols: columns, pixel_width: 0, pixel_height: 0 }).unwrap();
    }

    pub fn text(&self) -> String {
        self.screen.0.lock().unwrap().text()
    }

    /// What can be reached by scrolling up, with the screen.
    pub fn everything(&self) -> String {
        self.until("a whole frame", |_| true);
        let mut shared = self.screen.0.lock().unwrap();
        let screen = shared.parser.screen_mut();
        let columns = screen.size().1;
        screen.set_scrollback(usize::MAX);
        let mut lines = Vec::new();
        for above in (1..=screen.scrollback()).rev() {
            screen.set_scrollback(above);
            lines.extend(screen.rows(0, columns).next());
        }
        screen.set_scrollback(0);
        lines.extend(screen.rows(0, columns));
        lines.join("\n")
    }

    pub fn frames(&self) -> usize {
        self.screen.0.lock().unwrap().frames
    }

    /// Wait for a number of frames since the start.
    pub fn draws(&self, frames: usize) {
        let start = Instant::now();
        while self.frames() < frames {
            assert!(start.elapsed() < Duration::from_secs(10), "it draws nothing:\n{}", self.text());
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn printed(&self, bytes: &[u8]) -> bool {
        self.screen.0.lock().unwrap().raw.windows(bytes.len()).any(|w| w == bytes)
    }

    /// Wait until the screen looks as wanted, and return the time that took.
    pub fn until(&self, what: &str, wanted: impl Fn(&str) -> bool) -> Duration {
        let start = Instant::now();
        let mut screen = self.screen.0.lock().unwrap();
        loop {
            let text = screen.text();
            if !screen.drawing && wanted(&text) {
                return start.elapsed();
            }
            assert!(start.elapsed() < Duration::from_secs(30), "waited for {what}, but the screen is\n{text}");
            screen = self.screen.1.wait_timeout(screen, Duration::from_millis(200)).unwrap().0;
        }
    }

    pub fn sees(&self, text: &str) -> Duration {
        self.until(text, |screen| screen.contains(text))
    }

    pub fn quit(&mut self) {
        // The first may clear a draft or stop the work.
        for _ in 0..40 {
            if self.child.try_wait().unwrap().is_some() {
                return;
            }
            self.send("\x03");
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("it does not quit:\n{}", self.text());
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // It has ended already if the test succeeded.
        let _ = self.child.kill();
    }
}
