//! 3D models for the preview, read into one list of triangles:
//!
//! - STL (binary and text), OBJ, PLY (text and binary) and OFF: plain lists of corners and faces.
//! - 3MF: a zip of XML, opened with [`crate::zip`], including the "production" layout Bambu
//!   Studio and PrusaSlicer write, where the shapes sit in files of their own.
//! - AMF: XML, sometimes zipped.
//! - glTF 2.0 (`.gltf` and `.glb`): JSON with binary buffers, inside the file, written into it
//!   as base64, or in `.bin` files beside it. Draco and meshopt compression aren't read.
//! - FBX, binary and text: the meshes, placed by their models' move, turn and scale.
//! - 3DS: the old 3D Studio chunks.
//! - COLLADA (`.dae`), VRML (`.wrl`, gzipped or not) and X3D: scenes of placed shapes.
//! - STEP (`.step`, `.stp`), from CAD programs: exact surfaces, turned into triangles by
//!   [`crate::step`].
//!
//! Formats made Y-up are stood on Z like the rest. Many files don't say which way is up, and
//! are taken as Z-up; [`Axis`] and [`reorient`] let the viewer stand them on another axis.
//! Parts are placed where their files put them, and sizes come out in millimetres where the
//! file says its unit. Faces with more than three
//! corners become fans of triangles. No OS calls but reading the files a glTF names beside it,
//! in [`read_path`]: drawing is the platform's business.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// More than this many triangles and the rest are left out, to keep memory sensible.
pub const MAX_TRIANGLES: usize = 2_500_000;
/// The most shapes a file places, counting each copy of a part.
const MAX_PLACED: usize = 100_000;
/// The most a packed file or buffer may unpack to.
const MAX_UNPACKED: usize = 1 << 30;
/// How deep scenes may nest.
const MAX_DEPTH: usize = 64;

pub struct Mesh {
    /// Three corners per triangle.
    pub corners: Vec<[f32; 3]>,
    /// The surface's own normal at each corner, for files that describe exact surfaces (STEP),
    /// so curves are lit smooth. Empty when each triangle is lit flat.
    pub normals: Vec<[f32; 3]>,
    pub min: [f32; 3],
    pub max: [f32; 3],
    /// Millimetres per unit of the coordinates: STL and OBJ don't say, and are taken as 1.
    pub mm_per_unit: f32,
    /// Triangles were left out past [`MAX_TRIANGLES`].
    pub cut: bool,
    /// Which way was up in the file, as it was read: the corners have been stood on Z from it.
    pub up: Axis,
}

/// Which of a model's axes points up.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Axis {
    #[default]
    Z,
    Y,
    X,
}

impl Axis {
    pub const ALL: [Axis; 3] = [Axis::Z, Axis::Y, Axis::X];

    pub fn next(self) -> Axis {
        match self {
            Axis::Z => Axis::Y,
            Axis::Y => Axis::X,
            Axis::X => Axis::Z,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Axis::Z => "Z up",
            Axis::Y => "Y up",
            Axis::X => "X up",
        }
    }

    /// The turn that stands a model with this axis up on Z.
    fn stand(self) -> Transform {
        match self {
            Axis::Z => IDENTITY,
            Axis::Y => Y_UP,
            Axis::X => X_UP,
        }
    }
}

/// The turn from a model read as `was` up, and so stood on Z, to the same model stood on Z from
/// `up` instead: rows a point is multiplied by, as `p · m`.
pub fn reorient(was: Axis, up: Axis) -> [[f32; 3]; 3] {
    let s = was.stand();
    // The stands are turns, so turning back is the transpose.
    let back: Transform = [s[0], s[3], s[6], s[1], s[4], s[7], s[2], s[5], s[8], 0.0, 0.0, 0.0];
    let m = then(&back, &up.stand());
    [[m[0], m[1], m[2]], [m[3], m[4], m[5]], [m[6], m[7], m[8]]]
}

/// The kind of model, as "STEP" or "STL", for remembering which way is up in it, if its files
/// don't say. None for kinds that do, in the file or in their standard, such as glTF and 3MF.
pub fn up_unsaid(ext: &str) -> Option<&'static str> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "step" | "stp" => "STEP",
        "stl" => "STL",
        "obj" => "OBJ",
        "ply" => "PLY",
        "off" => "OFF",
        "amf" => "AMF",
        "3ds" => "3DS",
        _ => return None,
    })
}

impl Mesh {
    fn new() -> Mesh {
        Mesh { corners: Vec::new(), normals: Vec::new(), min: [f32::MAX; 3], max: [f32::MIN; 3], mm_per_unit: 1.0, cut: false, up: Axis::Z }
    }

    pub fn triangles(&self) -> usize {
        self.corners.len() / 3
    }

    /// Width, depth and height in millimetres.
    pub fn size_mm(&self) -> [f32; 3] {
        if self.corners.is_empty() {
            return [0.0; 3];
        }
        [0, 1, 2].map(|i| (self.max[i] - self.min[i]) * self.mm_per_unit)
    }

    fn push(&mut self, a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> bool {
        if self.corners.len() >= MAX_TRIANGLES * 3 {
            self.cut = true;
            return false;
        }
        for p in [a, b, c] {
            if !p.iter().all(|v| v.is_finite()) {
                return true; // a broken triangle: skip it, keep going
            }
        }
        for p in [a, b, c] {
            for i in 0..3 {
                self.min[i] = self.min[i].min(p[i]);
                self.max[i] = self.max[i].max(p[i]);
            }
            self.corners.push(p);
        }
        true
    }

    fn done(self) -> Result<Mesh, String> {
        if self.corners.is_empty() { Err("There's nothing to show in this model.".into()) } else { Ok(self) }
    }
}

/// Fetches a file a model names beside itself, such as a glTF's `.bin` buffer, by the name the
/// model gives it. None if it can't.
pub type Companion<'a> = &'a dyn Fn(&str) -> Option<Vec<u8>>;

/// Read a model, choosing the format by extension. Files it keeps beside itself (a glTF's
/// buffers) can't be reached from here: [`read_path`] can.
pub fn read(ext: &str, data: &[u8]) -> Result<Mesh, String> {
    read_with(ext, data, &|_| None)
}

/// Where a file a model names is, if that's in the model's own folder or one inside it. Not web
/// addresses, other drives, other computers, or anywhere else on this one, nor by way of a link
/// in the folder that leads there.
fn companion_path(dir: &Path, name: &str) -> Option<PathBuf> {
    // Decoded first, so what's looked at here is what's opened.
    let name = unpercent(name);
    if name.contains([':', '\0']) || name.starts_with(['/', '\\']) {
        return None;
    }
    let mut path = dir.to_path_buf();
    let mut any = false;
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => {}
            // "..", and what Windows would take for it: it drops dots and spaces off an end.
            _ if part.trim_end_matches(['.', ' ']).is_empty() => return None,
            _ => {
                path.push(part);
                // Looked at one by one from the top, so no link is followed on the way.
                if std::fs::symlink_metadata(&path).is_ok_and(|about| about.is_symlink()) {
                    return None;
                }
                any = true;
            }
        }
    }
    any.then_some(path)
}

/// Read a model file, and any files beside it that it names.
pub fn read_path(path: &Path) -> Result<Mesh, String> {
    let data = std::fs::read(path).map_err(|e| format!("View couldn't read this file: {e}"))?;
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let load = |name: &str| -> Option<Vec<u8>> {
        let p = companion_path(&dir, name)?;
        let about = std::fs::metadata(&p).ok()?;
        if !about.is_file() || about.len() > MAX_UNPACKED as u64 {
            return None;
        }
        std::fs::read(p).ok()
    };
    read_with(&ext, &data, &load)
}

/// Read a model, with `load` for the files it names.
pub fn read_with(ext: &str, data: &[u8], load: Companion) -> Result<Mesh, String> {
    let ext = ext.to_ascii_lowercase();
    // VRML and X3D files are often gzipped, whatever they're called.
    let unpacked;
    let data = if matches!(ext.as_str(), "wrl" | "wrz" | "x3d" | "x3dv" | "x3dz") && data.starts_with(&[0x1F, 0x8B]) {
        unpacked = gunzip(data).ok_or("This model is packed in a way View can't read.")?;
        &unpacked[..]
    } else {
        data
    };
    match ext.as_str() {
        "stl" => stl(data),
        "3mf" => three_mf(data),
        "obj" => obj(data),
        "gltf" | "glb" => gltf(data, load),
        "ply" => ply(data),
        "off" => off(data),
        "fbx" => fbx(data),
        "3ds" => three_ds(data),
        "dae" => collada(data),
        "step" | "stp" => step(data),
        "amf" => amf(data),
        "wrl" | "wrz" | "x3dv" => vrml(data),
        "x3d" | "x3dz" => {
            let start = data.iter().position(|b| !b.is_ascii_whitespace() && !matches!(b, 0xEF | 0xBB | 0xBF)).unwrap_or(0);
            if data.get(start) == Some(&b'<') { x3d(data) } else { vrml(data) }
        }
        _ => Err("View can't read this kind of model.".into()),
    }
}

// ---- STL ----

pub fn stl(data: &[u8]) -> Result<Mesh, String> {
    let count = data.get(80..84).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    // Binary files say how many triangles they hold, which fixes their length. Some start with
    // "solid" just like text ones, so the length decides.
    let exact = count.is_some_and(|n| 84 + n * 50 == data.len());
    let text = data.len() >= 5 && data[..5].eq_ignore_ascii_case(b"solid") && !exact && looks_textual(&data[..data.len().min(1024)]);
    if !text {
        let Some(n) = count else { return Err("This STL file is empty.".into()) };
        let n = n.min((data.len() - 84) / 50);
        let mut mesh = Mesh::new();
        let f = |b: &[u8], i: usize| f32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        for t in 0..n {
            let r = &data[84 + t * 50..84 + t * 50 + 50];
            let v = |k: usize| [f(r, 12 + k * 12), f(r, 16 + k * 12), f(r, 20 + k * 12)];
            if !mesh.push(v(0), v(1), v(2)) {
                break;
            }
        }
        return mesh.done();
    }
    let s = String::from_utf8_lossy(data);
    let mut mesh = Mesh::new();
    let mut words = s.split_ascii_whitespace();
    let mut corner = Vec::with_capacity(3);
    while let Some(w) = words.next() {
        if !w.eq_ignore_ascii_case("vertex") {
            continue;
        }
        let mut p = [0f32; 3];
        for v in &mut p {
            *v = words.next().and_then(|x| x.parse().ok()).unwrap_or(f32::NAN);
        }
        corner.push(p);
        if corner.len() == 3 {
            if !mesh.push(corner[0], corner[1], corner[2]) {
                break;
            }
            corner.clear();
        }
    }
    mesh.done()
}

fn looks_textual(b: &[u8]) -> bool {
    b.iter().all(|&c| c == b'\n' || c == b'\r' || c == b'\t' || (32..127).contains(&c))
}

// ---- OBJ ----

pub fn obj(data: &[u8]) -> Result<Mesh, String> {
    if !looks_textual(&data[..data.len().min(512)]) {
        return Err("This isn't a 3D model. Files ending .obj can also be compiled code.".into());
    }
    let s = String::from_utf8_lossy(data);
    let mut points: Vec<[f32; 3]> = Vec::new();
    let mut mesh = Mesh::new();
    let mut face = Vec::new();
    for line in s.lines() {
        let mut w = line.split_ascii_whitespace();
        match w.next() {
            Some("v") => {
                let mut p = [0f32; 3];
                for v in &mut p {
                    *v = w.next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
                }
                points.push(p);
            }
            Some("f") => {
                face.clear();
                for c in w {
                    // "7", "7/2", "7//3" or "7/2/3"; negative counts back from the latest.
                    let Some(i) = c.split('/').next().and_then(|i| i.parse::<i64>().ok()) else { continue };
                    let i = if i < 0 { points.len() as i64 + i } else { i - 1 };
                    if let Some(p) = usize::try_from(i).ok().and_then(|i| points.get(i)) {
                        face.push(*p);
                    }
                }
                // A fan, for faces with more than three corners.
                for k in 1..face.len().saturating_sub(1) {
                    if !mesh.push(face[0], face[k], face[k + 1]) {
                        return mesh.done();
                    }
                }
            }
            _ => {}
        }
    }
    mesh.done()
}

// ---- 3MF ----

use crate::zip::Entry;

fn zip_entries(data: &[u8]) -> Option<Vec<Entry>> {
    crate::zip::entries(data)
}

fn unzip(data: &[u8], e: &Entry) -> Result<Vec<u8>, String> {
    crate::zip::read(data, e).map_err(|_| if e.method == 0 || e.method == 8 { "This 3MF file is damaged.".to_string() } else { "This 3MF file is packed in a way View can't read.".to_string() })
}

/// A 3MF transform: the first three rows turn, the last moves. Points are rows: p × M.
type Transform = [f32; 12];
const IDENTITY: Transform = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];

fn parse_transform(s: Option<&str>) -> Transform {
    let Some(s) = s else { return IDENTITY };
    let v: Vec<f32> = s.split_ascii_whitespace().filter_map(|x| x.parse().ok()).collect();
    v.try_into().unwrap_or(IDENTITY)
}

fn apply(m: &Transform, p: [f32; 3]) -> [f32; 3] {
    [0, 1, 2].map(|c| p[0] * m[c] + p[1] * m[3 + c] + p[2] * m[6 + c] + m[9 + c])
}

/// `a` then `b`.
fn then(a: &Transform, b: &Transform) -> Transform {
    let mut m = [0f32; 12];
    for r in 0..4 {
        for c in 0..3 {
            let mut v = if r == 3 { b[9 + c] } else { 0.0 };
            for k in 0..3 {
                v += a[r * 3 + k] * b[k * 3 + c];
            }
            m[r * 3 + c] = v;
        }
    }
    m
}

#[derive(Default)]
struct Object {
    vertices: Vec<[f32; 3]>,
    triangles: Vec<[u32; 3]>,
    /// Other objects it's made of: which file (None for this one), which object, and where.
    components: Vec<(Option<String>, String, Transform)>,
}

#[derive(Default)]
struct Model {
    objects: HashMap<String, Object>,
    /// What gets built: as components are.
    build: Vec<(Option<String>, String, Transform)>,
    unit_mm: f32,
}

/// Elements and their attributes, in order. Enough XML for 3MF: no DTDs, and entities only
/// matter in names, which aren't used.
fn scan_xml(s: &str, mut each: impl FnMut(&str, &str, bool)) {
    scan_xml_at(s, |name, a, end, _| each(name, a, end));
}

