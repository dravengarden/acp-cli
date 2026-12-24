//! The prompts of the user, shared by all processes. Only the user can read the file.

use std::fs::File;
use std::io::{self, Write as _};
use std::path::PathBuf;

use crate::servers::{lock, read, replace};

const FILE: &str = "history.jsonl";
const LOCK: &str = ".history.lock";
/// Prompts that are kept.
const KEPT: usize = 1_000;
/// A longer prompt is not worth keeping.
const LONGEST: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct History {
    directory: PathBuf,
}

impl History {
    #[must_use]
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    /// The prompts, the last one at the end. What cannot be read is left out.
    ///
    /// # Errors
    /// If the file cannot be read.
    pub fn load(&self) -> io::Result<Vec<String>> {
        let text = read(&self.directory.join(FILE))?;
        let mut prompts: Vec<String> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        prompts.drain(..prompts.len().saturating_sub(KEPT));
        Ok(prompts)
    }

    /// # Errors
    /// If the file cannot be changed.
    pub fn add(&self, prompt: &str) -> io::Result<()> {
        if prompt.len() > LONGEST {
            return Ok(());
        }
        let _lock = lock(&self.directory, LOCK)?;
        let path = self.directory.join(FILE);
        let mut options = File::options();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&path)?;
        file.write_all(format!("{}\n", serde_json::to_string(prompt)?).as_bytes())?;
        // Rarely, because it writes everything again.
        if file.metadata()?.len() > 4 * 1024 * 1024 || read(&path)?.lines().count() > 2 * KEPT {
            let mut lines = String::new();
            for prompt in self.load()?.iter().rev().take(KEPT / 2).rev() {
                lines.push_str(&serde_json::to_string(prompt)?);
                lines.push('\n');
            }
            replace(&path, &lines, true)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_come_back_in_order_and_do_not_pile_up() {
        let home = tempfile::tempdir().unwrap();
        let history = History::new(home.path().join("state"));
        assert!(history.load().unwrap().is_empty());
        history.add("two\nlines").unwrap();
        history.add("中文").unwrap();
        assert_eq!(history.load().unwrap(), ["two\nlines", "中文"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = home.path().join("state").join(FILE).metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        for n in 0..=2 * KEPT {
            history.add(&n.to_string()).unwrap();
        }
        let prompts = history.load().unwrap();
        assert!(prompts.len() <= KEPT && prompts.last() == Some(&(2 * KEPT).to_string()));
    }
}
