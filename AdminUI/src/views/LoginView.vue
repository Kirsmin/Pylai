<script setup lang="ts">
import { onMounted } from 'vue'
import { useAuthStore } from '@/stores/auth'
import { RETURN_TO_KEY } from '@/router'
import LoadingBars from '@/components/LoadingBars.vue'

const authStore = useAuthStore()

function begin() {
  const target = sessionStorage.getItem(RETURN_TO_KEY) || '/'
  sessionStorage.removeItem(RETURN_TO_KEY)
  authStore.startLogin(target)
}

function retry() {
  authStore.loginError = ''
  begin()
}

onMounted(() => {
  if (!authStore.loginError) begin()
})
</script>

<template>
  <div class="login-shell">
    <div class="login-body rise-in">
      <div class="login-brand">
        <span class="brand-mark cut-sm">P</span>
        <span class="brand-name">Pylai Admin</span>
      </div>
      <template v-if="authStore.loginError">
        <p class="login-error" role="alert">{{ authStore.loginError }}</p>
        <button type="button" class="login-retry" @click="retry">重新登录</button>
      </template>
      <template v-else>
        <LoadingBars compact label="正在登录" />
      </template>
    </div>
  </div>
</template>

<style scoped>
.login-shell {
  position: fixed;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 20px;
  background: var(--page-bg);
}
.login-body {
  width: min(100%, 320px);
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 20px;
}
.login-brand {
  display: flex;
  align-items: center;
  gap: 12px;
}
.brand-mark {
  width: 36px;
  height: 36px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  background: var(--ink);
  color: var(--ink-contrast);
  font-family: var(--font-family-mono);
  font-size: 15px;
  font-weight: 700;
}
.brand-name {
  font-size: 17px;
  font-weight: 700;
  letter-spacing: -0.01em;
  color: var(--text-primary);
}
.login-error {
  margin: 0;
  font-size: 13px;
  color: var(--danger);
}
.login-retry {
  min-height: 36px;
  padding: 6px 18px;
  border: 1px solid var(--border-strong);
  background: var(--surface);
  color: var(--text-primary);
  font-size: 13px;
  font-weight: 600;
  cursor: pointer;
  transition: border-color var(--transition-fast), color var(--transition-fast);
}
.login-retry:hover { border-color: var(--accent); color: var(--accent); }
</style>