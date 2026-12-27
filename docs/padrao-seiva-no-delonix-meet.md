# O padrão Seiva no Delonix Meet

- Estado: **em vigor para os contextos que migrarem a seguir** (fase B2 do
  [plano de reescrita](plano-reescrita-seiva-dxjs.md))
- Data: 2026-11-30 · Fase: **B0** · Módulo-piloto: **`tv_channel`** (canais de TV)
- Não revoga nada: [`AGENTS.md`](../AGENTS.md),
  [ADR-0004](adr/0004-organizacao-alvo-do-backend.md),
  [ADR-0006](adr/0006-backend-enterprise-contextos-edicoes-e-entrega.md) e
  [`docs/reference/regressions.md`](reference/regressions.md) continuam a mandar.

Este documento diz **o que o Seiva ficou a ser neste repositório**, com um
contexto já migrado como exemplo, para que os seguintes se façam todos iguais.
Diz também, com a medição à frente, **o que do Seiva NÃO entrou** — porque um
padrão que esconde o que não funciona é pior do que não ter padrão.

---

## 1. A regra que decide tudo: o OpenAPI não muda

As duas vias da reescrita (backend em Seiva, frontend em dxjs) correm em
paralelo e só se tocam num sítio: o documento OpenAPI commitado em
`docs/reference/openapi/`. A consola dxjs lê esse documento **em tempo de
execução**; não sabe nem quer saber o que está por trás dele.

> **Migrar um contexto para Seiva não pode mudar uma linha do documento
> OpenAPI.** O portão é o `scripts/check-openapi.sh`, que já existia.

Daqui sai quase tudo o resto deste documento, incluindo as recusas da §3.

Uma consequência prática que se descobre à primeira tentativa: o
`check-openapi.sh` lê as rotas montadas **do texto de `server/src/lib.rs`**
(`.route("…", get(…))`). Um contexto que leve as suas rotas para um
`fn …_router()` noutro crate desaparece dos olhos do portão e passa a contar
como «operação documentada que o router não monta» — contrato falso. Por isso:

> **As rotas ficam declaradas em `server/src/lib.rs`, no mesmo sítio e com a
> mesma forma.** O que muda é para onde o handler aponta.

---

## 2. As cinco camadas, e onde vivem aqui

O Seiva organiza um módulo em cinco camadas, com a regra da dependência imposta
pelo grafo de crates. O Delonix Meet já tinha metade dessa estrutura, dos
ADR-0004 e ADR-0006. O mapa é este:

| Camada Seiva | Onde vive no Delonix Meet | Crate | Camada do `check-crate-deps.sh` |
|---|---|---|---|
| `domain` | entidade, regras de forma e **portos** de saída | `delonix-meet-domain` | 2 |
| `facade` | o contrato: trait `#[seiva_core::facade]`, DTOs de fio, esquema OpenAPI | **`delonix-meet-facade`** (novo) | 1 |
| `application` | os casos de uso sobre os portos | **`delonix-meet-application`** (novo) | 3 |
| `infrastructure` | o adaptador Postgres dos portos | `delonix-meet-store` | 3 |
| `interface` | o bordo HTTP (axum, autorização, estados) | `server/src/<contexto>.rs` | monólito |

Dois crates novos, não dez: a camada é um **módulo** dentro do crate da
camada, não um crate por contexto. Com oito contextos, cinco crates por
contexto davam quarenta `Cargo.toml` — e a regra da dependência fica igualmente
imposta pelo compilador com dois.

`application` e `store` estão na mesma camada de propósito: **não dependem um
do outro**. O caso de uso conhece o porto (que é do domínio); quem escolhe o
adaptador é a composição. É essa inversão que faz o caso de uso testar-se sem
Postgres.

### O que cada camada pode e não pode conhecer

```
core ◄── facade ──► seiva-core, utoipa         (contrato: sem axum, sem sqlx, sem domínio)
core ◄── domain                             (entidade, regras, PORTOS: sem IO)
core, domain, facade ◄── application ──► seiva-core    (casos de uso: sem IO)
core, domain ◄── store ──► sqlx             (adaptador: sem axum)
todos ◄── server/src                        (bordo HTTP: axum, utoipa, extractors)
```

`scripts/check-crate-deps.sh` tem a linha de cada um. **Um crate novo sem linha
escrita falha o portão** — é assim de propósito.

### Onde nos afastamos do Seiva, e é dívida assumida

No Seiva, a camada `interface` depende de `application` e da `facade` e **nunca**
de `domain` ou de `infrastructure`: quem escolhe o adaptador concreto é a raiz
de composição, que vive noutro sítio (`apps/<nome>-api`). Aqui o
`server/src/<contexto>.rs` faz as duas coisas — é o bordo HTTP **e** a raiz de
composição deste contexto (a função `service(&AppState)`), porque a raiz de
composição deste produto ainda é o monólito.

