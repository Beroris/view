//! Editing a text file in its own window: starting, the keys and the mouse, the find and replace
//! bar, saving, and what's asked before anything is lost. The editor itself is in `editing.rs`,
//! and what's saved when is decided in `view_core::draft_steps`.

use super::*;
use crate::editing::{Act, After, EditBar, EditBarKind, Editing, Keeper, Look, MOST, TextEditor};
use crate::saving;
use std::rc::Rc;
use view_core::draft::{Draft, OnDisk, ReadOnly};
use view_core::draft_steps::{Goal, Question, Step};
use view_core::field::Field;
use view_core::recovery;
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::UI::Accessibility::{UiaReturnRawElementProvider, UiaRootObjectId};

/// Set on a window while it asks about text that isn't saved, for `--quit` to wait for the answer.
pub const ASKING: PCWSTR = windows::core::w!("View.Asking");

fn held(key: VIRTUAL_KEY) -> bool {
    (unsafe { GetKeyState(key.0 as i32) }) < 0
}

fn recovery_folder() -> PathBuf {
    util::settings_dir().join("recovery")
}

impl App {
    fn text_edit(&mut self) -> Option<&mut Editing> {
        self.peek.as_mut()?.edit.as_mut()
    }

    pub fn editing_text(&self) -> bool {
        self.peek.as_ref().is_some_and(|p| p.edit.is_some())
    }

    /// Whether there's a text file here to edit: one in a window of its own.
    pub fn can_edit_text(&self) -> bool {
        self.peek.as_ref().is_some_and(|p| p.standalone && p.edit.is_none() && p.text.is_some() && p.doc.as_ref().is_some_and(|d| d.failed().is_none()))
    }

    // ---- Starting and leaving ----

    /// Edit the text file that's showing. With `copy`, carry on with text that was left unsaved.
    pub(super) fn start_text_edit(&mut self, copy: Option<recovery::Copy>) {
        // Recovered text can be edited even if its file can't be read any more.
        if !self.can_edit_text() && (copy.is_none() || !self.is_standalone() || self.editing_text()) {
            return;
        }
        let Some(path) = self.folder.current().map(|e| e.path.clone()) else { return };
        let Some(kind) = self.peek.as_mut().map(|p| *p.text.get_or_insert(view_core::kind::TextKind::Plain)) else { return };
        // Set when the file can't be edited, so there's nothing whole to compare the text with.
        let mut adrift = false;
        let mut draft = match (Draft::open(&path, MOST), &copy) {
            (Ok(draft), _) => draft,
            (Err(_), Some(copy)) => {
                adrift = true;
                Draft::recovered(copy)
            }
            (Err(why), None) => {
                let body = match why {
                    ReadOnly::TooBig => format!("Files bigger than {} can be read here but not edited.", view_core::human_bytes(MOST)),
                    ReadOnly::NotPlainText => "Some of it isn't plain text, and saving it would change those parts. You can still read it here.".into(),
                    ReadOnly::Unreadable(e) => view_core::draft::in_words(&e),
                };
                return self.show_dialog(ui::Dialog::notice("View can't edit this file", body));
            }
        };
        let (w, h) = self.client_size();
        let s = self.scale();
        let share = self.peek.as_ref().and_then(|p| p.doc.as_ref()).and_then(|d| d.place()).map_or(0.0, |p| p.0);
        // Edited before, and the file is as it was left: carry on, with what can be undone. If
        // another program has written to it since, undo would bring back words from before that.
        let rested = self.peek.as_mut().and_then(|p| p.rested.take());
        if let Some(edit) = rested.filter(|r| copy.is_none() && r.draft.goes_on_from(&draft)) {
            edit.editor.resume();
            edit.editor.set_wrap(self.settings.text_wrap);
            edit.editor.place(&self.text, &self.palette, s, ui::text_area(w, h, s, None));
            edit.editor.scroll_to_share(share);
            return self.show_text_edit(edit);
        }
        let text = &draft.saved().text;
        let Some(editor) = TextEditor::new(self.hwnd, &self.text, &self.palette, s, ui::text_area(w, h, s, None), text, Look::of(kind, text), self.settings.text_wrap) else {
            return self.show_dialog(ui::Dialog::notice("View can't edit this file", "It has characters that wouldn't come back the way they are. You can still read it here."));
        };
        editor.scroll_to_share(share);
        let mut keeper = Keeper::new(recovery_folder(), path.to_string_lossy().into_owned(), saving::this_process());
        let saved = editor.units();
        if let Some(copy) = copy {
            draft.based_on(copy.was);
            editor.insert_all(&copy.text);
            // Kept again as this window's own before the one it came from goes.
            keeper.keep(copy.text, &draft, Some(copy.owner));
        }
        let changed = adrift || !editor.is(&saved);
        self.show_text_edit(Editing { editor: Rc::new(editor), draft, saved, changed, adrift, goal: Goal::Save, after: After::Read, keeper, keep_soon: false, told: false, bar: None, high: None, deaf: None });
    }

