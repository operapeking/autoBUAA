import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, nextTick, type Component } from 'vue';
import { setImmediate } from 'node:timers';
import QRCode from 'qrcode';
import { toast } from 'vue-sonner';
import { api, type AccountInfo, type ModuleConfigItem, type BoyaCourse, type ClassroomCourse } from '@/api/client';
import CampusView from '@/views/CampusView.vue';
import SettingsView from '@/views/SettingsView.vue';

vi.mock('qrcode', () => ({ default: { toDataURL: vi.fn() } }));
vi.mock('vue-sonner', () => ({ toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn() } }));

vi.mock('@/api/client', async (original) => {
  const actual = await original<typeof import('@/api/client')>();
  return {
    ...actual,
    api: {
      account: { get: vi.fn(), update: vi.fn(), login: vi.fn(), submitCaptcha: vi.fn() },
      network: { get: vi.fn(), set: vi.fn() },
      modules: { list: vi.fn(), update: vi.fn() },
      classroom: { sync: vi.fn(), courses: vi.fn(), signinQr: vi.fn(), scanAuthStart: vi.fn(), scanAuthPoll: vi.fn(), scanSign: vi.fn(), autoSign: vi.fn() },
      boya: { sync: vi.fn(), courses: vi.fn(), drop: vi.fn(), select: vi.fn(), sign: vi.fn(), reserve: vi.fn(), cancelReservation: vi.fn() },
      ygdk: { sync: vi.fn(), overview: vi.fn() },
      td: { overview: vi.fn(), sync: vi.fn() },
      notifications: { channels: vi.fn(), rules: vi.fn(), updateRule: vi.fn(), updateChannel: vi.fn(), test: vi.fn() },
      auth: { changePassword: vi.fn() },
    },
  };
});

const modules: ModuleConfigItem[] = ['classroom', 'boya', 'ygdk', 'td'].map((module) => ({
  module,
  config_json: {},
  health_status: 'unknown',
  last_error: null,
  last_checked_at: null,
}));
const account: AccountInfo = { student_id: '23000001', campus: '沙河', has_password: true, auth_status: 'configured', auth_error: null, has_captcha_image: false, updated_at: '' };
const lesson: ClassroomCourse = { course_sched_id: 'one', course_name: '高等数学', class_begin_time: '10:00', class_end_time: '11:40', signed: false };
const cleanups: (() => void)[] = [];
const flush = () => new Promise<void>((resolve) => setImmediate(resolve));

function render(component: Component) {
  const element = document.createElement('div');
  document.body.append(element);
  const app = createApp(component);
  app.mount(element);
  const dispose = () => {
    app.unmount();
    element.remove();
  };
  cleanups.push(dispose);
  return { element, dispose };
}
const button = (element: HTMLElement, text: string) =>
  [...element.querySelectorAll<HTMLButtonElement>('button')].find((item) => item.textContent?.trim() === text)!;
async function click(element: HTMLElement, text: string) {
  button(element, text).click();
  await flush();
}
async function switchTab(element: HTMLElement, name: string) {
  const tab = [...element.querySelectorAll<HTMLButtonElement>('[role="tab"]')].find((item) => item.textContent?.trim() === name)!;
  tab.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 }));
  tab.click();
  await nextTick();
  await flush();
}
async function input(element: HTMLElement, selector: string, value: string) {
  const field = element.querySelector<HTMLInputElement>(selector)!;
  field.value = value;
  field.dispatchEvent(new Event('input', { bubbles: true }));
  await nextTick();
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.resetAllMocks();
  vi.mocked(api.network.get).mockResolvedValue({ network_mode: 'webvpn' });
  vi.mocked(api.modules.list).mockResolvedValue(structuredClone(modules));
  vi.mocked(api.classroom.courses).mockResolvedValue({ courses: [] });
  vi.mocked(api.classroom.signinQr).mockResolvedValue({ qr_url: 'http://iclass.buaa.edu.cn:8081/x?courseSchedId=one', timestamp: 1 });
  vi.mocked(api.classroom.scanAuthStart).mockResolvedValue({ key: 'k-1', qr_png: 'bW9jay1xcg==' });
  vi.mocked(api.classroom.scanAuthPoll).mockResolvedValue({ status: 'QRCODE_SCAN_NEVER', auth_code: null });
  vi.mocked(api.classroom.scanSign).mockResolvedValue({ ok: true, already_signed: false, message: '课堂签到成功' });
  vi.mocked(api.classroom.autoSign).mockResolvedValue({ ok: true, already_signed: false, message: '课堂签到成功' });
  vi.mocked(QRCode.toDataURL as unknown as () => Promise<string>).mockResolvedValue('data:image/png;base64,mock-qr');
  vi.mocked(api.boya.courses).mockResolvedValue({ courses: [], statistics: {} });
  vi.mocked(api.ygdk.overview).mockResolvedValue({ synced: false, synced_at: null, overview: null });
  vi.mocked(api.td.overview).mockResolvedValue({ synced: false, synced_at: null, overview: null });
  vi.mocked(api.account.get).mockResolvedValue(account);
  vi.mocked(api.notifications.channels).mockResolvedValue([{ id: 1, name: 'Bark', enabled: false, server_url: 'https://api.day.app', has_device_key: true, extra: {} }]);
  vi.mocked(api.notifications.rules).mockResolvedValue([]);
});
afterEach(() => {
  cleanups.splice(0).forEach((dispose) => dispose());
  vi.useRealTimers();
});

