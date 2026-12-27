/**
 * Para onde voltar depois de entrar. Só um link de emissão o usa: quem o abriu
 * sem sessão quer ver a emissão, não o Início. A forma é validada ao LER — um
 * valor estranho no armazenamento não decide para onde se navega.
 */
const KEY = 'dx_return'

export const setReturnToLive = (slug: string): void => sessionStorage.setItem(KEY, `/live/${slug}`)

export function takeReturnPath(): string | null {
  const v = sessionStorage.getItem(KEY)
  sessionStorage.removeItem(KEY)
  return v && /^\/live\/[a-f0-9]+$/.test(v) ? v : null
}
