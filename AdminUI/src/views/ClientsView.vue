<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { useMessage } from 'naive-ui'
import { useAuthStore } from '@/stores/auth'
import { ApiError } from '@/utils/http'
import { useUrlFilters } from '@/composables/useUrlFilters'
import {
  generateSecret, grantTypeOptions, isValidHomepage, isValidRedirectUri,
  normalizeValues, permissionOptions, scopeOptions
} from '@/utils/client'
import PageHeader from '@/components/PageHeader.vue'
import AppPagination from '@/components/AppPagination.vue'
import AppBadge from '@/components/AppBadge.vue'
import StateBlock from '@/components/StateBlock.vue'
import FilterPanel from '@/components/FilterPanel.vue'
import type { AdminClientItem, AdminClientListResponse } from '@/types/admin'

const authStore = useAuthStore()
const message = useMessage()
const router = useRouter()

const pageSize = 20
const clients = ref<AdminClientItem[]>([])
const total = ref(0)
const state = ref<'loading' | 'ready' | 'empty' | 'error' | 'forbidden'>('loading')
const errorText = ref('')
const refreshing = ref(false)

const { filters, page, apply } = useUrlFilters(['q', 'type', 'status'], load)

/* 已启用筛选数量：移动端筛选面板自动展开并显示徽标 */
const activeFilterCount = computed(() =>
  ['q', 'type', 'status'].filter((key) => !!filters.value[key]).length
)
const cap = computed(() => authStore.capability('clients'))
function endpointAllowed(method: string, path: string) {
  return cap.value?.endpoints.some((endpoint) => endpoint.method === method && endpoint.path === path) ?? false
}

const qInput = ref(filters.value.q ?? '')
watch(() => filters.value.q, (v) => { qInput.value = v ?? '' })

const typeOptions = [
  { label: '机密', value: 'confidential' },
  { label: '公开', value: 'public' }
]
function typeLabel(type: string) {
  return normalizeClientType(type) === 'Public' ? '公开' : '机密'
}
const statusOptions = [
  { label: '启用', value: 'enabled' },
  { label: '已禁用', value: 'disabled' }
]

async function load(f = filters.value, p = page.value) {
  if (clients.value.length === 0) state.value = 'loading'
  else refreshing.value = true
  errorText.value = ''
  try {
    const params = new URLSearchParams({ skip: String((p - 1) * pageSize), take: String(pageSize) })
    if (f.q?.trim()) params.set('search', f.q.trim())
    if (f.type) params.set('type', f.type)
    if (f.status) params.set('status', f.status)
    const data = await authStore.request<AdminClientListResponse>(`/api/clients?${params.toString()}`)
    clients.value = data?.items ?? []
    total.value = data?.total ?? 0
    state.value = clients.value.length > 0 ? 'ready' : 'empty'
  } catch (err) {
    if (err instanceof ApiError && err.status === 403) {
      state.value = 'forbidden'
      clients.value = []
      return
    }
    errorText.value = err instanceof Error ? err.message : '加载失败'
    if (clients.value.length === 0) state.value = 'error'
  } finally {
    refreshing.value = false
  }
}
function reload() { return load(filters.value, page.value) }
function search() { apply({ q: qInput.value.trim() || null }) }
function resetFilters() { qInput.value = ''; apply({ q: null, type: null, status: null }) }

function openClient(client: AdminClientItem) {
  void router.push(`/clients/${encodeURIComponent(client.id)}`)
}

function normalizeClientType(type: string): 'Public' | 'Confidential' {
  return type.toLowerCase() === 'public' ? 'Public' : 'Confidential'
}
function typeTone(type: string): 'warning' | 'info' {
  return normalizeClientType(type) === 'Public' ? 'warning' : 'info'
}

/* ── 新建三步向导 ─────────────────────────────────────── */
interface ClientTemplate {
  key: string
  name: string
  description: string
  type: 'Confidential' | 'Public'
  grantTypes: string[]
  scopes: string[]
  note: string
}

