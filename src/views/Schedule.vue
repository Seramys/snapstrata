<script setup>
import { ref, computed, onMounted } from 'vue'
import { useBackend } from '../composables/useBackend'

const props = defineProps({ backend: { type: Object, required: true } })
const emit = defineEmits(['refresh'])

const {
  getPolicies, savePolicy, deletePolicy, runPolicyNow,
  pickFolder, installAutostart, uninstallAutostart, autostartStatus,
  fmt, isTauri
} = useBackend()

/* ── background task (Task Scheduler) ── */
const taskOn = ref(false)
const taskBusy = ref(false)

async function loadTask() {
  try { taskOn.value = !!(await autostartStatus()) } catch { taskOn.value = false }
}

async function toggleTask() {
  taskBusy.value = true
  toast.value = ''
  try {
    toast.value = taskOn.value ? await uninstallAutostart() : await installAutostart()
    await loadTask()
  } catch (e) {
    toast.value = '计划任务操作失败：' + (e?.message || e)
  } finally {
    taskBusy.value = false
  }
}

/** Pick the folder to back up instead of typing a path by hand. */
async function choosePath() {
  const p = await pickFolder(editing.value?.path || '')
  if (p) editing.value.path = p
}

const policies = ref([])
const editing = ref(null)
const busy = ref('')
const toast = ref('')

const PRESETS = [
  { name: '每小时', minutes: 60, keep: 24 },
  { name: '每 6 小时', minutes: 360, keep: 28 },
  { name: '每天', minutes: 1440, keep: 14 },
  { name: '每周', minutes: 10080, keep: 8 }
]

async function load() {
  try {
    policies.value = await getPolicies()
  } catch (e) {
    console.warn('[chronos] policies unavailable', e)
    policies.value = []
  }
}

onMounted(() => {
  load()
  loadTask()
})

function blank() {
  return {
    id: 'policy-' + Date.now(),
    name: '每小时',
    path: 'C:\\Users',
    interval_minutes: 60,
    disable_vss: false,
    enabled: true,
    keep: 24,
    last_run: '',
    next_run: ''
  }
}

/**
 * Inline create/edit.
 *
 * The old flow opened a modal that covered the list, so you lost sight of the
 * policy you were editing and had to dismiss a layer to see the result. The
 * form now lives in the list itself: "new" inserts a draft row at the top,
 * "edit" turns the existing row into a form, and saving collapses it back.
 */
const draftId = ref('')

function openNew() {
  // only one draft at a time; opening a second just focuses the first
  if (draftId.value) return
  const d = blank()
  d.id = 'new'
  draftId.value = 'new'
  editing.value = d
}

function openEdit(p) {
  draftId.value = p.id
  editing.value = { ...p }
}

function cancelEdit() {
  editing.value = null
  draftId.value = ''
}

function applyPreset(pr) {
  if (!editing.value) return
  editing.value.name = pr.name
  editing.value.interval_minutes = pr.minutes
  editing.value.keep = pr.keep
}

async function save() {
  if (!editing.value) return
  busy.value = 'save'
  try {
    // a draft needs a real id before it can be persisted
    const payload = { ...editing.value }
    if (payload.id === 'new') payload.id = 'policy-' + Date.now()
    const updated = await savePolicy(payload)
    if (Array.isArray(updated) && updated.length) policies.value = updated
    else await load()
    editing.value = null
    draftId.value = ''
    toast.value = '策略已保存，后台将在下一轮检查时生效'
  } catch (e) {
    toast.value = '保存失败：' + (e?.message || e)
  } finally {
    busy.value = ''
  }
}

async function toggle(p) {
  const next = { ...p, enabled: !p.enabled }
  busy.value = p.id
  try {
    await savePolicy(next)
    await load()
  } finally {
    busy.value = ''
  }
}

async function remove(p) {
  busy.value = p.id
  try {
    const left = await deletePolicy(p.id)
    if (Array.isArray(left)) policies.value = left
    else await load()
  } finally {
    busy.value = ''
  }
}

async function runNow(p) {
  busy.value = p.id
  try {
    const meta = await runPolicyNow(p.id)
    toast.value = `已执行「${p.name}」· ${meta.file_count.toLocaleString()} 个文件`
    await load()
    emit('refresh')
  } catch (e) {
    toast.value = '执行失败：' + (e?.message || e)
  } finally {
    busy.value = ''
  }
}

