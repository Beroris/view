//! Times reading 3D models the way the preview does: `cargo run --release -p view-core --example
//! modelbench -- <files>`. Each file is read whole, into triangles, best of three. The
//! fingerprint of the triangles' corners shows whether a change to the readers changed them.

use std::time::Instant;
use view_core::mesh;

fn main() {
    for arg in std::env::args().skip(1) {
        let path = std::path::Path::new(&arg);
        let mut best = f64::MAX;
        let mut result = None;
        for _ in 0..3 {
            let t = Instant::now();
            let m = mesh::read_path(path);
            best = best.min(t.elapsed().as_secs_f64() * 1000.0);
            result = Some(m);
        }
        let name = path.file_name().map_or(arg.clone(), |n| n.to_string_lossy().into_owned());
        match result {
            Some(Ok(m)) => {
                // FNV-1a over each triangle's corners' bits, added up so the order the
                // triangles come in doesn't count: an assembly's parts can come in any order.
                let fnv = |t: &[[f32; 3]]| t.iter().flatten().fold(0xcbf2_9ce4_8422_2325u64, |h, v| (h ^ v.to_bits() as u64).wrapping_mul(0x100_0000_01b3));
                let print = m.corners.chunks_exact(3).fold(0u64, |s, t| s.wrapping_add(fnv(t)));
                // The surface's area, which a face left out or bent out of shape would change.
                let area: f64 = m
                    .corners
                    .chunks_exact(3)
                    .map(|t| {
                        let [a, b, c] = [t[0], t[1], t[2]].map(|p| p.map(f64::from));
                        let (e, f) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
                        let n = [e[1] * f[2] - e[2] * f[1], e[2] * f[0] - e[0] * f[2], e[0] * f[1] - e[1] * f[0]];
                        (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt() / 2.0
                    })
                    .sum();
                println!("{name}\t{} triangles\t{best:.0} ms\t{print:016x}\tarea {area:.4}", m.triangles());
            }
            Some(Err(e)) => println!("{name}\tERROR {e}"),
            None => {}
        }
    }
}
