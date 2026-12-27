#!/usr/bin/env node
// Ver uma emissão ao vivo (página em dxjs), num Chromium a sério e com HLS a
// sério: um ffmpeg escreve a playlist com os MESMOS argumentos do servidor.
//
// O que se prova: espera → vídeo a andar → som → uma autorização nova não
// recomeça o vídeo → o ffmpeg reinicia e a imagem continua → uma emissão nova
// troca de leitor → fim → link inexistente e só para membros → desmontar pára
// tudo. E que nada disto viola a CSP de produção.
//
// Um Chromium sem H.264 não toca a imagem: aí prova-se o resto, e diz-se.
//
//   node web/e2e/live-dxjs.mjs      (precisa de ffmpeg; nem servidor nem conta)
import { chromium } from '@playwright/test'
import { execFileSync, spawn } from 'node:child_process'
import { createServer } from 'node:http'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { dirname, extname, join } from 'node:path'

const AQUI = dirname(fileURLToPath(import.meta.url))
let falhas = 0
const ok = (n, c, d = '') => {
  console.log(`${c ? '  ok  ' : ' FALHA'}  ${n}${d ? `  — ${d}` : ''}`)
  if (!c) falhas++
}

const PASTA = mkdtempSync(join(tmpdir(), 'dx-live-'))
execFileSync(
  join(AQUI, '../node_modules/.bin/esbuild'),
  [join(AQUI, 'live-dxjs.entry.ts'), '--bundle', '--splitting', '--format=esm', '--jsx=automatic', '--define:import.meta.env.DEV=false', '--log-level=error', `--outdir=${PASTA}`],
  { stdio: 'inherit' },
)

/** Emite como o `broadcast.rs` (`hls_output`), em tempo real. */
function emitir(run) {
  const dir = join(PASTA, run)
  mkdirSync(dir, { recursive: true })
  const p = spawn(
    'ffmpeg',
    ['-hide_banner', '-loglevel', 'error', '-re', '-f', 'lavfi', '-i', 'testsrc=size=640x360:rate=25', '-re', '-f', 'lavfi', '-i', 'sine=frequency=440',
      '-c:v', 'libx264', '-preset', 'ultrafast', '-pix_fmt', 'yuv420p', '-g', '50', '-c:a', 'aac', '-b:a', '128k', '-ar', '44100',
      '-f', 'hls', '-hls_time', '2', '-hls_list_size', '8', '-hls_delete_threshold', '6',
      '-hls_flags', 'delete_segments+append_list+independent_segments+temp_file',
      '-hls_segment_filename', join(dir, 'seg_%d.ts'), join(dir, 'index.m3u8')],
    { stdio: ['pipe', 'ignore', 'inherit'] },
  )
  return { parar: () => new Promise((r) => (p.once('exit', r), p.stdin.write('q'))), matar: () => new Promise((r) => (p.once('exit', r), p.kill('SIGKILL'))) }
}

const estado = { http: 200, state: 'waiting', run: '' }
let assinatura = 0
let pedidos = 0
const CSP =
  "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self' blob:; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; connect-src 'self'; object-src 'none'"
const srv = createServer((q, r) => {
  pedidos++
  if (q.url === '/api/live/0a1b') {
    r.writeHead(estado.http, { 'content-type': 'application/json' })
    if (estado.http !== 200) return r.end('{"error":"x"}')
    // A assinatura muda a cada resposta, como numa página da organização.
    const playlist_url = estado.state === 'live' ? `/api/live/0a1b/hls/${++assinatura}-ab/${estado.run}/index.m3u8` : undefined
    return r.end(JSON.stringify({ title: '<b>Aula</b> aberta', state: estado.state, playlist_url }))
  }
  const hls = q.url.match(/^\/api\/live\/0a1b\/hls\/[^/]+\/([a-z0-9]+)\/(index\.m3u8|seg_\d+\.ts)$/)
  if (hls) {
    const f = join(PASTA, hls[1], hls[2])
    if (!existsSync(f)) return r.writeHead(404).end()
    r.writeHead(200, { 'content-type': hls[2].endsWith('.ts') ? 'video/mp2t' : 'application/vnd.apple.mpegurl' })
    return r.end(readFileSync(f))
  }
  if (extname(q.url) === '.js') {
    r.writeHead(200, { 'content-type': 'text/javascript' })
    return r.end(readFileSync(join(PASTA, q.url.slice(1))))
  }
  r.writeHead(200, { 'content-type': 'text/html', 'content-security-policy': CSP })
  r.end('<!doctype html><meta charset="utf-8"><title>x</title><main id="app"></main><script type="module" src="/live-dxjs.entry.js"></script>')
}).listen(0)

