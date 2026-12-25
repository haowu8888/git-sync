// 日期时间工具：统一使用 dayjs 与中文语言包。
import dayjs from 'dayjs'
import 'dayjs/locale/zh-cn'
import relativeTime from 'dayjs/plugin/relativeTime'

dayjs.extend(relativeTime)
dayjs.locale('zh-cn')

export { dayjs }

/** 相对现在的中文描述，如“3 小时前”“1 天前”。 */
export function fromNow(date: dayjs.ConfigType) {
  return dayjs(date).fromNow()
}
