<script setup>
/**
 * Settings.
 *
 * One page, sections stacked in the same card language as the rest of the
 * app: white surface, hairline rule, muted label on the left, control on the
 * right. Only the About section is functional today; the rest are placeholders
 * that say so rather than pretending to work.
 */
import { computed, onMounted, ref } from 'vue'
import { useBackend } from '../composables/useBackend'
import { useUpdater } from '../composables/useUpdater'

const props = defineProps({ backend: { type: Object, required: true } })
const emit = defineEmits(['refresh'])

const { getRepoConfig, helperStatus, getPolicies, getTuning, setTuning, rekeyRepository, getScope, setScope, pickFolder, fmt } = useBackend()
const upd = useUpdater()

/* ── 性能与压缩（设备自适应调参） ── */
const tuning = ref(null)
const tuneBusy = ref(false)
const tuneMsg = ref('')
const tuneDraft = ref({ mode: 'auto', zstd_level: 1, threads: 4, pack_mib: 8 })

function syncDraft() {
  const t = tuning.value
  if (!t) return
  tuneDraft.value = {
    mode: t.mode,
    zstd_level: t.mode === 'manual' ? t.zstd_level : t.effective.zstd_level,
    threads: t.mode === 'manual' ? t.threads : t.effective.threads,
    pack_mib: t.mode === 'manual' ? t.pack_mib : t.effective.pack_mib,
  }
}

async function loadTuning() {
  try {
    tuning.value = await getTuning()
    syncDraft()
  } catch { /* older backend */ }
}

async function applyTuning(patch) {
  tuneBusy.value = true
  tuneMsg.value = ''
  try {
    const args = { ...tuneDraft.value, ...(patch || {}) }
    tuning.value = await setTuning(args)
    syncDraft()
    tuneMsg.value =
      tuning.value.mode === 'auto' ? '已切换为智能模式' : '已应用手动参数'
  } catch (e) {
    tuneMsg.value = '保存失败：' + (e?.message || e)
  } finally {
    tuneBusy.value = false
  }
}

function toggleSmart() {
  if (!tuning.value) return
  if (tuneDraft.value.mode === 'auto') {
    // switching to manual: seed from what auto picked
    tuneDraft.value.mode = 'manual'
    tuneDraft.value.zstd_level = tuning.value.effective.zstd_level
    tuneDraft.value.threads = tuning.value.effective.threads
    tuneDraft.value.pack_mib = tuning.value.effective.pack_mib
  } else {
    tuneDraft.value.mode = 'auto'
    applyTuning({ mode: 'auto' })
  }
}

/* ── 备份范围 ── */
const scope = ref({ include: [], exclude: [], missing: [] })
const scopeBusy = ref(false)
const scopeMsg = ref('')
const newInclude = ref('')
const newExclude = ref('')

async function loadScope() {
  try { scope.value = await getScope() } catch { /* older backend */ }
}

async function saveScope(inc, exc) {
  scopeBusy.value = true
  scopeMsg.value = ''
  try {
    scope.value = await setScope(inc ?? scope.value.include, exc ?? scope.value.exclude)
    scopeMsg.value = '已保存，下次快照生效'
  } catch (e) {
    scopeMsg.value = '保存失败：' + (e?.message || e)
  } finally {
    scopeBusy.value = false
  }
}

async function addInclude() {
  const picked = await pickFolder(undefined)
  const p = picked || newInclude.value.trim()
  if (!p) return
  if (scope.value.include.includes(p)) return
  newInclude.value = ''
  await saveScope([...scope.value.include, p], scope.value.exclude)
}

async function removeInclude(p) {
  await saveScope(scope.value.include.filter((x) => x !== p), scope.value.exclude)
}

async function addExclude() {
  const v = newExclude.value.trim()
  if (!v || scope.value.exclude.includes(v)) return
  newExclude.value = ''
  await saveScope(scope.value.include, [...scope.value.exclude, v])
}

