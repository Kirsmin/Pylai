<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { onBeforeRouteLeave, useRoute, useRouter } from 'vue-router'
import { useDialog, useMessage } from 'naive-ui'
import { ArrowLeft } from '@vicons/tabler'
import { useAuthStore } from '@/stores/auth'
import { ApiError } from '@/utils/http'
import {
  generateSecret, grantTypeOptions, isValidHomepage, isValidRedirectUri,
  normalizeValues, permissionOptions, scopeOptions
} from '@/utils/client'
import PageHeader from '@/components/PageHeader.vue'
import AppBadge from '@/components/AppBadge.vue'
import StateBlock from '@/components/StateBlock.vue'
import type { AdminClientItem } from '@/types/admin'

const authStore = useAuthStore()
const message = useMessage()
const dialog = useDialog()
const route = useRoute()
const router = useRouter()

const clientId = computed(() => String(route.params.id ?? ''))
const client = ref<AdminClientItem | null>(null)
const state = ref<'loading' | 'ready' | 'error' | 'forbidden'>('loading')
const errorText = ref('')
const refreshing = ref(false)
const saving = ref(false)

const cap = computed(() => authStore.capability('clients'))
function endpointAllowed(method: string, path: string) {
  return cap.value?.endpoints.some((endpoint) => endpoint.method === method && endpoint.path === path) ?? false
}

const tabs = [
  { key: 'overview', label: '概览' },
  { key: 'auth', label: '授权配置' },
  { key: 'callbacks', label: '回调地址' },
  { key: 'brand', label: '品牌' },
  { key: 'advanced', label: '高级' }
] as const
type TabKey = (typeof tabs)[number]['key']

const activeTab = computed<TabKey>({
  get: () => (tabs.some((t) => t.key === route.query.tab) ? String(route.query.tab) as TabKey : 'overview'),
  set: (value) => { void router.replace({ query: { ...route.query, tab: value === 'overview' ? undefined : value } }) }
})

async function load(silent = false) {
  if (!clientId.value) return
  if (!silent || !client.value) state.value = 'loading'
  else refreshing.value = true
  errorText.value = ''
  try {
    const data = await authStore.request<AdminClientItem>(`/api/clients/${encodeURIComponent(clientId.value)}`)
    if (!data) throw new Error('应用不存在')
    client.value = data
    state.value = 'ready'
    resetDrafts(data)
  } catch (err) {
    if (err instanceof ApiError && err.status === 403) {
      state.value = 'forbidden'
      return
    }
    if (err instanceof ApiError && err.status === 404) {
      state.value = 'error'
      errorText.value = '该应用不存在或已被删除。'
      return
    }
    errorText.value = err instanceof Error ? err.message : '加载失败'
    if (!client.value) state.value = 'error'
  } finally {
    refreshing.value = false
  }
}

watch(clientId, () => { void load() })
onMounted(() => { void load() })

/* ── 分标签草稿与脏检查 ────────────────────────────────── */
const authDraft = ref({ scopes: [] as string[], grantTypes: [] as string[] })
const callbacksDraft = ref({ redirectUris: [] as string[], postLogoutRedirectUris: [] as string[] })
const brandDraft = ref({ displayName: '', description: '', homepageUrl: '' })
const advancedDraft = ref({ isFajorCertified: false, permissions: [] as string[] })

const dirty = computed<Record<TabKey, boolean>>(() => ({
  overview: false,
  auth: client.value ? JSON.stringify({ scopes: normalizeValues(authDraft.value.scopes), grants: normalizeValues(authDraft.value.grantTypes) })
    !== JSON.stringify({ scopes: normalizeValues(client.value.scopes), grants: normalizeValues(client.value.grantTypes) }) : false,
  callbacks: client.value ? JSON.stringify({ r: normalizeValues(callbacksDraft.value.redirectUris), l: normalizeValues(callbacksDraft.value.postLogoutRedirectUris) })
    !== JSON.stringify({ r: normalizeValues(client.value.redirectUris), l: normalizeValues(client.value.postLogoutRedirectUris) }) : false,
  brand: client.value ? JSON.stringify(brandDraft.value) !== JSON.stringify({
    displayName: client.value.displayName,
    description: client.value.description ?? '',
    homepageUrl: client.value.homepageUrl ?? ''
  }) : false,
  advanced: client.value ? JSON.stringify(advancedDraft.value) !== JSON.stringify({
    isFajorCertified: client.value.isFajorCertified,
    permissions: client.value.permissions.filter((p) => !p.startsWith('endpoint:authorization') && !p.startsWith('endpoint:token') && !p.startsWith('endpoint:end_session') && !p.startsWith('response_type:code'))
  }) : false
}))

