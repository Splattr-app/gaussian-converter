<script setup lang="ts">
const tab = ref("convert");
// Set by the panels while they work. Switching tabs unmounts a panel, which would lose the
// operation, so the tabs are locked until it ends.
const busy = useState("busy", () => false);
</script>

<template>
  <div class="min-h-screen bg-linear-to from-background to-muted/20 p-6">
    <div class="max-w-5xl mx-auto">
      <div class="flex justify-end mb-2"><ThemeSwitcher /></div>
      <div class="text-center mb-6">
        <div class="flex items-center justify-center gap-1">
          <img src="/favicon.ico" class="w-15" />
          <h1 class="text-4xl font-bold text-foreground mb-2">GS Flux</h1>
        </div>
        <p class="text-muted-foreground">
          Convert between Gaussian Splatting formats, including streamed SOG with levels of detail
        </p>
      </div>

      <Tabs v-model="tab" class="w-full">
        <TabsList class="grid w-full max-w-sm mx-auto grid-cols-2 mb-6">
          <TabsTrigger value="convert" :disabled="busy && tab !== 'convert'">
            <Icon name="lucide:repeat" class="w-4 h-4 mr-2" /> Convert
          </TabsTrigger>
          <TabsTrigger value="lod" :disabled="busy && tab !== 'lod'">
            <Icon name="lucide:layers" class="w-4 h-4 mr-2" /> Build LOD
          </TabsTrigger>
        </TabsList>
        <TabsContent value="convert"><ConvertPanel /></TabsContent>
        <TabsContent value="lod"><LodBuilder /></TabsContent>
      </Tabs>
    </div>
  </div>
</template>
