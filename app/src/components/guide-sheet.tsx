// 使用教程与命令速查抽屉：在配置完成后仍可随时查看配对、添加仓库、常用终端指令与常见问题。

import { BookOpenIcon, CheckIcon, CopyIcon, TerminalIcon } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import type { ReactNode } from 'react'

import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Frame } from '@/components/ui/frame'
import {
  Sheet,
  SheetDescription,
  SheetHeader,
  SheetPanel,
  SheetPopup,
  SheetTitle,
} from '@/components/ui/sheet'
import { Tabs, TabsList, TabsPanel, TabsTab } from '@/components/ui/tabs'
import { toastManager } from '@/components/ui/toast'
import { Tooltip, TooltipPopup, TooltipTrigger } from '@/components/ui/tooltip'
import type { Overview } from '@/stores/gitsync'

interface GuideSheetProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  overview?: Overview
}

interface CommandItem {
  command: string
  description: string
  copyText?: string
}

interface CommandGroup {
  title: string
  items: CommandItem[]
}

interface FaqItem {
  question: string
  answer: ReactNode
}

async function copyToClipboard(text: string) {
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
      throw new Error('浏览器拒绝访问剪贴板')
  } finally {
    textarea.remove()
  }
}

export function GuideSheet({ open, onOpenChange, overview }: GuideSheetProps) {
  const ownName = overview?.machine.name || 'pc1'
  const ownIp = overview?.machine.ip || '<本机 IP>'
  const paired = overview?.paired ?? []
  const firstPeer = paired[0]?.name
  const peerPlaceholder = firstPeer ?? '<机器名>'
  const linkCommand = paired.length > 1 && firstPeer
    ? `gitsync link ${firstPeer} '<对方完整路径>'`
    : `gitsync link '<对方完整路径>'`

  const commandGroups: CommandGroup[] = [
    {
      title: '仓库与同步控制',
      items: [
        {
          command: 'gitsync list',
          description: '列出本机、已配对电脑 IP，以及所有同步目录及其编号',
        },
        {
          command: 'gitsync status',
          description: '在仓库中查看详细同步状态、当前分支、等待原因和日志位置',
        },
        {
          command: 'gitsync start .',
          description: '将当前仓库加入列表并开始同步（首次会自动安装后台服务）',
        },
        {
          command: 'gitsync start [编号…]',
          copyText: 'gitsync start',
          description: '两边一起启动同步；不写编号为全部，加 --local 仅影响本机',
        },
        {
          command: 'gitsync stop [编号…]',
          copyText: 'gitsync stop',
          description: '两边一起停止同步；不写编号为全部，加 --local 仅影响本机',
        },
        {
          command: linkCommand,
          description: '把当前仓库与对方电脑上的目录建立对应关系并开始同步',
        },
        {
          command: 'gitsync unlink [编号] [机器]',
          copyText: 'gitsync unlink',
          description: '取消当前或指定编号目录与对方电脑的对应关系',
        },
        {
          command: 'gitsync remove [编号…]',
          copyText: 'gitsync remove',
          description: '停止同步并从列表中移除（不删除本地文件；不写编号为当前目录）',
        },
      ],
    },
    {
      title: '配对与网络地址',
      items: [
        {
          command: 'gitsync pair',
          description: '在本机生成 6 位配对码，等待另一台电脑连接（2 分钟内有效）',
        },
        {
          command: `gitsync pair <配对码> --host ${ownIp}`,
          description: '跨局域网（如 Tailscale）加入配对；同局域网可省略 --host',
        },
        {
          command: `gitsync unpair ${peerPlaceholder}`,
          description: '取消与指定电脑的配对，并移除相关目录关联',
        },
        {
          command: `gitsync address ${ownIp}`,
          description: '修改本机登记的 IP 地址（不写机器名表示本机）',
        },
        {
          command: `gitsync address ${peerPlaceholder} <对方 IP>`,
          description: '对方 IP 变动或配对时提示 IP 未知时，手动设置对方地址',
        },
      ],
    },
    {
      title: '冲突处理、服务与更新',
      items: [
        {
          command: 'gitsync resolve',
          description: '在仓库中列出两边改了同一行的冲突文件',
        },
        {
          command: `gitsync resolve --take ${peerPlaceholder}`,
          description: '冲突的行全部采用对方电脑的版本',
        },
        {
          command: 'gitsync resolve --keep-mine',
          description: '冲突的行全部保留本机当前的版本',
        },
        {
          command: 'gitsync service status',
          description: '查看本机后台服务与开机自启状态（支持 start / stop / autostart on|off）',
        },
        {
          command: 'gitsync info',
          description: '查看本机版本、名称、密钥指纹、监听端口与配置目录路径',
        },
        {
          command: 'gitsync update',
          description: '更新命令行程序并自动重启后台服务（加 --check 只检查不安装）',
        },
      ],
    },
    {
      title: '命令行文件传输',
      items: [
        {
          command: `gitsync transfer send ${peerPlaceholder} <文件或目录>`,
          description: '向已配对电脑发送文件或整个文件夹（可加 --resume <ID> 续传）',
        },
        {
          command: 'gitsync transfer list',
          description: '查看所有传输记录及本机自动接收保存目录',
        },
      ],
    },
  ]

  const faqs: FaqItem[] = [
    {
      question: '对方切了分支，为什么本机没有自动跟着切？',
      answer: (
        <>
          本机有未同步的改动、暂存区不为空、正在 merge/rebase，或两台电脑从未同步一致且分支不同时，不会自动切换。
          在仓库目录运行
          {' '}
          <InlineCode>gitsync status</InlineCode>
          {' '}
          可查看具体原因，处理完或手动切到同一分支后即恢复自动跟随。
        </>
      ),
    },
    {
      question: '状态显示「冲突」怎么处理？',
      answer: (
        <>
          两边同时改了同一个文件的同一行时，双方文件都不会被覆盖。在终端进入仓库运行
          {' '}
          <InlineCode>gitsync resolve</InlineCode>
          {' '}
          查看冲突文件，再按需执行
          {' '}
          <InlineCode>gitsync resolve --keep-mine</InlineCode>
          {' '}
          或
          {' '}
          <InlineCode>{`gitsync resolve --take ${peerPlaceholder}`}</InlineCode>
          。
        </>
      ),
    },
    {
      question: '跨网络（Tailscale）连不上或提示 IP 未知？',
      answer: (
        <>
          确认两台电脑均已连入同一 Tailscale 网络且可互通。若本机开着代理导致配对时未识别 IP，运行
          {' '}
          <InlineCode>{`gitsync address ${peerPlaceholder} <Tailscale IP>`}</InlineCode>
          {' '}
          手动登记。所需 TCP 端口：配对 7430、后台服务 7432、仓库同步 20000–29999（Windows 首次需放行防火墙）。
        </>
      ),
    },
    {
      question: '新增其他仓库还需要重新配对吗？',
      answer: (
        <>
          不需要。两台电脑只需配对一次，之后再添加新仓库时，只要确保两边都已克隆并在同一分支，在任意一边进入仓库依次运行
          {' '}
          <InlineCode>gitsync start .</InlineCode>
          {' '}
          和
          {' '}
          <InlineCode>{linkCommand}</InlineCode>
          {' '}
          即可。
        </>
      ),
    },
    {
      question: '移动了仓库目录，或想查看配置文件在哪？',
      answer: (
        <>
          移动仓库目录后，先用
          {' '}
          <InlineCode>gitsync remove &lt;旧编号&gt;</InlineCode>
          {' '}
          清理旧记录，再在新目录重新执行
          {' '}
          <InlineCode>gitsync start .</InlineCode>
          {' '}
          和
          {' '}
          <InlineCode>gitsync link</InlineCode>
          。所有配置与日志保存在
          {' '}
          <InlineCode>~/.gitsync/</InlineCode>
          （Windows 为
          {' '}
          <InlineCode>%USERPROFILE%\.gitsync\</InlineCode>
          ），运行
          {' '}
          <InlineCode>gitsync info</InlineCode>
          {' '}
          可查看准确位置。
        </>
      ),
    },
  ]

  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetPopup side="right" variant="inset" className="max-w-xl">
        <SheetHeader>
          <SheetTitle className="flex items-center gap-2 text-lg">
            <BookOpenIcon aria-hidden="true" className="size-4.5 text-muted-foreground" />
            使用教程与命令
          </SheetTitle>
          <SheetDescription>
            {overview?.machine.name
              ? `当前本机 ${ownName}${overview.machine.ip
                ? `（${overview.machine.ip}）`
                : ''}，已配对 ${paired.length} 台电脑。下方示例已结合当前环境生成。`
              : '随时查阅配对、添加同步仓库、日常终端命令与常见问题。'}
          </SheetDescription>
        </SheetHeader>

        <SheetPanel className="flex flex-col gap-4">
          <Tabs defaultValue="quickstart" className="gap-4">
            <TabsList>
              <TabsTab value="quickstart">快速上手</TabsTab>
              <TabsTab value="commands">常用命令</TabsTab>
              <TabsTab value="faq">常见问题</TabsTab>
            </TabsList>

            <TabsPanel value="quickstart" className="flex flex-col gap-4">
              <StepCard
                step={1}
                title="配对两台电脑"
                badge="只需一次"
                description="配对完成后，之后所有仓库同步和文件传输都可以直接复用，不需要重复配对。"
              >
                <div className="flex flex-col gap-2">
                  <p className="text-muted-foreground text-xs">
                    {`① 在本机（${ownName}）终端运行，获取 6 位配对码：`}
                  </p>
                  <CommandBlock command="gitsync pair" />
                  <p className="pt-1 text-muted-foreground text-xs">
                    ② 两分钟内在另一台电脑的终端运行（同一局域网直接填配对码，跨网络如 Tailscale 加上本机 IP）：
                  </p>
                  <CommandBlock command="gitsync pair <配对码>" label="局域网" />
                  <CommandBlock command={`gitsync pair <配对码> --host ${ownIp}`} label="Tailscale" />
                </div>
              </StepCard>

              <StepCard
                step={2}
                title="添加并关联同步仓库"
                badge="每个仓库一次"
                description="前提：两台电脑都已克隆同一个仓库，并且当前处于同一个分支。"
              >
                <div className="flex flex-col gap-2">
                  <p className="text-muted-foreground text-xs">
                    ① 在终端进入仓库目录，加入列表并启动后台同步：
                  </p>
                  <CommandBlock command="gitsync start ." />
                  <p className="pt-1 text-muted-foreground text-xs">
                    ② 告诉本机另一台电脑上对应的完整路径（Windows 路径含反斜杠，建议用单引号包起来）：
                  </p>
                  <CommandBlock command={linkCommand} />
                  <p className="pt-1 text-muted-foreground text-xs">
                    {paired.length > 1
                      ? '已配对多台电脑时，需在路径前写上目标机器名；只有一台电脑时可省略机器名。'
                      : '关联后两边会自动开始同步；之后再添加其他仓库，只需在一边重复以上两步即可。'}
                  </p>
                </div>
              </StepCard>

              <StepCard
                step={3}
                title="日常使用与状态排查"
                description="后台服务会在修改文件或切换分支后几秒内自动同步，退出桌面端也不会中断。"
              >
                <div className="flex flex-col gap-2">
                  <CommandBlock command="gitsync list" label="查看编号" />
                  <CommandBlock command="gitsync status" label="仓库详情" />
                  <p className="pt-1 text-muted-foreground text-xs">
                    在首页点击开关或「全部启动 / 全部停止」会同时控制关联电脑；顶部切换「文件传输」可直接拖拽互传文件或文件夹，开机自启与后台服务开关在右上角「设置 → 通用 → 启动」中管理。
                  </p>
                </div>
              </StepCard>
            </TabsPanel>

            <TabsPanel value="commands" className="flex flex-col gap-5">
              {commandGroups.map(group => (
                <section key={group.title} className="flex flex-col gap-2">
                  <h3 className="px-1 font-medium text-muted-foreground text-xs">{group.title}</h3>
                  <Frame className="divide-y divide-border/60 overflow-hidden p-0">
                    {group.items.map(item => (
                      <CommandRow key={item.command} item={item} />
                    ))}
                  </Frame>
                </section>
              ))}
            </TabsPanel>

            <TabsPanel value="faq" className="flex flex-col gap-3">
              {faqs.map(item => (
                <div key={item.question} className="flex flex-col gap-1.5 rounded-xl border bg-card p-4">
                  <h3 className="font-medium text-sm">{item.question}</h3>
                  <p className="text-muted-foreground text-xs/relaxed">{item.answer}</p>
                </div>
              ))}
            </TabsPanel>
          </Tabs>
        </SheetPanel>
      </SheetPopup>
    </Sheet>
  )
}