function resetDrafts(data: AdminClientItem) {
  authDraft.value = { scopes: [...data.scopes], grantTypes: [...data.grantTypes] }
  callbacksDraft.value = { redirectUris: [...data.redirectUris], postLogoutRedirectUris: [...data.postLogoutRedirectUris] }
  brandDraft.value = { displayName: data.displayName, description: data.description ?? '', homepageUrl: data.homepageUrl ?? '' }
  advancedDraft.value = { isFajorCertified: data.isFajorCertified, permissions: [...data.permissions] }
}

/** 有未保存修改时先确认，确认后丢弃修改并执行动作。 */
function guardDirty(tab: TabKey, action: () => void) {
  if (activeTab.value === tab || !dirty.value[activeTab.value]) {
    action()
    return
  }
  dialog.warning({
    title: '放弃未保存的修改？',
    content: '当前标签页有尚未保存的修改，切换后将丢失。',
    positiveText: '放弃修改',
    negativeText: '继续编辑',
    onPositiveClick: () => {
      if (client.value) resetDrafts(client.value)
      action()
    }
  })
}

function switchTab(tab: TabKey) {
  guardDirty(tab, () => { activeTab.value = tab })
}

onBeforeRouteLeave(() => {
  if (!dirty.value[activeTab.value]) return true
  return new Promise<boolean>((resolve) => {
    dialog.warning({
      title: '放弃未保存的修改？',
      content: '当前标签页有尚未保存的修改，离开后将丢失。',
      positiveText: '放弃修改',
      negativeText: '继续编辑',
      onPositiveClick: () => resolve(true),
      onNegativeClick: () => resolve(false),
      onClose: () => resolve(false)
    })
  })
})

/* ── 保存（PUT 仅提交该标签负责的字段） ────────────────────── */
async function saveTab(tab: 'auth' | 'callbacks' | 'brand' | 'advanced') {
  if (!client.value) return
  const body: Record<string, unknown> = {}
  if (tab === 'auth') {
    if (!authDraft.value.scopes.length || !authDraft.value.grantTypes.length) {
      message.error('授权范围与授权流程均不能为空')
      return
    }
    body.scopes = normalizeValues(authDraft.value.scopes)
    body.grantTypes = normalizeValues(authDraft.value.grantTypes)
  }
  if (tab === 'callbacks') {
    const invalid = [...normalizeValues(callbacksDraft.value.redirectUris), ...normalizeValues(callbacksDraft.value.postLogoutRedirectUris)]
      .find((uri) => !isValidRedirectUri(uri))
    if (invalid) {
      message.error(`非法回调地址：${invalid}`)
      return
    }
    body.redirectUris = normalizeValues(callbacksDraft.value.redirectUris)
    body.postLogoutRedirectUris = normalizeValues(callbacksDraft.value.postLogoutRedirectUris)
  }
  if (tab === 'brand') {
    if (!brandDraft.value.displayName.trim()) {
      message.error('显示名称不能为空')
      return
    }
    if (!isValidHomepage(brandDraft.value.homepageUrl)) {
      message.error('主页地址必须是完整的 http:// 或 https:// URL')
      return
    }
    body.displayName = brandDraft.value.displayName.trim()
    body.description = brandDraft.value.description.trim()
    body.homepageUrl = brandDraft.value.homepageUrl.trim()
  }
  if (tab === 'advanced') {
    body.isFajorCertified = advancedDraft.value.isFajorCertified
    body.permissions = normalizeValues(advancedDraft.value.permissions)
  }

  saving.value = true
  try {
    await authStore.request(`/api/clients/${encodeURIComponent(clientId.value)}`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body)
    })
    message.success('已保存')
    await load(true)
  } catch (err) {
    message.error(err instanceof Error ? err.message : '保存失败')
  } finally {
    saving.value = false
  }
}

