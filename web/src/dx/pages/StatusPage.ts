/**
 * Estado do serviço, em dxjs — a primeira página migrada. Lê `GET /api/status`
 * e actualiza-se sozinha.
 *
 * Só há três componentes porque o servidor só mede três. Uma lista maior seria
 * inventada.
 */
import { computed, signal } from '@dxjs/core'
import { html } from '@dxjs/dom'
import { component, onCleanup } from '@dxjs/component'
import { resource } from '@dxjs/transport'
import { intlLocale } from '../../i18n'
import { partesUptime, saudeGlobal, type EstadoServico, type Saude } from '../../pages/auth/logica'
import type { BadgeTone } from '../../ui/kit'
import { language, t } from '../i18n'
import { button, card, skeleton, statusBadge } from '../kit'

interface Reading {
  info: EstadoServico
  at: Date
}

const TONE: Record<Saude, BadgeTone> = { operacional: 'success', degradado: 'warning', indisponivel: 'record' }

function up(v: boolean | undefined) {
  if (v === undefined) return statusBadge('neutral', () => t('publico.estado.desconhecido'))
  return v
    ? statusBadge('success', () => t('publico.estado.ok'))
    : statusBadge('record', () => t('publico.estado.emBaixo'))
}

function uptime(s: number): string {
  const p = partesUptime(s)
  if (p.d > 0) return t('publico.estado.uptimeDias', p)
  if (p.h > 0) return t('publico.estado.uptimeHoras', p)
  return t('publico.estado.uptimeMin', p)
}

export interface StatusPageProps {
  load: (signal: AbortSignal) => Promise<EstadoServico>
  intervalSeconds: number
}

export const StatusPage = component<StatusPageProps>(({ load, intervalSeconds }) => {
  // O último pedido que ACABOU falhou? O `error` do resource limpa-se ao
  // recomeçar, e sem isto a falha piscava a cada actualização automática.
  const failed = signal(false)
  const reading = resource<Reading>(async (abort) => {
    try {
      const info = await load(abort)
      failed.set(false)
      return { info, at: new Date() }
    } catch (e) {
      if (!abort.aborted) failed.set(true)
      throw e
    }
  })
  const timer = setInterval(() => reading.refetch(), intervalSeconds * 1000)
  onCleanup(() => clearInterval(timer))

  const first = computed(() => !reading() && !failed())
  const busy = computed(() => reading.loading() && (!reading() || failed()))
  // Em falha, o estado é o do pedido que falhou, não o da última leitura boa.
  const info = computed(() => (failed() ? null : (reading()?.info ?? null)))
  const health = computed<Saude>(() => saudeGlobal(info()))
  const api = computed(() => (failed() ? false : info()?.api))
  const db = computed(() => info()?.db)

  return html`
    <header class="pub-cabecalho">
      <h1>${() => t('publico.estado.titulo')}</h1>
      <p class="dx-muted">${() => t('publico.estado.actualiza', { s: intervalSeconds })}</p>
    </header>

    <section class=${() => `pub-saude pub-saude--${first() ? 'aVerificar' : health()}`} aria-live="polite">
      ${() =>
        first()
          ? statusBadge('neutral', () => t('publico.estado.aVerificar'))
          : statusBadge(TONE[health()], () => t(`publico.estado.${health()}`))}
      ${() => (failed() ? html`<p class="dx-muted">${() => t('publico.estado.semResposta')}</p>` : null)}
      ${button({ label: () => t('publico.estado.actualizar'), icon: 'refresh', busy, onClick: () => reading.refetch() })}
    </section>

    ${card(
      () => t('publico.estado.componentes'),
      () =>
        first()
          ? html`<div class="pub-esqueleto">${skeleton()}${skeleton()}${skeleton()}</div>`
          : html`<ul class="pub-componentes">
              <li><span>${() => t('publico.estado.api')}</span>${() => up(api())}</li>
              <li><span>${() => t('publico.estado.bd')}</span>${() => up(db())}</li>
              <li><span>${() => t('publico.estado.web')}</span>${up(true)}</li>
            </ul>`,
      'pub-cartao',
    )}

    ${() => {
      const last = reading()
      return last
        ? card(
            () => t('publico.estado.detalhes'),
            html`<dl class="dx-kv">
              <dt>${() => t('publico.estado.uptime')}</dt>
              <dd class="dx-num">${() => uptime(last.info.uptime_secs)}</dd>
              <dt>${() => t('publico.estado.versao')}</dt>
              <dd class="dx-num">${last.info.version}</dd>
              <dt>${() => t('publico.estado.verificado')}</dt>
              <dd class="dx-num">${() => last.at.toLocaleTimeString(intlLocale(language()))}</dd>
            </dl>`,
            'pub-cartao',
          )
        : null
    }}
  `
})
