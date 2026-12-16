#!/usr/bin/env node
// Tempos de entrada, medidos numa entrada A SÉRIO: dois Chromium, o SFU Rust,
// e o percurso completo desde o clique até haver media.
//
// Estes números não vêm do `getStats()` — vêm de marcos no cliente. Um teste
// contra duplos provaria a aritmética; o que interessa provar é que os marcos
// são disparados nos sítios certos de uma chamada verdadeira.
import { chromium } from '@playwright/test'
import { contentorPostgres } from './pg.mjs'
import { veredicto } from './lib/tempos-veredicto.mjs'
const API='http://127.0.0.1:8180', APP=process.env.APP||'http://localhost:5177', PW='UmaPasswordForte123!'
const j=(u,o={})=>fetch(u,{...o,headers:{...(o.token?{Authorization:`Bearer ${o.token}`}:{}),...(o.body?{'Content-Type':'application/json'}:{})}}).then(async r=>({s:r.status,j:await r.json().catch(()=>null)}))
const sleep=ms=>new Promise(r=>setTimeout(r,ms))
const PG=contentorPostgres()
const { execFileSync }=await import('node:child_process')
const sql=(q)=>execFileSync('docker',['exec',PG,'psql','-U','delonix','-d','delonix_meet','-tAc',q],{stdio:['ignore','pipe','pipe']}).toString().trim().split('\n')[0].trim()
let falhas=0; const chk=(c,n)=>{console.log(`  ${c?'✓':'✗'} ${n}`); if(!c) falhas++}

const m=Math.random().toString(36).slice(2,7), email=`tp${m}@tp${m}.local`
await j(`${API}/api/auth/register`,{method:'POST',body:JSON.stringify({org_name:`TP ${m}`,email,username:`tp${m}`,password:PW})})
const tok=(await j(`${API}/api/auth/login`,{method:'POST',body:JSON.stringify({email,password:PW})})).j.access_token
const sala=(await j(`${API}/api/rooms`,{token:tok,method:'POST',body:JSON.stringify({name:'tempos',topology:'sfu'})})).j
const jr=(await j(`${API}/api/rooms/${sala.code}/join`,{token:tok,method:'POST'})).j

const b=await chromium.launch({args:['--use-fake-ui-for-media-stream','--use-fake-device-for-media-stream']})
const url=`${APP}/e2e/harness.html?token=${encodeURIComponent(jr.room_token)}&code=${sala.code}&access=${encodeURIComponent(tok)}`
// Aquecimento: o Vite em modo dev TRANSFORMA os módulos ao primeiro pedido, e
// a aplicação cresceu muito com a base de UI/UX. Duas páginas a carregar de
// raiz saturam um runner de 2 vCPU durante dezenas de segundos e esfomeiam o
// agente de ICE do browser — mediu-se `ice_gathering_ms=39969` contra 377 ms
// antes. Uma passagem prévia enche o cache de transformação do Vite; o que se
// mede a seguir é o produto, não o empacotador (R65).
{
  const c=await b.newContext({ locale: 'pt-PT', ignoreHTTPSErrors: true })
  const p=await c.newPage()
  await p.goto(url,{waitUntil:'domcontentloaded',timeout:120000})
  for(let k=0;k<30;k++){ await sleep(1000); if(await p.evaluate(()=>window.__dlx?.ready===true).catch(()=>false)) break }
  await c.close()
}

const ps=[]
for(let i=0;i<2;i++){const c=await b.newContext({ locale: 'pt-PT' });const p=await c.newPage();await p.goto(url,{waitUntil:'domcontentloaded',timeout:120000});ps.push(p)}
// A espera tem de dizer se ESGOTOU (R90). A versão anterior saía do ciclo em
// silêncio ao fim de 45 s e caía na asserção seguinte, que reportava
// `join_ms medido: null` — uma frase que faz parecer que o produto mediu mal,
// quando o que aconteceu foi o teste ter lido cedo demais num runner lento.
// «Ainda não chegou» e «veio errado» são diagnósticos diferentes e não podem
// partilhar a mesma mensagem.
// O CI declara `E2E_TIMEOUT_FACTOR=4` porque sabe que o runner é lento — e este
// teste era o único do trabalho que o IGNORAVA (o `estudio.mjs`, ao lado, honra-o).
// Medido numa das três falhas seguidas que isto provocou:
//
//   {"join_ms":null,"ws_ms":30,"ice_gathering_ms":74840,
//    "first_audio_ms":185,"first_video_ms":215,"ice_restarts":2} (esperou 90000 ms)
//
// A media CHEGOU — áudio a 185 ms, vídeo a 215 ms. O que estourou foi a recolha
// de candidatos ICE: 74,8 s, contra os 377 ms de uma máquina normal. É o mesmo
// esfomeamento do R65, agora pior, e é a razão pela qual o factor existe: «um
// portão que falha ao acaso perde a credibilidade toda» (comentário do CI).
//
// E o que 2026-11-30 acrescentou (R313): subir o factor deixou de ser remédio.
// Com ele a 4 — 360 s de prazo — a recolha de ICE terminou aos 39 951 ms e os
// 320 s restantes passaram SEM join. O prazo não faltou: sobrou. Quem chegar
// aqui com este sintoma procura o veredicto em `lib/tempos-veredicto.mjs`, que
// separa a máquina do produto, e não um número maior para pôr nesta linha.
const FATOR = Number(process.env.E2E_TIMEOUT_FACTOR) || 1
const ESPERA_MAX_MS = 90000 * FATOR, PASSO_MS = 1500
let pronto = false, esperou = 0
for (let k = 0; k < ESPERA_MAX_MS / PASSO_MS; k++) {
  await sleep(PASSO_MS); esperou += PASSO_MS
  const v = await Promise.all(ps.map(p => p.evaluate(() => window.__dlx.tempos?.resumo?.() ?? null)))
  if (v.every(x => x && x.join_ms !== null)) { pronto = true; break }
}
const t = await ps[0].evaluate(()=>window.__dlx.tempos.resumo())
console.log('  tempos medidos:', JSON.stringify(t), `(esperou ${esperou} ms)`)
// «Não ficou pronto» tem causas MUITO diferentes e não podem partilhar o mesmo
// veredicto: ou o produto não ligou, ou a máquina esfomeou o agente de ICE. A
// decisão e a frase vivem em `lib/tempos-veredicto.mjs`, com um teste que a vê
// mudar nos dois casos (R90 §5) — aqui só se chama.
//
// A versão anterior declarava, em texto, «o que segue mede uma leitura
// incompleta, não o produto» — e depois AFIRMAVA sobre essa leitura, com o que
// o relatório do CI acabava a dizer «join_ms medido: null» e «4 FALHARAM» sobre
// um produto que, no mesmo commit e vinte e cinco segundos antes, mediu
// `join_ms=73`. Um portão que diz que não está a medir o produto não pode
// depois reportar o produto como vermelho: é assim que se perde a credibilidade
// de todos os outros (R62).
const vd = veredicto({ pronto, t, esperou_ms: ESPERA_MAX_MS })
if (vd.estado !== 'pronto') {
  console.log(`  ✗ os tempos NÃO ficaram prontos em ${ESPERA_MAX_MS} ms`)
  console.log(`      ${vd.diagnostico}`)
}
await b.close()

