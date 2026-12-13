use converter_core::formats::ply::{PlyASCIIExporter, PlyBinaryExporter, PlyImporter};
use converter_core::record::{SplatBlock, sh_rest_len, splat_floats};
use converter_core::scratch::{FileScratch, MemScratch};
use converter_core::store::SplatStore;
use converter_core::{ConversionError, StreamExporter, StreamImporter};

fn make_store(degree: u32, n: usize) -> SplatStore<MemScratch> {
  let mut st = SplatStore::new(MemScratch::new(), degree);
  for i in 0..n {
    let s: Vec<f32> = (0..splat_floats(degree))
      .map(|k| (i * 7919 + k) as f32 * 0.25 - 100.0)
      .collect();
    st.append(&s).unwrap();
  }
  st
}

fn all(store: &SplatStore<impl converter_core::scratch::ScratchBuffer>) -> Vec<f32> {
  let mut v = Vec::new();
  store
    .for_each_chunk(500, |b| Ok(v.extend_from_slice(b.as_floats())))
    .unwrap();
  v
}

#[test]
fn binary_roundtrip_all_degrees() {
  for d in [0u32, 1, 2, 3, 4, 5, 7] {
    let src = make_store(d, 5000); // > one batch
    let mut bytes = Vec::new();
    PlyBinaryExporter::export_splats(&src, &mut bytes).unwrap();
    let dst = PlyImporter::import_splats(&bytes[..], MemScratch::new()).unwrap();
    assert_eq!(dst.sh_degree(), d);
    assert_eq!(dst.len(), 5000);
    assert_eq!(all(&dst), all(&src), "degree {d}");
  }
}

#[test]
fn ascii_roundtrip_all_degrees() {
  for d in [0u32, 2, 3, 5] {
    let src = make_store(d, 300);
    let mut text = Vec::new();
    PlyASCIIExporter::export_splats(&src, &mut text).unwrap();
    let dst = PlyImporter::import_splats(&text[..], MemScratch::new()).unwrap();
    assert_eq!(dst.sh_degree(), d);
    assert_eq!(all(&dst), all(&src), "degree {d}");
  }
}

#[test]
fn file_scratch_backend() {
  let src = make_store(3, 6000);
  let mut bytes = Vec::new();
  PlyBinaryExporter::export_splats(&src, &mut bytes).unwrap();
  let dst = PlyImporter::import_splats(&bytes[..], FileScratch::temp().unwrap()).unwrap();
  assert_eq!(all(&dst), all(&src));
}

#[test]
fn scratch_limit_surfaces_as_scratch_full() {
  let src = make_store(3, 6000);
  let mut bytes = Vec::new();
  PlyBinaryExporter::export_splats(&src, &mut bytes).unwrap();
  let r = PlyImporter::import_splats(&bytes[..], MemScratch::with_max_size(10_000));
  assert!(matches!(r.err(), Some(ConversionError::ScratchFull(_))));
}

fn read(bytes: &[u8]) -> Result<SplatStore<MemScratch>, ConversionError> {
  PlyImporter::import_splats(bytes, MemScratch::new())
}

#[test]
fn non_float_types_missing_props_and_leading_element() {
  // Big-endian, a list element before the vertices, uchar/double/int properties,
  // no rotation (-> identity) and no scale (-> 0).
  let mut b = b"ply\r\nformat binary_big_endian 1.0\r\ncomment hi\r\n\
    element face 2\r\nproperty list uchar int vertex_indices\r\n\
    element vertex 2\r\nproperty double x\r\nproperty uchar y\r\nproperty int z\r\nproperty float opacity\r\nend_header\r\n"
    .to_vec();
  // faces: [3 ints], [1 int]
  b.push(3);
  for v in [1i32, 2, 3] {
    b.extend_from_slice(&v.to_be_bytes());
  }
  b.push(1);
  b.extend_from_slice(&9i32.to_be_bytes());
  // vertices
  for (x, y, z, o) in [(1.5f64, 200u8, -7i32, 0.5f32), (-2.25, 3, 100000, -1.0)] {
    b.extend_from_slice(&x.to_be_bytes());
    b.push(y);
    b.extend_from_slice(&z.to_be_bytes());
    b.extend_from_slice(&o.to_be_bytes());
  }
  let st = read(&b).unwrap();
  assert_eq!(st.sh_degree(), 0);
  let mut blk = SplatBlock::new(0);
  st.read_range(0, 2, &mut blk).unwrap();
  assert_eq!(blk.get(0).position(), [1.5, 200.0, -7.0]);
  assert_eq!(blk.get(1).position(), [-2.25, 3.0, 100000.0]);
  assert_eq!(blk.get(0).opacity(), 0.5);
  assert_eq!(blk.get(0).rotation(), [1.0, 0.0, 0.0, 0.0]);
  assert_eq!(blk.get(0).scale(), [0.0; 3]);
}

