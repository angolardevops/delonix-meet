/**
 * Provar o endereço de email a partir do link do email, em dxjs.
 *
 * Pede um clique, de propósito, em vez de consumir o token ao abrir: há leitores
 * de correio que abrem os links para os examinar, e gastavam-no antes da pessoa.
 */
import { signal } from '@dxjs/core'
import { html } from '@dxjs/dom'
import { component } from '@dxjs/component'
import { ApiError, apiErrorCode } from '../../api'
import { t } from '../i18n'
import { alert, button, card } from '../kit'

export interface VerifyEmailPageProps {
  verify: () => Promise<{ email: string }>
  onContinue: () => void
}

/** O código do servidor → a frase que a pessoa lê. */
function errorKey(e: unknown): string {
  switch (apiErrorCode(e)) {
    case 'email_verification.expired':
      return 'auth.emailProva.erroExpirado'
    case 'email_verification.email_changed':
      return 'auth.emailProva.erroMudou'
    case 'email_verification.not_found':
      return 'auth.emailProva.erroInvalido'
    default:
      return e instanceof ApiError && e.status === 429 ? 'auth.emailProva.erroMuitos' : 'ui.erroGenerico'
  }
}

export const VerifyEmailPage = component<VerifyEmailPageProps>(({ verify, onContinue }) => {
  const busy = signal(false)
  const error = signal('')
  const email = signal('')

  async function confirm() {
    busy.set(true)
    try {
      email.set((await verify()).email)
    } catch (e) {
      error.set(errorKey(e))
    } finally {
      busy.set(false)
    }
  }

  const ask = () =>
    html`<p class="dx-muted">${() => t('auth.emailProva.paginaExplica')}</p>
      ${() => (error() ? alert('danger', () => t(error())) : null)}
      ${button({ label: () => t('auth.emailProva.confirmar'), main: true, busy, onClick: () => void confirm() })}`

  const done = () =>
    html`${alert('success', () => t('auth.emailProva.feito', { email: email() }))}
      ${button({ label: () => t('auth.emailProva.continuar'), main: true, onClick: onContinue })}`

  return card(
    null,
    html`<div class="org-form">
      <h1>${() => t('auth.emailProva.paginaTitulo')}</h1>
      ${() => (email() ? done() : ask())}
    </div>`,
    'pub-cartao',
  )
})
