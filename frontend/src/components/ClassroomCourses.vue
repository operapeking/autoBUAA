<script setup lang="ts">
import { ref, watch } from 'vue';
import type { ClassroomCourse } from '@/api/client';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardAction, CardHeader, CardTitle, CardContent } from '@/components/ui/card';
import ClassroomQr from './ClassroomQr.vue';
import { CalendarCheckIcon, QrCodeIcon } from '@lucide/vue';

const props = defineProps<{ courses: ClassroomCourse[]; busy: boolean }>();
defineEmits<{ signed: [] }>();
const open = ref('');
watch(
  () => props.courses,
  (courses) => {
    if (!courses.some((course) => course.course_sched_id === open.value)) open.value = '';
  },
);
function time(value: string) {
  return value.match(/\d{1,2}:\d{2}/)?.[0] || value || '待公布';
}
</script>
<template>
  <Card>
    <CardHeader>
      <CardTitle>今日课程</CardTitle>
      <CardAction v-if="courses.length" class="text-sm text-muted-foreground">
        已签到 {{ courses.filter((c) => c.signed).length }} / {{ courses.length }}
      </CardAction>
    </CardHeader>
    <CardContent>
      <div v-if="!courses.length" class="py-10 text-center text-sm text-muted-foreground">
        <CalendarCheckIcon class="mx-auto mb-3 size-9 text-primary" />
        今日暂无课程
      </div>
      <article
        v-for="course in courses"
        :key="course.course_sched_id"
        class="border-b last:border-0 py-5 first:pt-0 last:pb-0"
      >
        <div class="grid grid-cols-[1fr_auto] sm:grid-cols-[8rem_1fr_auto_auto] gap-x-3 gap-y-2 items-center">
          <p class="tabular-nums text-sm sm:text-base font-semibold text-primary">
            {{ time(course.class_begin_time) }} – {{ time(course.class_end_time) }}
          </p>
          <h4 class="row-start-2 sm:row-start-auto font-medium text-[15px] sm:text-base">
            {{ course.course_name }}
          </h4>
          <Badge class="justify-self-end" :variant="course.signed ? 'secondary' : 'outline'">
            {{ course.signed ? '已签到' : '待签到' }}
          </Badge>
          <Button
            variant="outline"
            size="sm"
            :disabled="busy"
            :aria-expanded="open === course.course_sched_id"
            @click="open = open === course.course_sched_id ? '' : course.course_sched_id"
          >
            <QrCodeIcon />
            <span>{{ open === course.course_sched_id ? '关闭二维码' : '扫码签到' }}</span>
          </Button>
        </div>
        <ClassroomQr
          v-if="open === course.course_sched_id"
          :course-id="open"
          @close="open = ''"
          @signed="$emit('signed')"
        />
      </article>
    </CardContent>
  </Card>
</template>
