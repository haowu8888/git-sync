// 运行环境判断，前端统一从这里取，不要在各处重复判断。
import { isMyGo, runtime } from 'mygo-runtime'
import type { Platform } from 'mygo-runtime'

/** 开发环境：页面由 Vite 开发服务器提供（`mygo dev` / `bun run dev:web`）。与 Go 侧 `mygo.IsDev()` 对应。 */
export const isDev = import.meta.env.DEV

/** 正式构建：页面为 `vite build` 产物，由 `mygo build` 嵌入应用。 */
export const isProd = import.meta.env.PROD

/** 是否运行在 MyGo 窗口中；在普通浏览器里单独调试 UI 时为 false，此时无法调用 Go。 */
export const inMyGo = isMyGo()

/** 当前操作系统（Node.js 的 process.platform 命名），普通浏览器中为 undefined。 */
export const platform: Platform | undefined = inMyGo
  ? runtime().platform
  : undefined

export const isMac = platform === 'darwin'
export const isWindows = platform === 'win32'
export const isLinux = platform === 'linux'
