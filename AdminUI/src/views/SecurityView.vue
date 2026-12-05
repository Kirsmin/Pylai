<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { useDialog, useMessage } from 'naive-ui'
import { useAuthStore } from '@/stores/auth'
import { createCredential, formatWebAuthnError } from '@/utils/webauthn'
import PageHeader from '@/components/PageHeader.vue'
import AppBadge from '@/components/AppBadge.vue'
import DateTimeText from '@/components/DateTimeText.vue'
import StateBlock from '@/components/StateBlock.vue'
import LoadingText from '@/components/LoadingText.vue'

const authStore = useAuthStore()
const message = useMessage()
const dialog = useDialog()

const busy = ref(false)
const passkeyListLoading = ref(false)
const insecureContext = !window.isSecureContext

/* 错误归属各自卡片：TOTP 错误只在 TOTP 卡片内显示，Passkey 错误只在 Passkey 卡片内显示 */
const totpError = ref('')
const passkeyError = ref('')
const passkeyMessage = ref('')

const enrollmentId = ref('')
const secret = ref('')
const otpauthUri = ref('')
const code = ref<string[]>([])

const passkeyBusyId = ref<number | null>(null)
const addNameModalVisible = ref(false)
const addNameValue = ref('')
const addNameBusy = ref(false)
const renameTargetId = ref<number | null>(null)
const renameValue = ref('')
const renameBusy = ref(false)

const otpCode = computed(() => code.value.join(''))

/* MFA 状态四态：已配置 / 未配置 / 状态未知 / 加载失败。查询失败绝不显示"未配置"。 */
const mfaStateKnown = computed(() => authStore.mfaStatus === 'configured' || authStore.mfaStatus === 'unconfigured')
const mfaSummary = computed(() => {
  switch (authStore.mfaStatus) {
    case 'configured':
      return { title: '已配置 MFA', tone: 'success' as const, badge: '已配置' }
    case 'unconfigured':
      return { title: '未配置 MFA', tone: 'warning' as const, badge: '未配置' }
    case 'error':
      return { title: '状态加载失败', tone: 'danger' as const, badge: '加载失败' }
    default:
      return { title: '状态未知', tone: 'neutral' as const, badge: '状态未知' }
  }
})

const totpCardBadge = computed(() => {
  if (!mfaStateKnown.value) return { text: '状态未知', tone: 'danger' as const }
  return authStore.mfaTotpEnabled ? { text: '已启用', tone: 'success' as const } : { text: '未启用', tone: 'neutral' as const }
})
const passkeyCardBadge = computed(() => {
  if (!mfaStateKnown.value) return { text: '状态未知', tone: 'danger' as const }
  return authStore.mfaWebAuthnCount > 0 ? { text: `${authStore.mfaWebAuthnCount} 个`, tone: 'success' as const } : { text: '未注册', tone: 'neutral' as const }
})

const renameVisible = computed({
  get: () => renameTargetId.value !== null,
  set: (value: boolean) => { if (!value) renameTargetId.value = null }
})

function allowOtpDigit(value: string) {
  return /^\d$/.test(value)
}

async function load() {
  passkeyListLoading.value = true
  try {
    await Promise.all([authStore.loadMfaStatus(), authStore.loadMfaCredentials()])
  } finally {
    passkeyListLoading.value = false
  }
}

function displayCredentialName(credential: { id: number; name: string | null }): string {
  return credential.name?.trim() || `Passkey #${credential.id}`
}

async function openAddPasskey() {
  addNameValue.value = ''
  addNameModalVisible.value = true
}

async function beginTotp() {
  busy.value = true
  totpError.value = ''
  try {
    const data = await authStore.request<{ success: boolean; enrollmentId: string; secret: string; otpauthUri: string; error?: string }>(
      '/api/auth/mfa/totp/enroll',
      { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' }
    )
    if (!data?.enrollmentId) throw new Error(data?.error || '无法开始 TOTP 设置')
    enrollmentId.value = data.enrollmentId
    secret.value = data.secret
    otpauthUri.value = data.otpauthUri
    code.value = []
  } catch (err) {
    totpError.value = err instanceof Error ? err.message : '无法开始 TOTP 设置'
  } finally {
    busy.value = false
  }
}

async function confirmTotp() {
  if (otpCode.value.length !== 6 || !enrollmentId.value) return
  busy.value = true
  totpError.value = ''
  try {
    await authStore.request('/api/auth/mfa/totp/confirm', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ enrollmentId: enrollmentId.value, code: otpCode.value })
    })
    secret.value = ''
    otpauthUri.value = ''
    enrollmentId.value = ''
    code.value = []
    await load()
    message.success('TOTP 已启用')
  } catch (err) {
    totpError.value = err instanceof Error ? err.message : 'TOTP 验证失败'
  } finally {
    busy.value = false
  }
}

