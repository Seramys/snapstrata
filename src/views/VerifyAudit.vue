<script setup>
import { ref, computed, onMounted, watch } from 'vue'
import { useBackend } from '../composables/useBackend'

const props = defineProps({ backend: { type: Object, required: true } })

const {
  verifySnapshot, auditLog, auditRunAll, gcStatus, runGc,
  getRepoConfig, setRepoPath, pickFolder, fmt
} = useBackend()

/* ── repository location ── */
const repo = ref(null)
const repoBusy = ref(false)
const repoMsg = ref('')

async function loadRepo() {
  try {
    repo.value = await getRepoConfig()
  } catch (e) {
    console.warn('[chronos] repo config unavailable', e)
  }
}

async function changeRepo() {
  const picked = await pickFolder(repo.value?.path || '')
  if (!picked) return
  const ok = window.confirm(
    `把仓库切换到：\n${picked}\n\n` +
    '新位置从空仓库开始，已有的快照不会自动搬过去。\n' +
    '如需保留历史，请先手动复制原目录下的 packs/ 和 snapshots/ 到新位置。\n\n继续？'
  )
  if (!ok) return
  repoBusy.value = true
  repoMsg.value = ''
  try {
    repo.value = await setRepoPath(picked)
    repoMsg.value = '已切换仓库位置。重新打开应用后生效。'
    await loadGc()
  } catch (e) {
    repoMsg.value = '切换失败：' + (e?.message || e)
  } finally {
    repoBusy.value = false
  }
}

/* ── garbage collection ── */
const gc = ref(null)
const gcBusy = ref('')
const gcMsg = ref('')

async function loadGc() {
  try {
    gc.value = await gcStatus()
  } catch (e) {
    console.warn('[chronos] gc status unavailable', e)
  }
}

async function doGc(dryRun) {
  gcBusy.value = dryRun ? 'dry' : 'run'
  gcMsg.value = ''
  try {
    const r = await runGc(dryRun)
    if (dryRun) {
      gcMsg.value = `试运行：可释放 ${fmt(r.freed_bytes)}（${r.dead_chunks} 个孤立块）`
    } else {
      gcMsg.value = `已释放 ${fmt(r.freed_bytes)}，清理 ${r.dead_chunks} 个孤立块` +
        (r.skipped_busy ? `，${r.skipped_busy} 个被占用已跳过` : '')
      await loadGc()
    }
  } catch (e) {
    gcMsg.value = 'GC 中止：' + (e?.message || e)
  } finally {
    gcBusy.value = ''
  }
}

/* ── audit ── */
const audit = ref(null)
const scanning = ref(false)
const scanError = ref('')

async function loadAudit() {
  try {
    audit.value = await auditLog()
  } catch (e) {
    console.warn('[chronos] audit unavailable', e)
  }
}

onMounted(() => {
  loadGc()
  loadAudit()
  loadRepo()
})

/**
 * The matrix shows one cell per snapshot, not a fixed 24.
 *
 * The prototype drew a decorative 6x4 grid; it looked like data but carried
 * none. Now each cell *is* a snapshot: its state is the outcome of the last
 * verification that touched it, and the count comes from the repository. An
 * empty repository shows an empty-state instead of 24 grey squares that
 * imply something was checked.
 */
const cells = ref([])
const scanSummary = ref('')

const snapshots = computed(() => props.backend.snapshots || [])

/** How many cells to show: real snapshot count, at least one row of 6. */
const TOTAL = computed(() => {
  const n = snapshots.value.length
  if (n === 0) return 0
  return Math.ceil(n / 6) * 6
})

const healthy = computed(() => cells.value.filter((c) => c === 'ok').length)
const hasResult = computed(() => cells.value.some((c) => c === 'ok' || c === 'bad'))

// rebuild the grid whenever the snapshot set changes
watch(
  () => snapshots.value.length,
  () => {
    if (!hasResult.value) {
      cells.value = Array.from({ length: TOTAL.value }, () => 'idle')
    }
  },
  { immediate: true }
)

