//! Camada `facade` — o contrato público de cada contexto (modelo de cinco
//! camadas do Seiva; ver `docs/padrao-seiva-no-delonix-meet.md`).
//!
//! Um `#[seiva_core::facade]` é um trait anotado: cada método declara, no código, a
//! permissão que exige (`#[requires("…")]`), e o macro gera um DESCRITOR que o
//! bordo HTTP lê em vez de repetir a cadeia à mão. Uma permissão esquecida é
//! erro de compilação, não um buraco.
//!
//! O que esta camada NÃO faz: não fala HTTP (não conhece axum), não fala
//! Postgres, e não conhece o domínio — os DTOs aqui são de FIO, o que entra e
//! sai pela rede, e é por isso que levam `serde` e `utoipa`.

#![forbid(unsafe_code)]

pub mod agenda;
pub mod api_key;
pub mod availability;
pub mod bulk;
pub mod call_log;
pub mod caller;
pub mod data_export;
pub mod department;
pub mod dial_in;
pub mod dial_outs;
pub mod dial_plan;
pub mod directory;
pub mod directory_sync;
pub mod domain_proof;
pub mod email_proof;
pub mod entry_rules;
pub mod entry_tickets;
pub mod extension_access;
pub mod extension_devices;
pub mod extension_numbers;
pub mod extensions;
pub mod import;
pub mod integration_meetings;
pub mod invitation;
pub mod live_page;
pub mod meeting_booking;
pub mod meeting_change;
pub mod meeting_invitation;
pub mod meeting_minutes;
pub mod meeting_options;
pub mod meeting_reading;
pub mod meeting_start;
pub mod member;
pub mod mfa;
pub mod outbound_calls;
pub mod own_account;
pub mod passkeys;
pub mod password_recovery;
pub mod password_reset;
pub mod personal_room;
pub mod profile;
pub mod provisioning;
pub mod quarantine;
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
pub mod registration;
pub mod ringing;
pub mod role;
pub mod role_conflict;
pub mod room_activity;
pub mod rooms;
pub mod seats;
pub mod segregation;
pub mod session;
pub mod session_tokens;
pub mod sign_in;
pub mod sms_contacts;
pub mod sms_gateways;
pub mod sms_messages;
pub mod sso;
pub mod sso_settings;
pub mod stats;
pub mod storage_settings;
pub mod stream_destinations;
pub mod structure;
pub mod telephony_pricing;
pub mod telephony_sip;
pub mod telephony_trunk;
pub mod tenant;
pub mod tv_broadcast;
pub mod tv_channel;
pub mod webhooks;
pub mod whiteboard_library;

pub use caller::Caller;