É dívida com destino escrito: o ADR-0006 já prevê `delonix-meet-api` e
`delonix-meet-server`. Quando existirem, a função `service(..)` muda de ficheiro
e **nada nas outras quatro camadas se mexe** — que é exactamente o que se ganha
por as ter separado agora. Até lá, a regra prática é: num módulo de
`interface`, o `delonix_meet_store::` aparece **só** dentro da função de
composição, nunca dentro de um handler.

---

## 3. O que do Seiva entrou, e o que não entrou

O Seiva está em **0.7.0** no crates.io (2026-12-26), e é essa que usamos, com
versão fixa (`=0.7.0`) e não por git: uma dependência git tirava o `cargo vendor`,
as construções sem rede e o `cargo-deny`.

Desde a 0.6 o framework são quatro crates. As camadas de dentro (`facade`,
`application`) e o monólito dependem só do **`seiva-core`**, que não faz IO. O crate
`seiva` traz o axum, por isso o `check-crate-deps.sh` proíbe-o nessas camadas; entra
apenas nos testes, para a sentinela do bordo HTTP.

> A subida de 0.2.3 para 0.7.0 (2026-12-27) mudou só nomes de crates e caminhos de
> `use`. Nenhuma regra, rota ou resposta mudou.

### Entrou

| Peça | Para quê | Prova |
|---|---|---|
| `#[seiva_core::facade]` | o contrato de um contexto e a **permissão de cada método**, no código | `delonix-meet-facade/src/tv_channel.rs` |
| `seiva_core::contract::Facade` / `DESCRIPTOR` | o bordo HTTP lê a permissão do descritor em vez de repetir a cadeia | `tv_channels.rs::declared_capability` |
| `seiva_core::ports::AuditSink` | a trilha como porto; o caso de uso não conhece a tabela | `application/src/tv_channel.rs` |
| `seiva_core::ports::IdGenerator` | ids injectados; um teste prevê a sequência | idem |
| `seiva_core::testing` | duplos em memória dos portos | testes do `application` |

O `#[requires(..)]` é **obrigatório**: um método de facade sem permissão
declarada (nem `#[public]`) é **erro de compilação**. É a melhor peça do Seiva
para este produto — fecha, por construção, a classe de falhas que a auditoria
de 2026-09-16 mediu.

### Não entrou (e porquê, medido)

**`#[seiva::controller]` e o bordo HTTP do `seiva`.** Não servem este
produto hoje. Numa sonda compilada contra o Seiva 0.2.3 (e repetida na 0.7.0, em `tests/seiva_controller.rs`, com o mesmo resultado):

```
POST /v1/things              → 403  application/problem+json
                                {"detail":"permission `thing.create` is required",
                                 "instance":"/v1/things","status":403,
                                 "title":"Forbidden","type":"about:blank"}
POST /api/orgs/x/tv/channels → 404  (o controller não monta este caminho)
```

Três incompatibilidades, nenhuma delas um defeito do Seiva — são escolhas dele:

1. **Os caminhos são do macro**, não nossos: `POST /{version}/{resource}`,
   `GET /{version}/{resource}/{id}`, e o resto em
   `POST /{version}/{resource}/{nome}`. Os nossos caminhos já estão publicados
   (441 operações no OpenAPI commitado) e levam `{org_id}` no meio.
2. **O envelope de erro é o RFC 9457** (`application/problem+json`). O nosso é
   plano (`{"error": …, "code": …, "details": […], "request_id": …}`) e o
   `web/src/api.ts` e o módulo Odoo lêem-no assim (ver `server/src/error.rs`).
3. **A identidade é um `Principal` com UM inquilino** (`tenant: Option<String>`).
   Aqui uma pessoa pertence a várias organizações, e a organização de um pedido
   vem do caminho e decide-se em `org.rs`.

Adoptá-lo hoje mudava o documento OpenAPI — exactamente o que o portão da §1
proíbe. O que fizemos em vez disso é o que o próprio Seiva documenta como
«the hand-written equivalent» do macro: o router à mão, com a permissão lida do
descritor. **A [ADR 0065](https://github.com/ngolacloud/seiva/blob/main/docs/adr/0065-http-verbs-and-nested-paths.md) do Seiva resolve o primeiro ponto (aceite a 2026-12-27, por
construir). Quando o caminho e o envelope forem configuráveis,
esta camada passa a ser gerada e nada por baixo dela muda** — é esse o valor de
ter separado.

**`seiva_core::ports::UnitOfWork`.** Ficou de fora do B0: o caso de uso do piloto é de
uma instrução por operação e não precisa de transacção, e um adaptador
`UnitOfWork` sobre o `sqlx` é trabalho da fase B3 (fila durável, ADR 0034).
O primeiro contexto com duas escritas numa operação traz este porto consigo.

