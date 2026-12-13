<script setup lang="ts">
import { onMounted, ref } from 'vue';
import { api, setUnauthorizedHandler, type AuthStatus } from '@/api/client';
import { GraduationCapIcon, HistoryIcon, LayoutGridIcon, LogOutIcon, SlidersHorizontalIcon } from '@lucide/vue';
import { toast } from 'vue-sonner';
import 'vue-sonner/style.css';
import { Button } from '@/components/ui/button';
import { Toaster } from '@/components/ui/sonner';
import AuthGate from './views/AuthGate.vue';
import CampusView from './views/CampusView.vue';
import ActivityView from './views/ActivityView.vue';
import SettingsView from './views/SettingsView.vue';

const auth = ref<AuthStatus>();
const error = ref('');
const tab = ref('campus');
const items = [
  { id: 'campus', label: '校园事务', icon: LayoutGridIcon },
  { id: 'activity', label: '执行记录', icon: HistoryIcon },
  { id: 'settings', label: '设置', icon: SlidersHorizontalIcon },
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
}

async function logout() {
  try {
    await api.auth.logout();
    signedOut();
  } catch (err) {
    toast.error(err instanceof Error ? err.message : '退出失败');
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
  <div v-if="!auth" class="flex min-h-dvh items-center justify-center gap-3 p-5">
    <template v-if="error">
      <span role="alert">{{ error }}</span>
      <Button @click="authenticate">重试</Button>
    </template>
    <span v-else>正在连接 autoBUAA…</span>
  </div>
  <AuthGate v-else-if="!auth.authenticated" :initialized="auth.initialized" @authenticated="authenticate" />
  <template v-else>
    <header class="border-b bg-card">
      <div class="mx-auto flex h-15 w-full max-w-6xl items-center justify-between px-4 sm:px-7 md:h-18 lg:px-12">
        <div class="flex items-center gap-2.5 text-xl font-bold tracking-tight">
          <span class="grid size-9 place-items-center rounded-xl bg-primary text-primary-foreground">
            <GraduationCapIcon class="size-6" />
          </span>
          autoBUAA
        </div>
        <nav
          class="fixed inset-x-0 bottom-0 z-20 grid grid-cols-3 gap-1 border-t bg-card p-1.5 pb-[calc(0.375rem+env(safe-area-inset-bottom))] md:static md:flex md:border-0 md:p-0"
          aria-label="主导航"
        >
          <Button
            v-for="item in items"
            :key="item.id"
            :variant="tab === item.id ? 'secondary' : 'ghost'"
            :aria-current="tab === item.id ? 'page' : undefined"
            class="h-12 flex-col gap-1 text-xs md:h-10 md:flex-row md:gap-2 md:px-5 md:text-sm"
            @click="navigate(item.id)"
          >
            <component :is="item.icon" class="size-5" />
            {{ item.label }}
          </Button>
        </nav>
        <Button variant="ghost" size="sm" class="text-muted-foreground" @click="logout">
          <LogOutIcon />
          退出登录
        </Button>
      </div>
    </header>
    <main class="mx-auto w-full max-w-6xl px-4 pt-5 pb-28 sm:px-7 md:py-9 lg:px-12">
      <CampusView v-if="tab === 'campus'" />
      <ActivityView v-else-if="tab === 'activity'" />
      <SettingsView v-else />
    </main>
  </template>
  <Toaster
    position="bottom-right"
    :mobile-offset="auth?.authenticated ? { bottom: 'calc(5rem + env(safe-area-inset-bottom))' } : undefined"
  />
</template>
