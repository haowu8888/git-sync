import { defineConfig } from 'mygo-cli'

import { appConfig } from './app.config.ts'

export default defineConfig({
  name: appConfig.name,
  identifier: appConfig.identifier,
  version: appConfig.version,
  copyright: appConfig.copyright || undefined,
  linux: { comment: appConfig.description },
  // `mygo dev` 运行 devCommand 并加载 devUrl；`mygo build` 运行
  // buildCommand 并把 frontendDist 嵌入应用。
  devUrl: 'http://localhost:5173',
  devCommand: 'bun run dev:web',
  buildCommand: 'bun run build:web',
  frontendDist: 'dist',
  bindings: 'src/mygo.ts',
  out: 'build',
})