async function removeExclude(p) {
  await saveScope(scope.value.include, scope.value.exclude.filter((x) => x !== p))
}

/* ── 密钥轮换 ── */
const rekeyBusy = ref(false)
const rekeyMsg = ref('')

async function doRekey() {
  if (rekeyBusy.value) return
  const ok = window.confirm(
    '将用一把新密钥重新加密整个仓库。\n\n' +
    '过程会先复制一份、重加密、验证通过后才替换，原仓库在此之前一直可用。\n' +
    '耗时与仓库大小成正比，期间请勿关闭应用。\n\n继续？'
  )
  if (!ok) return
  rekeyBusy.value = true
  rekeyMsg.value = '正在重加密，请稍候…'
  try {
    rekeyMsg.value = await rekeyRepository()
  } catch (e) {
    rekeyMsg.value = '失败：' + (e?.message || e)
  } finally {
    rekeyBusy.value = false
  }
}

const hwRows = computed(() => {
  const h = tuning.value?.hardware
  if (!h) return []
  return [
    { k: '处理器', v: h.cpu },
    { k: '线程 / 内存', v: `${h.logical_cores} 线程 · ${h.ram_gb} GB` },
    { k: '仓库磁盘', v: `${h.repo_disk} · 剩余 ${h.disk_free_gb} GB` },
    { k: '显卡', v: h.gpu },
    { k: '压缩实测', v: `zstd-1 ${h.zstd1_mbps} MB/s · zstd-3 ${h.zstd3_mbps} MB/s` },
  ]
})

const repo = ref(null)
const repoError = ref('')
const helper = ref(false)
const policyCount = ref(0)
const version = ref('—')

onMounted(async () => {
  try {
    repo.value = await getRepoConfig()
    // The running binary's own version resource — the only value that can
    // never disagree with what was actually installed.
    if (repo.value?.version) version.value = repo.value.version
  } catch (e) {
    repoError.value = String(e?.message || e)
  }
  try {
    helper.value = await helperStatus()
  } catch { /* ignore */ }
  try {
    policyCount.value = (await getPolicies())?.length ?? 0
  } catch { /* ignore */ }
  await loadTuning()
  await loadScope()
  if (upd.status.value === 'idle') upd.check()
})

// `backend` is the shared reactive state object; unwrap it once so a ref
// passed by mistake still reads correctly.
const be = computed(() => props.backend?.value ?? props.backend ?? {})
const snapshots = computed(() => be.value.snapshots?.length ?? be.value.snapshotCount ?? 0)
const repoSize = computed(() => fmt(be.value.physicalBytes ?? 0))

const statusText = computed(() => {
  switch (upd.status.value) {
    case 'checking': return '正在检查…'
    case 'latest': return '已是最新版本'
    case 'available': return `有新版本 ${upd.info.value?.version ?? ''}`
    case 'downloading': return `正在下载 ${upd.progress.value}%`
    case 'ready': return '下载完成，重启即可安装'
    case 'unavailable': return '暂无更新信息（该版本尚未发布更新清单）'
    case 'error': return upd.error.value || '检查失败'
    default: return '尚未检查'
  }
})
</script>

