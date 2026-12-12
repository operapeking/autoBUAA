<script setup lang="ts">
import { computed } from 'vue';
import { useCourseTime } from '@/lib/boya';
import type { BoyaCourse } from '@/api/client';
import { formatTime } from '@/lib/format';
import BoyaCourseDetails from './BoyaCourseDetails.vue';
import { Card, CardHeader, CardTitle, CardContent } from '@/components/ui/card';
import { Button } from '@/components/ui/button';
const props = defineProps<{ courses: BoyaCourse[]; busy: boolean }>();
defineEmits<{ reserve: [id: number]; cancelReservation: [id: number]; select: [id: number] }>();
const now = useCourseTime();
const rows = computed(() =>
  props.courses.map((course) => {
    const start = Date.parse(course.select_start || '');
    const end = Date.parse(course.select_end || '');
    const valid = start < end;
    const full = course.max_count !== null && course.current_count >= course.max_count;
    const reserved = ['enabled', 'paused'].includes(course.reservation_status || '');
    const canReserve = valid && now.value < end;
    const canSelect = canReserve && now.value >= start && !full;
    const status = !valid
      ? '报名时间待公布'
      : now.value >= end
        ? '报名已截止'
        : now.value < start
          ? '即将开放'
          : full
            ? '人数已满'
            : '报名中';
    return { course, reserved, canReserve, canSelect, status, valid };
  }),
);
</script>

<template>
  <Card aria-labelledby="boya-selection-title">
    <CardHeader>
      <div class="flex items-center justify-between gap-3">
        <CardTitle id="boya-selection-title">选择课程</CardTitle>
        <span class="text-sm text-muted-foreground">{{ courses.length }} 门</span>
      </div>
    </CardHeader>
    <CardContent>
      <p v-if="!courses.length" class="empty-state">暂无可选课程</p>
      <article
        v-for="{ course, reserved, canReserve, canSelect, status, valid } in rows"
        :key="course.course_id"
        class="border-b last:border-b-0 py-5 first:pt-0 last:pb-0 grid gap-4 md:grid-cols-2"
      >
        <BoyaCourseDetails :course="course" />
        <div class="flex flex-wrap items-center justify-between gap-4">
          <div class="text-xs text-muted-foreground space-y-1">
            <p class="font-medium text-sm text-primary">{{ status }}</p>
            <p v-if="valid">
              报名时间 {{ formatTime(course.select_start) }} — {{ formatTime(course.select_end) }}
            </p>
            <p>报名人数 {{ course.current_count }} / {{ course.max_count ?? '不限' }}</p>
            <p v-if="reserved" class="text-primary">
              {{ course.reservation_status === 'paused' ? '预约已暂停' : '已预约报名' }}
            </p>
          </div>
          <div class="flex flex-wrap gap-2">
            <Button
              v-if="reserved"
              variant="outline"
              size="sm"
              :disabled="busy"
              @click="$emit('cancelReservation', course.course_id)"
            >
              <span>取消预约</span>
            </Button>
            <Button
              v-else-if="canReserve"
              variant="outline"
              size="sm"
              :disabled="busy"
              @click="$emit('reserve', course.course_id)"
            >
              <span>预约报名</span>
            </Button>
            <Button v-if="canSelect" size="sm" :disabled="busy" @click="$emit('select', course.course_id)">
              <span>报名</span>
            </Button>
          </div>
        </div>
      </article>
    </CardContent>
  </Card>
</template>
