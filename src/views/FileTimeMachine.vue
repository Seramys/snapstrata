<script setup>
import { ref, computed, onMounted, watch } from 'vue'
import { useBackend } from '../composables/useBackend'
import RestoreDialog from '../components/RestoreDialog.vue'

const props = defineProps({ backend: { type: Object, required: true } })

const { listSnapshotFiles, fmt } = useBackend()

const query = ref('')
const picked = ref(null)
const status = ref('')
const slider = ref(0)
const files = ref([])
const loading = ref(false)

// Real snapshots from the repository, newest first.
const anchors = computed(() => (props.backend.snapshots || []).map((s, i) => ({
  idx: i,
  label: s.label,
  id: s.id,
  created_at: s.created_at
})))

const currentAnchor = computed(() => anchors.value[slider.value] || null)

// slider bounds follow the real snapshot count; an empty repo has no range
const maxIndex = computed(() => Math.max(0, anchors.value.length - 1))

// Searching runs in the backend over the whole snapshot, not over the page
// that happens to be loaded — a 1M-file snapshot would otherwise only ever
// match files on its first page.
const filtered = computed(() => files.value)

const SEARCH_PAGE = 300
const matched = ref(0)

async function search() {
  const a = currentAnchor.value
  if (!a) return
  loading.value = true
  status.value = ''
  try {
    const page = await listSnapshotFiles(a.id, query.value.trim(), 0, SEARCH_PAGE)
    // Accept both shapes: the paged object {rows,total} and a bare array.
    const rows = Array.isArray(page) ? page : (Array.isArray(page?.rows) ? page.rows : [])
    files.value = rows.map(decorate)
    matched.value = Array.isArray(page) ? rows.length : (page?.total ?? rows.length)
    if (query.value.trim() && matched.value > rows.length) {
      status.value = `匹配 ${matched.value.toLocaleString()} 个，显示前 ${rows.length} 个`
    }
  } catch (e) {
    status.value = '搜索失败：' + (e?.message || e)
    files.value = []
  } finally {
    loading.value = false
  }
}

/** Search runs against the whole snapshot; debounce so typing does not
 *  re-walk a million entries on every keystroke. */
let searchTimer = 0
function debouncedSearch() {
  clearTimeout(searchTimer)
  searchTimer = setTimeout(search, 300)
}

function decorate(r) {
  return {
    path: r.path,
    name: r.path.split('\\').pop(),
    size: r.size,
    chunks: r.chunks,
    meta: `${fmt(r.size)} · ${r.chunks} 个数据块`,
    icon: iconFor(r.path),
    tone: r.chunks > 100 ? 'primary' : 'success',
    badge: r.chunks > 100 ? '大文件' : '已校验'
  }
}

function iconFor(path) {
  const p = path.toLowerCase()
  if (p.endsWith('.db') || p.endsWith('.sqlite')) return 'database'
  if (p.endsWith('.rs') || p.endsWith('.js') || p.endsWith('.py') || p.endsWith('.ts')) return 'code'
  if (p.endsWith('.toml') || p.endsWith('.json') || p.endsWith('.yaml') || p.endsWith('.ini')) return 'description'
  if (/\.(png|jpe?g|gif|bmp|webp|svg)$/.test(p)) return 'image'
  if (/\.(zip|7z|rar|gz|xz)$/.test(p)) return 'folder_zip'
  return 'draft'
}

/**
 * Cache of snapshot file pages.
 *
 * Switching to this page used to re-fetch and re-decorate the whole page even
 * when the snapshot had not changed since the last visit. A snapshot is
 * immutable, so its page can be cached for as long as the component lives.
 */
const pageCache = new Map()

function cacheKey(id, query, offset) {
  return `${id}\u0000${query}\u0000${offset}`
}

async function loadFiles() {
  const a = currentAnchor.value
  // the selection belongs to the previous anchor's file list
  picked.value = null
  if (!a) {
    files.value = []
    return
  }
  const key = cacheKey(a.id, '', 0)
  const cached = pageCache.get(key)
  if (cached) {
    files.value = cached.rows
    matched.value = cached.total
    loading.value = false
    return
  }

  loading.value = true
  status.value = ''
  try {
    const page = await listSnapshotFiles(a.id, '', 0, SEARCH_PAGE)
    const rows = page.rows.map(decorate)
    pageCache.set(key, { rows, total: page.total })
    files.value = rows
    matched.value = page.total
    if (page.total > page.rows.length) {
      status.value = `共 ${page.total.toLocaleString()} 个文件，显示最大的 ${page.rows.length} 个 · 用搜索框查找任意文件`
    }
  } catch (e) {
    status.value = '读取快照失败：' + (e?.message || e)
    files.value = []
  } finally {
    loading.value = false
  }
}

