use converter_core::{Format, export, import};

#[test]
fn format_names_and_the_public_api() {
  assert_eq!("glb".parse::<Format>().unwrap(), Format::Glb);
  assert_eq!(Format::from_extension("GLB"), Some(Format::Glb));
  // a PLY scene goes through glb and back through the public functions
  let ply = std::fs::read("test_data/ball_refined.ply").expect("test file");
  let scene = import(&ply[..], Format::Ply, None).unwrap();
  let mut glb = Vec::new();
  export(&scene, &mut glb, Format::Glb).unwrap();
  assert_eq!(&glb[0..4], b"glTF");
  let back = import(&glb[..], Format::Glb, None).unwrap();
  assert_eq!(back.len(), scene.len());
  assert_eq!(back.sh_degree(), scene.sh_degree().min(3));
}
