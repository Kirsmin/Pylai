<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { NAlert, NButton, NIcon, NTag } from 'naive-ui'
import { Account } from '@vicons/carbon'
import { useAuthStore } from '@/stores/auth'
import Dock from '@/components/Dock.vue'
import ManageApps from './Home/ManageApps.vue'
import ManageThirdParty from './Home/ManageThirdParty.vue'
import ChangePassword from './Home/ChangePassword.vue'

type Panel = 'overview' | 'apps' | 'thirdParty' | 'password'

const authStore = useAuthStore()
const route = useRoute()
const router = useRouter()
const panel = ref<Panel>('overview')
const passwordCompleted = ref(false)

const displayName = computed(() => authStore.user?.displayName || authStore.user?.name || '')
const groupLabel = computed(() => {
  const labels: Record<string, string> = { normal: '普通用户', admin: '管理员', max: '最高权限' }
  return labels[authStore.user?.group?.toLowerCase() ?? ''] || authStore.user?.group || '普通用户'
})

const externalError = computed(() => {
  const error = typeof route.query.error === 'string' ? route.query.error : ''
  if (error === 'mfa_step_up_required') return '绑定第三方账号需要先完成安全验证，请先通过 MFA 验证后再试。'
  if (error === 'invalid_state') return '第三方登录状态已过期或无效，请重新发起。'
  if (error === 'external_failed') return '第三方账号绑定失败，请重试。'
  return ''
})

function syncPanelFromQuery() {
  if (!authStore.isAuthenticated) {
    if (!passwordCompleted.value) panel.value = 'overview'
    return
  }
  passwordCompleted.value = false
  const target = route.query.panel
  if (target === 'apps' || target === 'thirdParty' || target === 'password') {
    panel.value = target
  } else if (externalError.value) {
    panel.value = 'thirdParty'
  } else {
    panel.value = 'overview'
  }
}

function openPanel(next: Exclude<Panel, 'overview'>) {
  panel.value = next
  if (route.query.panel || route.query.error) {
    router.replace({ path: '/' })
  }
}

function backToOverview() {
  passwordCompleted.value = false
  panel.value = 'overview'
  if (route.query.panel || route.query.error) {
    router.replace({ path: '/' })
  }
}

async function logout() {
  await authStore.logout()
  backToOverview()
}

watch(() => [route.query.panel, route.query.error, authStore.isAuthenticated], syncPanelFromQuery, { immediate: true })
</script>

<template>
  <div class="page-shell home-shell">
    <div class="page-wrapper" :class="{ 'home-wide': panel !== 'overview' }">
      <div class="page-card">
        <div v-if="!authStore.isAuthenticated && !(panel === 'password' && passwordCompleted)" class="home-content">
          <h1 class="home-title">Pylai</h1>
          <p class="home-subtitle">登录以管理你的账户、授权应用与第三方登录方式</p>
          <NButton type="success" dashed class="home-action" @click="router.push('/login')">登录</NButton>
          <NButton type="success" dashed class="home-action" @click="router.push('/register')">注册</NButton>
          <NButton quaternary size="small" @click="router.push('/about')">关于 Pylai</NButton>
        </div>

        <div v-else-if="panel === 'overview'" class="home-content">
          <div class="home-title">
            <NIcon class="home-title-icon" :component="Account" />
            <span>&lt; Pylai &gt;</span>
          </div>
          <p class="home-subtitle">管理 Pylai 通行证</p>
          <div class="account-summary">
            <span class="account-name">{{ displayName }}</span>
            <NTag type="success" size="small" :bordered="false">{{ groupLabel }}</NTag>
            <span v-if="authStore.user?.email" class="account-email">{{ authStore.user.email }}</span>
          </div>
          <NButton type="success" dashed class="home-action" @click="openPanel('apps')">管理已授权应用</NButton>
          <NButton type="success" dashed class="home-action" @click="openPanel('thirdParty')">第三方登录方式</NButton>
          <NButton type="success" dashed class="home-action" @click="openPanel('password')">修改登录密码</NButton>
          <NButton quaternary @click="logout">退出登录</NButton>
        </div>

        <div v-else class="manage-content">
          <NAlert v-if="externalError && panel === 'thirdParty'" type="warning" :bordered="false" class="panel-alert">
            {{ externalError }}
          </NAlert>
          <ManageApps v-if="panel === 'apps'" @back="backToOverview" />
          <ManageThirdParty v-else-if="panel === 'thirdParty'" @back="backToOverview" />
          <ChangePassword
            v-else-if="panel === 'password'"
            @back="backToOverview"
            @completed="passwordCompleted = true"
            @session-expired="backToOverview"
          />
        </div>
      </div>
      <Dock />
    </div>
  </div>
</template>

<style scoped>
.home-shell {
  overflow-y: auto;
}

.home-wide {
  width: min(92%, 520px);
}

.home-content {
  position: relative;
  z-index: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 12px;
  padding: 48px 32px;
  text-align: center;
}

.home-title {
  margin: 0;
  font-weight: 600;
  font-size: 32px;
  color: var(--text-primary);
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
}

.home-title-icon {
  font-size: 32px;
  color: var(--text-primary);
}

.home-subtitle {
  margin: 0 0 8px;
  font-size: 16px;
  line-height: 1.6;
  color: var(--text-tertiary);
}

.home-action {
  width: 100%;
  max-width: 280px;
}

.account-summary {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: center;
  gap: 8px;
  margin-bottom: 8px;
  padding: 12px 16px;
  width: 100%;
  box-sizing: border-box;
  border: 1px dashed var(--input-border);
  border-radius: 12px;
}

.account-name {
  font-weight: 600;
  color: var(--text-primary);
}

.account-email {
  width: 100%;
  font-size: 13px;
  color: var(--text-tertiary);
  overflow-wrap: anywhere;
}

.manage-content {
  position: relative;
  z-index: 1;
  display: flex;
  flex-direction: column;
  gap: 16px;
  padding: 32px;
}

.panel-alert {
  text-align: left;
}

@media (max-width: 640px) {
  .home-content {
    padding: 32px 20px;
  }

  .home-title,
  .home-title-icon {
    font-size: 26px;
  }

  .home-subtitle {
    font-size: 14px;
  }

  .manage-content {
    padding: 24px 16px;
  }
}
</style>
