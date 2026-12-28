//! Contexto **scheduling**: reuniões, convites, recorrência, agenda e acta.
//! Por agora só a lista branca de pesquisa; as regras continuam em
//! `meetings.rs` até à fatia D do ADR-0006.

pub mod agenda;
pub mod availability;
pub mod calendar;
pub mod integration_meetings;
pub mod invitation;
pub mod meeting_booking;
pub mod meeting_change;
pub mod meeting_end;
pub mod meeting_event;
pub mod meeting_reading;
pub mod meeting_start;
pub mod minutes;
pub mod quarantine;
pub mod recurrence;
pub mod search;
pub mod session_options;
