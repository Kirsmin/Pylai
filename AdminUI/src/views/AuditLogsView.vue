<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useMessage } from 'naive-ui'
import { Copy } from '@vicons/tabler'
import { useAuthStore } from '@/stores/auth'
import { ApiError } from '@/utils/http'
import { useUrlFilters } from '@/composables/useUrlFilters'
import PageHeader from '@/components/PageHeader.vue'
import AppPagination from '@/components/AppPagination.vue'
import AppBadge from '@/components/AppBadge.vue'
import DateTimeText from '@/components/DateTimeText.vue'
import StateBlock from '@/components/StateBlock.vue'
import FilterPanel from '@/components/FilterPanel.vue'
import type { AdminAuditLogItem, AuditEventTypeInfo } from '@/types/admin'

const authStore = useAuthStore()
const message = useMessage()

const pageSize = 20
const logs = ref<AdminAuditLogItem[]>([])
const total = ref(0)
const state = ref<'loading' | 'ready' | 'empty' | 'error' | 'forbidden'>('loading')
const errorText = ref('')
const refreshing = ref(false)

const { filters, page, apply } = useUrlFilters(['event', 'user', 'ip', 'result', 'from', 'to'], load)
const cap = computed(() => authStore.capability('auditLogs'))

/* 已启用筛选数量：移动端筛选面板自动展开并显示徽标 */
const activeFilterCount = computed(() =>
  ['event', 'user', 'ip', 'result', 'from', 'to'].filter((key) => !!filters.value[key]).length
)

/* 事件类型由后端目录下发，前端不维护字典 */
const eventTypes = ref<AuditEventTypeInfo[]>([])
const eventTypeOptions = computed(() => {
  const groups: Record<string, { type: 'group'; label: string; key: string; children: any[] }> = {}
  const groupNames: Record<string, string> = {
    auth: '认证与账户',
    registration: '注册与邀请码',
    oauth: 'OAuth2 / OIDC',
    admin: '管理与安全'
  }
  for (const item of eventTypes.value) {
    let group = groups[item.group]
    if (!group) {
      group = { type: 'group', label: groupNames[item.group] || item.group, key: item.group, children: [] }
      groups[item.group] = group
    }
    group.children.push({ label: `${item.label} · ${item.value}`, value: item.value })
  }
  return Object.values(groups)
})

async function loadEventTypes() {
  try {
    const data = await authStore.request<{ eventTypes: AuditEventTypeInfo[] }>('/api/admin/audit-logs/event-types')
    eventTypes.value = data?.eventTypes ?? []
  } catch {
    eventTypes.value = []
  }
}

const eventLabels = computed(() => Object.fromEntries(eventTypes.value.map((item) => [item.value, item.label])))
function eventLabel(type: string) {
  return eventLabels.value[type] || type
}

/* 草稿输入：URL 变化（后退/分享）时回填 */
const userInput = ref(filters.value.user ?? '')
const ipInput = ref(filters.value.ip ?? '')
const fromTo = ref<[number, number] | null>(null)

watch(() => filters.value.user, (v) => { userInput.value = v ?? '' })
watch(() => filters.value.ip, (v) => { ipInput.value = v ?? '' })
watch(() => [filters.value.from, filters.value.to], () => {
  const from = filters.value.from ? Date.parse(filters.value.from) : NaN
  const to = filters.value.to ? Date.parse(filters.value.to) : NaN
  fromTo.value = Number.isNaN(from) || Number.isNaN(to) ? null : [from, to]
}, { immediate: true })

function search() {
  apply({
    user: userInput.value.trim() || null,
    ip: ipInput.value.trim() || null,
    from: fromTo.value?.[0] ? new Date(fromTo.value[0]).toISOString() : null,
    to: fromTo.value?.[1] ? new Date(fromTo.value[1]).toISOString() : null
  })
}

function resetFilters() {
  userInput.value = ''
  ipInput.value = ''
  fromTo.value = null
  apply({ event: null, user: null, ip: null, result: null, from: null, to: null })
}

