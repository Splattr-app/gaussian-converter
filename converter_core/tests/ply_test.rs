use converter_core::formats::ply::PlyASCIIExporter;
use converter_core::record::{SplatBlock, splat_floats};
use converter_core::scratch::MemScratch;
use converter_core::store::SplatStore;
use converter_core::{Format, StreamExporter, import};
use std::io::Cursor;

/// Two splats, SH degree 3 (45 `f_rest_*`), no normals.
fn sample_ply() -> String {
  let mut h = String::from(
    "ply\nformat ascii 1.0\nelement vertex 2\nproperty float x\nproperty float y\nproperty float z\nproperty float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\n",
  );
  for i in 0..45 {
    h += &format!("property float f_rest_{i}\n");
  }
  h += "property float opacity\nproperty float scale_0\nproperty float scale_1\nproperty float scale_2\nproperty float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\nend_header\n";
  for v in 0..2 {
    let mut row = vec![
      format!("{}.5", v),
      "0.25".into(),
      "-1".into(),
      "0.1".into(),
      "0.2".into(),
      "0.3".into(),
    ];
    row.extend((0..45).map(|k| format!("{}", k as f32 / 100.0)));
    row.extend(["2.5", "-1", "-2", "-3", "1", "0", "0", "0"].map(String::from));
    h += &row.join(" ");
    h += "\n";
  }
  h
}

#[test]
fn ply_importer_success() {
  let scene = import(Cursor::new(sample_ply()), Format::Ply, None).unwrap();
  assert_eq!(scene.len(), 2, "Should parse exactly 2 splats");
  assert_eq!(scene.sh_degree(), 3);

  let mut b = SplatBlock::new(3);
  scene.store().get(1, &mut b).unwrap();
  let s = b.get(0);
  assert_eq!(s.position(), [1.5, 0.25, -1.0]);
  assert_eq!(s.sh_dc(), [0.1, 0.2, 0.3]);
  assert_eq!(
    (s.opacity(), s.scale(), s.rotation()),
    (2.5, [-1.0, -2.0, -3.0], [1.0, 0.0, 0.0, 0.0])
  );
  // f_rest_k is channel-major: R = 0..14, G = 15..29, B = 30..44 -> stored coefficient-major
  assert_eq!(&s.sh_rest()[..6], &[0.0, 0.15, 0.30, 0.01, 0.16, 0.31]);
}

#[test]
fn ply_importer_failure_on_bad_data() {
  let result = import(Cursor::new("this is not a ply file"), Format::Ply, None);
  assert!(result.is_err(), "Importer should fail on invalid data");
}

#[test]
fn test_ply_ascii_exporter_success() {
  let mut store = SplatStore::new(MemScratch::new(), 3);
  let mut s = vec![0.0f32; splat_floats(3)];
  s[0..3].copy_from_slice(&[1.0, 2.0, 3.0]); // position
  s[3..6].copy_from_slice(&[0.01, 0.02, 0.03]); // scale
  s[6..10].copy_from_slice(&[0.9, 0.1, 0.2, 0.3]); // rotation
  s[10] = 0.9; // opacity
  s[11..14].copy_from_slice(&[0.4, 0.5, 0.6]); // dc
  store.append(&s).unwrap();

  let mut out = Vec::new();
  PlyASCIIExporter::export_splats(&store, &mut out).unwrap();
  let text = String::from_utf8(out).expect("Output should be valid UTF-8");

  assert!(text.contains("element vertex 1"));
  assert!(text.contains("property float f_rest_44"));
  assert!(!text.contains("f_rest_45"));
  assert!(text.contains("end_header"));
  // position, zero normals, dc ... then opacity, scale, rotation
  assert!(text.contains("1 2 3 0 0 0 0.4 0.5 0.6"));
  assert!(text.contains("0.9 0.01 0.02 0.03 0.9 0.1 0.2 0.3"));
}
