//! 3D models in the Space preview: STL, 3MF, OBJ, glTF, FBX and the rest [`mesh`] reads. The
//! file is read and turned into triangles on a thread of its own; Direct3D draws them, lit, into
//! a texture of the window's size, and Direct2D puts that on screen like a picture.
//!
//! Drag to turn the model, Shift+drag or the middle button to move it, and the wheel zooms
//! towards the mouse. It can be drawn solid, with its edges, or as a see-through wireframe, in
//! perspective or flat (orthographic), from named views, or turning on its own, and stood on
//! whichever of its axes is up. Measuring picks two points on its surface, snapping to corners,
//! and gives the distance between them.
//!
//! It's drawn again only when the view changes, so a still model costs nothing.

use crate::gfx::Gpu;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};
use view_core::mesh::{self, Axis, Mesh};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob, ID3DInclude};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{PCSTR, s};

/// Posted when a model has been read.
pub const WM_MODEL: u32 = WM_APP + 7;

/// The view's starting angles, in radians: a three-quarter view from the front, a little above.
const YAW: f32 = -0.6;
const PITCH: f32 = 0.45;
/// The camera's field of view, top to bottom.
const FOV: f32 = 0.5;
/// Vertices per buffer: one buffer that's too big can fail on a small GPU.
const PER_BUFFER: usize = 3 * 1_000_000;
/// Triangles per box that picking can pass over at once.
const PER_BOX: usize = 128;
/// How long the camera takes to glide to a named view.
const GLIDE: Duration = Duration::from_millis(320);
/// How fast the turntable turns, in radians a second: a turn in about 12 seconds.
const SPIN: f32 = 0.52;

/// How the model's surface is drawn.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shading {
    Solid,
    /// Solid, with every triangle's edges drawn over it.
    Edges,
    /// Only the edges, front and back alike, to see through it.
    Wire,
}

impl Shading {
    pub fn next(self) -> Shading {
        match self {
            Shading::Solid => Shading::Edges,
            Shading::Edges => Shading::Wire,
            Shading::Wire => Shading::Solid,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Shading::Solid => "Solid",
            Shading::Edges => "Solid with edges",
            Shading::Wire => "Wireframe",
        }
    }
}

/// The views CAD programs name. Models are Z-up, and the front looks along +Y.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Preset {
    /// The three-quarter view it opens with.
    Home,
    Front,
    Back,
    Left,
    Right,
    Top,
    Bottom,
}

impl Preset {
    /// What the views button steps through.
    const CYCLE: [Preset; 5] = [Preset::Front, Preset::Right, Preset::Top, Preset::Left, Preset::Home];

    fn angles(self) -> (f32, f32) {
        use std::f32::consts::{FRAC_PI_2, PI};
        match self {
            Preset::Home => (YAW, PITCH),
            Preset::Front => (0.0, 0.0),
            Preset::Back => (PI, 0.0),
            Preset::Left => (-FRAC_PI_2, 0.0),
            Preset::Right => (FRAC_PI_2, 0.0),
            Preset::Top => (0.0, FRAC_PI_2),
            Preset::Bottom => (0.0, -FRAC_PI_2),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Preset::Home => "Home view",
            Preset::Front => "Front",
            Preset::Back => "Back",
            Preset::Left => "Left",
            Preset::Right => "Right",
            Preset::Top => "Top",
            Preset::Bottom => "Bottom",
        }
    }
}

/// Where the camera is: turned, zoomed, and moved sideways (in the model's units, across the
/// screen).
#[derive(Clone, Copy, PartialEq, Debug)]
struct Pose {
    yaw: f32,
    pitch: f32,
    zoom: f32,
    pan: [f32; 2],
}

impl Pose {
    const HOME: Pose = Pose { yaw: YAW, pitch: PITCH, zoom: 1.0, pan: [0.0, 0.0] };

    fn lerp(a: Pose, b: Pose, t: f32) -> Pose {
        let l = |x: f32, y: f32| x + (y - x) * t;
        // Zoom eases evenly in scale, not in amount.
        Pose { yaw: l(a.yaw, b.yaw), pitch: l(a.pitch, b.pitch), zoom: (a.zoom.ln() + (b.zoom.ln() - a.zoom.ln()) * t).exp(), pan: [l(a.pan[0], b.pan[0]), l(a.pan[1], b.pan[1])] }
    }
}

/// What the measuring draws over the model, in window pixels.
pub struct Overlay {
    /// The points picked, at most two.
    pub marks: Vec<(f32, f32)>,
    /// Where the next click would land, and whether that's snapped to a corner.
    pub hover: Option<(f32, f32, bool)>,
    /// "24.60 mm", with "X 12.00  Y 3.10  Z 20.40" under it, once there are two points.
    pub label: Option<(String, String)>,
}

struct Loaded {
    /// Three corners per triangle, centred on the model, sorted so near triangles sit together.
    positions: Vec<[f32; 3]>,
    /// The surface normal at each of them, from files that have them; empty to light each
    /// triangle flat.
    normals: Vec<[f32; 3]>,
    /// The bounds of each run of [`PER_BOX`] triangles.
    boxes: Vec<([f32; 3], [f32; 3])>,
    /// The farthest corner from the centre.
    radius: f32,
    mm_per_unit: f32,
    facts: Facts,
    /// Which way was up in the file as it was read.
    was: Axis,
}

/// What the line at the bottom says about a model.
struct Facts {
    triangles: usize,
    /// Along the model's own X, Y and Z, in millimetres.
    size_mm: [f32; 3],
    /// Triangles were left out.
    cut: bool,
}

enum State {
    Loading(Receiver<Result<Loaded, String>>),
    Ready { info: String, facts: Facts, was: Axis, radius: f32, mm_per_unit: f32, positions: Vec<[f32; 3]>, normals: Vec<[f32; 3]>, boxes: Vec<([f32; 3], [f32; 3])>, scene: Option<Scene> },
    Failed(String),
}

