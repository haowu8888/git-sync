// 设置项的控件组件：读写 zustand store 或直接调用 Go 服务。

import { CheckIcon, MonitorIcon, MoonIcon, SunIcon } from 'lucide-react'
import { motion } from 'motion/react'
import { useEffect, useState } from 'react'
import type { ComponentType } from 'react'

import appleIcon from '@/assets/icons/apple.svg'
import goIcon from '@/assets/icons/go.svg'
import linuxIcon from '@/assets/icons/linux.svg'
import windowsIcon from '@/assets/icons/windows.svg'
import { Button } from '@/components/ui/button'
import { RadioGroupPrimitive, RadioPrimitive } from '@/components/ui/radio-group'
import { SegmentedControl, SegmentedControlItem } from '@/components/ui/segmented-control'
import { Switch } from '@/components/ui/switch'
import { toastManager } from '@/components/ui/toast'
import { ACCENTS } from '@/lib/appearance'
import type { ThemeMode } from '@/lib/appearance'
import { inMyGo } from '@/lib/env'
import { fromNow } from '@/lib/time'
import { cn } from '@/lib/utils'
import { Startup, System, Transfer } from '@/mygo'
import type { SystemInfo } from '@/mygo'
import { useGitSyncStore } from '@/stores/gitsync'
import { useSettingsStore } from '@/stores/settings'
import type { Settings } from '@/stores/settings'
import { useTransferStore } from '@/stores/transfer'
import { useUpdatesStore } from '@/stores/updates'

import { appConfig } from '../../../app.config.ts'
import appIcon from '../../../resources/icon.png'

const appName = appConfig.name

/** 操作失败时弹出错误提示。 */
function reportError(title: string) {
  return (err: unknown) =>
    toastManager.add({
      type: 'error',
      title,
      description: err instanceof Error
        ? err.message
        : String(err),
    })
}

function save(patch: Partial<Settings>) {
  return useSettingsStore.getState().update(patch).catch(reportError('保存设置失败'))
}

const THEMES: { value: ThemeMode, label: string, icon: ComponentType<{ 'aria-hidden'?: 'true' }> }[] = [
  { value: 'light', label: '亮色', icon: SunIcon },
  { value: 'dark', label: '暗色', icon: MoonIcon },
  { value: 'system', label: '跟随系统', icon: MonitorIcon },
]

export function ThemeControl() {
  const theme = useSettingsStore(s => s.settings.theme)
  return (
    <SegmentedControl
      aria-label="主题"
      size="sm"
      render={<RadioGroupPrimitive value={theme} onValueChange={value => save({ theme: value as ThemeMode })} />}
    >
      {THEMES.map(({ value, label, icon: Icon }) => (
        <SegmentedControlItem key={value} render={<RadioPrimitive.Root value={value} />}>
          <Icon aria-hidden="true" />
          {label}
        </SegmentedControlItem>
      ))}
    </SegmentedControl>
  )
}

export function AccentControl() {
  const accent = useSettingsStore(s => s.settings.accent)
  return (
    <RadioGroupPrimitive
      aria-label="主题色"
      className="flex items-center gap-2"
      value={accent}
      onValueChange={value => save({ accent: value as string })}
    >
      {ACCENTS.map(({ value, label, swatch }) => (
        <RadioPrimitive.Root
          key={value}
          value={value}
          aria-label={label}
          title={label}
          render={<motion.span whileHover={{ scale: 1.08 }} whileTap={{ scale: 0.9 }} />}
          className={cn(
            'flex size-6 cursor-pointer items-center justify-center rounded-full outline-none ring-offset-2 ring-offset-background transition-shadow focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-ring data-checked:ring-2 data-checked:ring-primary',
            swatch,
          )}
        >
          {/* 选中用 ring 画主题色外圈，键盘聚焦用 outline，两者不争同一属性。选中项的底色即当前 primary，用 primary-foreground 保证对勾可见 */}
          <RadioPrimitive.Indicator
            className="text-primary-foreground"
            render={(
              <motion.span
                initial={{ scale: 0, opacity: 0 }}
                animate={{ scale: 1, opacity: 1 }}
                transition={{ type: 'spring', duration: 0.3, bounce: 0.4 }}
              />
            )}
          >
            <CheckIcon aria-hidden="true" className="size-3.5" />
          </RadioPrimitive.Indicator>
        </RadioPrimitive.Root>
      ))}
    </RadioGroupPrimitive>
  )
}

