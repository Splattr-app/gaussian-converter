//! SOG v2 and v3: round trips, the folder form, and hostile bundles.

use converter_core::fileset::{FileSink, MemFiles, ZipSink};
use converter_core::formats::sog::Effort;
use converter_core::formats::sog::export::{SogOptions, export_sog};
use converter_core::formats::sog::import::import_sog;
use converter_core::scratch::MemScratch;
use converter_core::*;
use std::fs;

fn rnd(seed: &mut u64) -> f32 {
  *seed = seed
    .wrapping_mul(6364136223846793005)
    .wrapping_add(1442695040888963407);
  ((*seed >> 40) as f32) / (1u64 << 24) as f32
}

/// `n` random splats of the given SH degree, exported to PLY and imported (so it is a SplatScene).
fn synthetic(n: usize, degree: u32) -> SplatScene {
  let mut seed = 11u64;
  let mut st = converter_core::store::SplatStore::new(MemScratch::new(), degree);
  for i in 0..n {
    let mut s = vec![0f32; converter_core::record::splat_floats(degree)];
    // positions sit on an integer lattice so splats can be paired up after reordering
    s[0] = (i % 20) as f32;
    s[1] = ((i / 20) % 20) as f32;
    s[2] = (i / 400) as f32;
    for k in 0..3 {
      s[3 + k] = -6.0 + rnd(&mut seed) * 4.0;
      s[11 + k] = rnd(&mut seed) * 2.0 - 0.5;
    }
    let q: Vec<f32> = (0..4).map(|_| rnd(&mut seed) * 2.0 - 1.0).collect();
    let l = q.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-3);
    (0..4).for_each(|k| s[6 + k] = q[k] / l);
    s[10] = rnd(&mut seed) * 8.0 - 4.0;
    // Real scenes reuse a few dozen "materials"; uniform noise would defeat any palette.
    let mut base = (i % 40) as u64 * 7919 + 3;
    for k in 0..converter_core::record::sh_rest_len(degree) {
      s[14 + k] = (rnd(&mut base) - 0.5) * 0.8 + (rnd(&mut seed) - 0.5) * 0.02;
    }
    st.append(&s).unwrap();
  }
  let mut ply = Vec::new();
  <converter_core::formats::ply::PlyBinaryExporter as converter_core::StreamExporter>::export_splats(&st, &mut ply).unwrap();
  import(&ply[..], Format::Ply, None).unwrap()
}

fn lizard() -> SplatScene {
  let bytes = fs::read("test_data/lizard20k_ref_v4.spz").unwrap();
  import(&bytes[..], Format::Spz, None).unwrap()
}

fn rows(scene: &SplatScene) -> Vec<Vec<f32>> {
  let mut out = Vec::new();
  scene
    .store()
    .for_each_chunk(1024, |b| {
      out.extend(
        b.as_floats()
          .chunks_exact(b.as_floats().len() / b.len())
          .map(<[f32]>::to_vec),
      );
      Ok(())
    })
    .unwrap();
  out
}

fn angle(a: &[f32], b: &[f32]) -> f64 {
  let (na, nb) = (
    a.iter().map(|v| (*v as f64).powi(2)).sum::<f64>().sqrt(),
    b.iter().map(|v| (*v as f64).powi(2)).sum::<f64>().sqrt(),
  );
  let d: f64 = a
    .iter()
    .zip(b)
    .map(|(x, y)| *x as f64 * *y as f64)
    .sum::<f64>()
    / (na * nb);
  2.0 * d.abs().min(1.0).acos()
}

