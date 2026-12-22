//! Ctrl+K: go to a folder by typing part of its name, from anywhere. It knows the folders
//! that have been visited, the sidebar's and the ones just inside those, and a path typed
//! out is completed as it goes. "Copy to" and "Move to" ask where with the same box.

use super::*;
use more::Sheet;
use view_core::jump;

/// What the folder is wanted for.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Purpose {
    #[default]
    Go,
    Copy,
    Move,
}

/// A folder that could be gone to.
#[derive(Clone)]
pub struct Known {
    pub path: PathBuf,
    /// What it's called here, and the folder it's in.
    pub name: String,
    pub within: String,
    /// The sidebar's symbol for it, if it's there.
    pub glyph: Option<char>,
    worth: f64,
}

/// What a thread has found out for the box.
enum Learnt {
    /// The folders inside the sidebar's, and visited ones that have gone since.
    Around(Vec<PathBuf>, HashSet<PathBuf>),
    /// The folders a path being typed could go on to, for the question with this number.
    Typed(u64, Vec<Known>),
}

#[derive(Default)]
pub struct Jump {
    pub purpose: Purpose,
    pub field: Field,
    pub field_scroll: f32,
    known: Vec<Known>,
    /// What fits what's typed, best first, and which of them is chosen.
    pub found: Vec<Known>,
    pub at: usize,
    /// The files to copy or move there.
    pub files: Vec<PathBuf>,
    /// The number of the last question asked about a typed path, and whether its answer is
    /// still to come.
    asked: u64,
    pub waiting: bool,
    /// Enter was pressed before the answer came: go when it does, in a new tab or not.
    enter: Option<bool>,
    /// The chosen row is to be brought into view by the next frame.
    pub reveal: bool,
    learnt: Arc<Mutex<Vec<Learnt>>>,
}

