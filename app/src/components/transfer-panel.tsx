// 文件传输面板：选择已配对机器，拖拽或选择多个文件/文件夹发送，支持断点续传与自动保存目录管理。

import {
  CircleAlertIcon,
  FilePlus2Icon,
  FolderIcon,
  FolderUpIcon,
  UploadCloudIcon,
} from 'lucide-react'
import { useState } from 'react'

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from '@/components/ui/empty'
import { Tabs, TabsList, TabsTab } from '@/components/ui/tabs'
import { inMyGo } from '@/lib/env'
import { cn } from '@/lib/utils'
import { Transfer, Windows } from '@/mygo'
import type { Machine } from '@/stores/gitsync'
import { useTransferStore } from '@/stores/transfer'

import { reportError } from './transfer-error'
import { TransferRow } from './transfer-row'
import { useTransferDrop } from './use-transfer-drop'

export function TransferPanel({ paired }: { paired: Machine[] }) {
  const transferState = useTransferStore(s => s.state)
  const preparing = useTransferStore(s => s.preparing)
  const setConfig = useTransferStore(s => s.setConfig)
  const clearCompleted = useTransferStore(s => s.clearCompleted)

  const [selectedPeer, setSelectedPeer] = useState<string>('')
  const [picking, setPicking] = useState(false)

  const target = paired.find(m => m.name === selectedPeer) ?? paired[0]

  const { dragging, startSend } = useTransferDrop(target)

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

      {preparing > 0 && transfers.length > 0 && (
        <p role="status" className="text-muted-foreground text-sm">正在扫描文件并准备传输…</p>
      )}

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
                {preparing > 0
                  ? '正在统计文件数量和大小'
                  : '暂无传输记录，拖入文件或点击上方按钮开始发送'}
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
