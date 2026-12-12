<script setup lang="ts">
import { computed } from 'vue';
import type { BoyaCourse } from '@/api/client';
import { formatTime } from '@/lib/format';
import { useCourseTime, attendanceStatus, assessmentStatus } from '@/lib/boya';
import BoyaCourseDetails from './BoyaCourseDetails.vue';
import { Card, CardHeader, CardTitle, CardContent } from '@/components/ui/card';
import { Button } from '@/components/ui/button';
const props = defineProps<{ courses: BoyaCourse[]; busy: boolean }>();
const emit = defineEmits<{ sign: [id: number, type: 1 | 2]; drop: [chosenId: number] }>();
const now = useCourseTime();
const rows = computed(() =>
  props.courses.map((course) => ({ course, actions: signActions(course), droppable: canDrop(course) })),
);
function signActions(course: BoyaCourse) {
  if (!course.has_autonomous_sign) return [];
  return (
    [
      {
        type: 1,
        label: '签到',
        done: course.signin_done,
        start: course.signin_start,
        end: course.signin_end,
      },
      {
        type: 2,
        label: '签退',
        done: course.signout_done,
        start: course.signout_start,
        end: course.signout_end,
      },
    ] as const
  ).filter(
    (action) =>
      !action.done &&
      action.start &&
      action.end &&
      Date.parse(action.start) < Date.parse(action.end) &&
      now.value < Date.parse(action.end),
  );
}
function canDrop(course: BoyaCourse, time = now.value) {
  return (
    course.selected &&
    course.chosen_id !== null &&
    course.chosen_id > 0 &&
    !!course.cancel_end &&
    time < new Date(course.cancel_end).getTime()
  );
}
function drop(course: BoyaCourse) {
  if (canDrop(course, Date.now()) && course.chosen_id !== null) emit('drop', course.chosen_id);
}
</script>

<template>
  <Card aria-labelledby="boya-selected-title">
    <CardHeader>
      <div class="flex items-center justify-between gap-3">
        <CardTitle id="boya-selected-title">已选课程</CardTitle>
        <span class="text-sm text-muted-foreground">{{ courses.length }} 门</span>
      </div>
    </CardHeader>
    <CardContent>
      <p v-if="!courses.length" class="empty-state">暂无已选课程</p>
      <article
        v-for="{ course, actions, droppable } in rows"
        :key="course.course_id"
        class="border-b last:border-b-0 py-5 first:pt-0 last:pb-0 space-y-4"
      >
        <div class="grid gap-4 lg:grid-cols-[minmax(0,1fr)_minmax(240px,auto)]">
          <BoyaCourseDetails :course="course" />
          <dl class="grid grid-cols-2 gap-x-6 gap-y-3 rounded-lg bg-muted/60 p-4 text-sm self-start">
            <div>
              <dt class="text-xs text-muted-foreground">考勤</dt>
              <dd
                class="mt-1 font-medium"
                :class="
                  course.checkin === 1
                    ? 'text-primary'
                    : course.checkin !== null && course.checkin > 1 && course.checkin !== 5
                      ? 'text-destructive'
                      : ''
                "
              >
                {{ attendanceStatus(course.checkin) }}
              </dd>
            </div>
            <div>
              <dt class="text-xs text-muted-foreground">考核</dt>
              <dd
                class="mt-1 font-medium"
                :class="
                  course.pass_status === 1
                    ? 'text-primary'
                    : course.pass_status === 0
                      ? 'text-destructive'
                      : ''
                "
              >
                {{ assessmentStatus(course.pass_status) }}
              </dd>
            </div>
            <template v-if="course.has_autonomous_sign">
              <div>
                <dt class="text-xs text-muted-foreground">签到</dt>
                <dd class="mt-1">{{ course.signin_done ? '已完成' : '待签到' }}</dd>
              </div>
              <div>
                <dt class="text-xs text-muted-foreground">签退</dt>
                <dd class="mt-1">{{ course.signout_done ? '已完成' : '待签退' }}</dd>
              </div>
            </template>
          </dl>
        </div>
        <div v-if="droppable || actions.length" class="flex flex-wrap items-center justify-end gap-2">
          <template v-if="droppable">
            <span class="text-xs text-muted-foreground mr-auto">
              退选截止 {{ formatTime(course.cancel_end) }}
            </span>
            <Button
              variant="outline"
              size="sm"
              class="text-destructive"
              :disabled="busy"
              @click="drop(course)"
            >
              <span>退选</span>
            </Button>
          </template>
          <template v-for="action in actions" :key="action.type">
            <span v-if="now < Date.parse(action.start!)" class="text-xs text-muted-foreground">
              {{ formatTime(action.start) }} 开始{{ action.label }}
            </span>
            <Button
              v-else
              variant="outline"
              size="sm"
              :disabled="busy"
              @click="$emit('sign', course.course_id, action.type)"
            >
              <span>{{ action.label }}</span>
            </Button>
          </template>
        </div>
      </article>
    </CardContent>
  </Card>
</template>