const templates: ClientTemplate[] = [
  {
    key: 'web', name: 'Web 应用',
    description: '服务端渲染或带后端的 Web 应用，可安全保存 Secret。',
    type: 'Confidential',
    grantTypes: ['authorization_code', 'refresh_token'],
    scopes: ['openid', 'profile:basic', 'profile:mail', 'profile:role', 'offline_access'],
    note: '授权码 + 刷新令牌'
  },
  {
    key: 'spa', name: '单页应用（SPA）',
    description: '运行在浏览器内的前端应用，无法安全保存 Secret，需配合 PKCE。',
    type: 'Public',
    grantTypes: ['authorization_code', 'refresh_token'],
    scopes: ['openid', 'profile:basic', 'profile:mail', 'profile:role', 'offline_access'],
    note: '公开类型 · PKCE'
  },
  {
    key: 'native', name: '原生应用',
    description: '桌面或移动端应用，使用系统浏览器完成授权，需配合 PKCE。',
    type: 'Public',
    grantTypes: ['authorization_code', 'refresh_token'],
    scopes: ['openid', 'profile:basic', 'profile:role'],
    note: 'Public · PKCE'
  },
  {
    key: 's2s', name: '服务到服务',
    description: '后端服务间调用，使用 Client 凭据直接换取访问令牌。',
    type: 'Confidential',
    grantTypes: ['client_credentials'],
    scopes: ['profile:role'],
    note: '客户端凭据'
  }
]

interface CreateForm {
  template: string | null
  clientId: string
  displayName: string
  clientSecret: string
  description: string
  homepageUrl: string
  type: 'Confidential' | 'Public'
  scopes: string[]
  grantTypes: string[]
  permissions: string[]
  redirectUris: string[]
  postLogoutRedirectUris: string[]
}

function defaultCreateForm(): CreateForm {
  return {
    template: null,
    clientId: '',
    displayName: '',
    clientSecret: '',
    description: '',
    homepageUrl: '',
    type: 'Confidential',
    scopes: ['openid', 'profile:basic', 'profile:mail', 'profile:role', 'offline_access'],
    grantTypes: ['authorization_code', 'refresh_token'],
    permissions: [],
    redirectUris: [],
    postLogoutRedirectUris: []
  }
}

const createVisible = ref(false)
const createStep = ref(1)
const form = ref<CreateForm>(defaultCreateForm())
const formErrors = ref<Record<string, string>>({})
const saving = ref(false)
const secretVisible = ref(false)

const chosenTemplate = computed(() => templates.find((t) => t.key === form.value.template) ?? null)
const usesAuthorizationCode = computed(() => form.value.grantTypes.includes('authorization_code'))

function openCreate() {
  form.value = defaultCreateForm()
  formErrors.value = {}
  createStep.value = 1
  secretVisible.value = false
  createVisible.value = true
}

function pickTemplate(template: ClientTemplate) {
  form.value.template = template.key
  form.value.type = template.type
  form.value.grantTypes = [...template.grantTypes]
  form.value.scopes = [...template.scopes]
  formErrors.value = {}
}

watch(() => form.value.type, (type) => {
  if (type === 'Public') {
    form.value.clientSecret = ''
    form.value.grantTypes = form.value.grantTypes.filter((grant) => grant !== 'client_credentials')
  }
  formErrors.value = {}
})

watch(createVisible, (visible) => {
  if (visible) return
  form.value.clientSecret = ''
  secretVisible.value = false
  formErrors.value = {}
  createStep.value = 1
})

function genSecret() {
  form.value.clientSecret = generateSecret()
  secretVisible.value = true
  delete formErrors.value.clientSecret
}

async function copySecret() {
  if (!form.value.clientSecret) return
  try {
    await navigator.clipboard.writeText(form.value.clientSecret)
    message.success('客户端密钥已复制')
  } catch {
    message.warning('无法访问剪贴板，请手动复制')
  }
}

function validateIdentity(): boolean {
  const errors = { ...formErrors.value }
  for (const key of ['clientId', 'displayName', 'clientSecret', 'homepageUrl']) delete errors[key]
  const clientId = form.value.clientId.trim()
  if (!clientId) errors.clientId = '客户端 ID 不能为空'
  else if (clientId.length > 128) errors.clientId = '客户端 ID 不能超过 128 个字符'
  if (!form.value.displayName.trim()) errors.displayName = '显示名称不能为空'
  if (form.value.type === 'Confidential' && !form.value.clientSecret.trim()) {
    errors.clientSecret = '机密类型客户端必须提供客户端密钥'
  }
  if (!isValidHomepage(form.value.homepageUrl)) errors.homepageUrl = '主页地址必须是完整的 http:// 或 https:// URL'
  formErrors.value = errors
  return !['clientId', 'displayName', 'clientSecret', 'homepageUrl'].some((key) => errors[key])
}

