<script setup lang="ts">
import { Label } from '@/components/ui/label';
import { NativeSelect, NativeSelectOption } from '@/components/ui/native-select';
import { Alert } from '@/components/ui/alert';
import { reactive, ref } from 'vue';
import { api, type CampusOption, type NetworkMode } from '@/api/client';
import { networkNames } from '@/lib/format';
import { useAction } from '@/composables/useAction';
import { useLive } from '@/composables/useLive';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Card, CardHeader, CardTitle, CardContent } from '@/components/ui/card';
import NotificationSettings from '@/components/NotificationSettings.vue';
const form = reactive({
  student_id: '',
  password: '',
  campus: '北京' as CampusOption,
  network_mode: 'webvpn' as NetworkMode,
});
const captcha = ref('');
const passwords = reactive({ old: '', next: '' });
let initialized = false;
const {
  data: account,
  error: loadError,
  refresh,
} = useLive(async () => {
  if (initialized) return api.account.get();
  const [acc, net] = await Promise.all([api.account.get(), api.network.get()]);
  form.student_id = acc.student_id;
  form.campus = acc.campus;
  form.network_mode = net.network_mode;
  initialized = true;
  return acc;
});
const { busy, error, message, act } = useAction(refresh);
const admin = useAction();

async function changePassword() {
  await api.auth.changePassword(passwords.old, passwords.next);
  passwords.old = passwords.next = '';
  admin.message.value = '管理员密码已更新';
}
async function submitCaptcha() {
  const result = await api.account.submitCaptcha(captcha.value);
  if (!result.ok) throw new Error(result.message || '验证码认证失败');
  captcha.value = '';
  message.value = '校园账号已连接';
}
async function saveAndLogin() {
  await api.account.update({
    student_id: form.student_id,
    campus: form.campus,
    password: form.password || undefined,
  });
  await api.network.set(form.network_mode);
  form.password = '';
  const result = await api.account.login();
  message.value = result.ok ? '校园账号已连接' : result.message || '请输入验证码';
}
const authNames: Record<string, string> = {
  authenticated: '已连接',
  configured: '已配置',
  unconfigured: '等待配置',
  captcha_required: '需要验证码',
  failed: '登录失败',
  expired: '登录已过期',
};
</script>
<template>
  <div class="grid gap-4 md:gap-6">
    <header><h1 class="text-2xl font-semibold tracking-tight md:text-[1.75rem]">设置</h1></header>
    <Alert v-if="error || loadError" variant="destructive">{{ error || loadError }}</Alert>
    <Alert v-if="message" role="status">{{ message }}</Alert>
    <Card>
      <CardHeader>
        <CardTitle>
          校园账号
          <span class="ml-3 text-sm font-normal text-muted-foreground">
            {{ authNames[account?.auth_status || ''] || account?.auth_status }}
          </span>
        </CardTitle>
      </CardHeader>
      <CardContent>
        <form class="space-y-5" @submit.prevent="act(saveAndLogin)">
          <div class="grid gap-5 sm:grid-cols-2">
            <div class="grid gap-2">
              <Label for="student">学号</Label>
              <Input id="student" v-model="form.student_id" required autocomplete="username" />
            </div>
            <div class="grid gap-2">
              <Label for="campus-password">统一认证密码</Label>
              <Input
                id="campus-password"
                v-model="form.password"
                type="password"
                autocomplete="current-password"
                :required="!account?.has_password"
                :placeholder="account?.has_password ? '留空保留已保存密码' : ''"
              />
            </div>
            <div class="grid gap-2 [&>[data-slot=native-select-wrapper]]:w-full">
              <Label for="campus">校区</Label>
              <NativeSelect id="campus" v-model="form.campus">
                <NativeSelectOption value="北京">北京（学院路与沙河）</NativeSelectOption>
                <NativeSelectOption value="学院路">学院路</NativeSelectOption>
                <NativeSelectOption value="沙河">沙河</NativeSelectOption>
                <NativeSelectOption value="杭州">杭州</NativeSelectOption>
              </NativeSelect>
            </div>
            <div class="grid gap-2 [&>[data-slot=native-select-wrapper]]:w-full">
              <Label for="network">网络连接</Label>
              <NativeSelect id="network" v-model="form.network_mode">
                <NativeSelectOption v-for="(name, mode) in networkNames" :key="mode" :value="mode">
                  {{ name }}
                </NativeSelectOption>
              </NativeSelect>
            </div>
          </div>
          <p v-if="account?.auth_error" class="text-sm text-destructive">{{ account.auth_error }}</p>
          <Button :disabled="busy || !account" type="submit">{{ busy ? '正在连接…' : '保存并连接' }}</Button>
        </form>
        <form
          v-if="account?.auth_status === 'captcha_required'"
          class="mt-6 flex gap-3 items-center flex-wrap"
          @submit.prevent="act(submitCaptcha)"
        >
          <img
            v-if="account.has_captcha_image"
            :src="`/api/v1/account/captcha/image?v=${account.updated_at}`"
            alt="统一认证验证码"
            class="h-12 rounded border"
          />
          <Input v-model="captcha" aria-label="验证码" class="w-36" required placeholder="验证码" />
          <Button type="submit" :disabled="busy">提交验证码</Button>
        </form>
      </CardContent>
    </Card>
    <NotificationSettings />
    <Card>
      <CardHeader><CardTitle>管理员密码</CardTitle></CardHeader>
      <CardContent>
        <Alert v-if="admin.error.value" variant="destructive" class="mb-4">{{ admin.error.value }}</Alert>
        <Alert v-if="admin.message.value" role="status" class="mb-4">{{ admin.message.value }}</Alert>
        <form class="flex flex-wrap gap-3" @submit.prevent="admin.act(changePassword)">
          <Input
            v-model="passwords.old"
            aria-label="当前管理员密码"
            type="password"
            autocomplete="current-password"
            required
            placeholder="当前密码"
            class="sm:w-52"
          />
          <Input
            v-model="passwords.next"
            aria-label="新管理员密码"
            type="password"
            autocomplete="new-password"
            minlength="6"
            required
            placeholder="新密码（至少 6 位）"
            class="sm:w-52"
          />
          <Button variant="outline" type="submit" :disabled="admin.busy.value">修改密码</Button>
        </form>
      </CardContent>
    </Card>
  </div>
</template>
