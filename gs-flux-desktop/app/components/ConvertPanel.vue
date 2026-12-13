<script setup lang="ts">
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import {
  open as dialogOpen,
  save as dialogSave,
} from "@tauri-apps/plugin-dialog";

interface SelectedFile {
  name: string;
  size: number;
  path: string;
}
interface ConversionResult {
  path: string;
  size: number;
}
interface LodInfo {
  levels: number;
  counts: number[];
  total: number;
  hasEnvironment: boolean;
}

const selectedFormat = ref<FormatKey>("binary_ply");
const convertedFormat = ref<FormatKey>("binary_ply");
const isConverting = ref(false);
const busy = useState("busy", () => false);
watch(isConverting, (v) => (busy.value = v));
onBeforeUnmount(() => (busy.value = false));
const isCancelling = ref(false);
const { fraction: progress, stage: progressStage, reset: resetProgress } = useProgress();

async function cancel() {
  isCancelling.value = true;
  await invoke("cancel_operation");
}
const selectedFile = ref<SelectedFile | null>(null);
const conversionError = ref<string | null>(null);
const outputFileName = ref("");
const conversionTime = ref<number | null>(null);
const convertedFileSize = ref<number | null>(null);
const tempFilePath = ref<string | null>(null);
const isDragging = ref(false);

// streamed SOG input (a lod-meta.json)
const lodInfo = ref<LodInfo | null>(null);
const lodLevel = ref("0");
const includeEnv = ref(true);

// SOG output options
const sogEffort = ref("balanced");
const threads = ref(""); // empty = automatic
const threadCount = computed(() => {
  const n = Math.floor(Number(threads.value));
  return threads.value.trim() !== "" && n >= 1 ? n : null;
});
const isSogTarget = computed(() => selectedFormat.value.startsWith("sog"));
const isPlyTarget = computed(() => ["binary_ply", "ascii_ply"].includes(selectedFormat.value));
const plyNormals = ref(true);
// SPZ v2 and v3 are gzip files: 1 is quickest, 9 smallest
const spzLevel = ref("5");
const isSpzTarget = computed(() => ["spz_v2", "spz_v3"].includes(selectedFormat.value));
// splats with NaN or infinite values are dropped unless this is on
const keepInvalid = ref(false);

const isStreamedInput = computed(
  () => selectedFile.value?.name === "lod-meta.json",
);

const acceptedExtensions = [...inputExtensions, "lod-meta.json"].join(", ");

async function pickFile() {
  try {
    const path = await dialogOpen({
      multiple: false,
      title: "Select a file to convert",
      filters: [
        { name: "Gaussian splatting files", extensions: [...inputExtensions, "json"] },
      ],
    });
    if (typeof path === "string") await selectPath(path);
  } catch (error) {
    console.error(error);
    conversionError.value = "Failed to open the file dialog.";
  }
}

async function selectPath(path: string) {
  try {
    const metadata = await invoke<{ name: string; size: number }>(
      "get_file_metadata",
      { path },
    );
    await handleFileSelection({ ...metadata, path });
  } catch (error) {
    conversionError.value = String(error);
  }
}

async function handleFileSelection(file: SelectedFile) {
  const ext = file.name.split(".").pop()?.toLowerCase() ?? "";
  if (file.name !== "lod-meta.json" && !inputExtensions.includes(ext)) {
    conversionError.value = `Unsupported file type. Use one of: ${acceptedExtensions}`;
    return;
  }
  selectedFile.value = file;
  conversionError.value = null;
  tempFilePath.value = null;
  conversionTime.value = null;
  lodInfo.value = null;
  lodLevel.value = "0";
  if (file.name === "lod-meta.json") {
    try {
      lodInfo.value = await invoke<LodInfo>("get_lod_info", { path: file.path });
      includeEnv.value = lodInfo.value.hasEnvironment;
    } catch (error) {
      conversionError.value = String(error);
      selectedFile.value = null;
      return;
    }
  }
  updateOutputFileName();
}

function updateOutputFileName() {
  if (!selectedFile.value) return;
  let base = selectedFile.value.name.replace(/\.[^/.]+$/, "");
  if (isStreamedInput.value) base = `lod${lodLevel.value}`;
  outputFileName.value = `${base}.${fileExtension[selectedFormat.value]}`;
}
watch([selectedFormat, lodLevel], updateOutputFileName);

