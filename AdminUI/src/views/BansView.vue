<script setup lang="ts">
import { computed, ref } from 'vue'
import { useDialog, useMessage } from 'naive-ui'
import { useAuthStore } from '@/stores/auth'
import { ApiError } from '@/utils/http'
import { useUrlFilters } from '@/composables/useUrlFilters'
import PageHeader from '@/components/PageHeader.vue'
import AppPagination from '@/components/AppPagination.vue'
import AppBadge from '@/components/AppBadge.vue'
import DateTimeText from '@/components/DateTimeText.vue'
import StateBlock from '@/components/StateBlock.vue'
import type { AdminBanHistoryItem, AdminBanInfo } from '@/types/admin'

const authStore = useAuthStore()
const message = useMessage()

const pageSize = 20
const active = ref<AdminBanInfo[]>([])
const history = ref<AdminBanHistoryItem[]>([])
const total = ref(0)
const state = ref<'loading' | 'ready' | 'empty' | 'error' | 'forbidden'>('loading')
const errorText = ref('')
const refreshing = ref(false)

const { filters, page, apply } = useUrlFilters(['tab', 'type'], load)
const cap = computed(() => authStore.capability('bans'))

const tab = computed<'active' | 'history'>({
  get: () => (filters.value.tab === 'history' ? 'history' : 'active'),
  set: (value) => apply({ tab: value === 'active' ? null : value, type: null })
})

const typeOptions = [
  { label: '登录失败', value: 'login' },
  { label: '邀请码', value: 'invite' },
  { label: '邮箱验证', value: 'email' },
  { label: '管理 API', value: 'admin' },
  { label: '敏感确认', value: 'confirm' }
]
const currentTypeOptions = computed(() => (tab.value === 'active' ? typeOptions : typeOptions.filter((i) => i.value !== 'confirm')))

function endpointAllowed(method: string, path: string) {
  return cap.value?.endpoints.some((e) => e.method === method && e.path === path) ?? false
}

async function load(f = filters.value, p = page.value) {
  if ((f.tab === 'history' ? history.value : active.value).length === 0) state.value = 'loading'
  else refreshing.value = true
  errorText.value = ''
  try {
    const params = new URLSearchParams({ skip: String((p - 1) * pageSize), take: String(pageSize) })
    if (f.type) params.set('type', f.type)
    if (f.tab === 'history') {
      const data = await authStore.request<{ total: number; bans: AdminBanHistoryItem[] }>(`/api/admin/bans/history?${params.toString()}`)
      history.value = data?.bans ?? []
      total.value = data?.total ?? 0
    } else {
      const data = await authStore.request<{ total: number; bans: AdminBanInfo[] }>(`/api/admin/bans?${params.toString()}`)
      active.value = data?.bans ?? []
      total.value = data?.total ?? 0
    }
    state.value = total.value > 0 ? 'ready' : 'empty'
  } catch (err) {
    if (err instanceof ApiError && err.status === 403) {
      state.value = 'forbidden'
      return
    }
    errorText.value = err instanceof Error ? err.message : '加载失败'
    if (state.value !== 'ready') state.value = 'error'
  } finally {
    refreshing.value = false
  }
}
function reload() { return load(filters.value, page.value) }
function resetFilters() { apply({ type: null }) }

/* ── 按 IP 解封：逐类型展示结果 ─────────────────────────── */
const ipVisible = ref(false)
const unbanIp = ref('')
const unbanIpType = ref<string | null>(null)
const unbanning = ref(false)
const unbanResults = ref<Array<{ type: string; status: string }> | null>(null)

function openUnbanByIp() {
  unbanIp.value = ''
  unbanIpType.value = null
  unbanResults.value = null
  ipVisible.value = true
}

function unbanStatusTone(status: string): 'success' | 'neutral' | 'danger' {
  if (status === 'unbanned') return 'success'
  if (status === 'not-banned') return 'neutral'
  return 'danger'
}
function unbanStatusLabel(status: string): string {
  if (status === 'unbanned') return '已解封'
  if (status === 'not-banned') return '未在封禁中'
  return '解封失败'
}
const unbanTypeLabel = (type: string) => typeOptions.find((o) => o.value === type)?.label ?? type
const typeBadgeLabel = unbanTypeLabel

