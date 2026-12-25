// 自绘的窗口按钮（最小化、最大化/还原、关闭），用于隐藏了系统按钮的窗口（HideWindowButtons）。
// macOS 使用系统红绿灯，不渲染；普通浏览器中仅作预览，点击无效。

import { CopyIcon, MinusIcon, SquareIcon, XIcon } from 'lucide-react'
import { currentWindow } from 'mygo-runtime'
import { useEffect, useState } from 'react'

import { inMyGo, isMac } from '@/lib/env'
import { cn } from '@/lib/utils'

const buttonClassName
  = 'inline-flex size-8 items-center justify-center rounded-md text-muted-foreground outline-none transition-colors hover:bg-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring [&_svg]:size-4'

export function WindowControls({ className }: { className?: string }) {
  const [maximized, setMaximized] = useState(false)

  // 运行时没有最大化事件，窗口尺寸变化时重新查询。
  useEffect(() => {
    if (!inMyGo || isMac)
      return
    const sync = () => currentWindow.isMaximized().then(setMaximized)
    sync()
    addEventListener('resize', sync)
    return () => removeEventListener('resize', sync)
  }, [])

  if (isMac)
    return null

  const run = (fn: () => Promise<void>) => () => {
    if (inMyGo)
      fn().catch(console.error)
  }

  return (
    <div className={cn('flex items-center gap-0.5 [--app-region:no-drag]', className)}>
      <button type="button" aria-label="最小化" className={buttonClassName} onClick={run(currentWindow.minimize)}>
        <MinusIcon aria-hidden="true" />
      </button>
      <button
        type="button"
        aria-label={maximized ? '还原' : '最大化'}
        className={buttonClassName}
        onClick={run(currentWindow.toggleMaximize)}
      >
        {maximized
          ? (
              <CopyIcon aria-hidden="true" className="size-3.5! -scale-x-100" />
            )
          : (
              <SquareIcon aria-hidden="true" className="size-3.5!" />
            )}
      </button>
      <button
        type="button"
        aria-label="关闭"
        className={cn(buttonClassName, 'hover:bg-destructive hover:text-white')}
        onClick={run(currentWindow.close)}
      >
        <XIcon aria-hidden="true" />
      </button>
    </div>
  )
}