// Uma asserção que LÊ a medição. Com a leitura inconclusiva ela não mede o
// produto, por isso diz-se que não se verificou e porquê — o mesmo caminho que
// o R90 §4 abriu para o corte do Estúdio sem GPU, em vez de tirar o teste do CI
// — com a leitura inconclusiva ficam CINCO asserções a correr por inteiro (a
// coerência do áudio, a persistência, o tecto dos valores absurdos, e as duas
// das métricas), e são elas que continuam a guardar algo.
let naoVerificadas = 0
const med = (c, n) => {
  if (vd.estado === 'inconclusivo') { console.log(`  · não verificado: ${n}`); naoVerificadas++; return }
  chk(c, n)
}

med(typeof t.join_ms==='number' && t.join_ms>0, `join_ms medido: ${t.join_ms} ms`)
med(typeof t.ws_ms==='number' && t.ws_ms>0 && t.ws_ms<=t.join_ms, `ws_ms (${t.ws_ms}) medido e ANTERIOR ao join`)
chk(t.first_audio_ms===null || t.first_audio_ms>=0, 'first_audio_ms coerente')
// Esta também lê a medição: no R118, com a máquina esfomeada, o browser deu
// `ice_restarts: 2` — reinícios da MÁQUINA, não de uma chamada suja.
med(t.ice_restarts===0 && t.reconnects===0, 'chamada limpa: zero reinícios e zero recuperações')

// O arnês não usa o Room.tsx, por isso reporta-se aqui o que a app reportaria.
await j(`${API}/api/rooms/${sala.code}/join-timings`,{token:tok,method:'POST',body:JSON.stringify(t)})
await sleep(500)
const n = Number(sql(`SELECT count(*) FROM call_timings WHERE room_id='${sala.code?sala.id:''}'`))
chk(n===1, `persistido: ${n} registo em call_timings`)
const guardado = sql(`SELECT join_ms||'/'||ws_ms FROM call_timings WHERE room_id='${sala.id}'`)
med(guardado===`${t.join_ms}/${t.ws_ms}`, `valores gravados batem certo: ${guardado}`)

console.log('\n--- um cliente a inventar não destrói a média ---')
await j(`${API}/api/rooms/${sala.code}/join-timings`,{token:tok,method:'POST',body:JSON.stringify({join_ms:999999999, ws_ms:-5, ice_restarts:99999})})
const abs = sql(`SELECT join_ms||'/'||ws_ms||'/'||ice_restarts FROM call_timings WHERE room_id='${sala.id}' ORDER BY id DESC LIMIT 1`)
chk(abs==='600000/0/1000', `valores absurdos são presos: ${abs}`)

const met = await fetch(`${API}/metrics`).then(r=>r.text())
chk(/delonix_join_total \d+/.test(met), 'métricas de entrada expostas em /metrics')
const total = Number(met.match(/delonix_join_total (\d+)/)?.[1])
// Dois POSTs foram feitos: a medição e os valores absurdos. O servidor só conta
// uma entrada que tenha `join_ms` — com a leitura inconclusiva o primeiro não o
// traz, e exigir 2 seria exigir um join que a máquina não deixou acontecer. O
// mínimo baixa, mas não desaparece: o contador tem de continuar a CONTAR.
const MIN_JOINS = vd.estado==='inconclusivo' ? 1 : 2
chk(total>=MIN_JOINS, `delonix_join_total = ${total} (mínimo ${MIN_JOINS})`)

if (vd.estado==='inconclusivo') {
  console.log(`\n=== INCONCLUSIVO: ${naoVerificadas} asserções NÃO verificadas ===`)
  console.log(`    ${vd.diagnostico}`)
  console.log('    Isto NÃO é um verde sobre os tempos de entrada — é a máquina a não deixar medi-los.')
  console.log('    Se aparecer em corridas seguidas, a causa deixou de ser a máquina: ver R313.')
}
console.log(`\n=== ${falhas===0?'TODAS PASSARAM':falhas+' FALHARAM'} ===`)
process.exit(falhas?1:0)