function StepCard({
  step,
  title,
  badge,
  description,
  children,
}: {
  step: number
  title: string
  badge?: string
  description: string
  children: ReactNode
}) {
  return (
    <section className="flex flex-col gap-3 rounded-xl border bg-card p-4">
      <div className="flex flex-col gap-1">
        <div className="flex items-center gap-2">
          <span className="flex size-5 shrink-0 items-center justify-center rounded-full bg-primary font-medium text-primary-foreground text-xs tabular-nums">
            {step}
          </span>
          <h3 className="font-medium text-sm">{title}</h3>
          {badge && <Badge variant="secondary" className="ml-auto">{badge}</Badge>}
        </div>
        <p className="pl-7 text-muted-foreground text-xs/relaxed">{description}</p>
      </div>
      <div className="pl-7">{children}</div>
    </section>
  )
}

function CommandBlock({ command, label }: { command: string, label?: string }) {
  return (
    <div className="flex items-center gap-2 rounded-lg border bg-muted/45 px-2.5 py-1.5">
      <TerminalIcon aria-hidden="true" className="size-3.5 shrink-0 text-muted-foreground" />
      <code className="min-w-0 flex-1 select-text overflow-x-auto whitespace-nowrap font-mono text-foreground text-xs">
        {command}
      </code>
      {label && <Badge variant="outline" className="shrink-0 text-[11px]">{label}</Badge>}
      <CopyButton text={command} />
    </div>
  )
}

