use converter_core::scratch::{FileScratch, MemScratch, ScratchBuffer};
use converter_core::{ConversionError, Format, export, import};
use std::fs::File;
use std::io::BufReader;

fn input() -> BufReader<File> {
  BufReader::new(File::open("./test_data/hornedlizard.spz").unwrap())
}

#[test]
fn import_export_with_and_without_scratch() {
  let a = import(input(), Format::Spz, None).unwrap();
  let b = import(input(), Format::Spz, Some(Box::new(FileScratch::temp().unwrap()))).unwrap();
  assert_eq!((a.len(), a.sh_degree()), (b.len(), b.sh_degree()));
  assert!(a.len() > 0);

  // Same scene in -> identical bytes out, whatever the scratch backend.
  for f in [Format::Ply, Format::PlyAscii, Format::PlyCompressed, Format::Splat, Format::Csv, Format::Spz] {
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
    assert_eq!((back.len(), back.sh_degree()), (scene.len(), scene.sh_degree()), "{f:?}");
  }
}

#[test]
fn custom_scratch_and_limit() {
  // Any ScratchBuffer works, including user types behind a Box.
  struct Counting(MemScratch, std::rc::Rc<std::cell::Cell<u64>>);
  impl ScratchBuffer for Counting {
    fn len(&self) -> u64 { self.0.len() }
    fn read_at(&self, o: u64, b: &mut [u8]) -> std::io::Result<()> { self.0.read_at(o, b) }
    fn write_at(&mut self, o: u64, b: &[u8]) -> std::io::Result<()> { self.1.set(self.1.get() + b.len() as u64); self.0.write_at(o, b) }
    fn set_len(&mut self, l: u64) -> std::io::Result<()> { self.0.set_len(l) }
  }
  let written = std::rc::Rc::new(std::cell::Cell::new(0));
  let s = import(input(), Format::Spz, Some(Box::new(Counting(MemScratch::new(), written.clone())))).unwrap();
  assert!(written.get() > 0 && s.len() > 0);

  let r = import(input(), Format::Spz, Some(Box::new(MemScratch::with_max_size(1000))));
  assert!(matches!(r.err(), Some(ConversionError::ScratchFull(_))));
}

#[test]
fn format_names() {
  assert_eq!("compressed_ply".parse::<Format>().unwrap(), Format::PlyCompressed);
  assert_eq!("SPZ_V2".parse::<Format>().unwrap(), Format::Spz);
  assert_eq!(Format::from_extension("PLY"), Some(Format::Ply));
  assert!("nope".parse::<Format>().is_err());
}