function validateCallbacks(): boolean {
  const errors = { ...formErrors.value }
  for (const key of ['redirectUris', 'postLogoutRedirectUris']) delete errors[key]
  const invalidRedirect = normalizeValues(form.value.redirectUris).find((uri) => !isValidRedirectUri(uri))
  const invalidLogout = normalizeValues(form.value.postLogoutRedirectUris).find((uri) => !isValidRedirectUri(uri))
  if (invalidRedirect) errors.redirectUris = `非法回调地址：${invalidRedirect}`
  if (invalidLogout) errors.postLogoutRedirectUris = `非法退出回调地址：${invalidLogout}`
  formErrors.value = errors
  return !errors.redirectUris && !errors.postLogoutRedirectUris
}

function validateGrants(): boolean {
  const errors = { ...formErrors.value }
  delete errors.scopes
  delete errors.grantTypes
  if (!form.value.scopes.length) errors.scopes = '至少选择一个授权范围'
  if (!form.value.grantTypes.length) errors.grantTypes = '至少选择一种授权流程'
  if (form.value.type === 'Public' && form.value.grantTypes.includes('client_credentials')) {
    errors.grantTypes = '公开类型客户端不能使用 client_credentials'
  }
  formErrors.value = errors
  return !errors.scopes && !errors.grantTypes
}

function nextStep() {
  if (createStep.value === 2 && !validateIdentity()) return
  if (createStep.value === 3 && !validateCallbacks()) return
  createStep.value = Math.min(3, createStep.value + 1)
}
function previousStep() {
  createStep.value = Math.max(1, createStep.value - 1)
}

function addUri(kind: 'redirect' | 'logout') {
  const target = kind === 'redirect' ? form.value.redirectUris : form.value.postLogoutRedirectUris
  target.push('')
}
function removeUri(kind: 'redirect' | 'logout', index: number) {
  const target = kind === 'redirect' ? form.value.redirectUris : form.value.postLogoutRedirectUris
  target.splice(index, 1)
  delete formErrors.value[kind === 'redirect' ? 'redirectUris' : 'postLogoutRedirectUris']
}

async function save() {
  if (!validateIdentity() || !validateCallbacks() || !validateGrants()) {
    createStep.value = !validateIdentity() ? 2 : !validateCallbacks() ? 3 : 3
    message.error('请修正配置后再创建')
    return
  }
  saving.value = true
  try {
    await authStore.request('/api/clients', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        clientId: form.value.clientId.trim(),
        displayName: form.value.displayName.trim(),
        clientSecret: form.value.type === 'Confidential' ? form.value.clientSecret.trim() : '',
        description: form.value.description.trim(),
        homepageUrl: form.value.homepageUrl.trim(),
        isFajorCertified: false,
        type: form.value.type,
        scopes: normalizeValues(form.value.scopes),
        redirectUris: normalizeValues(form.value.redirectUris),
        postLogoutRedirectUris: normalizeValues(form.value.postLogoutRedirectUris),
        grantTypes: normalizeValues(form.value.grantTypes),
        permissions: normalizeValues(form.value.permissions)
      })
    })
    message.success('应用已创建')
    createVisible.value = false
    await reload()
  } catch (err) {
    message.error(err instanceof Error ? err.message : '创建失败')
  } finally {
    saving.value = false
  }
}

void load()
</script>

