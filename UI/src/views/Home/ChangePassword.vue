<script setup lang="ts">
import { ref, nextTick, watch, computed, onMounted } from 'vue'
import { useRouter } from 'vue-router'
import { NButton, NInput } from 'naive-ui'
import { api, ApiError } from '@/utils/api'
import { useAuthStore } from '@/stores/auth'
import type { PasswordPolicy } from '@/types/api'

const emit = defineEmits<{ back: []; completed: []; sessionExpired: [] }>()
const router = useRouter()
const authStore = useAuthStore()

type Step = 'oldPassword' | 'newPassword' | 'completed'
const step = ref<Step>('oldPassword')
const loading = ref(false)

const oldPassword = ref('')
const oldPasswordError = ref('')
const oldPasswordRef = ref<InstanceType<typeof NInput> | null>(null)

const password = ref('')
const passwordPolicy = ref<PasswordPolicy>({
  minLength: 8,
  requireDigit: true,
  requireLowercase: false,
  requireUppercase: false,
  requireNonAlphanumeric: false
})
const passwordSubmitError = ref('')
const passwordRef = ref<InstanceType<typeof NInput> | null>(null)
const flashingRuleKeys = ref<Set<string>>(new Set())

onMounted(() => {
  if (!authStore.isAuthenticated) {
    emit('sessionExpired')
    return
  }
  nextTick(() => oldPasswordRef.value?.focus())
})

function sanitizePassword(value: string): string {
  let cleaned = ''
  for (const char of value) {
    const code = char.charCodeAt(0)
    if (!(char.trim() === '' || code <= 31 || code === 127)) cleaned += char
  }
  return cleaned
}

function handleOldPasswordInput(value: string) {
  oldPassword.value = sanitizePassword(value)
  oldPasswordError.value = ''
}

function handlePasswordInput(value: string) {
  password.value = sanitizePassword(value)
}

function goNewPassword() {
  if (!oldPassword.value) return
  step.value = 'newPassword'
  password.value = ''
  passwordSubmitError.value = ''
  fetchPasswordPolicy()
  nextTick(() => passwordRef.value?.focus())
}

function hasInvalidChars(str: string): boolean {
  return [...str].some(char => {
    const code = char.charCodeAt(0)
    return char.trim() === '' || code <= 31 || code === 127
  })
}

function validatePassword(): number[] {
  const errors: number[] = []
  const p = passwordPolicy.value
  if (password.value.length < p.minLength) errors.push(0)
  if (p.requireDigit && !/\d/.test(password.value)) errors.push(1)
  if (p.requireLowercase && !/[a-z]/.test(password.value)) errors.push(1)
  if (p.requireUppercase && !/[A-Z]/.test(password.value)) errors.push(1)
  if (p.requireNonAlphanumeric && !/[^a-zA-Z0-9]/.test(password.value)) errors.push(1)
  if (hasInvalidChars(password.value)) errors.push(3)
  return errors
}

const passwordValid = computed(() => validatePassword().length === 0)

const passwordSuggestionRules = computed(() => {
  const p = passwordPolicy.value
  const rules: { key: string; text: string }[] = []
  if (!p.requireDigit) rules.push({ key: 'suggest-digit', text: '数字' })
  if (!p.requireLowercase) rules.push({ key: 'suggest-lowercase', text: '小写字母' })
  if (!p.requireUppercase) rules.push({ key: 'suggest-uppercase', text: '大写字母' })
  if (!p.requireNonAlphanumeric) rules.push({ key: 'suggest-special', text: '特殊字符' })
  rules.push({ key: 'suggest-chinese', text: '支持中文' })
  rules.push({ key: 'suggest-invalidChars', text: '无空格和控制字符' })
  return rules
})

