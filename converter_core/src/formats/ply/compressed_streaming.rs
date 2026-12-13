//! Streaming importer for PlayCanvas-style compressed PLY (`chunk` / `vertex` / `sh` elements).
//! Chunk bounds (small) are held in RAM; vertices and SH go straight into the store.

use super::header::{Element, PlyFormat, PlyHeader, ScalarType};
use super::importer::skip_element;
use crate::ConversionError;
use crate::record::{
  MAX_PACKED_SH_DEGREE, SH_REST, SplatBlock, batch_len, exact_sh_degree_for_rest_len, sh_rest_len,
};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use std::io::{BufRead, Read};

const CHUNK_SIZE: usize = 256;
const SH_C0: f32 = 0.28209479177387814;

fn cerr(message: impl Into<String>) -> ConversionError {
  ConversionError::ParseError {
    format: "PLY (Compressed)".to_string(),
    message: message.into(),
  }
}

/// Unpacks an 11-10-11 bit value (x in MSB) into normalized [0,1] floats.
fn unpack_111011(v: u32) -> (f32, f32, f32) {
  (
    ((v >> 21) & 0x7FF) as f32 / 2047.0,
    ((v >> 11) & 0x3FF) as f32 / 1023.0,
    (v & 0x7FF) as f32 / 2047.0,
  )
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
  a + (b - a) * t
}

fn prop_layout(e: &Element) -> Result<(Vec<usize>, usize), ConversionError> {
  let mut offs = Vec::new();
  let mut stride = 0;
  for p in &e.properties {
    if p.list_count.is_some() {
      return Err(cerr(format!(
        "list property '{}' in element '{}' is not supported",
        p.name, e.name
      )));
    }
    offs.push(stride);
    stride += p.ty.size();
  }
  Ok((offs, stride))
}

fn find(e: &Element, name: &str) -> Result<usize, ConversionError> {
  e.properties
    .iter()
    .position(|p| p.name == name)
    .ok_or_else(|| cerr(format!("element '{}' has no property '{name}'", e.name)))
}

fn truncated(what: &str) -> ConversionError {
  cerr(format!("file truncated while reading {what}"))
}

fn read_exact<R: Read>(r: &mut R, buf: &mut [u8], what: &str) -> Result<(), ConversionError> {
  r.read_exact(buf).map_err(|e| {
    if e.kind() == std::io::ErrorKind::UnexpectedEof {
      truncated(what)
    } else {
      e.into()
    }
  })
}

