//! STEP (ISO 10303-21), the file CAD programs swap parts in: Fusion, SolidWorks, Onshape,
//! FreeCAD, Inventor and the rest. Unlike a mesh, a STEP file describes exact surfaces
//! (planes, cylinders, B-splines) bounded by edges, so it's turned into triangles here, with
//! the truck CAD kernel. Each corner keeps the exact surface's normal, so curves are lit
//! smooth without being cut into so many triangles that they'd look smooth lit flat.
//!
//! An assembly keeps each part once, drawn where it was modelled, and says separately where
//! each copy of it goes. truck reads only the parts, so the assembly is read here: every part
//! is turned into triangles once, then placed wherever the assembly uses it.

use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use truck_meshalgo::prelude::*;
use truck_stepio::r#in::Table;
use truck_stepio::r#in::alias::{BoundedCurve, Curve2D, Curve3D, Cut, KnotVec, MetricSpace, ParametricCurve, Point3, SearchNearestParameter};

/// The corners of the triangles (three per triangle), the surface's normal at each, and how
/// many millimetres one unit of them is.
pub struct Triangles {
    pub corners: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub mm_per_unit: f32,
}

/// Read a STEP file's shapes as triangles, up to `max` of them.
pub fn read(data: &[u8], max: usize) -> Result<Triangles, String> {
    let text = String::from_utf8_lossy(data);
    if !text.trim_start().starts_with("ISO-10303-21") {
        return Err("This isn't a STEP file View can read.".into());
    }
    let clean = tidy(&text);
    let ents = entities(&clean);
    // Reading the text is most of the time a big file takes, and one part's shells don't need
    // another's, so the shells are read side by side: each worker gets some of them and
    // everything they refer to. Failing that, the whole file is read in one go.
    let shells: HashMap<u64, _> = match apart(&clean, &ents) {
        Some(texts) => {
            let read: Option<Vec<Vec<_>>> = texts
                .par_iter()
                .map(|(ids, text)| {
                    let table = Table::from_step(text)?;
                    Some(ids.iter().filter_map(|id| Some((*id, table.to_compressed_shell(table.shell.get(id)?).ok()?))).collect())
                })
                .collect();
            read.map(|parts| parts.into_iter().flatten().collect()).unwrap_or_default()
        }
        None => HashMap::new(),
    };
    let mut shells = if shells.is_empty() {
        let table = Table::from_step(&clean).ok_or("View couldn't read this STEP file.")?;
        table.shell.iter().filter_map(|(&id, s)| Some((id, table.to_compressed_shell(s).ok()?))).collect()
    } else {
        shells
    };
    for shell in shells.values_mut() {
        for edge in &mut shell.edges {
            let ends = (shell.vertices.get(edge.vertices.0), shell.vertices.get(edge.vertices.1));
            if clamp(&mut edge.curve)
                && let (Some(from), Some(to)) = ends
            {
                fit(&mut edge.curve, from, to);
            }
        }
    }
    if shells.is_empty() {
        return Err("There's no solid shape in this STEP file to show.".into());
    }
    // Where each part goes. Shells the assembly doesn't mention, and every shell of a file
    // with no assembly in it, are drawn where they are.
    let (mut placed, mut covered) = layout(&ents);
    if placed.is_empty() {
        // Whatever the file says, show what's in it rather than nothing.
        covered.clear();
    }
    let mut loose: Vec<u64> = shells.keys().copied().filter(|id| !covered.contains(id)).collect();
    loose.sort_unstable();
    placed.extend(loose.into_iter().map(|id| (id, IDENTITY)));
    placed.retain(|(id, _)| shells.contains_key(id));

    // How finely to cut curves: a small share of the parts' size, whatever its units. Lit by
    // the surface's own normals, a 5000th looks as smooth as a 20000th did lit flat, close up,
    // with a quarter of the triangles, in half the time.
    let mut lo = [f64::MAX; 3];
    let mut hi = [f64::MIN; 3];
    for s in shells.values() {
        for p in &s.vertices {
            for i in 0..3 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
    }
    let diagonal = (0..3).map(|i| (hi[i] - lo[i]).max(0.0).powi(2)).sum::<f64>().sqrt();
    let tolerance = if diagonal.is_finite() && diagonal > 0.0 { diagonal / 5000.0 } else { 0.01 };

    // Each part is cut into triangles once, however many times it's used, all side by side.
    let mut used: Vec<u64> = placed.iter().map(|p| p.0).collect();
    used.sort_unstable();
    used.dedup();
    let meshed: HashMap<u64, Vec<_>> = used
        .par_iter()
        .map(|&id| {
            let poly = shells[&id].robust_triangulation(tolerance).to_polygon();
            let (pos, nor) = (poly.positions(), poly.normals());
            let mut part = Vec::new();
            for t in poly.faces().triangle_iter() {
                let p = t.map(|v| [pos[v.pos][0], pos[v.pos][1], pos[v.pos][2]]);
                let face = unit(cross(sub(p[1], p[0]), sub(p[2], p[0])));
                for (v, p) in t.iter().zip(p) {
                    // The surface's normal, unless it has none there (the tip of a cone) or
                    // it's far from the triangle's own.
                    let n = v.nor.and_then(|i| nor.get(i)).and_then(|n| unit([n[0], n[1], n[2]]));
                    let n = match (n, face) {
                        (Some(n), Some(f)) if dot(n, f) > 0.5 => n,
                        (n, f) => f.or(n).unwrap_or([0.0, 0.0, 1.0]),
                    };
                    part.push((p, n));
                }
            }
            (id, part)
        })
        .collect();
    let (mut corners, mut normals) = (Vec::new(), Vec::new());
    'placed: for (id, t) in placed {
        let part = &meshed[&id];
        // A mirrored copy would turn its triangles inside out; swapping two corners turns them back.
        let mirrored = det(&t) < 0.0;
        for tri in part.chunks_exact(3) {
            if corners.len() >= max * 3 {
                break 'placed;
            }
            let order = if mirrored { [0, 2, 1] } else { [0, 1, 2] };
            for k in order {
                let (p, n) = tri[k];
                let p = apply(&t, p);
                let n = unit(turn(&t, n)).unwrap_or(n);
                corners.push(p.map(|v| v as f32));
                normals.push(n.map(|v| v as f32));
            }
        }
    }
    Ok(Triangles { corners, normals, mm_per_unit: length_unit(&clean) })
}

