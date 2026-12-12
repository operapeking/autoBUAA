<script setup lang="ts">
import { Badge } from '@/components/ui/badge';
import { Progress } from '@/components/ui/progress';
defineProps<{ label: string; count: number | null; target: number | null }>();
</script>
<template>
  <div>
    <p class="text-sm text-muted-foreground">{{ label }}</p>
    <div class="flex flex-wrap items-center gap-x-3">
      <p class="my-2 text-xl font-semibold tabular-nums sm:text-3xl">{{ count ?? '—' }} / {{ target ?? '—' }}</p>
      <Badge v-if="target && count != null && count >= target" variant="secondary">已达标</Badge>
    </div>
    <Progress
      v-if="target && target > 0 && count != null"
      :aria-label="label"
      :model-value="Math.min(100, (count / target) * 100)"
    />
  </div>
</template>
