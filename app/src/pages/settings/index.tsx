// 设置窗口：左侧分区导航与配置文件入口，右侧为当前分区的设置项。
// 窗口隐藏了原生标题栏（TitleBarHidden）：右侧内容是浮在侧栏底色上的圆角卡片，标题栏与窗口按钮画在卡片内；
// macOS 的红绿灯仍在左上角，侧栏用 --mygo-titlebar-* 变量为它让出位置。

import { CodeXmlIcon } from 'lucide-react'
import { AnimatePresence, motion } from 'motion/react'
import { useEffect, useState } from 'react'
import type { CSSProperties } from 'react'

import { Frame } from '@/components/ui/frame'
import { ScrollArea } from '@/components/ui/scroll-area'
import { WindowControls } from '@/components/window-controls'
import { inMyGo } from '@/lib/env'
import { cn } from '@/lib/utils'
import { Settings } from '@/mygo'
import { useTransferStore } from '@/stores/transfer'
import { useUpdatesStore } from '@/stores/updates'

import { SECTIONS } from './sections'

// macOS 的红绿灯在左上角压住侧栏：左侧有按钮（inset-left > 0）时侧栏顶部让出标题栏高度，否则只留常规间距。
const sidebarStyle: CSSProperties = {
  paddingTop: 'max(0.5rem, min(calc(var(--mygo-titlebar-inset-left, 0px) * 1000), var(--mygo-titlebar-height, 0px)))',
}

const navItemClassName
  = 'flex h-8 items-center gap-2 rounded-lg px-2.5 text-sidebar-foreground outline-none transition-colors hover:bg-sidebar-accent hover:text-sidebar-accent-foreground focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-64 [&_svg]:size-4 [&_svg]:opacity-80'

// 切换分区时内容淡出旧的、淡入新的
const sectionMotion = {
  initial: { opacity: 0, y: 4 },
  animate: { opacity: 1, y: 0 },
  exit: { opacity: 0 },
  transition: { duration: 0.18, ease: 'easeOut' as const },
}

export function SettingsPage() {
  const [activeId, setActiveId] = useState(SECTIONS[0]!.id)

  useEffect(() => {
    document.title = '设置'
  }, [])

  useEffect(() => useUpdatesStore.getState().subscribe(), [])
  useEffect(() => useTransferStore.getState().subscribe(), [])

  const active = SECTIONS.find(s => s.id === activeId) ?? SECTIONS[0]!

  return (
    // 卡片外的侧栏底色区域都可拖动窗口；按钮等交互元素不受影响。
    <div className="flex h-svh select-none bg-sidebar text-sm [--app-region:drag]">
      <aside className="flex w-56 shrink-0 flex-col gap-3 px-2 pb-2" style={sidebarStyle}>
        <nav aria-label="设置分区" className="flex flex-col gap-0.5 [--app-region:no-drag]">
          {SECTIONS.map(({ id, label, icon: Icon }) => (
            <button
              key={id}
              type="button"
              aria-current={active.id === id
                ? 'page'
                : undefined}
              onClick={() => setActiveId(id)}
              className={cn(navItemClassName, 'relative isolate aria-[current=page]:text-foreground')}
            >
              {/* 选中背景在分区间滑动 */}
              {active.id === id && (
                <motion.span
                  layoutId="settings-nav-active"
                  aria-hidden="true"
                  className="absolute inset-0 -z-1 rounded-lg bg-background shadow-xs/5 dark:bg-sidebar-accent"
                  transition={{ type: 'spring', duration: 0.3, bounce: 0.15 }}
                />
              )}
              <Icon aria-hidden="true" />
              {label}
            </button>
          ))}
        </nav>
        <button
          type="button"
          disabled={!inMyGo}
          onClick={() => Settings.openFile().catch(console.error)}
          className={cn(navItemClassName, 'mt-auto justify-center text-muted-foreground [--app-region:no-drag]')}
        >
          <CodeXmlIcon aria-hidden="true" />
          打开配置文件
        </button>
      </aside>

      <section className="my-2 mr-2 flex min-w-0 flex-1 flex-col overflow-hidden rounded-xl border bg-background shadow-xs/5 [--app-region:no-drag]">
        <header className="flex h-12 shrink-0 items-center justify-between gap-2 pr-2 pl-6 [--app-region:drag]">
          <h1 className="font-heading font-semibold text-base">{active.label}</h1>
          <WindowControls />
        </header>
        <ScrollArea className="min-h-0 flex-1">
          <AnimatePresence mode="wait" initial={false}>
            <motion.div key={active.id} className="mx-auto flex max-w-3xl flex-col gap-6 px-6 pt-1 pb-6" {...sectionMotion}>
              {active.header && <active.header />}
              {active.groups.map(group => (
                <section key={group.title} className="flex flex-col gap-2">
                  <h2 className="px-1 font-medium text-muted-foreground text-xs">{group.title}</h2>
                  {/* 扁平的浅灰分组：行直接放在 Frame 底色上，不再叠 FramePanel 的边框与阴影 */}
                  <Frame className="divide-y divide-border/60 overflow-hidden p-0">
                    {group.items.map(item => (
                      <div key={item.label} className="flex min-h-14 items-center justify-between gap-6 px-4 py-3">
                        <div className="flex min-w-0 flex-col gap-0.5">
                          <span className="font-medium">{item.label}</span>
                          {item.description && <span className="text-muted-foreground text-xs">{item.description}</span>}
                        </div>
                        <div className="shrink-0">{item.control}</div>
                      </div>
                    ))}
                  </Frame>
                </section>
              ))}
            </motion.div>
          </AnimatePresence>
        </ScrollArea>
      </section>
    </div>
  )
}
