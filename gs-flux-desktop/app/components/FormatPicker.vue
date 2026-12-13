<script setup lang="ts">
// Nested format menu: PLY, SPZ and SOG open a sub-menu with their variants.
const model = defineModel<FormatKey>({ required: true });
defineProps<{ disabled?: boolean }>();
</script>

<template>
  <DropdownMenu>
    <DropdownMenuTrigger as-child :disabled="disabled">
      <Button variant="outline" class="w-[200px] justify-between">
        {{ supportedFormats[model] }}
        <Icon name="lucide:chevrons-up-down" class="w-4 h-4 opacity-50" />
      </Button>
    </DropdownMenuTrigger>
    <DropdownMenuContent align="start" class="w-[200px]">
      <DropdownMenuLabel>Formats</DropdownMenuLabel>
      <DropdownMenuSeparator />
      <DropdownMenuSub v-for="group in formatGroups" :key="group.label">
        <DropdownMenuSubTrigger>{{ group.label }}</DropdownMenuSubTrigger>
        <DropdownMenuSubContent>
          <DropdownMenuRadioGroup v-model="model">
            <DropdownMenuRadioItem v-for="item in group.items" :key="item.value" :value="item.value">
              {{ item.label }}
            </DropdownMenuRadioItem>
          </DropdownMenuRadioGroup>
        </DropdownMenuSubContent>
      </DropdownMenuSub>
      <DropdownMenuSeparator />
      <DropdownMenuRadioGroup v-model="model">
        <DropdownMenuRadioItem value="glb">glTF (.glb)</DropdownMenuRadioItem>
        <DropdownMenuRadioItem value="splat">SPLAT</DropdownMenuRadioItem>
        <DropdownMenuRadioItem value="csv">CSV</DropdownMenuRadioItem>
      </DropdownMenuRadioGroup>
    </DropdownMenuContent>
  </DropdownMenu>
</template>
