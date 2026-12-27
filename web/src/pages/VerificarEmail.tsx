/**
 * Provar o endereço de email (`#/verificar-email?token=…`, D7). PÚBLICA: o link
 * abre-se muitas vezes noutro aparelho, sem sessão. A página está em dxjs
 * (`dx/pages/VerifyEmailPage.ts`).
 */
import { acceptEmailVerification } from '../api'
import Island from '../dx/Island'
import { VerifyEmailPage } from '../dx/pages/VerifyEmailPage'
import Moldura from './publico/Moldura'

export default function VerificarEmail({ token }: { token: string }) {
  return (
    <Moldura pagina="verificar-email" estreita>
      <Island
        key={token}
        view={VerifyEmailPage}
        props={{ verify: () => acceptEmailVerification(token), onContinue: () => (location.hash = '/') }}
      />
    </Moldura>
  )
}
