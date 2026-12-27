#!/usr/bin/env node
// O LINK PRÓPRIO, ponta a ponta e com media a sério: o Estúdio codifica H.264,
// o servidor reparte, e ao MESMO TEMPO um servidor RTMP recebe e um espectador
// SEM CONTA vê a emissão no link. Depois cai o RTMP e o link continua.
//
// É a prova de «emitir para o nosso link e para o YouTube em simultâneo» — com
// um receptor RTMP local no lugar do YouTube, que não se prova aqui.
//
// Precisa de ffmpeg no servidor e nesta máquina, e de um servidor que aceite
// este destino local:  OUTBOUND_ALLOW_HOSTS=127.0.0.1
//
// Uso:  BASE=http://127.0.0.1:8180 node web/e2e/directo-link-proprio.mjs
import { chromium } from '@playwright/test'
import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync, statSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { criarConta, entrar } from './sessao.mjs'

const BASE = process.env.BASE ?? 'http://127.0.0.1:5180'
const API = process.env.API ?? BASE
const PORTA = Number(process.env.RTMP_PORT ?? 19350)
let falhas = 0
const ok = (n, c, d = '') => { console.log(`${c ? '  ok  ' : ' FALHA'}  ${n}${d ? `  — ${d}` : ''}`); if (!c) falhas++ }

const PASTA = mkdtempSync(join(tmpdir(), 'dlx-rtmp-'))
const ficheiro = join(PASTA, 'recebido.flv')
const tamanho = () => { try { return statSync(ficheiro).size } catch { return 0 } }
const receptor = spawn('ffmpeg', ['-hide_banner', '-loglevel', 'error', '-listen', '1', '-i', `rtmp://127.0.0.1:${PORTA}/live/k-1`, '-c', 'copy', '-flush_packets', '1', '-y', ficheiro], { stdio: 'ignore' })

const browser = await chromium.launch({ args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream'] })
try {
  const conta = await criarConta(API, 'link')
  const ctx = await browser.newContext({ locale: 'pt-PT', viewport: { width: 1440, height: 900 }, permissions: ['camera', 'microphone'] })
  const page = await ctx.newPage()
  const erros = []
  page.on('pageerror', (e) => erros.push(`estúdio: ${e.message.slice(0, 140)}`))
  await entrar(page, BASE, conta)
  await page.goto(`${BASE}/#/studio`)
  await page.waitForSelector('[data-studio="canvas"]', { timeout: 20000 })
  const painel = page.locator('[data-studio="directo"]')

  await painel.locator('[data-studio="pagina-criar"]').click()
  const link = await painel.locator('[data-studio="pagina-link"]').textContent({ timeout: 5000 })
  ok('um clique cria o link próprio', /\/#\/live\/[a-f0-9]{20}$/.test(link ?? ''), link)

  await painel.locator('[data-studio="destino-adicionar"]').click()
  await page.locator('[data-studio="destino-form"] [data-studio="destino-url"]').fill(`rtmp://127.0.0.1:${PORTA}/live`)
  await page.locator('[data-studio="destino-form"] [data-studio="destino-chave"]').fill('k-1')
  await page.locator('[data-studio="destino-guardar"]').click()
  await page.locator('[data-studio-grupo="imagem"] [data-studio="camara"]').click()
  await page.waitForTimeout(1200)

  // O espectador: outro browser, sem conta, à espera antes de começar.
  const publico = await (await browser.newContext({ locale: 'pt-PT' })).newPage()
  publico.on('pageerror', (e) => erros.push(`espectador: ${e.message.slice(0, 140)}`))
  await publico.goto(link.replace(/^https?:\/\/[^/]+/, BASE))
  ok('o espectador sem conta espera pela emissão', await publico.getByText('A emissão ainda não começou').waitFor({ timeout: 8000 }).then(() => true, () => false))

  await painel.locator('[data-studio="ir-para-o-ar"]').click()
  const fase = await page.waitForSelector('[data-studio="no-ar"], [data-studio="directo-erro"]', { state: 'attached', timeout: 25000 }).then((h) => h.getAttribute('data-studio'), () => null)
  ok('vai para o ar', fase === 'no-ar', fase === 'no-ar' ? '' : ((await painel.locator('[data-studio="directo-erro"]').textContent().catch(() => '')) ?? ''))

  const avanca = async (s) => {
    const t0 = await publico.evaluate(() => document.querySelector('video')?.currentTime ?? 0)
    return publico.waitForFunction(([t, d]) => (document.querySelector('video')?.currentTime ?? -1) >= t + d, [t0, s], { timeout: 30000 }).then(() => true, () => false)
  }
  ok('o espectador vê a imagem andar', await avanca(3))
  const v = await publico.evaluate(() => { const e = document.querySelector('video'); return { l: e.videoWidth, a: e.videoHeight, atraso: e.seekable.length ? e.seekable.end(0) - e.currentTime : -1 } })
  ok('com o tamanho do Estúdio', v.l === 1920 && v.a === 1080, `${v.l}×${v.a}, ${v.atraso.toFixed(1)} s atrás da ponta`)
  const antes = tamanho()
  const [, ] = [await avanca(2)]
  ok('e ao MESMO TEMPO o RTMP recebe', tamanho() > antes && antes > 0, `${antes} → ${tamanho()} bytes`)

  receptor.kill('SIGKILL')
  ok('o RTMP cai e o Estúdio di-lo', await painel.locator('[data-studio="destino-retry"]').waitFor({ timeout: 20000 }).then(() => true, () => false))
  ok('e o link continua', await avanca(6))
  await page.screenshot({ path: join(tmpdir(), 'link-proprio-estudio.png') })
  await publico.screenshot({ path: join(tmpdir(), 'link-proprio-espectador.png') })

  await painel.locator('[data-studio="sair-do-ar"]').click()
  ok('no fim, o espectador fica a saber', await publico.getByText('A emissão terminou').waitFor({ timeout: 40000 }).then(() => true, () => false))
  ok('sem erros de página', erros.length === 0, erros.join(' | '))
} finally {
  receptor.kill('SIGKILL')
  await browser.close()
  rmSync(PASTA, { recursive: true, force: true })
}
console.log(falhas ? `\n${falhas} falha(s)` : '\nTudo certo')
process.exit(falhas ? 1 : 0)
