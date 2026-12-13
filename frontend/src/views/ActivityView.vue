<script setup lang="ts">
import { NativeSelect, NativeSelectOption } from '@/components/ui/native-select';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { computed, ref } from 'vue';
import { api, type ExecutionItem, type NotificationEvent } from '@/api/client';
import { taskNames, moduleNames, notificationStatusNames } from '@/lib/format';
import { useLive } from '@/composables/useLive';
import { Card, CardContent } from '@/components/ui/card';
import { Tabs, TabsList, TabsTrigger, TabsContent } from '@/components/ui/tabs';
import ActivityRecord from '@/components/ActivityRecord.vue';

const sections = { executions: '任务记录', notifications: '通知记录', schedules: '任务计划' };
const tab = ref<keyof typeof sections>('executions');
const filter = ref('');
const { data, error, loading } = useLive(
  async () => {
    const module = filter.value;
    switch (tab.value) {
      case 'executions':
        return { executions: await api.tasks.executions(module) };
      case 'notifications':
        return { events: await api.notifications.events(module) };
      case 'schedules':
        return { schedules: await api.tasks.schedules(module) };
    }
  },
  computed(() => [tab.value, filter.value]),
);

function executionTimes(execution: ExecutionItem) {
  return [
    { label: '计划执行', value: execution.scheduled_for },
    { label: '开始执行', value: execution.started_at },
    { label: '执行结束', value: execution.finished_at },
    {
      label: '下次重试',
      value: ['pending', 'waiting', 'pending_confirm'].includes(execution.status)
        ? execution.resume_at || execution.next_retry_at
        : null,
    },
  ];
}
function notificationTimes(event: NotificationEvent) {
  const delivery = event.deliveries?.at(-1);
  return [
    { label: '创建时间', value: event.created_at },
    { label: delivery?.status === 'succeeded' ? '发送时间' : '最近尝试', value: delivery?.attempted_at },
    { label: '下次发送', value: event.status === 'pending' ? event.next_retry_at : null },
  ];
}
function notificationText(event: NotificationEvent) {
  const last = event.deliveries?.at(-1);
  return [event.body.replace(/\s*\|\s*/g, '\n'), last?.status === 'failed' ? last.error_message : null]
    .filter(Boolean)
    .join('\n');
}
</script>
<template>
  <div class="grid gap-4 md:gap-6">
    <header class="flex items-center justify-between gap-3">
      <h1 class="text-2xl font-semibold tracking-tight md:text-[1.75rem]">执行记录</h1>
      <NativeSelect v-model="filter" aria-label="筛选业务">
        <NativeSelectOption value="">全部业务</NativeSelectOption>
        <NativeSelectOption v-for="(name, id) in moduleNames" :key="id" :value="id">{{ name }}</NativeSelectOption>
      </NativeSelect>
    </header>
    <Tabs v-model="tab" class="gap-4">
      <TabsList class="sm:w-fit" aria-label="记录分类">
        <TabsTrigger v-for="(name, id) in sections" :key="id" :value="id" class="sm:px-6">
          {{ name }}
        </TabsTrigger>
      </TabsList>
      <Alert v-if="error" variant="destructive"><AlertDescription>{{ error }}</AlertDescription></Alert>
      <p v-if="loading" role="status" class="py-10 text-center text-sm text-muted-foreground">正在获取记录…</p>
      <TabsContent value="executions">
        <Card v-if="data?.executions" class="py-1 sm:py-2">
          <CardContent>
            <p v-if="!data.executions.length" class="py-10 text-center text-sm text-muted-foreground">暂无执行记录</p>
            <ActivityRecord
              v-for="execution in data.executions"
              :key="execution.id"
              :title="taskNames[execution.task_type] || '自动任务'"
              :module="execution.module"
              :status="execution.status"
              :description="execution.result_summary || execution.wait_reason || execution.error_message"
              :times="executionTimes(execution)"
            />
          </CardContent>
        </Card>
      </TabsContent>
      <TabsContent value="notifications">
        <Card v-if="data?.events" class="py-1 sm:py-2">
          <CardContent>
            <p v-if="!data.events.length" class="py-10 text-center text-sm text-muted-foreground">暂无通知</p>
            <ActivityRecord
              v-for="event in data.events"
              :key="event.id"
              :title="event.title"
              :module="event.module"
              :status="event.status"
              :status-text="notificationStatusNames[event.status]"
              :description="notificationText(event)"
              :times="notificationTimes(event)"
            />
          </CardContent>
        </Card>
      </TabsContent>
      <TabsContent value="schedules">
        <Card v-if="data?.schedules" class="py-1 sm:py-2">
          <CardContent>
            <p v-if="!data.schedules.length" class="py-10 text-center text-sm text-muted-foreground">暂无计划</p>
            <ActivityRecord
              v-for="schedule in data.schedules"
              :key="schedule.id"
              :title="schedule.name"
              :module="schedule.module"
              :status="schedule.status"
              :status-text="schedule.blocking_reason && schedule.status === 'enabled' ? '受阻' : undefined"
              :description="schedule.status === 'enabled' ? schedule.blocking_reason : null"
              :times="[
                { label: '下次执行', value: schedule.status === 'enabled' ? schedule.next_run_at : null },
              ]"
            />
          </CardContent>
        </Card>
      </TabsContent>
    </Tabs>
  </div>
</template>
