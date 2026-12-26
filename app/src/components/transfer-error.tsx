import { toastManager } from '@/components/ui/toast'
import { errorText } from '@/stores/gitsync'

export function reportError(title: string) {
  return (err: unknown) => toastManager.add({
    type: 'error',
    title,
    description: <span className="whitespace-pre-line">{errorText(err)}</span>,
  })
}
