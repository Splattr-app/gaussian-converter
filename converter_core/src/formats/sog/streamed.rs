//! Streamed SOG: `lod-meta.json` plus one SOG folder per chunk, with a spatial tree whose leaves
//! point at runs of splats inside the chunks.
//!
//! This writer never decimates. The caller supplies every LOD level as its own scene (level 0 is
//! the most detailed); the writer only decides how the space is cut into leaves and how the
//! leaves are packed into chunk files.
//!
//! The index layout follows the PlayCanvas "streamed SOG" page. It was written from the page
//! alone and has not been checked against files from other tools.

use super::export::{SogOptions, export_sog};
use super::import::{import_into, read_meta};
use super::meta::{Meta, serr};
use super::{Effort, Progress};
use crate::ConversionError;
use crate::fileset::{FileSink, FileSource, MemFiles, join_name};
use crate::morton::morton;
use crate::record::{SplatBlock, batch_len};
use crate::scratch::{MemScratch, ScratchBuffer};
use crate::store::SplatStore;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const MAX_DEPTH: usize = 64;
const MAX_NODES: usize = 1 << 22;
const MAX_FILES: usize = 1 << 16;
const MAX_LEVELS: usize = 64;
pub const INDEX_NAME: &str = "lod-meta.json";

// ------------------------------------------------------------------ import

struct Run {
  file: usize,
  offset: u64,
  count: u64,
}

fn walk(
  node: &Value,
  level: &str,
  depth: usize,
  seen: &mut usize,
  runs: &mut Vec<Run>,
) -> Result<(), ConversionError> {
  if depth > MAX_DEPTH {
    return Err(serr("lod-meta.json: tree is too deep"));
  }
  *seen += 1;
  if *seen > MAX_NODES {
    return Err(serr("lod-meta.json: tree has too many nodes"));
  }
  if let Some(ch) = node.get("children") {
    let ch = ch
      .as_array()
      .ok_or_else(|| serr("'children' must be an array"))?;
    for c in ch {
      walk(c, level, depth + 1, seen, runs)?;
    }
  } else if let Some(l) = node.get("lods").and_then(|l| l.get(level)) {
    let n = |k: &str| {
      l.get(k)
        .and_then(Value::as_u64)
        .ok_or_else(|| serr(format!("lods entry has no integer '{k}'")))
    };
    runs.push(Run {
      file: n("file")? as usize,
      offset: n("offset")?,
      count: n("count")?,
    });
  }
  Ok(())
}

