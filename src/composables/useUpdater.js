/**
 * Auto-update state, shared by the title bar and the settings page.
 *
 * `tauri-plugin-updater` checks a release endpoint, verifies the download
 * against a minisign public key compiled into the app, and installs it in
 * place. The point is that a user never fetches an installer by hand: an
 * interrupted manual upgrade is exactly how a backup tool loses data.
 */
import { computed, ref } from 'vue'

const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window

/** "idle" | "checking" | "available" | "downloading" | "ready" | "error" | "latest" */
const status = ref('idle')
const progress = ref(0)
const error = ref('')
const info = ref(null)
/** The Update object, kept so `install` can be called after the download. */
let pending = null

const label = computed(() => {
  switch (status.value) {
    case 'checking': return '检查中…'
    case 'available': return '更新'
    case 'downloading': return `正在下载… ${progress.value}%`
    case 'ready': return '重启安装'
    case 'latest': return '已是最新'
    case 'error': return '重试'
    default: return '更新'
  }
})

const busy = computed(() =>
  status.value === 'checking' || status.value === 'downloading'
)

/** Should the title bar show the pill at all? */
const visible = computed(() =>
  status.value === 'available' ||
  status.value === 'downloading' ||
  status.value === 'ready'
)

async function check() {
  if (!isTauri) {
    status.value = 'latest'
    return
  }
  if (busy.value) return
  status.value = 'checking'
  error.value = ''
  try {
    const { check: checkUpdate } = await import('@tauri-apps/plugin-updater')
    const update = await checkUpdate()
    if (!update) {
      status.value = 'latest'
      return
    }
    pending = update
    info.value = {
      version: update.version,
      date: update.date,
      notes: update.body || ''
    }
    status.value = 'available'
  } catch (e) {
    error.value = String(e?.message || e)
    status.value = 'error'
  }
}

/**
 * Download, then install.
 *
 * `download` reports a byte count; we turn it into a percentage so the pill
 * can show real progress instead of a spinner.
 */
async function install() {
  if (!isTauri || !pending) return
  if (status.value === 'ready') {
    await relaunch()
    return
  }
  status.value = 'downloading'
  progress.value = 0
  let total = 0
  let done = 0
  try {
    await pending.download((event) => {
      if (event.event === 'Started') {
        total = event.data.contentLength || 0
      } else if (event.event === 'Progress') {
        done += event.data.chunkLength || 0
        progress.value = total > 0 ? Math.min(100, Math.round((done / total) * 100)) : 0
      } else if (event.event === 'Finished') {
        progress.value = 100
      }
    })
    status.value = 'ready'
    progress.value = 100
  } catch (e) {
    error.value = String(e?.message || e)
    status.value = 'error'
  }
}

async function relaunch() {
  if (!isTauri) return
  try {
    await pending.install()
    const { relaunch: doRelaunch } = await import('@tauri-apps/plugin-process')
    await doRelaunch()
  } catch (e) {
    error.value = String(e?.message || e)
    status.value = 'error'
  }
}

/** One click from the pill: check, download, then install on the next click. */
async function run() {
  if (status.value === 'available') return install()
  if (status.value === 'ready') return relaunch()
  return check()
}

export function useUpdater() {
  return { status, progress, error, info, label, busy, visible, check, install, relaunch, run }
}