async function convertFile() {
  if (!selectedFile.value) return;
  isConverting.value = true;
  conversionError.value = null;
  tempFilePath.value = null;
  convertedFileSize.value = null;
  convertedFormat.value = selectedFormat.value;
  resetProgress();
  const start = performance.now();
  const effort = isSogTarget.value ? sogEffort.value : null;
  try {
    const result = isStreamedInput.value
      ? await invoke<ConversionResult>("convert_streamed_to_temp_file", {
          indexPath: selectedFile.value.path,
          lod: Number(lodLevel.value),
          includeEnvironment: includeEnv.value,
          targetFormat: selectedFormat.value,
          sogEffort: effort,
          threads: threadCount.value,
          plyNormals: isPlyTarget.value ? plyNormals.value : null,
          spzLevel: isSpzTarget.value ? Number(spzLevel.value) : null,
          keepInvalid: keepInvalid.value,
        })
      : await invoke<ConversionResult>("convert_to_temp_file", {
          inputPath: selectedFile.value.path,
          sourceFormat: selectedFile.value.name.split(".").pop() || "",
          targetFormat: selectedFormat.value,
          sogEffort: effort,
          threads: threadCount.value,
          plyNormals: isPlyTarget.value ? plyNormals.value : null,
          spzLevel: isSpzTarget.value ? Number(spzLevel.value) : null,
          keepInvalid: keepInvalid.value,
        });
    tempFilePath.value = result.path;
    convertedFileSize.value = result.size;
    conversionTime.value = performance.now() - start;
  } catch (error) {
    if (error !== "cancelled") {
      conversionError.value =
        typeof error === "string" ? error : "An unknown conversion error occurred";
    }
  } finally {
    isConverting.value = false;
    isCancelling.value = false;
  }
}

async function saveFile() {
  if (!tempFilePath.value) return;
  try {
    const savePath = await dialogSave({
      title: "Save converted file",
      defaultPath: outputFileName.value,
      filters: [
        {
          name: `${supportedFormats[convertedFormat.value]} file`,
          extensions: [outputFileName.value.split(".").pop() || ""],
        },
      ],
    });
    if (savePath) {
      await invoke("save_converted_file", {
        tempPath: tempFilePath.value,
        finalPath: savePath,
      });
      tempFilePath.value = null;
      conversionError.value = null;
      saved.value = true;
    }
  } catch (error) {
    conversionError.value = "Failed to save the file.";
    console.error(error);
  }
}
const saved = ref(false);
watch(tempFilePath, (v) => v && (saved.value = false));

function clearAll() {
  selectedFile.value = null;
  tempFilePath.value = null;
  convertedFileSize.value = null;
  conversionError.value = null;
  outputFileName.value = "";
  conversionTime.value = null;
  lodInfo.value = null;
  saved.value = false;
}

// Drag and drop: the webview reports real file paths through Tauri.
let unlisten: (() => void) | undefined;
onMounted(async () => {
  try {
    unlisten = await getCurrentWebview().onDragDropEvent((event) => {
      const p = event.payload;
      if (p.type === "enter" || p.type === "over") isDragging.value = true;
      else if (p.type === "leave") isDragging.value = false;
      else if (p.type === "drop") {
        isDragging.value = false;
        if (!isConverting.value && p.paths[0]) selectPath(p.paths[0]);
      }
    });
  } catch {
    /* not running inside Tauri */
  }
});
onBeforeUnmount(() => unlisten?.());
</script>

