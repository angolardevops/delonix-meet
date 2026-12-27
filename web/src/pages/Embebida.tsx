/** A sala dentro da página de outro produto (`/embed`, ADR-0033). */
import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { aPonte, type Pedido } from '../embebida'
import { PresencaAusente } from '../components/PresenceProvider'
import { LANGS, setLanguage, type Lang } from '../i18n'
import { Empty, Spinner } from '../ui/kit'
import EsperaDaSala from './EsperaDaSala'
import Room from './Room'

type Ecra = { s: 'espera' } | { s: 'sala'; p: Pedido } | { s: 'saiu' } | { s: 'sem-acesso' }

export default function Embebida() {
  const { t } = useTranslation()
  const [ecra, setEcra] = useState<Ecra>({ s: 'espera' })
  const actual = useRef<string | null>(null)
  const ponte = aPonte()

  useEffect(() => {
    if (!ponte) return
    ponte.aoEntrar = (p) => {
      if (actual.current === p.code) return
      const lang = LANGS.find((l) => l === p.lang || l.split('-')[0] === p.lang?.split('-')[0]) as Lang | undefined
      void (lang ? setLanguage(lang, false) : Promise.resolve()).finally(() => {
        // Atender é entrar: o mesmo sinal com que a sala reentra depois de uma quebra.
        if (p.direct) sessionStorage.setItem(`dx_rejoin_${p.code}`, String(Date.now()))
        actual.current = p.code
        setEcra({ s: 'sala', p })
      })
    }
    ponte.aoPerder = () => {
      ponte.saiu(actual.current ?? '', 'refused')
      actual.current = null
      setEcra({ s: 'sem-acesso' })
    }
    ponte.pronta()
  }, [ponte])

  if (ecra.s === 'espera')
    return (
      <div className="wait-screen" role="status">
        <Spinner />
      </div>
    )
  if (ecra.s !== 'sala') return <Empty icon="video" title={t(ecra.s === 'saiu' ? 'room.embebida.saiu' : 'room.embebida.semAcesso')} />

  const { code, voice } = ecra.p
  return (
    // O bilhete vale para a sala, não para a conta: sem presença, quem chama é a página à volta.
    <PresencaAusente>
      <EsperaDaSala key={code} code={code}>
        <Room
          key={code}
          code={code}
          voiceOnly={voice}
          onLeave={() => {
            ponte?.saiu(code, 'left')
            actual.current = null
            setEcra({ s: 'saiu' })
          }}
          onSwitch={(c) => {
            actual.current = c
            setEcra({ s: 'sala', p: { code: c, voice: false, direct: true } })
          }}
        />
      </EsperaDaSala>
    </PresencaAusente>
  )
}