const navegador = await chromium.launch()
let emissao
try {
  const p = await (await navegador.newContext({ locale: 'pt-AO' })).newPage()
  const queixas = []
  p.on('console', (m) => m.type() === 'error' && !/40[14]/.test(m.text()) && queixas.push(m.text()))
  p.on('pageerror', (e) => queixas.push(String(e)))
  const espera = (texto) => p.getByText(texto).first().waitFor({ timeout: 5000 }).then(() => true, () => false)
  const quando = (f, arg, timeout = 15000) => p.waitForFunction(f, arg, { timeout }).then(() => true, () => false)
  /** O vídeo avança `s` segundos a partir de agora. */
  const anda = async (s) => {
    const t0 = await p.evaluate(() => document.querySelector('video')?.currentTime ?? -1)
    return quando(([t, d]) => (document.querySelector('video')?.currentTime ?? -1) >= t + d, [Math.max(t0, 0), s])
  }

  await p.goto(`http://127.0.0.1:${srv.address().port}/`)
  ok('antes de começar, diz que se espera', await espera('A emissão ainda não começou'))
  ok('o título é texto, nunca HTML', (await espera('<b>Aula</b> aberta')) && (await p.locator('h1 b').count()) === 0)

  const h264 = await p.evaluate(() => MediaSource.isTypeSupported('video/mp4;codecs="avc1.42E01E,mp4a.40.2"'))
  // «Ao vivo» chega antes do primeiro segmento, como no servidor real.
  Object.assign(estado, { state: 'live', run: 'a1' })
  ok('o vídeo aparece sozinho', await quando(() => !!document.querySelector('video')))
  emissao = emitir('a1')
  ok('mostra o selo «Ao vivo»', await espera('Ao vivo'))

  if (!h264) {
    console.log(' AVISO  este Chromium não toca H.264: a imagem e o reinício NÃO foram provados.')
  } else {
    ok('a imagem anda, mesmo tendo chegado antes do primeiro segmento', await anda(2))
    ok('tem o tamanho da emissão', await p.evaluate(() => document.querySelector('video').videoWidth === 640))

    ok('arranca sem som', await p.evaluate(() => document.querySelector('video').muted))
    await p.getByRole('button', { name: 'Ligar o som' }).click()
    ok('o botão liga o som e desaparece', (await quando(() => !document.querySelector('video').muted)) && (await quando(() => !document.querySelector('.pub-live__som'))))

    await p.evaluate(() => (window.leitor = document.querySelector('video')))
    const antes = assinatura
    ok('uma autorização nova não recomeça o vídeo', (await anda(2)) && assinatura > antes + 1 && (await p.evaluate(() => window.leitor === document.querySelector('video'))), `${assinatura - antes} respostas`)

    // O ffmpeg morre a meio e o supervisor levanta outro na mesma pasta.
    await emissao.matar()
    emissao = emitir('a1')
    ok('o ffmpeg reinicia e a imagem continua', await anda(10))

    // Outra emissão no mesmo link.
    await emissao.parar()
    estado.run = 'b2'
    emissao = emitir('b2')
    await quando(() => window.leitor !== document.querySelector('video'))
    ok('uma emissão nova troca de leitor e anda', await anda(2))
    ok('e respeita o som que a pessoa escolheu', await p.evaluate(() => !document.querySelector('video').muted))

    estado.state = 'ended'
    await emissao.parar()
    emissao = undefined
    ok('no fim, vê-se até ao último segundo e depois diz que terminou', (await p.locator('video').count()) === 1 && (await quando(() => !document.querySelector('video'), null, 25000)) && (await espera('A emissão terminou')))
  }

  await p.evaluate(() => window.unmount())
  await p.waitForTimeout(300)
  const parados = pedidos
  await p.waitForTimeout(2500)
  ok('desmontar pára o leitor e as perguntas', pedidos === parados && (await p.locator('#app > *').count()) === 0, `${pedidos - parados} pedidos`)

  estado.http = 404
  await p.reload()
  ok('um link errado di-lo', await espera('Emissão não encontrada'))
  estado.http = 401
  await p.reload()
  ok('só para membros: pede sessão', await espera('Só para membros da organização'))
  await p.getByRole('button', { name: 'Iniciar sessão' }).click()
  ok('e leva a entrar', await p.evaluate(() => window.signedIn === true))
  ok('zero violações da CSP e zero erros', queixas.length === 0, queixas.join(' | '))
} finally {
  await emissao?.matar()
  await navegador.close()
  srv.close()
  rmSync(PASTA, { recursive: true, force: true })
}
console.log(falhas ? `\n${falhas} falha(s)` : '\nTudo certo')
process.exit(falhas ? 1 : 0)