async function unbanByIp() {
  if (!unbanIp.value.trim()) return
  unbanning.value = true
  unbanResults.value = null
  try {
    const params = new URLSearchParams()
    if (unbanIpType.value) params.set('type', unbanIpType.value)
    const data = await authStore.request<{ ip: string; results: Array<{ type: string; status: string }> }>(
      `/api/admin/bans/ip/${encodeURIComponent(unbanIp.value.trim())}?${params.toString()}`,
      { method: 'DELETE' }
    )
    unbanResults.value = data?.results ?? []
    await reload()
  } catch (err) {
    message.error(err instanceof Error ? err.message : '解封失败')
  } finally {
    unbanning.value = false
  }
}

const dialog = useDialog()

function unbanById(ban: AdminBanInfo) {
  const target = ban.type === 'confirm'
    ? `账号 ${ban.userName || ban.userUid}`
    : `IP ${ban.ip}`
  dialogConfirm(ban.banId, target)
}

function dialogConfirm(banId: string, target: string) {
  dialog.warning({
    title: '解除封禁',
    content: `确定解除 ${target} 的封禁吗？该来源将立即恢复访问能力。`,
    positiveText: '解封',
    negativeText: '取消',
    onPositiveClick: async () => {
      try {
        await authStore.request(`/api/admin/bans/${encodeURIComponent(banId)}`, { method: 'DELETE' })
        message.success('封禁已解除')
        await reload()
      } catch (err) {
        message.error(err instanceof Error ? err.message : '解封失败')
      }
    }
  })
}
</script>

