export const scopeOptions = [
  { value: 'openid', label: 'openid' },
  { value: 'profile:basic', label: 'profile:basic' },
  { value: 'profile:mail', label: 'profile:mail' },
  { value: 'profile:role', label: 'profile:role' },
  { value: 'offline_access', label: 'offline_access' }
]

export const grantTypeOptions = [
  { value: 'authorization_code', label: 'authorization_code' },
  { value: 'refresh_token', label: 'refresh_token' },
  { value: 'client_credentials', label: 'client_credentials' }
]

export const permissionOptions = [
  { value: 'endpoint:introspection', label: 'endpoint:introspection' },
  { value: 'endpoint:revocation', label: 'endpoint:revocation' }
]

export function isValidHomepage(value: string): boolean {
  if (!value.trim()) return true
  try {
    const url = new URL(value)
    return url.protocol === 'https:' || url.protocol === 'http:'
  } catch {
    return false
  }
}

function isLoopbackHost(hostname: string): boolean {
  const host = hostname.toLowerCase()
  return host === 'localhost' || host === '[::1]' || /^127(?:\.\d{1,3}){3}$/.test(host)
}

export function isValidRedirectUri(value: string): boolean {
  try {
    const url = new URL(value)
    if (!url.hostname) return false
    if (url.protocol === 'https:') return true
    return url.protocol === 'http:' && isLoopbackHost(url.hostname)
  } catch {
    return false
  }
}

export function normalizeValues(values: string[]): string[] {
  return Array.from(new Set(values.map((value) => value.trim()).filter(Boolean)))
}

export function generateSecret(): string {
  const bytes = new Uint8Array(32)
  window.crypto.getRandomValues(bytes)
  const raw = String.fromCharCode(...bytes)
  return btoa(raw).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '')
}