fn key(path: &Path) -> String {
    path.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

/// Whether what's typed is a path, and not part of a name.
fn is_path(text: &str) -> bool {
    let t = text.trim_start().trim_start_matches('"');
    t.contains(['\\', '/']) || t.starts_with(['~', '%']) || t.as_bytes().get(1) == Some(&b':')
}

fn within(path: &Path) -> String {
    path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

fn known(path: PathBuf, worth: f64) -> Known {
    Known { name: place_name(&path), within: within(&path), path, glyph: None, worth }
}

/// The folders a path being typed could go on to: the folder itself if it's all there, then
/// what's in it, or what's beside it that starts the same way.
fn onward(text: &str) -> Vec<Known> {
    let typed = fileops::typed_path(text);
    let ended = text.trim_end().trim_end_matches('"').ends_with(['\\', '/']) || typed.parent().is_none();
    let is = typed.metadata().ok();
    let mut out = Vec::new();
    if is.is_some() || fileops::net(&typed).is_some() {
        out.push(known(typed.clone(), 0.0));
    }
    let (dir, start) = if ended { (typed.clone(), String::new()) } else { (typed.parent().map(Path::to_path_buf).unwrap_or_default(), typed.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()) };
    let mut names: Vec<String> = match fileops::net(&dir) {
        Some(fileops::Net::Server(server)) => fileops::shares(&server).unwrap_or_default(),
        Some(fileops::Net::Root) => Vec::new(),
        None => std::fs::read_dir(&dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.file_name().to_string_lossy().into_owned()).collect(),
    };
    names.retain(|n| n.to_lowercase().starts_with(&start) && (ended || n.to_lowercase() != start));
    names.sort_by(|a, b| view_core::natural::compare(a, b));
    out.extend(names.into_iter().take(200).map(|n| known(dir.join(n), 0.0)));
    out
}

impl Browser {
    /// Bring up the box: to go to a folder, or to choose where `files` should.
    pub(super) fn jump_open(&mut self, purpose: Purpose, files: Vec<PathBuf>) {
        self.leave_fields();
        let mut all: Vec<Known> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        // Not the folder that's showing: that's where they are already.
        if !self.prefs.up {
            seen.insert(key(&self.dir));
        }
        let mut add = |k: Known| {
            if seen.insert(key(&k.path)) {
                all.push(k);
            }
        };
        let (now, visited) = (more::now(), self.settings.files.visited.clone());
        let worth = |path: &Path| visited.iter().find(|v| key(Path::new(&v.path)) == key(path)).map_or(0.0, |v| jump::worth(v.times, now.saturating_sub(v.at)));
        for (i, p) in self.places.iter().enumerate() {
            if purpose == Purpose::Go || !fileops::is_home(&p.path) {
                // In the sidebar's own order, where nothing has been visited yet.
                add(Known { name: p.name.to_string(), glyph: Some(p.glyph), ..known(p.path.clone(), worth(&p.path) + 0.02 - i as f64 * 0.001) });
            }
        }
        for pin in self.pins() {
            add(Known { glyph: Some(PIN_GLYPH), worth: worth(&pin) + 0.3, ..known(pin, 0.0) });
        }
        for d in &self.drives {
            add(Known { name: d.label.clone(), within: String::new(), glyph: Some(drive_glyph(d)), ..known(d.root.clone(), worth(&d.root)) });
        }
        for (i, tab) in self.tabs.iter().enumerate().filter(|(i, t)| *i != self.tab && !t.settings) {
            if purpose == Purpose::Go || (fileops::net(&tab.dir).is_none() && !fileops::is_home(&tab.dir)) {
                add(Known { glyph: self.tab_glyph(i), worth: worth(&tab.dir) + 0.3, ..known(tab.dir.clone(), 0.0) });
            }
        }
        if purpose == Purpose::Go {
            add(Known { name: "Network".into(), within: String::new(), glyph: Some(NETWORK_GLYPH), ..known(PathBuf::from(fileops::NETWORK), 0.0) });
        }
        for v in &visited {
            let path = PathBuf::from(&v.path);
            add(known(path.clone(), worth(&path)));
        }
        for k in all.iter_mut().filter(|k| fileops::is_home(&k.path)) {
            k.within.clear();
        }
        let asked = self.jump.asked + 1;
        self.jump = Jump { purpose, files, known: all, field: Field::new(2048), asked, ..Jump::default() };
        self.jump_find();
        self.show_sheet(Some(Sheet::Go));
        // The folders just inside the ones in the sidebar, and which of the visited are gone:
        // read off this thread. Other computers and slow drives aren't woken for it.
        let around: Vec<PathBuf> = self.places.iter().map(|p| p.path.clone()).filter(|p| !fileops::is_home(p)).chain(self.pins()).collect();
        let visited: Vec<PathBuf> = visited.into_iter().map(|v| PathBuf::from(v.path)).collect();
        self.jump_learn(move || {
            let mut inside = Vec::new();
            for dir in around.iter().filter(|d| !fileops::remote(d)) {
                let hidden = |e: &std::fs::DirEntry| {
                    use std::os::windows::fs::MetadataExt;
                    e.metadata().is_ok_and(|m| m.file_attributes() & 0x6 != 0)
                };
                inside.extend(std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && !hidden(e)).take(1000).map(|e| e.path()));
            }
            let gone = visited.into_iter().filter(|p| !fileops::remote(p) && matches!(std::fs::metadata(p), Err(e) if e.kind() == std::io::ErrorKind::NotFound)).collect();
            Learnt::Around(inside, gone)
        });
    }

    fn jump_learn(&self, find: impl FnOnce() -> Learnt + Send + 'static) {
        let (slot, hwnd) = (self.jump.learnt.clone(), self.hwnd.0 as isize);
        let _ = std::thread::Builder::new().name("jump".into()).spawn(move || {
            let learnt = find();
            slot.lock().unwrap().push(learnt);
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_JUMP, WPARAM(0), LPARAM(0));
            }
        });
    }

    /// Something a thread was finding out has come.
    pub(super) fn jump_learnt(&mut self) {
        let news = std::mem::take(&mut *self.jump.learnt.lock().unwrap());
        for learnt in news {
            match learnt {
                Learnt::Around(inside, gone) => {
                    let chosen = self.jump.found.get(self.jump.at).filter(|_| self.jump.at > 0).map(|k| k.path.clone());
                    self.jump.known.retain(|k| !gone.contains(&k.path));
                    let mut seen: HashSet<String> = self.jump.known.iter().map(|k| key(&k.path)).collect();
                    seen.insert(key(&self.dir));
                    for path in inside {
                        if seen.insert(key(&path)) {
                            // Behind anything that's been visited or put in the sidebar.
                            self.jump.known.push(known(path, -0.4));
                        }
                    }
                    if !is_path(&self.jump.field.text()) {
                        self.jump_find();
                        // Nothing moves out from under a choice that's been made.
                        if let Some(at) = chosen.and_then(|p| self.jump.found.iter().position(|k| k.path == p)) {
                            self.jump.at = at;
                        }
                    }
                }
                Learnt::Typed(asked, found) if asked == self.jump.asked => {
                    self.jump_changed();
                    self.jump.found = found;
                    self.jump.at = 0;
                    self.jump.waiting = false;
                    if let Some(tab) = self.jump.enter.take() {
                        self.jump_enter(tab);
                    }
                }
                Learnt::Typed(..) => {}
            }
        }
        self.invalidate();
    }

    /// The box has gone: whatever was still to happen in it won't.
    pub(super) fn jump_drop(&mut self) {
        self.jump.asked += 1;
        self.jump.waiting = false;
        self.jump.enter = None;
        self.jump.files.clear();
    }

    /// What's listed has changed: until it's drawn, there are no rows for the mouse to press,
    /// rather than the old ones standing for new folders.
    fn jump_changed(&mut self) {
        self.hits.retain(|(_, hit)| !matches!(hit, Hit::GoRow(_)));
    }

    /// What's typed has changed: find what fits it.
    fn jump_find(&mut self) {
        // An answer to what was typed before isn't wanted any more, whatever is typed now.
        self.jump.asked += 1;
        self.jump_changed();
        let text = self.jump.field.text();
        self.jump.at = 0;
        self.sheet_scroll = 0.0;
        self.jump.enter = None;
        if is_path(&text) {
            self.jump.waiting = true;
            let asked = self.jump.asked;
            return self.jump_learn(move || Learnt::Typed(asked, onward(&text)));
        }
        self.jump.waiting = false;
        let empty = text.trim().is_empty();
        let mut fits: Vec<(f64, &Known)> = self
            .jump
            .known
            .iter()
            // With nothing typed: where they've been and what's in the sidebar.
            .filter(|k| !empty || k.worth >= 0.0)
            .filter_map(|k| {
                let path = k.path.to_string_lossy();
                let own = k.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let fit = [jump::fit(&text, &path, &k.name), jump::fit(&text, &path, &own)].into_iter().flatten().reduce(f64::max)?;
                Some((fit + k.worth, k))
            })
            .collect();
        fits.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.path.as_os_str().len().cmp(&b.1.path.as_os_str().len())));
        self.jump.found = fits.into_iter().take(60).map(|(_, k)| k.clone()).collect();
    }

    /// A character typed into it.
    pub(super) fn jump_char(&mut self, text: &str) {
        self.jump.field.insert(text);
        self.jump_find();
        self.invalidate();
    }

    /// The mouse in its text box: pressed, dragged (`extend`) or pressed twice (`all`).
    pub(super) fn jump_mouse(&mut self, x: f32, extend: bool, all: bool) {
        let units = self.sheet_fields.first().map(|(_, layout, ox, _)| units_at(layout, x - ox));
        let f = &mut self.jump.field;
        match units {
            Some(units) if !all => f.place(f.from_units(units), extend),
            _ => f.select_all(),
        }
        self.invalidate();
    }

    pub(super) fn jump_key(&mut self, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) {
        let last = self.jump.found.len().saturating_sub(1);
        match vk {
            VK_ESCAPE => return self.show_sheet(None),
            VK_K if ctrl => return self.show_sheet(None),
            VK_DOWN => self.jump.at = if self.jump.at >= last { 0 } else { self.jump.at + 1 },
            VK_UP => self.jump.at = if self.jump.at == 0 { last } else { self.jump.at - 1 },
            VK_NEXT => self.jump.at = (self.jump.at + 8).min(last),
            VK_PRIOR => self.jump.at = self.jump.at.saturating_sub(8),
            VK_RETURN => return self.jump_enter(ctrl),
            VK_TAB => {
                // On into the folder chosen: its path, ready for more. The folder that's typed
                // out already goes on to the first one in it.
                let typed = key(&fileops::typed_path(&self.jump.field.text()));
                let at = if self.jump.found.get(self.jump.at).is_some_and(|k| key(&k.path) == typed) { self.jump.at + 1 } else { self.jump.at };
                if let Some(k) = self.jump.found.get(at).filter(|k| !fileops::is_home(&k.path)) {
                    let path = format!("{}\\", k.path.to_string_lossy().trim_end_matches('\\'));
                    self.jump.field = Field::with_text(&path, 2048);
                    self.jump.field.to_end(true, false);
                    self.jump_find();
                }
            }
            _ => {
                if edit_key(self.hwnd, &mut self.jump.field, vk, ctrl, shift) {
                    self.jump_find();
                }
            }
        }
        self.jump.reveal = matches!(vk, VK_DOWN | VK_UP | VK_NEXT | VK_PRIOR);
        self.invalidate();
    }

    /// Go to the one chosen, or send the files there.
    pub(super) fn jump_enter(&mut self, tab: bool) {
        // A path that's just been typed hasn't been looked up yet.
        if self.jump.waiting {
            self.jump.enter = Some(tab);
            return;
        }
        let Some(to) = self.jump.found.get(self.jump.at).map(|k| k.path.clone()) else { return };
        let (purpose, files) = (self.jump.purpose, std::mem::take(&mut self.jump.files));
        self.show_sheet(None);
        if purpose != Purpose::Go {
            return self.send(files, to, purpose == Purpose::Move);
        }
        // A file typed out: its folder, with the file picked out.
        let (dir, name) = match (to.is_file(), to.parent()) {
            (true, Some(parent)) => (parent.to_path_buf(), to.file_name().map(|n| n.to_string_lossy().into_owned())),
            _ => (to, None),
        };
        self.visiting = true;
        if (tab || self.prefs.up) && self.pick.is_none() {
            if let Some(at) = self.tabs.iter().enumerate().position(|(i, t)| i != self.tab && !t.settings && key(&t.dir) == key(&dir)) {
                self.switch_tab(at);
            } else {
                self.new_tab(dir, true);
            }
        } else {
            self.go(dir);
        }
        if let Some(name) = name {
            self.pick_out(&name);
        }
    }

    // ---- Sending files somewhere ----

    /// Where the menus offer to send what's selected: the folders in the other tabs, then
    /// the sidebar's. Kept, for the menu to say which by its number.
    pub(super) fn send_entry(&mut self, moving: bool) -> Entry {
        let picked = self.selection();
        let mut to: Vec<(PathBuf, String)> = Vec::new();
        let mut lines = Vec::new();
        let tabs: Vec<PathBuf> = self.tabs.iter().enumerate().filter(|(i, t)| *i != self.tab && !t.settings).map(|(_, t)| t.dir.clone()).collect();
        let pins = self.pins();
        let places: Vec<PathBuf> = self.places.iter().map(|p| p.path.clone()).collect();
        for part in [tabs, pins, places] {
            let before = to.len();
            for dir in part {
                // Not a list of places, not where they are, and not one of them or inside it.
                let there = |p: &PathBuf| p.parent().is_some_and(|d| key(d) == key(&dir)) || Path::new(&key(&dir)).starts_with(key(p));
                if fileops::net(&dir).is_some() || fileops::is_home(&dir) || picked.iter().any(there) || to.iter().any(|(d, _)| key(d) == key(&dir)) {
                    continue;
                }
                to.push((dir.clone(), place_name(&dir)));
            }
            if to.len() > before && before > 0 {
                lines.push(before);
            }
        }
        let mut entries = Vec::new();
        for (i, (dir, name)) in to.iter().enumerate() {
            if lines.contains(&i) {
                entries.push(Entry::Separator);
            }
            // Two of the same name say which each is.
            let alike = to.iter().filter(|(_, n)| n == name).count() > 1;
            let label = match dir.parent().filter(|_| alike) {
                Some(up) => format!("{name}  ·  {}", place_name(up)),
                None => name.clone(),
            };
            entries.push(Entry::Item { label, key: "", cmd: Cmd::Files(Act::SendTo(moving, i)), mark: Mark::None, enabled: true });
        }
        if !entries.is_empty() {
            entries.push(Entry::Separator);
        }
        entries.push(Entry::Item { label: "Another folder…".into(), key: "", cmd: Cmd::Files(Act::SendElsewhere(moving)), mark: Mark::None, enabled: true });
        self.destinations = to.into_iter().map(|(d, _)| d).collect();
        Entry::Sub { label: if moving { "Move to" } else { "Copy to" }.into(), entries }
    }

    /// Copy or move files to a folder that isn't showing, and say so once it's done.
    pub(super) fn send(&mut self, files: Vec<PathBuf>, to: PathBuf, moving: bool) {
        if !to.is_dir() {
            return self.say(&format!("{} isn't there any more", place_name(&to)));
        }
        let name = place_name(&to);
        if let Some(token) = self.transfer(files, to, moving) {
            self.sent.insert(token, name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_told_from_a_name_and_completed() {
        assert!(["C:", "c:\\us", "~", "%TEMP%", "\\\\nas", "a/b", "\"C:\\x"].iter().all(|t| is_path(t)));
        assert!(["down", "my files", "", "a"].iter().all(|t| !is_path(t)));
        let dir = std::env::temp_dir().join(format!("view jump {}", std::process::id()));
        for name in ["alpha 10", "alpha 2", "beta"] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
        }
        std::fs::write(dir.join("alpha.txt"), "x").unwrap();
        let names = |text: &str| onward(&format!("{}\\{text}", dir.display())).into_iter().map(|k| k.name).collect::<Vec<_>>();
        let own = dir.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(names("AL"), ["alpha 2", "alpha 10"]);
        assert_eq!(names(""), [own.as_str(), "alpha 2", "alpha 10", "beta"]);
        assert_eq!(names("beta"), ["beta"]);
        assert_eq!(names("alpha.txt"), ["alpha.txt"]);
        assert!(names("gamma").is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
