/** A ponte com a página que mostra a sala (ADR-0033): a quem se ouve, o que se pede, e quando se sai. */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => {}, removeItem: () => {} })
const { EntradaRecusada, FOLGA_MS, lerPedido, Ponte } = await import('./embebida')

const ORIGEM = 'https://360.exemplo.ao'

function montar() {
  let ouvir: (e: unknown) => void = () => {}
  const parent = { postMessage: vi.fn() }
  const janela = { parent, addEventListener: (_: string, f: typeof ouvir) => (ouvir = f) } as unknown as Window
  const ponte = new Ponte(janela)
  const dizer = (data: unknown, origin = ORIGEM, source: unknown = parent) =>
    ouvir({ data: { delonix: 'meet-embed', ...(data as object) }, origin, source })
  const enviadas = () => parent.postMessage.mock.calls.map(([m, o]) => ({ ...m, para: o }))
  return { ponte, dizer, enviadas }
}

const entrada = (token = 't1') => ({
  room: { code: 'abc-defg-hij' },
  room_token: token,
  expires_in: 300,
  user: { id: 'u1', username: 'Ana' },
  scheduled: true,
  ice_servers: {},
})

describe('a ponte da sala embebida', () => {
  const pedir = vi.fn()
  beforeEach(() => {
    vi.useFakeTimers()
    pedir.mockReset().mockImplementation(async () => ({ ok: true, json: async () => entrada() }))
    vi.stubGlobal('fetch', pedir)
  })
  afterEach(() => vi.useRealTimers())

  it('lê só um pedido de entrada bem formado', () => {
    const p = (o: object) => lerPedido({ delonix: 'meet-embed', type: 'enter', code: 'ABC-defg-hij', ...o })
    expect(p({ voice: true })).toEqual({ code: 'abc-defg-hij', voice: true, direct: false, lang: undefined })
    for (const mau of [{ code: '../api' }, { code: 7 }, { delonix: 'x' }, { type: 'ticket' }, { code: 'a'.repeat(40) }]) expect(p(mau)).toBeNull()
  })

  it('só ouve a página que a mostra, e fica presa à primeira origem', () => {
    const { ponte, dizer } = montar()
    const entrou = vi.fn()
    ponte.aoEntrar = entrou
    dizer({ type: 'enter', code: 'abc-defg-hij' }, ORIGEM, {})
    expect(entrou).not.toHaveBeenCalled()
    dizer({ type: 'enter', code: 'abc-defg-hij' })
    dizer({ type: 'enter', code: 'zzz-zzzz-zzz' }, 'https://mau.exemplo')
    expect(entrou).toHaveBeenCalledTimes(1)
  })

  it('pede o bilhete à página, troca-o uma vez, e nunca o diz a outra origem', async () => {
    const { ponte, dizer, enviadas } = montar()
    dizer({ type: 'enter', code: 'abc-defg-hij' })
    const [a, b] = [ponte.entrar('abc-defg-hij'), ponte.entrar('abc-defg-hij')]
    expect(enviadas()).toEqual([{ delonix: 'meet-embed', v: 1, type: 'ticket', code: 'abc-defg-hij', para: ORIGEM }])
    // O bilhete de outra sala não serve a esta.
    dizer({ type: 'ticket', code: 'zzz-zzzz-zzz', ticket: 'errado' })
    dizer({ type: 'ticket', code: 'abc-defg-hij', ticket: 'b1' })
    expect((await a).room_token).toBe('t1')
    await b
    expect(pedir).toHaveBeenCalledTimes(1)
    expect(JSON.parse(pedir.mock.calls[0][1].body)).toEqual({ ticket: 'b1', origin: ORIGEM })
    expect(ponte.utilizador()?.username).toBe('Ana')
  })

  it('renova antes de o token acabar, e uma recusa tira a pessoa', async () => {
    const { ponte, dizer, enviadas } = montar()
    const perdeu = vi.fn()
    ponte.aoPerder = perdeu
    dizer({ type: 'enter', code: 'abc-defg-hij' })
    const a = ponte.entrar('abc-defg-hij')
    dizer({ type: 'ticket', code: 'abc-defg-hij', ticket: 'b1' })
    await a
    await vi.advanceTimersByTimeAsync(300_000 - FOLGA_MS)
    expect(enviadas().filter((m) => m.type === 'ticket')).toHaveLength(2)
    // Sem resposta da página: não se sai por uma falha de rede.
    dizer({ type: 'ticket', code: 'abc-defg-hij', error: 'unavailable' })
    await vi.advanceTimersByTimeAsync(10_000)
    expect(perdeu).not.toHaveBeenCalled()
    dizer({ type: 'ticket', code: 'abc-defg-hij', error: 'refused' })
    await vi.advanceTimersByTimeAsync(0)
    expect(perdeu).toHaveBeenCalledTimes(1)
  })

  it('uma recusa à entrada diz-se como recusa', async () => {
    const { ponte, dizer } = montar()
    dizer({ type: 'enter', code: 'abc-defg-hij' })
    const a = ponte.entrar('abc-defg-hij')
    dizer({ type: 'ticket', code: 'abc-defg-hij', error: 'refused' })
    await expect(a).rejects.toBeInstanceOf(EntradaRecusada)
    expect(pedir).not.toHaveBeenCalled()
  })
})
