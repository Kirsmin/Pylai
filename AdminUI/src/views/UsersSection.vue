<script setup lang="ts">
import SectionTabs from '@/components/SectionTabs.vue'

const tabs = [
  { label: '用户', name: 'users', activeRoutes: ['users', 'user-detail'] },
  { label: '邀请码', name: 'invite-codes', capability: 'inviteCodes' }
]
</script>

<template>
  <SectionTabs :tabs="tabs" />
</template>