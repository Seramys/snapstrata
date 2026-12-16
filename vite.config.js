import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

// Tauri expects a fixed port and no clearing of the terminal
export default defineConfig({
  plugins: [vue()],
  // Tauri loads the bundle from a custom protocol; relative URLs work there
  // and in a plain browser alike.
  base: './',
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: { ignored: ['**/src-tauri/**'] }
  },
  build: {
    target: 'chrome105',
    minify: 'esbuild',
    sourcemap: false
  }
})
