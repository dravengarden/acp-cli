//! Without a screen of its own: what is finished goes to the terminal, and the rest is drawn below it.

use acp_cli_core::model::{Activity, Item, ItemId, SessionId};
use acp_cli_core::state::Session;
use acp_cli_core::transcript::Transcript;

use super::App;
use crate::keys::Does;
use crate::rows::Row;
use crate::view::Content;

/// Entries of a long session that are printed at its start if it is shown without a screen of its own.
const PRINTED: usize = 100;

/// What was printed above the interface, if it has no screen of its own.
#[derive(Default)]
pub(super) struct Printed {
    session: Option<SessionId>,
    entries: usize,
    /// The last of them, and whether each is a notice, which a server does not know.
    recent: Vec<(ItemId, bool)>,
    /// So many entries were printed before the screen was cleared. Those above it are still there.
    again: usize,
    /// Rows of the whole terminal.
    pub(super) screen: u16,
}

impl App {
    /// The interface has no screen of its own, but the last rows of one with this many.
    pub(crate) fn inline(&mut self, screen: u16) {
        self.printed.get_or_insert_default().screen = screen;
    }

    /// Print the last entries again, because the terminal has lost them.
    pub(crate) fn reprint(&mut self) {
        if let Some(printed) = &mut self.printed {
            printed.again = printed.again.max(printed.entries);
            printed.entries = 0;
            printed.recent.clear();
        }
    }

    /// Whether it needs the whole screen now.
    #[must_use]
    pub(crate) fn is_full(&self) -> bool {
        self.viewer.is_some()
    }

    /// Rows that will not change any more, each of them once. `all` takes the others, too, because this is the end.
    pub(crate) fn finished(&mut self, width: u16, all: bool) -> Vec<Row> {
        let mut rows = Vec::new();
        if all {
            self.unwatch();
        }
        // The view of a subagent is a view of its own.
        let (Some(printed), None) = (&mut self.printed, &self.watched) else { return rows };
        let Some(session) = self.client.session() else { return rows };
        let content = Content { transcript: &session.transcript, busy: session.is_busy(), theme: &self.theme };
        let t = &session.transcript;
        let note = |text: &str| Row::new(ratatui::text::Line::styled(text.to_owned(), self.theme.dim));
        if printed.session.as_ref() != Some(&session.id) {
            if printed.session.is_some() {
                rows.extend([Row::default(), note("  Another session")]);
            }
            *printed = Printed { session: Some(session.id.clone()), screen: printed.screen, ..Printed::default() };
        } else if printed.find(t) {
            rows.extend([Row::default(), note("  The conversation goes on from an earlier message")]);
        }
        let until = if all { t.len() } else { settled(session, printed.entries) };
        if until > printed.entries + PRINTED {
            let hidden = until - PRINTED - printed.entries;
            let key = self.options.keys.name(Does::View);
            rows.push(note(&format!("  … {hidden} earlier entries. {key} shows all")));
            printed.entries += hidden;
        }
        let mut above = if printed.again > 0 { rows.len() } else { 0 };
        for at in printed.entries..until {
            rows.extend(self.view.rows(content, at, width));
            if at < printed.again {
                above = rows.len();
            }
            let notice = matches!(t.get(at).as_deref(), Some(Item::Notice { .. }));
            printed.recent.extend(t.id(at).map(|id| (id.clone(), notice)));
        }
        printed.recent.drain(..printed.recent.len().saturating_sub(PRINTED));
        printed.entries = printed.entries.max(until);
        printed.again = 0;
        self.view.skip(printed.entries);
        rows.drain(..rows.len().saturating_sub(usize::from(printed.screen)).min(above));
        rows
    }
}

impl Printed {
    /// Find the place again if the conversation is another one now: it went back, or came from the server again. Returns
    /// whether it is shorter than what was printed.
    fn find(&mut self, t: &Transcript) -> bool {
        if self.recent.last().is_none_or(|(last, _)| t.id(self.entries - 1) == Some(last)) {
            return false;
        }
        let known = self.recent.iter().rposition(|(id, _)| t.position(id).is_some());
        let gone = self.recent.split_off(known.map_or(0, |at| at + 1));
        let back = t.len() < self.entries && gone.iter().any(|(_, notice)| !notice);
        // All of them may have other names after a new start.
        let place = self.recent.last().and_then(|(id, _)| t.position(id));
        self.entries = place.map_or(self.entries.min(t.len()), |at| at + 1);
        back
    }
}

