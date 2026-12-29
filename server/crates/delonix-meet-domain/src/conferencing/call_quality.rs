//! O que cada cliente mede da sua chamada.
//!
//! Tudo aqui vem de fora: cada campo fica num intervalo plausível antes de se
//! gravar, senão um cliente alterado envenenava as médias do painel.

use async_trait::async_trait;
use delonix_meet_core::DomainError;
use uuid::Uuid;

/// Acima disto não é um tempo de entrada, é um cliente a inventar.
const MAX_SETUP_MS: i32 = 600_000;
const MAX_RETRIES: i32 = 1_000;
/// O dobro do intervalo entre amostras.
const MAX_FREEZE_MS: i32 = 60_000;
const MAX_KBPS: i32 = 100_000;
const MAX_COUNT: i32 = 1_000_000;

/// O que demorou a pôr a chamada de pé. `None` é «não sei», e não zero.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Timings {
    pub join_ms: Option<i32>,
    pub ws_ms: Option<i32>,
    pub ice_gathering_ms: Option<i32>,
    pub first_audio_ms: Option<i32>,
    pub first_video_ms: Option<i32>,
    pub ice_restarts: Option<i32>,
    pub reconnects: Option<i32>,
}

impl Timings {
    #[must_use]
    pub fn plausible(self) -> Self {
        Self {
            join_ms: clamp_opt(self.join_ms, MAX_SETUP_MS),
            ws_ms: clamp_opt(self.ws_ms, MAX_SETUP_MS),
            ice_gathering_ms: clamp_opt(self.ice_gathering_ms, MAX_SETUP_MS),
            first_audio_ms: clamp_opt(self.first_audio_ms, MAX_SETUP_MS),
            first_video_ms: clamp_opt(self.first_video_ms, MAX_SETUP_MS),
            ice_restarts: clamp_opt(self.ice_restarts, MAX_RETRIES),
            reconnects: clamp_opt(self.reconnects, MAX_RETRIES),
        }
    }
}

/// Uma amostra a meio da chamada.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sample {
    pub rtt_ms: Option<i32>,
    pub loss_pct: f32,
    pub up_kbps: i32,
    pub down_kbps: Option<i32>,
    pub jitter_ms: Option<i32>,
    /// 0–100.
    pub score: Option<i32>,
    pub freeze_ms: Option<i32>,
    pub concealment_pct: Option<f32>,
    pub frames_dropped: Option<i32>,
    pub nack: Option<i32>,
    pub pli: Option<i32>,
    pub fir: Option<i32>,
    pub turn_relay: Option<bool>,
    pub candidate_pair: Option<String>,
    pub limited_by: Option<String>,
}

impl Sample {
    #[must_use]
    pub fn plausible(self) -> Self {
        Self {
            rtt_ms: clamp_opt(self.rtt_ms, 10_000),
            loss_pct: clamp_pct(Some(self.loss_pct)).unwrap_or_default(),
            up_kbps: self.up_kbps.clamp(0, MAX_KBPS),
            down_kbps: clamp_opt(self.down_kbps, MAX_KBPS),
            jitter_ms: clamp_opt(self.jitter_ms, 60_000),
            score: clamp_opt(self.score, 100),
            freeze_ms: clamp_opt(self.freeze_ms, MAX_FREEZE_MS),
            concealment_pct: clamp_pct(self.concealment_pct),
            frames_dropped: clamp_opt(self.frames_dropped, MAX_COUNT),
            nack: clamp_opt(self.nack, MAX_COUNT),
            pli: clamp_opt(self.pli, MAX_COUNT),
            fir: clamp_opt(self.fir, MAX_COUNT),
            turn_relay: self.turn_relay,
            candidate_pair: clamp_candidate_pair(self.candidate_pair),
            limited_by: clamp_label(self.limited_by, &["cpu", "bandwidth", "other", "none"]),
        }
    }
}

/// Limita um inteiro opcional a `[0, max]`. `None` continua `None`.
fn clamp_opt(v: Option<i32>, max: i32) -> Option<i32> {
    v.map(|n| n.clamp(0, max))
}

/// Limita uma percentagem, tratando `NaN`/`inf` como 0 — um `f32` de fora pode
/// ser qualquer coisa, e `NaN` gravado numa coluna `REAL` contamina toda a
/// média que a leia depois.
fn clamp_pct(v: Option<f32>) -> Option<f32> {
    v.map(|n| {
        if n.is_finite() {
            n.clamp(0.0, 100.0)
        } else {
            0.0
        }
    })
}

