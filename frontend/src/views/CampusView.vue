<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { api, type ModuleConfigItem } from '@/api/client';
import { formatTime, moduleNames, campusDate } from '@/lib/format';
import { useLive } from '@/composables/useLive';
import { useAction } from '@/composables/useAction';
import { sortBoyaCourses } from '@/lib/boya';
import BoyaSelectedCourses from '@/components/BoyaSelectedCourses.vue';
import BoyaCourseSelection from '@/components/BoyaCourseSelection.vue';
import ClassroomCourses from '@/components/ClassroomCourses.vue';
import ProgressMetric from '@/components/ProgressMetric.vue';
import Icon from '@/components/Icon.vue';
import { Button } from '@/components/ui/button';
import { Card, CardHeader, CardTitle, CardContent } from '@/components/ui/card';
import { Switch } from '@/components/ui/switch';
import { Tabs, TabsContent } from '@/components/ui/tabs';
import { TabsList, TabsTrigger } from 'reka-ui';

const modules = ['classroom', 'boya', 'ygdk', 'td'] as const;
type Module = (typeof modules)[number];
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
const {
  busy,
  error: actionError,
  act,
} = useAction(async () => {
  await Promise.all([loadSettings(), refresh()]);
});

watch(tab, () => {
  actionError.value = '';
});
function saveModule(item: ModuleConfigItem, config: Record<string, unknown>, enabled = item.enabled) {
  return act(() => api.modules.update(item.module, { enabled, config_json: config }));
}
async function changeField(item: ModuleConfigItem, key: 'term_target' | 'reminder_time', event: Event) {
  const field = event.target as HTMLInputElement;
  if (field.reportValidity())
    await saveModule(item, { [key]: key === 'term_target' ? field.valueAsNumber : field.value });
  field.value = String(settings.value?.find((m) => m.module === item.module)?.config_json[key] ?? '');
}
const scheduleNames: Record<Module, string> = {
  classroom: '每小时更新课表并安排签到提醒',
  boya: '每 10 分钟更新课程并执行预约',
  ygdk: '每日查询进度并提醒打卡',
  td: '每小时更新锻炼次数',
};
</script>
<template>
  <div class="page-stack">
    <header class="row">
      <div>
        <h1>校园事务</h1>
        <p class="text-sm text-muted-foreground mt-1">{{ today }}</p>
      </div>
      <Button variant="outline" :disabled="busy || loading" @click="act(api[tab].sync)">
        <Icon name="refresh" :class="{ 'animate-spin': busy }" />
        <span>{{ busy ? '处理中…' : '刷新状态' }}</span>
      </Button>
    </header>
    <Tabs v-model="tab" class="gap-4 sm:gap-5">
      <TabsList class="module-tabs" aria-label="校园事务分类">
        <TabsTrigger v-for="id in modules" :key="id" :value="id" :disabled="busy">
          <Icon :name="id" />
          <span>{{ id === 'classroom' ? '今日课堂' : moduleNames[id] }}</span>
        </TabsTrigger>
      </TabsList>
      <div v-if="mod" class="module-options rounded-xl border bg-white py-3 px-4 sm:px-5">
        <div class="row sm:mr-auto" :class="{ 'sm:flex-1': tab === 'classroom' }">
          <div>
            <label for="module-enabled" class="font-medium">{{ scheduleNames[tab] }}</label>
            <p class="text-xs text-muted-foreground mt-1">
              {{ mod.enabled ? '已启用' : '已停用' }}
              <template v-if="mod.last_checked_at">
                · {{ mod.last_error ? '最近尝试' : '更新于' }} {{ formatTime(mod.last_checked_at) }}
              </template>
            </p>
          </div>
          <Switch
            id="module-enabled"
            :aria-label="`启用${moduleNames[tab]}`"
            :model-value="mod.enabled"
            :disabled="busy"
            @update:model-value="(value) => saveModule(mod!, {}, value)"
          />
        </div>
        <template v-if="tab === 'boya'">
          <div class="row">
            <label for="auto-sign">自动签到与签退</label>
            <Switch
              id="auto-sign"
              aria-label="博雅课程自动签到"
              :model-value="mod.config_json.auto_sign !== false"
              :disabled="busy || !mod.enabled"
              @update:model-value="(value) => saveModule(mod!, { auto_sign: value })"
            />
          </div>
          <div class="row">
            <label for="campus-filter">按照账号校区过滤</label>
            <Switch
              id="campus-filter"
              aria-label="博雅课程按照校区过滤"
              :model-value="mod.config_json.filter_by_campus !== false"
              :disabled="busy"
              @update:model-value="(value) => saveModule(mod!, { filter_by_campus: value })"
            />
          </div>
        </template>
        <div v-if="tab === 'ygdk'" class="row">
          <label for="reminder-time">每日提醒时间</label>
          <input
            id="reminder-time"
            class="compact-input"
            type="time"
            required
            :value="mod.config_json.reminder_time"
            :disabled="busy"
            @change="changeField(mod, 'reminder_time', $event)"
          />
        </div>
        <div v-if="tab === 'td'" class="row">
          <label for="td-term-target">学期目标次数</label>
          <input
            id="td-term-target"
            class="compact-input w-24"
            type="number"
            required
            min="1"
            max="10000"
            step="1"
            :value="mod.config_json.term_target"
            :disabled="busy"
            @change="changeField(mod, 'term_target', $event)"
          />
        </div>
      </div>
      <p v-if="actionError || settingsError || error || mod?.last_error" role="alert" class="error-box">
        {{ actionError || settingsError || error || mod?.last_error }}
      </p>
      <p
        v-if="mod && !mod.last_checked_at && !mod.enabled && !actionError"
        class="text-sm text-muted-foreground"
      >
        首次使用请在设置中连接校园账号，再刷新状态或启用自动更新。
      </p>
      <p v-if="loading" class="empty-state" role="status">正在获取校园事务…</p>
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
              <ProgressMetric label="本周" :count="sunshine.week_count" :target="sunshine.week_target" />
            </div>
            <p v-else class="empty-state">暂无打卡记录</p>
            <p v-if="data.sunshine.synced_at && mod?.last_error" class="text-xs text-muted-foreground mt-5">
              数据更新于 {{ formatTime(data.sunshine.synced_at) }}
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
              <ProgressMetric
                label="本学期 TD 合计"
                :count="fitness.term_count"
                :target="fitness.term_target"
              />
              <div class="grid grid-cols-3 gap-2 mt-6 text-sm">
                <div
                  v-for="(count, label) in {
                    'TD 考勤机': fitness.attendance_count,
                    活动转换: fitness.activity_count,
                    奔跑在北航: fitness.running_count,
                  }"
                  :key="label"
                >
                  <p class="text-muted-foreground">{{ label }}</p>
                  <p class="text-xl font-semibold mt-2">{{ count ?? '—' }}</p>
                </div>
              </div>
            </template>
            <p v-if="fitness?.term_count == null" class="empty-state">当前学期暂无锻炼次数</p>
            <p v-if="data.fitness.synced_at && mod?.last_error" class="text-xs text-muted-foreground mt-5">
              数据更新于 {{ formatTime(data.fitness.synced_at) }}
            </p>
          </CardContent>
        </Card>
      </TabsContent>
    </Tabs>
  </div>
</template>
