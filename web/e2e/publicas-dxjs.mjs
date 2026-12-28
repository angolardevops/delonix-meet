#!/usr/bin/env node
// As páginas públicas em dxjs (termos, API, partilha, prova de email, reposição
// da palavra-passe e convite), num Chromium a sério e com uma CSP SEM `unsafe-*`.
//
// O que se prova: cada resposta do servidor dá a frase certa; um erro não apaga
// o que se escreveu; o segredo vai no corpo, nunca no URL; um botão ocupado não
// envia duas vezes; o que vem do servidor é texto, nunca HTML; e as quatro
// línguas trocam sem remontar, sem chaves por traduzir.
//
//   node web/e2e/publicas-dxjs.mjs      (não precisa de servidor nem de conta)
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

const PASTA = mkdtempSync(join(tmpdir(), 'dx-publicas-'))
execFileSync(
  join(AQUI, '../node_modules/.bin/esbuild'),
  [join(AQUI, 'publicas-dxjs.entry.ts'), '--bundle', '--splitting', '--format=esm', '--jsx=automatic', '--define:import.meta.env.DEV=false', '--log-level=error', `--outdir=${PASTA}`],
  { stdio: 'inherit' },
)

const GRAVACAO = { filename: '<b>Reunião</b>.mp4', size_bytes: 5_242_880, created_at: '2026-12-01T10:00:00Z', download_url: '/api/public/recordings/t/content?pass=x' }
const erro = (status, code) => [status, { error: 'x', code }]
/** Respostas por caminho e token. */
const RESPOSTAS = {
  '/api/email-verifications/accept': {
    bom: [200, { email: '<i>ana</i>@b.test', verified_at: '' }],
    velho: erro(410, 'email_verification.expired'),
    mudou: erro(409, 'email_verification.email_changed'),
    mau: erro(404, 'email_verification.not_found'),
    muitos: erro(429, 'rate_limited'),
  },
  '/api/password-resets/accept': {
    bom: [200, { sessions_revoked: 1 }],
    velho: erro(410, 'password_reset.expired'),
    mau: erro(404, 'password_reset.not_found'),
    odoo: erro(409, 'account.managed_by_odoo'),
    fraca: erro(400, 'invalid_argument'),
  },
  '/api/invitations/accept': { bom: [200, { org_id: '1', role_id: '2' }], mau: erro(404, 'not_found') },
}
const pedidos = []
let demora = 0
const CSP = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; media-src 'self'"
const srv = createServer(async (q, r) => {
  let corpo = ''
  for await (const parte of q) corpo += parte
  if (q.url.startsWith('/api/')) {
    pedidos.push({ url: q.url, corpo })
    if (demora) await new Promise((f) => setTimeout(f, demora))
    const json = ([s, v]) => (r.writeHead(s, { 'content-type': 'application/json' }), r.end(JSON.stringify(v)))
    const dados = corpo ? JSON.parse(corpo) : {}
    if (RESPOSTAS[q.url]) return json(RESPOSTAS[q.url][dados.token])
    if (q.url.endsWith('/content?pass=x')) return r.writeHead(404).end()
    if (q.url.endsWith('/aberta')) return json([200, GRAVACAO])
    if (q.url.endsWith('/fechada')) return json(erro(401, 'x'))
    if (q.url.endsWith('/access')) return json(dados.password === 'certa' ? [200, GRAVACAO] : erro(401, 'x'))
    return json(erro(q.url.endsWith('/avaria') ? 500 : 404, 'x'))
  }
  if (extname(q.url) === '.js') {
    r.writeHead(200, { 'content-type': 'text/javascript' })
    return r.end(readFileSync(join(PASTA, q.url.slice(1))))
  }
  r.writeHead(200, { 'content-type': 'text/html', 'content-security-policy': CSP })
  r.end('<!doctype html><meta charset="utf-8"><title>publicas</title><main id="app"></main><script type="module" src="/publicas-dxjs.entry.js"></script>')
}).listen(0)

