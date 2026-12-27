/**
 * O kit em dxjs: as MESMAS classes do `ui/kit.tsx`, por isso o mesmo aspecto e
 * as mesmas folhas. Cresce uma peça de cada vez, quando uma página migrada
 * precisa dela.
 *
 * Não se usa o `@dxjs/ui` aqui: a folha dele e a nossa dão o mesmo nome
 * (`.dx-btn`, `.dx-card`, `.dx-badge`…) a peças diferentes, e as duas na mesma
 * página estragam-se uma à outra.
 */
import { signal } from '@dxjs/core'
import { html, type TemplateResult } from '@dxjs/dom'
import { iconPath, type IconName } from '../ui/icons'
import type { BadgeTone } from '../ui/kit'
import { t } from './i18n'

type Read<T> = T | (() => T)
export type View = TemplateResult | string | null
const read = <T>(v: Read<T>): T => (typeof v === 'function' ? (v as () => T)() : v)

export function icon(name: IconName): TemplateResult {
  return html`<svg class="dx-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d=${iconPath(name)}></path></svg>`
}

export function statusBadge(tone: BadgeTone, label: Read<string>): TemplateResult {
  return html`<span class=${`dx-badge dx-badge--${tone}`}><span class="dx-badge__dot" aria-hidden="true"></span>${() => read(label)}</span>`
}

/** `title` nulo: cartão sem cabeçalho. */
export function card(title: Read<View> | null, body: Read<View>, className = ''): TemplateResult {
  return html`<section class=${`dx-card ${className}`.trim()}>
    ${title === null ? null : html`<header class="dx-card__head"><h2 class="dx-card__title">${() => read(title)}</h2></header>`}
    <div class="dx-card__body">${() => read(body)}</div>
  </section>`
}

/** Sem `onClick`, o botão submete o formulário onde está. */
export function button(o: {
  label: Read<string>
  icon?: IconName
  busy?: Read<boolean>
  disabled?: Read<boolean>
  main?: boolean
  onClick?: () => void
}): TemplateResult {
  const busy = () => read(o.busy ?? false)
  return html`<button
    type=${o.onClick ? 'button' : 'submit'}
    class=${o.main ? 'dx-btn dx-btn--primary dx-btn--lg dx-btn--block' : 'dx-btn dx-btn--secondary dx-btn--sm'}
    ?disabled=${() => busy() || read(o.disabled ?? false)}
    aria-busy=${() => (busy() ? 'true' : null)}
    @click=${o.onClick}
  >${() => (busy() ? html`<span class="dx-spinner" aria-hidden="true"></span>` : o.icon ? icon(o.icon) : null)}${() => read(o.label)}</button>`
}

export function alert(tone: 'danger' | 'success', text: Read<string>): TemplateResult {
  return html`<div class=${`dx-alert dx-alert--${tone}`} role=${tone === 'danger' ? 'alert' : 'status'}>
    ${icon(tone === 'success' ? 'check' : 'alert')}
    <div>${() => read(text)}</div>
  </div>`
}

export function empty(o: { icon: IconName; title: Read<string>; text: Read<string>; action?: View }): TemplateResult {
  return html`<div class="dx-empty">
    ${icon(o.icon)}
    <div class="dx-empty__title">${() => read(o.title)}</div>
    <div class="dx-empty__text">${() => read(o.text)}</div>
    ${o.action ?? null}
  </div>`
}

/** Campo de palavra-passe com etiqueta e o botão de a mostrar. */
export function passwordField(o: {
  id: string
  label: Read<string>
  hint?: Read<string>
  autocomplete: string
  minLength?: number
  invalid?: Read<boolean>
  focus?: boolean
  onInput: (value: string) => void
}): TemplateResult {
  const visible = signal(false)
  const label = () => t(visible() ? 'auth.entrar.esconder' : 'auth.entrar.mostrar')
  // O `ref` corre antes de o nó entrar na página, e aí ainda não recebe foco.
  const focus = (el: HTMLInputElement) => o.focus && queueMicrotask(() => el.focus())
  return html`<div class="dx-field">
    <label class="dx-field__label" for=${o.id}><span>${() => read(o.label)}</span></label>
    <div class="auth-pass">
      <input
        id=${o.id}
        class="dx-input dx-input--lg"
        type=${() => (visible() ? 'text' : 'password')}
        autocomplete=${o.autocomplete}
        required
        minlength=${o.minLength ?? null}
        aria-invalid=${() => (read(o.invalid ?? false) ? 'true' : null)}
        ref=${focus}
        @input=${(e: Event) => o.onInput((e.target as HTMLInputElement).value)}
      />
      <button
        type="button"
        class="dx-iconbtn dx-iconbtn--bare"
        aria-label=${label}
        title=${label}
        aria-pressed=${() => String(visible())}
        @click=${() => visible.set(!visible())}
      >${() => icon(visible() ? 'eyeOff' : 'eye')}</button>
    </div>
    ${o.hint ? html`<span class="dx-field__hint">${() => read(o.hint!)}</span>` : null}
  </div>`
}

export function skeleton(): TemplateResult {
  return html`<div class="dx-skeleton dx-skeleton--line" aria-hidden="true"></div>`
}
