import { onFileDrop } from 'mygo-runtime'
import { useCallback, useEffect, useState } from 'react'

import { toastManager } from '@/components/ui/toast'
import { inMyGo } from '@/lib/env'
import type { Machine } from '@/stores/gitsync'
import { useTransferStore } from '@/stores/transfer'

import { reportError } from './transfer-error'

export function useTransferDrop(target: Machine | undefined) {
  const send = useTransferStore(s => s.send)
  const [dragging, setDragging] = useState(false)
  const startSend = useCallback((paths: string[]) => {
    if (!target || paths.length === 0)
      return
    if (!target.ip) {
      toastManager.add({
        type: 'warning',
        title: `未设置 ${target.name} 的 IP`,
        description: `请先在终端运行 gitsync address ${target.name} <Tailscale IP>`,
      })
      return
    }
    send(target.name, paths).catch(reportError(`发送到 ${target.name} 失败`))
  }, [send, target])

  // 订阅原生文件拖放（mygo-runtime 提供真实绝对路径，支持多文件与整个文件夹）。
  useEffect(() => {
    if (!inMyGo)
      return
    return onFileDrop(({ paths }) => {
      setDragging(false)
      startSend(paths)
    })
  }, [startSend])

  // 用 DOM drag 事件显示拖放高亮状态（不调用 preventDefault 以免拦截原生 OnFileDrop）。
  useEffect(() => {
    let depth = 0
    const onEnter = (e: DragEvent) => {
      if (e.dataTransfer?.types.includes('Files')) {
        depth += 1
        setDragging(true)
      }
    }
    const onLeave = () => {
      depth = Math.max(0, depth - 1)
      if (depth === 0)
        setDragging(false)
    }
    const onDrop = () => {
      depth = 0
      setDragging(false)
    }
    addEventListener('dragenter', onEnter)
    addEventListener('dragleave', onLeave)
    addEventListener('drop', onDrop)
    return () => {
      removeEventListener('dragenter', onEnter)
      removeEventListener('dragleave', onLeave)
      removeEventListener('drop', onDrop)
    }
  }, [])

  return { dragging, startSend }
}
