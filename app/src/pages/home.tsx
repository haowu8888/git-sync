// 首页：在「仓库同步」与「文件传输」之间切换，管理已配对电脑的同步目录与点对点文件传输。

import { BookOpenIcon, CircleAlertIcon, DownloadIcon, FolderGit2Icon, FolderIcon, PlayIcon, RefreshCwIcon, ScrollTextIcon, SendIcon, SettingsIcon, SquareIcon, Trash2Icon } from 'lucide-react'
import { useEffect, useState } from 'react'
import type { ComponentProps, ReactNode } from 'react'

import { GuideSheet } from '@/components/guide-sheet'
import { LogSheet } from '@/components/log-sheet'
import { TransferPanel } from '@/components/transfer-panel'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from '@/components/ui/empty'
import { RadioGroupPrimitive, RadioPrimitive } from '@/components/ui/radio-group'
import { SegmentedControl, SegmentedControlItem } from '@/components/ui/segmented-control'
import { Spinner } from '@/components/ui/spinner'
import { Switch } from '@/components/ui/switch'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { Tabs, TabsList, TabsPanel, TabsTab } from '@/components/ui/tabs'
import { toastManager } from '@/components/ui/toast'
import { Tooltip, TooltipPopup, TooltipTrigger } from '@/components/ui/tooltip'
import { inMyGo } from '@/lib/env'
import { cn } from '@/lib/utils'
import { GitSync, Windows } from '@/mygo'
import { errorText, useGitSyncStore } from '@/stores/gitsync'
import type { Folder, Link, Overview } from '@/stores/gitsync'
import { useTransferStore } from '@/stores/transfer'
import { useUpdatesStore } from '@/stores/updates'

import { appConfig } from '../../app.config.ts'

const TONES: Record<string, ComponentProps<typeof Badge>['variant']> = {
  good: 'success',
  busy: 'info',
  warn: 'warning',
  bad: 'error',
  off: 'secondary',
}

function reportError(title: string) {
  return (err: unknown) => toastManager.add({
    type: 'error',
    title,
    description: <span className="whitespace-pre-line">{errorText(err)}</span>,
  })
}

type HomeView = 'sync' | 'transfer'

