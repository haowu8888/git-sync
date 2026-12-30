// 运行日志抽屉：查看后台服务与各同步目录的日志，支持自动刷新、级别筛选、关键词搜索与快速打开原文件。

import {
  ArrowDownIcon,
  CheckIcon,
  CircleAlertIcon,
  CopyIcon,
  ExternalLinkIcon,
  FolderOpenIcon,
  RefreshCwIcon,
  ScrollTextIcon,
  SearchIcon,
} from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from '@/components/ui/empty'
import { Input } from '@/components/ui/input'
import { RadioGroupPrimitive, RadioPrimitive } from '@/components/ui/radio-group'
import { SegmentedControl, SegmentedControlItem } from '@/components/ui/segmented-control'
import {
  Select,
  SelectItem,
  SelectPopup,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import {
  Sheet,
  SheetDescription,
  SheetHeader,
  SheetPopup,
  SheetTitle,
} from '@/components/ui/sheet'
import { Spinner } from '@/components/ui/spinner'
import { Switch } from '@/components/ui/switch'
import { toastManager } from '@/components/ui/toast'
import { Tooltip, TooltipPopup, TooltipTrigger } from '@/components/ui/tooltip'
import { inMyGo } from '@/lib/env'
import { dayjs, fromNow } from '@/lib/time'
import { cn } from '@/lib/utils'
import { GitSync } from '@/mygo'
import type { LogContent } from '@/mygo'
import { errorText } from '@/stores/gitsync'
import type { Folder } from '@/stores/gitsync'

const DAEMON_TARGET = '__daemon__'
const AUTO_REFRESH_MS = 2000
const LINE_OPTIONS = [100, 300, 1000] as const

type LevelFilter = 'all' | 'issues'
type LogLevel = 'ERROR' | 'WARN' | 'INFO' | 'DEBUG' | 'TRACE' | 'RAW'

interface ParsedLine {
  id: number
  raw: string
  time?: string
  fullTime?: string
  level: LogLevel
  target?: string
  message: string
}

interface LogSheetProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** 空字符串表示后台服务日志，否则为对应同步目录路径。 */
  target: string
  onTargetChange: (path: string) => void
  folders: Folder[]
}

const LOG_LINE_RE = /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z) +(TRACE|DEBUG|INFO|WARN|ERROR) +(\S+): (.*)$/

function parseLogLines(content: string): ParsedLine[] {
  if (!content)
    return []
  return content.split('\n').map((raw, id) => {
    const match = LOG_LINE_RE.exec(raw)
    if (!match) {
      return {
        id,
        raw,
        level: 'RAW',
        message: raw,
      }
    }
    const [, iso = '', level = 'INFO', target, message = ''] = match
    const parsed = dayjs(iso)
    return {
      id,
      raw,
      time: parsed.isValid()
        ? parsed.format('MM-DD HH:mm:ss')
        : iso,
      fullTime: parsed.isValid()
        ? parsed.format('YYYY-MM-DD HH:mm:ss')
        : iso,
      level: level as LogLevel,
      target,
      message,
    }
  })
}

function folderLabel(path: string, duplicates: Set<string>) {
  const parts = path.split(/[\\/]/).filter(Boolean)
  const name = parts.at(-1) ?? path
  if (!duplicates.has(name) || parts.length < 2)
    return name
  return `${parts.at(-2)}/${name}`
}