pub struct Model {
    pub path: PathBuf,
    hwnd: isize,
    state: State,
    /// Where the camera is, or is gliding to.
    pose: Pose,
    /// Gliding to `pose` from this one, since then.
    glide: Option<(Instant, Pose)>,
    /// Turning on its own, last moved at this time.
    spin: Option<Instant>,
    pub ortho: bool,
    pub shading: Shading,
    /// The next named view the views button goes to.
    next_preset: usize,
    pub measuring: bool,
    /// Which of the model's axes it stands on.
    pub up: Axis,
    /// The axis to stand it on once it's read, if not the one its file was read with.
    wanted: Option<Axis>,
    /// The points picked for measuring, in the model's centred units.
    marks: Vec<[f32; 3]>,
    /// The point under the mouse while measuring, and whether it snapped to a corner.
    hover: Option<([f32; 3], bool)>,
    /// The size it was last drawn at, in pixels.
    size: (u32, u32),
    /// The theme it was last drawn for.
    dark: bool,
    /// The view or the colours changed since the last drawing.
    dirty: bool,
}

impl Model {
    /// Read a model, to stand on `up` if given (as remembered for its kind of file), or else
    /// the way its file was read.
    pub fn open(path: &Path, hwnd: HWND, up: Option<Axis>) -> Model {
        let mut m = Model {
            path: path.to_path_buf(),
            hwnd: hwnd.0 as isize,
            state: State::Failed(String::new()),
            pose: Pose::HOME,
            glide: None,
            spin: None,
            ortho: false,
            shading: Shading::Solid,
            next_preset: 0,
            measuring: false,
            up: up.unwrap_or_default(),
            wanted: up,
            marks: Vec::new(),
            hover: None,
            size: (1, 1),
            dark: true,
            dirty: true,
        };
        m.load();
        m
    }

