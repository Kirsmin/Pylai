<script setup lang="ts">
/* 列表筛选容器：桌面端平铺；移动端折叠为一条「筛选」入口，
   已启用筛选时自动展开并显示数量徽标。 */
import { ref, watch } from 'vue'
import { NIcon } from 'naive-ui'
import { AdjustmentsHorizontal, ChevronDown } from '@vicons/tabler'

const props = defineProps<{ activeCount: number }>()
const open = ref(false)

watch(() => props.activeCount, (count) => {
  if (count > 0) open.value = true
}, { immediate: true })
</script>

<template>
  <div class="admin-filter-panel filter-panel" :class="{ open }">
    <button
      type="button"
      class="filter-toggle"
      :aria-expanded="open"
      @click="open = !open"
    >
      <NIcon :component="AdjustmentsHorizontal" />
      <span>筛选</span>
      <span v-if="activeCount" class="filter-count">{{ activeCount }}</span>
      <NIcon class="filter-caret" :component="ChevronDown" />
    </button>
    <div class="filter-body">
      <slot />
    </div>
  </div>
</template>

<style scoped>
.filter-toggle { display: none; }
.filter-body { display: contents; }

@media (max-width: 768px) {
  .filter-toggle {
    width: 100%;
    min-height: 44px;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 0 12px;
    border: 0;
    background: transparent;
    color: var(--text-secondary);
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
    text-align: left;
  }
  .filter-toggle:hover { color: var(--text-primary); }
  .filter-count {
    min-width: 20px;
    height: 20px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 0 6px;
    background: var(--accent);
    color: #fff;
    font-size: 11px;
    font-weight: 700;
  }
  .filter-caret { margin-left: auto; transition: transform var(--transition-base); }
  .filter-panel.open .filter-caret { transform: rotate(180deg); }
  .filter-body { display: none; }
  .filter-panel.open .filter-body {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding-top: 12px;
    border-top: 1px solid var(--divider);
  }
}
</style>
