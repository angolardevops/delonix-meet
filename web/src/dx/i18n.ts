/**
 * O i18next de sempre, visto por um signal: quem lê `t()` dentro de uma ligação
 * dxjs volta a ser calculado quando a língua muda.
 *
 * Não se usa o `@dxjs/i18n`: ele não tem plurais nem dicionários a pedido, e os
 * nossos têm as duas coisas. Durante a migração há UM dicionário por língua.
 */
import { signal } from '@dxjs/core'
import i18n from '../i18n'

const lang = signal(i18n.language)
i18n.on('languageChanged', (next) => lang.set(next))

/** Língua activa (reactiva). */
export const language = (): string => lang()

/** Traduz `key` na língua activa (reactivo). */
export function t(key: string, params?: Record<string, unknown>): string {
  lang()
  return i18n.t(key, params ?? {})
}