/// Aceita apenas os rótulos que o próprio browser produz. Uma string livre de
/// um cliente iria direita para o painel do administrador.
fn clamp_label(v: Option<String>, allowed: &[&str]) -> Option<String> {
    v.filter(|x| allowed.contains(&x.as_str()))
}

/// O par de candidatos é `<tipo>/<tipo>`, e os tipos são um conjunto fechado.
fn clamp_candidate_pair(v: Option<String>) -> Option<String> {
    const TYPES: [&str; 5] = ["host", "srflx", "prflx", "relay", "?"];
    v.filter(|p| {
        let mut it = p.split('/');
        match (it.next(), it.next(), it.next()) {
            (Some(a), Some(b), None) => TYPES.contains(&a) && TYPES.contains(&b),
            _ => false,
        }
    })
}

#[async_trait]
pub trait CallMeasurements: Send + Sync {
    async fn save_timings(&self, room: Uuid, user: Uuid, t: &Timings) -> Result<(), DomainError>;
    async fn save_sample(&self, room: Uuid, user: Uuid, s: &Sample) -> Result<(), DomainError>;
}

/// Os contadores que o painel de operação lê sem ir à base.
pub trait CallMeter: Send + Sync {
    fn joined(&self, join_ms: i32);
    fn sampled(&self, score: Option<i32>);
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- Limitadores da amostra de QoS ----
    //
    // Isto é dado vindo de FORA. Um cliente alterado pode mandar o que quiser,
    // e estes valores vão para as médias do painel do administrador. Cada um
    // destes testes corresponde a uma forma concreta de envenenar esse painel.

    #[test]
    fn clamp_opt_prende_ao_intervalo_e_preserva_a_ausencia() {
        assert_eq!(clamp_opt(Some(50), 100), Some(50));
        assert_eq!(clamp_opt(Some(-7), 100), Some(0));
        assert_eq!(clamp_opt(Some(i32::MAX), 100), Some(100));
        // Ausente continua ausente: uma amostra de um cliente antigo não pode
        // passar a dizer "0" — zero é uma medição, ausente não é.
        assert_eq!(clamp_opt(None, 100), None);
    }

    #[test]
    fn clamp_pct_trata_nan_e_infinito() {
        assert_eq!(clamp_pct(Some(12.5)), Some(12.5));
        assert_eq!(clamp_pct(Some(-1.0)), Some(0.0));
        assert_eq!(clamp_pct(Some(1e9)), Some(100.0));
        // NaN gravado numa coluna REAL contamina TODA a média que a leia
        // depois — e a média fica NaN sem nada a apontar a origem.
        assert_eq!(clamp_pct(Some(f32::NAN)), Some(0.0));
        assert_eq!(clamp_pct(Some(f32::INFINITY)), Some(0.0));
        assert_eq!(clamp_pct(None), None);
    }

    #[test]
    fn clamp_label_so_aceita_o_que_o_browser_produz() {
        let ok = ["cpu", "bandwidth", "other", "none"];
        assert_eq!(clamp_label(Some("cpu".into()), &ok), Some("cpu".into()));
        // Uma string livre do cliente iria direita para o painel do admin.
        assert_eq!(
            clamp_label(Some("<script>alert(1)</script>".into()), &ok),
            None
        );
        assert_eq!(clamp_label(Some("".into()), &ok), None);
        assert_eq!(clamp_label(None, &ok), None);
    }

    #[test]
    fn clamp_candidate_pair_exige_a_forma_tipo_barra_tipo() {
        assert_eq!(
            clamp_candidate_pair(Some("relay/srflx".into())),
            Some("relay/srflx".into())
        );
        assert_eq!(
            clamp_candidate_pair(Some("host/host".into())),
            Some("host/host".into())
        );
        // Tipo inventado, forma errada, ou texto arbitrário: fora.
        assert_eq!(clamp_candidate_pair(Some("relay/quantum".into())), None);
        assert_eq!(clamp_candidate_pair(Some("relay".into())), None);
        assert_eq!(clamp_candidate_pair(Some("a/b/c".into())), None);
        assert_eq!(
            clamp_candidate_pair(Some("'; DROP TABLE rooms; --".into())),
            None
        );
    }

    #[test]
    fn a_pontuacao_cabe_num_smallint() {
        // A coluna é SMALLINT; sem o clamp, um cliente a mandar 40000 fazia o
        // INSERT falhar e perdia-se a amostra inteira, não só o campo.
        let v = clamp_opt(Some(40_000), 100).map(|v| v as i16);
        assert_eq!(v, Some(100));
        assert_eq!(clamp_opt(Some(-5), 100).map(|v| v as i16), Some(0));
    }
}