/// As [`scan_xml`], also saying where each tag ends, for the text after it: see [`text_at`].
fn scan_xml_at(s: &str, mut each: impl FnMut(&str, &str, bool, usize)) {
    let b = s.as_bytes();
    let mut i = 0;
    while let Some(k) = s[i..].find('<') {
        i += k + 1;
        match b.get(i) {
            Some(b'?') | Some(b'!') => {
                // Declarations and comments.
                let close = if s[i..].starts_with("!--") { "-->" } else { ">" };
                match s[i..].find(close) {
                    Some(e) => i += e + close.len(),
                    None => return,
                }
                continue;
            }
            Some(b'/') => {
                let Some(e) = s[i..].find('>') else { return };
                let name = local(s[i + 1..i + e].trim());
                each(name, "", true, i + e + 1);
                i += e + 1;
                continue;
            }
            _ => {}
        }
        // The tag runs to the next '>' outside quotes.
        let mut j = i;
        let mut quote = 0u8;
        while j < b.len() {
            let c = b[j];
            if quote != 0 {
                if c == quote {
                    quote = 0;
                }
            } else if c == b'"' || c == b'\'' {
                quote = c;
            } else if c == b'>' {
                break;
            }
            j += 1;
        }
        let tag = &s[i..j.min(b.len())];
        let empty = tag.ends_with('/');
        let tag = tag.trim_end_matches('/');
        let name_end = tag.find(|c: char| c.is_ascii_whitespace()).unwrap_or(tag.len());
        let after = (j + 1).min(b.len());
        each(local(&tag[..name_end]), &tag[name_end..], false, after);
        if empty {
            each(local(&tag[..name_end]), "", true, after);
        }
        i = (j + 1).min(b.len());
    }
}

/// The text from `at` to the next tag.
fn text_at(s: &str, at: usize) -> &str {
    let rest = s.get(at..).unwrap_or("");
    &rest[..rest.find('<').unwrap_or(rest.len())]
}

/// A name without its namespace prefix.
fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// An attribute's value, by its name without prefix.
fn attr<'a>(attrs: &'a str, want: &str) -> Option<&'a str> {
    let b = attrs.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let k0 = i;
        while i < b.len() && b[i] != b'=' && !b[i].is_ascii_whitespace() {
            i += 1;
        }
        let key = &attrs[k0..i];
        while i < b.len() && (b[i] == b'=' || b[i].is_ascii_whitespace()) {
            i += 1;
        }
        let q = *b.get(i)?;
        if q != b'"' && q != b'\'' {
            return None;
        }
        let v0 = i + 1;
        let v1 = v0 + attrs[v0..].find(q as char)?;
        if local(key) == want {
            return Some(&attrs[v0..v1]);
        }
        i = v1 + 1;
    }
    None
}

fn num(a: &str, k: &str) -> f32 {
    attr(a, k).and_then(|v| v.trim().parse().ok()).unwrap_or(f32::NAN)
}

/// Millimetres in a unit, by the name 3MF and AMF give it. Millimetres if it doesn't say.
fn unit_mm(name: Option<&str>) -> f32 {
    match name.unwrap_or("millimeter").trim().to_ascii_lowercase().as_str() {
        "micron" | "micrometer" => 0.001,
        "centimeter" => 10.0,
        "inch" => 25.4,
        "foot" | "feet" => 304.8,
        "meter" => 1000.0,
        _ => 1.0,
    }
}

fn parse_model(xml: &str) -> Model {
    let mut m = Model { unit_mm: 1.0, ..Default::default() };
    let mut current: Option<(String, Object)> = None;
    let mut in_build = false;
    scan_xml(xml, |name, a, end| match (name, end) {
        ("model", false) => {
            m.unit_mm = unit_mm(attr(a, "unit"));
        }
        ("object", false) => current = Some((attr(a, "id").unwrap_or("").to_string(), Object::default())),
        ("object", true) => {
            if let Some((id, o)) = current.take() {
                m.objects.insert(id, o);
            }
        }
        ("vertex", false) => {
            if let Some((_, o)) = &mut current {
                o.vertices.push([num(a, "x"), num(a, "y"), num(a, "z")]);
            }
        }
        ("triangle", false) => {
            if let Some((_, o)) = &mut current {
                let v = |k| attr(a, k).and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(u32::MAX);
                o.triangles.push([v("v1"), v("v2"), v("v3")]);
            }
        }
        ("component", false) => {
            if let Some((_, o)) = &mut current {
                o.components.push((attr(a, "path").map(str::to_string), attr(a, "objectid").unwrap_or("").to_string(), parse_transform(attr(a, "transform"))));
            }
        }
        ("build", false) => in_build = true,
        ("build", true) => in_build = false,
        ("item", false) if in_build => {
            m.build.push((attr(a, "path").map(str::to_string), attr(a, "objectid").unwrap_or("").to_string(), parse_transform(attr(a, "transform"))));
        }
        _ => {}
    });
    m
}

pub fn three_mf(data: &[u8]) -> Result<Mesh, String> {
    let entries = zip_entries(data).ok_or("This 3MF file is damaged.")?;
    let find = |name: &str| {
        let name = name.trim_start_matches('/');
        entries.iter().find(|e| e.name.eq_ignore_ascii_case(name))
    };
    // The main model, as the package's relationships name it.
    let root = find("_rels/.rels")
        .and_then(|e| unzip(data, e).ok())
        .and_then(|rels| {
            let rels = String::from_utf8_lossy(&rels).into_owned();
            let mut target = None;
            scan_xml(&rels, |name, a, end| {
                if name == "Relationship" && !end && attr(a, "Type").is_some_and(|t| t.ends_with("/3dmodel")) && target.is_none() {
                    target = attr(a, "Target").map(|t| t.trim_start_matches('/').to_string());
                }
            });
            target
        })
        .or_else(|| find("3D/3dmodel.model").map(|e| e.name.clone()))
        .or_else(|| entries.iter().find(|e| e.name.to_ascii_lowercase().ends_with(".model")).map(|e| e.name.clone()))
        .ok_or("This 3MF file has no model in it.")?;

    let mut models: HashMap<String, Model> = HashMap::new();
    let load = |path: &str, models: &mut HashMap<String, Model>| -> bool {
        let key = path.trim_start_matches('/').to_ascii_lowercase();
        if models.contains_key(&key) {
            return true;
        }
        let Some(e) = find(&key) else { return false };
        let Ok(bytes) = unzip(data, e) else { return false };
        models.insert(key, parse_model(&String::from_utf8_lossy(&bytes)));
        true
    };
    if !load(&root, &mut models) {
        return Err("This 3MF file is damaged.".into());
    }
    let root_key = root.trim_start_matches('/').to_ascii_lowercase();
    let mut mesh = Mesh::new();
    mesh.mm_per_unit = models[&root_key].unit_mm;
    // At most as many shapes as can be placed (see below).
    let root_model = &models[&root_key];
    let mut build: Vec<_> = root_model.build.iter().take(MAX_PLACED).cloned().collect();
    if build.is_empty() {
        // Nothing to build: show every shape.
        build = root_model.objects.keys().take(MAX_PLACED).map(|id| (None, id.clone(), IDENTITY)).collect();
    }
    // Shapes inside shapes, depth first, with each level's placement applied on the way down.
    let mut stack: Vec<(String, String, Transform, u8)> = build.into_iter().rev().map(|(p, id, t)| (p.map_or(root_key.clone(), |p| p.trim_start_matches('/').to_ascii_lowercase()), id, t, 0)).collect();
    // A shape that holds itself several times over would branch without end, so the number
    // of shapes placed is capped as well as the depth.
    let mut placed = 0usize;
    while let Some((file, id, t, depth)) = stack.pop() {
        placed += 1;
        if placed > MAX_PLACED {
            break;
        }
        if depth > 16 || !load(&file, &mut models) {
            continue;
        }
        let Some(o) = models[&file].objects.get(&id) else { continue };
        for tri in &o.triangles {
            let (Some(a), Some(b), Some(c)) = (o.vertices.get(tri[0] as usize), o.vertices.get(tri[1] as usize), o.vertices.get(tri[2] as usize)) else { continue };
            if !mesh.push(apply(&t, *a), apply(&t, *b), apply(&t, *c)) {
                return mesh.done();
            }
        }
        for (p, cid, ct) in o.components.iter().rev().take(MAX_PLACED.saturating_sub(stack.len())) {
            let f = p.as_ref().map_or(file.clone(), |p| p.trim_start_matches('/').to_ascii_lowercase());
            stack.push((f, cid.clone(), then(ct, &t), depth + 1));
        }
    }
    mesh.done()
}

// ---- Shared by the formats below ----

/// Stands a Y-up model on Z: (x, y, z) becomes (x, -z, y).
const Y_UP: Transform = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0];
/// Stands an X-up model on Z: (x, y, z) becomes (-z, y, x).
const X_UP: Transform = [0.0, 0.0, 1.0, 0.0, 1.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 0.0];

/// A transform from a matrix as it's usually written: three rows that turn a point standing
/// as a column, the last column moving it.
fn from_rows(m: [[f32; 4]; 3]) -> Transform {
    let mut t = [0f32; 12];
    for (r, row) in m.iter().enumerate() {
        for (k, v) in row.iter().enumerate() {
            t[k * 3 + r] = *v;
        }
    }
    t
}

/// Scale, then turn (a unit quaternion: x, y, z, w), then move.
fn trs(t: [f32; 3], q: [f32; 4], s: [f32; 3]) -> Transform {
    let [x, y, z, w] = q;
    let r = [
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - z * w), 2.0 * (x * z + y * w)],
        [2.0 * (x * y + z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - x * w)],
        [2.0 * (x * z - y * w), 2.0 * (y * z + x * w), 1.0 - 2.0 * (x * x + y * y)],
    ];
    from_rows([0, 1, 2].map(|i| [r[i][0] * s[0], r[i][1] * s[1], r[i][2] * s[2], t[i]]))
}

fn moved(t: [f32; 3]) -> Transform {
    trs(t, NO_TURN, [1.0; 3])
}

fn turned(q: [f32; 4]) -> Transform {
    trs([0.0; 3], q, [1.0; 3])
}

const NO_TURN: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// A turn by `angle` radians about `axis`, as a quaternion.
fn axis_angle(axis: [f32; 3], angle: f32) -> [f32; 4] {
    let len = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
    if len == 0.0 || !len.is_finite() || !angle.is_finite() {
        return NO_TURN;
    }
    let (s, c) = (angle / 2.0).sin_cos();
    [axis[0] / len * s, axis[1] / len * s, axis[2] / len * s, c]
}

/// `b`'s turn, then `a`'s.
fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let ([ax, ay, az, aw], [bx, by, bz, bw]) = (a, b);
    [aw * bx + ax * bw + ay * bz - az * by, aw * by - ax * bz + ay * bw + az * bx, aw * bz + ax * by - ay * bx + az * bw, aw * bw - ax * bx - ay * by - az * bz]
}

/// Turns about X, then Y, then Z, in degrees.
fn euler_xyz(deg: [f32; 3]) -> [f32; 4] {
    let [x, y, z] = deg.map(f32::to_radians);
    qmul(axis_angle([0.0, 0.0, 1.0], z), qmul(axis_angle([0.0, 1.0, 0.0], y), axis_angle([1.0, 0.0, 0.0], x)))
}

/// One triangle, by corner numbers, placed by `t`. Corners that aren't there skip it. False
/// once the model is full.
fn tri(mesh: &mut Mesh, points: &[[f32; 3]], [a, b, c]: [usize; 3], t: &Transform) -> bool {
    match (points.get(a), points.get(b), points.get(c)) {
        (Some(a), Some(b), Some(c)) => mesh.push(apply(t, *a), apply(t, *b), apply(t, *c)),
        _ => true,
    }
}

/// A polygon as a fan of triangles from its first corner.
fn fan(mesh: &mut Mesh, points: &[[f32; 3]], face: &[usize], t: &Transform) -> bool {
    (1..face.len().saturating_sub(1)).all(|k| tri(mesh, points, [face[0], face[k], face[k + 1]], t))
}

/// A strip of triangles, each turned the same way round.
fn strip(mesh: &mut Mesh, points: &[[f32; 3]], s: &[usize], t: &Transform) -> bool {
    (0..s.len().saturating_sub(2)).all(|k| tri(mesh, points, if k % 2 == 0 { [s[k], s[k + 1], s[k + 2]] } else { [s[k + 1], s[k], s[k + 2]] }, t))
}

/// Numbers in text, between spaces or commas. Anything else reads as not-a-number.
fn floats(s: &str) -> impl Iterator<Item = f64> + '_ {
    s.split(|c: char| c.is_ascii_whitespace() || c == ',').filter(|w| !w.is_empty()).map(|w| w.parse().unwrap_or(f64::NAN))
}

/// Corner numbers in text, with anything that isn't one as `usize::MAX` (so it's skipped).
fn indices(s: &str) -> Vec<usize> {
    floats(s).map(index).collect()
}

fn index(v: f64) -> usize {
    if v >= 0.0 && v < usize::MAX as f64 { v as usize } else { usize::MAX }
}

/// Points from a flat list of numbers, `stride` to a point, the first three of each.
fn points3(v: &[f64], stride: usize) -> Vec<[f32; 3]> {
    if stride < 3 {
        return Vec::new();
    }
    v.chunks_exact(stride).map(|p| [p[0] as f32, p[1] as f32, p[2] as f32]).collect()
}

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i.checked_add(4)?)?.try_into().ok()?))
}

fn u64_at(b: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(i..i.checked_add(8)?)?.try_into().ok()?))
}

fn f32_at(b: &[u8], i: usize) -> Option<f32> {
    u32_at(b, i).map(f32::from_bits)
}

/// A gzip file's contents.
fn gunzip(data: &[u8]) -> Option<Vec<u8>> {
    if !data.starts_with(&[0x1F, 0x8B, 8]) {
        return None;
    }
    let flags = *data.get(3)?;
    let mut i = 10;
    if flags & 4 != 0 {
        i += 2 + u16_at(data, i)? as usize; // extra fields
    }
    for bit in [8, 16] {
        if flags & bit != 0 {
            i += data.get(i..)?.iter().position(|&b| b == 0)? + 1; // name, comment
        }
    }
    if flags & 2 != 0 {
        i += 2; // header check
    }
    miniz_oxide::inflate::decompress_to_vec_with_limit(data.get(i..)?, MAX_UNPACKED).ok()
}

/// Base64, as in a `data:` address. Either alphabet; spaces are passed over.
fn base64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            c if c.is_ascii_whitespace() => continue,
            _ => return None,
        };
        acc = (acc << 6 | v as u32) & 0xFF_FFFF;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// A file name with its `%20`s and the like turned back into characters.
