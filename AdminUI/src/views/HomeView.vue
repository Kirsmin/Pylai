<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import type { Component } from 'vue'
import {
  Apps, FileSearch, Gauge, ShieldCheck, ShieldLock, Ticket, UserCircle, Users
} from '@vicons/tabler'
import { useAuthStore } from '@/stores/auth'
import { ApiError } from '@/utils/http'
import PageHeader from '@/components/PageHeader.vue'
import AppBadge from '@/components/AppBadge.vue'
import DateTimeText from '@/components/DateTimeText.vue'
import StateBlock from '@/components/StateBlock.vue'
import type { AdminOverviewResponse, AuditEventTypeInfo } from '@/types/admin'

const authStore = useAuthStore()
const router = useRouter()

const CACHE_TTL = 30_000
let cache: { data: AdminOverviewResponse; ts: number } | null = null

const data = ref<AdminOverviewResponse | null>(null)
const eventLabels = ref<Record<string, string>>({})
const state = ref<'loading' | 'ready' | 'error' | 'forbidden'>('loading')
const errorText = ref('')
const refreshing = ref(false)

/* 右侧功能入口图标：按路由 / key 匹配 */
const railIcons: Record<string, Component> = {
  '/': Gauge,
  '/users': Users,
  '/invite-codes': Ticket,
  '/clients': Apps,
  '/bans': ShieldCheck,
  '/audit-logs': FileSearch,
  '/security': ShieldLock
}
function railIcon(route: string): Component {
  return railIcons[route] ?? UserCircle
}

async function loadEventLabels() {
  try {
    const res = await authStore.request<{ eventTypes: AuditEventTypeInfo[] }>('/api/admin/audit-logs/event-types')
    eventLabels.value = Object.fromEntries((res?.eventTypes ?? []).map((item) => [item.value, item.label]))
  } catch {
    eventLabels.value = {}
  }
}

function eventLabel(type: string) {
  return eventLabels.value[type] || type
}

function eventTone(type: string): 'success' | 'info' | 'warning' | 'danger' | 'purple' | 'neutral' {
  if (/(Failure|Failed|Denied|Locked|Banned)/.test(type)) return 'danger'
  if (/(Created|Completed|Success|Succeeded|Enabled|Issued|Redeemed|Bound)/.test(type)) return 'success'
  if (/(Deleted|Revoked|Disabled|Unbound)/.test(type)) return 'warning'
  if (/(Client|Authorize|Token|Consent|Discovery|UserInfo|Introspect)/.test(type)) return 'info'
  if (/(Mfa|Confirmation|Admin)/.test(type)) return 'purple'
  return 'neutral'
}

async function load(force = false) {
  if (data.value) refreshing.value = true
  else state.value = 'loading'
  errorText.value = ''
  try {
    if (!force && cache && Date.now() - cache.ts < CACHE_TTL) {
      data.value = cache.data
      state.value = 'ready'
      return
    }
    const res = await authStore.request<AdminOverviewResponse>('/api/admin/overview')
    if (!res) throw new Error('概览数据为空')
    cache = { data: res, ts: Date.now() }
    data.value = res
    state.value = 'ready'
  } catch (err) {
    if (err instanceof ApiError && err.status === 403) {
      state.value = 'forbidden'
      return
    }
    errorText.value = err instanceof Error ? err.message : '加载失败'
    if (!data.value) state.value = 'error'
  } finally {
    refreshing.value = false
  }
}

function reload() { return load(true) }

const systemItems = computed(() => {
  const system = data.value?.system
  if (!system) return []
  const label: Record<string, string> = { database: '数据库', redis: 'Redis', smtp: 'SMTP' }
  const statusLabel: Record<string, string> = { ok: '正常', error: '故障', disabled: '未配置' }
  return (['database', 'redis', 'smtp'] as const).map((key) => ({
    key,
    label: label[key],
    value: system[key],
    text: statusLabel[system[key]] ?? system[key],
    tone: (system[key] === 'ok' ? 'success' : system[key] === 'error' ? 'danger' : 'neutral') as 'success' | 'danger' | 'neutral'
  }))
})

