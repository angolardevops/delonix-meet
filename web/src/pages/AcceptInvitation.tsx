/**
 * Aceitar um convite de organização (`#/invite/:token`). Exige sessão: sem ela a
 * app mostra a entrada e, depois de entrar, volta aqui. A página está em dxjs
 * (`dx/pages/InvitationPage.ts`).
 */
import { acceptInvitation } from '../api'
import Island from '../dx/Island'
import { InvitationPage } from '../dx/pages/InvitationPage'
import Moldura from './publico/Moldura'

export default function AcceptInvitation({ token, onAccepted }: { token: string; onAccepted: () => void }) {
  return (
    <Moldura pagina="invite" estreita>
      <Island key={token} view={InvitationPage} props={{ accept: () => acceptInvitation(token), onAccepted }} />
    </Moldura>
  )
}