fn unpercent(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if let (b'%', Some(h), Some(l)) = (b[i], b.get(i + 1).and_then(|&c| hex(c)), b.get(i + 2).and_then(|&c| hex(c))) {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---- glTF ----

use serde_json::Value;

const GLTF_DAMAGED: &str = "This glTF file is damaged.";

/// The parts of a `.glb`: its JSON and its binary buffer.
fn glb(data: &[u8]) -> Result<(&[u8], Option<&[u8]>), String> {
    if u32_at(data, 4) != Some(2) {
        return Err("This is a glTF 1.0 file, an older kind View can't read.".into());
    }
    let (mut json, mut bin) = (None, None);
    let mut i = 12;
    while let (Some(len), Some(kind)) = (u32_at(data, i), u32_at(data, i + 4)) {
        let start = i + 8;
        let Some(body) = data.get(start..start + len as usize) else { break };
        match kind {
            0x4E4F_534A => json = json.or(Some(body)),
            0x004E_4942 => bin = bin.or(Some(body)),
            _ => {}
        }
        i = start + len as usize;
    }
    Ok((json.ok_or(GLTF_DAMAGED)?, bin))
}

pub fn gltf(data: &[u8], load: Companion) -> Result<Mesh, String> {
    let (json, bin) = if data.starts_with(b"glTF") { glb(data)? } else { (data, None) };
    let doc: Value = serde_json::from_slice(json).map_err(|_| GLTF_DAMAGED.to_string())?;
    if doc["asset"]["version"].as_str().is_some_and(|v| v.starts_with('1')) {
        return Err("This is a glTF 1.0 file, an older kind View can't read.".into());
    }
    let compressed = |name: &str| match name {
        "KHR_draco_mesh_compression" => Some("This model is compressed with Draco, which View can't read."),
        "EXT_meshopt_compression" | "KHR_meshopt_compression" => Some("This model is compressed with meshopt, which View can't read."),
        _ => None,
    };
    if let Some(e) = doc["extensionsRequired"].as_array().into_iter().flatten().filter_map(Value::as_str).find_map(compressed) {
        return Err(e.into());
    }
    // The buffers, from the .glb, written in as base64, or from files beside it.
    let mut missing = false;
    let buffers: Vec<Option<Cow<[u8]>>> = doc["buffers"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, b)| {
            let got = match b["uri"].as_str() {
                None if i == 0 => bin.map(Cow::Borrowed),
                None => None,
                Some(uri) if uri.starts_with("data:") => uri.split_once(',').and_then(|(head, body)| if head.ends_with(";base64") { base64(body) } else { Some(unpercent(body).into_bytes()) }).map(Cow::Owned),
                Some(uri) => load(uri).map(Cow::Owned),
            };
            missing |= got.is_none();
            got
        })
        .collect();

    let mut mesh = Mesh::new();
    mesh.mm_per_unit = 1000.0; // metres
    mesh.up = Axis::Y;
    let nodes = doc["nodes"].as_array().map_or(&[][..], |n| n.as_slice());
    let ids = |v: &Value| v.as_array().into_iter().flatten().filter_map(Value::as_u64).map(|i| i as usize).collect::<Vec<_>>();
    let scene = doc["scene"].as_u64().unwrap_or(0) as usize;
    let mut roots = ids(&doc["scenes"][scene]["nodes"]);
    if roots.is_empty() {
        // No scene: every node that isn't another's child.
        let children: std::collections::HashSet<usize> = nodes.iter().flat_map(|n| ids(&n["children"])).collect();
        roots = (0..nodes.len()).filter(|i| !children.contains(i)).collect();
    }
    let mut stack: Vec<(usize, Transform, usize)> = roots.into_iter().rev().map(|i| (i, Y_UP, 0)).collect();
    let mut placed = 0;
    let mut squeezed = None;
    while let Some((i, parent, depth)) = stack.pop() {
        placed += 1;
        let Some(node) = nodes.get(i) else { continue };
        if placed > MAX_PLACED || depth > MAX_DEPTH {
            break;
        }
        let t = then(&gltf_local(node), &parent);
        if let Some(m) = node["mesh"].as_u64() {
            for p in doc["meshes"][m as usize]["primitives"].as_array().into_iter().flatten() {
                if let Some(e) = p["extensions"].as_object().and_then(|e| e.keys().find_map(|k| compressed(k.as_str()))) {
                    squeezed = Some(e);
                    continue;
                }
                if !gltf_primitive(&mut mesh, &doc, &buffers, p, &t) {
                    return mesh.done();
                }
            }
        }
        for c in ids(&node["children"]).into_iter().rev() {
            stack.push((c, t, depth + 1));
        }
    }
    if mesh.corners.is_empty() {
        if let Some(e) = squeezed {
            return Err(e.into());
        }
        if missing {
            return Err("This model keeps its shapes in a file beside it, which View couldn't open.".into());
        }
    }
    mesh.done()
}

/// A node's placement: a matrix, or a move, turn and scale.
fn gltf_local(n: &Value) -> Transform {
    let nums = |k: &str| n[k].as_array().map(|a| a.iter().map(|v| v.as_f64().unwrap_or(0.0) as f32).collect::<Vec<_>>());
    if let Some(m) = nums("matrix").filter(|m| m.len() == 16) {
        // Columns, one after another.
        let mut t = [0f32; 12];
        for k in 0..4 {
            t[k * 3..k * 3 + 3].copy_from_slice(&m[k * 4..k * 4 + 3]);
        }
        return t;
    }
    let get = |k: &str, d: [f32; 3]| nums(k).and_then(|v| v.get(..3).map(|v| [v[0], v[1], v[2]])).unwrap_or(d);
    let q = nums("rotation").and_then(|v| v.get(..4).map(|v| [v[0], v[1], v[2], v[3]])).unwrap_or(NO_TURN);
    trs(get("translation", [0.0; 3]), q, get("scale", [1.0; 3]))
}

/// An accessor's numbers, one after another, given to `each`. None if it can't be read.
fn gltf_accessor(doc: &Value, buffers: &[Option<Cow<[u8]>>], index: usize, mut each: impl FnMut(f64)) -> Option<()> {
    let a = &doc["accessors"][index];
    let count = a["count"].as_u64()? as usize;
    let width = match a["type"].as_str()? {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        _ => return None,
    };
    let ty = a["componentType"].as_u64()?;
    let size = match ty {
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        5125 | 5126 => 4,
        _ => return None,
    };
    let normalized = a["normalized"].as_bool().unwrap_or(false);
    let view = &doc["bufferViews"][a["bufferView"].as_u64()? as usize];
    let buf = buffers.get(view["buffer"].as_u64()? as usize)?.as_deref()?;
    let view_start = view["byteOffset"].as_u64().unwrap_or(0) as usize;
    let view_end = view_start.checked_add(view["byteLength"].as_u64()? as usize)?.min(buf.len());
    let start = view_start.checked_add(a["byteOffset"].as_u64().unwrap_or(0) as usize)?;
    let stride = view["byteStride"].as_u64().filter(|&s| s > 0).map_or(size * width, |s| s as usize);
    if count > 0 && start.checked_add((count - 1).checked_mul(stride)?)?.checked_add(size * width)? > view_end {
        return None;
    }
    for e in 0..count {
        let at = start + e * stride;
        for k in 0..width {
            let b = &buf[at + k * size..at + k * size + size];
            let v = match ty {
                5120 => (b[0] as i8) as f64,
                5121 => b[0] as f64,
                5122 => i16::from_le_bytes([b[0], b[1]]) as f64,
                5123 => u16::from_le_bytes([b[0], b[1]]) as f64,
                5125 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
                _ => f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
            };
            each(match (normalized, ty) {
                (true, 5120) => (v / 127.0).max(-1.0),
                (true, 5121) => v / 255.0,
                (true, 5122) => (v / 32767.0).max(-1.0),
                (true, 5123) => v / 65535.0,
                _ => v,
            });
        }
    }
    Some(())
}

/// One primitive of a mesh. Points and lines are passed over. False once the model is full.
fn gltf_primitive(mesh: &mut Mesh, doc: &Value, buffers: &[Option<Cow<[u8]>>], p: &Value, t: &Transform) -> bool {
    let mode = p["mode"].as_u64().unwrap_or(4);
    let Some(pos) = p["attributes"]["POSITION"].as_u64() else { return true };
    if !(4..=6).contains(&mode) {
        return true;
    }
    let mut flat = Vec::new();
    if gltf_accessor(doc, buffers, pos as usize, |v| flat.push(v)).is_none() {
        return true;
    }
    let points = points3(&flat, 3);
    drop(flat);
    let order: Vec<usize> = match p["indices"].as_u64() {
        Some(i) => {
            let mut v = Vec::new();
            if gltf_accessor(doc, buffers, i as usize, |x| v.push(x as usize)).is_none() {
                return true;
            }
            v
        }
        None => (0..points.len()).collect(),
    };
    match mode {
        4 => order.chunks_exact(3).all(|c| tri(mesh, &points, [c[0], c[1], c[2]], t)),
        5 => strip(mesh, &points, &order, t),
        _ => fan(mesh, &points, &order, t),
    }
}

// ---- PLY ----

#[derive(Clone, Copy)]
enum Num {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl Num {
    fn parse(s: &str) -> Option<Num> {
        Some(match s {
            "char" | "int8" => Num::I8,
            "uchar" | "uint8" => Num::U8,
            "short" | "int16" => Num::I16,
            "ushort" | "uint16" => Num::U16,
            "int" | "int32" => Num::I32,
            "uint" | "uint32" => Num::U32,
            "float" | "float32" => Num::F32,
            "double" | "float64" => Num::F64,
            _ => return None,
        })
    }

    fn size(self) -> usize {
        match self {
            Num::I8 | Num::U8 => 1,
            Num::I16 | Num::U16 => 2,
            Num::I32 | Num::U32 | Num::F32 => 4,
            Num::F64 => 8,
        }
    }
}

enum PlyProperty {
    One(Num, String),
    /// A count, then that many of the second kind.
    List(Num, Num, String),
}

struct PlyElement {
    name: String,
    count: usize,
    properties: Vec<PlyProperty>,
}

/// Reads PLY numbers one after another, as text or binary.
struct PlyReader<'a> {
    data: &'a [u8],
    at: usize,
    /// None for text, otherwise whether it's big-endian.
    big: Option<bool>,
}

impl PlyReader<'_> {
    fn next(&mut self, ty: Num) -> Option<f64> {
        let Some(big) = self.big else {
            let d = self.data;
            while self.at < d.len() && d[self.at].is_ascii_whitespace() {
                self.at += 1;
            }
            let start = self.at;
            while self.at < d.len() && !d[self.at].is_ascii_whitespace() {
                self.at += 1;
            }
            return std::str::from_utf8(d.get(start..self.at).filter(|w| !w.is_empty())?).ok()?.parse().ok();
        };
        let n = ty.size();
        let b = self.data.get(self.at..self.at + n)?;
        self.at += n;
        let mut a = [0u8; 8];
        a[..n].copy_from_slice(b);
        if big {
            a[..n].reverse();
        }
        Some(match ty {
            Num::I8 => a[0] as i8 as f64,
            Num::U8 => a[0] as f64,
            Num::I16 => i16::from_le_bytes([a[0], a[1]]) as f64,
            Num::U16 => u16::from_le_bytes([a[0], a[1]]) as f64,
            Num::I32 => i32::from_le_bytes([a[0], a[1], a[2], a[3]]) as f64,
            Num::U32 => u32::from_le_bytes([a[0], a[1], a[2], a[3]]) as f64,
            Num::F32 => f32::from_le_bytes([a[0], a[1], a[2], a[3]]) as f64,
            Num::F64 => f64::from_le_bytes(a),
        })
    }
}

