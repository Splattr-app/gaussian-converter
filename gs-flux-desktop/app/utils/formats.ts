// Shared by the panels. Keys are what the Rust side parses (`Format::from_str`).
export const supportedFormats = {
  binary_ply: "Binary PLY",
  compressed_ply: "Compressed PLY",
  ascii_ply: "ASCII PLY",
  spz_v2: "SPZ (v2)",
  spz_v3: "SPZ (v3)",
  spz_v4: "SPZ (v4)",
  sog_v2: "SOG (v2)",
  sog_v3: "SOG (v3)",
  ksplat_0: "KSPLAT (compression 0)",
  ksplat_1: "KSPLAT (compression 1)",
  ksplat_2: "KSPLAT (compression 2)",
  glb: "glTF (.glb)",
  splat: "SPLAT",
  csv: "CSV",
};
export type FormatKey = keyof typeof supportedFormats;

// Formats with several variants are shown as sub-menus.
export const formatGroups: {
  label: string;
  items: { value: FormatKey; label: string }[];
}[] = [
  {
    label: "PLY",
    items: [
      { value: "binary_ply", label: "Binary" },
      { value: "compressed_ply", label: "Compressed" },
      { value: "ascii_ply", label: "ASCII" },
    ],
  },
  {
    label: "SPZ",
    items: [
      { value: "spz_v2", label: "Version 2" },
      { value: "spz_v3", label: "Version 3" },
      { value: "spz_v4", label: "Version 4" },
    ],
  },
  {
    label: "SOG",
    items: [
      { value: "sog_v2", label: "Version 2" },
      { value: "sog_v3", label: "Version 3" },
    ],
  },
  {
    label: "KSPLAT",
    items: [
      { value: "ksplat_0", label: "Compression 0 (full precision)" },
      { value: "ksplat_1", label: "Compression 1 (16-bit, half floats)" },
      { value: "ksplat_2", label: "Compression 2 (also 8-bit SH)" },
    ],
  },
];

export const fileExtension: Record<FormatKey, string> = {
  glb: "glb",
  splat: "splat",
  ascii_ply: "ply",
  compressed_ply: "compressed.ply",
  binary_ply: "ply",
  spz_v2: "spz",
  spz_v3: "spz",
  spz_v4: "spz",
  sog_v2: "sog",
  sog_v3: "sog",
  ksplat_0: "ksplat",
  ksplat_1: "ksplat",
  ksplat_2: "ksplat",
  csv: "csv",
};

export const inputExtensions = ["ply", "spz", "sog", "ksplat", "glb", "splat", "csv"];

export function formatBytes(n: number): string {
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 ** 3) return `${(n / 1024 / 1024).toFixed(2)} MB`;
  return `${(n / 1024 ** 3).toFixed(2)} GB`;
}

export function formatTime(ms: number): string {
  if (ms < 1000) return `${ms.toFixed(0)} ms`;
  if (ms < 60000) return `${(ms / 1000).toFixed(2)} s`;
  return `${(ms / 60000).toFixed(2)} min`;
}