function formatBytes(bytes: number) {
  if (bytes < 1024)
    return `${bytes} B`
  if (bytes < 1024 * 1024)
    return `${(bytes / 1024).toFixed(1)} KB`
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`
}

async function copyText(text: string) {
  if (navigator.clipboard?.writeText) {
    await navigator.clipboard.writeText(text)
    return
  }
  const textarea = document.createElement('textarea')
  textarea.value = text
  textarea.style.position = 'fixed'
  textarea.style.opacity = '0'
  document.body.append(textarea)
  textarea.select()
  try {
    const ok = document.execCommand('copy')
    if (!ok)
      throw new Error('剪贴板写入失败')
  } finally {
    textarea.remove()
  }
}

function sampleLog(folderPath: string): LogContent {
  const now = Math.floor(Date.now() / 1000)
  const base = folderPath || 'gitsync.log'
  return {
    path: folderPath
      ? `~/.gitsync/logs/${base.split(/[\\/]/).at(-1) ?? 'repo'}.log`
      : '~/.gitsync/logs/gitsync.log',
    exists: true,
    size: 4096,
    updatedAt: now - 15,
    truncated: false,
    content: [
      '2026-12-30T01:37:25.120000Z  INFO gitsync::watch: 正在监视 /Users/me/code/web-shop（每 30 秒检查一次）',
      '2026-12-30T01:37:45.417081Z  INFO gitsync::watch: 已应用来自 office-pc 的改动：M src/pages/home.tsx',
      '2026-12-30T01:50:27.102446Z  WARN gitsync::watch: 从 "office-pc" 拉取失败: 连接超时（会继续自动重试，不再重复提示）',
      '2026-12-30T01:50:58.771703Z  INFO gitsync::watch: office-pc 已恢复连接',
    ].join('\n'),
  }
}

export function LogSheet({ open, onOpenChange, target, onTargetChange, folders }: LogSheetProps) {
  const [lines, setLines] = useState<number>(300)
  const [autoRefresh, setAutoRefresh] = useState(true)
  const [levelFilter, setLevelFilter] = useState<LevelFilter>('all')
  const [query, setQuery] = useState('')
  const [log, setLog] = useState<LogContent>()
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string>()
  const [copied, setCopied] = useState(false)
  const [atBottom, setAtBottom] = useState(true)

  const viewportRef = useRef<HTMLDivElement>(null)
  const stickToBottomRef = useRef(true)
  const copiedTimerRef = useRef<number | undefined>(undefined)

  useEffect(() => () => {
    if (copiedTimerRef.current !== undefined)
      clearTimeout(copiedTimerRef.current)
  }, [])

  // 多个目录同名时带上父目录名区分。
  const sourceItems = useMemo(() => {
    const counts = new Map<string, number>()
    for (const folder of folders) {
      const name = folder.path.split(/[\\/]/).filter(Boolean).at(-1) ?? folder.path
      counts.set(name, (counts.get(name) ?? 0) + 1)
    }
    const duplicates = new Set(
      [
        ...counts.entries(),
      ].filter(([, count]) => count > 1).map(([name]) => name),
    )
    return [
      { value: DAEMON_TARGET, label: '后台服务（主日志）', path: '' },
      ...folders.map(folder => ({
        value: folder.path,
        label: folderLabel(folder.path, duplicates),
        path: folder.path,
      })),
    ]
  }, [folders])

  const daemonSource = { value: DAEMON_TARGET, label: '后台服务（主日志）', path: '' }
  const selectValue = target || DAEMON_TARGET
  const currentSource = sourceItems.find(item => item.value === selectValue) ?? daemonSource

  const scrollToBottom = useCallback(() => {
    const el = viewportRef.current
    if (!el)
      return
    el.scrollTop = el.scrollHeight
    stickToBottomRef.current = true
    setAtBottom(true)
  }, [])

  const loadLog = useCallback(async (showSpinner: boolean) => {
    if (showSpinner)
      setLoading(true)
    try {
      const data = inMyGo
        ? await GitSync.readLog(target, lines)
        : sampleLog(target)
      setLog(data)
      setError(undefined)
    } catch (err) {
      setError(errorText(err))
    } finally {
      if (showSpinner)
        setLoading(false)
    }
  }, [lines, target])

  // 打开、切换日志源或行数时重置滚底标记并立即加载。
  useEffect(() => {
    if (!open)
      return
    stickToBottomRef.current = true
    void loadLog(true)
  }, [loadLog, open])

  // 打开且开启自动刷新时定时轮询最新日志。
  useEffect(() => {
    if (!open || !autoRefresh)
      return
    const timer = setInterval(() => {
      if (!document.hidden)
        void loadLog(false)
    }, AUTO_REFRESH_MS)
    return () => clearInterval(timer)
  }, [autoRefresh, loadLog, open])

  const parsedLines = useMemo(() => parseLogLines(log?.content ?? ''), [log?.content])

  const issueCount = useMemo(
    () => parsedLines.filter(line => line.level === 'WARN' || line.level === 'ERROR').length,
    [parsedLines],
  )

  const filteredLines = useMemo(() => {
    const keyword = query.trim().toLowerCase()
    return parsedLines.filter(line => {
      if (levelFilter === 'issues' && line.level !== 'WARN' && line.level !== 'ERROR')
        return false
      if (keyword && !line.raw.toLowerCase().includes(keyword))
        return false
      return true
    })
  }, [levelFilter, parsedLines, query])

  // 内容更新后，若用户原本停在底部，则保持自动滚底。
  useEffect(() => {
    if (!open || !stickToBottomRef.current)
      return
    const frame = requestAnimationFrame(scrollToBottom)
    return () => cancelAnimationFrame(frame)
  }, [filteredLines, open, scrollToBottom])

  const handleScroll = () => {
    const el = viewportRef.current
    if (!el)
      return
    const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 48
    stickToBottomRef.current = nearBottom
    setAtBottom(nearBottom)
  }

  const handleCopy = async () => {
    const text = filteredLines.map(line => line.raw).join('\n')
    if (!text)
      return
    try {
      await copyText(text)
      setCopied(true)
      clearTimeout(copiedTimerRef.current)
      copiedTimerRef.current = window.setTimeout(setCopied, 1800, false)
    } catch (err) {
      toastManager.add({
        type: 'error',
        title: '复制日志失败',
        description: errorText(err),
      })
    }
  }

  const handleOpenFile = () => {
    if (!inMyGo)
      return
    GitSync.openLog(target).catch(err => {
      toastManager.add({
        type: 'error',
        title: '打开日志文件失败',
        description: errorText(err),
      })
    })
  }

  const handleOpenDir = () => {
    if (!inMyGo)
      return
    GitSync.openLogsDir().catch(err => {
      toastManager.add({
        type: 'error',
        title: '打开日志目录失败',
        description: errorText(err),
      })
    })
  }

  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetPopup side="right" variant="inset" className="max-w-3xl">
        <SheetHeader className="pb-3">
          <SheetTitle className="flex items-center gap-2 text-lg">
            <ScrollTextIcon aria-hidden="true" className="size-4.5 text-muted-foreground" />
            运行日志
          </SheetTitle>
          <SheetDescription>
            {currentSource.path
              ? `当前查看同步目录 ${currentSource.path} 的实时日志（时间已转换为本地时区）。`
              : '查看后台服务主日志或各同步目录的运行日志，排查连接、快照与冲突问题。'}
          </SheetDescription>
        </SheetHeader>

        <div className="flex min-h-0 flex-1 flex-col gap-3 px-6 pb-5">
          <div className="flex flex-wrap items-center gap-2">
            <div className="min-w-48 flex-1">
              <Select
                value={selectValue}
                onValueChange={value => {
                  const next = value === DAEMON_TARGET || !value
                    ? ''
                    : String(value)
                  onTargetChange(next)
                }}
              >
                <SelectTrigger size="sm" aria-label="选择日志来源">
                  <SelectValue>{currentSource.label}</SelectValue>
                </SelectTrigger>
                <SelectPopup>
                  {sourceItems.map(item => (
                    <SelectItem key={item.value} value={item.value}>
                      {item.label}
                    </SelectItem>
                  ))}
                </SelectPopup>
              </Select>
            </div>

            <div className="w-32 shrink-0">
              <Select
                value={String(lines)}
                onValueChange={value => {
                  const n = Number(value)
                  if (Number.isFinite(n) && n > 0)
                    setLines(n)
                }}
              >
                <SelectTrigger size="sm" aria-label="显示行数">
                  <SelectValue>{`最近 ${lines} 行`}</SelectValue>
                </SelectTrigger>
                <SelectPopup>
                  {LINE_OPTIONS.map(count => (
                    <SelectItem key={count} value={String(count)}>
                      {`最近 ${count} 行`}
                    </SelectItem>
                  ))}
                </SelectPopup>
              </Select>
            </div>

            <label className="flex shrink-0 cursor-pointer items-center gap-1.5 rounded-lg border px-2.5 py-1 text-xs">
              <Switch checked={autoRefresh} onCheckedChange={setAutoRefresh} />
              <span className="select-none text-muted-foreground">自动刷新</span>
            </label>

            <Tooltip>
              <TooltipTrigger
                render={(
                  <Button
                    type="button"
                    variant="outline"
                    size="icon-sm"
                    aria-label="立即刷新日志"
                    loading={loading}
                    onClick={() => void loadLog(true)}
                  />
                )}
              >
                <RefreshCwIcon aria-hidden="true" />
              </TooltipTrigger>
              <TooltipPopup>立即刷新</TooltipPopup>
            </Tooltip>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex min-w-0 flex-1 items-center gap-2">
              <SegmentedControl
                aria-label="日志级别筛选"
                size="sm"
                render={<RadioGroupPrimitive value={levelFilter} onValueChange={v => setLevelFilter(v as LevelFilter)} />}
              >
                <SegmentedControlItem render={<RadioPrimitive.Root value="all" />}>
                  全部
                </SegmentedControlItem>
                <SegmentedControlItem render={<RadioPrimitive.Root value="issues" />}>
                  警告与错误
                  {issueCount > 0 && (
                    <Badge variant="warning" className="ml-0.5 px-1.5 text-[11px] tabular-nums">
                      {issueCount}
                    </Badge>
                  )}
                </SegmentedControlItem>
              </SegmentedControl>

              <div className="relative min-w-36 max-w-64 flex-1">
                <SearchIcon
                  aria-hidden="true"
                  className="pointer-events-none absolute top-1/2 left-2.5 z-10 size-3.5 -translate-y-1/2 text-muted-foreground"
                />
                <Input
                  type="search"
                  size="sm"
                  value={query}
                  placeholder="过滤关键词…"
                  className="pl-5"
                  onChange={e => setQuery(e.target.value)}
                />
              </div>
            </div>

            <div className="flex shrink-0 items-center gap-1">
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={filteredLines.length === 0}
                onClick={() => void handleCopy()}
              >
                {copied
                  ? <CheckIcon aria-hidden="true" className="text-emerald-600 dark:text-emerald-400" />
                  : <CopyIcon aria-hidden="true" />}
                {copied ? '已复制' : '复制'}
              </Button>
              <Tooltip>
                <TooltipTrigger
                  render={(
                    <Button
                      type="button"
                      variant="outline"
                      size="icon-sm"
                      aria-label="打开日志文件"
                      disabled={!inMyGo}
                      onClick={handleOpenFile}
                    />
                  )}
                >
                  <ExternalLinkIcon aria-hidden="true" />
                </TooltipTrigger>
                <TooltipPopup>用系统程序打开日志文件</TooltipPopup>
              </Tooltip>
              <Tooltip>
                <TooltipTrigger
                  render={(
                    <Button
                      type="button"
                      variant="outline"
                      size="icon-sm"
                      aria-label="打开日志目录"
                      disabled={!inMyGo}
                      onClick={handleOpenDir}
                    />
                  )}
                >
                  <FolderOpenIcon aria-hidden="true" />
                </TooltipTrigger>
                <TooltipPopup>打开日志目录</TooltipPopup>
              </Tooltip>
            </div>
          </div>

          {error && (
            <Alert variant="error">
              <CircleAlertIcon aria-hidden="true" />
              <AlertTitle>读取日志失败</AlertTitle>
              <AlertDescription className="whitespace-pre-line">{error}</AlertDescription>
            </Alert>
          )}

          <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden rounded-lg border bg-muted/35">
            {loading && !log
              ? (
                  <div className="m-auto flex items-center gap-2 text-muted-foreground text-sm">
                    <Spinner aria-label="正在读取日志" />
                    正在读取日志…
                  </div>
                )
              : log && !log.exists
                ? (
                    <Empty className="m-auto">
                      <EmptyHeader>
                        <EmptyMedia variant="icon">
                          <ScrollTextIcon aria-hidden="true" />
                        </EmptyMedia>
                        <EmptyTitle>还没有生成日志文件</EmptyTitle>
                        <EmptyDescription>
                          {target
                            ? '该同步目录尚未通过后台服务运行过，或日志文件已被清理。启动同步后会自动写入日志。'
                            : '后台服务尚未写入主日志文件，启动同步后会自动创建。'}
                        </EmptyDescription>
                      </EmptyHeader>
                    </Empty>
                  )
                : filteredLines.length === 0
                  ? (
                      <Empty className="m-auto">
                        <EmptyHeader>
                          <EmptyTitle>
                            {parsedLines.length === 0
                              ? '日志为空'
                              : '没有匹配的日志行'}
                          </EmptyTitle>
                          <EmptyDescription>
                            {parsedLines.length === 0
                              ? '当前日志文件没有内容。'
                              : '可以清空筛选条件或切换到「全部」查看完整记录。'}
                          </EmptyDescription>
                        </EmptyHeader>
                      </Empty>
                    )
                  : (
                      <div
                        ref={viewportRef}
                        onScroll={handleScroll}
                        className="flex-1 select-text overflow-auto p-2 font-mono text-xs/relaxed"
                      >
                        {filteredLines.map(line => (
                          <LogLineRow key={line.id} line={line} />
                        ))}
                      </div>
                    )}

            {!atBottom && filteredLines.length > 0 && (
              <Button
                type="button"
                size="xs"
                variant="secondary"
                className="absolute right-3 bottom-3 shadow-sm"
                onClick={scrollToBottom}
              >
                <ArrowDownIcon aria-hidden="true" />
                回到底部
              </Button>
            )}
          </div>

          {log && (
            <div className="flex flex-wrap items-center justify-between gap-2 text-muted-foreground text-xs">
              <span title={log.path} className="min-w-0 flex-1 select-text truncate font-mono">
                {log.path}
              </span>
              <span className="shrink-0 tabular-nums">
                {log.exists
                  ? [
                      `${filteredLines.length} / ${parsedLines.length} 行`,
                      formatBytes(log.size),
                      log.updatedAt > 0
                        ? `更新于 ${fromNow(log.updatedAt * 1000)}`
                        : '',
                      log.truncated ? '仅显示末尾' : '',
                    ].filter(Boolean).join(' · ')
                  : '文件未创建'}
              </span>
            </div>
          )}
        </div>
      </SheetPopup>
    </Sheet>
  )
}

function LogLineRow({ line }: { line: ParsedLine }) {
  const rowTone = line.level === 'ERROR'
    ? 'bg-destructive/10 text-destructive'
    : line.level === 'WARN'
      ? 'bg-amber-500/10'
      : ''

  if (line.level === 'RAW') {
    return (
      <div className="whitespace-pre-wrap break-all rounded-xs px-1.5 py-0.5 text-muted-foreground">
        {line.raw}
      </div>
    )
  }

  const levelTone = line.level === 'ERROR'
    ? 'text-destructive font-semibold'
    : line.level === 'WARN'
      ? 'text-amber-600 dark:text-amber-400 font-semibold'
      : line.level === 'INFO'
        ? 'text-sky-600 dark:text-sky-400'
        : 'text-muted-foreground'

  return (
    <div className={cn('flex items-baseline gap-2 rounded-xs px-1.5 py-0.5 hover:bg-muted/70', rowTone)}>
      <span title={line.fullTime} className="shrink-0 text-muted-foreground tabular-nums">
        {line.time}
      </span>
      <span className={cn('w-11 shrink-0', levelTone)}>
        {line.level}
      </span>
      <span className="min-w-0 flex-1 whitespace-pre-wrap break-all text-foreground">
        {line.message}
      </span>
    </div>
  )
}
