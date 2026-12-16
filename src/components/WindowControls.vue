<script setup>
/**
 * Floating window controls.
 *
 * No title bar: the app surface starts at the very top of the window, and
 * these three buttons float in its top-right corner. The strip they sit on is
 * also the drag handle, so the window can still be moved.
 */
const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window

async function win() {
  if (!isTauri) return null
  const m = await import('@tauri-apps/api/window')
  return m.getCurrentWindow()
}

async function minimize() {
  ;(await win())?.minimize()
}
async function toggleMax() {
  const w = await win()
  if (!w) return
  if (await w.isMaximized()) await w.unmaximize()
  else await w.maximize()
}
async function close() {
  ;(await win())?.close()
}
</script>

<template>
  <div class="flex items-center">
    <button
      type="button"
      class="w-11 h-8 flex items-center justify-center rounded-md
             text-light-on-surface-variant hover:bg-light-surface-container
             transition-colors duration-state-change"
      aria-label="最小化"
      @click="minimize"
    >
      <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden="true">
        <path d="M1 5h8" stroke="currentColor" stroke-width="1" stroke-linecap="round" />
      </svg>
    </button>
    <button
      type="button"
      class="w-11 h-8 flex items-center justify-center rounded-md
             text-light-on-surface-variant hover:bg-light-surface-container
             transition-colors duration-state-change"
      aria-label="最大化"
      @click="toggleMax"
    >
      <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden="true">
        <rect x="1.5" y="1.5" width="7" height="7" rx="1.2" stroke="currentColor" stroke-width="1" />
      </svg>
    </button>
    <button
      type="button"
      class="w-11 h-8 flex items-center justify-center rounded-md
             text-light-on-surface-variant hover:bg-[#E81123] hover:text-white
             transition-colors duration-state-change"
      aria-label="关闭"
      @click="close"
    >
      <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden="true">
        <path d="M1.6 1.6l6.8 6.8M8.4 1.6L1.6 8.4" stroke="currentColor" stroke-width="1" stroke-linecap="round" />
      </svg>
    </button>
  </div>
</template>