pub fn ply(data: &[u8]) -> Result<Mesh, String> {
    const DAMAGED: &str = "This PLY file is damaged.";
    if !data.starts_with(b"ply") {
        return Err("This isn't a PLY model.".into());
    }
    let end = data.windows(10).position(|w| w == b"end_header").ok_or(DAMAGED)?;
    let mut body = end + 10;
    // The header ends with its line.
    while body < data.len() && data[body] != b'\n' {
        body += 1;
    }
    body += 1;
    let header = String::from_utf8_lossy(&data[..end]);
    let mut big = None;
    let mut elements: Vec<PlyElement> = Vec::new();
    for line in header.lines() {
        let w: Vec<&str> = line.split_ascii_whitespace().collect();
        match w.as_slice() {
            ["format", f, ..] => {
                big = match *f {
                    "ascii" => None,
                    "binary_little_endian" => Some(false),
                    "binary_big_endian" => Some(true),
                    _ => return Err(DAMAGED.into()),
                }
            }
            ["element", name, count] => elements.push(PlyElement { name: name.to_string(), count: count.parse().map_err(|_| DAMAGED)?, properties: Vec::new() }),
            ["property", "list", n, item, name] => {
                let (Some(n), Some(item)) = (Num::parse(n), Num::parse(item)) else { return Err(DAMAGED.into()) };
                elements.last_mut().ok_or(DAMAGED)?.properties.push(PlyProperty::List(n, item, name.to_string()));
            }
            ["property", ty, name] => {
                let ty = Num::parse(ty).ok_or(DAMAGED)?;
                elements.last_mut().ok_or(DAMAGED)?.properties.push(PlyProperty::One(ty, name.to_string()));
            }
            _ => {}
        }
    }
    let mut r = PlyReader { data, at: body.min(data.len()), big };
    let mut points: Vec<[f32; 3]> = Vec::new();
    let mut mesh = Mesh::new();
    let mut faces = false;
    let mut face = Vec::new();
    'read: for e in &elements {
        if e.properties.is_empty() {
            continue;
        }
        let vertex = e.name == "vertex";
        let xyz = ["x", "y", "z"].map(|k| e.properties.iter().position(|p| matches!(p, PlyProperty::One(_, n) if n == k)));
        // The corners of a face: by name, or failing that the first list.
        let corners = e.properties.iter().position(|p| matches!(p, PlyProperty::List(_, _, n) if n == "vertex_indices" || n == "vertex_index")).or_else(|| e.properties.iter().position(|p| matches!(p, PlyProperty::List(..))));
        let corners = if e.name == "face" { corners } else { None };
        if vertex {
            points.reserve(e.count.min(data.len() / 12));
        }
        for _ in 0..e.count {
            let mut p = [0f32; 3];
            for (k, prop) in e.properties.iter().enumerate() {
                match prop {
                    PlyProperty::One(ty, _) => {
                        let Some(v) = r.next(*ty) else { break 'read };
                        if vertex {
                            for (axis, at) in xyz.iter().enumerate() {
                                if *at == Some(k) {
                                    p[axis] = v as f32;
                                }
                            }
                        }
                    }
                    PlyProperty::List(n, item, _) => {
                        let Some(n) = r.next(*n) else { break 'read };
                        if !(0.0..=1e6).contains(&n) {
                            break 'read;
                        }
                        let wanted = corners == Some(k);
                        face.clear();
                        for _ in 0..n as usize {
                            let Some(v) = r.next(*item) else { break 'read };
                            if wanted {
                                face.push(index(v));
                            }
                        }
                        if wanted {
                            faces = true;
                            if !fan(&mut mesh, &points, &face, &IDENTITY) {
                                return mesh.done();
                            }
                        }
                    }
                }
            }
            if vertex {
                points.push(p);
            }
        }
    }
    if !faces && !points.is_empty() {
        return Err("This PLY file holds only points, with no surfaces to show.".into());
    }
    mesh.done()
}

// ---- OFF ----

pub fn off(data: &[u8]) -> Result<Mesh, String> {
    const DAMAGED: &str = "This OFF file is damaged.";
    if !looks_textual(&data[..data.len().min(512)]) {
        return Err("This OFF file is binary, which View can't read.".into());
    }
    let s = String::from_utf8_lossy(data);
    let mut lines = s.lines().map(|l| l.split('#').next().unwrap_or("").trim()).filter(|l| !l.is_empty());
    let mut words: Vec<&str> = lines.next().ok_or("This OFF file is empty.")?.split_ascii_whitespace().collect();
    // "OFF", or a variant: ST, C and N say there's more on each corner's line, 4 that points
    // have a fourth number to divide by, and n that the next number says how many.
    let mut dims = 3;
    let mut four = false;
    if let Some(kw) = words.first().copied().filter(|w| w.ends_with("OFF")) {
        words.remove(0);
        if words.first() == Some(&"BINARY") {
            return Err("This OFF file is binary, which View can't read.".into());
        }
        if kw.contains('n') {
            if words.is_empty() {
                words = lines.next().ok_or(DAMAGED)?.split_ascii_whitespace().collect();
            }
            dims = words.remove(0).parse().map_err(|_| DAMAGED)?;
        }
        if kw.contains('4') {
            four = true;
            dims += 1;
        }
    }
    if words.is_empty() {
        words = lines.next().ok_or(DAMAGED)?.split_ascii_whitespace().collect();
    }
    let count = |i: usize| words.get(i).and_then(|w| w.parse::<usize>().ok()).ok_or(DAMAGED);
    let (nv, nf) = (count(0)?, count(1)?);
    if dims < 3 {
        return Err(DAMAGED.into());
    }
    let mut points = Vec::with_capacity(nv.min(data.len() / 6));
    for line in lines.by_ref().take(nv) {
        let v: Vec<f32> = line.split_ascii_whitespace().take(dims).map(|x| x.parse().unwrap_or(f32::NAN)).collect();
        let mut p = [0, 1, 2].map(|i| v.get(i).copied().unwrap_or(f32::NAN));
        if four {
            let w = v.get(dims - 1).copied().unwrap_or(1.0);
            if w != 0.0 {
                p = p.map(|c| c / w);
            }
        }
        points.push(p);
    }
    let mut mesh = Mesh::new();
    let mut face = Vec::new();
    for line in lines.take(nf) {
        let mut w = line.split_ascii_whitespace().map(|x| x.parse::<f64>().unwrap_or(-1.0));
        let n = w.next().unwrap_or(0.0).max(0.0) as usize;
        face.clear();
        face.extend(w.take(n).map(index));
        if !fan(&mut mesh, &points, &face, &IDENTITY) {
            break;
        }
    }
    mesh.done()
}

// ---- 3DS ----

pub fn three_ds(data: &[u8]) -> Result<Mesh, String> {
    if u16_at(data, 0) != Some(0x4D4D) {
        return Err("This isn't a 3DS model.".into());
    }
    let mut mesh = Mesh::new();
    chunks_3ds(data, 0, data.len(), &mut mesh, 0);
    mesh.done()
}

/// The chunks from `start` to `end`, looking inside those that hold shapes. False once the
/// model is full.
fn chunks_3ds(data: &[u8], start: usize, end: usize, mesh: &mut Mesh, depth: usize) -> bool {
    let mut i = start;
    while let (Some(id), Some(len)) = (u16_at(data, i), u32_at(data, i + 2)) {
        let len = len as usize;
        if len < 6 || i + 6 > end {
            break;
        }
        let next = i.saturating_add(len).min(end);
        let body = i + 6;
        let full = match id {
            // The file, the scene.
            0x4D4D | 0x3D3D if depth < 4 => !chunks_3ds(data, body, next, mesh, depth + 1),
            // An object: its name, then what it is.
            0x4000 if depth < 4 => {
                let named = data.get(body..next).and_then(|b| b.iter().position(|&c| c == 0)).map_or(next, |n| body + n + 1);
                !chunks_3ds(data, named, next, mesh, depth + 1)
            }
            0x4100 => !trimesh_3ds(data, body, next, mesh),
            _ => false,
        };
        if full {
            return false;
        }
        i = next;
    }
    true
}

/// A mesh: its corners, then its faces, each three corner numbers and some flags.
fn trimesh_3ds(data: &[u8], start: usize, end: usize, mesh: &mut Mesh) -> bool {
    let mut points = Vec::new();
    let mut faces = None;
    let mut i = start;
    while let (Some(id), Some(len)) = (u16_at(data, i), u32_at(data, i + 2)) {
        let len = len as usize;
        if len < 6 || i + 6 > end {
            break;
        }
        let next = i.saturating_add(len).min(end);
        let n = u16_at(data, i + 6).unwrap_or(0) as usize;
        match id {
            0x4110 => points = (0..n).take_while(|k| i + 8 + k * 12 + 12 <= next).map(|k| [0, 1, 2].map(|c| f32_at(data, i + 8 + k * 12 + c * 4).unwrap_or(f32::NAN))).collect(),
            0x4120 => faces = Some((i + 8, n)),
            _ => {}
        }
        i = next;
    }
    let Some((at, n)) = faces else { return true };
    for k in 0..n {
        let f = |c: usize| u16_at(data, at + k * 8 + c * 2).map_or(usize::MAX, |v| v as usize);
        if at + k * 8 + 8 > end {
            break;
        }
        if !tri(mesh, &points, [f(0), f(1), f(2)], &IDENTITY) {
            return false;
        }
    }
    true
}

// ---- FBX ----

enum FbxValue {
    Int(i64),
    Float(f64),
    Text(String),
    Ints(Vec<i64>),
    Floats(Vec<f64>),
}

struct FbxNode {
    name: String,
    values: Vec<FbxValue>,
    children: Vec<FbxNode>,
}

impl FbxNode {
    fn child(&self, name: &str) -> Option<&FbxNode> {
        self.children.iter().find(|c| c.name == name)
    }

    /// Every number it holds, one after another.
    fn numbers(&self) -> Vec<f64> {
        let mut out = Vec::new();
        for v in &self.values {
            match v {
                FbxValue::Int(i) => out.push(*i as f64),
                FbxValue::Float(f) => out.push(*f),
                FbxValue::Ints(a) => out.extend(a.iter().map(|&i| i as f64)),
                FbxValue::Floats(a) => out.extend_from_slice(a),
                FbxValue::Text(_) => {}
            }
        }
        out
    }

    fn int(&self, i: usize) -> Option<i64> {
        match self.values.get(i)? {
            FbxValue::Int(v) => Some(*v),
            _ => None,
        }
    }

    fn text(&self, i: usize) -> Option<&str> {
        match self.values.get(i)? {
            FbxValue::Text(s) => Some(s),
            _ => None,
        }
    }

    /// A setting in its Properties70 (or the older Properties60): the numbers after its name.
    fn setting(&self, name: &str) -> Option<Vec<f64>> {
        self.children.iter().filter(|c| c.name.starts_with("Properties")).flat_map(|p| &p.children).find(|p| p.text(0) == Some(name)).map(FbxNode::numbers)
    }

    fn vec3(&self, name: &str, default: f32) -> [f32; 3] {
        self.setting(name).filter(|v| v.len() >= 3).map_or([default; 3], |v| [v[0] as f32, v[1] as f32, v[2] as f32])
    }
}

const FBX_DAMAGED: &str = "This FBX file is damaged.";

/// Binary FBX: nodes of a name, some values and nodes inside, each saying where it ends.
fn fbx_binary(data: &[u8]) -> Result<Vec<FbxNode>, String> {
    let version = u32_at(data, 23).ok_or(FBX_DAMAGED)?;
    let mut at = 27;
    Ok(fbx_nodes(data, &mut at, data.len(), version >= 7500, 0))
}

fn fbx_nodes(data: &[u8], at: &mut usize, end: usize, wide: bool, depth: usize) -> Vec<FbxNode> {
    let mut out = Vec::new();
    let head = if wide { 25 } else { 13 };
    while *at + head <= end {
        let n = |i: usize| if wide { u64_at(data, *at + i * 8).map(|v| v as usize) } else { u32_at(data, *at + i * 4).map(|v| v as usize) };
        let (Some(node_end), Some(count), Some(len)) = (n(0), n(1), n(2)) else { break };
        let name_len = data[*at + head - 1] as usize;
        if node_end == 0 {
            // The empty record that ends a list.
            *at += head;
            break;
        }
        let name_start = *at + head;
        if node_end <= *at || node_end > end || name_start + name_len > node_end {
            break;
        }
        let name = String::from_utf8_lossy(&data[name_start..name_start + name_len]).into_owned();
        let mut p = name_start + name_len;
        let values_end = p.saturating_add(len).min(node_end);
        let mut values = Vec::new();
        for _ in 0..count {
            if p >= values_end {
                break;
            }
            match fbx_value(data, &mut p) {
                Some(v) => values.push(v),
                None => break,
            }
        }
        let mut p = values_end;
        let children = if p < node_end && depth < MAX_DEPTH { fbx_nodes(data, &mut p, node_end, wide, depth + 1) } else { Vec::new() };
        out.push(FbxNode { name, values, children });
        *at = node_end;
    }
    out
}

fn fbx_value(data: &[u8], p: &mut usize) -> Option<FbxValue> {
    let ty = *data.get(*p)?;
    *p += 1;
    let mut take = |n: usize| -> Option<&[u8]> {
        let b = data.get(*p..p.checked_add(n)?)?;
        *p += n;
        Some(b)
    };
    Some(match ty {
        b'Y' => FbxValue::Int(i16::from_le_bytes(take(2)?.try_into().ok()?) as i64),
        b'C' => FbxValue::Int(take(1)?[0] as i64),
        b'I' => FbxValue::Int(i32::from_le_bytes(take(4)?.try_into().ok()?) as i64),
        b'L' => FbxValue::Int(i64::from_le_bytes(take(8)?.try_into().ok()?)),
        b'F' => FbxValue::Float(f32::from_le_bytes(take(4)?.try_into().ok()?) as f64),
        b'D' => FbxValue::Float(f64::from_le_bytes(take(8)?.try_into().ok()?)),
        b'S' | b'R' => {
            let n = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
            let b = take(n)?;
            FbxValue::Text(if ty == b'S' { String::from_utf8_lossy(b).into_owned() } else { String::new() })
        }
        b'f' | b'd' | b'l' | b'i' | b'b' => {
            let head = take(12)?;
            let (n, packed, len) = (u32_at(head, 0)? as usize, u32_at(head, 4)?, u32_at(head, 8)? as usize);
            let raw = take(len)?;
            let size = match ty {
                b'd' | b'l' => 8,
                b'b' => 1,
                _ => 4,
            };
            let want = n.checked_mul(size).filter(|&w| w <= MAX_UNPACKED)?;
            let bytes: Cow<[u8]> = if n == 0 {
                Cow::Borrowed(&[])
            } else if packed == 1 {
                Cow::Owned(miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(raw, want).ok()?)
            } else {
                Cow::Borrowed(raw)
            };
            let b = bytes.get(..want)?;
            match ty {
                b'f' => FbxValue::Floats(b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f64).collect()),
                b'd' => FbxValue::Floats(b.chunks_exact(8).map(|c| f64::from_le_bytes(c.try_into().unwrap_or([0; 8]))).collect()),
                b'l' => FbxValue::Ints(b.chunks_exact(8).map(|c| i64::from_le_bytes(c.try_into().unwrap_or([0; 8]))).collect()),
                b'i' => FbxValue::Ints(b.chunks_exact(4).map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]]) as i64).collect()),
                _ => FbxValue::Ints(b.iter().map(|&c| c as i64).collect()),
            }
        }
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum FbxToken<'a> {
    /// A name and its colon: a node starts.
    Key(&'a str),
    Word(&'a str),
    Text(&'a str),
    Open,
    Close,
}

/// Text FBX: `Name: value, value {` and so on, with arrays as `*24 { a: 1,2,3 }`.
struct FbxText<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> FbxText<'a> {
    fn next(&mut self) -> Option<FbxToken<'a>> {
        let s = self.s;
        loop {
            match s.get(self.i)? {
                c if c.is_ascii_whitespace() || *c == b',' => self.i += 1,
                b';' => {
                    while self.i < s.len() && s[self.i] != b'\n' {
                        self.i += 1;
                    }
                }
                _ => break,
            }
        }
        let start = self.i;
        self.i += 1;
        Some(match s[start] {
            b'{' => FbxToken::Open,
            b'}' => FbxToken::Close,
            b'"' => {
                let len = s[self.i..].iter().position(|&c| c == b'"').unwrap_or(s.len() - self.i);
                let t = std::str::from_utf8(&s[self.i..self.i + len]).unwrap_or("");
                self.i += len + 1;
                FbxToken::Text(t)
            }
            _ => {
                while self.i < s.len() && !matches!(s[self.i], b',' | b'{' | b'}' | b'"' | b';' | b':') && !s[self.i].is_ascii_whitespace() {
                    self.i += 1;
                }
                let w = std::str::from_utf8(&s[start..self.i]).unwrap_or("");
                if s.get(self.i) == Some(&b':') {
                    self.i += 1;
                    FbxToken::Key(w)
                } else {
                    FbxToken::Word(w)
                }
            }
        })
    }

    fn nodes(&mut self, depth: usize) -> Vec<FbxNode> {
        let mut out = Vec::new();
        while let Some(t) = self.next() {
            let FbxToken::Key(name) = t else {
                if t == FbxToken::Close {
                    break;
                }
                continue;
            };
            let mut node = FbxNode { name: name.to_string(), values: Vec::new(), children: Vec::new() };
            loop {
                let back = self.i;
                match self.next() {
                    Some(FbxToken::Word(w)) if w.starts_with('*') => {} // an array's length
                    Some(FbxToken::Word(w)) => node.values.push(match w.parse::<i64>() {
                        Ok(i) => FbxValue::Int(i),
                        Err(_) => w.parse::<f64>().map_or_else(|_| FbxValue::Text(w.to_string()), FbxValue::Float),
                    }),
                    Some(FbxToken::Text(s)) => node.values.push(FbxValue::Text(s.to_string())),
                    Some(FbxToken::Open) => {
                        node.children = if depth < MAX_DEPTH { self.nodes(depth + 1) } else { Vec::new() };
                        break;
                    }
                    _ => {
                        self.i = back;
                        break;
                    }
                }
            }
            // An array: its numbers sit in a node called "a".
            if node.values.is_empty() && node.children.len() == 1 && node.children[0].name == "a" {
                node.values = node.children.pop().map(|a| a.values).unwrap_or_default();
            }
            out.push(node);
        }
        out
    }
}

