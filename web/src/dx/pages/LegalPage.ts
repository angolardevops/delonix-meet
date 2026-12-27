/**
 * Termos de utilização e política de privacidade, em dxjs. Texto honesto para
 * uma instância auto-alojada: quem a opera é o responsável pelo tratamento.
 *
 * O índice usa botões e não âncoras `#…`: a app encaminha pelo hash, e uma
 * âncora mudava de página em vez de descer até à secção.
 */
import { html } from '@dxjs/dom'
import { component } from '@dxjs/component'
import { t } from '../i18n'
import { button, card } from '../kit'

const SECTIONS = [
  { id: 'termos', paragraphs: 5 },
  { id: 'privacidade', paragraphs: 6 },
]

export const LegalPage = component<{ app: string }>(({ app }) => {
  const title = (id: string) => () => t(`publico.legal.${id}Titulo`)
  const goTo = (id: string) => document.getElementById(`legal-${id}`)?.scrollIntoView({ behavior: 'smooth', block: 'start' })

  return html`
    <header class="pub-cabecalho">
      <h1>${() => t('publico.legal.titulo')}</h1>
      <p class="dx-muted">${() => t('publico.legal.actualizado')}</p>
    </header>

    <nav class="pub-indice" aria-label=${() => t('publico.legal.indice')}>
      ${SECTIONS.map((s) => button({ label: title(s.id), onClick: () => goTo(s.id) }))}
    </nav>

    ${SECTIONS.map(
      (s) => html`<section id=${`legal-${s.id}`} class="pub-legal" tabindex="-1">
        ${card(
          title(s.id),
          html`<div class="pub-prosa">
            ${Array.from({ length: s.paragraphs }, (_, i) => html`<p>${() => t(`publico.legal.${s.id}${i + 1}`, { app })}</p>`)}
          </div>`,
          'pub-cartao',
        )}
      </section>`,
    )}
  `
})
