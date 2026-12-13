//! The thread limit must change speed, never the output. This test runs alone in its process
//! because the limit is global.

use converter_core::fileset::MemFiles;
use converter_core::formats::sog::Effort;
use converter_core::formats::sog::streamed::{StreamedOptions, export_streamed};
use converter_core::record::splat_floats;
use converter_core::scratch::MemScratch;
use converter_core::store::SplatStore;
use converter_core::{parallel, set_thread_limit};

fn scene(n: usize, seed: u64) -> SplatStore<MemScratch> {
  let mut s = seed;
  let mut rnd = move || {
    s = s
      .wrapping_mul(6364136223846793005)
      .wrapping_add(1442695040888963407);
    ((s >> 40) as f32) / (1u64 << 24) as f32
  };
  let mut st = SplatStore::new(MemScratch::new(), 2);
  for i in 0..n {
    let mut f = vec![0f32; splat_floats(2)];
    f[0] = (i % 30) as f32 + rnd() * 0.01;
    f[1] = ((i / 30) % 30) as f32;
    f[2] = (i / 900) as f32;
    (3..6).for_each(|k| f[k] = -5.0 + rnd());
    f[6] = 1.0;
    f[10] = rnd() * 4.0 - 2.0;
    (11..14).for_each(|k| f[k] = rnd());
    for k in 14..f.len() {
      f[k] = ((i % 17) as f32) * 0.02 + rnd() * 0.01;
    }
    st.append(&f).unwrap();
  }
  st
}

fn build() -> std::collections::BTreeMap<String, Vec<u8>> {
  let (a, b) = (scene(9000, 1), scene(2500, 2));
  let mut files = MemFiles::default();
  let opts = StreamedOptions {
    chunk_count: 2000,
    chunk_min: 100,
    file_count: 2500,
    effort: Effort::Fast,
    ..Default::default()
  };
  export_streamed::<_, MemScratch>(&[(0, &a), (1, &b)], None, &mut files, &opts).unwrap();
  files.files
}

#[test]
fn output_does_not_depend_on_the_thread_count() {
  assert_eq!(parallel::thread_limit(), None);
  set_thread_limit(Some(1));
  assert_eq!(parallel::threads(), 1);
  let single = build();
  set_thread_limit(Some(6));
  assert_eq!(parallel::threads(), 6);
  let many = build();
  set_thread_limit(None);
  assert!(single.len() > 8, "{} files", single.len());
  assert_eq!(
    single.keys().collect::<Vec<_>>(),
    many.keys().collect::<Vec<_>>()
  );
  for (k, v) in &single {
    assert!(v == &many[k], "{k} differs between 1 and 6 threads");
  }
  set_thread_limit(Some(0)); // clamped to 1
  assert_eq!(parallel::thread_limit(), Some(1));
  set_thread_limit(None);
}
