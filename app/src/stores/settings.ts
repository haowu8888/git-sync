// 用户设置的前端状态（zustand）。数据源是 Go 侧的 settings.json：
// 启动时读取、订阅 settingsChanged（其它窗口修改或手动编辑文件时触发），修改时交给 Go 保存。
// persist 把最近一次设置缓存到 localStorage，index.html 的内联脚本据此在首帧前应用，避免闪色。
import { create } from 'zustand'
import { persist } from 'zustand/middleware'

import { applyAppearance, systemDark } from '@/lib/appearance'
import { inMyGo } from '@/lib/env'
import { events, Settings as SettingsService } from '@/mygo'
import type { Settings } from '@/mygo'

export type { Settings }

/** localStorage 键名，index.html 的内联脚本读取同一个键。 */
export const SETTINGS_CACHE_KEY = 'settings'

const DEFAULT: Settings = { theme: 'system', accent: 'neutral', autoCheckUpdate: true }

interface SettingsState {
  settings: Settings
  /** 修改设置：先在本窗口生效，再交给 Go 保存并广播；失败时回滚到 Go 侧的值。 */
  update: (patch: Partial<Settings>) => Promise<void>
}

export const useSettingsStore = create<SettingsState>()(
  persist(
    (set, get) => ({
      settings: DEFAULT,
      update: async patch => {
        const next = {
          ...get().settings,
          ...patch,
        }
        set({ settings: next })
        if (!inMyGo)
          return
        try {
          await SettingsService.update(next)
        } catch (err) {
          set({ settings: await SettingsService.get() })
          throw err
        }
      },
    }),
    {
      name: SETTINGS_CACHE_KEY,
      version: 1,
      partialize: state => ({ settings: state.settings }),
    },
  ),
)

/** 启动时调用一次：把设置应用到页面，并与 Go 侧保持同步。 */
export function initSettings() {
  const apply = () => applyAppearance(useSettingsStore.getState().settings)
  apply()
  useSettingsStore.subscribe((state, prev) => {
    if (state.settings !== prev.settings)
      apply()
  })
  systemDark.addEventListener('change', apply)

  if (!inMyGo)
    return
  const receive = (settings: Settings) => useSettingsStore.setState({ settings })
  SettingsService.get().then(receive)
  events.settingsChanged.on(receive)
}