<template>
  <section class="admin-page">
    <PageHeader title="封禁管理" :subtitle="cap?.description || '查看当前封禁、历史记录并解封。'">
      <template #actions>
        <NButton quaternary :loading="refreshing" @click="reload">刷新</NButton>
        <NButton v-if="endpointAllowed('DELETE', '/api/admin/bans/ip/{ip}')" type="primary" @click="openUnbanByIp">按 IP 解封</NButton>
      </template>
    </PageHeader>

    <div class="admin-filter-panel">
      <div class="ban-filter-grid">
        <div class="admin-filter-field">
          <label>记录范围</label>
          <div class="segmented ban-tabs">
            <button type="button" :class="{ active: tab === 'active' }" @click="tab = 'active'">当前封禁</button>
            <button type="button" :class="{ active: tab === 'history' }" @click="tab = 'history'">封禁历史</button>
          </div>
        </div>
        <div class="admin-filter-field">
          <label>封禁来源</label>
          <NSelect
            :value="filters.type"
            placeholder="全部类型"
            clearable
            :options="currentTypeOptions"
            @update:value="(v: string | null) => apply({ type: v })"
          />
        </div>
      </div>
    </div>

    <div class="ban-list-wrap">
      <StateBlock v-if="state === 'loading'" state="loading" loading-text="正在加载封禁记录…" />
      <StateBlock
        v-else-if="state === 'forbidden'"
        state="forbidden"
        forbidden-text="没有权限查看封禁记录"
        description="该能力仅对 max 用户组开放。"
      />
      <StateBlock
        v-else-if="state === 'error'"
        state="error"
        error-text="封禁记录加载失败"
        :description="errorText"
        retryable
        @retry="reload"
      />
      <StateBlock
        v-else-if="state === 'empty'"
        state="empty"
        empty-text="没有封禁记录"
        description="当前筛选条件下无任何封禁。"
      />
      <template v-else>
        <div v-if="tab === 'active'" class="ban-list">
          <div v-for="ban in active" :key="ban.banId" class="admin-line-card active-ban-row">
            <div class="ban-copy">
              <div class="ban-heading">
                <AppBadge tone="warning">{{ typeBadgeLabel(ban.type) }}</AppBadge>
                <strong class="mono small">{{ ban.banId }}</strong>
              </div>
              <p class="muted small ban-description">
                {{ ban.type === 'confirm' ? `${ban.userName || '未知用户'}（${ban.userUid}）` : ban.ip || '未知 IP' }}
                · 失败 {{ ban.failureCount }} 次
                · 到期 <DateTimeText :value="ban.banExpires" empty="永久" />
              </p>
            </div>
            <NButton
              v-if="endpointAllowed('DELETE', '/api/admin/bans/{banId}')"
              size="small"
              quaternary
              type="error"
              @click="unbanById(ban)"
            >
              解封
            </NButton>
          </div>
        </div>
        <div v-else class="ban-list">
          <div v-for="item in history" :key="item.id" class="admin-line-card">
            <div class="ban-copy">
              <div class="ban-heading">
                <AppBadge tone="neutral">{{ typeBadgeLabel(item.type) }}</AppBadge>
                <strong class="mono small">#{{ item.id }}</strong>
              </div>
              <p class="muted small ban-description">
                IP {{ item.ip }}
                · <DateTimeText :value="item.bannedAt" /> → <DateTimeText :value="item.banExpiresAt" />
                · <template v-if="item.unbannedAt">解封于 <DateTimeText :value="item.unbannedAt" /></template>
                <template v-else>未解封</template>
              </p>
            </div>
          </div>
        </div>
        <AppPagination :page="page" :page-size="pageSize" :total="total" @update:page="(p: number) => apply({}, p)" />
      </template>
    </div>

    <NModal v-model:show="ipVisible" preset="card" style="width: min(calc(100vw - 24px), 480px)" title="按 IP 解封">
      <div class="admin-form-stack">
        <label class="admin-field">
          <span class="admin-field-label">IP 地址</span>
          <NInput v-model:value="unbanIp" class="mono" placeholder="例如 203.0.113.10" @keyup.enter="unbanByIp" />
        </label>
        <label class="admin-field">
          <span class="admin-field-label">封禁来源</span>
          <NSelect v-model:value="unbanIpType" :options="typeOptions.filter((o) => o.value !== 'confirm')" clearable placeholder="留空则尝试全部 IP 封禁类型" />
        </label>

        <div v-if="unbanResults" class="unban-results">
          <div v-for="result in unbanResults" :key="result.type" class="unban-result-row">
            <span class="small">{{ unbanTypeLabel(result.type) }}</span>
            <AppBadge :tone="unbanStatusTone(result.status)">{{ unbanStatusLabel(result.status) }}</AppBadge>
          </div>
        </div>

        <div class="modal-actions">
          <NButton quaternary @click="ipVisible = false">关闭</NButton>
          <NButton type="primary" :loading="unbanning" :disabled="!unbanIp.trim()" @click="unbanByIp">执行解封</NButton>
        </div>
      </div>
    </NModal>
  </section>
</template>

<style scoped>
.ban-filter-grid { display: grid; grid-template-columns: minmax(240px, auto) minmax(220px, 320px); gap: 10px 12px; align-items: end; }
.ban-tabs { width: max-content; }
.ban-list-wrap { display: flex; flex-direction: column; gap: 10px; }
.ban-list { display: flex; flex-direction: column; gap: 8px; }
.active-ban-row { border-left: 3px solid var(--warning); }
.ban-copy { display: flex; flex-direction: column; gap: 4px; min-width: 0; }
.ban-heading { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.ban-description { margin: 0; line-height: 1.6; }
.modal-actions { display: flex; align-items: center; justify-content: flex-end; gap: 8px; }
.unban-results { display: flex; flex-direction: column; gap: 6px; padding: 12px; border: 1px solid var(--border); background: var(--surface-sunken); }
.unban-result-row { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
@media (max-width: 620px) {
  .ban-filter-grid { grid-template-columns: 1fr; }
  .ban-tabs { width: 100%; }
  .ban-tabs button { flex: 1; min-height: 44px; }
}
</style>