export function OpenAtLoginControl() {
  const [on, setOn] = useState<boolean>()
  const [saving, setSaving] = useState(false)
  useEffect(() => {
    if (!inMyGo || saving)
      return
    let active = true
    const refresh = () => Startup.openAtLogin().then(value => {
      if (active)
        setOn(value)
    }).catch(reportError('读取桌面端自启状态失败'))
    refresh()
    window.addEventListener('focus', refresh)
    return () => {
      active = false
      window.removeEventListener('focus', refresh)
    }
  }, [saving])
  return (
    <Switch
      aria-label="开机自启桌面端"
      checked={on ?? false}
      disabled={on === undefined || saving}
      onCheckedChange={next => {
        setSaving(true)
        Startup.setOpenAtLogin(next)
          .catch(reportError('设置桌面端自启失败'))
          .finally(() => setSaving(false))
      }}
    />
  )
}

function formatBytes(bytes: number) {
  if (bytes >= 1024 * 1024)
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
  if (bytes >= 1024)
    return `${(bytes / 1024).toFixed(0)} KB`
  return `${bytes} B`
}

/** 版本行的说明：桌面端与命令行/后台服务版本、检查/下载进度、可用新版本或报错信息。 */
export function VersionDescription() {
  const state = useUpdatesStore(s => s.state)
  if (!state)
    return <>{appName}</>
  const parts = [`${appName} ${state.current || appConfig.version}`]
  if (state.cliCurrent)
    parts.push(`gitsync ${state.cliCurrent}`)
  if (state.installing) {
    if (state.stage && state.size && state.done > 0 && state.done < state.size)
      parts.push(`${state.stage} ${formatBytes(state.done)} / ${formatBytes(state.size)}`)
    else if (state.stage)
      parts.push(state.stage)
    else if (state.size)
      parts.push(`正在下载 ${formatBytes(state.done)} / ${formatBytes(state.size)}`)
    else
      parts.push('正在下载更新…')
  } else if (state.checking) {
    parts.push('正在检查网盘更新…')
  } else if (state.error) {
    parts.push(state.error)
  } else if (state.appNewer && state.cliNewer && state.latest && state.cliLatest) {
    parts.push(`发现新版本：应用 ${state.latest}、命令行 ${state.cliLatest}（将一并更新并重启后台服务）`)
  } else if (state.appNewer && state.latest) {
    parts.push(`发现应用新版本 ${state.latest}`)
  } else if (state.cliNewer && state.cliLatest) {
    parts.push(`发现命令行与后台服务新版本 ${state.cliLatest}`)
  } else if (state.checked) {
    parts.push(`已是最新 · 上次检查于 ${fromNow(new Date(state.checked).toISOString())}`)
  } else {
    parts.push('尚未检查更新')
  }
  return <>{parts.join(' · ')}</>
}

export function CheckUpdatesControl() {
  const state = useUpdatesStore(s => s.state)
  const check = useUpdatesStore(s => s.check)
  const install = useUpdatesStore(s => s.install)
  const busy = Boolean(state?.checking || state?.installing)

  const updateLabel = () => {
    if (state?.installing)
      return '正在更新'
    if (state?.appNewer && state?.cliNewer)
      return '一键更新'
    if (state?.cliNewer && !state?.appNewer && state.cliLatest)
      return `更新服务到 ${state.cliLatest}`
    return `更新到 ${state?.latest}`
  }

  const onInstall = () => {
    const cliOnly = Boolean(state?.cliNewer && !state?.appNewer)
    const cliLatest = state?.cliLatest
    install()
      .then(() => {
        if (cliOnly) {
          useGitSyncStore.getState().refresh().catch(() => {})
          useTransferStore.getState().refresh().catch(() => {})
          toastManager.add({
            type: 'success',
            title: cliLatest
              ? `命令行与后台服务已更新到 ${cliLatest}`
              : '命令行与后台服务已更新',
          })
        }
      })
      .catch(reportError('安装更新失败'))
  }

  return (
    <div className="flex items-center gap-2">
      <Button
        type="button"
        variant="outline"
        size="sm"
        disabled={!inMyGo || busy}
        loading={state?.checking}
        onClick={() => check().catch(reportError('检查更新失败'))}
      >
        检查更新
      </Button>
      {state?.newer && (
        <Button
          type="button"
          size="sm"
          disabled={!inMyGo || busy}
          loading={state.installing}
          onClick={onInstall}
        >
          {updateLabel()}
        </Button>
      )}
    </div>
  )
}

