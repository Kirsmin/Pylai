import { createRouter, createWebHistory } from 'vue-router'
import { useAuthStore } from '@/stores/auth'

const HomeView = () => import('@/views/HomeView.vue')
const LoginView = () => import('@/views/LoginView.vue')
const UsersSection = () => import('@/views/UsersSection.vue')
const UsersView = () => import('@/views/UsersView.vue')
const UserDetailView = () => import('@/views/UserDetailView.vue')
const InviteCodesView = () => import('@/views/InviteCodesView.vue')
const ClientsView = () => import('@/views/ClientsView.vue')
const ClientDetailView = () => import('@/views/ClientDetailView.vue')
const SecuritySection = () => import('@/views/SecuritySection.vue')
const BansView = () => import('@/views/BansView.vue')
const AuditLogsView = () => import('@/views/AuditLogsView.vue')
const SecurityView = () => import('@/views/SecurityView.vue')
const NotFoundView = () => import('@/views/NotFoundView.vue')

export const RETURN_TO_KEY = 'admin.returnTo'

const router = createRouter({
  history: createWebHistory(import.meta.env.BASE_URL),
  routes: [
    { path: '/', name: 'home', component: HomeView, meta: { pageTitle: '概览' } },
    { path: '/login', name: 'login', component: LoginView, meta: { pageTitle: '登录' } },
    {
      path: '/users',
      component: UsersSection,
      meta: { pageTitle: '用户', capability: 'users' },
      children: [
        { path: '', name: 'users', component: UsersView, meta: { pageTitle: '用户' } },
        { path: 'invites', name: 'invite-codes', component: InviteCodesView, meta: { pageTitle: '邀请码', capability: 'inviteCodes' } },
        { path: ':uid', name: 'user-detail', component: UserDetailView, meta: { pageTitle: '用户详情' } }
      ]
    },
    { path: '/clients', name: 'clients', component: ClientsView, meta: { pageTitle: '应用', capability: 'clients' } },
    { path: '/clients/:id', name: 'client-detail', component: ClientDetailView, meta: { pageTitle: '应用详情', capability: 'clients' } },
    {
      path: '/security',
      component: SecuritySection,
      meta: { pageTitle: '安全' },
      children: [
        {
          path: '',
          name: 'security',
          redirect: () => {
            const authStore = useAuthStore()
            if (authStore.hasCapability('bans')) return { name: 'bans' }
            if (authStore.hasCapability('auditLogs')) return { name: 'audit-logs' }
            return { name: 'account-security' }
          }
        },
        { path: 'bans', name: 'bans', component: BansView, meta: { pageTitle: '封禁', capability: 'bans' } },
        { path: 'audit', name: 'audit-logs', component: AuditLogsView, meta: { pageTitle: '审计', capability: 'auditLogs' } },
        { path: 'account', name: 'account-security', component: SecurityView, meta: { pageTitle: '账户安全' } }
      ]
    },
    { path: '/invite-codes', redirect: { name: 'invite-codes' } },
    { path: '/bans', redirect: { name: 'bans' } },
    { path: '/audit-logs', redirect: { name: 'audit-logs' } },
    { path: '/:pathMatch(.*)*', name: 'not-found', component: NotFoundView, meta: { pageTitle: '页面不存在' } }
  ]
})

function requiredCapability(to: { matched: Array<{ meta: Record<string, unknown> }> }): string | undefined {
  for (let i = to.matched.length - 1; i >= 0; i--) {
    const capability = to.matched[i]?.meta.capability
    if (typeof capability === 'string') return capability
  }
  return undefined
}

router.beforeEach((to) => {
  const authStore = useAuthStore()

  if (to.name === 'login') {
    if (authStore.isAuthenticated) return { name: 'home' }
    return
  }

  if (!authStore.isAuthenticated) {
    if (to.fullPath !== '/') sessionStorage.setItem(RETURN_TO_KEY, to.fullPath)
    return { name: 'login' }
  }

  const capability = requiredCapability(to)
  if (capability && !authStore.hasCapability(capability)) {
    sessionStorage.setItem(RETURN_TO_KEY, to.fullPath)
    return { name: 'home' }
  }

  if (to.name === 'home') {
    const returnTo = sessionStorage.getItem(RETURN_TO_KEY)
    sessionStorage.removeItem(RETURN_TO_KEY)
    if (returnTo && returnTo !== '/') {
      const target = router.resolve(returnTo)
      const targetCapability = requiredCapability(target)
      if (!targetCapability || authStore.hasCapability(targetCapability)) {
        return target
      }
    }
  }

  const pageTitle = String(to.meta.pageTitle || 'Pylai Admin')
  document.title = pageTitle === 'Pylai Admin' ? pageTitle : `${pageTitle} · Pylai Admin`
})

export default router