describe('轮询与并发', () => {
  it('窗口重新获得焦点时立即更新，卸载后停止获取', async () => {
    const { dispose } = render(CampusView);
    await flush();
    window.dispatchEvent(new Event('focus'));
    await flush();
    expect(api.modules.list).toHaveBeenCalledTimes(2);
    dispose();
    cleanups.length = 0;
    await vi.advanceTimersByTimeAsync(20000);
    window.dispatchEvent(new Event('focus'));
    await flush();
    expect(api.modules.list).toHaveBeenCalledTimes(2);
  });

  it('切换业务后停止课堂二维码轮询，只更新当前业务', async () => {
    vi.mocked(api.classroom.courses).mockResolvedValue({ courses: [lesson] });
    const { element } = render(CampusView);
    await flush();
    expect(api.boya.courses).not.toHaveBeenCalled();
    await click(element, '扫码签到');
    await switchTab(element, '博雅课程');
    await vi.advanceTimersByTimeAsync(10000);
    await flush();
    expect(api.classroom.signinQr).toHaveBeenCalledOnce();
    expect(api.classroom.courses).toHaveBeenCalledOnce();
    expect(api.boya.courses).toHaveBeenCalledTimes(2);
  });

  it('切换业务后忽略延迟返回的课堂请求', async () => {
    let resolve!: (result: { courses: [] }) => void;
    vi.mocked(api.classroom.courses).mockImplementationOnce(() => new Promise((done) => (resolve = done)));
    const { element } = render(CampusView);
    await flush();
    await switchTab(element, '博雅课程');
    resolve({ courses: [] });
    await flush();
    expect(element.textContent).toContain('暂无已选课程');
    expect(element.textContent).not.toContain('今日暂无课程');
  });
});

