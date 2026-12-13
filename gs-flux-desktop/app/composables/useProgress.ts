import { listen } from "@tauri-apps/api/event";

/**
 * Progress of the running operation, from the `progress` events of the backend.
 * `fraction` is null until the first report, so formats that report nothing keep a spinner.
 */
export function useProgress() {
  const fraction = ref<number | null>(null);
  const stage = ref("");
  let unlisten: (() => void) | undefined;

  onMounted(async () => {
    try {
      unlisten = await listen<{ fraction: number; stage: string }>(
        "progress",
        (e) => {
          fraction.value = e.payload.fraction;
          stage.value = e.payload.stage;
        },
      );
    } catch {
      /* not running inside Tauri */
    }
  });
  onBeforeUnmount(() => unlisten?.());

  function reset() {
    fraction.value = null;
    stage.value = "";
  }
  return { fraction, stage, reset };
}
