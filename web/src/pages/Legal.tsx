/** Termos e privacidade — públicos, sem sessão. A página está em dxjs (`dx/pages/LegalPage.ts`). */
import { getAppName } from '../branding'
import Island from '../dx/Island'
import { LegalPage } from '../dx/pages/LegalPage'
import Moldura from './publico/Moldura'

export default function Legal() {
  return (
    <Moldura pagina="legal" estreita>
      <Island view={LegalPage} props={{ app: getAppName() }} />
    </Moldura>
  )
}
