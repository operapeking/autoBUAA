import { ref } from 'vue';
import { toast } from 'vue-sonner';

export function useAction(after?: () => Promise<void>) {
  const busy = ref(false);
  async function act(action: () => Promise<unknown>) {
    if (busy.value) return;
    busy.value = true;
    try {
      await action();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '操作失败');
    } finally {
      await after?.();
      busy.value = false;
    }
  }
  return { busy, act };
}
