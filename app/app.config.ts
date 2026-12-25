// 应用基础信息的唯一来源：mygo.config.ts 用它打包应用，vite.config.ts 把它写入
// index.html，页面也可直接导入。Go 侧通过 mygo.App.Name() 与 Version() 读取
// name 和 version，由 `mygo dev` 与 `mygo build` 在编译时注入。
export const appConfig = {
  /** 用户看到的名称：窗口、菜单、可执行文件与安装包。 */
  name: 'GitSync',
  /** 应用唯一的反向域名标识，系统据此区分偏好设置与权限。 */
  identifier: 'art.taoya.gitsync',
  /** 应用版本，自动更新时用于比较；流水线把最后一位换成构建号。 */
  version: '0.2.0',
  /** 应用的一句话描述。 */
  description: '查看和控制 gitsync 的同步目录',
  /** 应用的版权声明。 */
  copyright: '',
} as const

export type AppConfig = typeof appConfig
