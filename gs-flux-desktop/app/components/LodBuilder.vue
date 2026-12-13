<script setup lang="ts">
import { invoke } from "@tauri-apps/api/core";
import { open as dialogOpen } from "@tauri-apps/plugin-dialog";

interface LevelRow {
  id: number; // stable key, so list animations follow the right row
  level: number;
  path: string | null;
  name: string;
}
interface ConversionResult {
  path: string;
  size: number;
}

const presets = [
  { value: "fast", label: "Fast", hint: "Big chunks, quickest to build, coarsest streaming granularity." },
  { value: "balanced", label: "Balanced", hint: "Good default for most scenes." },
  { value: "quality", label: "Quality", hint: "Small chunks and a better SH palette. Slowest." },
  { value: "large-scene", label: "Large scene", hint: "For 100M+ splats: large chunks, bounded palette effort." },
];

let nextId = 0;
const levels = ref<LevelRow[]>([
  { id: nextId++, level: 0, path: null, name: "" },
  { id: nextId++, level: 1, path: null, name: "" },
]);
const envPath = ref<string | null>(null);
const preset = ref("balanced");
const sogVersion = ref("3");
const effort = ref("preset");
// advanced overrides: empty = use the preset
const chunkCount = ref("");
const chunkExtent = ref("");
const chunkMin = ref("");
const fileCount = ref("");
const threads = ref(""); // empty = automatic

const isBuilding = ref(false);
const busy = useState("busy", () => false);
watch(isBuilding, (v) => (busy.value = v));
onBeforeUnmount(() => (busy.value = false));
const isCancelling = ref(false);
const { fraction: progress, stage: progressStage, reset: resetProgress } = useProgress();

async function cancel() {
  isCancelling.value = true;
  await invoke("cancel_operation");
}
const error = ref<string | null>(null);
const result = ref<ConversionResult | null>(null);
const buildTime = ref<number | null>(null);
const folderName = ref("scene-lod");
const savedTo = ref<string | null>(null);

const presetHint = computed(() => presets.find((p) => p.value === preset.value)?.hint);
const duplicate = computed(
  () => new Set(levels.value.map((l) => l.level)).size !== levels.value.length,
);
const ready = computed(
  () =>
    levels.value.length > 0 &&
    levels.value.some((l) => l.level === 0) &&
    levels.value.every((l) => l.path) &&
    !duplicate.value,
);

const filters = [{ name: "Gaussian splatting files", extensions: inputExtensions }];

function baseName(p: string) {
  return p.split(/[\\/]/).pop() ?? p;
}

async function pickFor(row: LevelRow) {
  const p = await dialogOpen({ multiple: false, title: `File for level ${row.level}`, filters });
  if (typeof p === "string") {
    row.path = p;
    row.name = baseName(p);
    result.value = null;
  }
}
async function pickEnv() {
  const p = await dialogOpen({ multiple: false, title: "Environment file", filters });
  if (typeof p === "string") envPath.value = p;
}
function addLevel() {
  const next = Math.max(...levels.value.map((l) => l.level), -1) + 1;
  levels.value.push({ id: nextId++, level: next, path: null, name: "" });
}
// Pick several files at once. They are sorted by name (natural order, so lod2 comes before
// lod10) and handed out to the empty rows first, then to new rows with the next level numbers.
async function pickMany() {
  const picked = await dialogOpen({
    multiple: true,
    title: "Files for the LOD levels, most detailed first",
    filters,
  });
  if (!Array.isArray(picked) || picked.length === 0) return;
  const files = [...picked].sort((a, b) =>
    baseName(a).localeCompare(baseName(b), undefined, { numeric: true }),
  );
  for (const path of files) {
    let row = levels.value.find((l) => !l.path);
    if (!row) {
      const next = Math.max(...levels.value.map((l) => l.level), -1) + 1;
      row = { id: nextId++, level: next, path: null, name: "" };
      levels.value.push(row);
    }
    row.path = path;
    row.name = baseName(path);
  }
  result.value = null;
}
function removeLevel(i: number) {
  levels.value.splice(i, 1);
}
function num(s: string): number | null {
  const v = Number(s);
  return s.trim() !== "" && Number.isFinite(v) && v >= 0 ? v : null;
}

async function build() {
  isBuilding.value = true;
  error.value = null;
  result.value = null;
  savedTo.value = null;
  resetProgress();
  const start = performance.now();
  try {
    result.value = await invoke<ConversionResult>("export_streamed_to_temp_dir", {
      args: {
        levels: levels.value.map((l) => ({ level: l.level, path: l.path })),
        environmentPath: envPath.value,
        preset: preset.value,
        chunkCount: num(chunkCount.value),
        chunkExtent: num(chunkExtent.value),
        chunkMin: num(chunkMin.value),
        fileCount: num(fileCount.value),
        sogVersion: Number(sogVersion.value),
        sogEffort: effort.value === "preset" ? null : effort.value,
        threads: num(threads.value) ? Math.floor(num(threads.value)!) : null,
      },
    });
    buildTime.value = performance.now() - start;
  } catch (e) {
    if (e !== "cancelled") {
      error.value = typeof e === "string" ? e : "Building the dataset failed.";
    }
  } finally {
    isBuilding.value = false;
    isCancelling.value = false;
  }
}

