import { describe, expect, it } from 'vitest'
import type { DubTrack } from '../signaling'
import { chaveDaRecusa, deveBaixarOriginal, linguaOuvida, segundosDeAtraso } from './dobragem'

const pista = (state: DubTrack['state']): DubTrack => ({ lang: 'pt-PT', state })

describe('dobragem ao vivo (ADR-0030)', () => {
  it('baixa o original só com a pista a falar e a chegar aqui', () => {
    expect(deveBaixarOriginal(pista('live'), true, 'fr-FR')).toBe(true)
    expect(deveBaixarOriginal(pista('live'), false, 'fr-FR')).toBe(false)
    expect(deveBaixarOriginal(pista('waiting'), true, 'fr-FR')).toBe(false)
    expect(deveBaixarOriginal(undefined, true, 'fr-FR')).toBe(false)
  })

  it('uma pista parada devolve o original sozinha', () => {
    expect(deveBaixarOriginal(pista('stalled'), true, 'fr-FR')).toBe(false)
  })

  it('não baixa quem já fala a língua, seja qual for o sotaque', () => {
    expect(deveBaixarOriginal(pista('live'), true, 'pt-AO')).toBe(false)
    expect(deveBaixarOriginal(pista('live'), true, 'pt-PT')).toBe(false)
  })

  it('não baixa quem não se sabe em que língua fala (telefone, cliente antigo)', () => {
    expect(deveBaixarOriginal(pista('live'), true, undefined)).toBe(false)
  })

  it('uma escolha guardada que a sala não tem ligada é o original', () => {
    expect(linguaOuvida('pt-PT', [])).toBe('')
    expect(linguaOuvida('pt-PT', [pista('waiting')])).toBe('pt-PT')
    expect(linguaOuvida('', [pista('waiting')])).toBe('')
  })

  it('nunca promete «0 s» de atraso', () => {
    expect(segundosDeAtraso(200)).toBe(1)
    expect(segundosDeAtraso(2600)).toBe(3)
  })

  it('uma recusa desconhecida tem texto na mesma', () => {
    expect(chaveDaRecusa('dubbing.e2ee')).toBe('e2ee')
    expect(chaveDaRecusa('internal')).toBe('generica')
  })
})
