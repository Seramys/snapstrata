<script setup>
/**
 * The tray context menu.
 *
 * A native tray menu is drawn by the shell and cannot be styled. This window
 * is opened by `tray.rs` next to the cursor, renders the menu in HTML with the
 * app's own tokens, and closes itself when the user picks something or clicks
 * away.
 */
import { onMounted, onBeforeUnmount, ref } from 'vue'

const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window
const busy = ref('')

async function win() {
  if (!isTauri) return null
  const m = await import('@tauri-apps/api/window')
  return m.getCurrentWindow()
}

async function invoke(cmd, args) {
  if (!isTauri) return null
  const { invoke: t } = await import('@tauri-apps/api/core')
  return t(cmd, args)
}

async function closeMenu() {
  ;(await win())?.hide()
}

async function openMain() {
  await invoke('show_main_window')
  await closeMenu()
}

async function backupNow() {
  if (busy.value) return
  busy.value = 'backup'
  try {
    await invoke('tray_quick_backup')
  } catch {
    /* the main window reports the real outcome */
  } finally {
    busy.value = ''
    await openMain()
  }
}

async function quitApp() {
  busy.value = 'quit'
  await invoke('quit_app')
}

// click anywhere outside the card closes the menu
function onDocPointer(e) {
  if (!e.target.closest('[data-menu]')) closeMenu()
}

// Esc closes it too
function onKey(e) {
  if (e.key === 'Escape') closeMenu()
}

onMounted(() => {
  document.addEventListener('mousedown', onDocPointer)
  window.addEventListener('keydown', onKey)
})
onBeforeUnmount(() => {
  document.removeEventListener('mousedown', onDocPointer)
  window.removeEventListener('keydown', onKey)
})
</script>

<template>
  <div class="tray-root">
    <div data-menu class="menu">
      <div class="menu-head">
        <img src="./assets/logo.png" alt="" class="logo" />
        <div class="min-w-0">
          <div class="name">Snapstrata</div>
          <div class="sub">备份守护中</div>
        </div>
      </div>

      <button type="button" class="item" @click="openMain">
        <span class="material-symbols-outlined" aria-hidden="true">open_in_new</span>
        <span>打开主窗口</span>
      </button>

      <button type="button" class="item" :disabled="!!busy" @click="backupNow">
        <span class="material-symbols-outlined" aria-hidden="true">backup</span>
        <span>{{ busy === 'backup' ? '正在备份…' : '立即备份系统卷' }}</span>
      </button>

      <div class="sep" />

      <button type="button" class="item danger" :disabled="!!busy" @click="quitApp">
        <span class="material-symbols-outlined" aria-hidden="true">power_settings_new</span>
        <span>{{ busy === 'quit' ? '正在退出…' : '退出应用' }}</span>
      </button>
    </div>
  </div>
</template>

<style scoped>
/* The window is opaque (a transparent one gets a grey backdrop from WebView2
   on Windows 11), and DWM rounds its corners. Everything inside is laid out
   to look like the floating card in the reference: a hairline border, roomy
   rows, and a thin rule above the destructive action. */
.tray-root {
  width: 100vw;
  height: 100vh;
  background: #ffffff;
  font-family: 'Radio Canada Big', system-ui, sans-serif;
  -webkit-user-select: none;
  user-select: none;
  overflow: hidden;
}

.menu {
  width: 100%;
  height: 100%;
  background: #ffffff;
  border: 0;
  padding: 6px 5px;
  display: flex;
  flex-direction: column;
  gap: 1px;
  box-sizing: border-box;
}

.menu-head {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 4px 7px 8px;
}

.logo {
  width: 24px;
  height: 24px;
  object-fit: contain;
  flex-shrink: 0;
}

.name {
  font-size: 13px;
  font-weight: 600;
  color: #171b26;
  line-height: 1.25;
}

.sub {
  font-size: 11px;
  color: #59607a;
  line-height: 1.25;
}

.item {
  display: flex;
  align-items: center;
  gap: 10px;
  width: 100%;
  padding: 8px 9px;
  border: 0;
  border-radius: 6px;
  background: transparent;
  color: #171b26;
  font-size: 13px;
  line-height: 1.3;
  text-align: left;
  white-space: nowrap;
  cursor: pointer;
  transition: background 110ms cubic-bezier(0.2, 0, 0, 1),
    color 110ms cubic-bezier(0.2, 0, 0, 1);
}

.item:hover {
  background: #f2f3f7;
}

.item:disabled {
  opacity: 0.45;
  cursor: default;
}

.item.danger:hover {
  background: #fdeeee;
  color: #b3261e;
}

.item .material-symbols-outlined {
  font-size: 16px;
  flex-shrink: 0;
}

/* The thin rule from the reference, above the destructive action. */
.sep {
  height: 1px;
  background: rgba(15, 23, 42, 0.07);
  margin: 3px 6px;
}
</style>