#[test]
fn round_trip_is_close_for_both_versions() {
  let src = synthetic(6000, 3);
  let a = rows(&src);
  // Morton order reorders the splats: pair them up by their lattice position.
  let key = |r: &Vec<f32>| {
    (
      r[0].round() as i32,
      r[1].round() as i32,
      r[2].round() as i32,
    )
  };
  let by_key: std::collections::HashMap<_, _> = a.iter().map(|r| (key(r), r)).collect();
  for f in [Format::SogV2, Format::SogV3] {
    let mut bytes = Vec::new();
    export(&src, &mut bytes, f).unwrap();
    let back = import(&bytes[..], Format::Sog, None).unwrap();
    assert_eq!(
      (back.len(), back.sh_degree()),
      (src.len(), src.sh_degree()),
      "{f:?}"
    );
    let b = rows(&back);
    let mut w = [0f32; 6]; // pos, scale, dc, opacity, sh
    let mut rot = 0f64;
    for y in &b {
      let x = by_key[&key(y)];
      for k in 0..3 {
        w[0] = w[0].max((x[k] - y[k]).abs());
        w[1] = w[1].max((x[3 + k] - y[3 + k]).abs());
        w[2] = w[2].max((x[11 + k] - y[11 + k]).abs());
      }
      rot = rot.max(angle(&x[6..10], &y[6..10]));
      let sg = |v: f32| 1.0 / (1.0 + (-v).exp());
      w[3] = w[3].max((sg(x[10]) - sg(y[10])).abs());
      for k in 14..x.len() {
        w[4] = w[4].max((x[k] - y[k]).abs());
      }
    }
    eprintln!(
      "{f:?}: pos {} scale {} dc {} opacity {} sh {} rot {rot}",
      w[0], w[1], w[2], w[3], w[4]
    );
    assert!(rot < 0.03, "{f:?} rotation {rot}");
    assert!(w[3] < 0.01, "{f:?} opacity {}", w[3]);
    assert!(w[2] < 0.05, "{f:?} dc {}", w[2]);
    assert!(w[1] < 0.1, "{f:?} scale {}", w[1]);
    assert!(w[0] < 0.01, "{f:?} position {}", w[0]);
    assert!(w[4] < 0.06, "{f:?} sh {}", w[4]);
  }
}

#[test]
fn folder_form_without_a_zip() {
  let src = synthetic(3000, 3);
  let mut sink = MemFiles::default();
  export_sog(
    src.store(),
    &mut sink,
    "ds",
    &SogOptions {
      version: 3,
      effort: Effort::Fast,
      palette_ratio: None,
      sort: true,
      progress: None,
    },
  )
  .unwrap();
  let back = import_sog(&mut sink, "ds", MemScratch::new()).unwrap();
  assert_eq!(back.len(), src.len());
  assert_eq!(back.sh_degree(), 3);
}

fn bundle(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
  let mut z = ZipSink::new(Vec::new());
  for (n, d) in files {
    z.write(n, d).unwrap();
  }
  z.finish().unwrap()
}

#[test]
fn hostile_bundles_fail_cleanly() {
  let src = synthetic(3000, 2);
  let mut good = Vec::new();
  export(&src, &mut good, Format::SogV2).unwrap();
  // not a zip / empty zip / zip without meta.json / garbage meta
  for bytes in [
    b"hello".to_vec(),
    bundle(&[]),
    bundle(&[("x", vec![1])]),
    bundle(&[("meta.json", b"{}".to_vec())]),
  ] {
    assert!(import(&bytes[..], Format::Sog, None).is_err());
  }
  // meta lies about the count: more splats than the images hold
  let mut files = MemFiles::default();
  export_sog(
    src.store(),
    &mut files,
    "",
    &SogOptions {
      version: 2,
      effort: Effort::Fast,
      palette_ratio: None,
      sort: true,
      progress: None,
    },
  )
  .unwrap();
  let meta = String::from_utf8(files.files["meta.json"].clone()).unwrap();
  let lying = meta.replacen("\"count\":3000", "\"count\":100000000", 1);
  assert_ne!(lying, meta);
  let mut set: Vec<(String, Vec<u8>)> = files
    .files
    .iter()
    .map(|(k, v)| (k.clone(), v.clone()))
    .collect();
  for e in set.iter_mut().filter(|e| e.0 == "meta.json") {
    e.1 = lying.clone().into_bytes();
  }
  let refs: Vec<(&str, Vec<u8>)> = set.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
  assert!(import(&bundle(&refs)[..], Format::Sog, None).is_err());

  // corrupt a few bytes of each member: must never panic
  let mut seed = 5u64;
  for round in 0..60 {
    let mut s = set.clone();
    let idx = round % s.len();
    seed = seed
      .wrapping_mul(6364136223846793005)
      .wrapping_add(1442695040888963407);
    let at = (seed >> 33) as usize % s[idx].1.len();
    s[idx].1[at] ^= 0xff;
    let refs: Vec<(&str, Vec<u8>)> = s.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    let _ = import(&bundle(&refs)[..], Format::Sog, None);
  }
  // truncated archives
  for cut in [10, good.len() / 2, good.len() - 5] {
    assert!(import(&good[..cut], Format::Sog, None).is_err());
  }
}

#[test]
fn all_zero_sh_is_not_stored() {
  let src = lizard(); // a degree-3 file whose SH is all zero
  assert_eq!(src.sh_degree(), 3);
  let mut bytes = Vec::new();
  export(&src, &mut bytes, Format::Sog).unwrap();
  let back = import(&bytes[..], Format::Sog, None).unwrap();
  assert_eq!((back.len(), back.sh_degree()), (20000, 0));
}