function fmtWhen(iso) {
  if (!iso) return '—'
  const d = new Date(iso)
  if (isNaN(d)) return '—'
  const mins = Math.round((d - Date.now()) / 60000)
  if (mins <= 0) return '即将执行'
  if (mins < 60) return `${mins} 分钟后`
  if (mins < 1440) return `${Math.round(mins / 60)} 小时后`
  return `${Math.round(mins / 1440)} 天后`
}

function intervalText(m) {
  if (m < 60) return `${m} 分钟`
  if (m < 1440) return `${m / 60} 小时`
  if (m < 10080) return `${Math.round(m / 1440)} 天`
  return `${Math.round(m / 10080)} 周`
}

const canVss = computed(() => props.backend.elevation?.can_vss ?? false)
</script>

<template>
  <div class="min-w-0 px-gutter-xl pt-gutter-md pb-gutter-xl flex flex-col gap-gutter-lg">
    <header class="flex items-center justify-between gap-gutter-md">
      <div>
        <h1 class="font-headline text-headline-lg text-light-on-surface">快照计划</h1>
        <p class="font-body text-body-md text-light-on-surface-variant">
          后台常驻调度 · 到点自动快照，按策略裁剪旧还原点
        </p>
      </div>
      <button
        type="button"
        class="inline-flex items-center gap-gutter-sm px-gutter-lg py-gutter-sm rounded-full
               bg-gradient-to-r from-light-primary to-light-primary-container text-light-on-primary
               shadow-[0_12px_24px_-6px_rgba(0,55,176,0.4)] hover:opacity-95
               transition-opacity duration-state-change"
        @click="openNew"
      >
        <span class="material-symbols-outlined text-title-md" aria-hidden="true">add_alarm</span>
        <span class="font-label text-label-lg">新建策略</span>
      </button>
    </header>

    <!-- background task: keeps backups running when the window is closed -->
    <div
      class="rounded-xl px-gutter-md py-gutter-sm flex items-center gap-gutter-sm"
      :class="taskOn
        ? 'bg-success-container/60 text-on-success-container'
        : 'bg-warning-container text-on-warning-container'"
    >
      <span class="material-symbols-outlined text-title-md" aria-hidden="true">
        {{ taskOn ? 'check_circle' : 'warning' }}
      </span>
      <span class="font-label text-label-md flex-1">
        {{ taskOn
          ? '系统计划任务已注册：应用关闭时也会每 15 分钟检查并执行到期策略'
          : '应用关闭后调度停止。注册系统计划任务，让备份在关窗后继续运行' }}
      </span>
      <button
        type="button"
        class="px-gutter-md py-gutter-xs rounded-full font-label text-label-md shrink-0
               bg-light-surface/70 hover:brightness-95 disabled:opacity-50"
        :disabled="taskBusy"
        @click="toggleTask"
      >
        {{ taskBusy ? '处理中…' : taskOn ? '移除' : '注册（需管理员）' }}
      </button>
    </div>

    <!-- runtime status -->
    <div
      class="rounded-xl px-gutter-md py-gutter-sm flex items-center gap-gutter-sm
             bg-success-container/60 text-on-success-container"
    >
      <span class="material-symbols-outlined text-title-md" aria-hidden="true">schedule</span>
      <span class="font-label text-label-md">
        应用内调度器每 30 秒检查一次到期策略
      </span>
      <span
        v-if="!canVss"
        class="ml-auto font-label text-label-sm px-2 py-1 rounded-full bg-warning-container text-on-warning-container"
      >
        未提权 · 自动快照将跳过被占用的文件
      </span>
    </div>

    <!-- policy list: rows edit in place, new rows appear at the top -->
    <section class="flex flex-col gap-gutter-md">

      <!-- inline editor -->
      <div
        v-if="editing"
        class="rounded-xl bg-light-surface border-2 border-light-primary/70
               shadow-[0_18px_40px_-16px_rgba(0,55,176,0.35)] overflow-hidden"
      >
        <div class="flex items-center gap-gutter-sm px-gutter-lg pt-gutter-md">
          <span class="w-9 h-9 rounded-full bg-light-secondary-container text-light-primary
                       flex items-center justify-center shrink-0">
            <span class="material-symbols-outlined text-title-md" aria-hidden="true">
              {{ draftId === 'new' ? 'add_alarm' : 'edit' }}
            </span>
          </span>
          <div class="min-w-0">
            <div class="font-title text-title-md text-light-on-surface">
              {{ draftId === 'new' ? '新建策略' : '编辑策略' }}
            </div>
            <div class="font-label text-label-sm text-light-on-surface-variant">
              保存后立即写入，后台在 30 秒内生效
            </div>
          </div>
          <button
            type="button"
            class="ml-auto w-8 h-8 rounded-full hover:bg-light-surface-container
                   flex items-center justify-center transition-colors"
            aria-label="关闭"
            @click="cancelEdit"
          >
            <span class="material-symbols-outlined text-body-md text-light-on-surface-variant" aria-hidden="true">close</span>
          </button>
        </div>

        <div class="px-gutter-lg pt-gutter-md flex flex-wrap gap-gutter-xs">
          <button
            v-for="pr in PRESETS"
            :key="pr.name"
            type="button"
            class="px-gutter-md py-1.5 rounded-full font-label text-label-md border
                   transition-colors duration-state-change"
            :class="editing.interval_minutes === pr.minutes
              ? 'bg-light-primary text-light-on-primary border-light-primary'
              : 'bg-light-surface-container text-light-on-surface-variant border-transparent hover:border-light-primary/40'"
            @click="applyPreset(pr)"
          >{{ pr.name }}</button>
        </div>

        <div class="px-gutter-lg py-gutter-md grid grid-cols-1 md:grid-cols-2 gap-gutter-md">
          <label class="block">
            <span class="font-label text-label-sm text-light-on-surface-variant">名称</span>
            <input v-model="editing.name" class="mt-1 field-input" />
          </label>

          <label class="block">
            <span class="font-label text-label-sm text-light-on-surface-variant">快照目录</span>
            <div class="mt-1 flex gap-gutter-xs">
              <input v-model="editing.path" class="flex-1 min-w-0 field-input font-mono" />
              <button
                type="button"
                class="px-gutter-md rounded-DEFAULT bg-light-surface-container-high
                       font-label text-label-md hover:brightness-95 shrink-0"
                @click="choosePath"
              >选择…</button>
            </div>
          </label>

          <label class="block">
            <span class="font-label text-label-sm text-light-on-surface-variant">间隔（分钟）</span>
            <input v-model.number="editing.interval_minutes" type="number" min="1"
                   class="mt-1 field-input font-mono" />
          </label>

          <label class="block">
            <span class="font-label text-label-sm text-light-on-surface-variant">保留个数</span>
            <input v-model.number="editing.keep" type="number" min="1"
                   class="mt-1 field-input font-mono" />
          </label>

          <label class="col-span-2 flex items-center gap-gutter-sm">
            <input v-model="editing.disable_vss" type="checkbox" class="w-4 h-4 rounded accent-light-primary" />
            <span class="font-body text-body-md text-light-on-surface-variant">
              禁用 VSS（网络路径或测试时）
            </span>
          </label>
        </div>

        <div class="px-gutter-lg pb-gutter-md flex items-center gap-gutter-sm">
          <span class="font-label text-label-sm text-light-on-surface-variant flex-1 text-balance">
            目录很大时，保存后先点「立即执行」手动跑一次，确认文件数符合预期。
          </span>
          <button
            type="button"
            class="px-gutter-lg py-gutter-sm rounded-full bg-light-surface-container
                   font-label text-label-md hover:brightness-95"
            @click="cancelEdit"
          >取消</button>
          <button
            type="button"
            class="px-gutter-lg py-gutter-sm rounded-full bg-light-primary text-light-on-primary
                   font-label text-label-md shadow-[0_10px_22px_-8px_rgba(0,55,176,0.5)]
                   hover:opacity-95 disabled:opacity-50"
            :disabled="busy === 'save'"
            @click="save"
          >{{ busy === 'save' ? '保存中…' : draftId === 'new' ? '创建策略' : '保存修改' }}</button>
        </div>
      </div>

      <!-- saved rows -->
      <div
        v-for="p in policies"
        :key="p.id"
        class="group rounded-xl bg-light-surface border border-transparent
               shadow-[0_14px_34px_-10px_rgba(15,23,42,0.07)]
               hover:border-light-primary/25
               flex items-center gap-gutter-lg px-gutter-lg py-gutter-md
               transition-all duration-state-change"
        :class="{ 'opacity-55': !p.enabled }"
      >
        <span
          class="w-11 h-11 rounded-DEFAULT flex items-center justify-center shrink-0"
          :class="p.enabled
            ? 'bg-light-secondary-container text-light-primary'
            : 'bg-light-surface-container text-light-on-surface-variant'"
        >
          <span class="material-symbols-outlined text-title-lg" aria-hidden="true">
            {{ p.enabled ? 'autorenew' : 'pause_circle' }}
          </span>
        </span>

        <div class="min-w-0 flex-1">
          <div class="flex items-center gap-gutter-sm">
            <span class="font-title text-title-md text-light-on-surface">{{ p.name }}</span>
            <span class="font-label text-label-sm px-2 py-0.5 rounded-full
                         bg-light-surface-container text-light-on-surface-variant">
              每 {{ intervalText(p.interval_minutes) }}
            </span>
            <span v-if="p.disable_vss"
                  class="font-label text-label-sm px-2 py-0.5 rounded-full
                         bg-warning-container text-on-warning-container">无 VSS</span>
          </div>
          <div class="font-mono text-mono-sm text-light-on-surface-variant truncate mt-1">{{ p.path }}</div>
          <div class="flex items-center gap-gutter-md mt-1 font-label text-label-sm text-light-on-surface-variant">
            <span>保留 {{ p.keep }} 个</span>
            <span>上次：{{ p.last_run ? new Date(p.last_run).toLocaleString('zh-CN') : '从未' }}</span>
            <span v-if="p.enabled">下次：{{ fmtWhen(p.next_run) }}</span>
          </div>
        </div>

        <div class="flex items-center gap-gutter-xs shrink-0">
          <button
            type="button"
            class="px-gutter-md py-1.5 rounded-full bg-light-secondary-container
                   text-light-on-secondary-container hover:bg-light-primary hover:text-light-on-primary
                   transition-colors duration-state-change disabled:opacity-50"
            :disabled="busy === p.id"
            @click="runNow(p)"
          >
            <span class="font-label text-label-md">{{ busy === p.id ? '执行中…' : '立即执行' }}</span>
          </button>
          <button
            type="button"
            class="w-8 h-8 rounded-full hover:bg-light-surface-container flex items-center justify-center
                   transition-colors"
            title="编辑"
            @click="openEdit(p)"
          >
            <span class="material-symbols-outlined text-body-md text-light-on-surface-variant" aria-hidden="true">edit</span>
          </button>
          <button
            type="button"
            class="w-8 h-8 rounded-full hover:bg-light-surface-container flex items-center justify-center
                   transition-colors"
            :title="p.enabled ? '停用' : '启用'"
            @click="toggle(p)"
          >
            <span class="material-symbols-outlined text-body-md"
                  :class="p.enabled ? 'text-light-primary' : 'text-light-on-surface-variant'"
                  aria-hidden="true">{{ p.enabled ? 'toggle_on' : 'toggle_off' }}</span>
          </button>
          <button
            type="button"
            class="w-8 h-8 rounded-full hover:bg-light-error-container flex items-center justify-center
                   transition-colors"
            title="删除"
            @click="remove(p)"
          >
            <span class="material-symbols-outlined text-body-md text-light-error" aria-hidden="true">delete</span>
          </button>
        </div>
      </div>

      <div
        v-if="!policies.length && !editing"
        class="rounded-xl p-gutter-xl bg-light-surface border border-dashed border-light-outline-variant
               text-center"
      >
        <span class="material-symbols-outlined text-display-lg text-light-on-surface-variant" aria-hidden="true">alarm_off</span>
        <div class="font-title text-title-md text-light-on-surface mt-3">还没有自动快照策略</div>
        <div class="font-body text-body-md text-light-on-surface-variant mt-1">
          建一条「每小时」策略，后台调度就会开始工作
        </div>
      </div>
    </section>

    <p v-if="toast" class="font-label text-label-md text-light-primary text-center">{{ toast }}</p>

  </div>
</template>