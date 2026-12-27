/**
 * Documentação pública da API v1 (`/api/v1`, autenticada por chave de API), em dxjs.
 *
 * Só aparece o que está no router de `server/src/lib.rs` e com a forma que
 * `server/src/apikeys.rs` devolve. Os exemplos são montados a partir de
 * objectos (JSON.stringify), não escritos à mão: um exemplo que não é JSON
 * válido é pior do que nenhum.
 */
import { html } from '@dxjs/dom'
import { component } from '@dxjs/component'
import { codeBlock } from '../codeBlock'
import { t } from '../i18n'
import { card, type View } from '../kit'

const AUTH = 'Authorization'
const API_KEY = 'X-API-Key'
const CT = 'Content-Type'
const KEY = 'dlx_…'
const CODE = 'abc-defg-hij'

const json = (v: unknown) => JSON.stringify(v, null, 2)

interface Endpoint {
  method: 'GET' | 'POST'
  path: string
  desc: string
  fields?: { name: string; type: string; desc: string }[]
  body?: unknown
  response: unknown
  curl: (base: string) => string
}

function endpoints(base: string): Endpoint[] {
  const room = {
    code: CODE,
    name: 'sync',
    e2ee: false,
    waiting_room: false,
    join_url: `${base}/#/r/${CODE}`,
  }
  return [
    {
      method: 'POST',
      path: '/api/v1/rooms',
      desc: 'publico.api.criaSala',
      fields: [
        { name: 'name', type: 'string', desc: 'publico.api.campoNome' },
        { name: 'e2ee', type: 'boolean', desc: 'publico.api.campoE2ee' },
        { name: 'waiting_room', type: 'boolean', desc: 'publico.api.campoEspera' },
      ],
      body: { name: 'sync', e2ee: false, waiting_room: false },
      response: room,
      curl: (b) =>
        [
          `curl -X POST ${b}/api/v1/rooms \\`,
          `  -H "${AUTH}: Bearer ${KEY}" \\`,
          `  -H "${CT}: application/json" \\`,
          `  -d '${JSON.stringify({ name: 'sync' })}'`,
        ].join('\n'),
    },
    {
      method: 'GET',
      path: '/api/v1/rooms/{room_code}',
      desc: 'publico.api.metadadosSala',
      response: room,
      curl: (b) => [`curl ${b}/api/v1/rooms/${CODE} \\`, `  -H "${AUTH}: Bearer ${KEY}"`].join('\n'),
    },
    {
      method: 'GET',
      path: '/api/v1/recordings',
      desc: 'publico.api.listaGravacoes',
      response: {
        recordings: [
          {
            id: '…',
            filename: '…',
            size_bytes: 12345678,
            created_at: '2026-07-07T20:00:00Z',
            room_code: CODE,
            download_url: '/api/public/recordings/…/content',
          },
        ],
      },
      curl: (b) => [`curl ${b}/api/v1/recordings \\`, `  -H "${AUTH}: Bearer ${KEY}"`].join('\n'),
    },
    {
      method: 'GET',
      path: '/api/v1/organization',
      desc: 'publico.api.infoOrg',
      response: { id: '…', name: 'acme', email_domain: 'acme.example', domain: 'meet.acme.example', members: 42 },
      curl: (b) => [`curl ${b}/api/v1/organization \\`, `  -H "${AUTH}: Bearer ${KEY}"`].join('\n'),
    },
  ]
}

const EVENTS: { name: string; desc: string }[] = [
  { name: 'meeting.created', desc: 'publico.api.evCriada' },
  { name: 'meeting.started', desc: 'publico.api.evIniciada' },
  { name: 'meeting.mom_ready', desc: 'publico.api.evAta' },
  { name: 'recording.ready', desc: 'publico.api.evGravacao' },
]

const HTTP_CODES = ['200', '401', '404', '409', '429']

type Cells = [View, View]

/** Tabela de duas colunas: o nome técnico e o que quer dizer. */
function table(first: string, rows: Cells[], caption?: string) {
  return html`<div class="dx-table-wrap">
    <table class="dx-table">
      ${caption ? html`<caption class="dx-sr-only">${() => t(caption)}</caption>` : null}
      <thead>
        <tr>
          <th scope="col">${() => t(first)}</th>
          <th scope="col">${() => t('publico.api.descricao')}</th>
        </tr>
      </thead>
      <tbody>
        ${rows.map(([a, b]) => html`<tr><td>${a}</td><td>${b}</td></tr>`)}
      </tbody>
    </table>
  </div>`
}

const text = (key: string) => html`${() => t(key)}`
const code = (value: string) => html`<code class="dx-num">${value}</code>`

function endpointCard(ep: Endpoint, base: string) {
  return card(
    html`<span class="pub-endpoint__titulo">
      <span class=${`dx-tag dx-tag--${ep.method === 'POST' ? 'accent' : 'success'}`}>${ep.method}</span>
      ${code(ep.path)}
    </span>`,
    html`<div class="pub-prosa">
      <p>${() => t(ep.desc)}</p>
      ${ep.fields
        ? table(
            'publico.api.campo',
            ep.fields.map((f) => [
              html`${code(f.name)} <span class="dx-muted dx-num">${f.type} · ${() => t('publico.api.opcional')}</span>`,
              text(f.desc),
            ]),
            'publico.api.corpo',
          )
        : null}
      <div class="pub-exemplos">
        ${ep.body === undefined ? null : codeBlock(json(ep.body), () => t('publico.api.corpo'))}
        ${codeBlock(json(ep.response), () => t('publico.api.resposta'))}
        ${codeBlock(ep.curl(base), () => t('publico.api.exemplo'))}
      </div>
    </div>`,
    'pub-cartao pub-endpoint',
  )
}

export const ApiDocsPage = component<{ base: string }>(
  ({ base }) => html`
    <header class="pub-cabecalho">
      <h1>${() => t('publico.api.titulo')}</h1>
      <p class="dx-muted">${() => t('publico.api.intro')}</p>
    </header>

    <div class="pub-grelha">
      ${card(
        () => t('publico.api.autenticacao'),
        html`<div class="pub-prosa">
          <p>${() => t('publico.api.autenticacaoTexto')}</p>
          ${codeBlock([`${AUTH}: Bearer ${KEY}`, `${API_KEY}: ${KEY}`].join('\n'))}
          <p class="dx-muted">${() => t('publico.api.chaveSegredo')}</p>
        </div>`,
        'pub-cartao',
      )}
      ${card(() => t('publico.api.baseUrl'), codeBlock(`${base}/api/v1`), 'pub-cartao')}
    </div>

    <h2 class="pub-subtitulo">${() => t('publico.api.endpoints')}</h2>
    ${endpoints(base).map((ep) => endpointCard(ep, base))}

    <div class="pub-grelha">
      ${card(
        () => t('publico.api.webhooks'),
        html`<div class="pub-prosa">
          <p>${() => t('publico.api.webhooksTexto')}</p>
          ${codeBlock('X-Delonix-Signature: sha256=…')}
          <p class="dx-muted">${() => t('publico.api.webhooksValida')}</p>
          ${table('publico.api.evento', EVENTS.map((e) => [code(e.name), text(e.desc)]))}
        </div>`,
        'pub-cartao',
      )}
      ${card(
        () => t('publico.api.codigos'),
        table('publico.api.codigo', HTTP_CODES.map((c) => [html`<span class="dx-num">${c}</span>`, text(`publico.api.c${c}`)])),
        'pub-cartao',
      )}
    </div>
  `,
)
