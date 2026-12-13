//! PLY importer: decodes vertices straight into a [`SplatStore`], batch by batch.
//! Only one batch of vertices is ever held in RAM besides the store itself.

use super::header::{PlyFormat, PlyHeader, ScalarType, parse_error, parse_header};
use crate::ConversionError;
use crate::StreamImporter;
use crate::formats::plan::{Plan, build_plan};
use crate::record::{SplatBlock, batch_len};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use std::io::{BufRead, BufReader, Read};

/// Imports binary (little/big endian), ASCII and compressed PLY. See [`crate::StreamImporter`].
pub struct PlyImporter;

fn skip_bytes<R: Read>(r: &mut R, n: u64) -> Result<(), ConversionError> {
  let copied = std::io::copy(&mut r.take(n), &mut std::io::sink())?;
  if copied != n {
    return Err(parse_error("file truncated while skipping an element"));
  }
  Ok(())
}

/// Skip a whole non-vertex element that precedes the vertices.
pub(crate) fn skip_element<R: BufRead>(
  r: &mut R,
  format: PlyFormat,
  e: &super::header::Element,
) -> Result<(), ConversionError> {
  match format {
    PlyFormat::Ascii => {
      let mut line = String::new();
      for _ in 0..e.count {
        line.clear();
        if r.read_line(&mut line)? == 0 {
          return Err(parse_error("file truncated while skipping an element"));
        }
      }
    }
    _ => {
      let be = format == PlyFormat::BinaryBigEndian;
      let fixed: Option<usize> = e.properties.iter().try_fold(0usize, |acc, p| {
        p.list_count.is_none().then(|| acc + p.ty.size())
      });
      if let Some(stride) = fixed {
        let total = e
          .count
          .checked_mul(stride as u64)
          .ok_or_else(|| parse_error(format!("element '{}' is too large", e.name)))?;
        skip_bytes(r, total)?;
      } else {
        for _ in 0..e.count {
          for p in &e.properties {
            match p.list_count {
              None => skip_bytes(r, p.ty.size() as u64)?,
              Some(ct) => {
                let mut b = [0u8; 8];
                r.read_exact(&mut b[..ct.size()])?;
                let n = ct.decode(&b, be) as u64;
                skip_bytes(r, n * p.ty.size() as u64)?;
              }
            }
          }
        }
      }
    }
  }
  Ok(())
}

fn build_vertex_plan(vertex: &super::header::Element) -> Result<Plan, ConversionError> {
  if vertex.properties.iter().any(|p| p.list_count.is_some()) {
    return Err(parse_error(
      "list properties in the vertex element are not supported",
    ));
  }
  let names: Vec<&str> = vertex.properties.iter().map(|p| p.name.as_str()).collect();
  build_plan(&names).map_err(parse_error)
}

fn truncated(read: u64, expected: u64) -> ConversionError {
  parse_error(format!(
    "file truncated: header declares {expected} vertices but only {read} were found"
  ))
}

impl StreamImporter for PlyImporter {
  fn import_splats<R: Read, S: ScratchBuffer>(
    reader: R,
    scratch: S,
  ) -> Result<SplatStore<S>, ConversionError> {
    let mut r = BufReader::with_capacity(1 << 16, reader);
    let header: PlyHeader = parse_header(&mut r)?;

    if header.elements.iter().any(|e| e.name == "chunk") {
      return super::compressed_streaming::import_compressed(&mut r, &header, scratch);
    }
    let vi = header
      .elements
      .iter()
      .position(|e| e.name == "vertex")
      .ok_or_else(|| parse_error("missing \"vertex\" element"))?;
    for e in &header.elements[..vi] {
      skip_element(&mut r, header.format, e)?;
    }

    let vertex = &header.elements[vi];
    if vertex.properties.is_empty() && vertex.count > 0 {
      return Err(parse_error("the vertex element has no properties"));
    }
    let plan = build_vertex_plan(vertex)?;
    let mut store = SplatStore::new(scratch, plan.sh_degree);
    let mut block = SplatBlock::new(plan.sh_degree);
    let batch = batch_len(plan.sh_degree);

    match header.format {
      PlyFormat::Ascii => {
        let types: Vec<ScalarType> = vertex.properties.iter().map(|p| p.ty).collect();
        let mut line = String::new();
        let mut done = 0u64;
        while done < vertex.count {
          block.clear();
          while done < vertex.count && block.len() < batch {
            line.clear();
            if r.read_line(&mut line)? == 0 {
              return Err(truncated(done, vertex.count));
            }
            if line.trim().is_empty() {
              continue;
            }
            let toks: Vec<&str> = line.split_whitespace().collect();
            if toks.len() < types.len() {
              return Err(parse_error(format!(
                "vertex {done} has {} values, expected {}",
                toks.len(),
                types.len()
              )));
            }
            let s = block.push_zeroed();
            s.0.copy_from_slice(&plan.template);
            for (dst, slot) in plan.slots.iter().enumerate() {
              if let Some(p) = slot {
                s.0[dst] = types[*p]
                  .parse_ascii(toks[*p])
                  .ok_or_else(|| parse_error(format!("vertex {done}: bad value '{}'", toks[*p])))?;
              }
            }
            done += 1;
          }
          store.append_block(&block)?;
        }
      }
      fmt => {
        let be = fmt == PlyFormat::BinaryBigEndian;
        let mut offsets = Vec::with_capacity(vertex.properties.len());
        let mut stride = 0usize;
        for p in &vertex.properties {
          offsets.push(stride);
          stride += p.ty.size();
        }
        let slots: Vec<Option<(usize, ScalarType)>> = plan
          .slots
          .iter()
          .map(|s| s.map(|p| (offsets[p], vertex.properties[p].ty)))
          .collect();

        let mut buf = vec![0u8; batch * stride.max(1)];
        let mut done = 0u64;
        while done < vertex.count {
          let n = (vertex.count - done).min(batch as u64) as usize;
          let bytes = &mut buf[..n * stride];
          if let Err(e) = r.read_exact(bytes) {
            return Err(if e.kind() == std::io::ErrorKind::UnexpectedEof {
              truncated(done, vertex.count)
            } else {
              e.into()
            });
          }
          block.clear();
          for rec in bytes.chunks_exact(stride.max(1)).take(n) {
            let s = block.push_zeroed();
            s.0.copy_from_slice(&plan.template);
            for (dst, slot) in slots.iter().enumerate() {
              if let Some((off, ty)) = slot {
                s.0[dst] = ty.decode(&rec[*off..], be);
              }
            }
          }
          store.append_block(&block)?;
          done += n as u64;
        }
      }
    }

    store.flush()?;
    Ok(store)
  }
}
