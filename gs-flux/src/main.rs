//! GS-Flux: convert gaussian splatting files from the command line.
//!
//! - `args`: the command-line options and the [`args::Job`] they describe
//! - `validate`: parsers for paths, extensions and sizes
//! - `convert`: one conversion, source file to output file
//! - `streamed`: LOD output (a `lod-meta.json` folder)
//! - `scratch`: where splats are kept while converting

mod args;
mod convert;
mod scratch;
mod streamed;
mod validate;

use clap::Parser;
use indicatif::{ProgressBar, ProgressStyle};
use std::{
  process, thread,
  time::{Duration, Instant},
};

fn spinner() -> ProgressBar {
  let spinner = ProgressBar::new_spinner();
  spinner.set_style(
    ProgressStyle::default_spinner()
      .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"])
      .template("{spinner:.blue} {msg}")
      .unwrap(),
  );
  spinner.set_message("Converting...");
  spinner.enable_steady_tick(Duration::from_millis(100));
  spinner
}

fn main() {
  let job = args::Params::parse().into_job();
  converter_core::set_thread_limit(job.threads);

  let show_timing = job.timing;
  let start = Instant::now();
  let spinner = spinner();

  // The conversion runs on its own thread so the spinner keeps ticking.
  let result = thread::spawn(move || convert::run(&job)).join().unwrap();

  match result {
    Ok(_) => {
      let message = format!("✔ Done in {:.2}s", start.elapsed().as_secs_f32());
      spinner.set_style(ProgressStyle::default_spinner().template("{msg}").unwrap());
      spinner.finish_with_message(message);
      if show_timing {
        eprintln!("Time per stage (summed over all threads unless marked wall):");
        for (stage, d) in converter_core::formats::sog::timing::take() {
          eprintln!("  {stage:<18} {:>8.2}s", d.as_secs_f32());
        }
      }
    }
    Err(e) => {
      spinner.abandon_with_message("✖ Conversion failed");
      eprintln!("\nError: {}", e);
      process::exit(1);
    }
  }
}
