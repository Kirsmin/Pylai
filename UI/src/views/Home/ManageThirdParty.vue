<script setup lang="ts">
import { onMounted, ref, watch } from 'vue'
import { NAlert, NButton, NPopconfirm, NSpin } from 'naive-ui'
import { api, apiFetch, csrfHeaders } from '@/utils/api'

interface ThirdPartyLogin {
  provider: string
  displayName: string
  boundAt: string
}

const props = defineProps<{ initialError?: string }>()
defineEmits<{ back: [] }>()
const logins = ref<ThirdPartyLogin[]>([])
const providers = ref<string[]>([])
const loading = ref(false)
const error = ref(props.initialError || '')
const names: Record<string, string> = { github: 'GitHub', facebook: 'Facebook', microsoft: 'Microsoft' }

watch(() => props.initialError, (value) => {
  if (value) error.value = value
})

async function load() {
  loading.value = true
  try {
    const [loginData, providerData] = await Promise.all([
      api<{ logins: ThirdPartyLogin[] }>('/api/auth/account/external-logins'),
      api<{ providers: string[] }>('/api/auth/external-login/providers')
    ])
    logins.value = loginData.logins || []
    providers.value = providerData.providers || []
  } catch (e) {
    error.value = e instanceof Error ? e.message : '加载失败，请重试'
  } finally {
    loading.value = false
  }
}

function isBound(provider: string) {
  return logins.value.some(l => l.provider.toLowerCase() === provider.toLowerCase())
}

async function bind(provider: string) {
  error.value = ''
  try {
    const res = await apiFetch('/api/auth/external-login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', ...csrfHeaders() },
      body: JSON.stringify({ provider })
    })
    const location = res.headers.get('location')
    if (location) {
      window.location.href = location
      return
    }
    const body = await res.json().catch(() => null)
    error.value = body?.error || '无法发起绑定'
  } catch {
    error.value = '网络错误，请重试'
  }
}

async function unbind(provider: string) {
  try {
    await api(`/api/auth/account/external-logins/${encodeURIComponent(provider.toLowerCase())}`, { method: 'DELETE' })
    await load()
  } catch (e) {
    error.value = e instanceof Error ? e.message : '解绑失败，请重试'
  }
}

onMounted(load)
</script>

<template>
  <div class="manage-header">
    <NButton quaternary size="small" @click="$emit('back')">&lt;- 返回</NButton>
    <span class="manage-title">第三方登录方式</span>
  </div>
  <NAlert v-if="error" type="warning" :bordered="false">{{ error }}</NAlert>
  <div v-if="loading" class="center"><NSpin /></div>
  <div v-else class="list">
    <div v-for="provider in providers" :key="provider" class="row">
      <div class="provider-info">
        <strong>{{ names[provider] || provider }}</strong>
        <small>{{ isBound(provider) ? '已绑定' : '未绑定' }}</small>
      </div>
      <NPopconfirm
        v-if="isBound(provider)"
        positive-text="解绑"
        negative-text="取消"
        @positive-click="unbind(provider)"
      >
        <template #trigger>
          <NButton type="error" dashed size="small">解绑</NButton>
        </template>
        解绑后该第三方凭据将无法登录。
      </NPopconfirm>
      <NButton v-else type="success" dashed size="small" @click="bind(provider)">绑定</NButton>
    </div>
    <div v-if="!providers.length" class="center">暂无可用第三方登录方式</div>
  </div>
</template>

<style scoped>
.manage-header, .row { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
.manage-title { font-size: 18px; font-weight: 600; color: var(--text-primary); }
.center { text-align: center; padding: 32px 0; color: var(--text-secondary); }
.list { display: flex; flex-direction: column; gap: 10px; }
.row { border: 1px dashed var(--input-border); border-radius: 12px; padding: 14px; background: var(--dock-item-hover); }
.provider-info { display: flex; flex-direction: column; gap: 4px; color: var(--text-primary); }
.provider-info small { color: var(--text-tertiary); }
</style>
