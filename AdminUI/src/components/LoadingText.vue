<script setup lang="ts">
/* 全站统一的加载指示：纯文本，无进度、无百分比（后端不提供真实进度，伪装进度没有意义）。
   label 留空时显示默认文案「加载中」。 */
withDefaults(
  defineProps<{
    label?: string
    compact?: boolean
  }>(),
  {
    label: '加载中'
  }
)
</script>

<template>
  <div class="loading-text" :class="{ compact }" role="status">{{ label }}</div>
</template>

<style scoped>
.loading-text {
  display: flex;
  align-items: center;
  justify-content: center;
  padding: var(--space-6);
  font-size: var(--font-size-body);
  font-weight: 600;
  color: var(--text-secondary);
}
.loading-text.compact {
  padding: var(--space-4);
  font-size: var(--font-size-caption);
}
</style>
