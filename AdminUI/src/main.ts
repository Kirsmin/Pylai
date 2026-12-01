import { createApp } from 'vue'
import { createPinia } from 'pinia'
import naive from 'naive-ui'

import App from './App.vue'
import router from './router'
import { useAuthStore } from './stores/auth'
import './assets/fonts.css'
import './styles/tokens.css'
import './assets/theme.css'
import './assets/admin.css'

async function bootstrap() {
  const app = createApp(App)
  app.use(createPinia())

  const authStore = useAuthStore()
  try {
    await authStore.init()
  } catch {
    // 初始化失败也挂载，由登录页承接。
  }

  app.use(router)
  app.use(naive)
  app.mount('#app')
}

bootstrap()