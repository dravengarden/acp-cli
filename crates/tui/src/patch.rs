//! Reads a patch in the format of Git.

/// The changes to one file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct File<'a> {
    /// `None` if the file is new.
    pub old: Option<&'a str>,
    /// `None` if the file is deleted.
    pub new: Option<&'a str>,
    pub hunks: Vec<Hunk<'a>>,
}

/// Lines that belong together. The numbers are those of the first line, counted from one.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Hunk<'a> {
    pub old: usize,
    pub new: usize,
    /// Each with `+`, `-` or a space.
    pub lines: Vec<(char, &'a str)>,
}

/// The files of a patch. Empty if it is none.
pub fn read(patch: &str) -> Vec<File<'_>> {
    let mut files: Vec<File> = Vec::new();
    // Lines that the hunk still has, because a changed line can look like a header.
    let (mut old_left, mut new_left) = (0_usize, 0_usize);
    for line in patch.split('\n') {
        if old_left > 0 || new_left > 0 {
            let Some(hunk) = files.last_mut().and_then(|f| f.hunks.last_mut()) else { return files };
            let sign = line.chars().next().unwrap_or(' ');
            match sign {
                '+' => new_left = new_left.saturating_sub(1),
                '-' => old_left = old_left.saturating_sub(1),
                '\\' => continue,
                _ => (old_left, new_left) = (old_left.saturating_sub(1), new_left.saturating_sub(1)),
            }
            let text = line.get(1..).unwrap_or_default();
            hunk.lines.push((if matches!(sign, '+' | '-') { sign } else { ' ' }, text.trim_end_matches('\r')));
            continue;
        }
        if line.starts_with("diff --git ") {
            files.push(File::default());
        } else if let Some(path) = line.strip_prefix("--- ") {
            // A plain patch has no line before this one.
            if files.last().is_none_or(|f| !f.hunks.is_empty()) {
                files.push(File::default());
            }
            set(&mut files, |f| f.old = name(path, "a/"));
        } else if let Some(path) = line.strip_prefix("+++ ") {
            set(&mut files, |f| f.new = name(path, "b/"));
        } else if let Some(path) = line.strip_prefix("rename from ") {
            set(&mut files, |f| f.old = Some(path));
        } else if let Some(path) = line.strip_prefix("rename to ") {
            set(&mut files, |f| f.new = Some(path));
        } else if let Some(place) = line.strip_prefix("@@ -") {
            let Some(((old, old_count), (new, new_count))) = ranges(place) else { continue };
            (old_left, new_left) = (old_count, new_count);
            set(&mut files, |f| f.hunks.push(Hunk { old, new, lines: Vec::new() }));
        }
    }
    files.retain(|f| f.old.is_some() || f.new.is_some());
    files
}

fn set<'a>(files: &mut [File<'a>], change: impl FnOnce(&mut File<'a>)) {
    if let Some(file) = files.last_mut() {
        change(file);
    }
}

fn name<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    let path = path.split('\t').next().unwrap_or_default().trim_end_matches('\r');
    (path != "/dev/null").then(|| path.strip_prefix(prefix).unwrap_or(path))
}

type Place = (usize, usize);

/// `1,2 +3,4 @@ …`
fn ranges(text: &str) -> Option<(Place, Place)> {
    let mut words = text.split(' ');
    let range = |word: &str| {
        let (from, count) = word.split_once(',').unwrap_or((word, "1"));
        Some((from.parse().ok()?, count.parse().ok()?))
    };
    Some((range(words.next()?)?, range(words.next()?.strip_prefix('+')?)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_and_places_are_read() {
        let patch = "diff --git a/x.rs b/x.rs\nindex 1..2 100644\n--- a/x.rs\n+++ b/x.rs\n@@ -3,2 +3,3 @@ fn main\n same\n--- old\n\
                     +++ new\n+more\n\\ No newline at end of file\n@@ -9 +10 @@\n-a\n+b\n\
                     diff --git a/o b/n\nsimilarity index 100%\nrename from o\nrename to n\n\
                     --- /dev/null\n+++ /w/new.txt\n@@ -0,0 +1 @@\n+hi\n";
        let files = read(patch);
        assert_eq!(files.len(), 2);
        assert_eq!((files[0].old, files[0].new), (Some("x.rs"), Some("x.rs")));
        let hunk = Hunk { old: 3, new: 3, lines: vec![(' ', "same"), ('-', "-- old"), ('+', "++ new"), ('+', "more")] };
        assert_eq!(files[0].hunks[0], hunk);
        assert_eq!((files[0].hunks[1].old, files[0].hunks[1].new), (9, 10));
    }

    #[test]
    fn a_plain_patch_has_no_git_header() {
        let files = read("--- /dev/null\n+++ n\n@@ -0,0 +1 @@\n+hi\n--- a\n+++ /dev/null\n@@ -1 +0,0 @@\n-hi\n");
        assert_eq!((files[0].old, files[0].new), (None, Some("n")));
        assert_eq!((files[1].old, files[1].new), (Some("a"), None));
        assert!(read("not a patch").is_empty());
    }
}
