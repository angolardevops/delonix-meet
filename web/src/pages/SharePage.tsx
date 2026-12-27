/** Gravação partilhada (`#/share/:token`), sem sessão. A página está em dxjs (`dx/pages/SharedRecordingPage.ts`). */
import { getPublicShare } from '../api'
import Island from '../dx/Island'
import { SharedRecordingPage } from '../dx/pages/SharedRecordingPage'
import Moldura from './publico/Moldura'

export default function SharePage({ token }: { token: string }) {
  return (
    <Moldura pagina="share" estreita>
      <Island key={token} view={SharedRecordingPage} props={{ load: (password) => getPublicShare(token, password) }} />
    </Moldura>
  )
}
