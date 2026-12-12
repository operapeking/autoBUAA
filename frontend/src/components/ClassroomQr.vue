<script setup lang="ts">
import { ref, watch } from 'vue';
import QRCode from 'qrcode';
import { api } from '@/api/client';
import { Button } from '@/components/ui/button';

const props = defineProps<{ courseId: string }>();
const emit = defineEmits<{ close: []; signed: [] }>();
const auth = ref(false);
const image = ref('');
const status = ref('');
const error = ref('');
const submitting = ref(false);
const attempt = ref(0);

watch(
  [auth, attempt, () => props.courseId],
  ([authorize, , id], _, onCleanup) => {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const expiry = setTimeout(() => emit('close'), authorize ? 600000 : 120000);
    onCleanup(() => {
      stopped = true;
      clearTimeout(timer);
      clearTimeout(expiry);
    });
    image.value = status.value = error.value = '';
    let key = '';
    let lastStatus: string | undefined;
    let restarts = 0;

    async function startAuth() {
      image.value = '';
      const payload = await api.classroom.scanAuthStart();
      if (stopped) return;
      key = payload.key;
      lastStatus = undefined;
      image.value = 'data:image/png;base64,' + payload.qr_png;
      status.value = '请使用“智慧北航”App 扫码并确认授权';
    }

    async function update() {
      if (stopped) return;
      try {
        if (!authorize) {
          const payload = await api.classroom.signinQr(id);
          if (stopped) return;
          const qr = await QRCode.toDataURL(payload.qr_url, { width: 220, margin: 1 });
          if (!stopped) image.value = qr;
        } else if (!key) {
          await startAuth();
        } else {
          const result = await api.classroom.scanAuthPoll(key, lastStatus);
          if (stopped) return;
          lastStatus = result.status;
          if (lastStatus === 'QRCODE_SCAN_SUCC' && result.auth_code) {
            submitting.value = true;
            status.value = '授权成功，正在签到…';
            try {
              const sign = await api.classroom.scanSign(id, result.auth_code);
              if (stopped) return;
              if (!sign.ok) throw new Error(sign.message || '签到失败');
              status.value = sign.message || (sign.already_signed ? '该课程已签到' : '签到成功');
              timer = setTimeout(() => emit('close'), 5000);
            } finally {
              submitting.value = false;
              if (!stopped) emit('signed');
            }
            return;
          }
          if (lastStatus === 'QRCODE_SCAN_ING') status.value = '已扫码，请在“智慧北航”App 中确认授权';
          if (lastStatus === 'QRCODE_SCAN_FAIL' || lastStatus === 'QRCODE_SCAN_ERR') {
            if (++restarts > 3) throw new Error('二维码已失效');
            await startAuth();
          }
        }
        if (!stopped) timer = setTimeout(update, 2000);
      } catch (err) {
        if (stopped) return;
        image.value = status.value = '';
        error.value = err instanceof Error ? err.message : '获取签到状态失败';
      }
    }
    void update();
  },
  { immediate: true },
);
</script>
<template>
  <div class="mt-4 rounded-xl bg-muted p-4 text-center text-sm">
    <p v-if="error" class="text-destructive" role="alert">
      {{ error }}
      <Button size="sm" variant="outline" @click="attempt++">重试</Button>
    </p>
    <img
      v-else-if="image"
      :src="image"
      :alt="auth ? '企业微信授权二维码' : '课堂签到二维码'"
      class="mx-auto size-48 max-w-full object-contain rounded-lg border-8 border-white bg-white"
    />
    <p v-else class="py-12">正在生成二维码…</p>
    <p v-if="!error" class="mt-3" role="status">
      {{ auth ? status : '请使用“智慧北航”App 扫码，二维码每 2 秒更新，2 分钟后收起' }}
    </p>
    <Button variant="link" :disabled="submitting" @click="auth = !auth">
      {{ auth ? '改用课程签到码手动扫码' : '改用授权自动签到' }}
    </Button>
  </div>
</template>
