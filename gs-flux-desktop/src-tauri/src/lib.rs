use converter_core::fileset::ZipSink;
use converter_core::formats::sog::export::{export_sog, SogOptions};
use converter_core::formats::sog::streamed::{LodPreset, StreamedOptions};
use converter_core::formats::sog::{Effort, Progress};
use converter_core::scratch::ScratchBuffer;
use converter_core::{
  export_streamed_sog, export_with, import, import_streamed_sog, scratch::FileScratch,
  ExportOptions, Format, SplatScene,
};
use dirs_next::cache_dir;
use serde::{Deserialize, Serialize};
use std::env;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, State};
use uuid::Uuid;

/// Cancelling works through the scratch buffer: every import and export reads or writes the
/// splat store continuously, so once the flag is set the next access fails and the operation
/// unwinds. Work that does not touch the store (fitting an SH palette) finishes its current
/// step first.
struct CancelScratch {
  inner: Box<dyn ScratchBuffer>,
  flag: Arc<AtomicBool>,
}

impl CancelScratch {
  fn check(&self) -> std::io::Result<()> {
    if self.flag.load(Ordering::Relaxed) {
      Err(std::io::Error::new(
        std::io::ErrorKind::Interrupted,
        "cancelled",
      ))
    } else {
      Ok(())
    }
  }
}

impl ScratchBuffer for CancelScratch {
  fn len(&self) -> u64 {
    self.inner.len()
  }
  fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
    self.check()?;
    self.inner.read_at(off, buf)
  }
  fn write_at(&mut self, off: u64, buf: &[u8]) -> std::io::Result<()> {
    self.check()?;
    self.inner.write_at(off, buf)
  }
  fn set_len(&mut self, len: u64) -> std::io::Result<()> {
    self.check()?;
    self.inner.set_len(len)
  }
}

/// The flag of the operation in progress. One operation runs at a time (the UI blocks the rest).
#[derive(Default)]
struct CancelState(Mutex<Arc<AtomicBool>>);

impl CancelState {
  /// Start a new operation with a fresh, unset flag.
  fn begin(&self) -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    *self.0.lock().unwrap() = flag.clone();
    flag
  }
}

/// The plain word the UI looks for when the user cancelled.
const CANCELLED: &str = "cancelled";

fn or_cancelled<T>(flag: &AtomicBool, r: Result<T, String>) -> Result<T, String> {
  r.map_err(|e| {
    if flag.load(Ordering::Relaxed) {
      CANCELLED.to_string()
    } else {
      e
    }
  })
}

#[derive(Serialize, Clone)]
struct ProgressEvent {
  fraction: f32,
  stage: String,
}

/// A progress reporter that sends `progress` events to the window, only when something visible
/// changes (half a percent, or a new step).
fn progress_to(app: &AppHandle) -> Progress {
  let app = app.clone();
  let last = Mutex::new((-1.0f32, String::new()));
  Progress::new(move |fraction, stage| {
    let mut l = last.lock().unwrap();
    if (fraction - l.0).abs() >= 0.005 || l.1 != stage {
      *l = (fraction, stage.to_string());
      let _ = app.emit(
        "progress",
        ProgressEvent {
          fraction,
          stage: stage.to_string(),
        },
      );
    }
  })
}

#[tauri::command]
fn cancel_operation(state: State<'_, CancelState>) {
  state.0.lock().unwrap().store(true, Ordering::Relaxed);
}

#[derive(Serialize, Debug)]
struct ConversionResult {
  path: String,
  size: u64, // File size in bytes
}

/// Settings that only some formats use, as they come from the panel.
#[derive(Clone, Copy)]
struct Extras {
  /// PLY: write the all-zero nx, ny, nz columns.
  ply_normals: bool,
  /// SPZ v2 and v3: gzip effort, 1 to 9.
  spz_level: u32,
  /// Keep splats with NaN or infinite values instead of dropping them.
  keep_invalid: bool,
}

impl Extras {
  fn new(ply_normals: Option<bool>, spz_level: Option<u32>, keep_invalid: Option<bool>) -> Self {
    Self {
      ply_normals: ply_normals.unwrap_or(true),
      spz_level: spz_level.unwrap_or(ExportOptions::default().spz_level),
      keep_invalid: keep_invalid.unwrap_or(false),
    }
  }
}

