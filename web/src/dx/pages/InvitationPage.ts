/**
 * Aceitar um convite de organização por link (ADR-0008 §11), em dxjs. O token é
 * a credencial — de uso único, com expiração — e o servidor decide tudo; esta
 * página só o entrega.
 */
import { signal } from '@dxjs/core'
import { html } from '@dxjs/dom'
import { component } from '@dxjs/component'
import { apiErrorMessage } from '../../api'
import { t } from '../i18n'
import { alert, button, card } from '../kit'

export interface InvitationPageProps {
  accept: () => Promise<unknown>
  onAccepted: () => void
}

export const InvitationPage = component<InvitationPageProps>(({ accept, onAccepted }) => {
  const busy = signal(false)
  const error = signal('')

  async function submit() {
    busy.set(true)
    error.set('')
    try {
      await accept()
      onAccepted()
    } catch (e) {
      error.set(apiErrorMessage(e, t('org.convite.erroAceitar')))
      busy.set(false)
    }
  }

  return card(
    null,
    html`<div class="org-form">
      <h1>${() => t('org.convite.titulo')}</h1>
      <p class="dx-muted">${() => t('rbac.conviteExplica')}</p>
      ${() => (error() ? alert('danger', error) : null)}
      ${button({ label: () => t('rbac.conviteAceitar'), main: true, busy, onClick: () => void submit() })}
    </div>`,
    'pub-cartao',
  )
})