<template>
  <section class="admin-page">
    <PageHeader title="OAuth 应用" :subtitle="cap?.description || '管理接入 Pylai 的 OAuth2 / OpenID Connect 应用。'">
      <template #actions>
        <NButton quaternary :loading="refreshing" @click="reload">刷新</NButton>
        <NButton v-if="endpointAllowed('POST', '/api/clients')" type="primary" @click="openCreate">新建应用</NButton>
      </template>
    </PageHeader>

    <FilterPanel :active-count="activeFilterCount">
      <div class="client-filter-grid">
        <div class="admin-filter-field client-search-filter">
          <label>搜索</label>
          <NInput v-model:value="qInput" placeholder="名称或客户端 ID" clearable @keyup.enter="search" />
        </div>
        <div class="admin-filter-field">
          <label>类型</label>
          <NSelect
            :value="filters.type"
            placeholder="全部类型"
            clearable
            :options="typeOptions"
            @update:value="(v: string | null) => apply({ type: v })"
          />
        </div>
        <div class="admin-filter-field">
          <label>状态</label>
          <NSelect
            :value="filters.status"
            placeholder="全部状态"
            clearable
            :options="statusOptions"
            @update:value="(v: string | null) => apply({ status: v })"
          />
        </div>
      </div>
      <div class="admin-filter-actions">
        <NButton quaternary @click="resetFilters">清空筛选</NButton>
        <NButton type="primary" @click="search">查询</NButton>
      </div>
    </FilterPanel>

    <div class="admin-table-wrap">
      <StateBlock v-if="state === 'loading'" state="loading" loading-text="正在加载应用列表…" />
      <StateBlock
        v-else-if="state === 'forbidden'"
        state="forbidden"
        forbidden-text="没有权限查看 OAuth 应用"
        description="该能力仅对 max 用户组开放。"
      />
      <StateBlock
        v-else-if="state === 'error'"
        state="error"
        error-text="应用列表加载失败"
        :description="errorText"
        retryable
        @retry="reload"
      />
      <StateBlock
        v-else-if="state === 'empty'"
        state="empty"
        empty-text="没有符合条件的应用"
        description="试试调整搜索或筛选条件。"
      />
      <template v-else>
        <NAlert v-if="errorText" type="error" class="list-error-banner">
          刷新失败：{{ errorText }}（已保留旧数据）
          <NButton size="tiny" quaternary @click="reload">重试</NButton>
        </NAlert>

        <table class="admin-table client-table">
          <thead>
            <tr>
              <th>应用</th>
              <th>类型</th>
              <th>授权</th>
              <th>回调地址</th>
              <th>状态</th>
            </tr>
          </thead>
          <tbody>
            <tr
              v-for="client in clients"
              :key="client.id"
              class="client-row"
              tabindex="0"
              @click="openClient(client)"
              @keydown.enter="openClient(client)"
            >
              <td>
                <div class="client-cell">
                  <div v-if="client.hasLogo" class="client-logo"><img :src="`/api/clients/${client.id}/logo`" alt="" /></div>
                  <div v-else class="client-logo-placeholder">{{ client.displayName.charAt(0).toUpperCase() || '?' }}</div>
                  <div class="client-cell-copy">
                    <strong class="truncate">{{ client.displayName }}</strong>
                    <span class="mono truncate">{{ client.clientId }}</span>
                  </div>
                </div>
              </td>
              <td><AppBadge :tone="typeTone(client.type)">{{ typeLabel(client.type) }}</AppBadge></td>
              <td class="small muted">{{ client.grantTypes.join(' + ') || '—' }}</td>
              <td class="small mono muted">{{ client.redirectUris[0] || '—' }}</td>
              <td><AppBadge :tone="client.isDisabled ? 'danger' : 'success'">{{ client.isDisabled ? '已禁用' : '启用' }}</AppBadge></td>
            </tr>
          </tbody>
        </table>

        <div class="client-card-list">
          <button
            v-for="client in clients"
            :key="client.id"
            type="button"
            class="client-card"
            @click="openClient(client)"
          >
            <div class="client-card-head">
              <strong class="truncate">{{ client.displayName }}</strong>
              <AppBadge :tone="client.isDisabled ? 'danger' : 'success'">{{ client.isDisabled ? '已禁用' : '启用' }}</AppBadge>
            </div>
            <span class="mono small muted">{{ client.clientId }}</span>
            <span class="small muted">{{ client.grantTypes.join(' + ') || '—' }}</span>
          </button>
        </div>

        <AppPagination :page="page" :page-size="pageSize" :total="total" unit="个" @update:page="(p: number) => apply({}, p)" />
      </template>
    </div>

    <NModal v-model:show="createVisible" :mask-closable="!saving" :close-on-esc="!saving">
      <div class="client-wizard" role="dialog" aria-modal="true" aria-label="新建 OAuth 应用">
        <header class="wizard-header">
          <h2>新建 OAuth 应用</h2>
          <div class="wizard-steps" aria-label="创建步骤">
            <span v-for="step in ['选择模板', '基本信息', '权限与确认']" :key="step" :class="{ active: createStep === ['选择模板', '基本信息', '权限与确认'].indexOf(step) + 1 }">
              {{ step }}
            </span>
          </div>
        </header>

        <main class="wizard-body">
          <section v-if="createStep === 1" class="wizard-section">
            <div class="template-grid">
              <button
                v-for="template in templates"
                :key="template.key"
                type="button"
                :class="['template-card', { active: form.template === template.key }]"
                @click="pickTemplate(template)"
              >
                <strong>{{ template.name }}</strong>
                <span>{{ template.description }}</span>
                <em>{{ template.note }}</em>
              </button>
            </div>
          </section>

          <section v-else-if="createStep === 2" class="wizard-section">
            <div class="form-grid two-col">
              <div class="form-field" :class="{ 'has-error': formErrors.clientId }">
                <span class="field-label required">客户端 ID</span>
                <NInput v-model:value="form.clientId" placeholder="例如 console-web" maxlength="128" />
                <span v-if="formErrors.clientId" class="field-error">{{ formErrors.clientId }}</span>
              </div>
              <div class="form-field" :class="{ 'has-error': formErrors.displayName }">
                <span class="field-label required">显示名称</span>
                <NInput v-model:value="form.displayName" placeholder="例如 Console Web" />
                <span v-if="formErrors.displayName" class="field-error">{{ formErrors.displayName }}</span>
              </div>
            </div>

            <div class="form-field">
              <span class="field-label">类型</span>
              <div class="readonly-value">
                <AppBadge :tone="typeTone(form.type)">{{ form.type }}</AppBadge>
                <span>{{ chosenTemplate?.name }} · {{ typeLabel(form.type) }}类型</span>
              </div>
            </div>

            <div v-if="form.type === 'Confidential'" class="form-field" :class="{ 'has-error': formErrors.clientSecret }">
              <span class="field-label required">客户端密钥</span>
              <div class="secret-input-row">
                <NInput v-model:value="form.clientSecret" :type="secretVisible ? 'text' : 'password'" placeholder="输入或生成安全密钥" />
                <NButton @click="secretVisible = !secretVisible">{{ secretVisible ? '隐藏' : '显示' }}</NButton>
                <NButton @click="genSecret">生成</NButton>
                <NButton :disabled="!form.clientSecret" @click="copySecret">复制</NButton>
              </div>
              <span v-if="formErrors.clientSecret" class="field-error">{{ formErrors.clientSecret }}</span>
            </div>

            <div class="form-grid two-col">
              <div class="form-field" :class="{ 'has-error': formErrors.homepageUrl }">
                <span class="field-label">主页 URL</span>
                <NInput v-model:value="form.homepageUrl" placeholder="https:// 开头的应用主页" />
                <span v-if="formErrors.homepageUrl" class="field-error">{{ formErrors.homepageUrl }}</span>
              </div>
              <div class="form-field">
                <span class="field-label">应用说明</span>
                <NInput v-model:value="form.description" placeholder="用途或负责人" />
              </div>
            </div>

            <div class="form-field" :class="{ 'has-error': formErrors.redirectUris }">
              <div class="field-heading-row">
                <span class="field-label">回调地址</span>
                <NButton size="small" @click="addUri('redirect')">添加</NButton>
              </div>
              <div v-if="form.redirectUris.length" class="uri-editor-list">
                <div v-for="(_, index) in form.redirectUris" :key="`redirect-${index}`" class="uri-editor-row">
                  <NInput v-model:value="form.redirectUris[index]" placeholder="https:// 开头的回调地址" />
                  <NButton quaternary @click="removeUri('redirect', index)">删除</NButton>
                </div>
              </div>
              <span v-if="usesAuthorizationCode && !form.redirectUris.length" class="field-warning">已启用 authorization_code，建议配置回调地址。</span>
              <span v-if="formErrors.redirectUris" class="field-error">{{ formErrors.redirectUris }}</span>
            </div>

            <div class="form-field" :class="{ 'has-error': formErrors.postLogoutRedirectUris }">
              <div class="field-heading-row">
                <span class="field-label">退出回调地址</span>
                <NButton size="small" @click="addUri('logout')">添加</NButton>
              </div>
              <div v-if="form.postLogoutRedirectUris.length" class="uri-editor-list">
                <div v-for="(_, index) in form.postLogoutRedirectUris" :key="`logout-${index}`" class="uri-editor-row">
                  <NInput v-model:value="form.postLogoutRedirectUris[index]" placeholder="https:// 开头的退出回调地址" />
                  <NButton quaternary @click="removeUri('logout', index)">删除</NButton>
                </div>
              </div>
              <span v-if="formErrors.postLogoutRedirectUris" class="field-error">{{ formErrors.postLogoutRedirectUris }}</span>
            </div>
          </section>

          <section v-else class="wizard-section">
            <div class="form-field" :class="{ 'has-error': formErrors.scopes }">
              <span class="field-label required">授权范围</span>
              <NSelect v-model:value="form.scopes" :options="scopeOptions" multiple filterable tag placeholder="选择授权范围" />
              <span v-if="formErrors.scopes" class="field-error">{{ formErrors.scopes }}</span>
            </div>
            <div class="form-field" :class="{ 'has-error': formErrors.grantTypes }">
              <span class="field-label required">授权流程</span>
              <NSelect
                v-model:value="form.grantTypes"
                :options="grantTypeOptions.map((item) => ({ ...item, disabled: item.value === 'client_credentials' && form.type === 'Public' }))"
                multiple
                placeholder="选择授权流程"
              />
              <span v-if="formErrors.grantTypes" class="field-error">{{ formErrors.grantTypes }}</span>
            </div>
            <div class="form-field">
              <span class="field-label">额外权限</span>
              <NSelect v-model:value="form.permissions" :options="permissionOptions" multiple filterable tag placeholder="通常无需配置" />
            </div>

            <div class="review-box">
              <dl>
                <div><dt>客户端 ID</dt><dd class="mono">{{ form.clientId || '—' }}</dd></div>
                <div><dt>类型</dt><dd>{{ form.type }}</dd></div>
                <div><dt>模板</dt><dd>{{ chosenTemplate?.name || '—' }}</dd></div>
                <div><dt>显示名称</dt><dd>{{ form.displayName || '—' }}</dd></div>
                <div><dt>授权范围</dt><dd class="mono">{{ form.scopes.join(', ') || '—' }}</dd></div>
                <div><dt>授权流程</dt><dd class="mono">{{ form.grantTypes.join(', ') || '—' }}</dd></div>
                <div><dt>回调地址</dt><dd>{{ normalizeValues(form.redirectUris).length }} 个</dd></div>
                <div><dt>退出回调地址</dt><dd>{{ normalizeValues(form.postLogoutRedirectUris).length }} 个</dd></div>
              </dl>
            </div>
          </section>
        </main>

        <footer class="wizard-footer">
          <NButton quaternary :disabled="saving" @click="createVisible = false">取消</NButton>
          <div class="wizard-footer-right">
            <NButton v-if="createStep > 1" :disabled="saving" @click="previousStep">上一步</NButton>
            <NButton v-if="createStep < 3" type="primary" :disabled="saving || (createStep === 1 && !form.template)" @click="nextStep">下一步</NButton>
            <NButton v-else type="primary" :loading="saving" @click="save">创建应用</NButton>
          </div>
        </footer>
      </div>
    </NModal>
  </section>