async function save() {
  if (!result.value) return;
  try {
    const dest = await dialogOpen({ directory: true, multiple: false, title: "Choose where to put the folder" });
    if (typeof dest !== "string") return;
    savedTo.value = await invoke<string>("save_converted_folder", {
      tempPath: result.value.path,
      destination: dest,
      name: folderName.value.trim(),
    });
    result.value = null;
  } catch (e) {
    error.value = String(e);
  }
}
</script>

<template>
  <div class="grid grid-cols-1 lg:grid-cols-2 gap-6 w-full">
    <Card>
      <CardHeader>
        <CardTitle>LOD levels</CardTitle>
        <CardDescription>
          Streamed SOG loads detail on demand. GS Flux does not simplify anything: give it one
          file per level, level 0 being the most detailed.
        </CardDescription>
      </CardHeader>
      <CardContent class="space-y-3">
        <div v-auto-animate class="space-y-3">
        <div v-for="(row, i) in levels" :key="row.id" class="flex items-center gap-2">
          <Input
            v-model.number="row.level"
            type="number"
            min="0"
            class="w-16 shrink-0"
            :disabled="isBuilding"
            aria-label="LOD level"
          />
          <Button
            variant="outline"
            class="flex-1 justify-start min-w-0"
            :disabled="isBuilding"
            @click="pickFor(row)"
          >
            <Icon name="lucide:file" class="w-4 h-4 mr-2 shrink-0" />
            <span class="truncate">{{ row.name || "Choose file…" }}</span>
          </Button>
          <Button
            variant="ghost"
            size="icon"
            :disabled="isBuilding || levels.length <= 1"
            @click="removeLevel(i)"
          >
            <Icon name="lucide:trash-2" class="w-4 h-4" />
          </Button>
        </div>
        </div>
        <p v-if="duplicate" class="text-xs text-destructive">Each level number can only be used once.</p>
        <p v-else-if="!levels.some((l) => l.level === 0)" class="text-xs text-destructive">
          Level 0 (the most detailed) is required.
        </p>
        <div class="flex flex-wrap gap-2">
          <Button variant="secondary" size="sm" :disabled="isBuilding" @click="addLevel">
            <Icon name="lucide:plus" class="w-4 h-4 mr-1" /> Add level
          </Button>
          <Button variant="secondary" size="sm" :disabled="isBuilding" @click="pickMany">
            <Icon name="lucide:files" class="w-4 h-4 mr-1" /> Add several files…
          </Button>
        </div>
        <p class="text-xs text-muted-foreground">
          "Add several files" sorts them by name and gives them consecutive levels, so name them
          in order, for example <code>lod0.ply</code>, <code>lod1.ply</code>. You can still change
          any level number.
        </p>

        <Separator />

        <div class="space-y-1.5">
          <Label>Environment <span class="text-muted-foreground font-normal">(optional)</span></Label>
          <div class="flex items-center gap-2">
            <Button variant="outline" class="flex-1 justify-start min-w-0" :disabled="isBuilding" @click="pickEnv">
              <Icon name="lucide:cloud" class="w-4 h-4 mr-2 shrink-0" />
              <span class="truncate">{{ envPath ? baseName(envPath) : "Choose file…" }}</span>
            </Button>
            <Button v-if="envPath" variant="ghost" size="icon" @click="envPath = null">
              <Icon name="lucide:x" class="w-4 h-4" />
            </Button>
          </div>
        </div>
      </CardContent>
    </Card>

    <Card>
      <CardHeader>
        <CardTitle>Build</CardTitle>
        <CardDescription>The preset trades build time against chunk size and palette quality.</CardDescription>
      </CardHeader>
      <CardContent class="space-y-4">
        <div class="space-y-1.5">
          <Label>Preset</Label>
          <Select v-model="preset" :disabled="isBuilding">
            <SelectTrigger class="w-full"><SelectValue /></SelectTrigger>
            <SelectContent>
              <SelectItem v-for="p in presets" :key="p.value" :value="p.value">{{ p.label }}</SelectItem>
            </SelectContent>
          </Select>
          <p class="text-xs text-muted-foreground">{{ presetHint }}</p>
        </div>

        <Collapsible v-slot="{ open }">
          <CollapsibleTrigger as-child>
            <Button variant="outline" class="w-full justify-between">
              <span class="flex items-center">
                <Icon name="lucide:sliders-horizontal" class="w-4 h-4 mr-2" /> Advanced
              </span>
              <Icon
                name="lucide:chevron-down"
                class="w-4 h-4 transition-transform duration-200"
                :class="{ 'rotate-180': open }"
              />
            </Button>
          </CollapsibleTrigger>
          <CollapsibleContent class="pt-3 space-y-4">
            <p class="text-xs text-muted-foreground">Leave a field empty to use the preset's value.</p>
            <div class="grid grid-cols-2 gap-3">
              <div class="space-y-1.5">
                <Label>Chunk count</Label>
                <Input v-model="chunkCount" type="number" min="1" placeholder="splats per cell" />
              </div>
              <div class="space-y-1.5">
                <Label>Chunk extent</Label>
                <Input v-model="chunkExtent" type="number" min="0" placeholder="scene units (0 = off)" />
              </div>
              <div class="space-y-1.5">
                <Label>Chunk min</Label>
                <Input v-model="chunkMin" type="number" min="1" placeholder="never split below" />
              </div>
              <div class="space-y-1.5">
                <Label>File count</Label>
                <Input v-model="fileCount" type="number" min="1" placeholder="splats per file" />
              </div>
            </div>
            <div class="grid grid-cols-2 gap-3">
              <div class="space-y-1.5">
                <Label>SOG version</Label>
                <Select v-model="sogVersion">
                  <SelectTrigger class="w-full"><SelectValue /></SelectTrigger>
                  <SelectContent>
                    <SelectItem value="3">Version 3</SelectItem>
                    <SelectItem value="2">Version 2</SelectItem>
                  </SelectContent>
                </Select>
              </div>
              <div class="space-y-1.5">
                <Label>SH palette effort</Label>
                <Select v-model="effort">
                  <SelectTrigger class="w-full"><SelectValue /></SelectTrigger>
                  <SelectContent>
                    <SelectItem value="preset">From preset</SelectItem>
                    <SelectItem value="fast">Fast</SelectItem>
                    <SelectItem value="balanced">Balanced</SelectItem>
                    <SelectItem value="quality">Quality</SelectItem>
                  </SelectContent>
                </Select>
              </div>
            </div>
            <div class="space-y-1.5">
              <Label>Threads</Label>
              <Input v-model="threads" type="number" min="1" placeholder="Auto (all cores, up to 16)" />
              <p class="text-xs text-muted-foreground">Fewer threads leave the computer more responsive; more is faster.</p>
            </div>
          </CollapsibleContent>
        </Collapsible>

        <Alert v-if="error" variant="destructive">
          <Icon name="lucide:circle-alert" class="w-4 h-4" />
          <AlertTitle>Something went wrong</AlertTitle>
          <AlertDescription>{{ error }}</AlertDescription>
        </Alert>

        <!-- One button: Build, then Stop while it runs (no layout shift) -->
        <Button
          class="w-full"
          size="lg"
          :variant="isBuilding ? 'destructive' : 'default'"
          :disabled="isBuilding ? isCancelling : !ready"
          @click="isBuilding ? cancel() : build()"
        >
          <Icon v-if="isCancelling" name="lucide:loader-2" class="w-4 h-4 mr-2 animate-spin" />
          <Icon v-else-if="isBuilding" name="lucide:square" class="w-4 h-4 mr-2" />
          <Icon v-else name="lucide:layers" class="w-4 h-4 mr-2" />
          {{ isCancelling ? "Stopping…" : isBuilding ? "Stop" : "Build streamed SOG" }}
        </Button>

        <div
          v-if="isBuilding"
          class="flex items-center gap-3 rounded-lg bg-muted/50 p-4 text-sm text-muted-foreground"
        >
          <Icon name="lucide:loader-2" class="w-6 h-6 animate-spin shrink-0" />
          <div class="flex-1 min-w-0 space-y-2">
            <Progress v-if="progress !== null" :model-value="progress * 100" />
            <p>
              <template v-if="isCancelling">Stopping…</template>
              <template v-else-if="progress !== null">{{ progressStage }} · {{ Math.round(progress * 100) }}%</template>
              <template v-else>Building the streamed SOG… large scenes can take a while.</template>
            </p>
          </div>
        </div>

        <div v-if="result" class="space-y-3">
          <Separator />
          <div class="rounded-lg bg-muted/50 p-4 space-y-2 text-sm">
            <div class="flex justify-between"><span class="font-medium">Total size</span><span class="text-muted-foreground">{{ formatBytes(result.size) }}</span></div>
            <div class="flex justify-between"><span class="font-medium">Time</span><span class="text-muted-foreground">{{ buildTime ? formatTime(buildTime) : "N/A" }}</span></div>
          </div>
          <div class="space-y-1.5">
            <Label>Folder name</Label>
            <Input v-model="folderName" />
          </div>
          <Button class="w-full" variant="secondary" :disabled="!folderName.trim()" @click="save">
            <Icon name="lucide:folder-down" class="w-4 h-4 mr-2" /> Save to a folder…
          </Button>
        </div>
        <p v-if="savedTo" class="text-sm text-muted-foreground break-all">
          <Icon name="lucide:check" class="w-4 h-4 inline" /> Saved to {{ savedTo }}
        </p>
      </CardContent>
    </Card>
  </div>
</template>
