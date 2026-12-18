<script setup lang="ts">
import { ref, watch } from 'vue';
import QRCode from 'qrcode';
import { api } from '@/api/client';
import { Button } from '@/components/ui/button';

const props = defineProps<{ courseId: string }>();
const emit = defineEmits<{ close: []; signed: [] }>();
const auth = ref(false);
const noAuth = ref(false);
const image = ref('');
const status = ref('');
const error = ref('');
const submitting = ref(false);
const attempt = ref(0);

function isNetworkFailure(err: unknown) {
  const name = typeof err === 'object' && err !== null && 'name' in err ? String(err.name) : '';
  return err instanceof TypeError || name === 'AbortError' || name === 'TimeoutError' || name === 'NetworkError';
}

function toggleNoAuth() {
  noAuth.value = !noAuth.value;
  auth.value = false;
}

watch(
  [auth, noAuth, attempt, () => props.courseId],
  ([authorize, auto, , id], _, onCleanup) => {
    let stopped = false;
    let running = false;
    let finished = false;
    let failed = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let closeTimer: ReturnType<typeof setTimeout> | undefined;
    const expiry = setTimeout(() => emit('close'), authorize ? 600000 : 120000);
    const wake = () => {
      if (!stopped && !finished && !failed && !running && timer === undefined && !document.hidden) void update();
    };
    document.addEventListener('visibilitychange', wake);
    window.addEventListener('focus', wake);
    onCleanup(() => {
      stopped = true;
      clearTimeout(timer);
      clearTimeout(closeTimer);
      clearTimeout(expiry);
      document.removeEventListener('visibilitychange', wake);
      window.removeEventListener('focus', wake);
    });
    image.value = status.value = error.value = '';
    let key = '';
    let authCode = '';
    let lastStatus: string | undefined;
    let restarts = 0;
    let autoTried = false;

    function schedule() {
      if (stopped || finished || failed || document.hidden) return;
      clearTimeout(timer);
      timer = setTimeout(() => {
        timer = undefined;
        void update();
      }, 2000);
    }

    async function startAuth() {
      key = '';
      authCode = '';
      lastStatus = undefined;
      image.value = '';
      const payload = await api.classroom.scanAuthStart();
      if (stopped) return;
      key = payload.key;
      image.value = 'data:image/png;base64,' + payload.qr_png;
      status.value = '请使用“智慧北航”App 扫码并确认授权';
    }

    async function submitSign(code: string) {
      submitting.value = true;
      status.value = '授权成功，正在签到…';
      try {
        const sign = await api.classroom.scanSign(id, code);
        if (stopped) return;
        if (!sign.ok) throw new Error(sign.message || '签到失败');
        status.value = sign.message || (sign.already_signed ? '该课程已签到' : '签到成功');
        finished = true;
        closeTimer = setTimeout(() => emit('close'), 5000);
        emit('signed');
      } finally {
        submitting.value = false;
      }
    }

    async function update() {
      if (stopped || running || finished || failed || document.hidden) return;
      running = true;
      try {
        if (auto) {
          if (!autoTried) {
            autoTried = true;
            submitting.value = true;
            try {
              const sign = await api.classroom.autoSign(id);
              if (stopped) return;
              if (!sign.ok) throw new Error(sign.message || '签到失败');
              status.value = sign.message || (sign.already_signed ? '该课程已签到' : '签到成功');
              finished = true;
              closeTimer = setTimeout(() => emit('close'), 5000);
              emit('signed');
            } finally {
              submitting.value = false;
            }
          }
        } else if (!authorize) {
          const payload = await api.classroom.signinQr(id);
          if (stopped) return;
          const qr = await QRCode.toDataURL(payload.qr_url, { width: 220, margin: 1 });
          if (!stopped) {
            image.value = qr;
            status.value = '';
          }
        } else if (!key) {
          await startAuth();
        } else if (authCode) {
          await submitSign(authCode);
        } else {
          const result = await api.classroom.scanAuthPoll(key, lastStatus);
          if (stopped) return;
          lastStatus = result.status;
          if (lastStatus === 'QRCODE_SCAN_SUCC' && result.auth_code) {
            authCode = result.auth_code;
            await submitSign(authCode);
          } else {
            if (lastStatus === 'QRCODE_SCAN_NEVER') status.value = '请使用“智慧北航”App 扫码并确认授权';
            if (lastStatus === 'QRCODE_SCAN_ING') status.value = '已扫码，请在“智慧北航”App 中确认授权';
            if (lastStatus === 'QRCODE_SCAN_FAIL' || lastStatus === 'QRCODE_SCAN_ERR') {
              if (++restarts > 3) throw new Error('二维码已失效');
              await startAuth();
            }
          }
        }
        if (!stopped && !auto) schedule();
      } catch (err) {
        if (stopped) return;
        if (!auto && isNetworkFailure(err)) {
          error.value = '';
          if (authorize) {
            status.value = key ? '网络连接中断，恢复后自动继续签到…' : '网络连接中断，正在重新获取授权二维码…';
          } else {
            status.value = '网络连接中断，恢复后自动刷新二维码…';
          }
          schedule();
        } else {
          failed = true;
          image.value = status.value = '';
          error.value =
            auto && isNetworkFailure(err)
              ? '网络连接中断，请重试'
              : err instanceof Error
                ? err.message
                : '获取签到状态失败';
        }
      } finally {
        running = false;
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
    <p v-else class="py-12">{{ noAuth ? status || '正在免授权签到…' : '正在生成二维码…' }}</p>
    <p v-if="!error && !noAuth" class="mt-3" role="status">
      {{ auth ? status : status || '请使用“智慧北航”App 扫码，二维码每 2 秒更新，2 分钟后收起' }}
    </p>
    <div class="flex flex-wrap justify-center gap-x-2">
      <Button variant="link" :disabled="submitting" @click="toggleNoAuth">
        {{ noAuth ? '改用课程签到码手动扫码' : '免授权签到' }}
      </Button>
      <Button v-if="!noAuth" variant="link" :disabled="submitting" @click="auth = !auth">
        {{ auth ? '改用课程签到码手动扫码' : '改用授权自动签到' }}
      </Button>
    </div>
  </div>
</template>