export function HomePage() {
  const [view, setView] = useState<HomeView>('sync')
  const [guideOpen, setGuideOpen] = useState(false)
  const [logOpen, setLogOpen] = useState(false)
  const [logTarget, setLogTarget] = useState('')
  const overview = useGitSyncStore(state => state.overview)
  const error = useGitSyncStore(state => state.error)
  const subscribe = useGitSyncStore(state => state.subscribe)
  const hasUpdate = useUpdatesStore(state => state.state?.newer ?? false)
  const subscribeUpdates = useUpdatesStore(state => state.subscribe)
  const subscribeTransfers = useTransferStore(state => state.subscribe)
  const activeTransferCount = useTransferStore(
    state => state.state?.transfers.filter(t => t.status === 'running' || t.status === 'pausing').length ?? 0,
  )

  useEffect(() => subscribe(), [subscribe])
  useEffect(() => subscribeUpdates(), [subscribeUpdates])
  useEffect(() => subscribeTransfers(), [subscribeTransfers])

  const openLog = (path = '') => {
    setLogTarget(path)
    setLogOpen(true)
  }

  return (
    <div className="flex h-svh flex-col">
      <header className="flex h-14 shrink-0 items-center justify-between gap-4 border-b px-4">
        <div className="flex min-w-0 items-center gap-2">
          <h1 className="shrink-0 font-heading font-semibold">{appConfig.name}</h1>
          {overview?.version && <Badge variant="outline">{`gitsync ${overview.version}`}</Badge>}
          {overview?.machine.name && (
            <span className="truncate text-muted-foreground text-sm">
              {`本机 ${overview.machine.name} `}
              <span className="select-text tabular-nums">{overview.machine.ip}</span>
            </span>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-2">
          {overview?.install === 'ready' && (
            <SegmentedControl
              aria-label="主视图"
              size="sm"
              render={<RadioGroupPrimitive value={view} onValueChange={v => setView(v as HomeView)} />}
            >
              <SegmentedControlItem render={<RadioPrimitive.Root value="sync" />}>
                <FolderGit2Icon aria-hidden="true" />
                仓库同步
              </SegmentedControlItem>
              <SegmentedControlItem render={<RadioPrimitive.Root value="transfer" />}>
                <SendIcon aria-hidden="true" />
                文件传输
                {activeTransferCount > 0 && (
                  <Badge variant="info" className="ml-0.5 px-1.5 text-[11px] tabular-nums">
                    {activeTransferCount}
                  </Badge>
                )}
              </SegmentedControlItem>
            </SegmentedControl>
          )}
          <div className="flex items-center gap-1">
            <Tooltip>
              <TooltipTrigger
                render={(
                  <Button
                    type="button"
                    variant="ghost"
                    aria-label="查看运行日志"
                    onClick={() => openLog('')}
                  />
                )}
              >
                <ScrollTextIcon aria-hidden="true" />
                <span className="max-md:hidden">日志</span>
              </TooltipTrigger>
              <TooltipPopup>查看后台服务与仓库日志</TooltipPopup>
            </Tooltip>
            <Tooltip>
              <TooltipTrigger
                render={(
                  <Button
                    type="button"
                    variant="ghost"
                    aria-label="使用教程与命令"
                    onClick={() => setGuideOpen(true)}
                  />
                )}
              >
                <BookOpenIcon aria-hidden="true" />
                <span className="max-md:hidden">教程</span>
              </TooltipTrigger>
              <TooltipPopup>使用教程与命令</TooltipPopup>
            </Tooltip>
            <RefreshButton />
            <IconButton label={hasUpdate ? '设置（有新版本）' : '设置'} disabled={!inMyGo} onClick={() => Windows.openSettings()}>
              <span className="relative inline-flex">
                <SettingsIcon aria-hidden="true" />
                {hasUpdate && <span aria-hidden="true" className="absolute -top-0.5 -right-0.5 size-2 rounded-full bg-destructive" />}
              </span>
            </IconButton>
          </div>
        </div>
      </header>

      <main className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-4">
        {error && (
          <Alert variant="error">
            <CircleAlertIcon aria-hidden="true" />
            <AlertTitle>读取同步状态失败</AlertTitle>
            <AlertDescription className="whitespace-pre-line">{error}</AlertDescription>
          </Alert>
        )}
        {overview
          ? <Content overview={overview} view={view} onOpenGuide={() => setGuideOpen(true)} onOpenLog={openLog} />
          : !error && <Spinner aria-label="正在读取" className="m-auto text-muted-foreground" />}
      </main>

      <GuideSheet open={guideOpen} onOpenChange={setGuideOpen} overview={overview} />
      <LogSheet
        open={logOpen}
        onOpenChange={setLogOpen}
        target={logTarget}
        onTargetChange={setLogTarget}
        folders={overview?.folders ?? []}
      />
    </div>
  )
}

function Content({
  overview,
  view,
  onOpenGuide,
  onOpenLog,
}: {
  overview: Overview
  view: HomeView
  onOpenGuide: () => void
  onOpenLog: (path: string) => void
}) {
  if (overview.install === 'missing') {
    return (
      <Notice icon={<DownloadIcon aria-hidden="true" />} title="没有找到 gitsync" onOpenGuide={onOpenGuide}>
        请先安装命令行程序 gitsync：macOS 放到 /usr/local/bin，Windows 放到 PATH 中的任意目录。改过 PATH 时需要重新打开本应用。
      </Notice>
    )
  }
  if (overview.install === 'outdated') {
    return (
      <Notice icon={<DownloadIcon aria-hidden="true" />} title="gitsync 版本太旧" onOpenGuide={onOpenGuide}>
        请在终端运行
        {' '}
        <Code>gitsync update</Code>
        {' '}
        更新后再试。
      </Notice>
    )
  }
  if (view === 'transfer')
    return <TransferPanel paired={overview.paired} />
  if (overview.folders.length === 0) {
    return (
      <Notice icon={<FolderIcon aria-hidden="true" />} title="还没有同步目录" onOpenGuide={onOpenGuide}>
        请在终端进入要同步的仓库，运行
        {' '}
        <Code>gitsync start .</Code>
      </Notice>
    )
  }
  return <MachineTabs groups={groupByMachine(overview)} onOpenLog={onOpenLog} />
}

function Notice({
  icon,
  title,
  onOpenGuide,
  children,
}: {
  icon: ReactNode
  title: string
  onOpenGuide: () => void
  children: ReactNode
}) {
  return (
    <Empty>
      <EmptyHeader>
        <EmptyMedia variant="icon">{icon}</EmptyMedia>
        <EmptyTitle>{title}</EmptyTitle>
        <EmptyDescription>{children}</EmptyDescription>
      </EmptyHeader>
      <EmptyContent>
        <div className="flex items-center gap-2">
          <RecheckButton />
          <Button type="button" variant="outline" onClick={onOpenGuide}>
            <BookOpenIcon aria-hidden="true" />
            查看教程
          </Button>
        </div>
      </EmptyContent>
    </Empty>
  )
}

function Code({ children }: { children: string }) {
  return <code className="rounded-sm bg-muted px-1.5 py-0.5 font-mono text-foreground text-xs">{children}</code>
}

interface Group {
  /** 机器名；空字符串为没有与已配对机器同步的目录。 */
  name: string
  ip: string
  folders: Folder[]
}

/** 每台已配对的机器一组，按配对的顺序；与多台机器同步的目录在每组中都有。 */
function groupByMachine({ paired, folders }: Overview): Group[] {
  // 未关联的目录也会列出所有已配对的机器，但没有对方目录，状态也是 off。
  const syncsWith = (folder: Folder, name: string) =>
    folder.machines.some(machine => machine.name === name && (machine.path !== '' || machine.tone !== 'off'))
  const groups = paired.map(({ name, ip }) => ({
    name,
    ip,
    folders: folders.filter(folder => syncsWith(folder, name)),
  }))
  const rest = folders.filter(folder => !paired.some(({ name }) => syncsWith(folder, name)))
  return rest.length > 0
    ? [
        ...groups,
        { name: '', ip: '', folders: rest },
      ]
    : groups
}

function MachineTabs({ groups, onOpenLog }: { groups: Group[], onOpenLog: (path: string) => void }) {
  const [selected, setSelected] = useState<string>()
  // 没有选择，或选中的机器取消了配对：第一个有目录的。
  const group = groups.find(({ name }) => name === selected) ?? groups.find(({ folders }) => folders.length > 0)!

  return (
    <Tabs value={group.name} onValueChange={value => setSelected(String(value))} className="gap-4">
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0 overflow-x-auto">
          <TabsList>
            {groups.map(({ name, folders }) => (
              <TabsTab key={name} value={name}>
                {name || '未关联'}
                <span className="text-muted-foreground tabular-nums">{folders.length}</span>
              </TabsTab>
            ))}
          </TabsList>
        </div>
        <SwitchAll folders={group.folders} />
      </div>
      {groups.map(({ name, ip, folders }) => (
        <TabsPanel key={name} value={name} className="flex flex-col gap-3">
          {name && (
            <p className="text-muted-foreground text-sm">
              {'IP '}
              <span className="select-text tabular-nums">{ip || '未知（仅局域网）'}</span>
            </p>
          )}
          {groups.length === 1 && !name && (
            <p className="text-muted-foreground text-sm">
              还没有与其他机器关联：先用
              {' '}
              <Code>gitsync pair</Code>
              {' '}
              配对，再用
              {' '}
              <Code>gitsync link</Code>
              {' '}
              关联目录。
            </p>
          )}
          {folders.length > 0
            ? <FolderTable folders={folders} machine={name} onOpenLog={onOpenLog} />
            : (
                <Empty>
                  <EmptyHeader>
                    <EmptyTitle>还没有与这台机器同步的目录</EmptyTitle>
                    <EmptyDescription>
                      请在终端进入仓库，运行
                      {' '}
                      <Code>{`gitsync link ${name} '对方目录'`}</Code>
                    </EmptyDescription>
                  </EmptyHeader>
                </Empty>
              )}
        </TabsPanel>
      ))}
    </Tabs>
  )
}

/** 启动或停止当前标签中的全部目录。 */
function SwitchAll({ folders }: { folders: Folder[] }) {
  const busy = useGitSyncStore(state => folders.some(({ id }) => id in state.switching || id in state.removing))
  const setEnabled = useGitSyncStore(state => state.setEnabled)
  const run = (enabled: boolean) => () => {
    setEnabled(folders.map(({ id }) => id), enabled)
      .catch(reportError(`全部${enabled ? '启动' : '停止'}时出错`))
  }
  const disabled = busy || folders.length === 0
  return (
    <div className="flex shrink-0 gap-2">
      <Button size="sm" variant="outline" disabled={disabled} title="关联的电脑一起启动" onClick={run(true)}>
        <PlayIcon aria-hidden="true" />
        全部启动
      </Button>
      <Button size="sm" variant="destructive-outline" disabled={disabled} title="关联的电脑一起停止" onClick={run(false)}>
        <SquareIcon aria-hidden="true" />
        全部停止
      </Button>
    </div>
  )
}

/** `machine` 为空时是没有关联的目录，不显示对方一列。 */
function FolderTable({
  folders,
  machine,
  onOpenLog,
}: {
  folders: Folder[]
  machine: string
  onOpenLog: (path: string) => void
}) {
  return (
    <Table variant="card" className="table-fixed">
      <TableHeader>
        <TableRow>
          <TableHead>本机目录</TableHead>
          {machine && <TableHead className="w-2/5">对方目录</TableHead>}
          <TableHead className="w-28">本机状态</TableHead>
          <TableHead className="w-16 text-right">同步</TableHead>
          <TableHead className="w-20 text-right">
            <span className="sr-only">操作</span>
          </TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {folders.map(folder => (
          <FolderRow
            key={folder.id}
            folder={folder}
            peer={folder.machines.find(({ name }) => name === machine)}
            onOpenLog={onOpenLog}
          />
        ))}
      </TableBody>
    </Table>
  )
}

function FolderRow({
  folder,
  peer,
  onOpenLog,
}: {
  folder: Folder
  peer?: Link
  onOpenLog: (path: string) => void
}) {
  const [confirmRemove, setConfirmRemove] = useState(false)
  const target = useGitSyncStore(state => state.switching[folder.id])
  const removing = useGitSyncStore(state => folder.id in state.removing)
  const setEnabled = useGitSyncStore(state => state.setEnabled)
  const remove = useGitSyncStore(state => state.remove)
  const name = folder.path.split(/[\\/]/).filter(Boolean).at(-1) ?? folder.path
  const switching = target !== undefined
  const busy = switching || removing
  const enabled = target ?? folder.enabled
  const hasLinkedPeer = folder.machines.some(({ path }) => path !== '')

  const handleConfirmRemove = () => {
    setConfirmRemove(false)
    remove([folder.id])
      .then(() => {
        toastManager.add({
          type: 'success',
          title: `已移除「${name}」`,
          description: '已停止同步并从列表移除，本地文件未被删除',
        })
      })
      .catch(reportError(`${name}：移除时出错`))
  }

  return (
    <TableRow>
      <TableCell>
        <div className="flex min-w-0 flex-col gap-1.5">
          <div className="flex min-w-0 items-center gap-2">
            <button
              type="button"
              title="打开目录"
              className="truncate rounded-sm font-medium leading-tight underline-offset-4 outline-none hover:underline focus-visible:ring-2 focus-visible:ring-ring"
              onClick={() => {
                if (inMyGo)
                  GitSync.openFolder(folder.path).catch(reportError('打开目录失败'))
              }}
            >
              {name}
            </button>
            {folder.branch && (
              <Badge variant="outline" className="min-w-0 max-w-1/2 shrink" title={`分支：${folder.branch}`}>
                <span className="truncate">{folder.branch}</span>
              </Badge>
            )}
          </div>
          <PathText path={folder.path} />
        </div>
      </TableCell>
      {peer && (
        <TableCell>
          <div className={cn('flex min-w-0 flex-col items-start gap-1.5', !enabled && 'opacity-64')}>
            <StateBadge {...peer} />
            <PathText path={peer.path || '未关联目录'} />
          </div>
        </TableCell>
      )}
      <TableCell>
        {removing
          ? <Badge variant="info">正在移除</Badge>
          : switching
            ? <Badge variant="info">{target ? '正在启动' : '正在停止'}</Badge>
            : <StateBadge {...folder} />}
      </TableCell>
      <TableCell className="text-right">
        <Switch
          aria-label={`同步 ${name}`}
          title={hasLinkedPeer
            ? '关联的电脑一起启动或停止'
            : undefined}
          checked={enabled}
          disabled={busy}
          onCheckedChange={next => {
            setEnabled([folder.id], next).catch(reportError(`${name}：${next ? '启动' : '停止'}时出错`))
          }}
        />
      </TableCell>
      <TableCell className="text-right">
        <div className="inline-flex items-center justify-end gap-0.5">
          <Tooltip>
            <TooltipTrigger
              render={(
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  aria-label={`查看 ${name} 日志`}
                  className="text-muted-foreground hover:text-foreground"
                  onClick={() => onOpenLog(folder.path)}
                />
              )}
            >
              <ScrollTextIcon aria-hidden="true" />
            </TooltipTrigger>
            <TooltipPopup>查看同步日志</TooltipPopup>
          </Tooltip>

          <Tooltip>
            <TooltipTrigger
              render={(
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  aria-label={`移除 ${name}`}
                  disabled={busy}
                  className="text-muted-foreground hover:text-destructive"
                  onClick={() => setConfirmRemove(true)}
                />
              )}
            >
              <Trash2Icon aria-hidden="true" />
            </TooltipTrigger>
            <TooltipPopup>从同步列表移除</TooltipPopup>
          </Tooltip>
        </div>

        <AlertDialog open={confirmRemove} onOpenChange={setConfirmRemove}>
          <AlertDialogPopup>
            <AlertDialogHeader>
              <AlertDialogTitle>{`移除同步目录「${name}」？`}</AlertDialogTitle>
              <AlertDialogDescription>
                {hasLinkedPeer
                  ? `将停止 ${folder.path} 的同步并从列表移除，同时通知关联电脑取消对应关系。不会删除本地或对方的任何文件，之后可随时重新关联同步。`
                  : `将停止 ${folder.path} 的同步并从列表移除。不会删除本地文件，之后可随时重新添加。`}
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogClose render={<Button variant="outline" />}>取消</AlertDialogClose>
              <Button variant="destructive" onClick={handleConfirmRemove}>移除</Button>
            </AlertDialogFooter>
          </AlertDialogPopup>
        </AlertDialog>
      </TableCell>
    </TableRow>
  )
}

function PathText({ path }: { path: string }) {
  return <span title={path} className="max-w-full select-text truncate text-muted-foreground text-xs/tight">{path}</span>
}

/** 状态的结论，太长时截断；悬停或聚焦可见完整说明。 */
function StateBadge({ tone, state, detail }: Pick<Folder, 'tone' | 'state' | 'detail'>) {
  const variant = TONES[tone] ?? 'secondary'
  const text = <span className="truncate">{state}</span>
  if (detail === state)
    return <Badge variant={variant} title={state} className="max-w-full shrink">{text}</Badge>
  return (
    <Tooltip>
      <TooltipTrigger render={<Badge render={<button type="button" />} variant={variant} className="max-w-full shrink underline decoration-dotted underline-offset-2" />}>
        {text}
      </TooltipTrigger>
      <TooltipPopup className="max-w-80 whitespace-pre-line">{detail}</TooltipPopup>
    </Tooltip>
  )
}

/** 手动刷新时按钮转到读取完成；定时刷新不显示。 */
function useManualRefresh() {
  const refresh = useGitSyncStore(state => state.refresh)
  const refreshTransfer = useTransferStore(state => state.refresh)
  const [loading, setLoading] = useState(false)
  const run = () => {
    setLoading(true)
    Promise.allSettled([
      refresh(),
      refreshTransfer(),
    ]).finally(() => setLoading(false))
  }
  return { loading, run }
}

function RefreshButton() {
  const { loading, run } = useManualRefresh()
  return (
    <IconButton label="刷新" loading={loading} onClick={run}>
      <RefreshCwIcon aria-hidden="true" />
    </IconButton>
  )
}

function RecheckButton() {
  const { loading, run } = useManualRefresh()
  return <Button loading={loading} onClick={run}>重新检查</Button>
}

function IconButton({ label, children, ...props }: ComponentProps<typeof Button> & { label: string }) {
  return (
    <Tooltip>
      <TooltipTrigger render={<Button variant="ghost" size="icon" aria-label={label} {...props} />}>
        {children}
      </TooltipTrigger>
      <TooltipPopup>{label}</TooltipPopup>
    </Tooltip>
  )
}