impl Default for Extras {
  fn default() -> Self {
    Self::new(None, None, None)
  }
}

#[tauri::command]
async fn convert_to_temp_file(
  app: AppHandle,
  state: State<'_, CancelState>,
  input_path: String,
  source_format: String,
  target_format: String,
  sog_effort: Option<String>,
  threads: Option<usize>,
  ply_normals: Option<bool>,
  spz_level: Option<u32>,
  keep_invalid: Option<bool>,
) -> Result<ConversionResult, String> {
  let flag = state.begin();
  converter_core::set_thread_limit(threads);
  let r = convert_file_inner(
    &flag,
    Some(progress_to(&app)),
    input_path,
    &source_format,
    &target_format,
    sog_effort,
    Extras::new(ply_normals, spz_level, keep_invalid),
  );
  or_cancelled(&flag, r)
}

fn convert_file_inner(
  flag: &Arc<AtomicBool>,
  progress: Option<Progress>,
  input_path: String,
  source_format: &str,
  target_format: &str,
  sog_effort: Option<String>,
  extras: Extras,
) -> Result<ConversionResult, String> {
  let temp_dir = cache_dir().unwrap_or_else(env::temp_dir);
  let unique_id = Uuid::new_v4().to_string();

  let extension = output_extension(target_format);
  let temp_file_name = format!("{}.{}", unique_id, extension);
  let temp_file_path = temp_dir.join(temp_file_name);

  let source: Format = source_format
    .parse()
    .map_err(|e: converter_core::ConversionError| e.to_string())?;
  let target: Format = target_format
    .parse()
    .map_err(|e: converter_core::ConversionError| e.to_string())?;

  // Splats are kept in a temporary file next to the output, so RAM use stays low for big
  // scenes. It is deleted when the scene is dropped at the end of this function.
  let scratch = scratch_in(&temp_dir, flag)?;

  let input_file = File::open(&input_path).map_err(|e| e.to_string())?;
  let mut scene =
    import(BufReader::new(input_file), source, Some(scratch)).map_err(|e| e.to_string())?;
  if !extras.keep_invalid {
    scene.remove_invalid().map_err(|e| e.to_string())?;
  }

  let written = write_scene(
    &scene,
    &temp_file_path,
    target,
    target_format,
    sog_effort.as_deref(),
    progress,
    extras,
  );
  if let Err(e) = written {
    let _ = fs::remove_file(&temp_file_path); // never leave a half-written file
    return Err(e);
  }

  let metadata = fs::metadata(&temp_file_path).map_err(|e| e.to_string())?;

  Ok(ConversionResult {
    path: temp_file_path.to_string_lossy().into_owned(),
    size: metadata.len(),
  })
}

fn effort_of(s: Option<&str>) -> Effort {
  match s {
    Some("fast") => Effort::Fast,
    Some("quality") => Effort::Quality,
    _ => Effort::Balanced,
  }
}

/// Write `scene` to `path`. SOG bundles honour the palette effort; everything else goes through
/// the normal exporter.
fn write_scene(
  scene: &SplatScene,
  path: &Path,
  target: Format,
  target_name: &str,
  sog_effort: Option<&str>,
  progress: Option<Progress>,
  extras: Extras,
) -> Result<(), String> {
  let mut writer = BufWriter::new(File::create(path).map_err(|e| e.to_string())?);
  if matches!(target, Format::Sog | Format::SogV2 | Format::SogV3) && sog_effort.is_some() {
    let version = if target_name == "sog_v2" { 2 } else { 3 };
    let mut zip = ZipSink::new(&mut writer);
    export_sog(
      scene.store(),
      &mut zip,
      "",
      &SogOptions {
        version,
        effort: effort_of(sog_effort),
        palette_ratio: None,
        sort: true,
        progress,
      },
    )
    .map_err(|e| e.to_string())?;
    zip.finish().map_err(|e| e.to_string())?;
  } else {
    export_with(
      scene,
      &mut writer,
      target,
      &ExportOptions {
        ply_normals: extras.ply_normals,
        spz_level: extras.spz_level,
      },
    )
    .map_err(|e| e.to_string())?;
  }
  std::io::Write::flush(&mut writer).map_err(|e| e.to_string())
}

