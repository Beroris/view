//! What happens when edited text is saved or left: when it's written, when there's something to
//! ask first, and the words of the question. Nothing here touches the file or the screen.

use crate::draft::{OnDisk, in_words};

/// What was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Goal {
    Save,
    /// To close the window, or show another file in it. It's saved first if that's wanted.
    Leave,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Question {
    /// Leaving text that isn't saved.
    Unsaved,
    /// Saving over what another program wrote.
    ChangedOnDisk,
    /// Saving a file that isn't there any more.
    Gone,
    /// Leaving when the file isn't there any more, so the text here may be all there is of it.
    LastCopy,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Carry on editing.
    Stay,
    /// Save. If that works and the goal was to leave, leave. If it doesn't, stay.
    Write,
    /// Go, and delete the recovery copy.
    Leave,
    Ask(Question),
    /// The file couldn't be looked at, so nothing was written.
    Trouble(String),
}

impl Goal {
    /// The first step.
    pub fn begin(self, changed: bool, disk: impl FnOnce() -> OnDisk) -> Step {
        match self {
            Goal::Leave => match disk() {
                OnDisk::Gone => Step::Ask(Question::LastCopy),
                _ if changed => Step::Ask(Question::Unsaved),
                _ => Step::Leave,
            },
            Goal::Save => match disk() {
                // Another program's text is newer than the text here, which nobody has edited.
                OnDisk::Same | OnDisk::Changed if !changed => Step::Stay,
                disk => before_writing(disk),
            },
        }
    }

    /// The step after an answer: the number of the button, or None for Esc.
    pub fn answered(self, question: Question, button: Option<usize>, disk: impl FnOnce() -> OnDisk) -> Step {
        match (question, button) {
            (Question::Unsaved, Some(0)) => before_writing(disk()),
            (Question::Unsaved | Question::LastCopy, Some(1)) => Step::Leave,
            // Looked at once more: the question may have been up for hours.
            (Question::ChangedOnDisk, Some(0)) => match disk() {
                OnDisk::Unreadable(e) => Step::Trouble(in_words(&e)),
                OnDisk::Gone => Step::Ask(Question::Gone),
                _ => Step::Write,
            },
            (Question::Gone | Question::LastCopy, Some(0)) => match disk() {
                OnDisk::Unreadable(e) => Step::Trouble(in_words(&e)),
                OnDisk::Changed => Step::Ask(Question::ChangedOnDisk),
                _ => Step::Write,
            },
            _ => Step::Stay,
        }
    }
}

fn before_writing(disk: OnDisk) -> Step {
    match disk {
        OnDisk::Same => Step::Write,
        OnDisk::Changed => Step::Ask(Question::ChangedOnDisk),
        OnDisk::Gone => Step::Ask(Question::Gone),
        OnDisk::Unreadable(e) => Step::Trouble(in_words(&e)),
    }
}