pub fn fbx(data: &[u8]) -> Result<Mesh, String> {
    let nodes = if data.starts_with(b"Kaydara FBX Binary") {
        fbx_binary(data)?
    } else if looks_textual(&data[..data.len().min(512)]) {
        FbxText { s: data, i: 0 }.nodes(0)
    } else {
        return Err(FBX_DAMAGED.into());
    };
    let globals = nodes.iter().find(|n| n.name == "GlobalSettings");
    let setting = |name: &str| globals.and_then(|g| g.setting(name)).and_then(|v| v.first().copied());
    let mut mesh = Mesh::new();
    // Centimetres unless it says otherwise.
    mesh.mm_per_unit = setting("UnitScaleFactor").filter(|&u| u > 0.0 && u.is_finite()).map_or(10.0, |u| (u * 10.0) as f32);
    mesh.up = match setting("UpAxis").map(|v| v as i64) {
        Some(2) => Axis::Z,
        Some(0) => Axis::X,
        _ => Axis::Y,
    };
    let root = mesh.up.stand();
    let objects = nodes.iter().find(|n| n.name == "Objects").map_or(&[][..], |o| o.children.as_slice());
    let mut geometries: Vec<(i64, &FbxNode)> = Vec::new();
    let mut models: HashMap<i64, &FbxNode> = HashMap::new();
    for o in objects {
        match o.name.as_str() {
            "Geometry" if o.child("Vertices").is_some() => geometries.push((o.int(0).unwrap_or(i64::MIN), o)),
            // Version 6 keeps the shape in the model itself.
            "Model" if o.child("Vertices").is_some() => {
                if !fbx_geometry(&mut mesh, o, &then(&fbx_local(o), &root)) {
                    return mesh.done();
                }
            }
            "Model" => {
                if let Some(id) = o.int(0) {
                    models.insert(id, o);
                }
            }
            _ => {}
        }
    }
    // What's attached to what: shapes to models, models to the models they're part of.
    let mut parent: HashMap<i64, i64> = HashMap::new();
    let mut owners: HashMap<i64, Vec<i64>> = HashMap::new();
    for c in nodes.iter().filter(|n| n.name == "Connections").flat_map(|n| &n.children) {
        let (Some(child), Some(to)) = (c.int(1), c.int(2)) else { continue };
        if c.text(0) != Some("OO") {
            continue;
        }
        if models.contains_key(&child) {
            parent.entry(child).or_insert(to);
        } else {
            owners.entry(child).or_default().push(to);
        }
    }
    let world = |mut id: i64| {
        let mut t = IDENTITY;
        for _ in 0..MAX_DEPTH {
            let Some(m) = models.get(&id) else { break };
            t = then(&t, &fbx_local(m));
            match parent.get(&id) {
                Some(&p) => id = p,
                None => break,
            }
        }
        then(&t, &root)
    };
    let mut placed = 0;
    for (id, g) in geometries {
        let places: Vec<(i64, &FbxNode)> = owners.get(&id).into_iter().flatten().filter_map(|m| models.get(m).map(|model| (*m, *model))).collect();
        if places.is_empty() {
            // Not in any model: where it was made.
            if !fbx_geometry(&mut mesh, g, &root) {
                break;
            }
            continue;
        }
        for (m, model) in places {
            placed += 1;
            if placed > MAX_PLACED {
                return mesh.done();
            }
            // The shape's own offset within its model, which its children don't share.
            let shape = trs(model.vec3("GeometricTranslation", 0.0), euler_xyz(model.vec3("GeometricRotation", 0.0)), model.vec3("GeometricScaling", 1.0));
            if !fbx_geometry(&mut mesh, g, &then(&shape, &world(m))) {
                return mesh.done();
            }
        }
    }
    mesh.done()
}

/// A model's move, turn and scale. Pivots aren't followed, and turns are taken in the usual
/// order: X, then Y, then Z.
fn fbx_local(m: &FbxNode) -> Transform {
    let turn = qmul(euler_xyz(m.vec3("PreRotation", 0.0)), euler_xyz(m.vec3("Lcl Rotation", 0.0)));
    trs(m.vec3("Lcl Translation", 0.0), turn, m.vec3("Lcl Scaling", 1.0))
}

/// A shape's polygons: corners by number, the last of each written as -1 - n.
fn fbx_geometry(mesh: &mut Mesh, g: &FbxNode, t: &Transform) -> bool {
    let points = points3(&g.child("Vertices").map(FbxNode::numbers).unwrap_or_default(), 3);
    let order = g.child("PolygonVertexIndex").map(FbxNode::numbers).unwrap_or_default();
    let mut face = Vec::new();
    for i in order {
        let i = i as i64;
        face.push(index((if i < 0 { !i } else { i }) as f64));
        if i < 0 {
            if !fan(mesh, &points, &face, t) {
                return false;
            }
            face.clear();
        }
    }
    true
}

// ---- COLLADA ----

#[derive(Clone, Copy, PartialEq)]
enum DaeKind {
    Triangles,
    Polylist,
    Polygons,
    Trifans,
    Tristrips,
}

struct DaePrim {
    kind: DaeKind,
    /// The `<vertices>` (or `<source>`) its corners come from.
    from: String,
    /// Numbers per corner in `<p>`, one for each input, and which of them is the position.
    stride: usize,
    offset: usize,
    vcount: Vec<usize>,
    p: Vec<Vec<usize>>,
}

/// An `#id` reference without its `#`.
fn reference(a: &str, k: &str) -> String {
    attr(a, k).unwrap_or("").trim().trim_start_matches('#').to_string()
}

pub fn collada(data: &[u8]) -> Result<Mesh, String> {
    let s = String::from_utf8_lossy(data);
    let mut meter = 1.0f32;
    let mut up = "Y_UP".to_string();
    let mut arrays: HashMap<String, (Vec<f64>, usize)> = HashMap::new();
    let mut vertices: HashMap<String, String> = HashMap::new();
    let mut geometries: Vec<(String, Vec<DaePrim>)> = Vec::new();
    let mut controllers: HashMap<String, String> = HashMap::new();
    let mut instances: Vec<(String, Transform)> = Vec::new();
    let (mut source, mut verts, mut controller): (Option<String>, Option<String>, Option<String>) = (None, None, None);
    let mut prim: Option<DaePrim> = None;
    // Placement in the scene: each node's parent's, and the one being built.
    let mut nodes: Vec<Transform> = Vec::new();
    let mut place = IDENTITY;
    scan_xml_at(&s, |name, a, end, at| {
        let text = || text_at(&s, at);
        let nums = || floats(text()).map(|v| v as f32).collect::<Vec<_>>();
        match (name, end) {
            ("unit", false) => meter = attr(a, "meter").and_then(|m| m.trim().parse().ok()).filter(|m: &f32| *m > 0.0).unwrap_or(1.0),
            ("up_axis", false) => up = text().trim().to_string(),
            ("geometry", false) => geometries.push((attr(a, "id").unwrap_or("").to_string(), Vec::new())),
            ("source", false) => source = attr(a, "id").map(str::to_string),
            ("source", true) => source = None,
            ("float_array", false) => {
                if let Some(src) = &source {
                    arrays.insert(src.clone(), (floats(text()).collect(), 3));
                }
            }
            ("accessor", false) => {
                if let Some(entry) = source.as_ref().and_then(|src| arrays.get_mut(src)) {
                    entry.1 = attr(a, "stride").and_then(|v| v.trim().parse().ok()).unwrap_or(1);
                }
            }
            ("vertices", false) => verts = attr(a, "id").map(str::to_string),
            ("vertices", true) => verts = None,
            ("input", false) => {
                let semantic = attr(a, "semantic").unwrap_or("");
                if let Some(v) = &verts {
                    if semantic == "POSITION" {
                        vertices.insert(v.clone(), reference(a, "source"));
                    }
                } else if let Some(p) = &mut prim {
                    let offset = attr(a, "offset").and_then(|v| v.trim().parse().ok()).unwrap_or(0usize);
                    p.stride = p.stride.max(offset + 1);
                    if semantic == "VERTEX" || semantic == "POSITION" {
                        p.from = reference(a, "source");
                        p.offset = offset;
                    }
                }
            }
            ("triangles" | "polylist" | "polygons" | "trifans" | "tristrips", false) => {
                let kind = match name {
                    "triangles" => DaeKind::Triangles,
                    "polylist" => DaeKind::Polylist,
                    "polygons" => DaeKind::Polygons,
                    "trifans" => DaeKind::Trifans,
                    _ => DaeKind::Tristrips,
                };
                prim = Some(DaePrim { kind, from: String::new(), stride: 1, offset: 0, vcount: Vec::new(), p: Vec::new() });
            }
            ("triangles" | "polylist" | "polygons" | "trifans" | "tristrips", true) => {
                if let (Some(p), Some(g)) = (prim.take(), geometries.last_mut()) {
                    g.1.push(p);
                }
            }
            ("vcount", false) => {
                if let Some(p) = &mut prim {
                    p.vcount = indices(text());
                }
            }
            ("p", false) => {
                if let Some(p) = &mut prim {
                    p.p.push(indices(text()));
                }
            }
            ("controller", false) => controller = attr(a, "id").map(str::to_string),
            ("skin" | "morph", false) => {
                if let Some(c) = controller.take() {
                    controllers.insert(c, reference(a, "source"));
                }
            }
            ("node", false) => nodes.push(place),
            ("node", true) => place = nodes.pop().unwrap_or(IDENTITY),
            ("matrix", false) if !nodes.is_empty() => {
                let m = nums();
                if m.len() >= 12 {
                    place = then(&from_rows([0, 1, 2].map(|r| [m[r * 4], m[r * 4 + 1], m[r * 4 + 2], m[r * 4 + 3]])), &place);
                }
            }
            ("translate", false) if !nodes.is_empty() => {
                if let [x, y, z, ..] = nums()[..] {
                    place = then(&moved([x, y, z]), &place);
                }
            }
            ("rotate", false) if !nodes.is_empty() => {
                if let [x, y, z, angle, ..] = nums()[..] {
                    place = then(&turned(axis_angle([x, y, z], angle.to_radians())), &place);
                }
            }
            ("scale", false) if !nodes.is_empty() => {
                if let [x, y, z, ..] = nums()[..] {
                    place = then(&trs([0.0; 3], NO_TURN, [x, y, z]), &place);
                }
            }
            ("instance_geometry", false) if !nodes.is_empty() => instances.push((reference(a, "url"), place)),
            // Marked with a "#", to be looked up among the controllers.
            ("instance_controller", false) if !nodes.is_empty() => instances.push((format!("#{}", reference(a, "url")), place)),
            _ => {}
        }
    });
    let mut mesh = Mesh::new();
    mesh.mm_per_unit = meter * 1000.0;
    mesh.up = match up.as_str() {
        "Z_UP" => Axis::Z,
        "X_UP" => Axis::X,
        _ => Axis::Y,
    };
    let root = mesh.up.stand();
    // Corners, by the <vertices> or <source> that names them.
    let mut points: HashMap<&str, Vec<[f32; 3]>> = HashMap::new();
    for p in geometries.iter().flat_map(|g| &g.1) {
        if !points.contains_key(p.from.as_str()) {
            let src = vertices.get(&p.from).unwrap_or(&p.from);
            let pts = arrays.get(src).map(|(v, stride)| points3(v, *stride)).unwrap_or_default();
            points.insert(&p.from, pts);
        }
    }
    let by_id: HashMap<&str, &Vec<DaePrim>> = geometries.iter().map(|(id, p)| (id.as_str(), p)).collect();
    // Nothing placed in a scene: show every shape where it was made.
    let shown: Vec<(&str, Transform)> = if instances.is_empty() {
        geometries.iter().map(|(id, _)| (id.as_str(), root)).collect()
    } else {
        instances.iter().map(|(url, t)| (url.strip_prefix('#').map_or(url.as_str(), |c| controllers.get(c).map_or(c, String::as_str)), then(t, &root))).collect()
    };
    for (id, t) in shown.into_iter().take(MAX_PLACED) {
        for p in by_id.get(id).into_iter().flat_map(|p| p.iter()) {
            if !dae_prim(&mut mesh, p, &points[p.from.as_str()], &t) {
                return mesh.done();
            }
        }
    }
    mesh.done()
}

fn dae_prim(mesh: &mut Mesh, p: &DaePrim, points: &[[f32; 3]], t: &Transform) -> bool {
    let corners = |g: &[usize]| (0..g.len() / p.stride).map(|k| g[k * p.stride + p.offset]).collect::<Vec<_>>();
    match p.kind {
        DaeKind::Triangles => p.p.iter().all(|g| corners(g).chunks_exact(3).all(|c| tri(mesh, points, [c[0], c[1], c[2]], t))),
        DaeKind::Polylist => {
            let all: Vec<usize> = p.p.iter().flat_map(|g| corners(g)).collect();
            let mut at = 0usize;
            for &n in &p.vcount {
                let Some(face) = all.get(at..at.saturating_add(n)) else { break };
                if !fan(mesh, points, face, t) {
                    return false;
                }
                at += n;
            }
            true
        }
        DaeKind::Polygons | DaeKind::Trifans => p.p.iter().all(|g| fan(mesh, points, &corners(g), t)),
        DaeKind::Tristrips => p.p.iter().all(|g| strip(mesh, points, &corners(g), t)),
    }
}

// ---- AMF ----

pub fn amf(data: &[u8]) -> Result<Mesh, String> {
    let unpacked;
    let data = if data.starts_with(b"PK") {
        let entries = zip_entries(data).ok_or("This AMF file is damaged.")?;
        let e = entries.iter().find(|e| !e.is_dir()).ok_or("This AMF file is empty.")?;
        unpacked = crate::zip::read(data, e).map_err(|_| "This AMF file is damaged.".to_string())?;
        &unpacked[..]
    } else {
        data
    };
    let s = String::from_utf8_lossy(data);
    let mut mesh = Mesh::new();
    let mut points: Vec<[f32; 3]> = Vec::new();
    let mut p = [f32::NAN; 3];
    let mut corners = [usize::MAX; 3];
    let mut in_coordinates = false;
    let mut full = false;
    scan_xml_at(&s, |name, a, end, at| {
        let number = || text_at(&s, at).trim().parse::<f64>().unwrap_or(f64::NAN);
        match (name, end) {
            ("amf", false) => mesh.mm_per_unit = unit_mm(attr(a, "unit")),
            // Each mesh numbers its own corners.
            ("mesh", false) => points.clear(),
            ("coordinates", false) => {
                in_coordinates = true;
                p = [f32::NAN; 3];
            }
            ("coordinates", true) => {
                in_coordinates = false;
                points.push(p);
            }
            ("x" | "y" | "z", false) if in_coordinates => p[(name.as_bytes()[0] - b'x') as usize] = number() as f32,
            ("triangle", false) => corners = [usize::MAX; 3],
            ("v1" | "v2" | "v3", false) => corners[(name.as_bytes()[1] - b'1') as usize] = index(number()),
            ("triangle", true) if !full => full = !tri(&mut mesh, &points, corners, &IDENTITY),
            _ => {}
        }
    });
    mesh.done()
}

// ---- VRML and X3D ----

/// A node of a VRML or X3D scene: its kind, its fields that hold numbers, and the nodes it
/// holds, each with the field it's in.
#[derive(Default)]
struct SceneNode {
    kind: String,
    numbers: HashMap<String, Vec<f64>>,
    nodes: Vec<(String, Rc<SceneNode>)>,
}

impl SceneNode {
    fn get(&self, k: &str) -> &[f64] {
        self.numbers.get(k).map_or(&[], |v| v.as_slice())
    }

