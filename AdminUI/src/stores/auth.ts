import { ref, computed } from 'vue'
import { defineStore } from 'pinia'
import { API_BASE, ApiError, ensureUserCsrfToken, parseApiResponse, rawFetch, userCsrfFetch } from '@/utils/http'
import { formatWebAuthnError, getAssertion } from '@/utils/webauthn'
import type { AdminCapability, AdminCapabilitiesResponse, AdminCapabilityUser, AdminPasswordPolicy, MfaWebAuthnCredential, MfaWebAuthnCredentialListResponse } from '@/types/admin'

interface StepUpTicket {
  transactionId: string
  methods: string[]
}

// MFA 状态四态：已配置 / 未配置 / 状态未知（初始或刷新中）/ 加载失败。
// 查询失败必须落到 error，绝不能显示为"未配置"这种错误的安逸状态。
export type MfaStatus = 'configured' | 'unconfigured' | 'unknown' | 'error'

export const useAuthStore = defineStore('admin-auth', () => {
  const initialized = ref(false)
  const starting = ref(false)
  const user = ref<AdminCapabilityUser | null>(null)
  const capabilities = ref<AdminCapability[]>([])
  const inviteCodeRequired = ref(false)
  // 密码策略（capabilities 下发，重置密码表单本地预检用）；normal 用户为 null
  const passwordPolicy = ref<AdminPasswordPolicy | null>(null)
  // 服务端 capabilities 显式声明的 admin/max 权限标记；normal 用户为 false，用于 403 体验而非授权判断。
  const adminAccess = ref(false)
  const loginError = ref('')
  const csrfToken = ref('')

  const stepUpVisible = ref(false)
  const stepUpTicket = ref<StepUpTicket | null>(null)
  const stepUpCode = ref('')
  const stepUpError = ref('')
  const stepUpBusy = ref(false)
  let stepUpPromise: Promise<void> | null = null
  let stepUpResolve: (() => void) | null = null
  let stepUpReject: ((reason?: unknown) => void) | null = null

  const mfaRequired = ref(false)
  const mfaStatus = ref<MfaStatus>('unknown')
  const mfaTotpEnabled = ref(false)
  const mfaTotpLastUsedAt = ref<string | null>(null)
  const mfaWebAuthnCount = ref(0)
  const mfaStepUpSatisfied = ref(false)
  const mfaWebAuthnCredentials = ref<MfaWebAuthnCredential[]>([])
  const mfaCredentialsError = ref(false)

  const isAuthenticated = computed(() => user.value !== null)
  const firstCapability = computed(() => capabilities.value[0] ?? null)
  const displayName = computed(() => user.value?.displayName || user.value?.name || '')
  const group = computed(() => user.value?.group?.toLowerCase() ?? '')

  function hasCapability(key: string): boolean {
    return capabilities.value.some((c) => c.key === key)
  }

  function capability(key: string): AdminCapability | null {
    return capabilities.value.find((c) => c.key === key) ?? null
  }

  function startLogin(returnPath = '/') {
    if (starting.value) return
    starting.value = true
    loginError.value = ''
    const path = returnPath.startsWith('/') && !returnPath.startsWith('//') ? returnPath : '/'
    const url = new URL(`${API_BASE}/api/admin/bff/login`, window.location.origin)
    url.searchParams.set('returnUrl', `/admin${path}`)
    window.location.assign(url.toString())
  }

  async function loadInviteCodeRequirement(fallback?: boolean): Promise<boolean> {
    // 注册页与管理页应读取同一个公开配置快照，避免 capabilities 缓存/映射差异造成刷新后开关回退。
    try {
      const data = await parseApiResponse<{ requireInviteCode?: boolean }>(
        await rawFetch('/api/config/public', { cache: 'no-store' })
      )
      if (typeof data?.requireInviteCode === 'boolean') {
        inviteCodeRequired.value = data.requireInviteCode
        return data.requireInviteCode
      }
    } catch {
      // public config 暂时不可用时保留 capabilities 中的值，不能把已开启的设置误显示为关闭。
    }
    if (typeof fallback === 'boolean') inviteCodeRequired.value = fallback
    return inviteCodeRequired.value
  }

  async function loadCapabilities(): Promise<boolean> {
    const response = await rawFetch('/api/admin/capabilities', { cache: 'no-store' })
    if (response.status === 401) {
      user.value = null
      capabilities.value = []
      inviteCodeRequired.value = false
      passwordPolicy.value = null
      adminAccess.value = false
      return false
    }
    const data = await parseApiResponse<AdminCapabilitiesResponse>(response)
    if (!data) throw new Error('无法获取管理能力')
    user.value = data.user ?? null
    adminAccess.value = data.adminAccess === true
    capabilities.value = data.capabilities ?? []
    passwordPolicy.value = data.passwordPolicy ?? null
    const capabilityValue = data.inviteCodeRequired ?? false
    inviteCodeRequired.value = capabilityValue
    if (user.value) await loadInviteCodeRequirement(capabilityValue)
    return user.value !== null
  }

  async function refreshCapabilities(): Promise<boolean> {
    return loadCapabilities()
  }

  async function ensureCsrf() {
    if (csrfToken.value) return csrfToken.value
    const data = await parseApiResponse<{ success: boolean; token: string }>(await rawFetch('/api/admin/bff/csrf'))
    if (!data?.token) throw new ApiError('无法建立管理会话', 403, 'csrf_invalid')
    csrfToken.value = data.token
    return csrfToken.value
  }

  // Admin BFF CSRF（/api/admin/* 写请求）：内存 token ↔ Pylaios.AdminCsrf Cookie 双提交；
  // 挑战（403 csrf_invalid，如其他标签页轮换过 Cookie）时清空补签并重放一次。
  async function adminCsrfFetch(path: string, init: RequestInit): Promise<Response> {
    const send = async (): Promise<Response> => {
      const headers = new Headers(init.headers)
      headers.set('X-CSRF-Token', await ensureCsrf())
      return rawFetch(path, { ...init, headers })
    }
    const response = await send()
    if (response.status !== 403) return response
    const probe = await response.clone().json().catch(() => null)
    if (probe?.errorCode !== 'csrf_invalid') return response
    csrfToken.value = ''
    return send()
  }

  async function executeOnce<T>(path: string, init: RequestInit = {}): Promise<T | undefined> {
    const method = (init.method || 'GET').toUpperCase()
    const unsafe = !['GET', 'HEAD', 'OPTIONS'].includes(method)
    const response = unsafe
      ? path.startsWith('/api/admin')
        ? await adminCsrfFetch(path, init)
        : await userCsrfFetch(path, init)
      : await rawFetch(path, init)
    if (response.status === 401) {
      user.value = null
      capabilities.value = []
    }
    return parseApiResponse<T>(response)
  }

  async function request<T>(path: string, init: RequestInit = {}): Promise<T | undefined> {
    try {
      return await executeOnce<T>(path, init)
    } catch (err) {
      if (err instanceof ApiError && err.errorCode === 'mfa_step_up_required') {
        await requestMfaStepUp()
        return executeOnce<T>(path, init)
      }
      throw err
    }
  }

  async function requestMfaStepUp(): Promise<void> {
    if (stepUpPromise) return stepUpPromise

    stepUpPromise = new Promise<void>((resolve, reject) => {
      stepUpResolve = resolve
      stepUpReject = reject
      void beginMfaStepUp()
    }).finally(() => {
      stepUpPromise = null
      stepUpResolve = null
      stepUpReject = null
      stepUpVisible.value = false
      stepUpTicket.value = null
      stepUpCode.value = ''
      stepUpError.value = ''
    })
    return stepUpPromise
  }

  async function beginMfaStepUp() {
    stepUpBusy.value = true
    stepUpError.value = ''
    try {
      const data = await parseApiResponse<{ success: boolean; transactionId: string; methods: string[] }>(
        await userCsrfFetch('/api/auth/mfa/step-up', { method: 'POST' })
      )
      if (!data?.transactionId) throw new ApiError('无法开始验证', 403, 'mfa_invalid')
      stepUpTicket.value = { transactionId: data.transactionId, methods: data.methods || [] }
      stepUpVisible.value = true
    } catch (err) {
      stepUpError.value = err instanceof Error ? err.message : '无法开始验证'
      stepUpReject?.(err)
    } finally {
      stepUpBusy.value = false
    }
  }

  async function verifyStepUpTotp() {
    const ticket = stepUpTicket.value
    if (!ticket || stepUpCode.value.length !== 6) return
    stepUpBusy.value = true
    stepUpError.value = ''
    try {
      await parseApiResponse<{ success: boolean }>(await userCsrfFetch('/api/auth/mfa/step-up/totp', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ transactionId: ticket.transactionId, code: stepUpCode.value })
      }))
      mfaStepUpSatisfied.value = true
      stepUpResolve?.()
    } catch (err) {
      stepUpError.value = err instanceof Error ? err.message : '验证失败，请重试'
    } finally {
      stepUpBusy.value = false
    }
  }

  async function verifyStepUpWebAuthn() {
    const ticket = stepUpTicket.value
    if (!ticket) return
    stepUpBusy.value = true
    stepUpError.value = ''
    try {
      const options = await parseApiResponse<any>(await rawFetch(
        `/api/auth/mfa/step-up/webauthn/options?transactionId=${encodeURIComponent(ticket.transactionId)}`
      ))
      const response = await getAssertion(options)
      await parseApiResponse<{ success: boolean }>(await userCsrfFetch('/api/auth/mfa/step-up/webauthn/verify', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ transactionId: ticket.transactionId, response })
      }))
      mfaStepUpSatisfied.value = true
      stepUpResolve?.()
    } catch (err) {
      stepUpError.value = err instanceof DOMException ? formatWebAuthnError(err) : (err instanceof Error ? err.message : '验证失败，请重试')
    } finally {
      stepUpBusy.value = false
    }
  }

  function cancelMfaStepUp() {
    stepUpReject?.(new ApiError('操作已取消', 403, 'mfa_step_up_cancelled'))
  }

  async function loadMfaStatus() {
    try {
      const data = await parseApiResponse<{
        success: boolean
        required: boolean
        totpEnabled: boolean
        totpLastUsedAt?: string | null
        webAuthnCount: number
        stepUpSatisfied: boolean
      }>(await rawFetch('/api/auth/mfa/status'))
      if (!data) {
        mfaStatus.value = 'error'
        return
      }
      mfaRequired.value = data.required
      mfaTotpEnabled.value = data.totpEnabled
      mfaTotpLastUsedAt.value = data.totpLastUsedAt ?? null
      mfaWebAuthnCount.value = data.webAuthnCount
      mfaStepUpSatisfied.value = data.stepUpSatisfied
      mfaStatus.value = data.totpEnabled || data.webAuthnCount > 0 ? 'configured' : 'unconfigured'
    } catch {
      // 网络错误/401/500 等一律视为"加载失败"，保留旧值，由界面提示重试；
      // 绝不能重置为 false 造成"尚未配置"的错误安逸状态。
      mfaStatus.value = 'error'
    }
  }

  async function loadMfaCredentials() {
    try {
      const data = await parseApiResponse<MfaWebAuthnCredentialListResponse>(
        await rawFetch('/api/auth/mfa/webauthn/credentials', { cache: 'no-store' })
      )
      mfaWebAuthnCredentials.value = data?.credentials ?? []
      mfaWebAuthnCount.value = mfaWebAuthnCredentials.value.length
      mfaCredentialsError.value = false
    } catch {
      mfaCredentialsError.value = true
    }
  }

  async function deleteMfaWebAuthnCredential(id: number) {
    await request('/api/auth/mfa/webauthn/credentials/' + id, { method: 'DELETE' })
    await Promise.all([loadMfaStatus(), loadMfaCredentials()])
  }

  async function renameMfaWebAuthnCredential(id: number, name: string | null) {
    await request('/api/auth/mfa/webauthn/credentials/' + id, {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ name })
    })
    await loadMfaCredentials()
  }

  async function logout() {
    try {
      // 先调用后端登出，确保 session 被正确吊销
      await parseApiResponse(await userCsrfFetch('/api/auth/logout', { method: 'POST' }))
    } catch (err) {
      console.warn('[Auth] 服务端登出失败', err)
      // 登出失败时抛出错误，保持当前状态让用户看到错误，而非静默刷新
      throw err
    }
    // 清理本地状态
    user.value = null
    capabilities.value = []
    inviteCodeRequired.value = false
    passwordPolicy.value = null
    adminAccess.value = false
    mfaStatus.value = 'unknown'
    csrfToken.value = ''
    stepUpTicket.value = null
    stepUpVisible.value = false
    // 硬跳转到登录页，防止 Vue Router 守卫拦截
    window.location.href = `${API_BASE}/admin/login`
  }

  async function init() {
    const query = new URLSearchParams(window.location.search)
    const oauthError = query.get('error')
    if (oauthError) loginError.value = oauthError === 'access_denied' ? '登录已取消' : '登录失败'

    try {
      if (!oauthError) {
        await loadCapabilities()
        if (user.value) {
          await loadMfaStatus()
          void ensureUserCsrfToken()
        }
      }
      const clean = new URL(window.location.href)
      if (oauthError) {
        clean.search = ''
        window.history.replaceState({}, '', clean.toString())
      }
    } catch (err) {
      loginError.value = err instanceof Error ? err.message : '加载失败'
      user.value = null
      capabilities.value = []
      adminAccess.value = false
    } finally {
      initialized.value = true
      starting.value = false
    }
  }

  return {
    initialized,
    starting,
    loginError,
    isAuthenticated,
    user,
    capabilities,
    firstCapability,
    displayName,
    group,
    inviteCodeRequired,
    passwordPolicy,
    adminAccess,
    hasCapability,
    capability,
    refreshCapabilities,
    startLogin,
    request,
    logout,
    init,
    stepUpVisible,
    stepUpTicket,
    stepUpCode,
    stepUpError,
    stepUpBusy,
    verifyStepUpTotp,
    verifyStepUpWebAuthn,
    cancelMfaStepUp,
    mfaRequired,
    mfaStatus,
    mfaTotpEnabled,
    mfaTotpLastUsedAt,
    mfaWebAuthnCount,
    mfaStepUpSatisfied,
    mfaWebAuthnCredentials,
    mfaCredentialsError,
    loadMfaStatus,
    loadMfaCredentials,
    deleteMfaWebAuthnCredential,
    renameMfaWebAuthnCredential
  }
})
