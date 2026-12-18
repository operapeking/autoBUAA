<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { ActivityIcon, BookOpenIcon, CalendarCheckIcon, RefreshCwIcon, SunIcon } from '@lucide/vue';
import { api, type ModuleConfigItem } from '@/api/client';
import { formatTime, moduleNames, campusDate } from '@/lib/format';
import { useLive } from '@/composables/useLive';
import { useAction } from '@/composables/useAction';
import { sortBoyaCourses } from '@/lib/boya';
import BoyaSelectedCourses from '@/components/BoyaSelectedCourses.vue';
import BoyaCourseSelection from '@/components/BoyaCourseSelection.vue';
import ClassroomCourses from '@/components/ClassroomCourses.vue';
import ProgressMetric from '@/components/ProgressMetric.vue';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Button } from '@/components/ui/button';
import { Card, CardHeader, CardTitle, CardContent } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Switch } from '@/components/ui/switch';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';

const modules = ['classroom', 'boya', 'ygdk', 'td'] as const;
type Module = (typeof modules)[number];
const icons = { classroom: CalendarCheckIcon, boya: BookOpenIcon, ygdk: SunIcon, td: ActivityIcon };
const tab = ref<Module>('classroom');
const { data: settings, error: settingsError, refresh: loadSettings } = useLive(api.modules.list);
const mod = computed(() => settings.value?.find((m) => m.module === tab.value));
const { data, error, loading, refresh } = useLive(async () => {
  switch (tab.value) {
    case 'classroom':
      return { classroom: (await api.classroom.courses()).courses };
    case 'boya':
      return { boya: await api.boya.courses() };
    case 'ygdk':
      return { sunshine: await api.ygdk.overview() };
    case 'td':
      return { fitness: await api.td.overview() };
  }
}, tab);
const selected = computed(() => sortBoyaCourses(data.value?.boya?.courses.filter((c) => c.selected) ?? []));
const available = computed(() => sortBoyaCourses(data.value?.boya?.courses.filter((c) => !c.selected) ?? []));
const sunshine = computed(() => data.value?.sunshine?.overview);
const fitness = computed(() => data.value?.fitness?.overview);
const today = ref(campusDate.format());
watch(settings, () => {
  today.value = campusDate.format();
});
const { busy, act } = useAction(async () => {
  await Promise.all([loadSettings(), refresh()]);
});
function saveModule(item: ModuleConfigItem, config: Record<string, unknown>) {
  return act(() => api.modules.update(item.module, config));
}
async function changeField(item: ModuleConfigItem, key: 'term_target' | 'reminder_time', event: Event) {
  const field = event.target as HTMLInputElement;
  if (field.reportValidity())
    await saveModule(item, { [key]: key === 'term_target' ? field.valueAsNumber : field.value });
  field.value = String(settings.value?.find((m) => m.module === item.module)?.config_json[key] ?? '');
}
</script>
<template>
  <div class="grid gap-4 md:gap-6">
    <header class="flex items-center justify-between gap-3">
      <div>
        <h1 class="text-2xl font-semibold tracking-tight md:text-[1.75rem]">校园事务</h1>
        <p class="mt-1 text-sm text-muted-foreground">{{ today }}</p>
        <p v-if="mod?.last_checked_at" class="mt-0.5 text-xs text-muted-foreground">
          {{ mod.last_error ? '最近尝试' : '更新于' }} {{ formatTime(mod.last_checked_at) }}
        </p>
      </div>
      <Button variant="outline" :disabled="busy || loading" @click="act(api[tab].sync)">
        <RefreshCwIcon :class="{ 'animate-spin': busy }" />
        <span>{{ busy ? '处理中…' : '刷新状态' }}</span>
      </Button>
    </header>
    <Tabs v-model="tab" class="gap-4 sm:gap-5">
      <TabsList class="grid h-auto w-full grid-cols-4" aria-label="校园事务分类">
        <TabsTrigger
          v-for="id in modules"
          :key="id"
          :value="id"
          :disabled="busy"
          class="flex-col gap-1.5 py-2 text-[13px] sm:flex-row sm:text-sm"
        >
          <component :is="icons[id]" class="size-5" />
          <span>{{ id === 'classroom' ? '今日课堂' : moduleNames[id] }}</span>
        </TabsTrigger>
      </TabsList>
      <Card v-if="mod" class="py-4">
        <CardContent class="flex flex-col gap-3 text-sm sm:flex-row sm:flex-wrap sm:items-center sm:gap-x-6">
          <div v-if="tab === 'classroom'" class="flex items-center justify-between gap-3">
            <Label for="classroom-auto-sign">自动签到</Label>
            <Switch
              id="classroom-auto-sign"
              :model-value="mod.config_json.auto_sign !== false"
              :disabled="busy"
              @update:model-value="(value) => saveModule(mod!, { auto_sign: value })"
            />
          </div>
          <template v-if="tab === 'boya'">
            <div class="flex items-center justify-between gap-3">
              <Label for="auto-sign">自动签到与签退</Label>
              <Switch
                id="auto-sign"
                :model-value="mod.config_json.auto_sign !== false"
                :disabled="busy"
                @update:model-value="(value) => saveModule(mod!, { auto_sign: value })"
              />
            </div>
            <div class="flex items-center justify-between gap-3">
              <Label for="campus-filter">按照账号校区过滤</Label>
              <Switch
                id="campus-filter"
                :model-value="mod.config_json.filter_by_campus !== false"
                :disabled="busy"
                @update:model-value="(value) => saveModule(mod!, { filter_by_campus: value })"
              />
            </div>
          </template>
          <div v-if="tab === 'ygdk'" class="flex items-center justify-between gap-3">
            <Label for="reminder-time">提醒时间</Label>
            <Input
              id="reminder-time"
              class="w-32"
              type="time"
              required
              :model-value="String(mod.config_json.reminder_time ?? '')"
              :disabled="busy"
              @change="changeField(mod, 'reminder_time', $event)"
            />
          </div>
          <div v-if="tab === 'td'" class="flex items-center justify-between gap-3">
            <Label for="td-term-target">学期目标</Label>
            <Input
              id="td-term-target"
              class="w-24"
              type="number"
              required
              min="1"
              max="10000"
              step="1"
              :model-value="String(mod.config_json.term_target ?? '')"
              :disabled="busy"
              @change="changeField(mod, 'term_target', $event)"
            />
          </div>
        </CardContent>
      </Card>
      <Alert v-if="settingsError || error || mod?.last_error" variant="destructive">
        <AlertDescription>{{ settingsError || error || mod?.last_error }}</AlertDescription>
      </Alert>
      <p v-if="mod && !mod.last_checked_at" class="text-sm text-muted-foreground">尚未更新</p>
      <p v-if="loading" class="py-10 text-center text-sm text-muted-foreground" role="status">正在获取校园事务…</p>
      <TabsContent value="classroom">
        <ClassroomCourses v-if="data?.classroom" :courses="data.classroom" :busy="busy" @signed="refresh" />
      </TabsContent>
      <TabsContent value="boya" class="space-y-4">
        <template v-if="data?.boya">
          <Card v-if="data.boya.statistics.categories?.length">
            <CardContent class="grid grid-cols-2 gap-5 md:grid-cols-4">
              <ProgressMetric
                v-for="category in data.boya.statistics.categories"
                :key="category.sub_category"
                :label="category.sub_category"
                :count="category.passed_count"
                :target="category.required_count"
              />
            </CardContent>
          </Card>
          <BoyaSelectedCourses
            :courses="selected"
            :busy="busy"
            @sign="(id, type) => act(() => api.boya.sign(id, type))"
            @drop="(id) => act(() => api.boya.drop(id))"
          />
          <BoyaCourseSelection
            :courses="available"
            :busy="busy"
            @reserve="(id) => act(() => api.boya.reserve(id))"
            @cancel-reservation="(id) => act(() => api.boya.cancelReservation(id))"
            @select="(id) => act(() => api.boya.select(id))"
          />
        </template>
      </TabsContent>
      <TabsContent value="ygdk">
        <Card v-if="data?.sunshine">
          <CardHeader>
            <CardTitle>{{ sunshine?.term_name || '阳光打卡进度' }}</CardTitle>
          </CardHeader>
          <CardContent>
            <div v-if="sunshine" class="grid grid-cols-2 gap-5 sm:gap-10">
              <ProgressMetric label="本学期" :count="sunshine.term_count" :target="sunshine.term_target" />
              <ProgressMetric label="当前" :count="sunshine.week_count" :target="sunshine.week_target" />
            </div>
            <p v-else class="py-10 text-center text-sm text-muted-foreground">暂无打卡记录</p>
            <p v-if="data.sunshine.synced_at && mod?.last_error" class="mt-5 text-xs text-muted-foreground">
              更新于 {{ formatTime(data.sunshine.synced_at) }}
            </p>
          </CardContent>
        </Card>
      </TabsContent>
      <TabsContent value="td">
        <Card v-if="data?.fitness">
          <CardHeader>
            <CardTitle>{{ fitness?.term_name || '体能锻炼进度' }}</CardTitle>
          </CardHeader>
          <CardContent>
            <template v-if="fitness">
              <ProgressMetric label="本学期 TD 合计" :count="fitness.term_count" :target="fitness.term_target" />
              <div class="mt-6 grid grid-cols-3 gap-2 text-sm">
                <div
                  v-for="(count, label) in {
                    'TD 考勤机': fitness.attendance_count,
                    活动转换: fitness.activity_count,
                    奔跑在北航: fitness.running_count,
                  }"
                  :key="label"
                >
                  <p class="text-muted-foreground">{{ label }}</p>
                  <p class="mt-2 text-xl font-semibold">{{ count ?? '—' }}</p>
                </div>
              </div>
            </template>
            <p v-if="fitness?.term_count == null" class="py-10 text-center text-sm text-muted-foreground">
              当前学期暂无记录
            </p>
            <p v-if="data.fitness.synced_at && mod?.last_error" class="mt-5 text-xs text-muted-foreground">
              更新于 {{ formatTime(data.fitness.synced_at) }}
            </p>
          </CardContent>
        </Card>
      </TabsContent>
    </Tabs>
  </div>
</template>
