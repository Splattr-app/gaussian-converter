use converter_core::record::splat_floats;
use converter_core::scratch::{FileScratch, MemScratch, ScratchBuffer};
use converter_core::store::SplatStore;
use converter_core::{ConversionError, Format, StreamExporter, export, import};

/// A small SPZ file (degree 2, 3000 splats) built in memory.
fn input() -> std::io::Cursor<Vec<u8>> {
  let mut store = SplatStore::new(MemScratch::new(), 2);
  for i in 0..3000 {
    let mut s = vec![0.0f32; splat_floats(2)];
    s[0] = (i % 50) as f32 * 0.1;
    s[1] = (i / 50) as f32 * 0.1;
    s[6] = 1.0;
    s[10] = 0.5;
    s[14..]
      .iter_mut()
      .enumerate()
      .for_each(|(k, v)| *v = ((i + k) % 7) as f32 / 10.0);
    store.append(&s).unwrap();
  }
  let mut bytes = Vec::new();
  converter_core::formats::spz::SpzV2Exporter::export_splats(&store, &mut bytes).unwrap();
  std::io::Cursor::new(bytes)
}

#[test]
fn import_export_with_and_without_scratch() {
  let a = import(input(), Format::Spz, None).unwrap();
  let b = import(
    input(),
    Format::Spz,
    Some(Box::new(FileScratch::temp().unwrap())),
  )
  .unwrap();
  assert_eq!((a.len(), a.sh_degree()), (b.len(), b.sh_degree()));
  assert_eq!((a.len(), a.sh_degree()), (3000, 2));

  // Same scene in -> identical bytes out, whatever the scratch backend.
  for f in [
    Format::Ply,
    Format::PlyAscii,
    Format::PlyCompressed,
    Format::Splat,
    Format::Csv,
    Format::SpzV2,
    Format::SpzV3,
    Format::SpzV4,
  ] {
    let (mut x, mut y) = (Vec::new(), Vec::new());
    export(&a, &mut x, f).unwrap();
    export(&b, &mut y, f).unwrap();
    assert!(x == y, "{f:?} differs between memory and file scratch");
    assert!(!x.is_empty());
  }
}

#[test]
fn ply_import_autodetects_variants() {
  let scene = import(input(), Format::Spz, None).unwrap();
  for f in [Format::Ply, Format::PlyAscii, Format::PlyCompressed] {
    let mut bytes = Vec::new();
    export(&scene, &mut bytes, f).unwrap();
    let back = import(&bytes[..], Format::Ply, None).unwrap();
    assert_eq!(
      (back.len(), back.sh_degree()),
      (scene.len(), scene.sh_degree()),
      "{f:?}"
    );
  }
}

#[test]
fn custom_scratch_and_limit() {
  // Any ScratchBuffer works, including user types behind a Box.
  struct Counting(MemScratch, std::rc::Rc<std::cell::Cell<u64>>);
  impl ScratchBuffer for Counting {
    fn len(&self) -> u64 {
      self.0.len()
    }
    fn read_at(&self, o: u64, b: &mut [u8]) -> std::io::Result<()> {
      self.0.read_at(o, b)
    }
    fn write_at(&mut self, o: u64, b: &[u8]) -> std::io::Result<()> {
      self.1.set(self.1.get() + b.len() as u64);
      self.0.write_at(o, b)
    }
    fn set_len(&mut self, l: u64) -> std::io::Result<()> {
      self.0.set_len(l)
    }
  }
  let written = std::rc::Rc::new(std::cell::Cell::new(0));
  let s = import(
    input(),
    Format::Spz,
    Some(Box::new(Counting(MemScratch::new(), written.clone()))),
  )
  .unwrap();
  assert!(written.get() > 0 && s.len() > 0);

  let r = import(
    input(),
    Format::Spz,
    Some(Box::new(MemScratch::with_max_size(1000))),
  );
  assert!(matches!(r.err(), Some(ConversionError::ScratchFull(_))));
}

#[test]
fn format_names() {
  assert_eq!(
    "compressed_ply".parse::<Format>().unwrap(),
    Format::PlyCompressed
  );
  assert_eq!("SPZ_V2".parse::<Format>().unwrap(), Format::SpzV2);
  assert_eq!("spz_v3".parse::<Format>().unwrap(), Format::SpzV3);
  assert_eq!("spz_v4".parse::<Format>().unwrap(), Format::SpzV4);
  assert_eq!("spz".parse::<Format>().unwrap(), Format::Spz);
  assert_eq!(Format::from_extension("spz"), Some(Format::Spz));
  assert_eq!(Format::from_extension("PLY"), Some(Format::Ply));
  assert!("nope".parse::<Format>().is_err());
}

#[test]
fn spz_output_needs_an_explicit_version() {
  let scene = import(input(), Format::Spz, None).unwrap();
  let err = export(&scene, Vec::new(), Format::Spz)
    .unwrap_err()
    .to_string();
  assert!(err.contains("spz_v2") && err.contains("spz_v4"), "{err}");

  // every explicit version round-trips through the generic entry points
  for f in [Format::SpzV2, Format::SpzV3, Format::SpzV4] {
    let mut bytes = Vec::new();
    export(&scene, &mut bytes, f).unwrap();
    let back = import(&bytes[..], Format::Spz, None).unwrap();
    assert_eq!(
      (back.len(), back.sh_degree()),
      (scene.len(), scene.sh_degree()),
      "{f:?}"
    );
  }
}
