#!/usr/bin/env bun
/**
 * 同步更新 coss ui 组件（src/components/ui/、src/hooks/、src/lib/）
 *
 * 用法:
 *   bun run update-cossui                # 更新已安装的全部组件（含 hooks/lib 附属文件）
 *   bun run update-cossui button dialog  # 只更新指定组件
 *   bun run update-cossui --dry          # 只对比列出差异，不写入
 *   bun run update-cossui --force        # 跳过 git 工作区干净检查
 *
 * 原理: 直接拉取 coss registry（与 `shadcn add @coss/x` 同源）的 item json，
 * 把 registry 内的导入改写为本项目别名后覆盖本地文件:
 *   @/registry/default/ui/x    -> @/components/ui/x
 *   @/registry/default/hooks/x -> @/hooks/x
 *   @/registry/default/lib/x   -> @/lib/x
 * 改写结果与 shadcn CLI 安装的内容逐字一致。不用 GitHub 源码包：公开仓库
 * cosscom/coss 的 packages/ui 落后于 registry，同步会导致组件降级。
 * 同时去掉 motion-reduce:/motion-safe: 变体，保证动画始终播放（Windows 关闭「动画效果」
 * 时会上报 prefers-reduced-motion: reduce）。
 * 下载走 curl（带重试），自动遵循系统 http(s)_proxy。
 * 注意: 只同步 ts/tsx 源码，不同步主题 css（src/index.css）。新组件请用
 * `bunx --bun shadcn@latest add @coss/<name>` 安装。
 */

import { execFile, execFileSync } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'
import process from 'node:process'
import { promisify } from 'node:util'

const REGISTRY = 'https://coss.com/ui/r'
/** 同时下载的 item 数，coss.com 并发过高容易超时 */
const CONCURRENCY = 6

const rootDir = path.resolve(import.meta.dirname, '..')

const args = process.argv.slice(2)
const isDry = args.includes('--dry')
const isForce = args.includes('--force')
const pickedNames = args.filter(arg => !arg.startsWith('--'))

/** registry 文件路径前缀 -> 本地目录 */
const PATH_MAP: [registryPrefix: string, localDir: string][] = [
  ['registry/default/ui/', 'src/components/ui/'],
  ['registry/default/hooks/', 'src/hooks/'],
  ['registry/default/lib/', 'src/lib/'],
]

interface RegistryFile {
  path: string
  content?: string
}

interface RegistryItem {
  name: string
  type: string
  dependencies?: string[]
  devDependencies?: string[]
  registryDependencies?: string[]
  files?: RegistryFile[]
}

interface SyncTask {
  /** 展示用名称，如 button.tsx / hooks/use-media-query.ts */
  name: string
  localFile: string
  next: string
}

const run = promisify(execFile)

/** 用 curl 拉取 json，失败重试 */
async function fetchJson<T>(url: string): Promise<T> {
  const { stdout } = await run('curl', [
    '-fsSL',
    '--retry',
    '3',
    '--retry-all-errors',
    '-m',
    '60',
    url,
  ], {
    maxBuffer: 64 * 1024 * 1024,
  })
  return JSON.parse(stdout) as T
}

/** 并发受限的 map */
async function mapLimit<T, R>(items: T[], limit: number, fn: (item: T) => Promise<R>) {
  const results: R[] = Array.from({ length: items.length })
  let next = 0
  const worker = async () => {
    while (next < items.length) {
      const i = next++
      results[i] = await fn(items[i]!)
    }
  }
  await Promise.all(Array.from({
    length: Math.min(limit, items.length),
  }, worker))
  return results
}

/** registry 文件路径 -> 本地文件（相对项目根），不在映射内返回 undefined */
function toLocalPath(registryPath: string) {
  for (const [prefix, dir] of PATH_MAP) {
    if (registryPath.startsWith(prefix))
      return dir + registryPath.slice(prefix.length)
  }
  return undefined
}

/** registry 导入 -> 本项目别名 */
function rewriteImports(code: string) {
  return code
    .replaceAll('@/registry/default/ui/', '@/components/ui/')
    .replaceAll('@/registry/default/hooks/', '@/hooks/')
    .replaceAll('@/registry/default/lib/', '@/lib/')
}

/**
 * 去掉 reduced-motion 相关的 Tailwind 变体: motion-reduce:xxx 整个类删除，
 * motion-safe:xxx 去掉前缀保留 xxx。删除后只剩空字符串的类名行连同其上方的
 * reduced motion 注释一起移除。
 */
