import { MotionConfig } from 'motion/react'
import { lazy, StrictMode, Suspense } from 'react'
import { createRoot } from 'react-dom/client'

import { ToastProvider } from '@/components/ui/toast'
import { HomePage } from '@/pages/home'
import { initSettings } from '@/stores/settings'

import './index.css'

// 各窗口共用 index.html，按路径渲染页面（mygo 对无扩展名的路径回退到 index.html）。
const SettingsPage = lazy(() => import('@/pages/settings').then(m => ({ default: m.SettingsPage })))

initSettings()

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    {/* 动画始终播放：Windows 关闭「动画效果」时会上报 prefers-reduced-motion，不能据此关闭动画。 */}
    <MotionConfig reducedMotion="never">
      <ToastProvider>
        {location.pathname === '/settings'
          ? (
              <Suspense>
                <SettingsPage />
              </Suspense>
            )
          : (
              <HomePage />
            )}
      </ToastProvider>
    </MotionConfig>
  </StrictMode>,
)
