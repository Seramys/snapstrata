<script setup>
import brandMark from '../assets/logo.png'

const props = defineProps({
  active: { type: String, required: true },
  backend: { type: Object, default: () => ({}) },
  /** rail mode: icons only, labels hidden */
  collapsed: { type: Boolean, default: false }
})
defineEmits(['navigate', 'toggle-collapse'])

const items = [
  { id: 'vault', icon: 'grid_view', label: '卷影保护矩阵' },
  { id: 'image', icon: 'hard_drive', label: '系统镜像与启动盘' },
  { id: 'file', icon: 'folder_managed', label: '单文件时光机' },
  { id: 'schedule', icon: 'autorenew', label: '快照计划' },
  { id: 'audit', icon: 'fact_check', label: '自动验证日志' },
  { id: 'settings', icon: 'settings', label: '设置' }
]
</script>

<template>
  <aside
    class="bg-light-surface-container-low/50 flex flex-col justify-between min-h-full gap-gutter-lg
           transition-[padding] duration-300"
    :class="collapsed ? 'px-2 pt-gutter-md pb-gutter-lg' : 'px-gutter-lg pt-gutter-md pb-gutter-lg'"
  >
    <div class="flex flex-col gap-gutter-xl">
      <!-- brand + collapse toggle -->
      <div class="flex items-center gap-gutter-sm" :class="collapsed ? 'justify-center' : ''">
        <!-- The mark carries its own white highlight, so it sits directly on
             the surface instead of inside a coloured tile — a blue chip behind
             it would swallow the white ribbon on the S. -->
        <img
          :src="brandMark"
          alt="Snapstrata"
          class="w-11 h-11 shrink-0 select-none"
          draggable="false"
        />
        <div v-if="!collapsed" class="min-w-0 flex-1">
          <span class="font-title text-title-lg text-light-on-surface block leading-tight">Snapstrata</span>
          <span class="font-label text-label-md text-light-on-surface-variant">Rust CAS · VSS</span>
        </div>
        <button
          v-if="!collapsed"
          type="button"
          class="w-7 h-7 rounded-full flex items-center justify-center shrink-0
                 text-light-on-surface-variant hover:bg-light-surface hover:text-light-primary
                 transition-colors duration-state-change"
          title="收起侧栏"
          aria-label="收起侧栏"
          @click="$emit('toggle-collapse')"
        >
          <span class="material-symbols-outlined text-body-md" aria-hidden="true">chevron_left</span>
        </button>
      </div>

      <!-- rail expand button -->
      <button
        v-if="collapsed"
        type="button"
        class="w-9 h-9 mx-auto rounded-full flex items-center justify-center
               text-light-on-surface-variant hover:bg-light-surface hover:text-light-primary
               transition-colors duration-state-change"
        title="展开侧栏"
        aria-label="展开侧栏"
        @click="$emit('toggle-collapse')"
      >
        <span class="material-symbols-outlined text-body-md" aria-hidden="true">chevron_right</span>
      </button>

      <!-- nav -->
      <nav aria-label="功能导航" class="flex flex-col gap-gutter-xs">
        <button
          v-for="it in items"
          :key="it.id"
          type="button"
          class="flex items-center gap-gutter-sm rounded-md text-left
                 transition-colors duration-state-change"
          :class="[
            collapsed ? 'justify-center px-0 py-gutter-sm' : 'px-gutter-md py-gutter-sm',
            active === it.id
              ? 'bg-light-surface text-light-primary shadow-[0_6px_16px_-4px_rgba(15,23,42,0.08)]'
              : 'text-light-on-surface-variant hover:bg-light-surface/80'
          ]"
          :title="collapsed ? it.label : undefined"
          :aria-label="it.label"
          @click="$emit('navigate', it.id)"
        >
          <span class="material-symbols-outlined text-title-md shrink-0" aria-hidden="true">{{ it.icon }}</span>
          <span v-if="!collapsed" class="font-label text-label-lg whitespace-nowrap">{{ it.label }}</span>
        </button>
      </nav>
    </div>

    <!-- CAS savings card: hidden in rail mode, where there is no room -->
    <div
      v-if="!collapsed"
      class="bg-light-surface rounded-xl p-gutter-md shadow-[0_12px_28px_-8px_rgba(15,23,42,0.07)]
             flex flex-col gap-gutter-xs"
    >
      <span class="font-label text-label-md text-light-on-surface-variant">CAS 去重节省空间</span>
      <div class="flex items-baseline justify-between">
        <span class="font-headline text-headline-lg text-light-primary tabular-nums whitespace-nowrap">
          {{ backend.saved || '0 B' }}
        </span>
        <span
          class="font-label text-label-md text-on-success-container bg-success-container
                 px-gutter-sm py-gutter-xs rounded-full tabular-nums"
        >
          -{{ backend.savedPct || 0 }}%
        </span>
      </div>
      <p class="font-label text-label-md text-light-on-surface-variant text-balance">
        {{ backend.snapshotCount || 0 }} 个快照仅占 {{ backend.repoSize || '0 B' }}
      </p>
      <div class="flex items-center gap-gutter-xs pt-gutter-xs">
        <span
          class="material-symbols-outlined text-body-sm text-success"
          aria-hidden="true"
        >lock</span>
        <span class="font-label text-label-sm text-light-on-surface-variant">XChaCha20 加密</span>
      </div>
      <!-- same-volume warning: a disk failure would take the backup with it -->
      <p
        v-if="backend.sameVolume"
        class="font-label text-label-sm text-on-warning-container bg-warning-container
               rounded-DEFAULT px-gutter-sm py-gutter-xs text-balance"
      >
        仓库与系统盘同盘，磁盘损坏会同时丢失
      </p>
    </div>
  </aside>
</template>
