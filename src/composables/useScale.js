/**
 * Fill-width scaling with a variable canvas height.
 *
 * Scale is driven purely by WIDTH, so the canvas always spans the window edge
 * to edge — no side gutters, ever. The canvas height is whatever the window
 * height needs, expressed in design pixels:
 *
 *     scale  = windowWidth / 1440
 *     height = windowHeight / scale      (in design px)
 *
 * On a 1280x720 window: scale 0.889, canvas 1440x810 design px. The layout is
 * the prototype's, and because 810 is close to the design's 900 the top bar
 * and header stay fully visible — nothing is cropped, the vertical space is
 * simply shared out by the normal flex layout.
 *
 * This is the same idea as a browser at a given zoom level: horizontal
 * proportions are fixed, vertical content flows.
 */
import { ref, onMounted, onBeforeUnmount } from 'vue'

export const DESIGN_W = 1440

/** Floor so a very short window does not collapse the layout. */
const MIN_H = 620

const scale = ref(1)
const canvasH = ref(900)

function recompute() {
  const vw = window.innerWidth
  const vh = window.innerHeight

  // width drives the scale — this is what removes the gutters
  const s = vw / DESIGN_W
  scale.value = s
  canvasH.value = Math.max(MIN_H, vh / s)
}

let raf = 0
function onResize() {
  cancelAnimationFrame(raf)
  raf = requestAnimationFrame(recompute)
}

/**
 * Poll the viewport until it stops changing.
 *
 * `resize` only fires when the *webview* reports a new size. A window that is
 * resized from the native side (SetWindowPos, a monitor change, or the
 * startup sizing pass) can leave the CSS viewport at its old value for a
 * moment, and the canvas then renders wider than the window and gets clipped
 * on the right. Watching the actual numbers for a few frames fixes that
 * without guessing a delay.
 */
function watchViewport() {
  let lastW = 0
  let lastH = 0
  let stable = 0
  let ticks = 0

  const tick = () => {
    const w = window.innerWidth
    const h = window.innerHeight
    if (w !== lastW || h !== lastH) {
      lastW = w
      lastH = h
      stable = 0
      recompute()
    } else {
      stable++
    }
    // stop after ~2s of a stable viewport; `resize` covers later changes
    if (stable < 120 && ticks < 600) {
      ticks++
      requestAnimationFrame(tick)
    }
  }
  requestAnimationFrame(tick)
}

export function useScale() {
  onMounted(() => {
    recompute()
    watchViewport()
    window.addEventListener('resize', onResize)
    window.addEventListener('orientationchange', onResize)
  })
  onBeforeUnmount(() => {
    window.removeEventListener('resize', onResize)
    window.removeEventListener('orientationchange', onResize)
    cancelAnimationFrame(raf)
  })
  return { scale, canvasH, DESIGN_W }
}
