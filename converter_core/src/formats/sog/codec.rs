//! Lossless WebP images, as used by SOG. Every image is handled as 8-bit RGBA.

use crate::ConversionError;
use std::io::Cursor;

/// WebP's own limit on either side.
pub const MAX_SIDE: u32 = 16383;

pub struct Image {
  pub width: u32,
  pub height: u32,
  /// `width * height * 4` bytes, row-major, top-left origin.
  pub rgba: Vec<u8>,
}

fn serr(message: impl Into<String>) -> ConversionError {
  ConversionError::ParseError {
    format: "SOG".to_string(),
    message: message.into(),
  }
}

/// Image size without decoding the pixels. Used to reject an image before any large allocation.
pub fn dimensions(bytes: &[u8]) -> Result<(u32, u32), ConversionError> {
  let dec = image_webp::WebPDecoder::new(Cursor::new(bytes))
    .map_err(|e| serr(format!("invalid WebP image: {e}")))?;
  Ok(dec.dimensions())
}

/// Decode a lossless WebP. `max_pixels` bounds the allocation: a few bytes can claim an image of
/// hundreds of millions of pixels, so the size is checked before anything is allocated.
pub fn decode(bytes: &[u8], max_pixels: u64) -> Result<Image, ConversionError> {
  let mut dec = image_webp::WebPDecoder::new(Cursor::new(bytes))
    .map_err(|e| serr(format!("invalid WebP image: {e}")))?;
  let (width, height) = dec.dimensions();
  if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
    return Err(serr(format!("unsupported image size {width}x{height}")));
  }
  if width as u64 * height as u64 > max_pixels {
    return Err(serr(format!(
      "image of {width}x{height} pixels is larger than the {max_pixels} pixels the file needs"
    )));
  }
  if dec.is_animated() {
    return Err(serr("animated WebP is not allowed"));
  }
  if dec.is_lossy() {
    return Err(serr(
      "lossy WebP images are not allowed in SOG: they would corrupt the data",
    ));
  }
  // The headers above are checked, so only the pixels are left. libwebp decodes them much
  // faster than the pure-Rust decoder, which stays for WebAssembly.
  #[cfg(not(target_arch = "wasm32"))]
  let rgba = decode_pixels_libwebp(bytes, width, height)?;
  #[cfg(target_arch = "wasm32")]
  let rgba = {
    dec.set_memory_limit(max_pixels as usize * 8 + (1 << 20));
    let size = dec
      .output_buffer_size()
      .ok_or_else(|| serr("image is too large"))?;
    let mut buf = vec![0u8; size];
    dec
      .read_image(&mut buf)
      .map_err(|e| serr(format!("cannot decode WebP image: {e}")))?;
    if dec.has_alpha() {
      buf
    } else {
      let mut out = Vec::with_capacity(width as usize * height as usize * 4);
      for px in buf.chunks_exact(3) {
        out.extend_from_slice(&[px[0], px[1], px[2], 255]);
      }
      out
    }
  };
  Ok(Image {
    width,
    height,
    rgba,
  })
}

/// Decode to RGBA with libwebp. `width` and `height` come from the already validated header, and
/// libwebp itself rejects an image whose real size does not fit the buffer.
#[cfg(not(target_arch = "wasm32"))]
fn decode_pixels_libwebp(
  bytes: &[u8],
  width: u32,
  height: u32,
) -> Result<Vec<u8>, ConversionError> {
  let stride = width as usize * 4;
  let mut out = vec![0u8; stride * height as usize];
  // SAFETY: `bytes` and `out` are valid for the lengths given, and libwebp writes at most
  // `out.len()` bytes with rows `stride` apart.
  let ok = unsafe {
    libwebp_sys::WebPDecodeRGBAInto(
      bytes.as_ptr(),
      bytes.len(),
      out.as_mut_ptr(),
      out.len(),
      stride as i32,
    )
  };
  if ok.is_null() {
    return Err(serr("cannot decode WebP image"));
  }
  Ok(out)
}

/// Encode as lossless WebP.
pub fn encode(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, ConversionError> {
  assert_eq!(rgba.len(), width as usize * height as usize * 4);
  if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
    return Err(ConversionError::WriteError {
      format: "SOG".to_string(),
      message: format!("image size {width}x{height} is not supported by WebP"),
    });
  }
  encode_pixels(width, height, rgba)
}

