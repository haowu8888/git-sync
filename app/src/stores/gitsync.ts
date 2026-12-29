// gitsync 的同步目录（zustand）。数据全部来自命令行程序 gitsync（Go 侧 internal/gitsync），
// 终端里的操作、对方机器的变化都不会通知界面，因此窗口可见时定时重新读取。
import { create } from 'zustand'

import { inMyGo } from '@/lib/env'
import { GitSync } from '@/mygo'
import type { Folder, Link, Machine, Overview } from '@/mygo'

export type { Folder, Link, Machine, Overview }

const REFRESH_MS = 5000

interface GitSyncState {
  /** 第一次读取完成前为 undefined。 */
  overview?: Overview
  /** 最近一次读取失败的原因；此时 overview 仍是上次的内容。 */
  error?: string
  /** 正在切换的目录：编号 → 目标状态。 */
  switching: Record<number, boolean>
  /** 正在从同步列表移除的目录编号。 */
  removing: Record<number, true>
  refresh: () => Promise<void>
  /** 启动或停止这些目录；个别失败时其余的照常进行，最后抛出原因。 */
  setEnabled: (ids: number[], enabled: boolean) => Promise<void>
  /** 停止并从同步列表移除这些目录（不删除本地文件）；同时通知关联的机器取消关联。 */
  remove: (ids: number[]) => Promise<void>
  /** 读取并保持更新，返回停止函数。 */
  subscribe: () => () => void
}

/** 普通浏览器中调试界面时使用示例数据，正式构建不包含。 */
async function load(): Promise<Overview> {
  if (inMyGo)
    return GitSync.overview()
  // 直接写 import.meta.env.DEV，构建时才能去掉示例数据。
  if (import.meta.env.DEV)
    return (await import('./gitsync-sample')).sample()
  throw new Error('请在桌面应用中打开')
}

export function errorText(err: unknown) {
  return err instanceof Error
    ? err.message
    : String(err)
}

export const useGitSyncStore = create<GitSyncState>()((set, get) => {
  let loading: Promise<void> | undefined

  const read = async () => {
    try {
      set({ overview: await load(), error: undefined })
    } catch (err) {
      set({
        error: errorText(err),
      })
    }
  }

  return {
    switching: {},
    removing: {},
    refresh: () => {
      loading ??= read().finally(() => {
        loading = undefined
      })
      return loading
    },
    setEnabled: async (requested, enabled) => {
      const ids = requested.filter(id => !(id in get().switching) && !(id in get().removing))
      if (ids.length === 0)
        return
      set(state => ({
        switching: {
          ...state.switching,
          ...Object.fromEntries(ids.map(id => [id, enabled])),
        },
      }))
      try {
        if (inMyGo)
          await GitSync.setEnabled(ids, enabled)
      } finally {
        // 正在进行的读取可能早于这次切换，等它结束后重新读取。
        await loading
        await get().refresh()
        set(state => ({
          switching: Object.fromEntries(Object.entries(state.switching).filter(([id]) => !ids.includes(Number(id)))),
        }))
      }
    },
    remove: async requested => {
      const ids = requested.filter(id => !(id in get().switching) && !(id in get().removing))
      if (ids.length === 0)
        return
      set(state => ({
        removing: {
          ...state.removing,
          ...Object.fromEntries(ids.map(id => [id, true as const])),
        },
      }))
      try {
        if (inMyGo)
          await GitSync.remove(ids)
      } finally {
        await loading
        await get().refresh()
        set(state => ({
          removing: Object.fromEntries(Object.entries(state.removing).filter(([id]) => !ids.includes(Number(id)))),
        }))
      }
    },
    subscribe: () => {
      const refreshIfVisible = () => {
        if (!document.hidden)
          get().refresh()
      }
      get().refresh()
      const timer = setInterval(refreshIfVisible, REFRESH_MS)
      addEventListener('focus', refreshIfVisible)
      document.addEventListener('visibilitychange', refreshIfVisible)
      return () => {
        clearInterval(timer)
        removeEventListener('focus', refreshIfVisible)
        document.removeEventListener('visibilitychange', refreshIfVisible)
      }
    },
  }
})