    fn show_text_edit(&mut self, edit: Editing) {
        let readonly = std::fs::metadata(edit.draft.path()).is_ok_and(|m| m.permissions().readonly());
        self.leave_doc();
        self.ui.pick.clear();
        if let Some(peek) = &mut self.peek {
            peek.doc = None;
            peek.bar = None;
            peek.edit = Some(edit);
        }
        self.selection_changed();
        self.text_title();
        self.text_refocus();
        if readonly {
            self.say_for("This file is read-only, so changes to it can't be saved", Duration::from_secs(4));
        }
    }

    /// Offer the text a View that stopped had for this file, if it left any.
    pub(super) fn offer_recovery(&mut self) {
        if !self.is_standalone() || self.editing_text() {
            return;
        }
        let Some(entry) = self.folder.current() else { return };
        let Some(copy) = recovery::left_behind(&recovery_folder(), &entry.path.to_string_lossy(), saving::is_running) else { return };
        let body = format!("View closed before your changes to \u{201C}{}\u{201D} were saved, but kept a copy of them.", entry.name);
        self.show_dialog(ui::Dialog {
            ask: ui::Ask::Recover(Box::new(copy)),
            title: "Bring back your unsaved text?".into(),
            body,
            check: None,
            buttons: vec!["Bring it back", "Delete it", "Not now"],
            focus: 0,
            keyed: false,
        });
    }

    pub(super) fn answer_recovery(&mut self, copy: recovery::Copy, button: Option<usize>) {
        match button {
            Some(0) => self.start_text_edit(Some(copy)),
            Some(1) => {
                let gone = recovery::forget(&recovery_folder(), &copy.path, copy.owner).is_ok();
                self.say(if gone { "The copy is deleted" } else { "Couldn't delete the copy" });
            }
            _ => {}
        }
    }

