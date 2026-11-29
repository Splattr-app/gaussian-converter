use std::{fs::File, io::BufReader};

#[cfg(test)]
use converter_core::{Exporter, Importer};
use converter_core::formats::spz::{SpzImporter, SpzV2Exporter};

#[test]
fn spz_importer_success() {
  let file = File::open("./test_data/hornedlizard.spz").unwrap();
  let mut reader = BufReader::new(file);

  let result = SpzImporter::import(&mut reader);

  assert!(
    result.is_ok(),
    "Importer should successfully parse valid PLY data"
  );
}

#[test]
fn spz_opacity_round_trip() {
  let file = File::open("./test_data/hornedlizard.spz").unwrap();
  let mut scene = SpzImporter::import(&mut BufReader::new(file)).unwrap();

  // Cover both extremes and values in between
  let alphas = [0u8, 1, 64, 128, 200, 254, 255];
  scene.splats.truncate(alphas.len());
  for (splat, &byte) in scene.splats.iter_mut().zip(&alphas) {
    let a = (byte as f32 / 255.0).clamp(1e-6, 1.0 - 1e-6);
    splat.opacity = (a / (1.0 - a)).ln();
  }

  let mut buffer = Vec::new();
  SpzV2Exporter::export(&scene, &mut buffer).unwrap();
  let result = SpzImporter::import(&mut buffer.as_slice()).unwrap();

  for (splat, &byte) in result.splats.iter().zip(&alphas) {
    assert!(splat.opacity.is_finite());
    let a = 1.0 / (1.0 + (-splat.opacity).exp());
    assert_eq!((a * 255.0).round() as u8, byte);
  }
}
