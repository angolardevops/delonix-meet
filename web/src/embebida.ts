/**
 * A sala dentro da página de outro produto (`/embed`, ADR-0033): a conversa com
 * essa página, e o bilhete que ela entrega.
 *
 * Aqui não há conta do Meet. Quem mostra a sala já sabe quem é a pessoa, e pede
 * ao NOSSO servidor, pelo SEU servidor, um bilhete de uso único. Esta página
 * troca-o por um token desta sala, que dura minutos; antes de acabar pede outro
 * bilhete, e quem mostra a sala volta a decidir. Uma recusa tira a pessoa da
 * reunião.
 *
 * Nada disto se guarda: nem no `localStorage`, que numa página da mesma família
 * de domínios pode ter a sessão de OUTRA pessoa do Meet, nem no endereço.
 *
 * As mensagens (versão 1). Todas levam `delonix: 'meet-embed'`:
 *
 *   sala → página   ready                          pronta a receber
 *                   ticket   {code}                preciso de um bilhete
 *                   state    {code, state}         o ecrã em que a sala está
 *                   left     {code, reason}        a pessoa saiu, ou foi tirada
 *   página → sala   enter    {code, voice?, direct?, lang?}
 *                   ticket   {code, ticket} | {code, error}
 *                   leave                          sair já, a guardar a acta
 */
import { renovarComToken, type Room, type User } from './api'

const MARCA = 'meet-embed'
/** Quanto se espera por um bilhete antes de tentar outra vez. */
export const ESPERA_DO_BILHETE_MS = 20_000
/** Antes do fim do token em que já se pede outro. */
export const FOLGA_MS = 60_000

export interface Pedido {
  code: string
  voice: boolean
  /** Atender uma chamada: entra sem o ecrã de preparação. */
  direct: boolean
  lang?: string
}

export interface Entrada {
  room: Room
  room_token: string
  expires_in: number
  user: { id: string; username: string }
  scheduled: boolean
  ice_servers: RTCConfiguration
}

/** Esta página é a sala embebida? */
export const embebida = (): boolean => typeof location !== 'undefined' && location.pathname === '/embed'

/** A outra página recusou: a pessoa já não pode estar aqui. */
export class EntradaRecusada extends Error {}

const CODIGO = /^[a-z]+(?:-[a-z]+)*$/

/** Lê um pedido de entrada; `null` se não o for. */
export function lerPedido(d: unknown): Pedido | null {
  const m = d as Record<string, unknown> | null
  if (!m || m.delonix !== MARCA || m.type !== 'enter' || typeof m.code !== 'string') return null
  const code = m.code.toLowerCase()
  if (code.length > 32 || !CODIGO.test(code)) return null
  return { code, voice: m.voice === true, direct: m.direct === true, lang: typeof m.lang === 'string' ? m.lang : undefined }
}

export class Ponte {
  /** A origem de quem nos mostra: a do primeiro `enter`, e só essa. */
  private origem = ''
  private entrada: { code: string; e: Entrada; expiraEm: number } | null = null
  private emCurso: { code: string; p: Promise<Entrada> } | null = null
  private espera: { code: string; ok: (t: string) => void; mau: (e: Error) => void } | null = null
  private relogio: ReturnType<typeof setTimeout> | undefined
  aoEntrar: (p: Pedido) => void = () => {}
  aoSair: () => void = () => {}
  aoPerder: () => void = () => {}

  constructor(private janela: Window) {
    janela.addEventListener('message', (ev) => this.receber(ev))
  }

  pronta() {
    // Ainda não se sabe quem nos mostra, e isto não diz nada a ninguém.
    this.janela.parent.postMessage({ delonix: MARCA, v: 1, type: 'ready' }, '*')
  }

  utilizador(): User | null {
    const u = this.entrada?.e.user
    return u ? { id: u.id, username: u.username, email: '' } : null
  }

  estado(code: string, state: string) {
    this.enviar({ type: 'state', code, state })
  }

  saiu(code: string, reason: 'left' | 'refused') {
    clearTimeout(this.relogio)
    this.entrada = null
    renovarComToken(null)
    this.enviar({ type: 'left', code, reason })
  }

  /** A entrada nesta sala: a que há, se ainda serve, ou uma nova. */
  async entrar(code: string, agora = Date.now()): Promise<Entrada> {
    const e = this.entrada
    if (e && e.code === code && e.expiraEm - agora > FOLGA_MS) return e.e
    if (this.emCurso?.code === code) return this.emCurso.p
    const p = this.pedir(code).finally(() => {
      if (this.emCurso?.p === p) this.emCurso = null
    })
    this.emCurso = { code, p }
    return p
  }

  private enviar(m: Record<string, unknown>) {
    if (this.origem) this.janela.parent.postMessage({ delonix: MARCA, v: 1, ...m }, this.origem)
  }

  private receber(ev: MessageEvent) {
    // Só a página que nos mostra. Quem ela é diz o browser, não a mensagem; e
    // quem a pode mostrar decide-o a CSP do servidor.
    if (ev.source !== this.janela.parent || (this.origem && ev.origin !== this.origem)) return
    const pedido = lerPedido(ev.data)
    if (pedido) {
      this.origem = ev.origin
      this.aoEntrar(pedido)
      return
    }
    const m = ev.data as Record<string, unknown> | null
    if (!this.origem || !m || m.delonix !== MARCA) return
    if (m.type === 'leave') this.aoSair()
    else if (m.type === 'ticket' && this.espera && m.code === this.espera.code) {
      const { ok, mau } = this.espera
      if (typeof m.ticket === 'string') ok(m.ticket)
      else mau(m.error === 'refused' ? new EntradaRecusada('refused') : new Error('sem bilhete'))
    }
  }

  private async pedir(code: string): Promise<Entrada> {
    const ticket = await new Promise<string>((ok, mau) => {
      const t = setTimeout(() => mau(new Error('sem resposta')), ESPERA_DO_BILHETE_MS)
      const fim = <T,>(f: (v: T) => void) => (v: T) => {
        clearTimeout(t)
        this.espera = null
        f(v)
      }
      this.espera = { code, ok: fim(ok), mau: fim(mau) }
      this.enviar({ type: 'ticket', code })
    })
    const res = await fetch('/api/entry', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      credentials: 'omit',
      body: JSON.stringify({ ticket, origin: this.origem }),
    })
    if (!res.ok) throw new Error(`entrada: ${res.status}`)
    const e = (await res.json()) as Entrada
    this.entrada = { code, e, expiraEm: Date.now() + e.expires_in * 1000 }
    renovarComToken(e.room_token)
    this.agendar(code, e.expires_in * 1000 - FOLGA_MS)
    return e
  }

  /** Renova enquanto se está na sala. Uma recusa tira a pessoa; uma falha de rede tenta outra vez. */
  private agendar(code: string, ms: number) {
    clearTimeout(this.relogio)
    this.relogio = setTimeout(
      () => {
        if (this.entrada?.code !== code) return
        this.entrar(code).catch((err) => {
          if (err instanceof EntradaRecusada) this.aoPerder()
          else this.agendar(code, 10_000)
        })
      },
      Math.max(1_000, ms),
    )
  }
}

let ponte: Ponte | null = null

/** A ponte desta página; `null` fora de `/embed`. */
export function aPonte(): Ponte | null {
  if (!embebida()) return null
  ponte ??= new Ponte(window)
  return ponte
}
