import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import { resolve } from 'node:path'
export default defineConfig({
  root: resolve('fixture'),
  plugins: [vue()],
  resolve: { alias: { '@': resolve('src') } },
  build: { outDir: resolve('dist'), emptyOutDir: true },
})
