<script setup>
import { ref } from 'vue'
import brandMark from '../assets/logo.png'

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

// Drag the window by its empty areas. Tauri requires an explicit
// startDragging call; the CSS `-webkit-app-region` trick is Electron-only.
async function startDrag(e) {
  if (e.button !== 0) return
  // don't drag when the click landed on a control
  if (e.target.closest('button')) return
  ;(await win())?.startDragging()
}
</script>

<template>
  <!-- The bar floats over the white app surface: the shell IS the app. -->
  <div
    class="h-11 shrink-0 flex items-center gap-3 px-5 select-none"
    style="-webkit-user-select: none"
    @mousedown="startDrag"
  >
    <div class="flex items-center gap-2.5">
      <img :src="brandMark" alt="" class="w-5 h-5 shrink-0 select-none" draggable="false" />
      <span class="font-title text-[13px] font-semibold text-light-on-surface">Snapstrata</span>
    </div>

    <div class="ml-auto flex items-center">
      <!-- Hand-drawn 10px glyphs: the icon font's window symbols have
           inconsistent optical weights, and these three must look like one set. -->
      <button
        type="button"
        class="w-11 h-9 flex items-center justify-center text-light-on-surface-variant
               hover:bg-light-surface-container transition-colors duration-state-change"
        aria-label="最小化"
        @click="minimize"
      >
        <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden="true">
          <path d="M1 5h8" stroke="currentColor" stroke-width="1" stroke-linecap="round" />
        </svg>
      </button>
      <button
        type="button"
        class="w-11 h-9 flex items-center justify-center text-light-on-surface-variant
               hover:bg-light-surface-container transition-colors duration-state-change"
        aria-label="最大化"
        @click="toggleMax"
      >
        <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden="true">
          <rect x="1.5" y="1.5" width="7" height="7" rx="1.2" stroke="currentColor" stroke-width="1" />
        </svg>
      </button>
      <button
        type="button"
        class="w-11 h-9 flex items-center justify-center text-light-on-surface-variant
               hover:bg-[#E81123] hover:text-white transition-colors duration-state-change"
        aria-label="关闭"
        @click="close"
      >
        <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden="true">
          <path d="M1.6 1.6l6.8 6.8M8.4 1.6L1.6 8.4" stroke="currentColor" stroke-width="1" stroke-linecap="round" />
        </svg>
      </button>
    </div>
  </div>
</template>
