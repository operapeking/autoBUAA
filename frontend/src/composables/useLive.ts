import { onMounted, onUnmounted, ref, shallowRef, watch, type WatchSource } from 'vue';

export function useLive<T>(load: () => Promise<T>, source?: WatchSource) {
  const data = shallowRef<T>();
  const error = ref('');
  const loading = ref(true);
  let version = 0;
  let active = true;
  let running = false;
  let timer: ReturnType<typeof setTimeout>;

  async function refresh() {
    if (!active || document.hidden) return;
    const request = ++version;
    running = true;
    clearTimeout(timer);
    try {
      const result = await load();
      if (request === version) {
        data.value = result;
        error.value = '';
      }
    } catch (err) {
      if (request === version) error.value = err instanceof Error ? err.message : '获取状态失败';
    } finally {
      if (request === version) {
        loading.value = running = false;
        timer = setTimeout(refresh, 10000);
      }
    }
  }

  if (source)
    watch(source, () => {
      version++;
      data.value = undefined;
      error.value = '';
      loading.value = true;
      running = false;
      void refresh();
    });
  const wake = () => {
    if (!running) void refresh();
  };
  onMounted(() => {
    wake();
    document.addEventListener('visibilitychange', wake);
    window.addEventListener('focus', wake);
  });
  onUnmounted(() => {
    active = false;
    version++;
    clearTimeout(timer);
    document.removeEventListener('visibilitychange', wake);
    window.removeEventListener('focus', wake);
  });
  return { data, error, loading, refresh };
}
