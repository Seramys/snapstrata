/**
 * Backend bridge — a singleton.
 *
 * Inside Tauri every call goes to the Rust commands. In a plain browser
 * (vite dev / design review) it falls back to an in-memory mock so the UI can
 * be inspected 1:1 without building the native shell.
 *
 * State and the initial load live at module scope so that every component
 * sharing this composable sees one source of truth and only one fetch runs.
 */
import { ref } from 'vue'

const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window

async function invoke(cmd, args) {
  if (isTauri) {
    const { invoke: tauriInvoke } = await import('@tauri-apps/api/core')
    return tauriInvoke(cmd, args)
  }
  return mockInvoke(cmd, args)
}

async function listen(event, handler) {
  if (!isTauri) return () => {}
  const { listen: tauriListen } = await import('@tauri-apps/api/event')
  return tauriListen(event, handler)
}

/* ───────────────────────── mock backend ───────────────────────── */

const GB = 1024 ** 3

let mockSnapshots = [
  {
    id: '8F4A-C91B',
    label: '今日 14:20 · 自动增量快照',
    created_at: new Date().toISOString(),
    logical_bytes: 412 * 1024 * 1024,
    incremental_bytes: 412 * 1024 * 1024,
    file_count: 1284,
    via_vss: true,
    volumes: ['C'],
    policy: '每小时',
    source_root: 'C:\\Users'
  },
  {
    id: '5D88-14F0',
    label: '昨日 23:00 · Win11 更新前锚点',
    created_at: new Date(Date.now() - 86400000).toISOString(),
    logical_bytes: 18.4 * GB,
    incremental_bytes: 18.4 * GB,
    file_count: 86210,
    via_vss: true,
    volumes: ['C'],
    policy: '',
    source_root: 'C:\\Users'
  },
  {
    id: '2A31-77E2',
    label: '12-09 09:15 · 工作区增量',
    created_at: new Date(Date.now() - 2 * 86400000).toISOString(),
    logical_bytes: 1.24 * GB,
    incremental_bytes: 1.24 * GB,
    file_count: 4182,
    via_vss: true,
    volumes: ['D'],
    policy: '',
    source_root: 'D:\\Projects'
  },
  {
    id: '9C02-4B18',
    label: '12-06 11:20 · 大批量导入',
    created_at: new Date(Date.now() - 5 * 86400000).toISOString(),
    logical_bytes: 2.05 * GB,
    incremental_bytes: 2.05 * GB,
    file_count: 9204,
    via_vss: true,
    volumes: ['D'],
    policy: '',
    source_root: 'D:\\Projects'
  }
]

const mockFiles = [
  { path: 'D:\\Projects\\chronos-core\\ledger.db', size: 128.4 * 1024 * 1024, mtime: Date.now() / 1000, chunks: 2048 },
  { path: 'D:\\Projects\\chronos-core\\Cargo.toml', size: 4200, mtime: Date.now() / 1000, chunks: 1 },
  { path: 'D:\\Projects\\chronos-core\\snapshot_engine.rs', size: 48700, mtime: Date.now() / 1000, chunks: 1 },
  { path: 'C:\\Windows\\System32\\config\\SYSTEM', size: 42.1 * 1024 * 1024, mtime: Date.now() / 1000, chunks: 672 }
]

let mockAudit = [
  { at: new Date(Date.now() - 3600e3).toISOString(), target: '8F4A-C91B', checked: 2913, bad: 0 }
]

