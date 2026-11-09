import { createApp } from 'vue'
import { createRouter, createWebHistory } from 'vue-router'
import Fixture from './ViewerFixture.vue'
import '../../src/style.css'
const router = createRouter({ history: createWebHistory(), routes: [{ path: '/:pathMatch(.*)*', component: Fixture }] })
const app = createApp(Fixture)
app.use(router)
void router.isReady().then(() => app.mount('#app'))
