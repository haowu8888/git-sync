// 文件传输状态（zustand）。由 Go 侧 internal/transfer 管理发送进程与后台轮询，
// 这里负责读取、订阅 transfersChanged 事件与转发操作。
import { create } from 'zustand'

import { inMyGo } from '@/lib/env'
import { events, Transfer } from '@/mygo'
import type { TransferConfig, TransferItem, TransferRecord, TransferState } from '@/mygo'

export type { TransferConfig, TransferItem, TransferRecord, TransferState }

interface TransferStore {
  state?: TransferState
  preparing: number
  subscribe: () => () => void
  refresh: () => Promise<void>
  send: (peer: string, paths: string[], resumeID?: string) => Promise<string>
  pause: (id: string) => Promise<void>
  resume: (id: string) => Promise<string>
  remove: (id: string) => Promise<void>
  clearCompleted: () => Promise<void>
  setConfig: (receiveDir: string, enabled: boolean) => Promise<TransferConfig | undefined>
}

function devSample(): TransferState {
  const now = Math.floor(Date.now() / 1000)
  return {
    supported: true,
    config: {
      receiveDir: '/Users/me/Downloads/gitsync',
      enabled: true,
    },
    transfers: [
      {
        id: 'sample-running',
        direction: 'send',
        peer: 'office-pc',
        status: 'running',
        title: 'design-assets',
        items: [
          { name: 'design-assets', isDir: true, size: 524_288_000 },
        ],
        sourcePaths: ['/Users/me/Desktop/design-assets'],
        savedPaths: [],
        totalFiles: 24,
        completedFiles: 15,
        totalBytes: 524_288_000,
        transferredBytes: 318_767_104,
        currentFile: 'design-assets/hero-4k.mov',
        speedBps: 24_500_000,
        createdAt: now - 30,
        updatedAt: now,
      },
      {
        id: 'sample-paused',
        direction: 'send',
        peer: 'office-pc',
        status: 'paused',
        title: 'backup.zip',
        items: [
          { name: 'backup.zip', isDir: false, size: 1_073_741_824 },
        ],
        sourcePaths: ['/Users/me/Downloads/backup.zip'],
        savedPaths: [],
        totalFiles: 1,
        completedFiles: 0,
        totalBytes: 1_073_741_824,
        transferredBytes: 412_000_000,
        createdAt: now - 300,
        updatedAt: now - 120,
      },
      {
        id: 'sample-received',
        direction: 'receive',
        peer: 'office-pc',
        status: 'completed',
        title: '季度报告.pdf 等 2 项',
        items: [
          { name: '季度报告.pdf', isDir: false, size: 4_200_000 },
          { name: '图表素材', isDir: true, size: 12_800_000 },
        ],
        sourcePaths: [],
        saveDir: '/Users/me/Downloads/gitsync',
        savedPaths: ['/Users/me/Downloads/gitsync/季度报告.pdf'],
        totalFiles: 9,
        completedFiles: 9,
        totalBytes: 17_000_000,
        transferredBytes: 17_000_000,
        createdAt: now - 900,
        updatedAt: now - 880,
      },
    ],
  }
}

export const useTransferStore = create<TransferStore>()(set => ({
  preparing: 0,
  state: undefined,
  subscribe: () => {
    if (!inMyGo) {
      if (import.meta.env.DEV) {
        set({
          state: devSample(),
        })
      }
      return () => {}
    }
    Transfer.state().then(state => set({ state })).catch(() => {})
    Transfer.refresh().then(state => set({ state })).catch(() => {})
    const off = events.transfersChanged.on(state => set({ state }))
    const onFocus = () => {
      if (!document.hidden)
        Transfer.refresh().then(state => set({ state })).catch(() => {})
    }
    addEventListener('focus', onFocus)
    return () => {
      off()
      removeEventListener('focus', onFocus)
    }
  },
  refresh: async () => {
    if (!inMyGo)
      return
    const state = await Transfer.refresh()
    set({ state })
  },
  send: async (peer, paths, resumeID = '') => {
    if (!inMyGo)
      return ''
    set(store => ({ preparing: store.preparing + 1 }))
    try {
      return await Transfer.send(peer, paths, resumeID)
    } finally {
      set(store => ({ preparing: store.preparing - 1 }))
    }
  },
  pause: async id => {
    if (!inMyGo)
      return
    await Transfer.pause(id)
  },
  resume: async id => {
    if (!inMyGo)
      return ''
    set(store => ({ preparing: store.preparing + 1 }))
    try {
      return await Transfer.resume(id)
    } finally {
      set(store => ({ preparing: store.preparing - 1 }))
    }
  },
  remove: async id => {
    if (!inMyGo)
      return
    await Transfer.remove(id)
  },
  clearCompleted: async () => {
    if (!inMyGo)
      return
    await Transfer.clearCompleted()
  },
  setConfig: async (receiveDir, enabled) => {
    if (!inMyGo)
      return undefined
    const cfg = await Transfer.setConfig(receiveDir, enabled)
    set(store => (store.state
      ? {
          state: {
            ...store.state,
            config: cfg,
          },
        }
      : store))
    return cfg
  },
}))
