// 在普通浏览器中调试界面用的示例数据（bun run dev:web）。
// 地址加上 ?sample=missing、outdated 或 empty 可查看其他情况。
import type { Overview } from '@/mygo'

const ready: Overview = {
  install: 'ready',
  version: '0.7.18',
  machine: { name: 'MacBook', ip: '100.101.1.2' },
  paired: [
    { name: 'office-pc', ip: '100.101.1.3' },
    { name: 'laptop', ip: '' },
  ],
  folders: [
    {
      id: 1,
      path: '/Users/me/code/web-shop',
      enabled: true,
      branch: 'feature-login',
      tone: 'good',
      state: '运行中',
      detail: '运行中',
      machines: [
        {
          name: 'office-pc',
          path: 'D:/code/web-shop',
          tone: 'good',
          state: '已同步',
          detail: '已同步',
        },
      ],
    },
    {
      id: 2,
      path: '/Users/me/code/a-project-with-a-rather-long-name/packages/mobile-client',
      enabled: true,
      branch: 'main',
      tone: 'good',
      state: '运行中',
      detail: '运行中',
      machines: [
        {
          name: 'office-pc',
          path: 'D:/code/mobile-client',
          tone: 'bad',
          state: '冲突',
          detail: '冲突：2 个文件两边都改了（gitsync resolve）',
        },
      ],
    },
    {
      id: 4,
      path: '/Users/me/notes',
      enabled: false,
      branch: 'main',
      tone: 'off',
      state: '已停止',
      detail: '已停止（gitsync start .）',
      machines: [
        {
          name: 'office-pc',
          path: '',
          tone: 'off',
          state: '未同步',
          detail: '未同步',
        },
      ],
    },
  ],
}

export function sample(): Overview {
  const install = new URLSearchParams(location.search).get('sample') ?? 'ready'
  if (install === 'empty')
    return { ...ready, folders: [] }
  if (install === 'ready')
    return ready
  return {
    ...ready,
    install,
    version: '',
    machine: { name: '', ip: '' },
    folders: [],
    paired: [],
  }
}
