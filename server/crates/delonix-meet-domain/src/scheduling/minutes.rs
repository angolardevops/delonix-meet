//! Escrever a acta de uma reunião e pedir-lhe o resumo.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use delonix_meet_core::{jobs::Retry, DomainError};
use uuid::Uuid;

use crate::integration::webhooks::{Attempt, Event};

const MAX_CHARS: usize = 200_000;
/// Menos do que isto não chega para valer um resumo.
const MIN_TRANSCRIPT_CHARS: usize = 80;

/// O que fazer a uma acta que chega quando já pode haver outra.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Incoming {
    /// Traz mais da reunião do que a que havia: fica, e resume-se de novo.
    Fuller,
    /// A mesma transcrição com outra acta: fica a acta, o resumo não se repete.
    Corrected,
    /// Traz menos: fica a que havia.
    Shorter,
}

/// Cada participante grava, ao sair, o que o SEU browser ouviu. Fica a mais
/// longa: gravar sempre a última trocava a reunião inteira pelos dez minutos de
/// quem entrou tarde.
#[must_use]
pub fn compare(before: &str, now: &str) -> Incoming {
    if before == now {
        Incoming::Corrected
    } else if now.chars().count() >= before.chars().count() {
        Incoming::Fuller
    } else {
        Incoming::Shorter
    }
}

#[must_use]
pub fn clip(text: &str) -> String {
    text.chars().take(MAX_CHARS).collect()
}

pub fn ensure_worth_summarising(transcript: &str) -> Result<(), DomainError> {
    if transcript.trim().chars().count() < MIN_TRANSCRIPT_CHARS {
        return Err(DomainError::precondition(
            "mom.no_transcript",
            "esta reunião não tem transcrição suficiente para valer um resumo",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct SummaryState {
    pub queued_at: Option<DateTime<Utc>>,
    pub attempts: i32,
    pub next_attempt_at: Option<DateTime<Utc>>,
    pub summarized_at: Option<DateTime<Utc>>,
}

/// Tira de um texto o que não se pode guardar (cartões, BI, IBAN…).
pub trait Redactor: Send + Sync {
    fn redact(&self, text: &str) -> String;
}

/// Tecto MÁXIMO que o `MOM_SUMMARY_TIMEOUT_SECS` pode pedir.
///
/// Existe porque a margem «em execução» da fila é um LITERAL no SQL e
/// tem de cobrir qualquer tecto configurado: se o tecto
/// passasse a margem, um segundo worker reivindicava uma reunião cuja chamada
/// ao Ollama ainda estava a correr — exactamente a corrida que a migração
/// 0105 fechou.
pub const SUMMARY_TIMEOUT_MAX_SECS: u64 = 1_800;

/// Um resumo "em execução" há mais do que isto é lido como interrompido (o pod
/// morreu a meio da chamada). O preço é a reunião ficar trancada até 31 minutos
/// nesse caso; a alternativa era um tecto fixo, e em CPU sem AVX2 nenhum serve.
///
/// O teste de integração da trava deriva o intervalo DESTA constante: já teve um
/// valor seu e divergiu.
pub const SUMMARY_STALE_AFTER_SECS: u64 = SUMMARY_TIMEOUT_MAX_SECS + 60;

/// Três tentativas, 2 e 10 minutos. O LLM local é a causa provável de falha e
/// recupera em minutos; ninguém está em frente ao ecrã à espera disto.
pub const SUMMARY_RETRY: Retry = Retry {
    max_attempts: 3,
    delays: &[120, 600],
    jitter: 0.2,
};

/// Uma reunião levada da fila, para resumir.
#[derive(Debug, Clone)]
pub struct SummaryJob {
    pub meeting_id: Uuid,
    pub title: String,
    pub transcript: String,
    /// A marca desta posse. Quem escreve ou larga tem de a apresentar: uma posse
    /// velha nunca se sobrepõe a uma mais recente.
    pub mark: DateTime<Utc>,
}

/// O aviso de que a ata final ficou pronta.
pub fn summary_ready(meeting_id: Uuid, title: &str) -> Event {
    Event {
        name: "meeting.mom_ready",
        title: "Delonix Meet".into(),
        text: format!("Ata pronta: {title}"),
        payload: serde_json::json!({ "meeting_id": meeting_id, "title": title }),
    }
}

#[async_trait]
pub trait SummaryQueue: Send + Sync {
    /// Leva as próximas e conta uma tentativa a cada uma.
    async fn claim(&self) -> Result<Vec<SummaryJob>, DomainError>;
    /// De quem é a reunião. `None` = foi apagada.
    async fn owner(&self, meeting_id: Uuid) -> Result<Option<Uuid>, DomainError>;
    /// Grava o resumo e REGISTA o aviso a cada organização, tudo ou nada.
    /// Devolve o que há a enviar; `None` = a posse já não era a actual e nada
    /// se escreveu.
    async fn complete(
        &self,
        job: &SummaryJob,
        summary: &str,
        audience: &[Uuid],
    ) -> Result<Option<Vec<Attempt>>, DomainError>;
    /// Devolve a tentativa contada, quando a falha não é desta reunião.
    async fn give_back(&self, job: &SummaryJob) -> Result<(), DomainError>;
    /// Adia pela política [`SUMMARY_RETRY`] e larga a posse.
    async fn postpone(&self, job: &SummaryJob) -> Result<(), DomainError>;
}

#[async_trait]
pub trait Summariser: Send + Sync {
    fn is_available(&self) -> bool;
    /// `None` = não respondeu.
    async fn summarise(&self, title: &str, transcript: &str) -> Option<String>;
}

#[async_trait]
pub trait SummaryAnnouncer: Send + Sync {
    /// As organizações a avisar: as de quem é dono da reunião.
    async fn audience(&self, owner_id: Uuid) -> Vec<Uuid>;
    /// Envia o que ficou registado. O que falhar volta pela fila dos webhooks.
    async fn send(&self, queued: Vec<Attempt>);
}

#[async_trait]
pub trait MinutesRepository: Send + Sync {
    /// Grava segundo [`compare`] e, se gravou, põe o resumo na fila: tudo ou
    /// nada.
    async fn save(
        &self,
        meeting_id: Uuid,
        minutes: &str,
        transcript: &str,
    ) -> Result<(), DomainError>;
    /// A última reunião da sala a arrancar, de que a pessoa é dona ou
    /// convidada. Numa série as ocorrências partilham o código da sala.
    async fn meeting_in_room(
        &self,
        room_code: &str,
        user_id: Uuid,
    ) -> Result<Option<Uuid>, DomainError>;
    async fn queue_summary(&self, meeting_id: Uuid) -> Result<SummaryState, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_transcript_stays() {
        assert_eq!(compare("", "olá"), Incoming::Fuller);
        assert_eq!(compare("olá", "olá a todos"), Incoming::Fuller);
        assert_eq!(compare("olá", "olé"), Incoming::Fuller);
        assert_eq!(compare("olá a todos", "olá"), Incoming::Shorter);
        assert_eq!(compare("olá", "olá"), Incoming::Corrected);
    }

    #[test]
    fn a_summary_needs_eighty_characters() {
        assert!(ensure_worth_summarising(&"é".repeat(80)).is_ok());
        let short = ensure_worth_summarising(&format!("{}  ", "é".repeat(79)));
        assert_eq!(short.unwrap_err().code, "mom.no_transcript");
    }

    #[test]
    fn clipping_counts_characters_not_bytes() {
        assert_eq!(clip(&"é".repeat(MAX_CHARS + 1)).chars().count(), MAX_CHARS);
    }
}
