<script setup lang="ts">
import { onMounted, ref } from 'vue';
import { api, setUnauthorizedHandler, type AuthStatus } from '@/api/client';
import { Button } from '@/components/ui/button';
import Icon from '@/components/Icon.vue';
import AuthGate from './views/AuthGate.vue';
import CampusView from './views/CampusView.vue';
import ActivityView from './views/ActivityView.vue';
import SettingsView from './views/SettingsView.vue';

const auth = ref<AuthStatus>();
const error = ref('');
const tab = ref('campus');
const items = [
  { id: 'campus', label: '校园事务' },
  { id: 'activity', label: '执行记录' },
  { id: 'settings', label: '设置' },
] as const;

async function authenticate() {
  error.value = '';
  try {
    auth.value = await api.auth.status();
  } catch (err) {
    error.value = err instanceof Error ? err.message : '连接失败';
  }
}

function signedOut() {
  auth.value = { initialized: true, authenticated: false };
  tab.value = 'campus';
  error.value = '';
}

async function logout() {
  try {
    await api.auth.logout();
    signedOut();
  } catch (err) {
    error.value = err instanceof Error ? err.message : '退出失败';
  }
}

function navigate(id: string) {
  tab.value = id;
  window.scrollTo(0, 0);
}
onMounted(() => {
  setUnauthorizedHandler(signedOut);
  void authenticate();
});
</script>

<template>
  <div v-if="!auth" class="auth-page gap-3">
    <template v-if="error">
      <span role="alert">{{ error }}</span>
      <Button @click="authenticate">重试</Button>
    </template>
    <span v-else>正在连接 autoBUAA…</span>
  </div>
  <AuthGate v-else-if="!auth.authenticated" :initialized="auth.initialized" @authenticated="authenticate" />
  <template v-else>
    <header class="border-b bg-white">
      <div class="page-width flex items-center justify-between h-15 md:h-18">
        <div class="brand">
          <span class="brand-mark"><Icon name="logo" /></span>
          autoBUAA
        </div>
        <nav class="nav-list" aria-label="主导航">
          <button
            v-for="item in items"
            :key="item.id"
            :aria-current="tab === item.id ? 'page' : undefined"
            @click="navigate(item.id)"
          >
            <Icon :name="item.id" />
            {{ item.label }}
          </button>
        </nav>
        <Button variant="ghost" size="sm" class="text-muted-foreground" @click="logout">
          <Icon name="logout" />
          退出登录
        </Button>
      </div>
    </header>
    <main class="page-width main-area">
      <p v-if="error" role="alert" class="error-box mb-5">{{ error }}</p>
      <CampusView v-if="tab === 'campus'" />
      <ActivityView v-else-if="tab === 'activity'" />
      <SettingsView v-else />
    </main>
  </template>
</template>