async function copySecret() {
  try {
    await navigator.clipboard.writeText(secret.value)
    message.success('密钥已复制')
  } catch {
    message.error('复制失败，请手动复制')
  }
}

async function confirmAddPasskey() {
  if (addNameBusy.value || addNameValue.value.length > 64) return
  addNameBusy.value = true
  passkeyError.value = ''
  passkeyMessage.value = ''
  try {
    const data = await authStore.request<{ success: boolean; registrationId: string; options: any; error?: string }>(
      '/api/auth/mfa/webauthn/registration-options',
      { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' }
    )
    if (!data?.registrationId) throw new Error(data?.error || '无法开始 Passkey 注册')
    const response = await createCredential(data.options)
    const name = addNameValue.value.trim() || null
    await authStore.request('/api/auth/mfa/webauthn/registration', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ registrationId: data.registrationId, name, response })
    })
    passkeyMessage.value = '已注册'
    addNameModalVisible.value = false
    await load()
  } catch (err) {
    passkeyError.value = err instanceof DOMException ? formatWebAuthnError(err) : (err instanceof Error ? err.message : 'Passkey 注册失败')
  } finally {
    addNameBusy.value = false
  }
}

function openRename(credential: { id: number; name: string | null }) {
  renameTargetId.value = credential.id
  renameValue.value = credential.name ?? ''
}

async function confirmRename() {
  if (renameBusy.value || renameTargetId.value === null || renameValue.value.length > 64) return
  renameBusy.value = true
  passkeyError.value = ''
  try {
    await authStore.renameMfaWebAuthnCredential(renameTargetId.value, renameValue.value.trim() || null)
    message.success('名称已更新')
    renameTargetId.value = null
  } catch (err) {
    passkeyError.value = err instanceof Error ? err.message : '重命名失败'
  } finally {
    renameBusy.value = false
  }
}

/** 删除最后一个 MFA 方法前提示策略影响 */
function requestRemoveCredential(credential: { id: number }) {
  passkeyError.value = ''
  passkeyMessage.value = ''
  const isLastMethod = !authStore.mfaTotpEnabled && authStore.mfaWebAuthnCount <= 1
  if (!isLastMethod) {
    void removeCredential(credential.id)
    return
  }
  dialog.warning({
    title: '删除最后一个 MFA 方法？',
    content: '删除后账户将没有任何 MFA 方法，敏感操作可能无法完成。',
    positiveText: '仍然删除',
    negativeText: '取消',
    onPositiveClick: () => removeCredential(credential.id)
  })
}

async function removeCredential(id: number) {
  passkeyBusyId.value = id
  try {
    await authStore.deleteMfaWebAuthnCredential(id)
    message.success('Passkey 已删除')
  } catch (err) {
    passkeyError.value = err instanceof Error ? err.message : '删除失败'
  } finally {
    passkeyBusyId.value = null
  }
}

onMounted(load)
</script>

