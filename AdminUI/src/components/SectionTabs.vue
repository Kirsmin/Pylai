<script setup lang="ts">
import { computed } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useAuthStore } from '@/stores/auth'

interface SectionTab {
  label: string
  name: string
  capability?: string
  activeRoutes?: string[]
}

const props = defineProps<{ tabs: SectionTab[] }>()
const authStore = useAuthStore()
const route = useRoute()
const router = useRouter()

const visibleTabs = computed(() =>
  props.tabs.filter((tab) => !tab.capability || authStore.hasCapability(tab.capability))
)

function isActive(tab: SectionTab): boolean {
  const names = tab.activeRoutes ?? [tab.name]
  return typeof route.name === 'string' && names.includes(route.name)
}
</script>

<template>
  <div class="admin-page">
    <div v-if="visibleTabs.length > 1" class="tab-bar" role="tablist">
      <button
        v-for="tab in visibleTabs"
        :key="tab.name"
        type="button"
        role="tab"
        :aria-selected="isActive(tab)"
        :class="['tab-item', { active: isActive(tab) }]"
        @click="router.push({ name: tab.name })"
      >
        {{ tab.label }}
      </button>
    </div>
    <router-view v-slot="{ Component }">
      <transition name="page" mode="out-in">
        <component :is="Component" />
      </transition>
    </router-view>
  </div>
</template>