async function load(f = filters.value, p = page.value) {
  if (logs.value.length === 0) state.value = 'loading'
  else refreshing.value = true
  errorText.value = ''
  try {
    const params = new URLSearchParams({ skip: String((p - 1) * pageSize), take: String(pageSize) })
    if (f.event) params.set('eventType', f.event)
    if (f.user?.trim()) params.set('user', f.user.trim())
    if (f.ip?.trim()) params.set('ip', f.ip.trim())
    if (f.result) params.set('success', f.result)
    if (f.from) params.set('from', f.from)
    if (f.to) params.set('to', f.to)
    const data = await authStore.request<{ total: number; logs: AdminAuditLogItem[] }>(`/api/admin/audit-logs?${params.toString()}`)
    logs.value = data?.logs ?? []
    total.value = data?.total ?? 0
    state.value = logs.value.length > 0 ? 'ready' : 'empty'
  } catch (err) {
    if (err instanceof ApiError && err.status === 403) {
      state.value = 'forbidden'
      logs.value = []
      return
    }
    errorText.value = err instanceof Error ? err.message : '加载失败'
    if (logs.value.length === 0) state.value = 'error'
  } finally {
    refreshing.value = false
  }
}
function reload() { return load(filters.value, page.value) }

function eventTone(type: string): 'success' | 'info' | 'warning' | 'danger' | 'purple' | 'neutral' {
  if (/(Failure|Failed|Denied|Locked|Banned)/.test(type)) return 'danger'
  if (/(Created|Completed|Success|Succeeded|Enabled|Issued|Redeemed|Bound)/.test(type)) return 'success'
  if (/(Deleted|Revoked|Disabled|Unbound)/.test(type)) return 'warning'
  if (/(Client|Authorize|Token|Consent|Discovery|UserInfo|Introspect)/.test(type)) return 'info'
  if (/(Mfa|Confirmation|Admin)/.test(type)) return 'purple'
  return 'neutral'
}

/* ── 详情 Drawer ─────────────────────────────────────── */
const drawerVisible = ref(false)
const current = ref<AdminAuditLogItem | null>(null)

function openDetail(log: AdminAuditLogItem) {
  current.value = log
  drawerVisible.value = true
}

const formattedDetails = computed(() => {
  const details = current.value?.details
  if (!details) return ''
  try {
    return JSON.stringify(JSON.parse(details), null, 2)
  } catch {
    return details
  }
})

async function copyDetails() {
  if (!formattedDetails.value) return
  try {
    await navigator.clipboard.writeText(formattedDetails.value)
    message.success('已复制')
  } catch {
    message.error('复制失败')
  }
}

function filterByUser() {
  const log = current.value
  if (!log) return
  const value = log.userEmail || log.userId
  if (!value) return
  userInput.value = value
  drawerVisible.value = false
  apply({ user: value, event: null, result: null, from: null, to: null })
}
function filterByIp() {
  const log = current.value
  if (!log?.ipAddress) return
  ipInput.value = log.ipAddress
  drawerVisible.value = false
  apply({ ip: log.ipAddress, event: null, result: null, from: null, to: null })
}

onMounted(() => {
  void loadEventTypes()
  void load()
})
</script>

