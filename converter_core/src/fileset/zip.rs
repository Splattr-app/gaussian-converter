//! Minimal ZIP reader and writer (stored and deflate entries, ZIP64 on read), built on `flate2`.
//! Just enough for SOG bundles; hostile archives are the reason it is strict about sizes,
//! names and checksums.

use super::{FileSink, FileSource, MAX_FILE_BYTES, normalize_name};
use crate::ConversionError;
use std::collections::HashMap;
use std::io::{Read, Write};

const SIG_LOCAL: u32 = 0x0403_4b50;
const SIG_CENTRAL: u32 = 0x0201_4b50;
const SIG_EOCD: u32 = 0x0605_4b50;
const SIG_EOCD64: u32 = 0x0606_4b50;
const SIG_LOCATOR64: u32 = 0x0706_4b50;
/// More than a handful of files means this is not a SOG bundle.
const MAX_ENTRIES: usize = 4096;

fn zerr(message: impl Into<String>) -> ConversionError {
  ConversionError::ParseError {
    format: "ZIP".to_string(),
    message: message.into(),
  }
}

fn u16_at(d: &[u8], o: usize) -> Option<u16> {
  Some(u16::from_le_bytes(d.get(o..o + 2)?.try_into().ok()?))
}
fn u32_at(d: &[u8], o: usize) -> Option<u32> {
  Some(u32::from_le_bytes(d.get(o..o + 4)?.try_into().ok()?))
}
fn u64_at(d: &[u8], o: usize) -> Option<u64> {
  Some(u64::from_le_bytes(d.get(o..o + 8)?.try_into().ok()?))
}

struct Entry {
  method: u16,
  crc: u32,
  compressed: u64,
  size: u64,
  local_offset: u64,
}

/// A ZIP archive held in memory.
pub struct ZipSource {
  data: Vec<u8>,
  entries: HashMap<String, Entry>,
}

impl ZipSource {
  pub fn new(data: Vec<u8>) -> Result<Self, ConversionError> {
    let trunc = || zerr("archive is truncated or corrupt");

    // End of central directory: scan back from the end (it may be followed by a comment).
    let min = data.len().saturating_sub(22 + 65535);
    let eocd = (min..=data.len().saturating_sub(22))
      .rev()
      .find(|&i| u32_at(&data, i) == Some(SIG_EOCD))
      .ok_or_else(|| zerr("not a ZIP archive (no end-of-central-directory record)"))?;
    let mut entries_total = u16_at(&data, eocd + 10).ok_or_else(trunc)? as u64;
    let mut cd_size = u32_at(&data, eocd + 12).ok_or_else(trunc)? as u64;
    let mut cd_offset = u32_at(&data, eocd + 16).ok_or_else(trunc)? as u64;

    if (entries_total == 0xffff || cd_size == 0xffff_ffff || cd_offset == 0xffff_ffff)
      && eocd >= 20
      && u32_at(&data, eocd - 20) == Some(SIG_LOCATOR64)
    {
      let rec = u64_at(&data, eocd - 20 + 8).ok_or_else(trunc)? as usize;
      if u32_at(&data, rec) != Some(SIG_EOCD64) {
        return Err(zerr("bad ZIP64 end-of-central-directory record"));
      }
      entries_total = u64_at(&data, rec + 32).ok_or_else(trunc)?;
      cd_size = u64_at(&data, rec + 40).ok_or_else(trunc)?;
      cd_offset = u64_at(&data, rec + 48).ok_or_else(trunc)?;
    }
    if entries_total as usize > MAX_ENTRIES {
      return Err(zerr(format!("too many entries ({entries_total})")));
    }
    let cd_end = cd_offset
      .checked_add(cd_size)
      .filter(|&e| e <= data.len() as u64)
      .ok_or_else(trunc)?;

    let mut entries = HashMap::new();
    let mut pos = cd_offset as usize;
    for _ in 0..entries_total {
      if u32_at(&data, pos) != Some(SIG_CENTRAL) {
        return Err(zerr("bad central directory entry"));
      }
      let flags = u16_at(&data, pos + 8).ok_or_else(trunc)?;
      let method = u16_at(&data, pos + 10).ok_or_else(trunc)?;
      let crc = u32_at(&data, pos + 16).ok_or_else(trunc)?;
      let mut compressed = u32_at(&data, pos + 20).ok_or_else(trunc)? as u64;
      let mut size = u32_at(&data, pos + 24).ok_or_else(trunc)? as u64;
      let name_len = u16_at(&data, pos + 28).ok_or_else(trunc)? as usize;
      let extra_len = u16_at(&data, pos + 30).ok_or_else(trunc)? as usize;
      let comment_len = u16_at(&data, pos + 32).ok_or_else(trunc)? as usize;
      let mut local_offset = u32_at(&data, pos + 42).ok_or_else(trunc)? as u64;
      let name_start = pos + 46;
      let name_bytes = data
        .get(name_start..name_start + name_len)
        .ok_or_else(trunc)?;
      let extra = data
        .get(name_start + name_len..name_start + name_len + extra_len)
        .ok_or_else(trunc)?;
      pos = name_start + name_len + extra_len + comment_len;
      if pos as u64 > cd_end {
        return Err(trunc());
      }

      // ZIP64 extra field (id 1): replaces, in order, each 32-bit field that was 0xFFFFFFFF.
      let mut e = 0;
      while e + 4 <= extra.len() {
        let id = u16_at(extra, e).unwrap();
        let len = u16_at(extra, e + 2).unwrap() as usize;
        let body = extra.get(e + 4..e + 4 + len).ok_or_else(trunc)?;
        if id == 1 {
          let mut o = 0;
          for field in [&mut size, &mut compressed, &mut local_offset] {
            if *field == 0xffff_ffff {
              *field = u64_at(body, o).ok_or_else(trunc)?;
              o += 8;
            }
          }
        }
        e += 4 + len;
      }

      let name = std::str::from_utf8(name_bytes).map_err(|_| zerr("entry name is not UTF-8"))?;
      if name.ends_with('/') {
        continue; // directory entry
      }
      if flags & 1 != 0 {
        return Err(zerr("encrypted entries are not supported"));
      }
      if method != 0 && method != 8 {
        return Err(zerr(format!(
          "entry '{name}' uses unsupported compression method {method}"
        )));
      }
      let key = normalize_name(name)
        .map_err(|_| zerr(format!("unsafe entry name '{name}'")))?
        .join("/");
      let entry = Entry {
        method,
        crc,
        compressed,
        size,
        local_offset,
      };
      if entries.insert(key, entry).is_some() {
        return Err(zerr(format!("duplicate entry '{name}'")));
      }
    }
    Ok(Self { data, entries })
  }