**`seiva-realtime`, `seiva-storage`, `seiva-webhook-delivery`, o OpenAPI gerado
pelo Seiva.** São as fases B1–B4. O OpenAPI em particular só pode trocar de
gerador quando o documento gerado for **igual ao commitado**, e hoje não é.

**O plano de media não se reescreve.** SFU, RTP, DTLS/SRTP, gravação e ponte
PSTN ficam no produto, como o próprio Seiva escreve em
`docs/platform-upstreaming-from-delonix-meet.md`.

---

## 4. O piloto: `tv_channel`

**Porquê este.** É folha (fora do próprio router, só o `openapi.rs` o nomeia),
é 100% plano de controlo — prepara o canal; pôr no ar é outra capacidade, noutro
módulo —, e as suas cinco rotas exercitam o contrato inteiro: paginação por
cursor, `201` + `Location`, `409` por versão velha, `204`, isolamento entre
organizações e uma capacidade nomeada.

### Antes e depois

| | Antes | Depois |
|---|---|---|
| `server/src/tv_channels.rs` | 466 linhas: SQL, regras, auditoria, HTTP | 300 linhas: HTTP, autorização e composição |
| Regras de forma | `delonix-meet-domain` (já lá estavam) | + entidade, comandos validados e **portos** |
| Contrato | implícito nos handlers | `#[seiva_core::facade]`, com a permissão declarada |
| Casos de uso | nenhum (estavam no handler) | `delonix-meet-application`, testável sem Postgres |
| SQL | nos handlers | `delonix-meet-store::content::tv_channel` |
| OpenAPI | 5 operações | **as mesmas 5, byte a byte** |

### Os ficheiros

```
server/crates/delonix-meet-domain/src/content/tv_channel.rs    domain
server/crates/delonix-meet-facade/src/tv_channel.rs            facade
server/crates/delonix-meet-facade/src/caller.rs                facade (o contexto do chamador)
server/crates/delonix-meet-application/src/tv_channel.rs       application (+ testes sem base)
server/crates/delonix-meet-store/src/content/tv_channel.rs     infrastructure
server/src/tv_channels.rs                                      interface
server/src/lib.rs                                              INALTERADO — as rotas ficam onde estavam
```

### O `Caller`: porque não usamos o `Ctx` do Seiva

O `seiva_core::wire::Ctx` traz um `Principal` com **um** inquilino, e aqui
uma pessoa pertence a várias organizações. Por isso definimos o nosso, em `delonix-meet-facade`:

```rust
pub struct Caller { user_id: Uuid, org_id: Uuid }   // campos privados
impl Caller { pub fn verified(user_id: Uuid, org_id: Uuid) -> Self { … } }
```

**Só se constrói por `verified`**, e só o bordo HTTP lhe chama — depois de
`org::require_capability` ter deixado passar. As camadas de baixo recebem-no já
verificado e **não conseguem inventá-lo**: o isolamento entre organizações
(invariante 2 do `AGENTS.md`) passa a ser uma propriedade do tipo, não da
memória de quem escreve a consulta seguinte.

### A permissão vem do descritor, não de uma cadeia repetida

```rust
fn declared_capability(method: &str) -> Result<Capability, ApiError> {
    let requires = <TvChannelsFacade as Facade>::DESCRIPTOR
        .method(method).map(|m| m.requires)
        .ok_or_else(|| ApiError::internal(…))?;      // falha FECHADO
    Capability::parse(requires).map_err(ApiError::from)
}
```

Mudar o `#[requires(..)]` na facade muda o guarda. Não há segundo sítio de que
alguém se tenha de lembrar — e isto é, em pequeno, a resposta à divergência por
cópia que a auditoria mediu.

---

## 5. Receita para o contexto seguinte (B2)

Pela ordem do ADR-0006 §6: identity → organization → scheduling → content →
conferencing → telephony.

1. **`domain`** — entidade (sem `serde` de fio, sem `sqlx`, sem `utoipa`),
   comandos validados (`X::validated(..)` é o único construtor), e os **portos**:
   traits pequenos, por agregado, com o `org_id` em toda a assinatura.
2. **`facade`** — um módulo em `delonix-meet-facade`: os DTOs de fio **com os
   mesmos nomes, campos, ordem, atributos `serde`/`utoipa` e comentários de
   documentação que já tinham** (o nome do esquema e a descrição vão para o
   OpenAPI), e o trait `#[seiva_core::facade]` com `#[requires(..)]` em cada método.
3. **`application`** — um módulo em `delonix-meet-application` que implementa o
   trait. Aqui mora toda a decisão: que erro, que código, `404` ou `409`, o que
   se audita. Testes com duplos, **sem Postgres**.