/// Where the entries end that will not change any more.
fn settled(session: &Session, from: usize) -> usize {
    let t = &session.transcript;
    if matches!(session.activity, Activity::Idle { .. }) {
        return t.len();
    }
    // Without a connection it is not known whether an answer is complete.
    let is = |at: usize, wanted: fn(&Item) -> bool| t.get(at).is_some_and(|item| wanted(&item));
    let runs = |at: &usize| is(*at, |item| matches!(item, Item::Tool(c) if !c.status.is_final()));
    // A notice may come while the entry before it still grows.
    let last = (from..t.len()).rev().find(|at| !is(*at, |item| matches!(item, Item::Notice { .. })));
    let last = last.unwrap_or(t.len());
    (from..last).find(runs).unwrap_or(last)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use acp_cli_core::event::{Envelope, Event};
    use acp_cli_core::model::{Capabilities, Level, Link, Role};

    use super::*;
    use crate::{Background, Options, Theme};

    struct Bench(App, u64);

    impl Bench {
        fn new() -> Self {
            let mut b = Self(App::new(Theme::new(Background::Dark), Options::default(), Instant::now()), 0);
            b.0.inline(10);
            b.connect(&[]);
            b
        }

        fn event(&mut self, session: Option<&str>, event: Event) {
            let envelope = Envelope { generation: self.1, session: session.map(SessionId::from), event };
            self.0.apply(envelope, Instant::now());
        }

        fn connect(&mut self, replay: &[&str]) {
            self.1 += 1;
            self.event(None, Event::Hello { server: "test".into(), capabilities: Capabilities::default() });
            self.event(None, Event::Link { link: Link::Ready });
            self.event(Some("s"), Event::Opened { title: None, cwd: "/".into(), parent: None });
            self.event(Some("s"), Event::ReplayStarted);
            for text in replay {
                self.say(text);
            }
            self.event(Some("s"), Event::ReplayFinished);
            self.event(Some("s"), Event::Activity { activity: Activity::Idle { stop: None } });
        }

        /// The first word is the name of the entry, too.
        fn say(&mut self, text: &str) {
            let id = text.split(' ').next().unwrap().into();
            self.event(Some("s"), Event::TextReplaced { id, role: Role::Assistant, text: text.into() });
        }

        fn printed(&mut self, all: bool) -> String {
            let rows = self.0.finished(40, all);
            rows.iter()
                .map(|r| r.line.to_string().trim().to_owned())
                .filter(|r| !r.is_empty())
                .collect::<Vec<_>>()
                .join("|")
        }
    }

    #[test]
    fn an_answer_that_was_cut_off_is_printed_when_it_is_whole() {
        let mut b = Bench::new();
        b.say("one");
        b.event(Some("s"), Event::Activity { activity: Activity::Running });
        b.say("two wor");
        assert!(b.printed(false).ends_with("one"));
        b.event(None, Event::Link { link: Link::Reconnecting { attempt: 1 } });
        assert_eq!(b.printed(false), "");
        b.connect(&["one", "two words"]);
        assert!(b.printed(false).ends_with("two words"));
    }

    #[test]
    fn a_notice_does_not_end_the_answer_before_it() {
        let mut b = Bench::new();
        b.event(Some("s"), Event::Activity { activity: Activity::Running });
        b.say("one wor");
        b.event(Some("s"), Event::Notice { id: "n".into(), level: Level::Info, text: "notice".into() });
        assert_eq!(b.printed(false), "");
        b.say("one words");
        b.event(Some("s"), Event::Activity { activity: Activity::Idle { stop: None } });
        assert!(b.printed(false).contains("one words"));
    }

    #[test]
    fn nothing_is_left_out_after_a_notice_that_only_the_client_has() {
        let mut b = Bench::new();
        b.say("one");
        b.say("two");
        b.event(Some("s"), Event::Notice { id: "n".into(), level: Level::Info, text: "notice".into() });
        b.printed(false);
        b.connect(&["one", "two", "three", "four"]);
        let printed = b.printed(false);
        assert!(printed.contains("three") && printed.contains("four") && !printed.contains("two"), "{printed}");
        b.connect(&["one", "two"]);
        assert!(b.printed(false).contains("goes on from an earlier message"));
    }

    #[test]
    fn another_size_prints_what_was_on_the_screen_and_all_that_is_new() {
        let mut b = Bench::new();
        let say = |b: &mut Bench, range: std::ops::Range<usize>| range.for_each(|n| b.say(&format!("entry{n}")));
        say(&mut b, 0..30);
        b.printed(false);
        // These come while something else has the screen.
        say(&mut b, 30..50);
        b.0.reprint();
        b.0.reprint();
        let printed = b.printed(false);
        assert!(!printed.contains("entry29") && (30..50).all(|n| printed.contains(&format!("entry{n}"))), "{printed}");
        b.0.reprint();
        let rows = b.0.finished(40, false);
        assert_eq!(rows.len(), 10);
    }

    #[test]
    fn the_end_is_printed_while_a_subagent_is_shown() {
        let mut b = Bench::new();
        b.event(Some("c"), Event::Opened { title: None, cwd: "/".into(), parent: Some("s".into()) });
        b.0.watch("c".into());
        b.say("one");
        assert_eq!(b.printed(false), "");
        assert!(b.printed(true).contains("one"));
    }
}
