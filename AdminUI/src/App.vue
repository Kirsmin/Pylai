<script setup lang="ts">
import { computed, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { darkTheme } from 'naive-ui'
import type { GlobalThemeOverrides } from 'naive-ui'
import { useAuthStore } from '@/stores/auth'
import { useDark } from '@/composables/useDark'
import { API_BASE } from '@/utils/http'
import AdminLayout from '@/components/AdminLayout.vue'
import LoadingText from '@/components/LoadingText.vue'

const authStore = useAuthStore()
const isDark = useDark()
const route = useRoute()
const router = useRouter()

watch(
  () => authStore.isAuthenticated,
  (authenticated) => {
    if (authStore.initialized && !authenticated && route.name !== 'login') {
      void router.replace({ name: 'login' })
    }
  }
)

const themeOverrides = computed<GlobalThemeOverrides>(() => {
  const dark = isDark.value
  const ink = dark ? '#e6e8e8' : '#17191b'
  const inkHover = dark ? '#f2f4f4' : '#2a2d30'
  const inkPressed = dark ? '#cfd3d3' : '#0f1113'
  const inkText = dark ? '#101214' : '#ffffff'
  const accent = dark ? '#3ec3dc' : '#0e7490'
  const accentHover = dark ? '#5fd0e5' : '#0b5f75'
  const accentPressed = dark ? '#2fa8bf' : '#094e61'
  const ring = dark ? 'rgba(62, 195, 220, 0.3)' : 'rgba(14, 116, 144, 0.24)'

  return {
    common: {
      fontFamily: 'var(--font-family)',
      fontFamilyMono: 'var(--font-family-mono)',
      borderRadius: '0px',
      borderRadiusSmall: '0px',
      primaryColor: ink,
      primaryColorHover: inkHover,
      primaryColorPressed: inkPressed,
      primaryColorSuppl: ink,
      successColor: accent,
      successColorHover: accentHover,
      successColorPressed: accentPressed,
      errorColor: dark ? '#e07070' : '#bf3f3e',
      warningColor: dark ? '#d3a04c' : '#96650d',
      infoColor: dark ? '#7da2d4' : '#416fae'
    },
    Button: {
      borderRadiusMedium: '0px',
      borderRadiusSmall: '0px',
      borderRadiusTiny: '0px',
      borderRadiusLarge: '0px',
      fontWeight: '500',
      textColorPrimary: inkText,
      textColorHoverPrimary: inkText,
      textColorPressedPrimary: inkText,
      textColorFocusPrimary: inkText,
      rippleColorPrimary: ink
    },
    Card: { borderRadius: '0px' },
    Modal: { borderRadius: '0px' },
    Dialog: { borderRadius: '0px' },
    Tag: { borderRadius: '0px' },
    Input: {
      borderRadius: '0px',
      borderFocus: accent,
      boxShadowFocus: `0 0 0 2px ${ring}`,
      caretColor: accent,
      loadingColor: accent
    },
    Switch: { railColorActive: accent },
    Checkbox: { colorChecked: accent, borderChecked: accent, borderFocus: accent },
    Radio: { colorChecked: accent, borderChecked: accent, borderFocus: accent }
  }
})
</script>

<template>
  <NConfigProvider :theme="isDark ? darkTheme : null" :theme-overrides="themeOverrides">
    <NMessageProvider>
      <NDialogProvider>
        <div v-if="!authStore.initialized" class="boot-loading">
          <LoadingText compact />
        </div>
        <router-view v-else-if="route.name === 'login'" />
        <div v-else-if="!authStore.isAuthenticated" class="boot-loading">
          <LoadingText compact />
        </div>
        <div v-else-if="!authStore.adminAccess" class="forbidden-page">
          <div class="forbidden-body rise-in">
            <span class="forbidden-code mono">403</span>
            <p class="forbidden-text">无管理权限</p>
            <NButton type="primary" tag="a" :href="`${API_BASE}/`">返回用户中心</NButton>
          </div>
        </div>
        <AdminLayout v-else>
          <router-view v-slot="{ Component }">
            <transition name="page" mode="out-in">
              <component :is="Component" />
            </transition>
          </router-view>
        </AdminLayout>
      </NDialogProvider>
    </NMessageProvider>
  </NConfigProvider>
</template>

<style scoped>
.boot-loading {
  position: fixed;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--page-bg);
}
.forbidden-page {
  position: fixed;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 24px;
  background: var(--page-bg);
}
.forbidden-body {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 12px;
}
.forbidden-code {
  font-size: 40px;
  font-weight: 700;
  line-height: 1;
  color: var(--text-tertiary);
}
.forbidden-text {
  margin: 0 0 6px;
  font-size: 14px;
  font-weight: 600;
  color: var(--text-primary);
}
</style>