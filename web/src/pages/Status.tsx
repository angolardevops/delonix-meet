/**
 * Estado do serviço — público, sem sessão. A página está em dxjs
 * (`dx/pages/StatusPage.ts`); aqui fica só a moldura, que ainda é React.
 */
import { serverStatus } from '../api'
import Island from '../dx/Island'
import { StatusPage } from '../dx/pages/StatusPage'
import Moldura from './publico/Moldura'

export default function Status() {
  return (
    <Moldura pagina="status" estreita>
      <Island view={StatusPage} props={{ load: serverStatus, intervalSeconds: 15 }} />
    </Moldura>
  )
}
