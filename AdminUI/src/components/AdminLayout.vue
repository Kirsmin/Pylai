<script setup lang="ts">
import { computed, ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import type { Component } from 'vue'
import { useMessage } from 'naive-ui'
import { Apps, CaretDown, ChevronLeft, ChevronRight, Gauge, Logout, ShieldLock, Users } from '@vicons/tabler'
import { useAuthStore } from '@/stores/auth'
import MfaStepUpModal from '@/components/MfaStepUpModal.vue'

const authStore = useAuthStore()
const route = useRoute()
const router = useRouter()
const message = useMessage()

interface NavItem {
  key: string
  name: string
  route: string
  icon: Component
}

const navItems = computed<NavItem[]>(() => {
  const items: NavItem[] = [{ key: 'home', name: '概览', route: '/', icon: Gauge }]
  if (authStore.hasCapability('users')) items.push({ key: 'users', name: '用户', route: '/users', icon: Users })
  if (authStore.hasCapability('clients')) items.push({ key: 'clients', name: '应用', route: '/clients', icon: Apps })
  items.push({ key: 'security', name: '安全', route: '/security', icon: ShieldLock })
  return items
})

function isActive(path: string): boolean {
  if (path === '/') return route.path === '/'
  return route.path === path || route.path.startsWith(`${path}/`)
}

const activeIndex = computed(() => {
  const index = navItems.value.findIndex((item) => isActive(item.route))
  return String(index + 1).padStart(2, '0')
})

function navTo(path: string) {
  void router.push(path)
}

const COLLAPSE_STORAGE_KEY = 'admin.sidebarCollapsed'
const collapsed = ref(localStorage.getItem(COLLAPSE_STORAGE_KEY) === '1')
function toggleCollapse() {
  collapsed.value = !collapsed.value
  localStorage.setItem(COLLAPSE_STORAGE_KEY, collapsed.value ? '1' : '0')
}

const avatarLetter = computed(() => {
  const name = authStore.displayName || authStore.group || '?'
  return name.trim().charAt(0).toUpperCase() || '?'
})

const userMenuOptions = computed(() => [
  { label: '账户安全', key: 'security' },
  { type: 'divider' as const, key: 'divider' },
  { label: '退出登录', key: 'logout' }
])

async function onUserMenuSelect(key: string) {
  if (key === 'security') {
    navTo('/security/account')
  } else if (key === 'logout') {
    try {
      await authStore.logout()
    } catch {
      message.error('退出失败')
    }
  }
}

const appVersion = __APP_VERSION__
</script>

<template>
  <div :class="['admin-shell', { collapsed }]">
    <aside class="admin-sidebar">
      <button type="button" class="sidebar-brand" aria-label="返回概览" @click="navTo('/')">
        <span class="brand-mark cut-sm">P</span>
        <span class="brand-name">Pylai Admin</span>
      </button>

      <nav class="sidebar-nav" aria-label="管理导航">
        <button
          v-for="(item, index) in navItems"
          :key="item.key"
          type="button"
          :class="['nav-item', { active: isActive(item.route) }]"
          :title="collapsed ? item.name : undefined"
          @click="navTo(item.route)"
        >
          <span class="nav-index mono">{{ String(index + 1).padStart(2, '0') }}</span>
          <span class="nav-icon"><NIcon :component="item.icon" /></span>
          <span class="nav-label truncate">{{ item.name }}</span>
        </button>
      </nav>

      <div class="sidebar-footer">
        <div class="user-card">
          <span class="user-avatar">{{ avatarLetter }}</span>
          <div class="user-meta">
            <span class="user-name truncate">{{ authStore.displayName || authStore.user?.name }}</span>
            <span class="user-group mono truncate">{{ authStore.group }}</span>
          </div>
        </div>
        <div class="footer-row">
          <span class="footer-version mono">v{{ appVersion }}</span>
          <div class="footer-actions">
            <button
              class="icon-btn"
              type="button"
              :title="collapsed ? '展开侧栏' : '折叠侧栏'"
              :aria-label="collapsed ? '展开侧栏' : '折叠侧栏'"
              @click="toggleCollapse"
            >
              <NIcon :component="collapsed ? ChevronRight : ChevronLeft" />
            </button>
            <button class="icon-btn" type="button" title="退出登录" aria-label="退出登录" @click="onUserMenuSelect('logout')">
              <NIcon :component="Logout" />
            </button>
          </div>
        </div>
      </div>
    </aside>

    <div class="admin-main">
      <header class="admin-header">
        <div class="header-left">
          <span class="mobile-brand brand-mark cut-sm">P</span>
          <span class="header-index mono">{{ activeIndex }}</span>
          <span class="header-title truncate">{{ route.meta.pageTitle }}</span>
        </div>
        <NDropdown :options="userMenuOptions" placement="bottom-end" @select="onUserMenuSelect">
          <button class="user-menu-trigger" type="button" aria-label="用户菜单">
            <span class="user-avatar">{{ avatarLetter }}</span>
            <span class="user-menu-name truncate">{{ authStore.displayName }}</span>
            <NIcon class="user-menu-caret" :component="CaretDown" />
          </button>
        </NDropdown>
      </header>
      <main class="admin-content">
        <slot />
      </main>
    </div>

    <nav class="mobile-tabbar" aria-label="管理导航">
      <button
        v-for="item in navItems"
        :key="item.key"
        type="button"
        :class="['tabbar-item', { active: isActive(item.route) }]"
        @click="navTo(item.route)"
      >
        <NIcon class="tabbar-icon" :component="item.icon" />
        <span class="tabbar-label">{{ item.name }}</span>
      </button>
    </nav>

    <MfaStepUpModal />
  </div>
</template>