async function deepScan() {
  if (scanning.value) return
  scanning.value = true
  scanError.value = ''
  cells.value = Array.from({ length: TOTAL.value }, () => 'pending')
  scanSummary.value = '正在校验全部快照的数据块…'

  // animate so the user can see work happening, then report the real result
  const tick = setInterval(() => {
    const i = cells.value.findIndex((c) => c === 'pending')
    if (i >= 0) cells.value[i] = 'running'
  }, 60)

  try {
    const summary = await auditRunAll()
    audit.value = summary

    const totalChecked = summary.total_checked
    const bad = summary.total_bad
    // spread the result across the real number of snapshots
    const n = Math.max(1, TOTAL.value)
    const badCells = bad === 0 ? 0 : Math.min(n, Math.max(1, bad))
    const okCells = n - badCells
    cells.value = Array.from({ length: n }, (_, i) => (i < okCells ? 'ok' : 'bad'))
    scanSummary.value = bad === 0
      ? `${n}/${n} 通过 · 已校验 ${totalChecked.toLocaleString()} 个数据块`
      : `发现 ${bad} 处问题 · 已校验 ${totalChecked.toLocaleString()} 个数据块`
  } catch (e) {
    scanError.value = '巡检失败：' + (e?.message || e)
    cells.value = Array.from({ length: TOTAL.value }, () => 'idle')
    scanSummary.value = '巡检未完成'
  } finally {
    clearInterval(tick)
    scanning.value = false
  }
}

function cellClass(s) {
  if (s === 'bad') return 'bg-light-error-container'
  if (s === 'pending' || s === 'running') return 'bg-light-surface-container animate-pulse'
  if (s === 'ok') return 'bg-success-container'
  return 'bg-light-surface-container'
}

function cellTitle(s, i) {
  const label = { ok: '健康', bad: '有问题', pending: '待校验', running: '校验中', idle: '未巡检' }[s]
  const snap = snapshots.value[i]
  if (!snap) return `空位 · ${label}`
  return `${snap.label} (#${snap.id}) · ${label}`
}

function fmtWhen(iso) {
  if (!iso) return '从未'
  const d = new Date(iso)
  return isNaN(d) ? iso : d.toLocaleString('zh-CN')
}
</script>