/* ── Secret 轮换（独立操作，不在普通编辑内） ─────────────────── */
const rotateVisible = ref(false)
const rotateSecret = ref('')
const rotateVisibleSecret = ref(false)
const rotating = ref(false)

function openRotate() {
  rotateSecret.value = ''
  rotateVisibleSecret.value = false
  rotateVisible.value = true
}
function genRotateSecret() {
  rotateSecret.value = generateSecret()
  rotateVisibleSecret.value = true
}
async function confirmRotate() {
  if (!client.value || !rotateSecret.value.trim()) return
  rotating.value = true
  try {
    await authStore.request(`/api/clients/${encodeURIComponent(clientId.value)}`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ clientSecret: rotateSecret.value.trim() })
    })
    message.success('客户端密钥已轮换')
    rotateVisible.value = false
    await load(true)
  } catch (err) {
    message.error(err instanceof Error ? err.message : '轮换失败')
  } finally {
    rotating.value = false
  }
}

/* ── 状态与删除 ─────────────────────────────────────── */
function toggleDisable() {
  if (!client.value) return
  const target = client.value
  const disabling = !target.isDisabled
  dialog.warning({
    title: disabling ? '禁用应用' : '启用应用',
    content: disabling
      ? `确定禁用“${target.displayName}”吗？禁用后该应用的授权与令牌请求将立即被拒绝。`
      : `确定启用“${target.displayName}”吗？启用后该应用将恢复授权能力。`,
    positiveText: disabling ? '禁用' : '启用',
    negativeText: '取消',
    onPositiveClick: async () => {
      try {
        await authStore.request(`/api/clients/${encodeURIComponent(target.id)}/${disabling ? 'disable' : 'enable'}`, { method: 'PATCH' })
        message.success(disabling ? '应用已禁用' : '应用已启用')
        await load(true)
      } catch (err) {
        message.error(err instanceof Error ? err.message : '操作失败')
      }
    }
  })
}

function confirmDelete() {
  if (!client.value) return
  const target = client.value
  dialog.error({
    title: '删除 OAuth 应用',
    content: `确定删除“${target.displayName}”（${target.clientId}）吗？现有授权集成将立即失效，且无法恢复。`,
    positiveText: '删除',
    negativeText: '取消',
    onPositiveClick: async () => {
      try {
        await authStore.request(`/api/clients/${encodeURIComponent(target.id)}`, { method: 'DELETE' })
        message.success('应用已删除')
        await router.replace('/clients')
      } catch (err) {
        message.error(err instanceof Error ? err.message : '删除失败')
      }
    }
  })
}

/* ── Logo（品牌标签页） ───────────────────────────────── */
const logoFile = ref<File | null>(null)
const logoUploading = ref(false)
function onLogoFile(event: Event) {
  logoFile.value = (event.target as HTMLInputElement).files?.[0] ?? null
}
async function uploadLogo() {
  if (!client.value || !logoFile.value) return
  logoUploading.value = true
  try {
    const body = new FormData()
    body.append('file', logoFile.value)
    await authStore.request(`/api/clients/${encodeURIComponent(clientId.value)}/logo`, { method: 'PUT', body })
    message.success('Logo 已更新')
    logoFile.value = null
    await load(true)
  } catch (err) {
    message.error(err instanceof Error ? err.message : 'Logo 上传失败')
  } finally {
    logoUploading.value = false
  }
}
function confirmDeleteLogo() {
  if (!client.value) return
  dialog.warning({
    title: '删除 Logo',
    content: `确定删除“${client.value.displayName}”的 Logo 吗？`,
    positiveText: '删除',
    negativeText: '取消',
    onPositiveClick: async () => {
      try {
        await authStore.request(`/api/clients/${encodeURIComponent(clientId.value)}/logo`, { method: 'DELETE' })
        message.success('Logo 已删除')
        await load(true)
      } catch (err) {
        message.error(err instanceof Error ? err.message : '删除失败')
      }
    }
  })
}