const attentionItems = computed(() => {
  const attention = data.value?.attention
  if (!attention) return []
  const items: Array<{ text: string; route: string; tone: 'warning' | 'info' }> = []
  if (attention.activeBans > 0) items.push({ text: `${attention.activeBans} 个封禁正在生效`, route: '/bans', tone: 'warning' })
  if (attention.loginFailures24h > 0) items.push({ text: `最近 24 小时 ${attention.loginFailures24h} 次登录失败`, route: '/audit-logs?event=LoginFailure', tone: 'warning' })
  if (!attention.mfaConfigured) items.push({ text: '当前账户尚未配置 MFA', route: '/security', tone: 'info' })
  return items
})

const counts = computed(() => {
  const c = data.value?.counts
  if (!c) return []
  return [
    { label: '用户', value: c.users, route: '/users' },
    { label: '邀请码', value: c.inviteCodes, route: '/invite-codes' },
    { label: 'OAuth 应用', value: c.clients, route: '/clients' }
  ]
})

/* 登录趋势：最近 7 天（含当天）成功 / 失败柱状图 */
const trendMax = computed(() => Math.max(1, ...(data.value?.loginTrend ?? []).flatMap((p) => [p.successes, p.failures])))
const trendPoints = computed(() => data.value?.loginTrend ?? [])
function trendHeight(value: number) {
  return `${Math.max(3, Math.round((value / trendMax.value) * 100))}%`
}
const trendSummary = computed(() => {
  const d = data.value
  if (!d) return ''
  return `最近 24 小时：成功 ${d.loginSuccesses24h} 次 · 失败 ${d.attention.loginFailures24h} 次`
})

/* 右侧功能入口：概览数据下发的快捷操作；无概览权限时用已授权能力补齐 */
const railItems = computed(() => {
  if (data.value?.quickActions.length) return data.value.quickActions
  return authStore.capabilities.map((item) => ({ key: item.key, label: item.name, route: item.route }))
})

function groupTone(g: string) {
  if (g === 'normal') return 'success'
  if (g === 'admin') return 'info'
  if (g === 'max') return 'purple'
  return 'neutral'
}

onMounted(() => {
  if (authStore.hasCapability('auditLogs')) void loadEventLabels()
  void load()
})
</script>