/// Read one LOD level (0 = most detailed) of a streamed dataset, plus the environment if asked.
pub fn import_streamed<S: ScratchBuffer>(
  src: &mut dyn FileSource,
  lod: u32,
  include_environment: bool,
  scratch: S,
) -> Result<SplatStore<S>, ConversionError> {
  let index = src.read(INDEX_NAME)?;
  if index.len() > super::meta::MAX_META_BYTES {
    return Err(serr("lod-meta.json is too large"));
  }
  let root: Value =
    serde_json::from_slice(&index).map_err(|e| serr(format!("invalid lod-meta.json: {e}")))?;
  if let Some(v) = root.get("version").and_then(Value::as_u64) {
    if v > 1 {
      return Err(serr(format!("unsupported streamed SOG version {v}")));
    }
  }
  let names: Vec<String> = root
    .get("filenames")
    .and_then(Value::as_array)
    .ok_or_else(|| serr("lod-meta.json has no 'filenames'"))?
    .iter()
    .map(|v| {
      v.as_str()
        .map(str::to_string)
        .ok_or_else(|| serr("file names must be strings"))
    })
    .collect::<Result<_, _>>()?;
  if names.len() > MAX_FILES {
    return Err(serr("lod-meta.json lists too many files"));
  }
  let levels = root.get("lodLevels").and_then(Value::as_u64).unwrap_or(1);
  if lod as u64 >= levels.max(1) {
    return Err(serr(format!(
      "LOD {lod} requested but the dataset has {levels} level(s)"
    )));
  }
  let tree = root
    .get("tree")
    .ok_or_else(|| serr("lod-meta.json has no 'tree'"))?;
  let mut runs = Vec::new();
  walk(tree, &lod.to_string(), 0, &mut 0, &mut runs)?;
  if runs.is_empty() {
    return Err(serr(format!("no splats at LOD {lod}")));
  }

  // Which chunk files, and what each one must hold at least.
  let mut need: BTreeMap<usize, u64> = BTreeMap::new();
  for r in &runs {
    if r.file >= names.len() {
      return Err(serr(format!(
        "run points at file {} but only {} are listed",
        r.file,
        names.len()
      )));
    }
    let end = r
      .offset
      .checked_add(r.count)
      .ok_or_else(|| serr("run range overflows"))?;
    let e = need.entry(r.file).or_insert(0);
    *e = (*e).max(end);
  }
  let chunk_base = |i: usize| -> Result<String, ConversionError> {
    // entries are either a chunk's meta.json or its folder
    let n = &names[i];
    match n
      .strip_suffix("/meta.json")
      .or_else(|| n.strip_suffix("meta.json"))
    {
      Some(b) => Ok(b.trim_end_matches('/').to_string()),
      None => Ok(n.trim_end_matches('/').to_string()),
    }
  };

  let mut metas: Vec<(String, Meta)> = Vec::new();
  for (&f, &end) in &need {
    let base = chunk_base(f)?;
    let m = read_meta(src, &base)?;
    if m.count < end {
      return Err(serr(format!(
        "file {f} holds {} splats but a run reaches {end}",
        m.count
      )));
    }
    metas.push((base, m));
  }
  let env = if include_environment {
    match root.get("environment").and_then(Value::as_str) {
      Some(p) => {
        let b = p
          .strip_suffix("meta.json")
          .unwrap_or(p)
          .trim_end_matches('/')
          .to_string();
        Some((b.clone(), read_meta(src, &b)?))
      }
      None => None,
    }
  } else {
    None
  };

  let total: u64 =
    metas.iter().map(|(_, m)| m.count).sum::<u64>() + env.as_ref().map_or(0, |e| e.1.count);
  if total > super::meta::MAX_SPLATS {
    return Err(serr("streamed SOG holds too many splats"));
  }
  let degree = metas
    .iter()
    .chain(env.iter())
    .filter_map(|(_, m)| m.shn.as_ref().map(|s| s.bands))
    .max()
    .unwrap_or(0);
  let mut store = SplatStore::new(scratch, degree);
  for (base, m) in &metas {
    import_into(src, base, m, &mut store)?;
  }
  if let Some((b, m)) = &env {
    import_into(src, b, m, &mut store)?;
  }
  Ok(store)
}

// ------------------------------------------------------------------ export

/// Named speed/quality strategies; every field can still be overridden individually.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LodPreset {
  Fast,
  Balanced,
  Quality,
  LargeScene,
}

impl std::str::FromStr for LodPreset {
  type Err = String;
  fn from_str(s: &str) -> Result<Self, String> {
    Ok(match s.to_ascii_lowercase().as_str() {
      "fast" => Self::Fast,
      "balanced" => Self::Balanced,
      "quality" => Self::Quality,
      "large-scene" | "large_scene" | "largescene" => Self::LargeScene,
      _ => {
        return Err(format!(
          "unknown preset '{s}' (fast, balanced, quality, large-scene)"
        ));
      }
    })
  }
}

#[derive(Clone, Debug)]
pub struct StreamedOptions {
  /// A cell with more level-0 splats than this is split.
  pub chunk_count: usize,
  /// A cell wider than this (world units, longest axis) is split; 0 turns the test off.
  pub chunk_extent: f32,
  /// A cell with this many splats or fewer is never split.
  pub chunk_min: usize,
  /// Target splats per chunk file.
  pub file_count: usize,
  /// SH palette effort inside each chunk.
  pub effort: Effort,
  /// One SH palette entry per this many splats (replaces the effort's default).
  pub palette_ratio: Option<usize>,
  /// SOG version of the chunks (2 or 3).
  pub sog_version: u32,
  /// Called as the export advances.
  pub progress: Option<Progress>,
}

impl StreamedOptions {
  /// The numbers are starting points chosen by reasoning, not measured or taken from another
  /// tool; adjust them with the individual options.
  pub fn preset(p: LodPreset) -> Self {
    let (chunk_count, chunk_min, file_count, effort) = match p {
      LodPreset::Fast => (256_000, 32_000, 1_000_000, Effort::Fast),
      LodPreset::Balanced => (64_000, 8_000, 256_000, Effort::Balanced),
      LodPreset::Quality => (16_000, 2_000, 64_000, Effort::Quality),
      LodPreset::LargeScene => (512_000, 64_000, 2_000_000, Effort::Fast),
    };
    Self {
      chunk_count,
      chunk_extent: 0.0,
      chunk_min,
      file_count,
      effort,
      palette_ratio: None,
      sog_version: 3,
      progress: None,
    }
  }
}