</template>

<style scoped>
.client-filter-grid { display: grid; grid-template-columns: minmax(260px, 2fr) minmax(150px, .7fr) minmax(150px, .7fr); gap: 10px 12px; align-items: end; }
.client-table { min-width: 860px; }
.client-cell { display: flex; align-items: center; gap: 10px; min-width: 0; }
.client-cell-copy { min-width: 0; max-width: 260px; display: flex; flex-direction: column; gap: 1px; }
.client-cell-copy strong { font-size: 13px; font-weight: 650; }
.client-cell-copy span { font-size: 11px; color: var(--text-tertiary); }
.client-logo, .client-logo-placeholder { width: 32px; height: 32px; flex-shrink: 0; border: 1px solid var(--border); background: var(--surface-sunken); }
.client-logo { overflow: hidden; }
.client-logo img { width: 100%; height: 100%; object-fit: contain; }
.client-logo-placeholder { display: flex; align-items: center; justify-content: center; color: var(--text-tertiary); font-weight: 650; }
.client-row { cursor: pointer; }
.client-row:hover .cell-primary, .client-row:hover strong { color: var(--accent); }
.client-row:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
.list-error-banner { margin-bottom: 10px; }

.client-card-list { display: none; }

.client-wizard {
  width: min(880px, calc(100vw - 32px));
  max-height: calc(100vh - 32px);
  display: flex;
  flex-direction: column;
  overflow: hidden;
  border: 1px solid var(--border-strong);
  background: var(--surface);
  color: var(--text-primary);
  box-shadow: var(--shadow-lg);
}
.wizard-header { flex-shrink: 0; display: flex; align-items: center; justify-content: space-between; gap: 16px; padding: 16px 20px; border-bottom: 1px solid var(--border); }
.wizard-header h2 { margin: 0; font-size: 16px; font-weight: 650; }
.wizard-steps { display: flex; align-items: center; gap: 4px; }
.wizard-steps span { padding: 4px 10px; font-size: 12px; color: var(--text-tertiary); }
.wizard-steps span.active { background: var(--accent-soft); color: var(--accent); font-weight: 650; }
.wizard-body { flex: 1; min-height: 0; overflow-y: auto; padding: 22px 24px 26px; }
.wizard-section { display: flex; flex-direction: column; gap: 18px; max-width: 720px; }