#[test]
fn errors_are_reported() {
  assert!(read(b"not a ply file\n").is_err());
  assert!(
    read(b"ply\nformat binary_little_endian 1.0\nelement vertex 1\nproperty float x\n").is_err()
  ); // no end_header

  // truncated body
  let src = make_store(0, 10);
  let mut bytes = Vec::new();
  PlyBinaryExporter::export_splats(&src, &mut bytes).unwrap();
  bytes.truncate(bytes.len() - 5);
  let e = read(&bytes).err().unwrap().to_string();
  assert!(e.contains("truncated"), "{e}");

  // invalid SH coefficient count (10 is not 3*((d+1)^2-1))
  let mut h = String::from("ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\n");
  for i in 0..10 {
    h += &format!("property float f_rest_{i}\n");
  }
  h += "end_header\n";
  assert!(read(h.as_bytes()).err().unwrap().to_string().contains("SH"));

  // gap in f_rest numbering
  let h = "ply\nformat ascii 1.0\nelement vertex 1\nproperty float f_rest_0\nproperty float f_rest_2\nend_header\n0 0\n";
  assert!(read(h.as_bytes()).is_err());
}

#[test]
fn sh_channel_order_matches_3dgs_convention() {
  // degree 1 => 9 rest floats, 3 per channel: f_rest_0..2 = R, 3..5 = G, 6..8 = B.
  let mut h = String::from("ply\nformat ascii 1.0\nelement vertex 1\n");
  for i in 0..9 {
    h += &format!("property float f_rest_{i}\n");
  }
  h += "end_header\n0 1 2 3 4 5 6 7 8\n";
  let st = read(h.as_bytes()).unwrap();
  assert_eq!(st.sh_degree(), 1);
  let mut b = SplatBlock::new(1);
  st.get(0, &mut b).unwrap();
  // coefficient-major: [k0R k0G k0B, k1R k1G k1B, k2R k2G k2B]
  assert_eq!(
    b.get(0).sh_rest(),
    &[0.0, 3.0, 6.0, 1.0, 4.0, 7.0, 2.0, 5.0, 8.0]
  );
  assert_eq!(b.get(0).sh_rest().len(), sh_rest_len(1));
}

#[test]
fn hostile_counts_fail_fast() {
  // element count * row size overflows u64
  let h = b"ply\nformat binary_little_endian 1.0\nelement junk 18446744073709551615\nproperty double a\nelement vertex 1\nproperty float x\nend_header\n";
  assert!(read(h).is_err());
  // vertex with no properties and an enormous count must not spin forever
  let h =
    b"ply\nformat binary_little_endian 1.0\nelement vertex 18446744073709551615\nend_header\n";
  let t = std::time::Instant::now();
  assert!(read(h).is_err());
  assert!(t.elapsed().as_secs() < 1);
}

#[test]
fn mem_scratch_reports_impossible_sizes() {
  use converter_core::scratch::ScratchBuffer;
  let mut m = MemScratch::new();
  let e = m.set_len(u64::MAX).unwrap_err();
  assert_eq!(e.kind(), std::io::ErrorKind::OutOfMemory);
  assert_eq!(m.len(), 0);
}
