<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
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
    if (!res) throw new Error('加载失败')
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

const tiles = computed(() => {
  const d = data.value
  if (!d) return []
  return [
    { label: '用户', value: d.counts.users, route: '/users', warn: false },
    { label: '应用', value: d.counts.clients, route: '/clients', warn: false },
    { label: '活跃封禁', value: d.attention.activeBans, route: '/security/bans', warn: d.attention.activeBans > 0 },
    { label: '24H 登录', value: d.loginSuccesses24h, route: '/security/audit', warn: false }
  ]
})

const systemItems = computed(() => {
  const system = data.value?.system
  if (!system) return []
  const label: Record<string, string> = { database: '数据库', redis: 'Redis', smtp: 'SMTP' }
  const statusLabel: Record<string, string> = { ok: '正常', error: '故障', disabled: '未启用' }
  return (['database', 'redis', 'smtp'] as const).map((key) => ({
    key,
    label: label[key],
    text: statusLabel[system[key]] ?? system[key],
    tone: system[key] === 'ok' ? 'ok' : system[key] === 'error' ? 'bad' : 'off'
  }))
})

const trendPoints = computed(() => data.value?.loginTrend ?? [])
const trendMax = computed(() => Math.max(1, ...trendPoints.value.flatMap((p) => [p.successes, p.failures])))

const CHART_W = 560
const CHART_H = 104
const CHART_P = 8

function chartXY(index: number, value: number): [number, number] {
  const n = trendPoints.value.length
  const x = n <= 1 ? CHART_W / 2 : CHART_P + (index * (CHART_W - CHART_P * 2)) / (n - 1)
  const y = CHART_H - CHART_P - (value / trendMax.value) * (CHART_H - CHART_P * 2)
  return [Math.round(x * 10) / 10, Math.round(y * 10) / 10]
}

function linePoints(key: 'successes' | 'failures'): string {
  return trendPoints.value.map((p, i) => chartXY(i, p[key]).join(',')).join(' ')
}

const successArea = computed(() => {
  const pts = trendPoints.value.map((p, i) => chartXY(i, p.successes))
  if (!pts.length) return ''
  const first = pts[0]!
  const last = pts[pts.length - 1]!
  return `M ${first[0]},${CHART_H - CHART_P} L ${pts.map((p) => p.join(',')).join(' L ')} L ${last[0]},${CHART_H - CHART_P} Z`
})

const recentEvents = computed(() => (data.value?.recentEvents ?? []).slice(0, 5))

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
    <PageHeader title="概览">
      <template #actions>
        <AppBadge :tone="groupTone(authStore.group)">{{ authStore.group }}</AppBadge>
        <NButton v-if="state === 'ready'" size="small" quaternary :loading="refreshing" @click="reload">刷新</NButton>
      </template>
    </PageHeader>

    <StateBlock v-if="state === 'loading'" state="loading" />
    <StateBlock v-else-if="state === 'error'" state="error" :description="errorText" retryable @retry="reload" />

    <div v-else-if="state === 'forbidden'" class="admin-panel account-panel rise-in">
      <div class="admin-panel-header"><h3 class="admin-panel-title">当前账户</h3></div>
      <div class="admin-panel-body account-body">
        <div class="account-line">
          <strong class="account-name truncate">{{ authStore.displayName }}</strong>
          <AppBadge :tone="groupTone(authStore.group)">{{ authStore.group }}</AppBadge>
        </div>
        <div class="account-actions">
          <NButton v-if="authStore.hasCapability('users')" type="primary" @click="router.push('/users')">用户管理</NButton>
          <NButton @click="router.push('/security/account')">账户安全</NButton>
        </div>
      </div>
    </div>

    <template v-else-if="data">
      <div class="stat-grid">
        <button
          v-for="(tile, index) in tiles"
          :key="tile.label"
          type="button"
          class="stat-tile stagger-item"
          :class="{ warn: tile.warn }"
          :style="{ '--i': index }"
          @click="router.push(tile.route)"
        >
          <span class="stat-value mono">{{ tile.value }}</span>
          <span class="stat-label micro-label">{{ tile.label }}</span>
        </button>
      </div>

      <button
        v-if="!data.attention.mfaConfigured"
        type="button"
        class="mfa-strip rise-in"
        @click="router.push('/security/account')"
      >
        <span class="strip-dot" />
        <span class="strip-text">当前账户未配置 MFA</span>
        <span class="strip-go">去配置</span>
      </button>

      <div class="admin-panel rise-in">
        <div class="admin-panel-header">
          <h3 class="admin-panel-title">登录趋势</h3>
          <span class="muted small mono">24H 成功 {{ data.loginSuccesses24h }} · 失败 {{ data.attention.loginFailures24h }}</span>
        </div>
        <div class="trend-body">
          <template v-if="trendPoints.length">
            <svg class="trend-svg" :viewBox="`0 0 ${CHART_W} ${CHART_H}`" preserveAspectRatio="none" role="img" aria-label="最近 7 天登录趋势">
              <path :d="successArea" class="trend-area" />
              <polyline :points="linePoints('successes')" class="trend-line success" />
              <polyline :points="linePoints('failures')" class="trend-line failure" />
            </svg>
            <div class="trend-dates mono">
              <span v-for="p in trendPoints" :key="p.date">{{ p.date.slice(5) }}</span>
            </div>
            <div class="trend-legend">
              <span class="legend-item"><i class="legend-swatch success" />成功</span>
              <span class="legend-item"><i class="legend-swatch failure" />失败</span>
            </div>
          </template>
          <p v-else class="muted small trend-empty">暂无登录数据</p>
        </div>
      </div>

      <div class="system-strip rise-in">
        <span class="micro-label">系统</span>
        <span v-for="item in systemItems" :key="item.key" class="system-item">
          <i class="system-dot" :data-tone="item.tone" />
          {{ item.label }}
          <span class="system-text" :data-tone="item.tone">{{ item.text }}</span>
        </span>
      </div>

      <div class="admin-panel rise-in">
        <div class="admin-panel-header">
          <h3 class="admin-panel-title">最近事件</h3>
          <NButton size="small" quaternary @click="router.push('/security/audit')">全部</NButton>
        </div>
        <div class="event-list">
          <button
            v-for="event in recentEvents"
            :key="event.id"
            type="button"
            class="event-row"
            @click="router.push('/security/audit')"
          >
            <AppBadge :tone="eventTone(event.eventType)">{{ eventLabel(event.eventType) }}</AppBadge>
            <span class="event-subject truncate">{{ event.userEmail || '系统' }}</span>
            <DateTimeText :value="event.timestamp" />
          </button>
          <p v-if="!recentEvents.length" class="muted small event-empty">暂无记录</p>
        </div>
      </div>
    </template>
  </section>