    fn load(&mut self) {
        let (send, recv) = channel();
        let path = self.path.clone();
        let hwnd = self.hwnd;
        // The first model's shaders are compiled while it's read, not after.
        if SHADERS.get().is_none() {
            let _ = std::thread::Builder::new().name("shaders".into()).spawn(shaders);
        }
        let _ = std::thread::Builder::new().name("model".into()).spawn(move || {
            let result = read(&path);
            if send.send(result).is_ok() {
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_MODEL, WPARAM(0), LPARAM(0));
                }
            }
        });
        self.state = State::Loading(recv);
    }

    /// Take the model once it's read. True if something changed.
    pub fn poll(&mut self) -> bool {
        let State::Loading(rx) = &self.state else { return false };
        self.state = match rx.try_recv() {
            Ok(Ok(l)) => {
                self.up = self.wanted.unwrap_or(l.was);
                let info = describe(&l.facts, mesh::reorient(l.was, self.up));
                State::Ready { info, facts: l.facts, was: l.was, radius: l.radius, mm_per_unit: l.mm_per_unit, positions: l.positions, normals: l.normals, boxes: l.boxes, scene: None }
            }
            Ok(Err(e)) => State::Failed(e),
            Err(TryRecvError::Disconnected) => State::Failed("View couldn't read this model.".into()),
            Err(TryRecvError::Empty) => return false,
        };
        self.dirty = true;
        true
    }

    pub fn failed(&self) -> Option<&str> {
        match &self.state {
            State::Failed(e) => Some(e),
            _ => None,
        }
    }

    pub fn ready(&self) -> bool {
        matches!(self.state, State::Ready { .. })
    }

    /// "54,076 triangles · 55.8 × 71.7 × 18.2 mm"
    pub fn info(&self) -> Option<&str> {
        match &self.state {
            State::Ready { info, .. } => Some(info),
            _ => None,
        }
    }

    /// Whether it's moving by itself, so the window should keep painting.
    pub fn moving(&self) -> bool {
        self.spin.is_some() || self.glide.is_some()
    }

    pub fn spinning(&self) -> bool {
        self.spin.is_some()
    }

    /// The camera as it is this moment, partway through a glide or not.
    fn now(&self) -> Pose {
        match self.glide {
            Some((at, from)) => {
                let t = (at.elapsed().as_secs_f32() / GLIDE.as_secs_f32()).min(1.0);
                let t = 1.0 - (1.0 - t).powi(3);
                Pose::lerp(from, self.pose, t)
            }
            None => self.pose,
        }
    }

    /// Stop gliding where it is, so a drag or the wheel carries on from what's on screen.
    fn settle(&mut self) {
        self.pose = self.now();
        self.glide = None;
        // What was under the mouse moves away from it.
        self.hover = None;
    }

    /// Turn by a drag of `dx`, `dy` pixels.
    pub fn turn(&mut self, dx: f32, dy: f32) {
        self.settle();
        self.spin = None;
        self.pose.yaw -= dx * 0.008;
        self.pose.pitch = (self.pose.pitch + dy * 0.008).clamp(-std::f32::consts::FRAC_PI_2, std::f32::consts::FRAC_PI_2);
        self.dirty = true;
    }

    /// Move it across the screen by a drag of `dx`, `dy` pixels, so it stays under the mouse.
    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        self.settle();
        let Some(radius) = self.radius() else { return };
        let per_px = 2.0 * self.distance(radius, self.pose.zoom) / ((1.0 / (FOV / 2.0).tan()) * self.size.1.max(1) as f32);
        self.pose.pan[0] += dx * per_px;
        self.pose.pan[1] -= dy * per_px;
        self.dirty = true;
    }

    /// Zoom by `factor`, keeping the point under `at` (window pixels) where it is.
    pub fn zoom_by(&mut self, factor: f32, at: Option<(f32, f32)>) {
        self.settle();
        let before = self.pose.zoom;
        self.pose.zoom = (before * factor).clamp(0.2, 400.0);
        if let (Some((x, y)), Some(radius)) = (at, self.radius()) {
            let (w, h) = (self.size.0.max(1) as f32, self.size.1.max(1) as f32);
            let (nx, ny) = (x / w * 2.0 - 1.0, 1.0 - y / h * 2.0);
            let ys = 1.0 / (FOV / 2.0).tan();
            let change = self.distance(radius, self.pose.zoom) - self.distance(radius, before);
            self.pose.pan[0] += nx * (w / h) / ys * change;
            self.pose.pan[1] += ny / ys * change;
        }
        self.dirty = true;
    }

    /// Glide to a named view, the whole model in sight.
    pub fn show(&mut self, preset: Preset) {
        self.spin = None;
        self.hover = None;
        let from = self.now();
        let (yaw, pitch) = preset.angles();
        // The short way round.
        let tau = std::f32::consts::TAU;
        let yaw = from.yaw + ((yaw - from.yaw + std::f32::consts::PI).rem_euclid(tau) - std::f32::consts::PI);
        self.pose = Pose { yaw, pitch, zoom: 1.0, pan: [0.0, 0.0] };
        self.glide = Some((Instant::now(), from));
        self.dirty = true;
        if let Some(i) = Preset::CYCLE.iter().position(|&p| p == preset) {
            self.next_preset = (i + 1) % Preset::CYCLE.len();
        } else {
            self.next_preset = 0;
        }
    }

    /// The next of the named views, for the button that steps through them.
    pub fn next_view(&mut self) -> Preset {
        let p = Preset::CYCLE[self.next_preset % Preset::CYCLE.len()];
        self.show(p);
        p
    }

    pub fn reset_view(&mut self) {
        self.show(Preset::Home);
    }

    pub fn toggle_spin(&mut self) {
        self.settle();
        self.spin = if self.spin.is_some() { None } else { Some(Instant::now()) };
        self.dirty = true;
    }

    pub fn toggle_ortho(&mut self) {
        self.ortho = !self.ortho;
        self.dirty = true;
    }

    /// Stand it on this axis, or (with none) the next. The camera stays where it is, so the
    /// front view is still the front.
    pub fn set_up(&mut self, to: Option<Axis>) -> Axis {
        self.up = to.unwrap_or(self.up.next());
        self.wanted = Some(self.up);
        self.hover = None;
        if let State::Ready { info, facts, was, .. } = &mut self.state {
            *info = describe(facts, mesh::reorient(*was, self.up));
        }
        self.dirty = true;
        self.up
    }

    /// Draw it this way, or (with none) the next way.
    pub fn set_shading(&mut self, to: Option<Shading>) -> Shading {
        self.shading = to.unwrap_or(self.shading.next());
        self.dirty = true;
        self.shading
    }

    pub fn toggle_measure(&mut self) {
        self.measuring = !self.measuring;
        self.hover = None;
        if !self.measuring {
            self.marks.clear();
        }
    }

    /// Esc while measuring: forget the points, or stop measuring if there are none. False if
    /// it wasn't measuring.
    pub fn escape(&mut self) -> bool {
        if !self.measuring {
            return false;
        }
        if self.marks.is_empty() {
            self.toggle_measure();
        } else {
            self.marks.clear();
        }
        true
    }

    /// While measuring, what's under the mouse. True if that changed.
    pub fn hover_at(&mut self, x: f32, y: f32, snap: f32) -> bool {
        if !self.measuring {
            return false;
        }
        let hit = self.pick(x, y, snap);
        let changed = hit != self.hover;
        self.hover = hit;
        changed
    }

    /// The mouse left the model, or it's being dragged.
    pub fn unhover(&mut self) -> bool {
        self.hover.take().is_some()
    }

    /// A click while measuring: the first point, the second, or a new first. True if it
    /// landed on the model.
    pub fn click(&mut self, x: f32, y: f32, snap: f32) -> bool {
        if !self.measuring {
            return false;
        }
        let Some((p, snapped)) = self.pick(x, y, snap) else { return false };
        if self.marks.len() >= 2 {
            self.marks.clear();
        }
        self.marks.push(p);
        self.hover = Some((p, snapped));
        true
    }

    /// The distance measured, to copy: "24.60 mm (X 12.00, Y 3.10, Z 20.40)".
    pub fn measurement(&self) -> Option<String> {
        let (d, [x, y, z]) = self.distance_mm()?;
        Some(format!("{} mm (X {}, Y {}, Z {})", mm(d), mm(x), mm(y), mm(z)))
    }

    fn distance_mm(&self) -> Option<(f32, [f32; 3])> {
        let State::Ready { mm_per_unit, .. } = &self.state else { return None };
        let [a, b] = [self.marks.first()?, self.marks.get(1)?];
        let d = [0, 1, 2].map(|i| (b[i] - a[i]).abs() * mm_per_unit);
        Some(((d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt(), d))
    }

    /// What to say at the bottom while measuring, in place of the model's size.
    pub fn hint(&self) -> Option<&'static str> {
        match (self.measuring, self.marks.len()) {
            (true, 0) => Some("Click a point on the model to measure from"),
            (true, 1) => Some("Click a second point"),
            _ => None,
        }
    }

    /// The measuring marks, placed on screen for the view as it is now.
    pub fn overlay(&self) -> Option<Overlay> {
        if !self.measuring {
            return None;
        }
        let cam = self.camera()?;
        let marks: Vec<(f32, f32)> = self.marks.iter().filter_map(|&p| cam.project(p)).collect();
        let hover = self.hover.and_then(|(p, snapped)| cam.project(p).map(|(x, y)| (x, y, snapped)));
        let label = self.distance_mm().map(|(d, [x, y, z])| (format!("{} mm", mm(d)), format!("X {}   Y {}   Z {}", mm(x), mm(y), mm(z))));
        Some(Overlay { marks, hover, label })
    }

    /// The theme changed, or the GPU was replaced: draw again, on the new one if need be.
    pub fn reset(&mut self, device_lost: bool) {
        self.dirty = true;
        if device_lost {
            if let State::Ready { scene, .. } = &mut self.state {
                *scene = None;
            }
        }
    }

    /// Draw the model into its texture if anything changed. Call before Direct2D starts the frame.
    pub fn prepare(&mut self, device: &ID3D11Device, gpu: &Gpu, width: u32, height: u32, dark: bool) {
        if dark != self.dark {
            self.dark = dark;
            self.dirty = true;
        }
        self.size = (width.max(1), height.max(1));
        if let Some(last) = self.spin {
            let now = Instant::now();
            // A long gap (the window was hidden) doesn't jump.
            let dt = (now - last).as_secs_f32().min(0.1);
            self.settle();
            self.pose.yaw -= dt * SPIN;
            self.spin = Some(now);
            self.dirty = true;
        }
        if let Some((at, _)) = self.glide {
            self.dirty = true;
            if at.elapsed() >= GLIDE {
                self.glide = None;
            }
        }
        let cam = self.camera();
        let (shading, dirty) = (self.shading, self.dirty);
        let State::Ready { positions, normals, scene, .. } = &mut self.state else { return };
        if scene.is_none() {
            match Scene::new(device, positions, normals) {
                Some(s) => *scene = Some(s),
                None => {
                    self.state = State::Failed("View couldn't draw this model on this graphics card.".into());
                    return;
                }
            }
        }
        let Some(scene) = scene else { return };
        let resized = scene.target.as_ref().is_none_or(|t| (t.width, t.height) != (width, height));
        if resized {
            scene.target = Target::new(device, gpu, width, height);
        }
        if let (true, true, Some(cam)) = (dirty || resized, scene.target.is_some(), cam) {
            scene.draw(&cam, shading, dark);
            self.dirty = false;
        }
    }

    pub fn bitmap(&self) -> Option<&ID2D1Bitmap1> {
        match &self.state {
            State::Ready { scene: Some(s), .. } => s.target.as_ref().map(|t| &t.bitmap),
            _ => None,
        }
    }

    fn radius(&self) -> Option<f32> {
        match &self.state {
            State::Ready { radius, .. } => Some(*radius),
            _ => None,
        }
    }

    /// How far back the camera is: far enough at zoom 1 that the whole model fits, across the
    /// narrower way.
    fn distance(&self, radius: f32, zoom: f32) -> f32 {
        let aspect = self.size.0 as f32 / self.size.1.max(1) as f32;
        let half = ((FOV / 2.0).tan() * aspect.min(1.0)).atan();
        radius / half.sin() * 1.06 / zoom
    }

    fn camera(&self) -> Option<Camera> {
        let State::Ready { radius, was, .. } = &self.state else { return None };
        let (radius, stand) = (*radius, mesh::reorient(*was, self.up));
        let pose = self.now();
        let (width, height) = (self.size.0 as f32, self.size.1 as f32);
        let aspect = width / height;
        let ys = 1.0 / (FOV / 2.0).tan();
        let dist = self.distance(radius, pose.zoom);
        // Flat, the camera stays back past the model, and zooming widens or narrows what it
        // sees instead; at zoom 1 it frames the model as the perspective view does.
        let (depth, near, far) = if self.ortho { (radius * 2.0, radius * 0.5, radius * 3.5) } else { (dist, (dist - radius * 1.5).max(dist * 0.002), dist + radius * 1.5) };
        // First stood on the axis chosen as up, if that isn't the one it was read with.
        let [a, b, c] = stand;
        let stand = [a[0], a[1], a[2], 0.0, b[0], b[1], b[2], 0.0, c[0], c[1], c[2], 0.0, 0.0, 0.0, 0.0, 1.0];
        // Models are Z-up; the camera looks along +Z with +Y up. Swapping Y and Z does both.
        let swap = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        let (sy, cy) = pose.yaw.sin_cos();
        let (sp, cp) = pose.pitch.sin_cos();
        let ry = [cy, 0.0, -sy, 0.0, 0.0, 1.0, 0.0, 0.0, sy, 0.0, cy, 0.0, 0.0, 0.0, 0.0, 1.0];
        let rx = [1.0, 0.0, 0.0, 0.0, 0.0, cp, -sp, 0.0, 0.0, sp, cp, 0.0, 0.0, 0.0, 0.0, 1.0];
        let m = mul(&mul(&mul(&stand, &swap), &ry), &rx);
        let r = [[m[0], m[1], m[2]], [m[4], m[5], m[6]], [m[8], m[9], m[10]]];
        Some(Camera { r, t: [pose.pan[0], pose.pan[1], depth], ys, aspect, ortho: self.ortho, half: dist / ys, near, far, width, height })
    }

    /// The point on the model under a window pixel, nearest the camera. Within `snap` pixels of
    /// a corner of the triangle it's on, the corner.
    fn pick(&self, x: f32, y: f32, snap: f32) -> Option<([f32; 3], bool)> {
        let State::Ready { positions, boxes, .. } = &self.state else { return None };
        let cam = self.camera()?;
        let (o, d) = cam.ray(x, y);
        let inv = d.map(|v| if v.abs() > 1e-12 { 1.0 / v } else { f32::INFINITY.copysign(v) });
        let mut best = f32::INFINITY;
        let mut hit = None;
        for (b, (lo, hi)) in boxes.iter().enumerate() {
            let Some(near) = slab(o, inv, *lo, *hi) else { continue };
            if near > best {
                continue;
            }
            let start = b * PER_BOX * 3;
            let end = (start + PER_BOX * 3).min(positions.len());
            for (i, t) in positions[start..end].chunks_exact(3).enumerate() {
                if let Some(dist) = intersect(o, d, t[0], t[1], t[2]) {
                    if dist < best {
                        best = dist;
                        hit = Some(start + i * 3);
                    }
                }
            }
        }
        let first = hit?;
        let p = [0, 1, 2].map(|i| o[i] + d[i] * best);
        // The nearest corner on screen, if it's near enough.
        let corner = positions[first..first + 3]
            .iter()
            .filter_map(|&c| cam.project(c).map(|(cx, cy)| (c, (cx - x).hypot(cy - y))))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .filter(|(_, px)| *px <= snap);
        Some(match corner {
            Some((c, _)) => (c, true),
            None => (p, false),
        })
    }
}

