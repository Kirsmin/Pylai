<script setup lang="ts">
import { useRouter } from 'vue-router'

const router = useRouter()
</script>

<template>
  <div class="not-found">
    <p class="not-found-code mono">404</p>
    <h1 class="not-found-title">页面不存在</h1>
    <NButton type="primary" @click="router.push('/')">返回概览</NButton>
  </div>
</template>

<style scoped>
.not-found {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: var(--space-3);
  min-height: 50vh;
  text-align: center;
}
.not-found-code { margin: 0; font-size: 40px; font-weight: 700; line-height: 1; color: var(--text-tertiary); }
.not-found-title { margin: 0 0 var(--space-2); font-size: var(--font-size-section); line-height: var(--line-height-section); font-weight: 650; color: var(--text); }
</style>