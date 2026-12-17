<script setup>
import { ref, computed, onMounted } from 'vue'
import { useBackend } from '../composables/useBackend'
import Dropdown from '../components/Dropdown.vue'

const props = defineProps({ backend: { type: Object, required: true } })
const emit = defineEmits(['refresh'])

const {
  listImages, createSystemImage, verifyImage, restoreImage, deleteImage,
  pickFolder, vhdSupported, buildBootableVhd, saveFileDialog, relaunchElevated,
  createBlockImage, listBlockImages, verifyBlockImage, deleteBlockImage,
  bareMetalTargets, restoreBareMetal,
  getRemoteConfig, setRemoteConfig, testRemoteTarget, pushToRemote, pullFromRemote,
  fmt, isTauri
} = useBackend()

/* ══ 裸机恢复 ══ */
const bareOpen = ref(false)
const bareImage = ref(null)
const bareTargets = ref([])
const bareDisk = ref(null)
const bareForce = ref(false)
const bareBusy = ref(false)
const bareMsg = ref('')

async function openBareMetal(b) {
  bareImage.value = b
  bareDisk.value = null
  bareForce.value = false
  bareMsg.value = ''
  bareOpen.value = true
  try {
    bareTargets.value = (await bareMetalTargets()) || []
  } catch (e) {
    bareTargets.value = []
    bareMsg.value = '读取磁盘列表失败：' + (e?.message || e)
  }
}

async function runBareMetal() {
  if (!bareImage.value || bareDisk.value === null || bareBusy.value) return
  const ok = window.confirm(
    '这会覆盖物理磁盘的现有内容，且不可撤销。\n\n' +
    '确认要对磁盘 ' + bareDisk.value + ' 执行写入？'
  )
  if (!ok) return
  bareBusy.value = true
  bareMsg.value = '正在写入…'
  try {
    bareMsg.value = await restoreBareMetal(bareImage.value.id, bareDisk.value, 'GPT', bareForce.value)
  } catch (e) {
    bareMsg.value = '失败：' + (e?.message || e)
  } finally {
    bareBusy.value = false
  }
}

/* ══ sector-level block images ══ */
const blockImages = ref([])
const blockBusy = ref('')
const blockMsg = ref('')
const blockProgress = ref({ done: 0, total: 0 })

/** Five rows per page, per the design brief. */
const BLOCK_PAGE = 5
const blockPage = ref(0)
const blockPageCount = computed(() =>
  Math.max(1, Math.ceil(blockImages.value.length / BLOCK_PAGE))
)
const blockPageRows = computed(() => {
  const start = blockPage.value * BLOCK_PAGE
  return blockImages.value.slice(start, start + BLOCK_PAGE)
})

function blockPrev() {
  blockPage.value = Math.max(0, blockPage.value - 1)
}
function blockNext() {
  blockPage.value = Math.min(blockPageCount.value - 1, blockPage.value + 1)
}

/** Total bytes stored by every block image, for the summary line. */
const blockTotals = computed(() => {
  const rows = blockImages.value
  return {
    count: rows.length,
    capacity: rows.reduce((a, b) => a + (b.total_bytes || 0), 0),
    stored: rows.reduce((a, b) => a + (b.stored_blocks || 0), 0),
    holes: rows.reduce((a, b) => a + (b.zero_blocks || 0), 0)
  }
})

async function loadBlocks() {
  try {
    blockImages.value = await listBlockImages()
    if (blockPage.value >= blockPageCount.value) {
      blockPage.value = Math.max(0, blockPageCount.value - 1)
    }
  } catch (e) { console.warn(e) }
}

async function captureVolume() {
  const vol = (props.backend.machine?.volumes || []).find(v => v.is_fixed)
  if (!vol) { blockMsg.value = '没有可镜像的卷'; return }
  blockBusy.value = vol.letter
  blockMsg.value = ''
  blockProgress.value = { done: 0, total: 0 }
  try {
    if (isTauri) {
      const { listen } = await import('@tauri-apps/api/event')
      const off = await listen('block://progress', (e) => {
        blockProgress.value = { done: e.payload?.done || 0, total: e.payload?.total || 0 }
      })
      try {
        await createBlockImage(vol.letter, `${vol.letter}: 扇区镜像`)
      } finally { off() }
    } else {
      await createBlockImage(vol.letter, `${vol.letter}: 扇区镜像`)
    }
    blockMsg.value = '块级镜像完成：包含 NTFS 元数据、引导扇区与未分配空间'
    await loadBlocks()
  } catch (e) {
    blockMsg.value = '镜像失败：' + (e?.message || e)
  } finally {
    blockBusy.value = ''
  }
}

async function checkBlock(img) {
  blockBusy.value = img.id
  blockMsg.value = ''
  try {
    const r = await verifyBlockImage(img.id)
    blockMsg.value = r.ok
      ? `校验通过：${r.checked.toLocaleString()} 个块全部正确`
      : `发现 ${r.problems.length} 个问题：${r.problems.slice(0, 3).join('; ')}`
  } catch (e) {
    blockMsg.value = '校验失败：' + (e?.message || e)
  } finally { blockBusy.value = '' }
}

async function removeBlock(img) {
  if (!window.confirm(`删除块级镜像「${img.label}」？数据块在垃圾回收后释放。`)) return
  try {
    await deleteBlockImage(img.id)
    await loadBlocks()
  } catch (e) { blockMsg.value = '删除失败：' + (e?.message || e) }
}

/* ══ remote target ══ */
/** What the repository can be mirrored to. */
const REMOTE_KINDS = [
  { value: 'none', label: '不启用', icon: 'block', hint: '只保留本地仓库，不做异地副本' },
  { value: 's3', label: '对象存储', icon: 'cloud', hint: 'S3 协议：AWS S3 / MinIO / R2 / Backblaze B2' },
  { value: 'sftp', label: 'SFTP', icon: 'dns', hint: '任意 SSH 服务器，使用系统自带 OpenSSH' }
]

