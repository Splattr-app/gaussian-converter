use converter_core::record::SplatBlock;
use converter_core::{ExportOptions, Format, SplatScene, export, export_with, import};
use std::io::BufReader;

fn scene() -> SplatScene {
  import(
    BufReader::new(std::fs::File::open("./test_data/baby_yoda.splat").unwrap()),
    Format::Splat,
    None,
  )
  .unwrap()
}

fn rows(s: &SplatScene) -> Vec<Vec<f32>> {
  let mut b = SplatBlock::new(s.sh_degree());
  [0, s.len() / 2, s.len() - 1]
    .into_iter()
    .map(|i| {
      s.store().get(i, &mut b).unwrap();
      b.as_floats().to_vec()
    })
    .collect()
}

fn header(bytes: &[u8]) -> String {
  let end = bytes
    .windows(11)
    .position(|w| w == b"end_header\n")
    .unwrap();
  String::from_utf8_lossy(&bytes[..end]).into_owned()
}

#[test]
fn normals_are_written_by_default_and_can_be_left_out() {
  let src = scene();
  let n = src.len() as usize;
  for format in [Format::Ply, Format::PlyAscii] {
    let mut with = Vec::new();
    export(&src, &mut with, format).unwrap();
    let mut default_again = Vec::new();
    export_with(&src, &mut default_again, format, &ExportOptions::default()).unwrap();
    assert_eq!(with, default_again, "{format:?}: the default is unchanged");
    assert!(header(&with).contains("property float nx"));

    let mut without = Vec::new();
    export_with(
      &src,
      &mut without,
      format,
      &ExportOptions {
        ply_normals: false,
        ..ExportOptions::default()
      },
    )
    .unwrap();
    let h = header(&without);
    assert!(
      !h.contains("nx") && !h.contains("ny") && !h.contains("nz"),
      "{h}"
    );
    if format == Format::Ply {
      // 12 bytes per splat, plus the three header lines ("property float nx\n" is 18 bytes)
      assert_eq!(with.len() - without.len(), 12 * n + 3 * 18);
    }

    // both read back to the same splats
    for bytes in [&with, &without] {
      let back = import(&bytes[..], Format::Ply, None).unwrap();
      assert_eq!(back.len(), src.len());
      let (a, b) = (rows(&src), rows(&back));
      for (x, y) in a.iter().zip(&b) {
        for (u, v) in x.iter().zip(y) {
          assert!(
            (u - v).abs() <= 1e-5 * (1.0 + u.abs()),
            "{format:?}: {u} vs {v}"
          );
        }
      }
    }
  }
}
