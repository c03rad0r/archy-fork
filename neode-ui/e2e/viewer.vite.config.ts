import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import path from 'node:path'
// A loopback-only component fixture with no node/backend proxy or app bootstrap.
export default defineConfig({
  plugins: [vue()],
  resolve: { alias: { '@': path.resolve(import.meta.dirname, '../src') } },
  server: { host: '127.0.0.1', port: 8194, strictPort: true, watch: null },
})