fn scratch_in(dir: &Path, flag: &Arc<AtomicBool>) -> Result<Box<dyn ScratchBuffer>, String> {
  Ok(Box::new(CancelScratch {
    inner: Box::new(FileScratch::temp_in(dir).map_err(|e| e.to_string())?),
    flag: flag.clone(),
  }))
}

fn work_dir() -> std::path::PathBuf {
  cache_dir().unwrap_or_else(env::temp_dir)
}

fn dir_size(p: &Path) -> u64 {
  fs::read_dir(p)
    .map(|rd| {
      rd.flatten()
        .map(|e| match e.metadata() {
          Ok(m) if m.is_dir() => dir_size(&e.path()),
          Ok(m) => m.len(),
          Err(_) => 0,
        })
        .sum()
    })
    .unwrap_or(0)
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
  fs::create_dir_all(to)?;
  for e in fs::read_dir(from)? {
    let e = e?;
    let dest = to.join(e.file_name());
    if e.file_type()?.is_dir() {
      copy_dir(&e.path(), &dest)?;
    } else {
      fs::copy(e.path(), dest)?;
    }
  }
  Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LodInfo {
  levels: u64,
  counts: Vec<u64>,
  total: u64,
  has_environment: bool,
}

/// Summary of a streamed SOG index, shown before the user picks a level.
#[tauri::command]
async fn get_lod_info(path: String) -> Result<LodInfo, String> {
  let meta = fs::metadata(&path).map_err(|e| e.to_string())?;
  if meta.len() > 16 << 20 {
    return Err("lod-meta.json is too large".to_string());
  }
  let v: serde_json::Value = serde_json::from_slice(&fs::read(&path).map_err(|e| e.to_string())?)
    .map_err(|e| format!("not a valid lod-meta.json: {e}"))?;
  let counts: Vec<u64> = v
    .get("counts")
    .and_then(|c| c.as_array())
    .map(|a| a.iter().filter_map(|x| x.as_u64()).collect())
    .unwrap_or_default();
  let levels = v
    .get("lodLevels")
    .and_then(|l| l.as_u64())
    .unwrap_or(counts.len() as u64);
  if levels == 0 || v.get("tree").is_none() {
    return Err("this does not look like a streamed SOG index (lod-meta.json)".to_string());
  }
  Ok(LodInfo {
    levels,
    total: v.get("count").and_then(|c| c.as_u64()).unwrap_or(0),
    counts,
    has_environment: v.get("environment").map(|e| e.is_string()).unwrap_or(false),
  })
}

/// Read one LOD level of a streamed SOG dataset and write it as a single file.
#[tauri::command]
async fn convert_streamed_to_temp_file(
  app: AppHandle,
  state: State<'_, CancelState>,
  index_path: String,
  lod: u32,
  include_environment: bool,
  target_format: String,
  sog_effort: Option<String>,
  threads: Option<usize>,
  ply_normals: Option<bool>,
  spz_level: Option<u32>,
  keep_invalid: Option<bool>,
) -> Result<ConversionResult, String> {
  let flag = state.begin();
  converter_core::set_thread_limit(threads);
  let r = convert_streamed_inner(
    &flag,
    Some(progress_to(&app)),
    index_path,
    lod,
    include_environment,
    target_format,
    sog_effort,
    Extras::new(ply_normals, spz_level, keep_invalid),
  );
  or_cancelled(&flag, r)
}

fn convert_streamed_inner(
  flag: &Arc<AtomicBool>,
  progress: Option<Progress>,
  index_path: String,
  lod: u32,
  include_environment: bool,
  target_format: String,
  sog_effort: Option<String>,
  extras: Extras,
) -> Result<ConversionResult, String> {
  let temp_dir = work_dir();
  let dir = Path::new(&index_path)
    .parent()
    .ok_or("the index file has no folder")?;
  let target: Format = target_format
    .parse()
    .map_err(|e: converter_core::ConversionError| e.to_string())?;
  let mut scene = import_streamed_sog(
    dir,
    lod,
    include_environment,
    Some(scratch_in(&temp_dir, flag)?),
  )
  .map_err(|e| e.to_string())?;
  if !extras.keep_invalid {
    scene.remove_invalid().map_err(|e| e.to_string())?;
  }
  let ext = output_extension(&target_format);
  let out = temp_dir.join(format!("{}.{}", Uuid::new_v4(), ext));
  if let Err(e) = write_scene(
    &scene,
    &out,
    target,
    &target_format,
    sog_effort.as_deref(),
    progress,
    extras,
  ) {
    let _ = fs::remove_file(&out);
    return Err(e);
  }
  let size = fs::metadata(&out).map_err(|e| e.to_string())?.len();
  Ok(ConversionResult {
    path: out.to_string_lossy().into_owned(),
    size,
  })
}

#[derive(Deserialize)]
struct LodInput {
  level: u32,
  path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamedExportArgs {
  levels: Vec<LodInput>,
  environment_path: Option<String>,
  preset: String,
  chunk_count: Option<usize>,
  chunk_extent: Option<f32>,
  chunk_min: Option<usize>,
  file_count: Option<usize>,
  sog_version: u32,
  sog_effort: Option<String>,
  threads: Option<usize>,
}

fn load_scene(path: &str, dir: &Path, flag: &Arc<AtomicBool>) -> Result<SplatScene, String> {
  let ext = Path::new(path)
    .extension()
    .and_then(|e| e.to_str())
    .unwrap_or("");
  let format = Format::from_extension(ext).ok_or_else(|| format!("unsupported file: {path}"))?;
  let file = File::open(path).map_err(|e| e.to_string())?;
  import(BufReader::new(file), format, Some(scratch_in(dir, flag)?)).map_err(|e| e.to_string())
}

/// Build a streamed SOG dataset in a temporary folder. Nothing is decimated: every level is a
/// file the user chose.
#[tauri::command]
async fn export_streamed_to_temp_dir(
  app: AppHandle,
  state: State<'_, CancelState>,
  args: StreamedExportArgs,
) -> Result<ConversionResult, String> {
  let flag = state.begin();
  converter_core::set_thread_limit(args.threads);
  let r = export_streamed_inner(&flag, Some(progress_to(&app)), args);
  or_cancelled(&flag, r)
}

fn export_streamed_inner(
  flag: &Arc<AtomicBool>,
  progress: Option<Progress>,
  args: StreamedExportArgs,
) -> Result<ConversionResult, String> {
  let temp_dir = work_dir();
  let preset: LodPreset = args.preset.parse()?;
  let mut opts = StreamedOptions::preset(preset);
  opts.sog_version = if args.sog_version == 2 { 2 } else { 3 };
  if let Some(v) = args.chunk_count {
    opts.chunk_count = v;
  }
  if let Some(v) = args.chunk_extent {
    opts.chunk_extent = v;
  }
  if let Some(v) = args.chunk_min {
    opts.chunk_min = v;
  }
  if let Some(v) = args.file_count {
    opts.file_count = v;
  }
  if args.sog_effort.is_some() {
    opts.effort = effort_of(args.sog_effort.as_deref());
  }

  let mut scenes = Vec::new();
  for l in &args.levels {
    scenes.push((l.level, load_scene(&l.path, &temp_dir, flag)?));
  }
  let env = args
    .environment_path
    .as_deref()
    .map(|p| load_scene(p, &temp_dir, flag))
    .transpose()?;
  opts.progress = progress;
  let refs: Vec<(u32, &SplatScene)> = scenes.iter().map(|(l, s)| (*l, s)).collect();

  let out = temp_dir.join(format!("{}-sog", Uuid::new_v4()));
  export_streamed_sog(&refs, env.as_ref(), &out, &opts).map_err(|e| e.to_string())?;
  Ok(ConversionResult {
    path: out.to_string_lossy().into_owned(),
    size: dir_size(&out),
  })
}

/// Copy a finished folder into `destination/name`.
#[tauri::command]
async fn save_converted_folder(
  temp_path: String,
  destination: String,
  name: String,
) -> Result<String, String> {
  if name.is_empty() || name.contains(['/', '\\']) || name == ".." || name == "." {
    return Err("invalid folder name".to_string());
  }
  let target = Path::new(&destination).join(&name);
  if target.exists() {
    return Err(format!("'{}' already exists", target.display()));
  }
  if fs::rename(&temp_path, &target).is_err() {
    copy_dir(Path::new(&temp_path), &target).map_err(|e| e.to_string())?;
    let _ = fs::remove_dir_all(&temp_path);
  }
  Ok(target.to_string_lossy().into_owned())
}

fn output_extension(target_format: &str) -> &'static str {
  match target_format {
    "spz" | "spz_v2" | "spz_v3" | "spz_v4" => "spz",
    "sog" | "sog_v2" | "sog_v3" => "sog",
    "ksplat" | "ksplat_0" | "ksplat_1" | "ksplat_2" => "ksplat",
    "glb" => "glb",
    "splat" => "splat",
    "csv" => "csv",
    _ => "ply",
  }
}

#[tauri::command]
async fn save_converted_file(temp_path: String, final_path: String) -> Result<(), String> {
  // `rename` fails when the destination is on another drive/partition than the cache folder,
  // so fall back to copy + delete.
  if fs::rename(&temp_path, &final_path).is_err() {
    fs::copy(&temp_path, &final_path).map_err(|e| e.to_string())?;
    let _ = fs::remove_file(&temp_path);
  }
  Ok(())
}

#[derive(Serialize)]
struct FileMetadata {
  name: String,
  size: u64,
}

#[tauri::command]
async fn get_file_metadata(path: String) -> Result<FileMetadata, String> {
  let metadata = fs::metadata(&path).map_err(|e| e.to_string())?;
  let name = Path::new(&path)
    .file_name()
    .and_then(|s| s.to_str())
    .unwrap_or("unknown")
    .to_string();

  Ok(FileMetadata {
    name,
    size: metadata.len(),
  })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
  tauri::Builder::default()
    .manage(CancelState::default())
    .plugin(tauri_plugin_fs::init())
    .plugin(tauri_plugin_dialog::init())
    .invoke_handler(tauri::generate_handler![
      cancel_operation,
      convert_to_temp_file,
      convert_streamed_to_temp_file,
      export_streamed_to_temp_dir,
      get_lod_info,
      save_converted_folder,
      save_converted_file,
      get_file_metadata
    ])
    .setup(|app| {
      if cfg!(debug_assertions) {
        app.handle().plugin(
          tauri_plugin_log::Builder::default()
            .level(log::LevelFilter::Info)
            .build(),
        )?;
      }
      Ok(())
    })
    .run(tauri::generate_context!())
    .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
  use super::*;

  fn sample() -> String {
    format!(
      "{}/../../converter_core/test_data/baby_yoda.splat",
      env!("CARGO_MANIFEST_DIR")
    )
  }

  #[test]
  fn a_cancelled_conversion_reports_cancelled_and_leaves_no_file() {
    let before: Vec<_> = fs::read_dir(work_dir())
      .map(|d| d.flatten().map(|e| e.file_name()).collect())
      .unwrap_or_default();
    // flag already set: the first scratch access fails
    let flag = Arc::new(AtomicBool::new(true));
    let r = convert_file_inner(
      &flag,
      None,
      sample(),
      "splat",
      "spz_v4",
      None,
      Extras::default(),
    );
    assert_eq!(or_cancelled(&flag, r).unwrap_err(), CANCELLED);
    let after: Vec<_> = fs::read_dir(work_dir())
      .map(|d| d.flatten().map(|e| e.file_name()).collect())
      .unwrap_or_default();
    assert!(
      after.iter().all(|f| before.contains(f)),
      "left files behind: {after:?}"
    );
  }

  #[test]
  fn an_uncancelled_conversion_works_and_a_real_error_is_not_called_cancelled() {
    let flag = Arc::new(AtomicBool::new(false));
    let ok = convert_file_inner(
      &flag,
      None,
      sample(),
      "splat",
      "spz_v3",
      None,
      Extras::default(),
    )
    .unwrap();
    assert!(ok.size > 0);
    let _ = fs::remove_file(ok.path);
    let bad = convert_file_inner(
      &flag,
      None,
      "/nonexistent/x.splat".into(),
      "splat",
      "spz_v3",
      None,
      Extras::default(),
    );
    let msg = or_cancelled(&flag, bad).unwrap_err();
    assert_ne!(msg, CANCELLED);
  }
}
