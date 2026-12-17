<script setup>
import { ref, computed, onMounted } from 'vue'
import { useBackend } from '../composables/useBackend'
import RestoreDialog from '../components/RestoreDialog.vue'

const props = defineProps({
  backend: { type: Object, required: true },
  drawerOpen: { type: Boolean, default: true }
})
const emit = defineEmits(['refresh', 'toggle-drawer'])

const {
  createSnapshot, listSnapshotFiles, deleteSnapshot,
  enableVssHelper, cancelSnapshot, pickFolder, fmt
} = useBackend()

const canVss = computed(() => props.backend.elevation?.can_vss ?? false)
const scanning = computed(() => props.backend.scanning ?? false)
const progressFiles = computed(() => props.backend.progressFiles ?? 0)
const progressBytes = computed(() => props.backend.progressBytes ?? 0)
const progressCurrent = computed(() => props.backend.progressCurrent ?? '')
const vssNote = computed(() => props.backend.vssNote ?? '')

const selected = ref(0)

// which volume the user wants to back up; empty = system volume
const backupTarget = ref('')
const targetVolume = computed(() => {
  if (backupTarget.value) {
    return volumes.value.find((v) => v.letter === backupTarget.value) || systemVol.value
  }
  return systemVol.value
})
const drawerStatus = ref('')
const busy = ref('')

const machine = computed(() => props.backend.machine || null)
const volumes = computed(() => machine.value?.volumes || [])

// The first fixed volume is the system drive; the rest are data volumes.
const systemVol = computed(() => volumes.value.find((v) => v.is_fixed) || null)
const dataVols = computed(() => volumes.value.filter((v) => v !== systemVol.value).slice(0, 2))

function pct(v) {
  if (!v || !v.total_bytes) return 0
  return Math.round((v.used_bytes / v.total_bytes) * 100)
}

// SVG circle circumference for the ring progress
function ringOffset(p, r = 19) {
  const c = 2 * Math.PI * r
  return c * (1 - p / 100)
}

/**
 * Whether VSS can actually be used right now.
 *
 * Two paths make that true: this process itself is elevated, or the elevated
 * helper is up and answering. The old version only checked the first, so
 * after "enable VSS" succeeded the badge flipped straight back to "click to
 * enable" -- the backend had done its job and the UI had no way to see it.
 */
const elevated = computed(
  () => machine.value?.elevated === true || props.backend.helperRunning === true
)

/**
 * Turn VSS on without restarting the app.
 *
 * The old flow relaunched the whole process elevated, which closed the window
 * and dropped everything in flight. Now it starts a small elevated helper
 * that owns the privileged calls; the UI keeps running and the next snapshot
 * goes through it.
 */
const vssBusy = ref(false)

async function requestElevation() {
  if (vssBusy.value) return
  vssBusy.value = true
  drawerStatus.value = '正在请求管理员权限（UAC）…'
  try {
    const msg = await enableVssHelper()
    drawerStatus.value = msg
    props.backend.helperRunning = true
    emit('refresh')
  } catch (e) {
    drawerStatus.value = '启用 VSS 失败：' + (e?.message || e)
  } finally {
    vssBusy.value = false
  }
}

const snapshots = computed(() => props.backend.snapshots || [])
const current = computed(() => snapshots.value[selected.value] || null)

// files of the selected snapshot, loaded on demand
const currentFiles = ref([])
const filesLoading = ref(false)

/** Page size for the drawer's file list. */
const PAGE = 200
const filesOffset = ref(0)
const filesTotal = ref(0)

async function loadFiles(reset = true) {
  const s = current.value
  if (!s) {
    currentFiles.value = []
    filesTotal.value = 0
    return
  }
  if (reset) {
    currentFiles.value = []
    filesOffset.value = 0
  }
  filesLoading.value = true
  try {
    const page = await listSnapshotFiles(s.id, '', filesOffset.value, PAGE)
    currentFiles.value = reset
      ? page.rows
      : [...currentFiles.value, ...page.rows]
    filesTotal.value = page.total
  } catch (e) {
    drawerStatus.value = '读取快照失败：' + (e?.message || e)
  } finally {
    filesLoading.value = false
  }
}

async function loadMore() {
  filesOffset.value += PAGE
  await loadFiles(false)
}

function selectSnapshot(i) {
  selected.value = i
  // the previously selected file belongs to another snapshot
  restoreTarget.value = null
  loadFiles()
}

onMounted(() => {
  if (snapshots.value.length) loadFiles()
})

const drawerTitle = computed(() =>
  current.value ? `快照 #${current.value.id}` : '尚未选择快照'
)
const drawerBadge = computed(() =>
  current.value?.via_vss ? 'VSS 穿透' : '常规读取'
)