/// A length in millimetres, as precise as it's worth showing.
fn mm(v: f32) -> String {
    if v >= 1000.0 {
        format!("{v:.0}")
    } else if v >= 100.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

/// Where a ray enters a box, if it meets it ahead.
fn slab(o: [f32; 3], inv: [f32; 3], lo: [f32; 3], hi: [f32; 3]) -> Option<f32> {
    let (mut t0, mut t1) = (0.0f32, f32::INFINITY);
    for i in 0..3 {
        let (a, b) = ((lo[i] - o[i]) * inv[i], (hi[i] - o[i]) * inv[i]);
        let (a, b) = if a.is_nan() || b.is_nan() { (f32::NEG_INFINITY, f32::INFINITY) } else { (a.min(b), a.max(b)) };
        t0 = t0.max(a);
        t1 = t1.min(b);
        if t0 > t1 {
            return None;
        }
    }
    Some(t0)
}

/// Where a ray meets a triangle, from either side (Möller and Trumbore).
fn intersect(o: [f32; 3], d: [f32; 3], a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> Option<f32> {
    let e1 = sub(b, a);
    let e2 = sub(c, a);
    let p = cross(d, e2);
    let det = dot(e1, p);
    if det.abs() < 1e-20 {
        return None;
    }
    let inv = 1.0 / det;
    let s = sub(o, a);
    let u = dot(s, p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = cross(s, e1);
    let v = dot(d, q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = dot(e2, q) * inv;
    (t > 0.0).then_some(t)
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// The camera for one frame. A point `p` of the model is at `p · r + t` in the camera's space,
/// which looks along +Z with +Y up.
struct Camera {
    r: [[f32; 3]; 3],
    t: [f32; 3],
    /// 1 / tan(half the field of view).
    ys: f32,
    aspect: f32,
    ortho: bool,
    /// Flat: half the height it sees.
    half: f32,
    near: f32,
    far: f32,
    width: f32,
    height: f32,
}

impl Camera {
    fn world(&self) -> [f32; 16] {
        let (r, t) = (&self.r, &self.t);
        [r[0][0], r[0][1], r[0][2], 0.0, r[1][0], r[1][1], r[1][2], 0.0, r[2][0], r[2][1], r[2][2], 0.0, t[0], t[1], t[2], 1.0]
    }

    fn proj(&self) -> [f32; 16] {
        let (n, f) = (self.near, self.far);
        if self.ortho {
            let q = 1.0 / (f - n);
            [1.0 / (self.half * self.aspect), 0.0, 0.0, 0.0, 0.0, 1.0 / self.half, 0.0, 0.0, 0.0, 0.0, q, 0.0, 0.0, 0.0, -n * q, 1.0]
        } else {
            let q = f / (f - n);
            [self.ys / self.aspect, 0.0, 0.0, 0.0, 0.0, self.ys, 0.0, 0.0, 0.0, 0.0, q, 1.0, 0.0, 0.0, -n * q, 0.0]
        }
    }

    fn to_view(&self, p: [f32; 3]) -> [f32; 3] {
        [0, 1, 2].map(|j| p[0] * self.r[0][j] + p[1] * self.r[1][j] + p[2] * self.r[2][j] + self.t[j])
    }

    /// From the camera's space back to the model's: the inverse turn, as it's a rotation.
    fn to_model(&self, v: [f32; 3]) -> [f32; 3] {
        [0, 1, 2].map(|i| v[0] * self.r[i][0] + v[1] * self.r[i][1] + v[2] * self.r[i][2])
    }

    /// Where a point of the model is in the window, unless it's behind the camera.
    fn project(&self, p: [f32; 3]) -> Option<(f32, f32)> {
        let v = self.to_view(p);
        let (sx, sy) = if self.ortho {
            (v[0] / (self.half * self.aspect), v[1] / self.half)
        } else {
            if v[2] <= self.near * 0.5 {
                return None;
            }
            (v[0] * self.ys / self.aspect / v[2], v[1] * self.ys / v[2])
        };
        Some(((sx + 1.0) / 2.0 * self.width, (1.0 - sy) / 2.0 * self.height))
    }

    /// The ray through a window pixel, in the model's space: where it starts, and its way.
    fn ray(&self, x: f32, y: f32) -> ([f32; 3], [f32; 3]) {
        let (nx, ny) = (x / self.width * 2.0 - 1.0, 1.0 - y / self.height * 2.0);
        let (o, d) = if self.ortho { ([nx * self.aspect * self.half, ny * self.half, 0.0], [0.0, 0.0, 1.0]) } else { ([0.0; 3], [nx * self.aspect / self.ys, ny / self.ys, 1.0]) };
        (self.to_model(sub(o, self.t)), self.to_model(d))
    }
}

fn read(path: &Path) -> Result<Loaded, String> {
    // Past this, it would be more triangles than the preview shows anyway, at a cost in memory.
    if std::fs::metadata(path).is_ok_and(|m| m.len() > 1 << 30) {
        return Err("This model is too big to preview.".into());
    }
    // With any files beside it that it names, such as a glTF's buffers.
    let started = Instant::now();
    let mesh = mesh::read_path(path)?;
    crate::util::trace(&format!("model: {} triangles read in {:.1} ms", mesh.triangles(), started.elapsed().as_secs_f64() * 1000.0));
    Ok(prepare_mesh(mesh))
}

/// Centre the triangles, and sort them along a space-filling curve so the boxes that picking
/// skips past stay small.
fn prepare_mesh(m: Mesh) -> Loaded {
    let c = [0, 1, 2].map(|i| (m.min[i] + m.max[i]) / 2.0);
    let ext = [0, 1, 2].map(|i| (m.max[i] - m.min[i]).max(1e-12));
    let triangles = m.corners.len() / 3;
    let mut order: Vec<(u32, u32)> = (0..triangles)
        .map(|t| {
            let k = [0, 1, 2].map(|i| {
                let mid = (m.corners[t * 3][i] + m.corners[t * 3 + 1][i] + m.corners[t * 3 + 2][i]) / 3.0;
                (((mid - m.min[i]) / ext[i]).clamp(0.0, 1.0) * 1023.0) as u32
            });
            (spread(k[0]) | spread(k[1]) << 1 | spread(k[2]) << 2, t as u32)
        })
        .collect();
    order.sort_unstable_by_key(|&(k, _)| k);
    let mut positions = Vec::with_capacity(triangles * 3);
    let mut radius: f32 = 0.0;
    for &(_, t) in &order {
        for p in &m.corners[t as usize * 3..t as usize * 3 + 3] {
            let p = [p[0] - c[0], p[1] - c[1], p[2] - c[2]];
            radius = radius.max(dot(p, p).sqrt());
            positions.push(p);
        }
    }
    let smooth = m.normals.len() == m.corners.len();
    let normals = if smooth { order.iter().flat_map(|&(_, t)| m.normals[t as usize * 3..t as usize * 3 + 3].iter().copied()).collect() } else { Vec::new() };
    let boxes = positions
        .chunks(PER_BOX * 3)
        .map(|run| {
            let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
            for p in run {
                for i in 0..3 {
                    lo[i] = lo[i].min(p[i]);
                    hi[i] = hi[i].max(p[i]);
                }
            }
            (lo, hi)
        })
        .collect();
    let facts = Facts { triangles: m.triangles(), size_mm: m.size_mm(), cut: m.cut };
    Loaded { positions, normals, boxes, radius: radius.max(1e-6), mm_per_unit: m.mm_per_unit, facts, was: m.up }
}

/// "54,076 triangles · 55.8 × 71.7 × 18.2 mm": width, depth and height as it stands, after
/// `stand` turns it.
fn describe(f: &Facts, stand: [[f32; 3]; 3]) -> String {
    let [w, d, h] = [0, 1, 2].map(|j| (0..3).map(|i| f.size_mm[i] * stand[i][j].abs()).sum::<f32>());
    let size = |v: f32| if v >= 1000.0 { format!("{v:.0}") } else if v >= 10.0 { format!("{v:.1}") } else { format!("{v:.2}") };
    let mut info = format!("{} triangles  ·  {} × {} × {} mm", group(f.triangles), size(w), size(d), size(h));
    if f.cut {
        info.push_str("  ·  the rest left out");
    }
    info
}

/// Ten bits, with two zero bits after each, for a Morton code.
fn spread(v: u32) -> u32 {
    let mut x = v & 0x3FF;
    x = (x | x << 16) & 0x030000FF;
    x = (x | x << 8) & 0x0300F00F;
    x = (x | x << 4) & 0x030C30C3;
    x = (x | x << 2) & 0x09249249;
    x
}

fn group(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

// ---- Drawing ----

const SHADER: &str = r#"
cbuffer View : register(b0) {
    row_major float4x4 world;
    row_major float4x4 proj;
    float4 colour;
    float4 mode;
};
struct In { float3 p : POSITION; float3 n : NORMAL; };
struct Out { float4 p : SV_POSITION; float3 n : NORMAL; float3 v : TEXCOORD0; };
Out vs(In i) {
    Out o;
    float4 w = mul(float4(i.p, 1), world);
    o.v = w.xyz;
    o.p = mul(w, proj);
    o.n = mul(float4(i.n, 0), world).xyz;
    return o;
}
float4 ps(Out i) : SV_TARGET {
    // Lines are one flat colour.
    if (mode.x > 0.5) return float4(colour.rgb, 1);
    float3 n = normalize(i.n);
    // Flat, the eye is straight back, not at a point.
    float3 e = mode.y > 0.5 ? float3(0, 0, -1) : normalize(-i.v);
    // Files often get their triangles' winding wrong: light whichever side faces the eye. The
    // triangle's own plane says which side that is; a smooth normal can lean past the edge of
    // a curve and seem to face away when it doesn't.
    float3 g = cross(ddx(i.v), ddy(i.v));
    if (dot(g, e) < 0) g = -g;
    if (dot(n, g) < 0) n = -n;
    float3 key = normalize(float3(-0.5, 0.8, -0.6));
    float3 fill = normalize(float3(0.7, -0.2, -0.6));
    float d = saturate(dot(n, key)) * 0.72 + saturate(dot(n, fill)) * 0.22;
    float spec = pow(saturate(dot(n, normalize(key + e))), 48) * 0.22;
    float rim = pow(1 - saturate(dot(n, e)), 3) * 0.12;
    return float4(colour.rgb * (0.26 + d) + spec + rim, 1);
}
"#;

#[repr(C)]
struct Constants {
    world: [f32; 16],
    proj: [f32; 16],
    colour: [f32; 4],
    /// x: lines (1) or lit surfaces; y: flat projection (1).
    mode: [f32; 4],
}

struct Scene {
    context: ID3D11DeviceContext,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    layout: ID3D11InputLayout,
    buffers: Vec<(ID3D11Buffer, u32)>,
    constants: ID3D11Buffer,
    raster: ID3D11RasterizerState,
    /// Lines, pulled a little towards the eye so they win over the surface they lie on.
    wire: ID3D11RasterizerState,
    depth: ID3D11DepthStencilState,
    depth_equal: ID3D11DepthStencilState,
    target: Option<Target>,
}

struct Target {
    width: u32,
    height: u32,
    rtv: ID3D11RenderTargetView,
    colour: ID3D11Texture2D,
    dsv: ID3D11DepthStencilView,
    resolved: ID3D11Texture2D,
    bitmap: ID2D1Bitmap1,
}

/// The vertex and pixel shaders, compiled once per run.
static SHADERS: OnceLock<Option<(Vec<u8>, Vec<u8>)>> = OnceLock::new();

/// The compiled shaders, waiting for them if they're being compiled.
fn shaders() -> Option<&'static (Vec<u8>, Vec<u8>)> {
    SHADERS.get_or_init(|| Some((compile(s!("vs"), s!("vs_4_0"))?, compile(s!("ps"), s!("ps_4_0"))?))).as_ref()
}

fn compile(entry: PCSTR, target: PCSTR) -> Option<Vec<u8>> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    let ok = unsafe { D3DCompile(SHADER.as_ptr() as *const _, SHADER.len(), PCSTR::null(), None, None::<&ID3DInclude>, entry, target, D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &mut code, Some(&mut errors)) };
    if ok.is_err() {
        if let Some(e) = errors {
            let msg = unsafe { std::slice::from_raw_parts(e.GetBufferPointer() as *const u8, e.GetBufferSize()) };
            crate::util::trace(&format!("shader: {}", String::from_utf8_lossy(msg)));
        }
        return None;
    }
    let code = code?;
    Some(unsafe { std::slice::from_raw_parts(code.GetBufferPointer() as *const u8, code.GetBufferSize()) }.to_vec())
}

impl Scene {
    /// `normals`, one per corner, or empty to light each triangle flat.
    fn new(device: &ID3D11Device, positions: &[[f32; 3]], normals: &[[f32; 3]]) -> Option<Scene> {
        unsafe {
            let (vs_code, ps_code) = shaders()?;
            let mut vs = None;
            device.CreateVertexShader(vs_code, None, Some(&mut vs)).ok()?;
            let mut ps = None;
            device.CreatePixelShader(ps_code, None, Some(&mut ps)).ok()?;
            let elements = [
                D3D11_INPUT_ELEMENT_DESC { SemanticName: s!("POSITION"), SemanticIndex: 0, Format: DXGI_FORMAT_R32G32B32_FLOAT, InputSlot: 0, AlignedByteOffset: 0, InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA, InstanceDataStepRate: 0 },
                D3D11_INPUT_ELEMENT_DESC { SemanticName: s!("NORMAL"), SemanticIndex: 0, Format: DXGI_FORMAT_R32G32B32_FLOAT, InputSlot: 0, AlignedByteOffset: 12, InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA, InstanceDataStepRate: 0 },
            ];
            let mut layout = None;
            device.CreateInputLayout(&elements, vs_code, Some(&mut layout)).ok()?;
            let mut buffers = Vec::new();
            // Corners with their normals: the surface's where the file has them, or else the
            // triangle's, for flat shading the way slicers show models. A buffer's worth at a
            // time, so there's never a second whole copy.
            for (at, chunk) in positions.chunks(PER_BUFFER).enumerate() {
                let mut v = Vec::with_capacity(chunk.len() * 6);
                for (i, t) in chunk.chunks_exact(3).enumerate() {
                    let n = cross(sub(t[1], t[0]), sub(t[2], t[0]));
                    let len = dot(n, n).sqrt();
                    let flat = if len > 0.0 { n.map(|x| x / len) } else { [0.0, 0.0, 1.0] };
                    let first = at * PER_BUFFER + i * 3;
                    for (k, p) in t.iter().enumerate() {
                        let n = normals.get(first + k).unwrap_or(&flat);
                        v.extend_from_slice(&[p[0], p[1], p[2], n[0], n[1], n[2]]);
                    }
                }
                if v.is_empty() {
                    continue;
                }
                let desc = D3D11_BUFFER_DESC { ByteWidth: (v.len() * 4) as u32, Usage: D3D11_USAGE_IMMUTABLE, BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32, ..Default::default() };
                let init = D3D11_SUBRESOURCE_DATA { pSysMem: v.as_ptr() as *const _, ..Default::default() };
                let mut b = None;
                device.CreateBuffer(&desc, Some(&init), Some(&mut b)).ok()?;
                buffers.push((b?, (v.len() / 6) as u32));
            }
            let desc = D3D11_BUFFER_DESC { ByteWidth: size_of::<Constants>() as u32, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
            let mut constants = None;
            device.CreateBuffer(&desc, None, Some(&mut constants)).ok()?;
            let rd = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), MultisampleEnable: true.into(), AntialiasedLineEnable: false.into(), ..Default::default() };
            let mut raster = None;
            device.CreateRasterizerState(&rd, Some(&mut raster)).ok()?;
            let wd = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_WIREFRAME, DepthBias: -2000, SlopeScaledDepthBias: -1.5, ..rd };
            let mut wire = None;
            device.CreateRasterizerState(&wd, Some(&mut wire)).ok()?;
            let dd = D3D11_DEPTH_STENCIL_DESC { DepthEnable: true.into(), DepthWriteMask: D3D11_DEPTH_WRITE_MASK_ALL, DepthFunc: D3D11_COMPARISON_LESS, ..Default::default() };
            let mut depth = None;
            device.CreateDepthStencilState(&dd, Some(&mut depth)).ok()?;
            let de = D3D11_DEPTH_STENCIL_DESC { DepthFunc: D3D11_COMPARISON_LESS_EQUAL, ..dd };
            let mut depth_equal = None;
            device.CreateDepthStencilState(&de, Some(&mut depth_equal)).ok()?;
            Some(Scene { context: device.GetImmediateContext().ok()?, vs: vs?, ps: ps?, layout: layout?, buffers, constants: constants?, raster: raster?, wire: wire?, depth: depth?, depth_equal: depth_equal?, target: None })
        }
    }

    fn draw(&self, cam: &Camera, shading: Shading, dark: bool) {
        let Some(t) = &self.target else { return };
        let surface = if dark { [0.70, 0.73, 0.78, 1.0] } else { [0.62, 0.66, 0.72, 1.0] };
        let edges = if dark { [0.16, 0.17, 0.20, 1.0] } else { [0.24, 0.26, 0.30, 1.0] };
        let wires = if dark { [0.76, 0.80, 0.88, 1.0] } else { [0.22, 0.25, 0.31, 1.0] };
        let flat = if cam.ortho { 1.0 } else { 0.0 };
        let (world, proj) = (cam.world(), cam.proj());
        unsafe {
            let c = &self.context;
            c.ClearRenderTargetView(&t.rtv, &[0.0, 0.0, 0.0, 0.0]);
            c.ClearDepthStencilView(&t.dsv, D3D11_CLEAR_DEPTH.0, 1.0, 0);
            c.OMSetRenderTargets(Some(&[Some(t.rtv.clone())]), &t.dsv);
            c.OMSetBlendState(None, None, 0xFFFF_FFFF);
            let vp = D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: t.width as f32, Height: t.height as f32, MinDepth: 0.0, MaxDepth: 1.0 };
            c.RSSetViewports(Some(&[vp]));
            c.IASetInputLayout(&self.layout);
            c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.VSSetShader(&self.vs, None);
            c.PSSetShader(&self.ps, None);
            c.VSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            c.PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            let pass = |colour: [f32; 4], lines: bool| {
                let constants = Constants { world, proj, colour, mode: [if lines { 1.0 } else { 0.0 }, flat, 0.0, 0.0] };
                c.UpdateSubresource(&self.constants, 0, None, &constants as *const _ as *const _, 0, 0);
                c.RSSetState(if lines { &self.wire } else { &self.raster });
                c.OMSetDepthStencilState(if lines { &self.depth_equal } else { &self.depth }, 0);
                let stride = 24u32;
                let offset = 0u32;
                for (b, count) in &self.buffers {
                    c.IASetVertexBuffers(0, 1, Some(&Some(b.clone())), Some(&stride), Some(&offset));
                    c.Draw(*count, 0);
                }
            };
            match shading {
                Shading::Solid => pass(surface, false),
                Shading::Edges => {
                    pass(surface, false);
                    pass(edges, true);
                }
                Shading::Wire => pass(wires, true),
            }
            c.OMSetRenderTargets(None, None);
            c.ResolveSubresource(&t.resolved, 0, &t.colour, 0, DXGI_FORMAT_B8G8R8A8_UNORM);
            c.Flush();
        }
    }
}

fn mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut m = [0f32; 16];
    for r in 0..4 {
        for c in 0..4 {
            m[r * 4 + c] = (0..4).map(|k| a[r * 4 + k] * b[k * 4 + c]).sum();
        }
    }
    m
}