/// libwebp: lossless, `exact` (so RGB under zero alpha survives, the channels hold data), and the
/// default search effort.
#[cfg(not(target_arch = "wasm32"))]
fn encode_pixels(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, ConversionError> {
  use libwebp_sys as w;
  let fail = |m: String| ConversionError::WriteError {
    format: "SOG".to_string(),
    message: format!("cannot encode WebP image: {m}"),
  };
  // SAFETY: the config and picture are initialised by libwebp before use, `rgba` outlives the
  // import (it is copied into the picture), and the writer owns its memory until cleared below.
  unsafe {
    let mut config = w::WebPConfig::new().map_err(|_| fail("libwebp version mismatch".into()))?;
    config.lossless = 1;
    config.quality = 50.0; // lossless: this is the search effort; 100 costs ~4x the time for 0.4% less
    config.method = 4;
    config.exact = 1;
    if w::WebPValidateConfig(&config) == 0 {
      return Err(fail("invalid encoder settings".into()));
    }
    let mut pic = w::WebPPicture::new().map_err(|_| fail("libwebp version mismatch".into()))?;
    pic.use_argb = 1;
    pic.width = width as i32;
    pic.height = height as i32;
    if w::WebPPictureImportRGBA(&mut pic, rgba.as_ptr(), (width * 4) as i32) == 0 {
      w::WebPPictureFree(&mut pic);
      return Err(fail("out of memory".into()));
    }
    let mut writer = std::mem::zeroed::<w::WebPMemoryWriter>();
    w::WebPMemoryWriterInit(&mut writer);
    pic.writer = Some(w::WebPMemoryWrite);
    pic.custom_ptr = (&mut writer as *mut w::WebPMemoryWriter).cast();
    let ok = w::WebPEncode(&config, &mut pic);
    let err = pic.error_code;
    w::WebPPictureFree(&mut pic);
    if ok == 0 {
      w::WebPMemoryWriterClear(&mut writer);
      return Err(fail(format!("libwebp error {err:?}")));
    }
    let out = std::slice::from_raw_parts(writer.mem, writer.size).to_vec();
    w::WebPMemoryWriterClear(&mut writer);
    Ok(out)
  }
}

/// The pure-Rust encoder (WebAssembly build): valid lossless WebP, but larger than libwebp's.
#[cfg(target_arch = "wasm32")]
fn encode_pixels(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, ConversionError> {
  let mut out = Vec::new();
  image_webp::WebPEncoder::new(&mut out)
    .encode(rgba, width, height, image_webp::ColorType::Rgba8)
    .map_err(|e| ConversionError::WriteError {
      format: "SOG".to_string(),
      message: format!("cannot encode WebP image: {e}"),
    })?;
  Ok(out)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn noise(w: u32, h: u32) -> Vec<u8> {
    let mut s = 0x1234_5678u32;
    (0..w * h * 4)
      .map(|_| {
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        (s >> 24) as u8
      })
      .collect()
  }

  #[test]
  fn lossless_round_trip() {
    for (w, h) in [(1, 1), (4, 4), (64, 33), (257, 5)] {
      let img = noise(w, h);
      let bytes = encode(w, h, &img).unwrap();
      assert_eq!(dimensions(&bytes).unwrap(), (w, h));
      let back = decode(&bytes, 1 << 20).unwrap();
      assert_eq!((back.width, back.height), (w, h));
      assert_eq!(back.rgba, img, "{w}x{h}");
    }
  }

  /// SOG keeps data in all four channels. This documents what the encoder does with the
  /// colour of fully transparent pixels (opacity 0 in `sh0.webp`).
  #[test]
  fn transparent_pixels_keep_their_colour() {
    let mut img = noise(32, 32);
    for px in img.chunks_exact_mut(4).step_by(3) {
      px[3] = 0;
    }
    let back = decode(&encode(32, 32, &img).unwrap(), 1 << 20).unwrap();
    assert_eq!(back.rgba, img);
  }

  #[test]
  fn rejects_oversized_and_garbage() {
    let bytes = encode(64, 64, &noise(64, 64)).unwrap();
    assert!(
      decode(&bytes, 64 * 64 - 1).is_err(),
      "pixel cap is enforced"
    );
    assert!(decode(&bytes[..bytes.len() / 2], 1 << 20).is_err());
    assert!(decode(b"not a webp", 1 << 20).is_err());
    assert!(decode(&[], 1 << 20).is_err());
    for cut in (0..bytes.len()).step_by(7) {
      let _ = decode(&bytes[..cut], 1 << 20);
    }
  }
}