function CommandRow({ item }: { item: CommandItem }) {
  return (
    <div className="flex items-start justify-between gap-3 px-3.5 py-2.5">
      <div className="flex min-w-0 flex-col gap-1">
        <code className="select-text break-all font-mono font-medium text-foreground text-xs">
          {item.command}
        </code>
        <span className="text-muted-foreground text-xs/relaxed">{item.description}</span>
      </div>
      <CopyButton text={item.copyText ?? item.command} className="mt-0.5 shrink-0" />
    </div>
  )
}

function CopyButton({ text, className }: { text: string, className?: string }) {
  const [copied, setCopied] = useState(false)
  const timerRef = useRef<number | undefined>(undefined)

  useEffect(() => () => {
    if (timerRef.current !== undefined)
      window.clearTimeout(timerRef.current)
  }, [])

  const handleCopy = () => {
    copyToClipboard(text)
      .then(() => {
        setCopied(true)
        if (timerRef.current !== undefined)
          window.clearTimeout(timerRef.current)
        timerRef.current = window.setTimeout(setCopied, 1500, false)
      })
      .catch(() => {
        toastManager.add({
          type: 'error',
          title: '复制失败',
          description: '请手动选中命令复制。',
        })
      })
  }

  return (
    <Tooltip>
      <TooltipTrigger
        render={(
          <Button
            type="button"
            variant="ghost"
            size="icon-xs"
            aria-label={copied
              ? '已复制'
              : `复制命令：${text}`}
            className={className}
            onClick={handleCopy}
          />
        )}
      >
        {copied
          ? <CheckIcon aria-hidden="true" className="text-emerald-600 dark:text-emerald-400" />
          : <CopyIcon aria-hidden="true" />}
      </TooltipTrigger>
      <TooltipPopup>{copied ? '已复制' : '复制命令'}</TooltipPopup>
    </Tooltip>
  )
}

function InlineCode({ children }: { children: string }) {
  return (
    <code className="select-text rounded-sm bg-muted px-1 py-0.5 font-mono text-foreground text-[11px]">
      {children}
    </code>
  )
}
