use converter_core::formats::csv::{CsvExporter, CsvImporter};
use converter_core::formats::ply::{PlyBinaryExporter, PlyCompressedExporter, PlyImporter};
use converter_core::formats::splat::{SplatExporter, SplatImporter};
use converter_core::formats::spz::{SpzImporter, SpzV2Exporter};
use converter_core::record::{ROTATION, SH_REST, SplatBlock, sh_rest_len, splat_floats};
use converter_core::scratch::{FileScratch, MemScratch, ScratchBuffer};
use converter_core::store::SplatStore;
use converter_core::{Exporter, Importer, StreamExporter, StreamImporter};
use std::fs::File;
use std::io::BufReader;

/// Deterministic pseudo-random in [0,1).
fn rnd(seed: &mut u64) -> f32 {
  *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
  ((*seed >> 40) as f32) / (1u64 << 24) as f32
}

/// A realistic scene: well separated positions (grid + jitter), normalised rotations, SH in [-0.9, 0.9].
fn scene(degree: u32, n: usize) -> SplatStore<MemScratch> {
  let mut seed = 42u64;
  let mut st = SplatStore::new(MemScratch::new(), degree);
  for i in 0..n {
    let mut s = vec![0f32; splat_floats(degree)];
    s[0] = (i % 10) as f32 * 2.0 + rnd(&mut seed) * 0.5;
    s[1] = ((i / 10) % 10) as f32 * 2.0 + rnd(&mut seed) * 0.5;
    s[2] = (i / 100) as f32 * 2.0 + rnd(&mut seed) * 0.5;
    (3..6).for_each(|k| s[k] = -5.0 + rnd(&mut seed) * 4.0); // log scale
    let q: Vec<f32> = (0..4).map(|_| rnd(&mut seed) * 2.0 - 1.0).collect();
    let l = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    let q: Vec<f32> = q.iter().map(|v| v / l * if q[0] < 0.0 { -1.0 } else { 1.0 }).collect();
    s[ROTATION..ROTATION + 4].copy_from_slice(&q);
    s[10] = rnd(&mut seed) * 6.0 - 3.0; // opacity logit
    (11..14).for_each(|k| s[k] = rnd(&mut seed) * 2.0 - 0.5); // dc
    for k in 0..sh_rest_len(degree) {
      s[SH_REST + k] = rnd(&mut seed) * 1.8 - 0.9;
    }
    st.append(&s).unwrap();
  }
  st
}

fn floats<S: ScratchBuffer>(st: &SplatStore<S>) -> Vec<f32> {
  let mut v = Vec::new();
  st.for_each_chunk(500, |b| Ok(v.extend_from_slice(b.as_floats()))).unwrap();
  v
}

fn max_diff(a: &[f32], b: &[f32]) -> f32 {
  assert_eq!(a.len(), b.len());
  a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
}

/// Compare per splat, matching by nearest position (order may change, e.g. Morton sort).
/// Returns the worst abs difference over all fields. Rotations compare up to sign (q == -q).
/// Panics with a per-field breakdown if the worst difference exceeds `tol`.
fn assert_close_unordered<S: ScratchBuffer, T: ScratchBuffer>(orig: &SplatStore<S>, got: &SplatStore<T>, tol: f32, what: &str) {
  assert_eq!(orig.len(), got.len());
  let (mut o, mut g) = (SplatBlock::new(orig.sh_degree()), SplatBlock::new(got.sh_degree()));
  orig.read_range(0, orig.len() as usize, &mut o).unwrap();
  got.read_range(0, got.len() as usize, &mut g).unwrap();
  let common = sh_rest_len(orig.sh_degree().min(got.sh_degree()));
  // position, scale, rotation, opacity, dc, sh
  let mut worst = [0f32; 6];
  for a in o.iter() {
    let pa = a.position();
    let b = g
      .iter()
      .min_by(|x, y| {
        let d = |p: [f32; 3]| (0..3).map(|i| (p[i] - pa[i]).powi(2)).sum::<f32>();
        d(x.position()).partial_cmp(&d(y.position())).unwrap()
      })
      .unwrap();
    let mut w = |i: usize, v: f32| worst[i] = worst[i].max(v);
    w(0, max_diff(&a.position(), &b.position()));
    w(1, max_diff(&a.scale(), &b.scale()));
    let (ra, rb) = (a.rotation(), b.rotation());
    w(2, max_diff(&ra, &rb).min(max_diff(&ra, &rb.map(|v| -v))));
    w(3, (a.opacity() - b.opacity()).abs());
    w(4, max_diff(&a.sh_dc(), &b.sh_dc()));
    w(5, max_diff(&a.sh_rest()[..common], &b.sh_rest()[..common]));
  }
  let names = ["position", "scale", "rotation", "opacity", "dc", "sh_rest"];
  for (n, v) in names.iter().zip(worst) {
    assert!(v < tol, "{what}: worst {n} diff {v} (all: {worst:?})");
  }
}

