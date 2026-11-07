<script setup lang="ts">
/* 全站统一的加载指示：中央百分比 + 左右两条向外延伸的水平进度条。
   动画仅在客户端计时，百分比循环 0→100；减弱动效偏好下显示静态满格。 */
import { onBeforeUnmount, onMounted, ref } from 'vue'

withDefaults(defineProps<{
  label?: string
  compact?: boolean
}>(), {
  label: ''
})

const pct = ref(0)
let raf = 0
const DURATION = 1600

onMounted(() => {
  const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches
  if (reduced) {
    pct.value = 100
    return
  }
  const start = performance.now()
  const tick = (t: number) => {
    const phase = ((t - start) % DURATION) / DURATION
    pct.value = Math.floor(phase * 100)
    raf = requestAnimationFrame(tick)
  }
  raf = requestAnimationFrame(tick)
})

onBeforeUnmount(() => cancelAnimationFrame(raf))
</script>

<template>
  <div class="loading-bars" :class="{ compact }" role="status" :aria-label="label || '加载中'">
    <div class="loading-bars-row">
      <span class="loading-bar left" aria-hidden="true"><i :style="{ width: `${pct}%` }" /></span>
      <span class="loading-pct mono">{{ pct }}%</span>
      <span class="loading-bar right" aria-hidden="true"><i :style="{ width: `${pct}%` }" /></span>
    </div>
    <p v-if="label" class="loading-label">{{ label }}</p>
  </div>
</template>

<style scoped>
.loading-bars {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: var(--space-3);
  padding: var(--space-6);
}
.loading-bars-row {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  width: min(100%, 420px);
}
.loading-bar {
  flex: 1;
  height: 2px;
  background: var(--surface-active);
  overflow: hidden;
}
.loading-bar i {
  display: block;
  height: 100%;
  background: var(--accent);
  transition: width var(--duration-fast) linear;
}
.loading-bar.left i { margin-left: auto; }
.loading-pct {
  flex-shrink: 0;
  min-width: 44px;
  text-align: center;
  font-size: var(--font-size-body);
  font-weight: 650;
  color: var(--text-primary);
  font-variant-numeric: tabular-nums;
}
.loading-label {
  margin: 0;
  font-size: var(--font-size-caption);
  color: var(--text-secondary);
}
.loading-bars.compact { padding: var(--space-4); }
.loading-bars.compact .loading-bars-row { width: min(100%, 240px); }
.loading-bars.compact .loading-pct { font-size: var(--font-size-caption); }
</style>
