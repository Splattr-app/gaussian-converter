//! End-to-end conversions of the real test files through `import` / `export`. Outputs go to
//! `tests_output/` (git-ignored) and are re-imported to check they are valid, not just non-empty.

use converter_core::scratch::FileScratch;
use converter_core::{Format, export, import};
use std::fs::File;
use std::io::{BufReader, BufWriter, Write};

/// Converts `test_data/<name>` and returns (splat count, SH degree) of the *re-imported* output.
fn convert(
  name: &str,
  from: Format,
  to: Format,
  out_name: &str,
  reimport_as: Format,
) -> (u64, u32) {
  let scene = import(
    BufReader::new(File::open(format!("./test_data/{name}")).unwrap()),
    from,
    Some(Box::new(FileScratch::temp().unwrap())),
  )
  .unwrap();

  std::fs::create_dir_all("./tests_output").unwrap();
  let path = format!("./tests_output/{out_name}");
  let mut w = BufWriter::new(File::create(&path).unwrap());
  export(&scene, &mut w, to).unwrap();
  w.flush().unwrap();
  drop(w);
  assert!(
    std::fs::metadata(&path).unwrap().len() > 0,
    "{path} is empty"
  );

  let back = import(
    BufReader::new(File::open(&path).unwrap()),
    reimport_as,
    None,
  )
  .unwrap();
  assert_eq!(back.len(), scene.len(), "{out_name}: splat count changed");
  (back.len(), back.sh_degree())
}

#[test]
fn spz_to_ply() {
  assert_eq!(
    convert(
      "hornedlizard.spz",
      Format::Spz,
      Format::Ply,
      "hornedlizard_converted.ply",
      Format::Ply
    ),
    (786233, 3)
  );
}

#[test]
fn ply_to_spz() {
  assert_eq!(
    convert(
      "ball_refined.ply",
      Format::Ply,
      Format::SpzV2,
      "ball_refined_converted.spz",
      Format::Spz
    ),
    (400946, 3)
  );
}

#[test]
fn ply_to_splat() {
  assert_eq!(
    convert(
      "ball_refined.ply",
      Format::Ply,
      Format::Splat,
      "ball_refined_converted.splat",
      Format::Splat
    ),
    (400946, 0)
  );
}

#[test]
fn ply_to_ply() {
  assert_eq!(
    convert(
      "ball_refined.ply",
      Format::Ply,
      Format::Ply,
      "ball_refined_converted.ply",
      Format::Ply
    ),
    (400946, 3)
  );
}

#[test]
fn splat_to_spz() {
  assert_eq!(
    convert(
      "baby_yoda.splat",
      Format::Splat,
      Format::SpzV2,
      "baby_yoda_converted.spz",
      Format::Spz
    ),
    (165677, 0)
  );
}

#[test]
fn splat_to_spz_v3_and_v4() {
  for (f, name) in [
    (Format::SpzV3, "baby_yoda_converted_v3.spz"),
    (Format::SpzV4, "baby_yoda_converted_v4.spz"),
  ] {
    assert_eq!(
      convert("baby_yoda.splat", Format::Splat, f, name, Format::Spz),
      (165677, 0),
      "{f:?}"
    );
  }
}

#[test]
fn spz_to_spz_v3_and_v4_keeps_sh() {
  for (f, name) in [
    (Format::SpzV3, "hornedlizard_converted_v3.spz"),
    (Format::SpzV4, "hornedlizard_converted_v4.spz"),
  ] {
    assert_eq!(
      convert("hornedlizard.spz", Format::Spz, f, name, Format::Spz),
      (786233, 3),
      "{f:?}"
    );
  }
}

#[test]
fn splat_to_csv() {
  assert_eq!(
    convert(
      "baby_yoda.splat",
      Format::Splat,
      Format::Csv,
      "baby_yoda_converted.csv",
      Format::Csv
    ),
    (165677, 0)
  );
}

#[test]
fn splat_to_compressed_ply() {
  assert_eq!(
    convert(
      "baby_yoda.splat",
      Format::Splat,
      Format::PlyCompressed,
      "baby_yoda_converted.compressed.ply",
      Format::Ply
    ),
    (165677, 0)
  );
}

#[test]
fn spz_to_compressed_ply() {
  assert_eq!(
    convert(
      "hornedlizard.spz",
      Format::Spz,
      Format::PlyCompressed,
      "hornedlizard_converted.compressed.ply",
      Format::Ply
    ),
    (786233, 3)
  );
}

#[test]
fn csv_to_ply() {
  assert_eq!(
    convert(
      "baby_yoda.csv",
      Format::Csv,
      Format::Ply,
      "baby_yoda_converted.ply",
      Format::Ply
    ),
    (165677, 3)
  );
}

#[test]
fn ply_to_ascii_ply() {
  assert_eq!(
    convert(
      "baby_yoda.csv",
      Format::Csv,
      Format::PlyAscii,
      "baby_yoda_converted.ascii.ply",
      Format::Ply
    ),
    (165677, 3)
  );
}

#[test]
fn spz_to_sog_v2_and_v3_keeps_sh() {
  for (f, name) in [
    (Format::SogV2, "hornedlizard_converted_v2.sog"),
    (Format::SogV3, "hornedlizard_converted_v3.sog"),
  ] {
    assert_eq!(
      convert("hornedlizard.spz", Format::Spz, f, name, Format::Sog),
      (786233, 3),
      "{f:?}"
    );
  }
}

#[test]
fn spz_to_ksplat_levels_keeps_sh_up_to_degree_2() {
  for (f, name) in [
    (Format::Ksplat, "hornedlizard_converted_0.ksplat"),
    (Format::Ksplat1, "hornedlizard_converted_1.ksplat"),
    (Format::Ksplat2, "hornedlizard_converted_2.ksplat"),
  ] {
    // the source has SH degree 3, which KSPLAT cannot hold
    assert_eq!(
      convert("hornedlizard.spz", Format::Spz, f, name, Format::Ksplat),
      (786233, 2),
      "{f:?}"
    );
  }
}

#[test]
fn splat_to_ksplat_and_back() {
  for (f, name) in [
    (Format::Ksplat, "baby_yoda_converted_0.ksplat"),
    (Format::Ksplat1, "baby_yoda_converted_1.ksplat"),
  ] {
    assert_eq!(
      convert("baby_yoda.splat", Format::Splat, f, name, Format::Ksplat),
      (165677, 0),
      "{f:?}"
    );
  }
}

#[test]
fn ksplat_to_other_formats() {
  assert_eq!(
    convert(
      "garden.ksplat",
      Format::Ksplat,
      Format::SpzV3,
      "garden_converted.spz",
      Format::Spz
    ),
    (3135539, 0)
  );
  assert_eq!(
    convert(
      "garden.ksplat",
      Format::Ksplat,
      Format::Splat,
      "garden_converted.splat",
      Format::Splat
    ),
    (3135539, 0)
  );
}