  /// Names of all files in the archive.
  pub fn names(&self) -> impl Iterator<Item = &str> {
    self.entries.keys().map(String::as_str)
  }
}

impl FileSource for ZipSource {
  fn read(&mut self, name: &str) -> Result<Vec<u8>, ConversionError> {
    let key = normalize_name(name)?.join("/");
    let e = self
      .entries
      .get(&key)
      .ok_or_else(|| zerr(format!("entry '{name}' not found in the archive")))?;
    let trunc = || zerr(format!("entry '{name}' is truncated"));
    if e.size > MAX_FILE_BYTES {
      return Err(zerr(format!(
        "entry '{name}' is {} bytes, over the {MAX_FILE_BYTES} byte limit",
        e.size
      )));
    }
    // Deflate cannot expand more than about 1032:1; anything claiming more is a lie or a bomb.
    if e.method == 8 && e.size > e.compressed.saturating_mul(1032).saturating_add(1024) {
      return Err(zerr(format!("entry '{name}' has an implausible size")));
    }

    let lo = e.local_offset as usize;
    if u32_at(&self.data, lo) != Some(SIG_LOCAL) {
      return Err(zerr(format!("bad local header for '{name}'")));
    }
    let name_len = u16_at(&self.data, lo + 26).ok_or_else(trunc)? as usize;
    let extra_len = u16_at(&self.data, lo + 28).ok_or_else(trunc)? as usize;
    let start = lo + 30 + name_len + extra_len;
    let end = (start as u64)
      .checked_add(e.compressed)
      .filter(|&x| x <= self.data.len() as u64)
      .ok_or_else(trunc)? as usize;
    let raw = &self.data[start..end];

    let out = if e.method == 0 {
      if e.compressed != e.size {
        return Err(zerr(format!("entry '{name}' has inconsistent sizes")));
      }
      raw.to_vec()
    } else {
      let mut out = Vec::with_capacity(e.size as usize);
      flate2::read::DeflateDecoder::new(raw)
        .take(e.size + 1)
        .read_to_end(&mut out)
        .map_err(|err| zerr(format!("entry '{name}' is corrupt: {err}")))?;
      if out.len() as u64 != e.size {
        return Err(zerr(format!("entry '{name}' has the wrong size")));
      }
      out
    };
    let mut crc = flate2::Crc::new();
    crc.update(&out);
    if crc.sum() != e.crc {
      return Err(zerr(format!("entry '{name}' failed its checksum")));
    }
    Ok(out)
  }

  fn exists(&mut self, name: &str) -> bool {
    normalize_name(name)
      .map(|p| self.entries.contains_key(&p.join("/")))
      .unwrap_or(false)
  }
}

