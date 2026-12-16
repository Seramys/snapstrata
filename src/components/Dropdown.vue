<script setup>
/**
 * A select that can actually be styled.
 *
 * A native <select> draws its popup with OS chrome: CSS can set the closed
 * control's border and background, but the list that drops down ignores the
 * page's palette entirely (and in WebView2 it renders against a white system
 * surface, which is why it looked unstyled no matter what was applied).
 *
 * This renders the list itself, so every pixel is ours. It keeps the parts of
 * native behaviour that matter: keyboard navigation, Escape, click-outside,
 * and the same `v-model` contract.
 */
import { computed, nextTick, onBeforeUnmount, ref, watch } from 'vue'

const props = defineProps({
  modelValue: { type: [String, Number], default: '' },
  /** [{ value, label, hint? }] */
  options: { type: Array, required: true },
  placeholder: { type: String, default: '请选择' },
  disabled: { type: Boolean, default: false },
  id: { type: String, default: '' }
})
const emit = defineEmits(['update:modelValue', 'change'])

const open = ref(false)
const active = ref(-1)
const root = ref(null)
const listEl = ref(null)

const selected = computed(() =>
  props.options.find((o) => o.value === props.modelValue) || null
)

const selectedIndex = computed(() =>
  props.options.findIndex((o) => o.value === props.modelValue)
)

function toggle() {
  if (props.disabled) return
  open.value = !open.value
  if (open.value) {
    active.value = selectedIndex.value >= 0 ? selectedIndex.value : 0
    nextTick(() => scrollActiveIntoView())
  }
}

function choose(opt) {
  emit('update:modelValue', opt.value)
  emit('change', opt.value)
  open.value = false
}

function close() {
  open.value = false
}

function scrollActiveIntoView() {
  const list = listEl.value
  if (!list) return
  const el = list.children[active.value]
  if (el) el.scrollIntoView({ block: 'nearest' })
}

function onKey(e) {
  if (props.disabled) return
  switch (e.key) {
    case 'Enter':
    case ' ':
      e.preventDefault()
      if (!open.value) {
        open.value = true
        active.value = selectedIndex.value >= 0 ? selectedIndex.value : 0
      } else if (props.options[active.value]) {
        choose(props.options[active.value])
      }
      break
    case 'ArrowDown':
      e.preventDefault()
      if (!open.value) {
        open.value = true
        active.value = selectedIndex.value >= 0 ? selectedIndex.value : 0
      } else {
        active.value = Math.min(props.options.length - 1, active.value + 1)
        nextTick(scrollActiveIntoView)
      }
      break
    case 'ArrowUp':
      e.preventDefault()
      if (open.value) {
        active.value = Math.max(0, active.value - 1)
        nextTick(scrollActiveIntoView)
      }
      break
    case 'Escape':
      if (open.value) {
        e.preventDefault()
        close()
      }
      break
    case 'Tab':
      close()
      break
  }
}

function onDocDown(e) {
  if (root.value && !root.value.contains(e.target)) close()
}

watch(open, (v) => {
  if (v) document.addEventListener('mousedown', onDocDown)
  else document.removeEventListener('mousedown', onDocDown)
})

onBeforeUnmount(() => document.removeEventListener('mousedown', onDocDown))
</script>

<template>
  <div ref="root" class="relative select-none" :class="disabled ? 'opacity-55' : ''">
    <button
      :id="id || undefined"
      type="button"
      role="combobox"
      :aria-expanded="open"
      aria-haspopup="listbox"
      :disabled="disabled"
      class="w-full flex items-center gap-gutter-sm px-3.5 py-2.5 rounded-lg text-left
             border transition-all duration-state-change outline-none"
      :class="open
        ? 'border-light-primary bg-light-surface shadow-[0_0_0_3px_rgba(0,55,176,0.12)]'
        : 'border-light-outline-variant/60 bg-light-surface-container-low hover:border-light-outline'"
      @click="toggle"
      @keydown="onKey"
    >
      <span
        class="flex-1 min-w-0 truncate font-body text-body-md"
        :class="selected ? 'text-light-on-surface' : 'text-light-outline'"
      >
        {{ selected ? selected.label : placeholder }}
      </span>
      <span
        class="material-symbols-outlined text-body-md text-light-on-surface-variant shrink-0
               transition-transform duration-200"
        :class="open ? 'rotate-180' : ''"
        aria-hidden="true"
      >expand_more</span>
    </button>

    <!-- the list: fully ours, so it matches the app instead of the OS -->
    <Transition name="dd">
      <div
        v-if="open"
        ref="listEl"
        role="listbox"
        class="absolute z-40 left-0 right-0 mt-1.5 py-1 rounded-lg overflow-hidden
               bg-light-surface border border-light-outline-variant/60
               shadow-[0_18px_44px_-12px_rgba(15,23,42,0.28)]
               max-h-64 overflow-y-auto scrollbar-none"
      >
        <button
          v-for="(o, i) in options"
          :key="o.value"
          type="button"
          role="option"
          :aria-selected="o.value === modelValue"
          class="w-full flex items-start gap-gutter-sm px-3.5 py-2.5 text-left
                 transition-colors duration-100"
          :class="[
            i === active ? 'bg-light-secondary-container/70' : '',
            o.value === modelValue ? 'text-light-primary' : 'text-light-on-surface'
          ]"
          @mouseenter="active = i"
          @click="choose(o)"
        >
          <span class="flex-1 min-w-0">
            <span class="block font-body text-body-md truncate">{{ o.label }}</span>
            <span
              v-if="o.hint"
              class="block font-label text-label-sm text-light-on-surface-variant truncate mt-0.5"
            >{{ o.hint }}</span>
          </span>
          <span
            v-if="o.value === modelValue"
            class="material-symbols-outlined text-body-md shrink-0 mt-0.5"
            aria-hidden="true"
          >check</span>
        </button>
      </div>
    </Transition>
  </div>
</template>

<style scoped>
/* the list animates from the control, not from nothing */
.dd-enter-active,
.dd-leave-active {
  transition: opacity 140ms cubic-bezier(0.2, 0, 0, 1),
    transform 140ms cubic-bezier(0.2, 0, 0, 1);
}
.dd-enter-from,
.dd-leave-to {
  opacity: 0;
  transform: translateY(-4px) scale(0.985);
}
</style>