<template>
  <div class="min-w-0 px-gutter-xl pt-gutter-md pb-gutter-xl flex flex-col gap-gutter-lg">
    <header class="flex items-end justify-between gap-gutter-md">
      <div>
        <h1 class="font-headline text-headline-lg text-light-on-surface">设置</h1>
        <p class="font-body text-body-md text-light-on-surface-variant">
          关于、更新与运行环境
        </p>
      </div>
    </header>

    <!-- ── 关于 ── -->
    <section
      aria-label="关于"
      class="rounded-xl bg-light-surface shadow-[0_14px_34px_-10px_rgba(15,23,42,0.07)]
             overflow-hidden"
    >
      <div class="flex items-center gap-gutter-md px-gutter-lg pt-gutter-lg pb-gutter-md">
        <img src="../assets/logo.png" alt="" class="w-12 h-12 object-contain" />
        <div class="min-w-0 flex-1">
          <div class="font-headline text-headline-md text-light-on-surface">Snapstrata</div>
          <div class="font-label text-label-md text-light-on-surface-variant">
            版本 {{ version }} · Rust CAS · VSS
          </div>
        </div>

        <!-- update control: one button whose label is the current state -->
        <button
          type="button"
          class="inline-flex items-center gap-2 px-gutter-lg py-gutter-sm rounded-full
                 font-label text-label-md transition-colors duration-state-change
                 disabled:opacity-60"
          :class="upd.status.value === 'ready'
            ? 'bg-light-primary text-light-on-primary'
            : 'bg-light-surface-container text-light-on-surface hover:brightness-95'"
          :disabled="upd.busy.value"
          @click="upd.run()"
        >
          <span
            class="material-symbols-outlined text-body-md"
            :class="upd.busy.value ? 'animate-spin' : ''"
            aria-hidden="true"
          >{{ upd.status.value === 'ready' ? 'restart_alt' : upd.busy.value ? 'progress_activity' : 'sync' }}</span>
          <span>{{ upd.label.value }}</span>
        </button>
      </div>

      <!-- progress bar, only while downloading -->
      <div v-if="upd.status.value === 'downloading'" class="px-gutter-lg pb-gutter-md">
        <div class="h-1.5 rounded-full bg-light-surface-container overflow-hidden">
          <div
            class="h-full bg-light-primary rounded-full transition-[width] duration-200"
            :style="{ width: upd.progress.value + '%' }"
          />
        </div>
      </div>

      <div class="px-gutter-lg pb-gutter-md">
        <p
          class="font-label text-label-md"
          :class="upd.status.value === 'error' ? 'text-light-error' : 'text-light-on-surface-variant'"
        >
          {{ statusText }}
        </p>
        <p
          v-if="upd.info.value?.notes"
          class="font-mono text-mono-sm text-light-on-surface-variant mt-2 whitespace-pre-wrap max-h-32 overflow-y-auto"
        >
          {{ upd.info.value.notes }}
        </p>
      </div>
    </section>

    <!-- ── 运行环境 ── -->
    <section
      aria-label="运行环境"
      class="rounded-xl bg-light-surface shadow-[0_14px_34px_-10px_rgba(15,23,42,0.07)]
             px-gutter-lg py-gutter-md flex flex-col"
    >
      <h2 class="font-title text-title-md text-light-on-surface mb-gutter-sm">运行环境</h2>

      <div
        v-for="row in [
          { k: '快照数', v: snapshots.toLocaleString() },
          { k: '仓库占用', v: repoSize },
          { k: '仓库位置', v: repo?.path || repoError || '—', mono: true },
          { k: '仓库加密', v: 'XChaCha20-Poly1305 · DPAPI 密钥' },
          { k: 'VSS 提权助手', v: helper ? '运行中' : '未启动' },
          { k: '自动快照策略', v: policyCount ? policyCount + ' 条' : '未配置' }
        ]"
        :key="row.k"
        class="flex items-start justify-between gap-gutter-lg py-2.5
               border-t border-light-outline-variant/40 first:border-t-0"
      >
        <span class="font-label text-label-md text-light-on-surface-variant shrink-0">{{ row.k }}</span>
        <span
          class="text-right break-all"
          :class="row.mono ? 'font-mono text-mono-sm text-light-on-surface' : 'font-body text-body-md text-light-on-surface'"
        >{{ row.v }}</span>
      </div>
    </section>

    <!-- ── 性能与压缩 ── -->
    <section
      aria-label="性能与压缩"
      class="rounded-xl bg-light-surface shadow-[0_14px_34px_-10px_rgba(15,23,42,0.07)]
             px-gutter-lg py-gutter-md flex flex-col"
    >
      <div class="flex items-start justify-between gap-gutter-md mb-gutter-sm">
        <div class="min-w-0">
          <h2 class="font-title text-title-md text-light-on-surface">性能与压缩</h2>
          <p class="font-label text-label-md text-light-on-surface-variant">
            依据这台电脑的实测性能选择压缩级别、并行度与打包大小
          </p>
        </div>

        <!-- 智能 / 手动 开关 -->
        <button
          type="button"
          role="switch"
          :aria-checked="tuneDraft.mode === 'auto'"
          :disabled="!tuning || tuneBusy"
          class="shrink-0 inline-flex items-center gap-2 pl-3 pr-1 py-1 rounded-full
                 font-label text-label-md transition-colors duration-state-change
                 disabled:opacity-60"
          :class="tuneDraft.mode === 'auto'
            ? 'bg-light-primary text-light-on-primary'
            : 'bg-light-surface-container text-light-on-surface'"
          @click="toggleSmart"
        >
          <span>智能模式</span>
          <span
            class="w-8 h-5 rounded-full relative transition-colors"
            :class="tuneDraft.mode === 'auto' ? 'bg-white/30' : 'bg-light-outline-variant/60'"
          >
            <span
              class="absolute top-0.5 w-4 h-4 rounded-full bg-white shadow transition-all"
              :class="tuneDraft.mode === 'auto' ? 'left-3.5' : 'left-0.5'"
            />
          </span>
        </button>
      </div>

      <template v-if="tuning">
        <div
          v-for="row in hwRows"
          :key="row.k"
          class="flex items-start justify-between gap-gutter-lg py-2 border-t border-light-outline-variant/40 first:border-t-0"
        >
          <span class="font-label text-label-md text-light-on-surface-variant shrink-0">{{ row.k }}</span>
          <span class="font-body text-body-md text-light-on-surface text-right break-all">{{ row.v }}</span>
        </div>

        <!-- 生效参数 -->
        <div class="mt-gutter-sm rounded-lg bg-light-surface-container-low px-gutter-md py-gutter-sm flex flex-col gap-1">
          <div class="font-label text-label-md text-light-on-surface">
            <template v-if="tuning.mode === 'auto'">智能档位 · {{ tuning.hardware.tier_label }}</template>
            <template v-else>手动参数</template>
          </div>
          <div class="font-mono text-mono-sm text-light-on-surface-variant break-all">
            {{ tuning.effective.reason }}
          </div>
          <div class="font-label text-label-md text-light-on-surface-variant">
            zstd {{ tuning.effective.zstd_level }} · {{ tuning.effective.threads }} 线程 · pack {{ tuning.effective.pack_mib }} MiB
          </div>
        </div>

        <!-- 手动调节 -->
        <div v-if="tuneDraft.mode === 'manual'" class="mt-gutter-md flex flex-col gap-gutter-sm">
          <div class="flex items-center justify-between gap-gutter-md">
            <span class="font-label text-label-md text-light-on-surface-variant">压缩级别（zstd，1 最快 / 6 最小）</span>
            <div class="flex items-center gap-gutter-sm">
              <input
                v-model.number="tuneDraft.zstd_level"
                type="range" min="1" max="6" step="1"
                class="w-40 accent-light-primary"
              />
              <span class="font-mono text-mono-sm w-6 text-right">{{ tuneDraft.zstd_level }}</span>
            </div>
          </div>
          <div class="flex items-center justify-between gap-gutter-md">
            <span class="font-label text-label-md text-light-on-surface-variant">并行线程（重启后生效）</span>
            <div class="flex items-center gap-gutter-sm">
              <input
                v-model.number="tuneDraft.threads"
                type="range" min="1" :max="tuning.hardware.logical_cores" step="1"
                class="w-40 accent-light-primary"
              />
              <span class="font-mono text-mono-sm w-6 text-right">{{ tuneDraft.threads }}</span>
            </div>
          </div>
          <div class="flex items-center justify-between gap-gutter-md">
            <span class="font-label text-label-md text-light-on-surface-variant">pack 打包大小</span>
            <div class="flex items-center gap-2">
              <button
                v-for="m in [4, 8, 16, 32]"
                :key="m"
                type="button"
                class="px-3 py-1 rounded-full font-label text-label-md transition-colors"
                :class="tuneDraft.pack_mib === m
                  ? 'bg-light-primary text-light-on-primary'
                  : 'bg-light-surface-container text-light-on-surface hover:brightness-95'"
                @click="tuneDraft.pack_mib = m"
              >{{ m }} MiB</button>
            </div>
          </div>
          <div class="self-end">
            <button
              type="button"
              :disabled="tuneBusy"
              class="px-gutter-lg py-gutter-sm rounded-full bg-light-primary text-light-on-primary
                     font-label text-label-md disabled:opacity-60"
              @click="applyTuning()"
            >应用</button>
          </div>
        </div>

        <p v-if="tuneMsg" class="mt-gutter-sm font-label text-label-md text-light-on-surface-variant self-end">
          {{ tuneMsg }}
        </p>

        <p class="mt-gutter-sm font-label text-label-md text-light-on-surface-variant text-balance">
          分块大小、哈希与加密属于存储格式，不随硬件调整；显卡不参与分块/哈希/压缩/加密管线，只做展示。
        </p>
      </template>

      <p v-else class="font-label text-label-md text-light-on-surface-variant">当前版本不支持调参。</p>
    </section>

    <!-- ── 备份范围 ── -->
    <section
      aria-label="备份范围"
      class="rounded-xl bg-light-surface shadow-[0_14px_34px_-10px_rgba(15,23,42,0.07)]
             px-gutter-lg py-gutter-md flex flex-col gap-gutter-sm"
    >
      <div>
        <h2 class="font-title text-title-md text-light-on-surface">备份范围</h2>
        <p class="font-label text-label-md text-light-on-surface-variant">
          决定哪些目录进入快照。留空表示整个卷。
        </p>
      </div>

      <!-- include -->
      <div class="flex flex-col gap-1">
        <span class="font-label text-label-md text-light-on-surface-variant">只备份这些目录</span>
        <div
          v-for="p in scope.include"
          :key="p"
          class="flex items-center justify-between gap-gutter-md px-gutter-md py-1.5 rounded-lg
                 bg-light-surface-container-low"
        >
          <span class="font-mono text-mono-sm text-light-on-surface break-all">{{ p }}</span>
          <div class="flex items-center gap-2 shrink-0">
            <span
              v-if="scope.missing.includes(p)"
              class="font-label text-label-sm px-2 py-0.5 rounded-full bg-warning-container text-on-warning-container"
            >不存在</span>
            <button
              type="button"
              class="w-6 h-6 rounded-full hover:bg-light-error-container flex items-center justify-center"
              aria-label="移除"
              @click="removeInclude(p)"
            >
              <span class="material-symbols-outlined text-body-sm text-light-error" aria-hidden="true">close</span>
            </button>
          </div>
        </div>
        <p v-if="!scope.include.length" class="font-label text-label-md text-light-on-surface-variant">
          未设置 — 备份整个卷
        </p>
        <div class="flex items-center gap-2">
          <input
            v-model="newInclude"
            type="text"
            placeholder="输入路径，或点「选择」"
            class="flex-1 min-w-0 px-3 py-1.5 rounded-lg bg-light-surface-container-low
                   border border-light-outline-variant/50 font-mono text-mono-sm
                   text-light-on-surface placeholder:text-light-on-surface-variant/60
                   focus:outline-none focus:border-light-primary"
            @keyup.enter="addInclude"
          />
          <button
            type="button"
            class="px-gutter-md py-1.5 rounded-full bg-light-surface-container
                   font-label text-label-sm text-light-on-surface hover:brightness-95"
            @click="addInclude"
          >选择</button>
        </div>
      </div>

      <!-- exclude -->
      <div class="flex flex-col gap-1 mt-gutter-xs">
        <span class="font-label text-label-md text-light-on-surface-variant">
          跳过这些（写文件夹名可匹配任意层级）
        </span>
        <div class="flex flex-wrap gap-1.5">
          <span
            v-for="p in scope.exclude"
            :key="p"
            class="inline-flex items-center gap-1 px-2 py-0.5 rounded-full
                   bg-light-surface-container text-light-on-surface font-mono text-mono-sm"
          >
            {{ p }}
            <button
              type="button"
              class="hover:text-light-error"
              aria-label="移除"
              @click="removeExclude(p)"
            >
              <span class="material-symbols-outlined text-[14px]" aria-hidden="true">close</span>
            </button>
          </span>
        </div>
        <div class="flex items-center gap-2">
          <input
            v-model="newExclude"
            type="text"
            placeholder="例如 node_modules 或 D:\Work\cache"
            class="flex-1 min-w-0 px-3 py-1.5 rounded-lg bg-light-surface-container-low
                   border border-light-outline-variant/50 font-mono text-mono-sm
                   text-light-on-surface placeholder:text-light-on-surface-variant/60
                   focus:outline-none focus:border-light-primary"
            @keyup.enter="addExclude"
          />
          <button
            type="button"
            class="px-gutter-md py-1.5 rounded-full bg-light-surface-container
                   font-label text-label-sm text-light-on-surface hover:brightness-95"
            @click="addExclude"
          >添加</button>
        </div>
      </div>

      <p v-if="scopeMsg" class="font-label text-label-md text-light-on-surface-variant">
        {{ scopeMsg }}
      </p>
    </section>

    <!-- ── 密钥轮换 ── -->
    <section
      aria-label="密钥轮换"
      class="rounded-xl bg-light-surface shadow-[0_14px_34px_-10px_rgba(15,23,42,0.07)]
             px-gutter-lg py-gutter-md flex flex-col gap-gutter-sm"
    >
      <div class="flex items-start justify-between gap-gutter-md">
        <div class="min-w-0">
          <h2 class="font-title text-title-md text-light-on-surface">密钥轮换</h2>
          <p class="font-label text-label-md text-light-on-surface-variant">
            用一把新密钥重新加密整个仓库。旧密钥随之作废。
          </p>
        </div>
        <button
          type="button"
          :disabled="rekeyBusy"
          class="shrink-0 inline-flex items-center gap-2 px-gutter-lg py-gutter-sm rounded-full
                 bg-light-surface-container text-light-on-surface font-label text-label-md
                 hover:brightness-95 transition-colors disabled:opacity-60"
          @click="doRekey"
        >
          <span
            class="material-symbols-outlined text-body-md"
            :class="rekeyBusy ? 'animate-spin' : ''"
            aria-hidden="true"
          >{{ rekeyBusy ? 'progress_activity' : 'key' }}</span>
          <span>{{ rekeyBusy ? '轮换中…' : '轮换密钥' }}</span>
        </button>
      </div>
      <p v-if="rekeyMsg" class="font-label text-label-md text-light-on-surface-variant">
        {{ rekeyMsg }}
      </p>
      <p class="font-label text-label-md text-light-on-surface-variant text-balance">
        新密钥同样由 DPAPI 绑定当前用户。轮换后仍需随仓库一起带走
        <span class="font-mono">key.dpapi</span>。
      </p>
    </section>

    <!-- ── 说明 ── -->
    <section
      aria-label="说明"
      class="rounded-xl bg-light-surface-container-low px-gutter-lg py-gutter-md"
    >
      <p class="font-label text-label-md text-light-on-surface-variant text-balance">
        仓库密钥由 Windows DPAPI 绑定到当前用户。迁移到另一台机器时，
        需要一并带走仓库目录下的 <span class="font-mono">key.dpapi</span>，否则历史快照无法解密。
      </p>
    </section>
  </div>
</template>
