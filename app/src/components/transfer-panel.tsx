// 文件传输面板：选择已配对机器，拖拽或选择多个文件/文件夹发送，支持断点续传与自动保存目录管理。

import {
  ArrowDownLeftIcon,
  ArrowUpRightIcon,
  CircleAlertIcon,
  FilePlus2Icon,
  FolderIcon,
  FolderOpenIcon,
  FolderUpIcon,
  PauseIcon,
  PlayIcon,
  RotateCwIcon,
  Trash2Icon,
  UploadCloudIcon,
} from 'lucide-react'
import { onFileDrop } from 'mygo-runtime'
import { useEffect, useState } from 'react'
import type { ComponentProps } from 'react'

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from '@/components/ui/empty'
import { Progress } from '@/components/ui/progress'
import { Tabs, TabsList, TabsTab } from '@/components/ui/tabs'
import { toastManager } from '@/components/ui/toast'
import { Tooltip, TooltipPopup, TooltipTrigger } from '@/components/ui/tooltip'
import { inMyGo } from '@/lib/env'
import { fromNow } from '@/lib/time'
import { cn } from '@/lib/utils'
import { Transfer, Windows } from '@/mygo'
import { errorText } from '@/stores/gitsync'
import type { Machine } from '@/stores/gitsync'
import { useTransferStore } from '@/stores/transfer'
import type { TransferRecord } from '@/stores/transfer'

const STATUS_META: Record<string, { label: string, variant: ComponentProps<typeof Badge>['variant'] }> = {
  running: { label: '传输中', variant: 'info' },
  paused: { label: '已暂停', variant: 'warning' },
  completed: { label: '已完成', variant: 'success' },
  failed: { label: '失败', variant: 'error' },
}

function reportError(title: string) {
  return (err: unknown) => toastManager.add({
    type: 'error',
    title,
    description: <span className="whitespace-pre-line">{errorText(err)}</span>,
  })
}

