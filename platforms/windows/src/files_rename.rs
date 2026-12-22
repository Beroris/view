//! F2 with several files selected: a sheet that renames them together, showing what each
//! will be called before anything is touched. What the names come out as is worked out in
//! `view_core::rename`.

use super::*;
use more::{Sheet, Stamp, Undo};
use view_core::rename::{self, Change, How, Named};

/// The ways of renaming, as the sheet lists them, and what each one's two boxes are for.
pub const WAYS: [(&str, [&str; 2]); 3] = [("Replace text", ["Find", "Replace with"]), ("Add text", ["Before the name", "After the name"]), ("Number", ["New name", "Start at"])];

pub struct Batch {
    pub names: Vec<Named>,
    paths: Vec<PathBuf>,
    others: HashSet<(String, String)>,
    pub way: usize,
    /// Two boxes for each way, so going from one way to another and back loses nothing.
    fields: [Field; 6],
    pub scrolls: [f32; 2],
    /// Which box is typed in: 2 is the "Match case" switch.
    pub on: usize,
    pub case: bool,
    pub changes: Vec<Change>,
}

impl Batch {
    pub fn field(&self, which: usize) -> &Field {
        &self.fields[self.way * 2 + which.min(1)]
    }

    fn field_mut(&mut self, which: usize) -> &mut Field {
        &mut self.fields[self.way * 2 + which.min(1)]
    }

    fn how(&self) -> How {
        let (a, b) = (self.field(0).text(), self.field(1).text());
        match self.way {
            0 => How::Replace { find: a, with: b, case: self.case },
            1 => How::Add { before: a, after: b },
            _ => How::Number { name: a.trim().to_string(), start: b.trim().parse().unwrap_or(1) },
        }
    }

    fn plan(&mut self) {
        self.changes = rename::plan(&self.names, &self.how(), &self.others);
    }

    /// How many will get a new name, and how many can't have the one they'd get.
    pub fn counts(&self) -> (usize, usize) {
        let stuck = self.changes.iter().filter(|c| c.trouble.is_some()).count();
        (self.names.iter().zip(&self.changes).filter(|(n, c)| c.trouble.is_none() && c.to != n.name).count(), stuck)
    }
}

impl Browser {
    pub(super) fn batch_open(&mut self) {
        self.leave_fields();
        let picked: Vec<usize> = self.rows.iter().copied().filter(|i| self.selected.contains(i)).collect();
        let place = |p: &Path| p.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        let names: Vec<Named> = picked.iter().map(|&i| &self.items[i]).map(|it| Named { place: place(&it.path), name: it.name.clone(), folder: it.dir }).collect();
        let paths: Vec<PathBuf> = picked.iter().map(|&i| self.items[i].path.clone()).collect();
        // What's beside them, whose names are taken. It's only for saying so beforehand:
        // Windows won't put one file in place of another whatever this says.
        let ours: HashSet<(String, String)> = names.iter().map(|n| (n.place.to_lowercase(), n.name.to_lowercase())).collect();
        let mut others = HashSet::new();
        for dir in names.iter().map(|n| n.place.clone()).collect::<HashSet<_>>() {
            let here = dir.eq_ignore_ascii_case(&self.dir.to_string_lossy());
            let beside: Vec<String> = if here {
                self.items[..self.here].iter().map(|it| it.name.clone()).collect()
            } else if fileops::remote(Path::new(&dir)) {
                Vec::new()
            } else {
                std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
            };
            others.extend(beside.into_iter().map(|n| (dir.to_lowercase(), n.to_lowercase())).filter(|k| !ours.contains(k)));
        }
        let empty = || Field::new(255);
        let mut batch = Batch { names, paths, others, way: 0, fields: [empty(), empty(), empty(), empty(), empty(), Field::with_text("1", 9)], scrolls: [0.0; 2], on: 0, case: false, changes: Vec::new() };
        batch.plan();
        self.batch = Some(batch);
        self.show_sheet(Some(Sheet::Rename));
    }

    pub(super) fn batch_way(&mut self, way: usize) {
        let Some(b) = &mut self.batch else { return };
        (b.way, b.on, b.scrolls) = (way % WAYS.len(), 0, [0.0; 2]);
        b.field_mut(0).select_all();
        b.plan();
        self.sheet_scroll = 0.0;
        self.invalidate();
    }

    pub(super) fn batch_case(&mut self) {
        let Some(b) = &mut self.batch else { return };
        b.case = !b.case;
        b.plan();
        self.invalidate();
    }

    pub(super) fn batch_char(&mut self, text: &str) {
        let Some(b) = &mut self.batch else { return };
        if b.on == 2 {
            if text == " " {
                self.batch_case();
            }
            return;
        }
        // The number to start at is a number.
        if b.way == 2 && b.on == 1 && !text.chars().all(|c| c.is_ascii_digit()) {
            return;
        }
        let on = b.on;
        b.field_mut(on).insert(text);
        b.plan();
        self.invalidate();
    }

