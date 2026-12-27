/**
 * Gravação partilhada por link público, em dxjs — sem sessão: o token é a
 * credencial. O servidor responde 404 para um link inexistente OU expirado (não
 * distingue, e o ecrã também não) e 401 quando falta a palavra-passe ou está errada.
 */
import { signal } from '@dxjs/core'
import { html } from '@dxjs/dom'
import { component } from '@dxjs/component'
import type { PublicShareInfo } from '../../api'
import { megabytes } from '../../pages/auth/logica'
import { language, t } from '../i18n'
import { alert, button, card, empty, icon, passwordField, type View } from '../kit'

export interface SharedRecordingPageProps {
  load: (password?: string) => Promise<PublicShareInfo>
}

type Phase = { k: 'loading' | 'locked' | 'missing' | 'failed' } | { k: 'ready'; info: PublicShareInfo }

export const SharedRecordingPage = component<SharedRecordingPageProps>(({ load }) => {
  const phase = signal<Phase>({ k: 'loading' })
  const password = signal('')
  const wrong = signal(false)
  const busy = signal(false)

  async function open(pw?: string) {
    try {
      phase.set({ k: 'ready', info: await load(pw) })
    } catch (e) {
      const status = (e as { status?: number } | null)?.status
      if (status === 401) {
        wrong.set(!!pw)
        // O formulário já no ecrã fica: refazê-lo apagava o que se escreveu.
        if (phase().k !== 'locked') phase.set({ k: 'locked' })
      } else phase.set({ k: status === 404 ? 'missing' : 'failed' })
    }
  }
  void open()

  async function submit(e: Event) {
    e.preventDefault()
    busy.set(true)
    await open(password())
    busy.set(false)
  }

  const locked = () =>
    html`<form class="pub-partilha-senha" @submit=${submit}>
      <div class="pub-partilha__icone">${icon('lock')}</div>
      <h1>${() => t('publico.partilha.protegida')}</h1>
      <p class="dx-muted">${() => t('publico.partilha.pedePalavraPasse')}</p>
      ${passwordField({
        id: 'share-password',
        label: () => t('publico.partilha.palavraPasse'),
        autocomplete: 'off',
        invalid: wrong,
        focus: true,
        onInput: password.set,
      })}
      ${() => (wrong() ? alert('danger', () => t('publico.partilha.errada')) : null)}
      ${button({ label: () => t('publico.partilha.aceder'), main: true, busy, disabled: () => !password() })}
    </form>`

  // O MESMO caminho serve o leitor e o download, e é o servidor que o dá: num
  // link com palavra-passe já traz um passe de leitura de uma hora. A
  // palavra-passe nunca vai num URL.
  const ready = (info: PublicShareInfo) =>
    html`<div class="pub-partilha">
      <div class="pub-partilha__icone">${icon('film')}</div>
      <div class="dx-eyebrow">${() => t('publico.partilha.gravacao')}</div>
      <h1 class="pub-partilha__nome">${info.filename.replace(/\.(webm|mp4|mkv)$/i, '')}</h1>
      <video
        class="pub-partilha__video"
        controls
        playsinline
        preload="metadata"
        src=${info.download_url}
        aria-label=${() => t('publico.partilha.gravacao')}
      ></video>
      <dl class="dx-kv">
        <dt>${() => t('publico.partilha.criada')}</dt>
        <dd class="dx-num">${() => new Date(info.created_at).toLocaleString(language())}</dd>
        <dt>${() => t('publico.partilha.tamanho')}</dt>
        <dd class="dx-num">${() => t('publico.partilha.tamanhoMb', { mb: megabytes(info.size_bytes) })}</dd>
      </dl>
      <a class="dx-btn dx-btn--primary dx-btn--lg dx-btn--block" href=${info.download_url} download=${info.filename}>${icon('download')}${() => t('publico.partilha.descarregar')}</a>
    </div>`

  const unavailable = (key: string) =>
    empty({
      icon: 'film',
      title: () => t('publico.partilha.indisponivel'),
      text: () => t(key),
      action: html`<a href="#/" class="dx-btn dx-btn--secondary">${() => t('publico.partilha.irInicio')}</a>`,
    })

  return html`${(): View => {
    const p = phase()
    switch (p.k) {
      case 'loading':
        return html`<div class="pub-espera" role="status">
          <span class="dx-spinner" aria-hidden="true"></span>
          <span>${() => t('publico.partilha.aVerificar')}</span>
        </div>`
      case 'locked':
        return card(null, locked(), 'pub-cartao')
      case 'ready':
        return card(null, ready(p.info), 'pub-cartao')
      default:
        return card(null, unavailable(p.k === 'missing' ? 'publico.partilha.invalido' : 'publico.partilha.erro'), 'pub-cartao')
    }
  }}`
})
