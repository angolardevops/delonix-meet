/**
 * Para onde se volta depois do SSO (lacuna 7 medida pelo Delonix 360).
 *
 * Quem abre o link de uma sala sem sessão e entra pelo fornecedor de
 * identidade da organização perdia a sala: o `authorize` só recebia o domínio,
 * e o fim do fluxo (`#/sso-complete`) levava sempre ao Início. Agora o
 * caminho da sala vai como `next` no `authorize`, o servidor guarda-o com o
 * `state` do pedido (nunca no browser) e devolve-o no fim:
 * `#/sso-complete?next=<codificado>&token=…` (ou `#/sso-mfa?next=…&mfa_token=…`).
 *
 * O servidor já só aceita um caminho relativo (`auth.rs` `sso_safe_next`).
 * Aqui volta-se a validar, mais apertado: só um ecrã desta aplicação
 * (`/#/…`), com os mesmos caracteres, e nunca o próprio fluxo de entrada.
 */

/** Tecto do `next`, o mesmo do servidor (`SSO_NEXT_MAX_LEN`). */
const TECTO = 256

/** O `next` de um link de sala, como a porta de convidado o pede. */
export function nextDaSala(code: string, voice: boolean): string {
  return `/#/r/${code}${voice ? '?voice' : ''}`
}

/** O `next` lido do fragmento do fim do SSO; `null` quando não há. */
export function nextDoEndereco(hash: string): string | null {
  const i = hash.indexOf('?')
  if (i < 0) return null
  return new URLSearchParams(hash.slice(i + 1)).get('next')
}

/**
 * O destino a pôr em `location.hash` (sem o `#`), ou `null` — e então vai-se
 * para o Início. Só `/#/<ecrã>` com `A-Za-z0-9-_.~/?=&`, sem `//`, e nunca
 * `#/sso-…` nem `#/login`.
 */
export function destinoDoSso(next: string | null): string | null {
  if (!next || next.length > TECTO) return null
  if (!/^\/#\/[A-Za-z0-9\-_.~/?=&]*$/.test(next)) return null
  const destino = next.slice(2)
  if (destino.includes('//') || destino.startsWith('/sso-') || destino.startsWith('/login')) return null
  return destino
}
