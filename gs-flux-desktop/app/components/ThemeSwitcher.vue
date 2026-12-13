<script setup lang="ts">
// "system" follows the OS; the choice is remembered by @nuxtjs/color-mode.
const colorMode = useColorMode();

const options = [
  { value: "system", label: "System", icon: "lucide:monitor" },
  { value: "light", label: "Light", icon: "lucide:sun" },
  { value: "dark", label: "Dark", icon: "lucide:moon" },
];

const current = computed(
  () => options.find((o) => o.value === colorMode.preference) ?? options[0]!,
);
</script>

<template>
  <DropdownMenu>
    <DropdownMenuTrigger as-child>
      <Button variant="outline" size="icon" aria-label="Change theme">
        <ClientOnly>
          <Icon :name="current.icon" class="w-4 h-4" />
        </ClientOnly>
      </Button>
    </DropdownMenuTrigger>
    <DropdownMenuContent align="end" class="min-w-[9rem]">
      <DropdownMenuRadioGroup v-model="colorMode.preference">
        <DropdownMenuRadioItem v-for="o in options" :key="o.value" :value="o.value">
          <span class="flex items-center gap-2">
            <Icon :name="o.icon" class="w-4 h-4" /> {{ o.label }}
          </span>
        </DropdownMenuRadioItem>
      </DropdownMenuRadioGroup>
    </DropdownMenuContent>
  </DropdownMenu>
</template>
