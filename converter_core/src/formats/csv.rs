use crate::formats::plan::build_plan;
use crate::record::{SplatBlock, batch_len, sh_rest_len};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use crate::{ConversionError, StreamExporter, StreamImporter};
use csv::ReaderBuilder;
use std::io::{Read, Write};

pub struct CsvImporter;
pub struct CsvExporter;

// --- STREAMING (scratch-buffer based) ---
//
// Columns are matched by header name (any order). SH degree comes from the number of
// `f_rest_*` columns, exactly like PLY.

fn csv_parse_err(message: impl Into<String>) -> ConversionError {
  ConversionError::ParseError {
    format: "CSV".to_string(),
    message: message.into(),
  }
}

impl StreamImporter for CsvImporter {
  fn import_splats<R: Read, S: ScratchBuffer>(
    reader: R,
    scratch: S,
  ) -> Result<SplatStore<S>, ConversionError> {
    let mut rdr = ReaderBuilder::new().has_headers(true).from_reader(reader);
    let headers = rdr
      .headers()
      .map_err(|e| csv_parse_err(e.to_string()))?
      .clone();
    let names: Vec<&str> = headers.iter().map(str::trim).collect();
    if !names.contains(&"x") {
      return Err(csv_parse_err("header has no 'x' column; not a splat CSV"));
    }
    let plan = build_plan(&names).map_err(csv_parse_err)?;

    let batch = batch_len(plan.sh_degree);
    let mut store = SplatStore::new(scratch, plan.sh_degree);
    let mut block = SplatBlock::new(plan.sh_degree);
    let mut rec = csv::StringRecord::new();
    let mut row = 0u64;
    loop {
      let more = rdr
        .read_record(&mut rec)
        .map_err(|e| csv_parse_err(e.to_string()))?;
      if more {
        row += 1;
        if rec.len() < names.len() {
          return Err(csv_parse_err(format!(
            "row {row} has {} columns, expected {}",
            rec.len(),
            names.len()
          )));
        }
        let s = block.push_zeroed();
        s.0.copy_from_slice(&plan.template);
        for (dst, slot) in plan.slots.iter().enumerate() {
          if let Some(col) = slot {
            let f = rec[*col].trim();
            s.0[dst] = f.parse::<f32>().map_err(|_| {
              csv_parse_err(format!(
                "row {row}: could not parse '{f}' as f32 for column {}",
                names[*col]
              ))
            })?;
          }
        }
      }
      if block.len() >= batch || (!more && !block.is_empty()) {
        store.append_block(&block)?;
        block.clear();
      }
      if !more {
        break;
      }
    }
    store.flush()?;
    Ok(store)
  }
}

impl StreamExporter for CsvExporter {
  fn export_splats<S: ScratchBuffer, W: Write>(
    store: &SplatStore<S>,
    mut writer: W,
  ) -> Result<(), ConversionError> {
    use crate::record::{OPACITY, ROTATION, SCALE, SH_DC};
    use std::fmt::Write as _;
    let werr = |e: std::io::Error| ConversionError::WriteError {
      format: "CSV".to_string(),
      message: e.to_string(),
    };
    let degree = store.sh_degree();
    let n_rest = sh_rest_len(degree);

    let mut line = String::from(
      "x,y,z,nx,ny,nz,f_dc_0,f_dc_1,f_dc_2,opacity,scale_0,scale_1,scale_2,rot_0,rot_1,rot_2,rot_3",
    );
    for i in 0..n_rest {
      let _ = write!(line, ",f_rest_{i}");
    }
    line.push('\n');
    writer.write_all(line.as_bytes()).map_err(werr)?;

    let per_channel = n_rest / 3;
    store.for_each_chunk(batch_len(degree).min(1024), |block| {
      line.clear();
      for s in block.iter() {
        let f = s.0;
        let mut first = true;
        let mut put = |v: f32, out: &mut String| {
          if !first {
            out.push(',');
          }
          first = false;
          let _ = write!(out, "{v}");
        };
        f[..3].iter().for_each(|&v| put(v, &mut line));
        (0..3).for_each(|_| put(0.0, &mut line)); // normals
        f[SH_DC..SH_DC + 3].iter().for_each(|&v| put(v, &mut line));
        put(f[OPACITY], &mut line);
        f[SCALE..SCALE + 3].iter().for_each(|&v| put(v, &mut line));
        f[ROTATION..ROTATION + 4]
          .iter()
          .for_each(|&v| put(v, &mut line));
        let rest = s.sh_rest();
        for c in 0..3 {
          for k in 0..per_channel {
            put(rest[k * 3 + c], &mut line);
          }
        }
        line.push('\n');
      }
      writer.write_all(line.as_bytes()).map_err(werr)
    })?;
    writer.flush().map_err(werr)
  }
}