.template-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 12px; }
.template-card {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 16px;
  border: 1px solid var(--border);
  background: var(--surface);
  color: inherit;
  text-align: left;
  cursor: pointer;
}
.template-card:hover { border-color: var(--border-strong); background: var(--surface-hover); }
.template-card.active { border-color: var(--accent); box-shadow: inset 0 0 0 1px var(--accent); }
.template-card strong { font-size: 14px; font-weight: 650; }
.template-card span { font-size: 12px; color: var(--text-secondary); line-height: 1.5; }
.template-card em { font-style: normal; font-size: 11px; font-family: var(--font-family-mono); color: var(--accent); }

.form-grid.two-col { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); gap: 14px; }
.readonly-value { min-height: 34px; display: flex; align-items: center; gap: 10px; padding: 6px 10px; border: 1px solid var(--border); background: var(--surface-sunken); color: var(--text-secondary); font-size: 12px; }
.secret-input-row { display: grid; grid-template-columns: minmax(0, 1fr) auto auto auto; gap: 8px; }
.field-heading-row { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
.field-heading-row .field-label { margin-bottom: 0; }
.uri-editor-list { display: flex; flex-direction: column; gap: 8px; margin-top: 10px; }
.uri-editor-row { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: 8px; }
.field-warning { display: block; margin-top: 6px; color: var(--warning); font-size: 12px; }
.review-box { padding: 14px 16px; border: 1px solid var(--border); background: var(--surface-sunken); }
.review-box dl { display: grid; grid-template-columns: 1fr 1fr; gap: 12px 18px; margin: 0; }
.review-box dt { font-size: 11px; color: var(--text-tertiary); }
.review-box dd { margin: 2px 0 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: 12px; }
.wizard-footer { flex-shrink: 0; display: flex; align-items: center; justify-content: space-between; gap: 12px; padding: 12px 20px; border-top: 1px solid var(--border); }
.wizard-footer-right { display: flex; align-items: center; gap: 8px; }

@media (max-width: 768px) {
  .client-filter-grid { grid-template-columns: 1fr 1fr; }
  .client-search-filter { grid-column: 1 / -1; }
  .client-table { display: none; }
  .client-card-list { display: flex; flex-direction: column; gap: 8px; padding: 12px; }
  .client-card {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 12px 14px;
    border: 1px solid var(--border);
    background: var(--surface);
    color: inherit;
    text-align: left;
    cursor: pointer;
    min-height: 44px;
  }
  .client-card-head { display: flex; align-items: center; justify-content: space-between; gap: 10px; }
  .template-grid { grid-template-columns: 1fr; }
  .form-grid.two-col, .review-box dl { grid-template-columns: 1fr; }
  .secret-input-row { grid-template-columns: repeat(3, 1fr); }
  .secret-input-row :deep(.n-input) { grid-column: 1 / -1; }
  .wizard-header { flex-direction: column; align-items: flex-start; gap: 8px; }
  .wizard-body { padding: 16px 14px 20px; }
  .wizard-footer { padding: 10px 14px; }
}
</style>
