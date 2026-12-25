#!/usr/bin/env bun
/**
 * 由 assets/ 中的 SVG 生成应用图标 resources/icon.png（1024×1024）和托盘图标。
 * 源文件不放在 resources/：mygo 会把 resources/ 下的文件全部打包进应用。
 * `mygo build` 以 icon.png 生成各平台图标，设置页“关于”也展示它。
 *
 * 用法: bun run icon
 */

import { readFileSync, writeFileSync } from 'node:fs'
import path from 'node:path'

import { Resvg } from '@resvg/resvg-js'

const rootDir = path.resolve(import.meta.dirname, '..')

function render(from: string, to: string, width: number, edit = (svg: string) => svg) {
  const source = path.join(rootDir, from)
  // resvg 不读取外部文件，把引用的图片（相对 SVG 所在目录）嵌进去。
  const svg = edit(readFileSync(source, 'utf8')).replace(/href="([^"#]+\.png)"/g, (_, file: string) =>
    `href="data:image/png;base64,${readFileSync(path.resolve(source, '..', file)).toString('base64')}"`)
  // 一次缩小太多会有杂点，先渲染到 1024 以上，再逐级减半。
  let size = width
  while (size < 1024)
    size *= 2
  let png = new Resvg(svg, {
    fitTo: { mode: 'width', value: size },
  }).render().asPng()
  while (size > width) {
    size /= 2
    const image = `<image href="data:image/png;base64,${png.toString('base64')}" width="${size}" height="${size}"/>`
    png = new Resvg(`<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}">${image}</svg>`).render().asPng()
  }
  writeFileSync(path.join(rootDir, to), png)
  console.log(`✔ 已生成 ${to}（${(png.length / 1024).toFixed(1)} KB）`)
}

render('assets/icon.svg', 'resources/icon.png', 1024)
// 托盘图标由 internal/window/tray.go 嵌入；彩色的用于 Windows，去掉四周的留白。
render('assets/tray.svg', 'internal/window/tray-template.png', 32)
render('assets/icon.svg', 'internal/window/tray-color.png', 32, svg => svg.replace('viewBox="0 0 1024 1024"', 'viewBox="92 92 840 840"'))
