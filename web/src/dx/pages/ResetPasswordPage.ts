/**
 * Escolher a palavra-passe nova a partir do link do email (E3), em dxjs.
 *
 * Serve também o token que um administrador entrega à mão (o mesmo `accept`):
 * a página não sabe, nem precisa de saber, de que canal veio o link.
 */
import { signal } from '@dxjs/core'
import { html } from '@dxjs/dom'
import { component } from '@dxjs/component'
import { ApiError, apiErrorCode } from '../../api'
import { t } from '../i18n'
import { alert, button, card, passwordField } from '../kit'

export interface ResetPasswordPageProps {
  reset: (password: string) => Promise<unknown>
  onSignIn: () => void
}

function errorKey(e: unknown): string {
  switch (apiErrorCode(e)) {
    case 'password_reset.expired':
      return 'auth.reposicao.erroExpirado'
    case 'password_reset.not_found':
      return 'auth.reposicao.erroInvalido'
    case 'account.managed_by_odoo':
      return 'auth.reposicao.erroOdoo'
    default:
      if (e instanceof ApiError && e.status === 400) return 'auth.reposicao.erroPolitica'
      if (e instanceof ApiError && e.status === 429) return 'auth.reposicao.erroMuitos'
      return 'ui.erroGenerico'
  }
}

export const ResetPasswordPage = component<ResetPasswordPageProps>(({ reset, onSignIn }) => {
  let password = ''
  let repeated = ''
  const busy = signal(false)
  const done = signal(false)
  const error = signal('')

  async function submit(e: Event) {
    e.preventDefault()
    if (password !== repeated) return error.set('auth.reposicao.naoCoincidem')
    busy.set(true)
    error.set('')
    try {
      await reset(password)
      done.set(true)
    } catch (err) {
      error.set(errorKey(err))
    } finally {
      busy.set(false)
    }
  }

  const form = () =>
    html`<form class="org-form" @submit=${submit}>
      ${passwordField({
        id: 'repor-nova',
        label: () => t('auth.reposicao.nova'),
        hint: () => t('auth.registo.dicaPalavraPasse'),
        autocomplete: 'new-password',
        minLength: 8,
        onInput: (v) => (password = v),
      })}
      ${passwordField({
        id: 'repor-confirmar',
        label: () => t('auth.reposicao.confirmar'),
        autocomplete: 'new-password',
        onInput: (v) => (repeated = v),
      })}
      ${() => (error() ? alert('danger', () => t(error())) : null)}
      ${button({ label: () => t('auth.reposicao.guardar'), main: true, busy })}
    </form>`

  const finished = () =>
    html`${alert('success', () => t('auth.reposicao.feito'))}
      ${button({ label: () => t('auth.reposicao.entrar'), main: true, onClick: onSignIn })}`

  return card(
    null,
    html`<div class="org-form">
      <h1>${() => t('auth.reposicao.novaTitulo')}</h1>
      ${() => (done() ? finished() : form())}
    </div>`,
    'pub-cartao',
  )
})