const remote = ref(null)
const remoteBusy = ref('')
const remoteMsg = ref('')
const remoteForm = ref({
  kind: 'none', endpoint: '', bucket: '', region: 'us-east-1',
  access_key: '', secret_key: '', prefix: 'chronos',
  host: '', user: '', port: 22, remote_path: '/backup/chronos', identity_file: ''
})

async function loadRemote() {
  try {
    const r = await getRemoteConfig()
    remote.value = r
    remoteForm.value = { ...remoteForm.value, ...r, secret_key: '' }
  } catch (e) { console.warn(e) }
}

async function saveRemote() {
  remoteBusy.value = 'save'
  remoteMsg.value = ''
  try {
    remote.value = await setRemoteConfig(remoteForm.value)
    remoteMsg.value = '远程目标已保存（密钥用 DPAPI 加密存储）'
  } catch (e) {
    remoteMsg.value = '保存失败：' + (e?.message || e)
  } finally { remoteBusy.value = '' }
}

async function testRemote() {
  remoteBusy.value = 'test'
  remoteMsg.value = ''
  try {
    remoteMsg.value = await testRemoteTarget()
  } catch (e) {
    remoteMsg.value = '连接失败：' + (e?.message || e)
  } finally { remoteBusy.value = '' }
}

async function pushRemote() {
  remoteBusy.value = 'push'
  remoteMsg.value = ''
  try {
    remoteMsg.value = await pushToRemote()
    await loadRemote()
  } catch (e) {
    remoteMsg.value = '同步失败：' + (e?.message || e)
  } finally { remoteBusy.value = '' }
}

/**
 * Disaster recovery: pull the whole repository back from the remote target.
 * Used on a fresh machine where the local repository no longer exists.
 */
async function pullRemote() {
  const dest = await pickFolder('')
  if (!dest) return
  remoteBusy.value = 'pull'
  remoteMsg.value = ''
  try {
    remoteMsg.value = await pullFromRemote(dest)
  } catch (e) {
    remoteMsg.value = '下载失败：' + (e?.message || e)
  } finally { remoteBusy.value = '' }
}

const elevated = computed(() => props.backend.machine?.elevated ?? false)

async function askElevate() {
  try {
    await relaunchElevated()
    if (isTauri) {
      const m = await import('@tauri-apps/api/window')
      await m.getCurrentWindow().close()
    }
  } catch (e) {
    status.value = '提权失败：' + (e?.message || e)
  }
}

const images = ref([])
const busy = ref('')
const status = ref('')
const progress = ref({ stage: '', done: 0, total: 0 })

const activePart = ref('ntfs')
const partDetail = ref('')

// restore target chosen by the user; empty = let the app default it
const restoreDest = ref('')
const pickTarget = ref(null)   // which image row opened the picker

// ── bootable VHDX ──
const vhdOk = ref(false)
const vhdBusy = ref('')
const vhdSteps = ref([])
const vhdStage = ref('')
const vhdResult = ref(null)

onMounted(async () => {
  try {
    vhdOk.value = await vhdSupported()
  } catch {
    vhdOk.value = false
  }
  loadBlocks()
  loadRemote()
})

async function buildVhd(man) {
  const out = await saveFileDialog(`${man.id}.vhdx`)
  if (!out) return
  vhdBusy.value = man.id
  vhdSteps.value = []
  vhdResult.value = null
  vhdStage.value = '准备中…'

  if (isTauri) {
    const { listen } = await import('@tauri-apps/api/event')
    const off = await listen('vhd://progress', (e) => {
      vhdStage.value = e.payload?.stage || ''
    })
    try {
      const r = await buildBootableVhd(man.id, out)
      vhdResult.value = r
      vhdSteps.value = r.steps || []
      vhdStage.value = r.boot_repaired ? '完成 · 引导已修复' : '完成 · 引导未修复'
    } catch (e) {
      vhdStage.value = '失败：' + (e?.message || e)
    } finally {
      off()
    }
  } else {
    for (const st of ['创建 VHDX', '挂载', '写入分区', '应用文件', '修复引导', '卸载']) {
      await new Promise((r) => setTimeout(r, 380))
      vhdStage.value = st
      vhdSteps.value = [...vhdSteps.value, st]
    }
    vhdResult.value = { vhd_path: out, files_written: 1284, boot_repaired: true }
    vhdStage.value = '完成（预览模式）'
  }
  vhdBusy.value = ''
}

const latest = computed(() => images.value[0] || null)

/**
 * Partition strip for the newest image.
 *
 * Returns an empty list when there is no image — the prototype drew a
 * plausible-looking EFI/MSR/NTFS/WinRE bar even with nothing captured, which
 * reads as "you already have an image". An empty state is the honest answer.
 */
const parts = computed(() => {
  const man = latest.value
  if (!man) return []
  const out = []
  for (const v of man.volumes || []) {
    out.push({ id: 'vol-' + v.letter, label: `${v.filesystem || 'NTFS'} ${v.letter}:`, w: 60 })
  }
  if (man.partition_style === 'GPT') {
    out.unshift({ id: 'efi', label: 'EFI', w: 8 })
  }
  if (!out.length) {
    out.push({ id: 'ntfs', label: 'NTFS', w: 76 })
  }
  return out
})

onMounted(load)

async function load() {
  try {
    images.value = await listImages()
  } catch (e) {
    console.warn('[chronos] images unavailable', e)
  }
}

