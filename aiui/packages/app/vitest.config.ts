import { defineConfig } from 'vitest/config'
import vue from '@vitejs/plugin-vue'
import { resolve } from 'path'

export default defineConfig({
  plugins: [vue()],
  resolve: {
    alias: {
      'virtual:aiui-native.css': resolve(__dirname, 'src/__tests__/fixtures/native-unit.css'),
      '@aiui/app': resolve(__dirname, 'src'),
      '@': resolve(__dirname, 'src'),
      '@aiui/core': resolve(__dirname, '../core/src'),
    },
  },
  test: {
    globals: true,
    environment: 'happy-dom',
    exclude: ['e2e/**', 'node_modules/**'],
  },
})
