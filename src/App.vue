<script setup>
import { ref, computed, watch, onMounted } from 'vue'
import SideNav from './components/SideNav.vue'
import WindowControls from './components/WindowControls.vue'
import VaultMatrix from './views/VaultMatrix.vue'
import SystemImage from './views/SystemImage.vue'
import FileTimeMachine from './views/FileTimeMachine.vue'
import Schedule from './views/Schedule.vue'
import VerifyAudit from './views/VerifyAudit.vue'
import Settings from './views/Settings.vue'
import { useBackend } from './composables/useBackend'
import { useScale, DESIGN_W } from './composables/useScale'
import { useUpdater } from './composables/useUpdater'

const { state, refresh } = useBackend()
const upd = useUpdater()
const { scale, canvasH } = useScale()

const routes = {
  vault: VaultMatrix,
  image: SystemImage,
  file: FileTimeMachine,
  schedule: Schedule,
  audit: VerifyAudit,
  settings: Settings
}
const page = ref('vault')
const scroller = ref(null)

/**
 * Both side panels collapse to a rail.
 *
 * The drawer used to be always-on, which stole 288 design px from a 1440
 * canvas even when nothing was selected — on the pages that never show files
 * it was pure dead space. The nav collapses for the same reason: on a 1280px
 * window the content area is the scarce resource, not the menu.
 */
const drawerOpen = ref(true)
const navCollapsed = ref(false)

// A new page starts with the drawer closed unless the page actually has a
// drawer; each view decides by emitting `toggle-drawer`.
watch(page, () => {
  requestAnimationFrame(() => {
    if (scroller.value) scroller.value.scrollTop = 0
  })
})

watch(page, () => {
  requestAnimationFrame(() => {
    if (scroller.value) scroller.value.scrollTop = 0
  })
})
const current = computed(() => routes[page.value])

// Check for an update a few seconds after launch, so the window paints first.
onMounted(() => {
  setTimeout(() => upd.check(), 4000)
})

/**
 * Play the entry animation only when the route actually changes.
 *
 * `.page-enter` is visible by default; the animation is opt-in via a class
 * that is removed after one frame, so a skipped animation can never leave the
 * page transparent.
 */
const entering = ref(false)
watch(page, () => {
  entering.value = true
  requestAnimationFrame(() => {
    requestAnimationFrame(() => {
      entering.value = false
    })
  })
})

const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window

async function startDrag(e) {
  if (!isTauri || e.button !== 0) return
  if (e.target.closest('button')) return
  const m = await import('@tauri-apps/api/window')
  m.getCurrentWindow().startDragging()
}
</script>

<template>
  <!--
    No title bar. The content starts at the very top of the window and the
    three window buttons float in its top-right corner. The top strip is also
    the drag handle, so the frameless window can still be moved.
  -->
  <div class="h-screen w-screen overflow-hidden bg-light-surface relative">
    <div
      class="origin-top-left bg-light-surface"
      :style="{
        width: DESIGN_W + 'px',
        height: canvasH + 'px',
        transform: `scale(${scale})`
      }"
    >
      <div
        class="w-full h-full bg-light-surface grid overflow-hidden transition-[grid-template-columns] duration-300"
        :style="{ gridTemplateColumns: (navCollapsed ? '76px' : '224px') + ' 1fr' }"
      >
        <SideNav
          :active="page"
          :backend="state"
          :collapsed="navCollapsed"
          @navigate="page = $event"
          @toggle-collapse="navCollapsed = !navCollapsed"
        />

        <main
          ref="scroller"
          class="min-w-0 min-h-0 bg-light-surface flex flex-col overflow-y-auto relative pt-9"
        >
          <component
            :is="current"
            :key="page"
            class="page-enter shrink-0"
            :class="{ 'is-entering': entering }"
            :backend="state"
            :drawer-open="drawerOpen"
            @refresh="refresh"
            @toggle-drawer="drawerOpen = !drawerOpen"
          />
        </main>
      </div>
    </div>

    <!-- floating controls + drag strip, above the scaled canvas -->
    <div
      class="absolute top-0 right-0 z-50 flex items-center gap-2 pr-3 pt-1 select-none"
      style="-webkit-user-select: none"
      @mousedown="startDrag"
    >
      <!-- Update pill: only present when a new version exists. -->
      <button
        v-if="upd.visible.value"
        type="button"
        class="inline-flex items-center gap-1.5 h-7 pl-2.5 pr-3 rounded-full
               border border-light-primary/25 bg-light-primary/8 text-light-primary
               font-label text-label-md tabular-nums
               hover:bg-light-primary/14 transition-colors duration-state-change
               disabled:opacity-70"
        :disabled="upd.busy.value"
        @mousedown.stop
        @click.stop="upd.run()"
      >
        <span
          class="material-symbols-outlined text-body-sm"
          :class="upd.busy.value ? 'animate-spin' : ''"
          aria-hidden="true"
        >{{ upd.status.value === 'ready' ? 'restart_alt' : upd.busy.value ? 'progress_activity' : 'arrow_upward' }}</span>
        <span>{{ upd.label.value }}</span>
      </button>
      <WindowControls />
    </div>
  </div>
</template>
