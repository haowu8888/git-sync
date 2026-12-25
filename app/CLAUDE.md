# CLAUDE.md

## 版本更新

运行 code-flow 流水线 `gitsync-app` 即发布（macOS arm64、Windows x64），已安装的应用会检查到新版本。

- 版本号为 `<app.config.ts 的主、次版本>.<构建号>`，由流水线写入，不用手动修改；主、次版本只能增大，否则已安装的应用收不到更新。
- 更新说明取上次发布以来 `app/` 的提交标题；第一次发布取 `CHANGELOG.md` 中当前版本的一节。改主、次版本时要在 `CHANGELOG.md` 加对应一节，缺少时 `mygo build` 直接报错。
- 更新包在 R2 的 `public/gitsync-app`，保留 7 天；过期后检查更新会失败，重新运行流水线即可。
- 更新包的签名私钥只在流水线变量 `MYGO_UPDATER_PRIVATE_KEY` 中，公钥在 `mygo.config.ts`。私钥丢失后，已安装的应用无法再自动更新。

## 前端

- React 19 + Vite 8 + Tailwind v4 + coss ui（基于 Base UI），主题 `src/index.css`，别名 `@/*` → `src/*`。
- 多窗口共用 `index.html`，`src/main.tsx` 按路径渲染页面：`/` → `src/pages/home.tsx`，`/settings` → `src/pages/settings/`。新窗口在 `internal/window/` 创建，经 `internal/service/windows.go` 暴露给前端。
- 状态管理用 zustand（`src/stores/`），动画用 motion（`motion/react`，`src/main.tsx` 以 `MotionConfig reducedMotion="never"` 保证动画始终播放），日期用 dayjs（`src/lib/time.ts` 统一配置中文与 relativeTime）。
- 更新与启动：自动检查/自动安装/上次检查时间由 mygo 更新插件保存在 PathUserData/updater.json（更新窗口也会改），登录时打开由系统保存，两者都不放进 settings.json。Go 侧 `internal/updates` 汇总状态，`updater.OnChange` 时广播 `updatesChanged`；前端 `src/stores/updates.ts` 订阅。
- 首页：同步目录全部来自命令行程序 gitsync（上级目录的 Rust 项目），应用不保存同步状态，也不直接读写 `~/.gitsync`。Go 侧 `internal/gitsync` 运行 `gitsync list --json` / `start <编号…>` / `stop <编号…>`；从访达启动时 PATH 不全，由 `path.go` 补上常用目录。首页按配对的机器分标签（`groupByMachine`）。旧版没有 `--json`（退出码 2），界面提示更新。前端 `src/stores/gitsync.ts` 在窗口可见时每 5 秒读取一次；`bun run dev:web` 使用 `gitsync-sample.ts` 的示例数据（`?sample=missing|outdated|empty`）。
- 托盘：`internal/window/tray.go`。关闭主窗口只是隐藏，托盘菜单“退出”或 Cmd+Q 才退出，退出前等进行中的启动、停止完成（`gitsync.Wait`）；只运行一个实例。退出应用不影响同步，同步由 gitsync 的后台服务进行。
- 设置：唯一数据源是 PathUserData/settings.json（`internal/settings`，首次启动写入默认值）。应用内修改经 `Settings.Update` 保存；`internal/app/watch.go` 监听该文件，手动编辑保存后也会生效。两条路径都通过 `service.Publish` 调用 `mygo.Theme.SetSource` 并广播 `settingsChanged`。前端 `src/stores/settings.ts` 订阅后经 `src/lib/appearance.ts` 应用到页面（`.dark` 类 + `data-accent`），并用 zustand persist 缓存到 localStorage（键 `settings`），供 `index.html` 首帧使用。新增设置项或分区（如“关于”）在 `src/pages/settings/sections.tsx` 声明，分区可用 `header` 放自定义顶部内容；新增主题色要同时改 Go 的 `settings.Accents`、`ACCENTS` 和 `index.css` 的 `[data-accent]`。
- 窗口底色 `internal/window/main.go` 的 `background` 需与 `--background` 一致。设置窗口用 `TitleBarHidden`：右侧内容为侧栏底色上的圆角卡片，Windows/Linux 以 `HideWindowButtons` 隐藏系统按钮，由 `src/components/window-controls.tsx` 在卡片内自绘；macOS 保留红绿灯，侧栏用 `--mygo-titlebar-*` 变量让位。窗口底色为 `--sidebar` 的亮/暗色。
- 环境判断统一用 `src/lib/env.ts`：`isDev`/`isProd`（Vite 开发/构建，对应 Go 的 `mygo.IsDev()`）、`inMyGo`（是否在 MyGo 窗口中，调用 Go 前判断，页面可在普通浏览器中单独调试 UI）、`platform`/`isMac` 等。
- 右键菜单：正式构建中 `internal/window/contextmenu.go` 只在输入框或选中文字时保留编辑项，其余位置不弹菜单；开发环境保留默认菜单（含检查元素）。新建窗口须调用 `trimContextMenu`。
- 新增组件：`bunx --bun shadcn@latest add @coss/<name>`；更新已装组件：`bun run update-cossui [组件...] [--dry] [--force]`（从 coss registry 拉取，自动去掉 `motion-reduce:`/`motion-safe:` 变体）。新装组件后同样要去掉这些变体，跑一次 `bun run update-cossui <name> --force` 即可。

## 检查

- 一键检查：`bun run check`（依次执行下面各项）。
- 前端：`bun run typecheck`（tsc）、`bun run lint`（ESLint，`@antfu/eslint-config`，单引号无分号）。ESLint 含 `eslint-plugin-better-tailwindcss`（入口 `src/index.css`），检查冲突/未知/重复/废弃类名；它只比较同一变体下的冲突，`focus-visible:` 与 `data-checked:` 这类跨变体冲突仍只有编辑器的 Tailwind CSS IntelliSense 能提示。TypeScript 固定 6.0：typescript-eslint 暂不支持 TS 7。
- Go：`bun run typecheck:go`（`mygo vet`，含 go vet 与 UI 生命周期检查）、`bun run lint:go`（golangci-lint，配置 `.golangci.yml`）、`bun run test:go`。golangci-lint 作为工具依赖放在独立的 `tools/go.mod`，不污染主模块；`go.mod` 用 `ignore ./node_modules` 排除 npm 包自带的 Go 代码。
- coss 组件（`src/components/ui/**` 等）与生成的 `src/mygo.ts` 不参与 ESLint。`check` 只报错不改文件，自动修复用 `bun run lint:fix` / `bun run lint:go:fix`。

## 图标

- 原画 `assets/icon-clay.png`（黏土风格的两个文件夹加同步标记）由 `scripts/gen-logo.sh` 用 gemini-api 生成，提示词都在脚本中；重新生成会得到不同的画面。
- 源文件 `assets/icon.svg`（不放在 `resources/`，该目录的文件会全部打包进应用；macOS 图标网格：1024 画布，主体 824×824 留边 100），改完运行 `bun run icon` 生成 `resources/icon.png`（resvg 渲染）与托盘图标（`assets/tray.svg` 用于 macOS 菜单栏）；`mygo build` 用它生成各平台图标。系统会缓存应用图标，换图标后桌面/Dock 可能仍显示旧的，需刷新系统图标缓存。

