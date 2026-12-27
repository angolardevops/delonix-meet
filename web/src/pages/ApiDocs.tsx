/** Documentação pública da API v1. A página está em dxjs (`dx/pages/ApiDocsPage.ts`). */
import Island from '../dx/Island'
import { ApiDocsPage } from '../dx/pages/ApiDocsPage'
import Moldura from './publico/Moldura'

export default function ApiDocs() {
  return (
    <Moldura pagina="api-docs">
      <Island view={ApiDocsPage} props={{ base: location.origin }} />
    </Moldura>
  )
}
