pub mod api;
pub mod error;
pub mod fileset;
pub mod formats;
pub mod helpers;
pub mod morton;
pub mod parallel;
pub mod record;
pub mod scratch;
pub mod store;

pub use api::{
  ExportOptions, Format, SplatScene, export, export_streamed_sog, export_with, import,
  import_streamed_sog,
};
pub use error::ConversionError;
pub use parallel::set_thread_limit;

/// Streaming importer: decodes a byte stream into a [`store::SplatStore`] backed by `scratch`.
/// The SH degree is taken from the file, so the importer creates the store.
pub trait StreamImporter {
  fn import_splats<R: std::io::Read, S: scratch::ScratchBuffer>(
    reader: R,
    scratch: S,
  ) -> Result<store::SplatStore<S>, ConversionError>;
}

/// Streaming exporter: writes the splats of a store to a byte stream, reading in chunks.
pub trait StreamExporter {
  fn export_splats<S: scratch::ScratchBuffer, W: std::io::Write>(
    store: &store::SplatStore<S>,
    writer: W,
  ) -> Result<(), ConversionError>;
}
