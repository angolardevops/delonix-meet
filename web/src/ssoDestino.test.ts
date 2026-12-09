import { describe, expect, it } from 'vitest'
import { destinoDoSso, nextDaSala, nextDoEndereco } from './ssoDestino'

describe('destino do SSO (lacuna 7)', () => {
  it('o link da sala vai e volta pelo fragmento do fim do SSO', () => {
    const next = nextDaSala('abc-def', true)
    expect(next).toBe('/#/r/abc-def?voice')
    // Codificado como o servidor o codifica (`form_urlencoded`).
    const hash = `#/sso-complete?next=${encodeURIComponent(next)}&token=ey.x.y`
    expect(nextDoEndereco(hash)).toBe(next)
    expect(destinoDoSso(nextDoEndereco(hash))).toBe('/r/abc-def?voice')
    expect(destinoDoSso(nextDaSala('Sala_1', false))).toBe('/r/Sala_1')
  })

  it('sem next, ou com o do desafio de segundo factor, lê-se o mesmo campo', () => {
    expect(nextDoEndereco('#/sso-complete?token=ey.x.y')).toBeNull()
    expect(nextDoEndereco('#/sso-complete')).toBeNull()
    expect(nextDoEndereco(`#/sso-mfa?next=${encodeURIComponent('/#/r/abc')}&mfa_token=t`)).toBe('/#/r/abc')
  })

  it('tudo o que não é um ecrã desta aplicação vai para o Início', () => {
    for (const mau of [
      null,
      '',
      '//evil.com',
      '/\\evil.com',
      'https://evil.com/#/r/abc',
      'javascript:alert(1)',
      '/#/javascript:alert(1)',
      '/r/abc',
      '/#//evil.com',
      '/#/r/a b',
      '/#/r/a\nb',
      '/#/r/%2F%2Fevil.com',
      '/#/r/abc#x',
      '/#/sso-complete?token=x',
      '/#/sso-mfa?mfa_token=x',
      '/#/login',
      `/#/r/${'a'.repeat(300)}`,
    ]) {
      expect(destinoDoSso(mau), String(mau)).toBeNull()
    }
  })
})
