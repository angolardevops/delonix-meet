//! Contrato da biblioteca de gravações.

use chrono::{DateTime, Utc};
use delonix_meet_core::DomainError;
use seiva_core::facade;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Item da biblioteca com metadados de media, estados, contagens e publicação
/// (`RecordingLibraryItem` da UI — ver `web/src/api.ts`).
///
/// Substituiu o item antigo (`title`, `category`, `duration_secs`): a consola
/// já lia estes nomes e o servidor devolvia os outros, por isso a biblioteca
/// aparecia sem duração e sem estado (R183, R236).
#[derive(Debug, Serialize, utoipa::ToSchema)]
#[schema(as = RecordingLibraryItem)]
pub struct RecordingItem {
    pub id: Uuid,
    pub room_id: Uuid,
    pub room_code: String,
    pub uploader_id: Uuid,
    pub uploader_name: String,
    /// Nome da gravação: o que a UI mostra e o nome com que se descarrega.
    pub filename: String,
    pub size_bytes: i64,
    pub created_at: DateTime<Utc>,
    /// True se quem pede participou na sala; false se só a vê por partilha,
    /// publicação ou papel.
    pub owned: bool,
    /// Nº de utilizadores com quem está partilhada (só relevante para o dono).
    pub share_count: i64,
    /// RBAC de download: só o dono da gravação e admins da org do dono
    /// descarregam o ficheiro; os restantes só reproduzem.
    pub can_download: bool,
    /// Pode editar nome, descrição, etiquetas, capítulos, legendas e publicar.
    pub can_manage: bool,
    /// Estado do FICHEIRO: `processing` | `transcribing` | `ready` | `failed`.
    ///
    /// `processing` é o servidor a compor o ficheiro depois de a gravação
    /// parar: ainda não há nada para reproduzir, o `progress_pct` diz quanto
    /// falta, e não é uma falha (`failure_reason` é `null`).
    ///
    /// A entrada falhada existe para ser VISTA: antes, uma gravação que não
    /// compunha desaparecia sem deixar rasto, e quem carregou em «gravar»
    /// ficava a pensar que tinha um ficheiro algures. Ver migração 0036.
    pub status: String,
    /// Causa em linguagem de utilizador. `null` quando não falhou.
    pub failure_reason: Option<String>,
    /// O `status`, com `published` quando está pronta e publicada.
    pub state: String,
    /// Progresso da composição, 0–100, enquanto o `status` é `processing`.
    /// `null` fora dela (a transcrição não escreve progresso aqui).
    pub progress_pct: Option<i16>,
    /// `meeting` | `training` | `broadcast` | `hybrid`.
    pub kind: String,
    /// Medidos com ffprobe; `null` = não foi possível medir (nunca inventado).
    pub duration_ms: Option<i64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub fps: Option<f32>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    /// Há miniatura em `GET /api/recordings/{recording_id}/thumbnail`.
    pub has_thumbnail: bool,
    /// `none` | `transcribing` | `ready` | `failed`.
    pub transcript_status: String,
    pub transcript_language: Option<String>,
    pub transcribed_at: Option<DateTime<Utc>>,
    pub chapter_count: i64,
    /// Comentários vivos (os apagados não contam).
    pub comment_count: i64,
    /// Visualizações (uma por pessoa por dia).
    pub view_count: i64,
    pub participant_count: i64,
    /// Línguas com legenda PUBLICADA.
    pub caption_languages: Vec<String>,
    pub description: String,
    pub tags: Vec<String>,
    /// `private` | `org`.
    pub visibility: String,
    pub published_at: Option<DateTime<Utc>>,
    /// Organização do autor (a que partilha com quem pede, se houver).
    pub uploader_org_id: Option<Uuid>,
    pub uploader_org_name: Option<String>,
    /// Excerto com os termos marcados entre `«` e `»`. Só numa pesquisa (`q`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
}

/// `deny_unknown_fields`: um cliente que ainda mande `title` ou `category` (o
/// contrato antigo) recebe `400` em vez de um `200` que não alterou nada. Um
/// campo que o cliente escreve e o sistema ignora é pior do que um campo que
/// não existe (R184).
#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = RecordingUpdateReq)]
pub struct UpdateRecordingReq {
    /// Nome de apresentação, 1-200 caracteres, uma linha. É também o nome com
    /// que o ficheiro se descarrega.
    pub filename: Option<String>,
    /// Até 8000 caracteres. `""` apaga a descrição.
    pub description: Option<String>,
    /// Etiquetas: minúsculas, sem `#` nem vírgulas, até 20. Substitui a lista.
    pub tags: Option<Vec<String>>,
    /// `meeting` | `training` | `broadcast` | `hybrid`.
    pub kind: Option<String>,
}

/// `#[public]` quer dizer «sem permissão de organização»: o que decide é a
/// relação de `user_id`, já autenticado, com cada gravação. A que não lhe chega
/// não existe.
#[facade(version = "v1")]
pub trait RecordingLibrary {
    /// Mais recentes primeiro. Sem `scope`, a biblioteca pessoal; com `q`, traz
    /// o excerto.
    #[public]
    async fn all(
        &self,
        user_id: Uuid,
        scope: Option<String>,
        q: Option<String>,
    ) -> Result<Vec<RecordingItem>, DomainError>;

    #[public]
    async fn one(&self, user_id: Uuid, recording_id: Uuid) -> Result<RecordingItem, DomainError>;

    /// Só quem participou na sala.
    #[public]
    async fn in_room(
        &self,
        user_id: Uuid,
        room_code: &str,
    ) -> Result<Vec<RecordingItem>, DomainError>;

    /// Só quem a gere. A publicação não se muda por aqui.
    #[public]
    async fn update(
        &self,
        user_id: Uuid,
        recording_id: Uuid,
        change: UpdateRecordingReq,
    ) -> Result<RecordingItem, DomainError>;
}
