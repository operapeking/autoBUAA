<script setup lang="ts">
import { Badge } from '@/components/ui/badge';
defineProps<{ label: string; count: number | null; target: number | null }>();
</script>
<template>
  <div>
    <p class="text-sm text-muted-foreground">{{ label }}</p>
    <div class="flex items-center flex-wrap gap-x-3">
      <p class="metric">{{ count ?? '—' }} / {{ target ?? '—' }}</p>
      <Badge v-if="target && count != null && count >= target" variant="secondary">已达标</Badge>
    </div>
    <progress v-if="target && target > 0 && count != null" :aria-label="label" :value="count" :max="target" />
  </div>
</template>