async function mockInvoke(cmd, args) {
  await new Promise((r) => setTimeout(r, 160))
  switch (cmd) {
    case 'get_dashboard':
      return {
        snapshot_count: mockSnapshots.length,
        logical_bytes: 142 * GB,
        physical_bytes: 60 * GB,
        saved_pct: 58,
        elevated: true,
        repo_path: 'C:\\Users\\EDY\\AppData\\Local\\Chronos\\repo'
      }
    case 'list_snapshots':
      return mockSnapshots
    case 'list_snapshot_files': {
      const q = (args?.query || '').toLowerCase()
      const rows = mockFiles.filter((f) => !q || f.path.toLowerCase().includes(q))
      const offset = args?.offset || 0
      const limit = args?.limit || 200
      return { rows: rows.slice(offset, offset + limit), total: rows.length, offset, limit }
    }
    case 'verify_snapshot':
      return { checked: 2913, bad: 0, errors: [], ok: true }
    case 'create_snapshot':
      return {
        ...mockSnapshots[0],
        id:
          Math.random().toString(16).slice(2, 6).toUpperCase() +
          '-' +
          Math.random().toString(16).slice(2, 6).toUpperCase()
      }
    case 'delete_snapshot':
      mockSnapshots = mockSnapshots.filter((s) => s.id !== args?.id)
      return mockSnapshots
    case 'restore_file':
      return (args?.args?.dest || args?.args?.file_path || 'file') + '.restored'
    case 'diff_snapshots': {
      const thenFiles = mockFiles
      const nowFiles = mockFiles.filter(f => !f.path.includes('snapshot_engine'))
      const nowExtra = { path: 'D:\\Projects\\chronos-core\\new_module.rs', size: 12400, mtime: Date.now()/1000, chunks: 1 }
      const files = [
        { path: nowExtra.path, kind: 'added', size_now: nowExtra.size, size_then: 0, delta: nowExtra.size, mtime_now: nowExtra.mtime, mtime_then: 0, chunks: 1 },
        { path: 'D:\\Projects\\chronos-core\\ledger.db', kind: 'modified', size_now: 140*1024*1024, size_then: 128.4*1024*1024, delta: 11.6*1024*1024, mtime_now: Date.now()/1000, mtime_then: Date.now()/1000-86400, chunks: 2140 },
        { path: 'D:\\Projects\\chronos-core\\snapshot_engine.rs', kind: 'deleted', size_now: 0, size_then: 48700, delta: -48700, mtime_now: 0, mtime_then: Date.now()/1000-86400, chunks: 1 },
        { path: 'D:\\Projects\\chronos-core\\Cargo.toml', kind: 'unchanged', size_now: 4200, size_then: 4200, delta: 0, mtime_now: Date.now()/1000, mtime_then: Date.now()/1000, chunks: 1 }
      ]
      return {
        from_id: args?.from || 'mock-a',
        to_id: args?.to || 'mock-b',
        summary: { added: 1, modified: 1, deleted: 1, unchanged: 1,
                   added_bytes: 12400, modified_bytes: 140*1024*1024, deleted_bytes: 48700,
                   net_bytes: 12400 + 140*1024*1024 - 48700 },
        files,
        then_entries: thenFiles.map(f => ({ path: f.path, size: f.size, exists_now: !f.path.includes('snapshot_engine'), kind: f.path.includes('snapshot_engine') ? 'deleted' : 'unchanged' }))
      }
    }
    case 'get_policies':
      return [
        { id: 'hourly', name: '每小时', path: 'C:\\Users', interval_minutes: 60, disable_vss: false, enabled: true, keep: 24, last_run: new Date().toISOString(), next_run: new Date(Date.now()+3600000).toISOString() },
        { id: 'daily', name: '每天', path: 'C:\\Users', interval_minutes: 1440, disable_vss: false, enabled: true, keep: 14, last_run: new Date(Date.now()-86400000).toISOString(), next_run: new Date(Date.now()+3600000*10).toISOString() }
      ]
    case 'save_policy':
    case 'delete_policy':
      return args?.policy ? [args.policy] : []
    case 'run_policy_now':
      return mockSnapshots[0]
    case 'list_images':
      return [
        { id: 'IMG-20261211-1420', created_at: new Date().toISOString(), label: '系统镜像',
          partition_style: 'GPT', disk_index: 0, disk_size_bytes: 500*GB, sector_size: 512,
          volumes: [{ letter: 'C', label: 'Windows', filesystem: 'NTFS', total_bytes: 500*GB, used_bytes: 318*GB, encrypted: false, via_vss: true, snapshot_id: '8F4A-C91B', file_count: 1284 }],
          partitions: [], mbr_sha256: 'abc', gpt_sha256: 'def', has_boot_sector: true,
          compressed_bytes: 142.6*GB, logical_bytes: 318*GB }
      ]
    case 'delete_image':
      return []
    case 'verify_image':
      return { checked: 0, bad: 0, errors: [], ok: true }
    case 'get_machine_info':
      return {
        hostname: 'PREVIEW', os: 'Windows 11', arch: 'x86_64', elevated: true,
        volumes: [
          { letter: 'C', label: 'Windows', filesystem: 'NTFS', total_bytes: 500*GB,
            free_bytes: 182*GB, used_bytes: 318*GB, is_fixed: true, encrypted: false, snapshot_count: 3 },
          { letter: 'D', label: 'Projects', filesystem: 'NTFS', total_bytes: 1000*GB,
            free_bytes: 580*GB, used_bytes: 420*GB, is_fixed: true, encrypted: false, snapshot_count: 1 }
        ],
        disks: [{ index: 0, size_bytes: 953*GB, partition_style: 'GPT', sector_size: 512, partitions: [] }],
        total_bytes: 1500*GB, used_bytes: 738*GB, protected_bytes: 60*GB, snapshot_count: 4
      }
    case 'relaunch_elevated':
      return true
    case 'enable_vss_helper':
      return '提权助手已启动（预览模式）'
    case 'helper_status':
      return true
    case 'stop_vss_helper':
      return true
    case 'vhd_supported':
      return true
    case 'build_bootable_vhd':
      return {
        vhd_path: args?.args?.out_path || 'out.vhdx',
        size_bytes: 500 * GB,
        files_written: 1284,
        bytes_written: 318 * GB,
        boot_repaired: true,
        boot_log: 'Boot files successfully created.',
        steps: ['创建 VHDX (500.0 GB)', '挂载为 \\\\?\\PhysicalDrive4', '写入 4 个分区',
                '卷 C: 写入 1284 个文件', 'bcdboot 修复 UEFI 引导', '已卸载']
      }
    case 'gc_status':
      return { live_chunks: 1842, dead_chunks: 37, dead_bytes: 96*1024*1024, repo_bytes: 60*GB }
    case 'run_gc':
      return { live_chunks: 1842, dead_chunks: 37, freed_bytes: 96*1024*1024,
               live_bytes: 60*GB, dry_run: !!args?.dry_run, unreadable_snapshots: [], skipped_busy: 0 }
    case 'audit_log':
      return {
        entries: mockAudit,
        total_checked: mockAudit.reduce((a, e) => a + e.checked, 0),
        total_bad: mockAudit.reduce((a, e) => a + e.bad, 0),
        last_run: mockAudit[0]?.at || '',
        days_clean: 1
      }
    case 'audit_run_all':
      mockAudit = [
        { at: new Date().toISOString(), target: 'all(4)', checked: 2913, bad: 0 },
        ...mockAudit
      ]
      return {
        entries: mockAudit,
        total_checked: mockAudit.reduce((a, e) => a + e.checked, 0),
        total_bad: mockAudit.reduce((a, e) => a + e.bad, 0),
        last_run: mockAudit[0].at,
        days_clean: 1
      }
    case 'create_system_image':
      return { id: 'IMG-new', label: '系统镜像', partition_style: 'GPT', disk_size_bytes: 500*GB,
               volumes: 1, logical_bytes: 318*GB, compressed_bytes: 142.6*GB, has_boot_sector: true }
    case 'restore_image':
      return '已还原 1284 个文件'
    case 'get_elevation':
      return {
        elevated: true,
        can_vss: true,
        hint: '已提权，可备份被占用的文件'
      }
    case 'get_repo_config':
    case 'set_repo_path':
      return {
        path: cmd === 'set_repo_path'
          ? args?.path
          : 'C:\\Users\\EDY\\AppData\\Local\\Chronos\\repo',
        default_path: 'C:\\Users\\EDY\\AppData\\Local\\Chronos\\repo',
        same_volume_as_system: true,
        encrypted: true,
        chunk_count: 1842,
        pack_count: 23,
        physical_bytes: 60 * GB,
        autostart_installed: false
      }
    case 'list_block_images':
      // twelve rows so the pager has something to page through
      return Array.from({ length: 12 }, (_, i) => ({
        id: `BLK-${20261214 - i}`, label: `块级镜像 ${i + 1}`,
        created_at: new Date(Date.now() - i * 86400000).toISOString(),
        volume: ['C:', 'D:', 'E:'][i % 3],
        total_bytes: (200 - i * 10) * GB,
        stored_blocks: 21400 - i * 800,
        zero_blocks: 26200 - i * 400,
        materialized_bytes: (88 - i * 4) * GB,
        via_vss: i % 3 !== 2
      }))
    case 'create_block_image':
      return {
        id: 'BLK-new', label: args?.label || '块级镜像', created_at: new Date().toISOString(),
        volume: args?.volume || 'C:', total_bytes: 200 * GB, stored_blocks: 21400,
        zero_blocks: 26200, materialized_bytes: 88 * GB, via_vss: true
      }
    case 'verify_block_image':
      return { checked: 21400, problems: [], ok: true }
    case 'restore_block_image':
      return '已写入 21400 个块（预览模式）'
    case 'delete_block_image':
      return null
    case 'get_remote_config':
      return {
        kind: 'none', endpoint: '', bucket: '', region: 'us-east-1', access_key: '',
        prefix: 'chronos', host: '', user: '', port: 22, remote_path: '/backup/chronos',
        identity_file: '', has_secret: false, configured: false, last_push: '', last_error: ''
      }
    case 'set_remote_config':
      return { ...args, has_secret: !!(args?.secret_key), configured: true, last_push: '', last_error: '' }
    case 'test_remote_target':
      return '连接成功（预览模式）'
    case 'push_to_remote':
      return '已同步 0 个文件（预览模式）'
    case 'pull_from_remote':
      return '已下载 0 个文件（预览模式）'
    case 'autostart_task_status':
      return false
    case 'install_autostart_task':
      return '已注册计划任务（预览模式）'
    case 'uninstall_autostart_task':
      return '已删除计划任务（预览模式）'
    case 'cancel_snapshot':
      return null
    case 'seed_demo':
    case 'open_repo_folder':
      return null
    default:
      return null
  }
}

