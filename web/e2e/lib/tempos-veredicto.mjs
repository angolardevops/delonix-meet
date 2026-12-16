// O VEREDICTO de uma medição de tempos de entrada: a leitura chegou, ficou
// INCONCLUSIVA porque a máquina esfomeou o agente de ICE do browser, ou o
// produto não ligou. São três coisas, e o `tempos.mjs` tratava-as como uma.
//
// Vive num módulo próprio, fora de `web/e2e/`, por duas razões: a regra
// chama-se, não se copia, e um veredicto só é crível com um teste que o veja
// mudar nos dois casos — foi o que o R90 §5 deixou escrito depois de uma dica
// apontar o remédio errado. O ficheiro é PURO: não espera, não lê rede, não
// toca em processos.
//
// A linhagem desta medição, que é o que justifica o limiar:
//   R65  — `ice_gathering_ms=39969` contra 377 ms: o Vite em dev a saturar um
//          runner de 2 vCPU. Resposta: passagem de aquecimento.
//   R90 §3 — a espera esgotava em silêncio e a asserção seguinte dizia
//          «join_ms medido: null», que se lê como «o produto mediu mal».
//   R118 — `ice_gathering_ms=74840` com a media a chegar aos 185 ms. Resposta:
//          honrar o `E2E_TIMEOUT_FACTOR`.
// Em 2026-11-30, com o aquecimento feito e o factor a 4 (360 s), deu outra vez:
//   {"join_ms":null,"ws_ms":45,"ice_gathering_ms":39951,
//    "first_audio_ms":null,"first_video_ms":null,...} (esperou 360000 ms)
// Dessa vez a media NÃO chegou — e a dica herdada do R118 afirmava «A media
// chegou (áudio null ms, vídeo null ms)» e mandava subir o factor, quando a
// recolha de ICE terminou aos 40 s e os 320 s restantes passaram sem join.
// Mais prazo não liga nada: a dica apontava para o sítio errado.

/**
 * Acima disto a recolha de candidatos ICE não é lentidão, é esfomeamento.
 *
 * Nas corridas VERDES do CI (`Isolamento, MFA, gravação e drain`, quatro
 * medições entre 2026-10-18 e 2026-12-01) a recolha deu 21, 27, 63 e 185 ms, e
 * a leitura ficou pronta na PRIMEIRA sondagem de 1500 ms. As corridas
 * esfomeadas deram 39 951, 39 969 e 74 840 ms. Entre 185 ms e 10 s há 54× de
 * folga: um produto que genuinamente não liga numa máquina sã fica ABAIXO do
 * limiar e continua a dar vermelho, que é a propriedade que torna isto
 * aceitável.
 */
export const ICE_ESFOMEADO_MS = 10_000

/**
 * @param {{pronto: boolean, t: Record<string, number|null>, esperou_ms: number}} leitura
 * @returns {{estado: 'pronto'|'inconclusivo'|'partido', diagnostico: string}}
 */
export function veredicto({ pronto, t, esperou_ms }) {
  if (pronto) return { estado: 'pronto', diagnostico: '' }

  const ice = typeof t?.ice_gathering_ms === 'number' ? t.ice_gathering_ms : null

  // Sem a assinatura do esfomeamento, «não ficou pronto» é o produto. Inclui o
  // caso de a recolha NÃO ter terminado: aí não se sabe de quem é a culpa, e um
  // vermelho sobre uma causa não estabelecida é mais honesto do que um verde.
  if (ice === null || ice <= ICE_ESFOMEADO_MS) {
    return {
      estado: 'partido',
      diagnostico:
        `a recolha de ICE ${ice === null ? 'NÃO terminou' : `levou ${ice} ms`} e o join não chegou ` +
        `em ${esperou_ms} ms. Sem a assinatura do esfomeamento (recolha acima de ${ICE_ESFOMEADO_MS} ms) ` +
        `isto conta como o PRODUTO a não ligar — investiga o cliente e o SFU, não a máquina.`,
    }
  }

  // A media DERIVA-SE do que se mediu. A dica anterior afirmava que ela tinha
  // chegado e imprimia `null` ao lado — uma frase que não mede o que diz.
  const audio = typeof t.first_audio_ms === 'number'
  const video = typeof t.first_video_ms === 'number'
  const media =
    audio || video
      ? `a media CHEGOU (áudio ${audio ? `${t.first_audio_ms} ms` : 'não'}, ` +
        `vídeo ${video ? `${t.first_video_ms} ms` : 'não'})`
      : 'a media NÃO chegou (nem áudio nem vídeo)'
  const folga = Math.max(0, esperou_ms - ice)

  return {
    estado: 'inconclusivo',
    diagnostico:
      `a recolha de ICE levou ${ice} ms (nas corridas verdes do CI: 21–185 ms) e ${media}. ` +
      `Esperar mais NÃO resolve: a recolha terminou e sobraram ${folga} ms dos ${esperou_ms} ms ` +
      `sem join. É a MÁQUINA a esfomear o agente de ICE, não o produto (R65, R118).`,
  }
}