onMounted(loadFiles)
watch(slider, loadFiles)
// when the repo gains snapshots elsewhere, keep the view consistent
watch(
  () => anchors.value.length,
  (n) => {
    if (slider.value > Math.max(0, n - 1)) slider.value = 0
    loadFiles()
  }
)

function badgeClass(tone) {
  return {
    primary: 'text-light-primary bg-light-secondary-container',
    success: 'text-on-success-container bg-success-container',
    warning: 'text-on-warning-container bg-warning-container'
  }[tone]
}

function iconClass(tone) {
  return {
    primary: 'bg-light-secondary-container text-light-primary',
    success: 'bg-success-container text-on-success-container',
    warning: 'bg-warning-container text-on-warning-container'
  }[tone]
}

/* ── restore ── */
const restoreOpen = ref(false)

function pick(f) {
  picked.value = f
  status.value = `已选中 ${f.name} · ${currentAnchor.value.label} 版本，可恢复`
}

function openRestore() {
  if (!picked.value || !currentAnchor.value) return
  restoreOpen.value = true
}

function closeRestore() {
  restoreOpen.value = false
}

function onRestored(out) {
  status.value = '已恢复并逐块校验：' + out
}

function fmtWhen(iso) {
  if (!iso) return ''
  const d = new Date(iso)
  if (isNaN(d)) return iso
  return d.toLocaleString('zh-CN')
}
</script>

