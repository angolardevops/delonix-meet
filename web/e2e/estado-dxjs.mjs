#!/usr/bin/env node
// A primeira página em dxjs, num Chromium a sério e com uma CSP SEM
// `unsafe-inline` nem `unsafe-eval` — mais apertada do que a de produção.
//
// O que se prova: os dados chegam ao ecrã; a actualização automática muda só o
// que mudou (o nó do botão é o MESMO, logo o foco não se perde); uma falha do
// servidor vê-se e recupera; a língua troca sem remontar; e desmontar pára o
// polling. Nada disto se vê em Node, que aqui não tem DOM.
//
//   node web/e2e/estado-dxjs.mjs      (não precisa de servidor nem de conta)
import { chromium } from '@playwright/test'
import { execFileSync } from 'node:child_process'
import { createServer } from 'node:http'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { dirname, extname, join } from 'node:path'

const AQUI = dirname(fileURLToPath(import.meta.url))
let falhas = 0
const ok = (n, c, d = '') => {
  console.log(`${c ? '  ok  ' : ' FALHA'}  ${n}${d ? `  — ${d}` : ''}`)
  if (!c) falhas++
}

const PASTA = mkdtempSync(join(tmpdir(), 'dx-estado-'))
execFileSync(
  join(AQUI, '../node_modules/.bin/esbuild'),
  [join(AQUI, 'estado-dxjs.entry.ts'), '--bundle', '--splitting', '--format=esm', '--jsx=automatic', '--define:import.meta.env.DEV=false', '--log-level=error', `--outdir=${PASTA}`],
  { stdio: 'inherit' },
)

let pedidos = 0
let modo = 'ok'
const CSP = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'"
const srv = createServer((q, r) => {
  if (q.url === '/api/status') {
    pedidos++
    if (modo === 'erro') return r.writeHead(503).end()
    r.writeHead(200, { 'content-type': 'application/json' })
    return r.end(JSON.stringify({ status: modo === 'ok' ? 'ok' : 'degraded', api: true, db: modo === 'ok', uptime_secs: 93_784, version: '<b>1.2.3</b>' }))
  }
  if (extname(q.url) === '.js') {
    r.writeHead(200, { 'content-type': 'text/javascript' })
    return r.end(readFileSync(join(PASTA, q.url.slice(1))))
  }
  r.writeHead(200, { 'content-type': 'text/html', 'content-security-policy': CSP })
  r.end('<!doctype html><meta charset="utf-8"><title>estado</title><main id="app"></main><script type="module" src="/estado-dxjs.entry.js"></script>')
}).listen(0)

const navegador = await chromium.launch()
try {
  const p = await (await navegador.newContext({ locale: 'pt-AO' })).newPage()
  const queixas = []
  p.on('console', (m) => m.type() === 'error' && !/503/.test(m.text()) && queixas.push(m.text()))
  p.on('pageerror', (e) => queixas.push(String(e)))
  const espera = (texto) => p.getByText(texto).first().waitFor({ timeout: 5000 }).then(() => true, () => false)

  await p.goto(`http://127.0.0.1:${srv.address().port}/`)
  ok('mostra o estado global', await espera('Todos os sistemas operacionais'))
  ok('mostra o tempo em actividade', await espera('1 d 2 h 3 min'))
  ok('a versão do servidor é texto, nunca HTML', (await p.locator('dd b').count()) === 0 && (await espera('<b>1.2.3</b>')))

  await p.getByRole('button').focus()
  await p.evaluate(() => (window.botao = document.querySelector('button')))
  modo = 'degradado'
  ok('a actualização automática mostra a base em baixo', (await espera('Serviço degradado')) && (await espera('Em baixo')))
  ok('o botão é o mesmo nó e guarda o foco', await p.evaluate(() => window.botao === document.querySelector('button') && document.activeElement === window.botao))

  modo = 'erro'
  ok('uma falha do servidor vê-se', (await espera('Serviço indisponível')) && (await espera('O servidor não respondeu ao último pedido.')))
  modo = 'ok'
  ok('e recupera sozinha', await espera('Todos os sistemas operacionais'))

  await p.evaluate(() => window.setLanguage('en'))
  const titulo = await p.locator('h1').textContent()
  ok('a língua troca sem remontar', titulo !== 'Estado do serviço' && (await p.evaluate(() => window.botao === document.querySelector('button'))), titulo)

  await p.evaluate(() => window.unmount())
  await p.waitForTimeout(150)
  const antes = pedidos
  await p.waitForTimeout(1000)
  ok('desmontar limpa o ecrã e pára o polling', pedidos === antes && (await p.locator('#app > *').count()) === 0, `${pedidos - antes} pedidos em 1 s`)
  ok('zero violações da CSP e zero erros', queixas.length === 0, queixas.join(' | '))
} finally {
  await navegador.close()
  srv.close()
  rmSync(PASTA, { recursive: true, force: true })
}
console.log(falhas ? `\n${falhas} falha(s)` : '\nTudo certo')
process.exit(falhas ? 1 : 0)