    fn vec3(&self, k: &str, default: f32) -> [f32; 3] {
        match self.get(k) {
            [x, y, z, ..] => [*x as f32, *y as f32, *z as f32],
            _ => [default; 3],
        }
    }

    fn turn(&self, k: &str) -> [f32; 4] {
        match self.get(k) {
            [x, y, z, a, ..] => axis_angle([*x as f32, *y as f32, *z as f32], *a as f32),
            _ => NO_TURN,
        }
    }

    /// A VRML 2 or X3D Transform, or a VRML 1 one: scaled about its centre, turned, moved.
    fn transform(&self, scale: &str) -> Transform {
        let c = self.vec3("center", 0.0);
        let so = self.turn("scaleOrientation");
        let [cx, cy, cz] = c;
        let [qx, qy, qz, qw] = so;
        [moved([-cx, -cy, -cz]), turned([-qx, -qy, -qz, qw]), trs([0.0; 3], NO_TURN, self.vec3(scale, 1.0)), turned(so), turned(self.turn("rotation")), moved(c), moved(self.vec3("translation", 0.0))]
            .iter()
            .fold(IDENTITY, |acc, m| then(&acc, m))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum VrmlToken<'a> {
    Word(&'a str),
    Text,
    Open,
    Close,
    ListOpen,
    ListClose,
}

/// VRML's text: nodes as `Kind { field value ... }`, lists in brackets, `DEF` names a node and
/// `USE` puts it again. Prototypes and routes are passed over.
struct Vrml<'a> {
    s: &'a [u8],
    i: usize,
    defs: HashMap<&'a str, Rc<SceneNode>>,
}

impl<'a> Vrml<'a> {
    fn next(&mut self) -> Option<VrmlToken<'a>> {
        let s = self.s;
        loop {
            match s.get(self.i)? {
                c if c.is_ascii_whitespace() || *c == b',' => self.i += 1,
                b'#' => {
                    while self.i < s.len() && s[self.i] != b'\n' {
                        self.i += 1;
                    }
                }
                _ => break,
            }
        }
        let start = self.i;
        self.i += 1;
        Some(match s[start] {
            b'{' => VrmlToken::Open,
            b'}' => VrmlToken::Close,
            b'[' => VrmlToken::ListOpen,
            b']' => VrmlToken::ListClose,
            b'"' => {
                while self.i < s.len() && s[self.i] != b'"' {
                    self.i += if s[self.i] == b'\\' { 2 } else { 1 };
                }
                self.i += 1;
                VrmlToken::Text
            }
            _ => {
                while self.i < s.len() && !matches!(s[self.i], b',' | b'{' | b'}' | b'[' | b']' | b'"' | b'#') && !s[self.i].is_ascii_whitespace() {
                    self.i += 1;
                }
                VrmlToken::Word(std::str::from_utf8(&s[start..self.i]).unwrap_or(""))
            }
        })
    }

    fn peek(&mut self) -> Option<VrmlToken<'a>> {
        let at = self.i;
        let t = self.next();
        self.i = at;
        t
    }

    /// Pass over everything to the bracket that closes the one just read.
    fn skip(&mut self, open: VrmlToken, close: VrmlToken) {
        let mut depth = 1;
        while let Some(t) = self.next() {
            if t == open {
                depth += 1;
            } else if t == close {
                depth -= 1;
                if depth == 0 {
                    return;
                }
            }
        }
    }

    /// A node starting with `first`: `DEF name Kind {...}`, `USE name` or `Kind {...}`.
    fn node(&mut self, first: &'a str, depth: usize) -> Option<Rc<SceneNode>> {
        match first {
            "USE" => match self.next()? {
                VrmlToken::Word(name) => self.defs.get(name).cloned(),
                _ => None,
            },
            "DEF" => {
                let VrmlToken::Word(name) = self.next()? else { return None };
                let VrmlToken::Word(kind) = self.next()? else { return None };
                let n = self.node(kind, depth)?;
                self.defs.insert(name, n.clone());
                Some(n)
            }
            kind => {
                if self.peek() != Some(VrmlToken::Open) {
                    return None;
                }
                self.next();
                if depth > MAX_DEPTH {
                    self.skip(VrmlToken::Open, VrmlToken::Close);
                    return None;
                }
                Some(Rc::new(self.body(kind, depth + 1)))
            }
        }
    }

    /// Whether a word starts a node, rather than being a value or a field's name.
    fn starts_node(&mut self, w: &str) -> bool {
        w == "DEF" || w == "USE" || self.peek() == Some(VrmlToken::Open)
    }

    /// A node's fields, to its closing brace (or the end of the file).
    fn body(&mut self, kind: &str, depth: usize) -> SceneNode {
        let mut node = SceneNode { kind: kind.to_string(), ..Default::default() };
        while let Some(t) = self.next() {
            let VrmlToken::Word(w) = t else {
                match t {
                    VrmlToken::Close => break,
                    VrmlToken::ListOpen => self.skip(VrmlToken::ListOpen, VrmlToken::ListClose),
                    _ => {}
                }
                continue;
            };
            match w {
                "ROUTE" => {
                    for _ in 0..3 {
                        self.next();
                    }
                }
                "PROTO" | "EXTERNPROTO" => {
                    self.next(); // its name
                    if self.next() == Some(VrmlToken::ListOpen) {
                        self.skip(VrmlToken::ListOpen, VrmlToken::ListClose);
                    }
                    match self.peek() {
                        Some(VrmlToken::Open) if w == "PROTO" => {
                            self.next();
                            self.skip(VrmlToken::Open, VrmlToken::Close);
                        }
                        Some(VrmlToken::ListOpen) => {
                            self.next();
                            self.skip(VrmlToken::ListOpen, VrmlToken::ListClose);
                        }
                        Some(VrmlToken::Text) => {
                            self.next();
                        }
                        _ => {}
                    }
                }
                _ if self.starts_node(w) => {
                    // A node in a node, as VRML 1 has them.
                    if let Some(n) = self.node(w, depth) {
                        node.nodes.push((String::new(), n));
                    }
                }
                field => self.value(field, &mut node, depth),
            }
        }
        node
    }

    /// The value of a field: numbers, a node, or a list of either.
    fn value(&mut self, field: &str, node: &mut SceneNode, depth: usize) {
        let mut numbers = Vec::new();
        match self.next() {
            Some(VrmlToken::ListOpen) => {
                while let Some(t) = self.next() {
                    match t {
                        VrmlToken::ListClose => break,
                        VrmlToken::Word(w) if self.starts_node(w) => {
                            if let Some(n) = self.node(w, depth) {
                                node.nodes.push((field.to_string(), n));
                            }
                        }
                        VrmlToken::Word(w) => numbers.extend(w.parse::<f64>().ok()),
                        VrmlToken::Open => self.skip(VrmlToken::Open, VrmlToken::Close),
                        _ => {}
                    }
                }
            }
            Some(VrmlToken::Word("IS")) => {
                self.next();
            }
            Some(VrmlToken::Word(w)) if self.starts_node(w) => {
                if let Some(n) = self.node(w, depth) {
                    node.nodes.push((field.to_string(), n));
                }
            }
            Some(VrmlToken::Word(w)) => {
                if let Ok(v) = w.parse::<f64>() {
                    numbers.push(v);
                    // As many numbers as follow: a point, a turn, a colour.
                    while let Some(VrmlToken::Word(w)) = self.peek() {
                        let Ok(v) = w.parse::<f64>() else { break };
                        numbers.push(v);
                        self.next();
                    }
                }
            }
            _ => {}
        }
        if !numbers.is_empty() {
            node.numbers.insert(field.to_string(), numbers);
        }
    }
}

pub fn vrml(data: &[u8]) -> Result<Mesh, String> {
    let first = data.split(|&b| b == b'\n').next().unwrap_or(&[]);
    let v1 = first.starts_with(b"#VRML V1.");
    if !looks_textual(&data[..data.len().min(512)]) {
        return Err("This isn't a VRML model.".into());
    }
    let mut p = Vrml { s: data, i: 0, defs: HashMap::new() };
    let scene = p.body("Group", 0);
    scene_mesh(&scene, v1)
}

pub fn x3d(data: &[u8]) -> Result<Mesh, String> {
    let s = String::from_utf8_lossy(data);
    let mut defs: HashMap<String, Rc<SceneNode>> = HashMap::new();
    // Open elements: the node, the field it goes in, its DEF name and its USE name.
    let mut open: Vec<(SceneNode, String, Option<String>, Option<String>)> = vec![(SceneNode { kind: "Group".into(), ..Default::default() }, String::new(), None, None)];
    // Elements nested past MAX_DEPTH, passed over.
    let mut too_deep = 0;
    scan_xml(&s, |name, a, end| {
        if too_deep > 0 || (!end && open.len() > MAX_DEPTH) {
            too_deep = if end { too_deep - 1 } else { too_deep + 1 };
            return;
        }
        if !end {
            let mut n = SceneNode { kind: name.to_string(), ..Default::default() };
            let (mut field, mut def, mut used) = (String::new(), None, None);
            for (k, v) in attrs(a) {
                match k {
                    "DEF" => def = Some(v.to_string()),
                    "USE" => used = Some(v.to_string()),
                    "containerField" => field = v.to_string(),
                    _ => {
                        let nums: Vec<f64> = floats(v).collect();
                        if !nums.is_empty() && nums.iter().all(|x| !x.is_nan()) {
                            n.numbers.insert(k.to_string(), nums);
                        }
                    }
                }
            }
            open.push((n, field, def, used));
        } else if open.len() > 1 {
            let Some((n, field, def, used)) = open.pop() else { return };
            let n = match used {
                Some(u) => match defs.get(&u) {
                    Some(d) => d.clone(),
                    None => return,
                },
                None => Rc::new(n),
            };
            if let Some(d) = def {
                defs.insert(d, n.clone());
            }
            if let Some(parent) = open.last_mut() {
                parent.0.nodes.push((field, n));
            }
        }
    });
    let scene = open.into_iter().next().map(|o| o.0).unwrap_or_default();
    scene_mesh(&scene, false)
}

/// Every attribute of a tag, as name (without prefix) and value.
fn attrs(a: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut rest = a;
    while let Some(eq) = rest.find('=') {
        let key = local(rest[..eq].trim());
        let after = rest[eq + 1..].trim_start();
        let Some(q) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { break };
        let Some(close) = after[1..].find(q) else { break };
        out.push((key, &after[1..1 + close]));
        rest = &after[close + 2..];
    }
    out
}

/// What VRML 1 carries from one node to the next: the placement and the latest corners.
#[derive(Clone)]
struct SceneState {
    place: Transform,
    points: Rc<Vec<[f32; 3]>>,
}

fn scene_mesh(scene: &SceneNode, v1: bool) -> Result<Mesh, String> {
    let mut mesh = Mesh::new();
    mesh.mm_per_unit = 1000.0; // metres
    mesh.up = Axis::Y;
    let mut state = SceneState { place: Y_UP, points: Rc::new(Vec::new()) };
    let mut placed = 0;
    visit_scene(&mut mesh, scene, &mut state, v1, 0, &mut placed);
    mesh.done()
}