impl Default for StreamedOptions {
  fn default() -> Self {
    Self::preset(LodPreset::Balanced)
  }
}

enum Node {
  Split {
    axis: usize,
    value: f32,
    left: usize,
    right: usize,
  },
  Leaf(usize),
}

struct Tree {
  nodes: Vec<Node>,
  leaves: usize,
}

fn build(
  pos: &[[f32; 3]],
  idx: &mut [u32],
  opts: &StreamedOptions,
  tree: &mut Tree,
  depth: usize,
) -> Result<usize, ConversionError> {
  let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
  for &i in idx.iter() {
    for k in 0..3 {
      lo[k] = lo[k].min(pos[i as usize][k]);
      hi[k] = hi[k].max(pos[i as usize][k]);
    }
  }
  let axis = (0..3)
    .max_by(|&a, &b| (hi[a] - lo[a]).total_cmp(&(hi[b] - lo[b])))
    .unwrap();
  let extent = hi[axis] - lo[axis];
  let too_big =
    idx.len() > opts.chunk_count || (opts.chunk_extent > 0.0 && extent > opts.chunk_extent);
  let split = idx.len() > opts.chunk_min.max(1)
    && idx.len() > 1
    && too_big
    && extent > 0.0
    && depth < MAX_DEPTH;
  let id = tree.nodes.len();
  if tree.nodes.len() >= MAX_NODES {
    return Err(serr(
      "too many tree nodes: raise chunk-count or chunk-extent",
    ));
  }
  if !split {
    tree.nodes.push(Node::Leaf(tree.leaves));
    tree.leaves += 1;
    return Ok(id);
  }
  tree.nodes.push(Node::Leaf(0)); // placeholder
  let mid = idx.len() / 2;
  idx.select_nth_unstable_by(mid, |&a, &b| {
    pos[a as usize][axis].total_cmp(&pos[b as usize][axis])
  });
  let value = pos[idx[mid] as usize][axis];
  let (l, r) = idx.split_at_mut(mid);
  let left = build(pos, l, opts, tree, depth + 1)?;
  let right = build(pos, r, opts, tree, depth + 1)?;
  tree.nodes[id] = Node::Split {
    axis,
    value,
    left,
    right,
  };
  Ok(id)
}

fn leaf_of(tree: &Tree, p: [f32; 3]) -> usize {
  let mut n = 0;
  loop {
    match tree.nodes[n] {
      Node::Leaf(l) => return l,
      Node::Split {
        axis,
        value,
        left,
        right,
      } => n = if p[axis] < value { left } else { right },
    }
  }
}

/// Half extents of the 3-sigma ellipsoid of a splat along the world axes.
fn half_extent(scale: [f32; 3], q: [f32; 4]) -> [f32; 3] {
  let l = q.iter().map(|v| v * v).sum::<f32>().sqrt();
  let [w, x, y, z] = if l > 1e-12 && l.is_finite() {
    q.map(|v| v / l)
  } else {
    [1.0, 0.0, 0.0, 0.0]
  };
  let r = [
    [
      1.0 - 2.0 * (y * y + z * z),
      2.0 * (x * y - w * z),
      2.0 * (x * z + w * y),
    ],
    [
      2.0 * (x * y + w * z),
      1.0 - 2.0 * (x * x + z * z),
      2.0 * (y * z - w * x),
    ],
    [
      2.0 * (x * z - w * y),
      2.0 * (y * z + w * x),
      1.0 - 2.0 * (x * x + y * y),
    ],
  ];
  let s = scale.map(|v| 3.0 * v.clamp(-30.0, 30.0).exp());
  [0, 1, 2].map(|k| ((0..3).map(|j| (r[k][j] * s[j]).powi(2)).sum::<f32>()).sqrt())
}

type Share<'a> = &'a dyn Fn(u64, u64) -> (f32, f32);

