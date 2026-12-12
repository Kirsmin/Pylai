<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { NAlert, NButton, NPopconfirm, NSpin } from 'naive-ui'
import { api } from '@/utils/api'
import type { ScopeInfo } from '@/types/api'

interface AuthorizedApp {
  id: string
  clientId: string
  displayName: string
  description?: string | null
  logoUrl?: string | null
  authorizedAt: string
  scopes: ScopeInfo[]
}

defineEmits<{ back: [] }>()
const apps = ref<AuthorizedApp[]>([])
const loading = ref(false)
const error = ref('')
const failedLogos = ref(new Set<string>())
const expanded = ref(new Set<string>())

function scopeNames(app: AuthorizedApp) {
  return app.scopes.length ? app.scopes.map(s => s.displayName).join(' · ') : '无'
}

function toggle(id: string) {
  const set = expanded.value
  if (set.has(id)) set.delete(id)
  else set.add(id)
}

async function load() {
  loading.value = true
  error.value = ''
  try {
    const data = await api<{ apps: AuthorizedApp[] }>('/api/auth/account/authorized-apps')
    apps.value = data.apps || []
  } catch (e) {
    error.value = e instanceof Error ? e.message : '加载失败，请重试'
  } finally {
    loading.value = false
  }
}

async function revoke(id: string) {
  try {
    await api(`/api/auth/account/authorized-apps/${encodeURIComponent(id)}`, { method: 'DELETE' })
    await load()
  } catch (e) {
    error.value = e instanceof Error ? e.message : '撤销失败，请重试'
  }
}

onMounted(load)
</script>

<template>
  <div class="manage-header">
    <NButton quaternary size="small" @click="$emit('back')">&lt;- 返回</NButton>
    <span class="manage-title">管理已授权应用</span>
  </div>
  <div v-if="loading" class="center"><NSpin /></div>
  <NAlert v-else-if="error" type="error" :bordered="false">{{ error }}</NAlert>
  <div v-else-if="!apps.length" class="empty">暂无已授权应用</div>
  <div v-else class="list">
    <div v-for="app in apps" :key="app.id" class="app-card">
      <div class="row">
        <img
          v-if="app.logoUrl && !failedLogos.has(app.id)"
          :src="app.logoUrl"
          alt=""
          class="logo"
          @error="failedLogos.add(app.id)"
        />
        <strong class="name">{{ app.displayName }}</strong>
        <NPopconfirm positive-text="确定" negative-text="取消" @positive-click="revoke(app.id)">
          <template #trigger>
            <NButton type="error" dashed size="small">撤销授权</NButton>
          </template>
          此操作无法撤销，确定吗？
        </NPopconfirm>
      </div>
      <small class="meta">{{ app.authorizedAt }}</small>
      <div class="description">{{ app.description || '暂无应用描述' }}</div>
      <div class="scopes" :class="{ expanded: expanded.has(app.id) }" @click="toggle(app.id)">
        授权：<span>{{ scopeNames(app) }}</span>
      </div>
    </div>
  </div>
</template>

<style scoped>
.manage-header, .row { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
.manage-title { font-size: 18px; font-weight: 600; color: var(--text-primary); }
.center, .empty { text-align: center; padding: 32px 0; color: var(--text-secondary); }
.list { max-height: 380px; overflow-y: auto; display: flex; flex-direction: column; gap: 12px; padding-right: 2px; }
.app-card { border: 1px dashed var(--success-color-soft); border-radius: 12px; padding: 14px; display: flex; flex-direction: column; gap: 8px; background: var(--dock-item-hover); }
.logo { width: 24px; height: 24px; object-fit: contain; }
.name { flex: 1; min-width: 0; color: var(--text-primary); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.meta { color: var(--text-tertiary); }
.description { font-size: 14px; color: var(--text-secondary); overflow-wrap: anywhere; }
.scopes { font-size: 12px; color: var(--text-secondary); display: flex; gap: 4px; cursor: pointer; }
.scopes span { color: var(--text-primary); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.scopes.expanded span { white-space: normal; overflow: visible; }
</style>
