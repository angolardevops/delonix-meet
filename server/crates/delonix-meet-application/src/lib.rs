//! Camada `application` — os casos de uso (modelo de cinco camadas do Seiva;
//! ver `docs/padrao-seiva-no-delonix-meet.md`).
//!
//! Um serviço daqui implementa o trait da `facade` e orquestra o domínio
//! através de portos: valida pelas regras de `delonix-meet-domain`, pede ao
//! repositório, regista na auditoria. Não sabe o que é um `StatusCode` nem o
//! que é uma tabela — e é por isso que os seus testes correm em microssegundos,
//! sem Postgres.

#![forbid(unsafe_code)]

mod account_mail;
pub mod agenda;
pub mod api_key;
pub mod availability;
pub mod bulk;
pub mod call_log;
pub mod cdr;
pub mod clip_rendering;
pub mod data_export;
pub mod department;
pub mod dial_in;
pub mod dial_in_access;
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
pub mod extension_pin_check;
pub mod extension_routing;
pub mod extensions;
pub mod import;
pub mod integration_meetings;
pub mod invitation;
pub mod live_page;
pub mod mail;
pub mod meeting_booking;
pub mod meeting_change;
pub mod meeting_end;
pub mod meeting_invitation;
pub mod meeting_minutes;
pub mod meeting_options;
pub mod meeting_reading;
pub mod meeting_start;
pub mod meeting_summary;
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
pub mod recurrence;
pub mod registration;
pub mod ringing;
pub mod role;
pub mod role_admin;
pub mod role_assignment;
pub mod role_conflict;
pub mod room_activity;
pub mod room_entry;
pub mod rooms;
pub mod seats;
pub mod segregation;
pub mod session;
pub mod session_tokens;
pub mod sign_in;
pub mod sms_contacts;
pub mod sms_delivery;
pub mod sms_gateways;
pub mod sms_meetings;
pub mod sms_messages;
pub mod sms_sending;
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
pub mod transcription;
pub mod tv_broadcast;
pub mod tv_channel;
pub mod webhooks;
pub mod whiteboard_library;
