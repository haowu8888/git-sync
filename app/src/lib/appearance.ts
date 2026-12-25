// 外观相关的常量与 DOM 操作：亮/暗色切换 .dark 类，主题色写入 data-accent。
import type { Settings } from '@/mygo'

export type ThemeMode = 'light' | 'dark' | 'system'

/** 可选主题色，value 与 Go 的 settings.Accents、src/index.css 的 [data-accent] 一致。 */
export const ACCENTS = [
  { value: 'neutral', label: '默认', swatch: 'bg-neutral-900 dark:bg-neutral-100' },
  { value: 'blue', label: '蓝', swatch: 'bg-blue-600 dark:bg-blue-500' },
  { value: 'violet', label: '紫', swatch: 'bg-violet-600 dark:bg-violet-500' },
  { value: 'green', label: '绿', swatch: 'bg-emerald-600 dark:bg-emerald-500' },
  { value: 'orange', label: '橙', swatch: 'bg-orange-600 dark:bg-orange-500' },
  { value: 'rose', label: '玫红', swatch: 'bg-rose-600 dark:bg-rose-500' },
] as const

export const systemDark = matchMedia('(prefers-color-scheme: dark)')

/** 把设置应用到页面。mygo 中 Theme.SetSource 会同步改变 prefers-color-scheme，普通浏览器里靠这里手动覆盖。 */
export function applyAppearance({ theme, accent }: Settings) {
  const root = document.documentElement
  root.classList.toggle('dark', theme === 'dark' || (theme === 'system' && systemDark.matches))
  root.dataset.accent = accent
}