// only the largest files matter in a drawer this narrow
const keyFiles = computed(() => {
  return [...currentFiles.value]
    .sort((a, b) => b.size - a.size)
    .slice(0, 5)
    .map((f) => ({
      path: f.path,
      name: f.path.split('\\').pop(),
      meta: `${fmt(f.size)} · ${f.chunks} 个数据块`
    }))
})

/* ── restore ── */
const restoreTarget = ref(null)
const restoreOpen = ref(false)

function restoreKey(f) {
  if (!current.value) return
  restoreTarget.value = { path: f.path, name: f.name }
  restoreOpen.value = true
}

function closeRestore() {
  restoreOpen.value = false
  restoreTarget.value = null
}

function onRestored(out) {
  drawerStatus.value = '已恢复：' + out
}

/* ── snapshot delete ── */
const confirmDelete = ref(null)

function askDelete(s) {
  confirmDelete.value = s
}

async function doDelete() {
  const s = confirmDelete.value
  if (!s) return
  busy.value = s.id
  try {
    await deleteSnapshot(s.id)
    confirmDelete.value = null
    selected.value = 0
    emit('refresh')
    await loadFiles()
    drawerStatus.value = `已删除快照 #${s.id} 的清单；数据块在「自动验证日志」页的垃圾回收中释放`
  } catch (e) {
    drawerStatus.value = '删除失败：' + (e?.message || e)
  } finally {
    busy.value = ''
  }
}

/* ── backup ── */
async function backupNow() {
  const vol = targetVolume.value
  if (!vol) {
    drawerStatus.value = '没有可备份的卷'
    return
  }
  // Back up the whole volume root, not a hard-coded C:\Users.
  const root = `${vol.letter}:\\`
  drawerStatus.value = canVss.value
    ? `正在建立 VSS 卷影并扫描 ${root}…`
    : `未提权，直接扫描 ${root}（打开的文件会被跳过）…`
  try {
    const meta = await createSnapshot(root, `${vol.letter}: 卷快照`)
    emit('refresh')
    await loadFiles()
    const reused = meta?.reused ? ` · 复用 ${meta.reused.toLocaleString()} 个未变文件` : ''
    const skipped = meta?.skipped ? ` · 跳过 ${meta.skipped} 个不可读文件` : ''
    drawerStatus.value = (meta?.via_vss
      ? `快照完成 · VSS 穿透 · ${meta.file_count.toLocaleString()} 个文件`
      : `快照完成（未使用 VSS）· ${meta.file_count.toLocaleString()} 个文件`) + reused + skipped
  } catch (e) {
    const msg = String(e?.message || e)
    drawerStatus.value = msg.includes('已取消')
      ? '已停止扫描；已写入的数据块可在「自动验证日志」页回收'
      : '快照失败：' + msg
  }
}

/**
 * Back up one folder instead of a whole volume.
 *
 * The volume buttons are right for a first backup; this is what a user wants
 * for a project directory they change every day. It goes through the same
 * snapshot path, so dedup and VSS behave identically.
 */
async function backupFolder() {
  const picked = await pickFolder(targetVolume.value ? `${targetVolume.value.letter}:\\` : '')
  if (!picked) return
  drawerStatus.value = `正在备份 ${picked}…`
  try {
    const meta = await createSnapshot(picked, picked)
    emit('refresh')
    drawerStatus.value = meta?.via_vss
      ? `快照完成 · VSS 穿透 · ${meta.file_count.toLocaleString()} 个文件`
      : `快照完成（未使用 VSS）· ${meta.file_count.toLocaleString()} 个文件`
  } catch (e) {
    drawerStatus.value = '快照失败：' + (e?.message || e)
  }
}

/**
 * Stop the running scan.
 *
 * The flag is now actually read at every chunk boundary, so this returns as
 * soon as the in-flight file finishes. Chunks already written are referenced
 * by no manifest and are reclaimed by GC.
 */
async function stopScan() {
  if (!scanning.value) return
  drawerStatus.value = '已请求停止，正在收尾…'
  try {
    await cancelSnapshot()
  } catch (e) {
    drawerStatus.value = '停止失败：' + (e?.message || e)
  }
}

function fmtBytes(b) {
  return fmt(b)
}