pub(crate) fn import_compressed<R: BufRead, S: ScratchBuffer>(
  r: &mut R,
  header: &PlyHeader,
  scratch: S,
) -> Result<SplatStore<S>, ConversionError> {
  if header.format == PlyFormat::Ascii {
    return Err(cerr("ASCII compressed PLY is not supported"));
  }
  let be = header.format == PlyFormat::BinaryBigEndian;

  let ci = header
    .elements
    .iter()
    .position(|e| e.name == "chunk")
    .unwrap();
  let vi = header
    .elements
    .iter()
    .position(|e| e.name == "vertex")
    .ok_or_else(|| cerr("missing 'vertex' element"))?;
  if ci > vi {
    return Err(cerr("'chunk' element must come before 'vertex'"));
  }
  let si = header.elements.iter().position(|e| e.name == "sh");
  if si.is_some_and(|s| s < vi) {
    return Err(cerr("'sh' element must come after 'vertex'"));
  }

  // SH degree from the sh element (f_rest_0..n-1, uchar, channel-major).
  let mut sh_degree = 0;
  if let Some(si) = si {
    let e = &header.elements[si];
    for i in 0..e.properties.len() {
      let p = &e.properties[find(e, &format!("f_rest_{i}"))?];
      if p.ty != ScalarType::U8 {
        return Err(cerr("sh properties must be uchar"));
      }
    }
    if e.properties.len()
      != e
        .properties
        .iter()
        .filter(|p| p.name.starts_with("f_rest_"))
        .count()
    {
      return Err(cerr("sh element may only contain f_rest_* properties"));
    }
    sh_degree = exact_sh_degree_for_rest_len(e.properties.len()).ok_or_else(|| {
      cerr(format!(
        "{} sh properties is not a valid SH coefficient count",
        e.properties.len()
      ))
    })?;
    if sh_degree > MAX_PACKED_SH_DEGREE {
      return Err(cerr(format!(
        "SH degree {sh_degree} is not supported (compressed PLY stores at most degree {MAX_PACKED_SH_DEGREE})"
      )));
    }
    if e.count != header.elements[vi].count {
      return Err(cerr(format!(
        "'sh' has {} rows but 'vertex' has {}",
        e.count, header.elements[vi].count
      )));
    }
  }

  // Chunk bounds.
  const CHUNK_PROPS: [&str; 18] = [
    "min_x",
    "min_y",
    "min_z",
    "max_x",
    "max_y",
    "max_z",
    "min_scale_x",
    "min_scale_y",
    "min_scale_z",
    "max_scale_x",
    "max_scale_y",
    "max_scale_z",
    "min_r",
    "min_g",
    "min_b",
    "max_r",
    "max_g",
    "max_b",
  ];
  let mut chunks: Vec<[f32; 18]> = Vec::new();
  let mut store: Option<SplatStore<S>> = Some(SplatStore::new(scratch, sh_degree));
  let mut vertex_count = 0u64;

  for (ei, e) in header.elements.iter().enumerate() {
    if ei == ci {
      let (offs, stride) = prop_layout(e)?;
      let mut cols = [0usize; 18];
      for (k, n) in CHUNK_PROPS.iter().enumerate() {
        cols[k] = find(e, n)?;
      }
      let mut row = vec![0u8; stride];
      for _ in 0..e.count {
        read_exact(r, &mut row, "chunk bounds")?;
        let mut c = [0f32; 18];
        for k in 0..18 {
          c[k] = e.properties[cols[k]].ty.decode(&row[offs[cols[k]]..], be);
        }
        chunks.push(c);
      }
    } else if ei == vi {
      vertex_count = e.count;
      if (chunks.len() as u64) * (CHUNK_SIZE as u64) < e.count {
        return Err(cerr("vertex index out of bounds for chunks"));
      }
      let (offs, stride) = prop_layout(e)?;
      let col = |n: &str| -> Result<(usize, ScalarType), ConversionError> {
        let i = find(e, n)?;
        if e.properties[i].ty.decode_u32(&[0; 8], false).is_none() {
          return Err(cerr(format!("property '{n}' must be an integer type")));
        }
        Ok((offs[i], e.properties[i].ty))
      };
      let (pp, rp, sp, cp) = (
        col("packed_position")?,
        col("packed_rotation")?,
        col("packed_scale")?,
        col("packed_color")?,
      );
      let u = |rec: &[u8], (o, t): (usize, ScalarType)| t.decode_u32(&rec[o..], be).unwrap();

      let st = store.as_mut().unwrap();
      let mut block = SplatBlock::new(sh_degree);
      let mut buf = vec![0u8; batch_len(sh_degree) * stride.max(1)];
      let mut done = 0u64;
      while done < e.count {
        let n = (e.count - done).min(batch_len(sh_degree) as u64) as usize;
        read_exact(r, &mut buf[..n * stride], "vertices")?;
        block.clear();
        for (j, rec) in buf[..n * stride].chunks_exact(stride.max(1)).enumerate() {
          let chunk = &chunks[(done as usize + j) / CHUNK_SIZE];
          let mut s = block.push_zeroed();

          let (nx, ny, nz) = unpack_111011(u(rec, pp));
          s.set_position([
            lerp(chunk[0], chunk[3], nx),
            lerp(chunk[1], chunk[4], ny),
            lerp(chunk[2], chunk[5], nz),
          ]);

          let (sx, sy, sz) = unpack_111011(u(rec, sp));
          s.set_scale([
            lerp(chunk[6], chunk[9], sx),
            lerp(chunk[7], chunk[10], sy),
            lerp(chunk[8], chunk[11], sz),
          ]);

          // R:G:B:A, R in MSB. RGB = f_dc * SH_C0 + 0.5, A = sigmoid(opacity).
          let pc = u(rec, cp);
          let (cr, cg, cb, ca) = (
            ((pc >> 24) & 0xFF) as f32 / 255.0,
            ((pc >> 16) & 0xFF) as f32 / 255.0,
            ((pc >> 8) & 0xFF) as f32 / 255.0,
            (pc & 0xFF) as f32 / 255.0,
          );
          s.set_sh_dc([
            (lerp(chunk[12], chunk[15], cr) - 0.5) / SH_C0,
            (lerp(chunk[13], chunk[16], cg) - 0.5) / SH_C0,
            (lerp(chunk[14], chunk[17], cb) - 0.5) / SH_C0,
          ]);
          let a = ca.clamp(1.0 / 255.0 * 0.5, 1.0 - 1.0 / 255.0 * 0.5);
          s.set_opacity((a / (1.0 - a)).ln());

          // 2-bit largest index, then three 10-bit values (w,x,y,z order).
          let pr = u(rec, rp);
          let sqrt2 = std::f32::consts::SQRT_2;
          let comp = |shift: u32| (((pr >> shift) & 1023) as f32 / 1023.0 - 0.5) * sqrt2;
          let (qa, qb, qc) = (comp(20), comp(10), comp(0));
          let m = (1.0 - (qa * qa + qb * qb + qc * qc)).max(0.0).sqrt();
          s.set_rotation(match pr >> 30 {
            0 => [m, qa, qb, qc],
            1 => [qa, m, qb, qc],
            2 => [qa, qb, m, qc],
            _ => [qa, qb, qc, m],
          });
        }
        st.append_block(&block)?;
        done += n as u64;
      }
    } else if Some(ei) == si {
      let st = store.as_mut().unwrap();
      let (_, stride) = prop_layout(e)?;
      if e.count != vertex_count {
        return Err(cerr(format!(
          "'sh' has {} rows but 'vertex' has {vertex_count}",
          e.count
        )));
      }
      // Rows are f_rest_0..n-1 in file order; match them to indices by name.
      let order: Vec<usize> = (0..e.properties.len())
        .map(|i| find(e, &format!("f_rest_{i}")))
        .collect::<Result<_, _>>()?;
      let per_channel = e.properties.len() / 3;
      let mut block = SplatBlock::new(sh_degree);
      let mut buf = vec![0u8; batch_len(sh_degree) * stride.max(1)];
      let mut done = 0u64;
      while done < e.count {
        let n = (e.count - done).min(batch_len(sh_degree) as u64) as usize;
        read_exact(r, &mut buf[..n * stride], "sh data")?;
        st.flush()?;
        st.read_range(done, n, &mut block)?;
        for (j, rec) in buf[..n * stride].chunks_exact(stride.max(1)).enumerate() {
          let s = block.get_mut(j);
          let rest = &mut s.0[SH_REST..];
          debug_assert_eq!(rest.len(), sh_rest_len(sh_degree));
          for c in 0..3 {
            for k in 0..per_channel {
              let byte = rec[order[c * per_channel + k]];
              rest[k * 3 + c] = ((byte as f32 + 0.5) / 256.0 - 0.5) * 8.0;
            }
          }
        }
        st.write_range(done, &block)?;
        done += n as u64;
      }
    } else if ei < vi || (ei > vi && si.is_some_and(|s| ei < s)) {
      skip_element(r, header.format, e)?;
    }
  }

  let mut st = store.unwrap();
  st.flush()?;
  Ok(st)
}