/* ───────────────────────── shared state ───────────────────────── */

const state = ref({
  snapshotCount: 0,
  logicalBytes: 0,
  physicalBytes: 0,
  savedPct: 0,
  saved: '0 B',
  repoSize: '0 B',
  elevated: false,
  repoPath: '',
  snapshots: [],
  files: [],
  filesTotal: 0,
  encrypted: false,
  sameVolume: false,
  helperRunning: false,
  scanWarning: '',
  loading: true,
  machine: null,
  machineError: '',
  progress: '',
  vssNote: '',
  progressFiles: 0,
  progressBytes: 0,
  progressCurrent: '',
  scanning: false,
  elevation: { elevated: false, can_vss: false, hint: '' },
  isTauri
})

let started = false

function fmt(bytes) {
  if (!bytes) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB', 'TB']
  let i = 0
  let v = bytes
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024
    i++
  }
  return `${v.toFixed(v >= 100 || i === 0 ? 0 : 1)} ${units[i]}`
}

async function refresh() {
  // Machine facts are independent of the repo: fetch them first so a repo
  // problem never blanks the volume cards.
  try {
    state.value.machine = await invoke('get_machine_info')
    state.value.machineError = ''
  } catch (e) {
    state.value.machineError = String(e?.message || e)
    console.error('[chronos] get_machine_info failed:', e)
  }

  try {
    const [dash, snaps] = await Promise.all([
      invoke('get_dashboard'),
      invoke('list_snapshots')
    ])
    state.value.snapshotCount = dash.snapshot_count
    state.value.logicalBytes = dash.logical_bytes
    state.value.physicalBytes = dash.physical_bytes
    state.value.savedPct = dash.saved_pct
    state.value.elevated = dash.elevated
    state.value.repoPath = dash.repo_path
    state.value.snapshots = snaps
    state.value.saved = fmt(Math.max(0, dash.logical_bytes - dash.physical_bytes))
    state.value.repoSize = fmt(dash.physical_bytes)
    state.value.encrypted = !!dash.encrypted
    state.value.sameVolume = !!dash.same_volume_as_system
    // Only the first page: a full-volume snapshot can hold a million files,
    // and fetching all of them on startup froze the window.
    if (snaps.length) {
      const page = await invoke('list_snapshot_files', {
        id: snaps[0].id,
        query: '',
        offset: 0,
        limit: 200
      })
      state.value.files = page?.rows || []
      state.value.filesTotal = page?.total ?? state.value.files.length
    } else {
      state.value.files = []
      state.value.filesTotal = 0
    }
    try {
      state.value.elevation = await invoke('get_elevation')
    } catch {
      /* older backend without the command */
    }
    try {
      state.value.helperRunning = !!(await invoke('helper_status'))
    } catch {
      state.value.helperRunning = false
    }
  } catch (e) {
    console.warn('[chronos] backend unavailable:', e)
  } finally {
    state.value.loading = false
  }
}