describe('课堂签到', () => {
  it('可开关自动签到', async () => {
    const { element } = render(CampusView);
    await flush();
    expect(element.textContent).toContain('自动签到');
    element.querySelector<HTMLButtonElement>('#classroom-auto-sign')!.click();
    await flush();
    expect(api.modules.update).toHaveBeenCalledWith('classroom', { auto_sign: false });
  });

  it('免授权签到直接提交，不请求授权二维码', async () => {
    vi.mocked(api.classroom.courses).mockResolvedValue({ courses: [lesson] });
    const { element } = render(CampusView);
    await flush();
    await click(element, '扫码签到');
    await click(element, '免授权签到');
    await flush();
    expect(api.classroom.autoSign).toHaveBeenCalledWith('one');
    expect(api.classroom.scanAuthStart).not.toHaveBeenCalled();
    expect(api.classroom.signinQr).toHaveBeenCalledOnce();
    expect(element.textContent).toContain('课堂签到成功');
  });

  it('免授权签到失败后可重试', async () => {
    vi.mocked(api.classroom.courses).mockResolvedValue({ courses: [lesson] });
    vi.mocked(api.classroom.autoSign)
      .mockRejectedValueOnce(new Error('尚未到签到时间'))
      .mockResolvedValueOnce({ ok: true, already_signed: false, message: '课堂签到成功' });
    const { element } = render(CampusView);
    await flush();
    await click(element, '扫码签到');
    await click(element, '免授权签到');
    await flush();
    expect(element.textContent).toContain('尚未到签到时间');
    await click(element, '重试');
    await flush();
    expect(api.classroom.autoSign).toHaveBeenCalledTimes(2);
    expect(element.textContent).toContain('课堂签到成功');
  });

  it('扫码授权确认后自动提交签到', async () => {
    vi.mocked(api.classroom.courses).mockResolvedValue({ courses: [lesson] });
    const { element } = render(CampusView);
    await flush();
    await click(element, '扫码签到');
    await click(element, '授权自动签到');
    vi.mocked(api.classroom.scanAuthPoll).mockResolvedValue({ status: 'QRCODE_SCAN_SUCC', auth_code: 'code-1' });
    await vi.advanceTimersByTimeAsync(2000);
    await flush();
    expect(api.classroom.scanSign).toHaveBeenCalledWith('one', 'code-1');
    expect(element.textContent).toContain('课堂签到成功');
  });

  it('慢速授权响应期间不重复轮询，关闭后忽略返回结果', async () => {
    vi.mocked(api.classroom.courses).mockResolvedValue({ courses: [lesson] });
    let resolve!: (result: { status: string; auth_code: string }) => void;
    vi.mocked(api.classroom.scanAuthPoll).mockImplementation(() => new Promise((done) => (resolve = done)));
    const { element } = render(CampusView);
    await flush();
    await click(element, '扫码签到');
    await click(element, '授权自动签到');
    await vi.advanceTimersByTimeAsync(6000);
    expect(api.classroom.scanAuthPoll).toHaveBeenCalledOnce();
    await click(element, '关闭二维码');
    resolve({ status: 'QRCODE_SCAN_SUCC', auth_code: 'expired' });
    await flush();
    expect(api.classroom.scanSign).not.toHaveBeenCalled();
  });

  it('授权轮询被移动浏览器中断后沿用已有二维码恢复签到', async () => {
    vi.mocked(api.classroom.courses).mockResolvedValue({ courses: [lesson] });
    vi.mocked(api.classroom.scanAuthPoll)
      .mockRejectedValueOnce(new TypeError('Failed to fetch'))
      .mockResolvedValueOnce({ status: 'QRCODE_SCAN_SUCC', auth_code: 'code-1' });
    const { element } = render(CampusView);
    await flush();
    await click(element, '扫码签到');
    await click(element, '授权自动签到');
    await vi.advanceTimersByTimeAsync(2000);
    await flush();
    expect(element.textContent).not.toContain('Failed to fetch');
    expect(api.classroom.scanAuthStart).toHaveBeenCalledOnce();
    await vi.advanceTimersByTimeAsync(2000);
    await flush();
    expect(api.classroom.scanAuthStart).toHaveBeenCalledOnce();
    expect(api.classroom.scanSign).toHaveBeenCalledWith('one', 'code-1');
  });

  it('签到提交被网络中断后重用授权码重试', async () => {
    vi.mocked(api.classroom.courses).mockResolvedValue({ courses: [lesson] });
    vi.mocked(api.classroom.scanAuthPoll).mockResolvedValueOnce({ status: 'QRCODE_SCAN_SUCC', auth_code: 'code-1' });
    vi.mocked(api.classroom.scanSign)
      .mockRejectedValueOnce(new TypeError('Failed to fetch'))
      .mockResolvedValueOnce({ ok: true, already_signed: true, message: '该课程已签到' });
    const { element } = render(CampusView);
    await flush();
    await click(element, '扫码签到');
    await click(element, '授权自动签到');
    await vi.advanceTimersByTimeAsync(2000);
    await flush();
    expect(api.classroom.scanSign).toHaveBeenCalledTimes(1);
    expect(element.textContent).toContain('网络连接中断');
    await vi.advanceTimersByTimeAsync(2000);
    await flush();
    expect(api.classroom.scanSign).toHaveBeenCalledTimes(2);
    expect(api.classroom.scanSign).toHaveBeenLastCalledWith('one', 'code-1');
    expect(element.textContent).toContain('该课程已签到');
  });

  it('切到后台暂停授权轮询，回到前台立即恢复', async () => {
    vi.mocked(api.classroom.courses).mockResolvedValue({ courses: [lesson] });
    let hidden = false;
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden });
    try {
      const { element } = render(CampusView);
      await flush();
      await click(element, '扫码签到');
      await click(element, '授权自动签到');
      await vi.advanceTimersByTimeAsync(2000);
      await flush();
      const calls = vi.mocked(api.classroom.scanAuthPoll).mock.calls.length;
      hidden = true;
      document.dispatchEvent(new Event('visibilitychange'));
      await vi.advanceTimersByTimeAsync(10000);
      expect(api.classroom.scanAuthPoll).toHaveBeenCalledTimes(calls);
      hidden = false;
      document.dispatchEvent(new Event('visibilitychange'));
      await flush();
      expect(api.classroom.scanAuthPoll).toHaveBeenCalledTimes(calls + 1);
    } finally {
      Reflect.deleteProperty(document, 'hidden');
    }
  });
});