/// Writes a ZIP archive with stored (uncompressed) entries. SOG images are already compressed,
/// and every file is whole in memory, so sizes and checksums go straight into the local header.
/// Archives of 4 GiB or more are refused: use the unbundled folder form for those.
pub struct ZipSink<W: Write> {
  out: W,
  offset: u64,
  entries: Vec<(String, u32, u32, u32)>, // name, crc, size, local offset
}

impl<W: Write> ZipSink<W> {
  pub fn new(out: W) -> Self {
    Self {
      out,
      offset: 0,
      entries: Vec::new(),
    }
  }

  fn put(&mut self, bytes: &[u8]) -> Result<(), ConversionError> {
    self.out.write_all(bytes)?;
    self.offset += bytes.len() as u64;
    Ok(())
  }

  /// Write the central directory and return the underlying writer.
  pub fn finish(mut self) -> Result<W, ConversionError> {
    let entries = std::mem::take(&mut self.entries);
    let cd_start = self.offset;
    for (name, crc, size, local) in &entries {
      let mut h = Vec::with_capacity(46 + name.len());
      h.extend_from_slice(&SIG_CENTRAL.to_le_bytes());
      h.extend_from_slice(&20u16.to_le_bytes()); // made by
      h.extend_from_slice(&20u16.to_le_bytes()); // needed
      h.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 names
      h.extend_from_slice(&0u16.to_le_bytes()); // stored
      h.extend_from_slice(&0u16.to_le_bytes()); // time
      h.extend_from_slice(&0x0021u16.to_le_bytes()); // date: 1980-01-01
      h.extend_from_slice(&crc.to_le_bytes());
      h.extend_from_slice(&size.to_le_bytes());
      h.extend_from_slice(&size.to_le_bytes());
      h.extend_from_slice(&(name.len() as u16).to_le_bytes());
      h.extend_from_slice(&[0u8; 8]); // extra len, comment len, disk, internal attrs
      h.extend_from_slice(&0u32.to_le_bytes()); // external attrs
      h.extend_from_slice(&local.to_le_bytes());
      h.extend_from_slice(name.as_bytes());
      self.put(&h)?;
    }
    let cd_size = self.offset - cd_start;
    if cd_start + cd_size >= 0xffff_ffff || entries.len() >= 0xffff {
      return Err(too_big());
    }
    let mut e = Vec::with_capacity(22);
    e.extend_from_slice(&SIG_EOCD.to_le_bytes());
    e.extend_from_slice(&[0u8; 4]); // disk numbers
    e.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    e.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    e.extend_from_slice(&(cd_size as u32).to_le_bytes());
    e.extend_from_slice(&(cd_start as u32).to_le_bytes());
    e.extend_from_slice(&0u16.to_le_bytes()); // comment length
    self.put(&e)?;
    self.out.flush()?;
    Ok(self.out)
  }
}

fn too_big() -> ConversionError {
  ConversionError::WriteError {
    format: "ZIP".to_string(),
    message: "the bundle would reach 4 GiB; write the unbundled folder form instead".to_string(),
  }
}