<template>
  <div class="grid grid-cols-1 lg:grid-cols-2 gap-6 w-full">
    <!-- Input -->
    <Card>
      <CardHeader>
        <CardTitle>Input</CardTitle>
        <CardDescription>Pick a file, or drop it anywhere on the window.</CardDescription>
      </CardHeader>
      <CardContent class="space-y-4">
        <button
          class="relative rounded-lg border-2 border-dashed p-8 text-center transition-colors w-full cursor-pointer"
          :class="[
            isDragging ? 'border-primary bg-primary/5' : 'border-border hover:border-primary/50',
            isConverting ? 'opacity-60 pointer-events-none' : '',
          ]"
          @click="pickFile"
        >
          <div class="pointer-events-none flex flex-col items-center gap-3">
            <div class="w-12 h-12 rounded-full bg-primary/10 text-primary flex items-center justify-center">
              <Icon name="lucide:upload" class="w-6 h-6" />
            </div>
            <p class="text-sm"><span class="font-medium">Click to select</span> or drag and drop</p>
            <p class="text-xs text-muted-foreground">{{ acceptedExtensions }}</p>
          </div>
        </button>

        <div v-if="selectedFile" class="rounded-lg bg-muted/50 p-4 space-y-3">
          <div class="flex items-center justify-between gap-2">
            <div class="min-w-0">
              <p class="text-sm font-medium truncate">{{ selectedFile.name }}</p>
              <p class="text-xs text-muted-foreground">{{ formatBytes(selectedFile.size) }}</p>
            </div>
            <div class="flex items-center gap-2 shrink-0">
              <Badge v-if="isStreamedInput" variant="secondary">Streamed SOG</Badge>
              <Button variant="ghost" size="icon" :disabled="isConverting" @click="clearAll">
                <Icon name="lucide:x" class="w-4 h-4" />
              </Button>
            </div>
          </div>

          <!-- Streamed SOG: choose the level -->
          <template v-if="isStreamedInput && lodInfo">
            <Separator />
            <div class="space-y-3">
              <div class="space-y-1.5">
                <Label>LOD level</Label>
                <Select v-model="lodLevel" :disabled="isConverting">
                  <SelectTrigger class="w-full"><SelectValue /></SelectTrigger>
                  <SelectContent>
                    <SelectItem v-for="i in lodInfo.levels" :key="i" :value="String(i - 1)">
                      Level {{ i - 1 }}{{ i === 1 ? " (most detailed)" : "" }}
                      <span v-if="lodInfo.counts[i - 1]" class="text-muted-foreground">
                        · {{ lodInfo.counts[i - 1].toLocaleString() }} splats
                      </span>
                    </SelectItem>
                  </SelectContent>
                </Select>
              </div>
              <div v-if="lodInfo.hasEnvironment" class="flex items-center justify-between">
                <Label for="env">Include environment</Label>
                <Switch id="env" v-model="includeEnv" :disabled="isConverting" />
              </div>
            </div>
          </template>
        </div>

        <Alert v-if="conversionError" variant="destructive">
          <Icon name="lucide:circle-alert" class="w-4 h-4" />
          <AlertTitle>Something went wrong</AlertTitle>
          <AlertDescription>{{ conversionError }}</AlertDescription>
        </Alert>
      </CardContent>
      <CardFooter class="flex flex-wrap justify-between items-end gap-4">
        <div class="space-y-1.5">
          <Label>Convert to</Label>
          <FormatPicker v-model="selectedFormat" :disabled="isConverting" />
        </div>
        <!-- One button, fixed width: Convert, then Stop while it runs -->
        <Button
          size="lg"
          class="w-40"
          :variant="isConverting ? 'destructive' : 'default'"
          :disabled="isConverting ? isCancelling : !selectedFile"
          @click="isConverting ? cancel() : convertFile()"
        >
          <Icon v-if="isCancelling" name="lucide:loader-2" class="w-4 h-4 mr-2 animate-spin" />
          <Icon v-else-if="isConverting" name="lucide:square" class="w-4 h-4 mr-2" />
          <Icon v-else name="lucide:zap" class="w-4 h-4 mr-2" />
          {{ isCancelling ? "Stopping…" : isConverting ? "Stop" : "Convert" }}
        </Button>
      </CardFooter>

      <!-- SPZ options -->
      <CardContent v-if="isSpzTarget" class="pt-0">
        <div class="flex items-center justify-between gap-4 rounded-md border p-3">
          <div class="space-y-0.5">
            <Label>Compression</Label>
            <p class="text-xs text-muted-foreground">
              Higher levels make a smaller file but take longer. Above 5 the gain is small.
            </p>
          </div>
          <Select v-model="spzLevel" :disabled="isConverting">
            <SelectTrigger class="w-44"><SelectValue /></SelectTrigger>
            <SelectContent>
              <SelectItem value="1">1 - Fastest</SelectItem>
              <SelectItem value="3">3</SelectItem>
              <SelectItem value="5">5 - Balanced</SelectItem>
              <SelectItem value="7">7</SelectItem>
              <SelectItem value="9">9 - Smallest</SelectItem>
            </SelectContent>
          </Select>
        </div>
      </CardContent>

      <!-- PLY options -->
      <CardContent v-if="isPlyTarget" class="pt-0">
        <div class="flex items-center justify-between gap-4 rounded-md border p-3">
          <div class="space-y-0.5">
            <Label for="ply-normals">Include normals (nx, ny, nz)</Label>
            <p class="text-xs text-muted-foreground">
              Always zero. Only some old tools built for the original 3DGS files need them; turning
              this off makes the file 12 bytes smaller per splat.
            </p>
          </div>
          <Switch id="ply-normals" v-model="plyNormals" :disabled="isConverting" />
        </div>
      </CardContent>

      <!-- Invalid splats -->
      <CardContent class="pt-0">
        <div class="flex items-center justify-between gap-4 rounded-md border p-3">
          <div class="space-y-0.5">
            <Label for="keep-invalid">Keep invalid splats</Label>
            <p class="text-xs text-muted-foreground">
              Splats with NaN or infinite values cannot be drawn and are dropped by default.
              Turn this on for an exact copy.
            </p>
          </div>
          <Switch id="keep-invalid" v-model="keepInvalid" :disabled="isConverting" />
        </div>
      </CardContent>

      <!-- Options -->
      <CardContent v-if="isSogTarget" class="pt-0">
        <Collapsible v-slot="{ open }">
          <CollapsibleTrigger as-child>
            <Button variant="outline" class="w-full justify-between">
              <span class="flex items-center">
                <Icon name="lucide:sliders-horizontal" class="w-4 h-4 mr-2" /> SOG options
              </span>
              <Icon
                name="lucide:chevron-down"
                class="w-4 h-4 transition-transform duration-200"
                :class="{ 'rotate-180': open }"
              />
            </Button>
          </CollapsibleTrigger>
          <CollapsibleContent class="pt-2 space-y-1.5">
            <Label>SH palette effort</Label>
            <Select v-model="sogEffort" :disabled="isConverting">
              <SelectTrigger class="w-full"><SelectValue /></SelectTrigger>
              <SelectContent>
                <SelectItem value="fast">Fast — quickest, coarser colours</SelectItem>
                <SelectItem value="balanced">Balanced</SelectItem>
                <SelectItem value="quality">Quality — slowest, best palette</SelectItem>
              </SelectContent>
            </Select>
            <div class="space-y-1.5 pt-2">
              <Label>Threads</Label>
              <Input v-model="threads" type="number" min="1" placeholder="Auto (all cores, up to 16)" :disabled="isConverting" />
              <p class="text-xs text-muted-foreground">Fewer threads leave the computer more responsive; more is faster.</p>
            </div>
          </CollapsibleContent>
        </Collapsible>
      </CardContent>
    </Card>

    <!-- Output -->
    <Card>
      <CardHeader>
        <CardTitle>Output</CardTitle>
      </CardHeader>
      <CardContent>
        <div v-if="isConverting" class="py-10 flex flex-col items-center gap-3 text-muted-foreground">
          <Icon name="lucide:loader-2" class="w-8 h-8 animate-spin" />
          <template v-if="progress !== null">
            <Progress :model-value="progress * 100" class="w-full max-w-xs" />
            <p class="text-sm">{{ isCancelling ? "Stopping…" : progressStage }} · {{ Math.round(progress * 100) }}%</p>
          </template>
          <p v-else class="text-sm">{{ isCancelling ? "Stopping…" : "Converting… large scenes can take a while." }}</p>
        </div>

        <div v-else-if="tempFilePath || saved" class="space-y-4">
          <div class="rounded-lg bg-muted/50 p-4 space-y-2 text-sm">
            <div class="flex justify-between"><span class="font-medium">File size</span><span class="text-muted-foreground">{{ convertedFileSize !== null ? formatBytes(convertedFileSize) : "N/A" }}</span></div>
            <div class="flex justify-between"><span class="font-medium">Format</span><span class="text-muted-foreground">{{ supportedFormats[convertedFormat] }}</span></div>
            <div class="flex justify-between"><span class="font-medium">Time</span><span class="text-muted-foreground">{{ conversionTime ? formatTime(conversionTime) : "N/A" }}</span></div>
          </div>
          <Button v-if="tempFilePath" class="w-full" size="lg" @click="saveFile">
            <Icon name="lucide:download" class="w-4 h-4 mr-2" /> Save {{ outputFileName }}
          </Button>
          <p v-else class="text-sm text-center text-muted-foreground">
            <Icon name="lucide:check" class="w-4 h-4 inline" /> Saved.
          </p>
        </div>

        <div v-else class="py-10 text-center text-muted-foreground">
          <Icon name="lucide:file-output" class="w-10 h-10 mx-auto mb-2 opacity-50" />
          <p class="text-sm">The converted file will show up here.</p>
        </div>
      </CardContent>
    </Card>
  </div>
</template>