</template>

<style scoped>
.stat-grid {
  display: grid;
  grid-template-columns: repeat(4, 1fr);
  gap: var(--gap);
}
.stat-tile {
  position: relative;
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 6px;
  padding: 16px;
  border: 1px solid var(--border);
  background: var(--surface);
  color: inherit;
  text-align: left;
  cursor: pointer;
  transition: border-color var(--transition-fast), background var(--transition-fast);
}
.stat-tile::before {
  content: '';
  position: absolute;
  top: 0;
  left: 0;
  width: 24px;
  height: 2px;
  background: var(--accent);
  transition: width var(--duration-base) var(--easing-standard);
}
.stat-tile:hover { border-color: var(--border-strong); background: var(--surface-hover); }
.stat-tile:hover::before { width: 48px; }
.stat-tile.warn::before { background: var(--warning); }
.stat-value { font-size: var(--font-size-display); line-height: var(--line-height-display); font-weight: 700; }
.stat-tile.warn .stat-value { color: var(--warning); }

.mfa-strip {
  display: flex;
  align-items: center;
  gap: 10px;
  min-height: 44px;
  padding: 10px 14px;
  border: 1px solid color-mix(in srgb, var(--warning) 36%, var(--border));
  background: var(--warning-soft);
  color: var(--text-primary);
  font-size: 13px;
  text-align: left;
  cursor: pointer;
  transition: border-color var(--transition-fast);
}
.mfa-strip:hover { border-color: var(--warning); }
.strip-dot { width: 8px; height: 8px; background: var(--warning); flex-shrink: 0; }
.strip-text { flex: 1; min-width: 0; }
.strip-go { color: var(--warning); font-weight: 650; flex-shrink: 0; }

.trend-body { padding: 14px 16px 12px; }
.trend-svg { display: block; width: 100%; height: 104px; }
.trend-area { fill: color-mix(in srgb, var(--accent-graph) 12%, transparent); }
.trend-line { fill: none; stroke-width: 2; vector-effect: non-scaling-stroke; }
.trend-line.success { stroke: var(--accent-graph); }
.trend-line.failure { stroke: var(--danger); stroke-width: 1.5; }
.trend-dates {
  display: flex;
  justify-content: space-between;
  margin-top: 6px;
  font-size: var(--font-size-micro);
  color: var(--text-tertiary);
}
.trend-legend {
  display: flex;
  gap: 16px;
  margin-top: 10px;
  padding-top: 10px;
  border-top: 1px solid var(--divider);
  font-size: 12px;
  color: var(--text-secondary);
}
.legend-item { display: inline-flex; align-items: center; gap: 6px; }
.legend-swatch { width: 10px; height: 2px; }
.legend-swatch.success { background: var(--accent-graph); }
.legend-swatch.failure { background: var(--danger); }
.trend-empty { margin: 0; padding: 24px 0; text-align: center; }

.system-strip {
  display: flex;
  align-items: center;
  gap: 18px;
  flex-wrap: wrap;
  padding: 10px 14px;
  border: 1px solid var(--border);
  background: var(--surface);
  font-size: 12px;
  color: var(--text-secondary);
}
.system-item { display: inline-flex; align-items: center; gap: 6px; }
.system-dot { width: 7px; height: 7px; border-radius: 50%; }
.system-dot[data-tone='ok'] { background: var(--accent); }
.system-dot[data-tone='bad'] { background: var(--danger); }
.system-dot[data-tone='off'] { background: var(--border-strong); }
.system-text[data-tone='bad'] { color: var(--danger); font-weight: 650; }

.event-list { padding: 4px 8px; }
.event-row {
  display: flex;
  align-items: center;
  gap: 12px;
  width: 100%;
  min-height: 44px;
  padding: 8px 10px;
  border: 0;
  background: transparent;
  color: inherit;
  text-align: left;
  cursor: pointer;
  transition: background var(--transition-fast);
}
.event-row:hover { background: var(--surface-hover); }
.event-subject { flex: 1; min-width: 0; font-size: 13px; }
.event-empty { margin: 0; padding: 16px 10px; }

.account-body { display: flex; flex-direction: column; gap: 14px; }
.account-line { display: flex; align-items: center; gap: 10px; min-width: 0; }
.account-name { font-size: 16px; }
.account-actions { display: flex; gap: 8px; flex-wrap: wrap; }

@media (max-width: 768px) {
  .stat-grid { grid-template-columns: 1fr 1fr; gap: 10px; }
  .stat-tile { padding: 14px; }
  .stat-value { font-size: 24px; line-height: 30px; }
  .event-row :deep(.mono) { display: none; }
}
</style>