export function TransferEnabledControl() {
  const state = useTransferStore(s => s.state)
  const setConfig = useTransferStore(s => s.setConfig)
  const disabled = !state || !state.supported
  return (
    <Switch
      aria-label="自动接收文件"
      checked={state?.config.enabled ?? false}
      disabled={disabled}
      onCheckedChange={next => {
        if (!state)
          return
        setConfig(state.config.receiveDir, next).catch(reportError('保存文件接收开关失败'))
      }}
    />
  )
}

export function TransferReceiveDirDescription() {
  const state = useTransferStore(s => s.state)
  if (!state)
    return <>正在读取…</>
  if (!state.supported)
    return <>当前 gitsync 版本不支持文件传输，请先更新</>
  return <span className="select-text break-all">{state.config.receiveDir || '默认下载目录'}</span>
}

export function TransferReceiveDirControl() {
  const state = useTransferStore(s => s.state)
  const setConfig = useTransferStore(s => s.setConfig)
  const [busy, setBusy] = useState(false)
  const disabled = !inMyGo || !state || !state.supported || busy

  const pick = async () => {
    if (!state || busy)
      return
    setBusy(true)
    try {
      const chosen = await Transfer.pickReceiveDir(state.config.receiveDir)
      if (chosen)
        await setConfig(chosen, state.config.enabled)
    } catch (err) {
      reportError('更改接收目录失败')(err)
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="flex items-center gap-2">
      {state?.config.receiveDir && (
        <Button
          type="button"
          variant="ghost"
          size="sm"
          disabled={disabled}
          onClick={() => Transfer.openPath(state.config.receiveDir).catch(reportError('打开目录失败'))}
        >
          打开
        </Button>
      )}
      <Button
        type="button"
        variant="outline"
        size="sm"
        disabled={disabled}
        onClick={pick}
      >
        更改…
      </Button>
    </div>
  )
}

export function AutomaticChecksControl() {
  const state = useUpdatesStore(s => s.state)
  const set = useUpdatesStore(s => s.setAutoCheck)
  return (
    <Switch
      aria-label="自动检查更新"
      checked={state?.autoCheck ?? false}
      disabled={!state}
      onCheckedChange={on => set(on).catch(reportError('设置自动检查更新失败'))}
    />
  )
}

/** 当前运行的版本：优先取 Go 侧链接进来的版本，浏览器调试时回退到 app.config.ts。 */
function useVersion() {
  return useUpdatesStore(s => s.state?.current) || appConfig.version
}

export function AboutHeader() {
  const version = useVersion()
  return (
    <div className="flex flex-col items-center gap-3 py-6 text-center">
      <img src={appIcon} alt="" className="size-20 rounded-2xl" draggable={false} />
      <div className="flex flex-col gap-1">
        <span className="font-heading font-semibold text-xl">{appName}</span>
        <span className="text-muted-foreground">{`版本 ${version}`}</span>
      </div>
      <p className="max-w-sm text-muted-foreground text-xs">{appConfig.description}</p>
      {appConfig.copyright && <p className="text-muted-foreground text-xs">{appConfig.copyright}</p>}
    </div>
  )
}

export function VersionValue() {
  return <span className="text-muted-foreground tabular-nums select-text">{useVersion()}</span>
}

/** Go 的 GOOS → 展示名与彩色图标（图标来自 Iconify：skill-icons:apple-light 去底板、logos:microsoft-windows-icon、logos:linux-tux）。 */
const PLATFORMS: Record<string, { name: string, icon: string }> = {
  darwin: { name: 'macOS', icon: appleIcon },
  windows: { name: 'Windows', icon: windowsIcon },
  linux: { name: 'Linux', icon: linuxIcon },
}

export function RuntimeValue() {
  const [info, setInfo] = useState<SystemInfo>()
  useEffect(() => {
    if (inMyGo)
      System.info().then(setInfo)
  }, [])
  if (!info)
    return <span className="text-muted-foreground">—</span>
  const platform = PLATFORMS[info.os] ?? { name: info.os, icon: undefined }
  return (
    <span className="flex items-center gap-3 text-muted-foreground tabular-nums select-text">
      <span className="flex items-center gap-1.5">
        {platform.icon && <img src={platform.icon} alt="" className="size-4" draggable={false} />}
        {`${platform.name} · ${info.arch}`}
      </span>
      <span className="flex items-center gap-1.5">
        {/* logos:go 是宽幅字标，按高度缩放 */}
        <img src={goIcon} alt="" className="h-3 w-auto" draggable={false} />
        {info.goVersion.replace(/^go/, '')}
      </span>
    </span>
  )
}
