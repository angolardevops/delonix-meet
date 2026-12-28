import { useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import type { DubTrack } from '../signaling'
import type { DubAudio } from './AudioSink'
import { deveBaixarOriginal, linguaOuvida } from './dobragem'
import type { RoomCore } from './useRoomCore'

/**
 * A dobragem ao vivo, vista deste dispositivo (ADR-0030).
 *
 * Duas coisas distintas, e a distinção importa:
 *
 * - **que línguas a sala tem ligadas** — decisão do ANFITRIÃO, porque gasta
 *   inferência da organização (uma cadeia ASR→LLM→TTS por língua);
 * - **qual delas este dispositivo ouve** — decisão de quem ouve, que não gasta
 *   nada e por isso não pede permissão a ninguém.
 *
 * A escolha de ouvir guarda-se localmente: voltar a uma sala não deve obrigar
 * a escolher outra vez. A das línguas activas NÃO se guarda — é da sala, e
 * chega do servidor.
 */
export function useDobragem(core: RoomCore) {
  const { t } = useTranslation()
  const { signal, setStatus, dubStream } = core
  const [tracks, setTracks] = useState<DubTrack[]>([])
  const [disponiveis, setDisponiveis] = useState<string[]>([])
  const [erro, setErro] = useState<string | null>(null)
  const [escolhida, setEscolhida] = useState(() => localStorage.getItem('dx_dub_lang') ?? '')
  /** peerId → a língua em que falou por último. */
  const [faladas, setFaladas] = useState<Record<string, string>>({})
  const escolhidaRef = useRef(escolhida)
  escolhidaRef.current = escolhida
  const haviaRef = useRef(false)
  /** O servidor já sabe da escolha NESTA ligação? A escolha vive no lugar, que nasce de novo a cada entrada. */
  const pedidaRef = useRef(false)

  useEffect(() => {
    const offs = [
      signal.on('joined', () => {
        pedidaRef.current = false
        // Uma instalação sem dobragem não envia nada: o que se sabia de uma
        // ligação anterior não pode sobreviver a esta.
        setTracks([])
        setDisponiveis([])
        setErro(null)
        haviaRef.current = false
      }),
      signal.on('dub-languages', (m) => {
        setTracks(m.tracks)
        setDisponiveis(m.available)
        setErro(m.error ?? null)
        // Quem está na sala tem de saber que a sua fala passa a ser transcrita
        // e dita por uma voz sintética.
        if (m.tracks.length > 0 && !haviaRef.current) setStatus(t('room.dobragem.ligadaNaSala'))
        haviaRef.current = m.tracks.length > 0
        if (!pedidaRef.current && linguaOuvida(escolhidaRef.current, m.tracks)) {
          pedidaRef.current = true
          signal.send({ type: 'dub-listen', lang: escolhidaRef.current })
        }
      }),
      signal.on('transcript', (m) => {
        const lang = m.lang
        if (lang) setFaladas((f) => (f[m.from] === lang ? f : { ...f, [m.from]: lang }))
      }),
    ]
    return () => offs.forEach((off) => off())
    // Só `signal`: o `t` muda com a língua da interface, e reregistar podia
    // perder uma mensagem no intervalo.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [signal])

  function setOuvir(lang: string) {
    setEscolhida(lang)
    if (lang) localStorage.setItem('dx_dub_lang', lang)
    else localStorage.removeItem('dx_dub_lang')
    pedidaRef.current = true
    signal.send({ type: 'dub-listen', lang: lang || null })
  }

  /** Só o anfitrião: liga ou desliga uma língua NA SALA. */
  function setLingua(lang: string, on: boolean) {
    setErro(null)
    signal.send({ type: 'dub-language', lang, on })
  }

  const ouvir = linguaOuvida(escolhida, tracks)
  const track = tracks.find((x) => x.lang === ouvir)
  const stream = ouvir && dubStream?.lang === ouvir ? dubStream.stream : null
  const baixar = useCallback(
    (peerId: string) => deveBaixarOriginal(track, stream !== null, faladas[peerId]),
    [track, stream, faladas],
  )
  const audio: DubAudio | null = ouvir ? { stream, baixar } : null

  return { tracks, disponiveis, ouvir, track, setOuvir, setLingua, erro, audio }
}

export type Dobragem = ReturnType<typeof useDobragem>
