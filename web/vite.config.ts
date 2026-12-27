import { defineConfig, type Plugin } from 'vite'
import react from '@vitejs/plugin-react'
import basicSsl from '@vitejs/plugin-basic-ssl'

import fs from 'fs'
import { createHash } from 'node:crypto'
import { resolve } from 'node:path'


/**
 * Escreve no `sw.js` construído a lista REAL de ficheiros a pré-carregar.
 *
 * Sem isto o service worker não pode saber o que guardar: os nomes têm hash e
 * mudam a cada build. A alternativa — guardar só o que já foi pedido — dá
 * «funciona offline se já lá tiveres estado», que não é offline.
 *
 * O que entra: o esqueleto (index.html, ícones, manifesto) e os assets do
 * arranque. O que NÃO entra: os chunks das rotas pesadas e os modelos de IA —
 * juntos passam de 30 MB, e obrigar toda a gente a descarregá-los na
 * instalação para o caso de virem a usar o Estúdio seria pagar por todos o que
 * só alguns querem. Esses ficam em cache quando forem usados pela primeira vez.
 */
function precachePwa(): Plugin {
  return {
    name: 'delonix-precache-pwa',
    apply: 'build',
    enforce: 'post',
    // `writeBundle`, não `generateBundle`: o `public/` é copiado para o `dist`
    // DEPOIS do bundle e nunca passa pelo Rollup, por isso o `sw.js` não existe
    // no objecto `bundle`. A primeira versão disto usava o hook errado e o
    // plugin avisou em vez de falhar em silêncio — que é a única razão de o
    // aviso existir.
    writeBundle(opcoes, bundle) {
      // O ESQUELETO mais o ESTÚDIO. A primeira versão levava só o esqueleto, e
      // com a rede cortada a app abria mas o Estúdio não — o chunk da rota não
      // estava em cache. A promessa «o Estúdio funciona offline» era falsa, e
      // foi um teste com a rede realmente cortada que o mostrou.
      //
      // O Estúdio entra porque é O que se promete offline e custa ~58 KB. Não
      // entram: a `Room` (precisa do servidor por definição), o `whisperWorker`
      // (816 KB), o `matte` (416 KB) e os modelos — juntos passam dos 30 MB, e
      // obrigar toda a gente a descarregá-los na instalação seria pagar por
      // todos o que só alguns usam. Esses ficam em cache no primeiro uso.
      const nomes = Object.keys(bundle)

      // O FECHO das importações estáticas, não uma lista escrita à mão.
      //
      // A primeira versão escolhia ficheiros por padrão de NOME (`Studio-*`) e
      // deixou de fora o `media-*.js`, que o Estúdio importa. Com a rede
      // cortada a rota rebentava e o React ficava com a raiz vazia. Uma lista
      // de precache tem de vir do grafo de dependências, que o Rollup conhece —
      // adivinhá-la pelo nome falha exactamente no ficheiro em que ninguém
      // pensou.
      const fecho = (raizes: string[]): string[] => {
        const vistos = new Set<string>()
        const pilha = [...raizes]
        while (pilha.length) {
          const f = pilha.pop()!
          if (vistos.has(f)) continue
          vistos.add(f)
          const parte = bundle[f]
          if (parte && parte.type === 'chunk') {
            pilha.push(...parte.imports)
            // A folha de estilo de um chunk (o `Studio-*.css` que a página
            // importa) NÃO é um `import` do Rollup: vem no metadado do Vite.
            // Sem isto, com a rede cortada, o browser recusava a rota com
            // «Unable to preload CSS» e a raiz ficava vazia — medido com o
            // `e2e/offline.mjs` quando a UI nova passou a ter CSS por página.
            for (const css of parte.viteMetadata?.importedCss ?? []) vistos.add(css)
          }
        }
        return [...vistos]
      }

      const arranque = nomes.filter((f) => /^assets\/index-[^/]+\.js$/.test(f))
      const estilos = nomes.filter((f) => /^assets\/index-[^/]+\.css$/.test(f))
      // O Estúdio é o que se promete offline; a `Room` fica de fora porque
      // precisa do servidor por definição, e os modelos de IA porque juntos
      // passam dos 30 MB — esses ficam em cache no primeiro uso.
      const estudio = nomes.filter((f) => /^assets\/Studio-[^/]+\.js$/.test(f))
      // Sem repetidos: o `index-*.css` vem pelos `estilos` E pelo metadado do
      // chunk de arranque, e um `cache.addAll` com o mesmo URL duas vezes
      // rejeita a instalação inteira do service worker.
      const lista = [
        ...new Set([
          '/',
          '/index.html',
          '/logo.svg',
          '/manifest.webmanifest',
          ...estilos.map((f) => '/' + f),
          ...fecho([...arranque, ...estudio]).map((f) => '/' + f),
        ]),
      ]
      // A versão vem do CONTEÚDO: dois builds iguais dão a mesma cache, e um
      // build diferente invalida-a sozinho. Uma data ou um contador fariam
      // toda a gente descarregar tudo outra vez a cada deploy sem mudanças.
      const versao = createHash('sha256').update(lista.join('|')).digest('hex').slice(0, 12)
      const destino = resolve(opcoes.dir ?? 'dist', 'sw.js')
      if (!fs.existsSync(destino)) {
        this.warn('sw.js não está no dist — o precache do PWA não foi injectado')
        return
      }
      const texto = fs
        .readFileSync(destino, 'utf8')
        .replace(/'__PRECACHE_VERSAO__'\.startsWith\('__'\) \? 'dev' : '__PRECACHE_VERSAO__'/, JSON.stringify(versao))
        .replace(/typeof __PRECACHE_LISTA__ === 'undefined' \? \[\] : __PRECACHE_LISTA__/, JSON.stringify(lista))
      fs.writeFileSync(destino, texto)
      this.info(`precache do PWA: ${lista.length} ficheiros, versão ${versao}`)
    },
  }
}

