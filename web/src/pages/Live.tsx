/**
 * Ver uma emissão ao vivo pelo link próprio — público. A página está em dxjs
 * (`dx/pages/LivePage.ts`); aqui fica só a moldura, que ainda é React.
 */
import { watchLivePage } from '../api'
import Island from '../dx/Island'
import { LivePage } from '../dx/pages/LivePage'
import { setReturnToLive } from '../returnPath'
import Moldura from './publico/Moldura'

export default function Live({ slug }: { slug: string }) {
  return (
    <Moldura pagina="live">
      <Island
        view={LivePage}
        props={{
          load: (signal: AbortSignal) => watchLivePage(slug, signal),
          onSignIn: () => {
            setReturnToLive(slug)
            location.hash = '/login'
          },
          pollSeconds: 5,
        }}
      />
    </Moldura>
  )
}