const passwordRequiredRules = computed(() => {
  const p = passwordPolicy.value
  const rules: { key: string; text: string; satisfied: boolean }[] = [
    { key: 'minLength', text: `至少 ${p.minLength} 个字符`, satisfied: password.value.length >= p.minLength }
  ]
  if (p.requireDigit) rules.push({ key: 'digit', text: '必须包括数字', satisfied: /\d/.test(password.value) })
  if (p.requireLowercase) rules.push({ key: 'lowercase', text: '必须包括小写字母', satisfied: /[a-z]/.test(password.value) })
  if (p.requireUppercase) rules.push({ key: 'uppercase', text: '必须包括大写字母', satisfied: /[A-Z]/.test(password.value) })
  if (p.requireNonAlphanumeric) rules.push({ key: 'special', text: '必须包括特殊字符', satisfied: /[^a-zA-Z0-9]/.test(password.value) })
  return rules
})

function flashUnsatisfiedRules(keys: string[], duration = 600) {
  flashingRuleKeys.value = new Set(keys)
  setTimeout(() => { flashingRuleKeys.value = new Set() }, duration)
}

async function fetchPasswordPolicy() {
  try {
    const data = await api<Record<string, unknown>>('/api/auth/password-policy')
    passwordPolicy.value = {
      minLength: (data.minLength as number) ?? 6,
      requireDigit: (data.requireDigit as boolean) ?? false,
      requireLowercase: (data.requireLowercase as boolean) ?? false,
      requireUppercase: (data.requireUppercase as boolean) ?? false,
      requireNonAlphanumeric: (data.requireNonAlphanumeric as boolean) ?? false
    }
  } catch { /* 保留默认密码策略 */ }
}

async function handlePasswordSubmit() {
  if (loading.value) return
  const errors = validatePassword()
  if (errors.length > 0) {
    flashUnsatisfiedRules(passwordRequiredRules.value.filter(r => !r.satisfied).map(r => r.key))
    return
  }
  loading.value = true
  passwordSubmitError.value = ''
  try {
    const data = await api('/api/auth/account/change-password', {
      method: 'POST',
      body: JSON.stringify({ currentPassword: oldPassword.value, newPassword: password.value })
    })
    if (data.success) {
      step.value = 'completed'
      emit('completed')
      await authStore.logout()
    } else {
      passwordSubmitError.value = data.error || '修改失败，请重试'
    }
  } catch (e) {
    if (e instanceof ApiError) {
      if (e.status === 401) {
        await authStore.logout()
        emit('sessionExpired')
      } else if (e.errorCode === 'wrong_code') {
        step.value = 'oldPassword'
        oldPasswordError.value = e.data?.error || '当前密码错误。'
        oldPassword.value = ''
        nextTick(() => oldPasswordRef.value?.focus())
      } else if (e.errorCode === 'invalid_password') {
        passwordSubmitError.value = e.data?.error || '新密码不符合密码策略。'
        flashUnsatisfiedRules(passwordRequiredRules.value.filter(r => !r.satisfied).map(r => r.key))
      } else {
        passwordSubmitError.value = e.data?.error || '修改失败，请重试'
      }
    } else {
      passwordSubmitError.value = '网络错误，请重试'
    }
  } finally {
    loading.value = false
  }
}

function handleKeyDown(e: KeyboardEvent) {
  if (e.key !== 'Enter') return
  if (step.value === 'oldPassword') goNewPassword()
  else if (step.value === 'newPassword') handlePasswordSubmit()
}

watch(step, (newStep) => {
  if (newStep === 'oldPassword') nextTick(() => oldPasswordRef.value?.focus())
  if (newStep === 'newPassword') {
    fetchPasswordPolicy()
    nextTick(() => passwordRef.value?.focus())
  }
})
</script>

