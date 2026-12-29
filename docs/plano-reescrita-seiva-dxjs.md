# Plano — Delonix Meet em Seiva e dxjs

- Um ramo e um PR por fatia · Começado a 2026-12-27
- Regras do backend: [`padrao-seiva-no-delonix-meet.md`](padrao-seiva-no-delonix-meet.md)
- Ordem do backend: [ADR-0006](adr/0006-backend-enterprise-contextos-edicoes-e-entrega.md) §6

## O objectivo

Passar o Delonix Meet para o **Seiva** (backend) e o **dxjs** (frontend), sem parar o produto. Cada falha dos dois frameworks vira uma issue no repositório deles, com reprodução.

## As regras

1. **Uma fatia de cada vez, sempre a funcionar.** Nunca há uma versão nova a crescer ao lado da antiga.
2. **O contrato da API não muda.** O `check-openapi.sh` tem de dar zero diferenças.
3. **O aspecto não muda.** Uma página migrada compara-se com a antiga, pixel a pixel.
4. **O media não se reescreve.** SFU, gravação, ponte telefónica e emissão (20 848 linhas) ficam em Rust próprio. O Seiva decide o mesmo nos documentos dele.
5. **Funcionalidades novas nascem em Seiva e dxjs.** A primeira é o link próprio de emissão.
6. **Gap nos frameworks:** reproduz-se, abre-se a issue, põe-se um contorno pequeno com o número dela, e segue-se.

## Onde estamos

| | Total | Migrado |
|---|---|---|
| Contextos do backend | 6, mais os canais de TV | canais de TV e páginas de emissão, em Seiva 0.7.0 |
| Páginas | 30 | as oito públicas: estado, emissão, termos, API, partilha, convite, prova de email e reposição da palavra-passe |

## Backend

| Fase | Entrega | Depende de |
|---|---|---|
| B0 ✅ | piloto `tv_channel` nas cinco camadas | — |
| B1 ✅ | subida de 0.2.3 para 0.7.0; as camadas de dentro só conhecem o `seiva-core` | — |
| B2 ✅ | emissão com link próprio: contexto novo. Sem `UnitOfWork`: cada operação é uma só instrução SQL | — |
| B3 ✅ | `identity`, um PR por tema: chaves de API ✅, prova de email e reposição da palavra-passe ✅, MFA ✅, passkeys ✅, sessões ✅, entrada ✅ (tokens, login, registo, SSO) | — |
| B4 ✅ | `organization`: directório, convites, lugares, SCIM, papéis, pertença e dados da organização. O SQL da pertença continua só em `org.rs`, atrás de portos | — |
| B5 ✅ | `scheduling`, depois `content`. Passaram para a B6 a criação de reuniões pela API, o fim da reunião e o carregamento de gravações, porque disparam webhooks; a sala pessoal e o toque ficam para a B7 | — |
| B6 ✅ | filas, webhooks e objectos nas cinco camadas, com as peças da casa: o Seiva 0.8 usa o sqlx 0.9 e a fila dele não regista um trabalho na transacção de quem chama ([316](https://github.com/ngolacloud/seiva/issues/316)) nem reparte por organização ([317](https://github.com/ngolacloud/seiva/issues/317)); os webhooks dele assinam de outra forma, o que partia os clientes | — |
| B7 ✅ | plano de controlo de `conferencing` e `telephony`, com a sala pessoal, o toque e as filas de SMS (escolhem operadora e gastam saldo). Ficam no `signaling.rs` os controlos do anfitrião, que vivem em memória com a media; e a troca do código QR de um ramal, que confirma a pertença na transacção que muda a palavra-passe e segue com a `org.rs` | — |
| B8 | rotas geradas pelo Seiva | ADR 0065 do Seiva, [287](https://github.com/ngolacloud/seiva/issues/287) e [288](https://github.com/ngolacloud/seiva/issues/288) |

Até à B8 as rotas ficam escritas à mão. É dívida assumida, e não atrasa as outras fases.

## Frontend

A página dxjs vive dentro da moldura React por uma ilha (`web/src/dx/Island.tsx`). Quando todas as páginas de uma área estiverem migradas, migra-se a moldura.

| Fase | Entrega | Depende de |
|---|---|---|
| F0 ✅ | ponte, kit mínimo, língua reactiva, página de estado | — |
| F1 ✅ | página do espectador da emissão | B2 |
| F2 ✅ | restantes páginas públicas: termos, API, partilha, convite, prova de email, reposição da palavra-passe | — |
| F3 | entrada, início, directório, calendário | nova versão do dxjs ([88](https://github.com/ngolacloud/dxjs/issues/88)), por causa do `portal()` |
| F4 | gravações, telefonia, integrações, administração | — |
| F5 | quadros e diagramas (8 807 linhas só nos diagramas) | avaliar o `@dxjs/canvas` primeiro |
| F6 | estúdio | — |
| F7 | **sala**, a última: é onde um erro custa uma reunião | tudo o que está acima |
| F8 | tirar o React | F7 |

O `web-admin` é outra aplicação e entra depois da F4.

## O que se prova em cada fatia

- **Backend:** testes do contexto, `check-openapi.sh` sem diferenças, `check-crate-deps.sh`, catraca da arquitectura.
- **Frontend:** e2e em Chromium com CSP sem `unsafe-*`, comparação com a página antiga, as quatro línguas, ecrã a 360 px.

Exemplos: `node web/e2e/estado-dxjs.mjs` e `node web/e2e/publicas-dxjs.mjs`.

## Gaps encontrados

| Issue | Gap | O que fazemos entretanto |
|---|---|---|
| [dxjs 84](https://github.com/ngolacloud/dxjs/issues/84) | instalar um pacote `@dxjs` pode ir buscar código de outro projecto ao npm | fixar os quatro pacotes por URL da release |
| [dxjs 85](https://github.com/ngolacloud/dxjs/issues/85) | `resource()` apaga o erro a cada nova tentativa, e a falha pisca | guardar a última falha na página |
| [dxjs 86](https://github.com/ngolacloud/dxjs/issues/86) | o `ui.css` usa o nosso prefixo `dx-`; 23 classes chocam | não usar o `ui.css`; kit próprio com as nossas classes |
| [dxjs 87](https://github.com/ngolacloud/dxjs/issues/87) | i18n sem plurais nem dicionários a pedido | manter o i18next, atrás de um sinal |
| [dxjs 88](https://github.com/ngolacloud/dxjs/issues/88) | 116 commits por publicar desde a 1.5.0, com o `portal()` | as páginas com janelas esperam |
| [seiva 287](https://github.com/ngolacloud/seiva/issues/287) | o guarda não vê a permissão na organização do caminho | bordo HTTP escrito à mão |
| [seiva 288](https://github.com/ngolacloud/seiva/issues/288) | o envelope de erro não se configura | bordo HTTP escrito à mão |

## O que ainda não sabemos

- O peso final. Enquanto React e dxjs convivem, a aplicação cresce: a página de estado passou de 2,6 KB para 13,5 KB, com o dxjs lá dentro. O ganho só vem na F8.
- Se o dxjs aguenta a sala, com dezenas de tiles a mudar várias vezes por segundo. Mede-se com um protótipo antes da F7.
- A duração. Só se estima com seriedade depois da B3 e da F3.
