import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { setReturnToLive, takeReturnPath } from './returnPath'

describe('voltar à emissão depois de entrar', () => {
  const store = new Map<string, string>()
  beforeEach(() =>
    vi.stubGlobal('sessionStorage', {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => void store.set(k, v),
      removeItem: (k: string) => void store.delete(k),
    }),
  )
  afterEach(() => {
    store.clear()
    vi.unstubAllGlobals()
  })

  it('serve uma vez', () => {
    setReturnToLive('0a1b')
    expect(takeReturnPath()).toBe('/live/0a1b')
    expect(takeReturnPath()).toBeNull()
  })
  it('um valor que não é um link de emissão não decide para onde se navega', () => {
    store.set('dx_return', '//mau.example')
    expect(takeReturnPath()).toBeNull()
  })
})