#[test]
fn csv_roundtrip_is_exact_for_any_degree() {
  for d in [0u32, 1, 2, 3, 4, 6] {
    let src = scene(d, 1500);
    let mut bytes = Vec::new();
    CsvExporter::export_splats(&src, &mut bytes).unwrap();
    let dst = CsvImporter::import_splats(&bytes[..], MemScratch::new()).unwrap();
    assert_eq!(dst.sh_degree(), d);
    assert_eq!(floats(&dst), floats(&src), "degree {d}");
  }
}

#[test]
fn csv_columns_matched_by_name_in_any_order() {
  let csv = "opacity,rot_3,y,x,z,scale_0\n1.5,0.5,2,1,3,-1\n";
  let st = CsvImporter::import_splats(csv.as_bytes(), MemScratch::new()).unwrap();
  let mut b = SplatBlock::new(0);
  st.get(0, &mut b).unwrap();
  let s = b.get(0);
  assert_eq!(s.position(), [1.0, 2.0, 3.0]);
  assert_eq!((s.opacity(), s.rotation(), s.scale()), (1.5, [1.0, 0.0, 0.0, 0.5], [-1.0, 0.0, 0.0]));
  assert!(CsvImporter::import_splats("a,b\n1,2\n".as_bytes(), MemScratch::new()).is_err());
  assert!(CsvImporter::import_splats("x,y\n1,oops\n".as_bytes(), MemScratch::new()).is_err());
}

#[test]
fn splat_roundtrip_within_quantisation() {
  let src = scene(0, 800);
  let mut bytes = Vec::new();
  SplatExporter::export_splats(&src, &mut bytes).unwrap();
  assert_eq!(bytes.len(), 800 * 32);
  let dst = SplatImporter::import_splats(&bytes[..], FileScratch::temp().unwrap()).unwrap();
  assert_eq!((dst.sh_degree(), dst.len()), (0, 800));
  assert!(max_diff(&floats(&src), &floats(&dst)) < 0.15);
  // odd size is an error
  assert!(SplatImporter::import_splats(&bytes[..bytes.len() - 1], MemScratch::new()).is_err());
}

#[test]
fn spz_roundtrip_all_supported_degrees() {
  for d in [0u32, 1, 2, 3] {
    let src = scene(d, 600);
    let mut bytes = Vec::new();
    SpzV2Exporter::export_splats(&src, &mut bytes).unwrap();
    let dst = SpzImporter::import_splats(&bytes[..], MemScratch::new()).unwrap();
    assert_eq!((dst.sh_degree(), dst.len()), (d, 600));
    // positions are tight; everything else is 8-bit quantised
    let (a, b) = (floats(&src), floats(&dst));
    assert!(max_diff(&a, &b) < 0.3, "degree {d}: {}", max_diff(&a, &b));
  }
}

#[test]
fn spz_truncates_to_degree_3() {
  let src = scene(5, 100);
  let mut bytes = Vec::new();
  SpzV2Exporter::export_splats(&src, &mut bytes).unwrap();
  let dst = SpzImporter::import_splats(&bytes[..], MemScratch::new()).unwrap();
  assert_eq!(dst.sh_degree(), 3);
}

#[test]
fn spz_errors() {
  assert!(SpzImporter::import_splats(&b"not gzip"[..], MemScratch::new()).is_err());
  let src = scene(2, 50);
  let mut bytes = Vec::new();
  SpzV2Exporter::export_splats(&src, &mut bytes).unwrap();
  bytes.truncate(bytes.len() / 2);
  assert!(SpzImporter::import_splats(&bytes[..], MemScratch::new()).is_err());
}

#[test]
fn compressed_ply_roundtrip_all_degrees() {
  for d in [0u32, 1, 2, 3, 5] {
    let src = scene(d, 700); // 3 chunks, last one partial
    let mut bytes = Vec::new();
    PlyCompressedExporter::export_splats(&src, &mut bytes).unwrap();
    let dst = PlyImporter::import_splats(&bytes[..], MemScratch::new()).unwrap();
    assert_eq!((dst.sh_degree(), dst.len()), (d, 700), "degree {d}");
    assert_close_unordered(&src, &dst, 0.45, &format!("degree {d}"));
  }
}

#[test]
fn compressed_ply_without_sh_and_empty() {
  // all-zero SH -> no sh element -> degree 0 on re-import
  let mut st = SplatStore::new(MemScratch::new(), 3);
  for i in 0..10 {
    let mut s = vec![0f32; splat_floats(3)];
    s[0] = i as f32;
    s[ROTATION] = 1.0;
    st.append(&s).unwrap();
  }
  let mut bytes = Vec::new();
  PlyCompressedExporter::export_splats(&st, &mut bytes).unwrap();
  assert!(!String::from_utf8_lossy(&bytes[..600]).contains("element sh"));
  assert_eq!(PlyImporter::import_splats(&bytes[..], MemScratch::new()).unwrap().sh_degree(), 0);

  let empty = SplatStore::new(MemScratch::new(), 0);
  let mut bytes = Vec::new();
  PlyCompressedExporter::export_splats(&empty, &mut bytes).unwrap();
  assert_eq!(PlyImporter::import_splats(&bytes[..], MemScratch::new()).unwrap().len(), 0);
}