<template>
  <section class="admin-page">
    <PageHeader title="账户安全">
      <template #actions>
        <NButton quaternary :loading="passkeyListLoading" @click="load">刷新</NButton>
      </template>
    </PageHeader>

    <div class="security-summary admin-panel">
      <div>
        <span class="summary-kicker micro-label">MFA</span>
        <strong>{{ mfaSummary.title }}</strong>
        <span v-if="mfaStateKnown" class="muted">
          TOTP {{ authStore.mfaTotpEnabled ? '已启用' : '未启用' }} · Passkey {{ authStore.mfaWebAuthnCount }} 个
        </span>
      </div>
      <div class="summary-badges">
        <AppBadge :tone="mfaSummary.tone">{{ mfaSummary.badge }}</AppBadge>
        <AppBadge v-if="authStore.mfaStatus === 'configured' && authStore.mfaRequired" tone="info">强制 MFA</AppBadge>
        <NButton
          v-if="authStore.mfaStatus === 'unknown' || authStore.mfaStatus === 'error'"
          size="small"
          :loading="passkeyListLoading"
          @click="load"
        >
          重试
        </NButton>
      </div>
    </div>

    <div class="security-grid">
      <article class="admin-panel security-card">
        <div class="security-card-header">
          <div>
            <h3>TOTP 认证器</h3>
            <p>认证器动态验证码</p>
          </div>
          <AppBadge :tone="totpCardBadge.tone">{{ totpCardBadge.text }}</AppBadge>
        </div>

        <div class="security-card-body">
          <template v-if="authStore.mfaTotpEnabled && mfaStateKnown">
            <p class="muted">已启用</p>
            <p v-if="authStore.mfaTotpLastUsedAt" class="small muted">
              最近使用 <DateTimeText :value="authStore.mfaTotpLastUsedAt" />
            </p>
            <p v-else class="small muted">暂无使用记录</p>
          </template>
          <template v-else-if="mfaStateKnown">
            <NAlert v-if="insecureContext" type="warning" :show-icon="false">
              需要 HTTPS 环境
            </NAlert>
            <NButton v-if="!secret" type="primary" :loading="busy" :disabled="insecureContext" @click="beginTotp">
              开始设置
            </NButton>
            <div v-else class="totp-enrollment">
              <div class="qr-wrap">
                <NQrCode :value="otpauthUri" :size="184" :padding="6" type="svg" error-correction-level="H" />
              </div>
              <div class="totp-instructions">
                <div>
                  <span class="field-label">手动输入密钥</span>
                  <div class="secret-row">
                    <code class="mono">{{ secret }}</code>
                    <NButton size="small" quaternary @click="copySecret">复制</NButton>
                  </div>
                </div>
                <div>
                  <span class="field-label">输入验证码</span>
                  <NInputOtp
                    v-model:value="code"
                    :length="6"
                    :allow-input="allowOtpDigit"
                    size="large"
                    block
                    aria-label="六位 TOTP 验证码"
                  />
                </div>
                <NButton type="primary" :loading="busy" :disabled="otpCode.length !== 6" @click="confirmTotp">
                  验证并启用
                </NButton>
              </div>
            </div>
          </template>
          <StateBlock
            v-else
            :state="authStore.mfaStatus === 'error' ? 'error' : 'loading'"
          />
          <NAlert v-if="totpError" type="error" :show-icon="false">{{ totpError }}</NAlert>
        </div>
      </article>

      <article class="admin-panel security-card">
        <div class="security-card-header">
          <div>
            <h3>Passkey</h3>
            <p>设备生物识别或安全密钥</p>
          </div>
          <AppBadge :tone="passkeyCardBadge.tone">{{ passkeyCardBadge.text }}</AppBadge>
        </div>
        <div class="security-card-body">
          <div class="passkey-toolbar">
            <NButton type="primary" secondary :loading="busy" :disabled="insecureContext" @click="openAddPasskey">
              添加 Passkey
            </NButton>
          </div>
          <p v-if="insecureContext" class="field-hint">需要 HTTPS 环境</p>
          <p v-if="passkeyMessage" class="success-msg">{{ passkeyMessage }}</p>
          <LoadingText v-if="passkeyListLoading" compact />
          <template v-else>
            <NAlert v-if="authStore.mfaCredentialsError" type="error" :show-icon="false">
              列表加载失败
              <NButton size="tiny" quaternary @click="load">重试</NButton>
            </NAlert>
            <div v-for="credential in authStore.mfaWebAuthnCredentials" :key="credential.id" class="admin-line-card passkey-row">
              <div class="passkey-row-main">
                <div class="passkey-row-head">
                  <strong>{{ displayCredentialName(credential) }}</strong>
                  <span v-if="credential.transports.length" class="muted passkey-transports">
                    {{ credential.transports.join(' · ') }}
                  </span>
                </div>
                <div class="passkey-row-times">
                  <span class="muted">创建 <DateTimeText :value="credential.createdAt" /></span>
                  <span class="muted">最近使用 <DateTimeText :value="credential.lastUsedAt" empty="从未使用" /></span>
                </div>
              </div>
              <div class="passkey-row-actions">
                <NButton size="small" quaternary :disabled="passkeyBusyId !== null" @click="openRename(credential)">重命名</NButton>
                <NButton
                  size="small"
                  quaternary
                  type="error"
                  :loading="passkeyBusyId === credential.id"
                  :disabled="passkeyBusyId !== null"
                  @click="requestRemoveCredential(credential)"
                >
                  删除
                </NButton>
              </div>
            </div>
            <p v-if="!authStore.mfaWebAuthnCredentials.length && !authStore.mfaCredentialsError" class="muted small">尚未注册</p>
          </template>
          <NAlert v-if="passkeyError" type="error" :show-icon="false">{{ passkeyError }}</NAlert>
        </div>
      </article>
    </div>

    <NModal v-model:show="addNameModalVisible" preset="card" title="添加 Passkey" style="max-width: 420px;">
      <div class="passkey-modal-body">
        <p class="muted">命名（可选）</p>
        <NInput
          v-model:value="addNameValue"
          maxlength="64"
          show-count
          placeholder="设备名称"
          @keyup.enter="confirmAddPasskey"
        />
      </div>
      <template #footer>
        <div class="passkey-modal-footer">
          <NButton quaternary @click="addNameModalVisible = false">取消</NButton>
          <NButton type="primary" :loading="addNameBusy" :disabled="addNameValue.length > 64" @click="confirmAddPasskey">
            注册
          </NButton>
        </div>
      </template>
    </NModal>

    <NModal v-model:show="renameVisible" preset="card" title="重命名 Passkey" style="max-width: 420px;">
      <NInput
        v-model:value="renameValue"
        maxlength="64"
        show-count
        placeholder="留空使用默认名称"
        @keyup.enter="confirmRename"
      />
      <template #footer>
        <div class="passkey-modal-footer">
          <NButton quaternary @click="renameVisible = false">取消</NButton>
          <NButton type="primary" :loading="renameBusy" :disabled="renameValue.length > 64" @click="confirmRename">
            保存
          </NButton>
        </div>
      </template>
    </NModal>
  </section>