4. **`infrastructure`** — um módulo em `delonix-meet-store`: a linha com
   `FromRow` (à parte da entidade: o `FromRow` é do sqlx) e o adaptador. Sem
   nenhuma decisão.
5. **`interface`** — o `server/src/<contexto>.rs` fica com extractors,
   `declared_capability`, a construção do `Caller`, os `#[utoipa::path]`
   **inalterados**, e o mapeamento para `StatusCode`/`Location`.
6. **`server/src/lib.rs` não muda.** Mesmos nomes de handler, mesmas rotas.

### O que NÃO se faz

- Não se inventa um código de erro novo nem se muda uma mensagem: o
  `to_api` do piloto traduz `tv.channel.not_found` de volta para o
  `ApiError::NotFound` genérico **só** para o envelope não mudar.
- Não se usa `#[seiva::controller]` enquanto a §3 for verdade.
- Não se escreve `FROM org_members` em lado nenhum (invariante 2).
- Não se cria cliente `reqwest`: a saída é `state.outbound` (invariante 4).

### Portões, antes de fundir

```bash
cargo build --release
DATABASE_URL=postgres://delonix:delonix_dev@localhost:5435/delonix_meet \
  cargo test --workspace
bash scripts/check-openapi.sh            # tem de dar ZERO diferenças
bash scripts/check-arquitectura-catraca.sh
bash scripts/check-crate-deps.sh
```

---

## 6. O que o B0 deixou provado (medido a 2026-11-30)

| Portão | Resultado |
|---|---|
| `cargo build --release` | verde (os mesmos 5 avisos de antes, nenhum novo) |
| `cargo test --release --workspace` com Postgres real | verde, menos 3 falhas de infra-estrutura em falta (ver a nota) — `tests/tv_channels.rs`: **7/7** |
| `scripts/check-openapi.sh` | **`441/441 operações documentadas`, zero diferenças** |
| `scripts/check-arquitectura-catraca.sh` | as 8 contagens iguais; nenhuma subiu |
| `scripts/check-crate-deps.sh` | 6 crates, sem ciclo |
| `scripts/check-route-auth.sh` | 341 rotas, todas autenticadas ou públicas com razão |
| `scripts/check-docs-drift.sh` | verde |

**Nota sobre os testes.** A suite correu com `--no-fail-fast` contra um
Postgres 16 a sério. Os testes do piloto — `tests/tv_channels.rs`, que cobrem
`201` + `Location`, `204`, paginação, concorrência optimista, validação,
isolamento entre organizações, a capacidade e a auditoria — passam **7 em 7**.

Ficaram três falhas, nenhuma delas tocada por esta mudança, todas por
infra-estrutura que a máquina da medição não tem (não há Docker, logo não há
`make dev`):

| Falha | Causa |
|---|---|
| `tests/seat_redis.rs` (5) | **não há Redis** no porto 6379 |
| `tests/recording_compose_retoma.rs::os_segmentos_orfaos_…` | **não há `ffmpeg`** |
| `sfu_e2e::ponte_telefone_sala_tom_nos_dois_sentidos` | o macOS não tem `127.0.0.2` no `lo0` (ver abaixo) |

A terceira foi **atribuída**, não suposta: corrida no commit-base `7cf89460`
(sem nada desta mudança) falha exactamente igual. E a causa está medida — o
teste liga um «intruso» de `127.0.0.2` (`sfu_e2e.rs:2964`) para provar que a
ponte recusa pacotes de outra origem, e **o macOS só põe o `127.0.0.1` no
`lo0`**, ao contrário do Linux, onde o `127/8` inteiro é local. Reproduz-se
fora do Rust:

```console
$ python3 -c "import socket; socket.socket(socket.AF_INET, socket.SOCK_DGRAM).bind(('127.0.0.2',0))"
OSError: [Errno 49] Can't assign requested address
```

Resolve-se numa linha, e só é preciso em macOS (o CI corre em Linux e nunca
viu isto):

```bash
sudo ifconfig lo0 alias 127.0.0.2 up
```

Quem repetir isto com o `make dev` a correr, o Redis de pé e esse alias deve
ver as três verdes. **Nenhuma passa pelo contexto migrado.**

O portão do OpenAPI é o que interessa: **o Seiva entrou sem o contrato mudar.**

## 7. O preço, dito à frente

Três tipos com os mesmos campos (entidade, linha e DTO) em vez de um, e duas
conversões. É o custo da regra da dependência, e paga-se em dois sítios:

- os casos de uso do piloto testam-se **sem base de dados**, em microssegundos,
  e cobrem o que antes só um teste de integração alcançava;
- um campo novo na tabela não chega ao cliente por acidente — tem de atravessar
  as três.

Quem achar o preço alto no próximo contexto deve dizê-lo aqui, não resolvê-lo
em silêncio juntando as camadas outra vez.
