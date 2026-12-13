use crate::formats::plan::build_plan;
use crate::record::{SplatBlock, sh_rest_len};
use crate::scratch::ScratchBuffer;
use crate::store::SplatStore;
use crate::{ConversionError, Exporter, GaussianSplat, Importer, Scene, StreamExporter, StreamImporter};
use csv::{ReaderBuilder, WriterBuilder};
use std::io::{Read, Write};

pub struct CsvImporter;
pub struct CsvExporter;

// --- Exporter ---

impl Exporter for CsvExporter {
  fn export(scene: &Scene, writer: &mut impl Write) -> Result<(), ConversionError> {
    let mut wtr = WriterBuilder::new().from_writer(writer);

    // Header

    // Create a Vec<String> to ensure ownership of all header names.
    let mut headers: Vec<String> = vec![
      "x", "y", "z", "nx", "ny", "nz", "f_dc_0", "f_dc_1", "f_dc_2", "opacity", "scale_0",
      "scale_1", "scale_2", "rot_0", "rot_1", "rot_2", "rot_3",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    for i in 0..45 {
      headers.push(format!("f_rest_{}", i));
    }

    wtr
      .write_record(&headers)
      .map_err(|e| ConversionError::WriteError {
        format: "CSV".to_string(),
        message: e.to_string(),
      })?;

    // Write splat data
    for splat in &scene.splats {
      let mut record = Vec::new();

      record.push(splat.position[0].to_string());
      record.push(splat.position[1].to_string());
      record.push(splat.position[2].to_string());

      record.push(splat.normal[0].to_string());
      record.push(splat.normal[1].to_string());
      record.push(splat.normal[2].to_string());

      record.push(splat.spherical_harmonics_dc[0].to_string());
      record.push(splat.spherical_harmonics_dc[1].to_string());
      record.push(splat.spherical_harmonics_dc[2].to_string());

      record.push(splat.opacity.to_string());

      record.push(splat.scale[0].to_string());
      record.push(splat.scale[1].to_string());
      record.push(splat.scale[2].to_string());

      record.push(splat.rotation[0].to_string());
      record.push(splat.rotation[1].to_string());
      record.push(splat.rotation[2].to_string());
      record.push(splat.rotation[3].to_string());

      // Pad SH Rest data to ensure consistent column count
      let mut sh_rest_padded = splat.spherical_harmonics_rest.clone();
      sh_rest_padded.resize(45, 0.0);
      for val in sh_rest_padded {
        record.push(val.to_string());
      }

      wtr
        .write_record(&record)
        .map_err(|e| ConversionError::WriteError {
          format: "CSV".to_string(),
          message: e.to_string(),
        })?;
    }

    wtr.flush().map_err(|e| ConversionError::WriteError {
      format: "CSV".to_string(),
      message: e.to_string(),
    })?;
    Ok(())
  }
}

// --- Importer ---

impl Importer for CsvImporter {
  fn import(reader: &mut impl Read) -> Result<Scene, ConversionError> {
    let mut rdr = ReaderBuilder::new().has_headers(true).from_reader(reader);
    let mut splats = Vec::new();

    let parse_f32 = |field: &str, col_name: &str| -> Result<f32, ConversionError> {
      field
        .parse::<f32>()
        .map_err(|_| ConversionError::ParseError {
          format: "CSV".to_string(),
          message: format!(
            "Could not parse field '{}' as f32 for column {}",
            field, col_name
          ),
        })
    };

    for result in rdr.records() {
      let record = result.map_err(|e| ConversionError::ParseError {
        format: "CSV".to_string(),
        message: e.to_string(),
      })?;

      if record.len() < 17 + 45 {
        return Err(ConversionError::ParseError {
          format: "CSV".to_string(),
          message: "Row has insufficient columns.".to_string(),
        });
      }

      let mut sh_rest = Vec::with_capacity(45);
      for i in 0..45 {
        sh_rest.push(parse_f32(&record[17 + i], &format!("f_rest_{}", i))?);
      }

      let splat = GaussianSplat {
        position: [
          parse_f32(&record[0], "x")?,
          parse_f32(&record[1], "y")?,
          parse_f32(&record[2], "z")?,
        ],
        normal: [
          parse_f32(&record[3], "nx")?,
          parse_f32(&record[4], "ny")?,
          parse_f32(&record[5], "nz")?,
        ],
        spherical_harmonics_dc: [
          parse_f32(&record[6], "f_dc_0")?,
          parse_f32(&record[7], "f_dc_1")?,
          parse_f32(&record[8], "f_dc_2")?,
        ],
        opacity: parse_f32(&record[9], "opacity")?,
        scale: [
          parse_f32(&record[10], "scale_0")?,
          parse_f32(&record[11], "scale_1")?,
          parse_f32(&record[12], "scale_2")?,
        ],
        rotation: [
          parse_f32(&record[13], "rot_0")?,
          parse_f32(&record[14], "rot_1")?,
          parse_f32(&record[15], "rot_2")?,
          parse_f32(&record[16], "rot_3")?,
        ],
        spherical_harmonics_rest: sh_rest,
      };
      splats.push(splat);
    }

    Ok(Scene { splats })
  }
}

// --- STREAMING (scratch-buffer based) ---
//
// Columns are matched by header name (any order). SH degree comes from the number of
// `f_rest_*` columns, exactly like PLY.

fn csv_parse_err(message: impl Into<String>) -> ConversionError {
  ConversionError::ParseError { format: "CSV".to_string(), message: message.into() }
}

impl StreamImporter for CsvImporter {
  fn import_splats<R: Read, S: ScratchBuffer>(reader: R, scratch: S) -> Result<SplatStore<S>, ConversionError> {
    let mut rdr = ReaderBuilder::new().has_headers(true).from_reader(reader);
    let headers = rdr.headers().map_err(|e| csv_parse_err(e.to_string()))?.clone();
    let names: Vec<&str> = headers.iter().map(str::trim).collect();
    if !names.contains(&"x") {
      return Err(csv_parse_err("header has no 'x' column; not a splat CSV"));
    }
    let plan = build_plan(&names).map_err(csv_parse_err)?;

    const BATCH: usize = 4096;
    let mut store = SplatStore::new(scratch, plan.sh_degree);
    let mut block = SplatBlock::new(plan.sh_degree);
    let mut rec = csv::StringRecord::new();
    let mut row = 0u64;
    loop {
      let more = rdr.read_record(&mut rec).map_err(|e| csv_parse_err(e.to_string()))?;
      if more {
        row += 1;
        if rec.len() < names.len() {
          return Err(csv_parse_err(format!("row {row} has {} columns, expected {}", rec.len(), names.len())));
        }
        let s = block.push_zeroed();
        s.0.copy_from_slice(&plan.template);
        for (dst, slot) in plan.slots.iter().enumerate() {
          if let Some(col) = slot {
            let f = rec[*col].trim();
            s.0[dst] = f.parse::<f32>().map_err(|_| {
              csv_parse_err(format!("row {row}: could not parse '{f}' as f32 for column {}", names[*col]))
            })?;
          }
        }
      }
      if block.len() >= BATCH || (!more && !block.is_empty()) {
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
  fn export_splats<S: ScratchBuffer, W: Write>(store: &SplatStore<S>, mut writer: W) -> Result<(), ConversionError> {
    use crate::record::{OPACITY, ROTATION, SCALE, SH_DC};
    use std::fmt::Write as _;
    let werr = |e: std::io::Error| ConversionError::WriteError { format: "CSV".to_string(), message: e.to_string() };
    let degree = store.sh_degree();
    let n_rest = sh_rest_len(degree);

    let mut line = String::from("x,y,z,nx,ny,nz,f_dc_0,f_dc_1,f_dc_2,opacity,scale_0,scale_1,scale_2,rot_0,rot_1,rot_2,rot_3");
    for i in 0..n_rest {
      let _ = write!(line, ",f_rest_{i}");
    }
    line.push('\n');
    writer.write_all(line.as_bytes()).map_err(werr)?;

    let per_channel = n_rest / 3;
    store.for_each_chunk(1024, |block| {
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
        f[ROTATION..ROTATION + 4].iter().for_each(|&v| put(v, &mut line));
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