async function createImage() {
  if (busy.value) return
  busy.value = 'create'
  status.value = '正在创建 GPT/UEFI 全盘镜像…'
  progress.value = { stage: '准备', done: 0, total: 4 }

  if (isTauri) {
    const { listen } = await import('@tauri-apps/api/event')
    const off = await listen('image://progress', (e) => {
      progress.value = e.payload
    })
    try {
      const job = await createSystemImage('系统镜像')
      await load()
      status.value = `镜像 ${job.id} 完成 · ${job.volumes} 个卷 · ${fmt(job.compressed_bytes)}`
    } catch (e) {
      status.value = '镜像创建失败：' + (e?.message || e)
    } finally {
      off()
    }
  } else {
    // browser preview: simulate the stages so the UI can be reviewed
    for (const [i, st] of ['读取磁盘几何', '备份 MBR / GPT', '建立 VSS 卷影', '镜像卷 C:'].entries()) {
      await new Promise((r) => setTimeout(r, 420))
      progress.value = { stage: st, done: i + 1, total: 4 }
    }
    status.value = '镜像完成（预览模式）'
    await load()
  }
  busy.value = ''
}

async function verify(man) {
  busy.value = man.id
  status.value = '正在校验镜像…'
  try {
    const res = await verifyImage(man.id)
    status.value = res.ok ? '镜像校验通过 · MBR/GPT 与所有卷完整' : '发现问题：' + res.errors.join('；')
  } catch (e) {
    status.value = '校验失败：' + (e?.message || e)
  } finally {
    busy.value = ''
  }
}

async function chooseDest(man) {
  pickTarget.value = man.id
  const chosen = await pickFolder(restoreDest.value || `C:\\SnapstrataRestore\\${man.id}`)
  if (chosen) {
    restoreDest.value = chosen
    status.value = '还原位置：' + chosen
  }
  pickTarget.value = null
}

async function remove(man) {
  busy.value = man.id
  status.value = '正在删除镜像 ' + man.id + '…'
  try {
    images.value = await deleteImage(man.id)
    status.value = `已删除镜像 ${man.id}（数据块在垃圾回收中释放）`
  } catch (e) {
    status.value = '删除失败：' + (e?.message || e)
  } finally {
    busy.value = ''
  }
}

async function restore(man) {
  // Never write without an explicit destination: defaulting to a hidden
  // folder under C:\ is how people lose track of where their data went.
  if (!restoreDest.value) {
    status.value = '请先选择还原位置'
    await chooseDest(man)
    return
  }
  busy.value = man.id
  const vol = man.volumes?.[0]?.letter || 'C'
  status.value = `正在还原卷 ${vol}: 到 ${restoreDest.value}…`
  try {
    const msg = await restoreImage(man.id, vol, restoreDest.value)
    status.value = msg
  } catch (e) {
    status.value = '还原失败：' + (e?.message || e)
  } finally {
    busy.value = ''
  }
}

function selectPart(p) {
  activePart.value = p.id
  const man = latest.value
  if (!man) {
    partDetail.value = ''
    return
  }
  const v = man.volumes?.find((x) => 'vol-' + x.letter === p.id)
  partDetail.value = v
    ? `${v.label || '本地磁盘'} · ${fmt(v.used_bytes)} / ${fmt(v.total_bytes)}${v.encrypted ? ' · 卷加密' : ''}`
    : `${p.label} · 扇区镜像已完成`
}

function fmtDate(iso) {
  const d = new Date(iso)
  return isNaN(d) ? iso : d.toLocaleString('zh-CN')
}
</script>