<template>
  <div class="panel-header">
    <NButton v-if="step !== 'completed'" quaternary size="small" @click="$emit('back')">&lt;- 返回</NButton>
    <span class="panel-title">修改登录密码</span>
  </div>

  <div class="password-body">
    <template v-if="step === 'oldPassword'">
      <p class="step-subtitle">验证旧密码</p>
      <p v-if="oldPasswordError" class="error-msg">{{ oldPasswordError }}</p>
      <NInput
        ref="oldPasswordRef"
        v-model:value="oldPassword"
        type="password"
        size="large"
        placeholder="当前密码"
        class="underline-input"
        autofocus
        :input-props="{ onKeydown: handleKeyDown, autocomplete: 'current-password' }"
        @input="handleOldPasswordInput"
      />
      <NButton
        v-if="oldPassword.length > 0 && !loading"
        type="success"
        size="large"
        circle
        class="submit-btn"
        @click="goNewPassword"
      >
        -&gt;
      </NButton>
      <NButton v-else-if="loading" type="success" size="large" circle class="submit-btn" loading />
    </template>

    <template v-else-if="step === 'newPassword'">
      <p class="step-subtitle">设置新密码</p>
      <NInput
        ref="passwordRef"
        v-model:value="password"
        type="password"
        size="large"
        placeholder="新密码"
        class="underline-input"
        autofocus
        :input-props="{ onKeydown: handleKeyDown, autocomplete: 'new-password' }"
        @input="handlePasswordInput"
      />
      <div class="rules-text-list">
        <div
          v-for="item in passwordSuggestionRules"
          :key="item.key"
          class="rule-text-item rule-text-suggestion"
        >
          <span class="rule-text-symbol">*</span>
          <span class="rule-text-content">{{ item.text }}</span>
        </div>
        <div
          v-for="item in passwordRequiredRules"
          :key="item.key"
          class="rule-text-item"
          :class="{ 'rule-text-satisfied': item.satisfied, 'rule-highlight': flashingRuleKeys.has(item.key) }"
        >
          <span class="rule-text-symbol">{{ item.satisfied ? '✓' : '○' }}</span>
          <span class="rule-text-content">{{ item.text }}</span>
        </div>
      </div>
      <p v-if="passwordSubmitError" class="error-msg">{{ passwordSubmitError }}</p>
      <NButton
        v-if="passwordValid && !loading"
        type="success"
        size="large"
        circle
        class="submit-btn"
        @click="handlePasswordSubmit"
      >
        -&gt;
      </NButton>
      <NButton v-else-if="loading" type="success" size="large" circle class="submit-btn" loading />
    </template>

    <template v-else-if="step === 'completed'">
      <p class="step-subtitle">修改完成，请重新登录</p>
      <NButton type="success" size="large" circle class="submit-btn" @click="router.push('/login')">-&gt;</NButton>
    </template>
  </div>
</template>

<style scoped>
.panel-header { display: flex; align-items: center; gap: 12px; width: 100%; }
.panel-title { font-size: 18px; font-weight: 600; color: var(--text-primary); }
.password-body { display: flex; flex-direction: column; align-items: center; gap: 12px; width: 100%; padding-top: 8px; text-align: center; }
.step-subtitle { margin: 0; font-size: 16px; color: var(--text-secondary); }
.error-msg { margin: 0; font-size: 14px; color: var(--text-danger); }
.rules-text-list { display: flex; flex-direction: column; align-items: flex-start; gap: 4px; width: 100%; max-width: 280px; margin-bottom: 4px; text-align: left; }
.rule-text-item { position: relative; display: flex; align-items: center; gap: 6px; font-size: 13px; line-height: 1.5; color: var(--text-primary); }
.rule-text-satisfied { color: var(--text-tertiary); }
.rule-text-suggestion { color: var(--text-secondary); }
.rule-text-symbol { display: inline-flex; align-items: center; justify-content: center; width: 20px; flex-shrink: 0; font-size: 15px; line-height: 1; font-family: 'Segoe UI Symbol', 'Courier New', Consolas, monospace; }
.rule-text-item::after { content: ''; position: absolute; bottom: -1px; left: 0; width: 100%; height: 2px; border-radius: 1px; background: var(--highlight-color); opacity: 0; }
.rule-text-item.rule-highlight::after { animation: highlightLine 0.6s ease forwards; }
@keyframes highlightLine { 0%, 100% { opacity: 0; } 25%, 75% { opacity: 1; } }
</style>
