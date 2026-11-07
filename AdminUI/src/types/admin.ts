export interface ApiEnvelope {
  success: boolean
  error?: string
  errorCode?: string
}

export interface AdminCapabilityEndpoint {
  method: string
  path: string
}

export interface AdminCapability {
  key: string
  name: string
  description: string
  route: string
  canEditGroup: boolean
  canEditStatus: boolean
  targetGroups: string[]
  endpoints: AdminCapabilityEndpoint[]
}

export interface AdminCapabilityUser {
  uid: string
  name: string
  displayName: string | null
  email: string | null
  group: string
}

export interface AdminPasswordPolicy {
  requiredLength: number
  adminRequiredLength: number
  requireDigit: boolean
  requireLowercase: boolean
  requireUppercase: boolean
  requireNonAlphanumeric: boolean
  checkBreachedPasswords: boolean
}

export interface AdminCapabilitiesResponse extends ApiEnvelope {
  user: AdminCapabilityUser | null
  adminAccess: boolean
  capabilities: AdminCapability[]
  inviteCodeRequired: boolean
  passwordPolicy?: AdminPasswordPolicy | null
}

export interface AdminUserListItem {
  uid: string
  name: string
  displayName: string | null
  email: string | null
  group: string
  status: string
  registerTime: string
  lastLoginAt: string | null
}

export interface AdminUserTokenUsageItem {
  id: number
  tokenPrefix: string
  occurredAt: string
  method: string
  endpoint: string
  ipAddress: string | null
  userAgent: string | null
}

export interface AdminUserTokenInfo {
  exists: boolean
  tokenPrefix: string | null
  createdAt: string | null
  refreshedAt: string | null
  expiresAt: string | null
  lastUsedAt: string | null
  lastIpAddress: string | null
  totalUsage: number
  usage: AdminUserTokenUsageItem[]
}

export interface AdminUserDetail extends AdminUserListItem {
  lockoutEnd: string | null
  accessFailedCount: number
  activeSessions: number
  externalLogins: Array<{
    provider: string
    providerDisplayName: string | null
    boundAt: string
  }>
  token: AdminUserTokenInfo | null
}

export interface AdminUserSession {
  id: number
  createdAt: string
  expiresAt: string
  ipAddress: string | null
  userAgent: string | null
  active: boolean
}

export interface AdminUserListResponse extends ApiEnvelope {
  total: number
  users: AdminUserListItem[]
}

export interface AdminUserDetailResponse extends ApiEnvelope {
  user: AdminUserDetail | null
}

export interface AdminUserSessionsResponse extends ApiEnvelope {
  sessions: AdminUserSession[]
}

export interface AdminInviteCode {
  id: string
  prefix: string
  group: string
  maxRedemptions: number
  usedCount: number
  status: string
  expiresAt: string
  usedBy?: Array<{ uid: string; name: string; displayName: string | null }>
}

export interface AdminInviteCodeCreateResponse extends ApiEnvelope {
  id: string
  code: string
  prefix: string
  group: string
  maxRedemptions: number
  expiresAt: string
  saveWarning: string
}

export interface AdminInviteCodeListResponse extends ApiEnvelope {
  total: number
  codes: AdminInviteCode[]
}

export interface AdminInviteCodeDetailResponse extends ApiEnvelope {
  code: AdminInviteCode | null
}

export interface AdminBanInfo {
  banId: string
  type: string
  ip: string | null
  userUid: string | null
  userName: string | null
  failureCount: number
  banExpires: string | null
}

export interface AdminBanHistoryItem {
  id: number
  banId: string
  type: string
  ip: string
  bannedAt: string
  banExpiresAt: string
  unbannedAt: string | null
}

export interface AdminAuditLogItem {
  id: number
  eventType: string
  userId: string | null
  userEmail: string | null
  clientId: string | null
  endpoint: string | null
  method: string | null
  ipAddress: string | null
  userAgent: string | null
  statusCode: number | null
  success: boolean
  timestamp: string
  details: string | null
}

export interface AuditEventTypeInfo {
  value: string
  label: string
  group: string
}

export interface AdminOverviewSystem {
  database: string
  redis: string
  smtp: string
}

export interface AdminOverviewAttention {
  activeBans: number
  loginFailures24h: number
  mfaConfigured: boolean
}

export interface AdminOverviewCounts {
  users: number
  inviteCodes: number
  clients: number
}

export interface AdminOverviewLoginTrendPoint {
  date: string
  successes: number
  failures: number
}

export interface AdminQuickAction {
  key: string
  label: string
  route: string
}

export interface AdminOverviewResponse extends ApiEnvelope {
  system: AdminOverviewSystem
  attention: AdminOverviewAttention
  counts: AdminOverviewCounts
  loginSuccesses24h: number
  loginTrend: AdminOverviewLoginTrendPoint[]
  recentEvents: AdminAuditLogItem[]
  quickActions: AdminQuickAction[]
}

export interface AdminClientListResponse extends ApiEnvelope {
  items: AdminClientItem[]
  total: number
}

export interface MfaWebAuthnCredential {
  id: number
  name: string | null
  createdAt: string
  lastUsedAt: string | null
  transports: string[]
}

export interface MfaWebAuthnCredentialListResponse extends ApiEnvelope {
  credentials: MfaWebAuthnCredential[]
}

export interface AdminClientItem {
  id: string
  clientId: string
  displayName: string
  description: string | null
  homepageUrl: string | null
  isFajorCertified: boolean
  isDisabled: boolean
  hasLogo: boolean
  type: string
  scopes: string[]
  redirectUris: string[]
  postLogoutRedirectUris: string[]
  grantTypes: string[]
  permissions: string[]
}
