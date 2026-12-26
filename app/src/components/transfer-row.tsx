import {
  ArrowDownLeftIcon,
  ArrowUpRightIcon,
  FolderOpenIcon,
  PauseIcon,
  PlayIcon,
  RotateCwIcon,
  Trash2Icon,
} from 'lucide-react'
import type { ComponentProps } from 'react'

import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Progress } from '@/components/ui/progress'
import { Tooltip, TooltipPopup, TooltipTrigger } from '@/components/ui/tooltip'
import { inMyGo } from '@/lib/env'
import { fromNow } from '@/lib/time'
import { cn } from '@/lib/utils'
import { Transfer } from '@/mygo'
import { useTransferStore } from '@/stores/transfer'
import type { TransferRecord } from '@/stores/transfer'

import { reportError } from './transfer-error'

const STATUS_META: Record<string, { label: string, variant: ComponentProps<typeof Badge>['variant'] }> = {
  running: { label: '传输中', variant: 'info' },
  pausing: { label: '正在暂停', variant: 'warning' },
  paused: { label: '已暂停', variant: 'warning' },
  completed: { label: '已完成', variant: 'success' },
  failed: { label: '失败', variant: 'error' },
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

export function TransferRow({ record }: { record: TransferRecord }) {
  const pause = useTransferStore(s => s.pause)
  const resume = useTransferStore(s => s.resume)
  const send = useTransferStore(s => s.send)
  const remove = useTransferStore(s => s.remove)

  const isSend = record.direction === 'send'
  const isPausing = record.status === 'pausing'
  const isRunning = record.status === 'running' || isPausing
  const activity = isPausing
    ? '正在保存断点，请稍候'
    : record.stage || record.currentFile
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
              {isRunning && !isPausing && speed && (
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
          {record.status === 'running' && isSend && (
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
            <Progress
              aria-label={`${record.title} 传输进度`}
              value={record.stage && percent === 0
                ? null
                : percent}
              className="flex-1"
            />
            <span className="w-9 text-right text-muted-foreground text-xs tabular-nums">{`${percent}%`}</span>
          </div>
          {activity && (
            <span className="truncate text-muted-foreground text-xs" title={activity}>
              {activity}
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
