import { InfoIcon, SettingsIcon } from 'lucide-react'
import type { ComponentType, ReactNode } from 'react'

import { appConfig } from '../../../app.config.ts'

import {
  AboutHeader,
  AccentControl,
  AutomaticChecksControl,
  CheckUpdatesControl,
  OpenAtLoginControl,
  RuntimeValue,
  ThemeControl,
  TransferEnabledControl,
  TransferReceiveDirControl,
  TransferReceiveDirDescription,
  VersionDescription,
  VersionValue,
} from './controls'
import { AutostartControl, ServiceControl, ServiceDescription } from './startup'

export interface SettingItem {
  label: string
  /** 说明文字，可为组件（如动态内容）。 */
  description?: ReactNode
  control: ReactNode
}

export interface SettingGroup {
  title: string
  items: SettingItem[]
}

export interface SettingSection {
  id: string
  label: string
  icon: ComponentType<{ 'aria-hidden'?: boolean | 'true' }>
  /** 分区顶部的自定义内容。 */
  header?: ComponentType
  groups: SettingGroup[]
}

const appName = appConfig.name

export const SECTIONS: SettingSection[] = [
  {
    id: 'general',
    label: '通用',
    icon: SettingsIcon,
    groups: [
      {
        title: '外观',
        items: [
          {
            label: '主题',
            description: '选择亮色、暗色，或跟随系统外观',
            control: <ThemeControl />,
          },
          {
            label: '主题色',
            description: '按钮、焦点框等强调元素的颜色',
            control: <AccentControl />,
          },
        ],
      },
      {
        title: '文件传输',
        items: [
          {
            label: '自动接收文件',
            description: '允许已配对的电脑通过 Tailscale 或局域网直接向本机发送文件与文件夹',
            control: <TransferEnabledControl />,
          },
          {
            label: '保存目录',
            description: <TransferReceiveDirDescription />,
            control: <TransferReceiveDirControl />,
          },
        ],
      },
      {
        title: '启动',
        items: [
          {
            label: '开机自启桌面端',
            description: `登录系统时打开 ${appName} 窗口`,
            control: <OpenAtLoginControl />,
          },
          {
            label: '开机自启 CLI',
            description: '登录后自动在后台同步，无需打开桌面端',
            control: <AutostartControl />,
          },
          {
            label: 'CLI 后台服务',
            description: <ServiceDescription />,
            control: <ServiceControl />,
          },
        ],
      },
      {
        title: '更新',
        items: [
          {
            label: '版本',
            description: <VersionDescription />,
            control: <CheckUpdatesControl />,
          },
          {
            label: '自动检查更新',
            description: `${appName} 启动 1 分钟后及之后每 6 小时检查一次网盘。`,
            control: <AutomaticChecksControl />,
          },
        ],
      },
    ],
  },
  {
    id: 'about',
    label: '关于',
    icon: InfoIcon,
    header: AboutHeader,
    groups: [
      {
        title: '信息',
        items: [
          {
            label: '版本',
            control: <VersionValue />,
          },
          {
            label: '运行环境',
            control: <RuntimeValue />,
          },
        ],
      },
    ],
  },
]