const KEY = '../deploy/certs/meet.delonix.local.key'
const CRT = '../deploy/certs/meet.delonix.local.crt'

// NO_HTTPS=1 desliga o TLS (preview local); na rede é preciso HTTPS para o
// browser permitir câmara/microfone (getUserMedia).
export default defineConfig(({ command }) => {
  // TLS só no dev server (`serve`). No `build` (produção/contentor) NÃO se leem
  // certos — senão o build falha onde os certos de dev não existem (ex.: imagem
  // Docker). Se estivermos a servir mas sem os certos mkcert, cai no basic-ssl.
  const wantHttps = command === 'serve' && !process.env.NO_HTTPS
  const apiPort = Number(process.env.API_PORT) || 8180
  // API_HOST: o servidor noutro endereço que não esta máquina — um contentor de
  // uma réplica de prova, por exemplo. Por omissão, o de sempre.
  const apiHost = process.env.API_HOST || '127.0.0.1'
  const haveCerts = wantHttps && fs.existsSync(KEY) && fs.existsSync(CRT)
  return {
    plugins: [react(), precachePwa(), ...(wantHttps && !haveCerts ? [basicSsl()] : [])],
    build: {
      // `?url` em ficheiros pequenos (< 4 KB, o omisso do Vite) fica em
      // `data:` inline. Para um módulo de AudioWorklet isso PARTE em
      // produção: o CSP (`deploy/nginx-delonix.conf`) só deixa
      // `worker-src 'self' blob:` — sem `data:` — e o `addModule(dataUrl)`
      // é bloqueado em silêncio. Os `*Worklet.js` ficam sempre como
      // ficheiro à parte, nunca inline.
      // Os outros seguem o omisso (`undefined`). Um `true` embutia-os TODOS, de
      // qualquer tamanho, e o CSP (`font-src 'self'`) recusava os tipos de letra.
      assetsInlineLimit: (filePath: string) => (filePath.endsWith('Worklet.js') ? false : undefined),
    },
    server: {
      host: '0.0.0.0',
      port: Number(process.env.PORT) || 5173,
      // O Vite 6 recusa (403) pedidos com um Host que não seja localhost/IP —
      // protecção contra DNS rebinding. `meet.delonix.local` chega aqui via
      // proxy do nginx de dev (`make nginx-dev`), nunca directo da rede, por
      // isso é seguro autorizá-lo.
      allowedHosts: ['meet.delonix.local'],
      // COOP+COEP: tornam a página "cross-origin isolated" → ativam
      // SharedArrayBuffer → o WASM multi-thread do ONNX Runtime (RVM) e do
      // MediaPipe arranca. O nginx de produção já os põe
      // (deploy/k8s/nginx.conf); o dev server NÃO punha, e o efeito era este:
      // os fundos e efeitos da SALA e o recorte sem fundo do ESTÚDIO falhavam
      // em silêncio só em desenvolvimento. Medido: `crossOriginIsolated`
      // dava `false` no dev server e `true` em produção.
      // A app é toda da mesma origem, por isso o COEP não bloqueia nada.
      headers: {
        'Cross-Origin-Opener-Policy': 'same-origin',
        'Cross-Origin-Embedder-Policy': 'require-corp',
      },
      https: haveCerts
        ? { key: fs.readFileSync(KEY), cert: fs.readFileSync(CRT) }
        : wantHttps
          ? undefined // o plugin basic-ssl injeta um cert self-signed
          : false,
      // Alvo da API configurável: o porto fixo obrigava todas as árvores de
      // trabalho a disputar o 8180, e duas sessões em paralelo neste repo
      // acabavam a matar o servidor uma da outra. `API_PORT=8181 npm run dev`
      // com `BIND_ADDR=0.0.0.0:8181` no servidor resolve, e sem nada mudar o
      // comportamento é o de sempre.
      proxy: {
        // `ws: true` no /api: a rota do DIRECTO
        // (`/api/rooms/{code}/broadcast`) é um WebSocket debaixo do prefixo
        // /api. Sem isto o vite responde ao upgrade com HTTP e o pedido nunca
        // chega ao servidor — sem erro em lado nenhum, nem no browser nem no
        // log do backend. Foi assim que o directo pareceu recusado quando na
        // verdade nunca foi tentado (R78).
        '/api': { target: `http://${apiHost}:${apiPort}`, changeOrigin: true, ws: true },
        // A descoberta do OAuth dos clientes MCP (ADR-0028 §2) vive na RAIZ,
        // não debaixo de `/api`: é onde os RFC 8414 e 9728 a põem. Sem esta
        // linha o dev server respondia com o index.html da aplicação e o
        // percurso do agente não se podia experimentar sem um cluster —
        // exactamente a mesma falta que havia no nginx e no chart.
        '/.well-known/oauth-': { target: `http://${apiHost}:${apiPort}`, changeOrigin: true },
        '/ws': { target: `ws://${apiHost}:${apiPort}`, ws: true, changeOrigin: true },
        '/rtc': { target: `ws://${apiHost}:${apiPort}`, ws: true, changeOrigin: true },
      },
    },
  }
})
