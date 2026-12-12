<script setup lang="ts">
import { ref } from 'vue';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Alert } from '@/components/ui/alert';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Label } from '@/components/ui/label';
import { api, ApiError } from '@/api/client';

const props = defineProps<{
  initialized: boolean;
}>();

const emit = defineEmits<{
  (e: 'authenticated'): void;
}>();

const password = ref('');
const confirmPassword = ref('');
const loading = ref(false);
const error = ref('');

async function handleSubmit() {
  error.value = '';
  if (!password.value) {
    error.value = '请输入管理员密码';
    return;
  }
  if (!props.initialized) {
    if (password.value.length < 6) {
      error.value = '管理员密码至少 6 位';
      return;
    }
    if (password.value !== confirmPassword.value) {
      error.value = '两次输入的密码不一致';
      return;
    }
  }
  loading.value = true;
  try {
    if (props.initialized) {
      await api.auth.login(password.value);
    } else {
      await api.auth.setup(password.value);
    }
    emit('authenticated');
  } catch (err) {
    error.value = err instanceof ApiError ? err.message : '认证失败';
  } finally {
    loading.value = false;
  }
}
</script>

<template>
  <div class="flex min-h-dvh items-center justify-center p-5">
    <Card class="w-full max-w-sm">
      <CardHeader>
        <CardTitle class="text-xl">autoBUAA</CardTitle>
        <CardDescription>{{ initialized ? '登录校园事务助手' : '设置管理员密码（至少 6 位）' }}</CardDescription>
      </CardHeader>
      <CardContent>
        <form class="grid gap-4" @submit.prevent="handleSubmit">
          <Alert v-if="error" variant="destructive">{{ error }}</Alert>
          <div class="grid gap-2">
            <Label for="admin-pwd">管理员密码</Label>
            <Input
              id="admin-pwd"
              v-model="password"
              type="password"
              :autocomplete="initialized ? 'current-password' : 'new-password'"
              placeholder="请输入密码"
            />
          </div>
          <div v-if="!initialized" class="grid gap-2">
            <Label for="admin-pwd-confirm">确认密码</Label>
            <Input
              id="admin-pwd-confirm"
              v-model="confirmPassword"
              type="password"
              autocomplete="new-password"
              placeholder="再次输入密码"
            />
          </div>
          <Button class="w-full" type="submit" :disabled="loading">
            {{ loading ? '提交中...' : initialized ? '登录' : '完成初始化并登录' }}
          </Button>
        </form>
      </CardContent>
    </Card>
  </div>
</template>
