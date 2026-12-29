import type { DubTrack } from '../signaling'

/** A língua sem a região: `pt` de `pt-PT` ou `pt-AO`. O sotaque não pede tradução. */
export function linguaBase(tag: string): string {
  return tag.split(/[-_]/)[0].toLowerCase()
}

/** A língua que se ouve de facto: a escolhida, se a sala a tem ligada; senão o original. */
export function linguaOuvida(escolhida: string, tracks: DubTrack[]): string {
  return tracks.some((t) => t.lang === escolhida) ? escolhida : ''
}

/**
 * Baixar o original de quem falou em `falada`?
 *
 * Só com a pista A FALAR e já a chegar a este dispositivo. Em qualquer outro
 * caso — ainda sem som, parada, ou alguém cuja língua não conhecemos (um
 * telefone, um cliente antigo) — o original fica como está: baixar sem ter o
 * que pôr no lugar é deixar a pessoa em silêncio sem saber porquê (ADR-0030).
 */
export function deveBaixarOriginal(track: DubTrack | undefined, temSom: boolean, falada: string | undefined): boolean {
  if (!track || track.state !== 'live' || !temSom || !falada) return false
  return linguaBase(falada) !== linguaBase(track.lang)
}

/** O atraso medido, em segundos inteiros e nunca «0 s». */
export function segundosDeAtraso(ms: number): number {
  return Math.max(1, Math.round(ms / 1000))
}

/** Recusas com texto próprio (`room.dobragem.erro.*`); as outras caem na genérica. */
const RECUSAS: Record<string, string> = {
  'dubbing.too_many_languages': 'demasiadas',
  'dubbing.e2ee': 'e2ee',
  'dubbing.unavailable': 'indisponivel',
  'dubbing.no_voice': 'indisponivel',
  'authz.missing_capability': 'semPermissao',
  'authz.approval_required': 'aprovacao',
}

export function chaveDaRecusa(codigo: string): string {
  return RECUSAS[codigo] ?? 'generica'
}
