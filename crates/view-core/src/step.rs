//! STEP (ISO 10303-21), the file CAD programs swap parts in: Fusion, SolidWorks, Onshape,
//! FreeCAD, Inventor and the rest. Unlike a mesh, a STEP file describes exact surfaces
//! (planes, cylinders, B-splines) bounded by edges, so it's turned into triangles here, with
//! the truck CAD kernel, finely enough that curves look smooth at the size it's shown.

use truck_meshalgo::prelude::*;
use truck_stepio::r#in::Table;

/// The corners of the triangles (three per triangle) and how many millimetres one unit of
/// them is.
pub struct Triangles {
    pub corners: Vec<[f32; 3]>,
    pub mm_per_unit: f32,
}

/// Read a STEP file's shapes as triangles, up to `max` of them.
pub fn read(data: &[u8], max: usize) -> Result<Triangles, String> {
    let text = String::from_utf8_lossy(data);
    if !text.trim_start().starts_with("ISO-10303-21") {
        return Err("This isn't a STEP file View can read.".into());
    }
    let clean = tidy(&text);
    let table = Table::from_step(&clean).ok_or("View couldn't read this STEP file.")?;
    let shells: Vec<_> = table.shell.values().filter_map(|s| table.to_compressed_shell(s).ok()).collect();
    if shells.is_empty() {
        return Err("There's no solid shape in this STEP file to show.".into());
    }
    // How finely to cut curves: a small share of the part's size, whatever its units.
    let mut lo = [f64::MAX; 3];
    let mut hi = [f64::MIN; 3];
    for s in &shells {
        for p in &s.vertices {
            for i in 0..3 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
    }
    let diagonal = (0..3).map(|i| (hi[i] - lo[i]).max(0.0).powi(2)).sum::<f64>().sqrt();
    let tolerance = if diagonal.is_finite() && diagonal > 0.0 { diagonal / 20000.0 } else { 0.01 };

    let mut corners = Vec::new();
    'shells: for s in shells {
        let poly = s.robust_triangulation(tolerance).to_polygon();
        let pos = poly.positions();
        for t in poly.faces().triangle_iter() {
            if corners.len() >= max * 3 {
                break 'shells;
            }
            for v in t {
                let p = pos[v.pos];
                corners.push([p[0] as f32, p[1] as f32, p[2] as f32]);
            }
        }
    }
    Ok(Triangles { corners, mm_per_unit: length_unit(&clean) })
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
}