function formatBytes(bytes: number) {
  if (bytes >= 1024 * 1024 * 1024)
    return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`
  if (bytes >= 1024 * 1024)
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
  if (bytes >= 1024)
    return `${(bytes / 1024).toFixed(1)} KB`
  return `${bytes} B`
}

function formatSpeed(bps?: number) {
  if (!bps || bps <= 0)
    return ''
  return `${formatBytes(bps)}/s`
}

export function TransferPanel({ paired }: { paired: Machine[] }) {
  const transferState = useTransferStore(s => s.state)
  const send = useTransferStore(s => s.send)
  const setConfig = useTransferStore(s => s.setConfig)
  const clearCompleted = useTransferStore(s => s.clearCompleted)

  const [selectedPeer, setSelectedPeer] = useState<string>('')
  const [dragging, setDragging] = useState(false)
  const [picking, setPicking] = useState(false)

  const target = paired.find(m => m.name === selectedPeer) ?? paired[0]

  const startSend = (paths: string[]) => {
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
  }

  // 订阅原生文件拖放（mygo-runtime 提供真实绝对路径，支持多文件与整个文件夹）。
  useEffect(() => {
    if (!inMyGo)
      return
    return onFileDrop(({ paths }) => {
      setDragging(false)
      if (paths.length > 0 && target) {
        if (!target.ip) {
          toastManager.add({
            type: 'warning',
            title: `未设置 ${target.name} 的 IP`,
            description: `请先在终端运行 gitsync address ${target.name} <Tailscale IP>`,
          })
          return
        }
        send(target.name, paths).catch(reportError(`发送到 ${target.name} 失败`))
      }
    })
  }, [send, target])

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

  if (transferState && !transferState.supported) {
    return (
      <Empty>
        <EmptyHeader>
          <EmptyMedia variant="icon">
            <UploadCloudIcon aria-hidden="true" />
          </EmptyMedia>
          <EmptyTitle>当前 gitsync 版本不支持文件传输</EmptyTitle>
          <EmptyDescription>
            请在设置中点击检查更新，一键更新命令行与后台服务后再试。
          </EmptyDescription>
        </EmptyHeader>
        {inMyGo && (
          <EmptyContent>
            <Button type="button" size="sm" onClick={() => Windows.openSettings()}>
              打开设置更新
            </Button>
          </EmptyContent>
        )}
      </Empty>
    )
  }

  if (paired.length === 0) {
    return (
      <Empty>
        <EmptyHeader>
          <EmptyMedia variant="icon">
            <UploadCloudIcon aria-hidden="true" />
          </EmptyMedia>
          <EmptyTitle>还没有已配对的电脑</EmptyTitle>
          <EmptyDescription>
            先在终端运行
            {' '}
            <code className="rounded-sm bg-muted px-1.5 py-0.5 font-mono text-foreground text-xs">gitsync pair</code>
            {' '}
            完成配对后，即可通过 Tailscale 直接加密互传文件和文件夹。
          </EmptyDescription>
        </EmptyHeader>
      </Empty>
    )
  }

  const pickFiles = async () => {
    if (!inMyGo || picking)
      return
    setPicking(true)
    try {
      const paths = await Transfer.pickFiles()
      startSend(paths)
    } catch (err) {
      reportError('选择文件失败')(err)
    } finally {
      setPicking(false)
    }
  }

  const pickFolders = async () => {
    if (!inMyGo || picking)
      return
    setPicking(true)
    try {
      const paths = await Transfer.pickFolders()
      startSend(paths)
    } catch (err) {
      reportError('选择文件夹失败')(err)
    } finally {
      setPicking(false)
    }
  }

  const changeReceiveDir = async () => {
    if (!inMyGo || !transferState)
      return
    try {
      const chosen = await Transfer.pickReceiveDir(transferState.config.receiveDir)
      if (chosen)
        await setConfig(chosen, transferState.config.enabled)
    } catch (err) {
      reportError('修改接收目录失败')(err)
    }
  }

  const transfers = transferState?.transfers ?? []
  const hasCompleted = transfers.some(t => t.status === 'completed')
  const config = transferState?.config

  return (
    <div className="flex flex-col gap-4">
      {transferState?.error && (
        <Alert variant="error">
          <CircleAlertIcon aria-hidden="true" />
          <AlertTitle>读取文件传输状态失败</AlertTitle>
          <AlertDescription className="whitespace-pre-line">{transferState.error}</AlertDescription>
        </Alert>
      )}

      {/* 目标电脑选择 + 接收保存目录摘要 */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex min-w-0 items-center gap-3">
          <Tabs
            value={target?.name ?? ''}
            onValueChange={value => setSelectedPeer(String(value))}
          >
            <TabsList>
              {paired.map(machine => (
                <TabsTab key={machine.name} value={machine.name}>
                  <span>{machine.name}</span>
                  {machine.ip && (
                    <span className="text-muted-foreground text-xs tabular-nums">{machine.ip}</span>
                  )}
                </TabsTab>
              ))}
            </TabsList>
          </Tabs>
        </div>

        {config && (
          <div className="flex min-w-0 items-center gap-2 text-muted-foreground text-xs">
            <FolderIcon aria-hidden="true" className="size-3.5 shrink-0" />
            <span className="max-w-64 truncate" title={config.receiveDir}>
              {config.enabled
                ? `自动保存到 ${config.receiveDir}`
                : '已关闭自动接收'}
            </span>
            {config.receiveDir && (
              <Button
                type="button"
                variant="ghost"
                size="xs"
                disabled={!inMyGo}
                onClick={() => Transfer.openPath(config.receiveDir).catch(reportError('打开目录失败'))}
              >
                打开
              </Button>
            )}
            <Button
              type="button"
              variant="outline"
              size="xs"
              disabled={!inMyGo}
              onClick={changeReceiveDir}
            >
              更改
            </Button>
          </div>
        )}
      </div>

      {/* 拖拽与选择发送区 */}
      <div
        className={cn(
          'flex flex-col items-center justify-center gap-3 rounded-xl border border-dashed px-6 py-7 text-center transition-colors',
          dragging
            ? 'border-primary bg-primary/5'
            : 'border-border bg-muted/30',
        )}
      >
        <div className="flex size-10 items-center justify-center rounded-full bg-background shadow-xs/5 ring-1 ring-border">
          <UploadCloudIcon aria-hidden="true" className="size-5 text-muted-foreground" />
        </div>
        <div className="flex flex-col gap-1">
          <p className="font-medium text-sm">
            {dragging
              ? `松开鼠标，立即发送到 ${target?.name}`
              : `拖入文件或文件夹发送到 ${target?.name}`}
          </p>
          <p className="text-muted-foreground text-xs">
            {target?.ip
              ? `经由 ${target.ip} 端到端加密传输，支持多文件、整个文件夹与断点续传`
              : `未设置 ${target?.name} 的 IP，请先运行 gitsync address ${target?.name} <Tailscale IP>`}
          </p>
        </div>
        <div className="flex items-center gap-2 pt-1">
          <Button
            type="button"
            size="sm"
            disabled={!inMyGo || picking || !target?.ip}
            onClick={pickFiles}
          >
            <FilePlus2Icon aria-hidden="true" />
            选择文件
          </Button>
          <Button
            type="button"
            size="sm"
            variant="outline"
            disabled={!inMyGo || picking || !target?.ip}
            onClick={pickFolders}
          >
            <FolderUpIcon aria-hidden="true" />
            选择文件夹
          </Button>
        </div>
      </div>

      {/* 传输队列与历史记录 */}
      <div className="flex flex-col gap-2">
        <div className="flex items-center justify-between">
          <h2 className="font-medium text-muted-foreground text-xs">
            {`传输记录（${transfers.length}）`}
          </h2>
          {hasCompleted && (
            <Button
              type="button"
              variant="ghost"
              size="xs"
              disabled={!inMyGo}
              onClick={() => clearCompleted().catch(reportError('清除记录失败'))}
            >
              清除已完成
            </Button>
          )}
        </div>

        {transfers.length === 0
          ? (
              <div className="rounded-xl border border-dashed py-10 text-center text-muted-foreground text-sm">
                暂无传输记录，拖入文件或点击上方按钮开始发送
              </div>
            )
          : (
              <div className="divide-y divide-border/70 overflow-hidden rounded-xl border bg-card">
                {transfers.map(record => (
                  <TransferRow key={`${record.direction}:${record.id}`} record={record} />
                ))}
              </div>
            )}
      </div>
    </div>
  )
}

function TransferRow({ record }: { record: TransferRecord }) {
  const pause = useTransferStore(s => s.pause)
  const resume = useTransferStore(s => s.resume)
  const send = useTransferStore(s => s.send)
  const remove = useTransferStore(s => s.remove)

  const isSend = record.direction === 'send'
  const isRunning = record.status === 'running'
  const canResume = isSend && (record.status === 'paused' || record.status === 'failed') && record.sourcePaths.length > 0
  const canResend = isSend && record.status === 'completed' && record.sourcePaths.length > 0
  const revealTarget = !isSend && record.status === 'completed'
    ? (record.savedPaths[0] ?? record.saveDir ?? '')
    : ''

  const percent = record.totalBytes > 0
    ? Math.min(100, Math.round((record.transferredBytes / record.totalBytes) * 100))
    : record.status === 'completed'
      ? 100
      : 0

  const statusMeta = STATUS_META[record.status] ?? { label: record.status, variant: 'secondary' as const }
  const speed = formatSpeed(record.speedBps)

  return (
    <div className="flex flex-col gap-2 px-4 py-3">
      <div className="flex items-start justify-between gap-3">
        <div className="flex min-w-0 items-start gap-2.5">
          <span
            aria-hidden="true"
            className={cn(
              'mt-0.5 flex size-7 shrink-0 items-center justify-center rounded-lg border bg-muted/40',
              isSend ? 'text-primary' : 'text-emerald-600 dark:text-emerald-400',
            )}
          >
            {isSend
              ? <ArrowUpRightIcon className="size-4" />
              : <ArrowDownLeftIcon className="size-4" />}
          </span>
          <div className="flex min-w-0 flex-col gap-0.5">
            <div className="flex min-w-0 items-center gap-2">
              <span className="truncate font-medium text-sm" title={record.title}>
                {record.title}
              </span>
              <Badge variant={statusMeta.variant} className="shrink-0">
                {statusMeta.label}
              </Badge>
            </div>
            <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-muted-foreground text-xs tabular-nums">
              <span>{`${isSend ? '发给' : '来自'} ${record.peer}`}</span>
              <span>·</span>
              <span>
                {record.totalFiles > 1
                  ? `${record.completedFiles}/${record.totalFiles} 个文件`
                  : `${record.totalFiles} 个文件`}
              </span>
              <span>·</span>
              <span>
                {record.status === 'completed'
                  ? formatBytes(record.totalBytes)
                  : `${formatBytes(record.transferredBytes)} / ${formatBytes(record.totalBytes)}`}
              </span>
              {isRunning && speed && (
                <>
                  <span>·</span>
                  <span className="text-foreground">{speed}</span>
                </>
              )}
              {!isRunning && record.updatedAt > 0 && (
                <>
                  <span>·</span>
                  <span>{fromNow(new Date(record.updatedAt * 1000).toISOString())}</span>
                </>
              )}
            </div>
          </div>
        </div>

        <div className="flex shrink-0 items-center gap-1">
          {isRunning && isSend && (
            <ActionButton
              label="暂停传输（保留断点）"
              onClick={() => pause(record.id).catch(reportError('暂停失败'))}
            >
              <PauseIcon aria-hidden="true" />
            </ActionButton>
          )}
          {canResume && (
            <ActionButton
              label="继续传输（断点续传）"
              onClick={() => resume(record.id).catch(reportError('继续传输失败'))}
            >
              <PlayIcon aria-hidden="true" />
            </ActionButton>
          )}
          {canResend && (
            <ActionButton
              label="再次发送"
              onClick={() => send(record.peer, record.sourcePaths).catch(reportError('再次发送失败'))}
            >
              <RotateCwIcon aria-hidden="true" />
            </ActionButton>
          )}
          {revealTarget && (
            <ActionButton
              label="在文件夹中显示"
              onClick={() => {
                if (!inMyGo)
                  return
                if (record.savedPaths.length > 0)
                  Transfer.revealPath(record.savedPaths[0]!).catch(reportError('打开位置失败'))
                else if (record.saveDir)
                  Transfer.openPath(record.saveDir).catch(reportError('打开目录失败'))
              }}
            >
              <FolderOpenIcon aria-hidden="true" />
            </ActionButton>
          )}
          {!isRunning && (
            <ActionButton
              label="移除记录"
              onClick={() => remove(record.id).catch(reportError('移除记录失败'))}
            >
              <Trash2Icon aria-hidden="true" />
            </ActionButton>
          )}
        </div>
      </div>

      {record.status !== 'completed' && (
        <div className="flex flex-col gap-1 pl-9.5">
          <div className="flex items-center gap-2">
            <Progress value={percent} className="flex-1" />
            <span className="w-9 text-right text-muted-foreground text-xs tabular-nums">{`${percent}%`}</span>
          </div>
          {record.currentFile && (
            <span className="truncate text-muted-foreground text-xs" title={record.currentFile}>
              {record.currentFile}
            </span>
          )}
          {record.error && (
            <span className="text-destructive text-xs">{record.error}</span>
          )}
        </div>
      )}
    </div>
  )
}

function ActionButton({ label, children, onClick }: { label: string, children: React.ReactNode, onClick: () => void }) {
  return (
    <Tooltip>
      <TooltipTrigger render={<Button type="button" variant="ghost" size="icon-sm" aria-label={label} onClick={onClick} />}>
        {children}
      </TooltipTrigger>
      <TooltipPopup>{label}</TooltipPopup>
    </Tooltip>
  )
}
