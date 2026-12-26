import { useEffect } from 'react'
import { create } from 'zustand'

import { Button } from '@/components/ui/button'
import { Switch } from '@/components/ui/switch'
import { toastManager } from '@/components/ui/toast'
import { inMyGo } from '@/lib/env'
import { GitSync } from '@/mygo'
import type { BackgroundState } from '@/mygo'
import { errorText } from '@/stores/gitsync'

const REFRESH_MS = 5000
type Option = keyof BackgroundState

interface ServiceState {
  status?: BackgroundState
  error?: string
  pending?: Option
  refresh: () => Promise<void>
  change: (option: Option, value: boolean) => Promise<void>
}

const useService = create<ServiceState>()((set, get) => {
  let reading: Promise<void> | undefined

  async function read() {
    try {
      set({ status: await GitSync.background(), error: undefined })
    } catch (err) {
      set({
        status: undefined,
        error: errorText(err),
      })
    }
  }

  return {
    refresh: async () => {
      if (!inMyGo || get().pending)
        return
      reading ??= read().finally(() => {
        reading = undefined
      })
      await reading
    },
    change: async (option, value) => {
      if (get().pending)
        return
      set({ pending: option })
      try {
        if (option === 'running')
          await GitSync.setRunning(value)
        else
          await GitSync.setAutostart(value)
      } catch (err) {
        toastManager.add({
          type: 'error',
          title: '操作 CLI 失败',
          description: errorText(err),
        })
      } finally {
        // 忽略操作前的查询结果，始终以命令完成后的实际状态为准。
        await reading
        await read()
        set({ pending: undefined })
      }
    },
  }
})

function watchService() {
  if (!inMyGo)
    return
  const refresh = () => {
    if (!document.hidden)
      void useService.getState().refresh()
  }
  refresh()
  const timer = setInterval(refresh, REFRESH_MS)
  window.addEventListener('focus', refresh)
  document.addEventListener('visibilitychange', refresh)
  return () => {
    clearInterval(timer)
    window.removeEventListener('focus', refresh)
    document.removeEventListener('visibilitychange', refresh)
  }
}

export function AutostartControl() {
  const { status, pending, change } = useService()
  return (
    <Switch
      aria-label="开机自启 CLI"
      checked={status?.autostart ?? false}
      disabled={!status || !!pending}
      onCheckedChange={value => change('autostart', value)}
    />
  )
}

export function ServiceDescription() {
  const { status, error } = useService()
  if (!inMyGo)
    return <>请在桌面端管理后台同步</>
  if (error)
    return <span role="alert" className="wrap-anywhere text-destructive-foreground">{error}</span>
  if (!status)
    return <>正在读取状态…</>
  return (
    <span role="status">
      {status.running
        ? '运行中 · 关闭后本机暂停同步，保留目录设置'
        : '已关闭 · 启动后恢复同步已启用的目录'}
    </span>
  )
}

export function ServiceControl() {
  const { status, error, pending, change, refresh } = useService()
  useEffect(watchService, [])
  if (error)
    return <Button size="sm" variant="outline" onClick={refresh}>重试</Button>
  return (
    <Button
      size="sm"
      variant="outline"
      disabled={!status || !!pending}
      loading={pending === 'running' || (inMyGo && !status)}
      onClick={() => change('running', !status?.running)}
    >
      {status?.running
        ? '关闭 CLI'
        : '启动 CLI'}
    </Button>
  )
}