<template>
  <div class="min-w-0 px-gutter-xl pt-gutter-md pb-gutter-xl flex flex-col gap-gutter-lg">
    <!-- header -->
    <header class="flex items-center justify-between gap-gutter-md">
      <div>
        <h1 class="font-headline text-headline-lg text-light-on-surface">系统镜像与启动盘</h1>
        <p class="font-body text-body-md text-light-on-surface-variant">
          捕获分区表与各卷文件；可生成可启动 VHDX 用于 Hyper-V 彩排
        </p>
      </div>
      <button
        type="button"
        class="inline-flex items-center gap-gutter-sm px-gutter-lg py-gutter-sm rounded-full
               bg-gradient-to-r from-light-primary to-light-primary-container text-light-on-primary
               shadow-[0_12px_24px_-6px_rgba(0,55,176,0.4)] hover:opacity-95
               transition-opacity duration-state-change disabled:opacity-60"
        :disabled="busy === 'create'"
        @click="createImage"
      >
        <span class="material-symbols-outlined text-title-md" aria-hidden="true">disc_full</span>
        <span class="font-label text-label-lg">{{ busy === 'create' ? '正在创建…' : '新建全盘系统镜像' }}</span>
      </button>
    </header>

    <!-- needs admin -->
    <div
      v-if="!elevated"
      class="rounded-xl px-gutter-md py-gutter-sm flex items-center gap-gutter-sm
             bg-warning-container text-on-warning-container"
    >
      <span class="material-symbols-outlined text-title-md" aria-hidden="true">admin_panel_settings</span>
      <span class="font-label text-label-md">创建系统镜像需要管理员权限</span>
      <button
        type="button"
        class="ml-auto px-gutter-md py-1 rounded-full bg-light-surface font-label text-label-md
               hover:brightness-95 transition-all duration-state-change"
        @click="askElevate"
      >
        立即提权
      </button>
    </div>

    <!-- live progress -->
    <div v-if="busy === 'create'" class="rounded-xl px-gutter-md py-gutter-sm bg-light-secondary-container flex items-center gap-gutter-sm">
      <span class="material-symbols-outlined text-title-md text-light-primary animate-spin" aria-hidden="true">progress_activity</span>
      <span class="font-label text-label-md text-light-on-secondary-container">{{ progress.stage }}</span>
      <div class="flex-1 h-1.5 rounded-full bg-light-surface/60 overflow-hidden">
        <div class="h-full bg-light-primary transition-all duration-surface-enter"
             :style="{ width: `${progress.total ? (progress.done / progress.total) * 100 : 0}%` }"></div>
      </div>
    </div>

    <!-- cobalt hero -->
    <section
      aria-label="最新裸机系统镜像"
      class="rounded-xl p-gutter-lg bg-gradient-to-br from-light-primary via-light-primary-container
             to-light-secondary text-light-on-primary
             shadow-[0_20px_40px_-10px_rgba(0,55,176,0.45)]
             flex flex-col gap-gutter-md"
    >
      <div class="flex items-start justify-between gap-gutter-md">
        <div class="flex items-center gap-gutter-md">
          <span class="w-10 h-10 rounded-DEFAULT bg-light-surface/15 backdrop-blur-md flex items-center justify-center">
            <span class="material-symbols-outlined text-title-lg" aria-hidden="true">memory</span>
          </span>
          <div>
            <span class="font-label text-label-md text-light-on-primary/80">
              最新完整系统镜像 · {{ latest?.partition_style || 'GPT' }} / UEFI
            </span>
            <h2 class="font-headline text-headline-md text-light-on-primary tabular-nums">
              {{ latest ? `#${latest.id} · ${fmt(latest.logical_bytes)}` : '尚无镜像' }}
            </h2>
          </div>
        </div>
        <span class="font-label text-label-md bg-light-surface/15 backdrop-blur-md px-gutter-md py-gutter-xs rounded-full">
          {{ latest ? 'MBR/GPT 已捕获' : '等待创建' }}
        </span>
      </div>

      <!-- partition bar -->
      <div class="flex flex-col gap-gutter-sm">
        <div class="flex items-center justify-between gap-gutter-md">
          <span class="font-label text-label-md text-light-on-primary/80 shrink-0">
            {{ parts.length ? '点击分区查看扇区镜像状态' : '尚无镜像 · 点击右上角「新建全盘系统镜像」开始' }}
          </span>
          <span class="font-mono text-mono-md text-light-on-primary tabular-nums truncate">{{ partDetail }}</span>
        </div>
        <div
          v-if="parts.length"
          class="flex h-9 gap-1 rounded-lg overflow-hidden bg-light-on-primary/10 p-1"
        >
          <button
            v-for="p in parts"
            :key="p.id"
            type="button"
            class="rounded-md transition-all duration-state-change font-label text-label-sm px-3 whitespace-nowrap"
            :class="
              activePart === p.id
                ? 'bg-light-on-primary text-light-primary'
                : 'bg-light-on-primary/20 text-light-on-primary hover:bg-light-on-primary/30'
            "
            :style="{ flex: p.w + ' 1 0%', minWidth: '56px' }"
            @click="selectPart(p)"
          >
            {{ p.label }}
          </button>
        </div>
      </div>
    </section>

    <!-- history -->
    <section
      aria-label="历史系统镜像归档"
      class="bg-light-surface rounded-xl p-gutter-lg
             shadow-[0_14px_34px_-10px_rgba(15,23,42,0.06)]
             flex flex-col gap-gutter-md"
    >
      <div class="flex items-center justify-between">
        <h2 class="font-title text-title-lg text-light-on-surface">系统镜像时间点</h2>
        <span class="font-label text-label-md text-light-on-surface-variant">
          文件级还原到指定目录；不写分区表
        </span>
      </div>

      <!-- restore destination -->
      <div class="rounded-lg px-gutter-md py-gutter-sm bg-light-surface-container-low
                  flex items-center gap-gutter-sm">
        <span class="material-symbols-outlined text-title-md text-light-on-surface-variant" aria-hidden="true">folder_open</span>
        <span class="font-label text-label-md text-light-on-surface-variant shrink-0">还原到</span>
        <span class="font-mono text-mono-sm text-light-on-surface truncate flex-1">
          {{ restoreDest || '尚未选择（点任意镜像的「选择位置」）' }}
        </span>
        <button
          type="button"
          class="px-gutter-sm py-1 rounded-full bg-light-surface text-light-on-surface-variant
                 hover:bg-light-secondary-container transition-colors duration-state-change shrink-0"
          @click="chooseDest(images[0])"
        >
          <span class="font-label text-label-sm">更改</span>
        </button>
      </div>

      <div class="flex flex-col gap-gutter-sm">
        <div
          v-for="(img, i) in images"
          :key="img.id"
          class="p-gutter-md rounded-lg bg-light-surface
                 shadow-[0_8px_20px_-6px_rgba(15,23,42,0.05)]
                 flex items-center justify-between gap-gutter-md"
        >
          <div class="flex items-center gap-gutter-md min-w-0">
            <span class="w-9 h-9 rounded-DEFAULT flex items-center justify-center shrink-0"
                  :class="i === 0 ? 'bg-light-secondary-container text-light-primary' : 'bg-success-container text-on-success-container'">
              <span class="material-symbols-outlined text-title-md" aria-hidden="true">
                {{ i === 0 ? 'laptop_windows' : 'verified' }}
              </span>
            </span>
            <div class="min-w-0">
              <div class="font-title text-title-md text-light-on-surface truncate">
                {{ img.label }} · {{ img.partition_style }}
              </div>
              <div class="font-mono text-mono-md text-light-on-surface-variant tabular-nums truncate">
                {{ fmtDate(img.created_at) }} · 压缩后 {{ fmt(img.compressed_bytes) }}
              </div>
            </div>
          </div>
          <div class="flex items-center gap-gutter-xs shrink-0">
            <span
              class="font-label text-label-md px-gutter-md py-gutter-xs rounded-full"
              :class="img.has_boot_sector
                ? 'text-light-primary bg-light-secondary-container'
                : 'text-light-on-surface-variant bg-light-surface-container'"
              :title="img.has_boot_sector ? '已捕获 MBR/GPT，可生成可启动 VHDX；不写物理分区表' : '仅文件级还原'"
            >
              {{ img.has_boot_sector ? '可生成可启动 VHDX' : '仅文件级' }}
            </span>
            <button
              type="button"
              class="px-gutter-sm py-gutter-xs rounded-full bg-light-secondary-container
                     text-light-on-secondary-container hover:bg-light-primary hover:text-light-on-primary
                     transition-colors duration-state-change disabled:opacity-50"
              :disabled="busy === img.id"
              @click="verify(img)"
            >
              <span class="font-label text-label-md">校验</span>
            </button>
            <button
              type="button"
              class="px-gutter-sm py-gutter-xs rounded-full bg-light-secondary-container
                     text-light-on-secondary-container hover:bg-light-primary hover:text-light-on-primary
                     transition-colors duration-state-change disabled:opacity-50"
              :disabled="busy === img.id"
              @click="chooseDest(img)"
            >
              <span class="font-label text-label-md">
                {{ pickTarget === img.id ? '选择中…' : '选择位置' }}
              </span>
            </button>
            <button
              type="button"
              class="px-gutter-sm py-gutter-xs rounded-full bg-light-surface-container
                     text-light-on-surface-variant hover:bg-light-primary hover:text-light-on-primary
                     transition-colors duration-state-change disabled:opacity-50"
              :disabled="busy === img.id || !restoreDest"
              @click="restore(img)"
            >
              <span class="font-label text-label-md">还原</span>
            </button>
            <button
              type="button"
              class="px-gutter-sm py-gutter-xs rounded-full bg-light-primary text-light-on-primary
                     shadow-[0_8px_18px_-8px_rgba(0,55,176,0.55)] hover:opacity-95
                     transition-opacity duration-state-change disabled:opacity-40"
              :disabled="vhdBusy === img.id || !vhdOk"
              :title="vhdOk ? '生成可直接在 Hyper-V 启动的虚拟磁盘' : '需要管理员权限'"
              @click="buildVhd(img)"
            >
              <span class="font-label text-label-md">
                {{ vhdBusy === img.id ? '生成中…' : '生成可启动 VHDX' }}
              </span>
            </button>
            <button
              type="button"
              class="w-8 h-8 rounded-full flex items-center justify-center
                     text-light-on-surface-variant hover:bg-light-error-container hover:text-light-error
                     transition-colors duration-state-change disabled:opacity-40"
              :aria-label="`删除镜像 ${img.id}`"
              :disabled="busy === img.id"
              @click="remove(img)"
            >
              <span class="material-symbols-outlined text-body-md" aria-hidden="true">delete</span>
            </button>
          </div>
        </div>

        <div v-if="!images.length" class="text-center py-gutter-xl font-body text-body-md text-light-on-surface-variant">
          还没有系统镜像。点击右上角「新建全盘系统镜像」开始。
        </div>

        <!-- VHDX build progress -->
        <div v-if="vhdBusy || vhdResult" class="rounded-lg p-gutter-md bg-light-surface-container-low flex flex-col gap-gutter-sm">
          <div class="flex items-center gap-gutter-sm">
            <span class="material-symbols-outlined text-title-md"
                  :class="vhdResult ? 'text-success' : 'text-light-primary animate-spin'"
                  aria-hidden="true">{{ vhdResult ? 'check_circle' : 'progress_activity' }}</span>
            <span class="font-label text-label-md text-light-on-surface">{{ vhdStage }}</span>
            <span v-if="vhdResult" class="ml-auto font-mono text-mono-sm text-light-on-surface-variant">
              {{ vhdResult.files_written.toLocaleString() }} 个文件
            </span>
          </div>
          <ol v-if="vhdSteps.length" class="font-mono text-mono-sm text-light-on-surface-variant flex flex-col gap-1 pl-6">
            <li v-for="(st, i) in vhdSteps" :key="i" class="list-decimal">{{ st }}</li>
          </ol>
          <p v-if="vhdResult" class="font-label text-label-sm text-light-on-surface-variant">
            输出：<span class="font-mono">{{ vhdResult.vhd_path }}</span>
          </p>
        </div>
      </div>
    </section>

    <!-- ══ 扇区级块镜像 ══ -->
    <section
      aria-label="扇区级块镜像"
      class="bg-light-surface rounded-xl p-gutter-lg
             shadow-[0_14px_34px_-10px_rgba(15,23,42,0.06)]
             flex flex-col gap-gutter-md"
    >
      <div class="flex items-start justify-between gap-gutter-md">
        <div class="min-w-0">
          <h2 class="font-title text-title-lg text-light-on-surface">扇区级块镜像</h2>
          <p class="font-label text-label-md text-light-on-surface-variant">
            整卷逐扇区抓取，包含 NTFS 元数据、引导扇区与未分配空间。与上面的文件级镜像不同，它可以写回裸盘直接启动。
          </p>
        </div>
        <button
          type="button"
          class="px-gutter-lg py-gutter-sm rounded-full bg-light-primary text-light-on-primary
                 font-label text-label-md hover:opacity-95 shrink-0 disabled:opacity-50"
          :disabled="!!blockBusy || !elevated"
          :title="elevated ? '需要管理员权限读取原始卷' : '需要管理员权限'"
          @click="captureVolume"
        >
          {{ blockBusy ? '镜像中…' : '抓取系统卷' }}
        </button>
      </div>

      <div v-if="blockBusy && blockProgress.total" class="flex items-center gap-gutter-sm">
        <span class="material-symbols-outlined text-title-md text-light-primary animate-spin" aria-hidden="true">progress_activity</span>
        <span class="font-mono text-mono-sm text-light-on-surface-variant tabular-nums">
          {{ blockProgress.done.toLocaleString() }} / {{ blockProgress.total.toLocaleString() }} 块
        </span>
      </div>

      <p v-if="blockMsg" class="font-label text-label-md text-light-primary">{{ blockMsg }}</p>
      <p v-if="!elevated" class="font-label text-label-md text-on-warning-container bg-warning-container
             rounded-DEFAULT px-gutter-md py-gutter-sm">
        读取原始卷需要管理员权限。点击右上角「点击启用 VSS（提权）」启用即可，无需重启应用。
      </p>

      <!-- summary strip -->
      <div
        v-if="blockTotals.count"
        class="grid grid-cols-2 md:grid-cols-4 gap-px overflow-hidden rounded-lg bg-light-outline-variant/40"
      >
        <div
          v-for="cell in [
            { k: '镜像数', v: blockTotals.count.toLocaleString() },
            { k: '总容量', v: fmt(blockTotals.capacity) },
            { k: '实存块', v: blockTotals.stored.toLocaleString() },
            { k: '空洞块', v: blockTotals.holes.toLocaleString() }
          ]"
          :key="cell.k"
          class="bg-light-surface px-gutter-md py-gutter-sm flex flex-col gap-0.5"
        >
          <span class="font-label text-label-sm text-light-on-surface-variant">{{ cell.k }}</span>
          <span class="font-mono text-mono-md text-light-on-surface tabular-nums">{{ cell.v }}</span>
        </div>
      </div>

      <div v-if="blockImages.length" class="flex flex-col gap-gutter-xs">
        <div
          v-for="b in blockPageRows"
          :key="b.id"
          class="group rounded-lg bg-light-surface border border-light-outline-variant/50
                 px-gutter-md py-gutter-sm flex items-center justify-between gap-gutter-md
                 hover:border-light-primary/40 hover:shadow-[0_8px_22px_-12px_rgba(0,55,176,0.35)]
                 transition-all duration-state-change"
        >
          <div class="min-w-0 flex items-center gap-gutter-md">
            <!-- a compact visual: filled vs hollow proportion -->
            <div
              class="w-1.5 self-stretch rounded-full shrink-0"
              :style="{ background: b.via_vss ? '#0037b0' : '#b45309', opacity: 0.75 }"
              :title="b.via_vss ? 'VSS 一致快照' : '直接读取（可能不一致）'"
            />
            <div class="min-w-0">
              <div class="flex items-center gap-gutter-xs">
                <span class="font-title text-title-md text-light-on-surface truncate">{{ b.label }}</span>
                <span
                  class="font-mono text-mono-sm px-2 py-0.5 rounded-full
                         bg-light-surface-container text-light-on-surface-variant"
                >{{ b.volume }}</span>
                <span
                  class="font-label text-label-sm px-2 py-0.5 rounded-full"
                  :class="b.via_vss
                    ? 'bg-success-container text-on-success-container'
                    : 'bg-warning-container text-on-warning-container'"
                >{{ b.via_vss ? 'VSS' : '直读' }}</span>
              </div>
              <div class="font-mono text-mono-sm text-light-on-surface-variant tabular-nums mt-0.5">
                {{ fmt(b.total_bytes) }} 容量
                <span class="text-light-outline">·</span>
                实存 {{ b.stored_blocks.toLocaleString() }} 块
                <span class="text-light-outline">·</span>
                空洞 {{ b.zero_blocks.toLocaleString() }} 块
                <span class="text-light-outline">·</span>
                {{ fmt(b.materialized_bytes) }} 有效数据
              </div>
            </div>
          </div>
          <div class="flex items-center gap-gutter-xs shrink-0">
            <button
              type="button"
              class="px-gutter-md py-1 rounded-full bg-light-surface-container
                     font-label text-label-sm text-light-on-surface
                     hover:bg-light-secondary-container hover:text-light-on-secondary-container
                     transition-colors duration-state-change disabled:opacity-50"
              :disabled="!!blockBusy"
              @click="checkBlock(b)"
            >{{ blockBusy === b.id ? '校验中…' : '校验' }}</button>
            <button
              type="button"
              class="px-gutter-md py-1 rounded-full bg-light-surface-container
                     font-label text-label-sm text-light-on-surface
                     hover:bg-light-error-container hover:text-light-on-error-container
                     transition-colors duration-state-change disabled:opacity-50"
              :disabled="!!blockBusy"
              @click="openBareMetal(b)"
            >裸机恢复</button>
            <button
              type="button"
              class="px-gutter-md py-1 rounded-full bg-transparent text-light-error
                     font-label text-label-sm border border-light-error/25
                     hover:bg-light-error-container hover:text-light-on-error-container
                     transition-colors duration-state-change"
              @click="removeBlock(b)"
            >删除</button>
          </div>
        </div>

        <!-- pager -->
        <div class="flex items-center justify-between pt-gutter-xs">
          <span class="font-label text-label-sm text-light-on-surface-variant tabular-nums">
            第 {{ blockPage + 1 }} / {{ blockPageCount }} 页 · 共 {{ blockTotals.count }} 条
          </span>
          <div class="flex items-center gap-gutter-xs">
            <button
              type="button"
              class="w-8 h-8 rounded-full bg-light-surface-container flex items-center justify-center
                     hover:bg-light-secondary-container transition-colors duration-state-change
                     disabled:opacity-35 disabled:cursor-not-allowed"
              :disabled="blockPage === 0"
              aria-label="上一页"
              @click="blockPrev"
            >
              <span class="material-symbols-outlined text-body-md" aria-hidden="true">chevron_left</span>
            </button>
            <button
              v-for="n in blockPageCount"
              :key="n"
              type="button"
              class="w-8 h-8 rounded-full font-label text-label-sm tabular-nums
                     transition-colors duration-state-change"
              :class="blockPage === n - 1
                ? 'bg-light-primary text-light-on-primary'
                : 'bg-light-surface-container text-light-on-surface-variant hover:bg-light-secondary-container'"
              @click="blockPage = n - 1"
            >{{ n }}</button>
            <button
              type="button"
              class="w-8 h-8 rounded-full bg-light-surface-container flex items-center justify-center
                     hover:bg-light-secondary-container transition-colors duration-state-change
                     disabled:opacity-35 disabled:cursor-not-allowed"
              :disabled="blockPage >= blockPageCount - 1"
              aria-label="下一页"
              @click="blockNext"
            >
              <span class="material-symbols-outlined text-body-md" aria-hidden="true">chevron_right</span>
            </button>
          </div>
        </div>
      </div>
      <p v-else class="font-label text-label-md text-light-on-surface-variant">
        还没有块级镜像。点右上角「抓取系统卷」开始。
      </p>
    </section>

    <!-- ══ 远程目标 ══ -->
    <section
      aria-label="远程目标"
      class="bg-light-surface rounded-xl p-gutter-lg
             shadow-[0_14px_34px_-10px_rgba(15,23,42,0.06)]
             flex flex-col gap-gutter-md"
    >
      <div class="flex items-start justify-between gap-gutter-md">
        <div class="min-w-0">
          <h2 class="font-title text-title-lg text-light-on-surface">远程目标</h2>
          <p class="font-label text-label-md text-light-on-surface-variant">
            把仓库同步到另一台机器或对象存储，避免本机磁盘损坏时备份一起丢失。
          </p>
        </div>
        <div class="flex gap-gutter-xs shrink-0">
          <button
            type="button"
            class="px-gutter-md py-gutter-xs rounded-full bg-light-surface-container
                   font-label text-label-md hover:brightness-95 disabled:opacity-50"
            :disabled="!!remoteBusy"
            @click="testRemote"
          >{{ remoteBusy === 'test' ? '测试中…' : '测试连接' }}</button>
          <button
            type="button"
            class="px-gutter-md py-gutter-xs rounded-full bg-light-primary text-light-on-primary
                   font-label text-label-md hover:opacity-95 disabled:opacity-50"
            :disabled="!!remoteBusy || !remote?.configured"
            @click="pushRemote"
          >{{ remoteBusy === 'push' ? '同步中…' : '立即同步' }}</button>
          <button
            type="button"
            class="px-gutter-md py-gutter-xs rounded-full bg-light-surface-container
                   font-label text-label-md hover:brightness-95 disabled:opacity-50"
            :disabled="!!remoteBusy || !remote?.configured"
            title="换机恢复：把整个仓库从远程拉回本地"
            @click="pullRemote"
          >{{ remoteBusy === 'pull' ? '下载中…' : '从远程恢复' }}</button>
        </div>
      </div>

      <!-- target type: three cards, not a dropdown — the choice changes the
           whole form below, so it deserves to be visible at a glance -->
      <div class="grid grid-cols-1 md:grid-cols-3 gap-gutter-sm">
        <button
          v-for="opt in REMOTE_KINDS"
          :key="opt.value"
          type="button"
          class="text-left rounded-xl px-gutter-md py-gutter-sm border transition-all duration-state-change"
          :class="remoteForm.kind === opt.value
            ? 'border-light-primary bg-light-secondary-container/50 shadow-[0_10px_24px_-12px_rgba(0,55,176,0.4)]'
            : 'border-light-outline-variant/60 bg-light-surface-container-low hover:border-light-primary/40'"
          @click="remoteForm.kind = opt.value"
        >
          <div class="flex items-center gap-gutter-xs">
            <span
              class="material-symbols-outlined text-body-md"
              :class="remoteForm.kind === opt.value ? 'text-light-primary' : 'text-light-on-surface-variant'"
              aria-hidden="true"
            >{{ opt.icon }}</span>
            <span
              class="font-title text-title-md"
              :class="remoteForm.kind === opt.value ? 'text-light-primary' : 'text-light-on-surface'"
            >{{ opt.label }}</span>
            <span
              v-if="remoteForm.kind === opt.value"
              class="material-symbols-outlined text-body-sm text-light-primary ml-auto"
              aria-hidden="true"
            >check_circle</span>
          </div>
          <p class="font-label text-label-sm text-light-on-surface-variant mt-1 text-balance">
            {{ opt.hint }}
          </p>
        </button>
        <div v-if="remoteForm.kind === 's3'" class="flex flex-col gap-gutter-sm">
          <label class="block">
            <span class="font-label text-label-md text-light-on-surface-variant">Endpoint</span>
            <input v-model="remoteForm.endpoint" placeholder="https://s3.example.com"
                   class="mt-1 field-input font-mono" />
          </label>
        </div>
        <div v-if="remoteForm.kind === 'sftp'" class="flex flex-col gap-gutter-sm">
          <label class="block">
            <span class="font-label text-label-md text-light-on-surface-variant">主机</span>
            <input v-model="remoteForm.host" placeholder="backup.example.com"
                   class="mt-1 field-input font-mono" />
          </label>
        </div>
      </div>

      <!-- S3 fields -->
      <div v-if="remoteForm.kind === 's3'" class="grid grid-cols-1 md:grid-cols-2 gap-gutter-md">
        <label class="block">
          <span class="font-label text-label-md text-light-on-surface-variant">Bucket</span>
          <input v-model="remoteForm.bucket" class="mt-1 field-input font-mono" />
        </label>
        <label class="block">
          <span class="font-label text-label-md text-light-on-surface-variant">Region</span>
          <input v-model="remoteForm.region" class="mt-1 field-input font-mono" />
        </label>
        <label class="block">
          <span class="font-label text-label-md text-light-on-surface-variant">Access Key</span>
          <input v-model="remoteForm.access_key" class="mt-1 field-input font-mono" />
        </label>
        <label class="block">
          <span class="font-label text-label-md text-light-on-surface-variant">
            Secret Key {{ remote?.has_secret ? '（已保存，留空则不修改）' : '' }}
          </span>
          <input v-model="remoteForm.secret_key" type="password" class="mt-1 field-input font-mono" />
        </label>
        <label class="block col-span-2">
          <span class="font-label text-label-md text-light-on-surface-variant">前缀</span>
          <input v-model="remoteForm.prefix" class="mt-1 field-input font-mono" />
        </label>
      </div>

      <!-- SFTP fields -->
      <div v-if="remoteForm.kind === 'sftp'" class="grid grid-cols-1 md:grid-cols-2 gap-gutter-md">
        <label class="block">
          <span class="font-label text-label-md text-light-on-surface-variant">用户名</span>
          <input v-model="remoteForm.user" class="mt-1 field-input font-mono" />
        </label>
        <label class="block">
          <span class="font-label text-label-md text-light-on-surface-variant">端口</span>
          <input v-model.number="remoteForm.port" type="number"
                 class="mt-1 field-input font-mono" />
        </label>
        <label class="block">
          <span class="font-label text-label-md text-light-on-surface-variant">远程路径</span>
          <input v-model="remoteForm.remote_path" class="mt-1 field-input font-mono" />
        </label>
        <label class="block">
          <span class="font-label text-label-md text-light-on-surface-variant">私钥文件（可选）</span>
          <input v-model="remoteForm.identity_file" placeholder="C:\Users\me\.ssh\id_ed25519"
                 class="mt-1 field-input font-mono" />
        </label>
      </div>

      <div class="flex items-center gap-gutter-md">
        <button
          type="button"
          class="px-gutter-lg py-gutter-xs rounded-full bg-light-surface-container-high
                 font-label text-label-md hover:brightness-95 disabled:opacity-50"
          :disabled="!!remoteBusy"
          @click="saveRemote"
        >{{ remoteBusy === 'save' ? '保存中…' : '保存配置' }}</button>
        <span v-if="remote?.last_push" class="font-label text-label-sm text-light-on-surface-variant">
          上次同步：{{ remote.last_push }}
        </span>
      </div>

      <p v-if="remoteMsg" class="font-label text-label-md text-light-primary">{{ remoteMsg }}</p>
    </section>

    <p v-if="status" class="font-label text-label-md text-light-primary text-center">{{ status }}</p>
  </div>
  <!-- ══ 裸机恢复对话框 ══ -->
  <Teleport to="body">
    <div
      v-if="bareOpen"
      class="fixed inset-0 z-50 flex items-center justify-center bg-black/40 p-gutter-lg"
      @click.self="bareOpen = false"
    >
      <div class="w-full max-w-lg rounded-xl bg-light-surface shadow-2xl overflow-hidden">
        <div class="px-gutter-lg pt-gutter-lg pb-gutter-sm">
          <h2 class="font-title text-title-lg text-light-on-surface">裸机恢复</h2>
          <p class="font-label text-label-md text-light-on-surface-variant mt-1">
            把 <span class="font-mono">{{ bareImage?.label }}</span> 写入物理磁盘并重建分区表。
          </p>
        </div>

        <div class="px-gutter-lg py-gutter-sm flex flex-col gap-gutter-sm">
          <div class="rounded-lg bg-light-error-container px-gutter-md py-gutter-sm">
            <p class="font-label text-label-md text-on-error-container">
              这会覆盖目标磁盘的现有内容，且无法撤销。请确认目标磁盘不是系统盘。
            </p>
          </div>

          <div class="flex flex-col gap-1">
            <span class="font-label text-label-md text-light-on-surface-variant">目标磁盘</span>
            <button
              v-for="d in bareTargets"
              :key="d.index"
              type="button"
              :disabled="!d.selectable"
              class="text-left px-gutter-md py-gutter-sm rounded-lg border transition-colors
                     disabled:opacity-40 disabled:cursor-not-allowed"
              :class="bareDisk === d.index
                ? 'border-light-primary bg-light-primary/5'
                : 'border-light-outline-variant/60 hover:border-light-primary/40'"
              @click="bareDisk = d.index"
            >
              <span class="font-body text-body-md text-light-on-surface">
                磁盘 {{ d.index }} · {{ fmt(d.size_bytes) }}
              </span>
              <span v-if="d.holds_system" class="font-label text-label-sm text-light-error ml-2">
                系统盘，不可选
              </span>
            </button>
            <p v-if="!bareTargets.length" class="font-label text-label-md text-light-on-surface-variant">
              未检测到可写磁盘（需要管理员权限）。
            </p>
          </div>

          <label class="flex items-center gap-2 font-label text-label-md text-light-on-surface-variant">
            <input v-model="bareForce" type="checkbox" class="w-4 h-4 rounded accent-light-primary" />
            目标容量小于镜像时仍然继续
          </label>

          <p v-if="bareMsg" class="font-label text-label-md text-light-on-surface-variant break-all">
            {{ bareMsg }}
          </p>
        </div>

        <div class="px-gutter-lg py-gutter-md flex justify-end gap-gutter-sm bg-light-surface-container-low">
          <button
            type="button"
            class="px-gutter-lg py-gutter-sm rounded-full bg-light-surface-container
                   font-label text-label-md text-light-on-surface"
            @click="bareOpen = false"
          >关闭</button>
          <button
            type="button"
            :disabled="bareDisk === null || bareBusy"
            class="px-gutter-lg py-gutter-sm rounded-full bg-light-error text-light-on-error
                   font-label text-label-md disabled:opacity-50"
            @click="runBareMetal"
          >{{ bareBusy ? '写入中…' : '开始写入' }}</button>
        </div>
      </div>
    </div>
  </Teleport>
</template>
