<script setup lang="ts">
import { Label } from '@/components/ui/label';
import { Alert } from '@/components/ui/alert';
import { onMounted, reactive, ref } from 'vue';
import { api, type NotificationRule } from '@/api/client';
import { useAction } from '@/composables/useAction';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Switch } from '@/components/ui/switch';
import { Card, CardHeader, CardTitle, CardContent } from '@/components/ui/card';

const channelId = ref<number>();
const hasKey = ref(false);
const form = reactive({
  enabled: false,
  server_url: 'https://api.day.app',
  device_key: '',
  group: 'autoBUAA',
});
const rules = ref<NotificationRule[]>([]);
const { busy, error, message, act } = useAction();
const timedRules = ['signup_reminder', 'signin_reminder', 'signout_reminder'];

async function load() {
  const [channels, items] = await Promise.all([api.notifications.channels(), api.notifications.rules()]);
  const channel = channels[0];
  if (!channel) throw new Error('找不到 Bark 通知通道');
  channelId.value = channel.id;
  form.enabled = channel.enabled;
  form.server_url = channel.server_url;
  form.group = channel.extra.group || 'autoBUAA';
  hasKey.value = channel.has_device_key;
  rules.value = items;
}
onMounted(() => act(load));
async function save(event: SubmitEvent) {
  const id = channelId.value;
  if (!id) return;
  const test = event.submitter?.id === 'test-bark';
  const key = form.device_key.trim();
  if (form.enabled && !hasKey.value && !key) throw new Error('请输入设备密钥');
  await api.notifications.updateChannel(id, { ...form, device_key: key || undefined, name: 'Bark' });
  if (key) hasKey.value = true;
  form.device_key = '';
  if (test) {
    const result = await api.notifications.test(id);
    if (!result.ok) throw new Error(result.message || '推送失败，请查看通知记录');
  }
  message.value = test ? '测试通知已发送' : '通知设置已保存';
}
async function update(rule: NotificationRule, enabled: boolean, advance_minutes = rule.advance_minutes) {
  await api.notifications.updateRule(rule.id, { enabled, advance_minutes });
  Object.assign(rule, { enabled, advance_minutes });
}
async function changeMinutes(rule: NotificationRule, event: Event) {
  const input = event.target as HTMLInputElement;
  if (input.reportValidity()) await act(() => update(rule, rule.enabled, input.valueAsNumber));
  input.value = String(rule.advance_minutes);
}
</script>
<template>
  <Card>
    <CardHeader><CardTitle>Bark 通知</CardTitle></CardHeader>
    <CardContent class="space-y-5">
      <Alert v-if="error" variant="destructive">{{ error }}</Alert>
      <Button v-if="!channelId && !busy" variant="outline" @click="act(load)">重新获取通知设置</Button>
      <form v-if="channelId" class="space-y-5" @submit.prevent="act(() => save($event))">
        <div class="flex items-center justify-between gap-3">
          <Label for="bark-enabled">启用推送</Label>
          <Switch id="bark-enabled" v-model="form.enabled" :disabled="busy" />
        </div>
        <div class="grid gap-4 sm:grid-cols-2">
          <div class="grid gap-2">
            <Label for="bark-url">服务器地址</Label>
            <Input id="bark-url" v-model="form.server_url" type="url" required :disabled="busy" />
          </div>
          <div class="grid gap-2">
            <Label for="bark-key">设备密钥</Label>
            <Input
              id="bark-key"
              v-model="form.device_key"
              type="password"
              autocomplete="off"
              :disabled="busy"
              :required="form.enabled && !hasKey"
              :placeholder="hasKey ? '留空保留已保存密钥' : ''"
            />
          </div>
        </div>
        <div class="flex flex-wrap gap-2">
          <Button type="submit" :disabled="busy">保存通知设置</Button>
          <Button id="test-bark" variant="outline" type="submit" :disabled="busy || !form.enabled">
            测试推送
          </Button>
        </div>
        <Alert v-if="message" role="status">{{ message }}</Alert>
      </form>
      <div v-if="rules.length" class="border-t pt-5">
        <h4 class="font-semibold">提醒规则</h4>
        <div
          v-for="rule in rules"
          :key="rule.id"
          class="grid items-center grid-cols-[1fr_auto] sm:grid-cols-[1fr_auto_auto] gap-x-5 gap-y-2 text-sm py-3 border-b last:border-0 last:pb-0"
        >
          <Label :for="`rule-${rule.id}`">{{ rule.description || rule.event_type }}</Label>
          <label
            v-if="timedRules.includes(rule.event_type)"
            class="col-span-2 row-start-2 flex items-center gap-2 text-muted-foreground sm:col-span-1 sm:col-start-2 sm:row-start-1"
          >
            提前
            <Input
              type="number"
              class="w-20"
              required
              min="0"
              max="180"
              :model-value="String(rule.advance_minutes)"
              :aria-label="`${rule.description}提前分钟`"
              :disabled="busy || !rule.enabled"
              @change="changeMinutes(rule, $event)"
            />
            分钟
          </label>
          <Switch
            :id="`rule-${rule.id}`"
            class="col-start-2 sm:col-start-3 row-start-1"
            :model-value="rule.enabled"
            :disabled="busy"
            @update:model-value="(value) => act(() => update(rule, value))"
          />
        </div>
      </div>
    </CardContent>
  </Card>
</template>