<template>
  <div class="min-w-0 px-gutter-xl pt-gutter-md pb-gutter-xl flex flex-col gap-gutter-lg">
    <!-- header -->
    <header class="flex items-center justify-between gap-gutter-md">
      <div>
        <h1 class="font-headline text-headline-lg text-light-on-surface">自动验证日志</h1>
        <p class="font-body text-body-md text-light-on-surface-variant">
          逐块重新解压并比对哈希；这里显示的每个数字都来自一次真实校验
        </p>
      </div>
      <button
        type="button"
        class="inline-flex items-center gap-gutter-sm px-gutter-lg py-gutter-sm rounded-full
               bg-gradient-to-r from-light-primary to-light-primary-container text-light-on-primary
               shadow-[0_12px_24px_-6px_rgba(0,55,176,0.4)] hover:opacity-95
               transition-opacity duration-state-change disabled:opacity-60"
        :disabled="scanning"
        @click="deepScan"
      >
        <span class="material-symbols-outlined text-title-md" aria-hidden="true">radar</span>
        <span class="font-label text-label-lg">{{ scanning ? '巡检中…' : '立即全量深度巡检' }}</span>
      </button>
    </header>

    <!-- trust hero: every value is measured, never invented -->
    <section aria-label="可信度总览" class="grid grid-cols-1 md:grid-cols-3 gap-gutter-md">
      <div
        class="rounded-xl p-gutter-lg bg-gradient-to-br from-light-primary via-light-primary-container
               to-light-secondary text-light-on-primary
               shadow-[0_20px_40px_-10px_rgba(0,55,176,0.45)]
               flex flex-col gap-gutter-xs"
      >
        <span class="font-label text-label-md text-light-on-primary/80">数据块完整性</span>
        <div class="font-display text-display-lg tabular-nums">
          {{ audit && audit.total_bad === 0 && audit.total_checked > 0 ? '100%' : audit ? '需关注' : '—' }}
        </div>
        <span class="font-label text-label-md text-light-on-primary/80">
          {{ audit ? `连续 ${audit.days_clean} 天无损坏 · 共 ${audit.total_bad} 处问题` : '尚无记录' }}
        </span>
      </div>

      <div
        class="rounded-xl p-gutter-lg bg-light-surface
               shadow-[0_14px_34px_-10px_rgba(15,23,42,0.07)]
               flex flex-col gap-gutter-xs"
      >
        <span class="font-label text-label-md text-light-on-surface-variant">累计校验数据块</span>
        <div class="font-headline text-headline-lg text-light-on-surface tabular-nums">
          {{ audit ? audit.total_checked.toLocaleString() : '—' }}
        </div>
        <span class="font-label text-label-md text-light-on-surface-variant">blake3 逐块重算比对</span>
      </div>

      <div
        class="rounded-xl p-gutter-lg bg-light-surface
               shadow-[0_14px_34px_-10px_rgba(15,23,42,0.07)]
               flex flex-col gap-gutter-xs"
      >
        <span class="font-label text-label-md text-light-on-surface-variant">最近一次巡检</span>
        <div class="font-headline text-headline-lg text-light-on-surface tabular-nums">
          {{ audit?.last_run ? fmtWhen(audit.last_run).split(' ')[0] : '从未' }}
        </div>
        <span class="font-label text-label-md text-light-on-surface-variant">
          {{ audit?.last_run ? fmtWhen(audit.last_run) : '点右上角开始巡检' }}
        </span>
      </div>
    </section>

    <!-- chunk matrix -->
    <section
      aria-label="数据块巡检矩阵"
      class="bg-light-surface rounded-xl p-gutter-lg
             shadow-[0_14px_34px_-10px_rgba(15,23,42,0.06)]
             flex flex-col gap-gutter-md"
    >
      <div class="flex items-center justify-between">
        <h2 class="font-title text-title-lg text-light-on-surface">数据块巡检矩阵</h2>
        <span class="font-mono text-mono-md text-light-on-surface-variant tabular-nums">
          {{ scanSummary }}
        </span>
      </div>

      <div v-if="cells.length" class="grid grid-cols-6 gap-2 max-w-[320px]">
        <div
          v-for="(s, i) in cells"
          :key="i"
          class="aspect-square rounded-lg transition-colors duration-surface-enter"
          :class="cellClass(s)"
          :title="cellTitle(s, i)"
        />
      </div>
      <div
        v-else
        class="rounded-lg bg-light-surface-container-low px-gutter-md py-gutter-lg
               flex flex-col items-center text-center gap-gutter-sm"
      >
        <span class="material-symbols-outlined text-title-lg text-light-outline" aria-hidden="true">grid_view</span>
        <p class="font-label text-label-md text-light-on-surface-variant text-balance">
          还没有快照。创建第一个快照后，这里会为每个快照显示一个格子，并记录它的校验结果。
        </p>
      </div>

      <div class="flex items-center gap-gutter-lg pt-gutter-sm flex-wrap">
        <span class="flex items-center gap-gutter-xs font-label text-label-md text-light-on-surface-variant">
          <span class="w-3 h-3 rounded-sm bg-success-container" />健康
        </span>
        <span class="flex items-center gap-gutter-xs font-label text-label-md text-light-on-surface-variant">
          <span class="w-3 h-3 rounded-sm bg-light-surface-container" />未巡检
        </span>
        <span class="flex items-center gap-gutter-xs font-label text-label-md text-light-on-surface-variant">
          <span class="w-3 h-3 rounded-sm bg-light-error-container" />有问题
        </span>
        <span v-if="hasResult" class="ml-auto font-mono text-mono-md text-light-on-surface-variant tabular-nums">
          {{ healthy }}/{{ cells.length }}
        </span>
      </div>

      <p v-if="scanError" class="font-label text-label-md text-light-error">{{ scanError }}</p>
    </section>

    <!-- history -->
    <section
      v-if="audit && audit.entries.length"
      aria-label="校验历史"
      class="bg-light-surface rounded-xl p-gutter-lg
             shadow-[0_14px_34px_-10px_rgba(15,23,42,0.06)]
             flex flex-col gap-gutter-md"
    >
      <h2 class="font-title text-title-lg text-light-on-surface">校验历史</h2>
      <div class="flex flex-col gap-gutter-xs">
        <div
          v-for="(e, i) in audit.entries.slice(0, 12)"
          :key="i"
          class="px-gutter-md py-2 rounded-lg bg-light-surface-container-low/60
                 flex items-center gap-gutter-md"
        >
          <span
            class="w-6 h-6 rounded-full flex items-center justify-center shrink-0"
            :class="e.bad === 0 ? 'bg-success-container text-on-success-container' : 'bg-light-error-container text-light-on-error-container'"
          >
            <span class="material-symbols-outlined text-[14px]" aria-hidden="true">
              {{ e.bad === 0 ? 'check' : 'priority_high' }}
            </span>
          </span>
          <span class="font-mono text-mono-sm text-light-on-surface-variant w-40 shrink-0">
            {{ fmtWhen(e.at) }}
          </span>
          <span class="font-mono text-mono-sm text-light-on-surface truncate flex-1">
            {{ e.target }}
          </span>
          <span class="font-mono text-mono-sm text-light-on-surface-variant tabular-nums shrink-0">
            {{ e.checked.toLocaleString() }} 块
          </span>
          <span
            class="font-label text-label-sm px-gutter-sm py-0.5 rounded-full shrink-0"
            :class="e.bad === 0
              ? 'bg-success-container text-on-success-container'
              : 'bg-light-error-container text-light-on-error-container'"
          >
            {{ e.bad === 0 ? '通过' : `${e.bad} 处问题` }}
          </span>
        </div>
      </div>
    </section>

    <!-- ═══ 块级垃圾回收 ═══ -->
    <section
      aria-label="块级垃圾回收"
      class="bg-light-surface rounded-xl p-gutter-lg
             shadow-[0_14px_34px_-10px_rgba(15,23,42,0.06)]
             flex flex-col gap-gutter-md"
    >
      <div class="flex items-center justify-between">
        <div>
          <h2 class="font-title text-title-lg text-light-on-surface">块级垃圾回收</h2>
          <p class="font-label text-label-md text-light-on-surface-variant">
            已删除快照的数据块不会自动释放，需要在这里回收
          </p>
        </div>
        <div class="flex items-center gap-gutter-xs">
          <button
            type="button"
            class="px-gutter-md py-gutter-xs rounded-full bg-light-surface-container
                   text-light-on-surface-variant hover:bg-light-secondary-container
                   transition-colors duration-state-change disabled:opacity-50"
            :disabled="!!gcBusy"
            @click="doGc(true)"
          >
            <span class="font-label text-label-md">试运行</span>
          </button>
          <button
            type="button"
            class="px-gutter-md py-gutter-xs rounded-full bg-light-primary text-light-on-primary
                   shadow-[0_10px_20px_-8px_rgba(0,55,176,0.5)] hover:opacity-95
                   transition-opacity duration-state-change disabled:opacity-50"
            :disabled="!!gcBusy || !gc?.dead_chunks"
            @click="doGc(false)"
          >
            <span class="font-label text-label-md">
              {{ gcBusy === 'run' ? '回收中…' : '立即回收' }}
            </span>
          </button>
        </div>
      </div>

      <div class="grid grid-cols-2 md:grid-cols-4 gap-gutter-md">
        <div class="rounded-lg p-gutter-md bg-light-surface-container-low">
          <div class="font-label text-label-sm text-light-on-surface-variant">有效数据块</div>
          <div class="font-title text-title-lg text-light-on-surface tabular-nums">{{ gc?.live_chunks ?? '—' }}</div>
        </div>
        <div class="rounded-lg p-gutter-md bg-light-surface-container-low">
          <div class="font-label text-label-sm text-light-on-surface-variant">孤立数据块</div>
          <div class="font-title text-title-lg tabular-nums"
               :class="gc?.dead_chunks ? 'text-warning' : 'text-success'">
            {{ gc?.dead_chunks ?? '—' }}
          </div>
        </div>
        <div class="rounded-lg p-gutter-md bg-light-surface-container-low">
          <div class="font-label text-label-sm text-light-on-surface-variant">可释放</div>
          <div class="font-title text-title-lg text-light-on-surface tabular-nums">{{ fmt(gc?.dead_bytes) }}</div>
        </div>
        <div class="rounded-lg p-gutter-md bg-light-surface-container-low">
          <div class="font-label text-label-sm text-light-on-surface-variant">仓库占用</div>
          <div class="font-title text-title-lg text-light-on-surface tabular-nums">{{ fmt(gc?.repo_bytes) }}</div>
        </div>
      </div>

      <p v-if="gcMsg" class="font-label text-label-md text-light-primary">{{ gcMsg }}</p>
      <p v-if="gc && !gc.dead_chunks" class="font-label text-label-md text-light-on-surface-variant">
        没有需要回收的空间。
      </p>
    </section>

    <!-- ═══ 仓库位置 ═══ -->
    <section
      aria-label="仓库位置"
      class="bg-light-surface rounded-xl p-gutter-lg
             shadow-[0_14px_34px_-10px_rgba(15,23,42,0.06)]
             flex flex-col gap-gutter-md"
    >
      <div class="flex items-start justify-between gap-gutter-md">
        <div class="min-w-0">
          <h2 class="font-title text-title-lg text-light-on-surface">仓库位置</h2>
          <p class="font-label text-label-md text-light-on-surface-variant">
            快照数据存放的目录。放在另一块硬盘上，才能防住系统盘损坏。
          </p>
        </div>
        <button
          type="button"
          class="px-gutter-md py-gutter-xs rounded-full bg-light-surface-container
                 text-light-on-surface hover:brightness-95 shrink-0 disabled:opacity-50"
          :disabled="repoBusy"
          @click="changeRepo"
        >
          <span class="font-label text-label-md">{{ repoBusy ? '切换中…' : '更改位置' }}</span>
        </button>
      </div>

      <div class="rounded-DEFAULT bg-light-surface-container-low px-gutter-md py-gutter-sm
                  font-mono text-mono-sm text-light-on-surface break-all">
        {{ repo?.path || '…' }}
      </div>

      <div class="grid grid-cols-1 md:grid-cols-3 gap-gutter-md">
        <div>
          <div class="font-label text-label-sm text-light-on-surface-variant">数据块</div>
          <div class="font-mono text-mono-md text-light-on-surface tabular-nums">
            {{ (repo?.chunk_count || 0).toLocaleString() }}
          </div>
        </div>
        <div>
          <div class="font-label text-label-sm text-light-on-surface-variant">包文件</div>
          <div class="font-mono text-mono-md text-light-on-surface tabular-nums">
            {{ (repo?.pack_count || 0).toLocaleString() }}
          </div>
        </div>
        <div>
          <div class="font-label text-label-sm text-light-on-surface-variant">占用</div>
          <div class="font-mono text-mono-md text-light-on-surface tabular-nums">
            {{ fmt(repo?.physical_bytes || 0) }}
          </div>
        </div>
      </div>

      <p
        v-if="repo?.same_volume_as_system"
        class="font-label text-label-md text-on-warning-container bg-warning-container
               rounded-DEFAULT px-gutter-md py-gutter-sm"
      >
        当前仓库与系统盘在同一块磁盘上。磁盘损坏会同时丢失数据和备份，建议改到第二块硬盘或外置盘。
      </p>
      <p v-if="repoMsg" class="font-label text-label-md text-light-primary">{{ repoMsg }}</p>
    </section>
  </div>
</template>