impl<W: Write> FileSink for ZipSink<W> {
  fn write(&mut self, name: &str, data: &[u8]) -> Result<(), ConversionError> {
    let name = normalize_name(name)?.join("/");
    if self.entries.iter().any(|(n, ..)| *n == name) {
      return Err(zerr(format!("duplicate entry '{name}'")));
    }
    let size = u32::try_from(data.len()).map_err(|_| too_big())?;
    if self.offset + 30 + name.len() as u64 + size as u64 >= 0xffff_ffff {
      return Err(too_big());
    }
    let mut crc = flate2::Crc::new();
    crc.update(data);
    let crc = crc.sum();
    let local = self.offset as u32;

    let mut h = Vec::with_capacity(30 + name.len());
    h.extend_from_slice(&SIG_LOCAL.to_le_bytes());
    h.extend_from_slice(&20u16.to_le_bytes());
    h.extend_from_slice(&0x0800u16.to_le_bytes());
    h.extend_from_slice(&0u16.to_le_bytes()); // stored
    h.extend_from_slice(&0u16.to_le_bytes()); // time
    h.extend_from_slice(&0x0021u16.to_le_bytes()); // date
    h.extend_from_slice(&crc.to_le_bytes());
    h.extend_from_slice(&size.to_le_bytes());
    h.extend_from_slice(&size.to_le_bytes());
    h.extend_from_slice(&(name.len() as u16).to_le_bytes());
    h.extend_from_slice(&0u16.to_le_bytes()); // extra length
    h.extend_from_slice(name.as_bytes());
    self.put(&h)?;
    self.put(data)?;
    self.entries.push((name, crc, size, local));
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn sample() -> Vec<u8> {
    let mut sink = ZipSink::new(Vec::new());
    sink.write("meta.json", b"{\"version\":2}").unwrap();
    sink.write("dir/img.webp", &[7u8; 1000]).unwrap();
    sink.finish().unwrap()
  }

  #[test]
  fn round_trip() {
    let mut z = ZipSource::new(sample()).unwrap();
    assert_eq!(z.read("meta.json").unwrap(), b"{\"version\":2}");
    assert_eq!(z.read("dir/img.webp").unwrap(), vec![7u8; 1000]);
    assert!(z.exists("dir/img.webp"));
    assert!(!z.exists("nope"));
    assert!(z.read("nope").is_err());
    assert_eq!(z.names().count(), 2);
  }

  /// A deflated entry, as written by other tools.
  #[test]
  fn reads_deflate_entries() {
    let payload: Vec<u8> = (0..5000u32).map(|i| (i % 7) as u8).collect();
    let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&payload).unwrap();
    let deflated = enc.finish().unwrap();
    let mut crc = flate2::Crc::new();
    crc.update(&payload);

    let name = b"a.bin";
    let mut z = Vec::new();
    z.extend_from_slice(&SIG_LOCAL.to_le_bytes());
    z.extend_from_slice(&[20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
    z.extend_from_slice(&crc.sum().to_le_bytes());
    z.extend_from_slice(&(deflated.len() as u32).to_le_bytes());
    z.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    z.extend_from_slice(&(name.len() as u16).to_le_bytes());
    z.extend_from_slice(&[0, 0]);
    z.extend_from_slice(name);
    z.extend_from_slice(&deflated);
    let cd = z.len();
    z.extend_from_slice(&SIG_CENTRAL.to_le_bytes());
    z.extend_from_slice(&[20, 0, 20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
    z.extend_from_slice(&crc.sum().to_le_bytes());
    z.extend_from_slice(&(deflated.len() as u32).to_le_bytes());
    z.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    z.extend_from_slice(&(name.len() as u16).to_le_bytes());
    z.extend_from_slice(&[0u8; 16]);
    z.extend_from_slice(name);
    let cd_size = z.len() - cd;
    z.extend_from_slice(&SIG_EOCD.to_le_bytes());
    z.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
    z.extend_from_slice(&(cd_size as u32).to_le_bytes());
    z.extend_from_slice(&(cd as u32).to_le_bytes());
    z.extend_from_slice(&[0, 0]);

    let mut src = ZipSource::new(z.clone()).unwrap();
    assert_eq!(src.read("a.bin").unwrap(), payload);

    // a flipped payload byte is caught by the checksum or the inflater
    let mut bad = z;
    bad[40] ^= 0xff;
    assert!(ZipSource::new(bad).unwrap().read("a.bin").is_err());
  }

  #[test]
  fn rejects_corrupt_and_hostile_archives() {
    let good = sample();
    assert!(ZipSource::new(Vec::new()).is_err());
    assert!(ZipSource::new(vec![0u8; 100]).is_err());
    // truncation anywhere must be an error or a clean read failure, never a panic
    for cut in 0..good.len() {
      if let Ok(mut z) = ZipSource::new(good[..cut].to_vec()) {
        let _ = z.read("meta.json");
        let _ = z.read("dir/img.webp");
      }
    }
    // flipping any single byte must never panic either
    for i in 0..good.len() {
      let mut b = good.clone();
      b[i] ^= 0xa5;
      if let Ok(mut z) = ZipSource::new(b) {
        let _ = z.read("meta.json");
        let _ = z.read("dir/img.webp");
      }
    }
    // a corrupted payload fails its checksum
    let mut b = good.clone();
    let pos = b.windows(4).position(|w| w == b"{\"ve").unwrap();
    b[pos + 2] ^= 1;
    assert!(ZipSource::new(b).unwrap().read("meta.json").is_err());
  }

  #[test]
  fn refuses_unsafe_entry_names() {
    let mut sink = ZipSink::new(Vec::new());
    assert!(sink.write("../evil", b"x").is_err());
    assert!(sink.write("/abs", b"x").is_err());
    sink.write("ok", b"x").unwrap();
    assert!(sink.write("ok", b"y").is_err(), "duplicates are refused");

    // a name smuggled into an archive written by someone else
    let mut z = sample();
    let pos = z.windows(9).rposition(|w| w == b"meta.json").unwrap();
    z[pos..pos + 9].copy_from_slice(b"../a.json");
    assert!(ZipSource::new(z).is_err());
  }
}