<template>
  <section class="admin-page">
    <PageHeader title="概览" subtitle="系统状态、需要关注的事项与最近管理事件。">
      <template #actions>
        <AppBadge :tone="groupTone(authStore.group)">{{ authStore.group || 'normal' }}</AppBadge>
        <NButton v-if="state === 'ready'" quaternary :loading="refreshing" @click="reload">刷新</NButton>
      </template>
    </PageHeader>

    <StateBlock v-if="state === 'loading'" state="loading" loading-text="正在加载概览…" />
    <div v-else-if="state === 'forbidden'" class="dashboard-layout">
      <StateBlock
        state="forbidden"
        forbidden-text="没有权限访问管理概览"
        :description="authStore.adminAccess ? '概览数据仅对 max 用户组开放，你仍可使用右侧已授权的模块。' : '该页面仅对 admin / max 用户组开放。'"
      />
      <aside v-if="railItems.length" class="dashboard-rail" aria-label="功能入口">
        <span class="rail-label">功能入口</span>
        <button
          v-for="item in railItems"
          :key="item.key"
          type="button"
          class="rail-item"
          @click="router.push(item.route)"
        >
          <NIcon :component="railIcon(item.route)" />
          <span class="truncate">{{ item.label }}</span>
        </button>
        <button type="button" class="rail-item" @click="router.push('/security')">
          <NIcon :component="railIcon('/security')" />
          <span class="truncate">账户安全</span>
        </button>
      </aside>
    </div>
    <StateBlock
      v-else-if="state === 'error'"
      state="error"
      error-text="概览加载失败"
      :description="errorText"
      retryable
      @retry="reload"
    />

    <div v-else-if="data" class="dashboard-layout">
      <div class="dashboard-main">
        <div class="overview-grid">
          <div class="overview-cell">
            <span class="overview-label">当前账户</span>
            <strong class="overview-value truncate">{{ authStore.displayName }}</strong>
          </div>
          <div v-for="item in systemItems" :key="item.key" class="overview-cell">
            <span class="overview-label">{{ item.label }}</span>
            <strong class="overview-value"><AppBadge :tone="item.tone">{{ item.text }}</AppBadge></strong>
          </div>
        </div>

        <div class="admin-panel">
          <div class="admin-panel-header"><h3 class="admin-panel-title">需要关注</h3></div>
          <div class="panel-body">
            <p v-if="!attentionItems.length" class="muted small attention-ok">暂无需要关注的事项</p>
            <button
              v-for="item in attentionItems"
              :key="item.text"
              type="button"
              class="attention-row"
              @click="router.push(item.route)"
            >
              <span class="attention-dot" :class="item.tone" />
              <span class="attention-text">{{ item.text }}</span>
              <span class="attention-enter">查看</span>
            </button>
          </div>
        </div>

        <div class="admin-panel">
          <div class="admin-panel-header"><h3 class="admin-panel-title">资源</h3></div>
          <div class="count-grid">
            <button v-for="item in counts" :key="item.label" type="button" class="count-cell" @click="router.push(item.route)">
              <strong class="count-value mono">{{ item.value }}</strong>
              <span class="count-label">{{ item.label }}</span>
            </button>
          </div>
        </div>

        <div class="admin-panel">
          <div class="admin-panel-header">
            <h3 class="admin-panel-title">最近 7 天登录趋势</h3>
            <span class="muted small">{{ trendSummary }}</span>
          </div>
          <div class="trend-chart" role="img" :aria-label="`最近 7 天登录趋势，${trendSummary}`">
            <div v-for="p in trendPoints" :key="p.date" class="trend-col">
              <div class="trend-bars">
                <span
                  class="trend-bar success"
                  :style="{ height: trendHeight(p.successes) }"
                  :title="`${p.date} 成功 ${p.successes} 次`"
                />
                <span
                  class="trend-bar failure"
                  :style="{ height: trendHeight(p.failures) }"
                  :title="`${p.date} 失败 ${p.failures} 次`"
                />
              </div>
              <span class="trend-date mono">{{ p.date.slice(5) }}</span>
            </div>
            <p v-if="!trendPoints.length" class="muted small">暂无登录数据</p>
          </div>
          <div class="trend-legend">
            <span class="legend-item"><i class="legend-swatch success" />登录成功</span>
            <span class="legend-item"><i class="legend-swatch failure" />登录失败</span>
          </div>
        </div>

        <div class="admin-panel">
          <div class="admin-panel-header">
            <h3 class="admin-panel-title">最近管理事件</h3>
            <NButton size="small" quaternary @click="router.push('/audit-logs')">全部日志</NButton>
          </div>
          <div class="panel-body event-list">
            <button
              v-for="event in data.recentEvents"
              :key="event.id"
              type="button"
              class="event-row"
              @click="router.push('/audit-logs')"
            >
              <AppBadge :tone="eventTone(event.eventType)">{{ eventLabel(event.eventType) }}</AppBadge>
              <span class="event-subject truncate">{{ event.userEmail || '系统 / 匿名' }}</span>
              <span class="event-end muted small"><DateTimeText :value="event.timestamp" /></span>
            </button>
            <p v-if="!data.recentEvents.length" class="muted small">暂无审计记录</p>
          </div>
        </div>
      </div>

      <aside class="dashboard-rail" aria-label="功能入口">
        <span class="rail-label">功能入口</span>
        <button
          v-for="item in railItems"
          :key="item.key"
          type="button"
          class="rail-item"
          @click="router.push(item.route)"
        >
          <NIcon :component="railIcon(item.route)" />
          <span class="truncate">{{ item.label }}</span>
        </button>
        <button type="button" class="rail-item" @click="router.push('/security')">
          <NIcon :component="railIcon('/security')" />
          <span class="truncate">账户安全</span>
        </button>
      </aside>
    </div>
  </section>
</template>

<style scoped>
.dashboard-layout {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 208px;
  gap: var(--gap);
  align-items: start;
}
.dashboard-main { min-width: 0; display: flex; flex-direction: column; gap: var(--gap); }

/* 右侧功能入口栏 */
.dashboard-rail {
  position: sticky;
  top: calc(var(--header-height) + var(--space-6));
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 10px;
  border: 1px solid var(--border);
  background: var(--surface);
}
.rail-label {
  padding: 2px 8px 8px;
  font-size: 10px;
  font-weight: 700;
  letter-spacing: .08em;
  color: var(--text-tertiary);
}
.rail-item {
  display: flex;
  align-items: center;
  gap: 10px;
  min-height: 44px;
  padding: 8px 10px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--text-secondary);
  font-size: 13px;
  font-weight: 500;
  text-align: left;
  cursor: pointer;
}
.rail-item:hover { border-color: var(--border-strong); background: var(--surface-hover); color: var(--text); }
.rail-item:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }

