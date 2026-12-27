/**
 * Ver uma emissão ao vivo, em dxjs. Pergunta ao servidor em que ponto está
 * (`GET /api/live/{slug}`) e, no ar, toca a playlist HLS.
 */
import { computed, onCleanup, signal, untrack } from '@dxjs/core'
import { html } from '@dxjs/dom'
import { component } from '@dxjs/component'
import { ApiError, type WatchLivePage } from '../../api'
import { playHls } from '../hlsPlayer'
import { t } from '../i18n'
import { button, icon, skeleton, statusBadge, type View } from '../kit'

export interface LivePageProps {
  load: (signal: AbortSignal) => Promise<WatchLivePage>
  onSignIn: () => void
  pollSeconds: number
}

/** O que se sabe da página. `offline`: ainda não houve uma resposta boa. */
type Phase = 'loading' | 'missing' | 'signIn' | 'offline' | WatchLivePage['state']

/** O espectador vê com alguns segundos de atraso: o fim chega-lhe depois. */
const FINISH_MS = 30_000
const RETRY_MS = 2_000

/** A emissão a que uma playlist pertence. O resto do endereço é a autorização,
 *  que muda a cada resposta — e não é razão para recomeçar o vídeo. */
const runOf = (url: string) => url.split('/').at(-2)

export const LivePage = component<LivePageProps>(({ load, onSignIn, pollSeconds }) => {
  const phase = signal<Phase>('loading')
  const title = signal('')
  /** O que está a tocar. Um objecto novo é um leitor novo. */
  const source = signal<{ url: string } | null>(null)
  const muted = signal(true)
  const abort = new AbortController()
  let timer: ReturnType<typeof setTimeout> | undefined
  let finish: ReturnType<typeof setTimeout> | undefined
  let reload = false

  const stopPlaying = () => source.set(null)

  function accept(info: WatchLivePage) {
    title.set(info.title)
    document.title = info.title
    phase.set(info.state)
    const url = info.playlist_url
    if (url) {
      clearTimeout(finish)
      finish = undefined
      const now = source()
      if (reload || !now || runOf(now.url) !== runOf(url)) source.set({ url })
      reload = false
    } else if (source() && finish === undefined) {
      finish = setTimeout(stopPlaying, FINISH_MS)
    }
  }

  async function poll() {
    clearTimeout(timer)
    try {
      const info = await load(abort.signal)
      if (abort.signal.aborted) return
      untrack(() => accept(info))
    } catch (e) {
      if (abort.signal.aborted) return
      const status = e instanceof ApiError ? e.status : 0
      if (status === 401 || status === 404) {
        // Resposta definitiva: não se insiste, e deixa de se tocar.
        stopPlaying()
        phase.set(status === 401 ? 'signIn' : 'missing')
        return
      }
      if (untrack(phase) === 'loading') phase.set('offline')
    }
    timer = setTimeout(poll, pollSeconds * 1000)
  }
  void poll()
  onCleanup(() => {
    abort.abort()
    clearTimeout(timer)
    clearTimeout(finish)
  })

  /** O leitor falhou: volta-se a perguntar antes de tentar outra vez. */
  function onFail() {
    if (finish !== undefined) return stopPlaying()
    reload = true
    clearTimeout(timer)
    timer = setTimeout(poll, RETRY_MS)
  }

  function player(url: string): View {
    let video: HTMLVideoElement | undefined
    const attach = (el: HTMLVideoElement) => {
      video = el
      el.muted = untrack(muted)
      onCleanup(playHls(el, url, onFail))
    }
    return html`<div class="pub-live__palco">
      <video
        class="pub-live__video"
        controls
        playsinline
        aria-label=${() => title()}
        ref=${attach}
        @volumechange=${() => video && muted.set(video.muted || video.volume === 0)}
        @ended=${stopPlaying}
      ></video>
      ${() =>
        muted()
          ? html`<div class="pub-live__som">${button({
              label: () => t('publico.live.ligarSom'),
              icon: 'volume',
              onClick: () => {
                if (!video) return
                video.muted = false
                if (video.volume === 0) video.volume = 1
              },
            })}</div>`
          : null}
    </div>`
  }

  const text = (key: string, more: View = null) =>
    html`<div class="pub-live__aviso">
      ${icon('live')}
      <p><strong>${() => t(`publico.live.${key}`)}</strong></p>
      <p class="dx-muted">${() => t(`publico.live.${key}Nota`)}</p>
      ${more}
    </div>`

  const notice = (): View => {
    switch (phase()) {
      case 'loading':
        return html`<div class="pub-live__aviso">${skeleton()}</div>`
      case 'missing':
        return text('inexistente')
      case 'signIn':
        return text('soMembros', html`${button({ label: () => t('publico.live.entrar'), onClick: onSignIn })}`)
      case 'offline':
        return text('semResposta')
      case 'ended':
        return text('terminou')
      default:
        return text('aEspera')
    }
  }

  const playing = computed(() => source())
  const live = computed(() => phase() === 'live')

  return html`
    <section class="pub-live">
      <div class="pub-live__topo" aria-live="polite">
        <h1>${() => title() || t('publico.live.titulo')}</h1>
        ${() => (live() ? statusBadge('live', () => t('publico.live.aoVivo')) : null)}
      </div>
      ${() => {
        const s = playing()
        return s ? player(s.url) : notice()
      }}
    </section>
  `
})
