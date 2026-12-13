//! Minimal PLY header parser

use crate::ConversionError;
use std::io::{BufRead, Read};

pub(crate) fn parse_error(message: impl Into<String>) -> ConversionError {
  ConversionError::ParseError {
    format: "PLY".to_string(),
    message: message.into(),
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlyFormat {
  Ascii,
  BinaryLittleEndian,
  BinaryBigEndian,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScalarType {
  I8,
  U8,
  I16,
  U16,
  I32,
  U32,
  F32,
  F64,
}

impl ScalarType {
  pub fn parse(s: &str) -> Option<Self> {
    Some(match s {
      "char" | "int8" => Self::I8,
      "uchar" | "uint8" => Self::U8,
      "short" | "int16" => Self::I16,
      "ushort" | "uint16" => Self::U16,
      "int" | "int32" => Self::I32,
      "uint" | "uint32" => Self::U32,
      "float" | "float32" => Self::F32,
      "double" | "float64" => Self::F64,
      _ => return None,
    })
  }

  pub fn size(self) -> usize {
    match self {
      Self::I8 | Self::U8 => 1,
      Self::I16 | Self::U16 => 2,
      Self::I32 | Self::U32 | Self::F32 => 4,
      Self::F64 => 8,
    }
  }

  /// Decode one binary value (raw numeric value, no normalisation) as f32.
  pub fn decode(self, b: &[u8], big_endian: bool) -> f32 {
    macro_rules! rd {
      ($t:ty, $n:expr) => {{
        let mut a = [0u8; $n];
        a.copy_from_slice(&b[..$n]);
        if big_endian {
          <$t>::from_be_bytes(a)
        } else {
          <$t>::from_le_bytes(a)
        }
      }};
    }
    match self {
      Self::I8 => b[0] as i8 as f32,
      Self::U8 => b[0] as f32,
      Self::I16 => rd!(i16, 2) as f32,
      Self::U16 => rd!(u16, 2) as f32,
      Self::I32 => rd!(i32, 4) as f32,
      Self::U32 => rd!(u32, 4) as f32,
      Self::F32 => rd!(f32, 4),
      Self::F64 => rd!(f64, 8) as f32,
    }
  }

  /// Decode an integer-typed value exactly (floats are rejected).
  pub fn decode_u32(self, b: &[u8], big_endian: bool) -> Option<u32> {
    macro_rules! rd {
      ($t:ty, $n:expr) => {{
        let mut a = [0u8; $n];
        a.copy_from_slice(&b[..$n]);
        if big_endian {
          <$t>::from_be_bytes(a)
        } else {
          <$t>::from_le_bytes(a)
        }
      }};
    }
    Some(match self {
      Self::I8 | Self::U8 => b[0] as u32,
      Self::I16 => rd!(i16, 2) as u32,
      Self::U16 => rd!(u16, 2) as u32,
      Self::I32 => rd!(i32, 4) as u32,
      Self::U32 => rd!(u32, 4),
      Self::F32 | Self::F64 => return None,
    })
  }

  /// Parse one ASCII token. Floats parse directly so printed f32 values round-trip exactly.
  pub fn parse_ascii(self, tok: &str) -> Option<f32> {
    match self {
      Self::F32 => tok.parse::<f32>().ok(),
      Self::F64 => tok.parse::<f64>().ok().map(|v| v as f32),
      _ => tok
        .parse::<i64>()
        .ok()
        .map(|v| v as f32)
        .or_else(|| tok.parse::<f32>().ok()),
    }
  }
}

#[derive(Clone, Debug)]
pub struct Property {
  pub name: String,
  pub ty: ScalarType,
  /// Set for `property list <count_type> <item_type> name`; `ty` is then the item type.
  pub list_count: Option<ScalarType>,
}

#[derive(Clone, Debug)]
pub struct Element {
  pub name: String,
  pub count: u64,
  pub properties: Vec<Property>,
}

#[derive(Clone, Debug)]
pub struct PlyHeader {
  pub format: PlyFormat,
  pub elements: Vec<Element>,
}

/// Parse the header, leaving `r` positioned at the first byte of the body.
pub fn parse_header<R: BufRead>(r: &mut R) -> Result<PlyHeader, ConversionError> {
  const MAX_HEADER: u64 = 1 << 20;
  let mut consumed = 0u64;
  let mut raw = Vec::new();
  let mut format = None;
  let mut elements: Vec<Element> = Vec::new();
  let mut first = true;

  loop {
    raw.clear();
    let limit = (MAX_HEADER + 1).saturating_sub(consumed);
    let n = r.by_ref().take(limit).read_until(b'\n', &mut raw)?;
    consumed += n as u64;
    if n == 0 {
      return Err(parse_error(
        "unexpected end of file in header (no end_header)",
      ));
    }
    if consumed > MAX_HEADER {
      return Err(parse_error("header too large; not a PLY file?"));
    }
    let line = std::str::from_utf8(&raw)
      .map_err(|_| parse_error("header is not valid text; not a PLY file?"))?;
    let line = line.trim();

    if first {
      if line != "ply" {
        return Err(parse_error("missing 'ply' magic; not a PLY file"));
      }
      first = false;
      continue;
    }

    let parts: Vec<&str> = line.split_whitespace().collect();
    match parts.as_slice() {
      [] | ["comment", ..] | ["obj_info", ..] => {}
      ["format", f, _version] => {
        format = Some(match *f {
          "ascii" => PlyFormat::Ascii,
          "binary_little_endian" => PlyFormat::BinaryLittleEndian,
          "binary_big_endian" => PlyFormat::BinaryBigEndian,
          other => return Err(parse_error(format!("unknown PLY format '{other}'"))),
        });
      }
      ["element", name, count] => {
        let count = count
          .parse::<u64>()
          .map_err(|_| parse_error(format!("bad element count '{count}'")))?;
        elements.push(Element {
          name: name.to_string(),
          count,
          properties: Vec::new(),
        });
      }
      ["property", "list", count_ty, item_ty, name] => {
        let el = elements
          .last_mut()
          .ok_or_else(|| parse_error("property before any element"))?;
        let count_ty = ScalarType::parse(count_ty)
          .ok_or_else(|| parse_error(format!("unknown type '{count_ty}'")))?;
        let ty = ScalarType::parse(item_ty)
          .ok_or_else(|| parse_error(format!("unknown type '{item_ty}'")))?;
        el.properties.push(Property {
          name: name.to_string(),
          ty,
          list_count: Some(count_ty),
        });
      }
      ["property", ty, name] => {
        let el = elements
          .last_mut()
          .ok_or_else(|| parse_error("property before any element"))?;
        let ty =
          ScalarType::parse(ty).ok_or_else(|| parse_error(format!("unknown type '{ty}'")))?;
        el.properties.push(Property {
          name: name.to_string(),
          ty,
          list_count: None,
        });
      }
      ["end_header"] => break,
      _ => return Err(parse_error(format!("unrecognised header line '{line}'"))),
    }
  }

  let format = format.ok_or_else(|| parse_error("header has no 'format' line"))?;
  Ok(PlyHeader { format, elements })
}

/// Write the standard 3DGS vertex header for a store of `count` splats with `sh_degree`.
/// `normals` adds the `nx ny nz` columns of the original 3DGS files (always zero).
pub fn write_vertex_header<W: std::io::Write>(
  w: &mut W,
  format: &str,
  count: u64,
  sh_degree: u32,
  normals: bool,
) -> std::io::Result<()> {
  writeln!(w, "ply")?;
  writeln!(w, "format {format} 1.0")?;
  writeln!(w, "element vertex {count}")?;
  let first: &[&str] = if normals {
    &["x", "y", "z", "nx", "ny", "nz"]
  } else {
    &["x", "y", "z"]
  };
  for p in first.iter().chain(&["f_dc_0", "f_dc_1", "f_dc_2"]) {
    writeln!(w, "property float {p}")?;
  }
  for i in 0..crate::record::sh_rest_len(sh_degree) {
    writeln!(w, "property float f_rest_{i}")?;
  }
  for p in [
    "opacity", "scale_0", "scale_1", "scale_2", "rot_0", "rot_1", "rot_2", "rot_3",
  ] {
    writeln!(w, "property float {p}")?;
  }
  writeln!(w, "end_header")
}