impl Target {
    fn new(device: &ID3D11Device, gpu: &Gpu, width: u32, height: u32) -> Option<Target> {
        let (width, height) = (width.max(1), height.max(1));
        let samples = [8u32, 4, 2].into_iter().find(|&n| unsafe { device.CheckMultisampleQualityLevels(DXGI_FORMAT_B8G8R8A8_UNORM, n) }.is_ok_and(|q| q > 0)).unwrap_or(1);
        let desc = |format, samples, bind: u32| D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        unsafe {
            let mut colour = None;
            device.CreateTexture2D(&desc(DXGI_FORMAT_B8G8R8A8_UNORM, samples, D3D11_BIND_RENDER_TARGET.0 as u32), None, Some(&mut colour)).ok()?;
            let colour = colour?;
            let mut rtv = None;
            device.CreateRenderTargetView(&colour, None, Some(&mut rtv)).ok()?;
            let mut depth = None;
            device.CreateTexture2D(&desc(DXGI_FORMAT_D32_FLOAT, samples, D3D11_BIND_DEPTH_STENCIL.0 as u32), None, Some(&mut depth)).ok()?;
            let mut dsv = None;
            device.CreateDepthStencilView(&depth?, None, Some(&mut dsv)).ok()?;
            let mut resolved = None;
            device.CreateTexture2D(&desc(DXGI_FORMAT_B8G8R8A8_UNORM, 1, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32), None, Some(&mut resolved)).ok()?;
            let resolved = resolved?;
            let bitmap = gpu.wrap_texture_premultiplied(&resolved)?;
            Some(Target { width, height, rtv: rtv?, colour, dsv: dsv?, resolved, bitmap })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rays_meet_triangles_from_either_side() {
        let (a, b, c) = ([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        assert_eq!(intersect([0.2, 0.2, -1.0], [0.0, 0.0, 1.0], a, b, c), Some(1.0));
        assert_eq!(intersect([0.2, 0.2, 1.0], [0.0, 0.0, -1.0], a, b, c), Some(1.0));
        assert_eq!(intersect([0.9, 0.9, -1.0], [0.0, 0.0, 1.0], a, b, c), None);
        assert_eq!(intersect([0.2, 0.2, 1.0], [0.0, 0.0, 1.0], a, b, c), None);
    }

    #[test]
    fn rays_find_boxes_ahead() {
        let inv = [f32::INFINITY, f32::INFINITY, 1.0];
        assert_eq!(slab([0.5, 0.5, -2.0], inv, [0.0; 3], [1.0; 3]), Some(2.0));
        assert_eq!(slab([1.5, 0.5, -2.0], inv, [0.0; 3], [1.0; 3]), None);
    }

    fn camera(ortho: bool) -> Camera {
        let (sy, cy) = 0.7f32.sin_cos();
        let r = [[cy, 0.0, -sy], [0.0, 1.0, 0.0], [sy, 0.0, cy]];
        Camera { r, t: [0.3, -0.2, 5.0], ys: 4.0, aspect: 1.5, ortho, half: 1.2, near: 0.1, far: 10.0, width: 600.0, height: 400.0 }
    }

    /// A point projected to the screen lies on the ray back through that pixel.
    #[test]
    fn projecting_and_picking_agree() {
        for ortho in [false, true] {
            let cam = camera(ortho);
            let p = [0.4, -0.3, 0.25];
            let (x, y) = cam.project(p).unwrap();
            let (o, d) = cam.ray(x, y);
            let to = sub(p, o);
            let along = dot(to, d) / dot(d, d);
            let off = sub(to, d.map(|v| v * along));
            assert!(dot(off, off).sqrt() < 1e-4, "ortho {ortho}: {off:?}");
        }
    }

    #[test]
    fn spread_interleaves() {
        assert_eq!(spread(0b11), 0b1001);
        assert_eq!(spread(0x3FF) | spread(0x3FF) << 1 | spread(0x3FF) << 2, (1 << 30) - 1);
    }
}
