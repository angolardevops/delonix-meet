/**
 * O kit em dxjs: as MESMAS classes do `ui/kit.tsx`, por isso o mesmo aspecto e
 * as mesmas folhas. Cresce uma peça de cada vez, quando uma página migrada
 * precisa dela.
 *
 * Não se usa o `@dxjs/ui` aqui: a folha dele e a nossa dão o mesmo nome
 * (`.dx-btn`, `.dx-card`, `.dx-badge`…) a peças diferentes, e as duas na mesma
 * página estragam-se uma à outra.
 */
import { html, type TemplateResult } from '@dxjs/dom'
import { iconPath, type IconName } from '../ui/icons'
import type { BadgeTone } from '../ui/kit'

type Read<T> = T | (() => T)
export type View = TemplateResult | string | null
const read = <T>(v: Read<T>): T => (typeof v === 'function' ? (v as () => T)() : v)

export function icon(name: IconName): TemplateResult {
  return html`<svg class="dx-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d=${iconPath(name)}></path></svg>`
}

export function statusBadge(tone: BadgeTone, label: Read<string>): TemplateResult {
  return html`<span class=${`dx-badge dx-badge--${tone}`}><span class="dx-badge__dot" aria-hidden="true"></span>${() => read(label)}</span>`
}

export function card(title: Read<string>, body: Read<View>, className = ''): TemplateResult {
  return html`<section class=${`dx-card ${className}`.trim()}>
    <header class="dx-card__head"><h2 class="dx-card__title">${() => read(title)}</h2></header>
    <div class="dx-card__body">${() => read(body)}</div>
  </section>`
}

export function button(o: { label: Read<string>; icon?: IconName; busy?: Read<boolean>; onClick: () => void }): TemplateResult {
  const busy = () => read(o.busy ?? false)
  return html`<button
    type="button"
    class="dx-btn dx-btn--secondary dx-btn--sm"
    ?disabled=${busy}
    aria-busy=${() => (busy() ? 'true' : null)}
    @click=${o.onClick}
  >${() => (busy() ? html`<span class="dx-spinner" aria-hidden="true"></span>` : o.icon ? icon(o.icon) : null)}${() => read(o.label)}</button>`
}

export function skeleton(): TemplateResult {
  return html`<div class="dx-skeleton dx-skeleton--line" aria-hidden="true"></div>`
}
