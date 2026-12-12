import { ref } from 'vue';

export function useAction(after?: () => Promise<void>) {
  const busy = ref(false);
  const error = ref('');
  const message = ref('');
  async function act(action: () => Promise<unknown>) {
    if (busy.value) return;
    busy.value = true;
    error.value = message.value = '';
    try {
      await action();
    } catch (err) {
      error.value = err instanceof Error ? err.message : '操作失败';
    } finally {
      await after?.();
      busy.value = false;
    }
  }
  return { busy, error, message, act };
}
