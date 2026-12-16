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

const { getRepoConfig, helperStatus, getPolicies, fmt } = useBackend()
const upd = useUpdater()

const repo = ref(null)
const helper = ref(false)
const policyCount = ref(0)
const version = ref('0.1.0')

onMounted(async () => {
  try {
    repo.value = await getRepoConfig()
  } catch { /* older backend */ }
  try {
    helper.value = await helperStatus()
  } catch { /* ignore */ }
  try {
    policyCount.value = (await getPolicies())?.length ?? 0
  } catch { /* ignore */ }
  if (upd.status.value === 'idle') upd.check()
})

const snapshots = computed(() => props.backend?.snapshots?.length ?? 0)
const repoSize = computed(() => fmt(props.backend?.physicalBytes ?? 0))

const statusText = computed(() => {
  switch (upd.status.value) {
    case 'checking': return '正在检查…'
    case 'latest': return '已是最新版本'
    case 'available': return `有新版本 ${upd.info.value?.version ?? ''}`
    case 'downloading': return `正在下载 ${upd.progress.value}%`
    case 'ready': return '下载完成，重启即可安装'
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
          { k: '仓库位置', v: repo?.path || '—', mono: true },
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
