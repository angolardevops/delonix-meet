//! Sentinela do bordo HTTP do Seiva: fixa o que o `#[seiva::controller]` gera
//! HOJE, para sabermos no dia em que mudar.
//!
//! Porquê um teste e não uma nota no documento: o `docs/padrao-seiva-no-delonix-meet.md`
//! §3 explica que NÃO usamos o macro de controller do Seiva, e a razão é medida
//! — os caminhos são dele (`/{version}/{resource}`) e o envelope de erro é o
//! RFC 9457, enquanto os nossos caminhos levam `{org_id}` no meio e o envelope
//! é plano (`error`/`code`/`details`/`request_id`, ver `src/error.rs`). Essa
//! razão caduca sozinha no dia em que o Seiva deixar o caminho e o envelope
//! serem configuráveis. Uma nota num documento não avisa ninguém nesse dia;
//! este teste falha.
//!
//! O que se afirma, e o que NÃO se afirma:
//!  - afirma-se o CAMINHO (o router do Seiva não conhece o nosso) e o ENVELOPE
//!    (`application/problem+json`), que são exactamente o que colide com as 441
//!    operações do OpenAPI commitado;
//!  - não se afirma o código 403 nem o texto da recusa: é detalhe interno do
//!    Seiva sobre um `Ctx` sem permissões, e prendê-lo era criar um teste que
//!    falha por mudanças que não nos dizem nada.
//!
//! Sem base de dados e sem listener: ao contrário dos testes em `tests/common`,
//! o router aqui é o do Seiva e não extrai `ConnectInfo`, por isso o `oneshot`
//! do tower basta.

use axum::body::{to_bytes, Body};
use axum::http::Request;
use seiva_core::wire::Ctx;
use seiva_core::wire::Problem;
use seiva_core::{facade, WireSchema};
use tower::ServiceExt;

#[derive(Debug, Clone, WireSchema, serde::Deserialize)]
pub struct CreateThing {
    pub name: String,
}

impl seiva_core::wire::Validate for CreateThing {
    fn validate(&self) -> Result<(), seiva_core::wire::ValidationError> {
        Ok(())
    }
}

#[derive(Debug, Clone, WireSchema, serde::Serialize)]
pub struct ThingDto {
    pub id: String,
}

#[facade(version = "v1")]
pub trait Things {
    #[requires("thing.create")]
    async fn create(&self, ctx: &Ctx, cmd: CreateThing) -> Result<ThingDto, Problem>;
}

#[derive(Clone)]
pub struct Svc;

#[seiva::controller]
impl Things for Svc {
    async fn create(&self, _ctx: &Ctx, cmd: CreateThing) -> Result<ThingDto, Problem> {
        Ok(ThingDto { id: cmd.name })
    }
}

/// Um `POST` ao router que o macro gerou. Devolve estado, `content-type` e corpo.
async fn pedir(caminho: &str) -> (u16, String, String) {
    let resposta = things_router(Svc)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(caminho)
                .header("content-type", "application/json")
                .body(Body::from(r#"{"name":"x"}"#))
                .expect("pedido de teste bem formado"),
        )
        .await
        .expect("o router do Seiva respondeu");

    let estado = resposta.status().as_u16();
    let tipo = resposta
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let corpo = to_bytes(resposta.into_body(), usize::MAX)
        .await
        .expect("corpo legível");

    (estado, tipo, String::from_utf8_lossy(&corpo).to_string())
}

#[tokio::test]
async fn o_controller_do_seiva_nao_monta_os_nossos_caminhos() {
    let (estado, _, corpo) =
        pedir("/api/orgs/11111111-1111-1111-1111-111111111111/tv/channels").await;

    assert_eq!(
        estado, 404,
        "o `#[seiva::controller]` passou a montar um caminho com `{{org_id}}` no \
         meio — a razão 1 do §3 de docs/padrao-seiva-no-delonix-meet.md caducou, \
         e a camada `interface` escrita à mão pode passar a ser gerada"
    );
    assert!(
        corpo.is_empty(),
        "o router do Seiva respondeu ao nosso caminho com corpo ({corpo}) — \
         deixou de ser um 404 de rota desconhecida, relê o §3"
    );
}

#[tokio::test]
async fn o_envelope_de_erro_do_seiva_e_o_rfc_9457_e_o_nosso_nao() {
    let (_, tipo, corpo) = pedir("/v1/things").await;

    assert_eq!(
        tipo, "application/problem+json",
        "o envelope de erro do Seiva deixou de ser o RFC 9457 — a razão 2 do §3 \
         caducou; confirma contra `src/error.rs` antes de mudar o bordo"
    );
    for campo in ["\"title\"", "\"status\"", "\"detail\""] {
        assert!(
            corpo.contains(campo),
            "o problema do Seiva já não traz {campo}: {corpo}"
        );
    }
    assert!(
        !corpo.contains("\"request_id\""),
        "o envelope do Seiva passou a trazer `request_id` como o nosso: {corpo}"
    );
}
