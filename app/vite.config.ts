import { fileURLToPath } from 'node:url'

import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

import { appConfig } from './app.config.ts'

export default defineConfig({
  plugins: [
    react(),
    tailwindcss(),
    {
      // 替换 index.html 中的 %APP_NAME% 与 %APP_DESCRIPTION%。
      name: 'app-config-html',
      transformIndexHtml: html =>
        html.replaceAll('%APP_NAME%', appConfig.name).replaceAll('%APP_DESCRIPTION%', appConfig.description),
    },
  ],
  resolve: {
    // 与 tsconfig.json 的 paths 保持一致。
    alias: {
      '@': fileURLToPath(new URL('./src', import.meta.url)),
    },
  },
  build: {
    // 桌面应用从本地加载资源，单个 chunk 稍大不影响启动，放宽 Vite 默认的 500 kB 提示。
    chunkSizeWarningLimit: 1000,
  },
  server: {
    // `mygo dev` 期间应用加载此地址（即 mygo.config.ts 中的 devUrl）。
    port: 5173,
    strictPort: true,
    // 忽略开发版应用与打包产物目录，它们不属于页面源码。
    watch: {
      ignored: ['**/.mygo/**', '**/build/**'],
    },
  },
})