/// Cut an edge's B-spline back to where it's defined. A B-spline of degree p runs from its
/// p-th knot to its p-th from the end, but truck takes it from its first knot to its last. Open
/// CASCADE, and so FreeCAD and many others, writes closed curves "unclamped", with knots past
/// those ends; at the first, the curve is nowhere at all, and cutting it into lines from there
/// never finishes. Clamped curves, as most CAD programs write, are left as they are. True if it
/// was cut.
fn clamp(curve: &mut Curve3D) -> bool {
    let range = match &*curve {
        Curve3D::BSplineCurve(c) => defined(c.knot_vec(), c.degree()),
        Curve3D::NurbsCurve(c) => defined(c.knot_vec(), c.degree()),
        Curve3D::PCurve(p) => match &**p.curve() {
            Curve2D::BSplineCurve(c) => defined(c.knot_vec(), c.degree()),
            Curve2D::NurbsCurve(c) => defined(c.knot_vec(), c.degree()),
            _ => None,
        },
        _ => None,
    };
    let Some(range) = range else { return false };
    trim(curve, range);
    true
}

/// Cut an edge's curve to run just between its corners. Open CASCADE writes half a circle,
/// say, as the whole circle and the half's two corners, and truck would draw the whole circle.
/// Left as it is if its ends are the corners already, or if the edge runs round through them.
fn fit(curve: &mut Curve3D, from: Point3, to: Point3) {
    let (a, b) = curve.range_tuple();
    let points: Vec<Point3> = (0..=16).map(|i| curve.subs(a + (b - a) * i as f64 / 16.0)).collect();
    let size = points.iter().map(|p| p.distance(points[0])).fold(0.0, f64::max);
    let near = |p: Point3, q: Point3| p.distance(q) <= size * 1e-4;
    let at = |corner: Point3, end: f64| match near(curve.subs(end), corner) {
        true => Some(end),
        false => curve.search_nearest_parameter(corner, None, 16).filter(|&t| near(curve.subs(t), corner)),
    };
    if let (Some(s), Some(t)) = (at(from, a), at(to, b))
        && s < t
        && (s, t) != (a, b)
    {
        trim(curve, (s, t));
    }
}

/// Where a B-spline of `degree` with these knots is defined, if that's short of its knots' ends.
fn defined(knots: &KnotVec, degree: usize) -> Option<(f64, f64)> {
    let n = knots.len();
    if knots.is_clamped(degree) || n < 2 * degree + 2 {
        return None;
    }
    let (a, b) = (knots[degree], knots[n - 1 - degree]);
    (a < b).then_some((a, b))
}

fn trim<C: Cut>(c: &mut C, (a, b): (f64, f64)) {
    let mut kept = c.cut(a);
    kept.cut(b);
    *c = kept;
}

/// Which way a direction points once placed: turned, not moved.
fn turn(a: &Affine, d: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| a[r][0] * d[0] + a[r][1] * d[1] + a[r][2] * d[2])
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// One long, the same way; none for no direction at all.
fn unit(v: [f64; 3]) -> Option<[f64; 3]> {
    let len = dot(v, v).sqrt();
    (len > 0.0 && len.is_finite()).then(|| v.map(|x| x / len))
}

/// The file split for reading side by side: groups of shells, each with a STEP text holding
/// those shells and everything they refer to, with the file's own numbers. `None` when there's
/// nothing to split.
fn apart(clean: &str, ents: &HashMap<u64, &str>) -> Option<Vec<(Vec<u64>, String)>> {
    let header = &clean[..clean.find("ENDSEC;")? + "ENDSEC;".len()];
    let mut shells: Vec<u64> = ents.iter().filter(|(_, r)| r.starts_with("CLOSED_SHELL(") || r.starts_with("OPEN_SHELL(")).map(|(&id, _)| id).collect();
    if shells.is_empty() {
        return None;
    }
    shells.sort_unstable();
    // Each shell's entities, and how much text they are, to share the work out evenly.
    let needs: Vec<(u64, Vec<u64>, usize)> = shells
        .par_iter()
        .map(|&shell| {
            let mut seen = HashSet::from([shell]);
            let mut todo = vec![shell];
            let mut size = 0;
            while let Some(id) = todo.pop() {
                let Some(rhs) = ents.get(&id) else { continue };
                size += rhs.len();
                todo.extend(refs(rhs).into_iter().filter(|r| seen.insert(*r)));
            }
            (shell, seen.into_iter().collect(), size)
        })
        .collect();
    // Biggest first, each to the group with least so far. A few groups more than there are
    // cores, so a group of big parts doesn't leave the others waiting.
    let count = (rayon::current_num_threads() * 2).min(needs.len()).max(1);
    let mut order: Vec<usize> = (0..needs.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(needs[i].2));
    let mut groups: Vec<(Vec<u64>, HashSet<u64>, usize)> = (0..count).map(|_| (Vec::new(), HashSet::new(), 0)).collect();
    for i in order {
        let g = groups.iter_mut().min_by_key(|g| g.2)?;
        g.0.push(needs[i].0);
        g.1.extend(needs[i].1.iter().copied());
        g.2 += needs[i].2;
    }
    Some(
        groups
            .into_par_iter()
            .filter(|g| !g.0.is_empty())
            .map(|(ids, set, size)| {
                let mut set: Vec<u64> = set.into_iter().collect();
                set.sort_unstable();
                let mut text = String::with_capacity(header.len() + size + set.len() * 12 + 40);
                text.push_str(header);
                text.push_str("\nDATA;\n");
                for id in set {
                    if let Some(rhs) = ents.get(&id) {
                        use std::fmt::Write;
                        let _ = writeln!(text, "#{id}={rhs};");
                    }
                }
                text.push_str("ENDSEC;\nEND-ISO-10303-21;\n");
                (ids, text)
            })
            .collect(),
    )
}

