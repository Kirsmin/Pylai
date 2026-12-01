<script setup lang="ts">
import SectionTabs from '@/components/SectionTabs.vue'

const tabs = [
  { label: '封禁', name: 'bans', capability: 'bans' },
  { label: '审计', name: 'audit-logs', capability: 'auditLogs' },
  { label: '账户安全', name: 'account-security' }
]
</script>

<template>
  <SectionTabs :tabs="tabs" />
</template>