/// Export finished chunks, concurrently when there is more than one, and write their files to
/// the sink in the order the chunks were queued.
fn run_jobs(
  jobs: Vec<(String, SplatStore<MemScratch>)>,
  sink: &mut dyn FileSink,
  opts: &StreamedOptions,
  written_splats: &mut u64,
  share: Share<'_>,
) -> Result<(), ConversionError> {
  if jobs.is_empty() {
    return Ok(());
  }
  let sog = |progress| SogOptions {
    version: opts.sog_version,
    effort: opts.effort,
    palette_ratio: opts.palette_ratio,
    sort: false,
    progress,
  };
  if jobs.len() == 1 {
    // alone, so the chunk can report its own progress
    let (dir, chunk) = &jobs[0];
    let (start, span) = share(*written_splats, chunk.len());
    export_sog(
      chunk,
      sink,
      dir,
      &sog(opts.progress.as_ref().map(|p| p.sub(start, span))),
    )?;
    *written_splats += chunk.len();
    return Ok(());
  }
  // Each running chunk reports its own fraction; the overall progress is their sum, weighted by
  // chunk size, so the bar keeps moving while several chunks work at once.
  let base = *written_splats;
  let lens: Vec<u64> = jobs.iter().map(|j| j.1.len()).collect();
  let slots = std::sync::Arc::new(std::sync::Mutex::new(vec![0f32; jobs.len()]));
  let outputs: Vec<Result<MemFiles, ConversionError>> = std::thread::scope(|sc| {
    let handles: Vec<_> = jobs
      .iter()
      .enumerate()
      .map(|(i, (dir, chunk))| {
        let progress = opts.progress.as_ref().map(|p| {
          let (p, slots, lens) = (p.clone(), slots.clone(), lens.clone());
          let (total_start, _) = share(base, 0);
          let (_, per_splat) = share(0, 1);
          Progress::new(move |f, stage| {
            let mut s = slots.lock().unwrap();
            s[i] = f;
            let done: f32 = s.iter().zip(&lens).map(|(f, n)| f * *n as f32).sum();
            p.report(total_start + done * per_splat, stage);
          })
        });
        let o = sog(progress);
        sc.spawn(move || {
          let mut files = MemFiles::default();
          export_sog(chunk, &mut files, dir, &o).map(|_| files)
        })
      })
      .collect();
    handles
      .into_iter()
      .map(|h| {
        h.join()
          .unwrap_or_else(|_| Err(serr("a chunk export thread panicked")))
      })
      .collect()
  });
  for ((_, chunk), out) in jobs.iter().zip(outputs) {
    for (name, data) in out?.files {
      sink.write(&name, &data)?;
    }
    *written_splats += chunk.len();
  }
  Ok(())
}

struct Written {
  /// per leaf: (file index, offset, count) for every level that has splats there
  runs: Vec<BTreeMap<u32, (usize, u64, u64)>>,
  files: Vec<String>,
}

