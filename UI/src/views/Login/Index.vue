<script setup lang="ts">
import { onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useAuthStore } from '@/stores/auth'
import Dock from '@/components/Dock.vue'
import LocalLoginForm from './LocalLoginForm.vue'
import ExternalLogin from './ExternalLogin.vue'

const authStore = useAuthStore()
const route = useRoute()
const router = useRouter()
const returnUrl = ref('')
const externalError = ref('')
const redirecting = ref(false)

function isSafeReturnUrl(url: string): boolean {
  if (url.startsWith('//') || url.startsWith('\\')) return false
  if (/^(javascript|data):/i.test(url)) return false
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(url)) return false
  return url.startsWith('/')
}

function mapExternalError(error: unknown): string {
  if (error === 'external_login_requires_account') return '该第三方账号未绑定任何 Pylaios 账户，请先使用本地账户登录并绑定。'
  if (error === 'mfa_required') return '该账户已启用多因素认证，请继续完成第二因素验证。'
  if (error === 'external_failed') return '第三方登录失败，请重试。'
  if (error === 'mfa_step_up_required') return '绑定第三方账号需要先完成安全验证，请先通过 MFA 验证后再试。'
  if (error === 'invalid_state') return '第三方登录状态已过期或无效，请重新发起。'
  return ''
}

function redirectAuthenticated() {
  if (!authStore.isAuthenticated || redirecting.value) return
  redirecting.value = true
  if (returnUrl.value) {
    window.location.replace(returnUrl.value)
    return
  }
  const query: Record<string, string> = {}
  if (typeof route.query.error === 'string' && route.query.error) query.error = route.query.error
  if (typeof route.query.provider === 'string' && route.query.provider) query.provider = route.query.provider
  router.replace({ path: '/', query })
}

onMounted(() => {
  const ru = route.query.return_url
  if (typeof ru === 'string' && ru && isSafeReturnUrl(ru)) returnUrl.value = ru
  externalError.value = mapExternalError(route.query.error)
  redirectAuthenticated()
})

watch(() => authStore.isAuthenticated, redirectAuthenticated)
</script>

<template>
  <div v-if="!authStore.isAuthenticated && !redirecting" class="page-shell">
    <div class="page-wrapper">
      <div class="page-card">
        <div class="login-content">
          <h1 class="login-title">Pylai!</h1>
          <p class="login-subtitle">登录</p>
          <LocalLoginForm :return-url="returnUrl" />
          <ExternalLogin :initial-error="externalError" />
        </div>
      </div>
      <Dock />
    </div>
  </div>
</template>

<style scoped>
.login-content { position: relative; z-index: 1; display: flex; flex-direction: column; align-items: center; gap: 12px; padding: 48px 32px; text-align: center; }
.login-title { margin: 0; font-weight: 600; font-size: 32px; color: var(--text-primary); display: flex; align-items: center; justify-content: center; gap: 8px; }
.login-subtitle { margin: 0; font-size: 16px; color: var(--text-tertiary); }
</style>