/// The nodes inside `node`, in order. False once the model is full.
fn visit_scene(mesh: &mut Mesh, node: &SceneNode, state: &mut SceneState, v1: bool, depth: usize, placed: &mut usize) -> bool {
    if depth > MAX_DEPTH {
        return true;
    }
    let kids: Vec<&Rc<SceneNode>> = match node.kind.as_str() {
        // Only the most detailed version, and only the chosen one.
        "LOD" => node.nodes.iter().map(|(_, n)| n).take(1).collect(),
        "Switch" => match node.get("whichChoice").first().or(node.get("whichChild").first()) {
            Some(&c) if c >= 0.0 => node.nodes.iter().map(|(_, n)| n).nth(c as usize).into_iter().collect(),
            _ => Vec::new(),
        },
        _ => node.nodes.iter().map(|(_, n)| n).collect(),
    };
    for kid in kids {
        *placed += 1;
        if *placed > MAX_PLACED {
            return false;
        }
        let k = kid.kind.as_str();
        match k {
            "Coordinate3" if v1 => state.points = Rc::new(points3(kid.get("point"), 3)),
            "Translation" | "Rotation" | "Scale" | "MatrixTransform" | "Transform" if v1 => {
                let local = match k {
                    "Translation" => moved(kid.vec3("translation", 0.0)),
                    "Rotation" => turned(kid.turn("rotation")),
                    "Scale" => trs([0.0; 3], NO_TURN, kid.vec3("scaleFactor", 1.0)),
                    "MatrixTransform" => match kid.get("matrix") {
                        // Rows that turn a point standing as a row, the last moving it.
                        m if m.len() >= 16 => std::array::from_fn(|i| m[i / 3 * 4 + i % 3] as f32),
                        _ => IDENTITY,
                    },
                    _ => kid.transform("scaleFactor"),
                };
                state.place = then(&local, &state.place);
            }
            "IndexedFaceSet" | "IndexedTriangleSet" | "TriangleSet" => {
                let own = kid.nodes.iter().find(|(_, n)| matches!(n.kind.as_str(), "Coordinate" | "CoordinateDouble" | "Coordinate3"));
                let points = match own {
                    Some((_, c)) => Rc::new(points3(c.get("point"), 3)),
                    None => state.points.clone(),
                };
                let t = state.place;
                let ok = match k {
                    "IndexedFaceSet" => kid.get("coordIndex").split(|&i| i < 0.0).all(|f| fan(mesh, &points, &f.iter().map(|&i| index(i)).collect::<Vec<_>>(), &t)),
                    "IndexedTriangleSet" => kid.get("index").chunks_exact(3).all(|c| tri(mesh, &points, [index(c[0]), index(c[1]), index(c[2])], &t)),
                    _ => (0..points.len() / 3).all(|i| tri(mesh, &points, [i * 3, i * 3 + 1, i * 3 + 2], &t)),
                };
                if !ok {
                    return false;
                }
            }
            _ => {
                // Grouping nodes, and anything else that might hold shapes. VRML 1's
                // Separator keeps what's inside it to itself; so does everything else here.
                let mut inner = state.clone();
                if k == "Transform" {
                    inner.place = then(&kid.transform("scale"), &state.place);
                }
                if !visit_scene(mesh, kid, &mut inner, v1, depth + 1, placed) {
                    return false;
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binary_stl(tris: &[[[f32; 3]; 3]]) -> Vec<u8> {
        let mut b = vec![0u8; 80];
        b[..5].copy_from_slice(b"solid"); // as some exporters do
        b.extend((tris.len() as u32).to_le_bytes());
        for t in tris {
            b.extend([0u8; 12]);
            for p in t {
                for v in p {
                    b.extend(v.to_le_bytes());
                }
            }
            b.extend([0u8; 2]);
        }
        b
    }

    #[test]
    fn binary_stl_even_when_it_says_solid() {
        let m = stl(&binary_stl(&[[[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 20.0, 5.0]]])).unwrap();
        assert_eq!(m.triangles(), 1);
        assert_eq!(m.size_mm(), [10.0, 20.0, 5.0]);
    }

    #[test]
    fn text_stl() {
        let s = "solid cube\n facet normal 0 0 1\n  outer loop\n   vertex 0 0 0\n   vertex 1 0 0\n   vertex 1 1 2.5e0\n  endloop\n endfacet\nendsolid cube\n";
        let m = stl(s.as_bytes()).unwrap();
        assert_eq!(m.triangles(), 1);
        assert_eq!(m.max, [1.0, 1.0, 2.5]);
    }

    #[test]
    fn obj_faces_fan_and_count_back() {
        let s = "# square\nv 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf 1/1/1 2/2/2 3/3/3 4/4/4\nf -4 -3 -2\n";
        assert_eq!(obj(s.as_bytes()).unwrap().triangles(), 3);
        assert!(obj(&[0x4C, 0x01, 0x00, 0x00, 0xFF]).is_err());
    }

    /// A zip holding `files`, the first stored and the rest deflated.
    fn zip(files: &[(&str, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut dir = Vec::new();
        for (i, (name, body)) in files.iter().enumerate() {
            let (method, packed) = if i == 0 { (0u16, body.as_bytes().to_vec()) } else { (8u16, miniz_oxide::deflate::compress_to_vec(body.as_bytes(), 6)) };
            let offset = out.len() as u32;
            out.extend(0x0403_4b50u32.to_le_bytes());
            out.extend([20, 0, 0, 0]);
            out.extend(method.to_le_bytes());
            out.extend([0u8; 8]); // time, date, crc
            out.extend((packed.len() as u32).to_le_bytes());
            out.extend((body.len() as u32).to_le_bytes());
            out.extend((name.len() as u16).to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(name.as_bytes());
            out.extend(&packed);
            dir.extend(0x0201_4b50u32.to_le_bytes());
            dir.extend([20, 0, 20, 0, 0, 0]);
            dir.extend(method.to_le_bytes());
            dir.extend([0u8; 8]);
            dir.extend((packed.len() as u32).to_le_bytes());
            dir.extend((body.len() as u32).to_le_bytes());
            dir.extend((name.len() as u16).to_le_bytes());
            dir.extend([0u8; 12]); // extra, comment, disk, attributes
            dir.extend(offset.to_le_bytes());
            dir.extend(name.as_bytes());
        }
        let at = out.len() as u32;
        out.extend(&dir);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((dir.len() as u32).to_le_bytes());
        out.extend(at.to_le_bytes());
        out.extend([0u8; 2]);
        out
    }

    #[test]
    fn three_mf_with_parts_in_other_files() {
        let rels = r#"<?xml version="1.0"?><Relationships><Relationship Target="/3D/3dmodel.model" Id="r0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>"#;
        let root = r#"<?xml version="1.0" encoding="UTF-8"?>
            <model unit="centimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02" xmlns:p="http://schemas.microsoft.com/3dmanufacturing/production/2015/06">
            <resources><object id="2" type="model"><components>
              <component p:path="/3D/Objects/part.model" objectid="1" transform="1 0 0 0 1 0 0 0 1 5 0 0"/>
            </components></object></resources>
            <!-- placed on the plate -->
            <build><item objectid="2" transform="2 0 0 0 2 0 0 0 2 100 100 0"/></build></model>"#;
        let part = r#"<model><resources><object id="1"><mesh>
            <vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x='0' y='1' z='3'/></vertices>
            <triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh></object></resources></model>"#;
        let data = zip(&[("_rels/.rels", rels), ("3D/3dmodel.model", root), ("3D/Objects/part.model", part)]);
        let m = three_mf(&data).unwrap();
        assert_eq!(m.triangles(), 1);
        // Moved 5 along, then doubled and put at (100, 100).
        assert_eq!(m.min, [110.0, 100.0, 0.0]);
        assert_eq!(m.max, [112.0, 102.0, 6.0]);
        assert_eq!(m.size_mm(), [20.0, 20.0, 60.0]);
    }

    #[test]
    fn a_shape_holding_itself_stops() {
        // Ten copies of itself at every level would be 10^16 shapes before the depth cap.
        let parts = "<component objectid=\"1\"/>".repeat(10);
        let root = format!("<model><resources><object id=\"1\"><components>{parts}</components></object></resources><build><item objectid=\"1\"/></build></model>");
        let data = zip(&[("3D/3dmodel.model", &root)]);
        let started = std::time::Instant::now();
        let _ = three_mf(&data);
        assert!(started.elapsed().as_secs() < 5);
    }

    #[test]
    fn transforms_compose_in_order() {
        let turn: Transform = [0.0, 1.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0]; // x → y
        let shift: Transform = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 10.0, 0.0, 0.0];
        assert_eq!(apply(&then(&turn, &shift), [1.0, 0.0, 0.0]), [10.0, 1.0, 0.0]);
        assert_eq!(apply(&then(&shift, &turn), [1.0, 0.0, 0.0]), [0.0, 11.0, 0.0]);
    }

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() < 1e-4)
    }

    fn f32_bytes(v: &[f32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    /// Base64, written the long way round.
    fn to_base64(b: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for c in b.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for k in 0..4 {
                s.push(if k <= c.len() { A[(n >> (18 - 6 * k) & 63) as usize] as char } else { '=' });
            }
        }
        s
    }

    #[test]
    fn base64_round_trip() {
        for b in [&b""[..], b"a", b"ab", b"abc", b"\xFF\x00\x10\x80"] {
            assert_eq!(base64(&to_base64(b)).unwrap(), b);
        }
    }

    #[test]
    fn gltf_with_buffer_written_in_and_beside() {
        let bin = f32_bytes(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        let doc = |uri: &str| {
            format!(
                r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
                "nodes":[{{"children":[1]}},{{"mesh":0,"translation":[0,0,2]}}],
                "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],
                "accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}}],
                "bufferViews":[{{"buffer":0,"byteLength":36}}],
                "buffers":[{{"byteLength":36,"uri":"{uri}"}}]}}"#
            )
        };
        let inline = doc(&format!("data:application/octet-stream;base64,{}", to_base64(&bin)));
        let m = read("gltf", inline.as_bytes()).unwrap();
        assert_eq!(m.triangles(), 1);
        // Moved 2 along glTF's Z, then stood on Z: (x, y, z) to (x, -z, y).
        assert!(near(m.min, [0.0, -2.0, 0.0]) && near(m.max, [1.0, -2.0, 1.0]));
        assert_eq!(m.size_mm(), [1000.0, 0.0, 1000.0]);

        let beside = doc("tri%20mesh.bin");
        assert!(read("gltf", beside.as_bytes()).err().unwrap().contains("beside it"));
        let load = |name: &str| (name == "tri%20mesh.bin").then(|| bin.clone());
        assert_eq!(read_with("gltf", beside.as_bytes(), &load).unwrap().triangles(), 1);
    }

    #[test]
    fn a_model_reads_only_from_its_own_folder() {
        let dir = std::env::temp_dir().join(format!("view-gltf-test-{}", std::process::id()));
        let model = dir.join("model");
        std::fs::create_dir_all(model.join("parts")).unwrap();
        let bin = f32_bytes(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        for file in [dir.join("outside.bin"), model.join("in side.bin"), model.join("parts/deep.bin")] {
            std::fs::write(file, &bin).unwrap();
        }
        let opens = |uri: &str| {
            let uri = serde_json::to_string(uri).unwrap();
            let doc = format!(
                r#"{{"asset":{{"version":"2.0"}},"nodes":[{{"mesh":0}}],"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],
                "accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}}],
                "bufferViews":[{{"buffer":0,"byteLength":36}}],"buffers":[{{"byteLength":36,"uri":{uri}}}]}}"#
            );
            let file = model.join("m.gltf");
            std::fs::write(&file, doc).unwrap();
            read_path(&file).is_ok()
        };
        for good in ["in side.bin", "in%20side.bin", "./in side.bin", "parts/deep.bin", "parts\\deep.bin", "parts%2Fdeep.bin"] {
            assert!(opens(good), "{good}");
        }
        // The same file, by ways that lead out of the folder: its whole path, plain, without the
        // drive and written with codes, and as this computer's own share.
        let whole = dir.join("outside.bin").to_string_lossy().replace('\\', "/");
        let rooted = whole.split_once(':').map_or(whole.as_str(), |(_, rest)| rest);
        let coded = whole.replace(':', "%3A");
        let slashes = rooted.replacen('/', "%2F", 1);
        let shared = format!("//localhost/{}", whole.replace(':', "$"));
        for bad in [&whole, rooted, &coded, &slashes, &shared, "../outside.bin", "..\\outside.bin", "%2e%2e/outside.bin", "parts/../../outside.bin"] {
            assert!(!opens(bad), "{bad}");
        }
        for bad in ["//server/share/x.bin", "\\\\server\\share\\x.bin", "%5C%5Cserver%5Cshare%5Cx.bin", "/%2Fserver/share/x.bin", "\\\\?\\UNC\\server\\share\\x.bin", "C:x.bin", "x.bin:stream", ".. /x.bin", "...", ".", ""] {
            assert_eq!(companion_path(&model, bad), None, "{bad}");
        }
        // A link in the folder, to another. On Windows a junction, which anyone may make.
        std::fs::create_dir(dir.join("elsewhere")).unwrap();
        std::fs::write(dir.join("elsewhere/x.bin"), &bin).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/j"]).arg(model.join("link")).arg(dir.join("elsewhere")).output().unwrap().status.success());
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("elsewhere"), model.join("link")).unwrap();
        assert!(model.join("link/x.bin").is_file());
        assert!(!opens("link/x.bin"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn glb(json: &str, bin: &[u8]) -> Vec<u8> {
        let mut j = json.as_bytes().to_vec();
        while !j.len().is_multiple_of(4) {
            j.push(b' ');
        }
        let mut b = bin.to_vec();
        while !b.len().is_multiple_of(4) {
            b.push(0);
        }
        let mut out = b"glTF".to_vec();
        out.extend(2u32.to_le_bytes());
        out.extend((12 + 8 + j.len() as u32 + 8 + b.len() as u32).to_le_bytes());
        out.extend((j.len() as u32).to_le_bytes());
        out.extend(b"JSON");
        out.extend(j);
        out.extend((b.len() as u32).to_le_bytes());
        out.extend(b"BIN\0");
        out.extend(b);
        out
    }

    #[test]
    fn glb_indexed_with_a_matrix() {
        // A square, two triangles by index, scaled by 2 with a matrix and moved 10 along X.
        let mut bin = f32_bytes(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 0.0]);
        bin.extend([0u16, 1, 2, 0, 2, 3].iter().flat_map(|i| i.to_le_bytes()));
        let json = r#"{"asset":{"version":"2.0"},
            "nodes":[{"mesh":0,"matrix":[2,0,0,0, 0,2,0,0, 0,0,2,0, 10,0,0,1]}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1,"mode":4}]}],
            "accessors":[{"bufferView":0,"componentType":5126,"count":4,"type":"VEC3"},
                         {"bufferView":1,"componentType":5123,"count":6,"type":"SCALAR"}],
            "bufferViews":[{"buffer":0,"byteLength":48},{"buffer":0,"byteOffset":48,"byteLength":12}],
            "buffers":[{"byteLength":60}]}"#;
        let m = read("glb", &glb(json, &bin)).unwrap();
        assert_eq!(m.triangles(), 2);
        assert!(near(m.min, [10.0, 0.0, 0.0]) && near(m.max, [12.0, 0.0, 2.0]));

        let draco = r#"{"asset":{"version":"2.0"},"extensionsRequired":["KHR_draco_mesh_compression"]}"#;
        assert!(read("glb", &glb(draco, &[])).err().unwrap().contains("Draco"));
    }

    #[test]
    fn ply_text_with_extras() {
        let s = "ply\nformat ascii 1.0\ncomment a square\nelement vertex 4\nproperty float x\nproperty float y\nproperty float z\nproperty uchar red\n\
                 element face 1\nproperty list uchar int vertex_indices\nproperty uchar flag\nelement edge 1\nproperty int a\nproperty int b\nend_header\n\
                 0 0 0 255\n2 0 0 255\n2 3 0 0\n0 3 1 0\n4 0 1 2 3 7\n0 1\n";
        let m = ply(s.as_bytes()).unwrap();
        assert_eq!(m.triangles(), 2);
        assert_eq!(m.max, [2.0, 3.0, 1.0]);
        let points = "ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nproperty float y\nproperty float z\nend_header\n1 2 3\n";
        assert!(ply(points.as_bytes()).err().unwrap().contains("only points"));
    }

    #[test]
    fn ply_binary_both_ways_round() {
        for big in [false, true] {
            let mut b = format!(
                "ply\r\nformat binary_{}_endian 1.0\r\nelement vertex 3\r\nproperty double x\r\nproperty float y\r\nproperty short z\r\nproperty list uchar float extra\r\n\
                 element face 1\r\nproperty list uchar uint vertex_index\r\nend_header\r\n",
                if big { "big" } else { "little" }
            )
            .into_bytes();
            let e = |v: &[u8]| if big { v.iter().rev().copied().collect::<Vec<_>>() } else { v.to_vec() };
            for (x, y, z) in [(0.0f64, 0.0f32, 0i16), (4.0, 0.0, 0), (0.0, 5.0, 6)] {
                b.extend(e(&x.to_le_bytes()));
                b.extend(e(&y.to_le_bytes()));
                b.extend(e(&z.to_le_bytes()));
                b.push(1); // one extra number, passed over
                b.extend(e(&9.0f32.to_le_bytes()));
            }
            b.push(3);
            for i in [0u32, 1, 2] {
                b.extend(e(&i.to_le_bytes()));
            }
            let m = ply(&b).unwrap();
            assert_eq!(m.triangles(), 1);
            assert_eq!(m.max, [4.0, 5.0, 6.0]);
        }
    }

    #[test]
    fn off_and_its_variants() {
        let s = "OFF\n# a square\n4 1 0\n0 0 0\n1 0 0\n1 1 0\n0 1 0\n4 0 1 2 3\n";
        assert_eq!(off(s.as_bytes()).unwrap().triangles(), 2);
        // Colours on the corners' lines, and the counts on the first.
        let c = "COFF 3 1 3\n0 0 0 255 0 0 255\n1 0 0 0 255 0 255\n0 1 2 0 0 255 255\n3 0 1 2 0.5 0.5 0.5\n";
        let m = off(c.as_bytes()).unwrap();
        assert_eq!((m.triangles(), m.max), (1, [1.0, 1.0, 2.0]));
        assert!(off(b"OFF BINARY\n").is_err());
    }

    /// FBX values for the test files.
    enum P<'a> {
        L(i64),
        I(i32),
        D(f64),
        S(&'a str),
        Ds(&'a [f64]),
        Is(&'a [i32]),
    }

    struct N<'a>(&'a str, Vec<P<'a>>, Vec<N<'a>>);

    fn fbx_write(out: &mut Vec<u8>, wide: bool, n: &N) {
        let at = out.len();
        let word = |out: &mut Vec<u8>, v: usize| if wide { out.extend((v as u64).to_le_bytes()) } else { out.extend((v as u32).to_le_bytes()) };
        for _ in 0..3 {
            word(out, 0);
        }
        out.push(n.0.len() as u8);
        out.extend(n.0.as_bytes());
        let start = out.len();
        for p in &n.1 {
            match p {
                P::L(v) => {
                    out.push(b'L');
                    out.extend(v.to_le_bytes());
                }
                P::I(v) => {
                    out.push(b'I');
                    out.extend(v.to_le_bytes());
                }
                P::D(v) => {
                    out.push(b'D');
                    out.extend(v.to_le_bytes());
                }
                P::S(s) => {
                    out.push(b'S');
                    out.extend((s.len() as u32).to_le_bytes());
                    out.extend(s.as_bytes());
                }
                P::Ds(v) => {
                    // Packed, as most exporters do.
                    let raw: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
                    let packed = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6);
                    out.push(b'd');
                    out.extend((v.len() as u32).to_le_bytes());
                    out.extend(1u32.to_le_bytes());
                    out.extend((packed.len() as u32).to_le_bytes());
                    out.extend(packed);
                }
                P::Is(v) => {
                    out.push(b'i');
                    out.extend((v.len() as u32).to_le_bytes());
                    out.extend(0u32.to_le_bytes());
                    out.extend((v.len() as u32 * 4).to_le_bytes());
                    out.extend(v.iter().flat_map(|x| x.to_le_bytes()));
                }
            }
        }
        let props_len = out.len() - start;
        for c in &n.2 {
            fbx_write(out, wide, c);
        }
        if !n.2.is_empty() {
            out.extend(vec![0u8; if wide { 25 } else { 13 }]);
        }
        let end = out.len();
        let mut head = Vec::new();
        word(&mut head, end);
        word(&mut head, n.1.len());
        word(&mut head, props_len);
        out[at..at + head.len()].copy_from_slice(&head);
    }

    fn setting<'a>(name: &'a str, v: Vec<P<'a>>) -> N<'a> {
        let mut p = vec![P::S(name), P::S(""), P::S(""), P::S("")];
        p.extend(v);
        N("P", p, vec![])
    }

    #[test]
    fn fbx_binary_old_and_new_headers() {
        for (version, wide) in [(7400u32, false), (7500, true)] {
            let tree = vec![
                N("GlobalSettings", vec![], vec![N("Properties70", vec![], vec![setting("UnitScaleFactor", vec![P::D(0.1)]), setting("UpAxis", vec![P::I(2)])])]),
                N(
                    "Objects",
                    vec![],
                    vec![
                        N("Geometry", vec![P::L(10), P::S("Square\0\x01Geometry"), P::S("Mesh")], vec![N("Vertices", vec![P::Ds(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 0.0])], vec![]), N("PolygonVertexIndex", vec![P::Is(&[0, 1, 2, -4])], vec![])]),
                        N("Model", vec![P::L(20), P::S("Square\0\x01Model"), P::S("Mesh")], vec![N("Properties70", vec![], vec![setting("Lcl Translation", vec![P::D(5.0), P::D(0.0), P::D(0.0)]), setting("Lcl Scaling", vec![P::D(3.0), P::D(3.0), P::D(3.0)])])]),
                        N("Model", vec![P::L(30), P::S("Parent\0\x01Model"), P::S("Null")], vec![N("Properties70", vec![], vec![setting("Lcl Rotation", vec![P::D(0.0), P::D(0.0), P::D(90.0)])])]),
                    ],
                ),
                N("Connections", vec![], vec![N("C", vec![P::S("OO"), P::L(10), P::L(20)], vec![]), N("C", vec![P::S("OO"), P::L(20), P::L(30)], vec![]), N("C", vec![P::S("OO"), P::L(30), P::L(0)], vec![])]),
            ];
            let mut b = b"Kaydara FBX Binary  \0\x1a\0".to_vec();
            b.extend(version.to_le_bytes());
            for n in &tree {
                fbx_write(&mut b, wide, n);
            }
            b.extend(vec![0u8; if wide { 25 } else { 13 }]);
            let m = fbx(&b).unwrap();
            assert_eq!(m.triangles(), 2);
            // Scaled by 3, moved 5 along X, then the parent turns X into Y.
            assert!(near(m.min, [-3.0, 5.0, 0.0]) && near(m.max, [0.0, 8.0, 0.0]), "{:?} {:?}", m.min, m.max);
            assert!((m.mm_per_unit - 1.0).abs() < 1e-6);
            assert_eq!(m.up, Axis::Z);
        }
    }

    #[test]
    fn fbx_text() {
        let s = r#"; FBX 7.4.0 project file
GlobalSettings:  {
    Properties70:  {
        P: "UpAxis", "int", "Integer", "",1
    }
}
Objects:  {
    Geometry: 10, "Geometry::Tri", "Mesh" {
        Vertices: *9 {
            a: 0,0,0,2,0,0,
            0,2,0
        }
        PolygonVertexIndex: *3 {
            a: 0,1,-3
        }
    }
}
"#;
        let m = fbx(s.as_bytes()).unwrap();
        assert_eq!(m.triangles(), 1);
        // Y-up, stood on Z; centimetres.
        assert!(near(m.max, [2.0, 0.0, 2.0]));
        assert_eq!(m.mm_per_unit, 10.0);
        assert_eq!(m.up, Axis::Y);
    }

    fn chunk(id: u16, body: &[u8]) -> Vec<u8> {
        let mut c = id.to_le_bytes().to_vec();
        c.extend((body.len() as u32 + 6).to_le_bytes());
        c.extend(body);
        c
    }

    #[test]
    fn three_ds_chunks() {
        let mut v = 4u16.to_le_bytes().to_vec();
        v.extend(f32_bytes(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 7.0]));
        let mut f = 2u16.to_le_bytes().to_vec();
        for t in [[0u16, 1, 2, 0], [0, 2, 3, 0]] {
            f.extend(t.iter().flat_map(|x| x.to_le_bytes()));
        }
        let faces = [f, chunk(0x4130, b"material\0\0\0")].concat(); // the faces' materials, inside
        let mesh = chunk(0x4100, &[chunk(0x4110, &v), chunk(0x4120, &faces)].concat());
        let object = chunk(0x4000, &[b"box\0".to_vec(), mesh].concat());
        let file = chunk(0x4D4D, &[chunk(0x0002, &3u32.to_le_bytes()), chunk(0x3D3D, &object)].concat());
        let m = three_ds(&file).unwrap();
        assert_eq!(m.triangles(), 2);
        assert_eq!(m.max, [1.0, 1.0, 7.0]);
    }

    #[test]
    fn collada_polylist_with_units_and_placement() {
        let s = r##"<?xml version="1.0"?>
<COLLADA xmlns="http://www.collada.org/2005/11/COLLADASchema" version="1.4.1">
  <asset><unit name="centimeter" meter="0.01"/><up_axis>Z_UP</up_axis></asset>
  <library_geometries><geometry id="sq"><mesh>
    <source id="sq-pos"><float_array id="sq-pos-a" count="12">0 0 0 1 0 0 1 1 0 0 1 0</float_array>
      <technique_common><accessor source="#sq-pos-a" count="4" stride="3"/></technique_common></source>
    <source id="sq-n"><float_array id="sq-n-a" count="3">0 0 1</float_array></source>
    <vertices id="sq-v"><input semantic="POSITION" source="#sq-pos"/></vertices>
    <polylist count="1"><input semantic="VERTEX" source="#sq-v" offset="0"/><input semantic="NORMAL" source="#sq-n" offset="1"/>
      <vcount>4</vcount><p>0 0 1 0 2 0 3 0</p></polylist>
  </mesh></geometry></library_geometries>
  <library_visual_scenes><visual_scene id="s"><node id="a"><translate>10 0 0</translate>
    <node id="b"><scale>2 2 2</scale><instance_geometry url="#sq"/></node>
    <instance_geometry url="#sq"/></node></visual_scene></library_visual_scenes>
  <scene><instance_visual_scene url="#s"/></scene>
</COLLADA>"##;
        let m = collada(s.as_bytes()).unwrap();
        assert_eq!(m.triangles(), 4);
        assert!(near(m.min, [10.0, 0.0, 0.0]) && near(m.max, [12.0, 2.0, 0.0]));
        assert!((m.mm_per_unit - 10.0).abs() < 1e-5);
    }

    #[test]
    fn amf_plain_and_zipped() {
        let s = r#"<?xml version="1.0" encoding="utf-8"?>
<amf unit="inch" version="1.1"><object id="0"><mesh><vertices>
  <vertex><coordinates><x>0</x><y>0</y><z>0</z></coordinates></vertex>
  <vertex><coordinates><x>1</x><y>0</y><z>0</z></coordinates><normal><nx>0</nx><ny>0</ny><nz>1</nz></normal></vertex>
  <vertex><coordinates><x>0</x><y>2</y><z>0</z></coordinates></vertex>
</vertices><volume><triangle><v1>0</v1><v2>1</v2><v3>2</v3></triangle></volume></mesh></object></amf>"#;
        for data in [s.as_bytes().to_vec(), zip(&[("box.amf", s)])] {
            let m = amf(&data).unwrap();
            assert_eq!(m.triangles(), 1);
            assert_eq!(m.size_mm(), [25.4, 50.8, 0.0]);
        }
    }

    fn gzip(b: &[u8]) -> Vec<u8> {
        let mut out = vec![0x1F, 0x8B, 8, 8, 0, 0, 0, 0, 0, 3];
        out.extend(b"model.wrl\0"); // the name, as gzip keeps it
        out.extend(miniz_oxide::deflate::compress_to_vec(b, 6));
        out.extend([0u8; 8]); // check and length, not looked at
        out
    }

    #[test]
    fn vrml_2_with_transforms_and_use() {
        let s = r#"#VRML V2.0 utf8
# a square, twice
PROTO Thing [ field SFFloat size 1 ] { Group {} }
DEF Up Transform {
  translation 0 0 5
  children [
    Shape {
      appearance Appearance { material Material { diffuseColor 1 0 0 } }
      geometry DEF Sq IndexedFaceSet {
        solid FALSE
        coord DEF C Coordinate { point [ 0 0 0, 1 0 0, 1 1 0, 0 1 0 ] }
        coordIndex [ 0, 1, 2, 3, -1 ]
      }
    }
  ]
}
Transform { translation 3 0 0 children Shape { geometry USE Sq } }
Switch { whichChoice -1 choice [ Shape { geometry USE Sq } ] }
ROUTE A.b TO C.d
"#;
        for data in [s.as_bytes().to_vec(), gzip(s.as_bytes())] {
            let m = read("wrl", &data).unwrap();
            assert_eq!(m.triangles(), 4);
            // Y-up, stood on Z: the first square moved 5 towards the viewer.
            assert!(near(m.min, [0.0, -5.0, 0.0]) && near(m.max, [4.0, 0.0, 1.0]), "{:?} {:?}", m.min, m.max);
            assert_eq!(m.mm_per_unit, 1000.0);
        }
    }

    #[test]
    fn vrml_1_carries_state() {
        let s = "#VRML V1.0 ascii\nSeparator {\n Translation { translation 0 2 0 }\n Coordinate3 { point [ 0 0 0, 1 0 0, 0 0 1 ] }\n IndexedFaceSet { coordIndex [ 0, 1, 2, -1 ] }\n}\nSeparator { IndexedFaceSet { coordIndex [ 0, 1, 2, -1 ] } }\n";
        let m = vrml(s.as_bytes()).unwrap();
        // The second Separator sees neither the corners nor the move.
        assert_eq!(m.triangles(), 1);
        assert!(near(m.min, [0.0, -1.0, 2.0]) && near(m.max, [1.0, 0.0, 2.0]));
    }

    #[test]
    fn x3d_xml() {
        let s = r#"<?xml version="1.0" encoding="UTF-8"?>
<X3D profile="Interchange" version="3.3"><Scene>
  <Transform translation="0 1 0" rotation="0 1 0 1.5707963">
    <Shape DEF="S"><IndexedFaceSet solid="false" coordIndex="0 1 2 -1"><Coordinate point="0 0 0, 1 0 0, 0 1 0"/></IndexedFaceSet></Shape>
  </Transform>
  <Transform scale="2 2 2"><Shape USE="S"/></Transform>
  <Shape><IndexedTriangleSet index="0 1 2"><Coordinate point="0 0 0 0 0 -3 0 1 0"/></IndexedTriangleSet></Shape>
</Scene></X3D>"#;
        let m = read("x3d", s.as_bytes()).unwrap();
        assert_eq!(m.triangles(), 3);
        // The turned one runs along -Z, that is +Y once stood on Z; the last reaches 3 along -Z.
        assert!(near(m.min, [0.0, 0.0, 0.0]) && near(m.max, [2.0, 3.0, 2.0]), "{:?} {:?}", m.min, m.max);
    }

    fn turn(m: [[f32; 3]; 3], p: [f32; 3]) -> [f32; 3] {
        [0, 1, 2].map(|j| p[0] * m[0][j] + p[1] * m[1][j] + p[2] * m[2][j])
    }

    #[test]
    fn standing_on_another_axis() {
        // A Y-up CAD part read as Z-up: its Y goes up, and its Z, towards the viewer of its
        // front view, comes towards the viewer of View's front view, which looks along +Y.
        assert!(near(turn(reorient(Axis::Z, Axis::Y), [0.0, 1.0, 0.0]), [0.0, 0.0, 1.0]));
        assert!(near(turn(reorient(Axis::Z, Axis::Y), [0.0, 0.0, 1.0]), [0.0, -1.0, 0.0]));
        assert!(near(turn(reorient(Axis::Z, Axis::X), [1.0, 0.0, 0.0]), [0.0, 0.0, 1.0]));
        // Whatever it was read as, choosing an axis stands the file's own corners on it.
        let p = [0.3, -0.7, 1.9];
        for was in Axis::ALL {
            for up in Axis::ALL {
                let read = apply(&was.stand(), p);
                assert!(near(turn(reorient(was, up), read), apply(&up.stand(), p)), "{was:?} to {up:?}");
            }
            assert!(near(turn(reorient(was, was), p), p));
        }
        assert_eq!(up_unsaid("STP"), Some("STEP"));
        assert_eq!(up_unsaid("glb"), None);
    }
}

// ---- STEP ----

/// A STEP file, turned into triangles by [`crate::step`].
fn step(data: &[u8]) -> Result<Mesh, String> {
    let t = crate::step::read(data, MAX_TRIANGLES)?;
    let mut mesh = Mesh::new();
    mesh.mm_per_unit = t.mm_per_unit;
    for (c, n) in t.corners.chunks_exact(3).zip(t.normals.chunks_exact(3)) {
        let had = mesh.corners.len();
        if !mesh.push(c[0], c[1], c[2]) {
            break;
        }
        if mesh.corners.len() > had {
            mesh.normals.extend_from_slice(n);
        }
    }
    mesh.done()
}