.overview-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
  border: 1px solid var(--border);
  background: var(--surface);
  overflow: hidden;
}
.overview-cell {
  min-width: 0;
  padding: 14px 16px;
  border-right: 1px solid var(--border);
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.overview-cell:last-child { border-right: 0; }
.overview-label { font-size: 11px; font-weight: 650; color: var(--text-tertiary); }
.overview-value { font-size: 15px; font-weight: 650; }

.panel-body { display: flex; flex-direction: column; padding: 12px 14px; gap: 6px; }
.panel-body p { margin: 0; }

.attention-ok { padding: 8px 2px; }
.attention-row {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 10px 12px;
  border: 1px solid var(--border);
  background: var(--surface);
  color: inherit;
  text-align: left;
  cursor: pointer;
  min-height: 44px;
}
.attention-row:hover { border-color: var(--border-strong); background: var(--surface-hover); }
.attention-dot { width: 8px; height: 8px; flex-shrink: 0; }
.attention-dot.warning { background: var(--warning); }
.attention-dot.info { background: var(--info); }
.attention-text { flex: 1; min-width: 0; font-size: 13px; }
.attention-enter { flex-shrink: 0; font-size: 12px; color: var(--accent); }

.count-grid { display: grid; grid-template-columns: repeat(3, 1fr); }
.count-cell {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 16px;
  border: 0;
  border-right: 1px solid var(--border);
  background: transparent;
  color: inherit;
  text-align: left;
  cursor: pointer;
  min-height: 44px;
}
.count-cell:last-child { border-right: 0; }
.count-cell:hover { background: var(--surface-hover); }
.count-value { font-size: 22px; font-weight: 700; }
.count-label { font-size: 12px; color: var(--text-tertiary); }

/* 登录趋势柱状图 */
.trend-chart {
  display: flex;
  align-items: flex-end;
  gap: 12px;
  height: 140px;
  padding: 16px 18px 8px;
}
.trend-col { flex: 1; min-width: 0; height: 100%; display: flex; flex-direction: column; align-items: center; gap: 6px; }
.trend-bars {
  flex: 1;
  width: 100%;
  max-width: 56px;
  display: flex;
  align-items: flex-end;
  justify-content: center;
  gap: 4px;
  border-bottom: 1px solid var(--border);
}
.trend-bar { flex: 1; max-width: 22px; min-height: 0; }
.trend-bar.success { background: var(--accent); }
.trend-bar.failure { background: var(--danger); }
.trend-date { font-size: 10px; color: var(--text-tertiary); }
.trend-legend {
  display: flex;
  align-items: center;
  gap: 16px;
  padding: 8px 18px 14px;
  border-top: 1px solid var(--divider);
  font-size: 12px;
  color: var(--text-secondary);
}
.legend-item { display: inline-flex; align-items: center; gap: 6px; }
.legend-swatch { width: 10px; height: 10px; }
.legend-swatch.success { background: var(--accent); }
.legend-swatch.failure { background: var(--danger); }

.event-list { padding: 6px 8px; }
.event-row {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 9px 10px;
  border: 0;
  background: transparent;
  color: inherit;
  text-align: left;
  cursor: pointer;
  min-height: 44px;
}
.event-row:hover { background: var(--surface-hover); }
.event-subject { flex: 1; min-width: 0; font-size: 13px; }
.event-end { flex-shrink: 0; }

@media (max-width: 1024px) {
  .dashboard-layout { grid-template-columns: minmax(0, 1fr); }
  .dashboard-rail { position: static; flex-direction: row; flex-wrap: wrap; }
  .rail-label { width: 100%; }
  .rail-item { flex: 1 1 140px; }
}
@media (max-width: 720px) {
  .overview-grid { grid-template-columns: 1fr 1fr; }
  .overview-cell:nth-child(2n) { border-right: 0; }
  .overview-cell { border-bottom: 1px solid var(--border); }
}
@media (max-width: 480px) {
  .overview-grid { grid-template-columns: 1fr; }
  .overview-cell { border-right: 0; }
  .count-grid { grid-template-columns: 1fr; }
  .count-cell { border-right: 0; border-bottom: 1px solid var(--border); }
  .count-cell:last-child { border-bottom: 0; }
}
</style>
