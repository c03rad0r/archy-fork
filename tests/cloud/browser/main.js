import { createApp } from 'vue'
import { createRouter, createWebHistory } from 'vue-router'
import SourceLibraries from '../src/components/cloud/SourceLibraries.vue'
import '../src/style.css'
const router = createRouter({ history: createWebHistory(), routes: [{ path: '/', component: SourceLibraries }] })
const app = createApp(SourceLibraries)
app.use(router)
router.isReady().then(() => app.mount('#app'))
