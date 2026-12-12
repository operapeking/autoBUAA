<script setup lang="ts">
import { ref } from 'vue';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Card } from '@/components/ui/card';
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
  <div class="auth-page">
    <Card class="w-full max-w-sm p-7">
      <form @submit.prevent="handleSubmit">
        <h1 class="mb-1.5 text-[22px]">autoBUAA</h1>
        <p class="mb-4.5 text-muted-foreground">
          {{ initialized ? '登录校园事务助手' : '设置管理员密码（至少 6 位）' }}
        </p>

        <div v-if="error" role="alert" class="error-box mb-4">{{ error }}</div>

        <div class="field mb-3">
          <label for="admin-pwd">管理员密码</label>
          <Input
            id="admin-pwd"
            v-model="password"
            type="password"
            :autocomplete="initialized ? 'current-password' : 'new-password'"
            placeholder="请输入密码"
          />
        </div>

        <div v-if="!initialized" class="field mb-4">
          <label for="admin-pwd-confirm">确认密码</label>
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
    </Card>
  </div>
</template>
