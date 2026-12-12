<script setup lang="ts">
import type { HTMLAttributes } from "vue"
import { cn } from "@/lib/utils"

const props = defineProps<{
  class?: HTMLAttributes["class"]
}>()
</script>

<template>
  <div
    data-slot="card"
    :class="
      cn(
        'bg-card text-card-foreground flex flex-col min-w-0 gap-4 sm:gap-5 rounded-2xl border py-4 sm:py-6 shadow-xs',
        props.class,
      )
    "
  >
    <slot />
  </div>
</template>
