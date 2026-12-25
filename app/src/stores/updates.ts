// 应用更新状态（zustand）。由 Go 侧从 Cloudreve 网盘检查与安装，这里只负责读取、订阅与转发操作。
import { create } from 'zustand'

import { inMyGo } from '@/lib/env'
import { events, Updates } from '@/mygo'
import type { UpdateState } from '@/mygo'

export type { UpdateState }

interface UpdatesStore {
  /** 尚未从 Go 读取到时为 undefined（如普通浏览器中调试）。 */
  state?: UpdateState
  /** 读取当前状态并订阅 updatesChanged，返回取消订阅函数。 */
  subscribe: () => () => void
  check: () => Promise<void>
  install: () => Promise<void>
  setAutoCheck: (on: boolean) => Promise<void>
}

export const useUpdatesStore = create<UpdatesStore>()(set => {
  const patch = (next: Partial<UpdateState>) =>
    set(store => (store.state
      ? {
          state: {
            ...store.state,
            ...next,
          },
        }
      : store))

  return {
    state: undefined,
    subscribe: () => {
      if (!inMyGo)
        return () => {}
      Updates.state().then(state => set({ state }))
      return events.updatesChanged.on(state => set({ state }))
    },
    check: async () => {
      if (!inMyGo)
        return
      await Updates.check()
    },
    install: async () => {
      if (!inMyGo)
        return
      await Updates.install()
    },
    setAutoCheck: async on => {
      patch({ autoCheck: on })
      if (inMyGo)
        await Updates.setAutoCheck(on)
    },
  }
})