function stripReducedMotion(code: string) {
  const out: string[] = []
  for (const line of code.split('\n')) {
    const next = line.replace(/ ?motion-reduce:[^\s"'`]+/g, '').replaceAll('motion-safe:', '')
    if (next !== line && /^\s*"",?\s*$/.test(next)) {
      if (/^\s*\/\/.*reduced motion/i.test(out.at(-1) ?? ''))
        out.pop()
      continue
    }
    out.push(next)
  }
  return out.join('\n')
}

/** 找出要同步的 registry item：本地已安装（任一文件存在）或被指定的 */
function pickItems(index: RegistryItem[]) {
  // 只取与文件同名的单组件 item，排除 ui 这类打包了全部组件的聚合项
  const syncable = index.filter(item =>
    item.files?.some(
      file => toLocalPath(file.path) !== undefined && path.parse(file.path).name === item.name,
    ),
  )
  const installed = syncable.filter(item =>
    item.files!.some(file => {
      const local = toLocalPath(file.path)
      return local !== undefined && fs.existsSync(path.join(rootDir, local))
    }),
  )

  const uiNames = (items: RegistryItem[]) => items.filter(item => item.type === 'registry:ui').map(item => item.name)
  const repoOnly = uiNames(syncable).filter(name => !uiNames(installed).includes(name))
  if (repoOnly.length > 0)
    console.log(`ℹ 上游有本地未安装的新组件: ${repoOnly.join(', ')}`)

  const localUi = fs
    .readdirSync(path.join(rootDir, 'src/components/ui'))
    .filter(file => file.endsWith('.tsx'))
    .map(file => path.basename(file, '.tsx'))
  const localOnly = localUi.filter(name => !syncable.some(item => item.name === name))
  if (localOnly.length > 0)
    console.warn(`⚠ 上游不存在，跳过（本地自建或已改名）: ${localOnly.join(', ')}`)

  if (pickedNames.length === 0)
    return installed

  const unknown = pickedNames.filter(name => !installed.some(item => item.name === name))
  if (unknown.length > 0) {
    console.error(`✖ 本地未安装这些组件: ${unknown.join(', ')}，新组件请用 bunx --bun shadcn@latest add @coss/<name>`)
    process.exit(1)
  }
  return installed.filter(item => pickedNames.includes(item.name))
}

/** 待更新的文件须 git 干净，避免上游变更与本地修改混在一起无法审查 */
function ensureCleanWorkingTree(files: string[]) {
  const status = execFileSync('git', [
    'status',
    '--porcelain',
    '--',
    ...files,
  ], { cwd: rootDir })
    .toString()
    .trim()

  if (status) {
    console.error('✖ 以下待更新文件存在未提交改动，请先提交/暂存，或使用 --force 跳过检查:\n')
    console.error(status)
    process.exit(1)
  }
}

/** "pkg@1.2.3" / "@scope/pkg@^1" -> 包名 */
function packageName(spec: string) {
  const at = spec.indexOf('@', 1)
  return at > 0
    ? spec.slice(0, at)
    : spec
}

async function main() {
  console.log(`读取 ${REGISTRY}/registry.json ...`)
  const index = (await fetchJson<{ items: RegistryItem[] }>(`${REGISTRY}/registry.json`)).items
  const picked = pickItems(index)

  console.log(`下载 ${picked.length} 个组件...`)
  const items = await mapLimit(picked, CONCURRENCY, item => fetchJson<RegistryItem>(`${REGISTRY}/${item.name}.json`))

  const tasks: SyncTask[] = []
  const missingItems = new Set<string>()
  for (const item of items) {
    for (const file of item.files ?? []) {
      const local = toLocalPath(file.path)
      if (local === undefined || file.content === undefined)
        continue
      tasks.push({
        name: local.replace(/^src\/(components\/ui\/)?/, ''),
        localFile: local,
        next: stripReducedMotion(rewriteImports(file.content)),
      })
    }
    // 依赖的 @coss/x 本地缺失时提示（如上游给组件新增了依赖组件）
    for (const dep of item.registryDependencies ?? []) {
      const name = dep.replace(/^@coss\//, '')
      const depItem = index.find(entry => entry.name === name)
      const files = depItem?.files?.map(file => toLocalPath(file.path)).filter(file => file !== undefined) ?? []
      if (files.some(file => !fs.existsSync(path.join(rootDir, file))))
        missingItems.add(dep)
    }
  }

  const changed = tasks.filter(task => {
    const file = path.join(rootDir, task.localFile)
    return !fs.existsSync(file) || task.next !== fs.readFileSync(file, 'utf8')
  })

  if (missingItems.size > 0)
    console.warn(`⚠ 组件依赖的这些 registry 项本地缺失，请安装: bunx --bun shadcn@latest add ${[...missingItems].join(' ')}`)

  if (changed.length === 0) {
    console.log(`✔ ${tasks.length} 个文件均已是最新，无需更新`)
    return
  }

  console.log(`\n${changed.length}/${tasks.length} 个文件有更新:\n  ${changed.map(t => t.name).join(', ')}\n`)

  if (isDry) {
    console.log('--dry 模式，未写入')
    return
  }

  if (!isForce)
    ensureCleanWorkingTree(changed.map(t => t.localFile))

  for (const task of changed) fs.writeFileSync(path.join(rootDir, task.localFile), task.next)

  // 提示上游引入了本地 package.json 没有的新依赖
  const pkg = JSON.parse(fs.readFileSync(path.join(rootDir, 'package.json'), 'utf8')) as {
    dependencies?: Record<string, string>
    devDependencies?: Record<string, string>
  }
  const installedDeps = new Set([
    ...Object.keys(pkg.dependencies ?? {}),
    ...Object.keys(pkg.devDependencies ?? {}),
  ])
  const missingDeps = new Set(
    items
      .flatMap(item => [
        ...(item.dependencies ?? []),
        ...(item.devDependencies ?? []),
      ])
      .map(packageName)
      .filter(dep => !installedDeps.has(dep)),
  )
  if (missingDeps.size > 0)
    console.warn(`⚠ 上游引入了本地未安装的依赖，请执行: bun add ${[...missingDeps].join(' ')}`)

  console.log('✔ 更新完成，审查上游变更:')
  console.log('  git diff --stat src/components/ui src/hooks src/lib')
}

await main()
