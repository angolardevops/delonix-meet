/** Bloco de código com cópia — a área de transferência pode ser recusada, e aí não se finge que copiou. */
import { onCleanup, signal } from '@dxjs/core'
import { html, type TemplateResult } from '@dxjs/dom'
import { t } from './i18n'
import { icon } from './kit'

export function codeBlock(code: string, label?: () => string): TemplateResult {
  const copied = signal(false)
  let timer: ReturnType<typeof setTimeout> | undefined
  onCleanup(() => clearTimeout(timer))

  async function copy() {
    clearTimeout(timer)
    try {
      await navigator.clipboard.writeText(code)
      copied.set(true)
      timer = setTimeout(() => copied.set(false), 1500)
    } catch {
      copied.set(false)
    }
  }

  return html`<div class="pub-codigo">
    ${label ? html`<div class="pub-codigo__rotulo dx-eyebrow">${label}</div>` : null}
    <pre tabindex="0"><code>${code}</code></pre>
    <button
      type="button"
      class="pub-codigo__copiar"
      aria-label=${() => t('publico.api.copiar')}
      title=${() => t('publico.api.copiar')}
      @click=${copy}
    >${() => icon(copied() ? 'check' : 'copy')}<span aria-live="polite" class=${() => (copied() ? null : 'dx-sr-only')}>${() => (copied() ? t('ui.copiado') : '')}</span></button>
  </div>`
}