// ---- The assembly ----

/// A placement: a rotation in the first three columns and a move in the fourth.
type Affine = [[f64; 4]; 3];
const IDENTITY: Affine = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
/// How deep assemblies may nest, and how many parts may be placed: past either, the file is
/// damaged or would never finish drawing.
const MAX_DEPTH: usize = 32;
const MAX_PLACED: usize = 200_000;

fn mul(a: &Affine, b: &Affine) -> Affine {
    let mut out = [[0.0; 4]; 3];
    for (r, row) in out.iter_mut().enumerate() {
        for (c, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[r][k] * b[k][c]).sum::<f64>() + if c == 3 { a[r][3] } else { 0.0 };
        }
    }
    out
}

/// The opposite of a placement, which only turns and moves.
fn invert(a: &Affine) -> Affine {
    let mut out = [[0.0; 4]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = a[c][r];
        }
        out[r][3] = -(0..3).map(|k| a[k][r] * a[k][3]).sum::<f64>();
    }
    out
}

fn apply(a: &Affine, p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| a[r][0] * p[0] + a[r][1] * p[1] + a[r][2] * p[2] + a[r][3])
}

fn det(a: &Affine) -> f64 {
    a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1]) - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0]) + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0])
}

/// Each copy of each shell, and where it goes; and every shell the assembly accounts for.
fn layout(ents: &HashMap<u64, &str>) -> (Vec<(u64, Affine)>, HashSet<u64>) {
    let record = |id: u64| ents.get(&id).map(|r| records(r)).unwrap_or_default();
    let simple = |id: u64, name: &str| record(id).into_iter().find(|(n, _)| *n == name).map(|(_, p)| params(p));

    // Representations (a part's shape, an assembly's) and what's in them.
    let mut items: HashMap<u64, Vec<u64>> = HashMap::new();
    // Representations that share coordinates, joined: a part's outline and its solid, say.
    let mut joined = Joined::default();
    // Assembly links: the representation inside, the one it's placed in, and the two
    // placements that say where.
    let mut links: Vec<(u64, u64, u64, u64, u64)> = Vec::new();
    // Where assembly links are given which way round, from the product structure.
    let mut shape_of: HashMap<u64, u64> = HashMap::new(); // a product definition's representation
    let mut usage: Vec<(u64, u64)> = Vec::new(); // a link and the shape of the use it places
    for (&id, rhs) in ents {
        let recs = records(rhs);
        if let [(name, p)] = recs[..] {
            let p = params(p);
            match name {
                "SHAPE_REPRESENTATION_RELATIONSHIP" | "REPRESENTATION_RELATIONSHIP" => {
                    if let (Some(a), Some(b)) = (p.get(2).and_then(|s| one(s)), p.get(3).and_then(|s| one(s))) {
                        joined.join(a, b);
                    }
                }
                "SHAPE_DEFINITION_REPRESENTATION" => {
                    if let (Some(pds), Some(rep)) = (p.first().and_then(|s| one(s)), p.get(1).and_then(|s| one(s))) {
                        if let Some(def) = simple(pds, "PRODUCT_DEFINITION_SHAPE").and_then(|q| q.get(2).and_then(|s| one(s))) {
                            shape_of.insert(def, rep);
                        }
                    }
                }
                "CONTEXT_DEPENDENT_SHAPE_REPRESENTATION" => {
                    if let (Some(rel), Some(pds)) = (p.first().and_then(|s| one(s)), p.get(1).and_then(|s| one(s))) {
                        usage.push((rel, pds));
                    }
                }
                n if n.ends_with("REPRESENTATION") && !n.contains("RELATIONSHIP") && n != "DEFINITIONAL_REPRESENTATION" => {
                    if let Some(list) = p.get(1) {
                        items.insert(id, refs(list));
                    }
                }
                _ => {}
            }
        } else if recs.iter().any(|(n, _)| *n == "REPRESENTATION_RELATIONSHIP") {
            let rel = recs.iter().find(|(n, _)| *n == "REPRESENTATION_RELATIONSHIP").map(|(_, p)| params(p)).unwrap_or_default();
            let (Some(a), Some(b)) = (rel.get(2).and_then(|s| one(s)), rel.get(3).and_then(|s| one(s))) else { continue };
            let how = recs.iter().find(|(n, _)| *n == "REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION").and_then(|(_, p)| params(p).first().and_then(|s| one(s)));
            match how.and_then(|t| simple(t, "ITEM_DEFINED_TRANSFORMATION")) {
                Some(t) => {
                    if let (Some(i1), Some(i2)) = (t.get(2).and_then(|s| one(s)), t.get(3).and_then(|s| one(s))) {
                        links.push((id, a, b, i1, i2));
                    }
                }
                None if how.is_none() => joined.join(a, b),
                None => {}
            }
        }
    }
    // Make sure every representation has a group, even one joined to nothing.
    let group = |joined: &mut Joined, r: u64| joined.find(r);
    let mut group_items: HashMap<u64, HashSet<u64>> = HashMap::new();
    for (&rep, list) in &items {
        let g = group(&mut joined, rep);
        group_items.entry(g).or_default().extend(list.iter().copied());
    }

    // Which way round each link goes, where the product structure says.
    let mut flipped: HashSet<u64> = HashSet::new();
    let ends: HashMap<u64, (u64, u64)> = links.iter().map(|l| (l.0, (l.1, l.2))).collect();
    for (rel, pds) in usage {
        let Some(nauo) = simple(pds, "PRODUCT_DEFINITION_SHAPE").and_then(|q| q.get(2).and_then(|s| one(s))) else { continue };
        let Some(n) = simple(nauo, "NEXT_ASSEMBLY_USAGE_OCCURRENCE") else { continue };
        let parent = n.get(3).and_then(|s| one(s)).and_then(|d| shape_of.get(&d).copied());
        let child = n.get(4).and_then(|s| one(s)).and_then(|d| shape_of.get(&d).copied());
        if let Some(&(a, b)) = ends.get(&rel) {
            let (ga, gb) = (group(&mut joined, a), group(&mut joined, b));
            let p = parent.map(|r| group(&mut joined, r));
            let c = child.map(|r| group(&mut joined, r));
            if p == Some(ga) || c == Some(gb) {
                flipped.insert(rel);
            }
        }
    }

    // The links as parent → (child, placement).
    let mut children: HashMap<u64, Vec<(u64, Affine)>> = HashMap::new();
    let mut has_parent: HashSet<u64> = HashSet::new();
    let placement = |id: u64| axis(ents, id);
    for &(rel, a, b, i1, i2) in &links {
        // Unless it says otherwise, the first is the part and the second the assembly.
        let (child, parent) = if flipped.contains(&rel) { (b, a) } else { (a, b) };
        let (gc, gp) = (group(&mut joined, child), group(&mut joined, parent));
        if gc == gp {
            continue;
        }
        let in_child = |i| group_items.get(&gc).is_some_and(|s| s.contains(&i));
        let in_parent = |i| group_items.get(&gp).is_some_and(|s| s.contains(&i));
        // Only the part's: in the part and not the assembly. One placement can be in both.
        let only_child = |i| in_child(i) && !in_parent(i);
        let only_parent = |i| in_parent(i) && !in_child(i);
        // The placement in the part's coordinates goes to the one in the assembly's.
        let (from, to) = if only_child(i1) || only_parent(i2) {
            (i1, i2)
        } else if only_child(i2) || only_parent(i1) {
            (i2, i1)
        } else if child == a {
            (i1, i2)
        } else {
            (i2, i1)
        };
        let (Some(f), Some(t)) = (placement(from), placement(to)) else { continue };
        children.entry(gp).or_default().push((gc, mul(&t, &invert(&f))));
        has_parent.insert(gc);
    }
    // Copies placed with a mapped item, in the representation that holds it.
    let mut solids: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut groups: Vec<u64> = group_items.keys().copied().collect();
    groups.sort_unstable();
    for &g in &groups {
        let mut shells = Vec::new();
        let mut list: Vec<u64> = group_items[&g].iter().copied().collect();
        list.sort_unstable();
        for item in list {
            for (name, p) in record(item) {
                let p = params(p);
                match name {
                    "MANIFOLD_SOLID_BREP" | "FACETED_BREP" | "BREP_WITH_VOIDS" | "SHELL_BASED_SURFACE_MODEL" => {
                        // A hollow's shell is given turned inside out, as an oriented shell of
                        // the shell itself.
                        let inner = |s: u64| match record(s).first() {
                            Some(&(n, q)) if n.starts_with("ORIENTED_") => params(q).get(2).and_then(|r| one(r)).unwrap_or(s),
                            _ => s,
                        };
                        shells.extend(p.iter().skip(1).flat_map(|s| refs(s)).map(inner));
                    }
                    "CLOSED_SHELL" | "OPEN_SHELL" => shells.push(item),
                    "MAPPED_ITEM" => {
                        let map = p.get(1).and_then(|s| one(s)).and_then(|m| simple(m, "REPRESENTATION_MAP"));
                        let (Some(map), Some(to)) = (map, p.get(2).and_then(|s| one(s))) else { continue };
                        let (Some(from), Some(rep)) = (map.first().and_then(|s| one(s)), map.get(1).and_then(|s| one(s))) else { continue };
                        let (Some(f), Some(t)) = (placement(from), placement(to)) else { continue };
                        let gc = group(&mut joined, rep);
                        if gc != g {
                            children.entry(g).or_default().push((gc, mul(&t, &invert(&f))));
                            has_parent.insert(gc);
                        }
                    }
                    _ => {}
                }
            }
        }
        if !shells.is_empty() {
            solids.insert(g, shells);
        }
    }

    // What's drawn from the top: assemblies, and the shapes of products, that nothing places.
    // A representation of neither (one made for working out a part's weight, say, which
    // repeats its solid) isn't drawn on its own, unless the file names no products at all.
    let products: HashSet<u64> = shape_of.values().map(|&r| group(&mut joined, r)).collect();
    let top = |g: &u64| !has_parent.contains(g) && (products.is_empty() || products.contains(g) || children.contains_key(g));
    let mut placed = Vec::new();
    let mut steps = 0;
    for &g in groups.iter().filter(|g| top(g)) {
        walk(g, IDENTITY, &mut vec![], &solids, &children, &mut placed, &mut steps);
    }
    // Shells drawn somewhere; any others are drawn where they are.
    let covered = placed.iter().map(|p| p.0).collect();
    (placed, covered)
}