function timeOf(iso) {
  if (!iso) return '--:--'
  const d = new Date(iso)
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`
}

function shortPath(p) {
  if (!p) return ''
  const parts = p.split('\\')
  return parts.length > 3 ? '…\\' + parts.slice(-2).join('\\') : p
}

// bar chart height: relative to the largest incremental in view
const maxIncremental = computed(() => {
  const vals = snapshots.value.slice(0, 8).map((s) => s.incremental_bytes || 0)
  return Math.max(1, ...vals)
})

function barHeight(s) {
  const v = s.incremental_bytes || 0
  const h = Math.max(4, Math.round((v / maxIncremental.value) * 88))
  return `${h}px`
}
</script>

<template>
  <div class="flex min-w-0 w-full">
    <!-- ══ centre stage: takes every pixel the drawer is not using ══ -->
    <div class="flex-1 min-w-0 px-gutter-xl pt-gutter-md pb-gutter-xl flex flex-col gap-gutter-lg">
      <!-- header -->
      <header class="flex items-center justify-between gap-gutter-md">
        <div class="min-w-0 flex-1">
          <h1 class="font-headline text-headline-lg text-light-on-surface truncate">卷影保护矩阵</h1>
          <p class="font-body text-body-md text-light-on-surface-variant">
            点卷卡选备份目标，点快照在右侧查看文件并恢复
          </p>
        </div>
        <div class="flex items-center gap-gutter-sm shrink-0">
          <button
            v-if="!elevated"
            type="button"
            role="status"
            class="inline-flex items-center gap-gutter-xs px-gutter-md py-gutter-sm rounded-full
                   bg-warning-container text-on-warning-container
                   hover:brightness-95 transition-all duration-state-change"
            title="启动提权助手（只需同意一次 UAC），应用不会重启"
            :disabled="vssBusy"
            @click="requestElevation"
          >
            <span
              class="material-symbols-outlined text-body-md"
              :class="vssBusy ? 'animate-spin' : ''"
              aria-hidden="true"
            >{{ vssBusy ? 'progress_activity' : 'admin_panel_settings' }}</span>
            <span class="font-label text-label-md">
              {{ vssBusy ? '等待 UAC 授权…' : '点击启用 VSS（提权）' }}
            </span>
          </button>
          <span
            v-else
            role="status"
            class="inline-flex items-center gap-gutter-xs px-gutter-md py-gutter-sm rounded-full
                   bg-success-container/70 text-on-success-container"
          >
            <span class="material-symbols-outlined text-body-md" aria-hidden="true">lock_open</span>
            <span class="font-label text-label-md">VSS 实时穿透中</span>
          </span>
          <button
            v-if="!scanning"
            type="button"
            class="inline-flex items-center gap-gutter-sm px-gutter-md py-gutter-sm rounded-full
                   bg-light-surface-container-high text-light-on-surface hover:brightness-95
                   transition-all duration-state-change"
            title="只备份某个文件夹，而不是整个卷"
            @click="backupFolder"
          >
            <span class="material-symbols-outlined text-body-md" aria-hidden="true">folder_open</span>
            <span class="font-label text-label-md">选择文件夹</span>
          </button>
          <button
            v-if="scanning"
            type="button"
            class="inline-flex items-center gap-gutter-sm px-gutter-lg py-gutter-sm rounded-full
                   bg-light-error-container text-light-on-error-container hover:brightness-95
                   transition-all duration-state-change"
            @click="stopScan"
          >
            <span class="material-symbols-outlined text-title-md" aria-hidden="true">stop_circle</span>
            <span class="font-label text-label-lg">停止扫描</span>
          </button>
          <button
            v-else
            type="button"
            class="inline-flex items-center gap-gutter-sm px-gutter-lg py-gutter-sm rounded-full
                   bg-gradient-to-r from-light-primary to-light-primary-container text-light-on-primary
                   shadow-[0_12px_24px_-6px_rgba(0,55,176,0.4)] hover:opacity-95
                   transition-opacity duration-state-change"
            @click="backupNow"
          >
            <span class="material-symbols-outlined text-title-md" aria-hidden="true">backup</span>
            <span class="font-label text-label-lg">
              备份 {{ targetVolume ? targetVolume.letter + ':' : '' }}
            </span>
          </button>
        </div>
      </header>

      <!-- files that could not be read must be visible, not just logged -->
      <div
        v-if="props.backend.scanWarning && !scanning"
        class="rounded-xl px-gutter-md py-gutter-sm bg-warning-container text-on-warning-container
               flex items-center gap-gutter-sm"
      >
        <span class="material-symbols-outlined text-title-md" aria-hidden="true">warning</span>
        <span class="font-label text-label-md">{{ props.backend.scanWarning }}（未提权时被占用的文件无法读取）</span>
      </div>

      <!-- live scan progress -->
      <div
        v-if="scanning"
        class="rounded-xl px-gutter-md py-gutter-sm bg-light-secondary-container
               flex items-center gap-gutter-sm"
      >
        <span class="material-symbols-outlined text-title-md text-light-primary animate-spin" aria-hidden="true">progress_activity</span>
        <span class="font-label text-label-md text-light-on-secondary-container tabular-nums">
          已扫描 {{ progressFiles.toLocaleString() }} 个文件 · {{ fmtBytes(progressBytes) }}
        </span>
        <span class="font-mono text-mono-sm text-light-on-secondary-container/70 truncate ml-auto max-w-[45%]">
          {{ progressCurrent }}
        </span>
      </div>
      <div
        v-else-if="vssNote"
        class="rounded-xl px-gutter-md py-gutter-sm bg-light-surface-container-low
               flex items-center gap-gutter-sm"
      >
        <span class="material-symbols-outlined text-title-md text-light-on-surface-variant" aria-hidden="true">info</span>
        <span class="font-label text-label-md text-light-on-surface-variant">{{ vssNote }}</span>
      </div>

      <div
        v-if="props.backend.machineError"
        class="rounded-xl px-gutter-md py-gutter-sm bg-light-error-container text-light-on-error-container
               font-mono text-mono-sm"
      >
        读取磁盘信息失败：{{ props.backend.machineError }}
      </div>

      <!-- volume cards: driven by the machine's real volumes -->
      <section aria-label="受保护存储卷" class="grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-gutter-md items-stretch">
        <!-- system volume: the cobalt hero card -->
        <div
          v-if="systemVol"
          role="button"
          tabindex="0"
          :aria-pressed="targetVolume?.letter === systemVol.letter"
          @click="backupTarget = systemVol.letter"
          @keydown.enter="backupTarget = systemVol.letter"
          class="relative overflow-hidden rounded-xl p-gutter-lg
                 cursor-pointer flex flex-col justify-between gap-gutter-md
                 transition-all duration-state-change"
          :class="targetVolume?.letter === systemVol.letter
            ? 'opacity-100 bg-gradient-to-br from-light-primary via-light-primary-container to-light-secondary text-light-on-primary shadow-[0_20px_40px_-10px_rgba(0,55,176,0.45)] ring-[3px] ring-offset-2 ring-light-primary scale-[1.015]'
            : 'opacity-70 bg-light-surface text-light-on-surface shadow-[0_14px_34px_-10px_rgba(15,23,42,0.08)] hover:opacity-95 hover:shadow-[0_18px_40px_-10px_rgba(0,55,176,0.14)]'"
        >
          <!-- selection badge: an explicit check, not just a ring -->
          <span
            v-if="targetVolume?.letter === systemVol.letter"
            class="absolute top-3 right-3 z-10 w-7 h-7 rounded-full bg-white text-light-primary
                   flex items-center justify-center shadow-[0_4px_10px_-2px_rgba(0,0,0,0.25)]"
            aria-hidden="true"
          >
            <span class="material-symbols-outlined text-body-md">check</span>
          </span>
          <div class="flex items-center justify-between">
            <span
              class="material-symbols-outlined text-[22px]"
              :class="targetVolume?.letter === systemVol.letter ? '' : 'text-light-primary'"
              aria-hidden="true"
            >laptop_windows</span>
            <div class="relative w-12 h-12 flex items-center justify-center mr-6">
              <svg class="w-12 h-12 -rotate-90" viewBox="0 0 48 48">
                <circle
                  cx="24" cy="24" r="19" fill="none" stroke-width="5"
                  :class="targetVolume?.letter === systemVol.letter
                    ? 'stroke-light-on-primary/20' : 'stroke-light-surface-container'"
                />
                <circle
                  cx="24" cy="24" r="19" fill="none"
                  :class="targetVolume?.letter === systemVol.letter
                    ? 'stroke-light-on-primary' : 'stroke-light-primary'"
                  stroke-width="5" stroke-linecap="round"
                  stroke-dasharray="119.38"
                  :stroke-dashoffset="ringOffset(pct(systemVol))"
                />
              </svg>
              <span
                class="font-label text-label-md absolute tabular-nums"
                :class="targetVolume?.letter === systemVol.letter
                  ? 'text-light-on-primary' : 'text-light-on-surface'"
              >{{ pct(systemVol) }}%</span>
            </div>
          </div>
          <div>
            <h2
              class="font-title text-title-lg"
              :class="targetVolume?.letter === systemVol.letter
                ? 'text-light-on-primary' : 'text-light-on-surface'"
            >
              系统卷 {{ systemVol.letter }}: {{ systemVol.label ? '· ' + systemVol.label : '' }}
            </h2>
            <p
              class="font-label text-label-md tabular-nums text-balance"
              :class="targetVolume?.letter === systemVol.letter
                ? 'text-light-on-primary/85' : 'text-light-on-surface-variant'"
            >
              {{ fmtBytes(systemVol.used_bytes) }} / {{ fmtBytes(systemVol.total_bytes) }}
              · {{ systemVol.filesystem }}
            </p>
          </div>
        </div>

        <!-- data volumes -->
        <div
          v-for="v in dataVols"
          :key="v.letter"
          role="button"
          tabindex="0"
          :aria-pressed="targetVolume?.letter === v.letter"
          @click="backupTarget = v.letter"
          @keydown.enter="backupTarget = v.letter"
          class="relative overflow-hidden rounded-xl p-gutter-lg
                 cursor-pointer flex flex-col justify-between gap-gutter-md
                 transition-all duration-state-change"
          :class="targetVolume?.letter === v.letter
            ? 'opacity-100 bg-gradient-to-br from-light-primary via-light-primary-container to-light-secondary text-light-on-primary shadow-[0_20px_40px_-10px_rgba(0,55,176,0.45)] ring-[3px] ring-offset-2 ring-light-primary scale-[1.015]'
            : 'opacity-70 bg-light-surface text-light-on-surface shadow-[0_14px_34px_-10px_rgba(15,23,42,0.08)] hover:opacity-95 hover:shadow-[0_18px_40px_-10px_rgba(0,55,176,0.14)]'"
        >
          <span
            v-if="targetVolume?.letter === v.letter"
            class="absolute top-3 right-3 z-10 w-7 h-7 rounded-full bg-light-primary text-light-on-primary
                   flex items-center justify-center shadow-[0_4px_10px_-2px_rgba(0,55,176,0.45)]"
            aria-hidden="true"
          >
            <span class="material-symbols-outlined text-body-md">check</span>
          </span>
          <div class="flex items-center justify-between">
            <span
              class="material-symbols-outlined text-[22px]"
              :class="targetVolume?.letter === v.letter ? '' : 'text-light-primary'"
              aria-hidden="true"
            >folder_zip</span>
            <div class="relative w-12 h-12 flex items-center justify-center mr-6">
              <svg class="w-12 h-12 -rotate-90" viewBox="0 0 48 48">
                <circle
                  cx="24" cy="24" r="19" fill="none" stroke-width="5"
                  :class="targetVolume?.letter === v.letter
                    ? 'stroke-light-on-primary/20' : 'stroke-light-surface-container'"
                />
                <circle
                  cx="24" cy="24" r="19" fill="none"
                  :class="targetVolume?.letter === v.letter
                    ? 'stroke-light-on-primary' : 'stroke-light-primary'"
                  stroke-width="5" stroke-linecap="round"
                  stroke-dasharray="119.38"
                  :stroke-dashoffset="ringOffset(pct(v))"
                />
              </svg>
              <span
                class="font-label text-label-md absolute tabular-nums"
                :class="targetVolume?.letter === v.letter
                  ? 'text-light-on-primary' : 'text-light-on-surface'"
              >{{ pct(v) }}%</span>
            </div>
          </div>
          <div>
            <h2
              class="font-title text-title-lg"
              :class="targetVolume?.letter === v.letter
                ? 'text-light-on-primary' : 'text-light-on-surface'"
            >
              卷 {{ v.letter }}: {{ v.label || '本地磁盘' }}
            </h2>
            <p
              class="font-label text-label-md tabular-nums"
              :class="targetVolume?.letter === v.letter
                ? 'text-light-on-primary/85' : 'text-light-on-surface-variant'"
            >
              {{ fmtBytes(v.free_bytes) }} 可用 · {{ v.snapshot_count }} 个快照
            </p>
          </div>
        </div>

        <!-- WinPE rescue slot: a real capability, not a fake volume -->
        <div
          class="rounded-xl p-gutter-lg bg-light-surface
                 shadow-[0_14px_34px_-10px_rgba(15,23,42,0.08)]
                 flex flex-col justify-between gap-gutter-md"
        >
          <div class="flex items-center justify-between">
            <span class="material-symbols-outlined text-[22px]" aria-hidden="true">verified_user</span>
            <span
              class="font-label text-label-md px-gutter-md py-gutter-xs rounded-full"
              :class="elevated
                ? 'text-on-success-container bg-success-container'
                : 'text-on-warning-container bg-warning-container'"
            >
              {{ elevated ? '可生成' : '需提权' }}
            </span>
          </div>
          <div>
            <h2 class="font-title text-title-lg text-light-on-surface">救援环境</h2>
            <p class="font-label text-label-md text-light-on-surface-variant">
              在「系统镜像」页生成可启动 VHDX
            </p>
          </div>
        </div>
      </section>

      <!-- storage composition -->
      <section aria-label="仓库构成" class="grid grid-cols-12 gap-gutter-md items-stretch">
        <div
          class="col-span-7 bg-light-surface rounded-xl p-gutter-lg
                 shadow-[0_14px_34px_-10px_rgba(15,23,42,0.07)]
                 flex flex-col gap-gutter-md"
        >
          <div class="flex items-center justify-between">
            <div>
              <h2 class="font-title text-title-md text-light-on-surface">最近快照的增量大小</h2>
              <p class="font-label text-label-md text-light-on-surface-variant tabular-nums">
                每次快照实际写入仓库的新字节数（去重后）
              </p>
            </div>
            <span
              v-if="current"
              class="font-mono text-mono-md text-light-primary bg-light-secondary-container
                     px-gutter-md py-gutter-xs rounded-full tabular-nums"
            >
              {{ timeOf(current.created_at) }} · +{{ fmtBytes(current.incremental_bytes) }}
            </span>
          </div>

          <div class="flex items-end gap-2 h-24">
            <div
              v-for="s in [...snapshots].slice(0, 8).reverse()"
              :key="s.id"
              class="flex-1 rounded-t-md bg-light-primary/25 hover:bg-light-primary/45 transition-colors relative"
              :style="{ height: barHeight(s) }"
              :title="`${s.label} · ${fmtBytes(s.incremental_bytes)}`"
            >
              <span
                v-if="current && s.id === current.id"
                class="absolute inset-x-0 -top-1 h-1 rounded-full bg-light-primary"
              />
            </div>
            <div v-if="!snapshots.length" class="font-label text-label-md text-light-on-surface-variant">
              还没有快照
            </div>
          </div>
        </div>

        <div
          class="col-span-5 bg-light-surface rounded-xl p-gutter-lg
                 shadow-[0_14px_34px_-10px_rgba(15,23,42,0.07)]
                 flex items-center justify-between gap-gutter-md"
        >
          <div class="relative w-24 h-24 flex items-center justify-center shrink-0">
            <svg class="w-24 h-24 -rotate-90" viewBox="0 0 80 80">
              <circle cx="40" cy="40" r="32" fill="none" class="stroke-light-surface-container" stroke-width="10" />
              <circle
                cx="40" cy="40" r="32" fill="none" class="stroke-light-primary"
                stroke-width="10" stroke-linecap="round"
                stroke-dasharray="201"
                :stroke-dashoffset="201 * (1 - (backend.savedPct || 0) / 100)"
              />
            </svg>
            <div class="text-center">
              <span class="font-title text-title-md text-light-on-surface block tabular-nums">
                {{ fmtBytes(backend.physicalBytes) }}
              </span>
            </div>
          </div>
          <div class="flex flex-col gap-gutter-xs flex-1">
            <h2 class="font-title text-title-md text-light-on-surface">仓库构成</h2>
            <div class="flex items-center justify-between">
              <span class="font-label text-label-md text-light-on-surface-variant">物理占用</span>
              <span class="font-mono text-mono-md text-light-primary tabular-nums">
                {{ fmtBytes(backend.physicalBytes) }}
              </span>
            </div>
            <div class="flex items-center justify-between">
              <span class="font-label text-label-md text-light-on-surface-variant">去重节省</span>
              <span class="font-mono text-mono-md text-success tabular-nums">
                {{ fmtBytes(Math.max(0, backend.logicalBytes - backend.physicalBytes)) }}
              </span>
            </div>
            <div class="flex items-center justify-between">
              <span class="font-label text-label-md text-light-on-surface-variant">快照数</span>
              <span class="font-mono text-mono-md text-light-on-surface tabular-nums">
                {{ snapshots.length }}
              </span>
            </div>
          </div>
        </div>
      </section>

      <!-- snapshot list -->
      <section
        aria-label="近期快照节点"
        class="bg-light-surface rounded-xl p-gutter-lg
               shadow-[0_14px_34px_-10px_rgba(15,23,42,0.06)]
               flex flex-col gap-gutter-md"
      >
        <div class="flex items-center justify-between">
          <h2 class="font-title text-title-lg text-light-on-surface">最近快照记录</h2>
          <span class="font-label text-label-md text-light-on-surface-variant">
            点快照在右侧查看文件（宽屏显示）；右侧图标可删除
          </span>
        </div>

        <div class="flex flex-col gap-gutter-sm">
          <div
            v-for="(s, i) in snapshots"
            :key="s.id"
            class="group w-full p-gutter-md rounded-lg flex items-center justify-between gap-gutter-md
                   transition-all duration-state-change cursor-pointer"
            :class="
              selected === i
                ? 'bg-light-surface-container-low/90 shadow-[0_6px_18px_-6px_rgba(0,55,176,0.12)]'
                : 'bg-light-surface hover:bg-light-surface-container-low/60'
            "
            role="button"
            tabindex="0"
            @click="selectSnapshot(i)"
            @keydown.enter="selectSnapshot(i)"
          >
            <div class="flex items-center gap-gutter-md min-w-0">
              <span
                class="w-9 h-9 rounded-DEFAULT flex items-center justify-center shrink-0"
                :class="
                  i === 0
                    ? 'bg-light-primary text-light-on-primary'
                    : 'bg-success-container text-on-success-container'
                "
              >
                <span class="material-symbols-outlined text-title-md" aria-hidden="true">
                  {{ i === 0 ? 'check_circle' : 'verified' }}
                </span>
              </span>
              <div class="min-w-0">
                <div class="font-title text-title-md text-light-on-surface truncate">
                  {{ s.label }} (#{{ s.id }})
                </div>
                <div class="font-body text-body-md text-light-on-surface-variant truncate">
                  {{ s.via_vss ? 'VSS 穿透' : '常规读取' }}
                  · {{ s.file_count.toLocaleString() }} 个文件
                  <template v-if="s.source_root"> · {{ shortPath(s.source_root) }}</template>
                </div>
              </div>
            </div>
            <div class="flex items-center gap-gutter-sm shrink-0">
              <span
                class="font-mono text-mono-md tabular-nums"
                :class="i === 0 ? 'text-light-primary' : 'text-light-on-surface-variant'"
              >
                +{{ fmtBytes(s.incremental_bytes) }}
              </span>
              <button
                type="button"
                class="w-8 h-8 rounded-full flex items-center justify-center
                       text-light-on-surface-variant hover:bg-light-error-container hover:text-light-error
                       transition-colors duration-state-change"
                :aria-label="`删除快照 ${s.id}`"
                :disabled="busy === s.id"
                @click.stop="askDelete(s)"
              >
                <span class="material-symbols-outlined text-body-md" aria-hidden="true">delete</span>
              </button>
            </div>
          </div>

          <div
            v-if="!snapshots.length"
            class="rounded-xl p-gutter-xl border border-dashed border-light-outline-variant text-center"
          >
            <span class="material-symbols-outlined text-display-lg text-light-on-surface-variant" aria-hidden="true">cloud_off</span>
            <div class="font-title text-title-md text-light-on-surface mt-3">还没有任何快照</div>
            <div class="font-body text-body-md text-light-on-surface-variant mt-1">
              选一个卷卡，点右上角「备份 X:」开始
            </div>
          </div>
        </div>
      </section>
    </div>

    <!-- collapsed drawer: a rail with just the toggle, so the content area
         keeps its width when nothing is being inspected -->
    <aside
      v-if="!props.drawerOpen"
      aria-label="时光抽屉（已收起）"
      class="w-12 shrink-0 grow-0 bg-light-surface-container-low/50 backdrop-blur-xl
             flex flex-col items-center pt-gutter-lg border-l border-light-outline-variant/40"
    >
      <button
        type="button"
        class="w-8 h-8 rounded-full bg-light-surface shadow-[0_6px_16px_-6px_rgba(15,23,42,0.2)]
               flex items-center justify-center text-light-primary
               hover:bg-light-secondary-container transition-colors duration-state-change"
        title="展开时光抽屉"
        aria-label="展开时光抽屉"
        @click="$emit('toggle-drawer')"
      >
        <span class="material-symbols-outlined text-body-md" aria-hidden="true">chevron_left</span>
      </button>
      <span
        class="mt-gutter-md font-label text-label-sm text-light-on-surface-variant tracking-widest"
        style="writing-mode: vertical-rl"
      >时光抽屉</span>
    </aside>

    <!-- ══ frosted drawer ══ -->
    <aside
      v-else
      aria-label="快照文件与恢复"
      class="w-[288px] shrink-0 grow-0 bg-light-surface-container-low/50 backdrop-blur-xl p-gutter-lg
             flex flex-col gap-gutter-lg border-l border-light-outline-variant/40
             overflow-y-auto flex"
    >
      <div class="flex flex-col gap-gutter-lg">
        <div class="flex items-center justify-between gap-gutter-sm">
          <div class="min-w-0">
            <span class="font-label text-label-md text-light-primary">时光抽屉</span>
            <h2 class="font-headline text-headline-md text-light-on-surface truncate">{{ drawerTitle }}</h2>
          </div>
          <div class="flex items-center gap-gutter-xs shrink-0">
            <span
              class="font-label text-label-md text-on-success-container bg-success-container
                     px-gutter-sm py-gutter-xs rounded-full"
            >
              {{ drawerBadge }}
            </span>
            <button
              type="button"
              class="w-7 h-7 rounded-full flex items-center justify-center
                     text-light-on-surface-variant hover:bg-light-surface hover:text-light-primary
                     transition-colors duration-state-change"
              title="收起时光抽屉"
              aria-label="收起时光抽屉"
              @click="$emit('toggle-drawer')"
            >
              <span class="material-symbols-outlined text-body-md" aria-hidden="true">chevron_right</span>
            </button>
          </div>
        </div>

        <div
          v-if="current"
          class="bg-light-surface rounded-xl p-gutter-md
                 shadow-[0_12px_28px_-8px_rgba(15,23,42,0.07)]
                 flex flex-col gap-gutter-xs"
        >
          <div class="flex items-center justify-between">
            <span class="font-label text-label-md text-light-on-surface-variant">逻辑大小</span>
            <span class="font-mono text-mono-md text-light-on-surface tabular-nums">
              {{ fmtBytes(current.logical_bytes) }}
            </span>
          </div>
          <div class="flex items-center justify-between">
            <span class="font-label text-label-md text-light-on-surface-variant">新增占用</span>
            <span class="font-mono text-mono-md text-success tabular-nums">
              +{{ fmtBytes(current.incremental_bytes) }}
            </span>
          </div>
          <div class="flex items-center justify-between">
            <span class="font-label text-label-md text-light-on-surface-variant">文件数</span>
            <span class="font-mono text-mono-md text-light-on-surface tabular-nums">
              {{ current.file_count.toLocaleString() }}
            </span>
          </div>
        </div>

        <!-- key versions -->
        <div class="flex flex-col gap-gutter-sm">
          <div class="flex items-baseline justify-between">
            <span class="font-label text-label-lg text-light-on-surface">最大的几个文件</span>
            <span class="font-mono text-mono-sm text-light-on-surface-variant tabular-nums">
              {{ currentFiles.length }} / {{ filesTotal.toLocaleString() }}
            </span>
          </div>
          <p v-if="filesLoading" class="font-label text-label-md text-light-on-surface-variant">读取中…</p>
          <div
            v-else-if="!keyFiles.length"
            class="rounded-lg bg-light-surface-container-low px-gutter-md py-gutter-lg
                   flex flex-col items-center text-center gap-gutter-sm"
          >
            <span class="material-symbols-outlined text-title-lg text-light-outline" aria-hidden="true">inbox</span>
            <p class="font-label text-label-md text-light-on-surface-variant text-balance">
              {{ backend.snapshots?.length
                ? '点左侧任意一个快照，这里会列出它最大的几个文件，可逐块校验后恢复'
                : '还没有任何快照。点上方「备份 C:」或「选择文件夹」创建第一个，之后就能在这里恢复单个文件' }}
            </p>
          </div>
          <div
            v-for="f in keyFiles"
            :key="f.path"
            class="bg-light-surface rounded-lg p-gutter-md
                   shadow-[0_8px_20px_-6px_rgba(15,23,42,0.05)]
                   flex items-center justify-between gap-gutter-sm"
          >
            <div class="min-w-0">
              <div class="font-title text-title-md text-light-on-surface truncate" :title="f.path">{{ f.name }}</div>
              <div class="font-mono text-mono-md text-light-on-surface-variant tabular-nums">
                {{ f.meta }}
              </div>
            </div>
            <button
              type="button"
              class="px-gutter-sm py-gutter-xs rounded-full bg-light-secondary-container
                     text-light-on-secondary-container hover:bg-light-primary hover:text-light-on-primary
                     transition-colors duration-state-change shrink-0"
              @click="restoreKey(f)"
            >
              <span class="font-label text-label-md">恢复</span>
            </button>
          </div>
          <button
            v-if="currentFiles.length < filesTotal"
            type="button"
            class="py-gutter-xs rounded-full bg-light-surface-container text-light-on-surface-variant
                   font-label text-label-md hover:brightness-95 transition-all duration-state-change"
            :disabled="filesLoading"
            @click="loadMore"
          >
            {{ filesLoading ? '读取中…' : `再加载 ${PAGE} 个（共 ${filesTotal.toLocaleString()}）` }}
          </button>
        </div>
      </div>

      <!-- footer -->
      <div class="flex flex-col gap-gutter-sm pt-gutter-md mt-auto">
        <p class="font-label text-label-md text-light-on-surface-variant text-center text-balance">
          {{ drawerStatus || '恢复会逐块校验后再写入，任何一块损坏都会中止' }}
        </p>
      </div>
    </aside>

    <RestoreDialog
      :open="restoreOpen"
      :snapshot-id="current?.id || ''"
      :snapshot-label="current?.label || ''"
      :file-path="restoreTarget?.path || ''"
      @close="closeRestore"
      @restored="onRestored"
    />

    <!-- delete confirm -->
    <div
      v-if="confirmDelete"
      class="fixed inset-0 z-50 flex items-center justify-center p-gutter-lg"
      style="background: rgba(15,23,42,.32); backdrop-filter: blur(4px)"
      @click.self="confirmDelete = null"
    >
      <div class="w-full max-w-md rounded-xl bg-light-surface p-gutter-lg
                  shadow-[0_32px_70px_-20px_rgba(15,23,42,.4)] flex flex-col gap-gutter-md">
        <h2 class="font-headline text-headline-md text-light-on-surface">删除快照？</h2>
        <p class="font-body text-body-md text-light-on-surface-variant">
          将删除「{{ confirmDelete.label }}」(#{{ confirmDelete.id }}) 的清单。
          数据块不会立刻消失，到「自动验证日志」页执行垃圾回收才会释放磁盘空间。
        </p>
        <div class="flex gap-gutter-sm">
          <button
            type="button"
            class="flex-1 py-gutter-sm rounded-full bg-light-surface-container font-label text-label-lg"
            @click="confirmDelete = null"
          >
            取消
          </button>
          <button
            type="button"
            class="flex-1 py-gutter-sm rounded-full bg-light-error text-light-on-error font-label text-label-lg
                   disabled:opacity-50"
            :disabled="busy === confirmDelete.id"
            @click="doDelete"
          >
            {{ busy === confirmDelete.id ? '删除中…' : '删除' }}
          </button>
        </div>
      </div>
    </div>
  </div>
</template>