</template>

<style scoped>
.security-summary {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 20px;
  padding: 16px 18px;
}
.security-summary > div:first-child { display: flex; flex-direction: column; gap: 2px; }
.summary-badges { flex-shrink: 0; display: flex; align-items: center; gap: 8px; }
.summary-kicker { color: var(--text-tertiary); font-size: 10px; font-weight: 700; letter-spacing: .06em; }
.security-summary strong { font-size: 15px; font-weight: 650; }
.security-grid { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); gap: var(--gap); align-items: start; }
.security-card { overflow: hidden; }
.security-card-header { display: flex; align-items: flex-start; justify-content: space-between; gap: 14px; padding: 16px 18px; border-bottom: 1px solid var(--border); }
.security-card-header h3 { margin: 0; font-size: 14px; font-weight: 650; }
.security-card-header p { margin: 4px 0 0; color: var(--text-tertiary); font-size: 12px; }
.security-card-body { display: flex; flex-direction: column; gap: 14px; padding: 18px; }
.security-card-body > p { margin: 0; }
.totp-enrollment { display: grid; grid-template-columns: 210px minmax(0, 1fr); gap: 20px; align-items: start; }
.qr-wrap { width: 204px; display: flex; justify-content: center; padding: 10px; border: 1px solid var(--border); background: #fff; }
.totp-instructions { min-width: 0; display: flex; flex-direction: column; gap: 16px; }
.secret-row { display: flex; align-items: center; gap: 8px; min-width: 0; padding: 8px 10px; border: 1px solid var(--border); background: var(--surface-sunken); }
.secret-row code { min-width: 0; flex: 1; overflow-wrap: anywhere; font-size: 13px; }
.success-msg { color: var(--success); }
.passkey-toolbar { display: flex; align-items: center; }
.passkey-row { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
.passkey-row-main { min-width: 0; display: flex; flex-direction: column; gap: 4px; }
.passkey-row-head { display: flex; align-items: center; gap: 8px; min-width: 0; }
.passkey-row-head strong { font-size: 13px; font-weight: 650; }
.passkey-transports { font-size: 11px; }
.passkey-row-times { display: flex; align-items: center; gap: 14px; font-size: 12px; flex-wrap: wrap; }
.passkey-row-actions { flex-shrink: 0; display: flex; align-items: center; gap: 2px; }
.passkey-modal-body { display: flex; flex-direction: column; gap: 10px; }
.passkey-modal-body p { margin: 0; }
.passkey-modal-footer { display: flex; justify-content: flex-end; gap: 8px; }
.admin-empty { display: flex; justify-content: center; padding: 24px 0; }
@media (max-width: 900px) { .security-grid { grid-template-columns: 1fr; } }
@media (max-width: 560px) {
  .totp-enrollment { grid-template-columns: 1fr; }
  .qr-wrap { width: auto; justify-self: center; }
  .passkey-row { flex-direction: column; align-items: stretch; }
  .passkey-row-actions { justify-content: flex-end; }
}
</style>