/// Place a group and everything in it. `path` is the groups it's inside: a damaged file can
/// have assemblies that hold each other, and one already on the way down isn't gone into
/// again. `steps` counts the groups visited, so even a huge web of them stops.
fn walk(g: u64, t: Affine, path: &mut Vec<u64>, solids: &HashMap<u64, Vec<u64>>, children: &HashMap<u64, Vec<(u64, Affine)>>, out: &mut Vec<(u64, Affine)>, steps: &mut usize) {
    *steps += 1;
    if *steps > MAX_PLACED {
        return;
    }
    for &s in solids.get(&g).into_iter().flatten() {
        if out.len() < MAX_PLACED {
            out.push((s, t));
        }
    }
    if path.len() < MAX_DEPTH && out.len() < MAX_PLACED {
        path.push(g);
        for (c, e) in children.get(&g).into_iter().flatten() {
            if !path.contains(c) {
                walk(*c, mul(&t, e), path, solids, children, out, steps);
            }
        }
        path.pop();
    }
}

/// An AXIS2_PLACEMENT_3D: where it is, its Z axis and its X axis.
fn axis(ents: &HashMap<u64, &str>, id: u64) -> Option<Affine> {
    let (name, p) = records(ents.get(&id)?).into_iter().next()?;
    if name != "AXIS2_PLACEMENT_3D" {
        return None;
    }
    let p = params(p);
    let numbers = |id: Option<u64>, name: &str| -> Option<[f64; 3]> {
        let (n, q) = records(ents.get(&id?)?).into_iter().next()?;
        if n != name {
            return None;
        }
        let v: Vec<f64> = params(params(q).get(1)?.trim_start_matches('(').trim_end_matches(')')).iter().filter_map(|s| s.parse().ok()).collect();
        let at = |i: usize| if i < v.len() { v[i] } else { 0.0 };
        (!v.is_empty()).then(|| [v[0], at(1), at(2)])
    };
    let origin = numbers(p.get(1).and_then(|s| one(s)), "CARTESIAN_POINT")?;
    let norm = |v: [f64; 3]| {
        let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        (l > 1e-12).then(|| v.map(|x| x / l))
    };
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let cross = |a: [f64; 3], b: [f64; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let z = numbers(p.get(2).and_then(|s| one(s)), "DIRECTION").and_then(norm).unwrap_or([0.0, 0.0, 1.0]);
    let want = numbers(p.get(3).and_then(|s| one(s)), "DIRECTION").unwrap_or([1.0, 0.0, 0.0]);
    // X is the asked-for direction made square to Z; failing that, any direction that is.
    let square = |v: [f64; 3]| norm(std::array::from_fn(|i| v[i] - dot(v, z) * z[i]));
    let x = square(want).or_else(|| square([1.0, 0.0, 0.0])).or_else(|| square([0.0, 1.0, 0.0]))?;
    let y = cross(z, x);
    Some(std::array::from_fn(|r| [x[r], y[r], z[r], origin[r]]))
}

// ---- Reading entities ----

/// Every entity, by number: what follows `#n=`.
fn entities(s: &str) -> HashMap<u64, &str> {
    let mut out = HashMap::new();
    let mut start = 0;
    let mut quoted = false;
    for (i, c) in s.bytes().enumerate() {
        if c == b'\'' {
            quoted = !quoted;
        } else if c == b';' && !quoted {
            if let Some((n, rhs)) = s[start..i].trim().strip_prefix('#').and_then(|e| e.split_once('=')) {
                if let Ok(n) = n.trim().parse() {
                    out.insert(n, rhs.trim());
                }
            }
            start = i + 1;
        }
    }
    out
}

/// Where the bracket opened at `open` closes, skipping quoted text.
fn close(s: &[u8], open: usize) -> Option<usize> {
    let (mut depth, mut quoted) = (0usize, false);
    for (i, &c) in s.iter().enumerate().skip(open) {
        match c {
            b'\'' => quoted = !quoted,
            b'(' if !quoted => depth += 1,
            b')' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// An entity's records, by name, with what's in their brackets: one for `NAME(…)`, several
/// for a complex entity, `(A(…)B(…))`.
fn records(rhs: &str) -> Vec<(&str, &str)> {
    let b = rhs.as_bytes();
    let (mut at, end) = if b.first() == Some(&b'(') { (1, close(b, 0).unwrap_or(b.len())) } else { (0, b.len()) };
    let mut out = Vec::new();
    while at < end {
        let Some(open) = rhs[at..end].find('(').map(|o| at + o) else { break };
        let Some(shut) = close(b, open) else { break };
        out.push((rhs[at..open].trim(), &rhs[open + 1..shut]));
        at = shut + 1;
    }
    out
}

/// The parameters inside a record's brackets, split at the commas between them.
fn params(s: &str) -> Vec<&str> {
    let (mut out, mut depth, mut quoted, mut start) = (Vec::new(), 0i32, false, 0);
    for (i, c) in s.bytes().enumerate() {
        match c {
            b'\'' => quoted = !quoted,
            b'(' if !quoted => depth += 1,
            b')' if !quoted => depth -= 1,
            b',' if !quoted && depth == 0 => {
                out.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    if !s.trim().is_empty() {
        out.push(s[start..].trim());
    }
    out
}

/// Every `#n` in some text, outside quotes.
fn refs(s: &str) -> Vec<u64> {
    let b = s.as_bytes();
    let (mut out, mut quoted, mut i) = (Vec::new(), false, 0);
    while i < b.len() {
        match b[i] {
            b'\'' => quoted = !quoted,
            b'#' if !quoted => {
                let digits = b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
                if let Ok(n) = s[i + 1..i + 1 + digits].parse() {
                    out.push(n);
                }
                i += digits;
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// A parameter that is a single `#n`.
fn one(s: &str) -> Option<u64> {
    s.trim().strip_prefix('#')?.parse().ok()
}

/// Representations that share coordinates, as groups.
#[derive(Default)]
struct Joined(HashMap<u64, u64>);

impl Joined {
    fn find(&mut self, r: u64) -> u64 {
        let mut root = r;
        while let Some(&up) = self.0.get(&root).filter(|&&up| up != root) {
            root = up;
        }
        // Point everything on the way straight at the root, so long chains stay quick.
        let mut at = r;
        while at != root {
            let up = self.0.insert(at, root).unwrap_or(root);
            at = up;
        }
        root
    }

    fn join(&mut self, a: u64, b: u64) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            self.0.insert(ra.max(rb), ra.min(rb));
        }
    }
}

/// What the parser needs: comments and white space (outside quoted text) taken out, and empty
/// lists, `()`, which some programs write (Fusion among them) and the parser doesn't take,
/// written as "unset" instead. The entities that hold them are ones View doesn't use.
fn tidy(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(s.len());
    let mut i = 0;
    let mut quoted = false;
    while i < b.len() {
        let c = b[i];
        if quoted {
            out.push(c);
            quoted = c != b'\'';
        } else if c == b'\'' {
            quoted = true;
            out.push(c);
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i = s[i + 2..].find("*/").map_or(b.len(), |e| i + 2 + e + 2);
            continue;
        } else if c.is_ascii_whitespace() {
            // One line per entity, so the parser's errors still point somewhere sensible.
            if c == b'\n' && out.last() == Some(&b';') {
                out.push(b'\n');
            }
        } else if c == b')' && out.last() == Some(&b'(') && out.len() >= 2 && matches!(out[out.len() - 2], b',' | b'(') {
            out.pop();
            out.push(b'$');
        } else {
            out.push(c);
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_default()
}

/// Millimetres per unit of length, from the file's unit entity: millimetres unless it says
/// metres, centimetres, inches or feet.
fn length_unit(s: &str) -> f32 {
    // The unit is a complex entity on one line, such as
    // `#7=(LENGTH_UNIT()NAMED_UNIT(*)SI_UNIT(.MILLI.,.METRE.));`.
    let Some(line) = s.lines().find(|l| l.contains("LENGTH_UNIT(") && (l.contains("SI_UNIT(") || l.contains("CONVERSION_BASED_UNIT("))) else { return 1.0 };
    if let Some(at) = line.find("CONVERSION_BASED_UNIT('") {
        let name = line[at + 23..].split('\'').next().unwrap_or("").to_ascii_uppercase();
        return match name.as_str() {
            "INCH" | "INCHES" => 25.4,
            "FOOT" | "FEET" => 304.8,
            _ => 1.0,
        };
    }
    let Some(at) = line.find("SI_UNIT(") else { return 1.0 };
    let prefix = line[at + 8..].split(',').next().unwrap_or("");
    match prefix {
        "$" => 1000.0,
        ".CENTI." => 10.0,
        ".DECI." => 100.0,
        ".MICRO." => 0.001,
        ".KILO." => 1_000_000.0,
        _ => 1.0, // .MILLI.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use truck_stepio::r#in::alias::{BSplineCurve, BoundedCurve, EuclideanSpace, InnerSpace, NurbsCurve, ParametricCurve, Point3, Vector4};

    #[test]
    fn tidies_what_the_parser_trips_on() {
        let s = "#1=A('a b', ( ) , /* note */ #2);\n#2=(LENGTH_UNIT()NAMED_UNIT(*)SI_UNIT($,.METRE.));";
        let t = tidy(s);
        assert_eq!(t, "#1=A('a b',$,#2);\n#2=(LENGTH_UNIT()NAMED_UNIT(*)SI_UNIT($,.METRE.));");
        assert_eq!(length_unit(&t), 1000.0);
    }

    #[test]
    fn reads_units() {
        assert_eq!(length_unit("#9=(LENGTH_UNIT()NAMED_UNIT(*)SI_UNIT(.MILLI.,.METRE.));"), 1.0);
        assert_eq!(length_unit("#9=(CONVERSION_BASED_UNIT('INCH',#8)LENGTH_UNIT()NAMED_UNIT(#7));"), 25.4);
        assert_eq!(length_unit("nothing"), 1.0);
    }

    /// A one-millimetre cube, as a part on its own.
    const CUBE: &str = include_str!("../tests/cube.step");

    fn bounds(t: &Triangles) -> ([f32; 3], [f32; 3]) {
        let mut lo = [f32::MAX; 3];
        let mut hi = [f32::MIN; 3];
        for c in &t.corners {
            for i in 0..3 {
                lo[i] = lo[i].min(c[i]);
                hi[i] = hi[i].max(c[i]);
            }
        }
        (lo, hi)
    }

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() < 1e-4)
    }

    /// The cube part as an assembly would hold it, and an assembly with `extra` in it.
    fn assembly(extra: &str) -> String {
        let parts = "#2000=SHAPE_REPRESENTATION('part',(#2001),#11);\n\
            #2001=AXIS2_PLACEMENT_3D('',#2002,#2003,#2004);\n\
            #2002=CARTESIAN_POINT('',(0.,0.,0.));\n#2003=DIRECTION('',(0.,0.,1.));\n#2004=DIRECTION('',(1.,0.,0.));\n\
            #2005=SHAPE_REPRESENTATION_RELATIONSHIP('','',#2000,#10);\n\
            #2010=SHAPE_REPRESENTATION('assembly',(#2011,#2012,#2013),#11);\n\
            #2011=AXIS2_PLACEMENT_3D('',#2002,#2003,#2004);\n\
            #2012=AXIS2_PLACEMENT_3D('',#2014,#2003,#2004);\n#2014=CARTESIAN_POINT('',(10.,0.,0.));\n\
            #2013=AXIS2_PLACEMENT_3D('',#2015,#2003,#2016);\n#2015=CARTESIAN_POINT('',(0.,20.,0.));\n#2016=DIRECTION('',(0.,1.,0.));\n";
        let at = CUBE.rfind("ENDSEC;").unwrap();
        format!("{}{parts}{extra}{}", &CUBE[..at], &CUBE[at..])
    }

    #[test]
    fn a_part_on_its_own_stays_where_it_is() {
        let t = read(CUBE.as_bytes(), 1_000_000).unwrap();
        assert_eq!(t.corners.len(), 12 * 3);
        assert_eq!(bounds(&t), ([0.0; 3], [1.0; 3]));
    }

    #[test]
    fn an_assembly_places_each_copy_of_a_part() {
        // Two copies: one moved along X, one turned a quarter about Z and moved along Y. The
        // second link names its placements the other way round, as some programs write them.
        let links = "#2020=(REPRESENTATION_RELATIONSHIP('','',#2000,#2010)REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION(#2021)SHAPE_REPRESENTATION_RELATIONSHIP());\n\
            #2021=ITEM_DEFINED_TRANSFORMATION('','',#2001,#2012);\n\
            #2030=(REPRESENTATION_RELATIONSHIP('','',#2000,#2010)REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION(#2031)SHAPE_REPRESENTATION_RELATIONSHIP());\n\
            #2031=ITEM_DEFINED_TRANSFORMATION('','',#2013,#2001);\n";
        let t = read(assembly(links).as_bytes(), 1_000_000).unwrap();
        assert_eq!(t.corners.len(), 2 * 12 * 3, "each copy once, and none left at the part's own place");
        let (lo, hi) = bounds(&t);
        assert!(near(lo, [-1.0, 0.0, 0.0]) && near(hi, [11.0, 21.0, 1.0]), "{lo:?} {hi:?}");
        // Nothing at the part's own place, between the two copies.
        assert!(t.corners.iter().all(|c| c[0] >= 9.99 || c[1] >= 19.99));
    }

    #[test]
    fn normals_turn_with_each_copy() {
        let links = "#2020=(REPRESENTATION_RELATIONSHIP('','',#2000,#2010)REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION(#2021)SHAPE_REPRESENTATION_RELATIONSHIP());\n\
            #2021=ITEM_DEFINED_TRANSFORMATION('','',#2001,#2012);\n\
            #2030=(REPRESENTATION_RELATIONSHIP('','',#2000,#2010)REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION(#2031)SHAPE_REPRESENTATION_RELATIONSHIP());\n\
            #2031=ITEM_DEFINED_TRANSFORMATION('','',#2013,#2001);\n";
        let t = read(assembly(links).as_bytes(), 1_000_000).unwrap();
        assert_eq!(t.normals.len(), t.corners.len());
        for (c, n) in t.corners.chunks_exact(3).zip(t.normals.chunks_exact(3)) {
            let f = |p: [f32; 3]| p.map(f64::from);
            let (a, b, d) = (f(c[0]), f(c[1]), f(c[2]));
            let face = unit(cross(sub(b, a), sub(d, a))).unwrap();
            // Each copy's middle: the one moved along X, or the one turned and moved along Y.
            let middle = if a[0] > 5.0 { [10.5, 0.5, 0.5] } else { [-0.5, 20.5, 0.5] };
            let out = sub([(a[0] + b[0] + d[0]) / 3.0, (a[1] + b[1] + d[1]) / 3.0, (a[2] + b[2] + d[2]) / 3.0], middle);
            for n in n {
                let n = f(*n);
                assert!((dot(n, n) - 1.0).abs() < 1e-5, "one long: {n:?}");
                // A cube's sides are flat, so the surface's normal is the triangle's, and out.
                assert!(dot(n, face) > 0.999, "{n:?} against {face:?}");
                assert!(dot(n, out) > 0.0, "{n:?} points in");
            }
        }
    }

    #[test]
    fn unclamped_curves_are_cut_back_to_where_theyre_defined() {
        // A whole circle as Open CASCADE writes it: three arcs, its knots running a third of a
        // turn past each end. At its first knot it's nowhere at all, and cutting it into lines
        // from there never finished (Open CASCADE's own sample linkrods.step).
        let r = 0.270284707521;
        let third = 2.0 * std::f64::consts::PI / 3.0;
        let knots = KnotVec::from(vec![-third, 0.0, 0.0, third, third, 2.0 * third, 2.0 * third, 3.0 * third, 3.0 * third, 4.0 * third]);
        let points: Vec<Vector4> = (0..7)
            .map(|i| {
                let (angle, w) = (i as f64 * third / 2.0, if i % 2 == 0 { 1.0 } else { 0.5 });
                let reach = if i % 2 == 0 { r } else { 2.0 * r };
                Vector4::new(reach * angle.cos() * w, reach * angle.sin() * w, 0.0, w)
            })
            .collect();
        let circle = Curve3D::NurbsCurve(NurbsCurve::new(BSplineCurve::new(knots, points)));
        let off = |c: &Curve3D, t: f64| (c.subs(t).to_vec().magnitude() - r).abs();
        assert!(!off(&circle, circle.range_tuple().0).is_finite());
        let mut curve = circle.clone();
        assert!(clamp(&mut curve));
        let (a, b) = curve.range_tuple();
        assert!(a.abs() < 1e-9 && (b - 3.0 * third).abs() < 1e-9, "{a} {b}");
        for i in 0..=100 {
            assert!(off(&curve, a + (b - a) * i as f64 / 100.0) < 1e-9);
        }
        // Each half of the circle, written as the whole circle and the half's corners, runs
        // just between them.
        let (right, left) = (Point3::new(r, 0.0, 0.0), Point3::new(-r, 0.0, 0.0));
        for (from, to, start) in [(right, left, 0.0), (left, right, 1.5 * third)] {
            let mut half = circle.clone();
            clamp(&mut half);
            fit(&mut half, from, to);
            let (a, b) = half.range_tuple();
            assert!((a - start).abs() < 1e-6 && (b - a - 1.5 * third).abs() < 1e-6, "{a} {b}");
            assert!(half.subs(a).distance(from) < 1e-9 && half.subs(b).distance(to) < 1e-9);
        }
        // A clamped curve is left as it is.
        let line = BSplineCurve::new(KnotVec::bezier_knot(1), vec![Point3::new(0.0, 0.0, 0.0), Point3::new(1.0, 0.0, 0.0)]);
        let mut same = Curve3D::BSplineCurve(line.clone());
        clamp(&mut same);
        assert_eq!(same, Curve3D::BSplineCurve(line));
    }

    /// A link placing representation `child` in `parent`, numbered `n` (and `n + 1`).
    fn link(n: u32, child: u32, parent: u32, from: u32, to: u32) -> String {
        format!("#{n}=(REPRESENTATION_RELATIONSHIP('','',#{child},#{parent})REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION(#{})SHAPE_REPRESENTATION_RELATIONSHIP());
#{}=ITEM_DEFINED_TRANSFORMATION('','',#{from},#{to});
", n + 1, n + 1)
    }

    #[test]
    fn a_placement_in_both_still_goes_the_right_way() {
        // The part's own placement is listed in the assembly too, as some programs do.
        let links = String::from("#2050=SHAPE_REPRESENTATION('assembly',(#2001,#2013),#11);
") + &link(2051, 2000, 2050, 2013, 2001);
        let (lo, hi) = bounds(&read(assembly(&links).as_bytes(), 1_000_000).unwrap());
        assert!(near(lo, [-1.0, 20.0, 0.0]) && near(hi, [0.0, 21.0, 1.0]), "{lo:?} {hi:?}");
    }

    #[test]
    fn assemblies_that_hold_each_other_still_finish() {
        // Two assemblies each holding the other twice, which would be 2^32 paths, with the cube
        // in the first, 10 along X. The top holds that loop and, beside it, the cube turned
        // and 20 along Y: both copies must be drawn, each where it's placed.
        let mut links = String::from("#2060=SHAPE_REPRESENTATION('a',(#2011),#11);
#2061=SHAPE_REPRESENTATION('b',(#2011),#11);
#2072=SHAPE_REPRESENTATION('top',(#2011,#2013),#11);
");
        for (n, child, parent) in [(2062, 2060, 2061), (2064, 2060, 2061), (2066, 2061, 2060), (2068, 2061, 2060), (2074, 2060, 2072)] {
            links += &link(n, child, parent, 2011, 2011);
        }
        links += &link(2070, 2000, 2060, 2001, 2012);
        links += &link(2076, 2000, 2072, 2001, 2013);
        let start = std::time::Instant::now();
        let t = read(assembly(&links).as_bytes(), 1_000_000).unwrap();
        assert!(start.elapsed().as_secs() < 10);
        assert_eq!(t.corners.len(), 2 * 12 * 3);
        let (lo, hi) = bounds(&t);
        assert!(near(lo, [-1.0, 0.0, 0.0]) && near(hi, [11.0, 21.0, 1.0]), "{lo:?} {hi:?}");
    }

    #[test]
    fn mapped_items_place_copies_too() {
        let mapped = "#2040=SHAPE_REPRESENTATION('assembly',(#2011,#2041),#11);\n\
            #2041=MAPPED_ITEM('',#2042,#2012);\n#2042=REPRESENTATION_MAP(#2001,#2000);\n";
        let t = read(assembly(mapped).as_bytes(), 1_000_000).unwrap();
        // The assembly from the other test is still in the file but places nothing: only the
        // mapped copy, at 10 along X.
        let (lo, hi) = bounds(&t);
        assert!(near(lo, [10.0, 0.0, 0.0]) && near(hi, [11.0, 1.0, 1.0]), "{lo:?} {hi:?}");
        assert_eq!(t.corners.len(), 12 * 3);
    }

    #[test]
    fn parts_read_side_by_side_come_out_the_same() {
        // A 3 m shed: a floor, a door, and walls, gables and roof sheets each placed twice.
        let shed = include_str!("../tests/shed.step");
        let clean = tidy(shed);
        let ents = entities(&clean);
        let split = apart(&clean, &ents).unwrap();
        let mut ids: Vec<u64> = split.iter().flat_map(|g| g.0.iter().copied()).collect();
        ids.sort_unstable();
        let whole = Table::from_step(&clean).unwrap();
        let mut all: Vec<u64> = whole.shell.keys().copied().collect();
        all.sort_unstable();
        assert_eq!(ids, all, "every shell goes to exactly one group");
        for (ids, text) in &split {
            let table = Table::from_step(text).unwrap();
            for id in ids {
                assert!(table.to_compressed_shell(&table.shell[id]).is_ok());
            }
        }
        let t = read(shed.as_bytes(), 1_000_000).unwrap();
        assert_eq!(t.corners.len(), 104 * 3);
        let (lo, hi) = bounds(&t);
        assert!((lo[0] + 100.0).abs() < 0.01 && (hi[0] - 3100.0).abs() < 0.01 && lo[2].abs() < 0.01 && (hi[2] - 2758.55).abs() < 0.1, "{lo:?} {hi:?}");
    }
}