function addDraftUri(kind: 'redirect' | 'logout') {
  const target = kind === 'redirect' ? callbacksDraft.value.redirectUris : callbacksDraft.value.postLogoutRedirectUris
  target.push('')
}
function removeDraftUri(kind: 'redirect' | 'logout', index: number) {
  const target = kind === 'redirect' ? callbacksDraft.value.redirectUris : callbacksDraft.value.postLogoutRedirectUris
  target.splice(index, 1)
}

function normalizeClientType(type: string): 'Public' | 'Confidential' {
  return type.toLowerCase() === 'public' ? 'Public' : 'Confidential'
}
function typeTone(type: string): 'warning' | 'info' {
  return normalizeClientType(type) === 'Public' ? 'warning' : 'info'
}
const normalizedType = computed(() => (client.value ? normalizeClientType(client.value.type) : 'Confidential'))
</script>

<template>
  <section class="admin-page">
    <PageHeader :title="client?.displayName || '应用详情'" :subtitle="client ? client.clientId : ''">
      <template #actions>
        <NButton quaternary @click="router.push('/clients')">
          <template #icon><NIcon :component="ArrowLeft" /></template>
          返回列表
        </NButton>
        <NButton quaternary :loading="refreshing" :disabled="state !== 'ready'" @click="load(true)">刷新</NButton>
      </template>
    </PageHeader>

    <StateBlock v-if="state === 'loading'" state="loading" loading-text="正在加载应用详情…" />
    <StateBlock
      v-else-if="state === 'forbidden'"
      state="forbidden"
      forbidden-text="没有权限查看该应用"
      description="该能力仅对 max 用户组开放。"
    />
    <StateBlock
      v-else-if="state === 'error'"
      state="error"
      error-text="应用详情加载失败"
      :description="errorText"
      retryable
      @retry="load()"
    />
    <template v-else-if="client">
      <div class="detail-tabs" role="tablist">
        <button
          v-for="tab in tabs"
          :key="tab.key"
          type="button"
          role="tab"
          :aria-selected="activeTab === tab.key"
          :class="['detail-tab', { active: activeTab === tab.key }]"
          @click="switchTab(tab.key)"
        >
          {{ tab.label }}
          <span v-if="dirty[tab.key]" class="dirty-dot" aria-label="有未保存修改" />
        </button>
      </div>

      <div class="admin-panel detail-panel">
        <section v-if="activeTab === 'overview'" class="tab-section">
          <div class="overview-head">
            <div v-if="client.hasLogo" class="client-logo detail-logo"><img :src="`/api/clients/${client.id}/logo`" alt="" /></div>
            <div v-else class="client-logo-placeholder detail-logo">{{ client.displayName.charAt(0).toUpperCase() || '?' }}</div>
            <div class="overview-badges">
              <AppBadge :tone="typeTone(client.type)">{{ normalizeClientType(client.type) }}</AppBadge>
              <AppBadge :tone="client.isDisabled ? 'danger' : 'success'">{{ client.isDisabled ? '已禁用' : '启用' }}</AppBadge>
              <AppBadge v-if="client.isFajorCertified" tone="purple">Fajor 认证</AppBadge>
            </div>
          </div>

          <dl class="admin-detail-grid">
            <div><dt>客户端 ID</dt><dd class="mono">{{ client.clientId }}</dd></div>
            <div><dt>类型</dt><dd>{{ normalizeClientType(client.type) }}</dd></div>
            <div><dt>说明</dt><dd>{{ client.description || '—' }}</dd></div>
            <div><dt>主页</dt><dd><a v-if="client.homepageUrl" :href="client.homepageUrl" target="_blank" rel="noopener">{{ client.homepageUrl }}</a><span v-else>—</span></dd></div>
            <div><dt>授权范围</dt><dd class="mono">{{ client.scopes.join(', ') || '—' }}</dd></div>
            <div><dt>授权流程</dt><dd class="mono">{{ client.grantTypes.join(', ') || '—' }}</dd></div>
          </dl>

          <div class="secret-panel">
            <div class="secret-copy">
              <strong>客户端密钥</strong>
              <span class="muted">后端不会返回现有 Secret。轮换是独立操作，立即生效并使旧 Secret 失效。</span>
            </div>
            <NButton v-if="endpointAllowed('PUT', '/api/clients/{id}')" @click="openRotate">轮换 Secret</NButton>
          </div>

          <div class="danger-panel">
            <div class="danger-copy">
              <strong>危险操作</strong>
              <span class="muted">禁用后立即拒绝该应用的授权与令牌请求；删除后所有授权集成失效且无法恢复。</span>
            </div>
            <div class="danger-actions">
              <NButton v-if="endpointAllowed('PATCH', '/api/clients/{id}/disable') && !client.isDisabled" type="warning" secondary @click="toggleDisable">禁用应用</NButton>
              <NButton v-if="endpointAllowed('PATCH', '/api/clients/{id}/enable') && client.isDisabled" @click="toggleDisable">启用应用</NButton>
              <NButton v-if="endpointAllowed('DELETE', '/api/clients/{id}')" type="error" secondary @click="confirmDelete">删除应用</NButton>
            </div>
          </div>
        </section>

        <section v-else-if="activeTab === 'auth'" class="tab-section">
          <div class="form-field">
            <span class="field-label required">授权范围</span>
            <NSelect v-model:value="authDraft.scopes" :options="scopeOptions" multiple filterable tag placeholder="选择授权范围" />
          </div>
          <div class="form-field">
            <span class="field-label required">授权流程</span>
            <NSelect
              v-model:value="authDraft.grantTypes"
              :options="grantTypeOptions.map((item) => ({ ...item, disabled: item.value === 'client_credentials' && normalizedType === 'Public' }))"
              multiple
              placeholder="选择授权流程"
            />
          </div>
          <div class="tab-actions">
            <NButton type="primary" :loading="saving" :disabled="!dirty.auth" @click="saveTab('auth')">保存修改</NButton>
          </div>
        </section>

        <section v-else-if="activeTab === 'callbacks'" class="tab-section">
          <div class="form-field">
            <div class="field-heading-row">
              <span class="field-label">回调地址</span>
              <NButton size="small" @click="addDraftUri('redirect')">添加</NButton>
            </div>
            <div v-if="callbacksDraft.redirectUris.length" class="uri-editor-list">
              <div v-for="(_, index) in callbacksDraft.redirectUris" :key="`redirect-${index}`" class="uri-editor-row">
                <NInput v-model:value="callbacksDraft.redirectUris[index]" placeholder="https:// 开头的回调地址" />
                <NButton quaternary @click="removeDraftUri('redirect', index)">删除</NButton>
              </div>
            </div>
            <span v-else class="empty-uri">尚未配置</span>
          </div>
          <div class="form-field">
            <div class="field-heading-row">
              <span class="field-label">退出回调地址</span>
              <NButton size="small" @click="addDraftUri('logout')">添加</NButton>
            </div>
            <div v-if="callbacksDraft.postLogoutRedirectUris.length" class="uri-editor-list">
              <div v-for="(_, index) in callbacksDraft.postLogoutRedirectUris" :key="`logout-${index}`" class="uri-editor-row">
                <NInput v-model:value="callbacksDraft.postLogoutRedirectUris[index]" placeholder="https:// 开头的退出回调地址" />
                <NButton quaternary @click="removeDraftUri('logout', index)">删除</NButton>
              </div>
            </div>
            <span v-else class="empty-uri">尚未配置</span>
          </div>
          <div class="tab-actions">
            <NButton type="primary" :loading="saving" :disabled="!dirty.callbacks" @click="saveTab('callbacks')">保存修改</NButton>
          </div>
        </section>

        <section v-else-if="activeTab === 'brand'" class="tab-section">
          <div class="form-grid two-col">
            <div class="form-field">
              <span class="field-label required">显示名称</span>
              <NInput v-model:value="brandDraft.displayName" />
            </div>
            <div class="form-field">
              <span class="field-label">主页 URL</span>
              <NInput v-model:value="brandDraft.homepageUrl" placeholder="https:// 开头的应用主页" />
            </div>
          </div>
          <div class="form-field">
            <span class="field-label">应用说明</span>
            <NInput v-model:value="brandDraft.description" placeholder="用途或负责人" />
          </div>

          <div class="logo-panel">
            <div v-if="client.hasLogo" class="client-logo detail-logo"><img :src="`/api/clients/${client.id}/logo`" alt="" /></div>
            <div v-else class="client-logo-placeholder detail-logo">{{ client.displayName.charAt(0).toUpperCase() || '?' }}</div>
            <div class="logo-actions">
              <input type="file" accept="image/svg+xml,image/png" @change="onLogoFile" />
              <div class="logo-buttons">
                <NButton size="small" :disabled="!logoFile" :loading="logoUploading" @click="uploadLogo">上传 Logo</NButton>
                <NButton v-if="client.hasLogo && endpointAllowed('DELETE', '/api/clients/{id}/logo')" size="small" quaternary type="error" @click="confirmDeleteLogo">删除 Logo</NButton>
              </div>
            </div>
          </div>

          <div class="tab-actions">
            <NButton type="primary" :loading="saving" :disabled="!dirty.brand" @click="saveTab('brand')">保存修改</NButton>
          </div>
        </section>

        <section v-else class="tab-section">
          <div class="setting-line">
            <div>
              <strong>Fajor 认证标记</strong>
              <span class="muted">在授权页面标记该应用为已认证应用，仅对通过内部审核的应用开启。</span>
            </div>
            <NSwitch v-model:value="advancedDraft.isFajorCertified" />
          </div>
          <div class="form-field">
            <span class="field-label">额外权限</span>
            <NSelect v-model:value="advancedDraft.permissions" :options="permissionOptions" multiple filterable tag placeholder="通常无需配置" />
          </div>
          <div class="tab-actions">
            <NButton type="primary" :loading="saving" :disabled="!dirty.advanced" @click="saveTab('advanced')">保存修改</NButton>
          </div>
        </section>
      </div>

      <NModal v-model:show="rotateVisible" :mask-closable="!rotating" :close-on-esc="!rotating">
        <div class="rotate-dialog" role="dialog" aria-modal="true" aria-label="轮换客户端密钥">
          <h3>轮换客户端密钥</h3>
          <p class="rotate-target">
            目标应用：<strong>{{ client.displayName }}</strong>
            <span class="mono muted">{{ client.clientId }}</span>
          </p>
          <NAlert type="warning" :show-icon="false">
            轮换后旧 Secret 立即失效，使用该凭据的集成必须同步更新，否则授权请求将全部失败。
          </NAlert>
          <div class="secret-input-row">
            <NInput v-model:value="rotateSecret" :type="rotateVisibleSecret ? 'text' : 'password'" placeholder="输入或生成新的密钥" />
            <NButton @click="rotateVisibleSecret = !rotateVisibleSecret">{{ rotateVisibleSecret ? '隐藏' : '显示' }}</NButton>
            <NButton @click="genRotateSecret">生成</NButton>
          </div>
          <div class="tab-actions">
            <NButton quaternary :disabled="rotating" @click="rotateVisible = false">取消</NButton>
            <NButton type="primary" :loading="rotating" :disabled="!rotateSecret.trim()" @click="confirmRotate">确认轮换</NButton>
          </div>
        </div>
      </NModal>
    </template>
  </section>