#[test]
fn every_degree_round_trips() {
  for degree in 0..=4u32 {
    let src = synthetic(500, degree);
    let f = if degree == 4 {
      Format::SogV3
    } else {
      Format::SogV2
    };
    let mut bytes = Vec::new();
    export(&src, &mut bytes, f).unwrap();
    let back = import(&bytes[..], Format::Sog, None).unwrap();
    assert_eq!(
      (back.len(), back.sh_degree()),
      (500, degree),
      "degree {degree}"
    );
  }
}

mod streamed {
  use super::*;
  use converter_core::formats::sog::streamed::*;
  use converter_core::store::SplatStore;

  type Mem = SplatStore<MemScratch>;

  fn small() -> StreamedOptions {
    StreamedOptions {
      chunk_count: 700,
      chunk_min: 50,
      file_count: 1500,
      effort: Effort::Fast,
      ..StreamedOptions::default()
    }
  }

  #[test]
  fn levels_round_trip_and_tree_is_consistent() {
    let (l0, l1, l2) = (synthetic(4000, 2), synthetic(1200, 2), synthetic(300, 2));
    let env = synthetic(100, 0);
    let mut files = MemFiles::default();
    export_streamed(
      &[(0, l0.store()), (1, l1.store()), (2, l2.store())],
      Some(env.store()),
      &mut files,
      &small(),
    )
    .unwrap();
    assert!(files.files.contains_key("lod-meta.json"));
    assert!(files.files.contains_key("env/meta.json"));
    // several chunk files per level, named {level}_{k}
    assert!(
      files.files.contains_key("0_1/meta.json"),
      "{:?}",
      files.files.keys().collect::<Vec<_>>()
    );
    assert!(files.files.contains_key("2_0/meta.json"));

    for (lod, want) in [(0u32, 4000u64), (1, 1200), (2, 300)] {
      let st = import_streamed(&mut files, lod, false, MemScratch::new()).unwrap();
      assert_eq!(st.len(), want, "lod {lod}");
      assert_eq!(st.sh_degree(), 2);
      let with_env = import_streamed(&mut files, lod, true, MemScratch::new()).unwrap();
      assert_eq!(with_env.len(), want + 100, "lod {lod} + environment");
    }
    assert!(import_streamed(&mut files, 3, false, MemScratch::new()).is_err());

    // Every leaf bound must contain the splats it points at: the root bound holds all positions.
    let idx: serde_json::Value = serde_json::from_slice(&files.files["lod-meta.json"]).unwrap();
    let (mn, mx) = (&idx["tree"]["bound"]["min"], &idx["tree"]["bound"]["max"]);
    let st = import_streamed(&mut files, 0, false, MemScratch::new()).unwrap();
    st.for_each_chunk(512, |b| {
      for s in b.iter() {
        for k in 0..3 {
          let p = s.position()[k] as f64;
          assert!(p >= mn[k].as_f64().unwrap() - 0.01 && p <= mx[k].as_f64().unwrap() + 0.01);
        }
      }
      Ok(())
    })
    .unwrap();
  }

  #[test]
  fn presets_parse_and_differ() {
    use std::str::FromStr;
    let sizes: Vec<usize> = ["fast", "balanced", "quality", "large-scene"]
      .iter()
      .map(|p| StreamedOptions::preset(LodPreset::from_str(p).unwrap()).chunk_count)
      .collect();
    assert!(
      sizes[2] < sizes[1] && sizes[1] < sizes[0] && sizes[0] < sizes[3],
      "{sizes:?}"
    );
    assert!(LodPreset::from_str("nope").is_err());
  }

  #[test]
  fn export_input_checks() {
    let a = synthetic(100, 0);
    let mut f = MemFiles::default();
    let none: Option<&Mem> = None;
    assert!(export_streamed::<MemScratch, MemScratch>(&[], none, &mut f, &small()).is_err());
    assert!(export_streamed::<_, MemScratch>(&[(1, a.store())], none, &mut f, &small()).is_err());
    assert!(
      export_streamed::<_, MemScratch>(&[(0, a.store()), (0, a.store())], none, &mut f, &small())
        .is_err()
    );
  }

  fn dataset() -> MemFiles {
    let (l0, l1) = (synthetic(2000, 1), synthetic(500, 1));
    let mut files = MemFiles::default();
    export_streamed::<_, MemScratch>(
      &[(0, l0.store()), (1, l1.store())],
      None,
      &mut files,
      &small(),
    )
    .unwrap();
    files
  }

  fn with_index(mut f: MemFiles, edit: impl Fn(&mut serde_json::Value)) -> MemFiles {
    let mut v: serde_json::Value = serde_json::from_slice(&f.files["lod-meta.json"]).unwrap();
    edit(&mut v);
    f.files
      .insert("lod-meta.json".into(), v.to_string().into_bytes());
    f
  }

