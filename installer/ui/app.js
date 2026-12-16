/**
 * Snapstrata installer / uninstaller.
 *
 * Four steps, the same shape as the reference product:
 *
 *   install:   welcome -> options -> working -> done
 *   uninstall: welcome -> options -> working -> done
 *
 * The layout is a fixed 1040x700 canvas scaled by width, so every user sees
 * identical proportions regardless of their screen.
 */
const T = window.__TAURI__ || {}
const invoke = T.core?.invoke ?? (async () => { throw new Error('Tauri API 不可用') })
const listen = T.event?.listen ?? (() => {})
const getCurrentWindow = T.window?.getCurrentWindow ?? (() => ({ close() {} }))

const MODE =
  new URLSearchParams(location.search).get('mode') === 'uninstall' ? 'uninstall' : 'install'
const IS_UNINSTALL = MODE === 'uninstall'

const DESIGN_W = 1040
const DESIGN_H = 700

const $ = (id) => document.getElementById(id)

/* ── canvas scaling ──────────────────────────────────────────────────── */

function fitCanvas() {
  const canvas = $('canvas')
  if (!canvas) return
  const scale = window.innerWidth / DESIGN_W
  canvas.style.transform = `scale(${scale})`
  canvas.style.height = `${Math.max(DESIGN_H, window.innerHeight / scale)}px`
}

window.addEventListener('resize', fitCanvas)

/* ── state ───────────────────────────────────────────────────────────── */

const state = {
  step: 'welcome',
  info: null,
  dir: '',
  desktopShortcut: true,
  launchAfter: false,
  progress: 0
}

const PANES = ['welcome', 'options', 'working', 'done']

function show(step) {
  state.step = step
  for (const p of PANES) {
    $(`pane-${p}`).classList.toggle('hidden', p !== step)
  }
  renderSteps()
}

const STEPS = IS_UNINSTALL
  ? [
      ['确认', '移除程序与快捷方式'],
      ['清理', '删除注册表项'],
      ['完成', '释放磁盘空间']
    ]
  : [
      ['欢迎', '选择安装位置'],
      ['选项', '快捷方式与启动'],
      ['安装', '写入文件'],
      ['完成', '开始使用']
    ]

function renderSteps() {
  const index = IS_UNINSTALL
    ? { welcome: 0, options: 0, working: 1, done: 2 }[state.step]
    : { welcome: 0, options: 1, working: 2, done: 3 }[state.step]

  $('steps').innerHTML = STEPS.map(([title, sub], i) => {
    const active = i === index
    const done = i < index
    return `<li class="step ${active ? 'is-active' : ''} ${done ? 'is-done' : ''}">
      <span class="dot">${done ? '✓' : i + 1}</span>
      <span><span class="step-title">${title}</span><span class="step-sub">${sub}</span></span>
    </li>`
  }).join('')
}

/* ── boot ────────────────────────────────────────────────────────────── */

async function boot() {
  try {
    const info = IS_UNINSTALL ? await invoke('uninstall_info') : await invoke('install_info')
    state.info = info
    state.dir = (IS_UNINSTALL ? info.installDir : info.defaultDir) || ''
    $('foot').textContent = `v${info.version} · Windows`
    if (!state.dir) {
      // The backend should always supply one; fall back to something usable
      // rather than leaving the user staring at an ellipsis.
      state.dir = '%LOCALAPPDATA%\\Snapstrata'
    }
  } catch (e) {
    $('welcomeLead').textContent = String(e)
    return
  }

  if (IS_UNINSTALL) {
    $('welcomeTitle').textContent = '卸载 Snapstrata'
    $('welcomeLead').textContent =
      '将从这台电脑移除 Snapstrata、它的快捷方式与卸载信息。你的备份仓库和设置不会被删除。'
    $('dirLabel').textContent = '安装位置'
    $('chooseDir').classList.add('hidden')
    $('next1').textContent = '继续卸载'
    $('next1').className = 'danger'

    $('optionsTitle').textContent = '确认卸载'
    $('optionsLead').textContent = '以下内容将被删除。备份仓库会保留在原位置。'
    $('optionsInstall').classList.add('hidden')
    $('optionsUninstall').classList.remove('hidden')
    $('uninstallDir').textContent = state.dir
    $('go2').textContent = '卸载'
    $('go2').className = 'danger'
    $('workHint').textContent = '正在清理…'
  } else {
    $('welcomeLead').textContent =
      '将 Snapstrata 安装到这台电脑。程序文件放在你选择的目录，备份数据保存在用户目录，两者互不影响。'
    $('optionsLead').textContent = '选择安装完成后的行为。之后也可以随时修改。'
    const mb = state.info?.payloadSize ? (state.info.payloadSize / 1024 / 1024).toFixed(1) : '—'
    $('spaceMeta').textContent = `需要约 ${mb} MB 磁盘空间 · 仅当前用户 · 无需管理员权限`
    if (state.info?.existing) {
      $('spaceMeta').textContent += ' · 该目录已有 Snapstrata，将覆盖安装'
    }
  }

  $('dirPath').textContent = state.dir
  renderSteps()
}

