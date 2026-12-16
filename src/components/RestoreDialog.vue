<script setup>
/**
 * Single-file restore.
 *
 * Shared by the vault drawer and the time-machine page so there is exactly
 * one restore path in the product. Every byte written is verified against its
 * chunk hash by the backend before it lands on disk; this dialog only picks
 * the destination and reports what happened.
 */
import { ref, computed, watch } from 'vue'
import { useBackend } from '../composables/useBackend'

const props = defineProps({
  open: { type: Boolean, default: false },
  snapshotId: { type: String, default: '' },
  filePath: { type: String, default: '' },
  snapshotLabel: { type: String, default: '' }
})
const emit = defineEmits(['close', 'restored'])

const { restoreFile, pickFolder, fmt, isTauri } = useBackend()

const dest = ref('')
const busy = ref(false)
const status = ref('')
const error = ref('')
const written = ref('')

const fileName = computed(() => {
  const parts = (props.filePath || '').split(/[\\/]/)
  return parts[parts.length - 1] || 'file'
})

watch(
  () => props.open,
  (v) => {
    if (v) {
      dest.value = ''
      status.value = ''
      error.value = ''
      written.value = ''
    }
  }
)

async function choose() {
  const picked = await pickFolder('')
  if (picked) {
    dest.value = picked
    status.value = '将恢复到 ' + picked
    error.value = ''
  }
}

async function run() {
  if (busy.value) return
  error.value = ''
  status.value = ''
  busy.value = true
  try {
    const out = await restoreFile(props.snapshotId, props.filePath, dest.value || undefined)
    written.value = out
    status.value = '已恢复并逐块校验：' + out
    emit('restored', out)
  } catch (e) {
    error.value = '恢复失败：' + (e?.message || e)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <div
    v-if="open"
    class="fixed inset-0 z-50 flex items-center justify-center p-gutter-lg"
    style="background: rgba(15,23,42,.32); backdrop-filter: blur(4px)"
    @click.self="emit('close')"
  >
    <div
      class="w-full max-w-lg rounded-xl bg-light-surface p-gutter-lg
             shadow-[0_32px_70px_-20px_rgba(15,23,42,.4)] flex flex-col gap-gutter-md"
      role="dialog"
      aria-modal="true"
      aria-label="恢复文件"
    >
      <div class="flex items-start justify-between gap-gutter-md">
        <div class="min-w-0">
          <span class="font-label text-label-md text-light-primary">单文件恢复 · 逐块校验</span>
          <h2 class="font-headline text-headline-md text-light-on-surface truncate">{{ fileName }}</h2>
        </div>
        <button type="button" class="shrink-0" aria-label="关闭" @click="emit('close')">
          <span class="material-symbols-outlined text-light-on-surface-variant" aria-hidden="true">close</span>
        </button>
      </div>

      <dl class="rounded-lg bg-light-surface-container-low p-gutter-md flex flex-col gap-1">
        <div class="flex gap-gutter-sm">
          <dt class="font-label text-label-md text-light-on-surface-variant w-16 shrink-0">来源快照</dt>
          <dd class="font-mono text-mono-sm text-light-on-surface truncate">{{ snapshotLabel || snapshotId }}</dd>
        </div>
        <div class="flex gap-gutter-sm">
          <dt class="font-label text-label-md text-light-on-surface-variant w-16 shrink-0">原路径</dt>
          <dd class="font-mono text-mono-sm text-light-on-surface break-all">{{ filePath }}</dd>
        </div>
      </dl>

      <div class="flex items-center gap-gutter-sm">
        <span class="material-symbols-outlined text-title-md text-light-on-surface-variant" aria-hidden="true">folder_open</span>
        <span class="font-mono text-mono-sm text-light-on-surface truncate flex-1">
          {{ dest || '未选择（将写到原路径旁，加 .restored 后缀）' }}
        </span>
        <button
          type="button"
          class="px-gutter-sm py-1 rounded-full bg-light-secondary-container
                 text-light-on-secondary-container hover:bg-light-primary hover:text-light-on-primary
                 transition-colors duration-state-change shrink-0"
          @click="choose"
        >
          <span class="font-label text-label-sm">选择文件夹</span>
        </button>
      </div>

      <p v-if="!isTauri" class="font-label text-label-sm text-light-on-surface-variant">
        预览模式：不会真正写盘。
      </p>

      <p v-if="status" class="font-label text-label-md text-light-primary break-all">{{ status }}</p>
      <p v-if="error" class="font-label text-label-md text-light-error break-all">{{ error }}</p>

      <div class="flex gap-gutter-sm pt-gutter-sm">
        <button
          type="button"
          class="flex-1 py-gutter-sm rounded-full bg-light-surface-container font-label text-label-lg"
          @click="emit('close')"
        >
          关闭
        </button>
        <button
          type="button"
          class="flex-1 py-gutter-sm rounded-full bg-light-primary text-light-on-primary font-label text-label-lg
                 shadow-[0_12px_24px_-6px_rgba(0,55,176,0.4)] disabled:opacity-50"
          :disabled="busy"
          @click="run"
        >
          {{ busy ? '恢复中…' : '开始恢复' }}
        </button>
      </div>
    </div>
  </div>
</template>