impl Question {
    pub fn title(self) -> &'static str {
        match self {
            Question::Unsaved => "Save your changes?",
            Question::ChangedOnDisk => "This file has changed",
            Question::Gone | Question::LastCopy => "This file is gone",
        }
    }

    pub fn body(self, name: &str) -> String {
        match self {
            Question::Unsaved => format!("\u{201C}{name}\u{201D} has changes that aren't saved."),
            Question::ChangedOnDisk => format!("Another program has changed \u{201C}{name}\u{201D} since you opened it. If you save now, its changes are lost."),
            Question::Gone | Question::LastCopy => format!("\u{201C}{name}\u{201D} was deleted or moved since you opened it. Saving puts it back with your text."),
        }
    }

    pub fn buttons(self) -> &'static [&'static str] {
        match self {
            Question::Unsaved | Question::LastCopy => &["Save", "Don't save", "Cancel"],
            Question::ChangedOnDisk => &["Save anyway", "Cancel"],
            Question::Gone => &["Save", "Cancel"],
        }
    }

    /// The button Enter presses: never one that loses anything.
    pub fn default_button(self) -> usize {
        match self {
            Question::Unsaved | Question::Gone | Question::LastCopy => 0,
            Question::ChangedOnDisk => 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unread() -> OnDisk {
        panic!("the file didn't need looking at")
    }

    #[test]
    fn leaving_asks_only_when_something_would_be_lost() {
        for (disk, again) in [(OnDisk::Same, OnDisk::Same), (OnDisk::Changed, OnDisk::Changed)] {
            assert_eq!(Goal::Leave.begin(false, || disk), Step::Leave);
            assert_eq!(Goal::Leave.begin(true, || again), Step::Ask(Question::Unsaved));
        }
        assert_eq!(Goal::Leave.answered(Question::Unsaved, Some(1), unread), Step::Leave);
        assert_eq!(Goal::Leave.answered(Question::Unsaved, Some(0), || OnDisk::Same), Step::Write);
    }

    #[test]
    fn leaving_a_deleted_file_asks_even_if_nobody_edited_it() {
        for changed in [false, true] {
            assert_eq!(Goal::Leave.begin(changed, || OnDisk::Gone), Step::Ask(Question::LastCopy));
        }
        assert_eq!(Goal::Leave.answered(Question::LastCopy, Some(0), || OnDisk::Gone), Step::Write);
        assert_eq!(Goal::Leave.answered(Question::LastCopy, Some(1), unread), Step::Leave);
        // Another file was put there while the question was up.
        assert_eq!(Goal::Leave.answered(Question::LastCopy, Some(0), || OnDisk::Changed), Step::Ask(Question::ChangedOnDisk));
    }

    #[test]
    fn cancel_and_esc_always_go_back_to_the_text() {
        for goal in [Goal::Save, Goal::Leave] {
            for q in [Question::Unsaved, Question::ChangedOnDisk, Question::Gone, Question::LastCopy] {
                assert_eq!(goal.answered(q, None, unread), Step::Stay);
                let cancel = q.buttons().iter().position(|b| *b == "Cancel");
                assert!(cancel.is_some());
                assert_eq!(goal.answered(q, cancel, unread), Step::Stay);
            }
        }
    }

    #[test]
    fn another_programs_text_isnt_written_over_unasked() {
        assert_eq!(Goal::Save.begin(true, || OnDisk::Changed), Step::Ask(Question::ChangedOnDisk));
        assert_eq!(Goal::Leave.answered(Question::Unsaved, Some(0), || OnDisk::Changed), Step::Ask(Question::ChangedOnDisk));
        assert_eq!(Goal::Save.answered(Question::ChangedOnDisk, Some(0), || OnDisk::Changed), Step::Write);
        // Not by Enter, and not because the file came back while the other question was up.
        let enter = Some(Question::ChangedOnDisk.default_button());
        assert_eq!(Goal::Save.answered(Question::ChangedOnDisk, enter, unread), Step::Stay);
        assert_eq!(Goal::Save.answered(Question::Gone, Some(0), || OnDisk::Changed), Step::Ask(Question::ChangedOnDisk));
        // Nor by saving text nobody edited.
        assert_eq!(Goal::Save.begin(false, || OnDisk::Changed), Step::Stay);
    }

    #[test]
    fn a_deleted_file_can_be_put_back() {
        assert_eq!(Goal::Save.begin(false, || OnDisk::Gone), Step::Ask(Question::Gone));
        assert_eq!(Goal::Save.begin(true, || OnDisk::Gone), Step::Ask(Question::Gone));
        assert_eq!(Goal::Save.answered(Question::Gone, Some(0), || OnDisk::Gone), Step::Write);
    }

    #[test]
    fn a_file_that_cant_be_looked_at_isnt_written() {
        let locked = || OnDisk::Unreadable(std::io::Error::other("in use"));
        assert_eq!(Goal::Save.begin(true, locked), Step::Trouble("in use".into()));
        assert_eq!(Goal::Leave.begin(true, locked), Step::Ask(Question::Unsaved));
        assert_eq!(Goal::Leave.begin(false, locked), Step::Leave);
        for q in [Question::Unsaved, Question::ChangedOnDisk, Question::Gone, Question::LastCopy] {
            assert_eq!(Goal::Leave.answered(q, Some(0), locked), Step::Trouble("in use".into()));
        }
    }
}