    /// Stop editing. What had to be asked or saved has been.
    fn leave_text(&mut self, after: After) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_KEEP);
            let _ = ShutdownBlockReasonDestroy(self.hwnd);
            let _ = RemovePropW(self.hwnd, ASKING);
        }
        let Some(peek) = &mut self.peek else { return };
        let Some(mut edit) = peek.edit.take() else { return };
        edit.keeper.forget();
        edit.editor.set_focus(false);
        let share = edit.editor.share();
        if after == After::Read && edit.editor.rest(&edit.saved) {
            // This waits for the recovery copy to be gone.
            edit.keeper = Keeper::new(recovery_folder(), edit.draft.path().to_string_lossy().into_owned(), saving::this_process());
            (edit.changed, edit.adrift, edit.keep_soon, edit.told) = (false, false, false, false);
            (edit.bar, edit.high, edit.deaf) = (None, None, None);
            peek.rested = Some(edit);
        } else {
            drop(edit);
        }
        self.drag = None;
        self.ui.hover = None;
        if after == After::Close {
            let _ = unsafe { DestroyWindow(self.hwnd) };
            return;
        }
        if let (Some(entry), Some(kind)) = (self.folder.current(), self.peek.as_ref().and_then(|p| p.text)) {
            let mut doc = Doc::open(&entry.path, Kind::Text(kind), self.hwnd);
            doc.resume_at((share, 0.0));
            if let Some(peek) = &mut self.peek {
                peek.doc = Some(doc);
            }
        }
        self.set_title();
        self.selection_changed();
        self.ui.show(true);
        self.arm_idle();
    }

    // ---- Saving ----

    /// Save, or leave. While a question is up, that's what has to be answered.
    pub(super) fn text_goal(&mut self, goal: Goal, after: After) {
        if let Some(d) = &self.dialog {
            if !matches!(d.ask, ui::Ask::Notice) {
                return;
            }
            self.dialog = None;
        }
        self.settle_text();
        let Some(edit) = self.text_edit() else { return };
        (edit.goal, edit.after) = (goal, after);
        let step = goal.begin(edit.changed, || edit.draft.on_disk());
        if step == Step::Stay {
            self.say("There's nothing new to save");
        }
        self.text_step(step);
    }

    pub(super) fn answer_text(&mut self, question: Question, button: Option<usize>) {
        let _ = unsafe { ShutdownBlockReasonDestroy(self.hwnd) };
        let Some(edit) = self.text_edit() else { return };
        let step = edit.goal.answered(question, button, || edit.draft.on_disk());
        self.text_step(step);
        // Not before: saving takes a while, and there may be another question.
        if !self.dialog.as_ref().is_some_and(|d| matches!(d.ask, ui::Ask::Text(_))) {
            let _ = unsafe { RemovePropW(self.hwnd, ASKING) };
        }
    }

    fn text_step(&mut self, step: Step) {
        let Some((goal, after)) = self.text_edit().map(|e| (e.goal, e.after)) else { return };
        match step {
            Step::Stay => {}
            Step::Write => {
                if self.write_text() {
                    match goal {
                        Goal::Leave => self.leave_text(after),
                        Goal::Save => self.say("Saved"),
                    }
                }
            }
            Step::Leave => self.leave_text(after),
            Step::Ask(question) => {
                let _ = unsafe { SetPropW(self.hwnd, ASKING, Some(HANDLE(1 as *mut _))) };
                let name = self.folder.current().map(|e| e.name.clone()).unwrap_or_default();
                self.show_dialog(ui::Dialog {
                    ask: ui::Ask::Text(question),
                    title: question.title().into(),
                    body: question.body(&name),
                    check: None,
                    buttons: question.buttons().to_vec(),
                    focus: question.default_button(),
                    keyed: false,
                });
            }
            Step::Trouble(e) => self.show_dialog(ui::Dialog::notice("View couldn't save this file", format!("{e}\n\nYour text is still here."))),
        }
    }

    /// Write the text to its file. True once the file has it.
    fn write_text(&mut self) -> bool {
        let Some(edit) = self.text_edit() else { return false };
        edit.editor.settle();
        let form = edit.draft.saved().form;
        let trouble = match edit.draft.bytes(&edit.editor.text()) {
            Err(e) => Some(format!("\u{201C}{}\u{201D} on line {} can't be written in this file's encoding, {}. Take it out and save again, or copy your text to another file.", e.character, e.line, form.encoding.name())),
            Ok(bytes) => match saving::write_replacing(edit.draft.path(), &bytes, &mut || {
                // The file itself is about to be written over, so the text has to be somewhere
                // else first, in case the PC stops halfway.
                edit.keeper.keep(edit.editor.text(), &edit.draft, None);
                // Not over the only whole copy there is.
                if edit.keeper.finish() { Ok(()) } else { Err(std::io::Error::other("View can't make a second file in this folder, and couldn't keep a recovery copy either, so it left the file as it was.")) }
            }) {
                Err(e) => Some(format!("{}\n\nYour text is still here.", view_core::draft::in_words(&e))),
                Ok(()) if !edit.draft.written(&bytes) => Some("What's in the file now isn't what View just wrote. Another program may be using it. Your text is still here.".into()),
                Ok(()) => None,
            },
        };
        if let Some(body) = trouble {
            // The file may be gone or half written, and the text here the only whole one, even if
            // nobody edited it or every edit is undone.
            edit.adrift = !matches!(edit.draft.on_disk(), OnDisk::Same);
            if edit.adrift {
                edit.changed = true;
                self.keep_copy();
                self.text_title();
            }
            self.show_dialog(ui::Dialog::notice("View couldn't save this file", body));
            return false;
        }
        edit.saved = edit.editor.units();
        edit.editor.end_step();
        (edit.changed, edit.adrift) = (false, false);
        self.drop_copy();
        self.text_title();
        true
    }

    /// The text is the file's again: there's nothing to recover.
    fn drop_copy(&mut self) {
        let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_KEEP) };
        if let Some(edit) = self.text_edit() {
            edit.keep_soon = false;
            edit.keeper.forget();
        }
    }

    fn keep_copy(&mut self) {
        let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_KEEP) };
        let Some(edit) = self.text_edit() else { return };
        edit.keep_soon = false;
        if edit.changed {
            edit.keeper.keep(edit.editor.text(), &edit.draft, None);
        }
        if edit.keeper.trouble.load(Ordering::Relaxed) && !std::mem::replace(&mut edit.told, true) {
            self.say_for("View can't keep a recovery copy of this, so save often", Duration::from_secs(5));
        }
    }

    /// Take in what the last message did to the text.
    fn text_sync(&mut self) {
        let hwnd = self.hwnd;
        let Some(edit) = self.text_edit() else { return };
        if !edit.editor.sync() {
            return;
        }
        let was = std::mem::replace(&mut edit.changed, edit.adrift || !edit.editor.is(&edit.saved));
        if edit.changed && !std::mem::replace(&mut edit.keep_soon, true) {
            // Not put off by more typing: a copy is never further behind than this.
            let wait = if edit.saved.len() > 1 << 20 { 5000 } else { 1500 };
            unsafe { SetTimer(Some(hwnd), TIMER_KEEP, wait, None) };
        }
        let now = edit.changed;
        if !now {
            self.drop_copy();
        }
        if was != now {
            self.text_title();
        }
        self.invalidate();
    }

    /// Take in all that's on the page, before deciding what happens to it.
    fn settle_text(&mut self) {
        if let Some(edit) = self.text_edit() {
            edit.editor.settle();
        }
        self.text_sync();
    }

    /// The name in the taskbar, with a mark while there's something to save.
    fn text_title(&mut self) {
        let mark = if self.text_edit().is_some_and(|e| e.changed) { "\u{25CF} " } else { "" };
        let name = self.folder.current().map(|e| e.name.clone()).unwrap_or_default();
        let _ = unsafe { SetWindowTextW(self.hwnd, Wide::new(&format!("{mark}{name} - View")).pcwstr()) };
    }

    /// Back in the window: with nothing changed here, show what another program has written.
    fn text_reload(&mut self) {
        if self.dialog.is_some() {
            return;
        }
        let Some(edit) = self.text_edit() else { return };
        if edit.changed || !matches!(edit.draft.on_disk(), OnDisk::Changed) {
            return;
        }
        let loaded = Draft::open(edit.draft.path(), MOST).ok().filter(|d| edit.editor.load(&d.saved().text));
        let Some(draft) = loaded else {
            // It can't be edited any more, but it can be read.
            self.leave_text(After::Read);
            return self.say_for("Another program changed this file, and it can't be edited now", Duration::from_secs(4));
        };
        edit.draft = draft;
        edit.saved = edit.editor.units();
        self.say_for("Another program changed this file, so it's been read again", Duration::from_secs(3));
    }

    // ---- What's asked for ----

    pub(super) fn text_act(&mut self, act: Act) {
        self.text_sync();
        let hwnd = self.hwnd;
        let Some(edit) = self.text_edit() else { return };
        let editor = edit.editor.clone();
        // The boxes in the bar have the keyboard, and with it the clipboard's keys.
        if let Some(bar) = edit.bar.as_mut().filter(|b| b.active) {
            let field = &mut bar.fields[bar.at];
            let done = match act {
                Act::Copy | Act::Cut if !field.has_selection() => true,
                Act::Copy | Act::Cut => {
                    if shell::copy_text(hwnd, &field.selected()) && act == Act::Cut {
                        field.insert("");
                    }
                    true
                }
                Act::Paste => {
                    let text = shell::paste_text(hwnd).unwrap_or_default();
                    return self.bar_insert(&text);
                }
                Act::SelectAll => {
                    field.select_all();
                    true
                }
                _ => false,
            };
            if done {
                return self.bar_changed();
            }
        }
        match act {
            Act::Save => return self.text_goal(Goal::Save, After::Read),
            Act::Done => return self.text_goal(Goal::Leave, After::Read),
            Act::Undo | Act::Redo => editor.undo(act == Act::Redo),
            Act::Cut | Act::Copy => {
                if editor.has_selection() {
                    if !shell::copy_text(hwnd, &editor.selected().replace('\n', "\r\n")) {
                        self.say("Couldn't copy the text");
                    } else if act == Act::Cut {
                        editor.insert("");
                    }
                }
            }
            Act::Paste => {
                if let Some(text) = shell::paste_text(hwnd).filter(|t| !t.is_empty()) {
                    editor.insert(&text);
                }
            }
            Act::SelectAll => editor.select_all(),
            Act::Find => return self.open_edit_bar(EditBarKind::Find),
            Act::Replace => return self.open_edit_bar(EditBarKind::Replace),
            Act::Line => return self.open_edit_bar(EditBarKind::Line),
            Act::Next | Act::Previous => {
                if edit.bar.as_ref().is_none_or(|b| b.kind == EditBarKind::Line) {
                    return self.open_edit_bar(EditBarKind::Find);
                }
                editor.find_step(act == Act::Next);
            }
            Act::ReplaceOne | Act::ReplaceAll => {
                let Some(with) = edit.bar.as_ref().map(|b| b.fields[1].text()) else { return };
                if act == Act::ReplaceOne {
                    editor.replace_one(&with);
                } else {
                    let n = editor.replace_all(&with);
                    self.say(&match n {
                        0 => "Nothing to replace".to_string(),
                        1 => "Replaced 1".to_string(),
                        n => format!("Replaced {n}"),
                    });
                }
            }
            Act::Case => {
                if let Some(bar) = &mut edit.bar {
                    bar.case = !bar.case;
                }
                self.bar_changed();
            }
            Act::CloseBar => {
                edit.bar = None;
                editor.end_find();
                self.text_refocus();
            }
            Act::Wrap => {
                self.settings.text_wrap = !self.settings.text_wrap;
                editor.set_wrap(self.settings.text_wrap);
                self.changed();
            }
        }
        self.text_sync();
        self.invalidate();
    }

    // ---- The find, replace and line bar ----

    fn open_edit_bar(&mut self, kind: EditBarKind) {
        let Some(edit) = self.text_edit() else { return };
        let picked = edit.editor.selected();
        let mut bar = edit.bar.take().unwrap_or_else(|| EditBar { kind, fields: [Field::new(200), Field::new(1000)], scroll: [0.0; 2], at: 0, active: true, case: false, composing: false });
        if (bar.kind == EditBarKind::Line) != (kind == EditBarKind::Line) {
            bar.fields[0] = Field::new(if kind == EditBarKind::Line { 9 } else { 200 });
        }
        (bar.kind, bar.at, bar.active) = (kind, 0, true);
        if kind == EditBarKind::Line {
            edit.editor.end_find();
        } else if !picked.is_empty() && !picked.contains('\n') && picked.chars().count() <= 200 {
            bar.fields[0] = Field::with_text(&picked, 200);
        }
        bar.fields[0].select_all();
        edit.bar = Some(bar);
        self.bar_taken();
        self.bar_changed();
    }

    /// The bar has the keyboard now. A find starts from where the caret is.
    fn bar_taken(&mut self) {
        if let Some(edit) = self.text_edit() {
            edit.editor.find_from_here();
        }
        self.text_refocus();
    }

    /// Look again after what's typed in the bar has changed.
    fn bar_changed(&mut self) {
        if let Some(edit) = self.text_edit() {
            if let Some(bar) = edit.bar.as_ref().filter(|b| b.kind != EditBarKind::Line) {
                edit.editor.find(&bar.fields[0].text(), bar.case);
            }
        }
        self.invalidate();
    }

    fn bar_insert(&mut self, text: &str) {
        let Some(bar) = self.text_edit().and_then(|e| e.bar.as_mut()) else { return };
        let fit: String = match bar.kind {
            EditBarKind::Line => text.chars().filter(char::is_ascii_digit).collect(),
            _ => text.lines().next().unwrap_or_default().into(),
        };
        bar.fields[bar.at].insert(&fit);
        self.bar_changed();
    }

    fn edit_bar_key(&mut self, key: VIRTUAL_KEY, ctrl: bool, shift: bool) {
        let Some(edit) = self.text_edit() else { return };
        let Some(bar) = &mut edit.bar else { return };
        let (kind, at) = (bar.kind, bar.at);
        let before = bar.fields[at].text();
        let field = &mut bar.fields[at];
        match key {
            VK_RETURN if kind == EditBarKind::Line => {
                if let Ok(line) = field.text().parse() {
                    edit.editor.go_to_line(line);
                }
                return self.text_act(Act::CloseBar);
            }
            VK_RETURN if at == 1 => return self.text_act(Act::ReplaceOne),
            VK_RETURN if shift => return self.text_act(Act::Previous),
            VK_RETURN | VK_DOWN if kind != EditBarKind::Line => return self.text_act(Act::Next),
            VK_UP if kind != EditBarKind::Line => return self.text_act(Act::Previous),
            VK_TAB if kind == EditBarKind::Replace => {
                bar.at = 1 - at;
                bar.fields[1 - at].select_all();
            }
            VK_LEFT | VK_RIGHT => field.step(key == VK_RIGHT, ctrl, shift),
            VK_HOME | VK_END => field.to_end(key == VK_END, shift),
            VK_BACK => field.delete_back(ctrl),
            VK_DELETE => field.delete_forward(ctrl),
            _ => return,
        }
        // Moving in the box isn't a new find.
        if bar.fields[at].text() != before { self.bar_changed() } else { self.invalidate() }
    }

    pub(super) fn edit_field_click(&mut self, i: u8, x: f32, extend: bool, word: bool) {
        let Some(at) = self.ui.edit_field_position(i, x) else { return };
        let Some(bar) = self.text_edit().and_then(|e| e.bar.as_mut()) else { return };
        let field = &mut bar.fields[i as usize];
        let at = field.from_units(at);
        if word { field.select_word(at) } else { field.place(at, extend) }
        bar.at = i as usize;
        if !std::mem::replace(&mut bar.active, true) {
            self.bar_taken();
        }
        self.invalidate();
    }

    // ---- The keyboard ----

    /// Give the text the keyboard, or take it away: a dialog or the bar may have it.
    pub(super) fn text_refocus(&mut self) {
        let here = unsafe { GetFocus() } == self.hwnd && self.dialog.is_none();
        let Some(edit) = self.text_edit() else { return };
        let wanted = here && edit.bar.as_ref().is_none_or(|b| !b.active);
        edit.editor.clone().set_focus(wanted);
        self.invalidate();
    }

    fn text_key(&mut self, wp: WPARAM, lp: LPARAM) {
        let key = VIRTUAL_KEY(wp.0 as u16);
        let (ctrl, shift, alt) = (held(VK_CONTROL), held(VK_SHIFT), held(VK_MENU));
        let repeat = lp.0 & (1 << 30) != 0;
        let asking = self.dialog.is_some();
        // Esc does one thing for each press. Held down, it would close the find bar and then leave,
        // or ask about the changes and answer that itself.
        if repeat && key == VK_ESCAPE {
            return;
        }
        if let Some(edit) = self.text_edit() {
            if repeat && edit.deaf == Some(key.0) && !asking {
                return;
            }
            edit.deaf = asking.then_some(key.0);
        }
        if asking {
            return self.dialog_key(key, shift);
        }
        // Ctrl and Alt together are AltGr, which types.
        let command = ctrl && !alt;
        let act = match key {
            VK_S if command => Act::Save,
            VK_F if command => Act::Find,
            VK_H if command => Act::Replace,
            VK_G if command => Act::Line,
            VK_Z if command && shift => Act::Redo,
            VK_Z if command => Act::Undo,
            VK_Y if command => Act::Redo,
            VK_X if command => Act::Cut,
            VK_C if command => Act::Copy,
            VK_V if command => Act::Paste,
            VK_A if command => Act::SelectAll,
            VK_INSERT if command => Act::Copy,
            VK_INSERT if shift => Act::Paste,
            VK_DELETE if shift && !ctrl => Act::Cut,
            VK_F3 if shift => Act::Previous,
            VK_F3 => Act::Next,
            VK_ESCAPE => {
                let Some(edit) = self.text_edit() else { return };
                let editor = edit.editor.clone();
                if editor.is_composing() {
                    // The input method's: it takes back the word that isn't finished.
                    editor.pass(WM_KEYDOWN, wp, lp);
                    return;
                }
                if let Some(bar) = &edit.bar {
                    if bar.active && bar.composing {
                        return;
                    }
                    Act::CloseBar
                } else if self.drag.is_some() || editor.held.get() || editor.thumb.get().is_some() {
                    // The mouse is still down on the text or its scroll bar.
                    return;
                } else {
                    Act::Done
                }
            }
            VK_W if command => return self.run(Cmd::Close),
            VK_F1 => return self.run(Cmd::About),
            _ => {
                let Some(edit) = self.text_edit() else { return };
                if edit.bar.as_ref().is_some_and(|b| b.active) {
                    return self.edit_bar_key(key, ctrl, shift);
                }
                let editor = edit.editor.clone();
                let moves = matches!(key, VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_BACK | VK_DELETE);
                match key {
                    VK_RETURN => editor.insert("\n"),
                    VK_TAB if !ctrl && !shift => editor.insert("\t"),
                    // Insert alone would have typing replace what's there, with nothing to show it.
                    VK_TAB | VK_INSERT => {}
                    // The control has formatting shortcuts of its own, which plain text has no
                    // use for.
                    _ if ctrl && !moves => {}
                    _ => {
                        editor.pass(WM_KEYDOWN, wp, lp);
                    }
                }
                return;
            }
        };
        self.text_act(act);
    }

    fn text_char(&mut self, wp: WPARAM, lp: LPARAM) {
        let unit = wp.0 as u16;
        // Enter, Tab and the rest were seen to as keys, and Ctrl+H comes as a backspace.
        let typed = (unit >= 0x20 && unit != 0x7F) || (unit == 8 && !held(VK_CONTROL));
        if self.dialog.is_some() || !typed {
            return;
        }
        let Some(edit) = self.text_edit().filter(|e| e.deaf.is_none()) else { return };
        if edit.bar.as_ref().is_none_or(|b| !b.active) {
            edit.editor.clone().pass(WM_CHAR, wp, lp);
            return;
        }
        if unit == 8 {
            return;
        }
        // A character outside the first 65,536 comes in two halves.
        let units: Vec<u16> = edit.high.take().into_iter().chain([unit]).collect();
        if (0xD800..0xDC00).contains(&unit) {
            edit.high = Some(unit);
            return;
        }
        self.bar_insert(&String::from_utf16_lossy(&units));
    }

    // ---- Messages ----

    /// Messages while a text file is being edited. `None` leaves one to the window.
    pub(super) fn handle_text(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let answer = self.text_message(msg, wp, lp);
        self.text_sync();
        answer
    }

    fn text_message(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let done = Some(LRESULT(0));
        let editor = self.text_edit()?.editor.clone();
        let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
        let body = editor.body();
        let asking = self.dialog.is_some();
        match msg {
            WM_GETOBJECT if lp.0 as i32 == UiaRootObjectId => editor.provider().map(|p| unsafe { UiaReturnRawElementProvider(self.hwnd, wp, lp, &p) }),
            WM_TIMER if wp.0 == TIMER_KEEP => {
                self.keep_copy();
                done
            }
            WM_TIMER => editor.timer(wp.0).then_some(LRESULT(0)),
            WM_KEYDOWN => {
                self.text_key(wp, lp);
                done
            }
            WM_KEYUP => {
                if let Some(edit) = self.text_edit().filter(|e| e.deaf == Some(wp.0 as u16)) {
                    edit.deaf = None;
                }
                if !asking {
                    editor.pass(msg, wp, lp);
                }
                done
            }
            WM_CHAR => {
                self.text_char(wp, lp);
                done
            }
            WM_IME_SETCONTEXT..=WM_IME_KEYUP | WM_IME_STARTCOMPOSITION..=WM_IME_COMPOSITION | WM_INPUTLANGCHANGE if editor.has_focus() || editor.is_composing() => editor.pass(msg, wp, lp),
            // The bar's: Windows puts the word together, and sends it as letters when it's finished.
            WM_IME_STARTCOMPOSITION | WM_IME_ENDCOMPOSITION => {
                if let Some(bar) = self.text_edit().and_then(|e| e.bar.as_mut()) {
                    bar.composing = bar.active && msg == WM_IME_STARTCOMPOSITION;
                }
                None
            }
            WM_SETFOCUS => {
                self.text_reload();
                self.text_refocus();
                done
            }
            WM_KILLFOCUS => {
                editor.set_focus(false);
                if let Some(edit) = self.text_edit() {
                    edit.deaf = None;
                    if let Some(bar) = &mut edit.bar {
                        bar.composing = false;
                    }
                }
                self.invalidate();
                done
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK if !asking => {
                self.mouse = (x, y);
                match self.ui.hit(x as f32, y as f32) {
                    Some(ui::Hit::EditField(i)) => {
                        self.edit_field_click(i, x as f32, held(VK_SHIFT), msg == WM_LBUTTONDBLCLK);
                        self.drag = Some(Drag::EditField(i));
                        unsafe { SetCapture(self.hwnd) };
                        return done;
                    }
                    Some(_) => return None,
                    None => {}
                }
                if y < body.top || y >= body.bottom {
                    return done;
                }
                if editor.over_bar(x as f32, self.client_size().0) {
                    unsafe { SetCapture(self.hwnd) };
                    editor.hold_bar(y as f32);
                    self.invalidate();
                    return done;
                }
                if let Some(bar) = self.text_edit().and_then(|e| e.bar.as_mut()) {
                    bar.active = false;
                }
                let _ = unsafe { SetFocus(Some(self.hwnd)) };
                self.text_refocus();
                editor.held.set(true);
                editor.pass(msg, wp, lp);
                done
            }
            WM_MOUSEMOVE if editor.thumb.get().is_some() => {
                editor.drag_bar(y as f32);
                self.invalidate();
                done
            }
            WM_MOUSEMOVE if editor.held.get() => {
                self.mouse = (x, y);
                editor.pass(msg, wp, lp);
                done
            }
            WM_MOUSEMOVE => match self.drag {
                Some(Drag::EditField(i)) => {
                    self.edit_field_click(i, x as f32, true, false);
                    done
                }
                _ => None,
            },
            WM_LBUTTONUP if editor.thumb.take().is_some() => {
                let _ = unsafe { ReleaseCapture() };
                self.invalidate();
                done
            }
            WM_LBUTTONUP if editor.held.take() => {
                editor.pass(msg, wp, lp);
                done
            }
            WM_CAPTURECHANGED if lp.0 != self.hwnd.0 as isize => {
                editor.thumb.set(None);
                if editor.held.take() {
                    editor.pass(msg, wp, lp);
                }
                None
            }
            WM_RBUTTONDOWN if !asking && self.ui.hit(x as f32, y as f32).is_none() && (body.top..body.bottom).contains(&y) => {
                self.mouse = (x, y);
                if let Some(bar) = self.text_edit().and_then(|e| e.bar.as_mut()) {
                    bar.active = false;
                }
                self.text_refocus();
                editor.right_press(x, y);
                self.invalidate();
                done
            }
            // The menu key: by the caret.
            WM_CONTEXTMENU if lp.0 as i32 == -1 => {
                let (x, y) = editor.caret_point();
                let mut p = POINT { x: x.clamp(body.left, body.right), y: y.clamp(body.top, body.bottom) };
                let _ = unsafe { ClientToScreen(self.hwnd, &mut p) };
                self.context_menu(p.x, p.y);
                done
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT && !asking => {
                let (x, y) = self.mouse;
                let text = match self.ui.hit(x as f32, y as f32) {
                    Some(hit) => matches!(hit, ui::Hit::EditField(_)),
                    None => (body.top..body.bottom).contains(&y) && !editor.over_bar(x as f32, self.client_size().0),
                };
                unsafe { SetCursor(LoadCursorW(None, if text || editor.held.get() { IDC_IBEAM } else { IDC_ARROW }).ok()) };
                Some(LRESULT(1))
            }
            // With Ctrl the control would zoom its text, which View's drawing doesn't follow.
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
                let (ctrl, shift) = (wp.0 & 8 != 0, wp.0 & 4 != 0);
                if asking || ctrl {
                    return done;
                }
                self.ui.wheel_rest += delta;
                // A row at a time, so a touchpad moves it smoothly.
                let step = if msg == WM_MOUSEWHEEL && !shift { 120 / 3 } else { 120 };
                let steps = self.ui.wheel_rest / step;
                self.ui.wheel_rest -= steps * step;
                if msg == WM_MOUSEHWHEEL || shift {
                    for _ in 0..steps.abs() {
                        editor.sideways((steps > 0) == (msg == WM_MOUSEHWHEEL));
                    }
                } else {
                    editor.scroll_rows(-steps as isize);
                }
                self.invalidate();
                done
            }
            WM_XBUTTONUP => Some(LRESULT(1)),
            WM_DROPFILES => {
                unsafe { DragFinish(HDROP(wp.0 as *mut _)) };
                self.say("Finish editing this file first");
                done
            }
            WM_CLOSE => {
                self.text_goal(Goal::Leave, After::Close);
                if self.editing_text() && self.dialog.is_some() {
                    unsafe {
                        if IsIconic(self.hwnd).as_bool() {
                            let _ = ShowWindow(self.hwnd, SW_RESTORE);
                        }
                        let _ = SetForegroundWindow(self.hwnd);
                    }
                }
                done
            }
            // Windows is shutting down. A copy is safe on the disk either way, and Windows shows
            // why it's being held up, with a button to go on regardless.
            WM_QUERYENDSESSION => {
                self.settle_text();
                let edit = self.text_edit()?;
                if !edit.changed {
                    if !matches!(edit.draft.on_disk(), OnDisk::Gone) {
                        return Some(LRESULT(1));
                    }
                    // Nobody edited it, but the file was deleted: this is all there is of it.
                    (edit.changed, edit.adrift) = (true, true);
                    self.text_title();
                }
                self.keep_copy();
                self.text_edit()?.keeper.finish();
                let _ = unsafe { ShutdownBlockReasonCreate(self.hwnd, windows::core::w!("You have changes that aren't saved")) };
                // Asked after this is answered, so the answer isn't kept waiting.
                let _ = unsafe { PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                Some(LRESULT(0))
            }
            WM_ENDSESSION => {
                if wp.0 != 0 {
                    self.settle_text();
                    self.keep_copy();
                    self.text_edit()?.keeper.finish();
                }
                None
            }
            _ => None,
        }
    }
}