/// Write the streamed dataset. `levels` pairs a level number with its splats; level 0 must be
/// present. Level numbers need not be contiguous in the input, but `lodLevels` is written as the
/// highest level plus one.
pub fn export_streamed<S: ScratchBuffer, E: ScratchBuffer>(
  levels: &[(u32, &SplatStore<S>)],
  environment: Option<&SplatStore<E>>,
  sink: &mut dyn FileSink,
  opts: &StreamedOptions,
) -> Result<(), ConversionError> {
  let werr = |m: String| ConversionError::WriteError {
    format: "streamed SOG".to_string(),
    message: m,
  };
  if opts.sog_version != 2 && opts.sog_version != 3 {
    return Err(werr(format!(
      "cannot write SOG version {}",
      opts.sog_version
    )));
  }
  let mut levels: Vec<(u32, &SplatStore<S>)> = levels.to_vec();
  levels.sort_by_key(|l| l.0);
  if levels.is_empty() || levels[0].0 != 0 {
    return Err(werr("level 0 (the most detailed) is required".to_string()));
  }
  if levels.windows(2).any(|w| w[0].0 == w[1].0) {
    return Err(werr("a level was given twice".to_string()));
  }
  if levels.len() > MAX_LEVELS || levels.last().unwrap().0 as usize >= MAX_LEVELS {
    return Err(werr(format!("at most {MAX_LEVELS} levels are supported")));
  }
  if levels.iter().any(|l| l.1.is_empty()) {
    return Err(werr("a level has no splats".to_string()));
  }

  let report = |f: f32, what: &str| {
    if let Some(p) = &opts.progress {
      p.report(f, what);
    }
  };
  // Every splat of every level is written once, plus the environment.
  let total_splats: u64 =
    levels.iter().map(|l| l.1.len()).sum::<u64>() + environment.map_or(0, |e| e.len());
  let mut written_splats = 0u64;
  let share = |done: u64, n: u64| {
    (
      0.05 + 0.95 * done as f32 / total_splats.max(1) as f32,
      0.95 * n as f32 / total_splats.max(1) as f32,
    )
  };
  report(0.0, "Planning the chunks");
  let plan_start = std::time::Instant::now();

  // Level 0 positions define the tree.
  let base = levels[0].1;
  let positions = |st: &SplatStore<S>| -> Result<Vec<[f32; 3]>, ConversionError> {
    let mut v = Vec::with_capacity(st.len() as usize);
    st.for_each_chunk(batch_len(st.sh_degree()), |b| {
      v.extend(
        b.iter()
          .map(|s| s.position().map(|c| if c.is_finite() { c } else { 0.0 })),
      );
      Ok(())
    })?;
    Ok(v)
  };
  let p0 = positions(base)?;
  let mut idx: Vec<u32> = (0..p0.len() as u32).collect();
  let mut tree = Tree {
    nodes: Vec::new(),
    leaves: 0,
  };
  build(&p0, &mut idx, opts, &mut tree, 0)?;
  drop(idx);
  let n_leaves = tree.leaves;

  // Bounds per leaf (union over all levels) and the splats of each level per leaf.
  let mut lo = vec![[f32::MAX; 3]; n_leaves];
  let mut hi = vec![[f32::MIN; 3]; n_leaves];
  let mut members: Vec<Vec<Vec<u32>>> = Vec::new(); // [level][leaf] -> splat indices
  for (li, (_, st)) in levels.iter().enumerate() {
    let pos = if li == 0 { p0.clone() } else { positions(st)? };
    let mut per_leaf: Vec<Vec<u32>> = vec![Vec::new(); n_leaves];
    let mut i = 0usize;
    st.for_each_chunk(batch_len(st.sh_degree()), |b| {
      for s in b.iter() {
        let leaf = leaf_of(&tree, pos[i]);
        let h = half_extent(s.scale(), s.rotation());
        for k in 0..3 {
          lo[leaf][k] = lo[leaf][k].min(pos[i][k] - h[k]);
          hi[leaf][k] = hi[leaf][k].max(pos[i][k] + h[k]);
        }
        per_leaf[leaf].push(i as u32);
        i += 1;
      }
      Ok(())
    })?;
    members.push(per_leaf);
  }
  drop(p0);

  super::timing::add("planning (wall)", plan_start.elapsed());
  report(0.05, "Writing chunks");
  // Chunk files: per level, leaves in tree order, runs ordered along a Morton curve.
  let mut written = Written {
    runs: vec![BTreeMap::new(); n_leaves],
    files: Vec::new(),
  };
  // Finished chunks wait here and are written several at a time on worker threads. Each worker
  // exports into memory (a chunk's images are a few MB) and the files reach the sink in order.
  let job_cap = (crate::parallel::threads() / 2).clamp(1, 4);
  let mut jobs: Vec<(String, SplatStore<MemScratch>)> = Vec::new();
  for (li, (level, st)) in levels.iter().enumerate() {
    let degree = st.sh_degree();
    let mut chunk = SplatStore::new(MemScratch::new(), degree);
    let (mut in_file, mut file_no) = (0u64, 0usize);
    let mut cur: Vec<usize> = Vec::new(); // leaves in this file
    let mut one = SplatBlock::new(degree);
    let finish = |chunk: &mut SplatStore<MemScratch>,
                  file_no: &mut usize,
                  written: &mut Written,
                  jobs: &mut Vec<(String, SplatStore<MemScratch>)>,
                  written_splats: &mut u64,
                  sink: &mut dyn FileSink|
     -> Result<(), ConversionError> {
      if chunk.is_empty() {
        return Ok(());
      }
      let dir = format!("{level}_{file_no}");
      written.files.push(format!("{dir}/meta.json"));
      jobs.push((
        dir,
        std::mem::replace(chunk, SplatStore::new(MemScratch::new(), degree)),
      ));
      *file_no += 1;
      if jobs.len() >= job_cap {
        run_jobs(std::mem::take(jobs), sink, opts, written_splats, &share)?;
      }
      Ok(())
    };
    for leaf in 0..n_leaves {
      let ids = &members[li][leaf];
      if ids.is_empty() {
        continue;
      }
      if in_file > 0 && in_file + ids.len() as u64 > opts.file_count as u64 {
        finish(
          &mut chunk,
          &mut file_no,
          &mut written,
          &mut jobs,
          &mut written_splats,
          sink,
        )?;
        in_file = 0;
        cur.clear();
      }
      // Morton order inside the run
      let mut keyed: Vec<(u64, u32)> = Vec::with_capacity(ids.len());
      let mut pos = Vec::with_capacity(ids.len());
      for &i in ids {
        st.get(i as u64, &mut one)?;
        pos.push(one.get(0).position());
      }
      let (mut mn, mut mx) = ([f32::MAX; 3], [f32::MIN; 3]);
      for p in &pos {
        for k in 0..3 {
          mn[k] = mn[k].min(p[k]);
          mx[k] = mx[k].max(p[k]);
        }
      }
      for (j, &i) in ids.iter().enumerate() {
        keyed.push((morton(pos[j], &mn, &mx), i));
      }
      keyed.sort_unstable();
      let offset = in_file;
      for &(_, i) in &keyed {
        st.get(i as u64, &mut one)?;
        chunk.append_block(&one)?;
      }
      in_file += ids.len() as u64;
      written.runs[leaf].insert(*level, (written.files.len(), offset, ids.len() as u64));
      cur.push(leaf);
    }
    finish(
      &mut chunk,
      &mut file_no,
      &mut written,
      &mut jobs,
      &mut written_splats,
      sink,
    )?;
  }
  run_jobs(jobs, sink, opts, &mut written_splats, &share)?;

  // The tree document.
  fn node_json(
    id: usize,
    tree: &Tree,
    lo: &[[f32; 3]],
    hi: &[[f32; 3]],
    runs: &[BTreeMap<u32, (usize, u64, u64)>],
  ) -> (Value, [f32; 3], [f32; 3]) {
    match tree.nodes[id] {
      Node::Leaf(l) => {
        let lods: serde_json::Map<String, Value> = runs[l]
          .iter()
          .map(|(lv, (f, o, c))| (lv.to_string(), json!({"file": f, "offset": o, "count": c})))
          .collect();
        (
          json!({"bound": {"min": lo[l], "max": hi[l]}, "lods": lods}),
          lo[l],
          hi[l],
        )
      }
      Node::Split { left, right, .. } => {
        let (a, alo, ahi) = node_json(left, tree, lo, hi, runs);
        let (b, blo, bhi) = node_json(right, tree, lo, hi, runs);
        let mn = [0, 1, 2].map(|k| alo[k].min(blo[k]));
        let mx = [0, 1, 2].map(|k| ahi[k].max(bhi[k]));
        (
          json!({"bound": {"min": mn, "max": mx}, "children": [a, b]}),
          mn,
          mx,
        )
      }
    }
  }
  let (tree_json, _, _) = node_json(0, &tree, &lo, &hi, &written.runs);

  let mut doc = json!({
    "version": 1,
    "asset": {"generator": "gs-flux"},
    "count": levels[0].1.len(),
    "counts": levels.iter().map(|l| l.1.len()).collect::<Vec<_>>(),
    "lodLevels": levels.last().unwrap().0 + 1,
    "filenames": written.files,
    "tree": tree_json,
  });
  if let Some(env) = environment {
    if !env.is_empty() {
      export_sog(
        env,
        sink,
        "env",
        &SogOptions {
          version: opts.sog_version,
          effort: opts.effort,
          palette_ratio: opts.palette_ratio,
          sort: true,
          progress: opts.progress.as_ref().map(|p| {
            let (start, span) = share(written_splats, env.len());
            p.sub(start, span)
          }),
        },
      )?;
      doc["environment"] = json!("env/meta.json");
    }
  }
  sink.write(
    &join_name("", INDEX_NAME)?,
    serde_json::to_string(&doc).unwrap().as_bytes(),
  )?;
  Ok(())
}
