//! Contexto `content` — o que a plataforma guarda e devolve (gravações,
//! quadros, canais de TV). Por agora só os canais: é o módulo-piloto do
//! padrão Seiva (ver `docs/padrao-seiva-no-delonix-meet.md`).

pub mod composition;
pub mod live_page;
pub mod recording_captions;
pub mod recording_chapters;
pub mod recording_clips;
pub mod recording_files;
pub mod recording_library;
pub mod recording_notes;
pub mod recording_public_link;
pub mod recording_reader;
pub mod recording_sharing;
pub mod recording_upload;
pub mod stream_destination;
pub mod transcription;
pub mod tv_broadcast;
pub mod tv_channel;
pub mod whiteboard_library;
