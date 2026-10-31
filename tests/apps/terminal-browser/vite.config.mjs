import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import { resolve } from 'node:path'
export default defineConfig({ root: resolve('fixture'), plugins: [vue()],
  resolve: { alias: [
    { find: '@/composables/useNavSounds', replacement: resolve('fixture/sounds.js') },
    { find: '@', replacement: resolve('src') },
  ] }, build: { outDir: resolve('terminal-dist'), emptyOutDir: true },
})