<template>
  <section class="admin-page">
    <PageHeader title="审计日志" :subtitle="cap?.description || '检索认证、管理、OAuth2 与安全事件。'">
      <template #actions>
        <NButton quaternary :loading="refreshing" @click="reload">刷新</NButton>
      </template>
    </PageHeader>

    <FilterPanel :active-count="activeFilterCount">
      <div class="audit-filter-grid">
        <div class="admin-filter-field audit-event-filter">
          <label>事件类型</label>
          <NSelect
            :value="filters.event"
            :options="eventTypeOptions"
            placeholder="全部事件"
            filterable
            clearable
            @update:value="(v: string | null) => apply({ event: v })"
          />
        </div>
        <div class="admin-filter-field">
          <label>用户</label>
          <NInput v-model:value="userInput" clearable placeholder="UID / 用户名 / 邮箱" @keyup.enter="search" />
        </div>
        <div class="admin-filter-field">
          <label>IP 地址</label>
          <NInput v-model:value="ipInput" clearable placeholder="例如 203.0.113.10" @keyup.enter="search" />
        </div>
        <div class="admin-filter-field">
          <label>结果</label>
          <NSelect
            :value="filters.result"
            placeholder="全部结果"
            clearable
            :options="[{ label: '成功', value: 'true' }, { label: '失败', value: 'false' }]"
            @update:value="(v: string | null) => apply({ result: v })"
          />
        </div>
        <div class="admin-filter-field audit-time-filter">
          <label>发生时间</label>
          <NDatePicker v-model:value="fromTo" type="datetimerange" clearable style="width: 100%;" />
        </div>
      </div>
      <div class="admin-filter-actions">
        <NButton quaternary @click="resetFilters">清空筛选</NButton>
        <NButton type="primary" :loading="refreshing" @click="search">查询</NButton>
      </div>
    </FilterPanel>

    <div class="admin-table-wrap">
      <StateBlock v-if="state === 'loading'" state="loading" loading-text="正在加载审计日志…" />
      <StateBlock
        v-else-if="state === 'forbidden'"
        state="forbidden"
        forbidden-text="没有权限查看审计日志"
        description="该能力仅对 max 用户组开放。"
      />
      <StateBlock
        v-else-if="state === 'error'"
        state="error"
        error-text="审计日志加载失败"
        :description="errorText"
        retryable
        @retry="reload"
      />
      <StateBlock
        v-else-if="state === 'empty'"
        state="empty"
        empty-text="当前筛选条件下没有审计记录"
        description="试试调整筛选条件或时间范围。"
      />
      <template v-else>
        <NAlert v-if="errorText" type="error" class="list-error-banner">
          刷新失败：{{ errorText }}（已保留旧数据）
          <NButton size="tiny" quaternary @click="reload">重试</NButton>
        </NAlert>

        <table class="admin-table audit-table">
          <thead>
            <tr>
              <th>事件</th>
              <th>主体</th>
              <th>请求</th>
              <th>IP</th>
              <th>结果</th>
              <th>时间</th>
            </tr>
          </thead>
          <tbody>
            <tr
              v-for="log in logs"
              :key="log.id"
              class="audit-row"
              tabindex="0"
              @click="openDetail(log)"
              @keydown.enter="openDetail(log)"
            >
              <td>
                <div class="audit-event-cell">
                  <AppBadge :tone="eventTone(log.eventType)">{{ eventLabel(log.eventType) }}</AppBadge>
                  <span class="mono small muted">#{{ log.id }}</span>
                </div>
              </td>
              <td>
                <div class="audit-subject">
                  <span>{{ log.userEmail || '系统 / 匿名' }}</span>
                  <span v-if="log.userId" class="mono small muted">{{ log.userId }}</span>
                </div>
              </td>
              <td class="small mono muted">{{ [log.method, log.endpoint].filter(Boolean).join(' ') || '—' }}</td>
              <td class="mono small muted">{{ log.ipAddress || '—' }}</td>
              <td><AppBadge :tone="log.success ? 'success' : 'danger'">{{ log.success ? '成功' : '失败' }}</AppBadge></td>
              <td><DateTimeText :value="log.timestamp" /></td>
            </tr>
          </tbody>
        </table>

        <div class="audit-card-list">
          <button
            v-for="log in logs"
            :key="log.id"
            type="button"
            class="audit-card"
            @click="openDetail(log)"
          >
            <div class="audit-card-head">
              <AppBadge :tone="eventTone(log.eventType)">{{ eventLabel(log.eventType) }}</AppBadge>
              <AppBadge :tone="log.success ? 'success' : 'danger'">{{ log.success ? '成功' : '失败' }}</AppBadge>
            </div>
            <span class="small">{{ log.userEmail || '系统 / 匿名' }} · {{ log.ipAddress || '—' }}</span>
            <span class="small mono muted">{{ [log.method, log.endpoint].filter(Boolean).join(' ') || '—' }}</span>
            <span class="small muted"><DateTimeText :value="log.timestamp" /></span>
          </button>
        </div>

        <AppPagination :page="page" :page-size="pageSize" :total="total" @update:page="(p: number) => apply({}, p)" />
      </template>
    </div>

    <NDrawer v-model:show="drawerVisible" :width="440" placement="right">
      <NDrawerContent v-if="current" :title="eventLabel(current.eventType)" closable body-content-style="padding: 0;">
        <div class="drawer-body">
          <div class="drawer-badges">
            <AppBadge :tone="eventTone(current.eventType)">{{ current.eventType }}</AppBadge>
            <AppBadge :tone="current.success ? 'success' : 'danger'">{{ current.success ? '成功' : '失败' }}</AppBadge>
            <span v-if="current.statusCode" class="mono small muted">HTTP {{ current.statusCode }}</span>
          </div>

          <dl class="drawer-grid">
            <div><dt>记录 ID</dt><dd class="mono">#{{ current.id }}</dd></div>
            <div><dt>时间</dt><dd><DateTimeText :value="current.timestamp" /></dd></div>
            <div>
              <dt>主体</dt>
              <dd>
                {{ current.userEmail || '系统 / 匿名' }}
                <span v-if="current.userId" class="mono muted">（{{ current.userId }}）</span>
              </dd>
            </div>
            <div v-if="current.clientId"><dt>客户端</dt><dd class="mono">{{ current.clientId }}</dd></div>
            <div><dt>请求</dt><dd class="mono">{{ [current.method, current.endpoint].filter(Boolean).join(' ') || '—' }}</dd></div>
            <div><dt>IP 地址</dt><dd class="mono">{{ current.ipAddress || '—' }}</dd></div>
            <div><dt>User-Agent</dt><dd class="ua-text">{{ current.userAgent || '—' }}</dd></div>
          </dl>

          <div class="drawer-quick">
            <NButton size="small" secondary :disabled="!current.userEmail && !current.userId" @click="filterByUser">按此用户筛选</NButton>
            <NButton size="small" secondary :disabled="!current.ipAddress" @click="filterByIp">按此 IP 筛选</NButton>
          </div>

          <div class="drawer-details">
            <div class="drawer-details-head">
              <span>详情</span>
              <NButton size="tiny" quaternary :disabled="!formattedDetails" @click="copyDetails">
                <template #icon><NIcon :component="Copy" /></template>
                复制
              </NButton>
            </div>
            <pre v-if="formattedDetails" class="details-pre">{{ formattedDetails }}</pre>
            <p v-else class="muted small">无附加详情</p>
          </div>
        </div>
      </NDrawerContent>
    </NDrawer>
  </section>