#[test]
fn compressed_ply_with_file_scratch() {
  let src = scene(3, 1200);
  let mut bytes = Vec::new();
  PlyCompressedExporter::export_splats(&src, &mut bytes).unwrap();
  let a = PlyImporter::import_splats(&bytes[..], MemScratch::new()).unwrap();
  let b = PlyImporter::import_splats(&bytes[..], FileScratch::temp().unwrap()).unwrap();
  assert_eq!(floats(&a), floats(&b));
}

#[test]
fn cross_format_chain_keeps_degree_and_count() {
  let src = scene(2, 400);
  let mut csv = Vec::new();
  CsvExporter::export_splats(&src, &mut csv).unwrap();
  let a = CsvImporter::import_splats(&csv[..], MemScratch::new()).unwrap();
  let mut spz = Vec::new();
  SpzV2Exporter::export_splats(&a, &mut spz).unwrap();
  let b = SpzImporter::import_splats(&spz[..], MemScratch::new()).unwrap();
  let mut ply = Vec::new();
  PlyCompressedExporter::export_splats(&b, &mut ply).unwrap();
  let c = PlyImporter::import_splats(&ply[..], MemScratch::new()).unwrap();
  assert_eq!((c.sh_degree(), c.len()), (2, 400));
  assert_close_unordered(&src, &c, 0.6, "cross-format chain");
}

// ---- golden tests against the old (Scene based) implementations on the real test files ----

fn open(name: &str) -> BufReader<File> {
  BufReader::new(File::open(format!("./test_data/{name}")).unwrap())
}

/// Old rest layout is channel-major (and degree 3 padded); new is coefficient-major.
fn assert_same_as_scene<S: ScratchBuffer>(st: &SplatStore<S>, sc: &converter_core::Scene) {
  assert_eq!(st.len() as usize, sc.splats.len());
  let per = sh_rest_len(st.sh_degree()) / 3;
  let mut i = 0;
  st.for_each_chunk(4096, |b| {
    for s in b.iter() {
      let o = &sc.splats[i];
      assert_eq!(s.position(), o.position, "position {i}");
      assert_eq!(s.scale(), o.scale, "scale {i}");
      assert_eq!(s.rotation(), o.rotation, "rotation {i}");
      assert_eq!(s.opacity(), o.opacity, "opacity {i}");
      assert_eq!(s.sh_dc(), o.spherical_harmonics_dc, "dc {i}");
      let opc = o.spherical_harmonics_rest.len() / 3;
      for c in 0..3 {
        for k in 0..opc {
          let new = if k < per { s.sh_rest()[k * 3 + c] } else { 0.0 };
          assert_eq!(new, o.spherical_harmonics_rest[c * opc + k], "sh {i} c{c} k{k}");
        }
      }
      i += 1;
    }
    Ok(())
  })
  .unwrap();
}

#[test]
fn golden_splat_import() {
  let old = SplatImporter::import(&mut open("baby_yoda.splat")).unwrap();
  let new = SplatImporter::import_splats(open("baby_yoda.splat"), MemScratch::new()).unwrap();
  assert_same_as_scene(&new, &old);
}

#[test]
fn golden_spz_import() {
  let old = SpzImporter::import(&mut open("hornedlizard.spz")).unwrap();
  let new = SpzImporter::import_splats(open("hornedlizard.spz"), MemScratch::new()).unwrap();
  assert_same_as_scene(&new, &old);
}

#[test]
fn golden_csv_import() {
  let old = CsvImporter::import(&mut open("baby_yoda.csv")).unwrap();
  let new = CsvImporter::import_splats(open("baby_yoda.csv"), MemScratch::new()).unwrap();
  assert_same_as_scene(&new, &old);
}

#[test]
fn golden_exporters_are_byte_identical() {
  // baby_yoda.splat has no SH: old (degree-3 padded with zeros) and new compressed output match.
  let old = SplatImporter::import(&mut open("baby_yoda.splat")).unwrap();
  let new = SplatImporter::import_splats(open("baby_yoda.splat"), MemScratch::new()).unwrap();
  let (mut a, mut b) = (Vec::new(), Vec::new());
  converter_core::formats::ply::PlyCompressedExporter::export(&old, &mut a).unwrap();
  PlyCompressedExporter::export_splats(&new, &mut b).unwrap();
  assert!(a == b, "compressed PLY output differs ({} vs {} bytes)", a.len(), b.len());

  // hornedlizard.spz is degree 3: binary PLY must match the old exporter exactly.
  let old = SpzImporter::import(&mut open("hornedlizard.spz")).unwrap();
  let new = SpzImporter::import_splats(open("hornedlizard.spz"), MemScratch::new()).unwrap();
  let (mut a, mut b) = (Vec::new(), Vec::new());
  PlyBinaryExporter::export(&old, &mut a).unwrap();
  PlyBinaryExporter::export_splats(&new, &mut b).unwrap();
  assert!(a == b, "binary PLY output differs ({} vs {} bytes)", a.len(), b.len());
}