const navegador = await chromium.launch()
try {
  const base = `http://127.0.0.1:${srv.address().port}`
  const contexto = await navegador.newContext({ locale: 'pt-AO' })
  await contexto.grantPermissions(['clipboard-read', 'clipboard-write'], { origin: base })
  const p = await contexto.newPage()
  const queixas = []
  p.on('console', (m) => m.type() === 'error' && !/Failed to load resource/.test(m.text()) && queixas.push(m.text()))
  p.on('pageerror', (e) => queixas.push(String(e)))
  const espera = (texto) => p.getByText(texto).first().waitFor({ timeout: 5000 }).then(() => true, () => false)
  const abrir = (pagina, token) => p.evaluate(([n, v]) => window.show[n](v), [pagina, token])
  const foi = () => p.evaluate(() => window.went.at(-1))
  const principal = p.locator('.dx-btn--primary')
  await p.goto(base)
  await p.waitForFunction(() => window.show)

  await abrir('legal')
  ok('termos: as duas secções e onze parágrafos', (await p.locator('.pub-prosa p').count()) === 11)
  ok('termos: o nome da marca é texto, nunca HTML', (await espera('Marca <b>X</b>')) && (await p.locator('.pub-prosa b').count()) === 0)
  await p.evaluate(() => (window.no = document.querySelector('h1')))
  for (const lingua of ['en', 'fr-FR', 'zh-CN', 'pt-AO']) {
    const antes = await p.locator('h1').textContent()
    await p.evaluate((l) => window.setLanguage(l), lingua)
    await p.waitForFunction((a) => document.querySelector('h1').textContent !== a, antes, { timeout: 5000 }).catch(() => {})
    ok(`termos: troca para ${lingua} sem remontar`, (await p.locator('h1').textContent()) !== antes && (await p.evaluate(() => window.no === document.querySelector('h1'))))
  }

  await abrir('api')
  ok('API: quatro rotas e duas tabelas de referência', (await p.locator('.pub-endpoint').count()) === 4 && (await p.locator('table').count()) === 3)
  const exemplos = await p.locator('.pub-codigo pre').allTextContents()
  ok('API: os exemplos em JSON são JSON válido', exemplos.filter((e) => e.startsWith('{')).every((e) => JSON.parse(e)))
  await p.locator('.pub-codigo__copiar').nth(1).click()
  ok('API: copiar copia o que se vê e diz que copiou', (await espera('Copiado')) && (await p.evaluate(() => navigator.clipboard.readText())) === `${base}/api/v1`)
  for (const lingua of ['en', 'fr-FR', 'zh-CN', 'pt-AO']) {
    await p.evaluate((l) => window.setLanguage(l), lingua)
    const texto = await p.locator('#app').innerText()
    ok(`API: nenhuma chave por traduzir em ${lingua}`, !/publico\.|auth\.|rbac\./.test(texto))
  }

  await abrir('share', 'aberta')
  ok('partilha: a gravação abre, e o nome é texto', (await espera('<b>Reunião</b>')) && (await p.locator('h1 b').count()) === 0)
  ok(
    'partilha: leitor e download usam o endereço do servidor',
    (await p.locator('video').getAttribute('src')) === GRAVACAO.download_url &&
      (await p.locator('a[download]').getAttribute('href')) === GRAVACAO.download_url,
  )
  await abrir('share', 'nada')
  ok('partilha: link inexistente', await espera('Gravação indisponível'))
  const motivo = await p.locator('.dx-empty__text').textContent()
  await abrir('share', 'avaria')
  await espera('Gravação indisponível')
  ok('partilha: uma avaria não se diz como link inexistente', (await p.locator('.dx-empty__text').textContent()) !== motivo)

  await abrir('share', 'fechada')
  const senha = p.locator('#share-password')
  await senha.waitFor()
  ok('partilha: o campo da palavra-passe recebe o foco', await senha.evaluate((e) => new Promise((r) => setTimeout(() => r(document.activeElement === e), 50))))
  ok('partilha: sem palavra-passe não se envia', await principal.isDisabled())
  await senha.fill('errada')
  await senha.press('Enter')
  await p.locator('.dx-alert--danger').waitFor()
  ok('partilha: a errada diz-se, e o que se escreveu fica', (await senha.inputValue()) === 'errada' && (await senha.getAttribute('aria-invalid')) === 'true')
  await p.locator('.auth-pass button').click()
  ok('partilha: mostrar a palavra-passe', (await senha.getAttribute('type')) === 'text' && (await p.locator('.auth-pass button').getAttribute('aria-pressed')) === 'true')
  await senha.fill('certa')
  await principal.click()
  ok('partilha: a certa abre', await p.locator('video').waitFor({ timeout: 5000 }).then(() => true, () => false))
  ok('partilha: a palavra-passe nunca foi num endereço', pedidos.every((x) => !/certa|errada/.test(x.url)))

  await abrir('verify', 'bom')
  ok('email: abrir o link não gasta o token', (await espera('Confirmar')) && !pedidos.some((x) => x.url.includes('email-verifications')))
  const frases = new Set()
  for (const token of ['velho', 'mudou', 'mau', 'muitos']) {
    await abrir('verify', token)
    await principal.click()
    frases.add(await p.locator('.dx-alert--danger').textContent())
  }
  ok('email: quatro recusas, quatro frases', frases.size === 4)
  demora = 300
  await abrir('verify', 'bom')
  const antes = pedidos.length
  await principal.click()
  ok('email: ocupado enquanto espera', (await principal.isDisabled()) && (await principal.getAttribute('aria-busy')) === 'true')
  await principal.click({ force: true }).catch(() => {})
  await p.locator('.dx-alert--success').waitFor()
  demora = 0
  ok('email: um só pedido', pedidos.length === antes + 1)
  ok('email: o endereço é texto', (await espera('<i>ana</i>@b.test')) && (await p.locator('.dx-alert i').count()) === 0)
  await principal.click()
  ok('email: continua para o início', (await foi()) === 'home')

  const nova = p.locator('#repor-nova')
  const outra = p.locator('#repor-confirmar')
  await abrir('reset', 'velho')
  await nova.fill('uma-boa-1')
  await outra.fill('uma-boa-2')
  let feitos = pedidos.length
  await principal.click()
  await p.locator('.dx-alert--danger').waitFor()
  ok('reposição: duas diferentes não chegam ao servidor', pedidos.length === feitos)
  await nova.fill('curta')
  await outra.fill('curta')
  await principal.click()
  ok('reposição: curta demais pára no browser', pedidos.length === feitos && (await nova.evaluate((e) => e.validity.tooShort)))
  frases.clear()
  for (const token of ['velho', 'mau', 'odoo', 'fraca']) {
    await abrir('reset', token)
    await nova.fill('uma-boa-1')
    await outra.fill('uma-boa-1')
    await principal.click()
    frases.add(await p.locator('.dx-alert--danger').textContent())
  }
  ok('reposição: quatro recusas, quatro frases, e o campo fica', frases.size === 4 && (await nova.inputValue()) === 'uma-boa-1')
  await abrir('reset', 'bom')
  await nova.fill('uma-boa-1')
  await outra.fill('uma-boa-1')
  await outra.press('Enter')
  await p.locator('.dx-alert--success').waitFor()
  ok('reposição: feita, e o campo sai do ecrã', (await nova.count()) === 0)
  await principal.click()
  ok('reposição: continua para a entrada', (await foi()) === 'login')

  await abrir('invite', 'mau')
  await principal.click()
  ok('convite: a recusa vê-se e pode tentar-se de novo', (await p.locator('.dx-alert--danger').waitFor().then(() => true)) && (await principal.isEnabled()))
  await abrir('invite', 'bom')
  await principal.click()
  await p.waitForFunction(() => window.went.at(-1) === 'accepted', null, { timeout: 5000 }).catch(() => {})
  ok('convite: aceite', (await foi()) === 'accepted')

  await p.evaluate(() => window.leave())
  ok('desmontar limpa o ecrã', (await p.locator('#app > *').count()) === 0)
  ok('zero violações da CSP e zero erros', queixas.length === 0, queixas.join(' | '))
} finally {
  await navegador.close()
  srv.close()
  rmSync(PASTA, { recursive: true, force: true })
}
console.log(falhas ? `\n${falhas} falha(s)` : '\nTudo certo')
process.exit(falhas ? 1 : 0)