</template>

<style scoped>
.audit-filter-grid {
  display: grid;
  grid-template-columns: minmax(220px, 1.6fr) minmax(160px, .9fr) minmax(170px, 1fr) minmax(130px, .65fr);
  gap: 10px 12px;
  align-items: end;
}
.audit-time-filter { grid-column: span 2; }
.audit-table { min-width: 960px; }
.audit-event-cell, .audit-subject { display: flex; flex-direction: column; gap: 3px; min-width: 0; }
.audit-row { cursor: pointer; }
.audit-row:hover .audit-event-cell :first-child { color: var(--accent); }
.audit-row:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
.list-error-banner { margin-bottom: 10px; }

.audit-card-list { display: none; }

.drawer-body { display: flex; flex-direction: column; gap: 18px; padding: 18px 20px 24px; }
.drawer-badges { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.drawer-grid { display: grid; grid-template-columns: 1fr 1fr; gap: 14px 16px; margin: 0; }
.drawer-grid > div { display: flex; flex-direction: column; gap: 3px; min-width: 0; }
.drawer-grid dt { font-size: 11px; font-weight: 650; color: var(--text-tertiary); }
.drawer-grid dd { margin: 0; font-size: 13px; word-break: break-word; }
.ua-text { font-size: 12px; color: var(--text-secondary); line-height: 1.5; }
.drawer-quick { display: flex; align-items: center; gap: 8px; }
.drawer-details { display: flex; flex-direction: column; gap: 8px; }
.drawer-details-head { display: flex; align-items: center; justify-content: space-between; font-size: 12px; font-weight: 650; color: var(--text-secondary); }
.details-pre {
  margin: 0;
  max-height: 320px;
  overflow: auto;
  padding: 12px;
  border: 1px solid var(--border);
  background: var(--surface-sunken);
  font-family: var(--font-family-mono);
  font-size: 12px;
  line-height: 1.6;
  white-space: pre-wrap;
  word-break: break-word;
}

@media (max-width: 1050px) {
  .audit-filter-grid { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  .audit-time-filter { grid-column: span 2; }
}
@media (max-width: 768px) {
  .audit-table { display: none; }
  .audit-card-list { display: flex; flex-direction: column; gap: 8px; padding: 12px; }
  .audit-card {
    display: flex;
    flex-direction: column;
    gap: 5px;
    padding: 12px 14px;
    border: 1px solid var(--border);
    background: var(--surface);
    color: inherit;
    text-align: left;
    cursor: pointer;
    min-height: 44px;
  }
  .audit-card:active { border-color: var(--accent); }
  .audit-card-head { display: flex; align-items: center; justify-content: space-between; gap: 10px; }
  .drawer-grid { grid-template-columns: 1fr; }
}
@media (max-width: 620px) {
  .audit-filter-grid { grid-template-columns: 1fr; }
  .audit-time-filter { grid-column: auto; }
  .admin-filter-actions :deep(.n-button) { flex: 1; }
}
</style>
