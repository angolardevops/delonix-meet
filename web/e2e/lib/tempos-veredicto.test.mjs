// «A dica passou a depender do estado observado, com teste que a vê mudar nos
// dois casos» — R90 §5. Este é esse teste, para o veredicto do `tempos.mjs`.
//
// O que ele guarda é uma só propriedade, e é a que torna aceitável um portão
// que não fica vermelho: o esfomeamento da máquina e o produto a não ligar têm
// de cair em ESTADOS DIFERENTES, com a fronteira medida e não assumida.
import { describe, expect, it } from 'vitest'
import { ICE_ESFOMEADO_MS, veredicto } from './tempos-veredicto.mjs'

// As leituras reais que o CI produziu, não números inventados.
const CI_VERDE = {
  join_ms: 73, ws_ms: 42, ice_gathering_ms: 27,
  first_audio_ms: 758, first_video_ms: 773, ice_restarts: 0, reconnects: 0,
}
// Corrida 46511495623 (develop @ 277c4ae4, 2026-11-30): a media não chegou.
const CI_ESFOMEADO = {
  join_ms: null, ws_ms: 45, ice_gathering_ms: 39951,
  first_audio_ms: null, first_video_ms: null, ice_restarts: 0, reconnects: 0,
}
// R118: a media CHEGOU (áudio aos 185 ms) e a recolha levou 74,8 s.
const R118 = {
  join_ms: null, ws_ms: 30, ice_gathering_ms: 74840,
  first_audio_ms: 185, first_video_ms: 215, ice_restarts: 2, reconnects: 0,
}

describe('veredicto dos tempos de entrada', () => {
  it('leitura completa → pronto, sem diagnóstico', () => {
    const v = veredicto({ pronto: true, t: CI_VERDE, esperou_ms: 1500 })
    expect(v.estado).toBe('pronto')
    expect(v.diagnostico).toBe('')
  })

  it('a MÁQUINA a esfomear o ICE → inconclusivo, nunca «partido»', () => {
    const v = veredicto({ pronto: false, t: CI_ESFOMEADO, esperou_ms: 360000 })
    expect(v.estado).toBe('inconclusivo')
  })

  it('e o PRODUTO a não ligar numa máquina sã → partido, com vermelho', () => {
    // A mesma leitura incompleta, com a recolha de ICE no valor NORMAL. É o
    // caso que não se pode perder ao deixar de reportar o outro.
    const v = veredicto({
      pronto: false,
      t: { ...CI_ESFOMEADO, ice_gathering_ms: 185 },
      esperou_ms: 360000,
    })
    expect(v.estado).toBe('partido')
    expect(v.diagnostico).toMatch(/PRODUTO a não ligar/)
  })

  it('recolha que NÃO terminou conta como partido — causa não estabelecida', () => {
    const v = veredicto({
      pronto: false,
      t: { ...CI_ESFOMEADO, ice_gathering_ms: null },
      esperou_ms: 360000,
    })
    expect(v.estado).toBe('partido')
    expect(v.diagnostico).toMatch(/NÃO terminou/)
  })

  it('a fronteira é o limiar, e está do lado seguro', () => {
    const em = (ice) => veredicto({ pronto: false, t: { ...CI_ESFOMEADO, ice_gathering_ms: ice }, esperou_ms: 360000 }).estado
    expect(em(ICE_ESFOMEADO_MS)).toBe('partido')
    expect(em(ICE_ESFOMEADO_MS + 1)).toBe('inconclusivo')
    // E a folga sobre a pior corrida VERDE medida (185 ms) é de 54×.
    expect(ICE_ESFOMEADO_MS / 185).toBeGreaterThan(50)
  })

  it('a media é DERIVADA da leitura, nunca afirmada (R90 §5)', () => {
    // Era aqui que a dica mentia: dizia «A media chegou» com `null` ao lado.
    expect(veredicto({ pronto: false, t: CI_ESFOMEADO, esperou_ms: 360000 }).diagnostico)
      .toMatch(/a media NÃO chegou/)
    expect(veredicto({ pronto: false, t: R118, esperou_ms: 360000 }).diagnostico)
      .toMatch(/a media CHEGOU \(áudio 185 ms, vídeo 215 ms\)/)
  })

  it('não manda subir o prazo quando o prazo sobrou', () => {
    const v = veredicto({ pronto: false, t: CI_ESFOMEADO, esperou_ms: 360000 })
    expect(v.diagnostico).toMatch(/Esperar mais NÃO resolve/)
    expect(v.diagnostico).toMatch(/sobraram 320049 ms/)
    expect(v.diagnostico).not.toMatch(/E2E_TIMEOUT_FACTOR/)
  })
})
