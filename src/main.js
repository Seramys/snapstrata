import { createApp } from 'vue'
import './style.css'
import App from './App.vue'
import TrayMenu from './TrayMenu.vue'

/**
 * One entry point, two windows.
 *
 * The tray menu is a separate borderless window (`?tray=1`) that renders only
 * the menu — it must not boot the whole app, or it would spin up the router,
 * the backend bridge and the scheduler twice.
 */
const isTray = new URLSearchParams(window.location.search).get('tray') === '1'

if (isTray) {
  document.body.classList.add('tray-window')
  createApp(TrayMenu).mount('#app')
} else {
  createApp(App).mount('#app')
}