import { ref } from 'vue'

const media = window.matchMedia('(prefers-color-scheme: dark)')
const isDark = ref(media.matches)
media.addEventListener('change', (event) => { isDark.value = event.matches })

export function useDark() {
  return isDark
}