</template>

<style scoped>
.detail-tabs { display: flex; align-items: center; gap: 2px; border-bottom: 1px solid var(--border); }
.detail-tab {
  position: relative;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 9px 16px;
  border: 0;
  border-bottom: 2px solid transparent;
  background: transparent;
  color: var(--text-secondary);
  font-size: 13px;
  cursor: pointer;
}
.detail-tab:hover { color: var(--text-primary); }
.detail-tab.active { color: var(--accent); border-bottom-color: var(--accent); font-weight: 650; }
.dirty-dot { width: 6px; height: 6px; border-radius: 50%; background: var(--warning); }
.detail-panel { padding: 20px; }
.tab-section { display: flex; flex-direction: column; gap: 18px; max-width: 760px; }

.overview-head { display: flex; align-items: center; gap: 12px; }
.client-logo, .client-logo-placeholder { width: 40px; height: 40px; flex-shrink: 0; border: 1px solid var(--border); background: var(--surface-sunken); }
.client-logo { overflow: hidden; }
.client-logo img { width: 100%; height: 100%; object-fit: contain; }
.client-logo-placeholder { display: flex; align-items: center; justify-content: center; color: var(--text-tertiary); font-weight: 650; }
.detail-logo { width: 48px; height: 48px; }
.overview-badges { display: flex; flex-wrap: wrap; gap: 6px; }