/* ── navigation ──────────────────────────────────────────────────────── */

$('close').addEventListener('click', () => getCurrentWindow().close())
$('cancel1').addEventListener('click', () => getCurrentWindow().close())
$('closeBtn').addEventListener('click', () => getCurrentWindow().close())

$('next1').addEventListener('click', () => show('options'))
$('back2').addEventListener('click', () => show('welcome'))

$('chooseDir').addEventListener('click', async () => {
  const picked = await invoke('pick_folder', { current: state.dir })
  if (picked) {
    state.dir = picked
    $('dirPath').textContent = picked
  }
})

function bindSwitch(id, key) {
  const el = $(id)
  el.addEventListener('click', () => {
    state[key] = !state[key]
    el.classList.toggle('is-on', state[key])
    el.setAttribute('aria-checked', String(state[key]))
  })
}
bindSwitch('swDesktop', 'desktopShortcut')
bindSwitch('swLaunch', 'launchAfter')

/* ── run ─────────────────────────────────────────────────────────────── */

function setProgress(pct, stage) {
  state.progress = pct
  $('ringFill').style.strokeDashoffset = String(327 - (327 * pct) / 100)
  $('ringNum').textContent = `${Math.round(pct)}%`
  if (stage) $('stage').textContent = stage
}

listen('setup://progress', (e) => {
  const p = e.payload || {}
  const pct = p.total ? (p.done / p.total) * 100 : 0
  setProgress(pct, p.label)
})

$('go2').addEventListener('click', async () => {
  $('optionsError').classList.add('hidden')
  show('working')
  setProgress(0, IS_UNINSTALL ? '准备清理…' : '准备安装…')

  try {
    if (IS_UNINSTALL) {
      await invoke('do_uninstall')
      setProgress(100, '完成')
      $('doneTitle').textContent = '已卸载'
      $('doneLead').textContent = 'Snapstrata 已从这台电脑移除。备份仓库仍保留在原来的位置。'
      $('doneCheck').classList.add('is-danger')
      $('doneCheck').innerHTML =
        '<svg width="34" height="34" viewBox="0 0 34 34" fill="none"><path d="M10 10l14 14M24 10 10 24" stroke="currentColor" stroke-width="2.4" stroke-linecap="round"/></svg>'
      show('done')
      return
    }

    await invoke('do_install', {
      dir: state.dir,
      desktopShortcut: state.desktopShortcut
    })
    setProgress(100, '完成')
    $('doneTitle').textContent = '安装完成'
    $('doneLead').textContent = 'Snapstrata 已安装到你的电脑，可以从开始菜单随时打开。'
    $('launchBtn').classList.toggle('hidden', !state.launchAfter)
    show('done')

    if (state.launchAfter) {
      await invoke('launch_app')
      getCurrentWindow().close()
    }
  } catch (e) {
    show('options')
    $('optionsError').textContent = String(e)
    $('optionsError').classList.remove('hidden')
  }
})

$('launchBtn').addEventListener('click', async () => {
  await invoke('launch_app')
  getCurrentWindow().close()
})

/* ── start ───────────────────────────────────────────────────────────── */

fitCanvas()
show('welcome')
boot().catch((e) => {
  document.getElementById('dirPath').textContent = 'ERR: ' + (e && e.message ? e.message : String(e))
  console.error('[setup] boot failed', e)
})