export function useBackend() {
  if (!started) {
    started = true
    refresh()
  }

  async function createSnapshot(path, label, opts = {}) {
    state.value.scanning = true
    state.value.progressFiles = 0
    state.value.progressBytes = 0
    state.value.progressCurrent = ''
    state.value.vssNote = ''
    const offProgress = await listen('snapshot://progress', (e) => {
      const p = e.payload
      if (typeof p === 'string') {
        state.value.progress = p
      } else if (p && typeof p === 'object') {
        state.value.progressFiles = p.files ?? 0
        state.value.progressBytes = p.bytes ?? 0
        state.value.progressCurrent = p.current ?? ''
        if (p.done) state.value.progress = '快照完成'
      }
    })
    const offVss = await listen('snapshot://vss', (e) => {
      state.value.vssNote = String(e.payload || '')
    })
    // Files that could not be read used to be logged to stderr only, which a
    // desktop build discards — the user saw "snapshot complete" for a backup
    // that had silently skipped locked files.
    const offWarn = await listen('snapshot://warning', (e) => {
      state.value.scanWarning = String(e.payload || '')
    })
    try {
      const meta = await invoke('create_snapshot', {
        args: { path, label, disable_vss: !!opts.disableVss }
      })
      await refresh()
      return meta
    } finally {
      state.value.scanning = false
      offProgress()
      offVss()
      offWarn()
    }
  }

  async function verifySnapshot(id) {
    return invoke('verify_snapshot', { id })
  }

  async function deleteSnapshot(id) {
    const left = await invoke('delete_snapshot', { id })
    if (Array.isArray(left)) state.value.snapshots = left
    await refresh()
    return left
  }

  async function restoreFile(snapshotId, filePath, dest) {
    return invoke('restore_file', {
      args: { snapshot_id: snapshotId, file_path: filePath, dest }
    })
  }

  async function invokeDiff(from, to, limit = 500) {
    return invoke('diff_snapshots', { from, to, limit })
  }

  async function getPolicies() {
    return invoke('get_policies')
  }

  async function savePolicy(policy) {
    return invoke('save_policy', { policy })
  }

  async function deletePolicy(id) {
    return invoke('delete_policy', { id })
  }

  async function runPolicyNow(id) {
    return invoke('run_policy_now', { id })
  }

  /** One page of a snapshot's files. Returns { rows, total, offset, limit }. */
  async function listSnapshotFiles(id, query = '', offset = 0, limit = 200) {
    return invoke('list_snapshot_files', { id, query, offset, limit })
  }

  async function cancelSnapshot() {
    return invoke('cancel_snapshot')
  }

  /* ── block-level images ── */
  async function createBlockImage(volume, label) {
    return invoke('create_block_image', { volume, label })
  }
  async function listBlockImages() {
    return invoke('list_block_images')
  }
  async function verifyBlockImage(id) {
    return invoke('verify_block_image', { id })
  }
  async function restoreBlockImage(imageId, target) {
    return invoke('restore_block_image', { args: { image_id: imageId, target } })
  }
  async function bareMetalTargets() {
    return invoke('bare_metal_targets')
  }

  async function restoreBareMetal(imageId, diskIndex, style, force) {
    return invoke('restore_bare_metal', {
      args: { image_id: imageId, disk_index: diskIndex, style, force }
    })
  }

  async function deleteBlockImage(id) {
    return invoke('delete_block_image', { id })
  }

  /* ── remote target ── */
  async function getRemoteConfig() {
    return invoke('get_remote_config')
  }
  async function setRemoteConfig(cfg) {
    return invoke('set_remote_config', { args: cfg })
  }
  async function testRemoteTarget() {
    return invoke('test_remote_target')
  }
  async function pushToRemote() {
    return invoke('push_to_remote')
  }
  async function pullFromRemote(dest) {
    return invoke('pull_from_remote', { args: { dest } })
  }

  async function getRepoConfig() {
    return invoke('get_repo_config')
  }

  async function getScope() {
    return invoke('get_scope')
  }

  async function setScope(include, exclude) {
    return invoke('set_scope', { include, exclude })
  }

  async function rekeyRepository() {
    return invoke('rekey_repository')
  }

  async function getTuning() {
    return invoke('get_tuning')
  }

  async function setTuning(args) {
    return invoke('set_tuning', { args })
  }

  async function setRepoPath(path) {
    return invoke('set_repo_path', { path })
  }

  async function installAutostart() {
    return invoke('install_autostart_task')
  }

  async function uninstallAutostart() {
    return invoke('uninstall_autostart_task')
  }

  async function autostartStatus() {
    return invoke('autostart_task_status')
  }

  async function listImages() {
    return invoke('list_images')
  }

  async function createSystemImage(label) {
    return invoke('create_system_image', { label })
  }

  async function verifyImage(id) {
    return invoke('verify_image', { id })
  }

  async function restoreImage(imageId, volume, dest) {
    return invoke('restore_image', { args: { image_id: imageId, volume, dest } })
  }

  async function deleteImage(id) {
    return invoke('delete_image', { id })
  }

  async function gcStatus() {
    return invoke('gc_status')
  }

  async function runGc(dryRun = false) {
    return invoke('run_gc', { dry_run: dryRun })
  }

  async function auditLog() {
    return invoke('audit_log')
  }

  async function auditRunAll() {
    return invoke('audit_run_all')
  }

  async function pickFolder(defaultPath) {
    if (!isTauri) return defaultPath || null
    const { open } = await import('@tauri-apps/plugin-dialog')
    return open({ directory: true, multiple: false, defaultPath, title: '选择位置' })
  }

  async function machineInfo() {
    return invoke('get_machine_info')
  }

  async function relaunchElevated() {
    return invoke('relaunch_elevated')
  }

  /** Start the elevated helper without restarting the window. */
  async function enableVssHelper() {
    return invoke('enable_vss_helper')
  }

  async function helperStatus() {
    return invoke('helper_status')
  }

  /** Ask the elevated helper to exit (it holds chronos.exe open otherwise). */
  async function stopVssHelper() {
    return invoke('stop_vss_helper')
  }

  async function vhdSupported() {
    return invoke('vhd_supported')
  }

  async function buildBootableVhd(imageId, outPath) {
    return invoke('build_bootable_vhd', { args: { image_id: imageId, out_path: outPath } })
  }

  async function saveFileDialog(defaultName) {
    if (!isTauri) return defaultName || 'image.vhdx'
    const { save } = await import('@tauri-apps/plugin-dialog')
    return save({
      defaultPath: defaultName,
      filters: [{ name: 'VHDX 虚拟磁盘', extensions: ['vhdx'] }],
      title: '保存可启动镜像'
    })
  }

  async function openRepoFolder() {
    return invoke('open_repo_folder')
  }

  async function seedDemo() {
    return invoke('seed_demo')
  }

  async function onProgress(cb) {
    return listen('snapshot://progress', (e) => {
      state.value.progress = e.payload
      cb?.(e.payload)
    })
  }

  return {
    state,
    refresh,
    createSnapshot,
    verifySnapshot,
    deleteSnapshot,
    restoreFile,
    invokeDiff,
    getPolicies,
    savePolicy,
    deletePolicy,
    runPolicyNow,
    listSnapshotFiles,
    cancelSnapshot,
    createBlockImage,
    listBlockImages,
    verifyBlockImage,
    restoreBlockImage,
    deleteBlockImage,
    bareMetalTargets,
    restoreBareMetal,
    getRemoteConfig,
    setRemoteConfig,
    testRemoteTarget,
    pushToRemote,
    pullFromRemote,
    getRepoConfig,
    getTuning,
    setTuning,
    rekeyRepository,
    getScope,
    setScope,
    setRepoPath,
    installAutostart,
    uninstallAutostart,
    autostartStatus,
    listImages,
    createSystemImage,
    verifyImage,
    restoreImage,
    deleteImage,
    gcStatus,
    runGc,
    auditLog,
    auditRunAll,
    pickFolder,
    machineInfo,
    relaunchElevated,
    enableVssHelper,
    helperStatus,
    stopVssHelper,
    vhdSupported,
    buildBootableVhd,
    saveFileDialog,
    openRepoFolder,
    seedDemo,
    onProgress,
    fmt,
    isTauri
  }
}
