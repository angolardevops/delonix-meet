/**
 * Escolher a palavra-passe nova (`#/repor-password?token=…`, E3). PÚBLICA: quem a
 * usa está fora da conta. A página está em dxjs (`dx/pages/ResetPasswordPage.ts`).
 */
import { acceptPasswordReset } from '../api'
import Island from '../dx/Island'
import { ResetPasswordPage } from '../dx/pages/ResetPasswordPage'
import Moldura from './publico/Moldura'

export default function ReporPassword({ token }: { token: string }) {
  return (
    <Moldura pagina="repor-password" estreita>
      <Island
        key={token}
        view={ResetPasswordPage}
        props={{ reset: (password) => acceptPasswordReset(token, password), onSignIn: () => (location.hash = '/login') }}
      />
    </Moldura>
  )
}