describe('博雅课程', () => {
  const base: BoyaCourse = { course_id: 12, name: '科学讲座', location: '沙河', sub_category: '科技', sign_method: '自主签到', has_autonomous_sign: true, selected: false, chosen_id: null, course_start: null, select_start: null, select_end: null, current_count: 2, max_count: 10, signin_done: true, signout_done: false, checkin: 5, pass_status: null };

  it('退选使用选课记录编号', async () => {
    vi.setSystemTime(new Date('2026-11-16T10:00:00+08:00'));
    const course = { ...base, course_id: 903, chosen_id: 1903, selected: true, cancel_end: '2026-11-16T11:00:00+08:00' };
    vi.mocked(api.boya.courses).mockResolvedValue({ courses: [course], statistics: {} });
    const { element } = render(CampusView);
    await flush();
    await switchTab(element, '博雅课程');
    await click(element, '退选');
    expect(api.boya.drop).toHaveBeenCalledWith(1903);
  });

  it('报名与签退按钮随各自时段出现和消失', async () => {
    vi.setSystemTime(new Date('2026-11-16T10:00:00+08:00'));
    const start = '2026-11-16T10:00:01+08:00';
    const end = '2026-11-16T10:00:03+08:00';
    const course = { ...base, select_start: start, select_end: end };
    vi.mocked(api.boya.courses).mockResolvedValue({
      courses: [course, { ...course, selected: true, course_id: 13, is_ended: true, signout_start: start, signout_end: end }],
      statistics: {},
    });
    const { element } = render(CampusView);
    await flush();
    await switchTab(element, '博雅课程');
    const actions = () => [...element.querySelectorAll('article button')].map((b) => b.textContent?.trim());
    expect(actions()).toEqual(['预约报名']);
    await vi.advanceTimersByTimeAsync(1000);
    expect(actions()).toEqual(['签退', '预约报名', '报名']);
    await vi.advanceTimersByTimeAsync(2000);
    expect(actions()).toEqual([]);
  });
});

describe('设置', () => {
  it('后台更新不覆盖正在编辑的账号与通知内容', async () => {
    const { element } = render(SettingsView);
    await flush();
    await input(element, '#student', 'edited-student');
    await input(element, '#campus-password', 'draft-password');
    await input(element, '#bark-key', 'draft-key');
    vi.mocked(api.account.get).mockResolvedValue({ ...account, auth_status: 'authenticated' });
    await vi.advanceTimersByTimeAsync(10000);
    await flush();
    expect(element.querySelector<HTMLInputElement>('#student')!.value).toBe('edited-student');
    expect(element.querySelector<HTMLInputElement>('#campus-password')!.value).toBe('draft-password');
    expect(element.querySelector<HTMLInputElement>('#bark-key')!.value).toBe('draft-key');
    expect(element.textContent).toContain('已连接');
  });

  it('保存账号后连接校园认证并清空密码输入', async () => {
    vi.mocked(api.account.login).mockResolvedValue({ ok: true });
    const { element } = render(SettingsView);
    await flush();
    await input(element, '#campus-password', 'draft-password');
    element.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flush();
    expect(api.account.update).toHaveBeenCalledWith({ student_id: '23000001', campus: '沙河', password: 'draft-password' });
    expect(api.account.login).toHaveBeenCalledOnce();
    expect(element.querySelector<HTMLInputElement>('#campus-password')!.value).toBe('');
    expect(toast.success).toHaveBeenCalledWith('校园账号已连接');
  });

  it('连接失败时弹出错误提示', async () => {
    vi.mocked(api.account.login).mockRejectedValue(new Error('统一认证密码错误'));
    const { element } = render(SettingsView);
    await flush();
    element.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flush();
    expect(toast.error).toHaveBeenCalledWith('统一认证密码错误');
    expect(element.textContent).not.toContain('统一认证密码错误');
  });
});
