# ADR-0033 — A sala mostra-se dentro de outro produto, e entra-se nela por bilhete

**Estado:** **Proposto** a 2026-12-27; por confirmar pelo dono. ·
**Assenta em:** [ADR-0006](0006-backend-enterprise-contextos-edicoes-e-entrega.md) (a API v1), [ADR-0017](0017-admissao-por-capacidade.md) (admissão), R170 (chaves `dlx_` com escopos). ·
**Do outro lado:** o ADR 0098 do Delonix 360.

## Contexto

O Delonix 360 abria as reuniões numa janela do Meet, com uma segunda sessão. O dono pediu para não ser preciso sair do 360, com o Meet a continuar um serviço à parte, que se instala e se vende sozinho, e com os dois a falarem só por API, em *zero trust*.

Havia três caminhos:

| Caminho | Porque sim ou não |
|---|---|
| O 360 desenha a sua própria sala sobre o `/ws` | Duas salas para manter (SFU, legendas, quadro, salas simultâneas). O protocolo da sala passava a contrato público. **Não.** |
| Embeber o Meet com a sessão do Meet | O cookie de uma conta inteira dentro da página de outro produto, e os browsers bloqueiam cookies de terceiros. **Não.** |
| Embeber **só a sala**, com uma credencial que só abre essa sala | Uma sala só, e nada da conta passa para a moldura. **Sim.** |

## Decisão

1. **Uma página só, `/embed`.** Só ela se deixa mostrar, e só pelas origens de `EMBED_ORIGINS`. Vazio, que é a omissão, ninguém a mostra e nenhum bilhete se emite. O resto da web continua a recusar.
2. **Entra-se por bilhete.** O servidor do outro produto pede-o em `POST /api/v1/rooms/{code}/entry-tickets` com a chave da organização. O bilhete é para uma pessoa, uma sala e uma origem; vive 60 segundos; serve uma vez; só o hash se guarda.
3. **O escopo é próprio, `entry:issue`,** porque deixa agir em nome de uma pessoa. É o único que não vem na omissão: quem o quer pede-o, e uma chave antiga não o ganha.
4. **O bilhete dá um token daquela sala, não uma sessão.** `POST /api/entry` devolve um token de sala com `embed: true`: sem access token, sem cookie, sem refresh. Abre o `/ws` daquela sala e as rotas dela que levam `RoomCaller` (conversa, acta, sala de espera, tradução de legendas, medições). Tudo o resto responde 401.
5. **Volta-se a autorizar enquanto a chamada dura.** O token vale minutos (`ROOM_TOKEN_TTL_SECS`). Antes do fim, a página pede outro bilhete, e o outro servidor decide outra vez. Se ele recusar, a pessoa sai da reunião.
6. **O bilhete viaja por `postMessage`**, nunca no endereço, onde ficava em registos e no histórico. A página fixa a origem do primeiro pedido e ignora as outras. O protocolo está em `web/src/embebida.ts`.

## Consequências

- **Uma falha no servidor do 360 não abre contas do Meet:** com a chave entra-se em salas da organização dela, com o nome das pessoas dela, e nada mais. É poder a sério, e por isso a chave guarda-se selada e revoga-se em `DELETE /api/orgs/{id}/api-keys/{key_id}`.
- **Numa renovação recusada, o corte leva até a validade do token.** Não é instantâneo.
- **No k8s, o nginx não sabe a lista das origens:** deixa mostrar `/embed` a qualquer página. Sem bilhete ela não abre nada, e o bilhete está preso a uma origem da lista.
- **O que precisa da conta não existe na sala embebida:** gravar para a conta e o que mais usar uma rota sem `RoomCaller`. Quem precisar abre a reunião no Meet.