.secret-panel, .danger-panel {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 14px 16px;
  border: 1px solid var(--border);
}
.danger-panel { border-color: color-mix(in srgb, var(--danger) 45%, var(--border)); }
.secret-copy, .danger-copy { display: flex; flex-direction: column; gap: 3px; min-width: 0; }
.secret-copy strong, .danger-copy strong { font-size: 13px; font-weight: 650; }
.secret-copy span, .danger-copy span { font-size: 12px; line-height: 1.5; }
.danger-actions { display: flex; align-items: center; gap: 8px; flex-shrink: 0; }

.form-grid.two-col { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); gap: 14px; }
.field-heading-row { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
.field-heading-row .field-label { margin-bottom: 0; }
.uri-editor-list { display: flex; flex-direction: column; gap: 8px; margin-top: 10px; }
.uri-editor-row { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: 8px; }
.empty-uri { display: block; margin-top: 8px; color: var(--text-tertiary); font-size: 12px; }
.tab-actions { display: flex; align-items: center; justify-content: flex-end; gap: 8px; }

.logo-panel { display: flex; align-items: center; gap: 16px; }
.logo-actions { display: flex; flex-direction: column; gap: 8px; min-width: 0; }
.logo-buttons { display: flex; align-items: center; gap: 8px; }

.setting-line { display: flex; align-items: center; justify-content: space-between; gap: 20px; padding: 12px 14px; border: 1px solid var(--border); background: var(--surface-sunken); }
.setting-line > div { display: flex; flex-direction: column; gap: 2px; }
.setting-line strong { font-size: 13px; font-weight: 650; }

.rotate-dialog {
  width: min(520px, calc(100vw - 32px));
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding: 20px;
  border: 1px solid var(--border-strong);
  background: var(--surface);
  color: var(--text-primary);
  box-shadow: var(--shadow-lg);
}
.rotate-dialog h3 { margin: 0; font-size: 15px; font-weight: 650; }
.rotate-target { margin: 0; display: flex; align-items: center; gap: 8px; font-size: 13px; }
.secret-input-row { display: grid; grid-template-columns: minmax(0, 1fr) auto auto; gap: 8px; }

@media (max-width: 720px) {
  .detail-tabs { overflow-x: auto; }
  .detail-panel { padding: 16px 14px; }
  .form-grid.two-col { grid-template-columns: 1fr; }
  .secret-panel, .danger-panel, .logo-panel { flex-direction: column; align-items: stretch; }
  .danger-actions { flex-wrap: wrap; }
  .secret-input-row { grid-template-columns: repeat(2, 1fr); }
  .secret-input-row :deep(.n-input) { grid-column: 1 / -1; }
}
</style>