  #[test]
  fn hostile_indexes_fail_cleanly() {
    let cases: Vec<(&str, Box<dyn Fn(&mut serde_json::Value)>)> = vec![
      ("future version", Box::new(|v| v["version"] = 2.into())),
      (
        "no tree",
        Box::new(|v| {
          v.as_object_mut().unwrap().remove("tree");
        }),
      ),
      (
        "file index out of range",
        Box::new(|v| v["filenames"] = serde_json::json!([])),
      ),
      (
        "path escape",
        Box::new(|v| v["filenames"][0] = "../../etc/x/meta.json".into()),
      ),
      (
        "absolute path",
        Box::new(|v| v["filenames"][0] = "/etc/meta.json".into()),
      ),
      (
        "filenames not strings",
        Box::new(|v| v["filenames"] = serde_json::json!([1, 2])),
      ),
      (
        "run past the chunk",
        Box::new(|v| {
          let t = &mut v["tree"];
          fn bump(n: &mut serde_json::Value) {
            if let Some(c) = n.get_mut("children").and_then(|c| c.as_array_mut()) {
              c.iter_mut().for_each(bump);
            } else if let Some(l) = n["lods"].get_mut("0") {
              l["count"] = 4_000_000_000u64.into();
            }
          }
          bump(t);
        }),
      ),
      (
        "overflowing run",
        Box::new(|v| {
          fn bump(n: &mut serde_json::Value) {
            if let Some(c) = n.get_mut("children").and_then(|c| c.as_array_mut()) {
              c.iter_mut().for_each(bump);
            } else if let Some(l) = n["lods"].get_mut("0") {
              l["offset"] = u64::MAX.into();
              l["count"] = 5.into();
            }
          }
          bump(&mut v["tree"]);
        }),
      ),
    ];
    for (name, edit) in cases {
      let mut f = with_index(dataset(), &edit);
      assert!(
        import_streamed(&mut f, 0, false, MemScratch::new()).is_err(),
        "{name}"
      );
    }
    // a very deep tree is refused instead of overflowing the stack
    let mut f = dataset();
    let deep = format!(
      "{{\"version\":1,\"lodLevels\":2,\"filenames\":[],\"tree\":{}{}}}",
      "{\"children\":[".repeat(5000),
      "]}".repeat(5000)
    );
    f.files.insert("lod-meta.json".into(), deep.into_bytes());
    assert!(import_streamed(&mut f, 0, false, MemScratch::new()).is_err());
    // 100 levels deep stays under serde_json's own limit but over ours
    let mut f = dataset();
    let deep = format!(
      "{{\"version\":1,\"lodLevels\":2,\"filenames\":[],\"tree\":{}{}}}",
      "{\"children\":[".repeat(100),
      "]}".repeat(100)
    );
    f.files.insert("lod-meta.json".into(), deep.into_bytes());
    assert!(import_streamed(&mut f, 0, false, MemScratch::new()).is_err());
    // missing chunk
    let mut f = dataset();
    f.files.remove("0_0/meta.json");
    assert!(import_streamed(&mut f, 0, false, MemScratch::new()).is_err());
  }
}

#[test]
fn progress_moves_forward_and_finishes() {
  use converter_core::formats::sog::Progress;
  use std::sync::{Arc, Mutex};
  let seen: Arc<Mutex<Vec<f32>>> = Arc::default();
  let sink_seen = seen.clone();
  let progress = Progress::new(move |f, _| sink_seen.lock().unwrap().push(f));
  let (l0, l1) = (synthetic(3000, 2), synthetic(800, 2));
  let mut files = MemFiles::default();
  let opts = converter_core::formats::sog::streamed::StreamedOptions {
    chunk_count: 700,
    chunk_min: 50,
    file_count: 1500,
    effort: Effort::Fast,
    progress: Some(progress),
    ..Default::default()
  };
  converter_core::formats::sog::streamed::export_streamed::<_, MemScratch>(
    &[(0, l0.store()), (1, l1.store())],
    None,
    &mut files,
    &opts,
  )
  .unwrap();
  let seen = seen.lock().unwrap();
  assert!(seen.len() >= 10, "{} reports", seen.len());
  assert!(
    seen.windows(2).all(|w| w[1] >= w[0] - 1e-6),
    "went backwards: {seen:?}"
  );
  assert!(seen.iter().all(|f| (0.0..=1.0).contains(f)));
  assert!(
    *seen.last().unwrap() > 0.99,
    "ended at {}",
    seen.last().unwrap()
  );
}