    pub(super) fn batch_key(&mut self, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) {
        let page = 200.0 * self.scale();
        let hwnd = self.hwnd;
        let Some(b) = &mut self.batch else { return self.show_sheet(None) };
        match vk {
            VK_ESCAPE => return self.show_sheet(None),
            VK_RETURN => return self.batch_apply(),
            VK_TAB if ctrl => {
                let to = if shift { b.way + WAYS.len() - 1 } else { b.way + 1 };
                return self.batch_way(to);
            }
            VK_TAB => {
                let stops = if b.way == 0 { 3 } else { 2 };
                b.on = (b.on + if shift { stops - 1 } else { 1 }) % stops;
                if b.on < 2 {
                    let on = b.on;
                    b.field_mut(on).select_all();
                }
            }
            VK_DOWN | VK_NEXT => self.sheet_scroll = (self.sheet_scroll + if vk == VK_NEXT { page } else { page / 5.0 }).min(self.sheet_max),
            VK_UP | VK_PRIOR => self.sheet_scroll = (self.sheet_scroll - if vk == VK_PRIOR { page } else { page / 5.0 }).max(0.0),
            _ if b.on < 2 => {
                let on = b.on;
                if edit_key(hwnd, b.field_mut(on), vk, ctrl, shift) {
                    b.plan();
                }
            }
            _ => {}
        }
        self.invalidate();
    }

    /// The mouse in one of the boxes: pressed, dragged (`extend`) or pressed twice (`all`).
    pub(super) fn batch_mouse(&mut self, which: usize, x: f32, extend: bool, all: bool) {
        let units = self.sheet_fields.iter().find(|(i, ..)| *i == which).map(|(_, layout, ox, _)| units_at(layout, x - ox));
        let Some(b) = &mut self.batch else { return };
        b.on = which;
        if let (Some(units), false) = (units, all) {
            let f = b.field_mut(which);
            f.place(f.from_units(units), extend);
        } else {
            b.field_mut(which).select_all();
        }
        self.invalidate();
    }

    /// Rename them, all that can be. One Ctrl+Z puts every name back.
    pub(super) fn batch_apply(&mut self) {
        if self.batch.as_ref().is_none_or(|b| b.counts().0 == 0) {
            return;
        }
        let Some(b) = self.batch.take() else { return };
        self.show_sheet(None);
        let mut now = b.paths.clone();
        let mut done: Vec<(PathBuf, PathBuf, Stamp)> = Vec::new();
        let mut why = None;
        let steps = rename::steps(&b.names, &b.changes, |i| format!("{}.renaming-{}-{i}", b.names[i].name.chars().take(100).collect::<String>(), std::process::id()));
        let mut rename = |now: &mut Vec<PathBuf>, i: usize, name: &str| {
            let to = now[i].with_file_name(name);
            match fileops::rename_new(&now[i], &to) {
                Ok(()) => {
                    if let Some(stamp) = Stamp::of(&to) {
                        done.push((now[i].clone(), to.clone(), stamp));
                    }
                    let was = std::mem::replace(&mut now[i], to.clone());
                    // A search can have found a folder and things inside it: they're
                    // somewhere else now too.
                    if b.names[i].folder {
                        for path in now.iter_mut() {
                            if let Some(inside) = path.strip_prefix(&was).ok().filter(|p| !p.as_os_str().is_empty()).map(|p| to.join(p)) {
                                *path = inside;
                            }
                        }
                    }
                }
                Err(e) => why = Some((now[i].clone(), e)),
            }
        };
        for (i, to) in steps {
            rename(&mut now, i, &to);
        }
        // One that stepped aside and couldn't get to its new name goes back to its old one.
        let called = |path: &Path, name: &str| path.file_name().is_some_and(|n| n.to_string_lossy() == name);
        for i in 0..now.len() {
            if !called(&now[i], &b.names[i].name) && !called(&now[i], &b.changes[i].to) {
                rename(&mut now, i, &b.names[i].name);
            }
        }
        let renamed = (0..now.len()).filter(|&i| !called(&now[i], &b.names[i].name)).count();
        let left = b.counts().0 - renamed;
        self.select_many = now.into_iter().collect();
        if !done.is_empty() {
            self.did(Undo::Renamed(done));
        }
        let items = |n: usize| if n == 1 { "1 item".to_string() } else { format!("{n} items") };
        match why {
            Some((path, e)) if left > 0 => {
                self.say(&format!("Renamed {}; {left} kept {} old name", items(renamed), if left == 1 { "its" } else { "their" }));
                self.rename_failed(path, &e);
            }
            _ => self.say(&format!("Renamed {}", items(renamed))),
        }
        self.list();
        self.seek_afresh();
    }

    /// Windows wouldn't rename a file: if that's because a program has it open, find out
    /// which, and say so. False if it was something else.
    pub(super) fn rename_failed(&mut self, path: PathBuf, e: &std::io::Error) -> bool {
        // 32 is Windows' number for a file in use, and 5 what it says of a folder with one in it.
        if !matches!(e.raw_os_error(), Some(32 | 5)) || fileops::remote(&path) {
            return false;
        }
        let (hwnd, folder) = (self.hwnd.0 as isize, path.is_dir());
        if e.raw_os_error() == Some(5) && !folder {
            return false;
        }
        let _ = std::thread::Builder::new().name("in use".into()).spawn(move || {
            let note = crate::inuse::without(vec![path], "renamed").1;
            *fileops::NOTE.lock().unwrap() = Some((note.unwrap_or_else(|| "Another app was using it. Try again.".into()), false));
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_OPDONE, WPARAM(0), LPARAM(0));
            }
        });
        true
    }
}