<template>
  <div class="min-w-0 px-gutter-xl pt-gutter-md pb-gutter-xl flex flex-col gap-gutter-lg">
    <!-- header -->
    <header class="flex items-center justify-between gap-gutter-md">
      <div>
        <h1 class="font-headline text-headline-lg text-light-on-surface">单文件时光机</h1>
        <p class="font-body text-body-md text-light-on-surface-variant">
          拖动时间轴回溯任意文件历史状态，选中后可逐块校验并恢复
        </p>
      </div>
      <div class="relative">
        <span class="material-symbols-outlined absolute left-3 top-1/2 -translate-y-1/2 text-light-on-surface-variant text-body-md" aria-hidden="true">search</span>
        <input
          v-model="query"
          type="search"
          placeholder="搜索文件名或路径..."
          @input="debouncedSearch"
          class="pl-9 pr-gutter-md py-gutter-sm rounded-full bg-light-surface-container-low
                 font-body text-body-md text-light-on-surface placeholder:text-light-outline
                 border border-light-outline-variant/60 outline-none
                 focus:border-light-primary transition-colors duration-state-change w-64"
        />
      </div>
    </header>

    <!-- empty repo: a real empty state, not a crash -->
    <section
      v-if="!anchors.length"
      class="rounded-xl p-gutter-xl bg-light-surface border border-dashed border-light-outline-variant text-center"
    >
      <span class="material-symbols-outlined text-display-lg text-light-on-surface-variant" aria-hidden="true">history_toggle_off</span>
      <div class="font-title text-title-md text-light-on-surface mt-3">还没有任何快照</div>
      <div class="font-body text-body-md text-light-on-surface-variant mt-1">
        先去「卷影保护矩阵」备份一次，这里才有历史可回溯
      </div>
    </section>

    <template v-else>
      <!-- time scrubber -->
      <section
        aria-label="时间轴标尺"
        class="bg-light-surface rounded-xl p-gutter-lg
               shadow-[0_14px_34px_-10px_rgba(15,23,42,0.06)]
               flex flex-col gap-gutter-md"
      >
        <div class="flex items-center justify-between gap-gutter-md">
          <span class="font-title text-title-md text-light-on-surface truncate">
            {{ currentAnchor.label }} (#{{ currentAnchor.id }})
          </span>
          <span class="font-label text-label-md text-light-on-surface-variant shrink-0">
            {{ fmtWhen(currentAnchor.created_at) }} · 共 {{ anchors.length }} 个快照
          </span>
        </div>

        <input
          v-model.number="slider"
          type="range"
          min="0"
          :max="maxIndex"
          step="1"
          :disabled="maxIndex === 0"
          class="chronos-range"
          aria-label="时间点滑块"
        />

        <div class="flex items-center gap-gutter-sm flex-wrap">
          <button
            v-for="a in anchors"
            :key="a.id"
            type="button"
            class="px-gutter-md py-gutter-xs rounded-full font-label text-label-md truncate max-w-[220px]
                   transition-colors duration-state-change"
            :class="
              slider === a.idx
                ? 'bg-light-primary text-light-on-primary'
                : 'bg-light-surface-container text-light-on-surface-variant hover:bg-light-surface-container-high'
            "
            @click="slider = a.idx"
          >
            {{ a.label }}
          </button>
        </div>
      </section>

      <!-- file list -->
      <section
        aria-label="文件版本列表"
        class="bg-light-surface rounded-xl p-gutter-lg
               shadow-[0_14px_34px_-10px_rgba(15,23,42,0.06)]
               flex flex-col gap-gutter-md"
      >
        <div class="flex items-center justify-between gap-gutter-md">
          <span class="font-mono text-mono-md text-light-on-surface-variant">
            #{{ currentAnchor.id }} · {{ matched.toLocaleString() }} 个文件
          </span>
          <div class="flex items-center gap-gutter-sm">
            <span class="font-label text-label-md text-light-on-surface-variant">
              {{ query ? `匹配 ${matched.toLocaleString()} 个` : '点任意文件选中' }}
            </span>
            <button
              type="button"
              class="inline-flex items-center gap-gutter-xs px-gutter-md py-1 rounded-full
                     bg-light-primary text-light-on-primary font-label text-label-md
                     shadow-[0_8px_18px_-8px_rgba(0,55,176,0.55)] hover:opacity-95
                     transition-opacity duration-state-change disabled:opacity-40"
              :disabled="!picked"
              @click="openRestore"
            >
              <span class="material-symbols-outlined text-body-md" aria-hidden="true">restore</span>
              恢复所选
            </button>
          </div>
        </div>

        <p v-if="loading" class="font-label text-label-md text-light-on-surface-variant">读取中…</p>

        <div class="flex flex-col gap-gutter-sm">
          <button
            v-for="f in filtered"
            :key="f.path"
            type="button"
            class="w-full text-left p-gutter-md rounded-lg flex items-center justify-between gap-gutter-md
                   transition-all duration-state-change"
            :class="
              picked?.path === f.path
                ? 'bg-light-surface-container-low/90 shadow-[0_6px_18px_-6px_rgba(0,55,176,0.12)]'
                : 'bg-light-surface hover:bg-light-surface-container-low/60'
            "
            @click="pick(f)"
          >
            <div class="flex items-center gap-gutter-md min-w-0">
              <span class="w-9 h-9 rounded-DEFAULT flex items-center justify-center shrink-0" :class="iconClass(f.tone)">
                <span class="material-symbols-outlined text-title-md" aria-hidden="true">{{ f.icon }}</span>
              </span>
              <div class="min-w-0">
                <div class="font-title text-title-md text-light-on-surface truncate">{{ f.name }}</div>
                <div class="font-mono text-mono-md text-light-on-surface-variant tabular-nums truncate" :title="f.path">
                  {{ f.meta }} · {{ f.path }}
                </div>
              </div>
            </div>
            <span class="font-label text-label-md px-gutter-md py-gutter-xs rounded-full shrink-0" :class="badgeClass(f.tone)">
              {{ f.badge }}
            </span>
          </button>

          <div
            v-if="!loading && !filtered.length"
            class="text-center py-gutter-lg font-body text-body-md text-light-on-surface-variant"
          >
            {{ query ? '没有匹配的文件' : '这个快照里没有文件' }}
          </div>
        </div>

        <p v-if="status" class="font-label text-label-md text-light-primary break-all">{{ status }}</p>
      </section>
    </template>

    <RestoreDialog
      :open="restoreOpen"
      :snapshot-id="currentAnchor?.id || ''"
      :snapshot-label="currentAnchor?.label || ''"
      :file-path="picked?.path || ''"
      @close="closeRestore"
      @restored="onRestored"
    />
  </div>
</template>
