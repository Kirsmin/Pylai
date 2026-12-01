<script setup lang="ts">
import { computed } from 'vue'
import { useAuthStore } from '@/stores/auth'

const authStore = useAuthStore()
const methods = computed(() => authStore.stepUpTicket?.methods ?? [])
const otpValue = computed<string[]>({
  get: () => authStore.stepUpCode.split('').slice(0, 6),
  set: (value) => { authStore.stepUpCode = value.join('') }
})

function allowOtpDigit(value: string) {
  return /^\d$/.test(value)
}
</script>

<template>
  <NModal
    :show="authStore.stepUpVisible"
    preset="card"
    style="width: min(calc(100vw - 24px), 440px);"
    title="二次验证"
    :mask-closable="false"
    :close-on-esc="false"
  >
    <div class="admin-form-stack">
      <p class="muted mfa-copy">验证后自动继续原操作</p>

      <template v-if="methods.includes('totp')">
        <div class="admin-field">
          <span class="admin-field-label">验证码</span>
          <NInputOtp
            v-model:value="otpValue"
            :length="6"
            :allow-input="allowOtpDigit"
            size="large"
            block
            aria-label="验证码"
          />
        </div>
        <NButton type="primary" :loading="authStore.stepUpBusy" :disabled="authStore.stepUpCode.length !== 6" @click="authStore.verifyStepUpTotp()">
          验证
        </NButton>
      </template>

      <NButton v-if="methods.includes('webauthn')" type="primary" secondary :loading="authStore.stepUpBusy" @click="authStore.verifyStepUpWebAuthn()">
        Passkey 验证
      </NButton>

      <p v-if="authStore.stepUpError" class="error-msg">{{ authStore.stepUpError }}</p>
      <NButton quaternary :disabled="authStore.stepUpBusy" @click="authStore.cancelMfaStepUp()">取消</NButton>
    </div>
  </NModal>
</template>

<style scoped>
.mfa-copy { margin: 0; }
</style>
