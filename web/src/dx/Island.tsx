/**
 * Ilha dxjs dentro da aplicação React — a ponte da migração (ver
 * `docs/plano-reescrita-seiva-dxjs.md`). Uma página passa para dxjs sem que a
 * moldura, o router ou o arranque tenham de passar ao mesmo tempo.
 *
 * O React monta-a UMA vez e nunca mais lhe toca: por isso as props são lidas só
 * na montagem. O que muda depois entra por um signal, não por uma prop nova.
 */
import { useEffect, useRef } from 'react'
import { mount, type Component } from '@dxjs/component'

export default function Island<P>({ view, props }: { view: Component<P>; props: P }) {
  const host = useRef<HTMLDivElement>(null)
  const initial = useRef({ view, props })
  useEffect(() => mount(initial.current.view, host.current!, initial.current.props), [])
  return <div ref={host} className="dx-island" />
}
