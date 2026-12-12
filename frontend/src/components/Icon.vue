<script setup lang="ts">
const paths = {
  logo: 'M3 20 12 4l9 16M8 16h8M12 10l-2 4',
  campus: 'M3 4h7v7H3zM14 4h7v4h-7zM14 12h7v8h-7zM3 15h7v5H3z',
  activity: 'M3 11a9 9 0 1 1 2 7M3 5v6h6M12 7v5l3 2',
  settings: 'M4 7h5m4 0h7M4 17h10m4 0h2M9 7a2 2 0 1 0 4 0 2 2 0 1 0-4 0m5 10a2 2 0 1 0 4 0 2 2 0 1 0-4 0',
  logout: 'M11 4H4v16h7m-2-8h12m-5-5 5 5-5 5',
  refresh: 'M20 10a8 8 0 0 0-14-3L4 10m0-6v6h6m-6 4a8 8 0 0 0 14 3l2-3m0 6v-6h-6',
  classroom: 'M3 6h18v15H3zM7 3v6M17 3v6M3 11h18M9 16l2 2 4-4',
  boya: 'M12 6Q7 3 2 5v14q5-2 10 1 5-3 10-1V5q-5-2-10 1v14',
  ygdk: 'M17 12a5 5 0 1 1-10 0 5 5 0 1 1 10 0M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5',
  td: 'M2 12h5l3-9 4 18 3-9h5',
  qr: 'M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h3v3h4m-7 4h3m4 0h.1m0-7h-.1',
};
defineProps<{ name: keyof typeof paths }>();
</script>
<template>
  <svg
    class="size-5"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    stroke-width="1.8"
    stroke-linecap="round"
    stroke-linejoin="round"
    aria-hidden="true"
  >
    <path :d="paths[name]" />
  </svg>
</template>
